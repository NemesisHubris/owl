//! Proton Mail through Proton Mail Bridge, as an MCP server on stdin and stdout:
//! `lumo mcp serve proton-mail`, which `lumo mcp add proton-mail` sets up. Bridge decrypts mail
//! on this machine and serves it over IMAP and SMTP on 127.0.0.1; nothing here leaves it.
//!
//! Settings come from the environment: `BRIDGE_USERNAME`, `BRIDGE_PASSWORD` (the password Bridge
//! shows, not the account's), `BRIDGE_IMAP_PORT`, `BRIDGE_SMTP_PORT`, and `BRIDGE_IMAP_SECURITY`
//! and `BRIDGE_SMTP_SECURITY` (`starttls` or `ssl`; Bridge can use a different one for each).
//! `BRIDGE_SECURITY` sets both.
//! Ported from Lumo Desktop's built-in connector, with the same tools.

use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use async_imap::types::Fetch;
use chrono::{Duration as Days, NaiveDate, Utc};
use futures::TryStreamExt;
use lettre::message::{Mailbox, MultiPart, SinglePart};
use lettre::transport::smtp::authentication::Credentials;
use lettre::transport::smtp::client::{Tls, TlsParameters};
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use mail_parser::{Address, MessageParser};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::verify_server_name;
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::server::ParsedCertificate;
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::{TlsConnector, client::TlsStream};

const HOST: &str = "127.0.0.1";
const IO_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_MESSAGES: usize = 50;
const DEFAULT_MESSAGES: usize = 20;
const DEFAULT_RECENT_DAYS: u64 = 30;
const MAX_RECENT_DAYS: u64 = 365;
const MAX_MESSAGE_BYTES: usize = 1024 * 1024;
const MAX_BODY_CHARS: usize = 100_000;
const MAX_HTML_CHARS: usize = 250_000;

type Session = async_imap::Session<TlsStream<TcpStream>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Security {
    StartTls,
    /// TLS from the start ("SSL" in Bridge's settings).
    Tls,
}

impl FromStr for Security {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "" | "starttls" | "start_tls" => Ok(Security::StartTls),
            "ssl" | "tls" => Ok(Security::Tls),
            other => Err(format!(
                "connection security must be starttls or ssl, not `{other}`"
            )),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub username: String,
    pub password: String,
    pub imap_port: u16,
    pub smtp_port: u16,
    pub imap_security: Security,
    pub smtp_security: Security,
}

impl Config {
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Config, String> {
        let need = |k: &str, what: &str| {
            var(k)
                .filter(|v| !v.trim().is_empty())
                .ok_or_else(|| format!("{what} isn't set ({k})"))
        };
        let port = |k: &str, default: u16| match var(k).filter(|v| !v.trim().is_empty()) {
            None => Ok(default),
            Some(v) => v
                .trim()
                .parse::<u16>()
                .ok()
                .filter(|p| *p > 0)
                .ok_or_else(|| format!("{k} must be a port number, not `{v}`")),
        };
        let both = var("BRIDGE_SECURITY").unwrap_or_default();
        let security = |k: &str| var(k).unwrap_or_else(|| both.clone()).parse::<Security>();
        Ok(Config {
            username: need("BRIDGE_USERNAME", "the Bridge username")?
                .trim()
                .to_string(),
            password: need("BRIDGE_PASSWORD", "the Bridge password")?,
            imap_port: port("BRIDGE_IMAP_PORT", 1143)?,
            smtp_port: port("BRIDGE_SMTP_PORT", 1025)?,
            imap_security: security("BRIDGE_IMAP_SECURITY")?,
            smtp_security: security("BRIDGE_SMTP_SECURITY")?,
        })
    }

    fn from_env() -> Result<Config, String> {
        Config::from_vars(|k| std::env::var(k).ok())
    }
}

// ---------------------------------------------------------------- the MCP server

const INSTRUCTIONS: &str = "Proton Mail, through Proton Mail Bridge on this machine. Messages are \
named by mailbox and UID: list or search to find them, then read one. Mailboxes include INBOX, \
Sent, Drafts, Archive, Spam, Trash, Starred and All Mail; labels are under Labels/ and folders \
under Folders/.";

fn tools() -> Value {
    let read_only = json!({ "readOnlyHint": true });
    json!([
        {
            "name": "list_messages",
            "title": "List messages",
            "description": "List recently received messages in a mailbox, newest first. Defaults to the last 30 days.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "mailbox": { "type": "string", "default": "INBOX" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": MAX_MESSAGES, "default": DEFAULT_MESSAGES },
                    "days": { "type": "integer", "minimum": 1, "maximum": MAX_RECENT_DAYS, "default": DEFAULT_RECENT_DAYS, "description": "Only messages received within this many days" }
                }
            },
            "annotations": read_only
        },
        {
            "name": "search_messages",
            "title": "Search messages",
            "description": "Search a mailbox by sender, recipient, subject, text, date or unread state, newest first.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "mailbox": { "type": "string", "default": "INBOX" },
                    "text": { "type": "string" },
                    "from": { "type": "string" },
                    "to": { "type": "string" },
                    "subject": { "type": "string" },
                    "since": { "type": "string", "description": "Inclusive date, YYYY-MM-DD" },
                    "before": { "type": "string", "description": "Exclusive date, YYYY-MM-DD" },
                    "unread": { "type": "boolean" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": MAX_MESSAGES, "default": DEFAULT_MESSAGES }
                }
            },
            "annotations": read_only
        },
        {
            "name": "read_message",
            "title": "Read message",
            "description": "Read one message by mailbox and UID, as plain text, HTML or both.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "mailbox": { "type": "string", "default": "INBOX" },
                    "uid": { "type": "integer", "minimum": 1 },
                    "format": { "type": "string", "enum": ["text", "html", "both"], "default": "text", "description": "HTML comes as source, not rendered" }
                },
                "required": ["uid"]
            },
            "annotations": read_only
        },
        {
            "name": "send_email",
            "title": "Send email",
            "description": "Send an email from the Bridge account: plain text, optionally with an HTML alternative.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "to": { "type": "array", "items": { "type": "string" }, "minItems": 1 },
                    "cc": { "type": "array", "items": { "type": "string" } },
                    "bcc": { "type": "array", "items": { "type": "string" } },
                    "subject": { "type": "string" },
                    "body": { "type": "string", "description": "The plain-text body, also the fallback for HTML" },
                    "html_body": { "type": "string", "description": "An HTML alternative" }
                },
                "required": ["to", "subject", "body"]
            },
            "annotations": { "readOnlyHint": false, "destructiveHint": false, "openWorldHint": true }
        }
    ])
}

async fn call(config: &Config, name: &str, args: &Value) -> Result<Value, String> {
    match name {
        "list_messages" => {
            let mailbox = string_arg(args, "mailbox").unwrap_or("INBOX");
            let query = recent_since_query(recent_days_arg(args)?);
            let (session, uids) = message_uids(config, mailbox, &query, limit_arg(args)?).await?;
            summaries(session, mailbox, &uids).await
        }
        "search_messages" => {
            let mailbox = string_arg(args, "mailbox").unwrap_or("INBOX");
            let query = search_query(args)?;
            let (session, uids) = message_uids(config, mailbox, &query, limit_arg(args)?).await?;
            summaries(session, mailbox, &uids).await
        }
        "read_message" => read_message(config, args).await,
        "send_email" => {
            let message = outgoing(&config.username, args)?;
            let sent = timeout(IO_TIMEOUT, smtp(config)?.send(message))
                .await
                .map_err(|_| "sending timed out".to_string())?
                .map_err(|e| connection_error("SMTP", &e.to_string()))?;
            Ok(json!({ "sent": sent.is_positive() }))
        }
        other => Err(format!("no tool `{other}`")),
    }
}

/// Answer one JSON-RPC message; `None` for notifications.
async fn handle(config: &Result<Config, String>, msg: Value) -> Option<Value> {
    let id = msg.get("id").cloned()?;
    let params = &msg["params"];
    let result = match msg["method"].as_str().unwrap_or("") {
        "initialize" => json!({
            "protocolVersion": params["protocolVersion"].as_str().unwrap_or("2025-06-18"),
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "proton-mail", "title": "Proton Mail", "version": env!("CARGO_PKG_VERSION") },
            "instructions": INSTRUCTIONS
        }),
        "tools/list" => json!({ "tools": tools() }),
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            let out = match config {
                Ok(c) => call(c, name, &args).await,
                Err(e) => Err(format!("{e}; set Proton Mail up again with /mcp")),
            };
            match out {
                Ok(v) => json!({
                    "content": [{ "type": "text", "text": serde_json::to_string_pretty(&v).unwrap_or_default() }],
                    "structuredContent": v
                }),
                Err(e) => json!({ "content": [{ "type": "text", "text": e }], "isError": true }),
            }
        }
        "ping" => json!({}),
        m => {
            return Some(json!({ "jsonrpc": "2.0", "id": id,
                "error": { "code": -32601, "message": format!("no method {m}") } }));
        }
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

/// `lumo mcp serve proton-mail`: newline-delimited JSON-RPC on stdin and stdout, calls answered
/// as they finish.
pub async fn serve() -> anyhow::Result<()> {
    let config = Arc::new(Config::from_env());
    if let Err(e) = config.as_ref() {
        eprintln!("proton-mail: {e}");
    }
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
    let writer = tokio::spawn(async move {
        let mut out = tokio::io::stdout();
        while let Some(v) = rx.recv().await {
            let mut line = v.to_string();
            line.push('\n');
            if out.write_all(line.as_bytes()).await.is_err() || out.flush().await.is_err() {
                break;
            }
        }
    });
    let mut lines = tokio::io::BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await? {
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let (config, tx) = (config.clone(), tx.clone());
        tokio::spawn(async move {
            if let Some(reply) = handle(&config, msg).await {
                let _ = tx.send(reply);
            }
        });
    }
    drop(tx);
    let _ = writer.await;
    Ok(())
}

// ---------------------------------------------------------------- IMAP and SMTP

async fn connect_imap(config: &Config) -> Result<Session, String> {
    let tcp = timeout(IO_TIMEOUT, TcpStream::connect((HOST, config.imap_port)))
        .await
        .map_err(|_| "IMAP connection timed out; is Proton Mail Bridge running?".to_string())?
        .map_err(|e| connection_error("IMAP", &e.to_string()))?;
    let name = ServerName::try_from(HOST).expect("an IP address");
    let tls = match config.imap_security {
        Security::Tls => timeout(IO_TIMEOUT, tls_connector()?.connect(name, tcp))
            .await
            .map_err(|_| format!("IMAP TLS handshake timed out. {}", security_hint("IMAP")))?
            .map_err(|e| connection_error("IMAP TLS", &e.to_string()))?,
        Security::StartTls => {
            let mut client = async_imap::Client::new(tcp);
            timeout(IO_TIMEOUT, client.read_response())
                .await
                .map_err(|_| format!("IMAP greeting timed out. {}", security_hint("IMAP")))?
                .map_err(|e| connection_error("IMAP", &e.to_string()))?
                .ok_or("Bridge closed the IMAP connection before greeting")?;
            timeout(
                IO_TIMEOUT,
                client.run_command_and_check_ok("STARTTLS", None),
            )
            .await
            .map_err(|_| format!("IMAP STARTTLS timed out. {}", security_hint("IMAP")))?
            .map_err(|e| connection_error("IMAP STARTTLS", &e.to_string()))?;
            timeout(
                IO_TIMEOUT,
                tls_connector()?.connect(name, client.into_inner()),
            )
            .await
            .map_err(|_| format!("IMAP TLS handshake timed out. {}", security_hint("IMAP")))?
            .map_err(|e| connection_error("IMAP TLS", &e.to_string()))?
        }
    };
    let mut client = async_imap::Client::new(tls);
    if config.imap_security == Security::Tls {
        timeout(IO_TIMEOUT, client.read_response())
            .await
            .map_err(|_| format!("IMAP greeting timed out. {}", security_hint("IMAP")))?
            .map_err(|e| connection_error("IMAP", &e.to_string()))?
            .ok_or("Bridge closed the IMAP connection before greeting")?;
    }
    timeout(IO_TIMEOUT, client.login(&config.username, &config.password))
        .await
        .map_err(|_| "IMAP sign-in timed out".to_string())?
        .map_err(|(e, _)| connection_error("IMAP sign-in", &e.to_string()))
}

/// Bridge serves a self-signed certificate, which only macOS adds to the system's trust store,
/// so the chain isn't checked, only that the certificate names [`HOST`]. That's safe only
/// because the connection never leaves this machine.
#[derive(Debug)]
struct BridgeCertificate(Arc<CryptoProvider>);

impl ServerCertVerifier for BridgeCertificate {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        verify_server_name(&ParsedCertificate::try_from(end_entity)?, server_name)?;
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

fn tls_connector() -> Result<TlsConnector, String> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("couldn't set up TLS: {e}"))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(BridgeCertificate(provider)))
        .with_no_client_auth();
    Ok(TlsConnector::from(Arc::new(config)))
}

fn smtp(config: &Config) -> Result<AsyncSmtpTransport<Tokio1Executor>, String> {
    let params = TlsParameters::builder(HOST.into())
        .dangerous_accept_invalid_certs(true)
        .build()
        .map_err(|e| connection_error("SMTP TLS", &e.to_string()))?;
    let tls = match config.smtp_security {
        Security::StartTls => Tls::Required(params),
        Security::Tls => Tls::Wrapper(params),
    };
    Ok(
        AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(HOST)
            .port(config.smtp_port)
            .tls(tls)
            .credentials(Credentials::new(
                config.username.clone(),
                config.password.clone(),
            ))
            .timeout(Some(IO_TIMEOUT))
            .build(),
    )
}

fn connection_error(service: &str, error: &str) -> String {
    let lower = error.to_ascii_lowercase();
    if lower.contains("connection refused") {
        format!(
            "{service}: the connection was refused; make sure Proton Mail Bridge is running and \
             the port is the one it shows"
        )
    } else if lower.contains("authentication") || lower.contains("invalid credentials") {
        format!(
            "{service}: Bridge refused the username or password (use the password Bridge shows, \
             not your Proton password): {error}"
        )
    } else if ["tls", "corrupt", "handshake", "eof", "unexpected"]
        .iter()
        .any(|w| lower.contains(w))
    {
        format!("{service}: {error}. {}", security_hint(service))
    } else {
        format!("{service}: {error}")
    }
}

/// A client using the wrong one of STARTTLS and SSL tends to fail oddly or wait for an answer.
fn security_hint(service: &str) -> String {
    let service = service.split(' ').next().unwrap_or(service);
    format!("Check that {service} security (STARTTLS or SSL) is the one Bridge shows for {service}")
}

async fn select(session: &mut Session, mailbox: &str) -> Result<(), String> {
    timeout(IO_TIMEOUT, session.select(mailbox))
        .await
        .map_err(|_| "opening the mailbox timed out".to_string())?
        .map_err(|e| format!("couldn't open mailbox `{mailbox}`: {e}"))?;
    Ok(())
}

async fn message_uids(
    config: &Config,
    mailbox: &str,
    query: &str,
    limit: usize,
) -> Result<(Session, Vec<u32>), String> {
    let mut session = connect_imap(config).await?;
    select(&mut session, mailbox).await?;
    let found = timeout(IO_TIMEOUT, session.uid_search(query))
        .await
        .map_err(|_| "the search timed out".to_string())?
        .map_err(|e| format!("the search failed: {e}"))?;
    let mut uids: Vec<u32> = found.into_iter().collect();
    uids.sort_unstable_by(|a, b| b.cmp(a));
    uids.truncate(limit);
    Ok((session, uids))
}

async fn summaries(mut session: Session, mailbox: &str, uids: &[u32]) -> Result<Value, String> {
    if uids.is_empty() {
        let _ = timeout(IO_TIMEOUT, session.logout()).await;
        return Ok(json!({ "mailbox": mailbox, "messages": [] }));
    }
    let set = uids
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let stream = timeout(
        IO_TIMEOUT,
        session.uid_fetch(
            set,
            "(UID FLAGS RFC822.SIZE INTERNALDATE BODY.PEEK[HEADER])",
        ),
    )
    .await
    .map_err(|_| "fetching headers timed out".to_string())?
    .map_err(|e| format!("fetching headers failed: {e}"))?;
    let fetches: Vec<Fetch> = timeout(IO_TIMEOUT, stream.try_collect())
        .await
        .map_err(|_| "reading headers timed out".to_string())?
        .map_err(|e| format!("reading headers failed: {e}"))?;
    let mut messages: Vec<(i64, Value)> = fetches.iter().filter_map(summary).collect();
    messages.sort_by(|(at, a), (bt, b)| {
        bt.cmp(at)
            .then_with(|| b["uid"].as_u64().cmp(&a["uid"].as_u64()))
    });
    let _ = timeout(IO_TIMEOUT, session.logout()).await;
    let messages: Vec<Value> = messages.into_iter().map(|(_, m)| m).collect();
    Ok(json!({ "mailbox": mailbox, "messages": messages }))
}

async fn read_message(config: &Config, args: &Value) -> Result<Value, String> {
    let mailbox = string_arg(args, "mailbox").unwrap_or("INBOX");
    let format = read_format(args)?;
    let uid = args["uid"]
        .as_u64()
        .filter(|u| *u > 0 && *u <= u32::MAX as u64)
        .ok_or("uid must be a positive integer")?;
    let mut session = connect_imap(config).await?;
    select(&mut session, mailbox).await?;
    let query = format!("(UID FLAGS RFC822.SIZE INTERNALDATE BODY.PEEK[]<0.{MAX_MESSAGE_BYTES}>)");
    let stream = timeout(IO_TIMEOUT, session.uid_fetch(uid.to_string(), query))
        .await
        .map_err(|_| "reading the message timed out".to_string())?
        .map_err(|e| format!("reading the message failed: {e}"))?;
    let fetches: Vec<Fetch> = timeout(IO_TIMEOUT, stream.try_collect())
        .await
        .map_err(|_| "reading the message timed out".to_string())?
        .map_err(|e| format!("reading the message failed: {e}"))?;
    let _ = timeout(IO_TIMEOUT, session.logout()).await;
    let fetch = fetches.first().ok_or("no message with that UID")?;
    let body = fetch.body().ok_or("the message has no body")?;
    full_message(body, fetch.uid, fetch.size, fetch.internal_date(), format)
        .ok_or_else(|| "couldn't read the message".to_string())
}

// ---------------------------------------------------------------- arguments and messages

fn string_arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())
}

fn limit_arg(args: &Value) -> Result<usize, String> {
    let limit = args["limit"].as_u64().unwrap_or(DEFAULT_MESSAGES as u64) as usize;
    if !(1..=MAX_MESSAGES).contains(&limit) {
        return Err(format!("limit must be between 1 and {MAX_MESSAGES}"));
    }
    Ok(limit)
}

fn recent_days_arg(args: &Value) -> Result<u64, String> {
    let days = args["days"].as_u64().unwrap_or(DEFAULT_RECENT_DAYS);
    if !(1..=MAX_RECENT_DAYS).contains(&days) {
        return Err(format!("days must be between 1 and {MAX_RECENT_DAYS}"));
    }
    Ok(days)
}

fn recent_since_query(days: u64) -> String {
    let since = Utc::now().date_naive() - Days::days(days as i64);
    format!("SINCE {}", since.format("%d-%b-%Y"))
}

fn quote(value: &str) -> Result<String, String> {
    if value.contains(['\r', '\n', '\0']) {
        return Err("search values can't contain line breaks".into());
    }
    Ok(format!(
        "\"{}\"",
        value.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

fn imap_date(value: &str) -> Result<String, String> {
    NaiveDate::parse_from_str(value, "%Y-%m-%d")
        .map(|d| d.format("%d-%b-%Y").to_string())
        .map_err(|_| "dates must be YYYY-MM-DD".to_string())
}

fn search_query(args: &Value) -> Result<String, String> {
    let mut terms = vec![];
    for (key, command) in [
        ("text", "TEXT"),
        ("from", "FROM"),
        ("to", "TO"),
        ("subject", "SUBJECT"),
    ] {
        if let Some(v) = string_arg(args, key) {
            terms.push(format!("{command} {}", quote(v)?));
        }
    }
    if let Some(v) = string_arg(args, "since") {
        terms.push(format!("SINCE {}", imap_date(v)?));
    }
    if let Some(v) = string_arg(args, "before") {
        terms.push(format!("BEFORE {}", imap_date(v)?));
    }
    if args["unread"].as_bool() == Some(true) {
        terms.push("UNSEEN".into());
    }
    if terms.is_empty() {
        terms.push("ALL".into());
    }
    let query = terms.join(" ");
    Ok(if query.is_ascii() {
        query
    } else {
        format!("CHARSET UTF-8 {query}")
    })
}

#[derive(Clone, Copy)]
enum Format {
    Text,
    Html,
    Both,
}

fn read_format(args: &Value) -> Result<Format, String> {
    match args["format"].as_str().unwrap_or("text") {
        "text" => Ok(Format::Text),
        "html" => Ok(Format::Html),
        "both" => Ok(Format::Both),
        other => Err(format!("format must be text, html or both, not `{other}`")),
    }
}

fn mailboxes(args: &Value, key: &str, required: bool) -> Result<Vec<Mailbox>, String> {
    let values = args.get(key).and_then(Value::as_array);
    if required && values.is_none_or(Vec::is_empty) {
        return Err(format!("{key} needs at least one address"));
    }
    values
        .into_iter()
        .flatten()
        .map(|v| {
            let a = v
                .as_str()
                .ok_or(format!("{key} must be a list of strings"))?;
            Mailbox::from_str(a).map_err(|e| format!("`{a}` in {key} isn't an address: {e}"))
        })
        .collect()
}

fn outgoing(username: &str, args: &Value) -> Result<Message, String> {
    let subject = string_arg(args, "subject").ok_or("subject is required")?;
    let body = string_arg(args, "body").ok_or("body is required")?;
    let html = string_arg(args, "html_body");
    if body.chars().count() > MAX_BODY_CHARS {
        return Err(format!("the body is over {MAX_BODY_CHARS} characters"));
    }
    if html.is_some_and(|h| h.chars().count() > MAX_HTML_CHARS) {
        return Err(format!("the HTML body is over {MAX_HTML_CHARS} characters"));
    }
    let from = Mailbox::from_str(username)
        .map_err(|e| format!("the Bridge username isn't an address: {e}"))?;
    let mut b = Message::builder().from(from).subject(subject);
    for a in mailboxes(args, "to", true)? {
        b = b.to(a);
    }
    for a in mailboxes(args, "cc", false)? {
        b = b.cc(a);
    }
    for a in mailboxes(args, "bcc", false)? {
        b = b.bcc(a);
    }
    match html {
        Some(h) => b.multipart(
            MultiPart::alternative()
                .singlepart(SinglePart::plain(body.to_string()))
                .singlepart(SinglePart::html(h.to_string())),
        ),
        None => b.singlepart(SinglePart::plain(body.to_string())),
    }
    .map_err(|e| format!("couldn't build the email: {e}"))
}

fn addresses(a: Option<&Address<'_>>) -> Vec<Value> {
    a.into_iter()
        .flat_map(Address::iter)
        .map(|a| json!({ "name": a.name.as_deref(), "address": a.address.as_deref() }))
        .collect()
}

fn summary(fetch: &Fetch) -> Option<(i64, Value)> {
    let header = fetch.header()?;
    let m = MessageParser::default().parse(header)?;
    let received = fetch.internal_date();
    let flags: Vec<String> = fetch.flags().map(|f| format!("{f:?}")).collect();
    Some((
        received.as_ref().map_or(i64::MIN, |d| d.timestamp()),
        json!({
            "uid": fetch.uid,
            "size": fetch.size,
            "from": addresses(m.from()),
            "to": addresses(m.to()),
            "subject": m.subject(),
            "date": m.date().map(|d| d.to_rfc3339()),
            "received_at": received.map(|d| d.to_rfc3339()),
            "message_id": m.message_id(),
            "flags": flags,
        }),
    ))
}

fn full_message(
    raw: &[u8],
    uid: Option<u32>,
    size: Option<u32>,
    received: Option<chrono::DateTime<chrono::FixedOffset>>,
    format: Format,
) -> Option<Value> {
    let cut = raw.len() >= MAX_MESSAGE_BYTES;
    let m = MessageParser::default().parse(raw)?;
    let text = m.body_text(0).unwrap_or_default();
    let text_cut = cut || text.chars().count() > MAX_BODY_CHARS;
    let text: String = text.chars().take(MAX_BODY_CHARS).collect();
    let html = m
        .html_part(0)
        .is_some_and(|p| matches!(p.body, mail_parser::PartType::Html(_)))
        .then(|| m.body_html(0))
        .flatten();
    let html_cut = cut
        || html
            .as_ref()
            .is_some_and(|h| h.chars().count() > MAX_HTML_CHARS);
    let html: Option<String> = html.map(|h| h.chars().take(MAX_HTML_CHARS).collect());
    let mut v = json!({
        "uid": uid,
        "size": size,
        "from": addresses(m.from()),
        "to": addresses(m.to()),
        "cc": addresses(m.cc()),
        "subject": m.subject(),
        "date": m.date().map(|d| d.to_rfc3339()),
        "received_at": received.map(|d| d.to_rfc3339()),
        "message_id": m.message_id(),
        "has_html": html.is_some(),
        "has_attachments": m.attachment_count() > 0,
        "raw_truncated": cut,
    });
    let f = v.as_object_mut()?;
    match (format, html) {
        (Format::Text, _) | (Format::Html, None) => {
            f.insert("format".into(), json!("text"));
            f.insert("body".into(), json!(text));
            f.insert("truncated".into(), json!(text_cut));
            if matches!(format, Format::Html) {
                f.insert("html_unavailable".into(), json!(true));
            }
        }
        (Format::Html, Some(h)) => {
            f.insert("format".into(), json!("html"));
            f.insert("body".into(), json!(h));
            f.insert("truncated".into(), json!(html_cut));
        }
        (Format::Both, h) => {
            f.insert("format".into(), json!("both"));
            f.insert("body_text".into(), json!(text));
            f.insert("body_html".into(), json!(h));
            f.insert("text_truncated".into(), json!(text_cut));
            f.insert("html_truncated".into(), json!(html_cut));
        }
    }
    Some(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k| pairs.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone())
    }

    #[test]
    fn settings_come_from_the_environment_with_bridges_defaults() {
        let c = Config::from_vars(vars(&[
            ("BRIDGE_USERNAME", " me@proton.me "),
            ("BRIDGE_PASSWORD", "pw"),
            ("BRIDGE_SMTP_SECURITY", "ssl"),
        ]))
        .unwrap();
        assert_eq!(c.username, "me@proton.me");
        assert_eq!((c.imap_port, c.smtp_port), (1143, 1025));
        assert_eq!(
            (c.imap_security, c.smtp_security),
            (Security::StartTls, Security::Tls)
        );
        let e = Config::from_vars(vars(&[("BRIDGE_USERNAME", "me")])).unwrap_err();
        assert!(e.contains("BRIDGE_PASSWORD"), "{e}");
        let e = Config::from_vars(vars(&[
            ("BRIDGE_USERNAME", "me"),
            ("BRIDGE_PASSWORD", "pw"),
            ("BRIDGE_IMAP_PORT", "imap"),
        ]))
        .unwrap_err();
        assert!(e.contains("port"), "{e}");
    }

    #[test]
    fn searches_are_quoted_dated_and_declare_utf8_when_needed() {
        let q = search_query(&json!({
            "from": "alice@example.com", "subject": "a \"quote\"", "since": "2026-09-01", "unread": true
        }))
        .unwrap();
        assert_eq!(
            q,
            "FROM \"alice@example.com\" SUBJECT \"a \\\"quote\\\"\" SINCE 01-Sep-2026 UNSEEN"
        );
        assert_eq!(
            search_query(&json!({"subject": "Rückfrage"})).unwrap(),
            "CHARSET UTF-8 SUBJECT \"Rückfrage\""
        );
        assert!(search_query(&json!({"text": "x\r\nUID SEARCH ALL"})).is_err());
        assert!(search_query(&json!({"since": "09/01/2026"})).is_err());
        assert_eq!(search_query(&json!({})).unwrap(), "ALL");
    }

    #[test]
    fn messages_are_read_bounded_and_outgoing_html_has_a_text_part() {
        let raw = b"From: Alice <alice@example.com>\r\nTo: bob@example.com\r\nSubject: Hi\r\n\r\nHello Bob";
        let v = full_message(raw, Some(7), None, None, Format::Both).unwrap();
        assert_eq!(v["body_text"], "Hello Bob");
        assert_eq!(v["from"][0]["address"], "alice@example.com");
        assert_eq!(v["text_truncated"], false);
        let v = full_message(raw, Some(7), None, None, Format::Html).unwrap();
        assert_eq!(v["html_unavailable"], true);

        let m = outgoing(
            "me@proton.me",
            &json!({"to": ["x@example.com"], "subject": "s", "body": "b", "html_body": "<p>b</p>"}),
        )
        .unwrap();
        let text = String::from_utf8(m.formatted()).unwrap();
        assert!(text.contains("multipart/alternative") && text.contains("text/plain"));
        assert!(
            outgoing(
                "me@proton.me",
                &json!({"to": [], "subject": "s", "body": "b"})
            )
            .is_err()
        );
        assert!(
            outgoing(
                "me@proton.me",
                &json!({"to": ["nope"], "subject": "s", "body": "b"})
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn the_server_lists_its_tools_and_says_what_is_missing() {
        let init = handle(
            &Err("the Bridge password isn't set".into()),
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}}),
        )
        .await
        .unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
        let list = handle(
            &Err(String::new()),
            json!({"id": 2, "method": "tools/list"}),
        )
        .await
        .unwrap();
        let names: Vec<_> = list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            names,
            [
                "list_messages",
                "search_messages",
                "read_message",
                "send_email"
            ]
        );
        let call = handle(
            &Err("the Bridge password isn't set (BRIDGE_PASSWORD)".into()),
            json!({"id": 3, "method": "tools/call", "params": {"name": "list_messages"}}),
        )
        .await
        .unwrap();
        assert_eq!(call["result"]["isError"], true);
        assert!(
            call["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("/mcp")
        );
        assert!(
            handle(
                &Err(String::new()),
                json!({"method": "notifications/initialized"})
            )
            .await
            .is_none()
        );
    }

    #[tokio::test]
    async fn starttls_comes_before_the_password() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind((HOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            s.write_all(b"* OK test bridge\r\n").await.unwrap();
            let mut r = BufReader::new(s);
            let mut req = String::new();
            r.read_line(&mut req).await.unwrap();
            let tag = req.split_whitespace().next().unwrap().to_string();
            r.into_inner()
                .write_all(format!("{tag} BAD no STARTTLS\r\n").as_bytes())
                .await
                .unwrap();
            req
        });
        let config = Config {
            username: "bridge-user".into(),
            password: "secret-password".into(),
            imap_port: port,
            smtp_port: 1025,
            imap_security: Security::StartTls,
            smtp_security: Security::StartTls,
        };
        assert!(connect_imap(&config).await.is_err());
        let req = server.await.unwrap();
        assert!(req.contains("STARTTLS"), "{req:?}");
        assert!(!req.contains("bridge-user") && !req.contains("secret-password"));
    }
}
