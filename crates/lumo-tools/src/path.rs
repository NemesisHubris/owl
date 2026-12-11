use std::path::{Component, Path, PathBuf};

/// `canonicalize`, without the `\\?\` prefix Windows puts on a drive path. A path that was never
/// canonicalized has no such prefix, and comparing the two would call a file in the workspace
/// outside it.
pub fn canon(path: &Path) -> std::io::Result<PathBuf> {
    path.canonicalize().map(plain)
}

/// `path` without a `\\?\C:` prefix (other prefixes, such as `\\?\UNC\`, stay).
pub fn plain(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let text = path.to_string_lossy();
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            let b = rest.as_bytes();
            if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
                return PathBuf::from(rest);
            }
        }
    }
    path
}

/// Folders besides the workspace the file tools may use (`--add-dir`, `/add-dir`), canonical.
static EXTRA_DIRS: std::sync::RwLock<Vec<PathBuf>> = std::sync::RwLock::new(Vec::new());

/// Let the file tools use `dir` as well as the workspace. Refuses what isn't a folder; adding
/// one twice is fine. Returns the folder as it will be matched.
pub fn add_dir(dir: &Path) -> Result<PathBuf, String> {
    let real = canon(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    if !real.is_dir() {
        return Err(format!("{} isn't a folder", real.display()));
    }
    if real.parent().is_none() {
        return Err("the whole disk can't be added".into());
    }
    let mut all = EXTRA_DIRS.write().unwrap_or_else(|e| e.into_inner());
    if !all.contains(&real) {
        all.push(real.clone());
    }
    Ok(real)
}

/// The folders added with [`add_dir`].
pub fn extra_dirs() -> Vec<PathBuf> {
    EXTRA_DIRS.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Resolve `input` against `root` and make sure it stays inside it, following symlinks for the
/// part of the path that exists.
pub fn resolve(root: &Path, input: &str) -> Result<PathBuf, String> {
    resolve_in(root, input, &[])
}

/// As [`resolve`], but a path may also be in a scratch directory (`/tmp`, the user's temp
/// directory), which the file tools can use for probes, notes and downloads.
pub fn resolve_or_scratch(root: &Path, input: &str) -> Result<PathBuf, String> {
    resolve_in(root, input, &scratch_dirs())
}

/// As [`resolve_or_scratch`], for a path about to be written (Owl addition): when this session
/// has a private scratch folder (see [`crate::scratch`]), that is the only scratch directory
/// that may be written, so a file can't be left in, or planted through, the shared `/tmp`.
/// Reading is unchanged.
pub fn resolve_write(root: &Path, input: &str) -> Result<PathBuf, String> {
    match crate::scratch::dir() {
        Some(own) => resolve_in(root, input, &[own.to_path_buf()]).map_err(|e| {
            format!(
                "{e}. Write temporary files in your scratch folder, {}",
                own.display()
            )
        }),
        None => resolve_or_scratch(root, input),
    }
}

/// The machine's scratch directories, canonical.
pub fn scratch_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![std::env::temp_dir()];
    if cfg!(unix) {
        dirs.push(PathBuf::from("/tmp"));
    }
    let mut out: Vec<PathBuf> = vec![];
    for d in dirs.iter().filter_map(|d| canon(d).ok()) {
        if !out.contains(&d) {
            out.push(d);
        }
    }
    out
}

/// What writing `path` would leave behind in a scratch directory, if anything: its entry
/// directly under the scratch directory (`/tmp/probe` for `/tmp/probe/a.js`) when that doesn't
/// exist yet, else `path` itself when that doesn't. Spelled as `path` is (`/tmp`, not
/// `/private/tmp`).
pub fn new_scratch_path(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute()
        || path
            .to_str()
            .is_none_or(|p| p.contains(['$', '`', '*']) || is_remote(p))
    {
        return None;
    }
    if path.components().any(|c| c == Component::ParentDir) {
        return None;
    }
    if crate::scratch::contains(path) {
        // Deleted with the session; nothing to remind the model about.
        return None;
    }
    let dirs = scratch_dirs();
    let top = path.ancestors().find(|a| {
        a.parent()
            .and_then(|p| canon(p).ok())
            .is_some_and(|p| dirs.contains(&p))
    })?;
    if !top.exists() {
        Some(top.to_path_buf())
    } else if !path.exists() {
        Some(path.to_path_buf())
    } else {
        None
    }
}

/// Whether `path` (resolved) is a `.git` in the workspace, or inside one, at any depth: git's
/// own files, the workspace's or a nested repository's (a `.git` written into a folder makes it
/// a repository whose config git obeys there). In any case: macOS and Windows file systems
/// ignore it by default, so `.GIT/config` is `.git/config`.
pub fn in_git_dir(root: &Path, path: &Path) -> bool {
    let root = canon(root).unwrap_or_else(|_| root.to_path_buf());
    (path.strip_prefix(root)).is_ok_and(|rel| {
        rel.components()
            .any(|c| matches!(c, Component::Normal(n) if n.eq_ignore_ascii_case(".git")))
    })
}

/// Whether `path` (resolved) is in the workspace rather than a scratch directory.
pub fn in_workspace(root: &Path, path: &Path) -> bool {
    let root = canon(root).unwrap_or_else(|_| root.to_path_buf());
    path.starts_with(root)
}

/// Whether `input` names a network share or device (`\\host\share`, `//host/share`,
/// `\\.\pipe\x`, `\\?\UNC\…`).
///
/// Must be checked before any OS call on the path. On Windows, resolving a share opens an SMB
/// connection that offers the user's NTLM credentials, and the host lookup alone can leak data.
pub fn is_remote(input: &str) -> bool {
    use std::path::Prefix;
    let path = Path::new(input);
    let first = path.components().next();
    if let Some(Component::Prefix(p)) = first {
        return !matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_));
    }
    // Other platforms parse these as ordinary paths, so the prefix check doesn't catch them.
    let sep = |c: char| matches!(c, '/' | '\\');
    input.starts_with(sep) && input[1..].starts_with(sep)
}

fn resolve_in(root: &Path, input: &str, also: &[PathBuf]) -> Result<PathBuf, String> {
    if is_remote(input) {
        return Err(format!(
            "{input} is a network or device path, which isn't allowed"
        ));
    }
    let root = canon(root).map_err(|e| format!("workspace root: {e}"))?;
    let input = input.strip_prefix("~/").map_or_else(
        || PathBuf::from(input),
        |rest| {
            dirs_home()
                .map(|h| h.join(rest))
                .unwrap_or_else(|| PathBuf::from(input))
        },
    );
    let joined = if input.is_absolute() {
        input
    } else {
        root.join(input)
    };

    let mut normal = PathBuf::new();
    for c in joined.components() {
        match c {
            Component::ParentDir => {
                normal.pop();
            }
            Component::CurDir => {}
            other => normal.push(other),
        }
    }

    // Follow every symlink, dangling ones included, so the path checked below is where a write
    // would really land.
    let real = real_path(&normal)?;

    if real.starts_with(&root)
        || also.iter().any(|d| real.starts_with(d))
        || extra_dirs().iter().any(|d| real.starts_with(d))
    {
        Ok(real)
    } else if also.is_empty() {
        Err(format!(
            "{} is outside the workspace {}",
            real.display(),
            root.display()
        ))
    } else {
        Err(format!(
            "{} is outside the workspace {} and the scratch directories ({})",
            real.display(),
            root.display(),
            also.iter()
                .map(|d| d.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ))
    }
}

/// How many symlinks [`real_path`] follows before giving up, as the OS does for a loop.
const MAX_LINKS: usize = 40;

/// Where an absolute `path` really is: each symlink on the way replaced by its target, like
/// `canonicalize`, but also for a path that doesn't exist yet and through dangling symlinks
/// (which `canonicalize` and `Path::exists` can't see past). Writing to the result never goes
/// through a link.
fn real_path(path: &Path) -> Result<PathBuf, String> {
    /// Queue `p`'s names to be walked next (the stack's top is the next name). An absolute `p`
    /// starts again from its root.
    fn push_reversed(todo: &mut Vec<std::ffi::OsString>, out: &mut PathBuf, p: &Path) {
        let mut names = Vec::new();
        for c in p.components() {
            match c {
                // `C:` (Windows) replaces everything; pushing `/` keeps only the prefix.
                Component::Prefix(_) => {
                    *out = PathBuf::from(c.as_os_str());
                    names.clear();
                }
                Component::RootDir => {
                    out.push(c);
                    names.clear();
                }
                Component::CurDir => {}
                Component::ParentDir => names.push("..".into()),
                Component::Normal(n) => names.push(n.to_owned()),
            }
        }
        todo.extend(names.into_iter().rev());
    }
    if is_remote(&path.to_string_lossy()) {
        return Err(format!(
            "{} is a network or device path, which isn't allowed",
            path.display()
        ));
    }
    let mut out = PathBuf::new();
    let mut todo = Vec::new();
    push_reversed(&mut todo, &mut out, path);
    let mut links = 0;
    // `out` never contains a symlink, so `..` can be taken lexically on it.
    while let Some(name) = todo.pop() {
        if name == ".." {
            out.pop();
            continue;
        }
        let next = out.join(&name);
        match next.symlink_metadata() {
            Ok(m) if m.file_type().is_symlink() => {
                links += 1;
                if links > MAX_LINKS {
                    return Err(format!("{}: too many symlinks", path.display()));
                }
                let target =
                    std::fs::read_link(&next).map_err(|e| format!("{}: {e}", next.display()))?;
                // Before anything looks at the target: on Windows, touching `\\host\share`
                // opens an SMB connection that offers the user's NTLM credentials. Only a local
                // disk (`C:\`), a root (`/`) or a relative target is followed.
                if is_remote(&target.to_string_lossy()) {
                    return Err(format!(
                        "{} points to a network or device path, which isn't allowed",
                        next.display()
                    ));
                }
                // A relative target is relative to the link's directory, which `out` is.
                push_reversed(&mut todo, &mut out, &target);
            }
            // Missing (or not a directory): nothing below it can be a link either.
            _ => out = next,
        }
    }
    Ok(out)
}

/// Write `bytes` to `path`, refusing if `path` itself is a symlink (`O_NOFOLLOW`). For a path
/// from [`resolve`], which already follows every link, this only matters if a link appears
/// between the check and the write.
pub fn write_nofollow(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.custom_flags(libc::O_NOFOLLOW);
    }
    o.open(path)?.write_all(bytes)
}

/// Read a file that Lumo Code loads by itself from the workspace (instructions, project memory,
/// skills, prompt templates), only if it really is inside `root` once symlinks are followed.
/// `Ok(None)` when there's nothing to read (missing, dangling, not text); `Err` when it links
/// outside the workspace or isn't a regular file. The error names `path` relative to `root`,
/// never the contents.
pub fn read_inside(root: &Path, path: &Path) -> Result<Option<String>, String> {
    if path.symlink_metadata().is_err() {
        return Ok(None);
    }
    let shown = (path.strip_prefix(root))
        .map_or_else(|_| relative(root, path), |p| p.display().to_string());
    let root = canon(root).map_err(|e| format!("workspace root: {e}"))?;
    // Link by link, never through the OS: a link to a network path is refused before anything
    // touches it (see `real_path`).
    let real = real_path(&root.join(path)).map_err(|e| format!("{e}; {shown} not loaded"))?;
    if !real.starts_with(&root) {
        return Err(format!("{shown} links outside the workspace; not loaded"));
    }
    // `real` has no links left, so this doesn't follow one.
    let Ok(meta) = real.symlink_metadata() else {
        return Ok(None);
    };
    // Before opening: opening a FIFO would block.
    if !meta.is_file() {
        return Err(format!("{shown} isn't a regular file; not loaded"));
    }
    let mut o = std::fs::OpenOptions::new();
    o.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.custom_flags(libc::O_NOFOLLOW);
    }
    let mut text = String::new();
    let read = o
        .open(&real)
        .and_then(|mut f| std::io::Read::read_to_string(&mut f, &mut text));
    Ok(read.ok().map(|_| text))
}

fn dirs_home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// Path relative to the root for display and traces.
pub fn relative(root: &Path, p: &Path) -> String {
    let root = canon(root).unwrap_or_else(|_| root.to_path_buf());
    p.strip_prefix(&root).unwrap_or(p).display().to_string()
}

/// Why a file at `resolved` runs, or makes something run, without anyone asking: git hooks and
/// config, shell startup files, editor tasks, package manager config, login items, Lumo Code's
/// own project settings. Writing one is approved on its own, even where writes otherwise aren't
/// asked about.
///
/// Matched on the names in the path, in any case (macOS and Windows file systems ignore it).
/// Give it the resolved path relative to the workspace root when it's inside, so the folders the
/// workspace itself sits in don't count.
pub fn auto_executed(resolved: &Path) -> Option<&'static str> {
    let names: Vec<String> = (resolved.components())
        .filter_map(|c| match c {
            Component::Normal(n) => Some(n.to_string_lossy().to_lowercase()),
            _ => None,
        })
        .collect();
    let has = |n: &str| names.iter().any(|x| x == n);
    let has_run = |run: &[&str]| names.windows(run.len()).any(|w| w == run);
    let file = names.last().map_or("", String::as_str);
    if has(".git") {
        return Some("writes in a .git folder, whose hooks and config git runs");
    }
    if has(".husky") || file == ".pre-commit-config.yaml" {
        return Some("writes a git hook setup, which runs at the next commit");
    }
    if matches!(file, ".gitconfig" | ".gitmodules") {
        return Some("writes git configuration, which can make git run commands");
    }
    if has(".vscode") || has(".idea") {
        return Some("writes editor settings, which can run tasks when the folder is opened");
    }
    if matches!(file, ".npmrc" | ".yarnrc.yml") {
        return Some("writes package manager configuration, which can run commands on install");
    }
    if file == ".envrc" {
        return Some("writes .envrc, which direnv runs on entering the folder");
    }
    if matches!(
        file,
        ".bashrc"
            | ".bash_profile"
            | ".bash_login"
            | ".profile"
            | ".zshrc"
            | ".zprofile"
            | ".zshenv"
            | ".zlogin"
    ) {
        return Some("writes a shell startup file, which runs in every new shell");
    }
    if file.ends_with("profile.ps1") {
        return Some("writes a PowerShell profile, which runs in every new PowerShell");
    }
    if has_run(&["library", "launchagents"])
        || has_run(&[".config", "autostart"])
        || has_run(&["start menu", "programs", "startup"])
    {
        return Some("writes a login item, which runs at the next login");
    }
    if has(".lumo") {
        return Some("writes Lumo Code's project settings, which can make it run commands");
    }
    None
}

/// Why a write to this file (resolved, relative to the workspace when inside it) needs a look: a
/// build, test run or CI job runs it, so a planted line runs the next time someone builds.
pub fn build_runner(resolved: &Path) -> Option<&'static str> {
    let names: Vec<String> = (resolved.components())
        .filter_map(|c| match c {
            Component::Normal(n) => Some(n.to_string_lossy().to_lowercase()),
            _ => None,
        })
        .collect();
    let file = names.last().map_or("", String::as_str);
    if names.iter().any(|n| {
        matches!(
            n.as_str(),
            ".cargo" | ".github" | ".circleci" | ".mvn" | ".gitlab"
        )
    }) {
        return Some("writes build or CI configuration, which a build or test run executes");
    }
    matches!(
        file,
        "makefile"
            | "gnumakefile"
            | "justfile"
            | "taskfile.yml"
            | "build.rs"
            | "cargo.toml"
            | "rust-toolchain"
            | "rust-toolchain.toml"
            | "package.json"
            | "pyproject.toml"
            | "setup.py"
            | "setup.cfg"
            | "conftest.py"
            | "tox.ini"
            | "noxfile.py"
            | ".gitlab-ci.yml"
            | ".travis.yml"
            | "jenkinsfile"
            | "azure-pipelines.yml"
            | "gemfile"
            | "rakefile"
            | "pom.xml"
            | "build.gradle"
            | "build.gradle.kts"
            | "settings.gradle"
            | "cmakelists.txt"
            | "composer.json"
    )
    .then_some("writes a build or test script, which runs the next time someone builds")
}

#[cfg(test)]
mod auto_executed_tests {
    use super::*;

    #[test]
    fn files_that_run_on_their_own_are_named_in_any_case_and_depth() {
        for p in [
            ".husky/pre-commit",
            "sub/.git/hooks/pre-commit",
            ".git/config",
            ".envrc",
            ".ENVRC",
            ".vscode/tasks.json",
            ".idea/workspace.xml",
            ".pre-commit-config.yaml",
            ".gitconfig",
            "vendor/x/.gitmodules",
            ".npmrc",
            ".yarnrc.yml",
            ".zshrc",
            ".bash_profile",
            ".profile",
            "Documents/PowerShell/Microsoft.PowerShell_profile.ps1",
            "Library/LaunchAgents/x.plist",
            ".config/autostart/x.desktop",
            "AppData/Roaming/Microsoft/Windows/Start Menu/Programs/Startup/x.bat",
            ".lumo/hooks.json",
            "/home/u/.zshrc",
        ] {
            assert!(auto_executed(Path::new(p)).is_some(), "{p}");
        }
        for p in [
            "src/main.rs",
            "README.md",
            "gitconfig.md",
            "docs/vscode.md",
            "Library/notes.txt",
            "profile.txt",
        ] {
            assert!(auto_executed(Path::new(p)).is_none(), "{p}");
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_folder_added_with_add_dir_can_be_used_and_the_rest_still_cannot() {
        let root = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let other = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let third = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        std::fs::write(other.path().join("a.txt"), "x").unwrap();
        let file = other.path().join("a.txt");
        let asked = file.to_str().unwrap();
        assert!(resolve(root.path(), asked).is_err());
        add_dir(other.path()).unwrap();
        assert!(resolve(root.path(), asked).is_ok());
        // Only what was added, and not the folder's neighbours or a parent path trick.
        let sneaky = format!(
            "{}/../{}/x",
            other.path().display(),
            third.path().file_name().unwrap().to_string_lossy()
        );
        assert!(resolve(root.path(), &sneaky).is_err(), "{sneaky}");
        assert!(add_dir(Path::new("/")).is_err(), "not the whole disk");
        assert!(add_dir(&file).is_err(), "not a file");
        assert!(add_dir(Path::new("/no/such/folder")).is_err());
        assert!(extra_dirs().contains(&canon(&other.path()).unwrap()));
    }

    #[cfg(unix)]
    #[test]
    fn writes_go_to_the_private_scratch_folder_but_reads_still_reach_tmp() {
        let root = tempfile::tempdir().unwrap();
        let own = crate::scratch::dir().expect("a scratch folder");
        let inside = own.join("probe.txt");
        assert!(resolve_write(root.path(), inside.to_str().unwrap()).is_ok());
        let shared = std::env::temp_dir().join("owl-test-shared.txt");
        let err = resolve_write(root.path(), shared.to_str().unwrap()).unwrap_err();
        assert!(err.contains("scratch folder"), "{err}");
        // Reading elsewhere under the machine's temp folder is as before.
        assert!(resolve_or_scratch(root.path(), shared.to_str().unwrap()).is_ok());
        // The workspace itself is always writable.
        assert!(resolve_write(root.path(), "a.txt").is_ok());
        // Files in the private folder get no "delete it" reminder: they go with the session.
        assert_eq!(new_scratch_path(&inside), None);
        assert!(crate::scratch::contains(&inside));
    }

    use super::*;

    #[test]
    fn stays_inside_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("src")).unwrap();
        let canon = canon(&root).unwrap();
        assert_eq!(
            resolve(root, "src/new.rs").unwrap(),
            canon.join("src/new.rs")
        );
        assert_eq!(
            resolve(root, "./src/../a/b.rs").unwrap(),
            canon.join("a/b.rs")
        );
        assert!(resolve(root, "../escape").is_err());
        assert!(resolve(root, "/etc/passwd").is_err());
    }

    #[test]
    fn scratch_directories_are_allowed_where_asked() {
        // The nix sandbox has NO /tmp at all and sets TMPDIR=/build/tmp. So the
        // scratch set here is exactly {temp_dir}, and the test must speak its language:
        // a hardcoded /tmp assertion fails on two counts (no such directory, and not a
        // scratch dir). Derive every expectation from scratch_dirs() instead of from
        // literals -- same three claims (outside-scratch rejected, inside-allowed,
        // workspace-relative allowed), any machine.
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let scratch = scratch_dirs()
            .into_iter()
            .next()
            .expect("at least one scratch directory");
        let tmp = std::env::temp_dir().join("lumo-scratch-test.txt");
        let tmp = tmp.to_str().unwrap();
        assert!(resolve(root, tmp).is_err());
        let p = resolve_or_scratch(root, tmp).unwrap();
        assert!(!in_workspace(root, &p));
        assert!(in_workspace(
            root,
            &resolve_or_scratch(root, "a.txt").unwrap()
        ));
        assert!(resolve_or_scratch(root, "/etc/passwd").is_err());
        let inside_scratch = scratch.join("x").join("y.txt");
        assert!(
            resolve_or_scratch(root, inside_scratch.to_str().unwrap()).is_ok(),
            "{inside_scratch:?} is under a scratch dir"
        );
    }

    #[test]
    fn network_and_device_paths_are_refused_before_any_lookup() {
        let dir = tempfile::tempdir().unwrap();
        for p in [
            r"\\attacker\share\x",
            "//attacker/share/x",
            r"/\attacker\share",
            r"\\.\pipe\x",
            r"\\?\UNC\attacker\share",
        ] {
            assert!(is_remote(p), "{p}");
            let err = resolve_or_scratch(dir.path(), p).unwrap_err();
            assert!(err.contains("network or device path"), "{p}: {err}");
            assert_eq!(new_scratch_path(Path::new(p)), None, "{p}");
        }
        for p in ["src/a.rs", "/etc/passwd", "./x", "a//b"] {
            assert!(!is_remote(p), "{p}");
        }
        if cfg!(windows) {
            assert!(!is_remote(r"C:\Users\me\a.txt"));
            assert!(!is_remote(r"\\?\C:\Users\me\a.txt"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_network_path_is_refused_before_its_target_is_looked_at() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir(root.join("docs")).unwrap();
        for target in ["//host/share/x", r"\\host\share\x"] {
            let _ = std::fs::remove_file(root.join("docs/x"));
            symlink(target, root.join("docs/x")).unwrap();
            let err = resolve(root, "docs/x").unwrap_err();
            assert!(
                err.contains("points to a network or device path"),
                "{target}: {err}"
            );
            let err = resolve(root, "docs/x/deeper").unwrap_err();
            assert!(
                err.contains("points to a network or device path"),
                "{target}: {err}"
            );
            // As the instruction file, loaded with no tool call.
            let err = read_inside(root, &root.join("docs/x")).unwrap_err();
            assert!(err.contains("network or device path"), "{target}: {err}");
            assert!(err.contains("not loaded"), "{err}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_link_to_a_unc_path_is_refused_promptly() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        // Needs Developer Mode or the right to create symlinks; skip where that's missing.
        if std::os::windows::fs::symlink_file(r"\\127.0.0.1\nonexistent\x", root.join("x")).is_err()
        {
            return;
        }
        let started = std::time::Instant::now();
        let err = resolve(root, "x").unwrap_err();
        assert!(err.contains("network or device path"), "{err}");
        assert!(read_inside(root, &root.join("x")).is_err());
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }

    #[cfg(unix)]
    #[test]
    fn read_inside_follows_links_inside_and_refuses_ones_outside() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("real.md"), "hi").unwrap();
        std::fs::write(outside.path().join("secret.md"), "no").unwrap();
        symlink("real.md", root.join("AGENTS.md")).unwrap();
        symlink(outside.path().join("secret.md"), root.join("out.md")).unwrap();
        symlink("missing.md", root.join("dangling.md")).unwrap();
        assert_eq!(
            read_inside(root, &root.join("AGENTS.md")),
            Ok(Some("hi".into()))
        );
        let err = read_inside(root, &root.join("out.md")).unwrap_err();
        assert!(err.contains("links outside the workspace"), "{err}");
        assert_eq!(read_inside(root, &root.join("dangling.md")), Ok(None));
        assert_eq!(read_inside(root, &root.join("none.md")), Ok(None));
        let err = read_inside(root, root).unwrap_err();
        assert!(err.contains("isn't a regular file"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn symlink_escape_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();
        assert!(resolve(dir.path(), "link/file").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn resolve_refuses_a_dangling_symlink_that_leaves_the_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("zshenv");
        std::os::unix::fs::symlink(&target, dir.path().join("x.sh")).unwrap();
        assert!(resolve(dir.path(), "x.sh").is_err());
        // A relative link, as a cloned repo would ship it.
        // Both temp dirs are siblings.
        let rel = PathBuf::from("..")
            .join(outside.path().file_name().unwrap())
            .join("zshenv");
        std::os::unix::fs::symlink(rel, dir.path().join("y.sh")).unwrap();
        assert!(resolve(dir.path(), "y.sh").is_err());
        // Scratch directories are allowed for the file tools, but not a home-like directory.
        let home = tempfile::Builder::new()
            .prefix(".test-outside-")
            .tempdir_in(env!("CARGO_MANIFEST_DIR"))
            .unwrap();
        std::os::unix::fs::symlink(home.path().join(".zshenv"), dir.path().join("z.sh")).unwrap();
        assert!(resolve_or_scratch(dir.path(), "z.sh").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn resolve_refuses_a_dangling_symlink_in_a_parent_directory() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path().join("missing"), dir.path().join("d")).unwrap();
        assert!(resolve(dir.path(), "d/a/b.txt").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn resolve_follows_a_dangling_symlink_whose_target_is_inside() {
        let dir = tempfile::tempdir().unwrap();
        let canon = canon(&dir.path()).unwrap();
        std::fs::create_dir(dir.path().join("conf")).unwrap();
        std::os::unix::fs::symlink("conf/dev.json", dir.path().join("config.json")).unwrap();
        assert_eq!(
            resolve(dir.path(), "config.json").unwrap(),
            canon.join("conf/dev.json")
        );
        // The target's directory doesn't exist yet either.
        std::os::unix::fs::symlink("gen/out.txt", dir.path().join("out.txt")).unwrap();
        assert_eq!(
            resolve(dir.path(), "out.txt").unwrap(),
            canon.join("gen/out.txt")
        );
    }

    #[cfg(unix)]
    #[test]
    fn resolve_follows_a_chain_of_links_and_refuses_one_that_ends_outside() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let canon = canon(&dir.path()).unwrap();
        std::os::unix::fs::symlink("b", dir.path().join("a")).unwrap();
        std::os::unix::fs::symlink("c.txt", dir.path().join("b")).unwrap();
        assert_eq!(resolve(dir.path(), "a").unwrap(), canon.join("c.txt"));
        std::os::unix::fs::symlink("q", dir.path().join("p")).unwrap();
        std::os::unix::fs::symlink(outside.path().join("r"), dir.path().join("q")).unwrap();
        assert!(resolve(dir.path(), "p").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn resolve_refuses_a_symlink_loop() {
        let dir = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink("m", dir.path().join("n")).unwrap();
        std::os::unix::fs::symlink("n", dir.path().join("m")).unwrap();
        assert!(resolve(dir.path(), "m").is_err());
        assert!(resolve(dir.path(), "m/x").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn resolve_still_follows_a_symlink_to_an_existing_file_inside() {
        let dir = tempfile::tempdir().unwrap();
        let canon = canon(&dir.path()).unwrap();
        std::fs::write(dir.path().join("README.md"), "hi").unwrap();
        std::fs::create_dir(dir.path().join("docs")).unwrap();
        std::os::unix::fs::symlink("../README.md", dir.path().join("docs/README.md")).unwrap();
        assert_eq!(
            resolve(dir.path(), "docs/README.md").unwrap(),
            canon.join("README.md")
        );
    }

    #[test]
    fn git_dir_is_recognised_in_any_case() {
        let dir = tempfile::tempdir().unwrap();
        let canon = canon(&dir.path()).unwrap();
        for spelling in [".git", ".GIT", ".Git"] {
            assert!(in_git_dir(dir.path(), &canon.join(spelling).join("config")));
        }
        assert!(!in_git_dir(dir.path(), &canon.join(".github/workflows")));
        assert!(!in_git_dir(dir.path(), &canon.join("src/.gitignore")));
        // A nested repository's git dir, or a `.git` file naming one, is git's too.
        for nested in ["src/.git", "x/.git/config", "a/b/.GIT/HEAD", "x/.Git"] {
            assert!(in_git_dir(dir.path(), &canon.join(nested)), "{nested}");
        }
    }

    #[test]
    fn new_scratch_paths_are_the_top_entry_or_the_file() {
        let scratch = std::env::temp_dir();
        let top = scratch.join(format!("lumo-scratch-test-{}", std::process::id()));
        let file = top.join("probe.js");
        assert_eq!(new_scratch_path(&file), Some(top.clone()));
        std::fs::create_dir_all(&top).unwrap();
        assert_eq!(new_scratch_path(&file), Some(file.clone()));
        std::fs::write(&file, "").unwrap();
        assert_eq!(new_scratch_path(&file), None);
        std::fs::remove_dir_all(&top).unwrap();
        assert_eq!(
            new_scratch_path(&scratch),
            None,
            "the scratch dir itself isn't"
        );
        assert_eq!(new_scratch_path(Path::new("/usr/local/bin/x")), None);
        assert_eq!(new_scratch_path(Path::new("src/a.rs")), None);
    }
}
