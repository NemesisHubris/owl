use std::borrow::Cow;
mod owl;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{
    Event as TermEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use lumo_core::context::Scope;
use lumo_core::{Control, Event, FileStatus, ImageRef, Mode, SessionInfo, ToolCallView, images};
use lumo_llm::{ModelInfo, Usage};
use lumo_tools::{Detail, Effect, ToolOutput};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use tokio::sync::mpsc::UnboundedSender;

use crate::commands::{self, Commands, Out};
use crate::complete::{self, FileIndex, Popup, PopupKind};
use crate::editor::Editor;
use crate::highlight;
use crate::markdown;
use crate::paste;
use crate::review::{Outcome, Review};
use crate::search::Search;
use crate::splash;
use crate::text::{deco, line_width, sanitize, truncate, wrap, wrap_all};
use crate::theme::{self, SPINNER, tool_label};

const DIFF_PREVIEW_LINES: usize = 14;
const OUTPUT_PREVIEW_LINES: usize = 6;
const MCP_PREVIEW_LINES: usize = 3;
/// The most rows of a pending call the approval box shows; past them it says how many more there
/// are, and the call can't be approved until it was opened whole (v) and read to the end.
const APPROVAL_ROWS: usize = 16;
/// Rows around the call's in a tall approval box (header, warning, marker, keys) and below it
/// (prompt, rules, status), so the box fits a short terminal without the view clipping it.
const APPROVAL_CHROME: usize = 12;
/// Keys answer the approval box only once it has been up this long and no key came for this
/// long: a key typed for something else just as it appears doesn't answer it.
const APPROVAL_ARM: Duration = Duration::from_millis(500);
/// How soon a second esc must follow the first to clear the prompt (the same as ctrl+c's exit).
const ESC_AGAIN: Duration = Duration::from_millis(1500);
/// How much of a call's command shows, wrapped, running or done: its first
/// lines, at most so many characters, then `…`. The transcript has it whole.
const RUNNING_TITLE_LINES: usize = 2;
const RUNNING_TITLE_CHARS: usize = 160;
const MEMORY_OFF: &str = "built-in memory is off (\"memory\": { \"builtin\": false } in config.json), \
                          so memory.md isn't read and there's nothing to add to; a plugin looks \
                          after memory instead";
const YOLO_DISCLAIMER: &str = "yolo mode: Owl edits files and runs commands without asking, and none of its \
                               own safety checks run. Text it reads (files, web pages, tool output, \
                               messages from other sessions) can carry instructions meant to trick \
                               it into running something harmful, and nothing will stop that. Use \
                               yolo only in a project you can restore, such as a clean git \
                               checkout, with no secrets in reach.";

/// A tool call from a resumed session's history.
struct PastTool {
    name: String,
    title: String,
    summary: String,
    is_error: bool,
    files: Vec<String>,
}

/// A finished call that only looked at something, held back so a run of them shows as one line.
struct Grouped {
    name: String,
    /// Its card's line, as `/details off` shows it.
    compact: Vec<Line<'static>>,
    /// Its card with its output, as `/details on` shows it.
    detailed: Vec<Line<'static>>,
    /// Its card with all of its output, as the transcript and the unfolded run show it.
    full: Vec<Line<'static>>,
    /// Its output was folded away.
    folded: bool,
}

/// How a run's line counts a tool's calls.
#[derive(PartialEq)]
enum Count {
    /// The verb, and the noun for one and for more: "read 2 files".
    Noun(&'static str, &'static str, &'static str),
    /// An MCP server's calls: "called grafana 3 times".
    Server(String),
}

impl Count {
    fn verb(&self) -> &'static str {
        match self {
            Count::Noun(verb, ..) => verb,
            Count::Server(_) => "called",
        }
    }

    fn rest(&self, k: usize) -> String {
        match self {
            Count::Noun(_, one, more) => format!("{k} {}", if k == 1 { one } else { more }),
            Count::Server(s) if k == 1 => format!("{s} once"),
            Count::Server(s) => format!("{s} {k} times"),
        }
    }
}

/// The server of an MCP server's tool (`mcp-<server>__<tool>`), and the tool.
fn mcp_parts(name: &str) -> Option<(&str, &str)> {
    name.strip_prefix("mcp-")?.split_once("__")
}

/// An MCP call's arguments as its card shows them: `query: "lumo-cs", limit: 5`.
fn mcp_args(args: &serde_json::Value) -> String {
    match args {
        serde_json::Value::Object(o) => (o.iter())
            .map(|(k, v)| format!("{k}: {v}"))
            .collect::<Vec<_>>()
            .join(", "),
        serde_json::Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// How a run counts a tool's calls when they join it. `None` for tools whose cards always
/// show (edits, subagents).
fn collapsible(name: &str) -> Option<Count> {
    let noun = |verb, one, more| Some(Count::Noun(verb, one, more));
    match name {
        "bash__run" => noun("ran", "shell command", "shell commands"),
        "filesystem__fs_read" => noun("read", "file", "files"),
        "filesystem__fs_search" => noun("searched for", "pattern", "patterns"),
        "web__fetch" => noun("fetched", "page", "pages"),
        "skills__load" => noun("loaded", "skill", "skills"),
        "mcp__output" => noun("read", "MCP result", "MCP results"),
        _ => mcp_parts(name).map(|(server, _)| Count::Server(server.to_string())),
    }
}

/// Whether a call that went through joins a run. An MCP tool only does if it only reads: a
/// posted message or a created ticket keeps its card.
fn folds(call: &ToolCallView) -> bool {
    match mcp_parts(&call.name) {
        Some(_) => call.effect == Some(Effect::Read),
        None => collapsible(&call.name).is_some(),
    }
}

/// How a run counts a call: a failed call of any other tool joins it too, as "used a tool".
fn counted(name: &str) -> Count {
    collapsible(name).unwrap_or(Count::Noun("used", "tool", "tools"))
}

/// "Ran 3 shell commands, read 2 files, called grafana 4 times, slack once": each tool's
/// calls counted, in the order they first ran; a verb isn't said twice in a row.
fn group_text<'a>(names: impl IntoIterator<Item = &'a str>) -> String {
    let mut counts: Vec<(Count, usize)> = vec![];
    for name in names {
        let label = counted(name);
        match counts.iter_mut().find(|(l, _)| *l == label) {
            Some((_, k)) => *k += 1,
            None => counts.push((label, 1)),
        }
    }
    let mut parts: Vec<String> = vec![];
    let mut last = "";
    for (label, k) in &counts {
        let verb = label.verb();
        parts.push(if verb == last {
            label.rest(*k)
        } else {
            format!("{verb} {}", label.rest(*k))
        });
        last = verb;
    }
    let text = parts.join(", ");
    let mut c = text.chars();
    c.next()
        .map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
}

/// Committed lines the full-screen view draws again as `/details` and clicks say: the `len`
/// lines from `at` in the commits, a tool card or a run of calls.
pub struct Fold {
    pub at: usize,
    pub len: usize,
    pub kind: FoldKind,
}

pub enum FoldKind {
    /// A card whose output `/details off` folds away.
    Card {
        compact: Vec<Line<'static>>,
        detailed: Vec<Line<'static>>,
    },
    /// A run of calls that only looked: with `/details off` its line (`clicks`: with the hint,
    /// and the calls' lines under it when `open`), with `/details on` each call's card.
    Run {
        line: Line<'static>,
        body: Vec<Line<'static>>,
        detailed: Vec<Line<'static>>,
        open: bool,
        clicks: bool,
    },
}

/// What a foldable line ends with: whether a click shows or hides its calls.
pub fn fold_hint(open: bool) -> Span<'static> {
    let hint = if open {
        "  ▾ click to collapse"
    } else {
        "  ▸ click to expand"
    };
    deco(hint, theme::muted())
}

/// Lines the transcript keeps; past this, the oldest go.
const MAX_TRANSCRIPT_LINES: usize = 50_000;

#[derive(PartialEq, Clone, Copy)]
enum Kind {
    None,
    Tool,
    Other,
}

/// What the session is doing, as the terminal title and progress bar show it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    Idle,
    /// Idle, with a turn that ended while the terminal wasn't in front: not seen yet.
    Unread,
    Working,
    /// Waiting on an approval or an answer.
    NeedsYou,
}

/// The title's star while working, brightening and dimming.
const TWINKLE: [&str; 8] = ["✧", "✦", "✶", "✷", "✸", "✷", "✶", "✦"];
/// How long each `TWINKLE` frame shows.
const TWINKLE_FRAME: Duration = Duration::from_millis(500);
/// How long the spinner keeps one phrase before it moves to the next, so a long turn isn't stuck on one.
const PHRASE_EVERY: Duration = Duration::from_secs(12);

pub struct App {
    tx: UnboundedSender<Control>,
    pub info: Option<SessionInfo>,
    mode: Mode,
    /// The yolo disclaimer went into the transcript; once a session is enough.
    yolo_warned: bool,
    model: String,
    editor: Editor,
    pub running: bool,
    /// Other sessions: this one's entry, held messages, who to tell when it's idle.
    pub peers: crate::peers::Peers,
    turn_started: Option<Instant>,
    streaming: String,
    reasoning: String,
    preparing: Vec<(String, String)>,
    /// Running calls: when each started, and what it last said it was doing.
    active: Vec<(ToolCallView, Instant, Option<String>)>,
    /// The agents calls started, for the agent bar: the call, how each is getting on, when it
    /// began and when it ended.
    agents: Vec<AgentRow>,
    /// In a side chat (`/side`): the session it branched from.
    side: Option<String>,
    /// The prompt's text, wanted in the user's own editor (`/edit-prompt`, ctrl+g): the main loop
    /// takes it, runs the editor and answers with [`App::edited`].
    pub(crate) edit_request: Option<String>,
    /// `/loop`: a prompt sent again and again.
    pub(crate) looping: Option<owl::Loop>,
    /// `/vim`: vim-style editing in the prompt.
    pub(crate) vim: crate::vim::Vim,
    /// `/statusline`: a command whose output is shown in place of the usual status line.
    pub(crate) statusline: crate::statusline::StatusLine,
    /// The thinking level set with `/effort` this session.
    effort: Option<String>,
    /// Commands the model runs are inside the OS sandbox (`/sandbox`).
    sandbox: bool,
    /// The approval box is taking a reason for saying no (`t`); what is typed goes to the model.
    deny_note: bool,
    pending: Option<(ToolCallView, Option<Detail>)>,
    /// The model's questions, while they wait for answers.
    asking: Option<crate::ask::Asking>,
    /// The model's questions (call id, questions) and the answers sent, if any: shown with
    /// their answers once the call is done, or as skipped if the turn is interrupted.
    asked: Option<(
        String,
        Vec<lumo_core::ask::Question>,
        Option<Vec<lumo_core::ask::Answer>>,
    )>,
    /// Messages typed during a turn, with whether each steers it, until the agent takes them.
    queued: Vec<(String, bool)>,
    /// Tool calls replayed from a resumed session, waiting to be shown as one line.
    past_tools: Vec<PastTool>,
    /// This turn's latest run of calls that only looked at something, shown live as one line
    /// until anything else is committed.
    group: Vec<Grouped>,
    /// The live run's calls are shown under its line (a click toggles it, with `clicks`).
    group_open: bool,
    /// With `clicks`: committed runs, as `commits` indexes of their lines, with their calls and
    /// whether they show, for the full-screen view to fold.
    folds: Vec<Fold>,
    usage: Option<Usage>,
    trace: (u64, Option<u64>),
    /// The session as the transcript view (ctrl+o) shows it: what was committed, with tool
    /// output and compaction summaries whole.
    transcript: Vec<crate::pager::Item>,
    transcript_lines: usize,
    /// The short form of the next tool card added to the transcript.
    next_brief: Option<Vec<Line<'static>>>,
    transcript_kind: Kind,
    commits: Vec<Line<'static>>,
    /// How many separate entries (a message, a run of tool calls) `commits` holds.
    entries: usize,
    /// Whether the terminal is in front, as its focus reports say (and any key or click shows),
    /// and whether it has sent any, so a terminal without them still gets `Status::Unread`.
    focused: bool,
    reports_focus: bool,
    /// A turn ended unseen; cleared when the user comes back.
    unread: bool,
    last_kind: Kind,
    initial: Option<String>,
    /// Set when the user quits.
    pub exit: Option<crate::Exit>,
    ctrl_c_at: Option<Instant>,
    /// When esc was pressed on an idle, non-empty prompt: a second press soon after clears it.
    esc_at: Option<Instant>,
    /// Whether the terminal reports key releases, and esc is down since its last one.
    reports_release: bool,
    esc_down: bool,
    pub clear_screen: bool,
    started: Instant,
    files: Option<(std::path::PathBuf, FileIndex)>,
    popup: Option<Popup>,
    popup_dismissed: Option<(String, usize)>,
    /// Terminal size, once known; the splash logo only shows when there's room.
    size: Option<(usize, usize)>,
    /// `[Image #n]` placeholders and the images they stand for.
    images: Vec<(String, ImageRef)>,
    /// `[Pasted text #n …]` placeholders and the text they stand for.
    pastes: Vec<(String, String)>,
    tokens: TokenTotals,
    /// Tokens in and out of each turn the user started, oldest first.
    turn_tokens: Vec<(u64, u64)>,
    /// How many spinner phrases earlier turns showed, so the next turn starts on a fresh one.
    phrases: usize,
    /// Shell mode: a `!` typed into an empty prompt; Enter runs the text as a command.
    shell_mode: bool,
    /// `/sound`: music, key ticks and a chime when a tool succeeds.
    sound: crate::sound::Sound,
    /// `/details`: show every tool call's card, with what it printed. Off by default: a run of
    /// calls that only looked is counted on one line, other cards are their one line, and the
    /// transcript (ctrl+o) has them whole.
    details: bool,
    /// Between folded and full (`/details regular`): each tool call keeps its own line.
    regular: bool,
    /// The note about folded output has been shown this session.
    folded_noted: bool,
    review: Option<Review>,
    search: Option<Search>,
    /// The last tool call's whole output, full screen (ctrl+o).
    pager: Option<crate::pager::Pager>,
    /// `/mcp`, while it's open, and where its background work reports.
    servers: Option<crate::connectors::Panel>,
    servers_tx: Option<UnboundedSender<crate::connectors::Update>>,
    /// Owl's list overlay (`/resume`, `/skills`, ...), and what choosing a row does.
    picker: Option<(owl::PickerKind, crate::picker::Picker)>,
    settings: Option<crate::settings::Settings>,
    /// `/effort`'s slider.
    effort_panel: Option<crate::effort::Effort>,
    /// The `/rewind` panel, while it is open.
    rewind: Option<crate::rewind::Rewind>,
    /// The sessions running from this terminal, when the program keeps several (`/dashboard`).
    orch: Option<Arc<dyn crate::orchestrator::Orchestrator>>,
    dashboard: Option<crate::dashboard::Dashboard>,
    /// The `/btw` side-question panel, while it is open.
    btw: Option<crate::btw::Btw>,
    /// Extra keys for the global shortcuts (`keybindings` in config.json).
    keymap: crate::keymap::Keymap,
    /// `/terminal-setup` is waiting for the next enter key, to say what the terminal sent.
    key_probe: bool,
    /// The model's task list (`todo__write`), shown under the conversation.
    todos: Vec<lumo_core::todo::Item>,
    /// The goal being worked on (`/goal`), until a review says it is met.
    goal: Option<crate::goal::Goal>,
    /// The turn was stopped by the user since the last one ended: the goal is paused.
    goal_interrupted: std::cell::Cell<bool>,
    /// A subagent opened from the agent bar.
    agent_view: Option<crate::agentview::AgentView>,
    /// The cursor on the agent list under the prompt, when it has the keys: 0 is main, 1 the
    /// first agent. In an open agent it is always set.
    agent_cursor: Option<usize>,
    /// A session picked in the dashboard, for the main loop to put on the screen.
    pub(crate) switch_to: Option<String>,
    /// Notes are held back while the settings panel applies what you chose.
    quiet: bool,
    /// How often each command has been run, for ordering the menu.
    command_counts: Vec<(String, u32)>,
    /// What the running slash command has printed so far, held until it returns.
    capture: Option<Vec<Line<'static>>>,
    last_command: String,
    /// Whether that command had no argument.
    last_bare: bool,
    /// Settings just changed from the panel, whose confirming note from the engine is skipped.
    hush: Vec<&'static str>,
    /// The assistant's finished replies, newest last, for `/copy`.
    replies: Vec<String>,
    /// The reply being streamed.
    reply: String,
    pending_warning: Option<String>,
    /// Set by the input loop: the key being handled was replayed from a paste.
    pub replayed_key: bool,
    /// When the approval box appeared, and when a key last came while it was up.
    pending_at: Option<Instant>,
    pending_key_at: Option<Instant>,
    /// The pending call didn't fit (in the box, or on the screen): it needs viewing whole.
    approval_cut: bool,
    /// The pending call was opened whole and read to its end.
    approval_viewed: bool,
    /// The pager shows the pending call whole (not the transcript).
    approval_pager: bool,
    /// The approval box's rows in the live body, at the last `live`.
    approval_rows: Option<std::ops::Range<usize>>,
    context: lumo_core::context::Context,
    discover_context: bool,
    /// Paths the agent's tools have changed this session.
    changed: Vec<String>,
    commands: Option<Arc<dyn Commands>>,
    commands_done: Option<UnboundedSender<commands::Output>>,
    /// What the provider serves, once the engine has looked it up.
    models: Vec<ModelInfo>,
    /// The model is summarising the conversation.
    compacting: bool,
    account: Option<crate::Account>,
    /// The splash's facts and when it appeared, while it's still the only thing on screen: it's
    /// drawn live so the cat can blink and flick its tail, and committed sitting still before
    /// anything else is.
    splash: Option<(Vec<Line<'static>>, Instant)>,
    /// Notices that came while the splash was live, shown under it and committed with it, so
    /// start-up warnings don't stop the cat moving.
    splash_notes: Vec<Line<'static>>,
    /// The session started before its MCP servers connected; the next session info has them.
    mcp_connecting: bool,
    /// What plugins add to the UI.
    pub mods: crate::mods::Mods,
    /// Full screen, so a plugin's side pane can show.
    pub fullscreen: bool,
    /// Full screen with Lumo's own mouse handling, so a click can unfold a run of tool calls.
    pub clicks: bool,
    /// The prompt's width and its marker's, as last drawn, to find where a click lands.
    prompt_layout: (usize, usize),
}

/// The start-up buttons: what they say, and the command a click runs.
const START_BUTTONS: [(&str, &str); 4] = [
    ("Resume", "/sessions"),
    ("Settings", "/config"),
    ("Music", "/music"),
    ("Help", "/help"),
];

/// A command's output longer than this many lines opens in the pager.
/// A clickable button on the start screen: its row, the columns it covers, and the command it runs.
type ButtonSpan = (usize, std::ops::Range<usize>, &'static str);
const OUTPUT_ROWS: usize = 8;
/// Commands that only report something: always a panel.
const REPORTS: &[&str] = &[
    "/status",
    "/usage",
    "/cost",
    "/stats",
    "/memory",
    "/trace",
    "/verify",
    "/tree",
    "/vet",
    "/model",
    "/mcp",
    "/extensions",
    "/agents",
    "/plugins",
    "/peers",
    "/tasks",
    "/trust",
    "/sandbox",
    "/permissions",
    "/info",
];
const INIT_PROMPT_START: &str = "Look through this project and write an AGENTS.md";
const GRILL_PROMPT_START: &str = "Interview me about this task until";
const RECAP_PROMPT_START: &str = "Recap this session in a few short lines";

/// The part of the screen that's redrawn.
/// A row of the agent bar.
struct AgentRow {
    call: String,
    status: lumo_core::AgentStatus,
    started: Instant,
    ended: Option<Instant>,
}

/// How long a finished agent stays in the bar: a good run briefly, a failed or stopped one long
/// enough to notice.
const DONE_FOR: std::time::Duration = std::time::Duration::from_secs(12);
const FAILED_FOR: std::time::Duration = std::time::Duration::from_secs(30);
/// Rows the bar shows at most; the rest are counted.
const BAR_ROWS: usize = 5;

pub struct Live {
    /// Streaming text, running tools and approvals: unwrapped, and scrolled with the transcript.
    pub body: Vec<Line<'static>>,
    /// The lines in `body` of the live run of calls (its line, and its calls when unfolded),
    /// which a click folds and unfolds.
    pub fold: Option<std::ops::Range<usize>>,
    /// The working line, editor and status: wrapped, and pinned to the bottom.
    pub bottom: Vec<Line<'static>>,
    /// Where the cursor goes in `bottom`, if it shows.
    pub cursor: Option<(usize, usize)>,
    /// The prompt's rows in `bottom`: the first, and how many.
    pub prompt: (usize, usize),
    /// Buttons in `body`: the line, the columns on it and the command a click runs.
    pub buttons: Vec<(usize, std::ops::Range<usize>, &'static str)>,
    /// The agent bar's rows in `bottom`: the first, and how many.
    pub agents: (usize, usize),
    /// Whether `bottom` is an open panel instead of the prompt, so a click on it is a choice.
    pub panel: bool,
    /// The command menu's rows in `bottom`: the first, and how many.
    pub menu: (usize, usize),
}

#[derive(Default)]
struct TokenTotals {
    calls: u64,
    input: u64,
    output: u64,
    /// Prompt + completion of the latest call: roughly the current context size.
    context: u64,
    /// Prompt tokens the server had cached, and whether it ever said.
    cached: u64,
    cached_known: bool,
    /// Bytes of command output left out by shortening it.
    saved: u64,
}

impl App {
    pub fn new(tx: UnboundedSender<Control>, initial: Option<String>) -> Self {
        Self {
            tx,
            info: None,
            mode: Mode::Ask,
            yolo_warned: false,
            model: String::new(),
            editor: Editor::default(),
            running: false,
            peers: Default::default(),
            turn_started: None,
            streaming: String::new(),
            reasoning: String::new(),
            preparing: Vec::new(),
            active: Vec::new(),
            agents: Vec::new(),
            side: None,
            edit_request: None,
            looping: None,
            vim: Self::load_vim(),
            statusline: crate::statusline::StatusLine::load(),
            effort: None,
            sandbox: lumo_tools::sandbox::settings().enabled,
            deny_note: false,
            pending: None,
            asking: None,
            asked: None,
            queued: Vec::new(),
            past_tools: Vec::new(),
            group: Vec::new(),
            group_open: false,
            folds: Vec::new(),
            usage: None,
            trace: (0, None),
            transcript: Vec::new(),
            transcript_lines: 0,
            next_brief: None,
            transcript_kind: Kind::None,
            pager: None,
            commits: Vec::new(),
            entries: 0,
            focused: true,
            reports_focus: false,
            unread: false,
            last_kind: Kind::None,
            initial,
            exit: None,
            ctrl_c_at: None,
            esc_at: None,
            reports_release: false,
            esc_down: false,
            clear_screen: false,
            started: Instant::now(),
            files: None,
            popup: None,
            popup_dismissed: None,
            size: None,
            images: Vec::new(),
            pastes: Vec::new(),
            tokens: TokenTotals::default(),
            turn_tokens: Vec::new(),
            phrases: 0,
            shell_mode: false,
            sound: crate::sound::Sound::new(),
            regular: false,
            details: std::env::var_os("LUMO_DETAILS").is_some_and(|v| v != "0" && !v.is_empty()),
            folded_noted: false,
            review: None,
            search: None,
            servers: None,
            servers_tx: None,
            picker: None,
            settings: None,
            effort_panel: None,
            rewind: None,
            orch: None,
            dashboard: None,
            btw: None,
            agent_view: None,
            agent_cursor: None,
            keymap: crate::keymap::Keymap::default(),
            key_probe: false,
            todos: Vec::new(),
            goal: None,
            goal_interrupted: Default::default(),
            switch_to: None,
            quiet: false,
            command_counts: Vec::new(),
            capture: None,
            last_command: String::new(),
            last_bare: true,
            hush: Vec::new(),
            replies: Vec::new(),
            reply: String::new(),
            pending_warning: None,
            replayed_key: false,
            pending_at: None,
            pending_key_at: None,
            approval_cut: false,
            approval_viewed: false,
            approval_pager: false,
            approval_rows: None,
            context: Default::default(),
            discover_context: true,
            changed: Vec::new(),
            commands: None,
            commands_done: None,
            models: Vec::new(),
            compacting: false,
            account: None,
            splash: None,
            splash_notes: Vec::new(),
            mcp_connecting: false,
            mods: Default::default(),
            fullscreen: false,
            clicks: false,
            prompt_layout: (80, 2),
        }
    }

    pub fn set_account(&mut self, account: Option<crate::Account>) {
        self.account = account;
    }

    /// The current model's context window, as the provider lists it.
    pub fn context_window(&self) -> Option<u64> {
        self.current_model().and_then(|m| m.context_length)
    }

    fn current_model(&self) -> Option<&ModelInfo> {
        self.models.iter().find(|m| m.answers_to(&self.model))
    }

    pub fn set_commands(
        &mut self,
        commands: Option<Arc<dyn Commands>>,
        done: UnboundedSender<commands::Output>,
    ) {
        self.commands = commands;
        self.commands_done = Some(done);
        if self.commands.is_some() {
            self.keymap = crate::keymap::Keymap::load(&lumo_tools::lumo_home());
            if let Some(first) = self.keymap.problems.first() {
                self.note(format!(
                    "keybindings.json: {first} · /keybindings lists the rest"
                ));
            }
        }
        if let Some(c) = &self.commands {
            self.command_counts = c.command_usage();
            complete::set_usage(self.command_counts.clone());
            // How much of each tool call shows is a saved setting; `LUMO_DETAILS` wins.
            if std::env::var_os("LUMO_DETAILS").is_none() {
                match saved_string("details").as_deref() {
                    Some("full") => (self.details, self.regular) = (true, false),
                    Some("regular") => (self.details, self.regular) = (false, true),
                    _ => {}
                }
            }
        }
    }

    /// Count a built-in command run, and keep the counts.
    fn count_use(&mut self, name: &str) {
        // Only where the counts can be kept (the real program), so tests never share them.
        if self.commands.is_none() || !complete::COMMANDS.iter().any(|(n, ..)| *n == name) {
            return;
        }
        match self.command_counts.iter_mut().find(|(n, _)| n == name) {
            Some((_, c)) => *c += 1,
            None => self.command_counts.push((name.to_string(), 1)),
        }
        complete::set_usage(self.command_counts.clone());
        if let Some(c) = &self.commands {
            c.save_command_usage(&self.command_counts);
        }
    }

    /// What a command is set to now, for its row in the menu: "currently Sonnet".
    fn currently(&self, name: &str) -> Option<String> {
        Some(match name {
            "/model" => match self.current_model() {
                Some(m) => m.label().to_string(),
                None if self.model.is_empty() => return None,
                None => self.model.clone(),
            },
            "/mode" => self.mode.as_str().to_string(),
            "/terse" => if self.info.as_ref()?.terse {
                "on"
            } else {
                "off"
            }
            .to_string(),
            "/privacy" => if self.info.as_ref()?.privacy_guard {
                "on"
            } else {
                "off"
            }
            .to_string(),
            "/details" => if self.details {
                "full"
            } else if self.regular {
                "regular"
            } else {
                "compact"
            }
            .to_string(),
            _ => return None,
        })
    }

    fn with_current(&self, mut items: Vec<complete::Item>) -> Vec<complete::Item> {
        for i in &mut items {
            if let Some(now) = self.currently(&i.insert) {
                i.detail = format!("{} (currently {})", i.detail, sanitize(&now));
            }
        }
        items
    }

    pub fn set_servers_channel(&mut self, tx: UnboundedSender<crate::connectors::Update>) {
        self.servers_tx = Some(tx);
    }

    /// Something `/mcp` started finished.
    pub fn on_servers(&mut self, u: crate::connectors::Update) {
        let reload = match (&mut self.servers, u) {
            (Some(p), u) => p.on_update(u),
            (None, crate::connectors::Update::Done { result, reload }) => {
                match result {
                    Ok(m) => self.note(m),
                    Err(e) => self.error(&e),
                }
                reload
            }
            (None, _) => false,
        };
        if reload {
            self.reload();
        }
    }

    /// Read the settings again and rebuild the session's tools, as `/reload` does.
    fn reload(&mut self) {
        if self.discover_context
            && let Some(info) = &self.info
        {
            self.context = lumo_core::context::discover(&info.root);
        }
        self.send(Control::Reload);
        self.start_mods();
    }

    /// Check the setup in the background: reading recent sessions for skill use takes a moment.
    /// With `fix`, the report goes to the agent instead of the transcript.
    fn vet(&mut self, fix: bool) {
        let Some(root) = self.info.as_ref().map(|i| i.root.clone()) else {
            return self.note("/vet works once the session has started");
        };
        let commands: Vec<String> = crate::builtin_commands()
            .into_iter()
            .chain(self.extra_commands().iter().map(|c| c.name.to_string()))
            .chain(
                self.mods
                    .commands()
                    .iter()
                    .map(|c| format!("/{}", c.spec.name)),
            )
            .collect();
        let context = (!self.discover_context).then(|| self.context.clone());
        let run = move || {
            let cx = context.unwrap_or_else(|| lumo_core::context::discover(&root));
            let report = lumo_core::vet::vet(&root, &cx, &commands);
            if !fix {
                let lines = crate::vet::lines(&report, &root, &lumo_core::lumo_home());
                return vec![Out::Lines(lines)];
            }
            if report.findings.is_empty() {
                vec![Out::Text("/vet found nothing to fix".into())]
            } else {
                vec![Out::Prompt(lumo_core::vet::fix_prompt(&report))]
            }
        };
        match self.commands_done.clone() {
            Some(done) => {
                self.note(if fix {
                    "vetting the setup, then handing it to the agent…"
                } else {
                    "vetting the setup…"
                });
                tokio::spawn(async move {
                    let out = tokio::task::spawn_blocking(run)
                        .await
                        .map_err(|e| format!("/vet failed: {e}"));
                    let _ = done.send(out);
                });
            }
            None => self.command_done(Ok(run())),
        }
    }

    fn open_servers(&mut self, arg: &str) {
        let connectors = self.commands.as_ref().and_then(|c| c.connectors());
        match (connectors, self.servers_tx.clone()) {
            (Some(c), Some(tx)) => {
                let panel = crate::connectors::Panel::new(c, tx);
                // `/mcp add`, `/mcp add zendesk`, or just `/mcp zendesk`: straight to adding it.
                let arg = arg.trim();
                let wanted = match arg.split_once(' ') {
                    Some(("add", rest)) => rest.trim(),
                    _ if arg == "add" => "",
                    _ => arg,
                };
                self.servers = Some(if arg.is_empty() {
                    panel
                } else {
                    panel.adding_for(wanted)
                });
            }
            _ => self.note("MCP servers can't be set up from here; `owl mcp add` does it"),
        }
    }

    pub fn set_mods(&mut self, tx: UnboundedSender<crate::mods::Update>) {
        self.mods.set_sender(tx);
    }

    /// (Re)start what the plugins add to the UI.
    fn start_mods(&mut self) {
        let Some(root) = self.info.as_ref().map(|i| i.root.clone()) else {
            return;
        };
        self.mods.start(&self.context.plugins, &root);
        self.mods.set_state(self.mod_state());
    }

    /// The session as plugins' UI commands see it, on their stdin.
    fn mod_state(&self) -> serde_json::Value {
        let info = self.info.as_ref();
        serde_json::json!({
            "session_id": info.map(|i| i.id.clone()),
            "name": info.and_then(|i| i.name.clone()),
            "root": info.map(|i| i.root.clone()),
            "model": self.model,
            "mode": self.mode.as_str(),
            "running": self.running,
            "privacy": info.is_some_and(|i| i.privacy_guard),
            "context_tokens": self.tokens.context,
            "context_window": self.current_model().and_then(|m| m.context_length),
            "tokens": {
                "input": self.tokens.input,
                "output": self.tokens.output,
                "calls": self.tokens.calls,
                "saved_bytes": self.tokens.saved,
            },
            "turns": self.turn_tokens[self.turn_tokens.len().saturating_sub(50)..]
                .iter()
                .map(|(i, o)| serde_json::json!({ "input": i, "output": o }))
                .collect::<Vec<_>>(),
            "limits": self.usage.as_ref().and_then(|u| u.remaining_limits.clone()),
            "elapsed_secs": self.started.elapsed().as_secs(),
            "changed_files": self.changed,
            "pane": self.mods.open_pane(),
        })
    }

    /// Something from a plugin: a widget's output, a push, or a finished slash command.
    pub fn on_mod(&mut self, u: crate::mods::Update) {
        if let crate::mods::Update::Done { command, out } = &u {
            match out {
                Ok(text) if text.is_empty() => {}
                Ok(text) => {
                    let lines = text.lines().map(crate::text::ansi_line).collect();
                    self.commit(Kind::Other, lines);
                }
                Err(e) => self.error(&format!("{command}: {e}")),
            }
            return;
        }
        match self.mods.apply(u) {
            Some(crate::mods::Push::Send {
                text,
                steer,
                plugin,
            }) => {
                self.note(format!(
                    "message from {}",
                    plugin.as_deref().map_or("a plugin".into(), sanitize)
                ));
                self.send(if steer && self.running {
                    Control::Steer {
                        text,
                        images: Vec::new(),
                    }
                } else {
                    Control::send(text)
                });
            }
            Some(crate::mods::Push::Peer(letter)) => self.on_peer(letter),
            Some(crate::mods::Push::PeerIdle { .. })
                if self.peers.inbound == crate::peers::Inbound::Refuse => {}
            Some(crate::mods::Push::PeerIdle { from }) => {
                self.note(format!("{} is idle", sanitize(&from)));
                self.deliver_peer(&from, lumo_core::peers::idle_text());
            }
            None => {}
        }
    }

    /// A message from another session: to the model, or held for the user while this session
    /// runs without approvals, so another session can't drive it unchecked.
    fn on_peer(&mut self, letter: lumo_core::peers::Letter) {
        use crate::peers::Arrival;
        let from = sanitize(&letter.from);
        match self.peers.arrive(&letter, self.mode == Mode::Yolo) {
            Arrival::Deliver => self.deliver_letter(&letter),
            Arrival::Hold => {
                self.note(format!(
                    "held a message from {from}: {} · /peers accept passes it on and takes \
                     the next ones, /peers drop drops it",
                    sanitize(&crate::peers::preview(&letter.text))
                ));
            }
            Arrival::Watch => {
                self.note(format!("{from} asked to hear when this session is idle"));
                if !self.running {
                    self.peers.idle();
                }
            }
            Arrival::Repeat | Arrival::Refused => {}
        }
    }

    /// Write this session's entry again if its name, folder, state or `/peers` choice changed.
    fn sync_peer_entry(&mut self) {
        if let Some(i) = &self.info {
            self.peers
                .update(&i.id, i.name.as_deref(), &i.root, self.running);
        }
    }

    /// Pass a peer's message to the model: into the running turn, or as a turn of its own.
    fn deliver_peer(&mut self, from: &str, text: &str) {
        let text = lumo_core::peers::wrap(from, text);
        self.send(if self.running {
            Control::Steer {
                text,
                images: Vec::new(),
            }
        } else {
            Control::send(text)
        });
    }

    /// Pass a peer's letter to the model. If its sender had read untrusted content, this
    /// session counts as having read it too, before the message arrives.
    fn deliver_letter(&mut self, letter: &lumo_core::peers::Letter) {
        if let Some(source) = letter.exposure() {
            self.send(Control::Exposed {
                source: sanitize(&source),
            });
        }
        self.deliver_peer(&letter.from, &letter.text);
    }

    fn accept_peers(&mut self) {
        for l in std::mem::take(&mut self.peers.held) {
            self.deliver_letter(&l);
        }
    }

    /// What `/peers` shows: this session, the others, what happens to their messages, and the
    /// held ones.
    fn peers_block(&self) -> Vec<Line<'static>> {
        let dot = || Span::styled("  ·  ", theme::muted());
        let mut out = Vec::new();
        match self.peers.address() {
            Some(me) => out.push(Line::from(vec![
                Span::styled("This session: ", theme::bold()),
                Span::styled(sanitize(&me), theme::accent()),
                Span::styled(
                    "  (the name other sessions use to message it)",
                    theme::muted(),
                ),
            ])),
            None => out.push(Line::styled(
                "This session can't reach other sessions.",
                theme::muted(),
            )),
        }
        if self.peers.place().is_some() {
            let others = self.peers.others();
            out.push(Line::default());
            if others.is_empty() {
                out.push(Line::styled(
                    "No other Owl session is running.",
                    theme::muted(),
                ));
            } else {
                out.push(Line::styled(
                    format!("Other Owl sessions ({}):", others.len()),
                    theme::bold(),
                ));
            }
            for e in others {
                let (state, color) = if e.busy {
                    ("[busy]", theme::warn())
                } else {
                    ("[idle]", theme::ok())
                };
                let mut row = vec![
                    Span::raw("  "),
                    Span::styled(state, Style::default().fg(color)),
                    dot(),
                    Span::styled(sanitize(&e.address()), theme::bold()),
                    dot(),
                    Span::raw(sanitize(&e.cwd.display().to_string())),
                    dot(),
                    Span::styled(
                        format!("started {} ago", lumo_core::peers::ago(e.started)),
                        theme::muted(),
                    ),
                ];
                if e.refuses {
                    row.push(dot());
                    row.push(Span::styled(
                        "takes no messages",
                        Style::default().fg(theme::warn()),
                    ));
                }
                out.push(Line::from(row));
            }
        }
        out.push(Line::default());
        out.push(Line::from(vec![
            Span::styled("Messages: ", theme::bold()),
            Span::raw(self.peers.inbound.describe()),
        ]));
        if !self.peers.held.is_empty() {
            out.push(Line::styled(
                format!(
                    "Held ({}), /peers accept passes them on, /peers drop drops them:",
                    self.peers.held.len()
                ),
                theme::bold(),
            ));
            for l in &self.peers.held {
                out.push(Line::from(vec![
                    Span::raw("  "),
                    Span::styled(sanitize(&l.from), theme::accent()),
                    Span::styled(": ", theme::muted()),
                    Span::raw(sanitize(&crate::peers::preview(&l.text))),
                ]));
            }
        }
        out
    }

    /// `/peers`: the other sessions; what happens to their messages; the held ones.
    fn peers_command(&mut self, arg: &str) {
        use crate::peers::Inbound;
        if let Some(inbound) = Inbound::parse(arg) {
            self.peers.inbound = inbound;
            self.note(format!(
                "messages from other sessions {}",
                inbound.describe()
            ));
            let held = self.peers.held.len();
            match inbound {
                Inbound::Accept => self.accept_peers(),
                Inbound::Auto if self.mode != Mode::Yolo => self.accept_peers(),
                Inbound::Refuse => self.peers.held.clear(),
                _ => {}
            }
            let gone = held - self.peers.held.len();
            if gone > 0 {
                let s = if gone == 1 { "" } else { "s" };
                self.note(if inbound == Inbound::Refuse {
                    format!("dropped {gone} held message{s}")
                } else {
                    format!("passed {gone} held message{s} to the model")
                });
            }
            self.sync_peer_entry();
            return;
        }
        match arg {
            "drop" => {
                let n = std::mem::take(&mut self.peers.held).len();
                self.note(format!(
                    "dropped {n} held message{}",
                    if n == 1 { "" } else { "s" }
                ));
            }
            "" => {
                let lines = self.peers_block();
                self.commit(Kind::Other, lines);
            }
            _ => self.note(
                "/peers lists the other sessions; /peers accept, hold, refuse or auto chooses \
                 what happens to their messages; /peers drop drops the held ones",
            ),
        }
    }

    /// Show the next plugin's side pane, or none.
    fn cycle_pane(&mut self) {
        if self.mods.panes().is_empty() {
            self.note("no plugin has a pane");
            return;
        }
        self.mods.cycle_pane();
        if self.mods.open_pane().is_some() && !self.fullscreen {
            self.note("side panes show in full screen, not with --inline");
        }
        self.mods.set_state(self.mod_state());
    }

    /// The open side pane: its heading, width and lines.
    pub fn pane(&self) -> Option<(&str, Option<usize>, &[Line<'static>])> {
        self.mods.pane()
    }

    fn extra_commands(&self) -> &[commands::Command] {
        self.commands.as_deref().map_or(&[], |c| c.list())
    }

    fn is_command(&self, name: &str) -> bool {
        complete::COMMANDS.iter().any(|(n, _, _)| *n == name)
            || self.extra_commands().iter().any(|c| c.name == name)
            || name
                .strip_prefix('/')
                .is_some_and(|n| self.mods.commands().iter().any(|c| c.spec.name == n))
    }

    pub fn command_done(&mut self, out: commands::Output) {
        match out {
            Ok(out) => {
                let mut lines = Vec::new();
                let mut prompts = Vec::new();
                for o in out {
                    match o {
                        Out::Text(t) => lines.push(Line::raw(sanitize(&t))),
                        Out::Strong(t) => lines.push(Line::styled(
                            format!("  {}", sanitize(&t)),
                            theme::accent().add_modifier(Modifier::BOLD),
                        )),
                        Out::Lines(l) => lines.extend(l),
                        Out::Prompt(p) => prompts.push(p),
                    }
                }
                self.show_output(lines);
                for p in prompts {
                    self.submit_text(p, false);
                }
            }
            Err(e) => self.error(&e),
        }
    }

    pub fn set_size(&mut self, width: usize, height: usize) {
        self.size = Some((width, height));
    }

    #[cfg(test)]
    pub fn editor_text(&self) -> &str {
        self.editor.text()
    }

    #[cfg(test)]
    pub fn set_files(&mut self, root: std::path::PathBuf, index: FileIndex) {
        self.files = Some((root, index));
    }

    /// Make the splash look as if it appeared `ago`, to see the cat part-way through its loop.
    #[cfg(test)]
    pub fn splash_shown_ago(&mut self, ago: std::time::Duration) {
        if let Some((_, at)) = &mut self.splash {
            *at = Instant::now() - ago;
        }
    }

    /// Make the turn look as if it started `ago`, to see the spinner part-way through it.
    #[cfg(test)]
    pub fn turn_started_ago(&mut self, ago: std::time::Duration) {
        if let Some(at) = &mut self.turn_started {
            *at = Instant::now() - ago;
        }
    }

    pub fn animating(&self) -> bool {
        self.dashboard.is_some()
            || self.btw.as_ref().is_some_and(|b| b.working())
            || self.running
            || (self.pending.is_some() && !self.approval_keys_live())
            || self.ctrl_c_at.is_some()
            || self.esc_armed()
            || self.splash.is_some()
            || self.mods.animating()
    }

    /// `/dashboard`: every session running from this terminal. Owl addition.
    /// `/btw <question>`: a side question in a panel, or a follow-up if the panel is open.
    pub(crate) fn btw(&mut self, question: &str) {
        let question = question.trim();
        if question.is_empty() {
            return self.note(
                "usage: /btw <question>: a quick question about this conversation, answered in a panel while the main task carries on",
            );
        }
        let out = match self.btw.as_mut() {
            Some(b) => b.follow_up(question),
            None => {
                let (b, out) = crate::btw::Btw::asking(question);
                self.btw = Some(b);
                out
            }
        };
        if let crate::btw::Outcome::Ask {
            id,
            question,
            thread,
        } = out
        {
            self.send(Control::Btw {
                id,
                question,
                thread,
            });
        }
    }

    pub(crate) fn open_dashboard(&mut self) {
        let Some(orch) = self.orch.clone() else {
            return self
                .note("this terminal runs one session; start owl normally to get the dashboard");
        };
        let (folder, label) = match &self.info {
            Some(i) => (
                i.root.display().to_string(),
                format!("{} · {}", i.model, i.mode.as_str()),
            ),
            None => (String::new(), String::new()),
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |t| t.as_millis() as u64);
        self.dashboard = Some(crate::dashboard::Dashboard::new(
            orch.rows(),
            folder,
            label,
            now,
        ));
    }

    fn on_dashboard_input(&mut self, ev: TermEvent) {
        use crate::dashboard::Outcome as D;
        let (Some(orch), Some(d)) = (self.orch.clone(), self.dashboard.as_mut()) else {
            self.dashboard = None;
            return;
        };
        let outcome = match ev {
            TermEvent::Key(k) => d.on_key(k),
            TermEvent::Paste(t) => {
                d.paste(&t);
                D::Stay
            }
            TermEvent::Mouse(m) if matches!(m.kind, MouseEventKind::Down(MouseButton::Left)) => {
                d.click(m.row as usize, self.size.map_or(24, |(_, h)| h))
            }
            _ => D::Stay,
        };
        match outcome {
            D::Stay => {}
            D::Close => self.dashboard = None,
            D::Open(id) => {
                self.dashboard = None;
                if !orch.rows().iter().any(|r| r.id == id && r.current) {
                    self.switch_to = Some(id);
                }
            }
            D::Start { prompt, isolated } => match orch.start(prompt, isolated) {
                Ok(()) => d.note("starting a new session…"),
                Err(e) => d.note(e),
            },
            D::Stop(id) => orch.stop(&id),
            D::CloseAgent(id) => {
                if let Err(e) = orch.close(&id) {
                    d.note(e);
                }
            }
            D::Pin(id) => orch.pin(&id),
            D::Rename(id, name) => orch.rename(&id, &name),
        }
    }

    /// The mouse in a full-screen view (the sessions dashboard, the MCP servers, the review, a
    /// pager): a click chooses a row, the wheel moves.
    pub fn on_overlay_mouse(&mut self, m: crossterm::event::MouseEvent) {
        let key = |code| TermEvent::Key(KeyEvent::new(code, KeyModifiers::NONE));
        if self.dashboard.is_some() {
            return self.on_dashboard_input(TermEvent::Mouse(m));
        }
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(sv) = self.servers.as_mut()
                    && sv.select_row(m.row as usize)
                {
                    self.on_input(key(KeyCode::Enter));
                }
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let code = if m.kind == MouseEventKind::ScrollUp {
                    KeyCode::Up
                } else {
                    KeyCode::Down
                };
                for _ in 0..3 {
                    self.on_input(key(code));
                }
            }
            _ => {}
        }
    }

    /// A click on row `row` (from the top rule) of the open panel: the row is chosen, as if it
    /// had been moved to and enter pressed.
    pub fn panel_click(&mut self, row: usize, col: usize) {
        if let Some(v) = &self.agent_view {
            if let Some(n) = v.select_row(row) {
                self.agent_cursor = Some(n);
                self.agent_view_outcome(crate::agentview::Outcome::Pick);
            }
            return;
        }
        let hit = if let Some(e) = self.effort_panel.as_mut() {
            e.click(row, col)
        } else if let Some(rw) = self.rewind.as_mut() {
            rw.select_row(row)
        } else if let Some(st) = self.settings.as_mut() {
            st.select_row(row)
        } else if let Some(sv) = self.servers.as_mut() {
            sv.select_row(row)
        } else if let Some((_, p)) = self.picker.as_mut() {
            if p.click_tab(row, col) {
                return;
            }
            p.select_row(row)
        } else {
            false
        };
        if hit {
            self.on_input(TermEvent::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            )));
        }
    }

    /// A click on row `row` of the command menu: that entry is taken, as if enter were pressed.
    pub fn menu_click(&mut self, row: usize, height: usize) {
        let Some(p) = &mut self.popup else {
            return;
        };
        let room = height.saturating_sub(4).clamp(1, complete::MENU_ROWS);
        let (from, shown) = complete::window(p.items.len(), p.selected, room, room > 1);
        if row >= shown {
            return;
        }
        p.selected = from + row;
        self.on_input(TermEvent::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )));
    }

    pub fn set_orchestrator(&mut self, orch: Arc<dyn crate::orchestrator::Orchestrator>) {
        self.orch = Some(orch);
    }

    /// Another session is on the screen now: forget what the last one was doing. Its events come
    /// next, from the start, through the handle the main loop took.
    pub(crate) fn switched(&mut self, tx: UnboundedSender<Control>) {
        self.tx = tx;
        self.info = None;
        self.running = false;
        self.pending = None;
        self.asking = None;
        self.asked = None;
        self.preparing.clear();
        self.queued.clear();
        self.past_tools.clear();
        self.group.clear();
        self.folds.clear();
        self.agents.clear();
        self.todos.clear();
        self.agent_view = None;
        self.usage = None;
        self.turn_started = None;
        self.handle_event(Event::Cleared);
    }

    /// Whether a double esc may open `/rewind`: a session is open, nothing is running, and no
    /// menu has the keyboard.
    fn rewind_ready(&self) -> bool {
        !self.running && self.info.is_some() && self.popup.is_none() && self.asking.is_none()
    }

    /// What was chosen in the `/rewind` panel.
    fn do_rewind(&mut self, action: crate::rewind::Action) {
        match action {
            crate::rewind::Action::Rewind {
                turn,
                code,
                conversation,
            } => {
                self.send(Control::Rewind {
                    turn,
                    code,
                    conversation,
                });
            }
            crate::rewind::Action::Summarize { turn, from } => {
                self.send(Control::Summarize { turn, from });
            }
            crate::rewind::Action::Branch => self.send(Control::Fork { rewind: None }),
        }
    }

    fn esc_armed(&self) -> bool {
        self.esc_at.is_some_and(|t| t.elapsed() < ESC_AGAIN)
    }

    fn send(&self, c: Control) {
        if matches!(c, Control::Interrupt) {
            self.goal_interrupted.set(self.goal.is_some());
        }
        let _ = self.tx.send(c);
    }

    // ---------------------------------------------------------------- committing to scrollback

    fn commit(&mut self, kind: Kind, lines: Vec<Line<'static>>) {
        // A command is running: hold what it prints (see `command`).
        if kind == Kind::Other
            && let Some(held) = &mut self.capture
        {
            held.extend(lines);
            return;
        }
        let full = lines.clone();
        self.commit_as(kind, lines, full);
    }

    /// Commit `lines` to the scrollback and `full` to the transcript (ctrl+o), where tool output
    /// is whole. An empty `full` keeps something (the splash) out of the transcript.
    fn commit_as(&mut self, kind: Kind, lines: Vec<Line<'static>>, full: Vec<Line<'static>>) {
        self.commit_group();
        if let Some((facts, _)) = self.splash.take() {
            let (still, _) = self.splash_lines(&facts, 0, false);
            self.commit_as(Kind::Other, still, vec![]);
            for note in std::mem::take(&mut self.splash_notes) {
                self.commit(Kind::Other, vec![note]);
            }
        }
        let grouped = kind == Kind::Tool && self.last_kind == Kind::Tool;
        if self.last_kind != Kind::None && !grouped {
            self.commits.push(Line::default());
        }
        if !grouped && !lines.is_empty() {
            self.entries += 1;
        }
        self.commits.extend(lines);
        self.last_kind = kind;
        self.add_to_transcript(kind, full);
    }

    /// Add lines to the transcript (ctrl+o) only.
    fn add_to_transcript(&mut self, kind: Kind, lines: Vec<Line<'static>>) {
        if lines.is_empty() {
            return;
        }
        self.transcript_lines += lines.len() + 1;
        self.transcript.push(crate::pager::Item {
            brief: self.next_brief.take(),
            full: lines,
        });
        self.transcript_kind = kind;
        if self.transcript_lines > MAX_TRANSCRIPT_LINES {
            let mut dropped = 0;
            while self.transcript_lines > MAX_TRANSCRIPT_LINES && self.transcript.len() > 1 {
                let gone = self.transcript.remove(0);
                let n = gone.full.len() + 1;
                self.transcript_lines -= n;
                dropped += n;
            }
            let _ = dropped;
            self.transcript.insert(
                0,
                crate::pager::Item {
                    full: vec![Line::styled(
                        "… the start of the session no longer fits here",
                        theme::muted(),
                    )],
                    brief: None,
                },
            );
        }
    }

    /// `md` as lines, its tables fitted to the terminal when its size is known.
    fn markdown(&self, md: &str) -> Vec<Line<'static>> {
        match self.size {
            Some((width, _)) => markdown::render_width(md, width),
            None => markdown::render(md),
        }
    }

    fn commit_md(&mut self, md: &str) {
        let lines = self.markdown(md);
        if !lines.is_empty() {
            self.commit(Kind::Other, lines);
        }
    }

    fn warn_yolo(&mut self) {
        if self.mode != Mode::Yolo || std::mem::replace(&mut self.yolo_warned, true) {
            return;
        }
        let line = Line::from(vec![
            deco("⚠ ", theme::bold().fg(theme::err())),
            Span::styled(YOLO_DISCLAIMER, Style::default().fg(theme::warn())),
        ]);
        if self.splash.is_some() {
            self.splash_notes.push(line);
        } else {
            self.commit(Kind::Other, vec![line]);
        }
    }

    /// Whether `setting` was just changed from the settings panel (and clear that).
    fn hushed(&mut self, setting: &str) -> bool {
        match self.hush.iter().position(|s| *s == setting) {
            Some(i) => {
                self.hush.remove(i);
                true
            }
            None => false,
        }
    }

    fn note(&mut self, text: impl Into<String>) {
        if self.quiet {
            return;
        }
        let line = Line::from(vec![
            deco("· ", theme::muted()),
            Span::styled(text.into(), theme::muted()),
        ]);
        if self.splash.is_some() {
            self.splash_notes.push(line);
        } else {
            self.commit(Kind::Other, vec![line]);
        }
    }

    fn error(&mut self, text: &str) {
        self.sound.cue(crate::sound::Cue::Fail);
        let lines = sanitize(text)
            .lines()
            .enumerate()
            .map(|(i, l)| {
                Line::styled(
                    if i == 0 {
                        format!("✗ {l}")
                    } else {
                        format!("  {l}")
                    },
                    Style::default().fg(theme::err()),
                )
            })
            .collect();
        self.commit(Kind::Other, lines);
    }

    fn user_block(text: &str, steer: bool) -> Vec<Line<'static>> {
        if let Some((from, body)) = lumo_core::peers::unwrap(text) {
            let bar = deco("▌ ", theme::muted());
            let mut out = vec![Line::from(vec![
                bar.clone(),
                Span::styled(format!("✉ from {}", sanitize(from)), theme::accent()),
            ])];
            out.extend(
                sanitize(body)
                    .lines()
                    .map(|l| Line::from(vec![bar.clone(), Span::raw(l.to_string())])),
            );
            return out;
        }
        let bar = deco("▌ ", Style::default().fg(theme::ACCENT));
        let mut out: Vec<Line<'static>> = sanitize(&lumo_core::pasted::unwrap(text))
            .lines()
            .map(|l| {
                Line::from(vec![
                    bar.clone(),
                    Span::styled(l.to_string(), theme::bold().fg(theme::accent_soft())),
                ])
            })
            .collect();
        if steer && let Some(first) = out.first_mut() {
            first.spans.push(Span::styled("  (steer)", theme::muted()));
        }
        out
    }

    /// A call's command as it shows: its first `RUNNING_TITLE_LINES` lines, at most
    /// `RUNNING_TITLE_CHARS` characters, and `…` if that cut anything.
    fn shown_title(title: &str) -> String {
        let lines: Vec<&str> = title.lines().collect();
        let mut shown = lines[..lines.len().min(RUNNING_TITLE_LINES)].join("\n");
        let mut cut = lines.len() > RUNNING_TITLE_LINES;
        if shown.chars().count() > RUNNING_TITLE_CHARS {
            shown = shown.chars().take(RUNNING_TITLE_CHARS).collect();
            cut = true;
        }
        if cut {
            shown = format!("{}…", shown.trim_end());
        }
        shown
    }

    /// A call's line, `width` wide: `spans` with its title put in at `at`, wrapped, and the
    /// title's further lines under it. The title as it shows ([`Self::shown_title`]), or
    /// `whole`, as the transcript has it.
    fn titled(
        mut spans: Vec<Span<'static>>,
        at: usize,
        call: &ToolCallView,
        whole: bool,
        width: usize,
    ) -> Vec<Line<'static>> {
        let mcp = mcp_parts(&call.name).is_some();
        // Control and hidden characters spelled out, not dropped: what ran shows whole.
        let title = sanitize(&lumo_tools::reveal(&if mcp {
            mcp_args(&call.args)
        } else {
            call.title.clone()
        }));
        let title = if whole {
            title
        } else if mcp {
            // One row: the label and how it went say what matters; the arguments get what's left.
            let used: usize = (spans.iter())
                .map(|s| unicode_width::UnicodeWidthStr::width(s.content.as_ref()))
                .sum();
            let room = width.saturating_sub(used + 1).max(20);
            let one = title.lines().next().unwrap_or("");
            if unicode_width::UnicodeWidthStr::width(one) > room {
                let (mut cut, mut w) = (String::new(), 0);
                for c in one.chars() {
                    w += unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
                    if w + 1 > room {
                        break;
                    }
                    cut.push(c);
                }
                format!("{}…", cut.trim_end())
            } else {
                one.to_string()
            }
        } else {
            Self::shown_title(&title)
        };
        let mut lines = title.lines();
        spans.insert(at, Span::raw(lines.next().unwrap_or("").to_string()));
        let mut rows = wrap(&Line::from(spans), width);
        for l in lines {
            rows.extend(wrap(&Line::raw(format!("    {l}")), width));
        }
        rows
    }

    /// A diff as rows `width` columns wide: a 4-column indent (callers may swap it for their
    /// own border), the line number, the sign and the highlighted code. Added and removed rows
    /// are tinted across the whole row. A hunk header becomes a quiet `⋯ line N` divider
    /// between hunks; the first hunk needs none, its line numbers say where it is.
    fn diff_lines(diff: &str, max: usize, width: usize) -> (Vec<Line<'static>>, usize) {
        use unicode_width::UnicodeWidthStr;
        // Only the lines before the first hunk are headers: after it, an added "++x" or a
        // removed "-- x" reads "+++x" or "--- x", and is content like any other line.
        let lines: Vec<&str> = diff.lines().collect();
        // With no hunk at all, only a leading run of header-looking lines is dropped.
        let first_hunk = (lines.iter())
            .position(|l| l.starts_with("@@"))
            .or_else(|| (lines.iter()).position(|l| !l.starts_with("---") && !l.starts_with("+++")))
            .unwrap_or(lines.len());
        let (headers, all) = lines.split_at(first_hunk);
        let path = (headers.iter())
            .find_map(|l| l.strip_prefix("+++ "))
            .map(|p| p.strip_prefix("b/").unwrap_or(p).trim().to_string())
            .unwrap_or_default();
        let hidden = all.len().saturating_sub(max);
        // Control and hidden characters spelled out, not dropped: what's written shows whole.
        let body: Vec<String> = (all.iter().take(max))
            .map(|l| sanitize(&lumo_tools::reveal(l)))
            .collect();
        let code: Vec<&str> = body
            .iter()
            .filter(|l| !l.starts_with("@@"))
            .map(|l| l.get(1..).unwrap_or(""))
            .collect();
        let mut highlighted = highlight::diff(&path, &code).map(Vec::into_iter);

        // Old and new line numbers, from each hunk header.
        fn starts(h: &str) -> Option<(usize, usize)> {
            let mut it = h.split_whitespace().skip(1);
            let num = |t: Option<&str>, sign: char| -> Option<usize> {
                t?.strip_prefix(sign)?.split(',').next()?.parse().ok()
            };
            Some((num(it.next(), '-')?, num(it.next(), '+')?))
        }
        let (mut old, mut new) = (0usize, 0usize);
        let mut biggest = 0usize;
        for l in &body {
            match l.chars().next() {
                Some('@') => {
                    if let Some((o, n)) = starts(l) {
                        (old, new) = (o, n);
                    }
                }
                Some('-') => old += 1,
                Some('+') => new += 1,
                _ => {
                    old += 1;
                    new += 1;
                }
            }
            biggest = biggest.max(old).max(new);
        }
        let digits = biggest.max(1).to_string().len();
        let (mut old, mut new) = (0usize, 0usize);
        let mut hunks = 0;
        let mut lines = Vec::new();
        for l in &body {
            let indent = deco("    ", Style::default());
            if l.starts_with("@@") {
                if let Some((o, n)) = starts(l) {
                    (old, new) = (o, n);
                }
                hunks += 1;
                if hunks > 1 {
                    let context = l.splitn(3, "@@").nth(2).map(str::trim).unwrap_or("");
                    let mut text = format!("{:>digits$} ⋯ line {new}", "");
                    if !context.is_empty() {
                        text.push_str(&format!(" · {context}"));
                    }
                    lines.push(Line::from(vec![
                        indent,
                        Span::styled(text, Style::default().fg(theme::diff_hunk())),
                    ]));
                }
                continue;
            }
            let (sign, fg, bg, number) = match l.chars().next() {
                Some('+') => {
                    new += 1;
                    ("+", theme::diff_add(), Some(theme::diff_add_bg()), new - 1)
                }
                Some('-') => {
                    old += 1;
                    ("-", theme::diff_del(), Some(theme::diff_del_bg()), old - 1)
                }
                _ => {
                    old += 1;
                    new += 1;
                    (" ", theme::muted_fg(), None, new - 1)
                }
            };
            let text = l.get(1..).unwrap_or("").to_string();
            let mut spans = match highlighted.as_mut().and_then(Iterator::next) {
                Some(hl) if bg.is_some() || hl.is_empty() => hl,
                Some(hl) => hl
                    .into_iter()
                    .map(|s| s.patch_style(Style::default().add_modifier(Modifier::DIM)))
                    .collect(),
                None => vec![Span::styled(
                    text,
                    if bg.is_some() {
                        Style::default().fg(fg)
                    } else {
                        theme::muted()
                    },
                )],
            };
            let gutter = if number == 0 {
                " ".repeat(digits)
            } else {
                format!("{number:>digits$}")
            };
            let mut row = vec![
                Span::styled(
                    gutter,
                    Style::default().fg(if bg.is_some() { fg } else { theme::muted_fg() }),
                ),
                Span::styled(
                    format!(" {sign} "),
                    Style::default().fg(fg).add_modifier(Modifier::BOLD),
                ),
            ];
            row.append(&mut spans);
            if let Some(bg) = bg {
                let used = 4 + row.iter().map(|s| s.content.width()).sum::<usize>();
                if used < width {
                    row.push(Span::raw(" ".repeat(width - used)));
                }
                row = row
                    .into_iter()
                    .map(|s| s.patch_style(Style::default().bg(bg)))
                    .collect();
            }
            row.insert(0, indent);
            lines.push(Line::from(row));
        }
        (lines, hidden)
    }

    #[cfg(test)]
    pub(crate) fn diff_rows_styled(diff: &str, width: usize) -> Vec<Line<'static>> {
        Self::diff_lines(diff, usize::MAX, width).0
    }

    #[cfg(test)]
    pub(crate) fn diff_rows(diff: &str, width: usize) -> Vec<String> {
        Self::diff_lines(diff, usize::MAX, width)
            .0
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect()
    }

    /// Columns for a preview line after its `  │ ` gutter.
    fn preview_width(&self) -> usize {
        self.size.map_or(80, |(w, _)| w).saturating_sub(5).max(20)
    }

    /// One row of a tool card's preview, cut to fit rather than wrapped.
    fn preview_row(text: &str, style: Style, width: usize) -> Line<'static> {
        let body = truncate(Line::from(Span::styled(text.to_string(), style)), width);
        let mut spans = vec![deco("  │ ", theme::muted())];
        spans.extend(body.spans);
        Line::from(spans)
    }

    fn tool_card(&mut self, call: &ToolCallView, out: &ToolOutput, ms: u64) {
        let (mark, color) = if out.is_error {
            ("✗", theme::err())
        } else {
            self.sound.cue(crate::sound::Cue::Chime);
            ("✓", theme::ok())
        };
        let mut header = vec![
            Span::styled(format!("{mark} "), Style::default().fg(color)),
            Span::styled(
                tool_label(&call.name),
                theme::bold().fg(theme::tool_color(&call.name)),
            ),
            Span::raw(" "),
        ];
        let title_at = header.len();
        if !out.summary.is_empty() {
            header.push(Span::styled(
                format!("  {}", sanitize(&out.summary)),
                theme::muted(),
            ));
        }
        if ms >= 1000 && call.name != "bash__run" {
            header.push(Span::styled(
                format!(" · {}", lumo_tools::human_duration(ms as f64 / 1000.0)),
                theme::muted(),
            ));
        }
        // The title as a running call shows it, before how it went; the transcript has it whole
        // (it wraps lines itself).
        let mut lines = Self::titled(
            header.clone(),
            title_at,
            call,
            false,
            self.preview_width() + 5,
        );
        let whole = Self::titled(header, title_at, call, true, usize::MAX / 2);
        // The card's rows that say what ran and how it went.
        let head = lines.len();
        match &out.detail {
            Some(Detail::Diff(d)) => {
                let (body, more) =
                    Self::diff_lines(d, DIFF_PREVIEW_LINES, self.preview_width() + 4);
                lines.extend(body);
                if more > 0 {
                    lines.push(Line::from(deco(
                        format!("    … {more} more lines · ctrl+o to show all"),
                        theme::muted(),
                    )));
                }
            }
            Some(Detail::Output(o)) => {
                let o = sanitize(o);
                let all: Vec<&str> = o.lines().collect();
                // MCP results are mostly JSON on one line: a glimpse is all that's useful.
                let keep = if call.name.starts_with("mcp-") {
                    MCP_PREVIEW_LINES
                } else {
                    OUTPUT_PREVIEW_LINES
                };
                let skip = all.len().saturating_sub(keep);
                let row = self.preview_width();
                let cut =
                    (all[skip..].iter()).any(|l| unicode_width::UnicodeWidthStr::width(*l) > row);
                if skip > 0 || cut {
                    let what = match skip {
                        0 => "long lines cut".to_string(),
                        1 => "1 earlier line".to_string(),
                        n => format!("{n} earlier lines"),
                    };
                    lines.push(Line::from(deco(
                        format!("  │ … {what} · ctrl+o to show all"),
                        theme::muted(),
                    )));
                }
                for l in &all[skip..] {
                    lines.push(Self::preview_row(l, theme::muted(), row));
                }
            }
            None if out.is_error => {
                let msg = out.content.strip_prefix("Error: ").unwrap_or(&out.content);
                if msg.lines().count() > 1 || msg != out.summary {
                    let row = self.preview_width();
                    for l in sanitize(msg).lines().take(6) {
                        lines.push(Self::preview_row(l, Style::default().fg(theme::err()), row));
                    }
                }
            }
            None => {}
        }
        // The transcript gets the card with all of its output.
        let mut full = whole;
        match &out.detail {
            Some(Detail::Diff(d)) => full.extend(Self::diff_lines(d, usize::MAX, 0).0),
            Some(Detail::Output(o)) => full.extend(sanitize(o).lines().map(|l| {
                Line::from(vec![
                    deco("  │ ", theme::muted()),
                    Span::styled(l.to_string(), theme::muted()),
                ])
            })),
            None => full.extend(lines.iter().skip(head).cloned()),
        }
        // The transcript shows the card as it was in the conversation until it is opened.
        let brief: Vec<Line<'static>> = lines
            .iter()
            .map(|l| {
                Line::from(
                    l.spans
                        .iter()
                        .map(|s| {
                            Span::styled(
                                s.content
                                    .replace("ctrl+o to show all", "click it to show all"),
                                s.style,
                            )
                        })
                        .collect::<Vec<_>>(),
                )
            })
            .collect();
        // Folded (`/details off`): what ran and how it went is on the card's line; the output
        // is in the transcript. A failure keeps its output, which is usually why it failed.
        let folded =
            !out.is_error && matches!(&out.detail, Some(Detail::Output(o)) if !o.trim().is_empty());
        let compact = if folded {
            lines[..head].to_vec()
        } else {
            lines.clone()
        };
        // A run of calls that only looked at something, or failed, shows as one line with details
        // off; a change that went through keeps its card. Full screen gathers runs with details
        // on too, so turning details off redraws them as one.
        if (out.is_error || folds(call)) && (!self.details || self.fullscreen) {
            // The transcript gets the card now; the scrollback, the run once it ends.
            self.next_brief = Some(brief);
            self.add_to_transcript(Kind::Tool, full.clone());
            self.group.push(Grouped {
                name: call.name.clone(),
                compact,
                detailed: lines,
                full,
                folded,
            });
            return;
        }
        let shown = if self.details {
            lines.clone()
        } else {
            compact.clone()
        };
        let len = shown.len();
        self.next_brief = Some(brief);
        self.commit_as(Kind::Tool, shown, full);
        if self.fullscreen && folded {
            self.folds.push(Fold {
                at: self.commits.len() - len,
                len,
                kind: FoldKind::Card {
                    compact,
                    detailed: lines,
                },
            });
        }
        self.note_folded(folded && !self.details);
    }

    /// The card for the model's questions (call `id`), with the answers sent or as skipped,
    /// if this session asked them. False for a call it didn't ask, which gets a tool card.
    fn asked_card(&mut self, id: &str) -> bool {
        if self.asked.as_ref().is_none_or(|(i, ..)| i != id) {
            return false;
        }
        let Some((_, questions, answers)) = self.asked.take() else {
            return false;
        };
        let lines = crate::ask::block(
            &questions,
            answers.as_deref().unwrap_or_default(),
            self.preview_width() + 5,
        );
        self.commit(Kind::Tool, lines);
        true
    }

    fn note_folded(&mut self, folded: bool) {
        if folded && !self.folded_noted {
            self.folded_noted = true;
            self.note(
                "tool calls are folded: ctrl+o shows them whole, /details shows them here too",
            );
        }
    }

    /// The run of calls in `group` as one line, what ran ("Ran 1 shell command"): the commands
    /// and paths are for `/details on`. Full screen with clicks, where a click shows the calls,
    /// the caller adds the hint.
    fn group_line(&self) -> Option<Line<'static>> {
        let first = self.group.first()?;
        let text = group_text(self.group.iter().map(|g| g.name.as_str()));
        let mark = first.compact.first().and_then(|l| l.spans.first()).cloned();
        let mut spans: Vec<Span<'static>> = mark.into_iter().collect();
        spans.push(Span::styled(text, theme::bold()));
        if !self.clicks {
            spans.push(Span::styled("  ctrl+o to show all", theme::muted()));
        }
        Some(truncate(Line::from(spans), self.preview_width() + 5))
    }

    /// Whether the live run folds: clicks reach Lumo.
    fn group_folds(&self) -> bool {
        self.clicks && !self.group.is_empty()
    }

    /// The run's calls, as its unfolded line shows them: each one's card with its title and
    /// output whole, as in the transcript; long lines wrap.
    fn group_body(&self) -> Vec<Line<'static>> {
        (self.group.iter().flat_map(|g| g.full.iter()))
            .map(|l| {
                let mut spans = vec![deco("  ", Style::default())];
                spans.extend(l.spans.iter().cloned());
                Line::from(spans)
            })
            .collect()
    }

    /// A click on the live run's line: show or hide its calls.
    pub fn toggle_group(&mut self) {
        self.group_open = !self.group_open;
    }

    /// The run's calls as `/details on` shows them: each one's card with its output.
    fn group_detailed(&self) -> Vec<Line<'static>> {
        (self.group.iter().flat_map(|g| g.detailed.iter().cloned())).collect()
    }

    /// Commit the run of calls in `group`: its line, or with details on each call's card.
    fn commit_group(&mut self) {
        let Some(line) = self.group_line() else {
            return;
        };
        let detailed = self.group_detailed();
        let shown = if self.details {
            detailed.clone()
        } else if self.regular {
            (self.group.iter().flat_map(|g| g.compact.iter().cloned())).collect()
        } else {
            vec![line.clone()]
        };
        let body = self.group_body();
        let folded = self.group.drain(..).any(|g| g.folded);
        let len = shown.len();
        self.commit_as(Kind::Tool, shown, vec![]);
        if self.fullscreen {
            self.folds.push(Fold {
                at: self.commits.len() - len,
                len,
                kind: FoldKind::Run {
                    line,
                    body,
                    detailed,
                    open: self.group_open,
                    clicks: self.clicks,
                },
            });
        }
        self.group_open = false;
        self.note_folded(folded && !self.details && !self.regular);
    }

    /// Whether `/details` is on, for the full-screen view to draw committed cards to match.
    pub fn details(&self) -> bool {
        self.details
    }

    fn banner(&mut self, info: &SessionInfo) {
        let lock = if info.encrypted {
            Span::styled("Encrypted to Lumo", Style::default().fg(theme::ok()))
        } else if info.provider == "mock" {
            Span::styled("offline mock provider", theme::muted())
        } else if info.provider == "lumo" {
            Span::styled(
                "plaintext to Lumo (--no-u2l)",
                Style::default().fg(theme::warn()),
            )
        } else {
            Span::styled(format!("via {}", info.provider), theme::muted())
        };
        let home = std::env::var("HOME").unwrap_or_default();
        let root = info.root.display().to_string();
        let root = if !home.is_empty() && root.starts_with(&home) {
            root.replacen(&home, "~", 1)
        } else {
            root
        };
        let sep = || Span::styled(" · ", theme::muted());
        let mut project = vec![Span::raw(root)];
        if let Some(f) = lumo_core::instructions_file(&info.root) {
            if lumo_core::trust::folder_held(&info.root) {
                project.extend([
                    sep(),
                    Span::styled(
                        format!("{f} not used: /trust"),
                        Style::default().fg(theme::warn()),
                    ),
                ]);
            } else {
                project.extend([sep(), Span::raw(f)]);
            }
        }
        let mut rows = vec![(
            "Version",
            vec![
                Span::styled("Owl ", theme::bold().fg(theme::ACCENT)),
                Span::styled(env!("CARGO_PKG_VERSION"), theme::muted()),
                Span::styled(" · unofficial fork of Lumo Code", theme::muted()),
            ],
        )];
        if let Some(a) = &self.account {
            let mut row = vec![Span::raw(a.who.clone())];
            if let Some(plan) = &a.plan {
                row.extend([sep(), Span::styled(plan.clone(), theme::accent())]);
            }
            rows.push(("Account", row));
        }
        rows.extend([
            (
                "Model",
                if info.provider == "none" {
                    // Setup was skipped: say how to get one.
                    vec![
                        Span::styled("none yet", Style::default().fg(theme::warn())),
                        sep(),
                        Span::styled(
                            "/login signs in to Lumo · /setup uses your own key",
                            theme::muted(),
                        ),
                    ]
                } else {
                    let mut row = vec![
                        Span::raw(info.model.clone()),
                        sep(),
                        Span::styled(info.provider.clone(), theme::muted()),
                        sep(),
                        lock,
                    ];
                    if info.harness != lumo_core::harness::DEFAULT {
                        row.extend([
                            sep(),
                            Span::styled(format!("{} harness", info.harness), theme::accent()),
                        ]);
                    }
                    row
                },
            ),
            (
                "Privacy",
                vec![if info.privacy_guard {
                    Span::styled(
                        if info.privacy_ml {
                            "Advanced Privacy mode on".to_string()
                        } else {
                            "Privacy mode on · /privacy download-model also finds names".to_string()
                        },
                        Style::default().fg(theme::ok()),
                    )
                } else {
                    Span::styled("off · /privacy on to mask personal data", theme::muted())
                }],
            ),
            (
                "Sandbox",
                vec![{
                    use lumo_tools::sandbox::{self, Network};
                    let on = sandbox::settings();
                    if !on.enabled {
                        Span::styled(
                            "off · /sandbox on fences in the commands Owl runs",
                            theme::muted(),
                        )
                    } else {
                        let net = match on.network {
                            Network::On => "commands can use the internet · /sandbox network off",
                            Network::Off => "commands have no internet · /sandbox network on",
                            Network::Hosts(_) => {
                                "commands reach only the hosts you listed · /sandbox"
                            }
                        };
                        Span::styled(format!("on · {net}"), Style::default().fg(theme::ok()))
                    }
                }],
            ),
            ("Project", project),
            (
                "Session",
                [
                    (info.name.as_deref())
                        .map(|n| Span::styled(format!("{} · ", sanitize(n)), theme::bold())),
                    Some(Span::raw(info.id[..8].to_string())),
                    Some(Span::styled(
                        if info.resumed { " (resumed)" } else { "" },
                        theme::muted(),
                    )),
                ]
                .into_iter()
                .flatten()
                .chain([
                    Span::styled(" · signed with ", theme::muted()),
                    Span::raw(info.device_key[..8].to_string()),
                ])
                .collect(),
            ),
            ("Context", self.context_summary(info.mcp.len())),
            (
                "Keys",
                vec![Span::styled(
                    "/help · @ files · ctrl+v image · shift+tab mode · ctrl+c exit",
                    theme::muted(),
                )],
            ),
        ]);
        let facts = splash::facts(rows);
        if self.size.is_some() && !info.resumed {
            let started = self.splash.as_ref().map_or_else(Instant::now, |(_, t)| *t);
            self.splash = Some((facts, started));
        } else {
            self.commit_as(Kind::Other, facts, vec![]);
        }
    }

    /// The splash at the current size, filling the screen above the idle prompt (blank, rule,
    /// editor, rule, status).
    fn splash_lines(
        &self,
        facts: &[Line<'static>],
        frame: usize,
        buttons: bool,
    ) -> (Vec<Line<'static>>, Vec<ButtonSpan>) {
        let mut facts = facts.to_vec();
        if buttons {
            // Under the facts, in the same square-bracket style as their labels: where the mouse
            // is on, a click on one runs its command.
            let indent = facts.first().and_then(|l| l.spans.first()).map_or(0, |s| {
                unicode_width::UnicodeWidthStr::width(s.content.as_ref())
            });
            facts.push(Line::default());
            let mut spans = vec![Span::raw(" ".repeat(indent))];
            for (i, (label, _)) in START_BUTTONS.iter().enumerate() {
                if i > 0 {
                    spans.push(Span::raw("  "));
                }
                spans.push(Span::styled(format!("[{label}]"), theme::accent()));
            }
            facts.push(Line::from(spans));
        }
        let lines = match self.size {
            Some((w, h)) => {
                let notes = if self.splash_notes.is_empty() {
                    0
                } else {
                    self.splash_notes.len() + 1
                };
                splash::screen(facts, w, h.saturating_sub(5 + notes), frame)
            }
            None => facts,
        };
        let mut hits = Vec::new();
        if buttons {
            // Wherever the layout put them: find the line, and the columns of each label.
            if let Some((row, text)) = lines
                .iter()
                .map(|l| {
                    l.spans
                        .iter()
                        .map(|s| s.content.as_ref())
                        .collect::<String>()
                })
                .enumerate()
                .find(|(_, t)| t.contains(&format!("[{}]", START_BUTTONS[0].0)))
            {
                for (label, cmd) in START_BUTTONS {
                    let word = format!("[{label}]");
                    if let Some(at) = text.find(&word) {
                        let from = unicode_width::UnicodeWidthStr::width(&text[..at]);
                        hits.push((row, from..from + word.chars().count(), cmd));
                    }
                }
            }
        }
        (lines, hits)
    }

    /// A click on one of the start-up buttons.
    pub fn click_button(&mut self, cmd: &str) {
        if !self.running && self.pending.is_none() && self.asking.is_none() {
            self.command(cmd);
        }
    }

    fn context_summary(&self, mcp: usize) -> Vec<Span<'static>> {
        let cx = &self.context;
        let plural = |n: usize, one: &str| format!("{n} {one}{}", if n == 1 { "" } else { "s" });
        let mut parts = Vec::new();
        if !cx.memory.is_empty() {
            parts.push("memory".to_string());
        }
        let skills = (cx.skills.iter())
            .filter(|s| s.scope != Scope::Builtin)
            .count();
        if skills > 0 {
            parts.push(plural(skills, "skill"));
        }
        let templates = self.templates().count();
        if templates > 0 {
            parts.push(plural(templates, "prompt"));
        }
        if !cx.plugins.is_empty() {
            parts.push(plural(cx.plugins.len(), "plugin"));
        }
        let own = cx
            .extensions
            .iter()
            .filter(|e| !cx.plugins.iter().any(|p| p.name == e.name))
            .count();
        if own > 0 {
            parts.push(plural(own, "extension"));
        }
        if self.mcp_connecting {
            parts.push(format!(
                "connecting {}…",
                plural(cx.mcp.len(), "MCP server")
            ));
        } else if mcp > 0 {
            parts.push(plural(mcp, "MCP server"));
        }
        if parts.is_empty() {
            // A cloned repo whose settings all wait for `lumo trust` loads nothing, but still
            // has something to say.
            if cx.warnings.is_empty() {
                return vec![Span::styled(
                    "none yet · /memory /skills /extensions",
                    theme::muted(),
                )];
            }
            return vec![
                Span::styled("none yet", theme::muted()),
                Span::styled(
                    format!(" · {} ⚠ /extensions", cx.warnings.len()),
                    Style::default().fg(theme::warn()),
                ),
            ];
        }
        let mut spans = vec![Span::raw(parts.join(" · "))];
        if !cx.warnings.is_empty() {
            spans.push(Span::styled(
                format!(" · {} ⚠ /extensions", cx.warnings.len()),
                Style::default().fg(theme::warn()),
            ));
        }
        spans
    }

    /// A run of replayed tool calls as one line: what ran and which files changed. The
    /// commands themselves are noise when reading back a session.
    fn show_past_tools(&mut self) {
        let calls = std::mem::take(&mut self.past_tools);
        if calls.is_empty() {
            return;
        }
        let failed = calls.iter().filter(|c| c.is_error).count();
        let mut text = if let [only] = &calls[..] {
            let title = sanitize(&lumo_tools::reveal(&only.title));
            let mut lines = title.lines();
            let head = lines.next().unwrap_or("");
            let more = if lines.next().is_some() { " …" } else { "" };
            format!(
                "{} {head}{more}  {}",
                tool_label(&only.name),
                sanitize(&only.summary)
            )
        } else {
            let mut counts: Vec<(Cow<'static, str>, usize)> = vec![];
            for c in &calls {
                let label = tool_label(&c.name);
                match counts.iter_mut().find(|(l, _)| *l == label) {
                    Some((_, n)) => *n += 1,
                    None => counts.push((label, 1)),
                }
            }
            let counts: Vec<String> = counts.iter().map(|(l, n)| format!("{n} {l}")).collect();
            let mut text = format!("{} tool calls: {}", calls.len(), counts.join(", "));
            if failed > 0 {
                text.push_str(&format!(" ({failed} failed)"));
            }
            text
        };
        let mut files: Vec<&str> = vec![];
        for f in calls.iter().flat_map(|c| &c.files) {
            if !files.contains(&f.as_str()) {
                files.push(f);
            }
        }
        if !files.is_empty() {
            text.push_str(&format!(" · changed {}", files.join(", ")));
        }
        let (mark, color) = if failed == calls.len() {
            ("✗", theme::err())
        } else {
            ("✓", theme::ok())
        };
        let line = Line::from(vec![
            Span::styled(format!("{mark} "), Style::default().fg(color)),
            Span::styled(sanitize(&text), theme::muted()),
        ]);
        let line = truncate(line, self.preview_width() + 5);
        self.commit(Kind::Tool, vec![line]);
    }

    // ---------------------------------------------------------------- engine events

    pub fn on_event(&mut self, ev: Event) {
        let idle = matches!(ev, Event::Idle);
        let changed = idle
            || matches!(
                ev,
                Event::Session { .. }
                    | Event::User { .. }
                    | Event::ToolFinished { .. }
                    | Event::Usage { .. }
                    | Event::ModeChanged { .. }
                    | Event::ModelChanged { .. }
                    | Event::Renamed { .. }
                    | Event::PrivacyChanged { .. }
                    | Event::SideChanged { .. }
            );
        self.handle_event(ev);
        if changed {
            self.mods.set_state(self.mod_state());
        }
        self.sync_peer_entry();
        if idle && !self.running {
            self.peers.idle();
        }
        if idle {
            self.mods.poke();
        }
    }

    fn handle_event(&mut self, ev: Event) {
        if !matches!(ev, Event::HistoryTool { .. }) {
            self.show_past_tools();
        }
        match ev {
            Event::Session { info } => {
                self.mode = info.mode;
                self.model = info.model.clone();
                if self.info.is_none() && self.discover_context {
                    self.context = lumo_core::context::discover(&info.root);
                }
                if self.info.is_none() {
                    // A resumed session's banner goes into the transcript, so it can't change.
                    self.mcp_connecting =
                        !info.resumed && info.mcp.is_empty() && !self.context.mcp.is_empty();
                    self.banner(&info);
                } else if std::mem::take(&mut self.mcp_connecting) && self.splash.is_some() {
                    self.banner(&info);
                }
                if self.files.as_ref().is_none_or(|(r, _)| *r != info.root) {
                    self.files = Some((info.root.clone(), FileIndex::spawn(info.root.clone())));
                }
                let first = self.info.is_none();
                self.info = Some(info);
                if first {
                    self.start_mods();
                    if let Some(info) = &self.info
                        && let Some(note) =
                            crate::peers::busy_here(&self.peers.others(), &info.root)
                    {
                        self.note(note);
                    }
                }
                self.warn_yolo();
            }
            Event::History { role, text } => match role.as_str() {
                "user" => self.commit(Kind::Other, Self::user_block(&text, false)),
                "assistant" => self.commit_md(&text),
                "compaction" => self.commit(
                    Kind::Other,
                    vec![Line::from(vec![
                        Span::styled("✻ ", theme::accent()),
                        Span::styled(format!("Compacted · {}", sanitize(&text)), theme::muted()),
                    ])],
                ),
                _ => self.commit(
                    Kind::Tool,
                    vec![Line::styled(
                        format!("✓ {}", sanitize(&text)),
                        theme::muted(),
                    )],
                ),
            },
            Event::HistoryTool {
                name,
                title,
                summary,
                is_error,
                files,
            } => self.past_tools.push(PastTool {
                name,
                title,
                summary,
                is_error,
                files,
            }),
            Event::User { text, steer } => {
                // A finished list goes when the next request comes.
                if !steer
                    && self
                        .todos
                        .iter()
                        .all(|t| t.status == lumo_core::todo::Status::Completed)
                {
                    self.todos.clear();
                }
                if !steer {
                    self.sound.cue(crate::sound::Cue::Think);
                    self.turn_tokens.push((0, 0));
                }
                if let Some(i) = self
                    .queued
                    .iter()
                    .position(|(q, s)| *q == text && *s == steer)
                {
                    self.queued.remove(i);
                }
                // A prompt a command wrote for the agent (`/vet fix`, `/init`) shows as the command,
                // not as pages of text.
                let shown = Self::prompt_label(&text)
                    .map(str::to_string)
                    .or_else(|| lumo_core::foreign::handoff_label(&text))
                    .or_else(|| Self::goal_label(&text))
                    .unwrap_or(text);
                self.commit(Kind::Other, Self::user_block(&shown, steer));
            }
            Event::Queued { text, steer } => self.queued.push((text, steer)),
            Event::Unqueued { text, steer } => {
                if let Some(i) = self
                    .queued
                    .iter()
                    .rposition(|(q, s)| *q == text && *s == steer)
                {
                    self.queued.remove(i);
                }
                if self.editor.is_empty() {
                    self.editor.insert_str(&text);
                } else {
                    self.note(format!("took back: {text}"));
                }
            }
            Event::AssistantStart => {
                self.reply.clear();
                self.streaming.clear();
                self.reasoning.clear();
                self.running = true;
            }
            Event::Text { delta } => {
                self.reply.push_str(&delta);
                self.streaming.push_str(&delta);
                let cut = markdown::complete_prefix(&self.streaming);
                if cut > 0 {
                    let done: String = self.streaming.drain(..cut).collect();
                    self.commit_md(&done);
                }
            }
            Event::Reasoning { delta } => self.reasoning.push_str(&delta),
            Event::AssistantEnd { .. } => {
                if !self.reply.trim().is_empty() {
                    self.replies.push(std::mem::take(&mut self.reply));
                    if self.replies.len() > 100 {
                        self.replies.remove(0);
                    }
                }
                let rest = std::mem::take(&mut self.streaming);
                self.commit_md(&rest);
                self.reasoning.clear();
            }
            Event::Model { .. } => {}
            Event::ServerTool { name } => {
                self.commit(
                    Kind::Tool,
                    vec![Line::styled(format!("◌ Lumo ran {name}"), theme::muted())],
                );
            }
            Event::ToolStreaming { id, name } => self.preparing.push((id, name)),
            Event::ToolPending {
                call,
                preview,
                warning,
            } => {
                self.preparing.retain(|(id, _)| *id != call.id);
                // Asked again about the same call (a mode change) keeps what was viewed.
                if self.pending.as_ref().is_none_or(|(c, _)| c.id != call.id) {
                    self.approval_cut = false;
                    self.approval_viewed = false;
                }
                self.pending_at = Some(Instant::now());
                self.pending = Some((call, preview));
                self.deny_note = false;
                self.pending_warning = warning;
                self.sound.cue(crate::sound::Cue::Ask);
            }
            Event::Question { call, questions } => {
                self.preparing.retain(|(id, _)| *id != call.id);
                self.asked = Some((call.id.clone(), questions.clone(), None));
                self.asking = Some(crate::ask::Asking::new(call.id, questions));
                self.sound.cue(crate::sound::Cue::Ask);
            }
            Event::ToolStarted { call, .. } => {
                self.preparing.retain(|(id, _)| *id != call.id);
                self.pending = None;
                self.active.push((call, Instant::now(), None));
            }
            Event::ToolProgress { id, text } => {
                if let Some((.., now)) = self.active.iter_mut().find(|(c, ..)| c.id == id) {
                    *now = Some(text);
                }
            }
            Event::AgentStatus { id, status } => self.agent_status(id, status),
            Event::ToolFinished {
                call,
                output,
                duration_ms,
            } => {
                self.preparing.retain(|(id, _)| *id != call.id);
                self.active.retain(|(c, ..)| c.id != call.id);
                self.asking = None;
                self.tokens.saved += output.saved as u64;
                if call.name == lumo_core::todo::NAME
                    && !output.is_error
                    && let Ok(items) = lumo_core::todo::parse(&call.args)
                {
                    self.todos = items;
                }
                for f in &output.files {
                    if !self.changed.contains(&f.path) {
                        self.changed.push(f.path.clone());
                    }
                }
                if !self.asked_card(&call.id) {
                    self.tool_card(&call, &output, duration_ms);
                }
            }
            Event::ToolDenied { call, reason } => {
                self.preparing.retain(|(id, _)| *id != call.id);
                self.pending = None;
                let lines = Self::titled(
                    vec![
                        Span::styled("⊘ ", Style::default().fg(theme::warn())),
                        Span::styled(tool_label(&call.name), theme::bold()),
                        Span::raw(" "),
                        Span::styled(
                            format!("  {}", reason.lines().next().unwrap_or("")),
                            theme::muted(),
                        ),
                    ],
                    3,
                    &call,
                    false,
                    self.preview_width() + 5,
                );
                self.commit(Kind::Tool, lines);
            }
            Event::Usage { usage } => {
                let (i, o) = (
                    usage.prompt_tokens.unwrap_or(0),
                    usage.completion_tokens.unwrap_or(0),
                );
                if i + o > 0 {
                    self.tokens.calls += 1;
                    self.tokens.input += i;
                    if let Some(c) = usage.cached_tokens() {
                        self.tokens.cached += c;
                        self.tokens.cached_known = true;
                    }
                    self.tokens.output += o;
                    self.tokens.context = i + o;
                    if self.turn_tokens.is_empty() {
                        self.turn_tokens.push((0, 0));
                    }
                    let turn = self.turn_tokens.last_mut().expect("one at least");
                    turn.0 += i;
                    turn.1 += o;
                }
                let limits = usage
                    .remaining_limits
                    .clone()
                    .or_else(|| self.usage.as_ref().and_then(|u| u.remaining_limits.clone()));
                self.usage = Some(Usage {
                    remaining_limits: limits,
                    ..usage
                });
            }
            Event::ModeChanged { mode } => {
                self.mode = mode;
                self.warn_yolo();
                if mode != Mode::Yolo
                    && self.peers.inbound == crate::peers::Inbound::Auto
                    && !self.peers.held.is_empty()
                {
                    self.note("approvals are back on: passing the held messages to the model");
                    self.accept_peers();
                }
            }
            Event::TerseChanged { terse } => {
                if let Some(info) = &mut self.info {
                    info.terse = terse;
                }
                if !self.hushed("terse") {
                    self.note(if terse {
                        "short replies on · /terse off for full ones"
                    } else {
                        "short replies off · /terse on to turn them back on"
                    });
                }
            }
            Event::PrivacyChanged { on } => {
                if let Some(info) = &mut self.info {
                    info.privacy_guard = on;
                }
                // Turning it off always says so, from the panel too.
                if !(on && self.hushed("privacy")) {
                    self.note(if on {
                    "Privacy mode on · personal data is masked from now on, but anything \
                     already sent stays sent · remembered for new sessions · /privacy off to turn it \
                     off"
                } else {
                    "Privacy mode OFF · personal data goes to the model as written · \
                     /privacy on to turn it back on (remembered for new sessions)"
                    });
                }
            }
            Event::Renamed { name } => {
                match &name {
                    // A branch names itself; the note about the branch already says so.
                    Some(n) if n.ends_with("(Branch)") => {}
                    Some(n) => self.note(format!("session named “{}”", sanitize(n))),
                    None => self.note("session name cleared; it goes by its first prompt again"),
                }
                if let Some(i) = &mut self.info {
                    i.name = name;
                }
            }
            Event::ModelChanged { model } => {
                self.model = model;
                let label = match self.current_model() {
                    Some(m) if m.label() != m.id => format!("{} ({})", m.label(), m.id),
                    _ => self.model.clone(),
                };
                if !self.hushed("model") {
                    self.note(format!("model set to {label}"));
                }
            }
            Event::Models { models } => {
                self.models = models;
                match self.current_model() {
                    None => {
                        let msg = format!(
                            "the provider doesn't list the model “{}”; /model shows the ones it serves",
                            self.model
                        );
                        self.note(msg);
                    }
                    Some(ModelInfo {
                        id,
                        replaced_by: Some(to),
                        ..
                    }) => {
                        let msg = if to.is_empty() {
                            format!("{id} is deprecated; /model shows the others")
                        } else {
                            format!("{id} is deprecated; switch with /model {to}")
                        };
                        self.note(msg);
                    }
                    Some(_) => {}
                }
            }
            Event::Compacting { .. } => {
                self.compacting = true;
                if !self.running {
                    self.running = true;
                    self.turn_started = Some(Instant::now());
                }
            }
            Event::Compacted {
                trigger,
                tokens_before,
                tokens_after,
                summarized,
                summary,
            } => {
                self.compacting = false;
                self.tokens.context = tokens_after;
                let why = match trigger {
                    lumo_core::CompactTrigger::Auto => "the context was nearly full",
                    lumo_core::CompactTrigger::Overflow => "the model said the context was full",
                    lumo_core::CompactTrigger::Manual => "you asked",
                };
                let what = if summary.is_some() {
                    format!("summarised {summarized} earlier messages")
                } else {
                    "cleared old tool results".to_string()
                };
                // A rule across the screen marks the point: what is above it, the model now sees
                // only as the summary.
                let title = format!(
                    " ✻ conversation compacted · ~{} → ~{} tokens ",
                    tokens(tokens_before),
                    tokens(tokens_after)
                );
                let width = self.size.map_or(80, |(w, _)| w);
                let side = width.saturating_sub(title.chars().count()) / 2;
                let divider = Line::from(vec![
                    Span::styled("─".repeat(side), theme::muted()),
                    Span::styled(title.clone(), theme::accent().add_modifier(Modifier::BOLD)),
                    Span::styled(
                        "─".repeat(width.saturating_sub(side + title.chars().count())),
                        theme::muted(),
                    ),
                ]);
                let mut spans = vec![Span::styled(format!("  {what} · {why}"), theme::muted())];
                let mut full = vec![divider.clone(), Line::from(spans.clone())];
                if let Some(s) = summary {
                    spans.push(Span::styled(" · ctrl+o shows the summary", theme::muted()));
                    full.extend(
                        sanitize(&s)
                            .lines()
                            .map(|l| Line::styled(format!("  {l}"), theme::muted())),
                    );
                }
                self.commit_as(Kind::Other, vec![divider, Line::from(spans)], full);
            }
            Event::Trace {
                entries,
                signed_through,
                ..
            } => self.trace = (entries, signed_through),
            Event::Interrupted => {
                self.pending = None;
                self.asking = None;
                // Questions left open went unanswered.
                if let Some((id, ..)) = &self.asked {
                    let id = id.clone();
                    self.asked_card(&id);
                }
                // The agent drops pending steers on interrupt; queued messages still run. What was
                // typed to steer isn't lost: it goes back in the input box (Owl).
                let dropped: Vec<String> = self
                    .queued
                    .iter()
                    .filter(|(_, steer)| *steer)
                    .map(|(t, _)| t.clone())
                    .collect();
                self.queued.retain(|(_, steer)| !steer);
                let restored = !dropped.is_empty() && self.editor.is_empty();
                if restored {
                    self.editor.insert_str(&dropped.join("\n"));
                }
                self.preparing.clear();
                self.active.clear();
                let mut lines = vec![Line::styled(
                    "■ interrupted",
                    Style::default().fg(theme::warn()),
                )];
                if !dropped.is_empty() {
                    lines.push(Line::styled(
                        if restored {
                            "  the steering message wasn't delivered; it is back in the input box"
                        } else {
                            "  the steering message wasn't delivered"
                        },
                        theme::muted(),
                    ));
                }
                self.commit(Kind::Other, lines);
            }
            Event::Error { message, .. } => self.error(&message),
            Event::Notice { message } => self.note(message),
            Event::Note { text } => self.add_to_transcript(
                Kind::Other,
                vec![Line::from(vec![
                    deco("· ", theme::muted()),
                    Span::styled(
                        format!("note to the model: {}", sanitize(&text)),
                        theme::muted(),
                    ),
                ])],
            ),
            Event::Context {
                window,
                total,
                system,
                tools,
                user,
                assistant,
                tool_results,
            } => self.show_context(window, total, system, tools, user, assistant, tool_results),
            Event::EffortChanged { level, sent } => {
                self.effort = Some(level.clone());
                self.note(if sent {
                    format!("thinking: {level} · sent with every request from now on")
                } else if level == "off" {
                    "thinking off".to_string()
                } else {
                    format!("thinking on ({level}): this provider only takes thinking on or off")
                });
            }
            Event::SideChanged { parent } => {
                let starting = parent.is_some() && self.side.is_none();
                self.side = parent.clone();
                if starting {
                    let back = parent.map_or(String::new(), |p| p[..8.min(p.len())].to_string());
                    self.note(format!(
                        "side chat · read-only, no agents, the main chat ({back}) is untouched · /side end goes back"
                    ));
                }
            }
            Event::RewindPoints { points } => {
                if points.is_empty() {
                    self.note("nothing to rewind to yet: no message has been sent");
                } else {
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_millis() as u64);
                    self.rewind = Some(crate::rewind::Rewind::new(points, now));
                }
            }
            Event::Restored {
                restored,
                removed,
                failed,
            } => {
                let mut parts = vec![];
                if !restored.is_empty() {
                    parts.push(format!("restored {}", file_list(&restored)));
                }
                if !removed.is_empty() {
                    parts.push(format!("removed {}", file_list(&removed)));
                }
                if parts.is_empty() && failed.is_empty() {
                    parts.push("the files already matched; nothing to restore".into());
                }
                self.note(parts.join(" · "));
                for (path, why) in failed {
                    self.error(&format!("couldn't put back {}: {why}", sanitize(&path)));
                }
            }
            Event::BtwText { id, delta } if id == crate::goal::JUDGE_ID => {
                if let Some(r) = self.goal.as_mut().and_then(|g| g.reply.as_mut()) {
                    r.push_str(&delta);
                }
            }
            Event::BtwDone { id, .. } if id == crate::goal::JUDGE_ID => self.goal_verdict(),
            Event::BtwError { id, message } if id == crate::goal::JUDGE_ID => {
                self.goal = None;
                self.error(&format!(
                    "the goal review failed, so the goal is closed: {message}"
                ));
            }
            Event::BtwText { id, delta } => {
                if let Some(b) = self.btw.as_mut() {
                    b.text(id, &delta);
                }
            }
            Event::BtwDone {
                id,
                input,
                output,
                cached,
            } => {
                if let Some(b) = self.btw.as_mut() {
                    b.done(id, input, output, cached);
                }
            }
            Event::BtwError { id, message } => {
                if let Some(b) = self.btw.as_mut() {
                    b.failed(id, message);
                }
            }
            Event::Cleared => {
                self.todos.clear();
                self.clear_screen = true;
                self.splash = None;
                self.splash_notes.clear();
                self.streaming.clear();
                self.reply.clear();
                self.reasoning.clear();
                self.active.clear();
            }
            Event::Forked {
                from,
                at: _,
                text,
                tokens: start,
            } => {
                let id = self
                    .info
                    .as_ref()
                    .map_or(String::new(), |i| i.id[..8].to_string());
                if text.is_some() {
                    self.note(format!(
                        "rewound · now in session {id}, a branch of {} (the original is unchanged) · starts at ~{} tokens",
                        &from[..8.min(from.len())],
                        tokens(start)
                    ));
                } else {
                    self.note(format!(
                        "Branched. You're now in the new session ({id}). The original is unchanged; /resume {} goes back to it. Files on disk are not rewound. It starts at ~{} tokens.",
                        &from[..8.min(from.len())],
                        tokens(start)
                    ));
                }
                if let Some(t) = text
                    && self.editor.is_empty()
                {
                    self.editor.set(&t);
                }
            }
            Event::Idle => {
                let was_running = self.running;
                self.commit_group();
                // A turn that ends while the terminal isn't in front is unread. Without focus
                // reports, assume it wasn't seen until a key or a click says so.
                if self.running {
                    self.unread = !(self.reports_focus && self.focused);
                    self.sound.cue(crate::sound::Cue::Done);
                }
                self.running = false;
                // The turn may have created or removed files.
                if let Some((_, index)) = &self.files {
                    index.rescan();
                }
                self.compacting = false;
                self.pending = None;
                self.asking = None;
                self.asked = None;
                self.preparing.clear();
                self.active.clear();
                self.phrases += self.phrase_steps() + 1;
                self.turn_started = None;
                if let Some(p) = self.initial.take() {
                    self.submit_text(p, false);
                }
                if was_running {
                    self.goal_after_turn();
                }
            }
        }
    }

    /// A turn ended: with a goal, ask whether it is met.
    fn goal_after_turn(&mut self) {
        let Some(g) = self.goal.as_mut() else {
            return;
        };
        if self.goal_interrupted.replace(false) {
            self.goal = None;
            return self
                .note("goal paused because you stopped the turn · /goal <text> starts one again");
        }
        if g.reply.is_some() {
            return;
        }
        if g.rounds >= crate::goal::MAX_ROUNDS {
            self.goal = None;
            return self.note(format!(
                "goal not met after {} reviews: stopping here · /goal <text> starts again",
                crate::goal::MAX_ROUNDS
            ));
        }
        g.rounds += 1;
        g.reply = Some(String::new());
        let question = g.question();
        self.send(Control::Btw {
            id: crate::goal::JUDGE_ID,
            question,
            thread: vec![],
        });
        self.note("checking whether the goal is met…");
    }

    /// The reviewer has answered.
    fn goal_verdict(&mut self) {
        use crate::goal::Verdict;
        let Some(g) = self.goal.as_mut() else {
            return;
        };
        let reply = g.reply.take().unwrap_or_default();
        let objective = g.objective.clone();
        match crate::goal::parse(&reply) {
            Some(Verdict::Done(why)) => {
                self.goal = None;
                self.note(format!("goal met: {}", sanitize(&why)));
            }
            Some(Verdict::Continue { reason, next }) => {
                self.note(format!("goal not met yet: {}", sanitize(&reason)));
                let step = if next.is_empty() {
                    String::new()
                } else {
                    format!("\nNext step: {next}")
                };
                self.submit_text(
                    format!(
                        "The goal is not met yet: {reason}{step}\n\nKeep working toward the goal: {objective}"
                    ),
                    false,
                );
            }
            Some(Verdict::Blocked(why)) => {
                self.goal = None;
                self.note(format!("goal blocked: {}", sanitize(&why)));
            }
            Some(Verdict::Paused(why)) => {
                self.goal = None;
                self.note(format!("goal paused: {}", sanitize(&why)));
            }
            None => {
                self.goal = None;
                self.note("couldn't read the reviewer's answer, so the goal is closed · /goal <text> starts again");
            }
        }
    }

    // ---------------------------------------------------------------- input

    /// The mouse on the prompt, at `(row, col)` of its rows: a press starts a selection, a drag
    /// moves its end, and letting go returns the selected text to copy. A click without a drag
    /// puts the cursor there.
    pub fn prompt_mouse(&mut self, kind: MouseEventKind, row: usize, col: usize) -> Option<String> {
        let (width, prompt) = self.prompt_layout;
        let at = self.editor.offset_at(width, prompt, row, col);
        match kind {
            MouseEventKind::Down(_) => self.editor.select(at, at),
            MouseEventKind::Drag(_) => {
                let anchor = self.editor.anchor()?;
                self.editor.select(anchor, at);
            }
            MouseEventKind::Up(_) => {
                let anchor = self.editor.anchor()?;
                self.editor.select(anchor, at);
                if let Some(text) = self.editor.selected() {
                    return Some(text.to_string());
                }
                self.editor.clear_selection();
                self.editor.move_to(at);
            }
            _ => {}
        }
        None
    }

    pub fn on_input(&mut self, mut ev: TermEvent) {
        // Any key or paste ends the selection, so its highlight never outlives the text it
        // covered; a plain backspace or delete also removes it from the prompt (`on_key`).
        let mut selection = None;
        if matches!(&ev, TermEvent::Key(k) if k.kind != KeyEventKind::Release)
            || matches!(ev, TermEvent::Paste(_))
        {
            selection = self.editor.take_selection();
        }
        if let TermEvent::Key(k) = &mut ev
            && !self.keymap.is_empty()
        {
            *k = self.keymap.translate(k);
        }
        // The Windows console repeats a held key as presses, so a press while esc is still
        // down is a repeat. Only where releases come at all: legacy terminals send none.
        if let TermEvent::Key(k) = &mut ev {
            if cfg!(windows) {
                altgr_as_text(k);
            }
            if k.kind == KeyEventKind::Release {
                self.reports_release = true;
            }
            if k.code == KeyCode::Esc && self.reports_release {
                if k.kind == KeyEventKind::Press && self.esc_down {
                    k.kind = KeyEventKind::Repeat;
                }
                self.esc_down = k.kind != KeyEventKind::Release;
            }
        }
        match ev {
            TermEvent::FocusGained => {
                self.reports_focus = true;
                self.seen();
                return;
            }
            TermEvent::FocusLost => {
                self.reports_focus = true;
                self.focused = false;
                return;
            }
            TermEvent::Key(_) | TermEvent::Mouse(_) | TermEvent::Paste(_) => self.seen(),
            _ => {}
        }
        if self.key_probe
            && let TermEvent::Key(k) = &ev
            && k.kind != KeyEventKind::Release
            && self.probe_key(k)
        {
            return;
        }
        // ctrl+v in a box that takes text (a list's search, a question, the side panel) pastes
        // the clipboard's text, like the terminal's own paste does.
        let ev = match ev {
            TermEvent::Key(k)
                if k.kind != KeyEventKind::Release
                    && k.code == KeyCode::Char('v')
                    && k.modifiers.contains(KeyModifiers::CONTROL)
                    && (self.picker.is_some()
                        || self.servers.is_some()
                        || self.btw.is_some()
                        || self.agent_view.is_some()
                        || self.asking.is_some()
                        || self.dashboard.is_some()) =>
            {
                match paste::clipboard_plain_text() {
                    Some(t) => TermEvent::Paste(t),
                    None => return,
                }
            }
            ev => ev,
        };
        if self.dashboard.is_some() {
            self.on_dashboard_input(ev);
            return;
        }
        if self.agent_view.is_some() {
            let outcome = match (&ev, self.agent_view.as_mut()) {
                (TermEvent::Key(k), Some(v)) => v.on_key(*k),
                (TermEvent::Paste(t), Some(v)) => {
                    v.paste(t);
                    crate::agentview::Outcome::Stay
                }
                _ => crate::agentview::Outcome::Stay,
            };
            self.agent_view_outcome(outcome);
            return;
        }
        if let Some(b) = self.btw.as_mut() {
            let outcome = match &ev {
                TermEvent::Key(k) => b.on_key(*k),
                TermEvent::Paste(t) => {
                    b.paste(t);
                    crate::btw::Outcome::Stay
                }
                _ => crate::btw::Outcome::Stay,
            };
            match outcome {
                crate::btw::Outcome::Stay => {}
                crate::btw::Outcome::Close => self.btw = None,
                crate::btw::Outcome::Ask {
                    id,
                    question,
                    thread,
                } => self.send(Control::Btw {
                    id,
                    question,
                    thread,
                }),
                crate::btw::Outcome::Use(text) => {
                    self.btw = None;
                    let quoted: String = text.lines().map(|l| format!("> {l}\n")).collect();
                    self.editor.insert_str(&quoted);
                }
            }
            return;
        }
        if let TermEvent::Key(k) = &ev
            && k.kind != KeyEventKind::Release
            && k.code == KeyCode::Char('\\')
            && k.modifiers.contains(KeyModifiers::CONTROL)
            && self.orch.is_some()
        {
            self.open_dashboard();
            return;
        }
        if let Some(rw) = &mut self.rewind {
            let outcome = match &ev {
                TermEvent::Key(k) => Some(rw.on_key(*k)),
                _ => None,
            };
            match outcome {
                Some(crate::rewind::Outcome::Close) => self.rewind = None,
                Some(crate::rewind::Outcome::Do(action)) => {
                    self.rewind = None;
                    self.do_rewind(action);
                }
                _ => {}
            }
            return;
        }
        if let Some(e) = &mut self.effort_panel {
            if let TermEvent::Key(k) = ev {
                match e.on_key(k) {
                    crate::effort::Outcome::Stay => {}
                    crate::effort::Outcome::Cancel => self.effort_panel = None,
                    crate::effort::Outcome::Apply { level, keep } => {
                        self.effort_panel = None;
                        self.send(Control::SetEffort {
                            level: level.to_string(),
                        });
                        if keep {
                            self.save_setting("effort", level);
                        }
                    }
                }
            }
            return;
        }
        if let Some(st) = &mut self.settings {
            if let TermEvent::Key(k) = ev {
                match st.on_key(k) {
                    crate::settings::Outcome::Stay => {}
                    crate::settings::Outcome::Close => {
                        // Apply what changed, now that the choosing is done, with no note for
                        // each (errors and the yolo warning still show).
                        let changes = st.changes();
                        self.settings = None;
                        self.quiet = true;
                        for c in changes {
                            if !c.command.is_empty() {
                                // The engine answers a few of these a moment later with a note
                                // of its own: hold those back too.
                                self.hush.push(c.command);
                                self.command(&format!("/{} {}", c.command, c.value));
                            }
                            if let Some(key) = c.config {
                                self.save_setting(key, &c.value);
                            }
                        }
                        self.quiet = false;
                    }
                }
            }
            return;
        }
        if let Some((kind, p)) = &mut self.picker {
            match ev {
                TermEvent::Key(k) if k.kind != KeyEventKind::Release => match p.on_key(k) {
                    crate::picker::Outcome::Stay => {}
                    crate::picker::Outcome::Close => self.picker = None,
                    crate::picker::Outcome::Choose(id) => {
                        let kind = *kind;
                        self.picker = None;
                        self.picked(kind, &id);
                    }
                },
                TermEvent::Paste(s) => p.paste(&s),
                _ => {}
            }
            return;
        }
        if let Some(p) = &mut self.servers {
            match ev {
                TermEvent::Key(k)
                    if k.kind != KeyEventKind::Release
                        && p.on_key(k) == crate::connectors::Outcome::Close =>
                {
                    self.servers = None;
                }
                TermEvent::Paste(s) => p.paste(&s),
                _ => {}
            }
            return;
        }
        if let Some(p) = &mut self.pager {
            if let TermEvent::Mouse(m) = ev {
                p.on_mouse(m);
                return;
            }
            if let TermEvent::Key(k) = ev
                && k.kind != KeyEventKind::Release
                && p.on_key(k)
            {
                if std::mem::take(&mut self.approval_pager) && p.saw_the_end() {
                    self.approval_viewed = true;
                }
                self.pager = None;
                // Closing it is a key too: y right after esc is still deliberate, but not typed
                // ahead into a box that was hidden.
                self.pending_key_at = None;
            }
            return;
        }
        if let Some(s) = &mut self.search {
            if let TermEvent::Key(k) = ev
                && k.kind != KeyEventKind::Release
            {
                match s.on_key(k) {
                    crate::search::Outcome::Stay => {}
                    crate::search::Outcome::Close => self.search = None,
                    crate::search::Outcome::Send(notes) => {
                        self.search = None;
                        self.submit_text(notes, false);
                    }
                }
            }
            return;
        }
        if let Some(r) = &mut self.review {
            if let TermEvent::Key(k) = ev
                && k.kind != KeyEventKind::Release
            {
                match r.on_key(k) {
                    Outcome::Stay => {}
                    Outcome::Close => self.review = None,
                    Outcome::Send(feedback) => {
                        self.review = None;
                        self.submit_text(feedback, false);
                    }
                }
            }
            return;
        }
        match ev {
            TermEvent::Key(k) if k.kind != KeyEventKind::Release => self.on_key(k, selection),
            TermEvent::Paste(s) if self.asking.is_some() => {
                if let Some(a) = &mut self.asking {
                    a.paste(&s);
                }
            }
            // Typing, as far as the approval box is concerned.
            TermEvent::Paste(_) if self.pending.is_some() => {
                self.pending_key_at = Some(Instant::now());
            }
            TermEvent::Paste(s) if self.pending.is_none() => {
                // Like any key, a paste between two escs keeps the prompt.
                self.esc_at = None;
                self.paste(s);
            }
            _ => return,
        }
        self.refresh_popup();
    }

    // ---------------------------------------------------------------- pasting and attachments

    fn paste(&mut self, s: String) {
        if s.trim().is_empty() && !s.contains(['\n', '\r']) {
            // Some terminals paste nothing when the clipboard holds only an image or files;
            // blank lines are text.
            self.paste_from_clipboard(false);
            return;
        }
        if let Some(paths) = paste::image_paths(&s) {
            for p in paths {
                self.attach_file(&p);
            }
            return;
        }
        let s = s.replace("\r\n", "\n").replace('\r', "\n");
        if !paste::should_fold(&s) {
            self.editor.insert_str(&s);
            return;
        }
        let lines = s.lines().count();
        let size = if lines > 1 {
            format!("+{lines} lines")
        } else {
            format!("{} chars", s.chars().count())
        };
        let token = format!("[Pasted text #{} {size}]", self.pastes.len() + 1);
        self.pastes.push((token.clone(), s));
        self.insert_token(&token);
    }

    /// ctrl+v: whatever the clipboard holds. Files copied in a file manager (images are attached,
    /// other files become `@path` mentions the model reads), then an image, then text. `asked`
    /// is false when a terminal's own paste brought nothing, so only files and images count.
    fn paste_from_clipboard(&mut self, asked: bool) {
        let files = paste::clipboard_files();
        if !files.is_empty() {
            for f in files.iter().take(20) {
                if lumo_core::images::is_image_path(f) {
                    self.attach_file(f);
                } else {
                    let p = f.to_string_lossy().replace('"', "");
                    self.insert_token(&format!("@\"{p}\"{}", if f.is_dir() { "/" } else { "" }));
                }
            }
            return;
        }
        match paste::clipboard_image() {
            Ok(Some(bytes)) => match images::store(&bytes) {
                Ok(r) => self.attach_image(r),
                Err(e) => self.error(&format!("clipboard image: {e:#}")),
            },
            Ok(None) if asked => match paste::clipboard_plain_text() {
                Some(text) => self.paste(text),
                None => self.note("the clipboard is empty"),
            },
            Ok(None) => {}
            // No clipboard tool: text can still come from the terminal's own paste.
            Err(e) if asked => match paste::clipboard_plain_text() {
                Some(text) => self.paste(text),
                None => self.error(&format!("{e:#}")),
            },
            Err(e) => self.error(&format!("{e:#}")),
        }
    }

    fn attach_file(&mut self, path: &std::path::Path) {
        match images::store_file(path) {
            Ok(r) => self.attach_image(r),
            Err(e) => self.error(&format!("{e:#}")),
        }
    }

    fn attach_image(&mut self, r: ImageRef) {
        let token = format!("[Image #{}]", self.images.len() + 1);
        self.images.push((token.clone(), r));
        self.insert_token(&token);
    }

    fn insert_token(&mut self, token: &str) {
        let before = &self.editor.text()[..self.editor.cursor()];
        let lead = if before.is_empty() || before.ends_with(char::is_whitespace) {
            ""
        } else {
            " "
        };
        self.editor.insert_str(&format!("{lead}{token} "));
    }

    fn placeholders(&self) -> impl Iterator<Item = &str> {
        self.images
            .iter()
            .map(|(t, _)| t.as_str())
            .chain(self.pastes.iter().map(|(t, _)| t.as_str()))
    }

    /// Backspace right after a placeholder removes the whole placeholder.
    fn backspace_placeholder(&mut self) -> bool {
        let cursor = self.editor.cursor();
        let before = &self.editor.text()[..cursor];
        let Some(len) = self
            .placeholders()
            .find(|t| before.ends_with(t))
            .map(str::len)
        else {
            return false;
        };
        self.editor.replace((cursor - len, cursor), "");
        true
    }

    /// The text to send, with pasted-text placeholders expanded (wrapped, see
    /// [`lumo_core::pasted`]), and the images whose
    /// placeholders are still in the message, in the order they appear.
    fn expand(&self, text: &str) -> (String, Vec<ImageRef>) {
        let mut found: Vec<(usize, &ImageRef)> = self
            .images
            .iter()
            .filter_map(|(t, r)| text.find(t.as_str()).map(|at| (at, r)))
            .collect();
        found.sort_by_key(|(at, _)| *at);
        let mut out = text.to_string();
        for (token, content) in &self.pastes {
            if out.contains(token.as_str()) {
                out = out.replace(token.as_str(), &lumo_core::pasted::wrap(content));
            }
        }
        (out, found.into_iter().map(|(_, r)| r.clone()).collect())
    }

    fn refresh_popup(&mut self) {
        let text = self.editor.text();
        let cursor = self.editor.cursor();
        if self.pending.is_some()
            || self.asking.is_some()
            || self
                .popup_dismissed
                .as_ref()
                .is_some_and(|(t, c)| t == text && *c == cursor)
        {
            self.popup = None;
            return;
        }
        self.popup_dismissed = None;
        let empty = FileIndex::default();
        let index = self.files.as_ref().map_or(&empty, |(_, i)| i);
        let mut extra = self.extra_items();
        extra.extend(self.template_items());
        let mut next = complete::popup(text, cursor, index, &extra)
            .or_else(|| self.model_popup(text, cursor))
            .or_else(|| self.args_popup(text, cursor));
        if let (Some(n), Some(old)) = (&mut next, &self.popup)
            && old.kind == n.kind
            && old.range.0 == n.range.0
            && let Some(label) = old.items.get(old.selected).map(|i| &i.label)
        {
            n.selected = n.items.iter().position(|i| &i.label == label).unwrap_or(0);
        }
        if let Some(n) = &mut next
            && n.kind == PopupKind::Command
        {
            n.items = self.with_current(std::mem::take(&mut n.items));
        }
        // A command typed out whole is the one selected, so `/mode` + Enter is `/mode` and not
        // `/model`, the row the selection had stayed on while typing. Owl addition.
        if let Some(n) = &mut next
            && n.kind == PopupKind::Command
            && let Some(typed) = text.get(n.range.0..n.range.1)
            && let Some(at) = (n.items.iter()).position(|i| i.insert.eq_ignore_ascii_case(typed))
        {
            n.selected = at;
        }
        self.popup = next;
    }

    /// Model names for `/model <name>`.
    fn model_popup(&self, text: &str, cursor: usize) -> Option<Popup> {
        const PREFIX: &str = "/model ";
        let start = PREFIX.len();
        if self.models.is_empty() || !text.starts_with(PREFIX) || cursor < start {
            return None;
        }
        let end = text[start..]
            .find(char::is_whitespace)
            .map_or(text.len(), |i| start + i);
        if cursor > end {
            return None;
        }
        let query = text[start..cursor].to_lowercase();
        let items: Vec<complete::Item> = self
            .models
            .iter()
            .filter(|m| {
                m.id.to_lowercase().contains(&query) || m.label().to_lowercase().contains(&query)
            })
            .map(|m| {
                let mut detail = vec![m.label().to_string()];
                if let Some(n) = m.context_length {
                    detail.push(format!("{} context", context_size(n)));
                }
                if m.replaced_by.is_some() {
                    detail.push("deprecated".into());
                }
                complete::Item {
                    label: m.id.clone(),
                    detail: detail.join(" · "),
                    insert: m.id.clone(),
                }
            })
            .collect();
        Some(Popup::new(items, (start, end), PopupKind::Command, text))
    }

    /// The words a command takes, for `/privacy <on|off>` and the like, listed as you type, with
    /// what each does. Owl addition, the same menu `/model` has.
    fn args_popup(&self, text: &str, cursor: usize) -> Option<Popup> {
        let (cmd, rest) = text.split_once(' ')?;
        let start = cmd.len() + 1;
        if cursor < start || rest.contains(char::is_whitespace) {
            return None;
        }
        let end = text.len();
        if cursor > end {
            return None;
        }
        let onoff = |now: bool, on: &str, off: &str| {
            vec![("on", on.to_string(), now), ("off", off.to_string(), !now)]
        };
        let info = self.info.as_ref();
        let modes = |now: &str| {
            Mode::ALL
                .map(|m| (m.as_str(), m.explain()))
                .map(|(m, d)| (m, d.to_string(), m == now))
                .to_vec()
        };
        let options: Vec<(&str, String, bool)> = match cmd {
            "/mode" | "/permissions" => modes(self.mode.as_str()),
            "/privacy" => {
                let mut v = onoff(
                    info.is_some_and(|i| i.privacy_guard),
                    "mask emails, cards, keys and names before sending",
                    "send text as it is",
                );
                v.push((
                    "report",
                    "what was hidden so far this session".to_string(),
                    false,
                ));
                v.push((
                    "download-model",
                    "get the names-and-places finder: English only, about 117 MB".to_string(),
                    false,
                ));
                v
            }
            "/terse" => onoff(
                info.is_some_and(|i| i.terse),
                "short replies, saves tokens",
                "full replies",
            ),
            "/details" => {
                let now = if self.details {
                    "full"
                } else if self.regular {
                    "regular"
                } else {
                    "compact"
                };
                [
                    (
                        "compact",
                        "a run of tool calls folds into one line; click it to open",
                    ),
                    ("regular", "one line for each tool call"),
                    ("full", "every tool call with its output"),
                ]
                .map(|(m, d)| (m, d.to_string(), m == now))
                .to_vec()
            }
            "/sign" => onoff(
                lumo_tools::co_author::enabled(),
                "end commits with a Co-authored-by line",
                "no credit line",
            ),
            "/sound" => onoff(
                self.sound.is_on(),
                "ambient music, key ticks and a chime",
                "silent",
            ),
            "/peers" => vec![
                (
                    "accept",
                    "messages from other sessions go to the model, in every mode".to_string(),
                    self.peers.inbound == crate::peers::Inbound::Accept,
                ),
                (
                    "hold",
                    "they wait for you".to_string(),
                    self.peers.inbound == crate::peers::Inbound::Hold,
                ),
                (
                    "refuse",
                    "they aren't taken".to_string(),
                    self.peers.inbound == crate::peers::Inbound::Refuse,
                ),
                (
                    "auto",
                    "go to the model, but wait in yolo mode".to_string(),
                    self.peers.inbound == crate::peers::Inbound::Auto,
                ),
            ],
            "/vet" => vec![("fix", "have the agent fix what it finds".to_string(), false)],
            "/pane" => {
                let mut v: Vec<(&str, String, bool)> = self
                    .mods
                    .panes()
                    .iter()
                    .map(|(n, t, _)| (n.as_str(), t.clone(), false))
                    .collect();
                if v.is_empty() {
                    return None;
                }
                v.push(("off", "close the side pane".to_string(), false));
                v
            }
            _ => match self.owl_arg_options(cmd) {
                Some(options) => options,
                None => return self.usage_hint(text, cmd, start, end),
            },
        };
        let query = text[start..cursor].to_lowercase();
        let options: Vec<_> = options
            .into_iter()
            .filter(|(name, ..)| name.contains(&query))
            .collect();
        if options.is_empty() {
            return None;
        }
        // Start on the one in force, so a quick enter changes nothing by accident.
        let now = options.iter().position(|o| o.2).unwrap_or(0);
        let items: Vec<complete::Item> = options
            .into_iter()
            .map(|(name, detail, current)| complete::Item {
                label: name.to_string(),
                detail: if current {
                    format!("{detail}  · now")
                } else {
                    detail
                },
                insert: name.to_string(),
            })
            .collect();
        let mut popup = Popup::new(items, (start, end), PopupKind::Command, text);
        popup.selected = now;
        Some(popup)
    }

    /// Keys the completion popup consumes. Returns false to let the editor handle the key.
    fn popup_key(&mut self, k: &KeyEvent) -> bool {
        let Some(p) = &mut self.popup else {
            return false;
        };
        let n = p.items.len();
        // Modified Enter (shift+enter newline, alt+enter queue) falls through to the editor.
        let plain = k.modifiers.is_empty()
            || (k.code == KeyCode::Tab && k.modifiers == KeyModifiers::SHIFT);
        match k.code {
            // ↑ ↓ pick from the menu, so alt+↑ ↓ is how the user reaches the prompt history while
            // it's open, without closing the menu first.
            KeyCode::Up if k.modifiers.contains(KeyModifiers::ALT) => {
                self.editor.history_prev();
            }
            KeyCode::Down if k.modifiers.contains(KeyModifiers::ALT) => {
                self.editor.history_next();
            }
            // A passive menu — the token matches one command exactly, or none — holds the slot but
            // takes no keys, so ↑ ↓ Tab and Enter go back to the editor. Esc is deliberately not
            // gated: with a menu on screen it must close the menu, never fall through and interrupt
            // a running turn.
            KeyCode::Up if p.takes_keys() => p.selected = (p.selected + n - 1) % n,
            KeyCode::Down if p.takes_keys() => p.selected = (p.selected + 1) % n,
            KeyCode::Char('p') if p.takes_keys() && k.modifiers == KeyModifiers::CONTROL => {
                p.selected = (p.selected + n - 1) % n
            }
            KeyCode::Char('n') if p.takes_keys() && k.modifiers == KeyModifiers::CONTROL => {
                p.selected = (p.selected + 1) % n
            }
            KeyCode::Esc => {
                self.popup_dismissed = Some((self.editor.text().to_string(), self.editor.cursor()));
                self.popup = None;
            }
            KeyCode::Tab | KeyCode::Enter if plain && p.takes_keys() => {
                let p = self.popup.take().expect("checked above");
                let item = &p.items[p.selected];
                let takes_args = complete::COMMANDS
                    .iter()
                    .any(|(name, args, _)| *name == item.insert && !args.is_empty())
                    || self
                        .extra_commands()
                        .iter()
                        .any(|c| c.name == item.insert && c.args.starts_with('<'))
                    || self
                        .template(&item.insert)
                        .is_some_and(|t| t.takes_arguments());
                match p.kind {
                    // Picking a word for a command (`/privacy on`) runs it, as `/model max` does.
                    PopupKind::Command
                        if k.code == KeyCode::Enter && (!takes_args || p.range.0 > 0) =>
                    {
                        self.editor.replace(p.range, &item.insert);
                        self.submit(false);
                        return true;
                    }
                    _ => {
                        let at_end = self.editor.text()[p.range.1..].starts_with(' ');
                        let dir = p.kind == PopupKind::File && item.insert.ends_with('/');
                        let suffix = if at_end || dir { "" } else { " " };
                        self.editor
                            .replace(p.range, &format!("{}{suffix}", item.insert));
                    }
                }
            }
            _ => return false,
        }
        true
    }

    /// `selection`: the prompt's selected bytes, which a plain backspace or delete takes out.
    fn on_key(&mut self, k: KeyEvent, selection: Option<(usize, usize)>) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        if k.code != KeyCode::Char('c') || !ctrl {
            self.ctrl_c_at = None;
        }
        if k.code != KeyCode::Esc {
            self.esc_at = None;
        }
        if matches!(
            k.code,
            KeyCode::Char(_) | KeyCode::Backspace | KeyCode::Enter
        ) && !ctrl
            && !alt
        {
            self.sound.cue(crate::sound::Cue::Tick);
        }

        if let Some(a) = &mut self.asking {
            match k.code {
                KeyCode::Char('c') if ctrl => self.send(Control::Interrupt),
                KeyCode::BackTab => self.send(Control::SetMode {
                    mode: self.mode.next(),
                }),
                _ => {
                    if let Some(c) = a.on_key(k) {
                        if let (Control::Answer { answers, .. }, Some((id, _, sent))) =
                            (&c, &mut self.asked)
                            && id == a.call_id()
                        {
                            *sent = Some(answers.clone());
                        }
                        self.asking = None;
                        self.send(c);
                    }
                }
            }
            return;
        }

        if let Some((call, _)) = &self.pending {
            let id = call.id.clone();
            // Owl: typing why the answer is no, for the model to read.
            if self.deny_note {
                match k.code {
                    KeyCode::Enter if !k.modifiers.contains(KeyModifiers::SHIFT) => {
                        let reason = self.editor.take();
                        self.deny_note = false;
                        let reason = reason.trim();
                        self.send(Control::Deny {
                            call_id: id,
                            reason: (!reason.is_empty()).then(|| reason.to_string()),
                        });
                    }
                    KeyCode::Esc => {
                        self.deny_note = false;
                        self.editor.clear();
                    }
                    KeyCode::Char('c') if ctrl => self.send(Control::Interrupt),
                    _ => {
                        self.editor.edit_key(&k);
                    }
                }
                return;
            }
            // Only a key pressed for this box answers it: not one typed for something else as it
            // appeared, nor one replayed from a paste. Saying no is never held back.
            let live = self.approval_keys_live() && !self.replayed_key;
            self.pending_key_at = Some(Instant::now());
            // Whether it fits, even if no frame was drawn since it came (the terminal's size
            // unknown: a small one).
            let (width, height) = self.size.unwrap_or((80, 24));
            if self.approval_content(width.max(20)).len() > Self::approval_budget(height) {
                self.approval_cut = true;
            }
            let seen = !self.approval_must_view();
            match k.code {
                KeyCode::Char('y') | KeyCode::Char('Y') if live && seen => {
                    self.send(Control::Approve {
                        call_id: id,
                        always: false,
                    })
                }
                KeyCode::Char('a') | KeyCode::Char('A') if live && seen => {
                    self.send(Control::Approve {
                        call_id: id,
                        always: true,
                    })
                }
                KeyCode::Char('v') | KeyCode::Char('V') if live => self.view_pending_call(),
                KeyCode::Char('t') | KeyCode::Char('T') if live && self.pending.is_some() => {
                    self.deny_note = true;
                    self.editor.clear();
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    self.send(Control::Deny {
                        call_id: id,
                        reason: None,
                    })
                }
                KeyCode::Char('c') if ctrl => self.send(Control::Interrupt),
                // A mode can approve the call (yolo), so it's held back as y is.
                KeyCode::BackTab if live => self.send(Control::SetMode {
                    mode: self.mode.next(),
                }),
                _ => {}
            }
            return;
        }

        if self.agent_list_key(&k) {
            return;
        }
        if self.popup_key(&k) {
            return;
        }
        if self.vim.key(&mut self.editor, &k) {
            return;
        }
        // Owl: `?` on an empty prompt opens the shortcuts (the help screen), as in Claude Code
        // and Codex.
        if k.code == KeyCode::Char('?')
            && !ctrl
            && !alt
            && !self.running
            && !self.shell_mode
            && self.editor.is_empty()
        {
            self.command("/help");
            return;
        }

        if let Some(range) = selection
            && matches!(k.code, KeyCode::Backspace | KeyCode::Delete)
            && !ctrl
            && !alt
            && !k.modifiers.contains(KeyModifiers::SUPER)
        {
            self.editor.remove(range);
            return;
        }

        match k.code {
            KeyCode::Char('c') if ctrl => {
                if !self.editor.is_empty() {
                    self.editor.clear();
                } else if self.running {
                    self.send(Control::Interrupt);
                } else if self
                    .ctrl_c_at
                    .is_some_and(|t| t.elapsed().as_millis() < 1500)
                {
                    self.exit = Some(crate::Exit::CtrlC);
                } else {
                    self.ctrl_c_at = Some(Instant::now());
                }
            }
            KeyCode::Char('d') if ctrl && self.editor.is_empty() => {
                self.exit = Some(crate::Exit::Quit)
            }
            KeyCode::Esc if self.running => self.send(Control::Interrupt),
            // Esc twice on an empty prompt, when nothing is running, opens /rewind.
            KeyCode::Esc
                if self.editor.is_empty()
                    && k.kind == KeyEventKind::Press
                    && self.rewind_ready() =>
            {
                if self.esc_armed() {
                    self.esc_at = None;
                    self.send(Control::RewindList);
                } else {
                    self.esc_at = Some(Instant::now());
                }
            }
            // Esc twice clears the prompt. It goes into the history, so ↑
            // brings back a prompt cleared by mistake. Only real presses count: an esc held down
            // through the end of a turn mustn't clear what was typed for the next.
            KeyCode::Esc if !self.editor.is_empty() && k.kind == KeyEventKind::Press => {
                if self.esc_armed() {
                    self.esc_at = None;
                    self.editor.discard();
                } else {
                    self.esc_at = Some(Instant::now());
                }
            }
            KeyCode::BackTab => self.send(Control::SetMode {
                mode: self.mode.next(),
            }),
            KeyCode::Char('g') if ctrl => self.request_edit(),
            KeyCode::Char('o') if ctrl => self.toggle_transcript(),
            KeyCode::Char('r') if ctrl => self.open_review(),
            KeyCode::Char('b') if ctrl => self.background_key(),
            KeyCode::Char('t') if ctrl => self.cycle_pane(),
            KeyCode::Char('l') if ctrl => {
                self.clear_screen = true;
                self.splash = None;
                self.splash_notes.clear();
            }
            KeyCode::Enter if shift => self.editor.insert('\n'),
            KeyCode::Enter if alt => self.submit(true),
            KeyCode::Enter => {
                if self.editor.text().ends_with('\\') {
                    self.editor.backspace();
                    self.editor.insert('\n');
                } else {
                    self.submit(false);
                }
            }
            KeyCode::Char('j') if ctrl => self.editor.insert('\n'),
            KeyCode::Char('v') if ctrl => self.paste_from_clipboard(true),
            // `!` on an empty prompt switches to shell mode, and backspace on
            // an empty one switches back.
            KeyCode::Char('!') if !ctrl && self.editor.is_empty() && !self.shell_mode => {
                self.shell_mode = true;
            }
            KeyCode::Backspace if self.shell_mode && self.editor.is_empty() => {
                self.shell_mode = false;
            }
            // A plain backspace right after a placeholder takes it out whole.
            KeyCode::Backspace
                if !alt
                    && !ctrl
                    && !k.modifiers.contains(KeyModifiers::SUPER)
                    && self.backspace_placeholder() => {}
            // alt+↑ ↓ is history wherever the cursor sits, and works with the menu open; plain
            // ↑ ↓ move between the prompt's rows as drawn first, and only then recall.
            // Owl: ↑ on an empty prompt while working takes back the newest waiting message.
            KeyCode::Up
                if !alt
                    && !ctrl
                    && self.running
                    && self.editor.is_empty()
                    && !self.queued.is_empty() =>
            {
                self.send(Control::Unqueue);
            }
            KeyCode::Up if alt => self.editor.history_prev(),
            KeyCode::Down if alt => self.editor.history_next(),
            KeyCode::Up
                if !self
                    .editor
                    .up_row(self.prompt_layout.0, self.prompt_layout.1) =>
            {
                self.editor.history_prev();
            }
            KeyCode::Down
                if !self
                    .editor
                    .down_row(self.prompt_layout.0, self.prompt_layout.1) =>
            {
                self.editor.history_next();
            }
            _ => {
                self.editor.edit_key(&k);
            }
        }
    }

    /// Open the transcript, the session with every tool call's output whole, at its end;
    /// ctrl+o there closes it again.
    fn toggle_transcript(&mut self) {
        if self.transcript.is_empty() {
            self.note("nothing in the transcript yet");
            return;
        }
        self.pager = Some(crate::pager::Pager::items_at_end(
            "Transcript".into(),
            self.transcript.clone(),
        ));
    }

    /// The spinner's phrase: the next in the list, from a point the session's id picks, so
    /// sessions don't all open with the same one. It moves on every `PHRASE_EVERY` in a turn,
    /// and each turn starts after the last phrase the one before showed.
    fn working_phrase(&self) -> &'static str {
        if self.mcp_connecting {
            return "Plugging in your tools";
        }
        let start = self.info.as_ref().map_or(0, |i| {
            (i.id.bytes()).fold(0usize, |h, b| h.wrapping_mul(31).wrapping_add(b as usize))
        });
        let at = start
            .wrapping_add(self.phrases)
            .wrapping_add(self.phrase_steps());
        theme::WORKING[at % theme::WORKING.len()]
    }

    /// What the agent is doing right now, from the tool calls in flight ("Reading src/auth.rs",
    /// "Running cargo test"), or `None` when none are: no extra model call, just the calls
    /// themselves. Owl addition.
    fn activity(&self) -> Option<String> {
        let (first, ..) = self.active.first()?;
        let what = sanitize(first.title.lines().next().unwrap_or(""));
        let what = what.trim();
        let verb = match first.name.as_str() {
            "filesystem__fs_read" => "Reading",
            "filesystem__fs_write" => "Writing",
            "filesystem__fs_edit" => "Editing",
            "filesystem__fs_search" => "Searching",
            "bash__run" | "user__shell" => "Running",
            "web__fetch" => "Fetching",
            "agent__explore" => "Exploring",
            _ => "",
        };
        let mut out = match (verb, what.is_empty()) {
            ("", _) => format!("Using {}", tool_label(&first.name)),
            (v, true) => v.to_string(),
            (v, false) => format!("{v} {what}"),
        };
        if out.chars().count() > 60 {
            out = out.chars().take(59).collect::<String>() + "…";
        }
        let more = self.active.len() - 1;
        if more > 0 {
            out.push_str(&format!(" and {more} more"));
        }
        Some(out)
    }

    /// How many times the phrase has moved on in this turn.
    fn phrase_steps(&self) -> usize {
        self.turn_started.map_or(0, |t| {
            (t.elapsed().as_secs() / PHRASE_EVERY.as_secs()) as usize
        })
    }

    fn submit(&mut self, queue: bool) {
        let text = self.editor.take();
        if text.trim().is_empty() {
            return;
        }
        // Shell mode (checked first: `/usr/bin/env` is a command there), or a pasted `!command`.
        let command = match text.strip_prefix('!') {
            _ if self.shell_mode => Some(text.as_str()),
            Some(c) => Some(c),
            None => None,
        };
        if let Some(command) = command {
            let command = command.trim().to_string();
            self.shell(&command, text.clone());
            return;
        }
        if complete::is_command_word(text.split_whitespace().next().unwrap_or("")) {
            self.command(text.trim());
            return;
        }
        self.submit_text(text, queue);
    }

    /// Shell mode: run `command` now, between turns; `typed` goes back in the editor otherwise.
    fn shell(&mut self, command: &str, typed: String) {
        if command.is_empty() {
            return;
        }
        if self.running {
            self.editor.set(&typed);
            self.note("a shell command runs between turns: wait for Owl, or press esc first");
            return;
        }
        self.shell_mode = false;
        self.running = true;
        self.turn_started = Some(Instant::now());
        self.send(Control::Shell {
            command: command.to_string(),
        });
    }

    /// What to show in the conversation for a prompt that a command wrote, if it is one.
    fn prompt_label(text: &str) -> Option<&'static str> {
        if text.starts_with("Below is a check of this Owl setup.") {
            Some("/vet fix: fix the problems the setup check found")
        } else if text.starts_with(GRILL_PROMPT_START) {
            Some("/grill-me: Owl asks questions until the task is clear")
        } else if text.starts_with(INIT_PROMPT_START) {
            Some("/init: write an AGENTS.md for this project")
        } else if text.starts_with("Review the pending changes in this project") {
            Some(if text.contains("security problems") {
                "/security-review: review the pending changes for security problems"
            } else {
                "/code-review: review the pending changes for bugs"
            })
        } else if text.starts_with(RECAP_PROMPT_START) {
            Some("/recap: recap this session")
        } else {
            None
        }
    }

    /// `/goal`'s prompt, and the prompt that sends the agent back to the goal, as the command
    /// and what is asked.
    fn goal_label(text: &str) -> Option<String> {
        if let Some(rest) = text.strip_prefix("Goal: ")
            && text.contains("Work toward this goal until it is done.")
        {
            let goal = rest.lines().next().unwrap_or("");
            return Some(format!("/goal {goal}"));
        }
        if text.starts_with("The goal is not met yet: ") {
            let why = text.lines().next().unwrap_or("");
            return Some(format!("goal review: {}", why.trim_start_matches("The ")));
        }
        None
    }

    fn submit_text(&mut self, text: String, queue: bool) {
        let (text, images) = self.expand(&text);
        if self.running {
            self.send(if queue {
                Control::Queue { text, images }
            } else {
                Control::Steer { text, images }
            });
        } else {
            self.running = true;
            self.turn_started = Some(Instant::now());
            self.send(Control::Send { text, images });
        }
    }

    /// Run a slash command. Whatever it prints is held and shown by one rule for every command:
    /// a few lines go into the conversation, more than `OUTPUT_ROWS` open in a scrolling panel
    /// (esc or q closes it), so no command can fill the screen with text.
    fn command(&mut self, cmd: &str) {
        if self.capture.is_some() {
            return self.run_command(cmd);
        }
        self.last_command = cmd.split_whitespace().next().unwrap_or("").to_string();
        self.last_bare = cmd.split_whitespace().count() <= 1;
        self.capture = Some(Vec::new());
        self.run_command(cmd);
        let lines = self.capture.take().unwrap_or_default();
        self.show_output(lines);
    }

    /// Output of a command: in the conversation if short, in the pager if long.
    fn show_output(&mut self, lines: Vec<Line<'static>>) {
        if lines.is_empty() {
            return;
        }
        // A report (`/status`, `/usage`, `/memory` and the like) or anything long opens as a panel
        // at the bottom that scrolls and closes with esc, and leaves the conversation alone.
        let report =
            self.last_bare && REPORTS.contains(&self.last_command.as_str()) && lines.len() > 1;
        if report || lines.len() > OUTPUT_ROWS {
            let title = if self.last_command.is_empty() {
                "Output".to_string()
            } else {
                self.last_command.clone()
            };
            let picker = crate::picker::Picker::text(&title, lines);
            self.picker = Some((owl::PickerKind::Info, picker));
        } else {
            self.commit(Kind::Other, lines);
        }
    }

    fn run_command(&mut self, cmd: &str) {
        let (name, arg) = cmd
            .split_once(' ')
            .map_or((cmd, ""), |(a, b)| (a, b.trim()));
        self.count_use(
            complete::ALIASES
                .iter()
                .find(|(a, _)| *a == name)
                .map_or(name, |(_, c)| c),
        );
        if self.owl_command(name, arg) {
            return;
        }
        match name {
            "/help" => {
                let keys = [
                    ("?", "on an empty prompt: this help"),
                    ("@path", "attach a file or directory (tab completes)"),
                    (
                        "!command",
                        "run a shell command yourself; the model sees its output and replies",
                    ),
                    (
                        "ctrl+v",
                        "paste what the clipboard holds: text, an image or copied files",
                    ),
                    ("drag an image in", "attach it (png, jpg, gif, webp)"),
                    (
                        "paste long text",
                        "folds into a [Pasted text #n] placeholder",
                    ),
                    ("enter", "send · while working: steer the current turn"),
                    (
                        "alt+enter",
                        "while working: queue a follow-up for after this turn",
                    ),
                    (
                        "↑ (empty prompt, working)",
                        "take back the newest waiting message to edit it",
                    ),
                    ("shift+enter, ctrl+j, \\⏎", "new line"),
                    (
                        "↑ ↓",
                        "move between the prompt's rows, then previous and next prompts",
                    ),
                    (
                        "shift+tab",
                        "cycle permission mode: ask → auto-edit → auto → plan → yolo",
                    ),
                    (
                        "esc",
                        "interrupt · deny a pending tool call · twice when idle to clear the prompt (↑ brings it back)",
                    ),
                    (
                        "ctrl+o",
                        "show or hide the transcript, with all tool output",
                    ),
                    ("ctrl+r", "review every change this session made"),
                    (
                        "ctrl+f",
                        "search the workspace, like /search (some terminals swallow it)",
                    ),
                    ("ctrl+t", "show the next plugin's side pane, or hide it"),
                    ("ctrl+l", "clear the screen"),
                    ("ctrl+c", "clear input · interrupt · twice to exit"),
                    ("ctrl+z", "suspend to the shell (fg resumes)"),
                ];
                // Three tabs, as in Claude Code's help: what you can press, the built-in commands, and
                // the ones plugins, skills and prompt templates add. Enter on a command runs it, or
                // types it in the prompt when it takes an argument.
                use crate::picker::Row;
                let mut rows: Vec<Row> = keys
                    .iter()
                    .map(|(k, v)| Row {
                        label: (*k).to_string(),
                        detail: (*v).to_string(),
                        group: 0,
                        ..Default::default()
                    })
                    .collect();
                let now = |name: &str| self.currently(name);
                let used = |name: &str| {
                    complete::ordered(&[])
                        .iter()
                        .position(|i| i.insert == name)
                        .unwrap_or(usize::MAX)
                };
                let mut builtin: Vec<&(&str, &str, &str)> = complete::COMMANDS.iter().collect();
                builtin.sort_by_key(|(n, ..)| used(n));
                rows.extend(builtin.into_iter().map(|(name, args, detail)| Row {
                    id: (*name).to_string(),
                    label: if args.chars().count() <= 14 && !args.is_empty() {
                        format!("{name} {args}")
                    } else {
                        (*name).to_string()
                    },
                    detail: match now(name) {
                        Some(n) => format!("{detail} (currently {})", sanitize(&n)),
                        None => (*detail).to_string(),
                    },
                    group: 1,
                    ..Default::default()
                }));
                let custom: Vec<complete::Item> = self
                    .extra_items()
                    .into_iter()
                    .chain(self.template_items())
                    .collect();
                rows.extend(custom.into_iter().map(|i| Row {
                    id: i.insert,
                    label: i.label,
                    detail: i.detail,
                    group: 2,
                    ..Default::default()
                }));
                let picker = crate::picker::Picker::new("Help", "choose", "", rows)
                    .with_tabs("Help", &["General", "Commands", "Custom commands"], 1)
                    .with_note("For more help: https://github.com/NemesisHubris/owl");
                self.picker = Some((owl::PickerKind::Help, picker));
            }
            "/usage" => self.show_usage(),
            "/autocompact" => self.autocompact(arg),
            "/compact" => {
                let instructions = (!arg.is_empty()).then(|| arg.to_string());
                self.send(Control::Compact { instructions });
            }
            "/review" => self.open_review(),
            "/search" => self.open_search(arg),
            "/image" if arg.is_empty() => self.paste_from_clipboard(true),
            "/image" => {
                let arg = arg.trim_matches(|c| c == '"' || c == '\'');
                let path = match arg.strip_prefix("~/") {
                    Some(rest) => {
                        std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default())
                            .join(rest)
                    }
                    None => self
                        .info
                        .as_ref()
                        .map_or_else(|| arg.into(), |i| i.root.join(arg)),
                };
                self.attach_file(&path);
            }
            "/mode" => {
                let mode = if arg.is_empty() {
                    Ok(self.mode.next())
                } else {
                    arg.parse::<Mode>()
                };
                match mode {
                    Ok(mode) => self.send(Control::SetMode { mode }),
                    Err(e) => self.error(&e),
                }
            }
            "/model" if arg.is_empty() => self.show_models(),
            "/model" if self.model_list_command(arg) => {}
            "/privacy" => {
                let now = self.info.as_ref().is_some_and(|i| i.privacy_guard);
                match arg {
                    "" => self.send(Control::SetPrivacy { on: !now }),
                    "on" => self.send(Control::SetPrivacy { on: true }),
                    "off" => self.send(Control::SetPrivacy { on: false }),
                    "report" => self.send(Control::PrivacyReport),
                    "download-model" => {
                        self.note("downloading the names-and-places model (about 117 MB)…");
                        self.privacy_deny("download-model");
                    }
                    a if a == "deny" || a.starts_with("deny ") => {
                        let rest = a.strip_prefix("deny").unwrap_or("").trim().to_string();
                        self.privacy_deny(&rest);
                    }
                    _ => self.error(
                        "use /privacy on, off, report, download-model, deny list|add|remove <word>, or /privacy to switch",
                    ),
                }
            }
            "/terse" => {
                let now = self.info.as_ref().is_some_and(|i| i.terse);
                match arg {
                    "" | "on" | "off" => {
                        let terse = if arg.is_empty() { !now } else { arg == "on" };
                        self.send(Control::SetTerse { terse });
                        self.save_setting("terse", if terse { "on" } else { "off" });
                    }
                    _ => self.error("use /terse on, /terse off, or /terse to switch"),
                }
            }
            "/model" => match self.models.iter().find(|m| m.answers_to(arg)) {
                Some(m) => {
                    let model = m.id.clone();
                    self.select_model(model);
                }
                None if self.models.is_empty() => self.select_model(arg.to_string()),
                None => {
                    let ids: Vec<&str> = self.models.iter().map(|m| m.id.as_str()).collect();
                    let msg = format!("no model “{arg}”; try one of {}", ids.join(", "));
                    self.error(&msg);
                }
            },
            "/verify" => self.verify(),
            "/fork" => {
                self.send(Control::Fork { rewind: None });
                // A name for the branch, if one was given: sent after it, so it names the new one.
                if !arg.is_empty() {
                    self.send(Control::Rename {
                        name: Some(arg.to_string()),
                    });
                }
            }
            "/side" => self.side_command(arg),
            "/effort" => self.effort_command(arg),
            "/statusline" => self.statusline_command(arg),
            "/vim" => self.vim_command(arg),
            "/import" => self.import_command(arg),
            "/cd" => self.cd_command(arg),
            "/sandbox" => self.sandbox_command(arg),
            "/trust" => self.trust_command(arg),
            "/add-dir" => match arg {
                "" => {
                    let dirs = lumo_tools::extra_dirs();
                    if dirs.is_empty() {
                        self.note("no extra folders; /add-dir <folder> lets the file tools use one besides the workspace");
                    } else {
                        let list: Vec<String> =
                            dirs.iter().map(|d| d.display().to_string()).collect();
                        self.note(format!("extra folders: {}", list.join(", ")));
                    }
                }
                dir => {
                    let path = match dir.strip_prefix("~/") {
                        Some(rest) => std::env::var_os("HOME")
                            .map_or_else(|| dir.into(), |h| std::path::PathBuf::from(h).join(rest)),
                        None => std::path::PathBuf::from(dir),
                    };
                    let path = if path.is_absolute() {
                        path
                    } else {
                        self.info
                            .as_ref()
                            .map_or(path.clone(), |i| i.root.join(&path))
                    };
                    match lumo_tools::add_dir(&path) {
                        Ok(real) => self.note(format!(
                            "added {}: the file tools can read and write there this session",
                            real.display()
                        )),
                        Err(e) => self.error(&format!("can't add it: {e}")),
                    }
                }
            },
            "/rewind" if arg.is_empty() => self.send(Control::RewindList),
            "/rewind" => match arg.parse::<usize>() {
                Ok(n) if n > 0 => self.send(Control::Fork { rewind: Some(n) }),
                _ => self
                    .error("usage: /rewind (pick a message) or /rewind <n> (n ≥ 1 messages back)"),
            },
            "/tree" => self.tree(),
            "/rename" if arg.is_empty() => match self.info.as_ref().and_then(|i| i.name.clone()) {
                Some(n) => self.note(format!("this session is named “{}”", sanitize(&n))),
                None => self.note("this session has no name; /rename <name> gives it one"),
            },
            "/peers" => self.peers_command(arg),
            "/rename" if arg == "-" => self.send(Control::Rename { name: None }),
            "/rename" => self.send(Control::Rename {
                name: Some(arg.to_string()),
            }),
            "/trace" => {
                if let Some(i) = &self.info {
                    let (n, s) = self.trace;
                    let msg = format!(
                        "session {} · {} entries · signed through {} · {}",
                        i.id,
                        n,
                        s.map_or("—".into(), |s| s.to_string()),
                        i.path.display()
                    );
                    self.note(msg);
                }
            }
            "/sessions" => {
                let root = self
                    .info
                    .as_ref()
                    .map(|i| i.root.clone())
                    .unwrap_or_default();
                let lines: Vec<Line<'static>> = lumo_core::session::list(&root)
                    .into_iter()
                    .take(15)
                    .map(|s| {
                        Line::from(vec![
                            Span::styled(format!("  {}  ", &s.id[..8]), theme::accent()),
                            Span::styled(format!("{:>4} entries  ", s.entries), theme::muted()),
                            Span::raw(sanitize(&s.title)),
                        ])
                    })
                    .collect();
                if lines.is_empty() {
                    self.note("no sessions yet");
                } else {
                    self.commit(Kind::Other, lines);
                    self.note("resume one with `lumo -r <id>`");
                }
            }
            "/clear" => {
                self.clear_screen = true;
                self.splash = None;
                self.splash_notes.clear();
            }
            "/exit" | "/quit" => self.exit = Some(crate::Exit::Quit),
            "/memory" if !arg.is_empty() => self.remember(arg),
            "/memory" => self.show_memory(),
            "/remember" if arg.is_empty() => self.error("usage: /remember <note>"),
            "/remember" => self.remember(arg),
            "/skills" => self.show_skills(),
            "/extensions" => self.show_extensions(),
            "/agents" => self.show_agents(),
            "/agent" => match arg {
                "" if self.agents.is_empty() => {
                    self.note("no agents running; /agents lists the ones you can use")
                }
                "" => self.open_agent(1),
                n => match n.parse::<usize>() {
                    Ok(n) => self.open_agent(n),
                    Err(_) => self.error("usage: /agent [number of the agent in the bar]"),
                },
            },
            "/plugins" => self.show_plugins(),
            "/hunt" if arg.is_empty() => self.show_hunt(),
            "/hunt" => self.submit_text(lumo_core::hunt::setup_prompt(arg), false),
            "/reload" => self.reload(),
            "/vet" if arg.is_empty() || arg == "fix" => self.vet(arg == "fix"),
            "/vet" => self.error("usage: /vet [fix]"),
            "/mcp" => self.open_servers(arg),
            "/details" => {
                let level = match arg {
                    "compact" | "off" => (false, false),
                    "regular" => (false, true),
                    "full" | "on" => (true, false),
                    // No word: the next level round.
                    "" => match (self.details, self.regular) {
                        (false, false) => (false, true),
                        (false, true) => (true, false),
                        _ => (false, false),
                    },
                    _ => return self.error("usage: /details [compact | regular | full]"),
                };
                (self.details, self.regular) = level;
                self.save_setting(
                    "details",
                    match level {
                        (true, _) => "full",
                        (_, true) => "regular",
                        _ => "compact",
                    },
                );
                self.folded_noted = true;
                self.note(match level {
                    (true, _) => "details full: every tool call shows its card and output",
                    (_, true) => "details regular: one line for each tool call; ctrl+o shows them whole",
                    _ => "details compact: tool calls fold into one line; click it or press ctrl+o to open",
                });
            }
            "/theme" => self.set_theme(arg),
            "/sign" => {
                let want = match arg {
                    "on" => true,
                    "off" => false,
                    "" => !lumo_tools::co_author::enabled(),
                    _ => return self.error("usage: /sign [on | off]"),
                };
                match lumo_tools::co_author::set(want) {
                    Ok(()) if want => self.note(format!(
                        "sign on: Owl's commits end with “{}”",
                        lumo_tools::co_author::TRAILER
                    )),
                    Ok(()) => self.note("sign off: Owl's commits don't credit Lumo"),
                    Err(e) => self.error(&format!("can't change /sign: {e}")),
                }
            }
            "/sound" => {
                let want = match arg {
                    "on" => true,
                    "off" => false,
                    "" => !self.sound.is_on(),
                    _ => return self.error("usage: /sound [on | off]"),
                };
                match self.sound.set(want) {
                    Ok(()) if want => {
                        self.note("sound on: ambient music, key ticks and a chime on ✓")
                    }
                    Ok(()) => self.note("sound off"),
                    Err(e) => self.error(&format!("can't turn sound on: {e}")),
                }
            }
            "/pane" => match arg {
                "" => self.cycle_pane(),
                "off" => {
                    self.mods.set_pane(None);
                    self.mods.set_state(self.mod_state());
                }
                name if self.mods.panes().iter().any(|(n, ..)| n == name) => {
                    self.mods.set_pane(Some(name.to_string()));
                    self.mods.set_state(self.mod_state());
                    if !self.fullscreen {
                        self.note("side panes show in full screen, not with --inline");
                    }
                }
                name => {
                    let have: Vec<&str> =
                        self.mods.panes().iter().map(|(n, ..)| n.as_str()).collect();
                    self.error(&match have.is_empty() {
                        true => "no plugin has a pane".to_string(),
                        false => format!("no pane `{name}`; there's {}", have.join(", ")),
                    });
                }
            },
            other => {
                if let Some(n) = other.strip_prefix('/')
                    && self.mods.run_command(n, arg, self.mod_state())
                {
                    return;
                }
                if let (Some(c), Some(done)) = (self.commands.as_ref(), self.commands_done.clone())
                    && c.run_streaming(other, arg, done)
                {
                    return;
                }
                if let Some(running) = self.commands.as_ref().and_then(|c| c.run(other, arg)) {
                    if let Some(done) = self.commands_done.clone() {
                        tokio::spawn(async move {
                            let _ = done.send(running.await);
                        });
                    }
                    return;
                }
                match self.template(other) {
                    Some(t) => {
                        let text = t.expand(arg);
                        self.submit_text(text, false);
                    }
                    None => self.error(&format!("unknown command {other}; try /help")),
                }
            }
        }
    }

    fn extra_items(&self) -> Vec<complete::Item> {
        let builtin = |n: &str| complete::COMMANDS.iter().any(|(c, ..)| *c == n);
        self.extra_commands()
            .iter()
            .map(|c| complete::Item {
                label: format!("{} {}", c.name, c.args).trim_end().to_string(),
                detail: c.help.to_string(),
                insert: c.name.to_string(),
            })
            .chain(
                self.mods
                    .commands()
                    .iter()
                    .filter(|c| !builtin(&format!("/{}", c.spec.name)))
                    .map(|c| complete::Item {
                        label: format!("/{} {}", c.spec.name, c.spec.args)
                            .trim_end()
                            .to_string(),
                        detail: match c.spec.description.as_str() {
                            "" => format!("from {}", c.plugin),
                            d => format!("{d} ({})", c.plugin),
                        },
                        insert: format!("/{}", c.spec.name),
                    }),
            )
            .collect()
    }

    /// Prompt templates that don't clash with a built-in command.
    fn templates(&self) -> impl Iterator<Item = &lumo_core::context::Template> {
        self.context
            .templates
            .iter()
            .filter(|t| !self.is_command(&format!("/{}", t.name)))
    }

    fn template(&self, command: &str) -> Option<&lumo_core::context::Template> {
        let name = command.strip_prefix('/')?;
        self.templates().find(|t| t.name == name)
    }

    fn template_items(&self) -> Vec<complete::Item> {
        self.templates()
            .map(|t| complete::Item {
                label: if t.takes_arguments() {
                    format!("/{} <args>", t.name)
                } else {
                    format!("/{}", t.name)
                },
                detail: format!("{} ({})", t.description, t.scope.label()),
                insert: format!("/{}", t.name),
            })
            .collect()
    }

    fn show_memory(&mut self) {
        use lumo_core::context::{Scope, memory_path};
        let Some(root) = self.info.as_ref().map(|i| i.root.clone()) else {
            return;
        };
        if self.context.memory_disabled {
            self.note(MEMORY_OFF);
            return;
        }
        let mut lines = Vec::new();
        for scope in [Scope::Project, Scope::User] {
            let path = memory_path(&root, scope);
            let shown = path
                .strip_prefix(&root)
                .unwrap_or(&path)
                .display()
                .to_string();
            // Project memory only if it's really in the workspace (a cloned repo can ship it
            // as a symlink to a file outside); the reason is shown instead.
            let text = match scope {
                Scope::Project => lumo_tools::memory::project_path(&root)
                    .and_then(|real| lumo_tools::read_inside(&root, &real))
                    .map(Option::unwrap_or_default)
                    .unwrap_or_else(|e| format!("(not shown: {e})")),
                _ => std::fs::read_to_string(&path).unwrap_or_default(),
            };
            lines.push(Line::from(vec![
                Span::styled(format!("{} memory ", scope.label()), theme::bold()),
                Span::styled(shown, theme::muted()),
            ]));
            if text.trim().is_empty() {
                lines.push(Line::styled("  (empty)", theme::muted()));
            }
            for l in text.lines().filter(|l| !l.trim().is_empty()) {
                lines.push(Line::raw(format!("  {}", sanitize(l))));
            }
        }
        self.commit(Kind::Other, lines);
        self.note(
            "Owl adds to these with memory__remember; /remember <note> adds one yourself.              Both files are plain Markdown, so edit them freely. Changes apply from the next session.",
        );
    }

    fn remember(&mut self, note: &str) {
        let Some(root) = self.info.as_ref().map(|i| i.root.clone()) else {
            return;
        };
        if self.context.memory_disabled {
            self.error(MEMORY_OFF);
            return;
        }
        let saved = lumo_tools::memory::project_path(&root).and_then(|path| {
            lumo_tools::memory::append(&path, note, false).map_err(|e| e.to_string())
        });
        match saved {
            Ok(_) => {
                self.context = lumo_core::context::discover(&root);
                self.note(format!(
                    "saved to {} · Owl reads it at the start of every session",
                    lumo_tools::memory::PROJECT_MEMORY
                ));
            }
            Err(e) => self.error(&format!("couldn't save: {e}")),
        }
    }

    /// Skills and prompt templates grouped by where they come from, one row each: the name and
    /// the first sentence of its description, cut to the terminal.
    fn show_skills(&mut self) {
        let width = self.size.map_or(80, |(w, _)| w).max(40);
        let entries: Vec<(String, String, Scope)> = self
            .context
            .skills
            .iter()
            .map(|s| (s.info.name.clone(), s.info.description.clone(), s.scope))
            .collect();
        let templates: Vec<(String, String, Scope)> = self
            .templates()
            .map(|t| (format!("/{}", t.name), t.description.clone(), t.scope))
            .collect();
        let name_w = entries
            .iter()
            .chain(&templates)
            .map(|(n, _, _)| unicode_width::UnicodeWidthStr::width(n.as_str()))
            .max()
            .unwrap_or(0)
            .min(28);
        let row = |name: &str, desc: &str| {
            let name = truncate(Line::raw(name.to_string()), name_w);
            let pad = name_w - line_width(&name);
            let mut spans: Vec<Span<'static>> = vec![Span::raw("  ")];
            spans.extend(name.spans.into_iter().map(|s| s.style(theme::accent())));
            spans.push(Span::raw(" ".repeat(pad + 2)));
            spans.push(Span::styled(
                first_sentence(&sanitize(desc)),
                theme::muted(),
            ));
            truncate(Line::from(spans), width)
        };
        let group = |lines: &mut Vec<Line<'static>>,
                     noun: &str,
                     dir: &str,
                     items: &[(String, String, Scope)]| {
            for scope in [Scope::Project, Scope::User, Scope::Builtin] {
                let here: Vec<_> = items.iter().filter(|(_, _, s)| *s == scope).collect();
                if here.is_empty() {
                    continue;
                }
                let (title, place) = match scope {
                    Scope::Project => ("Project", format!(".lumo/{dir}")),
                    Scope::User => ("User", format!("~/.lumo/{dir}")),
                    Scope::Builtin => ("Built-in", "ships with Owl".to_string()),
                };
                lines.push(Line::from(vec![
                    Span::styled(format!("{title} {noun}"), theme::bold()),
                    Span::styled(format!("  {place} · {}", here.len()), theme::muted()),
                ]));
                lines.extend(here.iter().map(|(n, d, _)| row(n, d)));
                lines.push(Line::default());
            }
        };

        let none = |title: &str, hint: &str| {
            Line::from(vec![
                Span::styled(title.to_string(), theme::bold()),
                Span::styled(format!("  none · {hint}"), theme::muted()),
            ])
        };
        let mut lines = Vec::new();
        if entries.iter().all(|(_, _, s)| *s == Scope::Builtin) {
            lines.push(none("Skills", "add .lumo/skills/<name>/SKILL.md"));
            lines.push(Line::default());
        }
        group(&mut lines, "skills", "skills", &entries);
        if templates.is_empty() {
            lines.push(none("Prompt templates", "add .lumo/prompts/<name>.md"));
        }
        group(&mut lines, "prompt templates", "prompts", &templates);
        while lines.last().is_some_and(|l| l.spans.is_empty()) {
            lines.pop();
        }
        self.commit(Kind::Other, lines);
    }

    /// The hunt's status: whether it runs, each source's last poll, and what's open. Without a
    /// hunt.json, how to set one up.
    fn show_hunt(&mut self) {
        use lumo_core::hunt::{self, Config, Severity, State, Status};
        let Some(root) = self.info.as_ref().map(|i| i.root.clone()) else {
            return;
        };
        let path = root.join(hunt::FILE);
        let warn = Style::default().fg(theme::warn());
        let mut lines = Vec::new();

        if !path.is_file() {
            lines.push(Line::from(vec![
                Span::styled("Hunt", theme::bold()),
                Span::styled("  not set up here", theme::muted()),
            ]));
            lines.push(Line::raw(
                "  A hunt watches your error tracker, logs and tickets through MCP, and alerts \
                 you when something breaks.",
            ));
            let servers: Vec<String> = (self.context.mcp.iter())
                .map(|s| match hunt::looks_like(&s.name) {
                    Some(kind) => format!("{} ({kind})", s.name),
                    None => s.name.clone(),
                })
                .collect();
            if servers.is_empty() {
                lines.push(Line::styled(
                    "  You have no MCP servers yet; add your error tracker's first (`owl mcp`).",
                    warn,
                ));
            } else {
                lines.push(Line::from(vec![
                    Span::styled("  Your MCP servers  ", theme::muted()),
                    Span::raw(sanitize(&servers.join(", "))),
                ]));
            }
            lines.push(Line::from(vec![
                Span::raw("  Run "),
                Span::styled("lumo hunt", theme::accent()),
                Span::raw(" in a shell to set it up on a page, or "),
                Span::styled("/hunt <what to watch>", theme::accent()),
                Span::raw(" to have me do it."),
            ]));
            self.commit(Kind::Other, lines);
            return;
        }

        let now = lumo_core::now_ms();
        let ago = |at: u64| lumo_core::human_age(now.saturating_sub(at) / 1000);
        let clip = |s: &str, n: usize| {
            let s = sanitize(s);
            match s.char_indices().nth(n) {
                Some((i, _)) => format!("{}…", &s[..i]),
                None => s,
            }
        };

        let mut head = vec![Span::styled("Hunt", theme::bold())];
        match hunt::running(&root) {
            Some(pid) => {
                head.push(Span::styled(
                    "  ● hunting",
                    Style::default().fg(theme::ok()),
                ));
                head.push(Span::styled(format!(" (pid {pid})"), theme::muted()));
            }
            None => {
                head.push(Span::styled("  ○ stopped", theme::muted()));
                head.push(Span::styled(
                    " · `owl hunt start` runs it in the background",
                    theme::muted(),
                ));
            }
        }
        lines.push(Line::from(head));

        let state = State::load(&root);
        match Config::load(&root, &|_| Some("unset".into())) {
            Err(e) => lines.push(Line::styled(format!("  ! {}", sanitize(&e)), warn)),
            Ok(cfg) => {
                let width = (cfg.sources.iter())
                    .map(|s| s.name.chars().count())
                    .max()
                    .unwrap_or(0)
                    .min(28);
                for s in &cfg.sources {
                    let polled = state.polled.get(&s.name);
                    let (dot, color) = match polled {
                        Some(p) if p.failures > 0 => ("●", theme::err()),
                        Some(_) => ("●", theme::ok()),
                        None => ("○", theme::muted_fg()),
                    };
                    let every = cfg
                        .interval_ms(s)
                        .map_or(String::new(), |ms| match ms / 60_000 {
                            m if m >= 60 && m % 60 == 0 => format!("every {}h", m / 60),
                            m => format!("every {m}m"),
                        });
                    let when = match polled {
                        Some(p) if p.failures > 0 => {
                            format!("{} failed poll(s) in a row", p.failures)
                        }
                        Some(p) => format!("polled {}", ago(p.at)),
                        None => "not polled yet".into(),
                    };
                    lines.push(Line::from(vec![
                        Span::styled(format!("  {dot} "), Style::default().fg(color)),
                        Span::styled(format!("{:<width$}", clip(&s.name, width)), theme::accent()),
                        Span::styled(
                            format!("  {} · {} · {every} · ", s.server, s.tool),
                            theme::muted(),
                        ),
                        Span::raw(when),
                    ]));
                }
                if !lumo_core::trust::is_trusted(&path) {
                    lines.push(Line::styled(
                        "  ! hunt.json isn't trusted yet, so it won't run: review it, then \
                         `owl trust`",
                        warn,
                    ));
                }
            }
        }

        let mut open: Vec<_> = (state.incidents.iter())
            .filter(|i| i.status == Status::Open)
            .collect();
        open.sort_by_key(|i| {
            (
                std::cmp::Reverse(i.severity),
                std::cmp::Reverse(i.last_seen),
            )
        });
        lines.push(Line::raw(""));
        if open.is_empty() {
            lines.push(Line::styled("  Nothing open. All quiet.", theme::muted()));
        } else {
            lines.push(Line::styled(
                format!("  Open ({})", open.len()),
                theme::bold(),
            ));
        }
        const SHOWN: usize = 8;
        for i in open.iter().take(SHOWN) {
            let color = match i.severity {
                Severity::Critical => theme::err(),
                Severity::Warning => theme::warn(),
                Severity::Info => theme::muted_fg(),
            };
            lines.push(Line::from(vec![
                Span::styled(
                    format!("  {:<8} ", i.severity.label().to_uppercase()),
                    Style::default().fg(color).add_modifier(Modifier::BOLD),
                ),
                Span::raw(clip(&i.title, 70)),
            ]));
            lines.push(Line::styled(
                format!(
                    "           {} · seen {}×, last {}",
                    clip(&i.key, 60),
                    i.seen,
                    ago(i.last_seen)
                ),
                theme::muted(),
            ));
            if let Some(f) = &i.fix {
                let about =
                    f.mr.as_deref()
                        .unwrap_or(f.note.lines().next().unwrap_or(""));
                let color = match f.status {
                    hunt::FixStatus::Failed => theme::err(),
                    hunt::FixStatus::Declined => theme::muted_fg(),
                    _ => theme::ok(),
                };
                lines.push(Line::from(vec![
                    Span::styled(
                        format!("           {} ", f.status.label()),
                        Style::default().fg(color),
                    ),
                    Span::styled(clip(about, 70), theme::muted()),
                ]));
            }
        }
        if open.len() > SHOWN {
            lines.push(Line::styled(
                format!("  and {} more", open.len() - SHOWN),
                theme::muted(),
            ));
        }

        lines.push(Line::raw(""));
        let mut foot = vec![Span::styled("  ", theme::muted())];
        match hunt::page_url(&root) {
            Some(url) => {
                foot.push(Span::styled("Page ", theme::muted()));
                foot.push(Span::styled(url, theme::accent()));
                foot.push(Span::styled(" · ", theme::muted()));
            }
            None => foot.push(Span::styled(
                "`owl hunt page` opens the page · ",
                theme::muted(),
            )),
        }
        foot.push(Span::styled(
            "/hunt <what to change> has me change it",
            theme::muted(),
        ));
        lines.push(Line::from(foot));
        self.commit(Kind::Other, lines);
    }

    fn show_plugins(&mut self) {
        let mut lines = vec![Line::styled("Plugins", theme::bold())];
        for p in &self.context.plugins {
            let version = p
                .version
                .as_deref()
                .map_or(String::new(), |v| format!(" {v}"));
            lines.push(Line::from(vec![
                Span::styled(format!("  {}{version}", p.name), theme::accent()),
                Span::styled(
                    format!("  {} · {}", p.scope.label(), p.dir.display()),
                    theme::muted(),
                ),
            ]));
            if !p.description.is_empty() {
                lines.push(Line::raw(format!("    {}", sanitize(&p.description))));
            }
            for (label, items) in [
                ("MCP", p.mcp.clone()),
                ("hooks", p.hooks.iter().map(|h| h.to_string()).collect()),
                ("tools", p.tools.clone()),
                ("skills", p.skills.clone()),
                (
                    "prompts",
                    p.prompts.iter().map(|t| format!("/{t}")).collect(),
                ),
                (
                    "ui",
                    [
                        ("status line", p.ui.status.is_some()),
                        ("band", p.ui.band.is_some()),
                        ("pane (ctrl+t)", p.ui.pane.is_some()),
                    ]
                    .into_iter()
                    .filter(|(_, on)| *on)
                    .map(|(w, _)| w.to_string())
                    .chain(p.ui.commands.iter().map(|c| format!("/{}", c.name)))
                    .collect(),
                ),
            ] {
                if !items.is_empty() {
                    lines.push(Line::from(vec![
                        Span::styled(format!("    {label:<8} "), theme::muted()),
                        Span::raw(sanitize(&items.join(", "))),
                    ]));
                }
            }
        }
        if self.context.plugins.is_empty() {
            lines.push(Line::styled(
                "  none · add one with `owl plugin add <github:owner/repo | folder>`",
                theme::muted(),
            ));
        }
        for w in self
            .context
            .warnings
            .iter()
            .filter(|w| w.contains("plugin"))
        {
            lines.push(Line::styled(
                format!("  ! {w}"),
                Style::default().fg(theme::warn()),
            ));
        }
        self.commit(Kind::Other, lines);
    }

    fn agent_status(&mut self, call: String, status: lumo_core::AgentStatus) {
        let running = status.state == lumo_core::AgentState::Running;
        match self
            .agents
            .iter_mut()
            .find(|r| r.call == call && r.status.index == status.index)
        {
            Some(row) => {
                row.ended = (!running).then(|| row.ended.unwrap_or_else(Instant::now));
                row.status = status;
                self.refresh_agent_view();
            }
            None => self.agents.push(AgentRow {
                call,
                ended: (!running).then(Instant::now),
                started: Instant::now(),
                status,
            }),
        }
    }

    /// Rows that have been finished long enough leave the bar.
    fn expire_agents(&mut self) {
        self.agents.retain(|r| {
            r.ended.is_none_or(|t| {
                t.elapsed()
                    < match r.status.state {
                        lumo_core::AgentState::Done => DONE_FOR,
                        _ => FAILED_FOR,
                    }
            })
        });
    }

    /// The task list the model keeps, above the prompt: a title with the count, then each step
    /// (done, in progress, waiting). Long lists show the steps around the one in progress.
    fn todo_rows(&self, width: usize) -> Vec<Line<'static>> {
        use lumo_core::todo::{Status, progress};
        if self.todos.is_empty() {
            return Vec::new();
        }
        const SHOWN: usize = 8;
        let mut rows = vec![Line::from(vec![
            Span::styled("  Tasks", theme::bold()),
            Span::styled(format!(" · {}", progress(&self.todos)), theme::muted()),
        ])];
        let at = self
            .todos
            .iter()
            .position(|t| t.status == Status::InProgress)
            .or_else(|| self.todos.iter().position(|t| t.status == Status::Pending))
            .unwrap_or(0);
        let from = at
            .saturating_sub(2)
            .min(self.todos.len().saturating_sub(SHOWN));
        let to = (from + SHOWN).min(self.todos.len());
        if from > 0 {
            rows.push(Line::styled(
                format!("    … {from} earlier"),
                theme::muted(),
            ));
        }
        for t in &self.todos[from..to] {
            let (mark, style) = match t.status {
                Status::Completed => ("☒", theme::muted().add_modifier(Modifier::CROSSED_OUT)),
                Status::InProgress => ("◼", theme::bold().fg(theme::ACCENT)),
                Status::Pending => ("☐", Style::default()),
            };
            rows.push(truncate(
                Line::from(vec![
                    Span::styled(format!("    {mark} "), style),
                    Span::styled(sanitize(&t.content), style),
                ]),
                width,
            ));
        }
        if to < self.todos.len() {
            rows.push(Line::styled(
                format!("    … {} more", self.todos.len() - to),
                theme::muted(),
            ));
        }
        rows
    }

    /// The agent list under the prompt, as Claude Code draws it: a hint, `main`, then one row
    /// for each agent running or lately finished with its task, time and tokens. `viewing` is
    /// the agent whose own view is open (0-based), `None` for the main conversation. The index
    /// with each row is its place in the list (0 is main), for a click.
    fn agent_list(
        &self,
        width: usize,
        viewing: Option<usize>,
    ) -> Vec<(Option<usize>, Line<'static>)> {
        use lumo_core::AgentState::*;
        if self.agents.is_empty() {
            return Vec::new();
        }
        let cursor = self.agent_cursor;
        let hint = if viewing.is_some() {
            "  ↑/↓ to select · enter to view · ctrl+s stops it · ctrl+x closes it · pgup/pgdn scroll · esc back"
        } else if cursor.is_some() {
            "  ↑/↓ to select · enter to view · x to stop · esc to leave the list"
        } else {
            "  ↓ to manage agents · or click one"
        };
        let mut rows = vec![(None, Line::styled(hint, theme::muted()))];
        let pointer = |on: bool| {
            Span::styled(
                if on { "❯ " } else { "  " },
                theme::accent().add_modifier(Modifier::BOLD),
            )
        };
        let marker = |here: bool| if here { "●" } else { "○" };
        let selected = |on: bool| {
            if on {
                theme::bold().fg(theme::ACCENT)
            } else {
                Style::default()
            }
        };
        rows.push((
            Some(0),
            Line::from(vec![
                pointer(cursor == Some(0)),
                Span::styled(
                    format!("{} main", marker(viewing.is_none())),
                    selected(cursor == Some(0) || (cursor.is_none() && viewing.is_none())),
                ),
            ]),
        ));
        for (i, r) in self.agents.iter().take(BAR_ROWS).enumerate() {
            let s = &r.status;
            let secs = r
                .ended
                .unwrap_or_else(Instant::now)
                .duration_since(r.started)
                .as_secs();
            let time = lumo_tools::human_elapsed(secs);
            let (word, state_style) = match s.state {
                Running => (String::new(), Style::default()),
                Done => ("done · ".to_string(), Style::default().fg(theme::ok())),
                Failed => ("failed · ".to_string(), Style::default().fg(theme::err())),
                Stopped => ("stopped · ".to_string(), theme::muted()),
            };
            let right = format!("{word}{time} · ↓ {} tokens", tokens(s.tokens));
            let on = cursor == Some(i + 1);
            let head = format!("{} {}  ", marker(viewing == Some(i)), s.name);
            let room = width.saturating_sub(head.chars().count() + right.chars().count() + 4);
            let mut task = sanitize(&s.task);
            if s.state == Running && !s.last.is_empty() && task.chars().count() + 4 < room {
                task = format!("{task}  ↳ {}", sanitize(&s.last));
            }
            let task: String = task.chars().take(room.max(8)).collect();
            let pad = width
                .saturating_sub(
                    2 + head.chars().count() + task.chars().count() + right.chars().count() + 2,
                )
                .max(1);
            rows.push((
                Some(i + 1),
                Line::from(vec![
                    pointer(on),
                    Span::styled(head, selected(on || viewing == Some(i))),
                    Span::styled(task, if on { selected(true) } else { Style::default() }),
                    Span::raw(" ".repeat(pad)),
                    Span::styled(
                        right,
                        if s.state == Running {
                            theme::muted()
                        } else {
                            state_style
                        },
                    ),
                ]),
            ));
        }
        let more = self.agents.len().saturating_sub(BAR_ROWS);
        if more > 0 {
            rows.push((
                None,
                Line::styled(format!("    +{more} more · /agent N"), theme::muted()),
            ));
        }
        rows
    }

    /// Keys for the agent list under the prompt. ↓ on an empty prompt gives it the keys; then
    /// ↑ ↓ move, enter opens the agent (or stays on main), `x` stops it, esc or any other key
    /// gives the keys back. `true` if the key was taken.
    fn agent_list_key(&mut self, k: &KeyEvent) -> bool {
        if self.agents.is_empty() {
            self.agent_cursor = None;
            return false;
        }
        let plain = k.modifiers.is_empty() || k.modifiers == KeyModifiers::SHIFT;
        let rows = self.agents.len().min(BAR_ROWS);
        let Some(c) = self.agent_cursor else {
            if k.code == KeyCode::Down
                && plain
                && self.editor.text().is_empty()
                && self.popup.is_none()
                && self.pending.is_none()
                && self.asking.is_none()
            {
                self.agent_cursor = Some(0);
                return true;
            }
            return false;
        };
        match k.code {
            KeyCode::Up if plain => self.agent_cursor = Some(c.saturating_sub(1)),
            KeyCode::Down if plain => self.agent_cursor = Some((c + 1).min(rows)),
            KeyCode::Enter if plain => {
                self.agent_cursor = None;
                if c > 0 {
                    self.open_agent(c);
                }
            }
            KeyCode::Char('x') if plain && c > 0 => {
                let session = self
                    .agents
                    .get(c - 1)
                    .and_then(|r| r.status.session.clone());
                let running = self
                    .agents
                    .get(c - 1)
                    .is_some_and(|r| r.status.state == lumo_core::AgentState::Running);
                if running && session.as_deref().is_some_and(lumo_core::subagent::stop) {
                    self.note("stopping the agent…");
                }
            }
            KeyCode::Esc => self.agent_cursor = None,
            _ => {
                // Anything else is typing for the prompt.
                self.agent_cursor = None;
                return false;
            }
        }
        true
    }

    /// Show what agent `n` of the bar did, from its own trace.
    pub fn open_agent(&mut self, n: usize) {
        if self.info.is_none() {
            return self.note("/agent works once the session has started");
        }
        let Some(row) = n.checked_sub(1).and_then(|i| self.agents.get(i)) else {
            return self.error(&format!("no agent {n} in the bar"));
        };
        let (call, index) = (row.call.clone(), row.status.index);
        let lines = self.agent_lines(n - 1);
        self.agent_view = Some(crate::agentview::AgentView::new(call, index, lines));
        self.agent_cursor = Some(n);
    }

    /// What agent `i` of the bar did, from its own trace, as lines.
    fn agent_lines(&self, i: usize) -> Vec<Line<'static>> {
        let Some(root) = self.info.as_ref().map(|i| i.root.clone()) else {
            return vec![];
        };
        let Some(row) = self.agents.get(i) else {
            return vec![];
        };
        let at = row.status.root.as_deref().map(std::path::PathBuf::from);
        let text = row
            .status
            .session
            .as_deref()
            .and_then(|id| lumo_core::subagent::transcript(at.as_deref().unwrap_or(&root), id))
            .unwrap_or_else(|| "It has not started yet.".to_string());
        text.lines().map(|l| Line::raw(sanitize(l))).collect()
    }

    /// The open agent panel shows what its agent has done by now.
    fn refresh_agent_view(&mut self) {
        let Some(v) = &self.agent_view else {
            return;
        };
        let Some(i) = self
            .agents
            .iter()
            .position(|r| r.call == v.call && r.status.index == v.index)
        else {
            return;
        };
        let lines = self.agent_lines(i);
        if let Some(v) = self.agent_view.as_mut() {
            v.set_lines(lines);
        }
    }

    /// What was done in the agent panel.
    fn agent_view_outcome(&mut self, outcome: crate::agentview::Outcome) {
        use crate::agentview::Outcome as O;
        let Some(v) = &self.agent_view else {
            return;
        };
        let found = self
            .agents
            .iter()
            .position(|r| r.call == v.call && r.status.index == v.index);
        let Some(i) = found else {
            self.agent_view = None;
            self.agent_cursor = None;
            return;
        };
        let (session, running, name, task) = {
            let s = &self.agents[i].status;
            (
                s.session.clone(),
                s.state == lumo_core::AgentState::Running,
                s.name.clone(),
                s.task.clone(),
            )
        };
        match outcome {
            O::Stay => {}
            O::Back => {
                self.agent_view = None;
                self.agent_cursor = None;
            }
            O::Move(by) => {
                let rows = self.agents.len().min(BAR_ROWS);
                let at = self.agent_cursor.unwrap_or(i + 1) as isize + by;
                self.agent_cursor = Some(at.clamp(0, rows as isize) as usize);
            }
            O::Pick => match self.agent_cursor {
                Some(0) => {
                    self.agent_view = None;
                    self.agent_cursor = None;
                }
                Some(n) if n != i + 1 => self.open_agent(n),
                _ => {}
            },
            O::Stop => {
                let done = running && session.as_deref().is_some_and(lumo_core::subagent::stop);
                if let Some(v) = self.agent_view.as_mut() {
                    v.set_note(if done {
                        "stopping it…"
                    } else {
                        "it is not running"
                    });
                }
            }
            O::Close => {
                if running && let Some(id) = session.as_deref() {
                    lumo_core::subagent::stop(id);
                }
                self.agents.remove(i);
                self.agent_view = None;
                self.agent_cursor = None;
            }
            O::Say(text) => {
                let sent = running
                    && session
                        .as_deref()
                        .is_some_and(|id| lumo_core::subagent::tell(id, &text));
                if sent {
                    if let Some(v) = self.agent_view.as_mut() {
                        v.set_note("sent to the agent; it reads it before it answers");
                    }
                    self.refresh_agent_view();
                } else {
                    // Finished: the main agent takes the question, with what the agent was for.
                    self.agent_view = None;
                    self.agent_cursor = None;
                    self.submit_text(
                        format!(
                            "About the {name} agent that was asked \"{task}\" (it has finished; \
                             its report is in this conversation): {text}"
                        ),
                        false,
                    );
                }
            }
        }
    }

    /// `/agents`: the agent files in reach, where each comes from, and what each may do in
    /// this session's mode.
    fn show_agents(&mut self) {
        let Some(root) = self.info.as_ref().map(|i| i.root.clone()) else {
            return self.note("/agents works once the session has started");
        };
        let found = lumo_core::agents::discover(&root);
        let mode = self.mode.as_str();
        let child = lumo_core::agents::child_mode(mode, true);
        let mut lines = vec![
            Line::styled("Agents", theme::bold()),
            Line::styled(
                format!(
                    "  In {mode} mode an agent {}",
                    match child {
                        Mode::Yolo => "can edit files and run commands",
                        Mode::Auto =>
                            "can edit files and run commands, each command checked by the reviewer",
                        Mode::AutoEdit => "can edit files; commands are refused (it can't ask)",
                        _ => "can only read",
                    }
                ),
                theme::muted(),
            ),
            Line::from(vec![
                Span::styled("  explore", theme::accent()),
                Span::styled(
                    "  built in · reads the project, up to 4 at once",
                    theme::muted(),
                ),
            ]),
        ];
        for a in &found.list {
            lines.push(Line::from(vec![
                Span::styled(format!("  {}", a.name), theme::accent()),
                Span::styled(
                    format!("  {} · {}", a.scope.label(), a.path.display()),
                    theme::muted(),
                ),
            ]));
            lines.push(Line::raw(format!("    {}", sanitize(&a.description))));
            let tools = a
                .tools
                .as_ref()
                .map_or("all tools".to_string(), |t| t.join(", "));
            let extra = [
                a.model.as_ref().map(|m| format!("model {m}")),
                a.max_turns.map(|n| format!("{n} steps")),
                a.worktree.then(|| "own git worktree".to_string()),
            ];
            let extra: Vec<String> = extra.into_iter().flatten().collect();
            lines.push(Line::styled(
                format!(
                    "    tools: {tools}{}{}",
                    if a.disallowed.is_empty() {
                        String::new()
                    } else {
                        format!(" · not: {}", a.disallowed.join(", "))
                    },
                    if extra.is_empty() {
                        String::new()
                    } else {
                        format!(" · {}", extra.join(" · "))
                    }
                ),
                theme::muted(),
            ));
            for n in &a.notes {
                lines.push(Line::styled(
                    format!("    ! {n}"),
                    Style::default().fg(theme::warn()),
                ));
            }
        }
        if found.list.is_empty() {
            lines.push(Line::styled(
                "  none of yours yet: add a Markdown file such as .owl/agents/reviewer.md (name and \
                 description in a --- header, the agent's instructions below), or use .claude/agents",
                theme::muted(),
            ));
        }
        for w in &found.warnings {
            lines.push(Line::styled(
                format!("  ! {w}"),
                Style::default().fg(theme::warn()),
            ));
        }
        self.commit(Kind::Other, lines);
    }

    fn show_extensions(&mut self) {
        let mut lines = vec![Line::styled("Extensions", theme::bold())];
        for e in &self.context.extensions {
            lines.push(Line::from(vec![
                Span::styled(format!("  {}", e.name), theme::accent()),
                Span::styled(
                    format!("  {} · {}", e.scope.label(), e.dir.display()),
                    theme::muted(),
                ),
            ]));
            for t in &e.tools {
                lines.push(Line::from(vec![
                    Span::raw(format!("    {:<28}", t.name)),
                    Span::styled(format!("{:?} · ", t.effect).to_lowercase(), theme::muted()),
                    Span::raw(sanitize(&t.description)),
                ]));
            }
        }
        if self.context.extensions.is_empty() {
            lines.push(Line::styled(
                "  none · add one as .lumo/extensions/<name>/extension.json (see the README)",
                theme::muted(),
            ));
        }
        for w in &self.context.warnings {
            lines.push(Line::styled(
                format!("  ! {w}"),
                Style::default().fg(theme::warn()),
            ));
        }
        self.commit(Kind::Other, lines);
    }

    fn open_review(&mut self) {
        let Some(info) = self.info.clone() else {
            return;
        };
        let entries = match lumo_core::session::read_entries(&info.path) {
            Ok(e) => e,
            Err(e) => return self.error(&format!("can't read the session: {e:#}")),
        };
        let changes = lumo_core::changes::changes(&info.root, &entries);
        if changes.is_empty() {
            self.note("nothing to review: no files changed in this session (or they're back as they were)");
            return;
        }
        self.review = Some(Review::new(info.root.clone(), changes));
    }

    /// Open search over the workspace. The query is what the provider is asked, so a query that
    /// asks for something the file scope cannot answer says so in the overlay rather than showing
    /// an empty list.
    fn open_search(&mut self, arg: &str) {
        let Some(root) = self
            .files
            .as_ref()
            .map(|(r, _)| r.clone())
            .or_else(|| self.info.as_ref().map(|i| i.root.clone()))
        else {
            return;
        };
        self.search = Some(Search::new(root, arg.trim().to_string()));
    }

    /// The full-screen review, while it's open.
    #[cfg(test)]
    pub fn set_context(&mut self, context: lumo_core::context::Context) {
        self.context = context;
        self.discover_context = false;
    }

    /// The completion menu, while it's open.
    #[cfg(test)]
    pub fn popup_for_test(&self) -> Option<&Popup> {
        self.popup.as_ref()
    }

    /// The menu's rows at `width` and `height`, without the rest of the live region: counting the
    /// whole region wouldn't notice the menu changing size, since it is clamped to the screen.
    #[cfg(test)]
    pub fn popup_rows_for_test(&self, width: usize, height: usize) -> Vec<Line<'static>> {
        self.popup
            .as_ref()
            .map(|p| self.popup_rows(p, width, height))
            .unwrap_or_default()
    }

    /// The rule above the editor with the session's name near its right end, if
    /// the session has a name.
    fn name_rule(&self, width: usize) -> Option<Line<'static>> {
        let name = sanitize(self.info.as_ref()?.name.as_deref()?);
        let name = truncate(Line::raw(name), (width / 2).max(8));
        let tail = 2;
        let room = width.saturating_sub(line_width(&name) + 2 + tail);
        let mut spans = vec![Span::styled(
            format!("{} ", "─".repeat(room)),
            theme::muted(),
        )];
        spans.extend(
            (name.spans.into_iter())
                .map(|s| Span::styled(s.content, theme::bold().fg(theme::accent_soft()))),
        );
        spans.push(Span::styled(
            format!(" {}", "─".repeat(tail)),
            theme::muted(),
        ));
        Some(Line::from(spans))
    }

    /// What `Status::NeedsYou` is waiting on: an approval (`permission`) or a question.
    pub fn needs_you_kind(&self) -> &'static str {
        if self.pending.is_some() {
            "permission"
        } else {
            "question"
        }
    }

    /// The terminal's window or tab title: the session's name, or the project's folder.
    pub fn status(&self) -> Status {
        if self.pending.is_some() || self.asking.is_some() {
            Status::NeedsYou
        } else if self.running {
            Status::Working
        } else if self.unread {
            Status::Unread
        } else {
            Status::Idle
        }
    }

    /// The terminal isn't in front, as far as its focus reports say: without them, assume so.
    pub fn away(&self) -> bool {
        !(self.reports_focus && self.focused)
    }

    /// The user is here: a key, a click, or the terminal coming to the front.
    pub fn seen(&mut self) {
        self.focused = true;
        self.unread = false;
    }

    /// The terminal's title: a star for the status (twinkling while working, `✱` when it needs
    /// you, `✺` when a turn ended unseen, `✦` idle), then the session's name or folder.
    pub fn terminal_title(&self) -> Option<String> {
        let info = self.info.as_ref()?;
        let what = info
            .name
            .clone()
            .or_else(|| (info.root.file_name()).map(|f| f.to_string_lossy().into_owned()))?;
        let star = match self.status() {
            Status::Idle => "✦",
            Status::Unread => "✺",
            Status::NeedsYou => "✱",
            Status::Working => {
                let frame = self.started.elapsed().as_millis() / TWINKLE_FRAME.as_millis();
                TWINKLE[frame as usize % TWINKLE.len()]
            }
        };
        Some(format!("{star} Owl · {}", sanitize(&what)))
    }

    /// The open list or settings panel as rows for the bottom of the screen, a third to a half
    /// of the terminal tall. Owl addition.
    pub fn panel_rows(&self, width: usize, height: usize) -> Option<Vec<Line<'static>>> {
        let h = (height * 3 / 5).clamp(10, 24);
        if let Some(v) = &self.agent_view
            && let Some(row) = self
                .agents
                .iter()
                .find(|r| r.call == v.call && r.status.index == v.index)
        {
            let viewing = self
                .agents
                .iter()
                .position(|r| r.call == v.call && r.status.index == v.index);
            return Some(v.render(
                &row.status,
                width,
                height.saturating_sub(1).max(h),
                self.agent_list(width, viewing),
            ));
        }
        if let Some(b) = &self.btw {
            let waiting = if self.pending.is_some() {
                Some("approve or deny a tool call")
            } else if self.asking.is_some() {
                Some("answer its question")
            } else {
                None
            };
            let tick = (self.started.elapsed().as_millis() / 80) as usize;
            return Some(b.render(width, h, waiting, tick));
        }
        if let Some(rw) = &self.rewind {
            return Some(rw.render(width, h).0);
        }
        if let Some(st) = &self.settings {
            return Some(st.render(width, h).0);
        }
        if let Some(e) = &self.effort_panel {
            return Some(e.render(width));
        }
        self.picker.as_ref().map(|(_, p)| p.render(width, h).0)
    }

    /// What's drawn full screen over the conversation, if anything: the review, or the pager.
    pub fn overlay_view(&mut self, width: usize, height: usize) -> Option<crate::review::Frame> {
        if let Some(orch) = self.orch.clone()
            && let Some(d) = self.dashboard.as_mut()
        {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |t| t.as_millis() as u64);
            d.set_rows(orch.rows(), now);
            if let Some(n) = orch.take_notes().pop() {
                d.note(n);
            }
            return Some(d.render(width, height));
        }
        if let Some(p) = &self.servers {
            return Some(p.render(width, height));
        }
        if let Some(s) = self.search.as_mut() {
            return Some(s.render(width, height));
        }
        if let Some(r) = self.review.as_mut() {
            return Some(r.render(width, height));
        }
        self.pager.as_mut().map(|p| p.render(width, height))
    }

    /// `/autocompact [size | default]`: show, or set and keep, when the conversation is
    /// summarised on its own. Owl addition.
    fn autocompact(&mut self, arg: &str) {
        use lumo_core::compaction as c;
        let window = c::window(None);
        let says = |t: Option<c::Trigger>| match t {
            Some(c::Trigger::Percent(p)) => {
                format!("{p}% of the window ({} tokens)", window * p / 100)
            }
            Some(c::Trigger::Tokens(n)) => format!("{n} tokens"),
            None => format!(
                "{}% of the window ({} tokens)",
                c::AUTO_PERCENT,
                window * c::AUTO_PERCENT / 100
            ),
        };
        if arg.is_empty() {
            return self.note(format!(
                "auto-compact runs at {} · /autocompact 70% or 100k to change it · /autocompact default",
                says(c::trigger())
            ));
        }
        let (trigger, saved) = if arg == "default" {
            (None, "")
        } else {
            match arg.parse::<c::Trigger>() {
                Ok(t) => (Some(t), arg),
                Err(e) => return self.error(&e),
            }
        };
        c::set_trigger(trigger);
        let kept = self
            .commands
            .as_ref()
            .map_or(Ok(()), |cmds| cmds.save_preference("compact_at", saved));
        self.note(format!(
            "auto-compact now runs at {}{}",
            says(trigger),
            if kept.is_ok() {
                " (kept for next time)"
            } else {
                ""
            }
        ));
    }

    /// `/theme` is still accepted, as Lumo Code has it, but Owl is dark only: it changes nothing.
    fn set_theme(&mut self, _arg: &str) {
        self.note("Owl only has the dark theme, so there is nothing to switch");
    }

    /// Write a setting to `config.json`. "same as the main model" and "default" remove the key.
    pub(crate) fn save_setting(&mut self, key: &str, value: &str) {
        // Only in the real program: tests must never write the user's file.
        if self.commands.is_none() {
            return;
        }
        // Yolo is never saved: it has to be asked for each time.
        if key == "mode" && value == "yolo" {
            return;
        }
        let unset = value.starts_with("same as") || value == "default" || value == "automatic";
        let window = match value {
            "32k" => Some(32_768u64),
            "64k" => Some(65_536),
            "128k" => Some(131_072),
            "200k" => Some(200_000),
            "256k" => Some(262_144),
            "1M" => Some(1_000_000),
            _ => None,
        }
        .filter(|_| key == "context_window");
        // Yes/no settings are stored as true and false.
        let flag = match (key, value) {
            ("terse" | "web_search" | "past_sessions", "on") => Some(true),
            ("terse" | "web_search" | "past_sessions", "off") => Some(false),
            _ => None,
        };
        let result = lumo_tools::config::edit(&lumo_tools::lumo_home(), |c| {
            if let Some(f) = flag {
                c.insert(key.into(), serde_json::json!(f));
            } else if let Some(w) = window {
                c.insert(key.into(), serde_json::json!(w));
            } else if unset {
                c.remove(key);
            } else {
                c.insert(key.into(), serde_json::json!(value));
            }
        });
        if let Err(e) = result {
            self.error(&format!("couldn't save {key}: {e}"));
        }
    }

    fn select_model(&mut self, model: String) {
        self.send(Control::SetModel {
            model: model.clone(),
        });
        if let Some(commands) = &self.commands
            && let Err(error) = commands.save_model(&model)
        {
            self.error(&format!(
                "model changed for this session, but couldn't save the preference: {error}"
            ));
        }
    }

    fn show_models(&mut self) {
        if self.models.is_empty() {
            self.note(format!(
                "model: {} (this provider doesn't list its models)",
                self.model
            ));
            return;
        }
        let w = self
            .models
            .iter()
            .map(|m| m.id.chars().count())
            .max()
            .unwrap_or(0);
        let mut lines = vec![Line::styled("Models", theme::bold())];
        for m in &self.models {
            let current = m.answers_to(&self.model);
            let id_style = if current {
                theme::accent().add_modifier(Modifier::BOLD)
            } else {
                theme::accent()
            };
            let mut facts = Vec::new();
            if let Some(n) = m.context_length {
                facts.push(format!("{} context", context_size(n)));
            }
            if m.vision == Some(true) {
                facts.push("images".to_string());
            }
            if m.tools == Some(false) {
                facts.push("no tool calls".to_string());
            }
            match m.replaced_by.as_deref() {
                Some("") => facts.push("deprecated".to_string()),
                Some(to) => facts.push(format!("deprecated, use {to}")),
                None => {}
            }
            let mut spans = vec![
                Span::styled(if current { "● " } else { "  " }, theme::accent()),
                Span::styled(format!("{:<w$}  ", m.id), id_style),
            ];
            if m.label() != m.id {
                spans.push(Span::raw(sanitize(m.label())));
            }
            if !facts.is_empty() {
                spans.push(Span::styled(
                    format!("  {}", facts.join(" · ")),
                    theme::muted(),
                ));
            }
            lines.push(Line::from(spans));
            if let Some(d) = m.description.as_deref().filter(|d| !d.is_empty()) {
                lines.push(Line::styled(
                    format!("  {:w$}  {}", "", sanitize(d)),
                    theme::muted(),
                ));
            }
        }
        self.commit(Kind::Other, lines);
        self.note("switch with /model <name>, e.g. /model max");
    }

    fn show_usage(&mut self) {
        let window = self.current_model().and_then(|m| m.context_length);
        let t = &self.tokens;
        let row = |k: &str, v: String| {
            Line::from(vec![
                Span::styled(format!("  {k:<18}"), theme::muted()),
                Span::raw(v),
            ])
        };
        let mut lines = vec![Line::styled("Usage this session", theme::bold())];
        if t.calls == 0 {
            lines.push(row("tokens", "none reported yet".into()));
        } else {
            lines.push(row(
                "context",
                match window {
                    Some(max) => format!(
                        "{} tokens in the last request, of the {} the model holds",
                        tokens(t.context),
                        context_size(max)
                    ),
                    None => format!("{} tokens in the last request", tokens(t.context)),
                },
            ));
            lines.push(row(
                "total",
                format!(
                    "{} in · {} out · {} model calls",
                    tokens(t.input),
                    tokens(t.output),
                    t.calls
                ),
            ));
            lines.push(row(
                "cached",
                if t.cached_known {
                    format!(
                        "{} of the {} in were cached by the server ({}%)",
                        tokens(t.cached),
                        tokens(t.input),
                        t.cached * 100 / t.input.max(1)
                    )
                } else {
                    "the server doesn't say".into()
                },
            ));
        }
        lines.push(row(
            "saved",
            if t.saved == 0 {
                "no command output needed shortening yet".into()
            } else {
                format!(
                    "about {} tokens of repeated and progress lines left out of command output \
                     (saved again on every later request)",
                    tokens(t.saved.div_ceil(4))
                )
            },
        ));
        let terse = self.info.as_ref().is_some_and(|i| i.terse);
        lines.push(row(
            "replies",
            if terse {
                "short · /terse off for full ones".into()
            } else {
                "full · /terse on for short ones, which use fewer tokens".into()
            },
        ));
        if let Some(r) = self
            .usage
            .as_ref()
            .and_then(|u| u.remaining_limits.as_ref())
        {
            let fmt = |v: Option<u64>| v.map_or("—".to_string(), |v| v.to_string());
            lines.push(row(
                "Lumo remaining",
                format!(
                    "lite {} · max {} · images {}",
                    fmt(r.lite),
                    fmt(r.max),
                    fmt(r.images)
                ),
            ));
        }
        let (n, signed) = self.trace;
        lines.push(row(
            "trace",
            format!(
                "{n} entries · signed through {}",
                signed.map_or("—".into(), |s| s.to_string())
            ),
        ));
        self.commit(Kind::Other, lines);
    }

    fn tree(&mut self) {
        let Some(info) = &self.info else {
            return;
        };
        let current = info.id.clone();
        let lines: Vec<Line<'static>> = lumo_core::session::tree(&info.root)
            .into_iter()
            .take(40)
            .map(|(depth, s)| {
                let here = s.id == current;
                let branch = match (&s.parent, depth) {
                    (_, 0) => String::new(),
                    (Some((_, at)), d) => format!("{}└ @{at} ", "  ".repeat(d - 1)),
                    (None, d) => "  ".repeat(d),
                };
                Line::from(vec![
                    Span::styled(if here { "● " } else { "  " }, theme::accent()),
                    Span::styled(branch, theme::muted()),
                    Span::styled(
                        format!("{}  ", &s.id[..8]),
                        if here {
                            theme::bold().fg(theme::ACCENT)
                        } else {
                            theme::accent()
                        },
                    ),
                    Span::styled(format!("{:>4} entries  ", s.entries), theme::muted()),
                    Span::raw(sanitize(&s.title)),
                ])
            })
            .collect();
        self.commit(Kind::Other, lines);
    }

    fn verify(&mut self) {
        let Some(info) = self.info.clone() else {
            return;
        };
        match lumo_core::session::verify_file(&info.path, Some(&info.root)) {
            Ok(v) => {
                let r = &v.report;
                let mut lines = Vec::new();
                if r.is_valid() {
                    lines.push(Line::styled(
                        format!(
                            "✓ hash chain intact · {} entries · head {}",
                            r.entries,
                            &r.head.clone().unwrap_or_default()[..12]
                        ),
                        Style::default().fg(theme::ok()),
                    ));
                } else {
                    for p in &r.problems {
                        lines.push(Line::styled(
                            format!("✗ {p}"),
                            Style::default().fg(theme::err()),
                        ));
                    }
                }
                match r.signed_through {
                    Some(_) if !r.is_valid() => lines.push(Line::styled(
                        "✗ signatures no longer match the edited entries",
                        Style::default().fg(theme::err()),
                    )),
                    Some(s) => lines.push(Line::styled(
                        format!(
                            "✓ signed by {} through entry {s} · {} unsigned since",
                            &info.device_key[..8],
                            r.unsigned_tail()
                        ),
                        Style::default().fg(theme::ok()),
                    )),
                    None => lines.push(Line::styled(
                        "! not signed yet (signed at the end of each turn)",
                        Style::default().fg(theme::warn()),
                    )),
                }
                use lumo_core::session::SubagentStatus;
                let intact = (v.subagents.iter())
                    .filter(|s| s.status == SubagentStatus::Verified)
                    .count();
                if intact > 0 {
                    lines.push(Line::styled(
                        format!(
                            "✓ {intact} subagent session{} intact and linked",
                            if intact == 1 { "" } else { "s" }
                        ),
                        Style::default().fg(theme::ok()),
                    ));
                }
                for s in &v.subagents {
                    let id = &s.session_id[..s.session_id.len().min(8)];
                    match &s.status {
                        SubagentStatus::Verified => {}
                        SubagentStatus::Missing => lines.push(Line::styled(
                            format!("! subagent session {id} isn't on this device"),
                            Style::default().fg(theme::warn()),
                        )),
                        SubagentStatus::Mismatch(m) => lines.push(Line::styled(
                            format!("✗ subagent session {id}: {m}"),
                            Style::default().fg(theme::err()),
                        )),
                    }
                }
                for f in &v.files {
                    let (mark, label, color) = match f.status {
                        FileStatus::Matches => ("✓", "matches the agent's last write", theme::ok()),
                        FileStatus::Modified => {
                            ("~", "changed since the agent wrote it", theme::warn())
                        }
                        FileStatus::Missing => ("?", "missing", theme::warn()),
                    };
                    lines.push(Line::from(vec![
                        Span::styled(format!("  {mark} "), Style::default().fg(color)),
                        Span::raw(f.path.clone()),
                        Span::styled(format!("  {label}"), theme::muted()),
                    ]));
                }
                lines.push(Line::styled(
                    format!("  trace: {}", info.path.display()),
                    theme::muted(),
                ));
                self.commit(Kind::Other, lines);
            }
            Err(e) => self.error(&e.to_string()),
        }
    }

    // ---------------------------------------------------------------- live region

    fn spinner(&self) -> &'static str {
        SPINNER[(self.started.elapsed().as_millis() / 80) as usize % SPINNER.len()]
    }

    /// Tests: as if the approval box had been up, with no key pressed, for long enough.
    #[cfg(test)]
    pub(crate) fn settle_prompt(&mut self) {
        let long_ago = Instant::now() - APPROVAL_ARM * 2;
        self.pending_at = Some(long_ago);
        self.pending_key_at = Some(long_ago);
    }

    /// How many of the call's rows the approval box shows on a terminal `height` rows tall: fewer
    /// on a short one, so the box's header and keys stay on screen.
    fn approval_budget(height: usize) -> usize {
        height
            .saturating_sub(APPROVAL_CHROME)
            .clamp(3, APPROVAL_ROWS)
    }

    /// Whether keys answer the approval box yet ([`APPROVAL_ARM`]).
    fn approval_keys_live(&self) -> bool {
        let quiet = |t: Option<Instant>| t.is_none_or(|t| t.elapsed() >= APPROVAL_ARM);
        quiet(self.pending_at) && quiet(self.pending_key_at)
    }

    /// Whether the pending call must be opened whole before it can be approved.
    fn approval_must_view(&self) -> bool {
        self.approval_cut && !self.approval_viewed
    }

    /// The pending call whole, full screen: what the approval box shows, uncut.
    fn view_pending_call(&mut self) {
        let Some((call, _)) = &self.pending else {
            return;
        };
        let mut lines = vec![];
        if let Some(why) = &self.pending_warning {
            lines.push(Line::styled(
                format!("⚠ this {}", sanitize(why)),
                theme::bold().fg(theme::err()),
            ));
        }
        // Wrapped again to the pager's width; this one pads diff rows.
        let width = self.size.map_or(80, |(w, _)| w).max(20);
        lines.extend(self.approval_content(width));
        lines.push(Line::styled(
            "— end of the call · esc closes, then y approves —",
            theme::muted(),
        ));
        self.pager = Some(crate::pager::Pager::new(
            format!("Allow {}?", tool_label(&call.name)),
            lines,
        ));
        self.approval_pager = true;
    }

    /// The pending call as the person approving it sees it: every line of its title, then its
    /// preview (a diff, or what an MCP call sends), hidden characters spelled out, wrapped to
    /// `width`.
    fn approval_content(&self, width: usize) -> Vec<Line<'static>> {
        let Some((call, preview)) = &self.pending else {
            return vec![];
        };
        // The agent spells out hidden characters in the title, but the preview is made from
        // the arguments as they are. Revealed before sanitising, so an escape sequence shows
        // as `[U+001B]` instead of taking the text after it with it.
        let shown = |text: &str| sanitize(&lumo_tools::reveal(text));
        let border = Style::default().fg(theme::warn());
        let bar = || deco("│ ", border);
        let mut rows = vec![];
        // An MCP call's title is its arguments on one line, and its preview the same arguments
        // laid out (`McpTool::preview`): shown once.
        let mcp = mcp_parts(&call.name).is_some() && matches!(preview, Some(Detail::Output(_)));
        for l in shown(&call.title).lines().filter(|_| !mcp) {
            rows.push(Line::from(vec![
                bar(),
                Span::styled(l.to_string(), theme::bold()),
            ]));
        }
        match preview {
            Some(Detail::Diff(d)) => {
                // `diff_lines` spells out hidden and control characters itself.
                for mut l in Self::diff_lines(d, usize::MAX, width + 1).0 {
                    l.spans[0] = bar();
                    rows.push(l);
                }
            }
            Some(Detail::Output(o)) => {
                for l in shown(o).lines() {
                    rows.push(Line::from(vec![
                        bar(),
                        Span::styled(l.to_string(), theme::muted()),
                    ]));
                }
            }
            None => {}
        }
        wrap_all(&rows, width)
    }

    /// The approval box, showing at most `budget` rows of the call, and whether it cut any.
    fn approval_box(&self, width: usize, budget: usize) -> (Vec<Line<'static>>, bool) {
        let Some((call, _)) = &self.pending else {
            return (vec![], false);
        };
        let border = Style::default().fg(theme::warn());
        let title = format!("╭─ Allow {}? ", tool_label(&call.name));
        let fill = width.saturating_sub(title.chars().count()).min(60);
        let mut lines = vec![Line::from(deco(
            format!("{title}{}", "─".repeat(fill)),
            border,
        ))];
        let bar = || deco("│ ", border);
        if let Some(why) = &self.pending_warning {
            lines.push(Line::from(vec![
                bar(),
                Span::styled(
                    format!("⚠ this {}", sanitize(why)),
                    theme::bold().fg(theme::err()),
                ),
            ]));
        }
        let mut content = self.approval_content(width);
        let more = content.len().saturating_sub(budget);
        content.truncate(budget);
        lines.extend(content);
        if more > 0 {
            lines.push(Line::from(vec![
                bar(),
                deco(
                    format!("… {more} more lines · v to view all"),
                    theme::bold().fg(theme::warn()),
                ),
            ]));
        }
        let cut = more > 0 || self.approval_cut;
        let must_view = cut && !self.approval_viewed;
        // Dimmed until they answer (`APPROVAL_ARM`), so a press too soon visibly does nothing.
        let live = self.approval_keys_live();
        let key = |k: &'static str, colour| {
            if live {
                Span::styled(k, theme::bold().fg(colour))
            } else {
                Span::styled(k, theme::muted())
            }
        };
        let mut keys = vec![Span::styled("╰─ ", border)];
        if must_view {
            keys.extend([
                key("v", theme::warn()),
                Span::styled(" view all (needed before y)  ", theme::muted()),
            ]);
        } else {
            keys.extend([
                key("y", theme::ok()),
                Span::styled(" yes  ", theme::muted()),
            ]);
            if self.pending_warning.is_none() {
                keys.extend([
                    key("a", theme::ok()),
                    Span::styled(
                        if call.name == "bash__run" {
                            " don't ask again for this command this session  ".to_string()
                        } else {
                            format!(" always allow {} this session  ", tool_label(&call.name))
                        },
                        theme::muted(),
                    ),
                ]);
            }
            if cut {
                keys.extend([
                    key("v", theme::warn()),
                    Span::styled(" view all  ", theme::muted()),
                ]);
            }
        }
        keys.extend([
            Span::styled("n", theme::bold().fg(theme::err())),
            Span::styled(" no  ", theme::muted()),
            Span::styled("t", theme::bold().fg(theme::err())),
            Span::styled(" no, and say why", theme::muted()),
        ]);
        lines.push(Line::from(
            keys.into_iter()
                .map(|s| deco(s.content, s.style))
                .collect::<Vec<_>>(),
        ));
        (lines, more > 0)
    }

    pub(crate) fn status_line(&self, width: usize) -> Line<'static> {
        if let Some(text) = self.statusline.shown() {
            return truncate(Line::from(Span::raw(text)), width);
        }
        let sep = || Span::styled(" · ", theme::muted());
        let mode_style = match self.mode {
            Mode::Ask => theme::muted(),
            Mode::AutoEdit => Style::default().fg(theme::accent_soft()),
            Mode::Auto => Style::default().fg(theme::ok()),
            Mode::Plan => Style::default().fg(theme::inline_code()),
            Mode::Yolo => Style::default()
                .fg(theme::err())
                .add_modifier(Modifier::BOLD),
        };
        let mut left = vec![
            Span::styled(self.model.clone(), theme::accent()),
            sep(),
            Span::styled(self.mode.as_str().to_string(), mode_style),
        ];
        if self.sandbox {
            left.push(sep());
            left.push(Span::styled("sandbox", Style::default().fg(theme::ok())));
        }
        if self.side.is_some() {
            left.push(sep());
            left.push(Span::styled("side chat", theme::accent()));
        }
        if let Some(id) = self.info.as_ref().map(|i| i.id.as_str()) {
            let n = lumo_tools::background::running(Some(id));
            if n > 0 {
                left.push(sep());
                left.push(Span::styled(
                    format!("{n} in background"),
                    Style::default().fg(theme::ok()),
                ));
            }
        }
        if let Some(l) = &self.looping {
            left.push(sep());
            left.push(Span::styled(
                format!("loop {}", owl::every_text(l.every)),
                theme::accent(),
            ));
        }
        if let Some(label) = self.vim.label() {
            left.push(sep());
            left.push(Span::styled(
                label,
                if label == "NORMAL" {
                    Style::default().fg(theme::inline_code())
                } else {
                    theme::muted()
                },
            ));
        }
        if let Some(info) = &self.info {
            left.push(sep());
            left.push(if info.encrypted {
                Span::styled("Encrypted to Lumo", Style::default().fg(theme::ok()))
            } else if info.provider == "mock" {
                Span::styled("offline", theme::muted())
            } else {
                Span::styled("plaintext", Style::default().fg(theme::warn()))
            });
            if info.privacy_guard {
                left.push(sep());
                left.push(Span::styled(
                    if info.privacy_ml {
                        "Advanced Privacy mode on"
                    } else {
                        "Privacy mode on"
                    },
                    Style::default().fg(theme::ok()),
                ));
            }
        }
        let (n, signed) = self.trace;
        left.push(sep());
        let unsigned = signed.map_or(n, |s| n.saturating_sub(s + 2));
        left.push(Span::styled(format!("{n} steps"), theme::muted()));
        if unsigned == 0 && n > 0 {
            left.push(Span::styled(" signed", Style::default().fg(theme::ok())));
        }
        if !self.changed.is_empty() {
            left.push(sep());
            left.push(Span::styled(
                format!(
                    "Δ {} file{} · ctrl+r review",
                    self.changed.len(),
                    if self.changed.len() == 1 { "" } else { "s" }
                ),
                Style::default().fg(theme::accent_soft()),
            ));
        }
        if self.tokens.context > 0 {
            left.push(sep());
            let used = tokens(self.tokens.context);
            let (text, style) = match self.current_model().and_then(|m| m.context_length) {
                Some(max) => (
                    format!("{used}/{} ctx", context_size(max)),
                    if self.tokens.context * 10 >= max * 8 {
                        Style::default().fg(theme::warn())
                    } else {
                        theme::muted()
                    },
                ),
                None => (format!("{used} ctx"), theme::muted()),
            };
            left.push(Span::styled(text, style));
        }
        if let Some(r) = self
            .usage
            .as_ref()
            .and_then(|u| u.remaining_limits.as_ref())
            && let Some(rem) = if self.model.contains("max") {
                r.max
            } else {
                r.lite
            }
        {
            left.push(sep());
            left.push(Span::styled(format!("{rem} left"), theme::muted()));
        }
        for l in self.mods.status() {
            left.push(sep());
            left.extend(l.spans.iter().cloned());
        }
        let hint = if self.ctrl_c_at.is_some() {
            Span::styled(
                "press ctrl+c again to exit",
                Style::default().fg(theme::warn()),
            )
        } else if self.esc_armed() {
            Span::styled(
                "press esc again to clear",
                Style::default().fg(theme::warn()),
            )
        } else if self.running {
            Span::styled(
                "esc interrupt · enter steer · alt+enter queue",
                theme::muted(),
            )
        } else {
            Span::styled("shift+tab mode · /help", theme::muted())
        };
        let lw = line_width(&Line::from(left.clone()));
        let hw = hint.content.chars().count();
        if lw + hw + 2 <= width {
            left.push(Span::raw(" ".repeat(width - lw - hw)));
            left.push(hint);
        }
        truncate(Line::from(left), width)
    }

    /// The completion menu: a slot of at most `complete::MENU_ROWS` rows, whatever matches, so the
    /// prompt never moves while it is open. Blank rows pad above the window, keeping the list
    /// against the status line. On a short terminal the slot is smaller, since a menu that hid the
    /// selection would leave the keys to accept an item nobody can see.
    fn popup_rows(&self, p: &Popup, width: usize, height: usize) -> Vec<Line<'static>> {
        // Room left once the prompt's own rows are counted: the rule above it, at least one row of
        // prompt, the rule below, and the status line under the menu.
        let room = height.saturating_sub(4).clamp(1, complete::MENU_ROWS);
        let label_w = p
            .items
            .iter()
            .map(|i| i.label.chars().count())
            .max()
            .unwrap_or(0)
            .min(width / 2);
        // The marker row is reserved whenever there's room for one beside an item, so the slot's
        // height never depends on where in the list the selection sits. At one row there is no such
        // room: the item wins, since hiding the selection would leave the keys to accept an item
        // nobody can see.
        let marker = room > 1;
        let (from, shown) = complete::window(p.items.len(), p.selected, room, marker);
        let mut rows: Vec<Line<'static>> = p
            .items
            .iter()
            .enumerate()
            .skip(from)
            .take(shown)
            .map(|(n, item)| {
                let sel = n == p.selected;
                let (mark, style) = if sel {
                    ("› ", theme::bold().fg(theme::ACCENT))
                } else {
                    ("  ", Style::default())
                };
                let mut spans = vec![Span::styled(mark, theme::accent())];
                if p.kind == PopupKind::Command && p.token().len() > 1 {
                    // The letters that were typed, marked, so a loose match shows why it matched.
                    let mut hit = complete::matched(&item.label, p.token());
                    // Only when every typed letter is in the name: a match found in the
                    // description marks nothing.
                    let want = p.token().trim_start_matches('/').chars().count();
                    if hit.iter().filter(|h| **h).count() < want {
                        hit.iter_mut().for_each(|h| *h = false);
                    }
                    let mut shown = 0;
                    for (c, on) in item.label.chars().zip(hit) {
                        shown += 1;
                        let st = if on {
                            Style::default().add_modifier(Modifier::BOLD)
                        } else {
                            style
                        };
                        spans.push(Span::styled(c.to_string(), st));
                    }
                    spans.push(Span::styled(
                        " ".repeat(label_w.saturating_sub(shown)),
                        style,
                    ));
                } else {
                    spans.push(Span::styled(format!("{:<label_w$}", item.label), style));
                }
                if !item.detail.is_empty() {
                    spans.push(Span::styled(format!("  {}", item.detail), theme::muted()));
                }
                truncate(Line::from(spans), width)
            })
            .collect();
        // What the window leaves out below, so the user knows there's more to walk to. Only this
        // edge is counted: a row for each would make the slot taller mid-list than at either end,
        // which is the jumping this exists to stop.
        let rest = p.items.len().saturating_sub(from + rows.len());
        if rest > 0 && marker {
            rows.push(self.more_line(rest, width));
        }
        // A token that matches nothing, or matches one command exactly, still fills the slot: the
        // menu closing here is the prompt moving on the last letter typed.
        if rows.is_empty() {
            let note = match p.kind {
                PopupKind::Command => "no matching command",
                PopupKind::File => "no matching file",
            };
            rows.push(truncate(
                Line::styled(format!("  {note}"), theme::muted()),
                width,
            ));
        }
        // Never more rows than the slot, whatever the arithmetic above produced: the prompt moves
        // by exactly as much as this overshoots.
        if rows.len() > room {
            let over = rows.len() - room;
            rows.drain(..over.min(rows.len() - 1));
        }
        // Full screen pins the prompt to the bottom row, so a menu that is only as tall as what it
        // lists cannot move it (Owl: it used to keep a fixed slot there too, which left blank rows
        // above two or three choices). Inline anchors the block at its top, where a changing height
        // would move the prompt, so the fixed slot stays there.
        let blank = if self.fullscreen {
            0
        } else {
            room.saturating_sub(rows.len())
        };
        (0..blank).map(|_| Line::default()).chain(rows).collect()
    }

    /// `+N more`, for the matches below the window.
    fn more_line(&self, n: usize, width: usize) -> Line<'static> {
        truncate(Line::styled(format!("  +{n} more"), theme::muted()), width)
    }

    /// Returns (rows to commit to scrollback, live rows, cursor position in live rows).
    pub fn view(
        &mut self,
        width: usize,
        height: usize,
    ) -> (
        Vec<Line<'static>>,
        Vec<Line<'static>>,
        Option<(usize, usize)>,
    ) {
        let width = width.max(20);
        let commits = wrap_all(&self.take_commits(), width);
        let Live {
            body,
            bottom,
            cursor,
            ..
        } = self.live(width, height);
        let mut live = wrap_all(&body, width);
        let mut cursor = cursor.map(|(r, c)| (live.len() + r, c));
        live.extend(bottom);
        let max = height.saturating_sub(1).max(4);
        if live.len() > max {
            let drop = live.len() - max;
            live.drain(..drop);
            cursor = cursor.map(|(r, c)| (r.saturating_sub(drop), c));
        }
        (commits, live, cursor)
    }

    /// Finished lines, unwrapped, since the last call.
    pub fn take_commits(&mut self) -> Vec<Line<'static>> {
        self.folds.clear();
        std::mem::take(&mut self.commits)
    }

    /// [`take_commits`](Self::take_commits), with the runs of calls among them that fold.
    pub fn take_folded(&mut self) -> (Vec<Line<'static>>, Vec<Fold>) {
        let folds = std::mem::take(&mut self.folds);
        (std::mem::take(&mut self.commits), folds)
    }

    /// How many entries were committed since the last call, for "N new messages".
    pub fn take_entries(&mut self) -> usize {
        std::mem::take(&mut self.entries)
    }

    /// The live region at `width`, sized to a terminal `height` rows tall.
    pub fn live(&mut self, width: usize, height: usize) -> Live {
        let width = width.max(20);
        let mut live: Vec<Line<'static>> = Vec::new();

        let mut buttons = Vec::new();
        if let Some((facts, at)) = &self.splash {
            let (lines, hits) =
                self.splash_lines(facts, splash::frame_at(at.elapsed()), self.clicks);
            buttons = hits;
            live.extend(lines);
            if !self.splash_notes.is_empty() {
                live.push(Line::default());
                live.extend(self.splash_notes.iter().cloned());
            }
        }
        let mut fold = None;
        if let Some(mut line) = self.group_line() {
            // Spaced as it will be once committed: right under earlier calls.
            if !matches!(self.last_kind, Kind::None | Kind::Tool) {
                live.push(Line::default());
            }
            if self.details {
                live.extend(self.group_detailed());
            } else if self.group_folds() {
                let start = live.len();
                line.spans.push(fold_hint(self.group_open));
                live.push(line);
                if self.group_open {
                    live.extend(self.group_body());
                }
                fold = Some(start..live.len());
            } else {
                live.push(line);
            }
        }
        if !self.streaming.is_empty() {
            if self.last_kind != Kind::None || !self.group.is_empty() {
                live.push(Line::default());
            }
            live.extend(self.markdown(&self.streaming));
        } else if self.running && !self.reasoning.is_empty() {
            let last = sanitize(self.reasoning.lines().last().unwrap_or(""));
            live.push(Line::default());
            live.push(truncate(
                Line::from(vec![
                    Span::styled(
                        "✻ thinking ",
                        Style::default()
                            .fg(theme::accent_soft())
                            .add_modifier(Modifier::ITALIC),
                    ),
                    Span::styled(last, theme::muted().add_modifier(Modifier::ITALIC)),
                ]),
                width,
            ));
        }
        let spin = self.spinner();
        for (_, name) in &self.preparing {
            live.push(Line::from(vec![
                Span::styled(format!("{spin} "), theme::accent()),
                Span::styled(tool_label(name), theme::bold()),
                Span::styled(" preparing…", theme::muted()),
            ]));
        }
        for (call, t, now) in &self.active {
            live.extend(Self::titled(
                vec![
                    Span::styled(format!("{spin} "), theme::accent()),
                    Span::styled(tool_label(&call.name), theme::bold()),
                    Span::raw(" "),
                    Span::styled(
                        format!("  {}", lumo_tools::human_elapsed(t.elapsed().as_secs())),
                        theme::muted(),
                    ),
                ],
                3,
                call,
                false,
                width,
            ));
            if let Some(now) = now {
                live.push(truncate(
                    Line::styled(format!("  ↳ {}", sanitize(now)), theme::muted()),
                    width,
                ));
            }
        }
        // What doesn't fit needs opening whole.
        let (rows, cut) = self.approval_box(width, Self::approval_budget(height));
        self.approval_cut |= cut;
        self.approval_rows = (!rows.is_empty()).then(|| live.len()..live.len() + rows.len());
        live.extend(rows);
        if let Some(a) = &self.asking {
            live.extend(a.render(width));
        }
        for (q, steer) in &self.queued {
            live.push(truncate(
                Line::styled(
                    format!(
                        "↳ {}: {}",
                        if *steer { "steering" } else { "queued" },
                        sanitize(&lumo_core::pasted::unwrap(q)).replace('\n', " ")
                    ),
                    theme::muted(),
                ),
                width,
            ));
        }
        let body = live;

        // Owl: a list or the settings panel takes the prompt's place at the bottom, short enough
        // that the conversation stays in view above it.
        if let Some(rows) = self.panel_rows(width, height) {
            // An open agent takes the whole screen, as in Claude Code.
            let body = if self.agent_view.is_some() {
                Vec::new()
            } else {
                body
            };
            return Live {
                body,
                fold,
                bottom: rows,
                cursor: None,
                prompt: (0, 0),
                buttons: Vec::new(),
                agents: (0, 0),
                panel: true,
                menu: (0, 0),
            };
        }

        let mut live = vec![Line::default()];
        if self.running && self.pending.is_none() && self.asking.is_none() {
            let secs = self.turn_started.map_or(0.0, |t| t.elapsed().as_secs_f64());
            // A blank line above and below, so the working line stands apart from the output
            // above it and from the prompt below it (Owl addition).
            live.push(Line::from(vec![
                Span::styled(format!("{spin} "), theme::accent()),
                Span::styled(
                    if self.compacting {
                        // A short bar sweeps along while the summary is written.
                        let frame = self
                            .turn_started
                            .map_or(0, |t| (t.elapsed().as_millis() / 90) as usize);
                        let at = frame % 18;
                        let bar: String = (0..12)
                            .map(|i| {
                                let d = (i + 18 - at) % 18;
                                if d < 3 { '▰' } else { '▱' }
                            })
                            .collect();
                        format!("Tidying up the conversation {bar}")
                    } else {
                        self.activity()
                            .unwrap_or_else(|| self.working_phrase().to_string())
                    },
                    Style::default().fg(theme::accent_soft()),
                ),
                Span::styled(
                    format!(" · {}", lumo_tools::human_elapsed(secs as u64)),
                    theme::muted(),
                ),
            ]));
            live.push(Line::default());
        }

        let text = self.editor.text();
        let attached: Vec<Span<'static>> = self
            .images
            .iter()
            .filter(|(t, _)| text.contains(t.as_str()))
            .flat_map(|(t, r)| {
                [
                    Span::styled(
                        format!("  ▣ {t} "),
                        Style::default().fg(theme::accent_soft()),
                    ),
                    Span::styled(r.describe(), theme::muted()),
                ]
            })
            .collect();
        if !attached.is_empty() {
            live.push(truncate(Line::from(attached), width));
        }

        for (text, ok) in self.mods.toasts() {
            live.push(truncate(
                Line::from(vec![
                    Span::styled(
                        "● ",
                        Style::default().fg(if ok { theme::ok() } else { theme::err() }),
                    ),
                    Span::raw(sanitize(&text).replace('\n', " ")),
                ]),
                width,
            ));
        }
        let max_lines = |name: &str| {
            let p = self.context.plugins.iter().find(|p| p.name == name)?;
            p.ui.band.as_ref()?.max_lines
        };
        live.extend(
            self.mods
                .band(&max_lines)
                .into_iter()
                .map(|l| truncate(l, width)),
        );

        self.expire_agents();
        live.extend(self.todo_rows(width));
        if self.mode == Mode::Yolo {
            live.push(truncate(
                Line::from(vec![
                    Span::styled(" ⚠ YOLO ", theme::bold().fg(Color::Black).bg(theme::err())),
                    Span::styled(
                        " files change and commands run without asking · shift+tab to leave",
                        Style::default().fg(theme::err()),
                    ),
                ]),
                width,
            ));
        }
        let rule = Line::styled("─".repeat(width), theme::muted());
        live.push(self.name_rule(width).unwrap_or_else(|| rule.clone()));
        // Shell mode shows as its own prompt.
        let prompt = if self.shell_mode || self.editor.text().starts_with('!') {
            Span::styled("! ", theme::bold().fg(theme::warn()))
        } else {
            Span::styled("› ", theme::bold().fg(theme::ACCENT))
        };
        let placeholder = if self.pending.is_some() && self.deny_note {
            "tell Owl what to do instead · enter sends · esc goes back"
        } else if self.pending.is_some() {
            "waiting for your approval above"
        } else if self.asking.is_some() {
            "answer the question above"
        } else if self.shell_mode {
            "shell command · the model sees its output and replies · backspace to leave"
        } else if self.running {
            "type to steer the agent…"
        } else {
            "ask Owl to do something…"
        };
        self.prompt_layout = (
            width,
            unicode_width::UnicodeWidthStr::width(prompt.content.as_ref()),
        );
        let (editor_rows, (crow, ccol)) = self.editor.render(width, prompt, placeholder);
        let prompt_rows = editor_rows.len();
        let menu = self
            .popup
            .as_ref()
            .map(|p| self.popup_rows(p, width, height));
        // Full screen pins the live block to the last row, so the menu goes above the prompt there,
        // and the prompt still does not move. Inline anchors the same block at its
        // top, so rows added above the prompt would push it down when the menu opens: below there.
        // Either way the block is the same height open as shut, the status line stays last, and the
        // cursor offset follows the rows that came before it.
        let above = self.fullscreen;
        // Where the menu's rows are in `live`, for a click (full screen only).
        let menu_at = (live.len(), menu.as_ref().map_or(0, |m| m.len()));
        if above {
            live.extend(menu.clone().unwrap_or_default());
        }
        let editor_top = live.len();
        live.extend(editor_rows);
        live.push(rule);
        if !above {
            live.extend(menu.unwrap_or_default());
        }
        live.push(self.status_line(width));
        // The agent list, under the prompt and its status line as in Claude Code. The rows of
        // the agents themselves are what a click opens.
        let list = self.agent_list(width, None);
        let agents_top = live.len()
            + list
                .iter()
                .take_while(|(i, _)| i.is_none_or(|i| i == 0))
                .count();
        let agents_rows = list
            .iter()
            .filter(|(i, _)| i.is_some_and(|i| i > 0))
            .count();
        live.extend(list.into_iter().map(|(_, l)| truncate(l, width)));
        // Owl: a blank row under the status line in full screen, so it doesn't sit on the edge.
        if self.fullscreen {
            live.push(Line::default());
        }
        // The box and everything under it must fit, or its top is clipped (inline drops the top
        // rows; full screen shows the bottom ones): then the call wasn't all on screen.
        if let Some(rows) = &self.approval_rows
            && wrap_all(&body[rows.start..], width).len() + live.len()
                > height.saturating_sub(1).max(4)
        {
            self.approval_cut = true;
        }

        Live {
            body,
            fold,
            bottom: live,
            cursor: (self.pending.is_none() && self.asking.is_none())
                .then_some((editor_top + crow, ccol)),
            prompt: (editor_top, prompt_rows),
            buttons,
            agents: (agents_top, agents_rows),
            panel: false,
            menu: if above { menu_at } else { (0, 0) },
        }
    }

    #[cfg(test)]
    pub fn prompt_text(&self) -> &str {
        self.editor.text()
    }

    #[cfg(test)]
    pub fn attach_for_test(&mut self, r: ImageRef) {
        self.attach_image(r);
    }

    /// Lines to print on exit.
    pub fn farewell(&mut self) -> Vec<Line<'static>> {
        let rest = std::mem::take(&mut self.streaming);
        self.commit_md(&rest);
        if let Some(i) = &self.info {
            let id = i.id[..8].to_string();
            self.commit(
                Kind::Other,
                vec![Line::styled(format!("Session {id} saved and signed. Resume: lumo -r {id} · Verify: lumo verify {id}"), theme::muted())],
            );
        }
        std::mem::take(&mut self.commits)
    }
}

/// A context window size: `128k` for 131072.
fn context_size(n: u64) -> String {
    if n >= 1024 && n.is_multiple_of(1024) {
        format!("{}k", n / 1024)
    } else {
        tokens(n)
    }
}

fn tokens(n: u64) -> String {
    match n {
        0..1000 => n.to_string(),
        1000..1_000_000 => format!("{:.1}k", n as f64 / 1000.0),
        _ => format!("{:.1}M", n as f64 / 1_000_000.0),
    }
}

/// The Windows console reports AltGr as ctrl+alt, so every field would drop the `\ @ { €`
/// it types, pasted ones too: the console replays a paste as key presses. AltGr yields the
/// produced character, while a real ctrl+alt chord yields the plain letter, which stays a
/// shortcut.
pub(crate) fn altgr_as_text(k: &mut KeyEvent) {
    let altgr = KeyModifiers::CONTROL | KeyModifiers::ALT;
    if let KeyCode::Char(c) = k.code
        && !c.is_ascii_alphabetic()
        && k.modifiers.contains(altgr)
    {
        k.modifiers -= altgr;
    }
}

/// Up to the first `. ` (or the whole text when there's none), for one-line summaries.
fn first_sentence(text: &str) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match text.find(". ") {
        Some(end) => text[..end].to_string(),
        None => text.trim_end_matches('.').to_string(),
    }
}

/// `a.rs`, or `a.rs, b.rs and 2 more`.
fn file_list(files: &[String]) -> String {
    let name = |f: &String| sanitize(f).to_string();
    match files {
        [] => String::new(),
        [a] => name(a),
        [a, b] => format!("{} and {}", name(a), name(b)),
        [a, b, rest @ ..] => format!("{}, {} and {} more", name(a), name(b), rest.len()),
    }
}

#[cfg(test)]
mod activity_tests {
    use super::*;

    fn call(id: &str, name: &str, title: &str) -> ToolCallView {
        ToolCallView {
            id: id.into(),
            name: name.into(),
            title: title.into(),
            effect: None,
            args: serde_json::Value::Null,
        }
    }

    #[test]
    fn the_working_line_names_the_call_in_flight() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(tx, None);
        assert_eq!(app.activity(), None);
        let now = Instant::now();
        app.active
            .push((call("1", "filesystem__fs_read", "src/auth.rs"), now, None));
        assert_eq!(app.activity().as_deref(), Some("Reading src/auth.rs"));
        app.active
            .push((call("2", "bash__run", "cargo test"), now, None));
        assert_eq!(
            app.activity().as_deref(),
            Some("Reading src/auth.rs and 1 more")
        );
        app.active.clear();
        app.active
            .push((call("3", "bash__run", &"x".repeat(200)), now, None));
        assert_eq!(
            app.activity().unwrap().chars().count(),
            "Running ".len() + 52
        );
        app.active.clear();
        app.active
            .push((call("4", "mcp-grafana__list_rules", ""), now, None));
        assert_eq!(app.activity().as_deref(), Some("Using grafana·list_rules"));
    }
}

#[cfg(test)]
mod altgr_tests {
    use super::*;

    fn normalised(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        let mut k = KeyEvent::new(code, modifiers);
        altgr_as_text(&mut k);
        k
    }

    #[test]
    fn altgr_characters_become_plain_text() {
        let altgr = KeyModifiers::CONTROL | KeyModifiers::ALT;
        for c in ['\\', '@', '{', '€'] {
            assert_eq!(
                normalised(KeyCode::Char(c), altgr).modifiers,
                KeyModifiers::NONE
            );
        }
        let shifted = normalised(KeyCode::Char('{'), altgr | KeyModifiers::SHIFT);
        assert_eq!(shifted.modifiers, KeyModifiers::SHIFT);
    }

    #[test]
    fn shortcuts_keep_their_modifiers() {
        let altgr = KeyModifiers::CONTROL | KeyModifiers::ALT;
        assert_eq!(normalised(KeyCode::Char('c'), altgr).modifiers, altgr);
        assert_eq!(normalised(KeyCode::Char('C'), altgr).modifiers, altgr);
        let ctrl = KeyModifiers::CONTROL;
        assert_eq!(normalised(KeyCode::Char('c'), ctrl).modifiers, ctrl);
        assert_eq!(normalised(KeyCode::Enter, altgr).modifiers, altgr);
    }
}

#[cfg(test)]
mod peer_tests {
    use super::*;

    #[test]
    fn a_letter_from_an_exposed_session_marks_this_one_first() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(tx, None);
        let letter = |text: &str, exposed: Vec<String>| lumo_core::peers::Letter {
            from: "api [abc123]".into(),
            text: text.into(),
            socket: None,
            notify_idle: false,
            exposed,
        };
        app.on_peer(letter("clean", vec![]));
        assert!(matches!(rx.try_recv(), Ok(Control::Send { .. })));
        assert!(rx.try_recv().is_err(), "nothing else");

        app.on_peer(letter("read a page", vec!["web__fetch".into()]));
        assert_eq!(
            rx.try_recv().unwrap(),
            Control::Exposed {
                source: "peer session api [abc123]".into()
            }
        );
        let Ok(Control::Send { text, .. }) = rx.try_recv() else {
            panic!("the message follows");
        };
        assert_eq!(
            lumo_core::peers::unwrap(&text),
            Some(("api [abc123]", "read a page"))
        );
    }
}

#[cfg(test)]
mod context_summary_tests {
    use super::*;

    fn summary(app: &App) -> String {
        (app.context_summary(0).iter())
            .map(|s| s.content.as_ref())
            .collect()
    }

    #[test]
    fn startup_warnings_show_even_when_nothing_is_loaded() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(tx, None);
        assert_eq!(summary(&app), "none yet · /memory /skills /extensions");
        // A cloned repo whose only settings wait for `lumo trust`.
        app.context.warnings = vec!["a".into(), "b".into(), "c".into()];
        assert_eq!(summary(&app), "none yet · 3 ⚠ /extensions");
    }
}

/// A string setting from the user's `config.json`.
pub(crate) fn saved_string(key: &str) -> Option<String> {
    let raw = std::fs::read_to_string(lumo_tools::lumo_home().join("config.json")).ok()?;
    serde_json::from_str::<serde_json::Value>(&raw)
        .ok()?
        .get(key)?
        .as_str()
        .map(str::to_string)
}
