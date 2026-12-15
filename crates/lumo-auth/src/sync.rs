//! Saving sessions to the signed-in account as zero-access Lumo conversations.
//!
//! Each workspace gets a Lumo project (a space with `isProject`), each session a conversation in
//! it, and each turn two messages: the prompt, and the reply with its tool calls and results as v2
//! blocks, so the web app's renderers show them. Everything but the IDs and timestamps is encrypted
//! with the space key before it leaves this machine, as the web app does.
//!
//! Nothing is saved until the model is called: then the project, conversation and prompt go up,
//! and the reply when its turn ends. Like the web app, messages are only ever created, never
//! edited, so a reply can't go up piece by piece.
//!
//! Progress is kept in `$LUMO_HOME/sync/<user>.json`, saved after every message, so a failed sync
//! picks up where it stopped without duplicating anything.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use lumo_crypto::storage::{
    self, BlockKind, ContentBlock, Conversation, ConversationPriv, Message, MessagePriv, Role,
    Space, SpacePriv, Status,
};
use lumo_crypto::{SpaceDek, SpaceKey};
use lumo_trace::Entry;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::account::Account;
use crate::api::Api;
use crate::time::{iso, now_ms};

/// Tool output beyond this is cut in the saved copy (the local trace keeps all of it).
const MAX_RESULT: usize = 8 * 1024;

/// Lumo keeps at most 250 messages in a conversation, so a longer session goes up as several:
/// "title", "title (2)", "title (3)"..., each going on where the one before stopped.
const MAX_TURNS: usize = 125;
/// The error code Lumo answers a message to a full conversation with.
const CONVERSATION_FULL: i64 = 500001;

/// The key, inside the encrypted payloads of the space, conversations and replies, under which
/// Lumo Code describes them, so the web app can tell them apart and show them its own way.
/// Bump the version when a field changes meaning; adding fields doesn't need it.
pub const META_KEY: &str = "lumoCode";
const META_VERSION: u64 = 1;

/// The server's `SpaceType`, sent in the clear beside the encrypted payload so the server and the
/// apps can tell coding sessions from other spaces without decrypting them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SpaceType {
    Default = 0,
    Project = 1,
    CodeSession = 2,
    Schedule = 3,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Turn {
    pub prompt: String,
    pub prompt_ts: u64,
    pub reply: String,
    pub blocks: Vec<ContentBlock>,
    pub reply_ts: u64,
    pub failed: bool,
    /// Prompt tokens of the turn's last model call, which is what the reply's context came to.
    pub prompt_tokens: Option<u64>,
    /// Completion tokens over all of the turn's model calls.
    pub completion_tokens: Option<u64>,
    /// Files the turn's tools changed, in the order first changed.
    pub files: Vec<String>,
    /// Tool calls the turn made, and how many of them failed.
    pub tool_calls: usize,
    pub tool_errors: usize,
    /// The last trace entry of the turn, so a reply can be matched to the signed local trace.
    pub trace_seq: u64,
    pub trace_hash: String,
}

impl Turn {
    /// What Lumo Code adds to the reply's encrypted payload, under [`META_KEY`].
    fn meta(&self) -> Value {
        json!({
            "version": META_VERSION,
            "durationMs": self.reply_ts.saturating_sub(self.prompt_ts),
            "changedFiles": self.files,
            "toolCalls": self.tool_calls,
            "toolErrors": self.tool_errors,
            "trace": { "seq": self.trace_seq, "hash": self.trace_hash },
        })
    }

    /// As the web app's `MessageUsage`.
    fn usage(&self) -> Option<Value> {
        if self.prompt_tokens.is_none() && self.completion_tokens.is_none() {
            return None;
        }
        let mut u = json!({});
        if let Some(p) = self.prompt_tokens {
            u["promptTokens"] = json!(p);
        }
        if let Some(c) = self.completion_tokens {
            u["completionTokens"] = json!(c);
        }
        if let (Some(p), Some(c)) = (self.prompt_tokens, self.completion_tokens) {
            u["totalTokens"] = json!(p + c);
        }
        Some(u)
    }
}

/// A session's trace as turns: each user entry and everything the agent did until the next one.
pub fn turns(entries: &[Entry]) -> Vec<Turn> {
    let mut out: Vec<Turn> = Vec::new();
    for e in entries {
        let str_of = |k: &str| e.body.get(k).and_then(Value::as_str).unwrap_or_default();
        if e.kind == "user" {
            out.push(Turn {
                prompt: str_of("text").to_string(),
                prompt_ts: e.ts,
                reply: String::new(),
                blocks: Vec::new(),
                reply_ts: e.ts,
                failed: false,
                prompt_tokens: None,
                completion_tokens: None,
                files: Vec::new(),
                tool_calls: 0,
                tool_errors: 0,
                trace_seq: e.seq,
                trace_hash: e.hash.clone(),
            });
            continue;
        }
        let Some(turn) = out.last_mut() else { continue };
        match e.kind.as_str() {
            "assistant" => {
                let usage = &e.body["usage"];
                if let Some(p) = usage["prompt_tokens"].as_u64() {
                    turn.prompt_tokens = Some(p);
                }
                if let Some(c) = usage["completion_tokens"].as_u64() {
                    turn.completion_tokens = Some(turn.completion_tokens.unwrap_or(0) + c);
                }
                let text = str_of("text");
                if !text.is_empty() {
                    if !turn.reply.is_empty() {
                        turn.reply.push_str("\n\n");
                    }
                    turn.reply.push_str(text);
                    turn.blocks
                        .push(block(BlockKind::Text, text.to_string(), None));
                }
                for call in e.body["tool_calls"].as_array().into_iter().flatten() {
                    let args = call["arguments"].as_str().unwrap_or("{}");
                    let content = json!({
                        "id": call["id"],
                        "name": call["name"],
                        "arguments": serde_json::from_str::<Value>(args).unwrap_or_else(|_| Value::String(args.into())),
                    });
                    turn.blocks
                        .push(block(BlockKind::ToolCall, content.to_string(), None));
                }
            }
            "tool_result" => {
                let mut content = str_of("content").to_string();
                if content.len() > MAX_RESULT {
                    let cut = (0..=MAX_RESULT)
                        .rev()
                        .find(|i| content.is_char_boundary(*i))
                        .unwrap_or(0);
                    content.truncate(cut);
                    content.push_str("\n… (truncated)");
                }
                let result = json!({
                    "name": e.body["name"],
                    "title": e.body["title"],
                    "summary": e.body["summary"],
                    "is_error": e.body["is_error"],
                    "content": content,
                });
                let id = e.body["call_id"].as_str().map(String::from);
                turn.blocks
                    .push(block(BlockKind::ToolResult, result.to_string(), id));
                turn.tool_calls += 1;
                if e.body["is_error"].as_bool() == Some(true) {
                    turn.tool_errors += 1;
                }
                for f in e.body["files"].as_array().into_iter().flatten() {
                    if let Some(p) = f["path"].as_str()
                        && !turn.files.iter().any(|x| x == p)
                    {
                        turn.files.push(p.to_string());
                    }
                }
            }
            "error" => turn.failed = true,
            _ => continue,
        }
        turn.reply_ts = e.ts;
        turn.trace_seq = e.seq;
        turn.trace_hash = e.hash.clone();
    }
    for t in &mut out {
        for (n, b) in t.blocks.iter_mut().enumerate() {
            b.sequence = Some(n as i64);
        }
    }
    out
}

fn block(kind: BlockKind, content: String, tool_call_id: Option<String>) -> ContentBlock {
    ContentBlock {
        kind,
        content,
        sequence: None,
        tool_call_id,
        extra: Default::default(),
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub name: String,
    pub space_tag: String,
    pub space_id: String,
    /// The space key wrapped with the master key, exactly as the server has it.
    pub wrapped_key: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Synced {
    pub conversation_tag: String,
    pub conversation_id: String,
    /// The project it was saved in (empty in state from before this was kept).
    #[serde(default)]
    pub space_id: String,
    /// Turns fully saved.
    pub turns: usize,
    /// The prompt of turn `turns` is saved, its reply isn't yet.
    #[serde(default)]
    pub prompt_saved: bool,
    pub last_tag: Option<String>,
    pub last_id: Option<String>,
    /// How many conversations the session filled before this one (see [`MAX_TURNS`]).
    #[serde(default)]
    pub part: usize,
    /// The turn this conversation starts with.
    #[serde(default)]
    pub part_start: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    pub projects: BTreeMap<String, Project>,
    pub sessions: BTreeMap<String, Synced>,
}

impl State {
    /// Named after a hash of the user ID: the ID itself, hex-encoded, made a name of 181
    /// characters, too long for filesystems that allow fewer than 255 (eCryptfs allows 143).
    pub fn path(home: &Path, user_id: &str) -> PathBuf {
        use sha2::{Digest, Sha256};
        let digest = hex::encode(Sha256::digest(user_id.as_bytes()));
        home.join("sync").join(format!("{}.json", &digest[..32]))
    }

    /// Where 0.5.17 and earlier kept it, read until the next save moves it.
    fn legacy_path(home: &Path, user_id: &str) -> PathBuf {
        home.join("sync")
            .join(format!("{}.json", hex::encode(user_id)))
    }

    pub fn load(home: &Path, user_id: &str) -> Self {
        [Self::path(home, user_id), Self::legacy_path(home, user_id)]
            .iter()
            .find_map(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn save(&self, home: &Path, user_id: &str) -> Result<()> {
        let path = Self::path(home, user_id);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(tmp, path)?;
        // Where the name was too long there is nothing to remove, and failing here is harmless:
        // the new file is read first.
        let _ = std::fs::remove_file(Self::legacy_path(home, user_id));
        Ok(())
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Outcome {
    pub project: String,
    pub new_project: bool,
    pub new_conversation: bool,
    pub messages: usize,
    /// The project, or just this session's conversation, had been deleted in Lumo, so the
    /// session was saved again from the start into a new one.
    pub replaced: Option<Replaced>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Replaced {
    Project,
    Conversation,
}

/// Whether a space or conversation still exists: the server keeps deleted ones with a
/// `DeleteTime`, and still accepts new messages for them, which then show up nowhere.
async fn exists(api: &Api, kind: &str, id: &str) -> Result<bool> {
    let (path, field) = match kind {
        "space" => (format!("lumo/v1/spaces/{id}"), "Space"),
        _ => (format!("lumo/v1/conversations/{id}"), "Conversation"),
    };
    match api.get(&path).await {
        Ok(v) => Ok(v[field]["DeleteTime"].is_null() && !v[field].is_null()),
        Err(e) => match e.downcast_ref::<crate::api::ApiError>() {
            Some(a) if a.status == 404 || a.code == Some(2501) => Ok(false),
            _ => Err(e).with_context(|| format!("could not check the Lumo {kind}")),
        },
    }
}

fn tag() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn remote_id(v: &Value, kind: &str) -> Result<String> {
    v[kind]["ID"]
        .as_str()
        .map(String::from)
        .with_context(|| format!("no {kind} ID in the response"))
}

fn encrypted(e: &Option<lumo_crypto::EncryptedData>) -> Value {
    e.as_ref().map_or(Value::Null, |e| {
        serde_json::to_value(e).unwrap_or(Value::Null)
    })
}

fn git(root: &Path, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(root)
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !s.is_empty()).then_some(s)
}

/// A remote URL without any user or token in it (`https://user:token@host/…`).
fn clean_remote(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest)) => match rest.split_once('/') {
            Some((host, path)) => {
                let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
                format!("{scheme}://{host}/{path}")
            }
            None => url.to_string(),
        },
        None => url.to_string(),
    }
}

fn git_remote(root: &Path) -> Option<String> {
    git(root, &["config", "--get", "remote.origin.url"]).map(|u| clean_remote(&u))
}

/// What Lumo Code adds to the project space's encrypted payload, under [`META_KEY`].
fn space_meta(root: &Path) -> Value {
    let mut m = json!({
        "version": META_VERSION,
        "kind": "workspace",
        "path": root.display().to_string(),
    });
    if let Some(r) = git_remote(root) {
        m["gitRemote"] = json!(r);
    }
    m
}

/// What Lumo Code adds to the conversation's encrypted payload, under [`META_KEY`].
fn session_meta(header: &Value, root: &Path) -> Value {
    let mut m = json!({
        "version": META_VERSION,
        "kind": "session",
        "sessionId": header["session_id"],
        "client": header["agent"],
        "path": header.get("cwd").cloned().unwrap_or_else(|| json!(root.display().to_string())),
        "provider": header["provider"],
        "model": header["model"],
        "harness": header["harness"],
        "deviceKey": header["device_key"],
    });
    let mut git = json!({});
    if let Some(h) = header["git_head"].as_str() {
        git["head"] = json!(h);
    }
    if let Some(b) = self::git(root, &["rev-parse", "--abbrev-ref", "HEAD"]).filter(|b| b != "HEAD")
    {
        git["branch"] = json!(b);
    }
    if let Some(r) = git_remote(root) {
        git["remote"] = json!(r);
    }
    if git.as_object().is_some_and(|g| !g.is_empty()) {
        m["git"] = git;
    }
    if let Some(p) = header.get("parent").filter(|p| p.is_object()) {
        m["parent"] = json!({ "sessionId": p["session_id"], "seq": p["seq"] });
    }
    if let Some(fields) = m.as_object_mut() {
        fields.retain(|_, v| !v.is_null());
    }
    m
}

fn with_meta(meta: Value) -> serde_json::Map<String, Value> {
    serde_json::Map::from_iter([(META_KEY.to_string(), meta)])
}

/// Lumo refused a message because its conversation is full.
fn is_full(e: &anyhow::Error) -> bool {
    e.downcast_ref::<crate::api::ApiError>()
        .is_some_and(|a| a.code == Some(CONVERSATION_FULL))
}

/// Create a conversation in `project`, and give back its tag and server ID.
async fn create_conversation(
    api: &Api,
    project: &Project,
    dek: &SpaceDek,
    title: String,
    created: u64,
    meta: Value,
) -> Result<(String, String)> {
    let conv = Conversation {
        id: tag(),
        space_id: project.space_tag.clone(),
        created_at: iso(created),
        updated_at: None,
        starred: None,
        private: ConversationPriv {
            title,
            agent_id: None,
            extra: with_meta(meta),
        },
    };
    let s = storage::serialize_conversation(&conv, dek)?;
    let r = api
        .post(
            &format!("lumo/v1/spaces/{}/conversations", project.space_id),
            &json!({
                "SpaceID": project.space_id,
                "IsStarred": false,
                "Encrypted": s.encrypted,
                "ConversationTag": conv.id,
            }),
        )
        .await
        .context("could not create the Lumo conversation")?;
    Ok((conv.id, remote_id(&r, "Conversation")?))
}

pub fn project_name(root: &Path) -> String {
    root.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| root.display().to_string())
}

/// Save what's new in one session: nothing until there's a prompt, then the project and
/// conversation with it, and each reply once its turn is over. `running` says the last turn is
/// still going, so its reply waits (messages can't be changed once saved). Safe to call
/// repeatedly; only what's unsaved is sent.
/// A new conversation's title: the session's name if it has one by now, or else its first
/// prompt's first line. A later rename stays local; the conversation's title isn't updated yet.
fn conversation_title(entries: &[Entry], first_prompt: &str) -> String {
    (entries.iter().rev())
        .find(|e| e.kind == "name")
        .and_then(|e| e.body.get("name").and_then(Value::as_str))
        .map(str::to_string)
        .unwrap_or_else(|| {
            first_prompt
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(80)
                .collect()
        })
}

pub async fn sync_session(
    api: &Api,
    account: &Account,
    home: &Path,
    root: &Path,
    entries: &[Entry],
    running: bool,
) -> Result<Outcome> {
    let header = &entries.first().context("empty session")?.body;
    let session_id = header["session_id"]
        .as_str()
        .context("session has no id")?
        .to_string();
    let model = header["model"].as_str().map(String::from);
    let turns = turns(entries);
    let finished = if running {
        turns.len().saturating_sub(1)
    } else {
        turns.len()
    };
    let root_key = root.display().to_string();
    let mut state = State::load(home, &account.user_id);
    let mut out = Outcome {
        project: state
            .projects
            .get(&root_key)
            .map_or_else(|| project_name(root), |p| p.name.clone()),
        ..Default::default()
    };
    let (done, prompt_saved) = state
        .sessions
        .get(&session_id)
        .map_or((0, false), |s| (s.turns, s.prompt_saved));
    if turns.len() <= done || (prompt_saved && done >= finished) {
        return Ok(out);
    }
    let master = account.master_key()?;

    if let Some(p) = state.projects.get(&root_key).cloned()
        && !exists(api, "space", &p.space_id).await?
    {
        state.projects.remove(&root_key);
        state.sessions.remove(&session_id);
        state.save(home, &account.user_id)?;
        out.replaced = Some(Replaced::Project);
    } else if let Some(s) = state.sessions.get(&session_id).cloned() {
        let moved = state
            .projects
            .get(&root_key)
            .is_some_and(|p| !s.space_id.is_empty() && p.space_id != s.space_id);
        if moved
            || (!s.conversation_id.is_empty()
                && !exists(api, "conversation", &s.conversation_id).await?)
        {
            if moved || s.part == 0 {
                state.sessions.remove(&session_id);
            } else {
                // Only its latest part is gone: that part goes up again, the ones before stay.
                let again = Synced {
                    space_id: s.space_id,
                    turns: s.part_start,
                    part: s.part,
                    part_start: s.part_start,
                    ..Default::default()
                };
                state.sessions.insert(session_id.clone(), again);
            }
            state.save(home, &account.user_id)?;
            out.replaced = Some(if moved {
                Replaced::Project
            } else {
                Replaced::Conversation
            });
        }
    }

    let project = match state.projects.get(&root_key) {
        Some(p) => p.clone(),
        None => {
            let space = Space {
                id: tag(),
                created_at: iso(now_ms()),
                updated_at: None,
                space_key: SpaceKey::generate(),
                private: SpacePriv {
                    is_project: Some(true),
                    project_name: Some(out.project.clone()),
                    project_instructions: Some(format!(
                        "Sessions from Lumo Code in {}.",
                        root.display()
                    )),
                    extra: with_meta(space_meta(root)),
                    ..Default::default()
                },
            };
            let s = storage::serialize_space(&space, &master)?;
            let wrapped = s.wrapped_space_key.clone().unwrap_or_default();
            let r = api
                .post(
                    "lumo/v1/spaces",
                    &json!({
                        "SpaceKey": wrapped,
                        "SpaceTag": space.id,
                        "SpaceType": SpaceType::CodeSession as u8,
                        "Encrypted": encrypted(&s.encrypted),
                    }),
                )
                .await
                .context("could not create the Lumo project")?;
            let p = Project {
                name: out.project.clone(),
                space_tag: space.id,
                space_id: remote_id(&r, "Space")?,
                wrapped_key: wrapped,
            };
            state.projects.insert(root_key, p.clone());
            state.save(home, &account.user_id)?;
            out.new_project = true;
            p
        }
    };
    let space_key = master.unwrap(&BASE64.decode(&project.wrapped_key)?)?;
    let dek = space_key.space_dek();

    // Part `part` (from 0) of the session's conversations, created at `ts`.
    let title = match conversation_title(entries, &turns[0].prompt) {
        t if t.is_empty() => "Lumo Code session".to_string(),
        t => t,
    };
    let conversation = |part: usize, ts: u64| {
        let mut meta = session_meta(header, root);
        let mut title = title.clone();
        if part > 0 {
            meta["part"] = json!(part + 1);
            title = format!("{title} ({})", part + 1);
        }
        create_conversation(api, &project, &dek, title, ts, meta)
    };

    let mut synced = match state.sessions.get(&session_id) {
        Some(s) if !s.conversation_id.is_empty() => s.clone(),
        s => {
            let s = s.cloned().unwrap_or_default();
            let ts = match s.part {
                0 => entries[0].ts,
                _ => turns[s.part_start].prompt_ts,
            };
            let (tag, id) = conversation(s.part, ts).await?;
            let synced = Synced {
                conversation_tag: tag,
                conversation_id: id,
                space_id: project.space_id.clone(),
                ..s
            };
            state.sessions.insert(session_id.clone(), synced.clone());
            state.save(home, &account.user_id)?;
            out.new_conversation = true;
            synced
        }
    };

    for (n, turn) in turns.iter().enumerate().skip(synced.turns) {
        if n >= finished && synced.prompt_saved {
            break;
        }
        let mut messages = Vec::new();
        if !synced.prompt_saved {
            messages.push((
                Role::User,
                turn.prompt_ts,
                Status::Succeeded,
                MessagePriv {
                    content: Some(turn.prompt.clone()),
                    ..Default::default()
                },
            ));
        }
        messages.push((
            Role::Assistant,
            turn.reply_ts,
            if turn.failed {
                Status::Failed
            } else {
                Status::Succeeded
            },
            MessagePriv {
                content: Some(turn.reply.clone()),
                blocks: (!turn.blocks.is_empty()).then(|| turn.blocks.clone()),
                model_id: model.clone(),
                usage: turn.usage(),
                extra: with_meta(turn.meta()),
                ..Default::default()
            },
        ));
        if n >= finished {
            messages.truncate(1);
        }
        for (role, ts, status, private) in messages {
            let mut full = false;
            let (msg_tag, r) = loop {
                // A turn never straddles two conversations: a full one is left before a prompt.
                if role == Role::User && (full || n - synced.part_start >= MAX_TURNS) {
                    let (tag, id) = conversation(synced.part + 1, ts).await?;
                    synced = Synced {
                        conversation_tag: tag,
                        conversation_id: id,
                        space_id: project.space_id.clone(),
                        turns: synced.turns,
                        part: synced.part + 1,
                        part_start: n,
                        ..Default::default()
                    };
                    state.sessions.insert(session_id.clone(), synced.clone());
                    state.save(home, &account.user_id)?;
                    out.new_conversation = true;
                }
                let msg = Message {
                    id: tag(),
                    created_at: iso(ts),
                    role,
                    parent_id: synced.last_tag.clone(),
                    conversation_id: synced.conversation_tag.clone(),
                    placeholder: None,
                    status: Some(status),
                    private: private.clone(),
                };
                let s = storage::serialize_message(&msg, &dek)?;
                let posted = api
                    .post(
                        &format!("lumo/v1/conversations/{}/messages", synced.conversation_id),
                        &json!({
                            "ConversationID": synced.conversation_id,
                            "Role": if role == Role::User { 1 } else { 2 },
                            "ParentID": synced.last_id,
                            "ParentId": synced.last_id,
                            "Status": if status == Status::Succeeded { 2 } else { 1 },
                            "Encrypted": encrypted(&s.encrypted),
                            "MessageTag": msg.id,
                        }),
                    )
                    .await;
                match posted {
                    Ok(r) => break (msg.id, r),
                    // Full sooner than MAX_TURNS (the limit changed): go on in the next one, once.
                    Err(e) if role == Role::User && n > synced.part_start && is_full(&e) => {
                        full = true;
                    }
                    Err(e) => return Err(e).context("could not save a message to Lumo"),
                }
            };
            synced.last_id = Some(remote_id(&r, "Message")?);
            synced.last_tag = Some(msg_tag);
            if role == Role::User {
                synced.prompt_saved = true;
            } else {
                synced.prompt_saved = false;
                synced.turns += 1;
            }
            out.messages += 1;
            state.sessions.insert(session_id.clone(), synced.clone());
            state.save(home, &account.user_id)?;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use lumo_crypto::MasterKey;

    use super::*;
    use crate::testing::serve;

    fn entry(seq: u64, kind: &str, body: Value) -> Entry {
        Entry {
            seq,
            ts: 1_790_553_600_000 + seq * 1000,
            prev: String::new(),
            kind: kind.into(),
            body,
            hash: String::new(),
        }
    }

    fn session() -> Vec<Entry> {
        vec![
            entry(
                0,
                "session",
                json!({"session_id": "s1", "model": "lumo-lite"}),
            ),
            entry(1, "user", json!({"text": "fix the test\nplease"})),
            entry(
                2,
                "assistant",
                json!({"text": "Looking.", "tool_calls": [
                {"id": "c1", "name": "bash__run", "arguments": "{\"command\":\"cargo test\"}"}],
                "usage": {"prompt_tokens": 100, "completion_tokens": 10}}),
            ),
            entry(
                3,
                "approval",
                json!({"call_id": "c1", "decision": "approved"}),
            ),
            entry(
                4,
                "tool_result",
                json!({"call_id": "c1", "name": "bash__run", "title": "cargo test",
                "content": "ok", "is_error": false, "summary": "exit 0",
                "files": [{"path": "src/lib.rs"}, {"path": "src/lib.rs"}]}),
            ),
            entry(
                5,
                "assistant",
                json!({"text": "All green.", "usage": {"prompt_tokens": 150, "completion_tokens": 5}}),
            ),
        ]
    }

    #[test]
    fn a_turn_is_the_prompt_and_everything_until_the_next_one() {
        let t = turns(&session());
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].prompt, "fix the test\nplease");
        assert_eq!(t[0].reply, "Looking.\n\nAll green.");
        let kinds: Vec<_> = t[0].blocks.iter().map(|b| (b.kind, b.sequence)).collect();
        assert_eq!(
            kinds,
            [
                (BlockKind::Text, Some(0)),
                (BlockKind::ToolCall, Some(1)),
                (BlockKind::ToolResult, Some(2)),
                (BlockKind::Text, Some(3))
            ]
        );
        let call: Value = serde_json::from_str(&t[0].blocks[1].content).unwrap();
        assert_eq!(call["arguments"]["command"], "cargo test");
        assert_eq!(t[0].blocks[2].tool_call_id.as_deref(), Some("c1"));
        assert!(!t[0].failed);
    }

    fn account(base: &str, master: &MasterKey) -> Account {
        Account {
            user_id: "user/1=".into(),
            email: "e@proton.me".into(),
            name: "e".into(),
            api_url: base.into(),
            client_id: "cli-lumo".into(),
            tokens: crate::Tokens {
                uid: "u".into(),
                access_token: "a".into(),
                refresh_token: "r".into(),
            },
            master_key: BASE64.encode(master.as_bytes()),
            signed_in_at: 0,
            refreshed_at: 0,
            api_key: None,
            api_key_failed_at: 0,
        }
    }

    #[test]
    fn the_state_file_name_is_short_and_old_state_is_still_read() {
        // A Proton user ID is 88 characters; hex-encoded it made a 181-character name.
        let user = "a".repeat(86) + "==";
        let home = tempfile::tempdir().unwrap();
        let name = State::path(home.path(), &user);
        assert!(name.file_name().unwrap().len() <= 40, "{name:?}");

        let mut old = State::default();
        old.projects.insert("p".into(), Default::default());
        let legacy = State::legacy_path(home.path(), &user);
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        std::fs::write(&legacy, serde_json::to_vec(&old).unwrap()).unwrap();
        assert_eq!(State::load(home.path(), &user), old);

        old.save(home.path(), &user).unwrap();
        assert!(!legacy.exists(), "saving moves the state to the new name");
        assert_eq!(State::load(home.path(), &user), old);
    }

    #[tokio::test]
    async fn saves_turns_once_as_readable_zero_access_messages() {
        let n = Arc::new(Mutex::new(0));
        let (base, log) = serve(move |r| {
            if r.method == "GET" {
                return found(&r.path);
            }
            let mut n = n.lock().unwrap();
            *n += 1;
            let id = format!("R{n}");
            match r.path.as_str() {
                "/lumo/v1/spaces" => (200, json!({"Code":1000,"Space":{"ID": id}})),
                p if p.ends_with("/conversations") => {
                    (200, json!({"Code":1000,"Conversation":{"ID": id}}))
                }
                p if p.ends_with("/messages") => (200, json!({"Code":1000,"Message":{"ID": id}})),
                _ => (404, json!({"Code":404})),
            }
        })
        .await;
        let master = MasterKey::generate();
        let acct = account(&base, &master);
        let api = acct.api();
        let home = tempfile::tempdir().unwrap();
        let root = Path::new("/work/lumo-code");

        let mut entries = session();
        let out = sync_session(&api, &acct, home.path(), root, &entries, false)
            .await
            .unwrap();
        assert_eq!(
            out,
            Outcome {
                project: "lumo-code".into(),
                new_project: true,
                new_conversation: true,
                messages: 2,
                replaced: None,
            }
        );
        let again = sync_session(&api, &acct, home.path(), root, &entries, false)
            .await
            .unwrap();
        assert_eq!(again.messages, 0);

        entries.push(entry(6, "user", json!({"text": "thanks"})));
        entries.push(entry(7, "assistant", json!({"text": "Any time."})));
        let more = sync_session(&api, &acct, home.path(), root, &entries, false)
            .await
            .unwrap();
        assert_eq!(
            (more.new_project, more.new_conversation, more.messages),
            (false, false, 2)
        );

        log.lock().unwrap().retain(|r| r.method != "GET");
        let seen = log.lock().unwrap();
        let paths: Vec<_> = seen.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "/lumo/v1/spaces",
                "/lumo/v1/spaces/R1/conversations",
                "/lumo/v1/conversations/R2/messages",
                "/lumo/v1/conversations/R2/messages",
                "/lumo/v1/conversations/R2/messages",
                "/lumo/v1/conversations/R2/messages",
            ]
        );
        assert_eq!(seen[0].body["SpaceType"], 2);
        // Chained by server ID on the wire, and by tag inside the encryption.
        assert_eq!(seen[2].body["ParentID"], Value::Null);
        assert_eq!(seen[3].body["ParentID"], "R3");
        assert_eq!(seen[4].body["ParentID"], "R4");
        assert_eq!(
            (seen[2].body["Role"].as_i64(), seen[3].body["Role"].as_i64()),
            (Some(1), Some(2))
        );
        for r in seen.iter() {
            let raw = r.body.to_string();
            assert!(
                !raw.contains("fix the test")
                    && !raw.contains("cargo test")
                    && !raw.contains("lumo-code"),
                "{raw}"
            );
        }

        // Decrypt what was sent, the way the web app will.
        let space_key = master
            .unwrap(
                &BASE64
                    .decode(seen[0].body["SpaceKey"].as_str().unwrap())
                    .unwrap(),
            )
            .unwrap();
        let dek = space_key.space_dek();
        let space_tag = seen[0].body["SpaceTag"].as_str().unwrap();
        let space = storage::SerializedSpace {
            id: space_tag.into(),
            created_at: String::new(),
            updated_at: None,
            wrapped_space_key: seen[0].body["SpaceKey"].as_str().map(String::from),
            encrypted: serde_json::from_value(seen[0].body["Encrypted"].clone()).ok(),
            deleted: None,
        };
        let space =
            storage::deserialize_space(&space, &lumo_crypto::MasterKeys::new(master.clone()))
                .unwrap()
                .unwrap()
                .space;
        assert_eq!(space.private.project_name.as_deref(), Some("lumo-code"));
        assert_eq!(space.private.is_project, Some(true));
        let meta = &space.private.extra[META_KEY];
        assert_eq!(
            (&meta["kind"], &meta["path"], &meta["version"]),
            (&json!("workspace"), &json!("/work/lumo-code"), &json!(1))
        );

        let conv_tag = seen[1].body["ConversationTag"].as_str().unwrap();
        let conv = storage::deserialize_conversation(
            &storage::SerializedConversation {
                id: conv_tag.into(),
                space_id: space_tag.into(),
                created_at: String::new(),
                updated_at: None,
                starred: None,
                encrypted: serde_json::from_value(seen[1].body["Encrypted"].clone()).unwrap(),
            },
            &dek,
        )
        .unwrap();
        assert_eq!(conv.private.title, "fix the test");
        let meta = &conv.private.extra[META_KEY];
        assert_eq!(meta["kind"], "session");
        assert_eq!(meta["sessionId"], "s1");
        assert_eq!(meta["model"], "lumo-lite");
        assert!(meta.get("parent").is_none() && meta.get("harness").is_none());

        let user_tag = seen[2].body["MessageTag"].as_str().unwrap();
        let reply = storage::deserialize_message(
            &storage::SerializedMessage {
                id: seen[3].body["MessageTag"].as_str().unwrap().into(),
                created_at: String::new(),
                role: Role::Assistant,
                parent_id: Some(user_tag.into()),
                conversation_id: conv_tag.into(),
                placeholder: None,
                status: None,
                encrypted: serde_json::from_value(seen[3].body["Encrypted"].clone()).ok(),
            },
            &dek,
        )
        .unwrap();
        assert_eq!(
            reply.private.content.as_deref(),
            Some("Looking.\n\nAll green.")
        );
        assert_eq!(reply.private.blocks.as_ref().map(Vec::len), Some(4));
        assert_eq!(reply.private.model_id.as_deref(), Some("lumo-lite"));
        assert_eq!(
            reply.private.usage,
            Some(json!({"promptTokens": 150, "completionTokens": 15, "totalTokens": 165})),
            "the last call's context, and everything the turn generated"
        );
        assert_eq!(
            reply.private.extra[META_KEY],
            json!({"version": 1, "durationMs": 4000, "changedFiles": ["src/lib.rs"],
                   "toolCalls": 1, "toolErrors": 0, "trace": {"seq": 5, "hash": ""}})
        );
    }

    /// The server's answer to "does this space or conversation still exist": yes.
    fn found(path: &str) -> (u16, Value) {
        if path.starts_with("/lumo/v1/spaces/") {
            (
                200,
                json!({"Code":1000,"Space":{"ID":"x","DeleteTime":null}}),
            )
        } else {
            (200, json!({"Code":1000,"Conversation":{"ID":"x"}}))
        }
    }

    #[test]
    fn a_named_session_is_titled_by_its_name() {
        let mut entries = session();
        assert_eq!(
            conversation_title(&entries, "fix the test\nplease"),
            "fix the test"
        );
        entries.push(entry(6, "name", json!({"name": "flaky test"})));
        assert_eq!(conversation_title(&entries, "fix the test"), "flaky test");
        entries.push(entry(7, "name", json!({"name": null})));
        assert_eq!(
            conversation_title(&entries, "fix the test"),
            "fix the test",
            "cleared"
        );
    }

    #[tokio::test]
    async fn saves_again_when_the_project_or_conversation_was_deleted() {
        // What's been deleted: "space", "conversation", or nothing.
        let deleted = Arc::new(Mutex::new(""));
        let d = deleted.clone();
        let n = Arc::new(Mutex::new(0));
        let (base, log) = serve(move |r| {
            if r.method == "GET" {
                return match (*d.lock().unwrap(), r.path.starts_with("/lumo/v1/spaces/")) {
                    ("space", true) => (
                        200,
                        json!({"Code":1000,"Space":{"ID":"x","DeleteTime":"2026-09-29T12:00:00Z"}}),
                    ),
                    ("conversation", false) => {
                        (422, json!({"Code":2501,"Error":"Conversation not found"}))
                    }
                    _ => found(&r.path),
                };
            }
            let mut n = n.lock().unwrap();
            *n += 1;
            let id = format!("R{n}");
            match r.path.as_str() {
                "/lumo/v1/spaces" => (200, json!({"Code":1000,"Space":{"ID": id}})),
                p if p.ends_with("/conversations") => {
                    (200, json!({"Code":1000,"Conversation":{"ID": id}}))
                }
                _ => (200, json!({"Code":1000,"Message":{"ID": id}})),
            }
        })
        .await;
        let master = MasterKey::generate();
        let acct = account(&base, &master);
        let api = acct.api();
        let home = tempfile::tempdir().unwrap();
        let root = Path::new("/w/p");
        let mut entries = session();
        let first = sync_session(&api, &acct, home.path(), root, &entries, false)
            .await
            .unwrap();
        assert_eq!((first.messages, first.replaced), (2, None));

        // The project is deleted on the web, and the session goes on: all of it goes up again,
        // into a new project.
        *deleted.lock().unwrap() = "space";
        entries.push(entry(6, "user", json!({"text": "and now?"})));
        entries.push(entry(7, "assistant", json!({"text": "Still here."})));
        let again = sync_session(&api, &acct, home.path(), root, &entries, false)
            .await
            .unwrap();
        assert_eq!(again.replaced, Some(Replaced::Project));
        assert!(again.new_project && again.new_conversation);
        assert_eq!(again.messages, 4);

        // Only the conversation is deleted: a new one, in the same project.
        *deleted.lock().unwrap() = "conversation";
        entries.push(entry(8, "user", json!({"text": "one more"})));
        let third = sync_session(&api, &acct, home.path(), root, &entries, true)
            .await
            .unwrap();
        assert_eq!(third.replaced, Some(Replaced::Conversation));
        assert!(!third.new_project && third.new_conversation);
        assert_eq!(third.messages, 5);

        // Nothing deleted: just what's new, as usual.
        *deleted.lock().unwrap() = "";
        entries.push(entry(9, "assistant", json!({"text": "Done."})));
        let fourth = sync_session(&api, &acct, home.path(), root, &entries, false)
            .await
            .unwrap();
        assert_eq!((fourth.replaced, fourth.messages), (None, 1));

        let posts: Vec<String> = log
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.method == "POST" && !r.path.ends_with("/messages"))
            .map(|r| r.path.clone())
            .collect();
        assert_eq!(
            posts,
            [
                "/lumo/v1/spaces",
                "/lumo/v1/spaces/R1/conversations",
                "/lumo/v1/spaces",
                "/lumo/v1/spaces/R5/conversations",
                "/lumo/v1/spaces/R5/conversations",
            ]
        );
    }

    #[tokio::test]
    async fn a_failed_check_saves_nothing() {
        let (base, log) = serve(|r| match r.method.as_str() {
            "GET" => (503, json!({"Code":503,"Error":"unavailable"})),
            _ => (200, json!({"Code":1000,"Space":{"ID":"R1"},"Conversation":{"ID":"R2"},"Message":{"ID":"R3"}})),
        })
        .await;
        let master = MasterKey::generate();
        let acct = account(&base, &master);
        let api = acct.api();
        let home = tempfile::tempdir().unwrap();
        let root = Path::new("/w/p");
        let mut entries = session();
        sync_session(&api, &acct, home.path(), root, &entries, false)
            .await
            .unwrap();
        let before = log.lock().unwrap().len();
        entries.push(entry(6, "user", json!({"text": "more"})));
        assert!(
            sync_session(&api, &acct, home.path(), root, &entries, false)
                .await
                .is_err()
        );
        let after: Vec<String> = log.lock().unwrap()[before..]
            .iter()
            .map(|r| r.method.clone())
            .collect();
        assert_eq!(after, ["GET"], "nothing is posted when the check fails");
    }

    #[test]
    fn remotes_lose_their_credentials() {
        assert_eq!(
            clean_remote("https://oauth2:glpat-xyz@gitlab.example.com/g/p.git"),
            "https://gitlab.example.com/g/p.git"
        );
        assert_eq!(
            clean_remote("git@gitlab.example.com:g/p.git"),
            "git@gitlab.example.com:g/p.git"
        );
    }

    #[tokio::test]
    async fn resumes_after_a_failure_without_duplicates() {
        let fail = Arc::new(Mutex::new(true));
        let f = fail.clone();
        let n = Arc::new(Mutex::new(0));
        let (base, log) = serve(move |r| {
            if r.method == "GET" {
                return found(&r.path);
            }
            let mut n = n.lock().unwrap();
            *n += 1;
            let id = format!("R{n}");
            match r.path.as_str() {
                "/lumo/v1/spaces" => (200, json!({"Code":1000,"Space":{"ID": id}})),
                p if p.ends_with("/conversations") => {
                    (200, json!({"Code":1000,"Conversation":{"ID": id}}))
                }
                _ if r.body["Role"] == 2 && *f.lock().unwrap() => (500, json!({"Code":500})),
                _ => (200, json!({"Code":1000,"Message":{"ID": id}})),
            }
        })
        .await;
        let master = MasterKey::generate();
        let acct = account(&base, &master);
        let api = acct.api();
        let home = tempfile::tempdir().unwrap();
        let entries = session();
        assert!(
            sync_session(&api, &acct, home.path(), Path::new("/w/p"), &entries, false)
                .await
                .is_err()
        );
        *fail.lock().unwrap() = false;
        let out = sync_session(&api, &acct, home.path(), Path::new("/w/p"), &entries, false)
            .await
            .unwrap();
        assert_eq!(
            (out.new_project, out.new_conversation, out.messages),
            (false, false, 1)
        );
        log.lock().unwrap().retain(|r| r.method != "GET");
        let seen = log.lock().unwrap();
        let roles: Vec<_> = seen
            .iter()
            .filter_map(|r| r.body["Role"].as_i64())
            .collect();
        assert_eq!(roles, [1, 2, 2], "the prompt is sent once");
        assert_eq!(seen.last().unwrap().body["ParentID"], "R3");
    }

    #[tokio::test]
    async fn saves_as_the_session_goes() {
        let n = Arc::new(Mutex::new(0));
        let (base, log) = serve(move |r| {
            if r.method == "GET" {
                return found(&r.path);
            }
            let mut n = n.lock().unwrap();
            *n += 1;
            let id = format!("R{n}");
            match r.path.as_str() {
                "/lumo/v1/spaces" => (200, json!({"Code":1000,"Space":{"ID": id}})),
                p if p.ends_with("/conversations") => {
                    (200, json!({"Code":1000,"Conversation":{"ID": id}}))
                }
                p if p.ends_with("/messages") => (200, json!({"Code":1000,"Message":{"ID": id}})),
                _ => (404, json!({"Code":404})),
            }
        })
        .await;
        let master = MasterKey::generate();
        let acct = account(&base, &master);
        let api = acct.api();
        let home = tempfile::tempdir().unwrap();
        let root = Path::new("/w/p");
        let all = session();
        let (api, acct, home, all) = (&api, &acct, home.path(), &all);
        let sync = move |upto: usize, running: bool| {
            let entries = all[..upto].to_vec();
            async move {
                sync_session(api, acct, home, root, &entries, running)
                    .await
                    .unwrap()
            }
        };

        // Just started, no prompt: nothing goes up.
        assert_eq!(
            sync(1, false).await,
            Outcome {
                project: "p".into(),
                ..Default::default()
            }
        );
        assert!(log.lock().unwrap().is_empty());
        // The model is called: project, conversation and prompt, while the turn runs.
        let first = sync(2, true).await;
        assert!(first.new_project && first.new_conversation);
        assert_eq!(first.messages, 1);
        // Still going: the reply waits.
        assert_eq!(sync(5, true).await.messages, 0);
        // Turn over: the whole reply.
        assert_eq!(sync(6, false).await.messages, 1);
        assert_eq!(sync(6, false).await.messages, 0);

        log.lock().unwrap().retain(|r| r.method != "GET");
        let seen = log.lock().unwrap();
        let paths: Vec<_> = seen.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "/lumo/v1/spaces",
                "/lumo/v1/spaces/R1/conversations",
                "/lumo/v1/conversations/R2/messages",
                "/lumo/v1/conversations/R2/messages",
            ]
        );
        assert_eq!(
            (seen[2].body["Role"].as_i64(), seen[3].body["Role"].as_i64()),
            (Some(1), Some(2))
        );
        assert_eq!(seen[3].body["ParentID"], "R3");
    }

    /// A session of `n` turns, each a prompt and a one-line reply.
    fn long_session(n: u64) -> Vec<Entry> {
        let mut entries = vec![entry(
            0,
            "session",
            json!({"session_id": "s1", "model": "lumo-lite"}),
        )];
        for t in 0..n {
            entries.push(entry(
                2 * t + 1,
                "user",
                json!({"text": format!("step {t}")}),
            ));
            entries.push(entry(2 * t + 2, "assistant", json!({"text": "ok"})));
        }
        entries
    }

    /// A server that holds at most `cap` messages in a conversation, and refuses the next one
    /// the way Lumo does. A conversation whose ID is in `deleted` reads as deleted.
    async fn capped(
        cap: Arc<Mutex<usize>>,
        deleted: Arc<Mutex<Vec<String>>>,
    ) -> (String, crate::testing::Log) {
        let held = Arc::new(Mutex::new(BTreeMap::<String, usize>::new()));
        let n = Arc::new(Mutex::new(0));
        serve(move |r| {
            if r.method == "GET" {
                let id = r.path.rsplit('/').next().unwrap_or("");
                if deleted.lock().unwrap().iter().any(|d| d == id) {
                    return (422, json!({"Code":2501,"Error":"Conversation not found"}));
                }
                return found(&r.path);
            }
            let mut n = n.lock().unwrap();
            *n += 1;
            match r.path.as_str() {
                "/lumo/v1/spaces" => (200, json!({"Code":1000,"Space":{"ID": format!("S{n}")}})),
                p if p.ends_with("/conversations") => {
                    (200, json!({"Code":1000,"Conversation":{"ID": format!("C{n}")}}))
                }
                p => {
                    let conv = p.split('/').nth(4).unwrap_or("").to_string();
                    let mut held = held.lock().unwrap();
                    let h = held.entry(conv).or_default();
                    if *h >= *cap.lock().unwrap() {
                        return (
                            422,
                            json!({"Code":500001,"Error":"You've reached maximum number of messages"}),
                        );
                    }
                    *h += 1;
                    (200, json!({"Code":1000,"Message":{"ID": format!("M{n}")}}))
                }
            }
        })
        .await
    }

    /// The title and Lumo Code meta of the conversation created by `conv`, in the space `space`.
    fn conversation_of(master: &MasterKey, space: &Value, conv: &Value) -> (String, Value) {
        let wrapped = BASE64.decode(space["SpaceKey"].as_str().unwrap()).unwrap();
        let dek = master.unwrap(&wrapped).unwrap().space_dek();
        let c = storage::deserialize_conversation(
            &storage::SerializedConversation {
                id: conv["ConversationTag"].as_str().unwrap().into(),
                space_id: space["SpaceTag"].as_str().unwrap().into(),
                created_at: String::new(),
                updated_at: None,
                starred: None,
                encrypted: serde_json::from_value(conv["Encrypted"].clone()).unwrap(),
            },
            &dek,
        )
        .unwrap();
        (c.private.title, c.private.extra[META_KEY].clone())
    }

    /// The POSTs the server saw, as (path, body).
    fn posts(log: &crate::testing::Log) -> Vec<(String, Value)> {
        (log.lock().unwrap().iter())
            .filter(|r| r.method == "POST")
            .map(|r| (r.path.clone(), r.body.clone()))
            .collect()
    }

    #[tokio::test]
    async fn a_long_session_goes_on_in_a_second_conversation() {
        let cap = Arc::new(Mutex::new(2 * MAX_TURNS));
        let (base, log) = capped(cap, Arc::default()).await;
        let master = MasterKey::generate();
        let acct = account(&base, &master);
        let api = acct.api();
        let home = tempfile::tempdir().unwrap();
        let root = Path::new("/w/p");
        let out = sync_session(&api, &acct, home.path(), root, &long_session(130), false)
            .await
            .unwrap();
        assert_eq!((out.new_conversation, out.messages), (true, 260));

        let posts = posts(&log);
        let convs: Vec<_> = (posts.iter().enumerate())
            .filter(|(_, (p, _))| p.ends_with("/conversations"))
            .map(|(i, _)| i)
            .collect();
        assert_eq!(
            convs,
            [1, 2 + 250],
            "the second after 125 turns, none refused"
        );
        let (title, meta) = conversation_of(&master, &posts[0].1, &posts[1].1);
        assert_eq!((title.as_str(), meta.get("part")), ("step 0", None));
        let (title, meta) = conversation_of(&master, &posts[0].1, &posts[252].1);
        assert_eq!((title.as_str(), &meta["part"]), ("step 0 (2)", &json!(2)));
        assert_eq!(meta["sessionId"], "s1");

        // Turn 125 opens the second conversation's chain, and the rest follow it there.
        let second = &posts[253..];
        assert_eq!(second.len(), 10);
        assert!(
            second
                .iter()
                .all(|(p, _)| p.starts_with("/lumo/v1/conversations/C253/"))
        );
        assert_eq!(second[0].1["ParentID"], Value::Null);
        assert_eq!(second[0].1["Role"], 1);
        assert_eq!(second[1].1["ParentID"], "M254");
        assert_eq!(second[9].1["ParentID"], "M262");

        let state = State::load(home.path(), &acct.user_id);
        let s = &state.sessions["s1"];
        assert_eq!((s.turns, s.part, s.part_start), (130, 1, 125));
        assert_eq!(s.conversation_id, "C253");
    }

    #[tokio::test]
    async fn a_conversation_full_sooner_goes_on_in_the_next_once() {
        let cap = Arc::new(Mutex::new(6));
        let (base, log) = capped(cap.clone(), Arc::default()).await;
        let master = MasterKey::generate();
        let acct = account(&base, &master);
        let api = acct.api();
        let home = tempfile::tempdir().unwrap();
        let root = Path::new("/w/p");
        let out = sync_session(&api, &acct, home.path(), root, &long_session(5), false)
            .await
            .unwrap();
        assert_eq!(out.messages, 10);
        let paths: Vec<_> = posts(&log).into_iter().map(|(p, _)| p).collect();
        let convs = paths
            .iter()
            .filter(|p| p.ends_with("/conversations"))
            .count();
        // 3 turns fit, the 4th prompt is refused once, and goes up again in a second one.
        assert_eq!((convs, paths.len()), (2, 1 + 2 + 6 + 1 + 4));
        let s = &State::load(home.path(), &acct.user_id).sessions["s1"];
        assert_eq!((s.turns, s.part, s.part_start), (5, 1, 3));

        // A new conversation that refuses its first prompt too is an error, not a loop.
        *cap.lock().unwrap() = 0;
        let err = sync_session(&api, &acct, home.path(), root, &long_session(9), false)
            .await
            .unwrap_err();
        assert!(is_full(&err), "{err:#}");
        let more = posts(&log).len() - paths.len();
        assert_eq!(more, 3, "refused, a third conversation, refused again");
    }

    #[tokio::test]
    async fn state_from_before_parts_goes_on_in_a_second_conversation() {
        let cap = Arc::new(Mutex::new(2 * MAX_TURNS));
        let (base, log) = capped(cap, Arc::default()).await;
        let master = MasterKey::generate();
        let acct = account(&base, &master);
        let api = acct.api();
        let home = tempfile::tempdir().unwrap();
        let root = Path::new("/w/p");
        sync_session(&api, &acct, home.path(), root, &long_session(125), false)
            .await
            .unwrap();
        // State as an older lumo wrote it: no part fields.
        let path = State::path(home.path(), &acct.user_id);
        let mut raw: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let s = raw["sessions"]["s1"].as_object_mut().unwrap();
        assert!(s.remove("part").is_some() && s.remove("part_start").is_some());
        std::fs::write(&path, serde_json::to_vec(&raw).unwrap()).unwrap();

        let out = sync_session(&api, &acct, home.path(), root, &long_session(127), false)
            .await
            .unwrap();
        assert_eq!(
            (out.new_conversation, out.messages, out.replaced),
            (true, 4, None)
        );
        let posts = posts(&log);
        let (title, _) = conversation_of(&master, &posts[0].1, &posts[252].1);
        assert_eq!(title, "step 0 (2)");
        let s = &State::load(home.path(), &acct.user_id).sessions["s1"];
        assert_eq!((s.turns, s.part, s.part_start), (127, 1, 125));
    }

    #[tokio::test]
    async fn a_deleted_later_part_goes_up_again_alone() {
        let deleted = Arc::new(Mutex::new(Vec::new()));
        let cap = Arc::new(Mutex::new(2 * MAX_TURNS));
        let (base, log) = capped(cap, deleted.clone()).await;
        let master = MasterKey::generate();
        let acct = account(&base, &master);
        let api = acct.api();
        let home = tempfile::tempdir().unwrap();
        let root = Path::new("/w/p");
        sync_session(&api, &acct, home.path(), root, &long_session(127), false)
            .await
            .unwrap();
        let before = posts(&log).len();
        deleted.lock().unwrap().push("C253".into());

        let out = sync_session(&api, &acct, home.path(), root, &long_session(128), false)
            .await
            .unwrap();
        assert_eq!(out.replaced, Some(Replaced::Conversation));
        assert_eq!(
            out.messages, 6,
            "turns 125 to 127, not the first conversation's"
        );
        let posts = posts(&log);
        let (path, conv) = &posts[before];
        assert_eq!(path, "/lumo/v1/spaces/S1/conversations");
        let (title, meta) = conversation_of(&master, &posts[0].1, conv);
        assert_eq!((title.as_str(), &meta["part"]), ("step 0 (2)", &json!(2)));
        assert_eq!(posts[before + 1].1["ParentID"], Value::Null);
        let s = &State::load(home.path(), &acct.user_id).sessions["s1"];
        assert_eq!((s.turns, s.part, s.part_start), (128, 1, 125));
    }
}
