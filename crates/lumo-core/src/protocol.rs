use std::path::PathBuf;

use lumo_llm::{ModelInfo, Usage};

use crate::ImageRef;
use lumo_tools::{Detail, Effect, ToolOutput};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    /// Reads run freely; edits and commands ask.
    #[default]
    Ask,
    /// Reads and edits run freely; commands ask.
    AutoEdit,
    /// Reads and edits run freely; every other action is first judged by a second model call that
    /// sees only what the user typed and the action (Owl addition).
    Auto,
    /// Read-only: edits and commands are refused.
    Plan,
    /// Everything runs without asking.
    Yolo,
}

impl Mode {
    pub const ALL: [Mode; 5] = [
        Mode::Ask,
        Mode::AutoEdit,
        Mode::Auto,
        Mode::Plan,
        Mode::Yolo,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Ask => "ask",
            Mode::AutoEdit => "auto-edit",
            Mode::Auto => "auto",
            Mode::Plan => "plan",
            Mode::Yolo => "yolo",
        }
    }

    /// What the mode does, in a short plain sentence for menus and settings.
    pub fn explain(self) -> &'static str {
        match self {
            Mode::Ask => "asks before it edits files or runs commands",
            Mode::AutoEdit => "edits files by itself, asks before running commands",
            Mode::Auto => {
                "edits files itself; a second model checks each command, asks you if unsure"
            }
            Mode::Plan => "read-only: looks and plans, changes nothing",
            Mode::Yolo => "never asks; use it only in a project you can restore",
        }
    }

    pub fn next(self) -> Mode {
        let i = Self::ALL.iter().position(|m| *m == self).unwrap_or(0);
        Self::ALL[(i + 1) % Self::ALL.len()]
    }
}

impl Control {
    pub fn send(text: impl Into<String>) -> Self {
        Control::Send {
            text: text.into(),
            images: Vec::new(),
        }
    }
}

impl std::str::FromStr for Mode {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|m| m.as_str() == s)
            .ok_or_else(|| format!("unknown mode `{s}` (ask, auto-edit, auto, plan, yolo)"))
    }
}

/// Messages from a front end to the engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Control {
    /// Start a turn (or queue it if one is running).
    Send {
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ImageRef>,
    },
    /// Inject a message into the running turn before the next model call.
    Steer {
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ImageRef>,
    },
    /// What comes next carries untrusted content from `source` (a message from a session that
    /// had read some): the session counts as having read it, as after a web page. Takes effect at
    /// once, so send it before the message.
    Exposed {
        source: String,
    },
    /// Run after the current turn finishes.
    Queue {
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ImageRef>,
    },
    Approve {
        call_id: String,
        always: bool,
    },
    Deny {
        call_id: String,
        reason: Option<String>,
    },
    /// The answers to a [`Event::Question`]; none if the user skipped it.
    Answer {
        call_id: String,
        answers: Vec<crate::ask::Answer>,
    },
    /// Move the command that is running to the background (ctrl+b); the turn goes on.
    Background,
    /// Take back the newest message typed while a turn runs (a queued one, else a steer) that
    /// hasn't been taken yet; answered with [`Event::Unqueued`]. Owl addition.
    Unqueue,
    Interrupt,
    /// Shell mode (`!command`): run a command the user typed, without asking, and send its
    /// output with their next message. Only between turns.
    Shell {
        command: String,
    },
    SetMode {
        mode: Mode,
    },
    SetModel {
        model: String,
    },
    /// Ask for short replies, or full ones.
    SetTerse {
        terse: bool,
    },
    /// Turn the privacy guard on or off.
    SetPrivacy {
        on: bool,
    },
    /// Name the session, or (`None`) go back to calling it by its first prompt.
    Rename {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// Continue in a new session branched from this one: at the current head, or (`rewind`)
    /// from just before the nth-last user message.
    Fork {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rewind: Option<usize>,
    },
    /// Ask for the user messages that can be rewound to, with what each would undo.
    RewindList,
    /// Go back to just before user message `turn` (1 is the first): put the files the tools
    /// changed since back (`code`), and/or continue in a new branch of the conversation from
    /// there (`conversation`).
    Rewind {
        turn: usize,
        code: bool,
        conversation: bool,
    },
    /// Replace part of the conversation with a summary: everything from user message `turn` on
    /// (`from`), or everything before it.
    Summarize {
        turn: usize,
        from: bool,
    },
    /// A side question (`/btw`): answered from the conversation so far, with no tools, and
    /// nothing is recorded. It runs beside whatever the agent is doing. `thread` holds the side
    /// questions already asked and their answers, so a follow-up has them.
    Btw {
        id: u64,
        question: String,
        #[serde(default)]
        thread: Vec<(String, String)>,
    },
    /// Ask for a breakdown of the context window (`/context`).
    ContextReport,
    /// What the privacy guard has hidden so far, by kind (`/privacy report`).
    PrivacyReport,
    /// How hard the model thinks from now on: `off`, `minimal`, `low`, `medium`, `high`,
    /// `xhigh` or `max`.
    SetEffort {
        level: String,
    },
    /// Branch into a read-only side chat: a question on the side that changes nothing and
    /// leaves the main conversation as it was.
    Side,
    /// Summarise the older part of the conversation now, optionally steering what to keep.
    Compact {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instructions: Option<String>,
    },
    /// Re-read plugins, hooks, MCP servers, extensions, skills and permissions, and carry on
    /// with them.
    Reload,
    /// Reload, saying only what went wrong (and the new [`Event::Session`]). The interactive session starts before its MCP servers
    /// are connected, and this brings them in; a message sent meanwhile waits for it. Sent during
    /// a turn, it waits for the turn to end.
    ReloadQuietly,
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactTrigger {
    /// The conversation neared the context window.
    Auto,
    /// The provider said the conversation no longer fits.
    Overflow,
    /// `/compact`.
    Manual,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCallView {
    pub id: String,
    pub name: String,
    pub title: String,
    pub effect: Option<Effect>,
    pub args: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: String,
    pub path: PathBuf,
    pub root: PathBuf,
    pub provider: String,
    pub model: String,
    pub mode: Mode,
    /// Inference requests are U2L-encrypted to the Lumo inference server.
    /// Which harness shapes the prompt and tools (see `harness`).
    pub harness: String,
    pub encrypted: bool,
    /// Personal data is masked before requests leave this machine (`--privacy`).
    #[serde(default)]
    pub privacy_guard: bool,
    /// ...and a model looks for names and places as well as the patterns.
    #[serde(default)]
    pub privacy_ml: bool,
    pub resumed: bool,
    pub device_key: String,
    /// The model is asked for short replies (see [`crate::prompt::TERSE`]).
    #[serde(default)]
    pub terse: bool,
    /// MCP servers whose tools the model has.
    #[serde(default)]
    pub mcp: Vec<String>,
    /// The name the user gave the session (`/rename`), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// What went wrong, as a category: for telemetry, which never sends the message itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// The model call failed.
    Model(ModelFailure),
    /// The conversation no longer fits the model, even after compacting it.
    ContextFull,
    /// The session couldn't be saved or signed, or the originals of changed files kept.
    Storage,
    /// Compacting the conversation (`/compact`) failed.
    Compaction,
    /// A `user_prompt` hook stopped the prompt.
    Hook,
    /// The turn stopped at its step limit.
    StepLimit,
    /// Attached images couldn't be read back.
    Images,
    /// Branching the session failed.
    Fork,
    /// Reloading the configuration failed.
    Reload,
    /// Not a failure: something the user asked for can't be done now or here (while the agent
    /// is working, without a privacy guard, without a shell tool).
    Refused,
    #[default]
    Other,
}

/// Why a model call failed, from the provider's error.
/// Where an agent is in its task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentState {
    Running,
    Done,
    Failed,
    Stopped,
}

/// One agent started by a call (`agent__run`, `agent__explore`), as the agent bar shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentStatus {
    /// Which of the call's tasks it is, from 1.
    pub index: usize,
    pub name: String,
    pub task: String,
    pub state: AgentState,
    pub tool_calls: usize,
    pub tokens: u64,
    /// What it did last, e.g. `fs_read src/main.rs`.
    pub last: String,
    /// Its own session, which holds everything it did, once it has one.
    pub session: Option<String>,
    /// The folder its session is kept under when that isn't the project's: its own worktree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
}

/// A `Control::Btw` question that starts with this is sent as it is, without the side-question
/// wrapper: `/goal`'s review of whether the goal is met.
pub const GOAL_JUDGE_MARK: &str = "\u{1e}goal-judge\u{1e}";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelFailure {
    Network,
    /// The reply broke off mid-stream.
    Stream,
    RateLimited,
    /// The service was down or overloaded (5xx, 408, 529).
    Server,
    /// The account or key was refused (401, 403).
    Auth,
    /// Any other refused request (4xx).
    Request,
    Encryption,
    Config,
    Image,
}

impl ModelFailure {
    pub fn of(error: &lumo_llm::LlmError) -> Self {
        use lumo_llm::LlmError as E;
        match error {
            E::Network(_) => Self::Network,
            E::Stream(_) => Self::Stream,
            E::RateLimited(_) => Self::RateLimited,
            E::Http {
                status: 401 | 403, ..
            } => Self::Auth,
            E::Http { status: 429, .. } => Self::RateLimited,
            E::Http { status, .. } if *status >= 500 || matches!(status, 408) => Self::Server,
            E::Http { .. } => Self::Request,
            E::Server(_) => Self::Server,
            E::Crypto(_) => Self::Encryption,
            E::Config(_) => Self::Config,
            E::Image(_) => Self::Image,
        }
    }
}

impl ErrorKind {
    /// The category's name, e.g. `storage` or `model_network`.
    pub fn name(self) -> String {
        match self {
            Self::Model(m) => format!("model_{}", snake(&m)),
            other => snake(&other),
        }
    }
}

fn snake(v: &impl Serialize) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(String::from))
        .unwrap_or_default()
}

/// Everything a front end needs to render a session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    Session {
        info: SessionInfo,
    },
    /// Replayed history when resuming, so the UI can show the transcript.
    History {
        role: String,
        text: String,
    },
    /// A tool call in replayed history: what ran, how it ended and the files it changed.
    HistoryTool {
        name: String,
        title: String,
        summary: String,
        is_error: bool,
        files: Vec<String>,
    },
    User {
        text: String,
        steer: bool,
    },
    /// A message typed while a turn runs: a steer joins the current turn before its next model
    /// call, otherwise it runs as its own turn once this one ends.
    Queued {
        text: String,
        #[serde(default)]
        steer: bool,
    },
    /// A message typed while a turn runs was taken back ([`Control::Unqueue`]); its text is
    /// returned for the user to edit. Owl addition.
    Unqueued {
        text: String,
        #[serde(default)]
        steer: bool,
    },
    AssistantStart,
    Text {
        delta: String,
    },
    Reasoning {
        delta: String,
    },
    AssistantEnd {
        text: String,
    },
    Model {
        model: String,
    },
    ServerTool {
        name: String,
    },
    ToolStreaming {
        id: String,
        name: String,
    },
    ToolPending {
        call: ToolCallView,
        preview: Option<Detail>,
        /// Why this call is being double-checked (a destructive-looking command), if it is.
        warning: Option<String>,
    },
    /// The model asked the user something (`user__ask`); answer with [`Control::Answer`].
    Question {
        call: ToolCallView,
        questions: Vec<crate::ask::Question>,
    },
    ToolStarted {
        call: ToolCallView,
        auto: bool,
    },
    /// What a running call is doing now, e.g. what a subagent is reading.
    ToolProgress {
        id: String,
        text: String,
    },
    /// How one of the agents a call started is getting on, for the agent bar (Owl addition).
    AgentStatus {
        /// The call that started it.
        id: String,
        status: AgentStatus,
    },
    ToolFinished {
        call: ToolCallView,
        output: ToolOutput,
        duration_ms: u64,
    },
    ToolDenied {
        call: ToolCallView,
        reason: String,
    },
    Usage {
        usage: Usage,
    },
    ModeChanged {
        mode: Mode,
    },
    ModelChanged {
        model: String,
    },
    /// The session was named, or (`None`) its name cleared.
    Renamed {
        name: Option<String>,
    },
    TerseChanged {
        terse: bool,
    },
    /// What fills the context window, in estimated tokens (`/context`): the provider's own
    /// total when it gave one, else the estimate; `window` is the model's limit.
    Context {
        window: u64,
        total: u64,
        system: u64,
        tools: u64,
        user: u64,
        assistant: u64,
        tool_results: u64,
    },
    /// The thinking level was set (`/effort`). `sent` is whether the provider takes a level;
    /// Lumo's own only thinks on or off, so there any level but `off` is on.
    EffortChanged {
        level: String,
        sent: bool,
    },
    /// This is a side chat, branched from the session `parent` (`/side`), or (`None`) it isn't.
    SideChanged {
        parent: Option<String>,
    },
    PrivacyChanged {
        on: bool,
    },
    /// What the provider serves, looked up in the background at startup.
    Models {
        models: Vec<ModelInfo>,
    },
    /// The model is summarising the older part of the conversation.
    Compacting {
        trigger: CompactTrigger,
    },
    /// The conversation was compacted: old tool results cleared, and (with a `summary`) the
    /// first `summarized` messages replaced by it. Token counts are estimates.
    Compacted {
        trigger: CompactTrigger,
        tokens_before: u64,
        tokens_after: u64,
        summarized: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<String>,
    },
    Trace {
        entries: u64,
        head: String,
        signed_through: Option<u64>,
    },
    Interrupted,
    Error {
        message: String,
        #[serde(default)]
        kind: ErrorKind,
    },
    Notice {
        message: String,
    },
    /// A note Lumo Code added for the model (`[Lumo Code note: …]`), for the transcript.
    Note {
        text: String,
    },
    /// Now in a branch of `from`, forked at entry `at`. `text` is the message a rewind undid.
    Forked {
        from: String,
        at: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        /// Rough size of what the model starts with in the new session.
        #[serde(default)]
        tokens: u64,
    },
    /// Part of the answer to side question `id`.
    BtwText {
        id: u64,
        delta: String,
    },
    /// Side question `id` is answered; what it cost, in tokens, and how much of the prompt the
    /// server already had cached.
    BtwDone {
        id: u64,
        input: u64,
        output: u64,
        cached: u64,
    },
    BtwError {
        id: u64,
        message: String,
    },
    /// The user messages that can be rewound to, oldest first.
    RewindPoints {
        points: Vec<RewindPoint>,
    },
    /// Files put back by a rewind.
    Restored {
        restored: Vec<String>,
        removed: Vec<String>,
        failed: Vec<(String, String)>,
    },
    /// The conversation on screen is out of date (a rewind): start it again. The session's
    /// history follows as `History` events.
    Cleared,
    /// The engine is waiting for input.
    Idle,
}

/// A user message `/rewind` can go back to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RewindPoint {
    /// Which user message: 1 for the first.
    pub turn: usize,
    pub text: String,
    /// When it was sent, in Unix milliseconds.
    pub at_ms: u64,
    /// Files the tools changed from this message on that a rewind would put back, and the
    /// lines that would be added and removed.
    pub files: usize,
    pub plus: usize,
    pub minus: usize,
    /// Of those files, how many can't be put back (their original wasn't kept).
    pub lost: usize,
    /// The conversation was compacted after this message: going back to it brings back the full
    /// older text, not the summary.
    #[serde(default)]
    pub before_compaction: bool,
}

#[cfg(test)]
mod tests {
    use lumo_llm::LlmError;

    use super::*;

    #[test]
    fn errors_are_named_by_category_only() {
        let http = |status| LlmError::Http {
            status,
            body: "secret".into(),
        };
        let name = |e: &LlmError| ErrorKind::Model(ModelFailure::of(e)).name();
        assert_eq!(name(&LlmError::Network("x".into())), "model_network");
        assert_eq!(name(&http(401)), "model_auth");
        assert_eq!(name(&http(429)), "model_rate_limited");
        assert_eq!(name(&http(503)), "model_server");
        assert_eq!(name(&http(400)), "model_request");
        assert_eq!(ErrorKind::ContextFull.name(), "context_full");
        assert_eq!(ErrorKind::StepLimit.name(), "step_limit");
    }
}
