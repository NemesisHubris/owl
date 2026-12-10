//! The session's private scratch folder (an Owl addition).
//!
//! Shared `/tmp` is where another program, or another user, can plant a file under a name the
//! agent is about to use, or read what the agent leaves behind. So each Owl process gets a
//! folder of its own: `<temp>/owl-<uid>/s<pid>-<random>`, mode 0700. Shell commands get it as
//! `TMPDIR` (the same value for every command, sandboxed or not), the file tools may write there,
//! and the system prompt tells the model where it is. It is deleted when Owl exits; one a crash
//! left behind is deleted by the next Owl to start, once the process that made it is gone.
//!
//! The per-user parent folder is checked before use: it must be a real directory (not a
//! symlink), owned by this user, and closed to everyone else. If it isn't, there is no scratch
//! folder, and the caller carries on with the old behaviour (the machine's shared temp folder).
//! `OWL_TMPDIR` moves the temp root, as `CLAUDE_CODE_TMPDIR` does for Claude Code.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static DIR: OnceLock<Result<PathBuf, String>> = OnceLock::new();

/// This process's scratch folder, made on first use. `None` when it couldn't be made safely
/// (see [`problem`]).
pub fn dir() -> Option<&'static Path> {
    DIR.get_or_init(|| create(&temp_root()))
        .as_ref()
        .ok()
        .map(PathBuf::as_path)
}

/// Why there is no scratch folder, if there isn't one.
pub fn problem() -> Option<&'static str> {
    DIR.get_or_init(|| create(&temp_root()))
        .as_ref()
        .err()
        .map(String::as_str)
}

/// Delete this process's scratch folder. Call once, as Owl exits.
pub fn cleanup() {
    if let Some(Ok(dir)) = DIR.get() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// Whether `path` is the scratch folder or inside it (by its spelling and by where it resolves).
pub fn contains(path: &Path) -> bool {
    let Some(dir) = dir() else { return false };
    if path.starts_with(dir) {
        return true;
    }
    path.canonicalize().is_ok_and(|p| p.starts_with(dir))
}

fn temp_root() -> PathBuf {
    match std::env::var_os("OWL_TMPDIR").map(PathBuf::from) {
        Some(p) if p.is_absolute() => p,
        _ => std::env::temp_dir(),
    }
}

fn parent_name() -> String {
    #[cfg(unix)]
    {
        // SAFETY: geteuid has no preconditions and cannot fail.
        format!("owl-{}", unsafe { libc::geteuid() })
    }
    #[cfg(not(unix))]
    {
        "owl".to_string()
    }
}

fn create(temp: &Path) -> Result<PathBuf, String> {
    let parent = temp.join(parent_name());
    make_private_parent(&parent)?;
    sweep(&parent);
    let prefix = format!("s{}-", std::process::id());
    let mut builder = tempfile::Builder::new();
    builder.prefix(&prefix);
    // Not the default mode (0777 less the umask): the folder is closed to others even if its
    // parent ever isn't.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let dir = builder
        .tempdir_in(&parent)
        .map_err(|e| format!("couldn't make a folder in {}: {e}", parent.display()))?
        .keep();
    // Spelled the way the file tools resolve it, so a symlinked temp root (macOS) matches.
    Ok(dir.canonicalize().unwrap_or(dir))
}

#[cfg(unix)]
fn make_private_parent(parent: &Path) -> Result<(), String> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    if let Some(up) = parent.parent() {
        std::fs::create_dir_all(up).map_err(|e| format!("{}: {e}", up.display()))?;
    }
    match std::fs::DirBuilder::new().mode(0o700).create(parent) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(format!("{}: {e}", parent.display())),
    }
    // Not `metadata`: that would follow a symlink someone else planted here.
    let meta =
        std::fs::symlink_metadata(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    // SAFETY: geteuid has no preconditions and cannot fail.
    let me = unsafe { libc::geteuid() };
    if !meta.is_dir() {
        return Err(format!("{} isn't a folder", parent.display()));
    }
    if meta.uid() != me {
        return Err(format!("{} belongs to another user", parent.display()));
    }
    if meta.mode() & 0o077 != 0 {
        return Err(format!(
            "{} can be opened by other users (mode {:o})",
            parent.display(),
            meta.mode() & 0o777
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
fn make_private_parent(parent: &Path) -> Result<(), String> {
    std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))
}

/// Delete scratch folders whose process is gone.
fn sweep(parent: &Path) {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name
            .to_str()
            .and_then(|n| n.strip_prefix('s'))
            .and_then(|n| n.split('-').next())
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        if pid != std::process::id()
            && !alive(pid)
            && entry
                .file_type()
                .is_ok_and(|t| t.is_dir() && !t.is_symlink())
        {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(unix)]
fn alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return true;
    };
    // SAFETY: signal 0 only checks that the process exists.
    let r = unsafe { libc::kill(pid, 0) };
    r == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

#[cfg(not(unix))]
fn alive(_pid: u32) -> bool {
    // No cheap check: leave other sessions' folders alone.
    true
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_session_folder_is_private_and_made_inside_a_private_parent() {
        let temp = tempfile::tempdir().unwrap();
        let dir = create(temp.path()).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(dir.parent().unwrap()), 0o700);
        assert!(dir.starts_with(temp.path().canonicalize().unwrap()));
        let name = dir.file_name().unwrap().to_str().unwrap();
        assert!(
            name.starts_with(&format!("s{}-", std::process::id())),
            "{name}"
        );
    }

    #[test]
    fn a_parent_open_to_others_or_a_symlink_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let parent = temp.path().join(parent_name());
        std::fs::create_dir(&parent).unwrap();
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755)).unwrap();
        let err = create(temp.path()).unwrap_err();
        assert!(err.contains("can be opened by other users"), "{err}");

        let temp = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), temp.path().join(parent_name())).unwrap();
        let err = create(temp.path()).unwrap_err();
        assert!(err.contains("isn't a folder"), "{err}");
        // Nothing was made in the folder the link points at.
        assert_eq!(std::fs::read_dir(elsewhere.path()).unwrap().count(), 0);
    }

    #[test]
    fn folders_of_dead_processes_are_swept_and_live_ones_kept() {
        let temp = tempfile::tempdir().unwrap();
        let parent = temp.path().join(parent_name());
        make_private_parent(&parent).unwrap();
        // A process that has exited: spawn and wait for a trivial one.
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let dead = child.id();
        child.wait().unwrap();
        let old = parent.join(format!("s{dead}-abc"));
        let live = parent.join(format!("s{}-abc", std::process::id() + 0));
        let other = parent.join("notes");
        for d in [&old, &live, &other] {
            std::fs::create_dir(d).unwrap();
        }
        sweep(&parent);
        assert!(!old.exists(), "dead process's folder stays");
        assert!(live.exists() && other.exists());
    }
}
