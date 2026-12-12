//! Completion popup for `@file` mentions and `/commands`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const MAX_ITEMS: usize = 8;
/// Rows the completion menu's slot: at most this many, fewer on a terminal too short for them. A
/// menu that grew and shrank with each keystroke dragged the prompt up and down as it did.
pub const MENU_ROWS: usize = 6;
const MAX_FILES: usize = 50_000;

/// (name, argument hint, description)
/// Grouped: this conversation, sessions, changes, what Lumo knows, then (after the front end's
/// commands and prompt templates) the `LAST` ones.
pub const COMMANDS: &[(&str, &str, &str)] = &[
    ("/help", "", "show the keys and commands"),
    (
        "/setup",
        "",
        "choose how Owl gets a model: sign in with Proton or use your own key (Owl restarts)",
    ),
    // This conversation.
    (
        "/model",
        "[name | add <name> | remove <name> | restore]",
        "see the models, switch to one, add your own or remove ones you don't want",
    ),
    (
        "/mode",
        "[ask|auto-edit|auto|plan|yolo]",
        "how careful Owl is: when it asks you first (shift+tab cycles)",
    ),
    (
        "/terse",
        "[on|off]",
        "short replies, to save your limit (on by default)",
    ),
    (
        "/privacy",
        "[on|off]",
        "hide personal details (emails, card numbers, keys) before anything is sent",
    ),
    (
        "/image",
        "<path>",
        "attach a picture file (or paste one you copied with ctrl+v)",
    ),
    (
        "/compact",
        "[instructions]",
        "shorten the older chat to free up room",
    ),
    (
        "/autocompact",
        "[<size> | default]",
        "when Owl shortens the chat by itself: a share (70%) or an amount (100k)",
    ),
    (
        "/usage",
        "",
        "how much you have used, and what is left of your Lumo limit",
    ),
    (
        "/plan",
        "[task]",
        "look and plan only, nothing changes (or plan a task)",
    ),
    (
        "/goal",
        "<goal>",
        "keep working toward a goal; after each turn a check says if it is done",
    ),
    ("/recap", "", "a short recap of this chat"),
    ("/release-notes", "", "what changed in Owl, newest first"),
    ("/todos", "", "the model's to-do list for this work"),
    (
        "/terminal-setup",
        "",
        "check whether this terminal can tell shift+enter from enter (for new lines)",
    ),
    (
        "/keybindings",
        "",
        "the keyboard shortcuts, and the ones you added in config.json",
    ),
    (
        "/permissions",
        "[rules | allow|ask|deny|remove <rule>]",
        "what Owl may do without asking; see the rules, add or remove one",
    ),
    (
        "/init",
        "",
        "write an AGENTS.md for this project (notes Owl reads every time)",
    ),
    (
        "/grill-me",
        "[subject]",
        "Owl asks you questions, one at a time, until the task is clear",
    ),
    (
        "/code-review",
        "[focus]",
        "look for bugs in your current changes (changes nothing)",
    ),
    (
        "/pr-comments",
        "[number]",
        "read a pull request's review comments (needs gh) and list what to change",
    ),
    (
        "/security-review",
        "[focus]",
        "look for security problems in your current changes (changes nothing)",
    ),
    ("/stop", "", "stop what Owl is doing now"),
    ("/copy", "[n]", "copy the last reply (or the nth-last)"),
    ("/export", "[file]", "save this chat to a text file"),
    ("/status", "", "version, model, mode, project and chat"),
    (
        "/music",
        "[list]",
        "play a random sacred chant in your browser (Neumes and Tunes); list to choose",
    ),
    ("/config", "[key=value]", "see and change your settings"),
    // Sessions.
    ("/new", "", "start a fresh chat"),
    (
        "/resume",
        "",
        "go back to an earlier chat; /resume claude, codex, grok or opencode carries on one from that tool",
    ),
    (
        "/rename",
        "[name | -]",
        "name this chat, or show its name (- clears it)",
    ),
    (
        "/peers",
        "[accept|hold|refuse]",
        "see the other Owl chats running, or choose what happens to their messages",
    ),
    ("/tree", "", "show this project's chats and their branches"),
    (
        "/search",
        "[query]",
        "search files and their contents, and add notes to what you find (ctrl+f)",
    ),
    (
        "/fork",
        "",
        "branch this chat into a new one (/fork <name> names it)",
    ),
    (
        "/add-dir",
        "[folder]",
        "let Owl also use another folder, for this chat",
    ),
    (
        "/trust",
        "[yes | off]",
        "trust this folder's AGENTS.md, memory, skills and templates (downloaded projects start untrusted)",
    ),
    (
        "/cd",
        "[folder]",
        "work in another folder: restarts Owl there as a new chat",
    ),
    ("/vim", "[on | off]", "vim-style keys when typing"),
    (
        "/import",
        "[claude | codex]",
        "copy skills, commands and connected tools from Claude Code or Codex",
    ),
    (
        "/context",
        "",
        "what is taking up the model's memory in this chat",
    ),
    (
        "/loop",
        "[30s | 5m | 2h] <prompt>",
        "send a prompt again every so often while Owl is idle",
    ),
    (
        "/history",
        "",
        "search the prompts you have sent and reuse one",
    ),
    (
        "/edit-prompt",
        "",
        "write the prompt in your own editor (ctrl+g)",
    ),
    (
        "/statusline",
        "[command | off]",
        "show a command's output in the bar at the bottom",
    ),
    (
        "/effort",
        "",
        "how long the model thinks: a slider from off to max (/effort high sets it directly)",
    ),
    (
        "/sandbox",
        "[on | off | network on | network off]",
        "fence in Owl's commands: they can only change this project and can't use the internet",
    ),
    (
        "/tasks",
        "",
        "commands running in the background; /tasks <n> shows one, /tasks stop <n> stops it (ctrl+b sends a running command there)",
    ),
    (
        "/btw",
        "<question>",
        "ask a quick side question in a panel; the main task carries on",
    ),
    (
        "/dashboard",
        "",
        "all running chats at once: what each is doing; start more (ctrl+\\)",
    ),
    (
        "/rewind",
        "[n]",
        "branch from before your last (or nth-last) message",
    ),
    // Changes and the record of them.
    (
        "/review",
        "",
        "look over every change this chat made (ctrl+r)",
    ),
    (
        "/verify",
        "",
        "check the signed record of this chat and the files it wrote",
    ),
    // What Lumo knows and can use.
    (
        "/memory",
        "[note]",
        "show what Owl remembers about you and this project, or add a note",
    ),
    (
        "/skills",
        "",
        "skills (saved instructions) and prompt templates Owl can use",
    ),
    (
        "/hooks",
        "",
        "hooks: commands that run by themselves when something happens",
    ),
    ("/extensions", "", "extensions and the tools they add"),
    (
        "/agents",
        "",
        "subagents (helpers Owl hands a job to) defined in files, and what each may do",
    ),
    ("/plugins", "", "plugins and what each adds"),
    (
        "/schedule",
        "[add <name> --every 6h|--at 09:00 <prompt> | remove <name>]",
        "run a prompt on a timer, with your computer's scheduler",
    ),
    (
        "/mcp",
        "[add] [name]",
        "connected tools (MCP servers): see what is connected, add your own by web address or command",
    ),
    (
        "/details",
        "[compact | regular | full]",
        "how much shows for each thing Owl does: one line per run, one per step, or everything (ctrl+o shows it whole)",
    ),
    (
        "/sign",
        "[on | off]",
        "add a Co-authored-by line for Lumo to the commits Owl makes (off by default)",
    ),
    (
        "/pane",
        "[name | off]",
        "show a plugin's side panel (ctrl+t cycles)",
    ),
    (
        "/hunt",
        "[what to watch or change]",
        "the background hunt's status; with text, have the agent set it up or change it",
    ),
    (
        "/reload",
        "",
        "re-read plugins, hooks, connected tools and other settings",
    ),
    (
        "/vet",
        "[fix]",
        "check config, skills, memory and connected tools; with fix, have Owl tidy them up",
    ),
    // The app itself.
    ("/clear", "", "clear the screen"),
    ("/exit", "", "quit (ctrl+c twice, or ctrl+d)"),
];

/// Built-ins listed after everything else, so quitting sits at the bottom.
pub const LAST: &[&str] = &["/clear", "/exit"];

/// Built-in commands as rows, in the order they're listed: all but `LAST`, then `extra`, then
/// `LAST`.
/// How many times each command has been run, kept by the app: the commands used most come first
/// in the menu and in `/help`. Owl addition.
#[cfg(not(test))]
static USAGE: std::sync::RwLock<Vec<(String, u32)>> = std::sync::RwLock::new(Vec::new());

#[cfg(test)]
thread_local! {
    // Each test has a thread of its own, so one test's counts never reorder another's menu.
    static USAGE: std::cell::RefCell<Vec<(String, u32)>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub fn set_usage(counts: Vec<(String, u32)>) {
    #[cfg(not(test))]
    if let Ok(mut u) = USAGE.write() {
        *u = counts;
    }
    #[cfg(test)]
    USAGE.with(|u| *u.borrow_mut() = counts);
}

fn used(name: &str) -> u32 {
    #[cfg(not(test))]
    let counts = USAGE.read().ok().map(|u| u.clone());
    #[cfg(test)]
    let counts = Some(USAGE.with(|u| u.borrow().clone()));
    counts
        .and_then(|u| u.iter().find(|(n, _)| n == name).map(|(_, c)| *c))
        .unwrap_or(0)
}

pub fn ordered(extra: &[Item]) -> Vec<Item> {
    let builtin = |last: bool| {
        COMMANDS
            .iter()
            .filter(move |(name, ..)| LAST.contains(name) == last)
            .map(|(name, args, desc)| Item {
                label: if args.is_empty() {
                    name.to_string()
                } else {
                    format!("{name} {args}")
                },
                detail: desc.to_string(),
                insert: name.to_string(),
            })
    };
    let mut all: Vec<Item> = builtin(false)
        .chain(extra.iter().cloned())
        .chain(builtin(true))
        .collect();
    // Stable: commands never run keep the menu's own order.
    all.sort_by_key(|i| std::cmp::Reverse(used(&i.insert)));
    all
}

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub label: String,
    pub detail: String,
    /// Text that replaces the token being completed.
    pub insert: String,
}

pub struct Popup {
    pub items: Vec<Item>,
    pub selected: usize,
    /// Byte range of the token in the editor text.
    pub range: (usize, usize),
    pub kind: PopupKind,
    /// The token itself, so a menu can tell an exact match from a prefix.
    token: String,
}

impl Popup {
    pub(crate) fn new(
        items: Vec<Item>,
        range: (usize, usize),
        kind: PopupKind,
        text: &str,
    ) -> Self {
        Self {
            items,
            selected: 0,
            range,
            kind,
            token: text[range.0..range.1].to_string(),
        }
    }

    /// Whether the menu has anything for its keys to act on. An exact match, or a token that
    /// matches nothing, is passive: the slot is held so the prompt doesn't move, but Tab and Enter
    /// belong to the editor again, so Enter runs what the user actually typed rather than inserting
    /// a signature's arguments.
    pub fn takes_keys(&self) -> bool {
        !self.items.is_empty() && !self.exact()
    }

    /// Whether what's typed is already one whole command.
    fn exact(&self) -> bool {
        // Only the command itself, or it plus looser matches (names that merely contain the
        // letters): those don't make Enter insert instead of run.
        self.items.first().is_some_and(|i| i.insert == self.token)
            && !self.items[1..]
                .iter()
                .any(|i| i.insert.starts_with(&self.token))
    }

    /// What was typed for this popup.
    pub fn token(&self) -> &str {
        &self.token
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PopupKind {
    File,
    Command,
}

/// Workspace paths (respecting .gitignore), scanned in the background and rescanned when stale,
/// so files created after startup show up.
#[derive(Clone, Default)]
pub struct FileIndex {
    root: Option<PathBuf>,
    state: Arc<Mutex<IndexState>>,
}

#[derive(Default)]
struct IndexState {
    files: Arc<Vec<String>>,
    scanned_at: Option<Instant>,
    scanning: bool,
    /// A rescan was asked for while one was running: run another once it finishes.
    again: bool,
}

/// How old the index may be before typing an `@` mention rescans it.
const STALE: Duration = Duration::from_secs(5);

impl FileIndex {
    pub fn spawn(root: PathBuf) -> Self {
        let idx = Self {
            root: Some(root),
            state: Arc::default(),
        };
        idx.rescan();
        idx
    }

    #[cfg(test)]
    pub fn from(files: &[&str]) -> Self {
        let idx = Self::default();
        idx.state.lock().unwrap().files = Arc::new(files.iter().map(|s| s.to_string()).collect());
        idx
    }

    pub fn get(&self) -> Arc<Vec<String>> {
        self.state
            .lock()
            .map_or_else(|_| Arc::default(), |s| s.files.clone())
    }

    pub fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    /// Rescan in the background if the last scan is older than `STALE`. The current list stays
    /// in use until the new one is ready.
    pub fn refresh_if_stale(&self) {
        let fresh = self
            .state
            .lock()
            .is_ok_and(|s| s.scanning || s.scanned_at.is_some_and(|t| t.elapsed() < STALE));
        if !fresh {
            self.rescan();
        }
    }

    /// Rescan in the background now (e.g. after the agent may have written files).
    pub fn rescan(&self) {
        let Some(root) = self.root.clone() else {
            return;
        };
        {
            let Ok(mut s) = self.state.lock() else {
                return;
            };
            if s.scanning {
                s.again = true;
                return;
            }
            s.scanning = true;
        }
        let state = self.state.clone();
        std::thread::spawn(move || {
            loop {
                let files = Arc::new(scan(&root));
                let Ok(mut s) = state.lock() else {
                    return;
                };
                s.files = files;
                s.scanned_at = Some(Instant::now());
                if !std::mem::take(&mut s.again) {
                    s.scanning = false;
                    return;
                }
            }
        });
    }
}

fn walker(dir: &Path) -> ignore::WalkBuilder {
    let mut b = ignore::WalkBuilder::new(dir);
    // Hidden files are listed (ranked last); only git's own directory is skipped.
    b.hidden(false)
        // Only apply .gitignore files inside the repo: a parent folder's `*` (e.g. a repo checked
        // out inside another repo that ignores it) would otherwise hide everything.
        .require_git(true)
        .filter_entry(|e| e.file_name() != ".git");
    b
}

fn scan(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for entry in walker(root).build().flatten() {
        let Ok(rel) = entry.path().strip_prefix(root) else {
            continue;
        };
        if rel.as_os_str().is_empty() {
            continue;
        }
        let mut s = rel.to_string_lossy().replace('\\', "/");
        if entry.file_type().is_some_and(|t| t.is_dir()) {
            s.push('/');
        }
        out.push(s);
        if out.len() >= MAX_FILES {
            break;
        }
    }
    out
}

/// Whether any segment of `path` starts with a dot.
fn hidden(path: &str) -> bool {
    path.starts_with('.') || path.contains("/.")
}

/// The entries of `dir` (relative to `root`, ending in `/` or empty), read now so they're always
/// current. None if `dir` isn't a directory inside `root`.
fn list_dir(root: &Path, dir: &str) -> Option<Vec<String>> {
    if dir.starts_with(['/', '~']) || dir.split('/').any(|c| c == "..") {
        return None;
    }
    let path = root.join(dir);
    if !path.is_dir() {
        return None;
    }
    let entries = walker(&path)
        .max_depth(Some(1))
        .build()
        .flatten()
        .filter(|e| e.depth() == 1)
        .map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if e.file_type().is_some_and(|t| t.is_dir()) {
                format!("{dir}{name}/")
            } else {
                format!("{dir}{name}")
            }
        })
        .collect();
    Some(entries)
}

/// Subsequence match of `query` in `cand` (case-insensitive), favouring matches at segment
/// starts, consecutive runs, the file name, and shorter paths.
pub fn score(query: &str, cand: &str) -> Option<i64> {
    if query.is_empty() {
        return Some(-(cand.len() as i64) - 10 * cand.matches('/').count() as i64);
    }
    let q: Vec<char> = query.to_lowercase().chars().collect();
    let c: Vec<char> = cand.to_lowercase().chars().collect();
    let name_start = cand.trim_end_matches('/').rfind('/').map_or(0, |i| i + 1);
    let name_start = cand[..name_start].chars().count();
    let mut qi = 0;
    let mut score = 0i64;
    let mut prev: Option<usize> = None;
    for (i, ch) in c.iter().enumerate() {
        if qi < q.len() && *ch == q[qi] {
            score += 1;
            if prev == Some(i.wrapping_sub(1)) {
                score += 5;
            }
            if i == 0 || matches!(c[i - 1], '/' | '_' | '-' | '.' | ' ') {
                score += 8;
            }
            if i >= name_start {
                score += 3;
            }
            prev = Some(i);
            qi += 1;
        }
    }
    if qi < q.len() {
        return None;
    }
    let name: String = c[name_start..].iter().collect();
    if name.starts_with(&query.to_lowercase()) {
        score += 25;
    }
    Some(score * 10 - c.len() as i64)
}

fn item(path: &str) -> Item {
    Item {
        label: path.to_string(),
        detail: String::new(),
        insert: if path.contains(' ') {
            format!("@\"{path}\"")
        } else {
            format!("@{path}")
        },
    }
}

/// Paths for an `@` mention. An empty query lists the workspace root and one with a `/` lists
/// that directory, read from disk (folders first, then files, hidden ones last); otherwise it's a
/// fuzzy match over the whole workspace.
pub fn files(index: &FileIndex, query: &str) -> Vec<Item> {
    let dir = query
        .rfind('/')
        .map(|i| &query[..=i])
        .or(query.is_empty().then_some(""));
    if let Some(dir) = dir
        && let Some(root) = index.root()
        && let Some(entries) = list_dir(root, dir)
    {
        let name = &query[dir.len()..];
        let show_hidden = name.starts_with('.');
        let mut hits: Vec<(i64, String)> = entries
            .into_iter()
            .filter_map(|e| {
                let entry = e[dir.len()..].trim_end_matches('/');
                let s = if name.is_empty() {
                    i64::from(e.ends_with('/')) * 1000
                } else {
                    score(name, entry)?
                };
                let penalty = if !show_hidden && entry.starts_with('.') {
                    2000
                } else {
                    0
                };
                Some((s - penalty, e))
            })
            .collect();
        hits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        return hits.iter().take(MAX_ITEMS).map(|(_, p)| item(p)).collect();
    }
    let all = index.get();
    let show_hidden = query.starts_with('.') || query.contains("/.");
    let mut hits: Vec<(i64, &String)> = all
        .iter()
        .filter_map(|f| {
            let s = score(query, f)?;
            let penalty = if !show_hidden && hidden(f) { 2000 } else { 0 };
            Some((s - penalty, f))
        })
        .collect();
    hits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    hits.into_iter()
        .take(MAX_ITEMS)
        .map(|(_, f)| item(f))
        .collect()
}

/// Commands for settings (they are rows of `/config` too), kept out of the menu until their name
/// is typed so the menu lists things to do, not things to configure. Owl addition.
pub const SETTINGS_ONLY: &[&str] = &[
    "/terse",
    "/vim",
    "/sign",
    "/autocompact",
    "/details",
    "/sandbox",
    "/effort",
];

/// Other names for a command: what Claude Code and Codex call it. Typing one lands on the
/// command's own row, which says so; the menu never lists them apart, so there is one row per
/// thing. Owl addition.
pub const ALIASES: &[(&str, &str)] = &[
    ("/sessions", "/resume"),
    ("/continue", "/resume"),
    ("/resume-claude", "/resume"),
    ("/resume-codex", "/resume"),
    ("/side", "/btw"),
    ("/diff", "/review"),
    ("/branch", "/fork"),
    ("/cost", "/usage"),
    ("/stats", "/usage"),
    ("/doctor", "/vet"),
    ("/info", "/status"),
    ("/session-info", "/status"),
    ("/settings", "/config"),
    ("/remember", "/memory"),
    ("/trace", "/verify"),
];

/// Commands, in `ordered` order, that start with `prefix`. All of them: the menu windows them to
/// `MENU_ROWS`, so the count it reports is the number that match, not the number on screen.
pub fn commands(prefix: &str, extra: &[Item]) -> Vec<Item> {
    let all = ordered(extra);
    let want = prefix.trim_start_matches('/').to_lowercase();
    if want.is_empty() {
        // The settings that are set once and left alone are in `/config`; their commands work
        // and show once you type their name.
        return all
            .into_iter()
            .filter(|i| !SETTINGS_ONLY.contains(&i.insert.as_str()))
            .collect();
    }
    // Names that start with it first, as before; then names that contain it, then names with its
    // letters in order ("rsm" finds /resume), then descriptions that mention it. Owl addition.
    let rank = |i: &Item| -> (Option<u8>, Option<&'static str>) {
        let name = i.insert.trim_start_matches('/').to_lowercase();
        let by_name = if name.starts_with(&want) {
            Some(0)
        } else if name.contains(&want) {
            Some(1)
        } else if want.len() >= 3 && subsequence(&name, &want) {
            Some(2)
        } else if want.len() >= 3 && i.detail.to_lowercase().contains(&want) {
            Some(3)
        } else {
            None
        };
        // The other names it goes by: typing one lands on this row.
        let by_alias = ALIASES
            .iter()
            .filter(|(_, c)| *c == i.insert)
            .filter_map(|(a, _)| {
                let n = a.trim_start_matches('/');
                if n.starts_with(&want) {
                    Some((0, *a))
                } else if n.contains(&want) {
                    Some((1, *a))
                } else {
                    None
                }
            })
            .min_by_key(|(r, _)| *r);
        match (by_name, by_alias) {
            (Some(n), Some((r, a))) if r < n => (Some(r), Some(a)),
            (None, Some((r, a))) => (Some(r), Some(a)),
            (n, _) => (n, None),
        }
    };
    let mut ranked: Vec<(u8, Item)> = all
        .into_iter()
        .filter_map(|mut i| {
            let (r, alias) = rank(&i);
            if let Some(a) = alias {
                i.detail = format!("{}  · also {a}", i.detail);
            }
            r.map(|r| (r, i))
        })
        .collect();
    // Stable: within a rank the menu's own order stays.
    // An exact name leads, so `/mode` + Enter picks `/mode`, not `/model` (which comes first in the
    // table). Owl addition.
    ranked.sort_by_key(|(r, i)| {
        let exact = i.insert.trim_start_matches('/').eq_ignore_ascii_case(&want);
        (u8::from(!exact), *r)
    });
    ranked.into_iter().map(|(_, i)| i).collect()
}

/// Every char of `want`, in order, somewhere in `text`.
pub fn subsequence(text: &str, want: &str) -> bool {
    let mut w = want.chars();
    let mut next = w.next();
    for c in text.chars() {
        if Some(c) == next {
            next = w.next();
        }
    }
    next.is_none()
}

/// Which chars of `label` the typed `token` picked out, for drawing them marked. Greedy: the
/// first place each letter can go, after the leading `/`.
pub fn matched(label: &str, token: &str) -> Vec<bool> {
    let want: Vec<char> = token
        .trim_start_matches('/')
        .to_lowercase()
        .chars()
        .collect();
    let mut at = 0;
    let mut seen_slash = false;
    label
        .chars()
        .map(|c| {
            if !seen_slash && c == '/' {
                seen_slash = true;
                return false;
            }
            if at < want.len() && c.to_lowercase().next() == Some(want[at]) {
                at += 1;
                true
            } else {
                false
            }
        })
        .collect()
}

/// Where the menu starts in `items`, and how many it shows, so that `selected` is on screen. The
/// window runs forward from the selection, so it sits on the window's first row and what comes
/// next is visible below it.
///
/// `rows` is the space the menu has, marker row included; `marker` is whether it will spend one.
/// Returns at least one item whenever there are items, so a selection is never hidden behind a
/// `+N more`.
pub fn window(items: usize, selected: usize, rows: usize, marker: bool) -> (usize, usize) {
    if items == 0 || rows == 0 {
        return (0, 0);
    }
    let room = if marker {
        rows.saturating_sub(1).max(1)
    } else {
        rows.max(1)
    };
    let room = room.min(items);
    (selected.min(items - room), room)
}

/// The popup for the token under the cursor, if any.
/// A word that can be a slash command: it starts with one `/` and has no other, so a path such as
/// `/tmp/x` is just text.
pub fn is_command_word(word: &str) -> bool {
    word.starts_with('/') && !word.starts_with("//") && !word[1..].contains('/')
}

pub fn popup(text: &str, cursor: usize, index: &FileIndex, extra: &[Item]) -> Option<Popup> {
    let before = &text[..cursor];
    let start = before.rfind(char::is_whitespace).map_or(0, |i| {
        i + before[i..].chars().next().map_or(1, char::len_utf8)
    });
    let end = text[cursor..]
        .find(char::is_whitespace)
        .map_or(text.len(), |i| cursor + i);
    let token = &text[start..cursor];
    if start == 0 && is_command_word(&text[start..end]) && token.starts_with('/') {
        let items = commands(token, extra);
        return Some(Popup::new(items, (start, end), PopupKind::Command, text));
    }
    let query = token.strip_prefix('@')?;
    let query = query.trim_start_matches('"');
    index.refresh_if_stale();
    let items = files(index, query);
    Some(Popup::new(items, (start, end), PopupKind::File, text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_exact_command_name_leads_the_menu() {
        let names =
            |t: &str| -> Vec<String> { commands(t, &[]).into_iter().map(|i| i.insert).collect() };
        assert_eq!(names("/mode")[0], "/mode");
        assert_eq!(names("/mode")[1], "/model");
        assert_eq!(names("/plan")[0], "/plan");
    }

    #[test]
    fn fuzzy_prefers_file_names_and_segments() {
        let idx = FileIndex::from(&[
            "crates/lumo-tui/src/app.rs",
            "crates/lumo-core/src/agent.rs",
            "docs/PLAN.md",
            "crates/lumo-tui/src/markdown.rs",
            "apps/readme.txt",
        ]);
        let labels =
            |q: &str| -> Vec<String> { files(&idx, q).into_iter().map(|i| i.label).collect() };
        assert_eq!(labels("app")[0], "crates/lumo-tui/src/app.rs");
        assert_eq!(labels("agent")[0], "crates/lumo-core/src/agent.rs");
        assert_eq!(labels("plan"), ["docs/PLAN.md"]);
        assert_eq!(labels("tuimd")[0], "crates/lumo-tui/src/markdown.rs");
        assert!(labels("zzz").is_empty());
    }

    fn wait_for(idx: &FileIndex, path: &str) {
        for _ in 0..200 {
            if idx.get().iter().any(|f| f == path) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("{path} never showed up in {:?}", idx.get());
    }

    fn labels(idx: &FileIndex, q: &str) -> Vec<String> {
        files(idx, q).into_iter().map(|i| i.label).collect()
    }

    #[test]
    fn slash_lists_the_directory_from_disk() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join(".gitignore"), "target/\n").unwrap();
        for d in ["src/ui", "src/.cache", "target"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        for f in ["src/main.rs", "src/lib.rs", "src/.env"] {
            std::fs::write(root.join(f), "").unwrap();
        }
        let idx = FileIndex::spawn(root.to_path_buf());
        wait_for(&idx, "src/main.rs");
        assert_eq!(
            labels(&idx, "src/"),
            [
                "src/ui/",
                "src/lib.rs",
                "src/main.rs",
                "src/.cache/",
                "src/.env"
            ],
            "folders first, hidden last"
        );
        assert_eq!(labels(&idx, "src/ma"), ["src/main.rs"]);
        assert_eq!(labels(&idx, "src/.e")[0], "src/.env");
        assert_eq!(
            labels(&idx, ""),
            ["src/", ".gitignore"],
            "the root, like `src/`"
        );
        assert!(
            !labels(&idx, "targ").contains(&"target/".to_string()),
            "ignored"
        );
        assert!(!labels(&idx, ".gi").iter().any(|l| l.starts_with(".git/")));
        assert_eq!(labels(&idx, ".gi"), [".gitignore"]);

        // New files: listed at once in their folder, and found by fuzzy search after a rescan.
        std::fs::write(root.join("src/ui/new_view.rs"), "").unwrap();
        assert_eq!(labels(&idx, "src/ui/"), ["src/ui/new_view.rs"]);
        idx.rescan();
        wait_for(&idx, "src/ui/new_view.rs");
        assert_eq!(labels(&idx, "newview")[0], "src/ui/new_view.rs");

        // A folder outside the workspace or that doesn't exist (a typo) falls back to fuzzy matching.
        assert!(labels(&idx, "../").is_empty());
        assert_eq!(labels(&idx, "sr/main")[0], "src/main.rs");
    }

    #[test]
    fn parent_gitignore_outside_the_repo_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".gitignore"), "*\n").unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/main.rs"), "").unwrap();
        let mut got = scan(&repo);
        got.sort();
        assert_eq!(got, ["src/", "src/main.rs"]);
    }

    #[test]
    fn a_path_is_not_a_command() {
        let idx = FileIndex::from(&[]);
        for text in [
            "/tmp/claude-1000/s/5460",
            "/home/hubris",
            "/etc/hosts and more",
        ] {
            assert!(popup(text, text.len(), &idx, &[]).is_none(), "{text}");
            assert!(!is_command_word(text.split(' ').next().unwrap()), "{text}");
        }
        assert!(popup("/mod", 4, &idx, &[]).is_some());
        assert!(is_command_word("/model"));
        assert!(!is_command_word("//comment"));
    }

    #[test]
    fn popup_detects_tokens() {
        let idx = FileIndex::from(&["src/main.rs", "my notes.md"]);
        let p = popup("look at @ma", 11, &idx, &[]).unwrap();
        assert_eq!(p.kind, PopupKind::File);
        assert_eq!(p.range, (8, 11));
        assert_eq!(p.items[0].insert, "@src/main.rs");
        assert_eq!(
            popup("@notes", 6, &idx, &[]).unwrap().items[0].insert,
            "@\"my notes.md\""
        );
        assert!(popup("email me@x", 10, &idx, &[]).is_none());
        let c = popup("/mo", 3, &idx, &[]).unwrap();
        assert_eq!(c.kind, PopupKind::Command);
        assert_eq!(
            c.items
                .iter()
                .map(|i| i.insert.as_str())
                .collect::<Vec<_>>(),
            ["/model", "/mode", "/memory"]
        );
        let extra = [Item {
            label: "/whoami".into(),
            detail: String::new(),
            insert: "/whoami".into(),
        }];
        let all: Vec<_> = ordered(&extra).into_iter().map(|i| i.insert).collect();
        assert_eq!(all.first().map(String::as_str), Some("/help"));
        assert_eq!(
            &all[all.len() - 3..],
            ["/whoami", "/clear", "/exit"],
            "the front end's commands go before clearing and quitting"
        );
        // A fully typed command keeps the menu's slot so the prompt doesn't move, but the menu is
        // passive: Enter runs what is typed rather than inserting the signature's arguments.
        let exact = popup("/exit", 5, &idx, &[]).expect("slot held");
        assert_eq!(exact.items.len(), 1);
        assert!(!exact.takes_keys());
        // A token that matches nothing holds the slot too, but passively: its keys are the
        // editor's again, and Enter sends what is typed.
        let none = popup("/forx", 5, &idx, &[]).expect("slot held");
        assert!(none.items.is_empty());
        assert!(!none.takes_keys());
        assert!(popup("say /mo", 7, &idx, &[]).is_none());
    }

    #[test]
    fn the_window_holds_the_selection() {
        // A six-row slot spending one row on the marker shows five items, and the window runs
        // forward from the selection, held at the far end of the list.
        let w = |items, sel| window(items, sel, MENU_ROWS, true);
        assert_eq!(w(27, 0), (0, 5), "the head of the list leads");
        assert_eq!(w(27, 4), (4, 5));
        assert_eq!(w(27, 20), (20, 5), "mid-list it starts at the selection");
        assert_eq!(w(27, 26), (22, 5), "the last item ends the window");
        // Six matches in a six-row slot: the marker is reserved, so one is counted as more.
        assert_eq!(w(6, 0), (0, 5));
        assert_eq!(w(6, 5), (1, 5), "the last of them still shows");
        // All six fit, so no row is spent counting nothing.
        assert_eq!(window(6, 0, MENU_ROWS, false), (0, 6));
        assert_eq!(
            window(3, 0, MENU_ROWS, false),
            (0, 3),
            "fewer items than rows"
        );
        // One row still shows the selection rather than only `+N more`.
        assert_eq!(window(27, 13, 1, true), (13, 1));
        assert_eq!(window(0, 0, MENU_ROWS, false), (0, 0), "nothing to show");
        // Whatever the selection, it lands inside the window, and the window stays in the list.
        for sel in 0..27 {
            let (from, shown) = w(27, sel);
            assert!(shown >= 1, "{sel} got no rows at all");
            assert!(
                sel >= from && sel < from + shown,
                "{sel} fell outside {from}..{}",
                from + shown
            );
            assert!(from + shown <= 27, "{sel}'s window runs past the end");
        }
    }
}
