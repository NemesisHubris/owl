//! This session's side of messages between sessions (`lumo_core::peers`): its entry, which
//! other sessions find it by, the messages it holds for the user, and the sessions waiting to
//! hear it went idle.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use lumo_core::peers::{self, Entry, Letter, Place};
use serde_json::json;

/// How long the same message from the same session counts as a repeat, which is dropped, so two
/// sessions can't keep each other going.
const REPEAT: Duration = Duration::from_secs(30);
/// The most messages held for the user; past it, the oldest go.
const MAX_HELD: usize = 100;

/// What this session does with messages from other sessions (`/peers accept|hold|refuse|auto`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Inbound {
    /// Hold them in yolo mode, where no approval would stop what they ask for; else deliver.
    #[default]
    Auto,
    Accept,
    Hold,
    Refuse,
}

impl Inbound {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "auto" => Self::Auto,
            "accept" => Self::Accept,
            "hold" => Self::Hold,
            "refuse" => Self::Refuse,
            _ => return None,
        })
    }

    /// What happens to messages, for `/peers`: "Messages: …".
    pub fn describe(self) -> &'static str {
        match self {
            Self::Auto => "go to the model, but wait for you in yolo mode (/peers auto)",
            Self::Accept => "go to the model, in every mode (/peers accept)",
            Self::Hold => "wait for you (/peers hold)",
            Self::Refuse => "aren't taken (/peers refuse)",
        }
    }
}

#[derive(Default)]
pub struct Peers {
    place: Option<Place>,
    pub inbound: Inbound,
    /// The entry as last written.
    written: Option<Entry>,
    /// Messages kept back until the user passes them on or drops them.
    pub held: Vec<Letter>,
    /// Sockets of sessions to tell when this one next goes idle.
    watchers: Vec<PathBuf>,
    recent: Vec<(String, String, Instant)>,
}

/// What to do with a message that came in.
#[derive(Debug, PartialEq)]
pub enum Arrival {
    /// Pass it to the model.
    Deliver,
    Hold,
    /// It asks only to hear when this session is idle.
    Watch,
    Repeat,
    /// This session takes no messages.
    Refused,
}

impl Peers {
    pub fn new(place: Option<Place>) -> Self {
        Self {
            place,
            ..Self::default()
        }
    }

    pub fn place(&self) -> Option<&Place> {
        self.place.as_ref()
    }

    /// This session's address, once it has an entry.
    pub fn address(&self) -> Option<String> {
        self.written.as_ref().map(Entry::address)
    }

    /// Write the entry again if something in it changed.
    pub fn update(
        &mut self,
        session_id: &str,
        name: Option<&str>,
        cwd: &std::path::Path,
        busy: bool,
    ) {
        let Some(place) = &self.place else { return };
        let mut entry = Entry::new(session_id, name, cwd, &place.me, busy);
        entry.refuses = self.inbound == Inbound::Refuse;
        if let Some(old) = &self.written {
            entry.started = old.started;
            if *old == entry {
                return;
            }
        }
        if peers::write(&entry).is_ok() {
            self.written = Some(entry);
        }
    }

    /// Sort a message that came in; `yolo` when this session runs without approvals.
    pub fn arrive(&mut self, letter: &Letter, yolo: bool) -> Arrival {
        let hold = match self.inbound {
            Inbound::Auto => yolo,
            Inbound::Accept => false,
            Inbound::Hold => true,
            Inbound::Refuse => return Arrival::Refused,
        };
        self.recent.retain(|r| r.2.elapsed() < REPEAT);
        if !letter.text.is_empty() {
            if (self.recent.iter()).any(|(f, t, _)| *f == letter.from && *t == letter.text) {
                return Arrival::Repeat;
            }
            self.recent
                .push((letter.from.clone(), letter.text.clone(), Instant::now()));
        }
        if letter.notify_idle
            && let Some(s) = &letter.socket
            && !self.watchers.contains(s)
        {
            self.watchers.push(s.clone());
        }
        if letter.text.trim().is_empty() {
            Arrival::Watch
        } else if hold {
            if self.held.len() == MAX_HELD {
                self.held.remove(0);
            }
            self.held.push(letter.clone());
            Arrival::Hold
        } else {
            Arrival::Deliver
        }
    }

    /// Tell the sessions waiting for it that this one is idle.
    pub fn idle(&mut self) {
        // A slow or gone session mustn't hold up the UI.
        if let Some(send) = self.notices() {
            std::thread::spawn(send);
        }
    }

    fn notices(&mut self) -> Option<impl FnOnce() + Send + 'static> {
        let watchers = std::mem::take(&mut self.watchers);
        let from = self.address()?;
        (!watchers.is_empty()).then(|| {
            let frame = json!({ "type": "peer_idle", "from": from });
            move || {
                for socket in watchers {
                    let _ = peers::post(&socket, &frame);
                }
            }
        })
    }

    /// The other sessions, for `/peers`.
    pub fn others(&self) -> Vec<Entry> {
        self.place
            .as_ref()
            .map_or_else(Vec::new, |p| peers::list(&p.dir, Some(&p.me)))
    }

    /// At the end: tell whoever's waiting, and take the entry down.
    pub fn end(&mut self) {
        // Before the process goes, so it waits for them.
        if let Some(send) = self.notices() {
            send();
        }
        if let Some(p) = &self.place {
            peers::remove(&p.me);
        }
    }
}

/// A line for the sessions in `root` that are working right now, so someone starting or resuming
/// here knows another session is changing the same files. `None` if there is none. Owl addition.
pub fn busy_here(others: &[Entry], root: &std::path::Path) -> Option<String> {
    let here: Vec<String> = others
        .iter()
        .filter(|e| e.busy && e.cwd == root)
        .map(|e| format!("{} (started {} ago)", e.address(), peers::ago(e.started)))
        .collect();
    if here.is_empty() {
        return None;
    }
    Some(format!(
        "{} working in this folder right now: {} · both could change the same files · /dashboard shows it, /peers lists it",
        if here.len() == 1 {
            "another session is"
        } else {
            "other sessions are"
        },
        here.join(", ")
    ))
}

/// A message's first line, cut short, for a one-line note.
pub fn preview(text: &str) -> String {
    const MAX: usize = 60;
    let first = text
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    if first.chars().count() > MAX {
        format!("{}…", first.chars().take(MAX - 1).collect::<String>())
    } else {
        first.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn letter(text: &str, notify: bool) -> Letter {
        Letter {
            from: "api [abc123]".into(),
            text: text.into(),
            socket: notify.then(|| PathBuf::from("/s/api.sock")),
            notify_idle: notify,
            exposed: vec![],
        }
    }

    #[test]
    fn messages_are_delivered_held_or_dropped_as_repeats() {
        let mut p = Peers::default();
        assert_eq!(p.arrive(&letter("done", false), false), Arrival::Deliver);
        assert_eq!(p.arrive(&letter("done", false), false), Arrival::Repeat);
        assert_eq!(p.arrive(&letter("next", false), true), Arrival::Hold);
        assert_eq!(p.held.len(), 1);
        assert_eq!(p.arrive(&letter("", true), false), Arrival::Watch);
        assert_eq!(p.arrive(&letter("", true), false), Arrival::Watch);
        assert_eq!(p.watchers.len(), 1);

        p.inbound = Inbound::Accept;
        assert_eq!(p.arrive(&letter("in yolo", false), true), Arrival::Deliver);
        p.inbound = Inbound::Hold;
        assert_eq!(p.arrive(&letter("not yolo", false), false), Arrival::Hold);
        p.inbound = Inbound::Refuse;
        assert_eq!(p.arrive(&letter("any", true), false), Arrival::Refused);
        assert_eq!(p.watchers.len(), 1);
    }

    #[test]
    fn the_entry_is_written_when_it_changes_and_taken_down_at_the_end() {
        let dir = tempfile::tempdir().unwrap();
        let me = dir.path().join("ui-1.sock");
        let mut p = Peers::new(Some(Place {
            dir: dir.path().into(),
            me: me.clone(),
        }));
        p.update("0123456789", None, std::path::Path::new("/src/app"), false);
        assert_eq!(p.address().as_deref(), Some("app [012345]"));
        let path = peers::entry_path(&me);
        let read = || serde_json::from_slice::<Entry>(&std::fs::read(&path).unwrap()).unwrap();
        assert!(!read().busy);
        p.update(
            "0123456789",
            Some("api"),
            std::path::Path::new("/src/app"),
            true,
        );
        assert!(read().busy);
        assert_eq!(read().name, "api");
        p.inbound = Inbound::Refuse;
        p.update(
            "0123456789",
            Some("api"),
            std::path::Path::new("/src/app"),
            true,
        );
        assert!(read().refuses);
        p.end();
        assert!(!path.exists());
    }

    #[test]
    fn only_busy_sessions_in_this_folder_are_mentioned() {
        let entry = |name: &str, cwd: &str, busy: bool| Entry {
            pid: 1,
            session_id: format!("{name}-abcdef"),
            name: name.into(),
            cwd: cwd.into(),
            socket: format!("/tmp/{name}.sock").into(),
            started: 0,
            busy,
            refuses: false,
        };
        let root = std::path::Path::new("/work/a");
        assert!(busy_here(&[], root).is_none());
        let idle = entry("idle", "/work/a", false);
        let elsewhere = entry("far", "/work/b", true);
        assert!(busy_here(&[idle, elsewhere], root).is_none());
        let here = entry("busy", "/work/a", true);
        let note = busy_here(&[here], root).unwrap();
        assert!(note.starts_with("another session is working in this folder"));
        assert!(note.contains("busy"));
    }
}
