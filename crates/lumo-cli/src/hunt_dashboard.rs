//! `lumo hunt`: one page for every project attached with `lumo hunt attach`. Each project keeps
//! its own hunt (`lumo hunt start` in it); this shows them together, and starts, stops and opens
//! them. Served on 127.0.0.1 only, behind the same kind of token as a project's page.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;
use lumo_core::hunt::{self, Severity, State, Status};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};

use crate::hunt_page::{
    self, CAT, CSS, Hooks, Page, Request, Response, read_request, respond, same, write_private,
};

const HTML: &str = include_str!("hunt_dashboard/index.html");
const JS: &str = include_str!("hunt_dashboard/app.js");
const EXTRA_CSS: &str = include_str!("hunt_dashboard/dash.css");

/// The port the dashboard tries first, so its link stays the same from day to day.
pub const DEFAULT_PORT: u16 = 7878;
/// Open incidents listed under each project.
const TOP: usize = 3;

fn url_path() -> PathBuf {
    lumo_core::lumo_home().join("hunt").join("dashboard.url")
}

fn url() -> Option<String> {
    let url = std::fs::read_to_string(url_path()).ok()?;
    Some(url.trim().to_string()).filter(|u| !u.is_empty())
}

/// The address in a dashboard link, e.g. `127.0.0.1:7878`.
fn address(url: &str) -> Option<&str> {
    url.strip_prefix("http://")?.split('/').next()
}

/// Whether something is answering at `url`.
async fn answering(url: &str) -> bool {
    let Some(addr) = address(url) else {
        return false;
    };
    matches!(
        tokio::time::timeout(Duration::from_millis(400), TcpStream::connect(addr)).await,
        Ok(Ok(_))
    )
}

struct Dashboard {
    token: String,
    hosts: [String; 2],
    /// Pages this dashboard serves for projects whose hunt isn't running, so their incidents
    /// can still be read. They go when the dashboard does.
    pages: tokio::sync::Mutex<std::collections::HashMap<PathBuf, Page>>,
}

/// A running dashboard. Dropping it stops it.
struct Running {
    url: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.task.abort();
        if url().as_deref() == Some(self.url.as_str()) {
            let _ = std::fs::remove_file(url_path());
        }
    }
}

async fn bind(port: Option<u16>) -> Result<TcpListener> {
    match port {
        Some(p) => Ok(TcpListener::bind(("127.0.0.1", p)).await?),
        None => match TcpListener::bind(("127.0.0.1", DEFAULT_PORT)).await {
            Ok(l) => Ok(l),
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                Ok(TcpListener::bind(("127.0.0.1", 0)).await?)
            }
            Err(e) => Err(e.into()),
        },
    }
}

async fn serve(port: Option<u16>) -> Result<Running> {
    let listener = bind(port).await?;
    let port = listener.local_addr()?.port();
    let token = hex::encode(rand::random::<[u8; 16]>());
    let url = format!("http://127.0.0.1:{port}/#token={token}");
    if let Some(dir) = url_path().parent() {
        std::fs::create_dir_all(dir)?;
    }
    write_private(&url_path(), &url)?;
    let server = std::sync::Arc::new(Dashboard {
        token,
        hosts: [format!("127.0.0.1:{port}"), format!("localhost:{port}")],
        pages: Default::default(),
    });
    let task = tokio::spawn(async move {
        while let Ok((mut conn, _)) = listener.accept().await {
            let server = server.clone();
            tokio::spawn(async move {
                let response = match read_request(&mut conn).await {
                    None => Response::bad("bad request"),
                    Some(r) => server.route(r).await,
                };
                let _ = respond(&mut conn, response).await;
            });
        }
    });
    Ok(Running { url, task })
}

/// The link to `root`'s page, served by the running dashboard, for a project whose hunt isn't
/// running. `None` when no dashboard is running or the project isn't attached to it.
pub async fn hosted_page(root: &Path) -> Option<String> {
    let url = url()?;
    let token = url.split_once("#token=")?.1;
    let root = root.canonicalize().ok()?;
    if !hunt::attached().contains(&root) || !answering(&url).await {
        return None;
    }
    let response = reqwest::Client::new()
        .post(format!("http://{}/api/page", address(&url)?))
        .header("X-Lumo-Token", token)
        .json(&json!({ "path": root.display().to_string() }))
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?;
    let v: Value = response.json().await.ok()?;
    v["url"].as_str().map(String::from)
}

/// `lumo hunt`: show the dashboard that's running, or serve one until ctrl+c.
/// The running dashboard's link, starting one in the background when none answers, so a
/// project's page can send you back to all of them. It runs as `lumo hunt --no-open` would,
/// with its output in `~/.lumo/hunt/dashboard.log`, until it's stopped.
pub async fn ensure_running() -> Result<String> {
    if let Some(url) = url()
        && answering(&url).await
    {
        return Ok(url);
    }
    let dir = lumo_core::lumo_home().join("hunt");
    std::fs::create_dir_all(&dir)?;
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("dashboard.log"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        log.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    let mut cmd = std::process::Command::new(std::env::current_exe()?);
    cmd.args(["hunt", "--no-open"])
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn()?;
    for _ in 0..20 {
        tokio::time::sleep(Duration::from_millis(250)).await;
        if let Some(url) = url()
            && answering(&url).await
        {
            return Ok(url);
        }
        if let Ok(Some(status)) = child.try_wait() {
            anyhow::bail!(
                "the dashboard stopped straight away ({status}); see {}",
                dir.join("dashboard.log").display()
            );
        }
    }
    anyhow::bail!("the dashboard didn't start within 5 seconds")
}

pub async fn open(port: Option<u16>, open_browser: bool) -> Result<()> {
    let show = |url: &str| {
        println!("{url}");
        if open_browser {
            crate::account::open_browser(url);
        }
    };
    if let Some(url) = url()
        && answering(&url).await
        && port.is_none_or(|p| address(&url).is_some_and(|a| a.ends_with(&format!(":{p}"))))
    {
        show(&url);
        return Ok(());
    }
    let running = serve(port).await?;
    show(&running.url);
    let n = hunt::attached().len();
    eprintln!(
        "Serving the dashboard until ctrl+c. {}",
        if n == 0 {
            "No projects are attached yet: run `owl hunt attach` in one."
        } else {
            "Hunts keep running without it."
        }
    );
    let _ = tokio::signal::ctrl_c().await;
    drop(running);
    Ok(())
}

/// `lumo hunt attach`.
pub fn attach(root: &Path) -> Result<()> {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let new = hunt::attach(&root)?;
    println!(
        "{} {} on the hunt dashboard.",
        if new { "Attached" } else { "Already attached:" },
        root.display()
    );
    if !root.join(".lumo/hunt.json").exists() {
        println!("It isn't set up yet: `owl hunt setup` here picks what to watch.");
    } else if hunt::running(&root).is_none() {
        println!(
            "It isn't running: `owl hunt start` here starts it (or start it from the dashboard)."
        );
    }
    println!("`owl hunt` opens the dashboard.");
    Ok(())
}

/// `lumo hunt detach`.
pub fn detach(root: &Path) -> Result<()> {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    if hunt::detach(&root)? {
        println!(
            "Took {} off the hunt dashboard. Its hunt, if running, keeps running.",
            root.display()
        );
    } else {
        println!("{} wasn't attached.", root.display());
    }
    Ok(())
}

/// One project as the dashboard shows it, read from what its hunt keeps on disk.
fn project(root: &Path) -> Value {
    let state = State::load(root);
    let pid = hunt::running(root);
    let open: Vec<_> = state
        .incidents
        .iter()
        .filter(|i| i.status == Status::Open)
        .collect();
    let count = |s: Severity| open.iter().filter(|i| i.severity == s).count();
    let mut top = open.clone();
    top.sort_by_key(|i| {
        (
            std::cmp::Reverse(i.severity),
            std::cmp::Reverse(i.last_seen),
        )
    });
    json!({
        "path": root.display().to_string(),
        "name": root.file_name().map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| root.display().to_string()),
        "exists": root.is_dir(),
        "configured": root.join(".lumo/hunt.json").exists(),
        "running": pid.is_some(),
        "page": pid.and_then(|_| hunt::page_url(root)),
        "themes": {
            "live": state.themes.iter().filter(|t| matches!(t.status,
                hunt::ThemeStatus::Collecting | hunt::ThemeStatus::Briefed | hunt::ThemeStatus::Bet)).count(),
            "briefed": state.themes.iter().filter(|t| t.status == hunt::ThemeStatus::Briefed).count(),
        },
        "sources": state.polled.iter().map(|(name, p)| json!({
            "name": name, "failures": p.failures, "at": p.at,
        })).collect::<Vec<_>>(),
        "open": {
            "critical": count(Severity::Critical),
            "warning": count(Severity::Warning),
            "info": count(Severity::Info),
        },
        "muted": state.incidents.iter().filter(|i| i.status == Status::Muted).count(),
        "resolved": state.incidents.iter().filter(|i| i.status == Status::Resolved).count(),
        "top": top.iter().take(TOP).map(|i| json!({
            "key": i.key, "title": i.title, "severity": i.severity.label(),
            "source": i.source, "last_seen": i.last_seen,
        })).collect::<Vec<_>>(),
    })
}

#[derive(Deserialize)]
struct Which {
    path: String,
}

impl Dashboard {
    async fn route(&self, r: Request) -> Response {
        if !self.hosts.contains(&r.host) {
            return Response::error("403 Forbidden", "this page only answers on 127.0.0.1");
        }
        match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/") => return Response::asset("text/html", HTML),
            ("GET", "/app.js") => return Response::asset("text/javascript", JS),
            ("GET", "/app.css") => return Response::asset("text/css", CSS),
            ("GET", "/dash.css") => return Response::asset("text/css", EXTRA_CSS),
            ("GET", "/cat.svg") => return Response::asset("image/svg+xml", CAT),
            _ if !r.path.starts_with("/api/") => {
                return Response::error("404 Not Found", "not found");
            }
            _ => {}
        }
        if !same(&r.token, &self.token) {
            return Response::error(
                "401 Unauthorized",
                "open the link `owl hunt` prints, with its token",
            );
        }
        match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/api/projects") => Response::ok(projects().await),
            ("POST", "/api/start") => act(&r.body, &["start"]).await,
            ("POST", "/api/stop") => act(&r.body, &["stop"]).await,
            ("POST", "/api/detach") => detach_one(&r.body).await,
            ("POST", "/api/page") => self.page(&r.body).await,
            _ => Response::error("404 Not Found", "not found"),
        }
    }
}

impl Dashboard {
    /// The link to a project's page: the one its running hunt serves, or else one served here,
    /// which shows what the hunt found (polling and fixing need the hunt running).
    async fn page(&self, body: &[u8]) -> Response {
        let root = match attached(body) {
            Ok(p) => p,
            Err(r) => return r,
        };
        if hunt::running(&root).is_some()
            && let Some(url) = hunt::page_url(&root)
        {
            return Response::ok(json!({ "url": url, "live": true }));
        }
        let mut pages = self.pages.lock().await;
        if let Some(page) = pages.get(&root) {
            return Response::ok(json!({ "url": page.url, "live": false }));
        }
        match hunt_page::serve(root.clone(), 0, Hooks::default()).await {
            Ok(page) => {
                let url = page.url.clone();
                pages.insert(root, page);
                Response::ok(json!({ "url": url, "live": false }))
            }
            Err(e) => Response::bad(&e.to_string()),
        }
    }
}

async fn projects() -> Value {
    let list = tokio::task::spawn_blocking(|| {
        hunt::attached()
            .iter()
            .map(|p| project(p))
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();
    json!({ "projects": list, "now": lumo_core::now_ms() })
}

/// The attached project the request names; anything else is refused, so the page can't be used
/// to run `lumo hunt` in an arbitrary directory.
fn attached(body: &[u8]) -> Result<PathBuf, Response> {
    let which: Which =
        serde_json::from_slice(body).map_err(|_| Response::bad("expected {path}"))?;
    hunt::attached()
        .into_iter()
        .find(|p| p.display().to_string() == which.path)
        .ok_or_else(|| Response::bad("that project isn't attached"))
}

/// Run `lumo hunt <args>` in an attached project, as it would be from a terminal there.
async fn act(body: &[u8], args: &[&'static str]) -> Response {
    let root = match attached(body) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let args: Vec<&'static str> = args.to_vec();
    let out = tokio::task::spawn_blocking(move || -> Result<std::process::Output> {
        let exe = std::env::current_exe()?;
        Ok(std::process::Command::new(exe)
            .arg("--cwd")
            .arg(&root)
            .arg("hunt")
            .args(&args)
            .stdin(std::process::Stdio::null())
            .output()?)
    })
    .await;
    match out {
        Ok(Ok(o)) if o.status.success() => Response::ok(json!({
            "message": String::from_utf8_lossy(&o.stdout).trim(),
        })),
        Ok(Ok(o)) => Response::bad(String::from_utf8_lossy(&o.stderr).trim()),
        Ok(Err(e)) => Response::bad(&e.to_string()),
        Err(e) => Response::bad(&e.to_string()),
    }
}

async fn detach_one(body: &[u8]) -> Response {
    match attached(body).map(|p| hunt::detach(&p)) {
        Ok(Ok(_)) => Response::ok(json!({})),
        Ok(Err(e)) => Response::bad(&e.to_string()),
        Err(r) => r,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(method: &str, path: &str, host: &str, token: &str, body: &str) -> Request {
        Request {
            method: method.into(),
            path: path.into(),
            query: String::new(),
            host: host.into(),
            token: token.into(),
            body: body.as_bytes().to_vec(),
        }
    }

    fn dashboard() -> Dashboard {
        Dashboard {
            token: "secret".into(),
            hosts: ["127.0.0.1:7878".into(), "localhost:7878".into()],
            pages: Default::default(),
        }
    }

    async fn status(d: &Dashboard, r: Request) -> String {
        let (mut a, mut b) = tokio::io::duplex(1 << 16);
        let response = d.route(r).await;
        respond(&mut a, response).await.unwrap();
        drop(a);
        let mut out = String::new();
        tokio::io::AsyncReadExt::read_to_string(&mut b, &mut out)
            .await
            .unwrap();
        out.lines().next().unwrap().to_string()
    }

    #[tokio::test]
    async fn the_data_needs_the_token_and_the_right_host() {
        let d = dashboard();
        let host = "127.0.0.1:7878";
        let page = status(&d, request("GET", "/", host, "", "")).await;
        assert!(page.contains("200"), "{page}");
        let no_token = status(&d, request("GET", "/api/projects", host, "nope", "")).await;
        assert!(no_token.contains("401"), "{no_token}");
        let other = status(&d, request("GET", "/", "evil.example", "secret", "")).await;
        assert!(other.contains("403"), "{other}");
        let ok = status(&d, request("GET", "/api/projects", host, "secret", "")).await;
        assert!(ok.contains("200"), "{ok}");
    }

    #[tokio::test]
    async fn only_attached_projects_can_be_started_or_stopped() {
        let d = dashboard();
        let host = "127.0.0.1:7878";
        for path in ["/api/start", "/api/stop", "/api/detach", "/api/page"] {
            let body = r#"{"path": "/definitely/not/attached"}"#;
            let s = status(&d, request("POST", path, host, "secret", body)).await;
            assert!(s.contains("400"), "{path}: {s}");
        }
    }

    #[test]
    fn a_project_is_summarised_from_what_its_hunt_kept() {
        let root = tempfile::tempdir().unwrap();
        let v = project(root.path());
        assert_eq!(v["running"], false);
        assert_eq!(v["configured"], false);
        assert_eq!(v["open"]["critical"], 0);
        assert!(v["top"].as_array().unwrap().is_empty());
    }

    #[test]
    fn reads_the_address_from_a_link() {
        assert_eq!(
            address("http://127.0.0.1:7878/#token=x"),
            Some("127.0.0.1:7878")
        );
        assert_eq!(address("nonsense"), None);
    }
}
