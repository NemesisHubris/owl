//! Slash commands the front end adds to the UI, such as signing out and managing API keys,
//! which live outside `lumo-core`. They run in the background; their output lands in the
//! transcript when it's ready.

use std::future::Future;
use std::pin::Pin;

pub struct Command {
    pub name: &'static str,
    pub args: &'static str,
    pub help: &'static str,
}

pub enum Out {
    Text(String),
    /// Something to copy, e.g. a new API key: set apart and highlighted.
    Strong(String),
    /// Rows already styled.
    Lines(Vec<ratatui::text::Line<'static>>),
    /// A message to send to the agent as if typed.
    Prompt(String),
}

pub type Output = Result<Vec<Out>, String>;
pub type Running = Pin<Box<dyn Future<Output = Output> + Send>>;

pub trait Commands: Send + Sync {
    fn list(&self) -> &[Command];
    /// Start `/name arg`, or `None` when `name` isn't one of [`Commands::list`].
    fn run(&self, name: &str, arg: &str) -> Option<Running>;
    /// Start `/name arg` when it needs to report more than once (a link now, the result later):
    /// each message goes to `send`. `false` when `name` doesn't work that way.
    fn run_streaming(
        &self,
        _name: &str,
        _arg: &str,
        _send: tokio::sync::mpsc::UnboundedSender<Output>,
    ) -> bool {
        false
    }
    /// Remember an explicit model choice for future launches, when the front end supports it.
    fn save_model(&self, _model: &str) -> Result<(), String> {
        Ok(())
    }
    /// Remember a setting (a top-level key of `config.json`) for later runs.
    fn save_preference(&self, _key: &str, _value: &str) -> Result<(), String> {
        Ok(())
    }
    /// How many times each command has been run, from earlier sessions.
    fn command_usage(&self) -> Vec<(String, u32)> {
        Vec::new()
    }
    /// Remember those counts for later sessions.
    fn save_command_usage(&self, _counts: &[(String, u32)]) {}
    /// What `/mcp` manages, when the front end can set MCP servers up.
    fn connectors(&self) -> Option<std::sync::Arc<dyn crate::connectors::Connectors>> {
        None
    }
}
