//! Before the model commits or pushes: look at what is about to go in for API keys, tokens and
//! passwords, and stop if there is one. Uses the same patterns as the privacy guard. It reads
//! only what git says is staged (or, for a push, the commits about to go out), and it says
//! where the secret is, never what it is. Owl addition.

use std::path::Path;
use std::process::Command;

use lumo_llm::privacy::find_secrets;

/// Whether a shell command line runs `git commit` or `git push` (in any part of it).
fn git_step(command: &str) -> Option<&'static str> {
    // Also split at brackets, backticks and quotes, so `(git commit ..)`, `$(..)` and
    // `sh -c "git commit .."` are seen. A quoted mention only costs a scan.
    for part in command.split([';', '|', '&', '\n', '(', ')', '`', '"', '\'']) {
        let words: Vec<&str> = part.split_whitespace().collect();
        // The command itself: after any `VAR=value` words, and only if it is git.
        let at = words.iter().take_while(|w| w.contains('=')).count();
        if words.get(at) != Some(&"git") {
            continue;
        }
        // `git -C dir commit`, `git -c k=v commit`: skip the options that come before the verb.
        let mut i = at + 1;
        while i < words.len() && words[i].starts_with('-') {
            i += if matches!(words[i], "-C" | "-c" | "--git-dir" | "--work-tree") {
                2
            } else {
                1
            };
        }
        match words.get(i).copied() {
            Some("commit") => {
                let all = words[i..].iter().any(|w| {
                    *w == "--all" || (w.starts_with('-') && !w.starts_with("--") && w.contains('a'))
                });
                return Some(if all { "commit-all" } else { "commit" });
            }
            Some("push") => return Some("push"),
            _ => {}
        }
    }
    None
}

fn git(root: &Path, args: &[&str]) -> Option<String> {
    // Nothing the repository's own config says may run: no external diff or text conversion
    // programs, no file-system monitor.
    let out = Command::new("git")
        .args(["--no-pager", "-c", "core.fsmonitor=false"])
        .args(args)
        .args(["--no-ext-diff", "--no-textconv", "--no-color", "-U0"])
        .current_dir(root)
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Added lines of a diff that hold a secret: `(file, line number in the new file, what kind)`.
fn secrets_in(diff: &str) -> Vec<(String, usize)> {
    let (mut file, mut line, mut found) = (String::new(), 0usize, Vec::new());
    for l in diff.lines() {
        if let Some(f) = l.strip_prefix("+++ b/") {
            file = f.to_string();
        } else if l.starts_with("@@") {
            // `@@ -a,b +c,d @@`: c is the first new line.
            line = l
                .split_whitespace()
                .find(|w| w.starts_with('+'))
                .and_then(|w| w[1..].split(',').next())
                .and_then(|n| n.parse().ok())
                .unwrap_or(0);
        } else if let Some(added) = l.strip_prefix('+') {
            // A key's header line on its own is enough: the body is wrapped over many lines, so
            // no single added line holds the whole key.
            let pem_header = added.contains("-----BEGIN") && added.contains("PRIVATE KEY-----");
            if !l.starts_with("+++") && (pem_header || !find_secrets(added).is_empty()) {
                found.push((file.clone(), line));
            }
            line += 1;
        }
    }
    found
}

/// Why this command should not run: it commits or pushes something that holds a secret.
pub fn refuse(command: &str, root: &Path) -> Option<String> {
    let step = git_step(command)?;
    let diff = match step {
        "commit" => git(root, &["diff", "--cached"])?,
        "commit-all" => {
            git(root, &["diff", "HEAD"]).or_else(|| git(root, &["diff", "--cached"]))?
        }
        // The commits the push would send: those past the upstream branch, or, on a branch with
        // none yet (its first push), every commit that no remote branch has.
        _ => git(root, &["diff", "@{upstream}..HEAD"]).or_else(|| {
            git(
                root,
                &[
                    "log",
                    "-p",
                    "--no-merges",
                    "--format=",
                    "HEAD",
                    "--not",
                    "--remotes",
                ],
            )
        })?,
    };
    let found = secrets_in(&diff);
    if found.is_empty() {
        return None;
    }
    let places: Vec<String> = found
        .iter()
        .take(5)
        .map(|(f, n)| format!("{f}:{n}"))
        .collect();
    Some(format!(
        "What would go in has what looks like a secret (an API key, token or password) at {}{}. \
         Take it out (and use an environment variable or a file that git ignores), then try \
         again. If it is not a secret, the user can run the command themselves with ! at the prompt.",
        places.join(", "),
        if found.len() > 5 { " and more" } else { "" }
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(root: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .args(args)
            .current_dir(root)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?}");
    }

    #[test]
    fn commits_and_pushes_are_told_apart() {
        assert_eq!(git_step("git commit -m x"), Some("commit"));
        assert_eq!(
            git_step("git add . && git commit -am x"),
            Some("commit-all")
        );
        assert_eq!(git_step("git -C sub commit --all"), Some("commit-all"));
        assert_eq!(git_step("git push origin main"), Some("push"));
        assert_eq!(git_step("git log --oneline"), None);
        assert_eq!(git_step("echo git commit"), None);
    }

    #[test]
    fn subshells_and_sh_c_count_as_git_steps() {
        assert_eq!(git_step("(git commit -m x)"), Some("commit"));
        assert_eq!(git_step("sh -c \"git commit -m x\""), Some("commit"));
        assert_eq!(git_step("echo $(git push origin main)"), Some("push"));
    }

    #[test]
    fn a_wrapped_key_and_a_first_push_are_caught() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        run(root, &["init", "-q"]);
        // The key is wrapped over lines, so no single line holds all of it.
        let begin = ["-----BEGIN RSA PRIV", "ATE KEY-----"].concat();
        let end = ["-----END RSA PRIV", "ATE KEY-----"].concat();
        let body = "MIIEowIBAAKCAQEA0Z3VS5JJcds3xfn\n/ygWyF8PbnGy0AHB7MhgHcTz6sE2I2yPB\n";
        std::fs::write(root.join("id.pem"), format!("{begin}\n{body}{end}\n")).unwrap();
        run(root, &["add", "id.pem"]);
        run(root, &["commit", "-q", "-m", "add"]);
        // No upstream branch yet: the first push still looks at what would go out.
        let why = refuse("git push -u origin main", root).expect("refused");
        assert!(why.contains("id.pem:1"), "{why}");
        assert!(
            !why.contains("MIIEow"),
            "the key itself is never shown: {why}"
        );
    }

    #[test]
    fn a_staged_secret_stops_the_commit_and_is_not_repeated() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        run(root, &["init", "-q"]);
        std::fs::write(root.join("ok.txt"), "nothing here\n").unwrap();
        run(root, &["add", "ok.txt"]);
        assert_eq!(refuse("git commit -m a", root), None);
        let key = format!("API_KEY=sk-{}", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6");
        std::fs::write(root.join("conf.env"), format!("x=1\n{key}\n")).unwrap();
        run(root, &["add", "conf.env"]);
        let why = refuse("git commit -m b", root).expect("refused");
        assert!(why.contains("conf.env:2"), "{why}");
        assert!(
            !why.contains("sk-a1B2"),
            "the secret itself is never shown: {why}"
        );
        assert_eq!(refuse("git status", root), None);
        // Outside a repository there is nothing to look at.
        let plain = tempfile::tempdir().unwrap();
        assert_eq!(refuse("git commit -m c", plain.path()), None);
    }
}
