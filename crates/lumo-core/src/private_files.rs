//! Owl: a project's personal settings (permission rules, names to mask, memory, MCP settings
//! that can hold keys) are kept out of the project's commits. They are added to the
//! repository's own `.git/info/exclude`, which is local to the machine: the project's tracked
//! `.gitignore` is not touched, and a file that was committed before stays tracked.

use std::io::Write;
use std::path::Path;

/// What a project's `.lumo/` holds that is personal and can leak: what the user allows and
/// denies, the names and terms to mask, what the agent remembered, and server settings with keys.
pub const PRIVATE: &[&str] = &[
    ".lumo/permissions.json",
    ".lumo/privacy.json",
    ".lumo/config.json",
    ".lumo/memory.md",
    ".lumo/mcp.json",
];

const HEADER: &str = "# Owl: personal settings, kept out of commits";

/// Make sure `root`'s git repository ignores [`PRIVATE`]. Does nothing outside a repository (or
/// in a linked worktree, whose exclude file is the main repository's). Returns whether it
/// changed the file.
pub fn keep_out_of_commits(root: &Path) -> bool {
    let git = root.join(".git");
    if !git.is_dir() {
        return false;
    }
    let file = git.join("info").join("exclude");
    let have = std::fs::read_to_string(&file).unwrap_or_default();
    let missing: Vec<&str> = PRIVATE
        .iter()
        .copied()
        .filter(|p| !have.lines().any(|l| l.trim().trim_start_matches('/') == *p))
        .collect();
    if missing.is_empty() {
        return false;
    }
    let _ = std::fs::create_dir_all(git.join("info"));
    let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&file)
    else {
        return false;
    };
    let mut text = String::new();
    if !have.is_empty() && !have.ends_with('\n') {
        text.push('\n');
    }
    if !have.contains(HEADER) {
        text.push_str(HEADER);
        text.push('\n');
    }
    for p in missing {
        text.push_str(&format!("/{p}\n"));
    }
    f.write_all(text.as_bytes()).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_repository_ignores_the_personal_files_once() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!keep_out_of_commits(dir.path()), "not a repository");
        std::fs::create_dir_all(dir.path().join(".git/info")).unwrap();
        std::fs::write(dir.path().join(".git/info/exclude"), "*.log").unwrap();
        assert!(keep_out_of_commits(dir.path()));
        let text = std::fs::read_to_string(dir.path().join(".git/info/exclude")).unwrap();
        assert!(text.starts_with("*.log\n"), "{text}");
        for p in PRIVATE {
            assert!(text.contains(&format!("/{p}\n")), "{text}");
        }
        assert!(
            !keep_out_of_commits(dir.path()),
            "second time changes nothing"
        );
        assert_eq!(
            text,
            std::fs::read_to_string(dir.path().join(".git/info/exclude")).unwrap()
        );
    }
}
