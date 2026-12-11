//! One MCP server connection: starting it (or reaching it), listing its tools, calling them.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use lumo_core::mcp::{Auth, Server, Transport};
use process_wrap::tokio::CommandWrap;
use reqwest::header::{AUTHORIZATION, HeaderName, HeaderValue};
use rmcp::model::{CallToolRequestParams, ClientCapabilities, ClientInfo, Implementation};
use rmcp::service::RunningService;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::transport::{StreamableHttpClientTransport, TokioChildProcess};
use rmcp::{RoleClient, ServiceError, ServiceExt};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::{Options, cache, desktop, oauth};

type Service = RunningService<RoleClient, ClientInfo>;

/// Drops every tool whose `name` appears more than once. Calls and allow rules go by name, so
/// with two definitions the model reads one and the server picks which one runs.
pub(crate) fn without_repeated_names<T>(tools: Vec<T>, name: impl Fn(&T) -> String) -> Vec<T> {
    let mut counts = std::collections::HashMap::<String, usize>::new();
    for t in &tools {
        *counts.entry(name(t)).or_default() += 1;
    }
    tools
        .into_iter()
        .filter(|t| counts[&name(t)] == 1)
        .collect()
}

/// What a server offers, as last seen (and cached).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Listing {
    pub tools: Vec<RemoteTool>,
    pub instructions: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemoteTool {
    pub name: String,
    pub title: Option<String>,
    pub description: String,
    pub input_schema: Value,
    pub read_only: bool,
    /// Whether it reaches outside the server (the web, other people's content). The spec's
    /// default when a server doesn't say is yes.
    #[serde(default = "yes")]
    pub open_world: bool,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    Connected,
    /// Tools known from the cache; not connected (yet).
    Cached,
    NotConnected,
    Failed(String),
}

/// Why a server couldn't be used, in Lumo Code's own words: unlike the error's text, which can
/// come from the server, this is safe to put in the system prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    /// It wants the user to sign in.
    NeedsLogin,
    /// It didn't answer in time.
    NoAnswer,
    /// It didn't start, or the connection failed some other way.
    Failed,
}

#[derive(Debug, Clone)]
pub enum Error {
    /// The server wants a sign-in.
    NeedsLogin(String),
    Failed(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NeedsLogin(m) | Error::Failed(m) => f.write_str(m),
        }
    }
}

pub struct Connection {
    pub server: Server,
    opts: Arc<Options>,
    service: tokio::sync::Mutex<Option<Service>>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    listing: Option<Listing>,
    cached: bool,
    error: Option<String>,
    problem: Option<Problem>,
}

impl Connection {
    pub fn new(server: Server, opts: Arc<Options>) -> Self {
        Self {
            server,
            opts,
            service: Default::default(),
            state: Default::default(),
        }
    }

    pub fn label(&self) -> String {
        format!("MCP server `{}`", self.server.name)
    }

    pub fn listing(&self) -> Option<Listing> {
        self.state.lock().unwrap().listing.clone()
    }

    /// Why the last attempt to connect failed, if it did.
    pub fn problem(&self) -> Option<Problem> {
        self.state.lock().unwrap().problem
    }

    pub fn status(&self) -> Status {
        let s = self.state.lock().unwrap();
        if let Some(e) = &s.error {
            Status::Failed(e.clone())
        } else if s.listing.is_none() {
            Status::NotConnected
        } else if s.cached {
            Status::Cached
        } else {
            Status::Connected
        }
    }

    /// Use the cached tool list, if there is one for these exact settings.
    pub fn load_cache(&self) -> bool {
        match cache::load(&self.opts.home, &self.server) {
            Some(l) => {
                let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
                s.listing = Some(l);
                s.cached = true;
                true
            }
            None => false,
        }
    }

    /// Connect if not connected, and refresh the tool list.
    pub async fn connect(&self) -> Result<(), Error> {
        let mut guard = self.service.lock().await;
        if guard.as_ref().is_some_and(|s| !s.is_closed()) {
            return Ok(());
        }
        let result = tokio::time::timeout(self.opts.connect_timeout, self.start()).await;
        let (result, timed_out) = match result {
            Ok(r) => (r, false),
            Err(_) => (
                Err(Error::Failed(format!(
                    "no answer within {}s",
                    self.opts.connect_timeout.as_secs()
                ))),
                true,
            ),
        };
        match result {
            Ok((service, listing)) => {
                cache::save(&self.opts.home, &self.server, &listing);
                let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
                s.listing = Some(listing);
                s.cached = false;
                s.error = None;
                s.problem = None;
                *guard = Some(service);
                Ok(())
            }
            Err(e) => {
                let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
                s.error = Some(e.to_string());
                s.problem = Some(match &e {
                    Error::NeedsLogin(_) => Problem::NeedsLogin,
                    Error::Failed(_) if timed_out => Problem::NoAnswer,
                    Error::Failed(_) => Problem::Failed,
                });
                Err(e)
            }
        }
    }

    pub async fn disconnect(&self) {
        if let Some(s) = self.service.lock().await.take() {
            let _ = s.cancel().await;
        }
    }

    /// Call a tool; the result is the protocol's `CallToolResult` as JSON.
    pub async fn call(
        &self,
        tool: &str,
        args: Value,
        cancel: &CancellationToken,
    ) -> Result<Value, String> {
        self.connect().await.map_err(|e| e.to_string())?;
        let peer = match self.service.lock().await.as_ref() {
            Some(s) => s.peer().clone(),
            None => return Err("not connected".into()),
        };
        let mut params = CallToolRequestParams::new(tool.to_string());
        match args {
            Value::Object(o) => params = params.with_arguments(o),
            Value::Null => {}
            other => return Err(format!("arguments must be an object, not {other}")),
        }
        let r = tokio::select! {
            r = tokio::time::timeout(self.opts.call_timeout, peer.call_tool(params)) => r,
            _ = cancel.cancelled() => return Err("interrupted".into()),
        };
        match r {
            Err(_) => Err(format!(
                "no answer within {}s",
                self.opts.call_timeout.as_secs()
            )),
            Ok(Ok(result)) => serde_json::to_value(result).map_err(|e| e.to_string()),
            Ok(Err(e)) => {
                if matches!(
                    e,
                    ServiceError::TransportClosed | ServiceError::TransportSend(_)
                ) {
                    self.service.lock().await.take();
                }
                Err(e.to_string())
            }
        }
    }

    async fn start(&self) -> Result<(Service, Listing), Error> {
        let fail = |what: &str, e: &dyn std::fmt::Display| Error::Failed(format!("{what}: {e}"));
        let service = match &self.server.transport {
            Transport::Stdio { .. } => {
                let transport = self.stdio()?;
                client_info()
                    .serve(transport)
                    .await
                    .map_err(|e| fail("didn't start", &e))?
            }
            Transport::Http { url, headers, auth } => {
                let headers = self.with_secrets(headers)?;
                let mut map = header_map(&headers)?;
                map.extend(desktop::http_headers(
                    &self.server,
                    auth,
                    &*self.opts.secrets,
                )?);
                let config =
                    StreamableHttpClientTransportConfig::with_uri(url.clone()).custom_headers(map);
                let signed_in = match auth {
                    Auth::Token { .. } | Auth::Headers { .. } => None,
                    _ => oauth::client(&self.server, self.opts.secrets.clone())
                        .await
                        .map_err(Error::Failed)?,
                };
                let served = match signed_in {
                    Some(client) => {
                        client_info()
                            .serve(StreamableHttpClientTransport::with_client(client, config))
                            .await
                    }
                    None => {
                        client_info()
                            .serve(StreamableHttpClientTransport::from_config(config))
                            .await
                    }
                };
                served.map_err(|e| {
                    if wants_login(&e) {
                        Error::NeedsLogin(oauth::login_hint(&self.server))
                    } else {
                        fail("couldn't connect", &tidy(&e.to_string()))
                    }
                })?
            }
        };
        let instructions = service.peer_info().and_then(|i| i.instructions.clone());
        let tools = service
            .list_all_tools()
            .await
            .map_err(|e| fail("couldn't list its tools", &e))?
            .into_iter()
            .map(|t| RemoteTool {
                input_schema: t.schema_as_json_value(),
                title: t
                    .title
                    .clone()
                    .or_else(|| t.annotations.as_ref().and_then(|a| a.title.clone())),
                read_only: t
                    .annotations
                    .as_ref()
                    .and_then(|a| a.read_only_hint)
                    .unwrap_or(false),
                open_world: t
                    .annotations
                    .as_ref()
                    .and_then(|a| a.open_world_hint)
                    .unwrap_or(true),
                description: t.description.map(|d| d.to_string()).unwrap_or_default(),
                name: t.name.to_string(),
            })
            .collect();
        let tools = without_repeated_names(tools, |t| t.name.clone());
        Ok((
            service,
            Listing {
                tools,
                instructions,
            },
        ))
    }

    fn stdio(&self) -> Result<TokioChildProcess, Error> {
        let Transport::Stdio {
            command,
            args,
            env,
            cwd,
            ..
        } = &self.server.transport
        else {
            unreachable!()
        };
        let env = desktop::stdio_env(&self.server, &self.with_secrets(env)?, &*self.opts.secrets)?;
        let program: std::path::PathBuf = match command.as_str() {
            // The running Lumo Code, for servers it serves itself (`lumo mcp serve`).
            "lumo" => std::env::current_exe().unwrap_or_else(|_| command.into()),
            _ => command.into(),
        };
        let workdir = match cwd {
            Some(c) if c.is_absolute() => c.clone(),
            Some(c) => self.opts.root.join(c),
            None => self.opts.root.clone(),
        };
        let spawn = |program: &std::path::Path| {
            let mut plain = tokio::process::Command::new(program);
            plain.args(args);
            // Owl: inside the OS sandbox when the user put MCP servers in it.
            let mut cmd = lumo_tools::sandbox::confine_part(
                lumo_tools::sandbox::Part::Mcp,
                plain,
                &self.opts.root,
                &workdir,
            )
            .map_err(std::io::Error::other)?;
            cmd.env_clear()
                .envs(crate::child_env::inherited_env(std::env::vars_os()))
                .envs(&env)
                .env("LUMO_CODE", "1")
                .env("OWL_CODE", "1")
                .current_dir(&workdir);
            let mut cmd = CommandWrap::from(cmd);
            #[cfg(unix)]
            cmd.wrap(process_wrap::tokio::ProcessGroup::leader());
            #[cfg(windows)]
            cmd.wrap(process_wrap::tokio::JobObject);
            TokioChildProcess::builder(cmd)
                .stderr(self.log_file())
                .spawn()
        };
        let result = spawn(&program);
        // Only for names `Command` doesn't find, so whatever started before still starts the same.
        #[cfg(windows)]
        let result = match result {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let found = find_program(command, |k| {
                    // The last match, as `Command` keeps the last of `PATH` and `Path`.
                    env.iter()
                        .rev()
                        .find(|(name, _)| name.eq_ignore_ascii_case(k))
                        .map(|(_, v)| v.into())
                        .or_else(|| std::env::var_os(k))
                });
                if found == program {
                    Err(e)
                } else {
                    spawn(&found)
                }
            }
            r => r,
        };
        let (transport, _) =
            result.map_err(|e| Error::Failed(format!("couldn't run `{command}`: {e}")))?;
        Ok(transport)
    }

    /// `values` with their `${secret:KEY}` placeholders filled in from Lumo Code's keychain, if
    /// they were saved for the destination the config now names ([`crate::bound`]).
    fn with_secrets(
        &self,
        values: &std::collections::BTreeMap<String, String>,
    ) -> Result<std::collections::BTreeMap<String, String>, Error> {
        values
            .iter()
            .map(|(k, v)| {
                let mut out = v.clone();
                for key in lumo_core::mcp::secret_keys(v) {
                    let secret = crate::bound::release(&*self.opts.secrets, &self.server, key)?;
                    out = out.replace(&format!("${{secret:{key}}}"), &secret);
                }
                Ok((k.clone(), out))
            })
            .collect()
    }

    /// Where a local server's stderr goes: never the terminal, which the TUI owns.
    fn log_file(&self) -> std::process::Stdio {
        let dir = self.opts.home.join("mcp/logs");
        let _ = std::fs::create_dir_all(&dir);
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join(format!("{}.log", self.server.name)))
            .map(Into::into)
            .unwrap_or_else(|_| std::process::Stdio::null())
    }
}

/// rmcp's transport errors name its internal types; keep the reason.
/// Whether connecting failed because the server wants the user to sign in: rmcp's own error
/// for it anywhere in the chain, or a 401 it had no other word for. Never decided from text the
/// server wrote, such as a response body that happens to contain "401".
fn wants_login(e: &rmcp::service::ClientInitializeError) -> bool {
    use rmcp::service::ClientInitializeError;
    use rmcp::transport::auth::AuthError;
    use rmcp::transport::streamable_http_client::StreamableHttpError;
    // The transport's error isn't marked as this one's source, so the chain starts from it.
    let mut next: Option<&(dyn std::error::Error + 'static)> = match e {
        ClientInitializeError::TransportError { error, .. } => Some(error),
        e => Some(e),
    };
    while let Some(e) = next {
        if let Some(e) = e.downcast_ref::<StreamableHttpError<reqwest::Error>>() {
            match e {
                StreamableHttpError::AuthRequired(_)
                | StreamableHttpError::Auth(AuthError::AuthorizationRequired) => return true,
                StreamableHttpError::Client(e) => {
                    return e.status() == Some(reqwest::StatusCode::UNAUTHORIZED);
                }
                // A 401 without WWW-Authenticate: rmcp writes "HTTP {status}: {body}", so only
                // its own prefix is looked at, not the body after it.
                StreamableHttpError::UnexpectedServerResponse(text) => {
                    return text.starts_with("HTTP 401 ");
                }
                _ => return false,
            }
        }
        if let Some(AuthError::AuthorizationRequired) = e.downcast_ref::<AuthError>() {
            return true;
        }
        next = e.source();
    }
    false
}

fn tidy(text: &str) -> String {
    let reason = text.rsplit("error: ").next().unwrap_or(text);
    reason
        .trim_end_matches(", when send initialize request")
        .trim()
        .to_string()
}

fn client_info() -> ClientInfo {
    ClientInfo::new(
        ClientCapabilities::default(),
        Implementation::new("lumo-code", env!("CARGO_PKG_VERSION")),
    )
}

pub(crate) fn header(name: &str, value: &str) -> Result<(HeaderName, HeaderValue), Error> {
    let n = HeaderName::from_bytes(name.as_bytes())
        .map_err(|e| Error::Failed(format!("bad header name `{name}`: {e}")))?;
    let v = HeaderValue::from_str(value)
        .map_err(|e| Error::Failed(format!("bad value for header `{name}`: {e}")))?;
    Ok((n, v))
}

fn header_map(
    headers: &std::collections::BTreeMap<String, String>,
) -> Result<HashMap<HeaderName, HeaderValue>, Error> {
    headers
        .iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| header(k, v))
        .collect()
}

pub(crate) fn authorization(value: &str) -> Result<(HeaderName, HeaderValue), Error> {
    header(AUTHORIZATION.as_str(), value)
}

/// Where `command` is: each absolute `PATH` folder in order, each `PATHEXT` extension in order,
/// as `cmd.exe` searches, but only the extensions `Command` can start (`.com`, `.exe`, `.bat`,
/// `.cmd`), so a `.js` earlier on `PATH` doesn't hide an `.exe`. `Command` only tries
/// `<command>.exe`, but `npx` and other npm launchers are `.cmd` files. A name with a folder
/// or an extension, or one found nowhere, is left to `Command` as it is.
#[cfg(windows)]
fn find_program(
    command: &str,
    var: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> std::path::PathBuf {
    let name = std::path::Path::new(command);
    if command.contains(['/', '\\', ':']) || name.extension().is_some() {
        return name.into();
    }
    let exts = var("PATHEXT")
        .and_then(|v| v.into_string().ok())
        .unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".into());
    let dirs = var("PATH").unwrap_or_default();
    std::env::split_paths(&dirs)
        // A relative entry would search Lumo Code's current folder.
        .filter(|dir| dir.is_absolute())
        .flat_map(|dir| {
            exts.split(';')
                .filter(|ext| {
                    [".com", ".exe", ".bat", ".cmd"]
                        .iter()
                        .any(|ok| ext.eq_ignore_ascii_case(ok))
                })
                .map(move |ext| dir.join(format!("{command}{ext}")))
        })
        .find(|p| p.is_file())
        .unwrap_or_else(|| name.into())
}

#[cfg(all(test, windows))]
mod tests {
    use super::find_program;
    use std::ffi::OsString;
    use std::path::Path;

    fn find(command: &str, path: &str) -> std::path::PathBuf {
        find_with(command, path, ".exe;.cmd")
    }

    fn find_with(command: &str, path: &str, pathext: &str) -> std::path::PathBuf {
        find_program(command, |k| match k {
            "PATH" => Some(path.into()),
            "PATHEXT" => Some(OsString::from(pathext)),
            _ => None,
        })
    }

    #[test]
    fn skips_extensions_command_cant_start() {
        let d = tempfile::tempdir().unwrap();
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        for (dir, file) in [(&a, "x.js"), (&a, "x.vbs"), (&b, "x.exe")] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join(file), "").unwrap();
        }
        let path = format!("{};{}", a.display(), b.display());
        assert_eq!(find_with("x", &path, ".JS;.VBS;.EXE"), b.join("x.EXE"));
    }

    #[test]
    fn finds_the_first_folder_then_the_first_extension() {
        let d = tempfile::tempdir().unwrap();
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        for (dir, file) in [(&a, "x.cmd"), (&b, "x.exe"), (&b, "y.cmd"), (&b, "y.exe")] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join(file), "").unwrap();
        }
        let path = format!("{};{}", a.display(), b.display());
        assert_eq!(find("x", &path), a.join("x.cmd"), "earlier folder wins");
        assert_eq!(find("y", &path), b.join("y.exe"), "PATHEXT order");
    }

    #[test]
    fn leaves_other_names_alone() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("x.cmd"), "").unwrap();
        let path = d.path().display().to_string();
        assert_eq!(find("x.cmd", &path), Path::new("x.cmd"), "has an extension");
        assert_eq!(
            find(r"tools\x", &path),
            Path::new(r"tools\x"),
            "has a folder"
        );
        assert_eq!(
            find("missing", &path),
            Path::new("missing"),
            "found nowhere"
        );
    }

    #[test]
    fn skips_relative_path_folders() {
        // Unit tests run in the crate folder, so this relative entry does hold an `x.cmd`.
        let d = tempfile::tempdir_in(".").unwrap();
        std::fs::write(d.path().join("x.cmd"), "").unwrap();
        let rel = d.path().file_name().unwrap().to_str().unwrap();
        assert!(Path::new(rel).join("x.cmd").is_file());
        assert_eq!(find("x", rel), Path::new("x"));
    }
}
