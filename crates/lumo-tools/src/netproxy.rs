//! A filtering proxy for the commands the model runs, so the sandbox can allow some hosts instead
//! of all or none (an Owl addition). Linux only: it works with bubblewrap's private network.
//!
//! A sandboxed command has no network of its own. Inside it, `owl sandbox-bridge` listens on
//! `127.0.0.1` and hands every connection to a unix socket in the session's scratch folder,
//! where this proxy answers, and it sets `HTTP_PROXY`/`HTTPS_PROXY` for the command. Programs
//! that ignore those variables, or want a port other than 80 or 443 (ssh, databases), simply
//! can't connect.
//!
//! The proxy decides for every connection, from the settings as they are then:
//!
//! - the name must be on the list (`example.com`, or `*.example.com` for the names under it);
//! - a bare IP address, `localhost`, and anything but ports 80 and 443 are refused;
//! - the name is looked up here, and if *any* answer is a loopback, private, link-local (cloud
//!   metadata lives there), shared or otherwise non-public address, the connection is refused.
//!   The connection goes to the address that was checked, so a name can't change its answer
//!   between the check and the connect.
//!
//! A refusal is an HTTP 403 that says which name was refused and why.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream, UnixListener, UnixStream};
use tokio::sync::Semaphore;

use crate::hostlist::{listed, public, valid_name};
use crate::sandbox::Network;

const MAX_HEAD: usize = 16 * 1024;
const MAX_CONNECTIONS: usize = 64;
const HEAD_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_LIFETIME: Duration = Duration::from_secs(30 * 60);

static SOCKET: OnceLock<Result<PathBuf, String>> = OnceLock::new();
static DENIED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Hosts a command tried that the list refused this session (the last few, newest last).
pub fn denied() -> Vec<String> {
    DENIED.lock().map(|d| d.clone()).unwrap_or_default()
}

fn note_denied(host: &str) {
    if let Ok(mut d) = DENIED.lock() {
        d.retain(|h| h != host);
        d.push(host.to_string());
        if d.len() > 10 {
            d.remove(0);
        }
    }
}

/// The unix socket of this process's proxy, started on first use inside `dir`. Needs a running
/// tokio runtime.
pub fn ensure(dir: &Path) -> Result<PathBuf, String> {
    SOCKET.get_or_init(|| start(dir)).clone()
}

fn start(dir: &Path) -> Result<PathBuf, String> {
    let path = dir.join("net.sock");
    // A unix socket's path must fit in about 108 bytes.
    if path.as_os_str().len() > 100 {
        return Err("the scratch folder's path is too long for the proxy's socket".into());
    }
    let _ = std::fs::remove_file(&path);
    let handle = tokio::runtime::Handle::try_current()
        .map_err(|_| "the network proxy needs Owl's runtime".to_string())?;
    let listener = {
        let _guard = handle.enter();
        UnixListener::bind(&path).map_err(|e| format!("can't start the network proxy: {e}"))?
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    handle.spawn(serve(listener));
    Ok(path)
}

async fn serve(listener: UnixListener) {
    let limit = std::sync::Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            continue;
        };
        let Ok(permit) = limit.clone().try_acquire_owned() else {
            // Too many at once: drop this one.
            continue;
        };
        tokio::spawn(async move {
            let _ = tokio::time::timeout(MAX_LIFETIME, handle(stream)).await;
            drop(permit);
        });
    }
}

struct Request {
    /// The host, lower case, and the port.
    host: String,
    port: u16,
    /// For a plain HTTP request: what to send on, in origin form.
    forward: Option<Vec<u8>>,
}

/// Find the end of the request head (the blank line), as an index just past it.
fn head_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4)
}

fn split_host_port(authority: &str, default: u16) -> Option<(String, u16)> {
    if authority.starts_with('[') || authority.contains('@') {
        return None;
    }
    match authority.rsplit_once(':') {
        Some((h, p)) => Some((h.to_ascii_lowercase(), p.parse().ok()?)),
        None => Some((authority.to_ascii_lowercase(), default)),
    }
}

/// Read a request head: `CONNECT host:port`, or a plain `METHOD http://host/path`.
fn parse(head: &[u8]) -> Result<Request, &'static str> {
    let text = std::str::from_utf8(head).map_err(|_| "the request isn't text")?;
    let mut lines = text.split("\r\n");
    let first = lines.next().ok_or("empty request")?;
    let mut parts = first.split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err("a request line of three parts was expected");
    };
    if !version.starts_with("HTTP/1.") {
        return Err("only HTTP/1.x is understood");
    }
    if method == "CONNECT" {
        let (host, port) = split_host_port(target, 443).ok_or("not a host and port")?;
        return Ok(Request {
            host,
            port,
            forward: None,
        });
    }
    let rest = target
        .strip_prefix("http://")
        .ok_or("only http:// and CONNECT are proxied")?;
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = split_host_port(authority, 80).ok_or("not a host and port")?;
    // Origin form, one request, then close: so a second request can't go somewhere else on the
    // same connection, past the check.
    let mut out = format!("{method} {path} {version}\r\n").into_bytes();
    for line in lines {
        if line.is_empty() {
            break;
        }
        let name = line.split(':').next().unwrap_or("").to_ascii_lowercase();
        if matches!(
            name.as_str(),
            "connection" | "proxy-connection" | "proxy-authorization" | "keep-alive" | "upgrade"
        ) {
            continue;
        }
        out.extend_from_slice(line.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"Connection: close\r\n\r\n");
    Ok(Request {
        host,
        port,
        forward: Some(out),
    })
}

enum Verdict {
    Go(Vec<SocketAddr>),
    No(String),
}

async fn decide(host: &str, port: u16) -> Verdict {
    let (everything, hosts) = match crate::sandbox::settings().network {
        Network::Hosts(h) => (false, h),
        Network::On => (true, Vec::new()),
        Network::Off => return Verdict::No("the network is off".into()),
    };
    if !matches!(port, 80 | 443) {
        return Verdict::No(format!("port {port} isn't allowed (80 and 443 are)"));
    }
    if host == "localhost" || !valid_name(host) {
        return Verdict::No("only host names are allowed, not addresses".into());
    }
    if !everything && !listed(host, &hosts) {
        return Verdict::No(format!(
            "it isn't on the list ({}). /sandbox network allow {host} adds it",
            if hosts.is_empty() {
                "empty".to_string()
            } else {
                hosts.join(", ")
            }
        ));
    }
    let found =
        match tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::lookup_host((host, port))).await {
            Ok(Ok(addrs)) => addrs.collect::<Vec<_>>(),
            _ => return Verdict::No("the name didn't resolve".into()),
        };
    if found.is_empty() {
        return Verdict::No("the name didn't resolve".into());
    }
    if let Some(bad) = found.iter().find(|a| !public(a.ip())) {
        return Verdict::No(format!(
            "it points at {}, which isn't a public address",
            bad.ip()
        ));
    }
    Verdict::Go(found)
}

async fn refuse(client: &mut UnixStream, host: &str, why: &str) {
    note_denied(host);
    let body = format!("Owl's sandbox refused {host}: {why}.\n");
    let reply = format!(
        "HTTP/1.1 403 Forbidden\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = client.write_all(reply.as_bytes()).await;
}

async fn handle(mut client: UnixStream) {
    let mut buf = Vec::with_capacity(2048);
    let end = loop {
        if let Some(end) = head_end(&buf) {
            break end;
        }
        if buf.len() > MAX_HEAD {
            return;
        }
        let mut chunk = [0u8; 2048];
        match tokio::time::timeout(HEAD_TIMEOUT, client.read(&mut chunk)).await {
            Ok(Ok(n)) if n > 0 => buf.extend_from_slice(&chunk[..n]),
            _ => return,
        }
    };
    let request = match parse(&buf[..end]) {
        Ok(r) => r,
        Err(why) => {
            refuse(&mut client, "(request)", why).await;
            return;
        }
    };
    let addrs = match decide(&request.host, request.port).await {
        Verdict::Go(a) => a,
        Verdict::No(why) => {
            refuse(&mut client, &request.host, &why).await;
            return;
        }
    };
    let mut upstream = None;
    for addr in addrs {
        if let Ok(Ok(s)) = tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(addr)).await {
            upstream = Some(s);
            break;
        }
    }
    let Some(mut upstream) = upstream else {
        refuse(&mut client, &request.host, "it didn't answer").await;
        return;
    };
    match &request.forward {
        None => {
            if client
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await
                .is_err()
            {
                return;
            }
            // Bytes that came with the head belong to the tunnel.
            if buf.len() > end && upstream.write_all(&buf[end..]).await.is_err() {
                return;
            }
        }
        Some(head) => {
            if upstream.write_all(head).await.is_err() {
                return;
            }
            if buf.len() > end && upstream.write_all(&buf[end..]).await.is_err() {
                return;
            }
        }
    }
    let _ = copy_bidirectional(&mut client, &mut upstream).await;
}

/// Inside the sandbox: listen on `127.0.0.1`, hand every connection to the proxy's socket, and
/// run `program` with the proxy variables set. Returns the program's exit code.
pub async fn bridge(socket: &Path, program: &str, args: &[String]) -> i32 {
    let Ok(listener) = TcpListener::bind(("127.0.0.1", 0)).await else {
        eprintln!("owl sandbox-bridge: can't listen inside the sandbox");
        return 126;
    };
    let Ok(addr) = listener.local_addr() else {
        return 126;
    };
    let socket = socket.to_path_buf();
    tokio::spawn(async move {
        loop {
            let Ok((mut tcp, _)) = listener.accept().await else {
                continue;
            };
            let socket = socket.clone();
            tokio::spawn(async move {
                if let Ok(mut unix) = UnixStream::connect(&socket).await {
                    let _ = copy_bidirectional(&mut tcp, &mut unix).await;
                }
            });
        }
    });
    let url = format!("http://{addr}");
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args);
    for name in [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
    ] {
        cmd.env(name, &url);
    }
    for name in ["NO_PROXY", "no_proxy"] {
        cmd.env(name, "");
    }
    match cmd.status().await {
        Ok(status) => {
            use std::os::unix::process::ExitStatusExt;
            status
                .code()
                .unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
        }
        Err(e) => {
            eprintln!("owl sandbox-bridge: can't run {program}: {e}");
            127
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_read_strictly() {
        let c = parse(b"CONNECT Example.com:443 HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
        assert_eq!((c.host.as_str(), c.port), ("example.com", 443));
        assert!(c.forward.is_none());
        let g = parse(b"GET http://example.com/a?b=1 HTTP/1.1\r\nHost: example.com\r\nProxy-Connection: keep-alive\r\nConnection: keep-alive\r\nX-A: 1\r\n\r\n").unwrap();
        assert_eq!((g.host.as_str(), g.port), ("example.com", 80));
        let sent = String::from_utf8(g.forward.unwrap()).unwrap();
        assert!(sent.starts_with("GET /a?b=1 HTTP/1.1\r\n"), "{sent}");
        assert!(sent.contains("X-A: 1") && sent.ends_with("Connection: close\r\n\r\n"));
        assert!(
            !sent.to_lowercase().contains("keep-alive") && !sent.to_lowercase().contains("proxy-")
        );
        for bad in [
            &b"GET / HTTP/1.1\r\n\r\n"[..],
            b"GET https://example.com/ HTTP/1.1\r\n\r\n",
            b"CONNECT user@example.com:443 HTTP/1.1\r\n\r\n",
            b"CONNECT [::1]:443 HTTP/1.1\r\n\r\n",
            b"CONNECT example.com:99999 HTTP/1.1\r\n\r\n",
            b"CONNECT example.com HTTP/2\r\n\r\n",
            b"GET http://a.com/ HTTP/1.1 extra\r\n\r\n",
        ] {
            assert!(parse(bad).is_err(), "{}", String::from_utf8_lossy(bad));
        }
    }
}
