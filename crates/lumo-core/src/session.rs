//! Local session storage: one JSONL file of hash-chained trace entries per session, under
//! `$LUMO_HOME/sessions/<project>/`. Checkpoints are signed with a per-device Ed25519 key.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use ed25519_dalek::SigningKey;
use lumo_llm::{ChatMessage, ToolCall};
use lumo_trace::{CHECKPOINT_KIND, ChainWriter, Entry, Report, SESSION_KIND};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{lumo_home, now_ms};

pub const FORMAT_VERSION: u32 = 1;

pub struct Session {
    id: String,
    path: PathBuf,
    file: File,
    chain: ChainWriter,
    key: SigningKey,
    header: Value,
    last_signed: Option<u64>,
    dirty_since_checkpoint: bool,
}

#[derive(Debug, Clone)]
pub struct SessionSummary {
    pub id: String,
    pub path: PathBuf,
    pub modified: std::time::SystemTime,
    /// The name the user gave it, or else its first prompt's first line.
    pub title: String,
    /// The name the user gave it (`/rename`), if any.
    pub name: Option<String>,
    pub model: String,
    pub entries: usize,
    /// (parent session id, entry the fork branched from)
    pub parent: Option<(String, u64)>,
}

/// Create the folder (and its parents) closed to everyone but the user, and make an existing one
/// so (Owl): a transcript holds whatever the model read, including secrets.
fn private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // The folder, and `sessions` above it when that is where it is; never anything else.
        // A failure to tighten one isn't a reason to lose the session.
        let closed = std::fs::Permissions::from_mode(0o700);
        let _ = std::fs::set_permissions(dir, closed.clone());
        if let Some(up) = dir
            .parent()
            .filter(|p| p.file_name().is_some_and(|n| n == "sessions"))
        {
            let _ = std::fs::set_permissions(up, closed);
        }
    }
    Ok(())
}

/// A transcript file, created for appending, readable by the user only.
fn create_private(path: &Path) -> std::io::Result<File> {
    let mut o = OpenOptions::new();
    o.create_new(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(path)
}

pub(crate) fn project_dir(root: &Path) -> PathBuf {
    let canon = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let slug: String = canon
        .display()
        .to_string()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    lumo_home()
        .join("sessions")
        .join(slug.trim_start_matches('-'))
}

/// Where subagents' sessions go: beside the project's own, but out of `list`, so they don't show
/// up in `lumo sessions`, get resumed by `-c` or synced as conversations of their own.
fn subagent_dir(root: &Path) -> PathBuf {
    project_dir(root).join("subagents")
}

/// The file of the subagent session `id` (a subagent's, or a hunt's triage).
pub fn find_subagent(root: &Path, id: &str) -> Option<PathBuf> {
    let short = id.get(..8)?;
    let suffix = format!("_{short}.jsonl");
    std::fs::read_dir(subagent_dir(root))
        .ok()?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().ends_with(&suffix))
                && read_entries(p).is_ok_and(|e| {
                    e.first()
                        .and_then(|h| h.body.get("session_id"))
                        .and_then(Value::as_str)
                        == Some(id)
                })
        })
}

/// The device signing key, created on first use.
pub fn device_key() -> Result<SigningKey> {
    let path = lumo_home().join("keys").join("device.ed25519");
    if let Ok(hex_key) = std::fs::read_to_string(&path) {
        return parse_device_key(&hex_key);
    }
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    let dir = path.parent().context("the data folder has no parent")?;
    std::fs::create_dir_all(dir)?;
    // Written in full under a name of its own, then linked into place, which fails if another
    // process (or another session of `lumo acp`) got there first: then theirs is the key, and
    // nobody reads a half-written one.
    let tmp = dir.join(format!(".device.{}.tmp", uuid::Uuid::new_v4()));
    let written = (|| -> std::io::Result<()> {
        let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        f.write_all(hex::encode(key.to_bytes()).as_bytes())?;
        f.sync_all()
    })();
    let linked = written.and_then(|()| std::fs::hard_link(&tmp, &path));
    let _ = std::fs::remove_file(&tmp);
    match linked {
        Ok(()) => Ok(key),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            parse_device_key(&std::fs::read_to_string(&path)?)
        }
        Err(e) => Err(e.into()),
    }
}

fn parse_device_key(hex_key: &str) -> Result<SigningKey> {
    let bytes: [u8; 32] = hex::decode(hex_key.trim())
        .ok()
        .and_then(|b| b.try_into().ok())
        .context("corrupt device key")?;
    Ok(SigningKey::from_bytes(&bytes))
}

pub fn sha256_hex(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

pub fn read_entries(path: &Path) -> Result<Vec<Entry>> {
    Ok(read_entries_lossy(path)?.0)
}

/// The entries of a session file, and how many lines were skipped because they are not entries
/// (a write a crash cut short, a damaged line). One bad line no longer makes the whole session
/// unreadable. A skipped line in the middle leaves a gap in the chain, which `verify` reports,
/// and `Session::open` refuses such a session.
pub fn read_entries_lossy(path: &Path) -> Result<(Vec<Entry>, usize)> {
    let f = File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut entries = Vec::new();
    let mut skipped = 0;
    for line in BufReader::new(f).lines() {
        let line = match line {
            Ok(line) => line,
            // Bytes that aren't text: that line only. Any other error is the file itself.
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                skipped += 1;
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str(&line) {
            Ok(entry) => entries.push(entry),
            Err(_) => skipped += 1,
        }
    }
    Ok((entries, skipped))
}

/// Whether the file's last byte is a newline (an empty file counts), so an entry appended to it
/// starts a line of its own even when a crash cut the last write short.
fn ends_with_newline(path: &Path) -> Result<bool> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let mut f = File::open(path)?;
    if f.metadata()?.len() == 0 {
        return Ok(true);
    }
    f.seek(SeekFrom::End(-1))?;
    let mut last = [0u8; 1];
    f.read_exact(&mut last)?;
    Ok(last[0] == b'\n')
}

impl Session {
    pub fn create(
        root: &Path,
        provider: &str,
        model: &str,
        system_prompt: &str,
        tools: &[String],
        harness: &str,
    ) -> Result<Self> {
        Self::create_in(
            &project_dir(root),
            root,
            provider,
            model,
            system_prompt,
            tools,
            harness,
            false,
        )
    }

    /// A new session for a subagent, kept apart from the project's sessions.
    pub fn create_subagent(
        root: &Path,
        provider: &str,
        model: &str,
        system_prompt: &str,
        tools: &[String],
        harness: &str,
    ) -> Result<Self> {
        Self::create_in(
            &subagent_dir(root),
            root,
            provider,
            model,
            system_prompt,
            tools,
            harness,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn create_in(
        dir: &Path,
        root: &Path,
        provider: &str,
        model: &str,
        system_prompt: &str,
        tools: &[String],
        harness: &str,
        subagent: bool,
    ) -> Result<Self> {
        private_dir(dir)?;
        let id = uuid::Uuid::new_v4().to_string();
        let path = dir.join(format!("{}_{}.jsonl", now_ms(), &id[..8]));
        let key = device_key()?;
        let file = create_private(&path)?;
        let mut header = json!({
            "session_id": id,
            "format": FORMAT_VERSION,
            "agent": concat!("lumo-code/", env!("CARGO_PKG_VERSION")),
            "cwd": root.canonicalize().unwrap_or_else(|_| root.to_path_buf()),
            "git_head": git_head(root),
            "provider": provider,
            "model": model,
            "system_prompt": system_prompt,
            "system_prompt_sha256": sha256_hex(system_prompt),
            "tools": tools,
            "harness": harness,
            "device_key": hex::encode(key.verifying_key().as_bytes()),
        });
        if subagent {
            header["subagent"] = json!(true);
        }
        let mut s = Self {
            chain: ChainWriter::new(id.clone()),
            id,
            path,
            file,
            key,
            header: header.clone(),
            last_signed: None,
            dirty_since_checkpoint: false,
        };
        s.append(SESSION_KIND, header)?;
        Ok(s)
    }

    /// Open an existing session for appending. Refuses chains that fail verification.
    pub fn open(path: &Path) -> Result<(Self, Vec<Entry>)> {
        let entries = read_entries(path)?;
        if entries.is_empty() {
            bail!("session {} has no readable entries", path.display());
        }
        let report = lumo_trace::verify(&entries);
        if !report.is_valid() {
            bail!(
                "session {} failed verification: {}",
                path.display(),
                report
                    .problems
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("; ")
            );
        }
        let id = report.session_id.clone().expect("valid chain has id");
        // Owl: a checkpoint carries the key it was signed with, so a whole fake chain verifies by
        // itself. Only the key the session started with, and this device's own, count.
        let own = hex::encode(device_key()?.verifying_key().as_bytes());
        let started = entries[0].body.get("device_key").and_then(Value::as_str);
        if let Some(stranger) = report
            .signers
            .iter()
            .find(|k| Some(k.as_str()) != started && **k != own)
        {
            bail!(
                "session {} is signed with a key ({}…) that is neither the one it started with nor this device's, so it isn't opened",
                path.display(),
                &stranger[..stranger.len().min(12)]
            );
        }
        let mut file = OpenOptions::new().append(true).open(path)?;
        if !ends_with_newline(path)? {
            file.write_all(b"\n")?;
        }
        let s = Self {
            chain: ChainWriter::resume(id.clone(), &entries),
            id,
            path: path.to_path_buf(),
            file,
            key: device_key()?,
            header: entries[0].body.clone(),
            last_signed: report.signed_through,
            dirty_since_checkpoint: report.unsigned_tail() > 0,
        };
        Ok((s, entries))
    }

    /// Branch a new session from entry `at` of a parent session. The new header links to that
    /// entry's hash, and the parent's conversation up to `at` is replayed into the new chain so
    /// the branch is self-contained.
    pub fn fork(root: &Path, parent: &[Entry], at: u64) -> Result<(Self, Vec<Entry>)> {
        let base = parent.first().context("parent session is empty")?;
        let branch = parent
            .iter()
            .find(|e| e.seq == at)
            .with_context(|| format!("parent has no entry {at}"))?;
        let dir = project_dir(root);
        private_dir(&dir)?;
        let id = uuid::Uuid::new_v4().to_string();
        let path = dir.join(format!("{}_{}.jsonl", now_ms(), &id[..8]));
        let key = device_key()?;
        let file = create_private(&path)?;
        let mut header = base.body.clone();
        header["session_id"] = json!(id);
        header["agent"] = json!(concat!("lumo-code/", env!("CARGO_PKG_VERSION")));
        header["git_head"] = json!(git_head(root));
        header["device_key"] = json!(hex::encode(key.verifying_key().as_bytes()));
        header["parent"] = json!({
            "session_id": base.body.get("session_id"),
            "seq": at,
            "head": branch.hash,
        });
        let mut s = Self {
            chain: ChainWriter::new(id.clone()),
            id,
            path,
            file,
            key,
            header: header.clone(),
            last_signed: None,
            dirty_since_checkpoint: false,
        };
        s.append(SESSION_KIND, header)?;
        for e in replayable(parent, at) {
            s.append(&e.kind, e.body.clone())?;
        }
        s.checkpoint()?;
        let entries = read_entries(&s.path)?;
        Ok((s, entries))
    }

    /// All entries written so far.
    pub fn read_all(&self) -> Result<Vec<Entry>> {
        read_entries(&self.path)
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn header(&self) -> &Value {
        &self.header
    }

    pub fn device_key_hex(&self) -> String {
        hex::encode(self.key.verifying_key().as_bytes())
    }

    pub fn entries(&self) -> u64 {
        self.chain.len()
    }

    pub fn head(&self) -> &str {
        self.chain.head()
    }

    pub fn signed_through(&self) -> Option<u64> {
        self.last_signed
    }

    fn write(&mut self, e: &Entry) -> Result<()> {
        let mut line = serde_json::to_string(e)?;
        line.push('\n');
        self.file.write_all(line.as_bytes())?;
        self.file.flush()?;
        Ok(())
    }

    pub fn append(&mut self, kind: &str, body: Value) -> Result<()> {
        // The chain moves only once the line is on disk, so a failed write leaves memory and
        // file in step and the session still verifies.
        let mut next = self.chain.clone();
        let e = next.append(now_ms(), kind, body);
        self.write(&e)?;
        self.chain = next;
        self.dirty_since_checkpoint = true;
        Ok(())
    }

    /// Sign the head if anything was appended since the last checkpoint.
    pub fn checkpoint(&mut self) -> Result<()> {
        if !self.dirty_since_checkpoint {
            return Ok(());
        }
        let signed = self.chain.len().checked_sub(1);
        let mut next = self.chain.clone();
        if let Some(e) = next.checkpoint(now_ms(), &self.key) {
            self.write(&e)?;
            self.chain = next;
            self.last_signed = signed;
            self.dirty_since_checkpoint = false;
        }
        Ok(())
    }
}

/// Parent entries a fork at `at` carries over (the conversation, not headers or signatures).
fn replayable(parent: &[Entry], at: u64) -> impl Iterator<Item = &Entry> {
    parent
        .iter()
        .filter(move |e| e.seq <= at && e.kind != SESSION_KIND && e.kind != CHECKPOINT_KIND)
}

/// The entry to fork from to undo the `n`th-last user message (1 = the last one), and that
/// message's text.
pub fn rewind_point(entries: &[Entry], n: usize) -> Option<(u64, String)> {
    let user = entries
        .iter()
        .filter(|e| e.kind == "user")
        .nth_back(n.max(1) - 1)?;
    let text = user
        .body
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    Some((user.seq.checked_sub(1)?, text))
}

fn parent_link(header: &Value) -> Option<(String, u64, String)> {
    let p = header.get("parent")?;
    Some((
        p.get("session_id")?.as_str()?.to_string(),
        p.get("seq")?.as_u64()?,
        p.get("head")?.as_str()?.to_string(),
    ))
}

fn git_head(root: &Path) -> Option<String> {
    let out = std::process::Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(root)
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Rebuild the model conversation from trace entries. Tool calls left without a result (crash or
/// interrupt) get a synthetic one so the history stays valid for the API.
pub fn messages_from_entries(entries: &[Entry]) -> Vec<ChatMessage> {
    messages_keeping_images(entries, 0)
}

/// [`messages_from_entries`], keeping the newest `keep` images as the live session did (see
/// `agent::retire_images`).
pub(crate) fn messages_keeping_images(entries: &[Entry], keep: usize) -> Vec<ChatMessage> {
    let mut msgs = Vec::new();
    if let Some(p) = entries
        .first()
        .and_then(|e| e.body.get("system_prompt"))
        .and_then(Value::as_str)
    {
        msgs.push(ChatMessage::System {
            content: p.to_string(),
        });
    }
    let mut open: Vec<String> = Vec::new();
    let close_open = |msgs: &mut Vec<ChatMessage>, open: &mut Vec<String>| {
        for id in open.drain(..) {
            msgs.push(ChatMessage::Tool {
                tool_call_id: id,
                content: "Error: interrupted before completion".into(),
            });
        }
    };
    for e in entries {
        let text = || {
            e.body
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        match e.kind.as_str() {
            "user" => {
                close_open(&mut msgs, &mut open);
                if e.body.get("steer").and_then(Value::as_bool) != Some(true) {
                    crate::agent::retire_images(&mut msgs, keep);
                }
                let attachments: Vec<crate::mentions::Attachment> = e
                    .body
                    .get("attachments")
                    .and_then(|a| serde_json::from_value(a.clone()).ok())
                    .unwrap_or_default();
                let refs: Vec<crate::ImageRef> = e
                    .body
                    .get("images")
                    .and_then(|a| serde_json::from_value(a.clone()).ok())
                    .unwrap_or_default();
                let context: Vec<String> = e
                    .body
                    .get("context")
                    .and_then(|c| serde_json::from_value(c.clone()).ok())
                    .unwrap_or_default();
                let (images, missing) = crate::agent::load_images(&refs);
                let runs: Vec<crate::shell::Run> = e
                    .body
                    .get("shell")
                    .and_then(|r| serde_json::from_value(r.clone()).ok())
                    .unwrap_or_default();
                let mut content = crate::hooks::with_context(
                    crate::shell::with_runs(
                        crate::mentions::model_content(&text(), &attachments),
                        &runs,
                    ),
                    &context,
                );
                if missing > 0 {
                    content.push_str(&format!(
                        "\n\n({missing} attached image(s) are no longer available)"
                    ));
                }
                let notes: Vec<String> = e
                    .body
                    .get("notes")
                    .and_then(|n| serde_json::from_value(n.clone()).ok())
                    .unwrap_or_default();
                crate::notes::append(&mut content, &notes);
                msgs.push(ChatMessage::User { content, images });
            }
            "assistant" => {
                close_open(&mut msgs, &mut open);
                let tool_calls: Vec<ToolCall> = e
                    .body
                    .get("tool_calls")
                    .cloned()
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_default();
                open = tool_calls.iter().map(|c| c.id.clone()).collect();
                let refs: Vec<crate::ImageRef> = e
                    .body
                    .get("images")
                    .and_then(|a| serde_json::from_value(a.clone()).ok())
                    .unwrap_or_default();
                let mut content = text();
                if !refs.is_empty() {
                    let notes: Vec<String> = e
                        .body
                        .get("notes")
                        .and_then(|n| serde_json::from_value(n.clone()).ok())
                        .unwrap_or_default();
                    crate::notes::append(&mut content, &notes);
                }
                msgs.push(ChatMessage::Assistant {
                    content,
                    tool_calls,
                    reasoning: None,
                    images: vec![],
                });
            }
            "tool_result" => {
                let id = e
                    .body
                    .get("call_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                open.retain(|o| *o != id);
                let content = e
                    .body
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                msgs.push(ChatMessage::Tool {
                    tool_call_id: id,
                    content,
                });
            }
            "meter" => {
                let id = e.body.get("call_id").and_then(Value::as_str);
                if let (
                    Some(ChatMessage::Tool {
                        tool_call_id,
                        content,
                    }),
                    Some(text),
                ) = (msgs.last_mut(), e.body.get("text").and_then(Value::as_str))
                    && Some(tool_call_id.as_str()) == id
                {
                    crate::notes::append(content, &[text.to_string()]);
                }
            }
            "compaction" => {
                if let Some(keep) = e.body.get("cleared_keep").and_then(Value::as_u64) {
                    crate::compaction::clear_old_tool_results(&mut msgs, keep as usize);
                }
                if let Some(summary) = e.body.get("summary").and_then(Value::as_str) {
                    let kept = e.body.get("kept").and_then(Value::as_u64).unwrap_or(0) as usize;
                    let system = msgs
                        .iter()
                        .take_while(|m| matches!(m, ChatMessage::System { .. }))
                        .count();
                    // `keep_head`: a summary of the end of the conversation (/rewind) leaves
                    // that many messages before it as they were.
                    let head =
                        e.body.get("keep_head").and_then(Value::as_u64).unwrap_or(0) as usize;
                    let tail = msgs.split_off(msgs.len().saturating_sub(kept).max(system + head));
                    msgs.truncate(system + head);
                    msgs.push(crate::compaction::summary_message(summary));
                    msgs.extend(tail);
                }
            }
            "reload" => {
                if let (Some(prompt), Some(ChatMessage::System { content })) = (
                    e.body.get("system_prompt").and_then(Value::as_str),
                    msgs.first_mut(),
                ) {
                    *content = prompt.to_string();
                }
            }
            _ => {}
        }
    }
    close_open(&mut msgs, &mut open);
    msgs
}

pub fn list(root: &Path) -> Vec<SessionSummary> {
    let Ok(rd) = std::fs::read_dir(project_dir(root)) else {
        return vec![];
    };
    let mut out: Vec<SessionSummary> = rd
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
        .filter_map(|e| summarize(&e.path()))
        .collect();
    out.sort_by_key(|s| std::cmp::Reverse(s.modified));
    out
}

/// The session's name: the latest `name` entry's, unless that one cleared it.
pub fn name_of(entries: &[Entry]) -> Option<String> {
    entries
        .iter()
        .rev()
        .find(|e| e.kind == "name")
        .and_then(|e| e.body.get("name").and_then(Value::as_str))
        .map(str::to_string)
}

/// The session a side chat (`/side`) branched from, if this is one.
pub fn side_of(entries: &[Entry]) -> Option<String> {
    entries
        .iter()
        .rev()
        .find(|e| e.kind == "side")
        .and_then(|e| e.body.get("parent").and_then(Value::as_str))
        .map(str::to_string)
}

fn summarize(path: &Path) -> Option<SessionSummary> {
    // Only the first line, the `name` entries and the first `user` entry are parsed; every other
    // line is just counted, so listing sessions doesn't parse every transcript in full.
    let file = File::open(path).ok()?;
    let mut header: Option<Entry> = None;
    let mut name: Option<String> = None;
    let mut first_user: Option<String> = None;
    let mut count = 0usize;
    for line in BufReader::new(file).lines() {
        let Ok(line) = line else { continue };
        if line.trim().is_empty() {
            continue;
        }
        count += 1;
        if header.is_none() {
            header = Some(serde_json::from_str(&line).ok()?);
            continue;
        }
        let wants_user = first_user.is_none() && line.contains("\"kind\":\"user\"");
        if wants_user || line.contains("\"kind\":\"name\"") {
            let Ok(e) = serde_json::from_str::<Entry>(&line) else {
                continue;
            };
            match e.kind.as_str() {
                // The latest one wins, and one that clears the name leaves none.
                "name" => {
                    name = e
                        .body
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                }
                "user" if first_user.is_none() => {
                    first_user = e
                        .body
                        .get("text")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                }
                _ => {}
            }
        }
    }
    let header = &header?.body;
    let title = name.clone().unwrap_or_else(|| {
        first_user
            .as_deref()
            .map(crate::pasted::unwrap)
            .map(|t| t.lines().next().unwrap_or("").chars().take(80).collect())
            .unwrap_or_else(|| "(empty)".into())
    });
    Some(SessionSummary {
        id: header.get("session_id")?.as_str()?.to_string(),
        path: path.to_path_buf(),
        modified: std::fs::metadata(path).and_then(|m| m.modified()).ok()?,
        title,
        name,
        model: header
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        entries: count,
        parent: parent_link(header).map(|(id, seq, _)| (id, seq)),
    })
}

/// Sessions as a forest: each item is (depth, session), children after their parent.
pub fn tree(root: &Path) -> Vec<(usize, SessionSummary)> {
    let all = list(root);
    let ids: std::collections::HashSet<&str> = all.iter().map(|s| s.id.as_str()).collect();
    let mut out = Vec::new();
    fn walk(
        all: &[SessionSummary],
        parent: &str,
        depth: usize,
        out: &mut Vec<(usize, SessionSummary)>,
    ) {
        let mut kids: Vec<&SessionSummary> = all
            .iter()
            .filter(|s| s.parent.as_ref().is_some_and(|(p, _)| p == parent))
            .collect();
        kids.sort_by_key(|s| s.modified);
        for k in kids {
            out.push((depth, k.clone()));
            walk(all, &k.id, depth + 1, out);
        }
    }
    for s in all.iter().filter(|s| {
        s.parent
            .as_ref()
            .is_none_or(|(p, _)| !ids.contains(p.as_str()))
    }) {
        out.push((0, s.clone()));
        walk(&all, &s.id, 1, &mut out);
    }
    out
}

/// Find a session by id prefix or path.
/// A session by path, id prefix, or name: the whole name, any case, or the start of one.
pub fn find(root: &Path, query: &str) -> Result<PathBuf> {
    let p = Path::new(query);
    if p.exists() {
        return Ok(p.to_path_buf());
    }
    let sessions = list(root);
    let lower = query.to_lowercase();
    let named = |s: &&SessionSummary, whole: bool| {
        s.name.as_deref().is_some_and(|n| {
            let n = n.to_lowercase();
            if whole {
                n == lower
            } else {
                n.starts_with(&lower)
            }
        })
    };
    for matches in [
        sessions
            .iter()
            .filter(|s| s.id.starts_with(query))
            .collect::<Vec<_>>(),
        sessions.iter().filter(|s| named(s, true)).collect(),
        sessions.iter().filter(|s| named(s, false)).collect(),
    ] {
        match matches.len() {
            0 => continue,
            1 => return Ok(matches[0].path.clone()),
            n => bail!("`{query}` matches {n} sessions; use more of the id or name"),
        }
    }
    bail!("no session with an id or name matching `{query}` in this project")
}

#[derive(Debug, Clone, PartialEq)]
pub enum FileStatus {
    /// Current content matches the last recorded write.
    Matches,
    /// Changed after the agent's last write.
    Modified,
    /// Recorded as written but no longer present.
    Missing,
}

#[derive(Debug, Clone)]
pub struct FileCheck {
    pub path: String,
    pub status: FileStatus,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ParentStatus {
    /// The parent entry's hash matches and the replayed conversation is identical.
    Verified,
    /// The parent session file isn't available on this device.
    Missing,
    /// The link or the replayed entries don't match the parent.
    Mismatch(String),
}

#[derive(Debug, Clone)]
pub struct ParentCheck {
    pub session_id: String,
    pub seq: u64,
    pub status: ParentStatus,
}

/// The entries of the session with this id among the files in `dir`.
fn find_in(dir: &Path, session_id: &str) -> Option<Vec<Entry>> {
    let short = &session_id[..session_id.len().min(8)];
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().contains(short))
        .filter_map(|e| read_entries(&e.path()).ok())
        .find(|es| {
            es.first()
                .and_then(|e| e.body.get("session_id"))
                .and_then(Value::as_str)
                == Some(session_id)
        })
}

#[derive(Debug, Clone, PartialEq)]
pub enum SubagentStatus {
    /// The subagent's chain is intact and ends on the hash the session recorded.
    Verified,
    /// Its session file isn't on this device.
    Missing,
    Mismatch(String),
}

#[derive(Debug, Clone)]
pub struct SubagentCheck {
    pub session_id: String,
    pub status: SubagentStatus,
}

fn check_subagent(path: &Path, link: &lumo_tools::TraceLink) -> SubagentCheck {
    let dir = path.parent().map(|d| d.join("subagents"));
    let status = match dir.and_then(|d| find_in(&d, &link.session_id)) {
        None => SubagentStatus::Missing,
        Some(entries) => {
            let report = lumo_trace::verify(&entries);
            if !report.is_valid() {
                SubagentStatus::Mismatch("its own chain is broken".into())
            } else if report.head.as_deref() != Some(link.head.as_str()) {
                SubagentStatus::Mismatch("it doesn't end on the recorded hash".into())
            } else {
                SubagentStatus::Verified
            }
        }
    };
    SubagentCheck {
        session_id: link.session_id.clone(),
        status,
    }
}

fn check_parent(path: &Path, entries: &[Entry]) -> Option<ParentCheck> {
    let (session_id, seq, head) = parent_link(&entries.first()?.body)?;
    let mut check = ParentCheck {
        session_id: session_id.clone(),
        seq,
        status: ParentStatus::Missing,
    };
    let Some(parent) = find_in(path.parent()?, &session_id) else {
        return Some(check);
    };
    let report = lumo_trace::verify(&parent);
    check.status = if !report.is_valid() {
        ParentStatus::Mismatch("the parent session's own chain is broken".into())
    } else if parent
        .iter()
        .find(|e| e.seq == seq)
        .map(|e| e.hash.as_str())
        != Some(head.as_str())
    {
        ParentStatus::Mismatch(format!("parent entry {seq} doesn't have the linked hash"))
    } else {
        let theirs: Vec<(&str, &Value)> = replayable(&parent, seq)
            .map(|e| (e.kind.as_str(), &e.body))
            .collect();
        let ours: Vec<(&str, &Value)> = entries[1..]
            .iter()
            .filter(|e| e.kind != CHECKPOINT_KIND)
            .take(theirs.len())
            .map(|e| (e.kind.as_str(), &e.body))
            .collect();
        if ours == theirs {
            ParentStatus::Verified
        } else {
            ParentStatus::Mismatch("the replayed conversation differs from the parent".into())
        }
    };
    Some(check)
}

pub struct VerifyOutcome {
    pub report: Report,
    pub parent: Option<ParentCheck>,
    pub header: Option<Value>,
    pub files: Vec<FileCheck>,
    pub tool_calls: usize,
    pub approvals: BTreeMap<String, usize>,
    pub subagents: Vec<SubagentCheck>,
}

/// Verify a session file: chain integrity, signatures, and (if `root` is given) whether files the
/// agent wrote still have the content it recorded.
pub fn verify_file(path: &Path, root: Option<&Path>) -> Result<VerifyOutcome> {
    let entries = read_entries(path)?;
    let report = lumo_trace::verify(&entries);
    let mut last_after: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut approvals = BTreeMap::new();
    let mut tool_calls = 0;
    let mut subagents = Vec::new();
    for e in &entries {
        match e.kind.as_str() {
            "tool_result" => {
                tool_calls += 1;
                let links: Vec<lumo_tools::TraceLink> = e
                    .body
                    .get("traces")
                    .and_then(|t| serde_json::from_value(t.clone()).ok())
                    .unwrap_or_default();
                subagents.extend(links.iter().map(|l| check_subagent(path, l)));
                for f in e
                    .body
                    .get("files")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if let Some(p) = f.get("path").and_then(Value::as_str) {
                        last_after.insert(
                            p.to_string(),
                            f.get("after").and_then(Value::as_str).map(str::to_string),
                        );
                    }
                }
            }
            "approval" => {
                let d = e
                    .body
                    .get("decision")
                    .and_then(Value::as_str)
                    .unwrap_or("?")
                    .to_string();
                *approvals.entry(d).or_insert(0) += 1;
            }
            _ => {}
        }
    }
    let base = root.map(Path::to_path_buf).or_else(|| {
        entries
            .first()
            .and_then(|e| e.body.get("cwd"))
            .and_then(Value::as_str)
            .map(PathBuf::from)
    });
    let files = match base {
        Some(base) => last_after
            .into_iter()
            .map(|(p, after)| {
                let current = lumo_tools::file_hash(&base.join(&p));
                let status = match (current, after) {
                    (None, _) => FileStatus::Missing,
                    (Some(c), Some(a)) if c == a => FileStatus::Matches,
                    _ => FileStatus::Modified,
                };
                FileCheck { path: p, status }
            })
            .collect(),
        None => vec![],
    };
    Ok(VerifyOutcome {
        parent: check_parent(path, &entries),
        report,
        header: entries.first().map(|e| e.body.clone()),
        files,
        tool_calls,
        approvals,
        subagents,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn one_damaged_last_line_does_not_make_the_session_unreadable() {
        let _home = lumo_tools::testing::test_home();
        let root = tempfile::tempdir().unwrap();
        let mut s = Session::create(root.path(), "mock", "m", "sys", &[], "lumo").unwrap();
        s.append("user", json!({"text": "hello"})).unwrap();
        s.checkpoint().unwrap();
        let path = s.path().to_path_buf();
        drop(s);
        let (all, skipped) = read_entries_lossy(&path).unwrap();
        assert_eq!(skipped, 0);
        let n = all.len();
        // A crash cut the last write short.
        let mut f = OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(b"{\"seq\":99,\"ts\":1,\"pr").unwrap();
        drop(f);
        let (kept, skipped) = read_entries_lossy(&path).unwrap();
        assert_eq!((kept.len(), skipped), (n, 1));
        assert_eq!(read_entries(&path).unwrap().len(), n);
        // It opens, and what it appends starts a line of its own.
        let (mut s, _) = Session::open(&path).unwrap();
        s.append("user", json!({"text": "again"})).unwrap();
        s.checkpoint().unwrap();
        drop(s);
        let (kept, skipped) = read_entries_lossy(&path).unwrap();
        assert_eq!((kept.len(), skipped), (n + 2, 1));
        Session::open(&path).unwrap();
    }

    #[test]
    fn a_damaged_line_in_the_middle_still_fails_verification() {
        let _home = lumo_tools::testing::test_home();
        let root = tempfile::tempdir().unwrap();
        let mut s = Session::create(root.path(), "mock", "m", "sys", &[], "lumo").unwrap();
        s.append("user", json!({"text": "hello"})).unwrap();
        s.append("user", json!({"text": "again"})).unwrap();
        s.checkpoint().unwrap();
        let path = s.path().to_path_buf();
        drop(s);
        let text = std::fs::read_to_string(&path).unwrap();
        let mut lines: Vec<&str> = text.lines().collect();
        lines[1] = "not json";
        std::fs::write(&path, lines.join("\n") + "\n").unwrap();
        assert_eq!(read_entries_lossy(&path).unwrap().1, 1);
        assert!(Session::open(&path).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_failed_write_leaves_the_chain_where_it_was() {
        let _home = lumo_tools::testing::test_home();
        let root = tempfile::tempdir().unwrap();
        let mut s = Session::create(root.path(), "mock", "m", "sys", &[], "lumo").unwrap();
        s.append("user", json!({"text": "hello"})).unwrap();
        let (entries, head) = (s.entries(), s.head().to_string());
        // A file that is always full.
        let good = std::mem::replace(
            &mut s.file,
            OpenOptions::new().write(true).open("/dev/full").unwrap(),
        );
        assert!(s.append("user", json!({"text": "lost"})).is_err());
        assert_eq!((s.entries(), s.head()), (entries, head.as_str()));
        // Back on a good file, the next entry follows the last one that was written.
        s.file = good;
        s.append("user", json!({"text": "kept"})).unwrap();
        s.checkpoint().unwrap();
        let path = s.path().to_path_buf();
        drop(s);
        assert!(lumo_trace::verify(&read_entries(&path).unwrap()).is_valid());
    }

    #[test]
    fn the_session_list_reads_the_name_and_the_first_message() {
        let _home = lumo_tools::testing::test_home();
        let root = tempfile::tempdir().unwrap();
        let mut s = Session::create(root.path(), "mock", "m", "sys", &[], "lumo").unwrap();
        s.append("user", json!({"text": "first words\nsecond line"}))
            .unwrap();
        s.append("user", json!({"text": "later"})).unwrap();
        let listed = list(root.path());
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].title, "first words");
        assert_eq!(listed[0].name, None);
        assert_eq!(listed[0].model, "m");
        s.append("name", json!({"name": "Renamed"})).unwrap();
        assert_eq!(list(root.path())[0].title, "Renamed");
        // A later entry that clears the name brings the first message back.
        s.append("name", json!({"name": null})).unwrap();
        let listed = list(root.path());
        assert_eq!(
            (listed[0].name.clone(), listed[0].title.as_str()),
            (None, "first words")
        );
        assert_eq!(listed[0].entries, read_entries(s.path()).unwrap().len());
    }

    #[test]
    fn a_session_signed_by_a_stranger_is_not_opened() {
        let _home = lumo_tools::testing::test_home();
        let root = tempfile::tempdir().unwrap();
        let s = Session::create(root.path(), "mock", "m", "sys", &[], "lumo").unwrap();
        let path = s.path().to_path_buf();
        drop(s);
        // Its own: opens.
        Session::open(&path).unwrap();
        // Rewritten from the header on by someone else with a key of their own, a chain that
        // verifies by itself.
        let entries = read_entries(&path).unwrap();
        let mut header = entries[0].body.clone();
        header["device_key"] = json!("00".repeat(32));
        let mut chain = ChainWriter::new(entries[0].body["session_id"].as_str().unwrap());
        let mut forged = vec![chain.append(now_ms(), SESSION_KIND, header)];
        let stranger = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]);
        forged.push(chain.checkpoint(now_ms(), &stranger).unwrap());
        let text: String = forged
            .iter()
            .map(|e| serde_json::to_string(e).unwrap() + "\n")
            .collect();
        let fake = path.with_file_name("fake.jsonl");
        std::fs::write(&fake, text).unwrap();
        let err = Session::open(&fake).err().expect("refused").to_string();
        assert!(err.contains("neither the one it started with"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn transcripts_and_their_folders_are_private_to_the_user() {
        use std::os::unix::fs::PermissionsExt;
        let _home = lumo_tools::testing::test_home();
        let root = tempfile::tempdir().unwrap();
        // A folder made loose by an earlier version is closed again.
        let dir = project_dir(root.path());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let s = Session::create(root.path(), "mock", "m", "sys", &[], "lumo").unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(s.path()), 0o600);
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(dir.parent().unwrap()), 0o700);
        let entries = s.read_all().unwrap();
        let (fork, _) = Session::fork(root.path(), &entries, entries.last().unwrap().seq).unwrap();
        assert_eq!(mode(fork.path()), 0o600);
    }

    use super::*;

    #[test]
    fn sessions_starting_together_share_one_new_device_key() {
        let home = lumo_tools::testing::test_home();
        let keys: Vec<_> = std::thread::scope(|s| {
            let racing: Vec<_> = (0..8).map(|_| s.spawn(device_key)).collect();
            racing
                .into_iter()
                .map(|t| t.join().unwrap().unwrap().to_bytes())
                .collect()
        });
        assert!(keys.iter().all(|k| *k == keys[0]));
        assert_eq!(device_key().unwrap().to_bytes(), keys[0]);
        let left: Vec<_> = std::fs::read_dir(home.path().join("keys"))
            .unwrap()
            .collect();
        assert_eq!(left.len(), 1, "temporary files were left behind");
    }

    #[test]
    fn create_append_reopen_verify() {
        let _home = lumo_tools::testing::test_home();
        let root = tempfile::tempdir().unwrap();

        let mut s =
            Session::create(root.path(), "mock", "m", "sys", &["t".into()], "lumo").unwrap();
        s.append("user", json!({"text": "hi"})).unwrap();
        s.append(
            "assistant",
            json!({"text": "", "tool_calls": [{"id": "c1", "name": "t", "arguments": "{}"}]}),
        )
        .unwrap();
        s.checkpoint().unwrap();
        let path = s.path().to_path_buf();
        drop(s);

        let (mut s, entries) = Session::open(&path).unwrap();
        let msgs = messages_from_entries(&entries);
        assert_eq!(
            msgs.len(),
            4,
            "system, user, assistant, synthetic tool result"
        );
        assert!(matches!(&msgs[3], ChatMessage::Tool { tool_call_id, .. } if tool_call_id == "c1"));
        s.append("user", json!({"text": "more"})).unwrap();
        s.checkpoint().unwrap();

        let out = verify_file(&path, Some(root.path())).unwrap();
        assert!(out.report.is_valid(), "{:?}", out.report.problems);
        assert_eq!(out.report.checkpoints, 2);
        assert_eq!(out.report.unsigned_tail(), 0);
        assert_eq!(list(root.path()).len(), 1);
        assert_eq!(
            find(root.path(), &out.report.session_id.unwrap()[..6]).unwrap(),
            path
        );

        // Tampering is caught on open.
        let text = std::fs::read_to_string(&path)
            .unwrap()
            .replace("\"hi\"", "\"yo\"");
        std::fs::write(&path, text).unwrap();
        assert!(Session::open(&path).is_err());
    }
}
