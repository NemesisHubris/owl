//! OAuth for remote servers: `lumo mcp login <name>` signs in in the browser and keeps the
//! tokens in Lumo Code's secret store; connections then refresh them as needed.

use std::sync::Arc;
use std::time::Duration;

use lumo_core::mcp::{Auth, DesktopRef, Server, Transport};
use rmcp::transport::auth::{
    AuthClient, AuthError, AuthorizationManager, CredentialStore, OAuthClientConfig,
    StoredCredentials,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::Secrets;

const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);

/// The port of Lumo Desktop's OAuth redirect, `http://127.0.0.1:9876/callback`. A client id
/// taken from Desktop's servers is registered with that redirect only (Slack's excepted, which
/// uses an app's URL), and providers match it exactly, port included.
const DESKTOP_REDIRECT_PORT: u16 = 9876;

/// The port to listen on for the browser: the one the config gives, Desktop's when its
/// pre-registered client is used, otherwise any free one, since a client Lumo Code registers
/// itself takes whatever redirect it's given.
fn callback_port(
    desktop: Option<&DesktopRef>,
    client_id: Option<&str>,
    configured: Option<u16>,
) -> u16 {
    match (desktop, client_id, configured) {
        (_, _, Some(p)) => p,
        (Some(_), Some(_), None) => DESKTOP_REDIRECT_PORT,
        _ => 0,
    }
}

/// The secret holding a server's sign-in. It includes the URL, so a server that's renamed or
/// moved elsewhere doesn't reuse another's tokens.
pub fn secret_name(server: &Server) -> Option<String> {
    let Transport::Http { url, .. } = &server.transport else {
        return None;
    };
    let hash = lumo_tools::sha256_hex(url.as_bytes());
    Some(format!("mcp-oauth:{}:{}", server.name, &hash[..12]))
}

struct Store {
    secrets: Arc<dyn Secrets>,
    name: String,
    /// Whether mcp.json asks for particular scopes. rmcp refreshes with the granted scopes
    /// (plus `offline_access`), which some servers refuse; without scopes the refresh asks for
    /// what was granted before (RFC 6749 §6), so they're only passed on when configured.
    scoped: bool,
}

#[async_trait::async_trait]
impl CredentialStore for Store {
    async fn load(&self) -> Result<Option<StoredCredentials>, AuthError> {
        let mut stored: Option<StoredCredentials> = self
            .secrets
            .get(&self.name)
            .map_err(AuthError::InternalError)?
            .and_then(|s| serde_json::from_str(&s).ok());
        if !self.scoped
            && let Some(s) = &mut stored
        {
            s.granted_scopes.clear();
        }
        Ok(stored)
    }

    async fn save(&self, credentials: StoredCredentials) -> Result<(), AuthError> {
        let json = serde_json::to_string(&credentials)
            .map_err(|e| AuthError::InternalError(e.to_string()))?;
        self.secrets
            .set(&self.name, &json)
            .map_err(AuthError::InternalError)
    }

    async fn clear(&self) -> Result<(), AuthError> {
        self.secrets
            .delete(&self.name)
            .map_err(AuthError::InternalError)
    }
}

fn scoped(server: &Server) -> bool {
    matches!(
        &server.transport,
        Transport::Http { auth: Auth::Oauth { scopes, .. }, .. } if !scopes.is_empty()
    )
}

fn oauth_base(server: &Server) -> String {
    match &server.transport {
        Transport::Http {
            auth: Auth::Oauth {
                resource: Some(r), ..
            },
            ..
        } => r.clone(),
        Transport::Http { url, .. } => url.clone(),
        Transport::Stdio { .. } => String::new(),
    }
}

async fn manager(server: &Server, store: Store) -> Result<AuthorizationManager, String> {
    let mut m = AuthorizationManager::new(oauth_base(server))
        .await
        .map_err(|e| format!("couldn't set up sign-in: {e}"))?;
    m.set_credential_store(store);
    let meta = m
        .discover_metadata()
        .await
        .map_err(|e| format!("couldn't find how to sign in: {e}"))?;
    m.set_metadata(meta);
    Ok(m)
}

/// The sign-in a connection uses: Lumo Code's own. Lumo Desktop's OAuth sign-ins aren't
/// read: on macOS reading one can ask for the keychain password, and Desktop saves the item
/// again on every refresh, so "Always Allow" doesn't last. `lumo mcp login` signs in instead.
fn store(server: &Server, secrets: Arc<dyn Secrets>) -> Option<Store> {
    Some(Store {
        name: secret_name(server)?,
        secrets,
        scoped: scoped(server),
    })
}

/// An HTTP client that adds (and refreshes) the server's token, if there's a sign-in for it.
pub(crate) async fn client(
    server: &Server,
    secrets: Arc<dyn Secrets>,
) -> Result<Option<AuthClient<reqwest::Client>>, String> {
    let Some(store) = store(server, secrets) else {
        return Ok(None);
    };
    if store.load().await.ok().flatten().is_none() {
        return Ok(None);
    }
    let mut m = manager(server, store).await?;
    match m.initialize_from_store().await {
        Ok(true) => Ok(Some(AuthClient::new(reqwest::Client::new(), m))),
        Ok(false) => Ok(None),
        Err(e) => Err(format!("couldn't use the saved sign-in: {e}")),
    }
}

pub fn login_hint(server: &Server) -> String {
    let also = if server.desktop.is_some() {
        " (Lumo Code doesn't use Lumo Desktop's sign-in)"
    } else {
        ""
    };
    format!(
        "it needs you to sign in{also}: use /mcp, or run `owl mcp login {}`",
        server.name
    )
}

pub fn signed_in(server: &Server, secrets: &dyn Secrets) -> bool {
    secret_name(server).is_some_and(|n| secrets.get(&n).ok().flatten().is_some())
}

pub fn logout(server: &Server, secrets: &dyn Secrets) -> Result<bool, String> {
    let Some(name) = secret_name(server) else {
        return Ok(false);
    };
    let had = secrets.get(&name)?.is_some();
    secrets.delete(&name)?;
    Ok(had)
}

/// Makes Lumo Code the app the system opens `scheme://` links with, for a sign-in whose client
/// was registered with an app's URL; dropping what it returns hands them back.
pub type ClaimScheme = dyn Fn(&str) -> Result<Box<dyn Send>, String> + Send + Sync;

/// Sign in in the browser: `open` is given the sign-in page's address. Waits for the browser
/// to come back to a local address, or to an app's URL `claim` makes Lumo Code open, then
/// keeps the tokens.
pub async fn login(
    server: &Server,
    secrets: Arc<dyn Secrets>,
    claim: &ClaimScheme,
    open: impl FnOnce(&str),
) -> Result<(), String> {
    let Some(name) = secret_name(server) else {
        return Err(format!(
            "`{}` is a local server; it doesn't sign in",
            server.name
        ));
    };
    let (scopes, client_id, params, port, app_redirect) = match &server.transport {
        Transport::Http {
            auth:
                Auth::Oauth {
                    scopes,
                    client_id,
                    authorize_params,
                    redirect_port,
                    redirect_uri,
                    ..
                },
            ..
        } => (
            scopes.clone(),
            client_id.clone(),
            authorize_params.clone(),
            *redirect_port,
            redirect_uri.clone(),
        ),
        Transport::Http {
            auth: Auth::Token { .. } | Auth::Headers { .. },
            ..
        } => {
            return Err(format!(
                "`{}` uses a token set up in Lumo Desktop, not a sign-in",
                server.name
            ));
        }
        _ => Default::default(),
    };
    let wanted = match app_redirect {
        Some(_) => 0,
        None => callback_port(server.desktop.as_ref(), client_id.as_deref(), port),
    };
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", wanted))
        .await
        .map_err(|e| match wanted {
            0 => format!("couldn't listen for the browser: {e}"),
            _ => format!(
                "couldn't listen for the browser on port {wanted}, which the sign-in for `{}` \
                 needs ({e}); if Lumo Desktop is signing in to something, let it finish and try \
                 again",
                server.name
            ),
        })?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let redirect = app_redirect
        .clone()
        .unwrap_or_else(|| format!("http://127.0.0.1:{port}/callback"));

    let store = Store {
        secrets,
        name,
        scoped: scoped(server),
    };
    let mut m = manager(server, store).await?;
    let scope_refs: Vec<&str> = scopes.iter().map(String::as_str).collect();
    match client_id {
        Some(id) => m
            .configure_client(
                OAuthClientConfig::new(id, redirect.clone()).with_scopes(scopes.clone()),
            )
            .map_err(|e| format!("couldn't set up sign-in: {e}"))?,
        None => {
            m.register_client("Lumo Code", &redirect, &scope_refs)
                .await
                .map_err(|e| {
                    format!("the server doesn't let Lumo Code register for sign-in ({e}); give a clientId in mcp.json")
                })?;
        }
    }
    let mut url = m
        .get_authorization_url(&scope_refs)
        .await
        .map_err(|e| format!("couldn't start sign-in: {e}"))?;
    if !params.is_empty()
        && let Ok(mut u) = reqwest::Url::parse(&url)
    {
        u.query_pairs_mut().extend_pairs(params.iter());
        url = u.to_string();
    }
    let _claimed = match app_redirect.as_deref() {
        Some(r) => {
            let scheme =
                lumo_core::mcp::app_scheme(r).ok_or_else(|| format!("`{r}` isn't an app's URL"))?;
            let waiting = crate::app_link::Waiting::start(&url, port)?;
            let claimed = claim(scheme).map_err(|e| {
                format!(
                    "signing in to {} needs Lumo Code to open {scheme}:// links, but {e}",
                    server.display_name
                )
            })?;
            Some((waiting, claimed))
        }
        None => None,
    };
    open(&url);

    let back = tokio::time::timeout(LOGIN_TIMEOUT, callback(&listener, &server.display_name))
        .await
        .map_err(|_| "no answer from the browser within 5 minutes".to_string())??;
    m.exchange_code_for_token_with_issuer(&back.code, &back.state, back.issuer.as_deref())
        .await
        .map_err(|e| format!("sign-in failed: {e}"))?;
    Ok(())
}

struct Callback {
    code: String,
    state: String,
    issuer: Option<String>,
}

const PAGE: &str = include_str!("callback.html");
use lumo_core::CAT;

/// The page the browser lands on after signing in to `server`.
fn page(server: &str, outcome: Result<(), &str>) -> String {
    let server = escape(server);
    let (state, title, heading, body) = match outcome {
        Ok(()) => (
            "ok",
            "Signed in",
            format!("Signed in to <em>{server}</em>"),
            "<p>Lumo Code has what it needs and is finishing up in the terminal.</p>".to_string(),
        ),
        Err(why) => (
            "err",
            "Sign-in failed",
            format!("Couldn't sign in to <em>{server}</em>"),
            format!(
                "<p>The server said:</p><p class=\"why\">{}</p><p>Try again with <kbd>lumo mcp login {server}</kbd>.</p>",
                escape(why)
            ),
        ),
    };
    PAGE.replace("{{STATE}}", state)
        .replace("{{TITLE}}", title)
        .replace("{{HEADING}}", &heading)
        .replace("{{BODY}}", &body)
        .replace("{{CAT}}", CAT)
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

async fn callback(listener: &tokio::net::TcpListener, server: &str) -> Result<Callback, String> {
    loop {
        let (mut sock, _) = listener.accept().await.map_err(|e| e.to_string())?;
        let mut buf = vec![0u8; 16 * 1024];
        let n = sock.read(&mut buf).await.unwrap_or(0);
        let head = String::from_utf8_lossy(&buf[..n]);
        let target = head
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .unwrap_or("");
        let Ok(url) = reqwest::Url::parse(&format!("http://127.0.0.1{target}")) else {
            continue;
        };
        if url.path() != "/callback" {
            let _ = sock
                .write_all(
                    b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                )
                .await;
            continue;
        }
        let q = |k: &str| {
            url.query_pairs()
                .find(|(n, _)| n == k)
                .map(|(_, v)| v.into_owned())
        };
        let (result, body) = match (q("code"), q("state"), q("error")) {
            (_, _, Some(err)) => {
                let why = q("error_description").unwrap_or(err);
                let body = page(server, Err(&why));
                (Err(format!("sign-in was refused: {why}")), body)
            }
            (Some(code), Some(state), None) => (
                Ok(Callback {
                    code,
                    state,
                    issuer: q("iss"),
                }),
                page(server, Ok(())),
            ),
            _ => continue,
        };
        let _ = sock
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await;
        return result;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desktop() -> DesktopRef {
        DesktopRef {
            user_id: "u".into(),
            id: "slack".into(),
            binding: String::new(),
        }
    }

    #[test]
    fn desktops_client_signs_in_on_desktops_redirect() {
        assert_eq!(
            callback_port(Some(&desktop()), Some("3465148148.1"), None),
            DESKTOP_REDIRECT_PORT
        );
        assert_eq!(callback_port(None, Some("3465148148.1"), Some(9876)), 9876);
    }

    #[test]
    fn own_or_registered_clients_take_any_free_port() {
        // Registered by Lumo Code (no client id), or a client id from Lumo Code's own mcp.json.
        assert_eq!(callback_port(Some(&desktop()), None, None), 0);
        assert_eq!(callback_port(None, None, None), 0);
        assert_eq!(callback_port(None, Some("mine"), None), 0);
    }

    fn desktop_server() -> Server {
        Server {
            name: "slack".into(),
            display_name: "Slack".into(),
            origin: lumo_core::mcp::Origin::Desktop,
            source: "mcp_servers.json".into(),
            transport: Transport::Http {
                url: "https://mcp.slack.com/mcp".into(),
                headers: Default::default(),
                auth: Auth::Oauth {
                    scopes: vec![],
                    client_id: None,
                    resource: None,
                    authorize_params: Default::default(),
                    redirect_port: None,
                    redirect_uri: None,
                },
            },
            desktop: Some(desktop()),
            tools: Default::default(),
        }
    }

    /// Lumo Code's own secrets; reading one of Lumo Desktop's fails the test.
    #[derive(Default)]
    struct OwnOnly(crate::MemorySecrets);

    impl Secrets for OwnOnly {
        fn get(&self, name: &str) -> Result<Option<String>, String> {
            self.0.get(name)
        }
        fn set(&self, name: &str, value: &str) -> Result<(), String> {
            self.0.set(name, value)
        }
        fn delete(&self, name: &str) -> Result<(), String> {
            self.0.delete(name)
        }
        fn desktop(&self, account: &str) -> Result<Option<String>, String> {
            panic!("read Lumo Desktop's keychain item {account}")
        }
    }

    const SIGN_IN: &str =
        r#"{"client_id":"c","token_response":{"access_token":"a","token_type":"bearer"}}"#;

    #[tokio::test]
    async fn own_sign_in_leaves_desktops_keychain_alone() {
        let server = desktop_server();
        let secrets = Arc::new(OwnOnly::default());
        secrets
            .set(&secret_name(&server).unwrap(), SIGN_IN)
            .unwrap();
        let store = store(&server, secrets).unwrap();
        assert!(store.load().await.unwrap().is_some());
    }

    #[tokio::test]
    async fn without_own_sign_in_desktops_isnt_read_either() {
        let store = store(&desktop_server(), Arc::new(OwnOnly::default())).unwrap();
        assert!(store.load().await.unwrap().is_none());
    }
}
