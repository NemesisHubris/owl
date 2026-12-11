//! Hooks: commands run around the agent's work. Each gets the event as JSON on stdin. Exit 0 lets
//! things carry on; exit 2 blocks the tool call (`pre_tool`) or prompt (`user_prompt`), or sends
//! stderr to the model as feedback (`post_tool`, `turn_end`); any other exit is reported and
//! otherwise ignored.
//!
//! On exit 0 a hook may print a JSON object: `{"decision": "block", "reason": "…"}` does what
//! exit 2 does, and `{"additional_context": "…"}` adds text for the model (`session_start`,
//! `user_prompt`). For those two events, plain text on stdout is taken as context too.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use lumo_llm::ChatMessage;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;

const DEFAULT_TIMEOUT_MS: u64 = 60_000;
const MAX_CONTEXT_CHARS: usize = 32 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookEvent {
    /// When the engine starts on a session, new or resumed.
    SessionStart,
    /// When the user sends a prompt, before the model sees it.
    UserPrompt,
    PreTool,
    PostTool,
    TurnEnd,
    /// Before older messages are replaced by a summary.
    PreCompact,
    /// When the engine stops.
    SessionEnd,
    /// When Owl is waiting for you: an approval to answer, or a question. The hook can't answer or
    /// block; it is for a desktop notification or a sound. Its payload has `kind` (`approval` or
    /// `question`) and `message`. Owl addition.
    Notification,
}

impl HookEvent {
    pub fn name(self) -> &'static str {
        match self {
            HookEvent::SessionStart => "session_start",
            HookEvent::UserPrompt => "user_prompt",
            HookEvent::PreTool => "pre_tool",
            HookEvent::PostTool => "post_tool",
            HookEvent::TurnEnd => "turn_end",
            HookEvent::PreCompact => "pre_compact",
            HookEvent::SessionEnd => "session_end",
            HookEvent::Notification => "notification",
        }
    }

    /// Whether plain stdout from the hook is context for the model.
    fn gives_context(self) -> bool {
        matches!(self, HookEvent::SessionStart | HookEvent::UserPrompt)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Hook {
    pub event: HookEvent,
    /// Tool names to run for: `*` wildcards, alternatives separated by `|`. All tools if absent.
    pub matcher: Option<String>,
    pub command: String,
    pub timeout_ms: Option<u64>,
    /// Extra environment variables for the command.
    pub env: BTreeMap<String, String>,
    /// The file it came from, for messages.
    pub source: PathBuf,
}

#[derive(Deserialize)]
struct File {
    #[serde(default)]
    hooks: Value,
}

/// A hook as written: Lumo's own entry, Cursor's (`timeout` in seconds, under an event key), or
/// a Claude Code matcher group (`matcher` with `hooks` inside).
#[derive(Deserialize)]
struct Raw {
    event: Option<String>,
    #[serde(default, rename = "match", alias = "matcher")]
    matcher: Option<String>,
    command: Option<String>,
    timeout_ms: Option<u64>,
    timeout: Option<f64>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    hooks: Option<Vec<Raw>>,
}

/// An event from its name in snake_case, camelCase or PascalCase.
fn event_named(name: &str) -> Option<HookEvent> {
    let mut snake = String::new();
    for (i, c) in name.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                snake.push('_');
            }
            snake.push(c.to_ascii_lowercase());
        } else {
            snake.push(c);
        }
    }
    serde_json::from_value(Value::String(snake)).ok()
}

/// Hooks from the value of a `hooks` key: a list whose entries each name their `event`, or an
/// object keyed by event, as Cursor and Claude Code write it. Returns the hooks and what was
/// skipped.
pub fn parse(hooks: Value) -> Result<(Vec<Hook>, Vec<String>), String> {
    let mut out = Vec::new();
    let mut skipped = Vec::new();
    let raws = |v: Value| serde_json::from_value::<Vec<Raw>>(v).map_err(|e| e.to_string());
    match hooks {
        Value::Null => {}
        Value::Array(_) => {
            for raw in raws(hooks)? {
                let Some(name) = raw.event.clone() else {
                    return Err("a hook needs an `event`".into());
                };
                match event_named(&name) {
                    Some(event) => add(raw, event, None, &mut out, &mut skipped)?,
                    None => skipped.push(format!("unknown hook event `{name}`, skipped")),
                }
            }
        }
        Value::Object(by_event) => {
            for (name, list) in by_event {
                let Some(event) = event_named(&name) else {
                    skipped.push(format!("unknown hook event `{name}`, skipped"));
                    continue;
                };
                for raw in raws(list).map_err(|e| format!("`{name}`: {e}"))? {
                    add(raw, event, None, &mut out, &mut skipped)?;
                }
            }
        }
        _ => return Err("`hooks` should be a list or an object keyed by event".into()),
    }
    Ok((out, skipped))
}

fn add(
    raw: Raw,
    event: HookEvent,
    group_matcher: Option<String>,
    out: &mut Vec<Hook>,
    skipped: &mut Vec<String>,
) -> Result<(), String> {
    let matcher = raw.matcher.or(group_matcher);
    if let Some(inner) = raw.hooks {
        for r in inner {
            add(r, event, matcher.clone(), out, skipped)?;
        }
        return Ok(());
    }
    if let Some(kind) = raw.kind.filter(|k| k != "command") {
        skipped.push(format!(
            "`{kind}` hooks aren't supported (only commands), skipped"
        ));
        return Ok(());
    }
    let command = raw
        .command
        .ok_or_else(|| format!("a `{}` hook needs a `command`", event.name()))?;
    out.push(Hook {
        event,
        matcher,
        command,
        timeout_ms: raw
            .timeout_ms
            .or(raw.timeout.map(|s| (s * 1000.0).round() as u64)),
        env: raw.env,
        source: PathBuf::new(),
    });
    Ok(())
}

#[derive(Debug, Clone, Default)]
pub struct Hooks {
    pub list: Vec<Hook>,
}

/// What running the hooks for an event came to.
#[derive(Debug, Default, PartialEq)]
pub struct Outcome {
    /// Exit-2 messages: a block for `pre_tool`, feedback for the model otherwise.
    pub stop: Vec<String>,
    /// Text the hooks want the model to see.
    pub context: Vec<String>,
    /// Hooks that failed in some other way, for the user.
    pub warnings: Vec<String>,
}

/// What one hook said.
#[derive(Debug, Default)]
struct Reply {
    stop: Option<String>,
    context: Option<String>,
}

#[derive(Deserialize)]
struct Structured {
    decision: Option<String>,
    reason: Option<String>,
    additional_context: Option<String>,
}

/// A `hooks.json`, and what in it was skipped.
pub fn load(path: &Path) -> Result<(Vec<Hook>, Vec<String>), String> {
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let f: File = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let (mut hooks, skipped) = parse(f.hooks)?;
    for h in &mut hooks {
        h.source = path.to_path_buf();
    }
    Ok((hooks, skipped))
}

pub fn matches(pattern: &str, name: &str) -> bool {
    fn glob(p: &[u8], s: &[u8]) -> bool {
        match (p.first(), s.first()) {
            (None, None) => true,
            (Some(b'*'), _) => glob(&p[1..], s) || (!s.is_empty() && glob(p, &s[1..])),
            (Some(a), Some(b)) if a == b => glob(&p[1..], &s[1..]),
            _ => false,
        }
    }
    pattern
        .split('|')
        .any(|alt| glob(alt.trim().as_bytes(), name.as_bytes()))
}

impl Hooks {
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    pub fn has(&self, event: HookEvent) -> bool {
        self.list.iter().any(|h| h.event == event)
    }

    /// Run the hooks for `event` (and `tool`, if it's a tool event) with `payload` on stdin.
    pub async fn run(
        &self,
        event: HookEvent,
        tool: Option<&str>,
        root: &Path,
        payload: Value,
    ) -> Outcome {
        let mut out = Outcome::default();
        for h in self.list.iter().filter(|h| h.event == event) {
            if let (Some(m), Some(t)) = (&h.matcher, tool)
                && !matches(m, t)
            {
                continue;
            }
            match run_one(h, root, &payload, tool).await {
                Ok(reply) => {
                    out.stop.extend(reply.stop);
                    out.context.extend(reply.context);
                }
                Err(e) => out.warnings.push(format!("hook `{}`: {e}", h.command)),
            }
        }
        out
    }
}

async fn run_one(
    h: &Hook,
    root: &Path,
    payload: &Value,
    tool: Option<&str>,
) -> Result<Reply, String> {
    let files: Vec<&str> = payload["output"]["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| f["path"].as_str())
        .collect();
    // Owl: inside the OS sandbox when the user put hooks in it.
    let mut cmd = lumo_tools::sandbox::confine_part(
        lumo_tools::sandbox::Part::Hooks,
        lumo_tools::shell_command(&h.command),
        root,
        root,
    )?;
    cmd.current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("LUMO_CODE", "1")
        .env("OWL_CODE", "1")
        .env("LUMO_ROOT", root)
        .env("LUMO_HOOK_EVENT", payload["event"].as_str().unwrap_or(""))
        .env("LUMO_TOOL", tool.unwrap_or(""))
        .env("LUMO_FILES", files.join(" "))
        .envs(&h.env)
        .kill_on_drop(true);
    lumo_tools::detach(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let mut stdin = child.stdin.take().ok_or("couldn't write to its input")?;
    let input = payload.to_string();
    tokio::spawn(async move {
        let _ = stdin.write_all(input.as_bytes()).await;
    });
    let timeout = Duration::from_millis(h.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS));
    let out = tokio::time::timeout(timeout, child.wait_with_output())
        .await
        .map_err(|_| {
            format!(
                "timed out after {}",
                lumo_tools::human_elapsed(timeout.as_secs())
            )
        })?
        .map_err(|e| e.to_string())?;
    let text = |b: &[u8]| String::from_utf8_lossy(b).trim().to_string();
    let said_no = |msg: String| {
        if msg.is_empty() {
            format!("`{}` said no", h.command)
        } else {
            msg
        }
    };
    match out.status.code() {
        Some(0) => {
            let stdout = text(&out.stdout);
            let mut reply = Reply::default();
            match serde_json::from_str::<Structured>(&stdout) {
                Ok(s) if stdout.starts_with('{') => {
                    if s.decision.as_deref() == Some("block") {
                        reply.stop = Some(said_no(s.reason.unwrap_or_default()));
                    }
                    reply.context = s.additional_context;
                }
                _ if h.event.gives_context() && !stdout.is_empty() => reply.context = Some(stdout),
                _ => {}
            }
            reply.context = reply
                .context
                .map(|c| c.trim().chars().take(MAX_CONTEXT_CHARS).collect::<String>())
                .filter(|c| !c.is_empty());
            Ok(reply)
        }
        Some(2) => {
            let msg = match text(&out.stderr) {
                e if e.is_empty() => text(&out.stdout),
                e => e,
            };
            Ok(Reply {
                stop: Some(said_no(msg)),
                context: None,
            })
        }
        Some(c) => Err(format!("exit {c}: {}", text(&out.stderr))),
        None => Err("killed by a signal".into()),
    }
}

/// The JSON a hook receives.
pub fn payload(event: &str, session_id: &str, extra: Value) -> Value {
    let mut v = json!({ "event": event, "session_id": session_id });
    if let (Some(v), Value::Object(extra)) = (v.as_object_mut(), extra) {
        v.extend(extra);
    }
    v
}

/// The conversation for a hook: every message but the system prompt, without image data.
pub fn messages(msgs: &[ChatMessage]) -> Value {
    msgs.iter()
        .filter(|m| !matches!(m, ChatMessage::System { .. }))
        .filter_map(|m| {
            let mut v = serde_json::to_value(m).ok()?;
            if let Some(o) = v.as_object_mut() {
                o.remove("images");
            }
            Some(v)
        })
        .collect()
}

/// A user message as the model sees it, with what hooks added.
pub fn with_context(mut content: String, context: &[String]) -> String {
    for c in context {
        content.push_str(&format!("\n\n<context source=\"hooks\">\n{c}\n</context>"));
    }
    content
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matcher() {
        assert!(matches("bash__run", "bash__run"));
        assert!(matches("filesystem__fs_*", "filesystem__fs_edit"));
        assert!(matches("x | filesystem__fs_write", "filesystem__fs_write"));
        assert!(!matches("filesystem__fs_*", "bash__run"));
        assert!(matches("*", "anything"));
    }

    fn hook(event: HookEvent, matcher: Option<&str>, command: &str) -> Hook {
        Hook {
            event,
            matcher: matcher.map(String::from),
            command: command.into(),
            timeout_ms: None,
            env: BTreeMap::new(),
            source: PathBuf::new(),
        }
    }

    #[test]
    fn reads_the_list_the_event_keyed_and_claude_layouts() {
        let (list, skipped) = parse(json!([
            { "event": "pre_tool", "match": "bash__run", "command": "a", "timeout_ms": 500 },
            { "event": "beforeReadFile", "command": "x" },
        ]))
        .unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].timeout_ms, Some(500));
        assert_eq!(skipped, ["unknown hook event `beforeReadFile`, skipped"]);
        // Claude Code's name for the "waiting for you" event is accepted as it is.
        let (n, _) = parse(json!({ "Notification": [{ "command": "n" }] })).unwrap();
        assert_eq!(n[0].event, HookEvent::Notification);

        let (keyed, skipped) = parse(json!({
            "sessionStart": [{ "command": "b", "timeout": 30 }],
            "UserPrompt": [{ "command": "c", "env": { "K": "v" } }],
            "session_end": [{ "command": "d", "timeout": 2.5 }],
            "PreTool": [{
                "matcher": "filesystem__*",
                "hooks": [
                    { "type": "command", "command": "e" },
                    { "type": "prompt", "prompt": "is this safe?" },
                ],
            }],
            "stop": [{ "command": "f" }],
        }))
        .unwrap();
        let got: Vec<_> = keyed
            .iter()
            .map(|h| {
                (
                    h.event,
                    h.command.as_str(),
                    h.matcher.as_deref(),
                    h.timeout_ms,
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                (HookEvent::PreTool, "e", Some("filesystem__*"), None),
                (HookEvent::UserPrompt, "c", None, None),
                (HookEvent::SessionStart, "b", None, Some(30_000)),
                (HookEvent::SessionEnd, "d", None, Some(2_500)),
            ]
        );
        assert_eq!(keyed[1].env["K"], "v");
        assert_eq!(skipped.len(), 2, "{skipped:?}");
        assert!(skipped.iter().any(|s| s.contains("`prompt` hooks")));
        assert!(skipped.iter().any(|s| s.contains("`stop`")));

        assert!(
            parse(json!({ "turn_end": [{ "timeout": 1 }] }))
                .unwrap_err()
                .contains("command")
        );
        assert!(parse(json!("nope")).is_err());
        assert!(parse(Value::Null).unwrap().0.is_empty());
    }

    #[tokio::test]
    async fn json_replies_and_plain_context() {
        let d = tempfile::tempdir().unwrap();
        let mut with_env = hook(HookEvent::UserPrompt, None, "echo \"top_k=$TOP_K\"");
        with_env.env.insert("TOP_K".into(), "5".into());
        let hooks = Hooks {
            list: vec![
                hook(
                    HookEvent::UserPrompt,
                    None,
                    r#"echo '{"additional_context": "recalled: uses nextest"}'"#,
                ),
                with_env,
                hook(
                    HookEvent::PreTool,
                    None,
                    r#"echo '{"decision": "block", "reason": "not on main"}'"#,
                ),
                hook(
                    HookEvent::PostTool,
                    None,
                    "echo 'plain text is ignored here'",
                ),
            ],
        };
        let o = hooks
            .run(
                HookEvent::UserPrompt,
                None,
                d.path(),
                payload("user_prompt", "s", json!({ "prompt": "hi" })),
            )
            .await;
        assert_eq!(o.context, ["recalled: uses nextest", "top_k=5"]);
        assert!(o.stop.is_empty());
        let o = hooks
            .run(HookEvent::PreTool, Some("bash__run"), d.path(), json!({}))
            .await;
        assert_eq!(o.stop, ["not on main"]);
        let o = hooks
            .run(HookEvent::PostTool, Some("bash__run"), d.path(), json!({}))
            .await;
        assert_eq!(o, Outcome::default());
    }

    #[tokio::test]
    async fn exit_two_stops_and_others_warn() {
        let d = tempfile::tempdir().unwrap();
        let hooks = Hooks {
            list: vec![
                hook(
                    HookEvent::PreTool,
                    Some("bash__run"),
                    r#"grep -q 'rm -rf' && { echo "no rm -rf here" >&2; exit 2; }; exit 0"#,
                ),
                hook(HookEvent::PreTool, Some("filesystem__*"), "exit 2"),
                hook(
                    HookEvent::PostTool,
                    None,
                    "echo \"$LUMO_FILES\" >&2; exit 2",
                ),
                hook(HookEvent::TurnEnd, None, "exit 7"),
            ],
        };
        let pre = |cmd: &str| {
            payload(
                "pre_tool",
                "s",
                json!({ "tool": "bash__run", "args": { "command": cmd } }),
            )
        };
        let o = hooks
            .run(
                HookEvent::PreTool,
                Some("bash__run"),
                d.path(),
                pre("rm -rf /"),
            )
            .await;
        assert_eq!(o.stop, ["no rm -rf here"]);
        let o = hooks
            .run(HookEvent::PreTool, Some("bash__run"), d.path(), pre("ls"))
            .await;
        assert_eq!(o, Outcome::default());
        let post = payload(
            "post_tool",
            "s",
            json!({ "output": { "files": [{ "path": "a.rs" }, { "path": "b.rs" }] } }),
        );
        let o = hooks
            .run(
                HookEvent::PostTool,
                Some("filesystem__fs_edit"),
                d.path(),
                post,
            )
            .await;
        assert_eq!(o.stop, ["a.rs b.rs"]);
        let o = hooks
            .run(
                HookEvent::TurnEnd,
                None,
                d.path(),
                payload("turn_end", "s", json!({})),
            )
            .await;
        assert!(o.stop.is_empty() && o.warnings[0].contains("exit 7"));
    }
}
