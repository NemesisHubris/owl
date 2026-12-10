//! A git worktree for one agent run (an agent file's `isolation: worktree`).
//!
//! The agent edits its own checkout on its own branch, so it can't overwrite what the user is
//! doing in the project and several agents can edit at once. When it ends, a checkout with no
//! changes and no commits is removed; anything else is kept, and the report says where.
//!
//! Care taken, because the agent's checkout is where untrusted text was acted on:
//! - Every git command here runs with hooks, fsmonitor and `ext::` remotes switched off, and
//!   bare repositories planted in the tree not trusted, over whatever the repository's config
//!   says (the same settings Hunt-fix uses).
//! - Nothing is removed unless git itself says it is clean *and* the branch is still where it
//!   started. A question git can't answer keeps the checkout.
//! - Worktrees live under the user's cache folder, not under `~/.lumo` (the settings guard
//!   refuses edits there) and not inside the project.
//! - No git repository, or no git: the run is refused, never done unisolated.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

#[cfg(unix)]
const NULL_DEVICE: &str = "/dev/null";
#[cfg(not(unix))]
const NULL_DEVICE: &str = "NUL";

/// One agent's checkout.
#[derive(Debug, Clone)]
pub struct Worktree {
    /// The project's own checkout the worktree was made from.
    pub repo: PathBuf,
    pub path: PathBuf,
    pub branch: String,
    /// The commit it started at.
    pub start: String,
}

/// What became of a checkout when its agent ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing changed, so it was removed.
    Removed,
    /// Kept: `why` says what is in it, `changes` is `git diff --stat` against where it began.
    Kept { why: String, changes: String },
}

impl Outcome {
    /// A line for the agent's report to the main agent.
    pub fn note(&self, tree: &Worktree) -> String {
        match self {
            Outcome::Removed => {
                "Worked in its own git worktree; it changed nothing, so the worktree was removed."
                    .into()
            }
            Outcome::Kept { why, changes } => {
                let mut s = format!(
                    "Worked in its own git worktree, kept because {why}: {} on branch {}.",
                    tree.path.display(),
                    tree.branch
                );
                if !changes.is_empty() {
                    s.push_str("\n");
                    s.push_str(changes);
                }
                s.push_str(&format!(
                    "\nThe project's own files are untouched. To take the work: `git merge {}` (or `git diff {}...{}`); to drop it: `git worktree remove --force {}` then `git branch -D {}`.",
                    tree.branch,
                    tree.start.get(..8).unwrap_or(&tree.start),
                    tree.branch,
                    tree.path.display(),
                    tree.branch
                ));
                s
            }
        }
    }
}

fn overrides() -> [String; 4] {
    [
        format!("core.hooksPath={NULL_DEVICE}"),
        "core.fsmonitor=false".into(),
        "protocol.ext.allow=never".into(),
        "safe.bareRepository=explicit".into(),
    ]
}

async fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.arg("-C").arg(dir);
    for o in overrides() {
        cmd.arg("-c").arg(o);
    }
    let out = cmd
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .await
        .context("couldn't run git")?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        bail!("git {}: {}", args.first().unwrap_or(&""), err.trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Where the project's agent worktrees go.
fn home(root: &Path) -> PathBuf {
    let key = crate::session::project_dir(root)
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_else(|| "project".into());
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("owl")
        .join("worktrees")
        .join(key)
}

/// `name` as a part of a branch or folder name.
fn slug(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let s = s.trim_matches('-');
    if s.is_empty() {
        "agent".into()
    } else {
        s.chars().take(30).collect()
    }
}

/// A checkout of the project's current commit on a new branch `owl/<label>-<id>`. Changes in the
/// project that aren't committed yet are not in it.
pub async fn create(root: &Path, label: &str) -> Result<Worktree> {
    let top = git(root, &["rev-parse", "--show-toplevel"])
        .await
        .map_err(|e| {
            anyhow::anyhow!(
                "isolation: worktree needs the project to be a git repository with git installed ({e}); the agent was not run"
            )
        })?;
    let repo = PathBuf::from(top.trim());
    let start = git(&repo, &["rev-parse", "HEAD"])
        .await
        .map_err(|_| {
            anyhow::anyhow!("isolation: worktree needs at least one commit in the repository; the agent was not run")
        })?
        .trim()
        .to_string();
    let id = format!("{:x}{:04x}", crate::now_ms(), std::process::id() & 0xffff);
    let name = format!("{}-{id}", slug(label));
    let branch = format!("owl/{name}");
    let base = home(root);
    std::fs::create_dir_all(&base).with_context(|| format!("create {}", base.display()))?;
    let path = base.join(&name);
    git(
        &repo,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            &branch,
            &path.to_string_lossy(),
            &start,
        ],
    )
    .await?;
    Ok(Worktree {
        repo,
        path,
        branch,
        start,
    })
}

/// End of the agent's run: remove the checkout if nothing changed in it, otherwise keep it.
pub async fn finish(tree: &Worktree) -> Outcome {
    let kept = |why: &str, changes: String| Outcome::Kept {
        why: why.into(),
        changes,
    };
    let stat = || async {
        git(&tree.path, &["diff", "--stat", &tree.start])
            .await
            .unwrap_or_default()
            .trim()
            .to_string()
    };
    // `-uall` so an untracked file inside a new folder counts.
    let status = match git(&tree.path, &["status", "--porcelain", "-uall"]).await {
        Ok(s) => s,
        Err(_) => return kept("git could not say whether it changed", String::new()),
    };
    let head = match git(&tree.path, &["rev-parse", "HEAD"]).await {
        Ok(h) => h.trim().to_string(),
        Err(_) => return kept("git could not say where it ended", String::new()),
    };
    if !status.trim().is_empty() {
        return kept("it has uncommitted changes", stat().await);
    }
    if head != tree.start {
        return kept("it has commits", stat().await);
    }
    // Clean and where it began. `remove` without `--force`: git refuses if it disagrees.
    if git(
        &tree.repo,
        &["worktree", "remove", &tree.path.to_string_lossy()],
    )
    .await
    .is_err()
    {
        return kept("git would not remove it", String::new());
    }
    // The branch only if it still points at the start (it does, as checked above).
    let _ = git(&tree.repo, &["branch", "-D", &tree.branch]).await;
    Outcome::Removed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(dir: &Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }

    fn repo() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        run(d.path(), &["init", "-q"]);
        std::fs::write(d.path().join("a.txt"), "one\n").unwrap();
        run(d.path(), &["add", "."]);
        run(d.path(), &["commit", "-q", "-m", "first"]);
        d
    }

    #[tokio::test]
    async fn an_unchanged_worktree_is_removed_and_a_changed_one_is_kept() {
        let d = repo();
        let t = create(d.path(), "Fix It!").await.unwrap();
        assert!(t.branch.starts_with("owl/fix-it-"), "{}", t.branch);
        assert!(t.path.join("a.txt").is_file());
        // The project's own files are not the agent's.
        std::fs::write(t.path.join("b.txt"), "x").unwrap();
        assert!(!d.path().join("b.txt").exists());
        // An untracked file keeps it.
        let o = finish(&t).await;
        assert!(
            matches!(&o, Outcome::Kept { why, .. } if why.contains("uncommitted")),
            "{o:?}"
        );
        assert!(t.path.is_dir());
        assert!(o.note(&t).contains(&t.branch));
        // Removed by hand, then a clean one goes by itself.
        std::fs::remove_file(t.path.join("b.txt")).unwrap();
        assert_eq!(finish(&t).await, Outcome::Removed);
        assert!(!t.path.exists());
        assert!(
            git(d.path(), &["rev-parse", "--verify", &t.branch])
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_commit_keeps_it_and_no_repository_refuses_the_run() {
        let d = repo();
        let t = create(d.path(), "w").await.unwrap();
        std::fs::write(t.path.join("c.txt"), "y").unwrap();
        run(&t.path, &["add", "."]);
        run(&t.path, &["commit", "-q", "-m", "c"]);
        let o = finish(&t).await;
        assert!(
            matches!(&o, Outcome::Kept { why, changes } if why == "it has commits" && changes.contains("c.txt")),
            "{o:?}"
        );
        let _ = git(
            d.path(),
            &["worktree", "remove", "--force", &t.path.to_string_lossy()],
        )
        .await;
        let plain = tempfile::tempdir().unwrap();
        let e = create(plain.path(), "w").await.unwrap_err().to_string();
        assert!(e.contains("agent was not run"), "{e}");
    }
}
