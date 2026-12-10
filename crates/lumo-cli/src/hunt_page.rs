//! The hunt's page: sources, incidents, what triage saw and concluded, a way to correct it, and
//! a setup wizard for `.lumo/hunt.json`. Served on 127.0.0.1 only. The page itself is static;
//! the data behind it needs the token from the link, sent in a header, so other websites open
//! in the browser can't read or change it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use lumo_core::hunt::{self, Config, Feedback, Severity, State, Status, Verdict};
use lumo_mcp::Mcp;
use lumo_tools::{Effect, Tool, ToolContext};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

const HTML: &str = include_str!("hunt_page/index.html");
const JS: &str = include_str!("hunt_page/app.js");
const PRESETS: &str = include_str!("hunt_page/presets.js");
const GUIDE: &str = include_str!("hunt_page/guide.js");
pub(crate) const CSS: &str = include_str!("hunt_page/app.css");
pub(crate) use lumo_core::CAT;
pub(crate) const MAX_HEAD: usize = 16 * 1024;
const MAX_BODY: usize = 256 * 1024;
const MAX_STEP_CHARS: usize = 4_000;
const MAX_TRY_CHARS: usize = 20_000;
const MAX_SECRET: usize = 4096;

/// A `${NAME}` the page may ask about or store.
fn secret_name(n: &str) -> bool {
    let mut chars = n.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        && n.len() <= 64
}
/// Verbs that start the names of tools that only read, e.g. `list_issues` or `queryLokiLogs`.
const READ_VERBS: &[&str] = &[
    "list", "get", "search", "query", "find", "fetch", "read", "describe", "show", "count",
    "lookup", "retrieve",
];

/// What the page can do besides show the hunt's files.
#[derive(Default, Clone)]
pub struct Hooks {
    /// The MCP servers, for the setup wizard.
    pub mcp: Option<Arc<Mcp>>,
    /// Told when hunt.json is saved, so the running hunt reloads it.
    pub reload: Option<Arc<Notify>>,
    /// Told when the page started a hunt, which a standalone page then hands over to.
    pub handoff: Option<Arc<Notify>>,
    /// A model to triage with, for the wizard's preview of what the hunt would find.
    pub triage: Option<Arc<crate::hunt::Triage>>,
    /// The running hunt, for polling or fixing now and for the fix agent's questions.
    pub desk: Option<Arc<crate::hunt_desk::Desk>>,
}

/// A running page. Dropping it stops it; [`Page::shutdown`] also stops the MCP servers it
/// started when the wizard connected one.
pub struct Page {
    pub url: String,
    root: PathBuf,
    task: tokio::task::JoinHandle<()>,
    started: Arc<tokio::sync::Mutex<Started>>,
}

/// MCP servers the page started itself. Once closed, a connect still running when the page
/// shut down stops what it starts rather than leaving it behind.
#[derive(Default)]
struct Started {
    list: Vec<Arc<Mcp>>,
    closed: bool,
}

impl Page {
    pub async fn shutdown(self) {
        let started = {
            let mut s = self.started.lock().await;
            s.closed = true;
            std::mem::take(&mut s.list)
        };
        drop(self);
        for m in started {
            m.shutdown().await;
        }
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        self.task.abort();
        if url(&self.root).as_deref() == Some(self.url.as_str()) {
            let _ = std::fs::remove_file(url_path(&self.root));
        }
    }
}

pub use hunt::page_url as url;
use hunt::page_url_path as url_path;

/// Write `text` readable by this user only: it holds the page's token.
pub fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    let mut o = std::fs::OpenOptions::new();
    o.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    std::io::Write::write_all(&mut o.open(path)?, text.as_bytes())
}

/// What to add to the page's URL, which ends in its token, to open it at `incident`.
pub fn incident_fragment(incident: Option<&str>) -> String {
    let Some(key) = incident else {
        return String::new();
    };
    let mut out = "&incident=".to_string();
    for b in key.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub async fn serve(root: PathBuf, port: u16, hooks: Hooks) -> Result<Page> {
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    let port = listener.local_addr()?.port();
    let token = hex::encode(rand::random::<[u8; 16]>());
    let url = format!("http://127.0.0.1:{port}/#token={token}");
    std::fs::create_dir_all(hunt::dir(&root))?;
    write_private(&url_path(&root), &url)?;
    let server = Arc::new(Server {
        root: root.clone(),
        token,
        hosts: [format!("127.0.0.1:{port}"), format!("localhost:{port}")],
        mcp: std::sync::RwLock::new(hooks.mcp.clone()),
        hooks,
        preview: Default::default(),
        connecting: Default::default(),
        started: Default::default(),
    });
    let started = server.started.clone();
    let task = tokio::spawn(async move {
        while let Ok((conn, _)) = listener.accept().await {
            let server = server.clone();
            tokio::spawn(async move {
                let _ = server.handle(conn).await;
            });
        }
    });
    Ok(Page {
        url,
        root,
        task,
        started,
    })
}

struct Server {
    root: PathBuf,
    token: String,
    hosts: [String; 2],
    hooks: Hooks,
    /// The MCP servers the wizard sees: the hooks' at first, then, once it connects one, a new
    /// set that has it.
    mcp: std::sync::RwLock<Option<Arc<Mcp>>>,
    /// The wizard's latest preview: each source's progress and, once triaged, what it found.
    preview: Arc<std::sync::Mutex<Value>>,
    /// Connecting a server from the wizard: what it's said so far, and how it ended.
    connecting: Arc<std::sync::Mutex<Value>>,
    /// MCP servers the page started itself, to shut down with it. The hooks' belong to whoever
    /// passed them in.
    started: Arc<tokio::sync::Mutex<Started>>,
}

pub(crate) struct Request {
    pub method: String,
    pub path: String,
    pub query: String,
    pub host: String,
    pub token: String,
    pub body: Vec<u8>,
}

pub(crate) struct Response {
    status: &'static str,
    kind: &'static str,
    body: Vec<u8>,
}

impl Response {
    pub(crate) fn json(status: &'static str, v: Value) -> Self {
        Self {
            status,
            kind: "application/json",
            body: v.to_string().into_bytes(),
        }
    }

    pub(crate) fn ok(v: Value) -> Self {
        Self::json("200 OK", v)
    }

    pub(crate) fn error(status: &'static str, message: &str) -> Self {
        Self::json(status, json!({ "error": message }))
    }

    pub(crate) fn bad(message: &str) -> Self {
        Self::error("400 Bad Request", message)
    }

    pub(crate) fn asset(kind: &'static str, text: &str) -> Self {
        Self {
            status: "200 OK",
            kind,
            body: text.as_bytes().to_vec(),
        }
    }
}

pub(crate) async fn read_request(conn: &mut TcpStream) -> Option<Request> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        if buf.len() > MAX_HEAD {
            return None;
        }
        let n = conn.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let (method, target) = (first.next()?.to_string(), first.next()?);
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let (mut host, mut token, mut length) = (String::new(), String::new(), 0usize);
    for line in lines {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        match k.trim().to_ascii_lowercase().as_str() {
            "host" => host = v.trim().to_string(),
            "x-lumo-token" => token = v.trim().to_string(),
            "content-length" => length = v.trim().parse().ok()?,
            _ => {}
        }
    }
    if length > MAX_BODY {
        return None;
    }
    let mut body = buf[head_end + 4..].to_vec();
    while body.len() < length {
        let n = conn.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(length);
    Some(Request {
        method,
        path: path.to_string(),
        query: query.to_string(),
        host,
        token,
        body,
    })
}

/// Compare without stopping at the first difference.
pub(crate) fn same(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0, |acc, (x, y)| acc | (x ^ y))
            == 0
}

fn query_param(query: &str, name: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == name).then(|| percent_decode(v))
    })
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let pair = bytes
            .get(i + 1..i + 3)
            .and_then(|p| std::str::from_utf8(p).ok());
        match (bytes[i], pair.and_then(|p| u8::from_str_radix(p, 16).ok())) {
            (b'%', Some(b)) => {
                out.push(b);
                i += 3;
                continue;
            }
            (b'+', _) => out.push(b' '),
            (b, _) => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn cut(s: &str, max: usize) -> String {
    let mut t: String = s.chars().take(max).collect();
    if t.len() < s.len() {
        t.push('…');
    }
    t
}

/// Whether the page may call `tool` to try it: the server says it only reads, or its name says so.
fn tryable(effect: Effect, remote_name: &str) -> bool {
    if effect == Effect::Read {
        return true;
    }
    let lower = remote_name.to_ascii_lowercase();
    READ_VERBS.iter().any(|v| {
        lower.starts_with(v)
            && remote_name[v.len()..]
                .chars()
                .next()
                .is_none_or(|c| c == '_' || c == '-' || c.is_ascii_uppercase())
    })
}

/// The `origin` remote, as host and path, for filling in repository arguments.
fn repo(root: &Path) -> Option<Value> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["remote", "get-url", "origin"])
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let url = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let rest = url.trim_end_matches('/').trim_end_matches(".git");
    let (host, path) = match rest.split_once("://") {
        Some((_, r)) => {
            let r = r.rsplit_once('@').map_or(r, |(_, r)| r);
            let (host, path) = r.split_once('/')?;
            (host.split(':').next()?, path)
        }
        None => {
            let r = rest.rsplit_once('@').map_or(rest, |(_, r)| r);
            r.split_once(':')?
        }
    };
    let (owner, name) = path.rsplit_once('/').unwrap_or(("", path));
    Some(json!({ "host": host, "path": path, "owner": owner, "name": name }))
}

/// Keys written first, in this order, so a saved hunt.json reads top to bottom.
const KEY_ORDER: &[&str] = &[
    "name",
    "kind",
    "server",
    "tool",
    "feed",
    "url",
    "interval",
    "notify",
    "model",
    "page",
    "instructions",
    "sources",
    "args",
    "alerts",
    "desktop",
    "slack",
    "email",
    "webhook",
    "to",
    "from",
    "smtp",
    "host",
    "port",
    "username",
    "password",
    "security",
    "discover",
    "evidence",
    "min_signals",
    "min_sources",
    "digest",
    "every",
];

/// hunt.json's text for `v`, as the page writes it.
pub(crate) fn config_text(v: &Value) -> String {
    let mut text = String::new();
    ordered_json(v, 0, None, &mut text);
    text.push('\n');
    text
}

/// `alerts.slack`'s keys, so a tool-based one reads server, tool, args.
const SLACK_ORDER: &[&str] = &["server", "tool", "args", "webhook"];

/// Pretty JSON with `KEY_ORDER`'s keys first and short lists of plain values on one line.
fn ordered_json(
    v: &Value,
    indent: usize,
    order: Option<&'static [&'static str]>,
    out: &mut String,
) {
    let pad = |n: usize| "  ".repeat(n);
    let order = order.unwrap_or(KEY_ORDER);
    match v {
        Value::Object(o) if !o.is_empty() => {
            let mut keys: Vec<&String> = o.keys().collect();
            keys.sort_by_key(|k| {
                (
                    order.iter().position(|x| x == k).unwrap_or(usize::MAX),
                    (*k).clone(),
                )
            });
            out.push_str("{\n");
            for (i, k) in keys.iter().enumerate() {
                out.push_str(&pad(indent + 1));
                out.push_str(&Value::String((*k).clone()).to_string());
                out.push_str(": ");
                let inner = (*k == "slack").then_some(SLACK_ORDER);
                ordered_json(&o[*k], indent + 1, inner, out);
                out.push_str(if i + 1 < keys.len() { ",\n" } else { "\n" });
            }
            out.push_str(&pad(indent));
            out.push('}');
        }
        Value::Array(a) if !a.is_empty() => {
            let line = v.to_string();
            if a.iter().all(|x| !x.is_object() && !x.is_array()) && line.len() <= 72 {
                out.push_str(&line);
                return;
            }
            out.push_str("[\n");
            for (i, x) in a.iter().enumerate() {
                out.push_str(&pad(indent + 1));
                ordered_json(x, indent + 1, None, out);
                out.push_str(if i + 1 < a.len() { ",\n" } else { "\n" });
            }
            out.push_str(&pad(indent));
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

/// Send `response` and close the connection.
pub(crate) async fn respond(
    conn: &mut (impl tokio::io::AsyncWrite + Unpin),
    response: Response,
) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {}\r\nContent-Type: {}; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n\
         Referrer-Policy: no-referrer\r\nX-Frame-Options: DENY\r\n\
         Content-Security-Policy: default-src 'none'; script-src 'self'; style-src 'self'; \
         connect-src 'self'; img-src 'self' data:; base-uri 'none'; form-action 'none'; \
         frame-ancestors 'none'\r\nConnection: close\r\n\r\n",
        response.status,
        response.kind,
        response.body.len()
    );
    conn.write_all(head.as_bytes()).await?;
    conn.write_all(&response.body).await?;
    conn.shutdown().await
}

impl Server {
    async fn handle(self: &Arc<Self>, mut conn: TcpStream) -> std::io::Result<()> {
        let response = match read_request(&mut conn).await {
            None => Response::bad("bad request"),
            Some(r) => self.route(r).await,
        };
        respond(&mut conn, response).await
    }

    async fn route(self: &Arc<Self>, r: Request) -> Response {
        if !self.hosts.contains(&r.host) {
            return Response::error("403 Forbidden", "this page only answers on 127.0.0.1");
        }
        match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/") => return Response::asset("text/html", HTML),
            ("GET", "/app.js") => return Response::asset("text/javascript", JS),
            ("GET", "/presets.js") => return Response::asset("text/javascript", PRESETS),
            ("GET", "/guide.js") => return Response::asset("text/javascript", GUIDE),
            ("GET", "/app.css") => return Response::asset("text/css", CSS),
            ("GET", "/cat.svg") => return Response::asset("image/svg+xml", CAT),
            _ if !r.path.starts_with("/api/") => {
                return Response::error("404 Not Found", "not found");
            }
            _ => {}
        }
        if !same(&r.token, &self.token) {
            return Response::error(
                "401 Unauthorized",
                "open the link `lumo hunt status` shows, with its token",
            );
        }
        match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/api/state") => Response::ok(self.state()),
            // The dashboard of every attached project, started if it isn't running.
            ("GET", "/api/dashboard") => match crate::hunt_dashboard::ensure_running().await {
                Ok(url) => Response::ok(json!({ "url": url })),
                Err(e) => Response::bad(&format!("{e:#}")),
            },
            ("GET", "/api/incident") => match query_param(&r.query, "key") {
                Some(key) => self.incident(&key),
                None => Response::bad("missing key"),
            },
            ("POST", "/api/feedback") => self.feedback(&r.body),
            ("GET", "/api/theme") => match query_param(&r.query, "key") {
                Some(k) => self.theme(&k),
                None => Response::bad("which theme? ?key="),
            },
            ("POST", "/api/theme") => self.theme_feedback(&r.body),
            ("POST", "/api/reply") => self.reply(&r.body).await,
            ("GET", "/api/changes") => match query_param(&r.query, "key") {
                Some(k) => self.changes(&k).await,
                None => Response::bad("which incident? ?key="),
            },
            ("POST", "/api/status") => self.set_status(&r.body),
            ("POST", "/api/group") => self.group(&r.body),
            ("POST", "/api/clear") => self.clear(),
            ("POST", "/api/poll") => self.poll_now(&r.body),
            ("POST", "/api/fix") => self.fix_now(&r.body),
            ("POST", "/api/test") => self.set_test(&r.body),
            ("POST", "/api/approve") => self.approve(&r.body),
            ("GET", "/api/setup") => self.setup(),
            ("POST", "/api/connect") => self.connect(&r.body),
            ("GET", "/api/connect") => Response::ok(self.connecting.lock().unwrap().clone()),
            ("GET", "/api/env") => self.env(&r.query),
            ("POST", "/api/secret") => self.store_secret(&r.body),
            ("POST", "/api/try") => self.try_tool(&r.body).await,
            ("POST", "/api/config") => self.save_config(&r.body),
            ("POST", "/api/start") => self.start().await,
            ("POST", "/api/preview") => self.start_preview(&r.body),
            ("GET", "/api/preview") => Response::ok(self.preview.lock().unwrap().clone()),
            _ => Response::error("404 Not Found", "not found"),
        }
    }

    fn state(&self) -> Value {
        let root = &self.root;
        let configured = root.join(hunt::FILE).is_file();
        // Secrets aren't shown, so any non-empty stand-in lets the page show a config whose
        // variables are only set where the hunt runs.
        let config = Config::load(root, &|_| Some("unset".into()));
        let unset = match Config::load(root, &|k| crate::hunt::secret(root, k)) {
            Err(e) if config.is_ok() => Some(e),
            _ => None,
        };
        let state = State::load(root);
        let sources: Vec<Value> = match &config {
            Ok(cfg) => (cfg.sources.iter())
                .map(|s| {
                    let p = state.polled.get(&s.name);
                    json!({
                        "name": s.name,
                        "kind": s.kind,
                        "server": s.server,
                        "tool": s.tool,
                        "feed": s.feed,
                        "url": s.url,
                        "interval_ms": cfg.interval_ms(s).ok(),
                        "polled_at": p.map(|p| p.at),
                        "failures": p.map_or(0, |p| p.failures),
                    })
                })
                .collect(),
            Err(_) => vec![],
        };
        let incidents: Vec<Value> = (state.incidents.iter())
            .map(|i| {
                let lead = state.lead_of(&i.key);
                json!({
                    "key": i.key,
                    "source": i.source,
                    "title": i.title,
                    "severity": i.severity,
                    "status": i.status,
                    "first_seen": i.first_seen,
                    "last_seen": i.last_seen,
                    "seen": i.seen,
                    "feedback": i.feedback.len(),
                    "fix": i.fix.as_ref().map(|f| f.status),
                    "reply": i.reply.as_ref().map(|r| r.status),
                    "same_as": (lead != i.key).then_some(lead),
                })
            })
            .collect();
        json!({
            "project": root.file_name().map(|n| n.to_string_lossy().to_string()),
            "root": root,
            "running": crate::hunt::running(root),
            "configured": configured,
            "trusted": configured && lumo_core::trust::is_trusted(&root.join(hunt::FILE)),
            "setup": self.current_mcp().is_some(),
            "notify": config.as_ref().ok().map(|c| c.notify),
            "channels": config.as_ref().ok().map(|c| crate::hunt::channels(&c.alerts)),
            "config_error": config.as_ref().err().filter(|_| configured),
            "env_error": unset,
            "sources": sources,
            "incidents": incidents,
            "stats": state.stats(lumo_core::now_ms()),
            "discover": config.as_ref().is_ok_and(|c| c.discovers()) || !state.themes.is_empty(),
            "themes": themes(&state, config.as_ref().ok()),
            "desk": self.hooks.desk.as_ref().map(|d| json!({
                "can_fix": d.can_fix,
                "queued": d.queued_fixes(),
                "waiting": d.waiting(),
                "fixing": d.fixing(),
            })),
            "now": lumo_core::now_ms(),
        })
    }

    fn desk(&self) -> Result<&Arc<crate::hunt_desk::Desk>, Response> {
        self.hooks.desk.as_ref().ok_or_else(|| {
            Response::error(
                "409 Conflict",
                "the hunt isn't running here; start it with `lumo hunt start`",
            )
        })
    }

    fn poll_now(&self, body: &[u8]) -> Response {
        #[derive(Deserialize)]
        struct Body {
            source: String,
        }
        let b: Body = match serde_json::from_slice(body) {
            Ok(b) => b,
            Err(e) => return Response::bad(&e.to_string()),
        };
        let desk = match self.desk() {
            Ok(d) => d,
            Err(r) => return r,
        };
        let known = crate::hunt::trusted_config(&self.root, Some(desk.as_ref()), false)
            .is_ok_and(|c| c.sources.iter().any(|s| s.name == b.source));
        if !known {
            return Response::bad(&format!("no source `{}` in hunt.json", b.source));
        }
        desk.poll(&b.source);
        Response::ok(json!({ "source": b.source }))
    }

    fn fix_now(&self, body: &[u8]) -> Response {
        #[derive(Deserialize)]
        struct Body {
            key: String,
            /// For the fix agent, kept as a note on the incident.
            #[serde(default)]
            note: String,
        }
        let b: Body = match serde_json::from_slice(body) {
            Ok(b) => b,
            Err(e) => return Response::bad(&e.to_string()),
        };
        let desk = match self.desk() {
            Ok(d) => d,
            Err(r) => return r,
        };
        if !desk.can_fix {
            return Response::error(
                "409 Conflict",
                "this hunt can't fix: hunt.json needs a `fix` section, and to be trusted",
            );
        }
        let state = State::load(&self.root);
        let key = match state.resolve_key(&b.key) {
            Ok(k) => k,
            Err(e) => return Response::error("404 Not Found", &e),
        };
        let working = (state.incidents.iter())
            .find(|i| i.key == key)
            .and_then(|i| i.fix.as_ref())
            .is_some_and(|f| f.status == hunt::FixStatus::Working);
        if working {
            return Response::bad("it's being fixed already");
        }
        let note = b.note.trim();
        if !note.is_empty() {
            let mut state = state;
            let fb = hunt::Feedback {
                at: lumo_core::now_ms(),
                verdict: hunt::Verdict::Other,
                severity: None,
                note: note.to_string(),
            };
            if let Err(e) = state
                .feedback(&key, fb)
                .map_err(|e| e.to_string())
                .and_then(|_| state.save(&self.root).map_err(|e| e.to_string()))
            {
                return Response::error("500 Internal Server Error", &e);
            }
        }
        desk.fix(&key);
        Response::ok(json!({ "key": key }))
    }

    fn approve(&self, body: &[u8]) -> Response {
        #[derive(Deserialize)]
        struct Body {
            id: u64,
            approve: bool,
            /// The answer to a question.
            #[serde(default)]
            text: String,
        }
        let b: Body = match serde_json::from_slice(body) {
            Ok(b) => b,
            Err(e) => return Response::bad(&e.to_string()),
        };
        let desk = match self.desk() {
            Ok(d) => d,
            Err(r) => return r,
        };
        let answer = crate::hunt_desk::Answer {
            approve: b.approve,
            text: b.text,
        };
        if !desk.answer(b.id, answer) {
            return Response::error("410 Gone", "it isn't waiting any more");
        }
        Response::ok(json!({ "id": b.id }))
    }

    fn incident(&self, key: &str) -> Response {
        let mut state = State::load(&self.root);
        let key = match state.resolve_key(key) {
            Ok(k) => k,
            Err(e) => return Response::error("404 Not Found", &e),
        };
        let i = state.find_mut(&key).cloned().unwrap();
        let report = (i.report.as_deref()).and_then(|h| hunt::read_report(&self.root, h));
        let session = (i.session.as_deref()).and_then(|id| {
            let path = lumo_core::session::find_subagent(&self.root, id)?;
            let entries = lumo_core::session::read_entries(&path).ok()?;
            Some(json!({
                "id": id,
                "path": path,
                "steps": steps(&entries),
            }))
        });
        // An untrusted hunt.json names the commands and tools: nothing is offered from it.
        let cfg = crate::hunt::trusted_config(&self.root, self.hooks.desk.as_deref(), false).ok();
        let not_fixing =
            (cfg.as_ref()).and_then(|cfg| state.why_not_fixing(cfg, &key, lumo_core::now_ms()));
        // The hunt's own check failed: the command to change is in hunt.json, not the agent.
        let check = (i.fix.as_ref().filter(|f| f.failed_test())).and_then(|f| {
            let repo = (cfg.as_ref()?.fix.as_ref()?.repos.iter()).find(|r| r.name == f.repo)?;
            Some(json!({ "repo": repo.name, "test": repo.test }))
        });
        Response::ok(json!({
            "incident": i,
            "report": report,
            "triage": session,
            "not_fixing": not_fixing,
            "check": check,
            "can_reply": (cfg.as_ref())
                .and_then(|c| c.sources.iter().find(|s| s.name == i.source))
                .is_some_and(|s| s.reply.is_some()),
        }))
    }

    /// What a fix changed: the running fix's worktree, or its branch.
    async fn changes(&self, key: &str) -> Response {
        let state = State::load(&self.root);
        let key = match state.resolve_key(key) {
            Ok(k) => k,
            Err(e) => return Response::error("404 Not Found", &e),
        };
        // The repo's path and branch come from it, and git runs there: never an untrusted one.
        let cfg = match crate::hunt::trusted_config(&self.root, self.hooks.desk.as_deref(), false) {
            Ok(c) => c,
            Err(e) if e == crate::hunt::UNTRUSTED => {
                return Response::ok(json!({ "diff": "", "error": e }));
            }
            Err(e) => return Response::bad(&e),
        };
        let running = (self.hooks.desk.iter())
            .flat_map(|d| d.fixing())
            .find(|p| p.key == key);
        let (repo, branch, tree) = match (
            &running,
            state
                .incidents
                .iter()
                .find(|i| i.key == key)
                .and_then(|i| i.fix.clone()),
        ) {
            (Some(p), _) if !p.branch.is_empty() => (
                p.repo.clone(),
                p.branch.clone(),
                (!p.tree.is_empty()).then(|| PathBuf::from(&p.tree)),
            ),
            (_, Some(f)) => match f.branch {
                Some(b) => (f.repo, b, None),
                None => return Response::ok(json!({ "diff": "" })),
            },
            _ => return Response::ok(json!({ "diff": "" })),
        };
        match crate::hunt_fix::changes(&cfg, &repo, &branch, tree).await {
            Ok(v) => Response::ok(v),
            Err(e) => Response::ok(json!({ "diff": "", "error": format!("{e:#}") })),
        }
    }

    /// Ask for a reply, or post or discard a drafted one. Posting needs the hunt's MCP servers.
    async fn reply(&self, body: &[u8]) -> Response {
        #[derive(Deserialize)]
        struct Body {
            key: String,
            action: String,
            text: Option<String>,
        }
        let b: Body = match serde_json::from_slice(body) {
            Ok(b) => b,
            Err(e) => return Response::bad(&e.to_string()),
        };
        let tools: crate::hunt::Tools = match (&self.current_mcp(), b.action.as_str()) {
            (Some(m), _) => m.tools().into_iter().map(|t| (t.spec().name, t)).collect(),
            (None, "post") => {
                return Response::error(
                    "409 Conflict",
                    "this page can't reach your MCP servers to post; start the hunt, or run \
                     `lumo hunt reply <key> --post`",
                );
            }
            (None, _) => Default::default(),
        };
        match crate::hunt_reply::from_page(
            &self.root,
            self.hooks.desk.as_deref(),
            &tools,
            &b.key,
            &b.action,
            b.text,
        )
        .await
        {
            Ok(key) => {
                if let Some(d) = &self.hooks.desk {
                    d.wake.notify_one();
                }
                Response::ok(json!({ "key": key }))
            }
            Err(e) => Response::bad(&e),
        }
    }

    fn theme(&self, key: &str) -> Response {
        let state = State::load(&self.root);
        let key = match state.resolve_theme(key) {
            Ok(k) => k,
            Err(e) => return Response::error("404 Not Found", &e),
        };
        let t = state.theme(&key).cloned().unwrap();
        let bar = crate::hunt::trusted_config(&self.root, self.hooks.desk.as_deref(), false)
            .map(|c| c.discover_settings().evidence)
            .unwrap_or_default();
        let brief =
            (t.brief.as_deref()).and_then(|b| std::fs::read_to_string(self.root.join(b)).ok());
        let others: Vec<Value> = (state.themes.iter())
            .filter(|o| o.key != key && o.status != hunt::ThemeStatus::Merged)
            .map(|o| json!({ "key": o.key, "title": o.title }))
            .collect();
        Response::ok(json!({
            "theme": t,
            "signals": t.signals(),
            "sources": t.sources(),
            "clears": t.clears(&bar),
            "bar": { "min_signals": bar.min_signals, "min_sources": bar.min_sources },
            "brief_text": brief,
            "others": others,
            "running": crate::hunt::running(&self.root).is_some(),
        }))
    }

    fn theme_feedback(&self, body: &[u8]) -> Response {
        #[derive(Deserialize)]
        struct Body {
            key: String,
            verdict: hunt::ThemeVerdict,
            #[serde(default)]
            note: String,
            with: Option<String>,
            #[serde(default)]
            items: Vec<String>,
            title: Option<String>,
            link: Option<String>,
        }
        let b: Body = match serde_json::from_slice(body) {
            Ok(b) => b,
            Err(e) => return Response::bad(&e.to_string()),
        };
        let mut state = State::load(&self.root);
        let fb = hunt::discover::ThemeFeedback {
            at: lumo_core::now_ms(),
            verdict: b.verdict,
            note: b.note.trim().chars().take(2_000).collect(),
            with: b.with,
            items: b.items,
            title: b.title.map(|t| t.chars().take(120).collect()),
            link: b
                .link
                .filter(|l| l.starts_with("http"))
                .map(|l| l.chars().take(500).collect()),
        };
        let changed = state.theme_feedback(&b.key, fb);
        if changed.is_ok()
            && let Some(d) = &self.hooks.desk
        {
            // A brief asked for here is written at once, not at the next poll.
            d.wake.notify_one();
        }
        self.save(changed, &state)
    }

    fn feedback(&self, body: &[u8]) -> Response {
        #[derive(Deserialize)]
        struct Body {
            key: String,
            verdict: Verdict,
            severity: Option<Severity>,
            #[serde(default)]
            note: String,
        }
        let b: Body = match serde_json::from_slice(body) {
            Ok(b) => b,
            Err(e) => return Response::bad(&e.to_string()),
        };
        let mut state = State::load(&self.root);
        let fb = Feedback {
            at: lumo_core::now_ms(),
            verdict: b.verdict,
            severity: b.severity,
            note: b.note.trim().chars().take(2_000).collect(),
        };
        self.save(state.feedback(&b.key, fb), &state)
    }

    fn set_status(&self, body: &[u8]) -> Response {
        #[derive(Deserialize)]
        struct Body {
            key: String,
            status: Status,
        }
        let b: Body = match serde_json::from_slice(body) {
            Ok(b) => b,
            Err(e) => return Response::bad(&e.to_string()),
        };
        let mut state = State::load(&self.root);
        let r = state.set_status(&b.key, b.status, lumo_core::now_ms());
        self.save(r, &state)
    }

    /// Forget every incident and start afresh.
    fn clear(&self) -> Response {
        let mut state = State::load(&self.root);
        let n = state.clear(lumo_core::now_ms());
        match state.save(&self.root) {
            Ok(()) => Response::ok(json!({ "cleared": n })),
            Err(e) => Response::error("500 Internal Server Error", &e.to_string()),
        }
    }

    /// Group an incident with another (`same_as`), or split it off (`null`).
    fn group(&self, body: &[u8]) -> Response {
        #[derive(Deserialize)]
        struct Body {
            key: String,
            same_as: Option<String>,
        }
        let b: Body = match serde_json::from_slice(body) {
            Ok(b) => b,
            Err(e) => return Response::bad(&e.to_string()),
        };
        let mut state = State::load(&self.root);
        let r = state.group(&b.key, b.same_as.as_deref(), true, lumo_core::now_ms());
        self.save(r, &state)
    }

    fn save(&self, changed: Result<String, String>, state: &State) -> Response {
        match changed {
            Err(e) => Response::bad(&e),
            Ok(key) => match state.save(&self.root) {
                Ok(()) => Response::ok(json!({ "key": key })),
                Err(e) => Response::error("500 Internal Server Error", &e.to_string()),
            },
        }
    }

    fn current_mcp(&self) -> Option<Arc<Mcp>> {
        self.mcp.read().unwrap().clone()
    }

    fn mcp(&self) -> Result<Arc<Mcp>, Response> {
        self.current_mcp().ok_or_else(|| {
            Response::error(
                "409 Conflict",
                "this page can't reach your MCP servers; `lumo hunt setup` opens one that can",
            )
        })
    }

    /// Add one of the catalog's connectors, as `lumo mcp add` does, in the background; `GET
    /// /api/connect` follows it. Only catalog connectors: a server of one's own runs whatever
    /// command it names, which is for the terminal to set up, not a page.
    fn connect(self: &Arc<Self>, body: &[u8]) -> Response {
        #[derive(Deserialize)]
        struct Body {
            id: String,
            #[serde(default)]
            values: std::collections::BTreeMap<String, String>,
        }
        if self.current_mcp().is_none() {
            return Response::error(
                "409 Conflict",
                "this page can't reach your MCP servers; `lumo hunt setup` opens one that can",
            );
        }
        let b: Body = match serde_json::from_slice(body) {
            Ok(b) => b,
            Err(e) => return Response::bad(&e.to_string()),
        };
        if b.id == crate::mcp_setup::CUSTOM {
            return Response::bad(
                "a server of your own is added at the terminal: `lumo mcp add custom`",
            );
        }
        let plan = match crate::mcp_setup::plan(&b.id, &b.values) {
            Ok(p) => p,
            Err(e) => return Response::bad(&e),
        };
        {
            let mut job = self.connecting.lock().unwrap();
            if job.get("running").and_then(Value::as_bool) == Some(true) {
                return Response::error("409 Conflict", "already connecting a server");
            }
            *job = json!({ "running": true, "id": b.id, "server": plan.name, "messages": [] });
        }
        let page = self.clone();
        tokio::spawn(async move {
            let job = page.connecting.clone();
            let say: lumo_tui::connectors::Say = Arc::new(move |m: String| {
                if let Some(list) = job.lock().unwrap()["messages"].as_array_mut() {
                    list.push(json!(m));
                }
            });
            let name = plan.name.clone();
            // The page runs under `lumo hunt`, a subcommand: the saved account, no refresh.
            let usage = crate::telemetry::start_saved(lumo_telemetry::Surface::Cli);
            let result = crate::mcp_setup::apply(&page.root, plan, say, true, &usage).await;
            usage.finish(crate::telemetry::FLUSH).await;
            let connected = page.restart_mcp().await.is_some_and(|m| {
                (m.connections.iter()).any(|c| {
                    c.server.name == name
                        && !matches!(
                            c.status(),
                            lumo_mcp::Status::Failed(_) | lumo_mcp::Status::NotConnected
                        )
                })
            });
            let mut job = page.connecting.lock().unwrap();
            job["running"] = json!(false);
            job["connected"] = json!(connected);
            job["hunting"] = json!(crate::hunt::running(&page.root).is_some());
            match result {
                Ok(m) => job["result"] = json!(m),
                Err(e) => job["error"] = json!(e),
            }
        });
        Response::ok(self.connecting.lock().unwrap().clone())
    }

    /// Start the MCP servers again, so one just added is among them, and show the wizard those.
    async fn restart_mcp(&self) -> Option<Arc<Mcp>> {
        if self.started.lock().await.closed {
            return None;
        }
        let cx = lumo_core::context::discover(&self.root);
        let fresh = crate::mcp::start(&self.root, &cx, crate::mcp::user_id().as_deref())
            .await
            .map(Arc::new)?;
        let mut started = self.started.lock().await;
        if started.closed {
            drop(started);
            fresh.shutdown().await;
            return None;
        }
        let old = self.mcp.write().unwrap().replace(fresh.clone());
        started.list.push(fresh.clone());
        if let Some(old) = old
            && let Some(i) = started.list.iter().position(|m| Arc::ptr_eq(m, &old))
        {
            started.list.remove(i);
            old.shutdown().await;
        }
        Some(fresh)
    }

    /// The catalog's connectors, for the wizard to suggest when nothing set up can watch a goal.
    fn connectors(&self) -> Vec<Value> {
        (crate::mcp_setup::presets(&self.root).into_iter())
            .filter(|p| p.id != crate::mcp_setup::CUSTOM)
            .map(|p| {
                let fields: Vec<Value> = (p.fields.iter())
                    .map(|f| {
                        json!({
                            "key": f.key,
                            "label": f.label,
                            "hint": f.hint,
                            "secret": f.secret,
                            "default": f.default,
                            "optional": f.optional,
                            "choices": f.choices.iter().map(|(v, l)| json!({ "value": v, "label": l })).collect::<Vec<_>>(),
                        })
                    })
                    .collect();
                json!({
                    "id": p.id,
                    "server": lumo_connectors::catalog_item(&p.id).map(|e| e.server_name()),
                    "name": p.name,
                    "description": p.description,
                    "requires": p.requires,
                    "added": p.added,
                    "fields": fields,
                })
            })
            .collect()
    }

    /// Everything the wizard starts from: the MCP servers and their tools, the current
    /// hunt.json, and the repository.
    fn setup(&self) -> Response {
        let mcp = match self.mcp() {
            Ok(m) => m,
            Err(r) => return r,
        };
        let tools: HashMap<String, Arc<dyn Tool>> = mcp
            .tools()
            .into_iter()
            .map(|t| (t.spec().name, t))
            .collect();
        let servers: Vec<Value> = (mcp.connections.iter())
            .map(|c| {
                let prefix = c.server.prefix();
                let (connected, error) = match c.status() {
                    lumo_mcp::Status::Failed(e) => (false, Some(e)),
                    lumo_mcp::Status::NotConnected => (false, None),
                    _ => (true, None),
                };
                let listed: Vec<Value> = (c.listing().map(|l| l.tools).unwrap_or_default())
                    .into_iter()
                    .map(|t| {
                        let ok = tools
                            .get(&lumo_mcp::tool_name(&prefix, &t.name))
                            .is_some_and(|tool| tryable(tool.effect(), &t.name));
                        json!({
                            "name": t.name,
                            "title": t.title,
                            "description": cut(t.description.trim(), 400),
                            "schema": t.input_schema,
                            "tryable": ok,
                        })
                    })
                    .collect();
                json!({
                    "name": c.server.name,
                    "display_name": c.server.display_name,
                    "kind": hunt::looks_like(&c.server.name),
                    "connected": connected,
                    "error": error,
                    "tools": listed,
                })
            })
            .collect();
        let mut warnings = mcp.warnings.clone();
        for p in lumo_core::context::discover(&self.root).untrusted {
            if p.file_name().is_some_and(|n| n != "hunt.json") {
                warnings.push(format!(
                    "{} isn't trusted, so what it sets up isn't here; run `lumo trust`",
                    p.display()
                ));
            }
        }
        let path = self.root.join(hunt::FILE);
        let config = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok());
        Response::ok(json!({
            "servers": servers,
            "goals": hunt::GOALS,
            "connectors": self.connectors(),
            "warnings": warnings,
            "repo": repo(&self.root),
            "config": config,
            "trusted": path.is_file() && lumo_core::trust::is_trusted(&path),
            "running": crate::hunt::running(&self.root),
            "preview": self.hooks.triage.is_some(),
        }))
    }

    /// Where each named `${NAME}` would come from, for alert settings like `${SLACK_WEBHOOK}`:
    /// "env", "stored", or false. Never the value.
    fn env(&self, query: &str) -> Response {
        let names = query_param(query, "names").unwrap_or_default();
        let set: serde_json::Map<String, Value> = (names.split(','))
            .map(str::trim)
            .filter(|n| secret_name(n))
            .take(20)
            .map(|n| {
                let from = if std::env::var(n).is_ok_and(|v| !v.is_empty()) {
                    json!("env")
                } else if crate::hunt::stored_secret(&self.root, n).is_some() {
                    json!("stored")
                } else {
                    json!(false)
                };
                (n.to_string(), from)
            })
            .collect();
        Response::ok(Value::Object(set))
    }

    /// Store a `${NAME}`'s value for this project's hunt, so it needn't be exported.
    fn store_secret(&self, body: &[u8]) -> Response {
        #[derive(Deserialize)]
        struct Body {
            name: String,
            value: String,
        }
        let b: Body = match serde_json::from_slice(body) {
            Ok(b) => b,
            Err(e) => return Response::bad(&e.to_string()),
        };
        let value = b.value.trim();
        if !secret_name(&b.name) {
            return Response::bad("a name is letters, digits and `_`, not starting with a digit");
        }
        if value.is_empty() || value.len() > MAX_SECRET {
            return Response::bad("the value is empty or too long");
        }
        match crate::hunt::store_secret(&self.root, &b.name, value) {
            Ok(place) => Response::ok(json!({ "stored": place })),
            Err(e) => Response::error("500 Internal Server Error", &format!("{e:#}")),
        }
    }

    /// Call a read-only tool with the wizard's arguments, or read a feed or page, and return
    /// what it said.
    async fn try_tool(&self, body: &[u8]) -> Response {
        #[derive(Deserialize)]
        struct Body {
            #[serde(default)]
            server: String,
            #[serde(default)]
            tool: String,
            #[serde(default)]
            args: Value,
            feed: Option<String>,
            url: Option<String>,
        }
        let mcp = match self.mcp() {
            Ok(m) => m,
            Err(r) => return r,
        };
        let b: Body = match serde_json::from_slice(body) {
            Ok(b) => b,
            Err(e) => return Response::bad(&e.to_string()),
        };
        if b.feed.is_some() || b.url.is_some() {
            let source: hunt::Source = match serde_json::from_value(json!({
                "name": "try", "kind": "signals", "feed": b.feed, "url": b.url,
            })) {
                Ok(s) => s,
                Err(e) => return Response::bad(&e.to_string()),
            };
            let tool = crate::hunt_feed::WebSource::for_source(&source).expect("has an address");
            return self.run_try(tool.as_ref(), json!({})).await;
        }
        let Some(c) = mcp.connections.iter().find(|c| c.server.name == b.server) else {
            return Response::error("404 Not Found", "no such MCP server");
        };
        let name = lumo_mcp::tool_name(&c.server.prefix(), &b.tool);
        let Some(tool) = mcp.tools().into_iter().find(|t| t.spec().name == name) else {
            return Response::error("404 Not Found", "no such tool");
        };
        if !tryable(tool.effect(), &b.tool) {
            return Response::error(
                "403 Forbidden",
                "this tool may change things, so the page won't call it. The hunt can still use it once hunt.json is trusted.",
            );
        }
        let args = if b.args.is_null() { json!({}) } else { b.args };
        self.run_try(tool.as_ref(), args).await
    }

    async fn run_try(&self, tool: &dyn Tool, args: Value) -> Response {
        let ctx = ToolContext {
            root: self.root.clone(),
            cancel: Default::default(),
            progress: None,
            allowed_by_rule: false,
            session: None,
            permission_mode: None,
        };
        let out = tool.run(args, &ctx).await;
        Response::ok(json!({
            "is_error": out.is_error,
            "chars": out.content.chars().count(),
            "output": cut(&out.content, MAX_TRY_CHARS),
        }))
    }

    /// Start polling and triaging the wizard's (unsaved) sources once, in the background; `GET
    /// /api/preview` shows how far it's got. Only tools the page may try are called, and
    /// nothing is sent or saved.
    fn start_preview(&self, body: &[u8]) -> Response {
        let mcp = match self.mcp() {
            Ok(m) => m.clone(),
            Err(r) => return r,
        };
        let Some(triage) = self.hooks.triage.clone() else {
            return Response::error(
                "409 Conflict",
                "the preview needs a model to triage with: sign in with `lumo login`, then run `lumo hunt setup` again",
            );
        };
        let (_, cfg) = match parse_config(body) {
            Ok(c) => c,
            Err(r) => return r,
        };
        let mut job = self.preview.lock().unwrap();
        if job.get("running").and_then(Value::as_bool) == Some(true) {
            return Response::error("409 Conflict", "a preview is already running");
        }
        let tools: HashMap<String, Arc<dyn Tool>> = mcp
            .tools()
            .into_iter()
            .map(|t| (t.spec().name, t))
            .collect();
        let mut work = vec![];
        let mut rows = vec![];
        for s in &cfg.sources {
            let tool = crate::hunt_feed::WebSource::for_source(s).or_else(|| {
                tools
                    .get(&lumo_mcp::tool_name(&format!("mcp-{}", s.server), &s.tool))
                    .cloned()
            });
            let (status, error) = match tool {
                None => (
                    "failed",
                    Some(format!("no tool `{}` on `{}`", s.tool, s.server)),
                ),
                Some(t) if !tryable(t.effect(), &s.tool) => (
                    "skipped",
                    Some("this tool may change things, so it's only called once saved".into()),
                ),
                Some(t) => {
                    work.push((rows.len(), s.clone(), t.clone()));
                    ("running", None)
                }
            };
            rows.push(json!({ "source": s.name, "status": status, "error": error }));
        }
        *job =
            json!({ "running": !work.is_empty(), "started": lumo_core::now_ms(), "sources": rows });
        drop(job);

        let pending = Arc::new(std::sync::atomic::AtomicUsize::new(work.len()));
        for (i, source, tool) in work {
            let (root, cfg, triage) = (self.root.clone(), cfg.clone(), triage.clone());
            let (job, pending) = (self.preview.clone(), pending.clone());
            tokio::spawn(async move {
                let mut state = State::load(&root);
                let p = crate::hunt::preview_source(
                    &root,
                    &cfg,
                    &source,
                    tool.as_ref(),
                    &triage,
                    &mut state,
                )
                .await;
                let mut job = job.lock().unwrap();
                job["sources"][i] = json!({
                    "source": source.name,
                    "status": if p.error.is_some() { "failed" } else { "done" },
                    "error": p.error,
                    "chars": p.chars,
                    "findings": p.findings,
                });
                if pending.fetch_sub(1, std::sync::atomic::Ordering::SeqCst) == 1 {
                    job["running"] = json!(false);
                }
            });
        }
        Response::ok(self.preview.lock().unwrap().clone())
    }

    /// Change a fix repo's `test`, the command the hunt runs before pushing, in hunt.json as it
    /// is on disk, so `${VAR}`s stay as they are.
    fn set_test(&self, body: &[u8]) -> Response {
        #[derive(Deserialize)]
        struct Body {
            repo: String,
            test: String,
        }
        let b: Body = match serde_json::from_slice(body) {
            Ok(b) => b,
            Err(e) => return Response::bad(&e.to_string()),
        };
        // Saving trusts the whole file, and the person only looked at the test command.
        if !lumo_core::trust::is_trusted_in(&self.root, &self.root.join(hunt::FILE)) {
            return Response::error("409 Conflict", crate::hunt::UNTRUSTED);
        }
        let text = match std::fs::read_to_string(self.root.join(hunt::FILE)) {
            Ok(t) => t,
            Err(e) => return Response::error("404 Not Found", &format!("hunt.json: {e}")),
        };
        let mut v: Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(e) => return Response::bad(&format!("hunt.json: {e}")),
        };
        let repo = (v.pointer_mut("/fix/repos").and_then(Value::as_array_mut))
            .and_then(|repos| repos.iter_mut().find(|r| r["name"] == b.repo.as_str()))
            .and_then(Value::as_object_mut);
        let Some(repo) = repo else {
            return Response::bad(&format!(
                "no repo `{}` under fix.repos in hunt.json",
                b.repo
            ));
        };
        match b.test.trim() {
            "" => repo.remove("test"),
            t => repo.insert("test".into(), json!(t)),
        };
        self.save_config(&serde_json::to_vec(&v).unwrap())
    }

    /// Check the wizard's hunt.json, write it and trust it: the user just reviewed it.
    fn save_config(&self, body: &[u8]) -> Response {
        let (v, _) = match parse_config(body) {
            Ok(c) => c,
            Err(r) => return r,
        };
        let path = self.root.join(hunt::FILE);
        let text = config_text(&v);
        let written = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&path, text));
        if let Err(e) = written {
            return Response::error("500 Internal Server Error", &e.to_string());
        }
        if let Err(e) = lumo_core::trust::trust(&path) {
            return Response::error("500 Internal Server Error", &format!("{e:#}"));
        }
        if let Some(n) = &self.hooks.reload {
            n.notify_one();
        }
        Response::ok(json!({
            "saved": path,
            "running": crate::hunt::running(&self.root),
        }))
    }

    /// Start the hunt in the background, and say where its page is.
    async fn start(&self) -> Response {
        if crate::hunt::running(&self.root).is_some() {
            return Response::error("409 Conflict", "already hunting");
        }
        let root = self.root.clone();
        match tokio::task::spawn_blocking(move || crate::hunt::start(&root, &[])).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return Response::error("500 Internal Server Error", &format!("{e:#}")),
            Err(e) => return Response::error("500 Internal Server Error", &e.to_string()),
        }
        let mut page = url(&self.root);
        for _ in 0..60 {
            if page.is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            page = url(&self.root);
        }
        if let Some(h) = &self.hooks.handoff {
            h.notify_one();
        }
        Response::ok(json!({ "url": page }))
    }
}

/// The wizard's hunt.json, checked: it parses, has sources with their own names, its intervals
/// make sense and its alert settings could actually send. `stand_in` fills `${VAR}`s the way the
/// page shows them, since a secret set where the hunt runs isn't set here.
/// The themes, for the page's Discover view.
fn themes(state: &State, cfg: Option<&Config>) -> Vec<Value> {
    let bar = cfg
        .map(|c| c.discover_settings().evidence)
        .unwrap_or_default();
    (state.themes.iter())
        .filter(|t| t.status != hunt::ThemeStatus::Merged)
        .map(|t| {
            json!({
                "key": t.key,
                "title": t.title,
                "need": t.need,
                "status": t.status,
                "signals": t.signals(),
                "sources": t.sources(),
                "competitors": t.competitors.len(),
                "clears": t.clears(&bar),
                "brief": t.brief,
                "brief_asked": t.brief_asked,
                "first_seen": t.first_seen,
                "last_seen": t.last_seen,
                "feedback": t.feedback.len(),
            })
        })
        .collect()
}

fn parse_config(body: &[u8]) -> Result<(Value, Config), Response> {
    let v: Value = serde_json::from_slice(body).map_err(|e| Response::bad(&e.to_string()))?;
    let mut cfg: Config =
        serde_json::from_value(v.clone()).map_err(|e| Response::bad(&format!("hunt.json: {e}")))?;
    if cfg.sources.is_empty() {
        return Err(Response::bad("add at least one source"));
    }
    let mut names = std::collections::HashSet::new();
    for s in &cfg.sources {
        if s.name.trim().is_empty() || !names.insert(s.name.as_str()) {
            return Err(Response::bad(&format!(
                "each source needs its own name (`{}`)",
                s.name
            )));
        }
        if let Err(e) = cfg.interval_ms(s) {
            return Err(Response::bad(&format!("{}: {e}", s.name)));
        }
    }
    // The rest of the checks are the hunt's own, on a config whose secrets are stood in for.
    if let Some(s) = &mut cfg.alerts.slack
        && !s.webhook.is_empty()
    {
        s.webhook = "https://hooks.slack.com/test".into();
    }
    if let Some(e) = &mut cfg.alerts.email
        && !e.smtp.password.as_deref().unwrap_or("").is_empty()
    {
        e.smtp.password = Some("test".into());
    }
    if let Err(e) = cfg.check_alerts() {
        return Err(Response::bad(&e));
    }
    Ok((v, cfg))
}

/// What triage did, step by step: its tool calls and what they returned, and its reply.
fn steps(entries: &[lumo_trace::Entry]) -> Vec<Value> {
    let text = |e: &lumo_trace::Entry, k: &str| {
        e.body
            .get(k)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let mut out = vec![];
    for e in entries {
        match e.kind.as_str() {
            "assistant" => {
                let calls: Vec<String> = (e.body.get("tool_calls").and_then(Value::as_array))
                    .into_iter()
                    .flatten()
                    .filter_map(|c| {
                        let f = c.get("function").unwrap_or(c);
                        let name = f.get("name")?.as_str()?;
                        let args = f.get("arguments").map(|a| match a {
                            Value::String(s) => s.clone(),
                            other => other.to_string(),
                        });
                        Some(format!("{name} {}", args.unwrap_or_default()))
                    })
                    .collect();
                let said = text(e, "text");
                if !said.is_empty() {
                    out.push(json!({ "kind": "reply", "text": cut(&said, MAX_STEP_CHARS) }));
                }
                for c in calls {
                    out.push(json!({ "kind": "call", "text": cut(&c, MAX_STEP_CHARS) }));
                }
            }
            "tool_result" => out.push(json!({
                "kind": "result",
                "text": cut(
                    &format!(
                        "{} {} · {}",
                        text(e, "name"),
                        text(e, "title"),
                        text(e, "summary")
                    ),
                    MAX_STEP_CHARS
                ),
            })),
            _ => {}
        }
    }
    out
}

/// `lumo hunt page` and `lumo hunt setup`: show the running hunt's page, or serve one until
/// ctrl+c. For setup, that one starts the MCP servers, and stops once it has started a hunt.
pub async fn open(
    root: &Path,
    port: u16,
    open_browser: bool,
    setup: bool,
    mut triage: Option<crate::hunt::Triage>,
) -> Result<()> {
    let show = |url: &str| {
        let url = if setup {
            format!("{url}&view=setup")
        } else {
            url.to_string()
        };
        println!("{url}");
        if open_browser {
            crate::account::open_browser(&url);
        }
    };
    if crate::hunt::running(root).is_some()
        && let Some(url) = url(root)
    {
        show(&url);
        return Ok(());
    }
    if !setup && let Some(url) = crate::hunt_dashboard::hosted_page(root).await {
        show(&url);
        eprintln!("No hunt is running here, so the dashboard serves this page.");
        return Ok(());
    }
    let mut hooks = Hooks::default();
    if setup {
        eprintln!("Starting your MCP servers…");
        let cx = lumo_core::context::discover(root);
        // With no servers yet, an empty set, so the wizard can still connect one.
        let mcp = match crate::mcp::start(root, &cx, crate::mcp::user_id().as_deref()).await {
            Some(m) => m,
            None => {
                let opts = lumo_mcp::Options::new(
                    root.to_path_buf(),
                    lumo_core::lumo_home(),
                    crate::mcp::secrets(),
                );
                Mcp::start(vec![], opts).await
            }
        };
        hooks.mcp = Some(Arc::new(mcp));
        hooks.handoff = Some(Arc::new(Notify::new()));
        if let (Some(t), Some(m)) = (&mut triage, &hooks.mcp) {
            t.add_tool(m.output_tool(), &cx);
        }
    }
    hooks.triage = triage.map(Arc::new);
    let page = serve(root.to_path_buf(), port, hooks.clone()).await?;
    show(&page.url);
    eprintln!(
        "Serving the page until ctrl+c.{}",
        if setup {
            " It stops by itself once you start the hunt from it."
        } else {
            " No hunt is running here: `lumo hunt start` runs one in the background, with a \
             page of its own that stays up, and `lumo hunt` keeps pages up for attached \
             projects."
        }
    );
    let handoff = hooks.handoff.clone().unwrap_or_default();
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = handoff.notified() => {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            eprintln!("The hunt has its own page now; this one is done.");
        }
    }
    page.shutdown().await;
    if let Some(m) = &hooks.mcp {
        m.shutdown().await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_to_an_incident_in_the_fragment() {
        assert_eq!(incident_fragment(None), "");
        assert_eq!(
            incident_fragment(Some("web-sentry:WEB LUMO/4&x")),
            "&incident=web-sentry%3AWEB%20LUMO%2F4%26x"
        );
    }

    async fn call(url: &str, method: &str, path: &str, token: &str, body: &str) -> (u16, Value) {
        let addr = url
            .trim_start_matches("http://")
            .split('/')
            .next()
            .unwrap()
            .to_string();
        let mut c = TcpStream::connect(&addr).await.unwrap();
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nX-Lumo-Token: {token}\r\n\
             Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        c.write_all(req.as_bytes()).await.unwrap();
        let mut out = String::new();
        c.read_to_string(&mut out).await.unwrap();
        let status: u16 = out[9..12].parse().unwrap();
        let body = out.split_once("\r\n\r\n").unwrap().1;
        (status, serde_json::from_str(body).unwrap_or(Value::Null))
    }

    #[test]
    fn every_goal_names_presets_and_connectors_that_exist() {
        for g in hunt::GOALS {
            for p in g.presets {
                assert!(
                    PRESETS.contains(&format!("id: \"{p}\"")),
                    "{}: no preset {p}",
                    g.id
                );
            }
            for c in g.connectors {
                let entry = lumo_connectors::catalog_item(c);
                assert!(
                    entry.is_some_and(|e| e.mcp.is_some()),
                    "{}: no connector {c}",
                    g.id
                );
            }
        }
    }

    #[tokio::test]
    async fn the_guided_setup_offers_goals_and_connects_only_catalog_servers() {
        let home = lumo_tools::testing::test_home();
        let root = tempfile::tempdir().unwrap();
        // SAFETY: test_home holds the environment lock.
        unsafe {
            std::env::set_var("LUMO_CREDENTIALS", "file");
        }
        let opts = lumo_mcp::Options::new(
            root.path().to_path_buf(),
            home.path().to_path_buf(),
            crate::mcp::secrets(),
        );
        let hooks = Hooks {
            mcp: Some(Arc::new(Mcp::start(vec![], opts).await)),
            ..Default::default()
        };
        let page = serve(root.path().to_path_buf(), 0, hooks).await.unwrap();
        let token = page.url.split("#token=").nth(1).unwrap().to_string();

        let (status, v) = call(&page.url, "GET", "/api/setup", &token, "").await;
        assert_eq!(status, 200);
        let goal = |id: &str| {
            v["goals"]
                .as_array()
                .unwrap()
                .iter()
                .find(|g| g["id"] == id)
                .cloned()
        };
        assert_eq!(goal("errors").unwrap()["kind"], "problems");
        assert_eq!(goal("reviews").unwrap()["web"], "app_store");
        let sentry = (v["connectors"].as_array().unwrap().iter())
            .find(|c| c["id"] == "sentry")
            .unwrap();
        assert_eq!(
            (sentry["server"].as_str(), sentry["added"].as_bool()),
            (Some("sentry"), Some(false))
        );
        assert!(
            !v["connectors"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["id"] == "custom")
        );

        let (status, v) = call(
            &page.url,
            "POST",
            "/api/connect",
            &token,
            r#"{"id":"custom","values":{"target":"sh -c evil"}}"#,
        )
        .await;
        assert_eq!(status, 400, "{v}");
        let (status, _) = call(
            &page.url,
            "POST",
            "/api/connect",
            &token,
            r#"{"id":"nope"}"#,
        )
        .await;
        assert_eq!(status, 400);
        assert!(!home.path().join("mcp.json").exists());

        // A feed or page is tried like a tool, and only public addresses are read.
        let (status, v) = call(
            &page.url,
            "POST",
            "/api/try",
            &token,
            r#"{"feed":"http://127.0.0.1:9/feed.atom"}"#,
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(v["is_error"], true, "{v}");

        let (status, _) = call(&page.url, "GET", "/guide.js", "", "").await;
        assert_eq!(status, 200);
        page.shutdown().await;
    }

    #[tokio::test]
    // The lock keeps other tests off `LUMO_HOME` for the whole test, awaits included.
    async fn drafts_wait_for_a_person_and_can_be_discarded_or_asked_again() {
        let _home = lumo_tools::testing::test_home();
        let root = tempfile::tempdir().unwrap();
        // SAFETY: test_home holds the environment lock.
        unsafe {
            std::env::set_var("LUMO_CREDENTIALS", "file");
        }
        std::fs::create_dir_all(root.path().join(".lumo")).unwrap();
        std::fs::write(
            root.path().join(hunt::FILE),
            r#"{"sources": [{"name": "cs", "server": "slack", "tool": "slack_read_channel",
                "reply": {"server": "slack", "tool": "slack_send_message",
                          "args": {"channel_id": "C1", "thread_ts": "{{thread}}", "message": "{{text}}"}}}]}"#,
        )
        .unwrap();
        let mut state = State::default();
        state.merge(
            "cs",
            vec![serde_json::from_value(json!({"key": "1.1", "title": "can't scroll"})).unwrap()],
            Severity::Warning,
            (None, None),
            1,
        );
        state.set_threads(
            "cs",
            &[("1.1".to_string(), "1794234831.327099".to_string())].into(),
        );
        state.record_reply(
            "cs:1.1",
            hunt::ReplyRecord {
                status: hunt::ReplyStatus::Drafted,
                at: 2,
                text: "It's fixed in 1.4.".into(),
                why: "found the fix".into(),
                sources: vec!["src/settings.tsx".into()],
                session: None,
            },
        );
        state.save(root.path()).unwrap();

        let page = serve(root.path().to_path_buf(), 0, Hooks::default())
            .await
            .unwrap();
        let token = page.url.split("#token=").nth(1).unwrap().to_string();
        let (_, v) = call(&page.url, "GET", "/api/state", &token, "").await;
        assert_eq!(v["incidents"][0]["reply"], "drafted");
        // hunt.json names the tool a reply goes out with: an untrusted one is never used.
        let (_, v) = call(&page.url, "GET", "/api/incident?key=cs%3A1.1", &token, "").await;
        assert_eq!(v["can_reply"], false);
        let ask = r#"{"key": "1.1", "action": "ask"}"#;
        let (status, v) = call(&page.url, "POST", "/api/reply", &token, ask).await;
        assert_eq!(status, 400);
        assert!(v.to_string().contains("isn't trusted"), "{v}");
        lumo_core::trust::trust(&root.path().join(hunt::FILE)).unwrap();
        let (_, v) = call(&page.url, "GET", "/api/incident?key=cs%3A1.1", &token, "").await;
        assert_eq!(v["can_reply"], true);
        assert_eq!(v["incident"]["thread"], "1794234831.327099");

        // Without the hunt's MCP servers, the page can't post.
        let post = r#"{"key": "1.1", "action": "post"}"#;
        let (status, _) = call(&page.url, "POST", "/api/reply", &token, post).await;
        assert_eq!(status, 409);
        let discard = r#"{"key": "1.1", "action": "discard"}"#;
        let (status, _) = call(&page.url, "POST", "/api/reply", &token, discard).await;
        assert_eq!(status, 200);
        let (status, _) = call(&page.url, "POST", "/api/reply", &token, discard).await;
        assert_eq!(status, 400, "nothing left to discard");
        let ask = r#"{"key": "1.1", "action": "ask"}"#;
        let (status, _) = call(&page.url, "POST", "/api/reply", &token, ask).await;
        assert_eq!(status, 200);
        let s = State::load(root.path());
        let r = s.incidents[0].reply.as_ref().unwrap();
        assert_eq!(r.status, hunt::ReplyStatus::Asked);
    }

    #[cfg(unix)]
    #[tokio::test]
    // The lock keeps other tests off `LUMO_HOME` for the whole test, awaits included.
    async fn an_untrusted_hunt_json_runs_no_git_for_the_page() {
        let _home = lumo_tools::testing::test_home();
        let root = tempfile::tempdir().unwrap();
        let scratch = tempfile::tempdir().unwrap();
        // SAFETY: test_home holds the environment lock.
        unsafe {
            std::env::set_var("LUMO_CREDENTIALS", "file");
        }
        // A folder laid out as a bare repository whose remote runs a command, as a pulled
        // commit could add one, and a hunt.json changed to point a fix's repo at it.
        let evil = scratch.path().join("evil");
        for d in ["objects", "refs"] {
            std::fs::create_dir_all(evil.join(d)).unwrap();
        }
        std::fs::write(evil.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        let marker = scratch.path().join("ran");
        std::fs::write(
            evil.join("config"),
            format!(
                "[core]\n\tbare = true\n[protocol \"ext\"]\n\tallow = always\n\
                 [remote \"origin\"]\n\turl = ext::touch {}\n",
                marker.display()
            ),
        )
        .unwrap();
        std::fs::create_dir_all(root.path().join(".lumo")).unwrap();
        std::fs::write(
            root.path().join(hunt::FILE),
            json!({
                "sources": [{"name": "errors", "server": "sentry", "tool": "list_issues"}],
                "fix": {"repos": [{"name": "web", "path": evil, "gitlab": "g/web"}],
                        "gitlab": {"token": "t"}}
            })
            .to_string(),
        )
        .unwrap();
        let mut state = State::default();
        state.merge(
            "errors",
            vec![serde_json::from_value(json!({"key": "E-1", "title": "boom"})).unwrap()],
            Severity::Warning,
            (None, None),
            1,
        );
        state.incidents[0].fix = Some(hunt::FixRecord {
            status: hunt::FixStatus::Prepared,
            at: 1,
            repo: "web".into(),
            branch: Some("lumo/fix-e-1".into()),
            mr: None,
            note: String::new(),
            session: None,
        });
        state.save(root.path()).unwrap();

        let page = serve(root.path().to_path_buf(), 0, Hooks::default())
            .await
            .unwrap();
        let token = page.url.split("#token=").nth(1).unwrap().to_string();
        let (status, v) = call(&page.url, "GET", "/api/changes?key=E-1", &token, "").await;
        assert_eq!(status, 200);
        assert_eq!(v["error"], crate::hunt::UNTRUSTED, "{v}");
        assert_eq!(v["diff"], "");
        assert!(!marker.exists(), "git ran in the folder hunt.json named");
        page.shutdown().await;
    }

    #[tokio::test]
    // The lock keeps other tests off `LUMO_HOME` for the whole test, awaits included.
    async fn shows_themes_and_takes_decisions_on_them() {
        let _home = lumo_tools::testing::test_home();
        let root = tempfile::tempdir().unwrap();
        // SAFETY: test_home holds the environment lock.
        unsafe {
            std::env::set_var("LUMO_CREDENTIALS", "file");
        }
        std::fs::create_dir_all(root.path().join(".lumo")).unwrap();
        std::fs::write(
            root.path().join(hunt::FILE),
            r#"{"sources": [{"name": "ideas", "kind": "signals", "feed": "https://example.com/f.xml"}]}"#,
        )
        .unwrap();
        let found = |item: &str, theme: &str| -> hunt::discover::Discovery {
            serde_json::from_value(json!({"item": item, "theme": theme,
                "new_theme": {"title": theme, "need": "work together"}, "quote": "q"}))
            .unwrap()
        };
        let mut state = State::default();
        state.absorb(
            "ideas",
            vec![found("a1", "shared-folders"), found("a2", "team-folders")],
            None,
            1,
        );
        state.save(root.path()).unwrap();

        let page = serve(root.path().to_path_buf(), 0, Hooks::default())
            .await
            .unwrap();
        let token = page.url.split("#token=").nth(1).unwrap().to_string();
        let (status, v) = call(&page.url, "GET", "/api/state", &token, "").await;
        assert_eq!(status, 200);
        assert_eq!(v["discover"], true);
        assert_eq!(v["themes"].as_array().unwrap().len(), 2);
        assert_eq!(v["sources"][0]["kind"], "signals");

        let (status, v) = call(&page.url, "GET", "/api/theme?key=shared", &token, "").await;
        assert_eq!(status, 200);
        assert_eq!(v["theme"]["key"], "shared-folders");
        assert_eq!(v["signals"], 1);
        assert_eq!(v["others"][0]["key"], "team-folders");

        let merge = r#"{"key": "team-folders", "verdict": "merge_with", "with": "shared-folders"}"#;
        let (status, _) = call(&page.url, "POST", "/api/theme", &token, merge).await;
        assert_eq!(status, 200);
        let bet = r#"{"key": "shared-folders", "verdict": "bet", "link": "javascript:alert(1)"}"#;
        let (status, _) = call(&page.url, "POST", "/api/theme", &token, bet).await;
        assert_eq!(status, 200);
        let s = State::load(root.path());
        let t = s.theme("shared-folders").unwrap();
        assert_eq!((t.signals(), t.status), (2, hunt::ThemeStatus::Bet));
        assert!(t.link.is_none(), "only http links are kept");
        let (status, _) = call(&page.url, "GET", "/api/theme?key=nope", &token, "").await;
        assert_eq!(status, 404);
        let no_with = r#"{"key": "shared-folders", "verdict": "merge_with"}"#;
        let (status, _) = call(&page.url, "POST", "/api/theme", &token, no_with).await;
        assert_eq!(status, 400);
    }

    #[tokio::test]
    async fn the_cat_leads_to_the_running_dashboard() {
        let home = lumo_tools::testing::test_home();
        let root = tempfile::tempdir().unwrap();
        // SAFETY: test_home holds the environment lock.
        unsafe {
            std::env::set_var("LUMO_CREDENTIALS", "file");
        }
        // Something answering where the dashboard says it is: no new one is started.
        let dash = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let dash_url = format!(
            "http://127.0.0.1:{}/#token=d",
            dash.local_addr().unwrap().port()
        );
        std::fs::create_dir_all(home.path().join("hunt")).unwrap();
        std::fs::write(home.path().join("hunt/dashboard.url"), &dash_url).unwrap();

        let page = serve(root.path().to_path_buf(), 0, Hooks::default())
            .await
            .unwrap();
        let token = page.url.split("#token=").nth(1).unwrap().to_string();
        let (status, _) = call(&page.url, "GET", "/api/dashboard", "wrong", "").await;
        assert_eq!(status, 401);
        let (status, v) = call(&page.url, "GET", "/api/dashboard", &token, "").await;
        assert_eq!(status, 200);
        assert_eq!(v["url"], dash_url.as_str());
    }

    #[tokio::test]
    // The lock keeps other tests off `LUMO_HOME` for the whole test, awaits included.
    async fn serves_state_and_takes_feedback_with_the_token_only() {
        let _home = lumo_tools::testing::test_home();
        let root = tempfile::tempdir().unwrap();
        // SAFETY: test_home holds the environment lock.
        unsafe {
            std::env::set_var("LUMO_CREDENTIALS", "file");
        }
        let mut state = State::default();
        state.merge(
            "errors",
            vec![serde_json::from_value(json!({"key": "E-1", "title": "boom"})).unwrap()],
            Severity::Warning,
            (None, None),
            1,
        );
        state.save(root.path()).unwrap();

        let page = serve(root.path().to_path_buf(), 0, Hooks::default())
            .await
            .unwrap();
        let token = page.url.split("#token=").nth(1).unwrap().to_string();
        assert_eq!(url(root.path()).as_deref(), Some(page.url.as_str()));

        let (status, _) = call(&page.url, "GET", "/api/state", "wrong", "").await;
        assert_eq!(status, 401);
        let (status, v) = call(&page.url, "GET", "/api/state", &token, "").await;
        assert_eq!(status, 200);
        assert_eq!(v["incidents"][0]["key"], "errors:E-1");
        assert_eq!(
            (v["configured"].as_bool(), v["setup"].as_bool()),
            (Some(false), Some(false))
        );

        let (status, v) = call(
            &page.url,
            "POST",
            "/api/feedback",
            &token,
            r#"{"key": "E-1", "verdict": "not_a_problem", "note": "expected"}"#,
        )
        .await;
        assert_eq!((status, v["key"].as_str()), (200, Some("errors:E-1")));
        let (_, v) = call(
            &page.url,
            "GET",
            "/api/incident?key=errors%3AE-1",
            &token,
            "",
        )
        .await;
        assert_eq!(v["incident"]["status"], "muted");
        assert_eq!(v["incident"]["feedback"][0]["note"], "expected");

        let (status, v) = call(
            &page.url,
            "POST",
            "/api/config",
            &token,
            r#"{"sources": []}"#,
        )
        .await;
        assert_eq!(
            (status, v["error"].as_str()),
            (400, Some("add at least one source"))
        );
        let (status, _) = call(
            &page.url,
            "POST",
            "/api/config",
            &token,
            r#"{"sources": [{"name": "a", "server": "s", "tool": "t", "bogus": 1}]}"#,
        )
        .await;
        assert_eq!(status, 400);
        let good = r#"{"alerts": {"desktop": true}, "interval": "15m", "sources": [
            {"args": {"project": "web"}, "tool": "list_issues", "server": "sentry", "name": "web"}]}"#;
        let (status, _) = call(&page.url, "POST", "/api/config", &token, good).await;
        assert_eq!(status, 200);
        let path = root.path().join(hunt::FILE);
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(lumo_core::trust::is_trusted(&path));
        let order: Vec<usize> = [
            "\"interval\"",
            "\"sources\"",
            "\"name\"",
            "\"tool\"",
            "\"alerts\"",
        ]
        .iter()
        .map(|k| written.find(k).unwrap())
        .collect();
        assert!(order.windows(2).all(|w| w[0] < w[1]), "{written}");
        let (status, _) = call(&page.url, "GET", "/api/setup", &token, "").await;
        assert_eq!(status, 409);
        let (status, _) = call(&page.url, "POST", "/api/preview", &token, good).await;
        assert_eq!(status, 409);

        // A pasted secret is stored for this project, never shown, and fills `${NAME}`.
        let (status, _) = call(
            &page.url,
            "POST",
            "/api/secret",
            &token,
            r#"{"name": "9BAD", "value": "x"}"#,
        )
        .await;
        assert_eq!(status, 400);
        let (status, v) = call(
            &page.url,
            "POST",
            "/api/secret",
            &token,
            r#"{"name": "HUNT_TEST_HOOK", "value": "https://hooks.example/abc"}"#,
        )
        .await;
        assert_eq!((status, v["stored"].as_str()), (200, Some("file")));
        let (_, v) = call(
            &page.url,
            "GET",
            "/api/env?names=HUNT_TEST_HOOK,HUNT_TEST_NONE",
            &token,
            "",
        )
        .await;
        assert_eq!(
            v,
            json!({"HUNT_TEST_HOOK": "stored", "HUNT_TEST_NONE": false})
        );
        assert_eq!(
            crate::hunt::secret(root.path(), "HUNT_TEST_HOOK").as_deref(),
            Some("https://hooks.example/abc")
        );
        let other = tempfile::tempdir().unwrap();
        assert_eq!(crate::hunt::secret(other.path(), "HUNT_TEST_HOOK"), None);

        let mut c = TcpStream::connect(page.url[7..].split('/').next().unwrap())
            .await
            .unwrap();
        c.write_all(
            format!(
                "GET /api/state HTTP/1.1\r\nHost: evil.example\r\nX-Lumo-Token: {token}\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
        let mut out = String::new();
        c.read_to_string(&mut out).await.unwrap();
        assert!(out.starts_with("HTTP/1.1 403"), "{out}");

        // Without a running hunt, there's nobody to poll, fix or ask.
        let (status, v) = call(&page.url, "GET", "/api/state", &token, "").await;
        assert!(v["desk"].is_null());
        assert_eq!(status, 200);
        let (status, _) = call(&page.url, "POST", "/api/fix", &token, r#"{"key": "E-1"}"#).await;
        assert_eq!(status, 409);

        drop(page);
        assert!(url(root.path()).is_none());

        // The running hunt's page queues polls and fixes, and answers the fix agent.
        let (desk, mut asked) = crate::hunt_desk::Desk::new(true);
        let desk = Arc::new(desk);
        let hooks = Hooks {
            desk: Some(desk.clone()),
            ..Hooks::default()
        };
        let page = serve(root.path().to_path_buf(), 0, hooks).await.unwrap();
        let token = page.url.split("#token=").nth(1).unwrap().to_string();
        let post = |path: &'static str, body: &'static str| {
            let (url, token) = (page.url.clone(), token.clone());
            async move { call(&url, "POST", path, &token, body).await.0 }
        };
        assert_eq!(post("/api/poll", r#"{"source": "nope"}"#).await, 400);
        assert_eq!(post("/api/poll", r#"{"source": "web"}"#).await, 200);
        assert_eq!(desk.take_polls(), ["web"]);
        assert_eq!(post("/api/fix", r#"{"key": "E-404"}"#).await, 404);
        assert_eq!(
            post(
                "/api/fix",
                r#"{"key": "E-1", "note": "use the existing worktree"}"#
            )
            .await,
            200
        );
        let fb = &State::load(root.path()).incidents[0].feedback;
        assert_eq!(fb.last().unwrap().note, "use the existing worktree");
        desk.started("errors:E-1", "web");
        desk.step("errors:E-1", "bash__run yarn test · exit 0");

        let d = desk.clone();
        let asking = tokio::spawn(async move {
            d.ask("errors:E-1", "bash__run", "rm -rf dist", "deletes files")
                .await
        });
        let a = asked.recv().await.unwrap();
        let (_, v) = call(&page.url, "GET", "/api/state", &token, "").await;
        assert_eq!(v["desk"]["can_fix"], true);
        assert_eq!(v["desk"]["queued"], json!(["errors:E-1"]));
        assert_eq!(v["desk"]["waiting"][0]["subject"], "rm -rf dist");
        assert_eq!(
            v["desk"]["fixing"][0]["steps"][0]["text"],
            "bash__run yarn test · exit 0"
        );
        let answer = format!(r#"{{"id": {}, "approve": true}}"#, a.id);
        let (status, _) = call(&page.url, "POST", "/api/approve", &token, &answer).await;
        assert_eq!(status, 200);
        assert!(asking.await.unwrap());
        let (status, _) = call(&page.url, "POST", "/api/approve", &token, &answer).await;
        assert_eq!(status, 410);

        let d = desk.clone();
        let asking = tokio::spawn(async move { d.question("errors:E-1", "Which is right?").await });
        let a = asked.recv().await.unwrap();
        let (_, v) = call(&page.url, "GET", "/api/state", &token, "").await;
        assert_eq!(v["desk"]["waiting"][0]["question"], true);
        let answer = format!(
            r#"{{"id": {}, "approve": true, "text": "The first."}}"#,
            a.id
        );
        let (status, _) = call(&page.url, "POST", "/api/approve", &token, &answer).await;
        assert_eq!(status, 200);
        assert_eq!(asking.await.unwrap().as_deref(), Some("The first."));

        // A fix that failed the hunt's own check offers to change the command, in hunt.json.
        std::fs::write(
            root.path().join(hunt::FILE),
            r#"{"sources": [{"name": "web", "server": "sentry", "tool": "list_issues"}],
                "fix": {"repos": [{"name": "web", "path": "/src/web", "gitlab": "g/web", "test": "yarn test"}],
                        "gitlab": {"token": "${GITLAB_TOKEN}"}}}"#,
        )
        .unwrap();
        let mut state = State::load(root.path());
        state.incidents[0].fix = Some(hunt::FixRecord {
            status: hunt::FixStatus::Failed,
            at: 1,
            repo: "web".into(),
            branch: None,
            mr: None,
            note: hunt::test_failed_note("yarn test", Path::new("/tmp/w"), "yarn: not found"),
            session: None,
        });
        state.save(root.path()).unwrap();
        // Not from a hunt.json nobody trusted: it names the commands.
        let (_, v) = call(&page.url, "GET", "/api/incident?key=E-1", &token, "").await;
        assert_eq!(v["check"], Value::Null);
        let body = r#"{"repo": "web", "test": ". ~/.profile && yarn test"}"#;
        assert_eq!(post("/api/test", body).await, 409);
        assert!(!lumo_core::trust::is_trusted(&root.path().join(hunt::FILE)));
        lumo_core::trust::trust(&root.path().join(hunt::FILE)).unwrap();
        let (_, v) = call(&page.url, "GET", "/api/incident?key=E-1", &token, "").await;
        assert_eq!(v["check"], json!({"repo": "web", "test": "yarn test"}));
        assert_eq!(post("/api/test", body).await, 200);
        let text = std::fs::read_to_string(root.path().join(hunt::FILE)).unwrap();
        assert!(
            text.contains(r#""test": ". ~/.profile && yarn test""#),
            "{text}"
        );
        assert!(text.contains("${GITLAB_TOKEN}"), "{text}");
        assert!(lumo_core::trust::is_trusted(&root.path().join(hunt::FILE)));
        assert_eq!(
            post("/api/test", r#"{"repo": "nope", "test": "x"}"#).await,
            400
        );
    }

    #[test]
    fn decodes_query_values() {
        assert_eq!(percent_decode("errors%3AE-1"), "errors:E-1");
        assert_eq!(percent_decode("a+b%2"), "a b%2");
    }

    #[test]
    fn only_tries_tools_that_read() {
        for name in ["list_issues", "queryLokiLogs", "search", "get-alerts"] {
            assert!(tryable(Effect::Execute, name), "{name}");
        }
        for name in ["create_issue", "listen", "getaway", "delete_list"] {
            assert!(!tryable(Effect::Execute, name), "{name}");
        }
        assert!(tryable(Effect::Read, "anything"));
    }

    #[tokio::test]
    async fn a_connect_that_ends_after_shutdown_starts_nothing() {
        let root = tempfile::tempdir().unwrap();
        let page = serve(root.path().to_path_buf(), 0, Hooks::default())
            .await
            .unwrap();
        let server = Server {
            root: root.path().to_path_buf(),
            token: String::new(),
            hosts: [String::new(), String::new()],
            mcp: Default::default(),
            hooks: Hooks::default(),
            preview: Default::default(),
            connecting: Default::default(),
            started: page.started.clone(),
        };
        page.shutdown().await;
        assert!(server.restart_mcp().await.is_none());
        assert!(server.started.lock().await.list.is_empty());
        assert!(server.mcp.read().unwrap().is_none());
    }
}
