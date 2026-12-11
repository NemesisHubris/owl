//! `owl schedule`: run a prompt on a timer, with the operating system's own scheduler (a systemd
//! user timer on Linux, a launchd agent on macOS, Task Scheduler on Windows). Owl addition.
//!
//! What the timer starts is always `owl schedule run <name>`: nothing a person typed ends up in a
//! unit file or a command line except the name, which is limited to `a-z`, `0-9` and `-`. The
//! prompt and settings live in `~/.lumo/schedules/<name>.json`, and `run` starts a normal
//! `owl --print` run from them, in plan mode unless the person chose `auto-edit`. A run that
//! can't ask a question can't use `ask` or `yolo`, so those are refused, and it is stopped after
//! an hour. Its output goes to `~/.lumo/schedules/<name>.log`.
//!
//! The model is never offered this: a command line that adds, removes or runs a schedule is
//! one the settings guard stops and asks about (`lumo-core/src/permissions.rs`).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

const MAX_PROMPT: usize = 8000;
const MAX_LOG: u64 = 1024 * 1024;
const KEEP_LOG: u64 = 256 * 1024;
const RUN_LIMIT: Duration = Duration::from_secs(60 * 60);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Job {
    pub name: String,
    pub prompt: String,
    /// `30m`, `6h` or `2d`.
    #[serde(default)]
    pub every: Option<String>,
    /// `HH:MM`, every day.
    #[serde(default)]
    pub at: Option<String>,
    /// `plan` or `auto-edit`.
    pub mode: String,
    pub cwd: String,
    #[serde(default)]
    pub created_ms: u64,
}

/// When a job runs, from its saved words.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Timing {
    /// Every this many seconds, as a whole number of minutes (5 to 1439), hours (1 to 23) or
    /// days (1 to 365): the three units every scheduler here can say.
    Every {
        secs: u64,
        unit: char,
        count: u64,
    },
    Daily {
        hour: u8,
        minute: u8,
    },
}

pub fn valid_name(name: &str) -> bool {
    let ok = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    (1..=40).contains(&name.len())
        && name.starts_with(ok)
        && name.chars().all(|c| ok(c) || c == '-')
}

fn parse_every(text: &str) -> Result<Timing> {
    let bad = || {
        anyhow::anyhow!(
            "`{text}` isn't a repeat time: use for example 30m, 6h or 2d (5 to 1439 minutes, 1 to 23 hours, 1 to 365 days)"
        )
    };
    let unit = text.chars().last().ok_or_else(bad)?;
    let digits = &text[..text.len() - unit.len_utf8()];
    if digits.is_empty() || digits.len() > 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad());
    }
    let count: u64 = digits.parse().map_err(|_| bad())?;
    let (secs, ok) = match unit {
        'm' => (count * 60, (5..=1439).contains(&count)),
        'h' => (count * 3600, (1..=23).contains(&count)),
        'd' => (count * 86400, (1..=365).contains(&count)),
        _ => return Err(bad()),
    };
    if !ok {
        return Err(bad());
    }
    Ok(Timing::Every { secs, unit, count })
}

fn parse_at(text: &str) -> Result<Timing> {
    let bad =
        || anyhow::anyhow!("`{text}` isn't a time of day: use HH:MM, 24-hour, for example 09:30");
    let (h, m) = text.split_once(':').ok_or_else(bad)?;
    if h.len() != 2 || m.len() != 2 {
        return Err(bad());
    }
    let (hour, minute): (u8, u8) = (h.parse().map_err(|_| bad())?, m.parse().map_err(|_| bad())?);
    if hour > 23 || minute > 59 {
        return Err(bad());
    }
    Ok(Timing::Daily { hour, minute })
}

impl Job {
    /// The job's timing, after checking everything in it. `run` calls this too: the file is
    /// only trusted as far as it checks out.
    pub fn validate(&self) -> Result<Timing> {
        if !valid_name(&self.name) {
            bail!("a schedule's name is 1 to 40 characters: a-z, 0-9 and - (not first)");
        }
        if self.prompt.trim().is_empty() || self.prompt.len() > MAX_PROMPT {
            bail!("the prompt must be 1 to {MAX_PROMPT} bytes");
        }
        if self.prompt.contains('\0') {
            bail!("the prompt can't hold a NUL character");
        }
        match self.mode.as_str() {
            "plan" | "auto-edit" => {}
            "ask" | "default" | "yolo" | "auto" => bail!(
                "a scheduled run can't answer questions, and never runs without checks: use plan (reads only) or auto-edit"
            ),
            other => bail!("`{other}` isn't a mode a schedule can use: plan or auto-edit"),
        }
        if self.cwd.contains('\0') || !Path::new(&self.cwd).is_absolute() {
            bail!("the folder must be a full path");
        }
        match (&self.every, &self.at) {
            (Some(e), None) => parse_every(e),
            (None, Some(a)) => parse_at(a),
            _ => bail!("give exactly one of --every and --at"),
        }
    }

    fn describe(&self) -> String {
        match (&self.every, &self.at) {
            (Some(e), _) => format!("every {e}"),
            (_, Some(a)) => format!("daily at {a}"),
            _ => "never".into(),
        }
    }
}

fn dir() -> PathBuf {
    lumo_core::lumo_home().join("schedules")
}

fn job_file(name: &str) -> PathBuf {
    dir().join(format!("{name}.json"))
}

fn log_file(name: &str) -> PathBuf {
    dir().join(format!("{name}.log"))
}

fn load(name: &str) -> Result<Job> {
    if !valid_name(name) {
        bail!("`{name}` isn't a schedule name (a-z, 0-9 and -)");
    }
    let path = job_file(name);
    // A link here could point the run at someone else's file.
    let meta = std::fs::symlink_metadata(&path)
        .with_context(|| format!("no schedule called `{name}`; `owl schedule list` shows them"))?;
    if !meta.is_file() {
        bail!("{} isn't a plain file", path.display());
    }
    let job: Job = serde_json::from_slice(&std::fs::read(&path)?)
        .with_context(|| format!("{} doesn't parse", path.display()))?;
    if job.name != name {
        bail!("{} holds another schedule's name", path.display());
    }
    Ok(job)
}

fn all() -> Vec<Job> {
    let Ok(entries) = std::fs::read_dir(dir()) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.strip_suffix(".json").map(str::to_string)
        })
        .filter(|n| valid_name(n))
        .collect();
    names.sort();
    names.iter().filter_map(|n| load(n).ok()).collect()
}

/// One thing to do to install or remove a schedule.
#[derive(Debug, PartialEq)]
pub enum Step {
    Write(PathBuf, String),
    Run(String, Vec<String>),
    Delete(PathBuf),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Os {
    Linux,
    Mac,
    Windows,
}

impl Os {
    fn here() -> Os {
        if cfg!(target_os = "macos") {
            Os::Mac
        } else if cfg!(windows) {
            Os::Windows
        } else {
            Os::Linux
        }
    }
}

fn systemd_quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '%' => out.push_str("%%"),
            '$' => out.push_str("$$"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn systemd_dir(home: &Path) -> PathBuf {
    match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        Some(x) => PathBuf::from(x).join("systemd/user"),
        None => home.join(".config/systemd/user"),
    }
}

/// What installs `job` on `os`: files to write and commands to run, in order. `exe` is the Owl
/// program the timer starts, `home` the user's home folder, `uid` the user's number (macOS).
pub fn install_steps(job: &Job, exe: &Path, os: Os, home: &Path, uid: &str) -> Result<Vec<Step>> {
    let timing = job.validate()?;
    let exe_text = exe.to_string_lossy();
    if exe_text.chars().any(char::is_control) {
        bail!("the program's path has control characters in it");
    }
    let name = &job.name;
    Ok(match os {
        Os::Linux => {
            let base = systemd_dir(home);
            let unit = format!("owl-{name}");
            let service = format!(
                "[Unit]\nDescription=Owl scheduled task {name}\n\n[Service]\nType=oneshot\nExecStart={} schedule run {name}\n",
                systemd_quote(&exe_text)
            );
            let when = match timing {
                // Counted from when the timer starts, so enabling it doesn't run it at once and
                // a restart doesn't either.
                Timing::Every { secs, .. } => {
                    format!("OnActiveSec={secs}s\nOnUnitActiveSec={secs}s\n")
                }
                Timing::Daily { hour, minute } => {
                    format!("OnCalendar=*-*-* {hour:02}:{minute:02}:00\nPersistent=true\n")
                }
            };
            let timer = format!(
                "[Unit]\nDescription=Owl scheduled task {name}\n\n[Timer]\n{when}\n[Install]\nWantedBy=timers.target\n"
            );
            vec![
                Step::Write(base.join(format!("{unit}.service")), service),
                Step::Write(base.join(format!("{unit}.timer")), timer),
                Step::Run(
                    "systemctl".into(),
                    vec!["--user".into(), "daemon-reload".into()],
                ),
                Step::Run(
                    "systemctl".into(),
                    vec![
                        "--user".into(),
                        "enable".into(),
                        "--now".into(),
                        format!("{unit}.timer"),
                    ],
                ),
            ]
        }
        Os::Mac => {
            let label = format!("owl.schedule.{name}");
            let when = match timing {
                Timing::Every { secs, .. } => {
                    format!("  <key>StartInterval</key>\n  <integer>{secs}</integer>\n")
                }
                Timing::Daily { hour, minute } => format!(
                    "  <key>StartCalendarInterval</key>\n  <dict>\n    <key>Hour</key>\n    <integer>{hour}</integer>\n    <key>Minute</key>\n    <integer>{minute}</integer>\n  </dict>\n"
                ),
            };
            let plist = format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n  <key>Label</key>\n  <string>{label}</string>\n  <key>ProgramArguments</key>\n  <array>\n    <string>{}</string>\n    <string>schedule</string>\n    <string>run</string>\n    <string>{name}</string>\n  </array>\n{when}</dict>\n</plist>\n",
                xml(&exe_text)
            );
            let path = home
                .join("Library/LaunchAgents")
                .join(format!("{label}.plist"));
            vec![
                Step::Write(path.clone(), plist),
                Step::Run(
                    "launchctl".into(),
                    vec![
                        "bootstrap".into(),
                        format!("gui/{uid}"),
                        path.to_string_lossy().into_owned(),
                    ],
                ),
            ]
        }
        Os::Windows => {
            let (sc, rest): (&str, Vec<String>) = match timing {
                Timing::Every {
                    unit: 'm', count, ..
                } => ("MINUTE", vec!["/mo".into(), count.to_string()]),
                Timing::Every {
                    unit: 'h', count, ..
                } => ("HOURLY", vec!["/mo".into(), count.to_string()]),
                Timing::Every { count, .. } => ("DAILY", vec!["/mo".into(), count.to_string()]),
                Timing::Daily { hour, minute } => (
                    "DAILY",
                    vec!["/st".into(), format!("{hour:02}:{minute:02}")],
                ),
            };
            let mut args = vec![
                "/create".into(),
                "/sc".into(),
                sc.into(),
                "/tn".into(),
                format!("Owl-{name}"),
                "/tr".into(),
                format!("\"{exe_text}\" schedule run {name}"),
            ];
            args.extend(rest);
            vec![Step::Run("schtasks".into(), args)]
        }
    })
}

/// What removes the schedule `name` on `os`.
pub fn remove_steps(name: &str, os: Os, home: &Path, uid: &str) -> Vec<Step> {
    match os {
        Os::Linux => {
            let base = systemd_dir(home);
            let unit = format!("owl-{name}");
            vec![
                Step::Run(
                    "systemctl".into(),
                    vec![
                        "--user".into(),
                        "disable".into(),
                        "--now".into(),
                        format!("{unit}.timer"),
                    ],
                ),
                Step::Delete(base.join(format!("{unit}.timer"))),
                Step::Delete(base.join(format!("{unit}.service"))),
                Step::Run(
                    "systemctl".into(),
                    vec!["--user".into(), "daemon-reload".into()],
                ),
            ]
        }
        Os::Mac => {
            let label = format!("owl.schedule.{name}");
            vec![
                Step::Run(
                    "launchctl".into(),
                    vec!["bootout".into(), format!("gui/{uid}/{label}")],
                ),
                Step::Delete(
                    home.join("Library/LaunchAgents")
                        .join(format!("{label}.plist")),
                ),
            ]
        }
        Os::Windows => vec![Step::Run(
            "schtasks".into(),
            vec![
                "/delete".into(),
                "/tn".into(),
                format!("Owl-{name}"),
                "/f".into(),
            ],
        )],
    }
}

fn private_write(path: &Path, text: &str, mode: u32) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    opts.open(path)
        .and_then(|mut f| f.write_all(text.as_bytes()))
        .with_context(|| path.display().to_string())
}

/// Do the steps. A command that fails stops an install; on removal the rest carry on, so a
/// half-installed schedule can still be cleaned up.
fn execute(steps: &[Step], keep_going: bool) -> Result<()> {
    for step in steps {
        let result = match step {
            Step::Write(path, text) => private_write(path, text, 0o644),
            Step::Delete(path) => match std::fs::remove_file(path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    Err(e).with_context(|| path.display().to_string())
                }
                _ => Ok(()),
            },
            Step::Run(program, args) => match Command::new(program).args(args).output() {
                Ok(out) if out.status.success() => Ok(()),
                Ok(out) => Err(anyhow::anyhow!(
                    "`{program} {}` failed: {}",
                    args.join(" "),
                    String::from_utf8_lossy(&out.stderr).trim()
                )),
                Err(e) => Err(anyhow::anyhow!("couldn't run `{program}`: {e}")),
            },
        };
        if let Err(e) = result {
            if keep_going {
                eprintln!("warning: {e:#}");
            } else {
                return Err(e);
            }
        }
    }
    Ok(())
}

fn uid() -> String {
    Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .unwrap_or_else(|| "501".into())
}

fn home_dir() -> Result<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .context("no home folder")
}

pub struct New {
    pub name: String,
    pub prompt: String,
    pub every: Option<String>,
    pub at: Option<String>,
    pub mode: String,
    pub cwd: Option<PathBuf>,
}

pub fn add(new: New) -> Result<()> {
    let cwd = match new.cwd {
        Some(d) => d,
        None => std::env::current_dir()?,
    };
    let cwd = cwd
        .canonicalize()
        .with_context(|| format!("{} isn't a folder", cwd.display()))?;
    if !cwd.is_dir() {
        bail!("{} isn't a folder", cwd.display());
    }
    let job = Job {
        name: new.name,
        prompt: new.prompt,
        every: new.every,
        at: new.at,
        mode: new.mode,
        cwd: cwd.to_string_lossy().into_owned(),
        created_ms: lumo_core::now_ms(),
    };
    job.validate()?;
    if std::fs::symlink_metadata(job_file(&job.name)).is_ok() {
        bail!(
            "there is already a schedule called `{}`; remove it first",
            job.name
        );
    }
    let exe = std::env::current_exe()?;
    let exe = exe.canonicalize().unwrap_or(exe);
    let os = Os::here();
    let steps = install_steps(&job, &exe, os, &home_dir()?, &uid())?;
    private_write(
        &job_file(&job.name),
        &(serde_json::to_string_pretty(&job)? + "\n"),
        0o600,
    )?;
    if let Err(e) = execute(&steps, false) {
        // Don't leave a record, or unit files, for something that isn't installed.
        let _ = std::fs::remove_file(job_file(&job.name));
        for step in &steps {
            if let Step::Write(path, _) = step {
                let _ = std::fs::remove_file(path);
            }
        }
        return Err(e);
    }
    println!(
        "Scheduled `{}`: {} in {} mode, in {}.",
        job.name,
        job.describe(),
        job.mode,
        job.cwd
    );
    println!(
        "Its output goes to {}. Remove it with: owl schedule remove {}",
        log_file(&job.name).display(),
        job.name
    );
    if os == Os::Linux {
        println!(
            "systemd user timers run only while you are logged in, unless lingering is on (loginctl enable-linger); Owl doesn't change that."
        );
    }
    Ok(())
}

pub fn remove(name: &str) -> Result<()> {
    load(name)?;
    execute(&remove_steps(name, Os::here(), &home_dir()?, &uid()), true)?;
    std::fs::remove_file(job_file(name))?;
    println!(
        "Removed `{name}`. Its log, {}, is left for you to read or delete.",
        log_file(name).display()
    );
    Ok(())
}

pub fn list() -> Result<()> {
    let jobs = all();
    if jobs.is_empty() {
        println!("No schedules. Add one with: owl schedule add <name> --every 6h <prompt>");
        return Ok(());
    }
    for j in jobs {
        let last = std::fs::metadata(log_file(&j.name))
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .map_or("not run yet".to_string(), |e| {
                format!("last run {} ago", ago(e))
            });
        println!(
            "{:<20} {:<16} {:<9} {}  ({last})",
            j.name,
            j.describe(),
            j.mode,
            j.cwd
        );
        let line = j.prompt.lines().next().unwrap_or("");
        println!("    {}", line.chars().take(100).collect::<String>());
    }
    Ok(())
}

fn ago(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0..=89 => format!("{s}s"),
        90..=5399 => format!("{}m", s / 60),
        5400..=172_799 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86400),
    }
}

/// Keep a log from growing without end: past a size, only its last part stays.
fn trim_log(path: &Path) {
    let Ok(meta) = std::fs::metadata(path) else {
        return;
    };
    if meta.len() <= MAX_LOG {
        return;
    }
    if let Ok(bytes) = std::fs::read(path) {
        let from = bytes.len().saturating_sub(KEEP_LOG as usize);
        let _ = private_write(path, &String::from_utf8_lossy(&bytes[from..]), 0o600);
    }
}

/// What the timer starts: one normal `owl --print` run from the saved job.
pub fn run(name: &str) -> Result<()> {
    let job = load(name)?;
    job.validate()?;
    let cwd = PathBuf::from(&job.cwd);
    if !cwd.is_dir() {
        bail!(
            "{} no longer exists; remove the schedule or add it again",
            job.cwd
        );
    }
    let log = log_file(name);
    trim_log(&log);
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&log, std::fs::Permissions::from_mode(0o600));
    }
    writeln!(
        file,
        "\n=== run at {} ms since 1970, {} mode ===",
        lumo_core::now_ms(),
        job.mode
    )?;
    let exe = std::env::current_exe()?;
    let mut child = Command::new(exe)
        .arg("--cwd")
        .arg(&cwd)
        .args(["--mode", &job.mode])
        // `=`: a prompt that starts with `-` stays the prompt.
        .arg(format!("--print={}", job.prompt))
        .env("OWL_SCHEDULED", "1")
        .stdin(Stdio::null())
        .stdout(file.try_clone()?)
        .stderr(file.try_clone()?)
        .spawn()
        .context("couldn't start owl")?;
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            writeln!(file, "=== finished: {status} ===")?;
            if status.success() {
                return Ok(());
            }
            bail!("the run ended with {status}; see {}", log.display());
        }
        if started.elapsed() > RUN_LIMIT {
            let _ = child.kill();
            let _ = child.wait();
            writeln!(
                file,
                "=== stopped after {} minutes ===",
                RUN_LIMIT.as_secs() / 60
            )?;
            bail!(
                "the run took too long and was stopped; see {}",
                log.display()
            );
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// `/schedule [list | add <name> [--every T | --at HH:MM] [--mode M] [--dir D] <prompt> | remove
/// <name>]` inside a session: the program's own `schedule` command, run with the arguments passed
/// whole, never through a shell, and the prompt after `--` so it can't be read as an option. The
/// folder is the session's unless `--dir` says otherwise.
pub fn admin(root: &Path, arg: &str) -> Result<Vec<String>> {
    let args = admin_args(root, arg)?;
    let out = Command::new(std::env::current_exe().context("can't find the owl program")?)
        .arg("--cwd")
        .arg(root)
        .args(&args)
        .stdin(Stdio::null())
        .output()
        .context("couldn't run `owl schedule`")?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        bail!("{}", err.trim().trim_start_matches("Error: "));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::to_string)
        .collect())
}

/// The command line `/schedule <arg>` stands for, after `owl`.
fn admin_args(root: &Path, arg: &str) -> Result<Vec<String>> {
    let words: Vec<&str> = arg.split_whitespace().collect();
    let mut args: Vec<String> = vec!["schedule".into()];
    match words.as_slice() {
        [] | ["list"] => args.push("list".into()),
        ["remove", name] => args.extend(["remove".into(), "--".into(), (*name).into()]),
        ["add", name, rest @ ..] => {
            args.push("add".into());
            let mut i = 0;
            let mut has_dir = false;
            while i < rest.len() && rest[i].starts_with("--") {
                // `--` ends the options, so a prompt can start with a dash.
                if rest[i] == "--" {
                    i += 1;
                    break;
                }
                let (Some(flag), Some(value)) = (rest.get(i), rest.get(i + 1)) else {
                    bail!("{} needs a value", rest[i]);
                };
                if !matches!(*flag, "--every" | "--at" | "--mode" | "--dir") {
                    bail!("`{flag}` isn't an option of /schedule add");
                }
                has_dir |= *flag == "--dir";
                args.extend([(*flag).into(), (*value).into()]);
                i += 2;
            }
            if !has_dir {
                args.extend(["--dir".into(), root.to_string_lossy().into_owned()]);
            }
            args.extend(["--".into(), (*name).into()]);
            if i >= rest.len() {
                bail!("what should it ask? /schedule add <name> --every 6h <prompt>");
            }
            args.push(rest[i..].join(" "));
        }
        _ => bail!(
            "usage: /schedule | /schedule add <name> --every 6h|--at 09:00 [--mode plan|auto-edit] <prompt> | /schedule remove <name>"
        ),
    }
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(every: Option<&str>, at: Option<&str>) -> Job {
        Job {
            name: "morning".into(),
            prompt: "Look at yesterday's commits and list risks.".into(),
            every: every.map(String::from),
            at: at.map(String::from),
            mode: "plan".into(),
            cwd: std::env::temp_dir().to_string_lossy().into_owned(),
            created_ms: 0,
        }
    }

    #[test]
    fn names_times_and_modes_are_checked() {
        for ok in ["a", "morning", "a-b-2", "0day"] {
            assert!(valid_name(ok), "{ok}");
        }
        for bad in ["", "-a", "A", "a b", "a/b", "a.b", "../x", &"a".repeat(41)] {
            assert!(!valid_name(bad), "{bad}");
        }
        assert!(matches!(
            parse_every("30m"),
            Ok(Timing::Every { secs: 1800, .. })
        ));
        assert!(matches!(
            parse_every("2d"),
            Ok(Timing::Every { secs: 172_800, .. })
        ));
        for bad in [
            "", "m", "4m", "1440m", "24h", "0h", "366d", "5s", "1.5h", "-1h", "１h",
        ] {
            assert!(parse_every(bad).is_err(), "{bad}");
        }
        assert_eq!(
            parse_at("09:30").unwrap(),
            Timing::Daily {
                hour: 9,
                minute: 30
            }
        );
        for bad in ["9:30", "24:00", "09:60", "0930", "09:3x", ""] {
            assert!(parse_at(bad).is_err(), "{bad}");
        }
        assert!(job(Some("6h"), None).validate().is_ok());
        assert!(job(None, None).validate().is_err());
        assert!(job(Some("6h"), Some("09:00")).validate().is_err());
        for mode in ["yolo", "ask", "auto", "bogus"] {
            let mut j = job(Some("6h"), None);
            j.mode = mode.into();
            assert!(j.validate().is_err(), "{mode}");
        }
        let mut j = job(Some("6h"), None);
        j.cwd = "relative".into();
        assert!(j.validate().is_err());
        j.cwd = "/x".into();
        j.prompt = "  ".into();
        assert!(j.validate().is_err());
    }

    #[test]
    fn linux_gets_a_timer_that_starts_one_fixed_command() {
        let home = Path::new("/home/u");
        let exe = Path::new("/opt/my apps/owl");
        let steps = install_steps(&job(Some("6h"), None), exe, Os::Linux, home, "1000").unwrap();
        let Step::Write(p, service) = &steps[0] else {
            panic!()
        };
        assert!(p.ends_with("owl-morning.service"));
        assert!(
            service.contains("ExecStart=\"/opt/my apps/owl\" schedule run morning\n"),
            "{service}"
        );
        assert!(
            !service.contains("yesterday"),
            "the prompt stays out of the unit"
        );
        let Step::Write(_, timer) = &steps[1] else {
            panic!()
        };
        assert!(timer.contains("OnActiveSec=21600s") && timer.contains("OnUnitActiveSec=21600s"));
        assert!(
            matches!(&steps[3], Step::Run(c, a) if c == "systemctl" && a.contains(&"owl-morning.timer".to_string()))
        );
        let daily = install_steps(&job(None, Some("09:05")), exe, Os::Linux, home, "1000").unwrap();
        let Step::Write(_, timer) = &daily[1] else {
            panic!()
        };
        assert!(timer.contains("OnCalendar=*-*-* 09:05:00") && timer.contains("Persistent=true"));
        let odd = install_steps(
            &job(Some("1h"), None),
            Path::new("/a%b$c\"d"),
            Os::Linux,
            home,
            "1",
        )
        .unwrap();
        let Step::Write(_, service) = &odd[0] else {
            panic!()
        };
        assert!(
            service.contains(r#"ExecStart="/a%%b$$c\"d" schedule run"#),
            "{service}"
        );
        assert!(
            install_steps(
                &job(Some("1h"), None),
                Path::new("/a\nb"),
                Os::Linux,
                home,
                "1"
            )
            .is_err()
        );
        let gone = remove_steps("morning", Os::Linux, home, "1000");
        assert_eq!(gone.len(), 4);
    }

    #[test]
    fn mac_and_windows_get_what_their_schedulers_document() {
        let home = Path::new("/Users/u");
        let exe = Path::new("/usr/local/bin/owl");
        let mac = install_steps(&job(Some("30m"), None), exe, Os::Mac, home, "501").unwrap();
        let Step::Write(p, plist) = &mac[0] else {
            panic!()
        };
        assert!(p.ends_with("Library/LaunchAgents/owl.schedule.morning.plist"));
        assert!(plist.contains("<key>StartInterval</key>\n  <integer>1800</integer>"));
        assert!(plist.contains("<string>owl.schedule.morning</string>"));
        assert_eq!(
            mac[1],
            Step::Run(
                "launchctl".into(),
                vec![
                    "bootstrap".into(),
                    "gui/501".into(),
                    p.to_string_lossy().into_owned()
                ]
            )
        );
        let at = install_steps(&job(None, Some("07:15")), exe, Os::Mac, home, "501").unwrap();
        let Step::Write(_, plist) = &at[0] else {
            panic!()
        };
        assert!(
            plist.contains("<key>Hour</key>\n    <integer>7</integer>")
                && plist.contains("<integer>15</integer>")
        );
        let amp = install_steps(
            &job(Some("1h"), None),
            Path::new("/a&b/owl"),
            Os::Mac,
            home,
            "1",
        )
        .unwrap();
        let Step::Write(_, plist) = &amp[0] else {
            panic!()
        };
        assert!(plist.contains("/a&amp;b/owl"));

        let win = Path::new("C:\\Program Files\\owl\\owl.exe");
        let s = install_steps(&job(Some("2h"), None), win, Os::Windows, home, "").unwrap();
        let Step::Run(c, a) = &s[0] else { panic!() };
        assert_eq!(c, "schtasks");
        assert_eq!(
            a,
            &[
                "/create",
                "/sc",
                "HOURLY",
                "/tn",
                "Owl-morning",
                "/tr",
                "\"C:\\Program Files\\owl\\owl.exe\" schedule run morning",
                "/mo",
                "2"
            ]
        );
        let s = install_steps(&job(None, Some("09:00")), win, Os::Windows, home, "").unwrap();
        let Step::Run(_, a) = &s[0] else { panic!() };
        assert!(a.contains(&"DAILY".to_string()) && a.contains(&"09:00".to_string()));
        assert_eq!(
            remove_steps("morning", Os::Windows, home, ""),
            [Step::Run(
                "schtasks".into(),
                vec![
                    "/delete".into(),
                    "/tn".into(),
                    "Owl-morning".into(),
                    "/f".into()
                ]
            )]
        );
    }

    #[test]
    fn a_job_is_saved_privately_and_a_changed_file_is_not_trusted() {
        let home = lumo_tools::testing::test_home();
        let j = job(Some("6h"), None);
        private_write(
            &job_file("morning"),
            &serde_json::to_string(&j).unwrap(),
            0o600,
        )
        .unwrap();
        assert_eq!(load("morning").unwrap(), j);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(job_file("morning"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert!(load("../morning").is_err());
        assert!(load("nothing").is_err());
        // A file under one name holding another's job is refused.
        private_write(
            &job_file("other"),
            &serde_json::to_string(&j).unwrap(),
            0o600,
        )
        .unwrap();
        assert!(load("other").is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(job_file("morning"), job_file("linked")).unwrap();
            assert!(load("linked").is_err());
        }
        assert_eq!(all().len(), 1);
        drop(home);
    }

    #[test]
    fn the_session_command_becomes_a_fixed_command_line() {
        let root = Path::new("/work/p");
        let args = |a: &str| admin_args(root, a);
        assert_eq!(args("").unwrap(), ["schedule", "list"]);
        assert_eq!(args("remove x").unwrap(), ["schedule", "remove", "--", "x"]);
        assert_eq!(
            args("add x --every 6h Look at the log").unwrap(),
            [
                "schedule",
                "add",
                "--every",
                "6h",
                "--dir",
                "/work/p",
                "--",
                "x",
                "Look at the log"
            ]
        );
        // The person's own folder is used, not added twice.
        let own = args("add x --at 09:00 --dir /other do it").unwrap();
        assert_eq!(own.iter().filter(|a| *a == "--dir").count(), 1);
        // A prompt that looks like an option stays a prompt.
        assert_eq!(
            args("add x --every 1h -- --rm -rf")
                .unwrap()
                .last()
                .unwrap(),
            "--rm -rf"
        );
        for bad in [
            "add",
            "add x",
            "add x --every 1h",
            "add x --bogus 1 hi",
            "remove",
            "run x",
            "remove x y",
        ] {
            assert!(args(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_long_log_is_cut_to_its_end() {
        let home = lumo_tools::testing::test_home();
        let path = home.path().join("x.log");
        std::fs::write(&path, "a".repeat(MAX_LOG as usize + 10) + "END").unwrap();
        trim_log(&path);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.len() as u64 <= KEEP_LOG + 4 && text.ends_with("END"));
    }
}
