//! Several sessions in one program: each keeps running when another is on the screen, and the
//! dashboard lists them. Owl addition.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use lumo_core::{AgentHandle, Control, Event};
use lumo_tui::orchestrator::{AgentRow, Orchestrator, RowStatus};
use tokio::sync::mpsc;

/// What starting a session gives back: its engine, the folder it works in, the worktree it made
/// (if it did) and the setup to shut down with it.
pub struct Started {
    pub handle: AgentHandle,
    pub root: PathBuf,
    pub worktree: Option<lumo_core::worktree::Worktree>,
    pub setup: Option<Arc<crate::setup::Setup>>,
}

pub type Spawner = Arc<
    dyn Fn(String, bool) -> Pin<Box<dyn Future<Output = Result<Started, String>> + Send>>
        + Send
        + Sync,
>;

/// Events kept per session, so a screen can replay it. Beyond this the oldest after the first
/// are dropped.
const KEEP: usize = 30_000;

struct Shared {
    log: Vec<Event>,
    forward: Option<mpsc::UnboundedSender<Event>>,
    status: RowStatus,
    last: String,
    title: String,
    named: bool,
    updated_ms: u64,
}

struct Slot {
    id: String,
    controls: mpsc::UnboundedSender<Control>,
    shared: Arc<Mutex<Shared>>,
    task: Option<tokio::task::JoinHandle<()>>,
    pump: tokio::task::JoinHandle<()>,
    pinned: bool,
    folder: PathBuf,
    worktree: Option<lumo_core::worktree::Worktree>,
    setup: Option<Arc<crate::setup::Setup>>,
}

pub struct Hub {
    slots: Mutex<Vec<Slot>>,
    next: AtomicU64,
    spawn: Spawner,
    me: std::sync::Weak<Hub>,
    notes: Mutex<Vec<String>>,
    /// What ending a session said (a worktree kept or removed), for the terminal once it's back.
    ended: Arc<Mutex<Vec<String>>>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// A call in words: "write notes.txt", "run cargo test".
fn what(call: &lumo_core::ToolCallView) -> String {
    let verb = call.name.rsplit("__").next().unwrap_or(&call.name);
    let verb = verb.trim_start_matches("fs_").replace('_', " ");
    first_line(&format!("{verb} {}", call.title), 90)
}

fn first_line(s: &str, max: usize) -> String {
    let line = s
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    let mut out: String = line.chars().take(max).collect();
    if line.chars().count() > max {
        out.push('…');
    }
    out
}

impl Shared {
    fn new(title: &str) -> Self {
        Self {
            log: vec![],
            forward: None,
            status: RowStatus::Idle,
            last: String::new(),
            title: title.into(),
            named: false,
            updated_ms: now_ms(),
        }
    }

    /// Keep an event and update what the dashboard shows from it.
    fn take(&mut self, ev: Event) {
        self.updated_ms = now_ms();
        match &ev {
            Event::User { text, .. } => {
                self.status = RowStatus::Running;
                if !self.named && self.title.is_empty() {
                    self.title = first_line(text, 80);
                }
                self.last = format!("you: {}", first_line(text, 100));
            }
            Event::Renamed { name: Some(n) } => {
                self.title = n.clone();
                self.named = true;
            }
            Event::AssistantStart => self.status = RowStatus::Running,
            Event::AssistantEnd { text } => {
                // The first line that says something, not a heading or a fence.
                let said = text
                    .lines()
                    .map(|l| l.trim().trim_start_matches(['*', '-', ' ']))
                    .find(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with("```"));
                if let Some(l) = said {
                    self.last = first_line(&l.replace("**", "").replace('`', ""), 100);
                }
            }
            Event::ToolStarted { call, .. } => {
                self.status = RowStatus::Running;
                self.last = format!("running {}", what(call));
            }
            Event::ToolPending { call, .. } => {
                self.status = RowStatus::NeedsYou;
                self.last = format!("wants to {}", what(call));
            }
            Event::Question { questions, .. } => {
                self.status = RowStatus::NeedsYou;
                let q = questions.first().map_or("", |q| q.prompt.as_str());
                self.last = format!("asks: {}", first_line(q, 90));
            }
            Event::ToolDenied { .. } | Event::ToolFinished { .. } => {
                if self.status == RowStatus::NeedsYou {
                    self.status = RowStatus::Running;
                }
            }
            Event::Error { message, .. } => {
                self.status = RowStatus::Idle;
                self.last = format!("error: {}", first_line(message, 90));
            }
            Event::Idle | Event::Interrupted => self.status = RowStatus::Idle,
            _ => {}
        }
        // The screen gets it as it is; the log keeps text in one piece.
        if let Some(tx) = &self.forward
            && tx.send(ev.clone()).is_err()
        {
            self.forward = None;
        }
        match (self.log.last_mut(), &ev) {
            (Some(Event::Text { delta: a }), Event::Text { delta: b })
            | (Some(Event::Reasoning { delta: a }), Event::Reasoning { delta: b }) => a.push_str(b),
            _ => self.log.push(ev),
        }
        if self.log.len() > KEEP {
            self.log.drain(1..KEEP / 3);
        }
    }
}

impl Hub {
    pub fn new(spawn: Spawner) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            slots: Mutex::new(vec![]),
            next: AtomicU64::new(1),
            spawn,
            me: me.clone(),
            notes: Mutex::new(vec![]),
            ended: Arc::default(),
        })
    }

    pub fn ended(&self) -> Vec<String> {
        std::mem::take(&mut *self.ended.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn slots(&self) -> std::sync::MutexGuard<'_, Vec<Slot>> {
        self.slots.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Take over a running session. What it returns is the handle for the screen: this session
    /// is the one on it. Call inside the runtime.
    pub fn adopt(&self, started: Started, title: &str, on_screen: bool) -> (String, AgentHandle) {
        let Started {
            handle,
            root,
            worktree,
            setup,
        } = started;
        let id = format!("a{}", self.next.fetch_add(1, Ordering::Relaxed));
        let shared = Arc::new(Mutex::new(Shared::new(title)));
        let (tx, rx) = mpsc::unbounded_channel();
        if on_screen {
            shared.lock().unwrap_or_else(|e| e.into_inner()).forward = Some(tx);
        }
        let AgentHandle {
            controls,
            mut events,
            task,
        } = handle;
        let pump_shared = shared.clone();
        let pump = tokio::spawn(async move {
            while let Some(ev) = events.recv().await {
                pump_shared
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take(ev);
            }
        });
        let screen = AgentHandle {
            controls: controls.clone(),
            events: rx,
            task: tokio::spawn(async {}),
        };
        self.slots().push(Slot {
            id: id.clone(),
            controls,
            shared,
            task: Some(task),
            pump,
            pinned: false,
            folder: root,
            worktree,
            setup,
        });
        (id, screen)
    }
}

impl Orchestrator for Hub {
    fn rows(&self) -> Vec<AgentRow> {
        self.slots()
            .iter()
            .map(|s| {
                let sh = s.shared.lock().unwrap_or_else(|e| e.into_inner());
                AgentRow {
                    id: s.id.clone(),
                    title: if sh.title.is_empty() {
                        "new session".into()
                    } else {
                        sh.title.clone()
                    },
                    last: sh.last.clone(),
                    status: sh.status,
                    updated_ms: sh.updated_ms,
                    current: sh.forward.is_some(),
                    pinned: s.pinned,
                    isolated: s.worktree.is_some(),
                    folder: s.folder.display().to_string(),
                }
            })
            .collect()
    }

    fn start(&self, prompt: String, isolated: bool) -> Result<(), String> {
        let me = self.me.upgrade().ok_or("the program is ending")?;
        tokio::spawn(async move {
            match (me.spawn)(prompt.clone(), isolated).await {
                Ok(started) => {
                    let (_, off_screen) = me.adopt(started, &first_line(&prompt, 80), false);
                    let _ = off_screen.controls.send(Control::Send {
                        text: prompt,
                        images: vec![],
                    });
                }
                Err(e) => me.notes.lock().unwrap_or_else(|e| e.into_inner()).push(e),
            }
        });
        Ok(())
    }

    fn attach(&self, id: &str) -> Option<AgentHandle> {
        let slots = self.slots();
        let slot = slots.iter().find(|s| s.id == id)?;
        for other in slots.iter().filter(|s| s.id != id) {
            other
                .shared
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .forward = None;
        }
        let (tx, rx) = mpsc::unbounded_channel();
        {
            let mut sh = slot.shared.lock().unwrap_or_else(|e| e.into_inner());
            for ev in &sh.log {
                let _ = tx.send(ev.clone());
            }
            sh.forward = Some(tx);
        }
        Some(AgentHandle {
            controls: slot.controls.clone(),
            events: rx,
            task: tokio::spawn(async {}),
        })
    }

    fn stop(&self, id: &str) {
        if let Some(s) = self.slots().iter().find(|s| s.id == id) {
            let _ = s.controls.send(Control::Interrupt);
        }
    }

    fn close(&self, id: &str) -> Result<(), String> {
        let slot = {
            let mut slots = self.slots();
            let at = slots
                .iter()
                .position(|s| s.id == id)
                .ok_or("no such session")?;
            if slots[at]
                .shared
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .forward
                .is_some()
            {
                return Err("that one is on the screen".into());
            }
            slots.remove(at)
        };
        tokio::spawn(finish(slot, self.ended.clone()));
        Ok(())
    }

    fn take_notes(&self) -> Vec<String> {
        std::mem::take(&mut *self.notes.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn pin(&self, id: &str) {
        if let Some(s) = self.slots().iter_mut().find(|s| s.id == id) {
            s.pinned = !s.pinned;
        }
    }

    fn rename(&self, id: &str, name: &str) {
        if let Some(s) = self.slots().iter().find(|s| s.id == id) {
            let _ = s.controls.send(Control::Rename {
                name: Some(name.to_string()),
            });
        }
    }

    fn shutdown(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        let all: Vec<Slot> = self.slots().drain(..).collect();
        let ended = self.ended.clone();
        Box::pin(async move {
            futures::future::join_all(all.into_iter().map(|s| finish(s, ended.clone()))).await;
        })
    }
}

/// End a session: stop it, wait for it, and clean up what it made.
async fn finish(mut slot: Slot, ended: Arc<Mutex<Vec<String>>>) {
    let _ = slot.controls.send(Control::Interrupt);
    let _ = slot.controls.send(Control::Shutdown);
    if let Some(task) = slot.task.take() {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(30), task).await;
    }
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), &mut slot.pump).await;
    slot.pump.abort();
    if let Some(setup) = &slot.setup {
        setup.shutdown().await;
    }
    if let Some(tree) = &slot.worktree {
        let outcome = lumo_core::worktree::finish(tree).await;
        ended
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(format!("worktree: {}", outcome.note(tree)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(name: &str, title: &str) -> lumo_core::ToolCallView {
        lumo_core::ToolCallView {
            id: "c1".into(),
            name: name.into(),
            title: title.into(),
            effect: None,
            args: serde_json::Value::Null,
        }
    }

    #[test]
    fn what_a_session_is_doing_follows_its_events() {
        let mut s = Shared::new("");
        s.take(Event::User {
            text: "fix the login bug\nplease".into(),
            steer: false,
        });
        assert_eq!(
            (s.status, s.title.as_str()),
            (RowStatus::Running, "fix the login bug")
        );
        s.take(Event::ToolPending {
            call: call("filesystem__fs_write", "a.txt"),
            preview: None,
            warning: None,
        });
        assert_eq!(s.status, RowStatus::NeedsYou);
        assert_eq!(s.last, "wants to write a.txt");
        s.take(Event::ToolStarted {
            call: call("filesystem__fs_write", "a.txt"),
            auto: false,
        });
        assert_eq!(s.status, RowStatus::Running);
        s.take(Event::AssistantEnd {
            text: "## Done\n\n**Fixed** it.".into(),
        });
        assert_eq!(s.last, "Fixed it.");
        s.take(Event::Idle);
        assert_eq!(s.status, RowStatus::Idle);
    }

    #[test]
    fn the_log_joins_streamed_text_and_the_screen_gets_every_event() {
        let mut s = Shared::new("t");
        let (tx, mut rx) = mpsc::unbounded_channel();
        s.forward = Some(tx);
        for d in ["Hel", "lo ", "there"] {
            s.take(Event::Text { delta: d.into() });
        }
        assert_eq!(
            s.log,
            [Event::Text {
                delta: "Hello there".into()
            }]
        );
        let mut got = 0;
        while rx.try_recv().is_ok() {
            got += 1;
        }
        assert_eq!(got, 3);
    }

    #[test]
    fn a_long_log_keeps_its_first_event() {
        let mut s = Shared::new("t");
        s.take(Event::Idle);
        for i in 0..KEEP + 10 {
            s.take(Event::Note {
                text: i.to_string(),
            });
        }
        assert!(s.log.len() <= KEEP);
        assert_eq!(s.log[0], Event::Idle);
    }
}
