//! Mods: what plugins add to the UI. A plugin's `ui` section names commands whose output becomes
//! a segment of the status line, a band of lines above the prompt, or a side pane (full screen
//! only), and slash commands that run without the model. The commands run now and then, and
//! again when a turn ends, with the session's state as JSON on stdin.
//!
//! Anything can also push to the UI through a socket whose path is in `$LUMO_SOCKET`, one JSON
//! [`Message`] per line (`lumo ui` sends them): toasts, status, band and pane contents, and
//! messages for the agent. Other sessions send theirs to it too (`lumo_core::peers`). The
//! socket only lets in the user who runs Lumo Code.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lumo_core::plugins::{Plugin, UiCommand, Widget};
use ratatui::text::Line;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::AsyncWriteExt;
use tokio::sync::{Notify, mpsc::UnboundedSender, watch};
use tokio::task::JoinHandle;

use crate::text::ansi_line;

const TIMEOUT: Duration = Duration::from_secs(10);
const TOAST_FOR: Duration = Duration::from_secs(4);
/// The most lines all the bands show together.
pub const MAX_BAND_LINES: usize = 8;
const MAX_PANE_LINES: usize = 500;
const MAX_ERROR_LINES: usize = 20;

/// One line pushed through the socket.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Message {
    /// A note that shows above the prompt for a few seconds.
    Toast {
        text: String,
        #[serde(default, skip_serializing_if = "is_false")]
        error: bool,
    },
    /// The plugin's segment of the status line; empty hides it.
    Status {
        plugin: String,
        #[serde(default)]
        text: String,
    },
    /// The plugin's lines above the prompt; none hides them.
    Band {
        plugin: String,
        #[serde(default)]
        lines: Vec<String>,
    },
    /// The plugin's side pane.
    Pane {
        plugin: String,
        #[serde(default)]
        lines: Vec<String>,
    },
    /// Show (or hide) a plugin's pane.
    Open {
        plugin: String,
        #[serde(default = "yes")]
        open: bool,
    },
    /// A message for the agent, as if the user had typed it: it runs once the current turn
    /// ends, or (`steer`) joins it.
    Send {
        text: String,
        #[serde(default, skip_serializing_if = "is_false")]
        steer: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plugin: Option<String>,
    },
    /// A message from another session (`peers__send`).
    Peer(lumo_core::peers::Letter),
    /// A session this one asked about went idle, or ended.
    PeerIdle { from: String },
}

/// A pushed message that's for the agent or the session, not the UI.
#[derive(Debug, PartialEq)]
pub enum Push {
    /// From a plugin or a script: as if the user had typed it.
    Send {
        text: String,
        steer: bool,
        plugin: Option<String>,
    },
    Peer(lumo_core::peers::Letter),
    PeerIdle {
        from: String,
    },
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn yes() -> bool {
    true
}

/// Something for the UI from a plugin.
#[derive(Debug)]
pub enum Update {
    Message(Message),
    /// What a widget's command printed (or why it failed).
    Output {
        plugin: String,
        kind: Kind,
        out: Result<String, String>,
    },
    /// A plugin's slash command finished.
    Done {
        command: String,
        out: Result<String, String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Status,
    Band,
    Pane,
}

/// What a plugin shows.
#[derive(Debug, Default)]
struct Shown {
    status: Option<Line<'static>>,
    band: Vec<Line<'static>>,
    pane: Vec<Line<'static>>,
    /// The pane has something to show, from a command or a push.
    has_pane: bool,
}

/// A slash command from a plugin.
#[derive(Debug, Clone)]
pub struct PluginCommand {
    pub plugin: String,
    pub spec: UiCommand,
    env: BTreeMap<String, String>,
}

#[derive(Default)]
pub struct Mods {
    tx: Option<UnboundedSender<Update>>,
    root: PathBuf,
    /// The session's state, for the commands' stdin.
    state: Option<watch::Sender<Value>>,
    /// The pane on screen, so only its command runs.
    open: Option<watch::Sender<Option<String>>>,
    poke: Arc<Notify>,
    tasks: Vec<JoinHandle<()>>,
    /// By plugin, in the order they were loaded.
    shown: Vec<(String, Shown)>,
    /// Plugins with a pane, and its heading and width.
    panes: Vec<(String, String, Option<usize>)>,
    pane: Option<String>,
    commands: Vec<PluginCommand>,
    toasts: Vec<(String, bool, Instant)>,
}

impl Drop for Mods {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Mods {
    pub fn set_sender(&mut self, tx: UnboundedSender<Update>) {
        self.tx = Some(tx);
    }

    pub fn sender(&self) -> Option<UnboundedSender<Update>> {
        self.tx.clone()
    }

    fn stop(&mut self) {
        for t in self.tasks.drain(..) {
            t.abort();
        }
    }

    /// Start (again) the widgets of `plugins`, run in `root`. What was pushed stays.
    pub fn start(&mut self, plugins: &[Plugin], root: &Path) {
        self.stop();
        self.root = root.to_path_buf();
        self.commands.clear();
        self.panes.clear();
        let pushed: Vec<String> = self
            .shown
            .iter()
            .filter(|(_, s)| s.has_pane)
            .map(|(n, _)| n.clone())
            .collect();
        self.shown.clear();
        for p in plugins {
            self.commands
                .extend(p.ui.commands.iter().map(|c| PluginCommand {
                    plugin: p.name.clone(),
                    spec: c.clone(),
                    env: p.env.clone(),
                }));
            if let Some(w) = &p.ui.pane {
                let title = w.title.clone().unwrap_or_else(|| p.name.clone());
                self.panes.push((p.name.clone(), title, w.width));
            }
        }
        for name in pushed {
            if !self.panes.iter().any(|(n, ..)| *n == name) {
                self.panes.push((name.clone(), name, None));
            }
        }
        if self
            .pane
            .as_ref()
            .is_some_and(|p| !self.panes.iter().any(|(n, ..)| n == p))
        {
            self.pane = None;
        }
        let Some(tx) = self.tx.clone() else { return };
        let state = self
            .state
            .get_or_insert_with(|| watch::channel(Value::Null).0)
            .clone();
        let open = self
            .open
            .get_or_insert_with(|| watch::channel(None).0)
            .clone();
        open.send_replace(self.pane.clone());
        for p in plugins {
            for (kind, w) in [
                (Kind::Status, &p.ui.status),
                (Kind::Band, &p.ui.band),
                (Kind::Pane, &p.ui.pane),
            ] {
                let Some(w) = w.clone() else { continue };
                let job = Job {
                    plugin: p.name.clone(),
                    kind,
                    widget: w,
                    env: p.env.clone(),
                    root: root.to_path_buf(),
                };
                self.tasks.push(tokio::spawn(job.poll(
                    state.subscribe(),
                    open.subscribe(),
                    self.poke.clone(),
                    tx.clone(),
                )));
            }
        }
    }

    /// The session's state changed: the commands get it next time they run.
    pub fn set_state(&mut self, state: Value) {
        if let Some(s) = &self.state {
            s.send_replace(state);
        }
    }

    /// Run every widget now, e.g. because a turn ended.
    pub fn poke(&self) {
        self.poke.notify_waiters();
    }

    fn shown(&mut self, plugin: &str) -> &mut Shown {
        let i = match self.shown.iter().position(|(n, _)| n == plugin) {
            Some(i) => i,
            None => {
                self.shown.push((plugin.to_string(), Shown::default()));
                self.shown.len() - 1
            }
        };
        &mut self.shown[i].1
    }

    /// Apply a widget's output or a pushed message. Returns a message for the agent or the
    /// session, if it was one.
    pub fn apply(&mut self, u: Update) -> Option<Push> {
        match u {
            Update::Output { plugin, kind, out } => {
                let lines: Vec<Line<'static>> = match out {
                    Ok(text) => text.lines().map(ansi_line).collect(),
                    // One line: it shares the status line or a band with others.
                    Err(e) => vec![Line::styled(
                        format!("⚠ {plugin}: {}", e.lines().next().unwrap_or_default()),
                        crate::theme::muted().fg(crate::theme::warn()),
                    )],
                };
                self.show(&plugin, kind, lines);
            }
            Update::Message(m) => match m {
                Message::Toast { text, error } => self.toast(text, !error),
                Message::Status { plugin, text } => {
                    self.show(&plugin, Kind::Status, text.lines().map(ansi_line).collect())
                }
                Message::Band { plugin, lines } => {
                    let lines = lines
                        .iter()
                        .flat_map(|l| l.lines())
                        .map(ansi_line)
                        .collect();
                    self.show(&plugin, Kind::Band, lines)
                }
                Message::Pane { plugin, lines } => {
                    if !self.panes.iter().any(|(n, ..)| *n == plugin) {
                        self.panes.push((plugin.clone(), plugin.clone(), None));
                    }
                    let lines = lines
                        .iter()
                        .flat_map(|l| l.lines())
                        .map(ansi_line)
                        .collect();
                    self.show(&plugin, Kind::Pane, lines);
                    self.shown(&plugin).has_pane = true;
                }
                Message::Open { plugin, open } => {
                    if open && self.panes.iter().any(|(n, ..)| *n == plugin) {
                        self.set_pane(Some(plugin));
                    } else if !open && self.pane.as_deref() == Some(plugin.as_str()) {
                        self.set_pane(None);
                    }
                }
                Message::Send {
                    text,
                    steer,
                    plugin,
                } => {
                    return Some(Push::Send {
                        text,
                        steer,
                        plugin,
                    });
                }
                Message::Peer(letter) => return Some(Push::Peer(letter)),
                Message::PeerIdle { from } => return Some(Push::PeerIdle { from }),
            },
            Update::Done { .. } => {}
        }
        None
    }

    fn show(&mut self, plugin: &str, kind: Kind, mut lines: Vec<Line<'static>>) {
        let s = self.shown(plugin);
        match kind {
            Kind::Status => s.status = lines.into_iter().find(|l| !l.spans.is_empty()),
            Kind::Band => s.band = lines,
            Kind::Pane => {
                lines.truncate(MAX_PANE_LINES);
                s.pane = lines;
            }
        }
    }

    pub fn toast(&mut self, text: String, ok: bool) {
        self.toasts.push((text, ok, Instant::now()));
    }

    /// Toasts still showing; the ones that have had their time go.
    pub fn toasts(&mut self) -> Vec<(String, bool)> {
        self.toasts.retain(|t| t.2.elapsed() < TOAST_FOR);
        self.toasts.iter().map(|t| (t.0.clone(), t.1)).collect()
    }

    /// Something on screen will go by itself, so it needs redrawing.
    pub fn animating(&self) -> bool {
        !self.toasts.is_empty()
    }

    /// The status line segments, in plugin order.
    pub fn status(&self) -> impl Iterator<Item = &Line<'static>> {
        self.shown.iter().filter_map(|(_, s)| s.status.as_ref())
    }

    /// The bands' lines, at most [`MAX_BAND_LINES`], each band at most its `max_lines`.
    pub fn band(&self, max: &dyn Fn(&str) -> Option<usize>) -> Vec<Line<'static>> {
        self.shown
            .iter()
            .flat_map(|(n, s)| s.band.iter().take(max(n).unwrap_or(3)))
            .take(MAX_BAND_LINES)
            .cloned()
            .collect()
    }

    /// Plugins with a pane: name, heading, width.
    pub fn panes(&self) -> &[(String, String, Option<usize>)] {
        &self.panes
    }

    /// The open pane: its heading, width and lines.
    pub fn pane(&self) -> Option<(&str, Option<usize>, &[Line<'static>])> {
        let name = self.pane.as_deref()?;
        let (_, title, width) = self.panes.iter().find(|(n, ..)| n == name)?;
        let lines = self
            .shown
            .iter()
            .find(|(n, _)| n == name)
            .map_or(&[][..], |(_, s)| &s.pane[..]);
        Some((title, *width, lines))
    }

    pub fn open_pane(&self) -> Option<&str> {
        self.pane.as_deref()
    }

    pub fn set_pane(&mut self, pane: Option<String>) {
        self.pane = pane;
        if let Some(o) = &self.open {
            o.send_replace(self.pane.clone());
        }
    }

    /// Show the next plugin's pane, or none after the last.
    pub fn cycle_pane(&mut self) {
        let next = match &self.pane {
            None => self.panes.first(),
            Some(p) => self.panes.iter().skip_while(|(n, ..)| n != p).nth(1),
        };
        self.set_pane(next.map(|(n, ..)| n.clone()));
    }

    pub fn commands(&self) -> &[PluginCommand] {
        &self.commands
    }

    /// Start the plugin command `/name arg`; it reports back with [`Update::Done`]. False if
    /// there's no such command.
    pub fn run_command(&self, name: &str, arg: &str, state: Value) -> bool {
        let Some(c) = self.commands.iter().find(|c| c.spec.name == name) else {
            return false;
        };
        let Some(tx) = self.tx.clone() else {
            return true;
        };
        let mut env = c.env.clone();
        env.insert("LUMO_ARGS".into(), arg.to_string());
        let (command, root) = (c.spec.command.clone(), self.root.clone());
        let timeout = c.spec.timeout_ms.map_or(TIMEOUT * 3, Duration::from_millis);
        let name = format!("/{name}");
        tokio::spawn(async move {
            let out = run(&command, &env, &root, &state, timeout).await;
            let _ = tx.send(Update::Done { command: name, out });
        });
        true
    }
}

/// A widget's command, run over and over.
struct Job {
    plugin: String,
    kind: Kind,
    widget: Widget,
    env: BTreeMap<String, String>,
    root: PathBuf,
}

impl Job {
    fn every(&self) -> Duration {
        let default = match self.kind {
            Kind::Pane => 2.0,
            Kind::Status | Kind::Band => 10.0,
        };
        Duration::from_secs_f64(self.widget.every.unwrap_or(default).clamp(0.25, 86_400.0))
    }

    async fn poll(
        self,
        state: watch::Receiver<Value>,
        mut open: watch::Receiver<Option<String>>,
        poke: Arc<Notify>,
        tx: UnboundedSender<Update>,
    ) {
        let timeout = self
            .widget
            .timeout_ms
            .map_or(TIMEOUT, Duration::from_millis);
        let mut last = None;
        loop {
            if self.kind == Kind::Pane
                && open
                    .wait_for(|o| o.as_deref() == Some(self.plugin.as_str()))
                    .await
                    .is_err()
            {
                return;
            }
            let input = state.borrow().clone();
            let out = run(&self.widget.command, &self.env, &self.root, &input, timeout).await;
            if last.as_ref() != Some(&out) {
                last = Some(out.clone());
                let u = Update::Output {
                    plugin: self.plugin.clone(),
                    kind: self.kind,
                    out,
                };
                if tx.send(u).is_err() {
                    return;
                }
            }
            tokio::select! {
                _ = tokio::time::sleep(self.every()) => {}
                _ = poke.notified() => {}
                _ = open.changed(), if self.kind == Kind::Pane => {}
            }
        }
    }
}

/// Run `command` in `root` with `input` on stdin; what it printed, trimmed at the end.
async fn run(
    command: &str,
    env: &BTreeMap<String, String>,
    root: &Path,
    input: &Value,
    timeout: Duration,
) -> Result<String, String> {
    // Owl: inside the OS sandbox when the user put mods in it.
    let mut cmd = lumo_tools::sandbox::confine_part(
        lumo_tools::sandbox::Part::Mods,
        lumo_tools::shell_command(command),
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
        .envs(env)
        .kill_on_drop(true);
    lumo_tools::detach(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let mut stdin = child.stdin.take().ok_or("couldn't write to its input")?;
    let input = input.to_string();
    tokio::spawn(async move {
        let _ = stdin.write_all(input.as_bytes()).await;
    });
    let out = tokio::time::timeout(timeout, child.wait_with_output())
        .await
        .map_err(|_| format!("timed out after {}s", timeout.as_secs_f64()))?
        .map_err(|e| e.to_string())?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim_end().to_string();
    if out.status.success() {
        Ok(stdout)
    } else {
        // All of stderr (a program's error often spans lines), or else stdout.
        let err = match String::from_utf8_lossy(&out.stderr).trim() {
            "" => stdout,
            e => e.to_string(),
        };
        let err: Vec<&str> = err.lines().filter(|l| !l.trim().is_empty()).collect();
        Err(match (out.status.code(), err.is_empty()) {
            (_, false) => err[..err.len().min(MAX_ERROR_LINES)].join("\n"),
            (Some(c), true) => format!("exit {c}"),
            (None, true) => "killed by a signal".into(),
        })
    }
}

/// Where this process's socket goes.
pub fn socket_path() -> PathBuf {
    lumo_core::lumo_home()
        .join("run")
        .join(format!("ui-{}.sock", std::process::id()))
}

/// The socket, listening; it goes when this is dropped.
pub struct Socket {
    path: PathBuf,
    task: JoinHandle<()>,
}

impl Drop for Socket {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Listen at `path` and pass what arrives to `tx`.
#[cfg(unix)]
pub fn listen(path: &Path, tx: UnboundedSender<Update>) -> std::io::Result<Socket> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    use tokio::io::{AsyncBufReadExt, BufReader};

    if let Some(dir) = path.parent() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let _ = std::fs::remove_file(path);
    let listener = tokio::net::UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    let task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let tx = tx.clone();
            tokio::spawn(async move {
                let (read, mut write) = stream.into_split();
                let mut lines = BufReader::new(read).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if line.trim().is_empty() {
                        continue;
                    }
                    let reply = match serde_json::from_str::<Message>(&line) {
                        Ok(m) => match tx.send(Update::Message(m)) {
                            Ok(()) => serde_json::json!({ "ok": true }),
                            Err(_) => return,
                        },
                        Err(e) => serde_json::json!({ "ok": false, "error": e.to_string() }),
                    };
                    if write
                        .write_all(format!("{reply}\n").as_bytes())
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
            });
        }
    });
    Ok(Socket {
        path: path.to_path_buf(),
        task,
    })
}

#[cfg(not(unix))]
pub fn listen(_path: &Path, _tx: UnboundedSender<Update>) -> std::io::Result<Socket> {
    Err(std::io::Error::other("needs a Unix socket"))
}

/// A plugin whose `ui` section is `ui`.
#[cfg(test)]
pub(crate) fn test_plugin(name: &str, ui: Value) -> Plugin {
    Plugin {
        name: name.into(),
        version: None,
        description: String::new(),
        scope: lumo_core::context::Scope::User,
        dir: PathBuf::new(),
        source: None,
        options: Default::default(),
        mcp: vec![],
        hooks: vec![],
        tools: vec![],
        skills: vec![],
        prompts: vec![],
        ui: serde_json::from_value(ui).unwrap(),
        env: [("LUMO_PLUGIN".to_string(), name.to_string())].into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::plain;

    async fn next(rx: &mut tokio::sync::mpsc::UnboundedReceiver<Update>) -> Update {
        tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("an update")
            .expect("open")
    }

    #[tokio::test]
    async fn widgets_run_with_the_state_and_show_what_they_print() {
        let d = tempfile::tempdir().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut mods = Mods::default();
        mods.set_sender(tx);
        let p = test_plugin(
            "web",
            serde_json::json!({
                "status": { "command": "printf '\\033[32m%s\\033[0m tabs' \"$(cat | sed 's/.*\"tabs\":\\([0-9]*\\).*/\\1/')\"" },
                "band": { "command": "printf 'one\\ntwo\\nthree\\nfour\\n'", "max_lines": 2 },
                "pane": { "command": "echo \"pane of $LUMO_PLUGIN\"", "title": "Browser", "width": 30 },
            }),
        );
        mods.start(std::slice::from_ref(&p), d.path());
        mods.set_state(serde_json::json!({ "tabs": 3 }));
        mods.poke();
        // The first run may have had no state yet; the poke runs it again with it.
        while mods.status().map(plain).collect::<Vec<_>>() != ["3 tabs"]
            || mods.band(&|_| Some(2)).is_empty()
        {
            let u = next(&mut rx).await;
            if let Update::Output {
                kind: Kind::Pane, ..
            } = u
            {
                panic!("the pane's command ran while it was closed");
            }
            mods.apply(u);
        }
        let band: Vec<String> = mods.band(&|_| Some(2)).iter().map(plain).collect();
        assert_eq!(band, ["one", "two"]);

        assert!(mods.pane().is_none());
        mods.cycle_pane();
        assert_eq!(mods.open_pane(), Some("web"));
        loop {
            mods.apply(next(&mut rx).await);
            if mods.pane().is_some_and(|(_, _, l)| !l.is_empty()) {
                break;
            }
        }
        let (title, width, lines) = mods.pane().unwrap();
        assert_eq!((title, width), ("Browser", Some(30)));
        assert_eq!(plain(&lines[0]), "pane of web");
        mods.cycle_pane();
        assert_eq!(mods.open_pane(), None);
    }

    #[tokio::test]
    async fn commands_get_their_arguments_and_failures_say_why() {
        let d = tempfile::tempdir().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut mods = Mods::default();
        mods.set_sender(tx);
        let p = test_plugin(
            "web",
            serde_json::json!({ "commands": [
                { "name": "browser", "args": "[url]", "command": "echo \"opening $LUMO_ARGS\"" },
                { "name": "broken", "command": "echo nope >&2; echo 'see --help' >&2; exit 3" },
            ]}),
        );
        mods.start(&[p], d.path());
        assert_eq!(mods.commands().len(), 2);
        assert!(!mods.run_command("missing", "", Value::Null));
        assert!(mods.run_command("browser", "https://example.com", Value::Null));
        match next(&mut rx).await {
            Update::Done { command, out } => {
                assert_eq!(command, "/browser");
                assert_eq!(out.unwrap(), "opening https://example.com");
            }
            u => panic!("{u:?}"),
        }
        mods.run_command("broken", "", Value::Null);
        match next(&mut rx).await {
            Update::Done { out, .. } => assert_eq!(out.unwrap_err(), "nope\nsee --help"),
            u => panic!("{u:?}"),
        }
    }

    #[test]
    fn pushed_messages_show_and_sends_go_to_the_agent() {
        let mut mods = Mods::default();
        let push = |mods: &mut Mods, v: Value| {
            mods.apply(Update::Message(serde_json::from_value(v).unwrap()))
        };
        push(
            &mut mods,
            serde_json::json!({ "type": "status", "plugin": "ci", "text": "✓ green" }),
        );
        push(
            &mut mods,
            serde_json::json!({ "type": "toast", "text": "deployed" }),
        );
        push(
            &mut mods,
            serde_json::json!({ "type": "pane", "plugin": "ci", "lines": ["job 1", "job 2"] }),
        );
        push(
            &mut mods,
            serde_json::json!({ "type": "open", "plugin": "ci" }),
        );
        assert_eq!(mods.status().map(plain).collect::<Vec<_>>(), ["✓ green"]);
        assert_eq!(mods.toasts(), [("deployed".to_string(), true)]);
        assert_eq!(mods.pane().unwrap().2.len(), 2);
        let sent = push(
            &mut mods,
            serde_json::json!({ "type": "send", "text": "look at <button>", "plugin": "web" }),
        );
        assert_eq!(
            sent,
            Some(Push::Send {
                text: "look at <button>".into(),
                steer: false,
                plugin: Some("web".into())
            })
        );
        let letter = push(
            &mut mods,
            serde_json::json!({ "type": "peer", "from": "api [abc123]", "text": "done" }),
        );
        assert!(
            matches!(letter, Some(Push::Peer(ref l)) if l.from == "api [abc123]" && !l.notify_idle)
        );
        // One that doesn't say what its sender read counts as exposed.
        assert!(matches!(letter, Some(Push::Peer(l)) if l.exposure().is_some()));
        push(
            &mut mods,
            serde_json::json!({ "type": "status", "plugin": "ci" }),
        );
        assert_eq!(mods.status().count(), 0);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_socket_takes_json_lines() {
        use tokio::io::{AsyncBufReadExt, BufReader};
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("run/ui.sock");
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let socket = listen(&path, tx).unwrap();
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let stream = tokio::net::UnixStream::connect(&path).await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut replies = BufReader::new(read).lines();
        write
            .write_all(b"{\"type\":\"toast\",\"text\":\"hi\"}\nnot json\n")
            .await
            .unwrap();
        assert_eq!(
            replies.next_line().await.unwrap().unwrap(),
            r#"{"ok":true}"#
        );
        assert!(
            replies
                .next_line()
                .await
                .unwrap()
                .unwrap()
                .contains("\"ok\":false")
        );
        match next(&mut rx).await {
            Update::Message(Message::Toast { text, error }) => {
                assert_eq!((text.as_str(), error), ("hi", false))
            }
            u => panic!("{u:?}"),
        }
        drop(socket);
        assert!(!path.exists());
    }
}
