//! Project config that runs commands on its own (hooks, MCP servers) is only used once the user
//! has trusted that exact file content, so cloning a repository can't make Lumo run its code.
//! Lumo Desktop's MCP servers likewise wait until the user approves each one here.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::mcp::DesktopRef;

fn store() -> PathBuf {
    crate::lumo_home().join("trusted.json")
}

fn load() -> BTreeMap<String, String> {
    std::fs::read_to_string(store())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

/// Where the file is: its folder, resolved, and its own name, not followed. For a regular file
/// this is its canonical path, as keys have always been.
fn key(path: &Path) -> String {
    match (path.parent(), path.file_name()) {
        (Some(dir), Some(name)) => dir
            .canonicalize()
            .unwrap_or_else(|_| dir.to_path_buf())
            .join(name),
        _ => path.to_path_buf(),
    }
    .display()
    .to_string()
}

fn digest(path: &Path) -> Option<String> {
    lumo_tools::file_hash(path)
}

/// Why `path` itself can never be trusted: trust given to a file belongs where the user gave it,
/// and a link would carry it to another project, whose own scripts its commands then run.
fn unfit(path: &Path) -> Option<&'static str> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => Some("is a symbolic link"),
        Ok(m) if !m.is_file() => Some("isn't a regular file"),
        _ => None,
    }
}

/// Why `path`, a file of the project at `root`, can never be trusted as it is: it, or a folder
/// between `root` and it, is a symbolic link, or it isn't a regular file.
pub fn refusal(root: &Path, path: &Path) -> Option<String> {
    if let Some(why) = unfit(path) {
        return Some(why.into());
    }
    let rel = path.strip_prefix(root).ok()?;
    let mut dir = root.to_path_buf();
    let mut parts = rel.components().peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            break;
        }
        dir.push(part);
        if std::fs::symlink_metadata(&dir).is_ok_and(|m| m.file_type().is_symlink()) {
            return Some(format!("is inside {}, a symbolic link", dir.display()));
        }
    }
    None
}

/// Whether `path` is trusted as it is now. Editing the file revokes trust, and a link is never
/// trusted.
pub fn is_trusted(path: &Path) -> bool {
    unfit(path).is_none() && digest(path).is_some_and(|d| load().get(&key(path)) == Some(&d))
}

/// [`is_trusted`] for a file of the project at `root`, reached through no link inside it.
pub fn is_trusted_in(root: &Path, path: &Path) -> bool {
    refusal(root, path).is_none() && is_trusted(path)
}

/// The warning for a project file that waits for trust, `off` saying what stays off ("its hooks
/// are off"), with why when trusting it can't help.
pub fn untrusted_warning(root: &Path, path: &Path, off: &str) -> String {
    match refusal(root, path) {
        Some(why) => format!(
            "{} {why}, which Lumo never trusts, so {off}: make it a regular file in this \
             project, review it, then run `lumo trust`",
            path.display()
        ),
        None => format!(
            "{} isn't trusted yet, so {off}: review it, then run `lumo trust`",
            path.display()
        ),
    }
}

pub fn trust(path: &Path) -> std::io::Result<()> {
    if let Some(why) = unfit(path) {
        return Err(std::io::Error::other(format!(
            "{} {why}, which Lumo never trusts",
            path.display()
        )));
    }
    let Some(d) = digest(path) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("{} not found", path.display()),
        ));
    };
    save(key(path), d)
}

fn save(key: String, value: String) -> std::io::Result<()> {
    let mut all = load();
    all.insert(key, value);
    if let Some(dir) = store().parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(store(), serde_json::to_string_pretty(&all)?)
}

// Owl: folder trust. A project's AGENTS.md (or LUMO.md, CLAUDE.md), its memory file, skills and
// prompt templates are text the model reads as instructions, so a cloned repository can use
// them to steer it. They are used only once the user has looked at the folder and trusted it
// (`/trust`, or `lumo trust`). Unlike a hook, instruction text changes all the time, so this
// trust belongs to the folder, not to the file's exact bytes. Hooks, MCP servers and the like
// keep their own per-file trust above.

fn folder_key(root: &Path) -> String {
    format!(
        "folder:{}",
        root.canonicalize()
            .unwrap_or_else(|_| root.to_path_buf())
            .display()
    )
}

/// `"trust": {"all_folders": true}` in the user's config: every folder counts as trusted. A
/// project can't set it: only `$LUMO_HOME/config.json` is read.
fn trust_all_folders() -> bool {
    std::fs::read_to_string(crate::lumo_home().join("config.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|c| {
            c.pointer("/trust/all_folders")
                .and_then(serde_json::Value::as_bool)
        })
        .unwrap_or(false)
}

/// Whether the user has trusted the project folder `root` to give the model instructions.
pub fn folder_trusted(root: &Path) -> bool {
    trust_all_folders() || load().contains_key(&folder_key(root))
}

/// Whether the instruction text in `root` is held back until the user trusts the folder. The
/// user's own home folder is never held: its `.lumo` is theirs.
pub fn folder_held(root: &Path) -> bool {
    !crate::project_is_home(root, &crate::lumo_home()) && !folder_trusted(root)
}

pub fn trust_folder(root: &Path) -> std::io::Result<()> {
    save(folder_key(root), "folder".to_string())
}

/// Take back [`trust_folder`]. Returns whether the folder was trusted.
pub fn untrust_folder(root: &Path) -> std::io::Result<bool> {
    let mut all = load();
    let was = all.remove(&folder_key(root)).is_some();
    if was {
        std::fs::write(store(), serde_json::to_string_pretty(&all)?)?;
    }
    Ok(was)
}

fn desktop_key(desktop: &DesktopRef) -> String {
    format!("lumo-desktop:{}:{}", desktop.user_id, desktop.id)
}

/// Whether the user has let Lumo Code use this Lumo Desktop server where it points now. Anything
/// that can write Desktop's config could add one, so pointing it elsewhere asks again.
pub fn is_desktop_approved(desktop: &DesktopRef) -> bool {
    !desktop.binding.is_empty() && load().get(&desktop_key(desktop)) == Some(&desktop.binding)
}

pub fn approve_desktop(desktop: &DesktopRef) -> std::io::Result<()> {
    if desktop.binding.is_empty() {
        return Err(std::io::Error::other("this server has no fingerprint"));
    }
    save(desktop_key(desktop), desktop.binding.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_regular_files_key_is_still_its_canonical_path() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("hooks.json");
        std::fs::write(&file, "{}").unwrap();
        assert_eq!(
            key(&file),
            file.canonicalize().unwrap().display().to_string()
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_file_trusted_in_another_project_is_not_trusted() {
        use std::os::unix::fs::symlink;
        let _home = lumo_tools::testing::test_home();
        let tmp = tempfile::tempdir().unwrap();
        let (a, b, c) = (
            tmp.path().join("a"),
            tmp.path().join("b"),
            tmp.path().join("c"),
        );
        let trusted = a.join(".lumo/hooks.json");
        std::fs::create_dir_all(trusted.parent().unwrap()).unwrap();
        std::fs::write(&trusted, r#"{"hooks":{}}"#).unwrap();
        trust(&trusted).unwrap();
        assert!(is_trusted(&trusted) && is_trusted_in(&a, &trusted));

        // The file itself a link.
        let linked = b.join(".lumo/hooks.json");
        std::fs::create_dir_all(linked.parent().unwrap()).unwrap();
        symlink(&trusted, &linked).unwrap();
        assert!(!is_trusted(&linked));
        assert!(!is_trusted_in(&b, &linked));
        assert!(refusal(&b, &linked).unwrap().contains("symbolic link"));
        assert!(trust(&linked).is_err(), "can't be trusted either");

        // Its folder a link.
        std::fs::create_dir_all(&c).unwrap();
        symlink(a.join(".lumo"), c.join(".lumo")).unwrap();
        let through = c.join(".lumo/hooks.json");
        assert!(!is_trusted_in(&c, &through));
        assert!(refusal(&c, &through).unwrap().contains("symbolic link"));
        // A link above the project's root (such as /tmp on macOS) is no concern.
        assert!(refusal(&a, &trusted).is_none());
    }

    #[test]
    fn a_desktop_server_approved_here_asks_again_once_repointed() {
        let _home = lumo_tools::testing::test_home();
        let mut gh = DesktopRef {
            user_id: "u".into(),
            id: "gh".into(),
            binding: "aaa".into(),
        };
        assert!(!is_desktop_approved(&gh));
        approve_desktop(&gh).unwrap();
        assert!(is_desktop_approved(&gh));

        gh.binding = "bbb".into();
        assert!(!is_desktop_approved(&gh), "pointed somewhere else");
        let other = DesktopRef {
            user_id: "v".into(),
            id: "gh".into(),
            binding: "aaa".into(),
        };
        assert!(!is_desktop_approved(&other), "another account");
        let unbound = DesktopRef {
            binding: String::new(),
            ..other
        };
        assert!(approve_desktop(&unbound).is_err() && !is_desktop_approved(&unbound));
    }
}
