//! A small Proton API client: JSON in and out, the `Code` envelope, and token refresh on 401.
//!
//! Refresh follows Proton's rules for `POST /auth/refresh`:
//! - It is single-flight per session, across every [`Api`] in the process: a refresh takes the
//!   session's gate for writing, so requests wait for it, and a 401 for an access token that has
//!   already been replaced is just retried with the new one. Two refreshes at once would rotate the
//!   secrets twice and leave one of them dead.
//! - Both new secrets are kept (and saved, with a [`TokenStore`]). Until the new access token is
//!   used the old pair stays valid, so a lost response is safe to retry.
//! - 400 and 422 end the session: it is marked ended and later 401s fail at once with
//!   [`SessionEnded`] instead of asking again. The caller has to sign the user out.
//! - 409 is retried, 429 waits `retry-after`, and 5xx (and anything unexpected) holds refresh for a
//!   while and keeps the tokens, so a struggling API isn't hammered and nobody is signed out.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use lumo_account::transport::{self, Request, Response, Transport, TransportError};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Take a lock even if a thread panicked while holding it: what it guards (tokens, refresh
/// state) is replaced whole, never left half-written, so it's still good to use.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tokens {
    pub uid: String,
    pub access_token: String,
    pub refresh_token: String,
}

/// A non-success response. `code` is Proton's own error code, when the body had one.
#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: u16,
    pub code: Option<i64>,
    pub message: String,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} (HTTP {}", self.message, self.status)?;
        if let Some(c) = self.code {
            write!(f, ", code {c}")?;
        }
        f.write_str(")")
    }
}

impl std::error::Error for ApiError {}

/// The session can't be refreshed any more (refresh answered 400 or 422): the user has to sign in
/// again. Callers should forget the saved credentials when they see it (see [`session_ended`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionEnded {
    pub status: u16,
}

impl std::fmt::Display for SessionEnded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "your Proton session has ended (HTTP {}); run `owl login` to sign in again",
            self.status
        )
    }
}

impl std::error::Error for SessionEnded {}

/// Whether `e`, or anything it wraps, is [`SessionEnded`].
pub fn session_ended(e: &anyhow::Error) -> bool {
    e.downcast_ref::<SessionEnded>().is_some()
        || e.chain()
            .any(|c| c.downcast_ref::<SessionEnded>().is_some())
}

/// Where a session's tokens are kept between runs, so a refresh is saved as soon as it happens,
/// and a refresh another process did can be picked up instead of ending the session.
pub trait TokenStore: Send + Sync {
    fn load(&self) -> Option<Tokens>;
    fn save(&self, tokens: &Tokens) -> Result<()>;
}

/// How long refresh is held after the API failed it for a passing reason.
const HOLD: Duration = Duration::from_secs(30);
/// Attempts at one refresh, for 409 and 429.
const REFRESH_ATTEMPTS: u32 = 3;
/// The longest `retry-after` waited out in place; longer ones hold refresh instead.
const MAX_JAIL_WAIT: Duration = Duration::from_secs(60);

#[derive(Default)]
struct State {
    ended: Option<SessionEnded>,
    held: Option<(Instant, String)>,
}

/// One Proton session, shared by every [`Api`] in the process that has its UID.
struct Session {
    tokens: Mutex<Option<Tokens>>,
    /// Read for each request, written for the length of a refresh.
    gate: tokio::sync::RwLock<()>,
    state: Mutex<State>,
    store: Mutex<Option<Arc<dyn TokenStore>>>,
}

impl Session {
    fn new(tokens: Option<Tokens>) -> Arc<Self> {
        Arc::new(Self {
            tokens: Mutex::new(tokens),
            gate: tokio::sync::RwLock::new(()),
            state: Mutex::default(),
            store: Mutex::new(None),
        })
    }

    fn store(&self) -> Option<Arc<dyn TokenStore>> {
        lock(&self.store).clone()
    }
}

type Registry = Mutex<HashMap<(String, String), Weak<Session>>>;
static SESSIONS: LazyLock<Registry> = LazyLock::new(Mutex::default);

/// The process's session for `tokens.uid` on `base`, made from `tokens` if there is none yet.
/// A live one wins over `tokens`: it has every refresh done in this process.
fn shared_session(base: &str, tokens: Tokens) -> Arc<Session> {
    let mut all = lock(&SESSIONS);
    all.retain(|_, s| s.strong_count() > 0);
    let key = (base.to_string(), tokens.uid.clone());
    if let Some(s) = all.get(&key).and_then(Weak::upgrade) {
        return s;
    }
    let s = Session::new(Some(tokens));
    all.insert(key, Arc::downgrade(&s));
    s
}

enum Refreshed {
    Renewed(Tokens),
    Ended(u16),
    Conflict,
    Jailed(Duration),
    Failed(u16, String),
}

pub struct Api {
    http: reqwest::Client,
    base: String,
    app_version: String,
    session: Arc<Session>,
    /// The tokens this `Api` was made with, to tell whether a refresh replaced them.
    initial: Option<Tokens>,
}

impl Api {
    pub fn new(base: &str, client_id: &str) -> Self {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(30))
            .timeout(Duration::from_secs(60))
            .user_agent(concat!("lumo-code/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("reqwest client");
        Self {
            http,
            base: base.trim_end_matches('/').to_string(),
            app_version: format!("{client_id}@{}", crate::app_version()),
            session: Session::new(None),
            initial: None,
        }
    }

    /// Use the session `tokens` belong to. Every `Api` for the same session in this process shares
    /// its tokens and refreshes, so a refresh by one can't leave another holding dead secrets.
    pub fn with_tokens(mut self, tokens: Tokens) -> Self {
        self.session = shared_session(&self.base, tokens.clone());
        self.initial = Some(tokens);
        self
    }

    /// Save refreshed tokens to `store` as soon as they arrive (for every `Api` on this session).
    pub fn with_store(self, store: Arc<dyn TokenStore>) -> Self {
        *lock(&self.session.store) = Some(store);
        self
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    pub fn app_version(&self) -> &str {
        &self.app_version
    }

    pub fn tokens(&self) -> Option<Tokens> {
        lock(&self.session.tokens).clone()
    }

    /// Whether a refresh replaced the tokens this `Api` was made with, which the caller should
    /// then save.
    pub fn refreshed(&self) -> bool {
        self.initial.is_some() && self.tokens() != self.initial
    }

    pub async fn get(&self, path: &str) -> Result<Value> {
        self.send(Method::GET, path, None).await
    }

    pub async fn post(&self, path: &str, body: &Value) -> Result<Value> {
        self.send(Method::POST, path, Some(body)).await
    }

    pub async fn delete(&self, path: &str) -> Result<Value> {
        self.send(Method::DELETE, path, None).await
    }

    /// A GET that never refreshes the tokens, even on 401. Refresh tokens are single-use, so a
    /// background client that shares the account with another one (telemetry next to the session
    /// syncer) must leave refreshing to that one.
    pub async fn get_once(&self, path: &str) -> Result<Value> {
        self.once(Method::GET, path, None).await.0
    }

    /// A POST that never refreshes the tokens; see [`Api::get_once`].
    pub async fn post_once(&self, path: &str, body: &Value) -> Result<Value> {
        self.once(Method::POST, path, Some(body)).await.0
    }

    async fn send(&self, method: Method, path: &str, body: Option<&Value>) -> Result<Value> {
        let (result, used) = self.once(method.clone(), path, body).await;
        match (result, used) {
            // Only the status says the access token expired, never the text or the body code.
            (Err(e), Some(used))
                if e.downcast_ref::<ApiError>()
                    .is_some_and(|a| a.status == 401) =>
            {
                self.renew(&used.access_token)
                    .await
                    .context("couldn't renew the Proton session")?;
                self.once(method, path, body).await.0
            }
            (other, _) => other,
        }
    }

    /// The tokens to send now: waits while a refresh is under way.
    async fn current(&self) -> Option<Tokens> {
        let _wait_for_refresh = self.session.gate.read().await;
        self.tokens()
    }

    fn request(
        &self,
        method: Method,
        url: impl reqwest::IntoUrl,
        tokens: Option<&Tokens>,
    ) -> reqwest::RequestBuilder {
        let req = self
            .http
            .request(method, url)
            .header("x-pm-appversion", &self.app_version)
            .header("Accept", "application/vnd.protonmail.v1+json");
        match tokens {
            Some(t) => req.header("x-pm-uid", &t.uid).bearer_auth(&t.access_token),
            None => req,
        }
    }

    /// One request, and the tokens it went out with.
    async fn once(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> (Result<Value>, Option<Tokens>) {
        let tokens = self.current().await;
        let result = async {
            let url = format!("{}/{}", self.base, path.trim_start_matches('/'));
            let mut req = self.request(method.clone(), &url, tokens.as_ref());
            if let Some(b) = body {
                req = req.json(b);
            }
            let resp = req
                .send()
                .await
                .with_context(|| format!("{method} {url}"))?;
            let status = resp.status().as_u16();
            let text = resp.text().await.unwrap_or_default();
            let json: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            let code = json.get("Code").and_then(Value::as_i64);
            if (200..300).contains(&status) && code.is_none_or(|c| c == 1000 || c == 1001) {
                return Ok(json);
            }
            let message = json
                .get("Error")
                .and_then(Value::as_str)
                .map(String::from)
                .unwrap_or_else(|| format!("{method} /{} failed", path.trim_start_matches('/')));
            Err(ApiError {
                status,
                code,
                message,
            }
            .into())
        }
        .await;
        (result, tokens)
    }

    /// Refresh the session now, e.g. before handing the access token to a client that can't.
    pub async fn refresh(&self) -> Result<()> {
        let stale = self.tokens().context("not signed in")?.access_token;
        self.renew(&stale).await
    }

    /// Replace `stale`, an access token the API turned down, unless that's already been done.
    async fn renew(&self, stale: &str) -> Result<()> {
        let session = &self.session;
        // Everyone else waits until this refresh is done.
        let _gate = session.gate.write().await;
        if let Some(ended) = lock(&session.state).ended {
            return Err(ended.into());
        }
        let current = self.tokens().context("not signed in")?;
        if current.access_token != stale {
            // Another request refreshed while this one waited.
            return Ok(());
        }
        if let Some((until, why)) = &lock(&session.state).held
            && Instant::now() < *until
        {
            anyhow::bail!("{why}");
        }
        let mut attempt = 0;
        loop {
            attempt += 1;
            // A network error leaves the old tokens valid (the new ones are only provisional
            // until used), so it is returned as is and the next 401 tries again.
            let hold = match self.post_refresh(&current).await? {
                Refreshed::Renewed(new) => {
                    *lock(&session.tokens) = Some(new.clone());
                    lock(&session.state).held = None;
                    if let Some(store) = session.store() {
                        // The tokens are good in memory either way; callers also save on
                        // `refreshed()`.
                        let _ = store.save(&new);
                    }
                    return Ok(());
                }
                Refreshed::Ended(status) => {
                    // Another process may have refreshed first and rotated our secrets out.
                    if let Some(saved) = session.store().and_then(|s| s.load())
                        && saved.uid == current.uid
                        && saved.refresh_token != current.refresh_token
                    {
                        *lock(&session.tokens) = Some(saved);
                        return Ok(());
                    }
                    let ended = SessionEnded { status };
                    lock(&session.state).ended = Some(ended);
                    return Err(ended.into());
                }
                Refreshed::Conflict if attempt < REFRESH_ATTEMPTS => continue,
                Refreshed::Conflict => (
                    HOLD,
                    "couldn't renew the Proton session (HTTP 409); try again shortly".to_string(),
                ),
                Refreshed::Jailed(wait) if attempt < REFRESH_ATTEMPTS && wait <= MAX_JAIL_WAIT => {
                    tokio::time::sleep(wait).await;
                    continue;
                }
                Refreshed::Jailed(wait) => (
                    wait,
                    format!(
                        "Proton is limiting requests from this machine; try again in {}s",
                        wait.as_secs()
                    ),
                ),
                Refreshed::Failed(status, why) => (
                    HOLD,
                    format!(
                        "Proton couldn't renew the session right now (HTTP {status}{}); \
                         try again shortly",
                        if why.is_empty() {
                            String::new()
                        } else {
                            format!(": {why}")
                        }
                    ),
                ),
            };
            let (wait, why) = hold;
            lock(&session.state).held = Some((Instant::now() + wait, why.clone()));
            anyhow::bail!("{why}");
        }
    }

    async fn post_refresh(&self, old: &Tokens) -> Result<Refreshed> {
        let url = format!("{}/auth/v4/refresh", self.base);
        // No access token: only the UID, so the API can find the session.
        let resp = self
            .http
            .post(&url)
            .header("x-pm-appversion", &self.app_version)
            .header("x-pm-uid", &old.uid)
            .json(&json!({
                "UID": old.uid,
                "ResponseType": "token",
                "GrantType": "refresh_token",
                "RefreshToken": old.refresh_token,
                "RedirectURI": "https://protonmail.com",
            }))
            .send()
            .await
            .context("POST /auth/v4/refresh")?;
        let status = resp.status().as_u16();
        let retry_after = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok());
        let json: Value = resp.json().await.unwrap_or(Value::Null);
        let field = |k: &str| json.get(k).and_then(Value::as_str).map(String::from);
        Ok(match status {
            200..=299 => match (field("AccessToken"), field("RefreshToken")) {
                (Some(access_token), Some(refresh_token)) => Refreshed::Renewed(Tokens {
                    uid: field("UID").unwrap_or_else(|| old.uid.clone()),
                    access_token,
                    refresh_token,
                }),
                _ => Refreshed::Failed(status, "no tokens in the answer".into()),
            },
            400 | 422 => Refreshed::Ended(status),
            409 => Refreshed::Conflict,
            429 => Refreshed::Jailed(Duration::from_secs(retry_after.unwrap_or(1).max(1))),
            _ => Refreshed::Failed(status, field("Error").unwrap_or_default()),
        })
    }

    async fn transport_once(&self, request: &Request) -> (Result<Response>, Option<Tokens>) {
        let tokens = self.current().await;
        let result = async {
            let mut url = reqwest::Url::parse(&format!(
                "{}/{}",
                self.base,
                request.path.trim_start_matches('/')
            ))?;
            if !request.query.is_empty() {
                url.query_pairs_mut().extend_pairs(&request.query);
            }
            let (method, req) = match &request.method {
                transport::Method::Get => {
                    (Method::GET, self.request(Method::GET, url, tokens.as_ref()))
                }
                transport::Method::Post(body) => (
                    Method::POST,
                    self.request(Method::POST, url, tokens.as_ref())
                        .header(reqwest::header::CONTENT_TYPE, "application/json")
                        .body(body.clone()),
                ),
            };
            let resp = req
                .send()
                .await
                .with_context(|| format!("{method} /{}", request.path.trim_start_matches('/')))?;
            Ok(Response {
                status: resp.status().as_u16(),
                body: resp.bytes().await?.to_vec(),
            })
        }
        .await;
        (result, tokens)
    }
}

/// For the Lumo key chain in `lumo-account`, which reads statuses and bodies itself.
impl Transport for Api {
    async fn send(&self, request: Request) -> std::result::Result<Response, TransportError> {
        let fail = |e: anyhow::Error| TransportError(format!("{e:#}"));
        let (response, used) = self.transport_once(&request).await;
        let response = response.map_err(fail)?;
        let Some(used) = used.filter(|_| response.status == 401) else {
            return Ok(response);
        };
        self.renew(&used.access_token).await.map_err(fail)?;
        self.transport_once(&request).await.0.map_err(fail)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::serve;

    #[tokio::test]
    async fn refreshes_once_on_401_and_retries() {
        let (base, log) = serve(|r| match r.path.as_str() {
            "/auth/v4/refresh" => (
                200,
                json!({"Code":1000,"UID":"u1","AccessToken":"new","RefreshToken":"r2"}),
            ),
            _ if r.head.contains("Bearer old") => (401, json!({"Code":401,"Error":"expired"})),
            _ => (200, json!({"Code":1000,"User":{"ID":"x"}})),
        })
        .await;
        let api = Api::new(&base, "cli-lumo").with_tokens(Tokens {
            uid: "u1".into(),
            access_token: "old".into(),
            refresh_token: "r1".into(),
        });
        let user = api.get("core/v4/users").await.unwrap();
        assert_eq!(user["User"]["ID"], "x");
        assert!(api.refreshed());
        assert_eq!(api.tokens().unwrap().access_token, "new");
        let seen = log.lock().unwrap();
        assert!(
            seen[0].head.contains("authorization: Bearer old"),
            "{}",
            seen[0].head
        );
        assert!(seen[0].head.contains("x-pm-uid: u1"));
        assert!(seen[0].head.contains("x-pm-appversion: cli-lumo@"));
        assert_eq!(
            (seen[1].method.as_str(), seen[1].path.as_str()),
            ("POST", "/auth/v4/refresh")
        );
        assert_eq!(seen[1].body["RefreshToken"], "r1");
        assert!(seen[2].head.contains("authorization: Bearer new"));
    }

    #[tokio::test]
    async fn surfaces_proton_error_codes() {
        let (base, _log) = serve(|_| (422, json!({"Code":2501,"Error":"Not found"}))).await;
        let err = Api::new(&base, "cli-lumo").get("x").await.unwrap_err();
        let api = err.downcast_ref::<ApiError>().unwrap();
        assert_eq!((api.status, api.code), (422, Some(2501)));
        assert_eq!(api.to_string(), "Not found (HTTP 422, code 2501)");
    }

    fn tokens(uid: &str) -> Tokens {
        Tokens {
            uid: uid.into(),
            access_token: "old".into(),
            refresh_token: "r1".into(),
        }
    }

    fn refreshes(log: &crate::testing::Log) -> usize {
        log.lock()
            .unwrap()
            .iter()
            .filter(|r| r.path == "/auth/v4/refresh")
            .count()
    }

    /// 400 and 422 end the session: one refresh, then later 401s fail at once without asking again.
    #[tokio::test]
    async fn a_refused_refresh_ends_the_session_and_is_not_repeated() {
        for status in [400, 422] {
            let (base, log) = serve(move |r| match r.path.as_str() {
                "/auth/v4/refresh" => (
                    status,
                    json!({"Code":10013,"Error":"Invalid refresh token"}),
                ),
                _ => (401, json!({"Code":401,"Error":"Invalid access token"})),
            })
            .await;
            let api = Api::new(&base, "cli-lumo").with_tokens(tokens("u1"));
            for _ in 0..5 {
                let err = api.get("core/v4/users").await.unwrap_err();
                assert!(session_ended(&err), "{err:#}");
            }
            let mut fresh = Api::new(&base, "cli-lumo").with_tokens(tokens("u1"));
            assert!(fresh.refresh().await.is_err_and(|e| session_ended(&e)));
            fresh = Api::new(&base, "cli-lumo").with_tokens(tokens("u1"));
            assert!(fresh.get("x").await.is_err_and(|e| session_ended(&e)));
            assert_eq!(refreshes(&log), 1, "HTTP {status}");
            assert_eq!(api.tokens(), Some(tokens("u1")), "tokens kept for logout");
        }
    }

    /// Concurrent 401s, even from different `Api`s on the same session, make one refresh.
    #[tokio::test]
    async fn refresh_is_single_flight_across_the_process() {
        let (base, log) = serve(|r| match r.path.as_str() {
            "/auth/v4/refresh" => {
                std::thread::sleep(Duration::from_millis(100));
                (
                    200,
                    json!({"Code":1000,"UID":"u2","AccessToken":"new","RefreshToken":"r2"}),
                )
            }
            _ if r.head.contains("Bearer old") => (401, json!({"Code":401})),
            _ => (200, json!({"Code":1000})),
        })
        .await;
        let a = Api::new(&base, "cli-lumo").with_tokens(tokens("u2"));
        let b = Api::new(&base, "cli-lumo").with_tokens(tokens("u2"));
        let (x, y, z) = tokio::join!(a.get("one"), b.get("two"), a.get("three"));
        x.unwrap();
        y.unwrap();
        z.unwrap();
        assert_eq!(refreshes(&log), 1);
        assert!(a.refreshed() && b.refreshed());
        assert_eq!(b.tokens().unwrap().refresh_token, "r2");
    }

    /// 409 is a race on the API's side: ask again.
    #[tokio::test]
    async fn a_conflict_is_retried() {
        let n = Arc::new(Mutex::new(0));
        let seen = n.clone();
        let (base, log) = serve(move |r| match r.path.as_str() {
            "/auth/v4/refresh" => {
                let mut n = seen.lock().unwrap();
                *n += 1;
                if *n == 1 {
                    (409, json!({"Code":409}))
                } else {
                    (
                        200,
                        json!({"Code":1000,"UID":"u3","AccessToken":"new","RefreshToken":"r2"}),
                    )
                }
            }
            _ if r.head.contains("Bearer old") => (401, json!({"Code":401})),
            _ => (200, json!({"Code":1000})),
        })
        .await;
        let api = Api::new(&base, "cli-lumo").with_tokens(tokens("u3"));
        api.get("x").await.unwrap();
        assert_eq!(refreshes(&log), 2);
    }

    /// 429 waits `retry-after` (a second without one) and asks again.
    #[tokio::test]
    async fn a_jailed_refresh_waits_and_retries() {
        let n = Arc::new(Mutex::new(0));
        let seen = n.clone();
        let (base, log) = serve(move |r| match r.path.as_str() {
            "/auth/v4/refresh" => {
                let mut n = seen.lock().unwrap();
                *n += 1;
                if *n == 1 {
                    (429, json!({"Code":2028}))
                } else {
                    (
                        200,
                        json!({"Code":1000,"UID":"u4","AccessToken":"new","RefreshToken":"r2"}),
                    )
                }
            }
            _ if r.head.contains("Bearer old") => (401, json!({"Code":401})),
            _ => (200, json!({"Code":1000})),
        })
        .await;
        let api = Api::new(&base, "cli-lumo").with_tokens(tokens("u4"));
        let started = Instant::now();
        api.get("x").await.unwrap();
        assert!(started.elapsed() >= Duration::from_secs(1));
        assert_eq!(refreshes(&log), 2);
    }

    /// 5xx keeps the session and holds refresh for a while instead of asking on every 401.
    #[tokio::test]
    async fn a_failing_api_holds_refresh_and_keeps_the_session() {
        let (base, log) = serve(|r| match r.path.as_str() {
            "/auth/v4/refresh" => (503, json!({"Code":503,"Error":"busy"})),
            _ => (401, json!({"Code":401})),
        })
        .await;
        let api = Api::new(&base, "cli-lumo").with_tokens(tokens("u5"));
        for _ in 0..3 {
            let err = api.get("x").await.unwrap_err();
            assert!(!session_ended(&err), "{err:#}");
            assert!(format!("{err:#}").contains("503"), "{err:#}");
        }
        assert_eq!(refreshes(&log), 1);
        assert_eq!(api.tokens(), Some(tokens("u5")));
    }

    struct Saved(Mutex<Option<Tokens>>);

    impl TokenStore for Saved {
        fn load(&self) -> Option<Tokens> {
            lock(&self.0).clone()
        }
        fn save(&self, t: &Tokens) -> Result<()> {
            *lock(&self.0) = Some(t.clone());
            Ok(())
        }
    }

    /// Another `lumo` refreshed first, so ours was rotated out: take its tokens, don't sign out.
    #[tokio::test]
    async fn a_refresh_by_another_process_is_picked_up() {
        let (base, log) = serve(|r| match r.path.as_str() {
            "/auth/v4/refresh" => (400, json!({"Code":10013})),
            _ if r.head.contains("Bearer old") => (401, json!({"Code":401})),
            _ => (200, json!({"Code":1000})),
        })
        .await;
        let store = Arc::new(Saved(Mutex::new(Some(Tokens {
            uid: "u6".into(),
            access_token: "theirs".into(),
            refresh_token: "r9".into(),
        }))));
        let api = Api::new(&base, "cli-lumo")
            .with_tokens(tokens("u6"))
            .with_store(store);
        api.get("x").await.unwrap();
        assert_eq!(api.tokens().unwrap().access_token, "theirs");
        assert_eq!(refreshes(&log), 1);
    }

    /// Both new secrets are saved the moment a refresh succeeds.
    #[tokio::test]
    async fn a_refresh_is_saved_at_once() {
        let (base, _log) = serve(|r| match r.path.as_str() {
            "/auth/v4/refresh" => (
                200,
                json!({"Code":1000,"UID":"u7","AccessToken":"new","RefreshToken":"r2"}),
            ),
            _ if r.head.contains("Bearer old") => (401, json!({"Code":401})),
            _ => (200, json!({"Code":1000})),
        })
        .await;
        let store = Arc::new(Saved(Mutex::new(None)));
        let api = Api::new(&base, "cli-lumo")
            .with_tokens(tokens("u7"))
            .with_store(store.clone());
        api.get("x").await.unwrap();
        let saved = store.load().unwrap();
        assert_eq!(
            (saved.access_token.as_str(), saved.refresh_token.as_str()),
            ("new", "r2")
        );
    }
}
