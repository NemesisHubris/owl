//! Running several sessions at once from one terminal: what the dashboard needs from the program
//! that owns them. The program keeps each session's engine running in the background; the screen
//! shows one at a time and the dashboard lists them all. Owl addition.

use lumo_core::AgentHandle;

/// What a session is doing, as the dashboard groups them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RowStatus {
    /// An approval or a question is waiting for you.
    NeedsYou,
    Running,
    Idle,
}

/// One session in the dashboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRow {
    pub id: String,
    /// Its name, or its first request.
    pub title: String,
    /// What it said last, or what it waits for.
    pub last: String,
    pub status: RowStatus,
    /// When it last did something, in Unix milliseconds.
    pub updated_ms: u64,
    /// The one on screen now.
    pub current: bool,
    pub pinned: bool,
    /// Works in its own git worktree.
    pub isolated: bool,
    pub folder: String,
}

/// The sessions behind the dashboard.
pub trait Orchestrator: Send + Sync {
    /// Every session, in no particular order.
    fn rows(&self) -> Vec<AgentRow>;
    /// Start a new session with `prompt` as its first message, in the project folder or (when
    /// `isolated`) in a git worktree of its own. It appears in `rows` at once.
    fn start(&self, prompt: String, isolated: bool) -> Result<(), String>;
    /// Put session `id` on the screen: its controls, and its events from the start, queued ahead
    /// of the live ones so a fresh screen can replay them. Every other session stops sending.
    fn attach(&self, id: &str) -> Option<AgentHandle>;
    /// Stop what session `id` is doing now; it stays.
    fn stop(&self, id: &str);
    /// End session `id` and take it off the list. The one on screen can't be closed.
    fn close(&self, id: &str) -> Result<(), String>;
    /// Why a session could not start, since the last call.
    fn take_notes(&self) -> Vec<String>;
    fn pin(&self, id: &str);
    fn rename(&self, id: &str, name: &str);
    /// The program is ending: stop every other session and wait for them.
    fn shutdown(&self) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>>;
}
