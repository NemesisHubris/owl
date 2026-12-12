//! Built-in tools. Names follow Lumo Desktop's `connector__tool` convention so the web app's
//! tool timeline renders coding sessions without changes.

mod alias;
pub mod background;
mod bash;
pub mod co_author;
mod compress;
pub mod config;
mod extension;
mod fs;
mod hidden;
mod hostlist;
pub mod memory;
#[cfg(unix)]
pub mod netproxy;
mod notebook;
mod office;
mod path;
mod pdf;
pub mod sandbox;
pub mod scratch;
mod search;
mod secret_env;
mod secretscan;
mod shell;
mod skills;
#[cfg(any(test, feature = "test-support"))]
pub mod testing;
mod web;

use std::path::PathBuf;
use std::sync::Arc;

use futures::future::BoxFuture;
use lumo_llm::ToolSpec;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

pub use alias::Alias;

/// The argument the model sets on a call that can send data out (an MCP tool that isn't
/// read-only) when it passes on what it read. Taken out before the call runs. Setting it only
/// ever makes the call ask; leaving it out exempts nothing, since a steered model could.
pub const SHARES_READ: &str = "shares_read_content";

/// How [`SHARES_READ`] is described to the model.
pub const SHARES_READ_HELP: &str = "Lumo Code: set to true if this call passes on, in any form \
     (copied, summarized, reworded or encoded), content you read from files, commands, web pages \
     or other tools, other than this server's own results. The user is asked first. Not sent to \
     the server.";
pub use bash::{BashOutput, BashRun, detach, read_output, shell_command};
pub use compress::OutputStore;
pub use extension::CommandTool;
pub use fs::{FsEdit, FsRead, FsSearch, FsWrite};
pub use hidden::{
    contains_hidden, has_hidden, reveal, reveal_value, strip_hidden, strip_hidden_value,
    strip_smuggled,
};
pub use memory::Remember;
pub use notebook::NotebookEdit;
pub use path::{
    add_dir, auto_executed, build_runner, extra_dirs, read_inside, resolve, resolve_or_scratch,
    resolve_write, scratch_dirs, write_nofollow,
};
pub use search::{
    Declined, FIELD_CONTENT, FILE_FIELDS, Function, Hit, Match, Matched, Part, Provider, Span,
    file_paths, find_files, find_in_workspace, highlight, highlight_match, matches, matches_path,
    shaped, term,
};
pub use skills::{LoadSkill, MAX_BYTES as MAX_SKILL_BYTES, SkillInfo};
pub use web::WebFetch;

/// `$LUMO_HOME`, defaulting to `~/.lumo`. Always absolute: a relative home would be the
/// project's own folder, read as the user's settings without any trust check. `lumo` refuses to
/// start without one (see [`try_lumo_home`]); anything that gets here without one is handed a
/// folder in the temp directory that no project names.
pub fn lumo_home() -> PathBuf {
    // In tests (this crate's, and others' through the test-support feature), a test without a
    // home of its own gets the empty per-process folder, never the real ~/.lumo. A test that
    // runs a process of its own to try an unset or empty home says so with LUMO_TEST_ANY_HOME.
    #[cfg(any(test, feature = "test-support"))]
    if std::env::var_os("LUMO_HOME").is_none_or(|h| h.is_empty())
        && std::env::var_os("LUMO_TEST_ANY_HOME").is_none()
    {
        return no_home().clone();
    }
    try_lumo_home().unwrap_or_else(|_| no_home().clone())
}

/// `$LUMO_HOME` as an absolute path, or why there is none. An empty `LUMO_HOME` counts as unset;
/// a relative one is taken against the current directory.
pub fn try_lumo_home() -> Result<PathBuf, String> {
    resolve_home(
        std::env::var_os("LUMO_HOME"),
        dirs::home_dir(),
        std::env::current_dir().ok(),
    )
}

/// What [`try_lumo_home`] tells someone when there is no home.
pub const NO_HOME: &str = "can't find your home folder; set HOME or LUMO_HOME";

fn resolve_home(
    var: Option<std::ffi::OsString>,
    home_dir: Option<PathBuf>,
    cwd: Option<PathBuf>,
) -> Result<PathBuf, String> {
    let absolute = |p: PathBuf| p.is_absolute().then_some(p);
    match var.filter(|v| !v.is_empty()).map(PathBuf::from) {
        Some(v) if v.is_absolute() => Some(v),
        Some(v) => cwd.and_then(absolute).map(|c| c.join(v)),
        None => home_dir.and_then(absolute).map(|h| h.join(".lumo")),
    }
    .ok_or_else(|| NO_HOME.to_string())
}

/// A folder nobody's project can be, for the rare caller that runs without a home: one per
/// process, so what it writes there it can read back.
fn no_home() -> &'static PathBuf {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let tmp = Some(std::env::temp_dir())
            .filter(|t| t.is_absolute())
            .unwrap_or_else(|| PathBuf::from(std::path::MAIN_SEPARATOR_STR));
        tmp.join(format!("lumo-no-home-{}-{nanos}", std::process::id()))
    })
}

/// How long something took, for people: "0.7s" under 10 seconds, then "42s", "1m 18s", "10m",
/// "1h 5m".
pub fn human_duration(secs: f64) -> String {
    if secs < 9.95 {
        return format!("{secs:.1}s");
    }
    human_elapsed(secs.round() as u64)
}

/// A whole number of seconds, for people: "42s", "1m 18s", "10m", "1h 5m". For timers that tick
/// every second, where tenths would flicker.
pub fn human_elapsed(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 if secs.is_multiple_of(60) => format!("{}m", secs / 60),
        60..3600 => format!("{}m {}s", secs / 60, secs % 60),
        _ if secs % 3600 / 60 == 0 => format!("{}h", secs / 3600),
        _ => format!("{}h {}m", secs / 3600, secs % 3600 / 60),
    }
}

/// What a tool can do, used by the permission system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    Read,
    Write,
    Execute,
}

#[derive(Debug, Clone)]
pub struct ToolContext {
    pub root: PathBuf,
    pub cancel: CancellationToken,
    /// One-line updates on a long-running call, shown while it runs.
    pub progress: Option<tokio::sync::mpsc::UnboundedSender<String>>,
    /// Whether a permissions `allow` rule names this call. It unlocks what a tool keeps off by
    /// default, such as `web__fetch` reaching private addresses.
    pub allowed_by_rule: bool,
    /// The id of the session the call is part of, where there is one, so a tool can tell it
    /// from the project's other sessions.
    pub session: Option<String>,
    /// The permission mode of the session the call is part of (`ask`, `auto-edit`, `auto`,
    /// `plan` or `yolo`), where there is one. A tool that starts other agents gives them no more
    /// than this (Owl addition).
    pub permission_mode: Option<&'static str>,
    /// In auto mode, what the person typed in this session. A tool that starts agents gives
    /// their reviewer this to judge against, since a task the model wrote is not the person's
    /// word (Owl addition).
    pub person_said: Option<std::sync::Arc<Vec<String>>>,
}

impl ToolContext {
    pub fn report(&self, text: impl Into<String>) {
        if let Some(p) = &self.progress {
            let _ = p.send(text.into());
        }
    }
}

/// A session a tool call ran of its own (a subagent), and the hash its chain ended on, so
/// `lumo verify` can check it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TraceLink {
    pub session_id: String,
    pub head: String,
}

/// A file touched by a tool, with content hashes before and after (SHA-256 hex, `None` if the
/// file did not exist). Recorded in the trace so `lumo verify` can check the working tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileChange {
    pub path: String,
    pub before: Option<String>,
    pub after: Option<String>,
    /// The content `before` hashes, handed to the engine so it can keep the pre-change version
    /// for review. Never written to the trace.
    #[serde(skip)]
    pub original: Option<Arc<Vec<u8>>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "text", rename_all = "snake_case")]
pub enum Detail {
    /// Unified diff.
    Diff(String),
    /// Command or tool output shown to the user.
    Output(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolOutput {
    /// What the model sees.
    pub content: String,
    pub is_error: bool,
    /// One-line result for the UI, e.g. `exit 0 · 1.2s` or `+3 −1`.
    pub summary: String,
    pub detail: Option<Detail>,
    pub files: Vec<FileChange>,
    /// Bytes left out of `content` by shortening the output.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub saved: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub traces: Vec<TraceLink>,
    /// Where content in this result came from, when someone other than the user wrote some of
    /// it, for a tool that's only sometimes external (see [`Tool::external`]): the agent then
    /// treats the result as untrusted, as it does every result of an external tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub untrusted: Option<String>,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

impl ToolOutput {
    pub fn ok(content: impl Into<String>, summary: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
            summary: summary.into(),
            detail: None,
            files: vec![],
            saved: 0,
            traces: vec![],
            untrusted: None,
        }
    }

    pub fn error(message: impl Into<String>) -> Self {
        let message = message.into();
        Self {
            summary: message.lines().next().unwrap_or("").to_string(),
            content: format!("Error: {message}"),
            is_error: true,
            detail: None,
            files: vec![],
            saved: 0,
            traces: vec![],
            untrusted: None,
        }
    }

    pub fn with_detail(mut self, detail: Detail) -> Self {
        self.detail = Some(detail);
        self
    }
}

pub trait Tool: Send + Sync {
    fn spec(&self) -> ToolSpec;
    /// The built-in name behind this tool, which permissions, hooks and traces use.
    fn canonical_name(&self) -> String {
        self.spec().name
    }
    fn effect(&self) -> Effect;
    /// Whether a call can run at the same time as others like it: it only looks, waits on no
    /// one, and shares no state with them, so the order they finish in doesn't matter. Not the
    /// same as `Effect::Read`, which is only about asking for permission.
    fn concurrent(&self) -> bool {
        false
    }
    /// Short human title for a call, e.g. the command line or the path.
    fn title(&self, args: &Value) -> String;
    /// Where in the workspace the call runs, relative to its root, when that isn't the root
    /// (a shell command's `cwd`). The agent shows it before the title, and no allow rule or
    /// "always" covers such a call: what a command does depends on where it runs.
    fn place(&self, _args: &Value, _root: &std::path::Path) -> Option<String> {
        None
    }
    /// What the call would do, shown when asking for approval (e.g. a diff).
    fn preview(&self, _args: &Value, _ctx: &ToolContext) -> Option<Detail> {
        None
    }
    /// Why the call won't be run, checked before asking for approval.
    fn refuse(&self, _args: &Value, _ctx: &ToolContext) -> Option<String> {
        None
    }
    /// A better tool for what the call does, which the agent adds as a note
    /// (`[Lumo Code note: …]`) to its result after it runs, or to the denial if the user
    /// denies it.
    fn hint(&self, _args: &Value, _ctx: &ToolContext) -> Option<String> {
        None
    }

    /// Whether what the tool returns comes from outside (the web) and may carry instructions
    /// meant for the model; the agent warns it about such content after each result.
    fn external(&self) -> bool {
        false
    }
    /// Whether a call can reach people or systems beyond the tool's own server (send mail,
    /// post a message, open an issue): MCP's `openWorldHint`, true when the server doesn't say.
    /// Once a session has read untrusted content, such a tool asks even when it carries only
    /// what its own server returned.
    fn open_world(&self) -> bool {
        true
    }
    /// Who wrote this tool's description and schema, when it's someone the user hasn't vetted
    /// (an MCP server added by hand). They reach the model with every request it's offered in,
    /// so they count as untrusted content for as long as the tool is offered.
    fn untrusted_definition(&self) -> Option<String> {
        None
    }
    /// For a tool whose server can change it under the user (an MCP tool): a key naming the
    /// tool at its server's destination, and a hash of its definition. An `allow` rule covers the
    /// tool only while the hash is the one pinned when the rule first matched it.
    fn pin(&self) -> Option<(String, String)> {
        None
    }
    /// Paths in a scratch directory (`/tmp`) the call would create, so the agent can remind
    /// the model to delete them. Checked before the call runs.
    fn scratch(&self, _args: &Value, _ctx: &ToolContext) -> Vec<PathBuf> {
        Vec::new()
    }
    fn run<'a>(&'a self, args: Value, ctx: &'a ToolContext) -> BoxFuture<'a, ToolOutput>;
}

/// Tools the model doesn't see until their group is enabled, so a large set (an MCP server's)
/// only costs context once it's wanted.
#[derive(Clone)]
pub struct Group {
    pub name: String,
    pub tools: Vec<Arc<dyn Tool>>,
}

#[derive(Clone, Default)]
pub struct Registry {
    tools: Vec<Arc<dyn Tool>>,
    deferred: Vec<Group>,
    /// Shared by clones, so a tool that enables a group changes what the session's registry
    /// offers on the next model call.
    enabled: Arc<std::sync::Mutex<std::collections::BTreeSet<String>>>,
}

impl Registry {
    pub fn builtin() -> Self {
        let mut r = Self::default();
        r.register(Arc::new(FsRead));
        r.register(Arc::new(FsSearch));
        r.register(Arc::new(FsWrite));
        r.register(Arc::new(FsEdit));
        r.register(Arc::new(notebook::NotebookEdit));
        let outputs = Arc::new(OutputStore::default());
        r.register(Arc::new(BashRun {
            outputs: Some(outputs.clone()),
        }));
        r.register(Arc::new(BashOutput { outputs }));
        r.register(Arc::new(background::TaskOutput));
        r.register(Arc::new(background::TaskStop));
        r.register(Arc::new(config::ConfigSet));
        r.register(Arc::new(WebFetch::default()));
        r
    }

    pub fn register(&mut self, tool: Arc<dyn Tool>) {
        let name = tool.spec().name;
        self.tools.retain(|t| t.spec().name != name);
        self.tools.push(tool);
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.active().into_iter().find(|t| t.spec().name == name)
    }

    pub fn specs(&self) -> Vec<ToolSpec> {
        self.active().iter().map(|t| t.spec()).collect()
    }

    pub fn remove(&mut self, name: &str) -> Option<Arc<dyn Tool>> {
        let i = self.tools.iter().position(|t| t.spec().name == name)?;
        Some(self.tools.remove(i))
    }

    pub fn names(&self) -> Vec<String> {
        self.active().iter().map(|t| t.spec().name).collect()
    }

    /// The tools the model is offered: the registered ones, then those of enabled groups.
    pub fn offered(&self) -> Vec<Arc<dyn Tool>> {
        self.active()
    }

    /// The tools the model is offered: the registered ones, then those of enabled groups.
    fn active(&self) -> Vec<Arc<dyn Tool>> {
        let enabled = self.enabled.lock().unwrap();
        let groups = self.deferred.iter().filter(|g| enabled.contains(&g.name));
        (self.tools.iter().cloned())
            .chain(groups.flat_map(|g| g.tools.iter().cloned()))
            .collect()
    }

    /// Hold `group`'s tools back until it's enabled.
    pub fn defer(&mut self, group: Group) {
        self.deferred.retain(|g| g.name != group.name);
        self.deferred.push(group);
    }

    pub fn deferred(&self) -> &[Group] {
        &self.deferred
    }

    /// Offer a deferred group's tools from the next model call on. False if there's no such
    /// group or it was already enabled.
    pub fn enable(&self, group: &str) -> bool {
        self.deferred.iter().any(|g| g.name == group)
            && self.enabled.lock().unwrap().insert(group.to_string())
    }

    pub fn enabled(&self) -> Vec<String> {
        self.enabled.lock().unwrap().iter().cloned().collect()
    }

    /// The deferred group that has a tool called `tool`.
    pub fn group_of(&self, tool: &str) -> Option<&str> {
        (self.deferred.iter())
            .find(|g| g.tools.iter().any(|t| t.spec().name == tool))
            .map(|g| g.name.as_str())
    }

    /// The tools, deferred ones included, that `keep` accepts. Enabling a group in the result
    /// enables it here too.
    pub fn filtered(&self, keep: impl Fn(&str, &dyn Tool) -> bool) -> Registry {
        let keep = |t: &Arc<dyn Tool>| keep(&t.spec().name, t.as_ref());
        Registry {
            tools: self.tools.iter().filter(|t| keep(t)).cloned().collect(),
            deferred: (self.deferred.iter())
                .map(|g| Group {
                    name: g.name.clone(),
                    tools: g.tools.iter().filter(|t| keep(t)).cloned().collect(),
                })
                .filter(|g| !g.tools.is_empty())
                .collect(),
            enabled: self.enabled.clone(),
        }
    }
}

#[cfg(test)]
mod registry_tests {
    use super::*;

    #[test]
    fn deferred_groups_join_once_enabled_in_every_clone() {
        let mut r = Registry::default();
        r.register(Arc::new(FsRead));
        r.defer(Group {
            name: "web".into(),
            tools: vec![Arc::new(FsSearch), Arc::new(FsWrite)],
        });
        let read = FsRead.spec().name;
        let search = FsSearch.spec().name;
        let write = FsWrite.spec().name;
        assert_eq!(r.names(), std::slice::from_ref(&read));
        assert!(r.get(&search).is_none());
        assert_eq!(r.group_of(&search), Some("web"));

        let reads = r.filtered(|_, t| t.effect() == Effect::Read);
        assert!(!r.enable("nope"));
        assert!(reads.enable("web") && !r.enable("web"));
        assert_eq!(r.names(), [read.clone(), search.clone(), write]);
        assert_eq!(reads.names(), [read, search]);
        assert_eq!(r.enabled(), ["web"]);
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(bytes))
}

/// Hash of a file's current content, `None` if it does not exist.
pub fn file_hash(path: &std::path::Path) -> Option<String> {
    std::fs::read(path).ok().map(|b| sha256_hex(&b))
}

pub(crate) fn str_arg<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing string argument `{key}`"))
}

/// Rename argument keys the model mangled with a stray quote, backslash or whitespace
/// (`old_string"` for `old_string`). A key is renamed only when it isn't in the schema and,
/// cleaned, is a schema key the call didn't send, so the repair never changes what a call
/// means. Returns the renames, `(from, to)`.
pub fn repair_keys(
    parameters: &Value,
    args: &mut serde_json::Map<String, Value>,
) -> Vec<(String, String)> {
    let Some(known) = parameters.get("properties").and_then(Value::as_object) else {
        return Vec::new();
    };
    let unknown: Vec<String> = args
        .keys()
        .filter(|k| !known.contains_key(*k))
        .cloned()
        .collect();
    let mut renamed = Vec::new();
    for key in unknown {
        let clean = key
            .trim_matches(|c: char| c == '"' || c == '\\' || c.is_whitespace())
            .to_string();
        if known.contains_key(&clean) && !args.contains_key(&clean) {
            let value = args.remove(&key).expect("key is in args");
            args.insert(clean.clone(), value);
            renamed.push((key, clean));
        }
    }
    renamed
}

/// Decode arguments the model sent as a JSON string where the schema wants an array or an object
/// (`"[\"a\", \"b\"]"` for `["a", "b"]`). A string is decoded only when it parses as the type
/// the schema wants, so a call that means a string keeps it. Returns the keys decoded.
pub fn repair_values(parameters: &Value, args: &mut serde_json::Map<String, Value>) -> Vec<String> {
    let Some(known) = parameters.get("properties").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut decoded = Vec::new();
    for (key, value) in args.iter_mut() {
        let Value::String(s) = value else { continue };
        let wants = (known.get(key))
            .and_then(|p| p.get("type"))
            .and_then(Value::as_str);
        match (wants, serde_json::from_str::<Value>(s.trim())) {
            (Some("array"), Ok(v @ Value::Array(_)))
            | (Some("object"), Ok(v @ Value::Object(_))) => {
                *value = v;
                decoded.push(key.clone());
            }
            _ => {}
        }
    }
    decoded
}

/// Argument keys that aren't in the schema.
pub fn unknown_keys(parameters: &Value, args: &serde_json::Map<String, Value>) -> Vec<String> {
    let Some(known) = parameters.get("properties").and_then(Value::as_object) else {
        return Vec::new();
    };
    args.keys()
        .filter(|k| !known.contains_key(*k))
        .cloned()
        .collect()
}

/// Truncate to `max` bytes on a char boundary, keeping the end (where errors usually are).
/// A command cut to one line of at most 60 characters.
pub(crate) fn clip_command(c: &str) -> String {
    let one: String = c.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > 60 {
        format!("{}…", one.chars().take(59).collect::<String>())
    } else {
        one
    }
}

pub(crate) fn tail(s: &str, max: usize) -> (String, bool) {
    if s.len() <= max {
        return (s.to_string(), false);
    }
    let mut start = s.len() - max;
    while !s.is_char_boundary(start) {
        start += 1;
    }
    (s[start..].to_string(), true)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    #[test]
    fn the_home_is_absolute_or_there_is_none() {
        use std::path::PathBuf;
        let resolve = |var: Option<&str>, home: Option<&str>, cwd: Option<&str>| {
            super::resolve_home(
                var.map(Into::into),
                home.map(PathBuf::from),
                cwd.map(PathBuf::from),
            )
        };
        let (abs, cwd) = if cfg!(windows) {
            (r"C:\u\home", r"C:\repo")
        } else {
            ("/u/home", "/repo")
        };
        let abs = PathBuf::from(abs);
        // No LUMO_HOME and no home folder: no home, not ".lumo" in the project.
        assert!(resolve(None, None, Some(cwd)).is_err());
        assert!(
            resolve(Some(""), None, Some(cwd)).is_err(),
            "empty counts as unset"
        );
        // A relative HOME is no better than none.
        assert!(resolve(None, Some("rel"), Some(cwd)).is_err());
        // Unchanged when a home resolves.
        assert_eq!(
            resolve(None, Some(abs.to_str().unwrap()), Some(cwd)),
            Ok(abs.join(".lumo"))
        );
        assert_eq!(
            resolve(Some(abs.to_str().unwrap()), None, None),
            Ok(abs.clone())
        );
        assert_eq!(
            resolve(Some(""), Some(abs.to_str().unwrap()), Some(cwd)),
            Ok(abs.join(".lumo")),
            "empty LUMO_HOME falls back to the home folder"
        );
        // A relative LUMO_HOME is taken against the current directory, once.
        assert_eq!(
            resolve(Some("cfg"), None, Some(cwd)),
            Ok(PathBuf::from(cwd).join("cfg"))
        );
        assert!(resolve(Some("cfg"), None, None).is_err());
        // The fallback for callers that run without one is absolute too.
        assert!(super::no_home().is_absolute());
    }

    fn repair(args: serde_json::Value) -> (serde_json::Value, Vec<(String, String)>) {
        let schema = json!({ "properties": { "path": {}, "old_string": {}, "new_string": {} } });
        let mut args = args.as_object().unwrap().clone();
        let renamed = super::repair_keys(&schema, &mut args);
        (serde_json::Value::Object(args), renamed)
    }

    #[test]
    fn stray_quotes_and_backslashes_are_stripped_from_keys() {
        let (args, renamed) = repair(json!({
            "path": "a", "old_string\"": "x", "new_string\\\"": "y"
        }));
        assert_eq!(
            args,
            json!({ "path": "a", "old_string": "x", "new_string": "y" })
        );
        assert_eq!(renamed.len(), 2);
    }

    #[test]
    fn arrays_and_objects_sent_as_strings_are_decoded() {
        let schema = json!({ "properties": {
            "tasks": { "type": "array" },
            "opts": { "type": "object" },
            "text": { "type": "string" },
            "more": { "type": "array" },
        } });
        let mut args = json!({
            "tasks": "[\"a\", \"b\"]",
            "opts": " {\"x\": 1} ",
            "text": "[\"stays\"]",
            "more": "not json",
        })
        .as_object()
        .unwrap()
        .clone();
        let mut decoded = super::repair_values(&schema, &mut args);
        decoded.sort();
        assert_eq!(decoded, ["opts", "tasks"]);
        assert_eq!(
            serde_json::Value::Object(args),
            json!({ "tasks": ["a", "b"], "opts": {"x": 1}, "text": "[\"stays\"]", "more": "not json" })
        );
    }

    #[test]
    fn keys_are_left_alone_unless_the_repair_is_unambiguous() {
        // Sent as well under its own name: not overwritten.
        let sent = json!({ "path": "a", "old_string": "x", "old_string\"": "z" });
        assert_eq!(repair(sent.clone()), (sent, vec![]));
        // No fuzzy matching, and no salvaging leaked template markup.
        let sent = json!({ "path": "a", "old_str": "x", "y</arg_value><arg_key>new_string": "z" });
        assert_eq!(repair(sent.clone()), (sent, vec![]));
    }
}

#[cfg(test)]
mod duration_tests {
    use super::{human_duration, human_elapsed};

    #[test]
    fn durations_read_as_minutes_and_hours() {
        assert_eq!(human_duration(0.74), "0.7s");
        assert_eq!(human_duration(9.96), "10s");
        assert_eq!(human_duration(42.4), "42s");
        assert_eq!(human_elapsed(78), "1m 18s");
        assert_eq!(human_elapsed(265), "4m 25s");
        assert_eq!(human_elapsed(600), "10m");
        assert_eq!(human_elapsed(3600), "1h");
        assert_eq!(human_elapsed(3900), "1h 5m");
    }
}
