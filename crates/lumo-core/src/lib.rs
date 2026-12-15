//! The Lumo Code engine. Front ends (TUI, headless, later the web handoff relay) drive it with
//! [`Control`] messages and render the [`Event`] stream; they never touch the model or tools
//! directly.

mod agent;
pub mod agents;
pub mod ask;
pub mod auto_review;
pub mod changes;
pub mod compaction;
pub mod context;
pub mod doc_scripts;
mod exposure;
pub mod foreign;
pub mod harness;
pub mod hooks;
pub mod hunt;
pub mod images;
pub mod import;
pub mod insights;
pub mod mcp;
pub mod mentions;
pub mod nested;
mod notes;
pub mod pasted;
pub mod peers;
mod permissions;
mod pins;
pub mod plugins;
pub mod private_files;
mod prompt;
mod protocol;
pub mod recall;
mod repeats;
mod reveal;
pub mod session;
pub mod shell;
pub mod subagent;
pub mod todo;
pub mod trust;
pub mod untrusted;
pub mod vet;
pub mod worktree;

pub use agent::{
    AgentConfig, AgentHandle, Budget, CheckIn, Reloaded, Reloader, SESSION_RATE_LIMIT_RETRIES,
    spawn, spawn_subagent,
};
pub use images::ImageRef;
pub use permissions::{
    Decision, Guard, Rules, change_user_rule, covering_rule, decide, rule_matches, rules_in,
};
pub use prompt::{instructions_file, render, system_prompt};
pub use protocol::{
    AgentState, AgentStatus, CompactTrigger, Control, ErrorKind, Event, GOAL_JUDGE_MARK, Mode,
    ModelFailure, RewindPoint, SessionInfo, ToolCallView,
};
pub use session::{
    FileCheck, FileStatus, ParentCheck, ParentStatus, Session, SessionSummary, VerifyOutcome,
};

/// The Lumo Code cat, for front-end pages (the hunt dashboard, MCP sign-in callbacks). It
/// lives here because a .crate tarball can only carry files from inside the package root, and
/// two crates embed it; the site keeps a symlink at site/public/cat.svg.
pub const CAT: &str = include_str!("../assets/cat.svg");

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// How long ago something was, from its age in seconds: "just now", "5m ago", "3h ago".
pub fn human_age(secs: u64) -> String {
    match secs {
        0..60 => "just now".into(),
        60..3600 => format!("{}m ago", secs / 60),
        3600..86400 => format!("{}h ago", secs / 3600),
        _ => format!("{}d ago", secs / 86400),
    }
}

pub use lumo_tools::lumo_home;

/// Whether the project's `.lumo` folder is the user's own (`home`), as when `lumo` runs in the
/// home folder. Its files are then the user's and are read once, as the user's: read again as a
/// project's, they would be flagged as ignored or untrusted, or set up twice.
pub fn project_is_home(root: &std::path::Path, home: &std::path::Path) -> bool {
    // A relative home is the project's own folder, not the user's (see `lumo_home`).
    if !home.is_absolute() {
        return false;
    }
    let project = root.join(".lumo");
    project == home
        || matches!((project.canonicalize(), home.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

/// A project file that is really one of the user's: see [`project_is_home`].
pub fn users_own(root: &std::path::Path, home: &std::path::Path, path: &std::path::Path) -> bool {
    path.starts_with(root.join(".lumo")) && project_is_home(root, home)
}

/// The models to list: the provider's, less the ones the user hid (`hidden_models` in
/// `config.json`) and plus the ones the user added (`custom_models`). The model in use stays in
/// the list, hidden or not.
pub fn listed_models(
    mut models: Vec<lumo_llm::ModelInfo>,
    home: &std::path::Path,
    in_use: &str,
) -> Vec<lumo_llm::ModelInfo> {
    let hidden = lumo_tools::config::names(home, "hidden_models");
    models.retain(|m| m.answers_to(in_use) || !hidden.iter().any(|h| m.answers_to(h)));
    for name in lumo_tools::config::names(home, "custom_models") {
        if !models.iter().any(|m| m.answers_to(&name)) {
            models.push(lumo_llm::ModelInfo {
                id: name,
                ..Default::default()
            });
        }
    }
    models
}

#[cfg(test)]
mod listed_models_tests {
    use super::*;

    fn m(id: &str) -> lumo_llm::ModelInfo {
        lumo_llm::ModelInfo {
            id: id.into(),
            ..Default::default()
        }
    }

    #[test]
    fn hidden_models_go_and_added_ones_come_but_the_one_in_use_stays() {
        let home = tempfile::tempdir().unwrap();
        lumo_tools::config::set_name(home.path(), "hidden_models", "old", true).unwrap();
        lumo_tools::config::set_name(home.path(), "hidden_models", "mine", true).unwrap();
        lumo_tools::config::set_name(home.path(), "custom_models", "extra", true).unwrap();
        let ids = |v: Vec<lumo_llm::ModelInfo>| v.into_iter().map(|m| m.id).collect::<Vec<_>>();
        let list = listed_models(vec![m("a"), m("old"), m("mine")], home.path(), "mine");
        assert_eq!(ids(list), ["a", "mine", "extra"]);
        lumo_tools::config::set_name(home.path(), "hidden_models", "old", false).unwrap();
        lumo_tools::config::set_name(home.path(), "hidden_models", "mine", false).unwrap();
        let list = listed_models(vec![m("a"), m("old")], home.path(), "a");
        assert_eq!(ids(list), ["a", "old", "extra"]);
        // Nothing is left in the file when the lists are empty.
        lumo_tools::config::set_name(home.path(), "custom_models", "extra", false).unwrap();
        assert_eq!(
            std::fs::read_to_string(home.path().join("config.json"))
                .unwrap()
                .trim(),
            "{}"
        );
    }
}
