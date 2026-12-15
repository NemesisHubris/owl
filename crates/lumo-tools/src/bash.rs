use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::FutureExt;
use futures::future::BoxFuture;
use lumo_llm::ToolSpec;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt};

use crate::background::{Buf, handed_off, pump};
use crate::compress::{OutputStore, compress};
use crate::path::{relative, resolve};
use crate::shell::{self, Verdict};
use crate::{Detail, Effect, Tool, ToolContext, ToolOutput, str_arg, tail};

const DEFAULT_TIMEOUT_MS: u64 = 120_000;
const MAX_TIMEOUT_MS: u64 = 600_000;
const CAPTURE_LIMIT: usize = 4 * 1024 * 1024;
const MODEL_OUTPUT_LIMIT: usize = 30_000;
const DISPLAY_OUTPUT_LIMIT: usize = 64 * 1024;

/// Runs commands. With `outputs`, long output is shortened for the model (see [`compress`]) and
/// kept whole for `bash__output`.
#[derive(Default)]
pub struct BashRun {
    pub outputs: Option<Arc<OutputStore>>,
}

impl Tool for BashRun {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "bash__run".into(),
            description: if self.outputs.is_some() {
                "Run a shell command in the workspace (bash -c) and return its exit code, stdout and stderr. \
                Use for builds, tests, git and other local CLI tools, not to read, search or change files \
                (the filesystem__ tools do that, and commands that write workspace files are refused) \
                and not for network requests (web__fetch does those). \
                Commands are non-interactive (stdin is closed). Long output is shortened: repeated and progress lines are collapsed (errors and warnings are \
                always kept) and only the last 30k characters are shown; bash__output reads the full output."
            } else {
                "Run a shell command in the workspace (bash -c) and return its exit code, stdout and stderr. \
                Use for builds, tests, git and other local CLI tools, not to read, search or change files \
                (the filesystem__ tools do that, and commands that write workspace files are refused) \
                and not for network requests (web__fetch does those). \
                Commands are non-interactive (stdin is closed). Long output is truncated to the last 30k characters."
            }
            .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "The shell command to execute" },
                    "timeout": { "type": "integer", "description": "Timeout in milliseconds (default 120000, max 600000)" },
                    "cwd": { "type": "string", "description": "Working directory inside the workspace (default: root)" },
                    "run_in_background": { "type": "boolean", "description": "Start it and return at once with a task id, for servers, watchers and long builds; no timeout applies. Read it with bash__task_output, stop it with bash__task_stop; you are told when it ends." }
                },
                "required": ["command"]
            }),
        }
    }

    fn effect(&self) -> Effect {
        Effect::Execute
    }

    fn title(&self, args: &Value) -> String {
        args.get("command")
            .and_then(Value::as_str)
            .unwrap_or("?")
            .to_string()
    }

    fn place(&self, args: &Value, root: &std::path::Path) -> Option<String> {
        let cwd = args.get("cwd").and_then(Value::as_str)?;
        // One that doesn't resolve fails when run, as before.
        let at = resolve(root, cwd).ok()?;
        (at != resolve(root, ".").ok()?).then(|| relative(root, &at))
    }

    fn refuse(&self, args: &Value, ctx: &ToolContext) -> Option<String> {
        // Only writes are refused. A command that just reads or searches runs, with a note after
        // it (`hint`): refusing cost the agent a step per command, and the answer was one rerun
        // away.
        let command = str_arg(args, "command").ok()?;
        match shell::check(command, &ctx.root) {
            Verdict::Refuse(why) => Some(why),
            // A commit or push with a secret in it, in any mode.
            _ => crate::secretscan::refuse(command, &ctx.root),
        }
    }

    fn hint(&self, args: &Value, ctx: &ToolContext) -> Option<String> {
        match shell::check(str_arg(args, "command").ok()?, &ctx.root) {
            Verdict::Reads(how) | Verdict::Fetches(how) => Some(how.to_string()),
            _ => None,
        }
    }

    fn scratch(&self, args: &Value, _ctx: &ToolContext) -> Vec<std::path::PathBuf> {
        let Ok(command) = str_arg(args, "command") else {
            return Vec::new();
        };
        let mut paths: Vec<_> = (shell::scratch_targets(command).iter())
            .filter_map(|p| crate::path::new_scratch_path(p))
            .collect();
        paths.dedup();
        paths
    }

    fn run<'a>(&'a self, args: Value, ctx: &'a ToolContext) -> BoxFuture<'a, ToolOutput> {
        async move {
            run(&args, ctx, self.outputs.as_deref())
                .await
                .unwrap_or_else(ToolOutput::error)
        }
        .boxed()
    }
}

/// `bash__output`: page or search the full output of an earlier `bash__run`.
pub struct BashOutput {
    pub outputs: Arc<OutputStore>,
}

impl Tool for BashOutput {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "bash__output".into(),
            description:
                "Read the full output of an earlier bash__run whose output was shortened, \
                by the id it gave. Optionally only the lines containing `grep` (case-insensitive), \
                or from line `from_line` on. Returns at most 30k characters per call."
                    .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "id": { "type": "integer", "description": "The output id bash__run gave" },
                    "grep": { "type": "string", "description": "Only lines containing this text" },
                    "from_line": { "type": "integer", "description": "First line to return, from 1 (default 1)" }
                },
                "required": ["id"]
            }),
        }
    }

    fn effect(&self) -> Effect {
        Effect::Read
    }

    fn concurrent(&self) -> bool {
        true
    }

    fn title(&self, args: &Value) -> String {
        let id = args.get("id").and_then(Value::as_u64).unwrap_or(0);
        match args.get("grep").and_then(Value::as_str) {
            Some(g) => format!("output #{id} · lines with “{g}”"),
            None => format!("output #{id}"),
        }
    }

    fn run<'a>(&'a self, args: Value, _ctx: &'a ToolContext) -> BoxFuture<'a, ToolOutput> {
        async move {
            read_output(&self.outputs, &args, "run the command again")
                .unwrap_or_else(ToolOutput::error)
        }
        .boxed()
    }
}

/// Lines of the kept output `args["id"]`: those containing `args["grep"]`, or from
/// `args["from_line"]` on, at most 30k characters. `again` says how to get it back once it's
/// no longer kept.
pub fn read_output(outputs: &OutputStore, args: &Value, again: &str) -> Result<ToolOutput, String> {
    let id = args
        .get("id")
        .and_then(Value::as_u64)
        .ok_or("missing integer argument `id`")?;
    let text = outputs.get(id).ok_or_else(|| {
        format!("output #{id} is no longer kept (only the last few are); {again}")
    })?;
    let grep = args
        .get("grep")
        .and_then(Value::as_str)
        .map(str::to_lowercase);
    let from = args
        .get("from_line")
        .and_then(Value::as_u64)
        .unwrap_or(1)
        .max(1) as usize;
    let total = text.lines().count();
    let mut out = String::new();
    let mut last = from.saturating_sub(1);
    let mut shown = 0;
    for (n, line) in text.lines().enumerate().skip(from - 1) {
        if grep
            .as_ref()
            .is_some_and(|g| !line.to_lowercase().contains(g))
        {
            continue;
        }
        if out.len() + line.len() > MODEL_OUTPUT_LIMIT {
            // A line too long for any call: show part of it and move on, or reading never gets
            // past it (each call would stop at the same line with nothing to show).
            if shown == 0 {
                let at = grep.as_deref().map_or(0, |g| match_at(line, g));
                let (part, start, end) = window(line, at, MODEL_OUTPUT_LIMIT);
                out.push_str(&format!(
                    "{}: {}{part}{} [line cut: bytes {start}–{end} of {}]\n",
                    n + 1,
                    if start > 0 { "…" } else { "" },
                    if end < line.len() { "…" } else { "" },
                    line.len()
                ));
                last = n + 1;
                shown = 1;
            }
            break;
        }
        out.push_str(&format!("{}: {line}\n", n + 1));
        last = n + 1;
        shown += 1;
    }
    let mut content = format!("Output #{id}: {total} lines.\n{out}");
    if last < total && grep.is_none() {
        content.push_str(&format!(
            "[lines {from}–{last} of {total}; call again with from_line {} for more]\n",
            last + 1
        ));
    }
    let summary = match &grep {
        Some(_) => format!("{shown} matching lines"),
        None => format!("lines {from}–{last} of {total}"),
    };
    Ok(ToolOutput::ok(content, summary))
}

/// Where `lower` (already lowercased) first matches `line`, ignoring case, in `line`'s bytes.
fn match_at(line: &str, lower: &str) -> usize {
    regex::RegexBuilder::new(&regex::escape(lower))
        .case_insensitive(true)
        .build()
        .ok()
        .and_then(|re| re.find(line))
        .map_or(0, |m| m.start())
}

/// At most `limit` bytes of `line` around byte `at`, starting a little before it so the match
/// has context, on character boundaries. Returns the part and where it starts and ends.
fn window(line: &str, at: usize, limit: usize) -> (&str, usize, usize) {
    let mut start = at
        .saturating_sub(limit / 10)
        .min(line.len().saturating_sub(limit));
    // Up rather than down, so the part still reaches the end of the line when it's meant to; a
    // match starts on a boundary, so this never passes it.
    while !line.is_char_boundary(start) {
        start += 1;
    }
    let mut end = (start + limit).min(line.len());
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    (&line[start..end], start, end)
}

pub(crate) async fn read_capped<R: AsyncRead + Unpin>(mut r: R) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match r.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                out.extend_from_slice(&buf[..n]);
                if out.len() > CAPTURE_LIMIT {
                    out.drain(..out.len() - CAPTURE_LIMIT);
                }
            }
        }
    }
    out
}

/// A command that runs `script` in bash, or `sh` without it. On Windows that's Git for Windows'
/// bash, and PowerShell when Git isn't installed.
pub fn shell_command(script: &str) -> tokio::process::Command {
    let (program, flags) = shell();
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(*flags).arg(script);
    cmd
}

#[cfg(not(windows))]
fn shell() -> &'static (std::path::PathBuf, &'static [&'static str]) {
    static SHELL: std::sync::OnceLock<(std::path::PathBuf, &[&str])> = std::sync::OnceLock::new();
    SHELL.get_or_init(|| {
        let bash = std::path::Path::new("/bin/bash");
        let program = if bash.exists() {
            bash
        } else {
            std::path::Path::new("/bin/sh")
        };
        (program.to_path_buf(), &["-c"])
    })
}

#[cfg(windows)]
fn shell() -> &'static (std::path::PathBuf, &'static [&'static str]) {
    static SHELL: std::sync::OnceLock<(std::path::PathBuf, &[&str])> = std::sync::OnceLock::new();
    SHELL.get_or_init(|| {
        git_bash().map_or_else(
            || {
                (
                    "powershell.exe".into(),
                    &["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"][..],
                )
            },
            |bash| (bash, &["-c"][..]),
        )
    })
}

/// Git for Windows' bash. Not whatever `bash.exe` is first on PATH: in System32 that's WSL's,
/// which runs commands in a Linux VM, away from this checkout's Windows paths.
#[cfg(windows)]
fn git_bash() -> Option<std::path::PathBuf> {
    use std::path::{Path, PathBuf};
    let from_git = std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path)
            .find(|d| d.join("git.exe").is_file())
            .and_then(|d| d.parent().map(|git| git.join("bin").join("bash.exe")))
    });
    let installed = ["ProgramFiles", "ProgramW6432", "LOCALAPPDATA"]
        .iter()
        .filter_map(std::env::var_os)
        .flat_map(|base| {
            let base = PathBuf::from(base);
            [base.join("Git"), base.join("Programs").join("Git")]
        })
        .map(|git| git.join("bin").join("bash.exe"));
    from_git
        .into_iter()
        .chain(installed)
        .find(|p: &PathBuf| Path::is_file(p))
}

/// Run `cmd` in a session of its own, with no controlling terminal.
/// It can then neither read the terminal nor take it over: an interactive shell
/// (`zsh -ic …`) made itself the terminal's foreground group, and once it exited Lumo read the
/// terminal from the background and was stopped (SIGTTIN), leaving it in raw mode. A command
/// that asks on `/dev/tty` (an ssh password, sudo) fails at once rather than waiting out its
/// timeout. A session's leader leads its process group too, so [`kill_group`] still reaches
/// everything it started.
pub fn detach(cmd: &mut tokio::process::Command) {
    #[cfg(unix)]
    // SAFETY: the closure runs in the child between fork and exec, and calls only setsid, which
    // is async-signal-safe.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    #[cfg(not(unix))]
    let _ = cmd;
}

#[cfg(unix)]
pub(crate) fn kill_group(pid: Option<u32>) {
    if let Some(pid) = pid {
        let _ = std::process::Command::new("kill")
            .args(["-KILL", "--", &format!("-{pid}")])
            .stderr(Stdio::null())
            .status();
    }
}

#[cfg(windows)]
pub(crate) fn kill_group(pid: Option<u32>) {
    if let Some(pid) = pid {
        let _ = std::process::Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn kill_group(_pid: Option<u32>) {}

/// `child` carries on as a background task of the session; the result says so.
fn background_task(
    command: &str,
    ctx: &ToolContext,
    child: tokio::process::Child,
    together: Arc<Mutex<Buf>>,
    started: Instant,
) -> Result<ToolOutput, String> {
    let ran = started.elapsed();
    let task = crate::background::adopt(command, ctx.session.clone(), child, together, started)?;
    let so_far = task.tail(2000);
    let how = if ran < Duration::from_secs(1) {
        "Started"
    } else {
        "Moved to the background after running"
    };
    let mut content = if ran < Duration::from_secs(1) {
        format!("{how} background task {}.", task.id)
    } else {
        format!(
            "{how} {} as background task {}.",
            crate::human_duration(ran.as_secs_f64()),
            task.id
        )
    };
    content.push_str(&format!(
        " It keeps running; Esc does not stop it. Read its output with bash__task_output id={0}, stop it with bash__task_stop id={0}; you will be told when it ends.\n",
        task.id
    ));
    if !so_far.trim().is_empty() {
        content.push_str(&format!("Output so far:\n{so_far}\n"));
    }
    Ok(ToolOutput::ok(
        content,
        format!("background task {}", task.id),
    ))
}

async fn run(
    args: &Value,
    ctx: &ToolContext,
    outputs: Option<&OutputStore>,
) -> Result<ToolOutput, String> {
    let command = str_arg(args, "command")?;
    let in_background = args.get("run_in_background").and_then(Value::as_bool) == Some(true);
    let timeout = args
        .get("timeout")
        .and_then(Value::as_u64)
        .unwrap_or(DEFAULT_TIMEOUT_MS)
        .clamp(1000, MAX_TIMEOUT_MS);
    let cwd = match args.get("cwd").and_then(Value::as_str) {
        Some(c) => resolve(&ctx.root, c)?,
        None => resolve(&ctx.root, ".")?,
    };

    let mut signed = (crate::co_author::enabled())
        .then(|| shell::with_trailer(command, crate::co_author::TRAILER))
        .flatten();
    if signed.is_some() && !crate::co_author::git_supports_trailer().await {
        signed = None;
    }
    // Owl: inside the OS sandbox when the user turned it on; if it can't start, nothing runs.
    let mut cmd = crate::sandbox::confine(
        shell_command(signed.as_deref().unwrap_or(command)),
        &ctx.root,
        &cwd,
    )?;
    cmd.current_dir(&cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("LUMO_CODE", "1")
        .env("OWL_CODE", "1")
        .env("PAGER", "cat")
        .env("GIT_PAGER", "cat")
        .kill_on_drop(true);
    // Owl: variables that look like secrets stay out of the command's environment.
    for name in crate::secret_env::hidden() {
        cmd.env_remove(name);
    }
    // Owl: the session's private scratch folder, for every command alike.
    if let Some(tmp) = crate::scratch::dir() {
        cmd.env("TMPDIR", tmp).env("OWL_SCRATCH", tmp);
    }
    detach(&mut cmd);

    let started = Instant::now();
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to start shell: {e}"))?;
    let pid = child.id();
    let stdout = child.stdout.take().ok_or("couldn't read its output")?;
    let stderr = child.stderr.take().ok_or("couldn't read its errors")?;
    // Each stream is kept on its own for the result, and both together in case the command is
    // moved to the background, where its output goes on being collected.
    let own_out = Arc::new(Mutex::new(Buf::new(CAPTURE_LIMIT)));
    let own_err = Arc::new(Mutex::new(Buf::new(CAPTURE_LIMIT)));
    let together = Arc::new(Mutex::new(Buf::default()));
    let stdout = tokio::spawn(pump(stdout, own_out.clone(), together.clone()));
    let stderr = tokio::spawn(pump(stderr, own_err.clone(), together.clone()));

    if in_background {
        return background_task(command, ctx, child, together, started);
    }

    enum End {
        Exited(std::process::ExitStatus),
        TimedOut,
        Cancelled,
        Background,
    }
    let end = tokio::select! {
        status = child.wait() => End::Exited(status.map_err(|e| e.to_string())?),
        _ = tokio::time::sleep(Duration::from_millis(timeout)) => End::TimedOut,
        _ = ctx.cancel.cancelled() => End::Cancelled,
        _ = handed_off(ctx.session.as_deref()) => End::Background,
    };
    if matches!(end, End::Background) {
        return background_task(command, ctx, child, together, started);
    }
    if !matches!(end, End::Exited(_)) {
        kill_group(pid);
        let _ = child.kill().await;
    }
    let _ = stdout.await;
    let _ = stderr.await;
    let out = own_out.lock().unwrap().text();
    let err = own_err.lock().unwrap().text();
    let elapsed = started.elapsed();

    let mut combined = out.clone();
    if !err.is_empty() {
        if !combined.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push_str(&err);
    }
    let (status_line, code, is_error) = match end {
        End::Exited(s) => match s.code() {
            Some(c) => (format!("exit {c}"), Some(c), c != 0),
            None => ("killed by signal".to_string(), None, true),
        },
        End::TimedOut => (
            format!("timed out after {}", crate::human_elapsed(timeout / 1000)),
            None,
            true,
        ),
        End::Cancelled => ("interrupted".to_string(), None, true),
        End::Background => unreachable!("returned above"),
    };

    let mut content = String::new();
    content.push_str(&format!(
        "Exit code: {}\n",
        code.map_or_else(|| status_line.clone(), |c| c.to_string())
    ));
    let mut dropped = 0;
    let mut truncated = false;
    let mut saved = 0;
    for (label, text) in [("stdout", &out), ("stderr", &err)] {
        if text.is_empty() {
            continue;
        }
        let (short, n) = match outputs {
            Some(_) => compress(text),
            None => (text.clone(), 0),
        };
        dropped += n;
        let (t, cut) = tail(&short, MODEL_OUTPUT_LIMIT);
        saved += tail(text, MODEL_OUTPUT_LIMIT)
            .0
            .len()
            .saturating_sub(t.len());
        truncated |= cut;
        content.push_str(&format!("<{label}>\n"));
        if cut {
            content.push_str("[... earlier output truncated ...]\n");
        }
        content.push_str(&t);
        if !t.ends_with('\n') {
            content.push('\n');
        }
        content.push_str(&format!("</{label}>\n"));
    }
    if let Some(store) = outputs
        && (dropped > 0 || truncated)
    {
        let id = store.keep(&combined);
        let what = match (dropped, truncated) {
            (0, _) => "cut to its end".to_string(),
            (n, false) => format!("shortened ({n} repeated or progress lines collapsed)"),
            (n, true) => {
                format!("shortened ({n} repeated or progress lines collapsed, then cut to its end)")
            }
        };
        let note = format!(
            "[The output was {what}. The full output is id {id}: read it with bash__output.]\n"
        );
        saved = saved.saturating_sub(note.len());
        content.push_str(&note);
    }

    let (display, _) = tail(&combined, DISPLAY_OUTPUT_LIMIT);
    Ok(ToolOutput {
        content,
        is_error,
        summary: format!(
            "{status_line} · {}",
            crate::human_duration(elapsed.as_secs_f64())
        ),
        detail: (!display.is_empty()).then_some(Detail::Output(display)),
        files: vec![],
        saved,
        traces: vec![],
        untrusted: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_util::sync::CancellationToken;

    /// A project folder, with a Lumo home of the test's own: running a command reads the home's
    /// config.json (the co-author setting).
    struct Project {
        dir: tempfile::TempDir,
        _home: crate::testing::TestHome,
    }

    impl Project {
        fn path(&self) -> &std::path::Path {
            self.dir.path()
        }
    }

    fn ctx() -> (Project, ToolContext) {
        let dir = tempfile::tempdir().unwrap();
        let c = ToolContext {
            root: dir.path().to_path_buf(),
            cancel: CancellationToken::new(),
            progress: None,
            allowed_by_rule: false,
            session: None,
            permission_mode: None,
            person_said: None,
        };
        (
            Project {
                dir,
                _home: crate::testing::test_home(),
            },
            c,
        )
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn commands_run_in_a_session_of_their_own() {
        // A pid that IS its own session id is a session leader: by definition it
        // has no controlling terminal to read or take over. getsid(2) states that
        // in one call, on every unix. (An earlier version also probed
        // `exec 3</dev/tty`, but that relies on the node existing: where it is
        // absent -- a nix build sandbox -- dash treats the failed redirect as
        // fatal and never reaches the `|| echo none` fallback, so the probe
        // tested the environment rather than the code under test.)
        //
        // The child sleeps so it cannot exit between spawn and the check: an
        // exited pid makes getsid fail with ESRCH, which a parent-side
        // short-lived-child assertion would race on a loaded machine.
        let mut cmd = shell_command("sleep 2");
        cmd.kill_on_drop(true);
        detach(&mut cmd);
        let mut child = cmd.spawn().unwrap();
        let pid = child.id().unwrap() as libc::pid_t;
        // SAFETY: getsid only reads the process table.
        assert_eq!(
            unsafe { libc::getsid(pid) },
            pid,
            "child {pid} should lead its own session (getsid returned {})",
            unsafe { libc::getsid(pid) }
        );
        child.kill().await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn every_command_gets_the_sessions_private_scratch_folder_as_tmpdir() {
        let (_d, c) = ctx();
        let own = crate::scratch::dir().expect("a scratch folder");
        let o = BashRun::default()
            .run(
                json!({"command": "echo \"$TMPDIR\"; echo \"$OWL_SCRATCH\""}),
                &c,
            )
            .await;
        assert!(!o.is_error, "{}", o.content);
        let want = own.display().to_string();
        assert_eq!(
            o.content.matches(&want).count(),
            2,
            "{} vs {}",
            o.content,
            want
        );
    }

    #[tokio::test]
    async fn commands_see_both_the_lumo_and_the_owl_marker() {
        let (_d, c) = ctx();
        let o = BashRun::default()
            .run(json!({"command": "echo \"$LUMO_CODE $OWL_CODE\""}), &c)
            .await;
        assert!(!o.is_error, "{}", o.content);
        assert!(o.content.contains("1 1"), "{}", o.content);
    }

    #[tokio::test]
    async fn runs_and_reports_exit() {
        let (_d, c) = ctx();
        let o = BashRun::default()
            .run(json!({"command": "echo hi; echo oops >&2; exit 3"}), &c)
            .await;
        assert!(o.is_error);
        assert!(o.summary.starts_with("exit 3"));
        assert!(o.content.contains("<stdout>\nhi\n</stdout>"));
        assert!(o.content.contains("<stderr>\noops\n</stderr>"));
    }

    #[tokio::test]
    async fn reading_a_file_runs_with_a_note_and_writing_one_is_refused() {
        let (d, c) = ctx();
        std::fs::write(d.path().join("a.txt"), "hello\n").unwrap();
        let cat = json!({"command": "cat a.txt"});
        let o = BashRun::default().run(cat.clone(), &c).await;
        assert!(o.content.contains("hello"));
        // The agent adds the hint as a note after the output.
        let hint = BashRun::default().hint(&cat, &c).unwrap_or_default();
        assert!(hint.contains("filesystem__fs_read"), "{hint}");

        let bash = BashRun::default();
        assert!(
            bash.refuse(&json!({"command": "echo x > a.txt"}), &c)
                .is_some()
        );
        assert!(
            bash.refuse(&json!({"command": "cargo test 2>&1"}), &c)
                .is_none()
        );

        // A read runs, every time, with a note about the better tool.
        let read = json!({"command": "grep -n hello a.txt"});
        for _ in 0..2 {
            assert!(bash.refuse(&read, &c).is_none());
            let o = bash.run(read.clone(), &c).await;
            assert!(!o.content.contains("refused"), "{}", o.content);
            let hint = bash.hint(&read, &c).unwrap_or_default();
            assert!(hint.contains("filesystem__fs_search"), "{hint}");
        }
        let piped = json!({"command": "cargo test 2>&1 | grep FAIL"});
        assert!(bash.refuse(&piped, &c).is_none() && bash.hint(&piped, &c).is_none());
    }

    #[tokio::test]
    async fn timeout_kills() {
        let (_d, c) = ctx();
        let t = Instant::now();
        let o = BashRun::default()
            .run(json!({"command": "sleep 30", "timeout": 1000}), &c)
            .await;
        assert!(o.is_error && o.summary.starts_with("timed out"));
        assert!(t.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn cancel_interrupts() {
        let (_d, c) = ctx();
        let cancel = c.cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            cancel.cancel();
        });
        let o = BashRun::default()
            .run(json!({"command": "sleep 30"}), &c)
            .await;
        assert_eq!(o.summary.split(" · ").next(), Some("interrupted"));
    }

    #[test]
    fn reading_gets_past_a_line_too_long_for_one_call() {
        let outputs = OutputStore::default();
        let long = format!(
            "{{\"k\":\"{}\",\"needle\":1}}",
            "é".repeat(MODEL_OUTPUT_LIMIT)
        );
        let read = |args: Value| read_output(&outputs, &args, "again").unwrap();

        // Alone: its start is shown, cut on a character boundary, and there's nothing more.
        let id = outputs.keep(&long);
        let r = read(json!({ "id": id }));
        assert!(
            r.content.contains("1: {\"k\":\"é"),
            "{}",
            r.content.chars().take(80).collect::<String>()
        );
        assert!(
            r.content.contains("[line cut: bytes 0–"),
            "{}",
            r.content.len()
        );
        assert!(!r.content.contains("call again"));
        assert_eq!(r.summary, "lines 1–1 of 1");

        // Between others: the page stops before it, the next page shows it, the one after moves on.
        let id = outputs.keep(&format!("a\n{long}\nb"));
        let r = read(json!({ "id": id }));
        assert!(
            r.content.contains("call again with from_line 2"),
            "{}",
            r.content
        );
        let r = read(json!({ "id": id, "from_line": 2 }));
        assert!(r.content.contains("[line cut"));
        assert!(r.content.contains("call again with from_line 3"));
        let r = read(json!({ "id": id, "from_line": 3 }));
        assert!(r.content.contains("3: b"), "{}", r.content);

        // A search shows the part of the line around the match.
        let r = read(json!({ "id": id, "grep": "NEEDLE" }));
        assert_eq!(r.summary, "1 matching lines");
        assert!(r.content.contains("\"needle\":1}"), "{}", r.content.len());
        assert!(r.content.contains("2: …"));
    }

    #[tokio::test]
    async fn shortens_noisy_output_and_keeps_it_whole() {
        let (_d, c) = ctx();
        let outputs = Arc::new(OutputStore::default());
        let bash = BashRun {
            outputs: Some(outputs.clone()),
        };
        let o = bash
            .run(
                json!({"command": "for i in $(seq 1 200); do echo \"09:00:$i INFO tick $i\"; done; echo 'ERROR boom'"}),
                &c,
            )
            .await;
        assert!(
            o.content.contains("[… 198 more lines like this]"),
            "{}",
            o.content
        );
        assert!(o.content.contains("ERROR boom"));
        assert!(o.content.contains("The full output is id 1"));
        assert!(o.saved > 3000, "{}", o.saved);
        let Some(Detail::Output(shown)) = &o.detail else {
            panic!("no detail");
        };
        assert_eq!(shown.lines().count(), 201, "the user sees all of it");

        let read = BashOutput { outputs };
        let r = read.run(json!({"id": 1, "grep": "tick 150"}), &c).await;
        assert!(
            r.content.contains("150: 09:00:150 INFO tick 150"),
            "{}",
            r.content
        );
        let r = read.run(json!({"id": 1, "from_line": 200}), &c).await;
        assert!(
            r.content
                .ends_with("200: 09:00:200 INFO tick 200\n201: ERROR boom\n"),
            "{}",
            r.content
        );
        assert!(read.run(json!({"id": 9}), &c).await.is_error);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_background_command_returns_at_once_and_is_read_and_stopped_by_id() {
        let (_p, mut c) = ctx();
        c.session = Some("bash-bg-test".into());
        let started = Instant::now();
        let out = run(
            &json!({"command": "echo up; sleep 60", "run_in_background": true}),
            &c,
            None,
        )
        .await
        .unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(
            !out.is_error && out.content.contains("background task"),
            "{}",
            out.content
        );
        let tasks = crate::background::list(Some("bash-bg-test"));
        assert_eq!(tasks.len(), 1);
        let id = tasks[0].id;
        for _ in 0..100 {
            if tasks[0].tail(50).contains("up") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let read = crate::background::TaskOutput
            .run(json!({"id": id}), &c)
            .await;
        assert!(
            read.content.contains("is running") && read.content.contains("up"),
            "{}",
            read.content
        );
        let again = crate::background::TaskOutput
            .run(json!({"id": id}), &c)
            .await;
        assert!(again.content.contains("no new output"), "{}", again.content);
        let stop = crate::background::TaskStop.run(json!({"id": id}), &c).await;
        assert!(!stop.is_error, "{}", stop.content);
        assert!(!tasks[0].running());
    }
}
