//! `/vet`: look over the setup for what's broken, ignored or unused: config files that don't
//! parse or have settings Lumo doesn't read, skills nothing loads or another of the same name
//! hides, memory too long to be read whole, MCP servers whose command isn't installed. Only
//! reads; `/vet fix` hands the report to the agent, which asks before removing anything.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::Value;

use crate::context::{self, Context, Scope};

/// How far back a skill counts as used.
pub const WINDOW_DAYS: u64 = 30;
/// Skill lists bigger than this go into every request at a noticeable cost.
const LISTING_BYTES: usize = 8 * 1024;
const DESCRIPTION_CHARS: usize = 1024;

/// The settings `config.json` may hold (`owl config` lists them).
pub const USER_KEYS: &[&str] = &[
    "model",
    "provider",
    "mouse_selection",
    "theme",
    "plugins",
    "memory",
    "search",
    "git",
    "subagent_model",
    "auto_model",
    "custom_models",
    "hidden_models",
    "effort",
    "context_window",
    "mode",
    "sandbox",
    "shell",
    "trust",
    "terse",
    "web_search",
    "past_sessions",
    "compact_at",
    "details",
    "editorMode",
    "statusLine",
    "keybindings",
    "update_check",
    "onboarded",
    "telemetry",
];
const PROJECT_KEYS: &[&str] = &["plugins", "memory", "search"];

/// The fields an object-typed setting may hold. `None`: not an object setting.
pub fn object_fields(key: &str) -> Option<&'static [&'static str]> {
    Some(match key {
        "sandbox" => &["enabled", "network", "also", "writable"],
        "shell" => &["pass_env", "keep_secrets"],
        "trust" => &["all_folders"],
        "git" => &["co_author"],
        "memory" => &["builtin"],
        "keybindings" => &[
            "mode",
            "editor",
            "transcript",
            "review",
            "background",
            "pane",
            "clear",
            "newline",
            "queue",
        ],
        _ => return None,
    })
}

/// Fields in an object setting that Owl doesn't read. Empty when the value isn't an object.
pub fn unknown_fields(key: &str, v: &Value) -> Vec<String> {
    match (object_fields(key), v.as_object()) {
        (Some(known), Some(o)) => o
            .keys()
            .filter(|k| !known.contains(&k.as_str()))
            .cloned()
            .collect(),
        _ => Vec::new(),
    }
}

/// Settings that must be `true` or `false`.
const BOOL_KEYS: &[&str] = &[
    "terse",
    "web_search",
    "past_sessions",
    "update_check",
    "onboarded",
];
/// Settings that must be a whole number.
const NUMBER_KEYS: &[&str] = &["context_window"];
/// Settings that must be text.
const TEXT_KEYS: &[&str] = &[
    "model",
    "provider",
    "subagent_model",
    "auto_model",
    "compact_at",
    "details",
    "effort",
    "mode",
    "statusLine",
    "editorMode",
];

/// What is wrong with the type of `key`'s value, if anything.
fn type_problem(key: &str, v: &Value) -> Option<&'static str> {
    if BOOL_KEYS.contains(&key) && !v.is_boolean() {
        return Some("true or false");
    }
    if NUMBER_KEYS.contains(&key) && !v.is_u64() {
        return Some("a whole number such as 200000");
    }
    if TEXT_KEYS.contains(&key) && !v.is_string() {
        return Some("text in quotes");
    }
    if key == "sandbox" && !(v.is_boolean() || v.is_object()) {
        return Some("true, false, or an object");
    }
    if object_fields(key).is_some() && key != "sandbox" && !v.is_object() {
        return Some("an object { }");
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// Broken: something doesn't work.
    Problem,
    /// Ignored or hidden: works, but not as written.
    Warning,
    /// Worth tidying away.
    Tidy,
}

impl Level {
    pub fn label(self) -> &'static str {
        match self {
            Level::Problem => "problem",
            Level::Warning => "warning",
            Level::Tidy => "tidy",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Area {
    Config,
    Skills,
    Templates,
    Memory,
    Mcp,
    Trust,
    /// The programs and system features Owl relies on (git, the sandbox).
    Setup,
    Other,
}

impl Area {
    pub fn title(self) -> &'static str {
        match self {
            Area::Config => "Config",
            Area::Skills => "Skills",
            Area::Templates => "Prompt templates",
            Area::Memory => "Memory",
            Area::Mcp => "MCP servers",
            Area::Trust => "Trust",
            Area::Setup => "Setup",
            Area::Other => "Other",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Finding {
    pub level: Level,
    pub area: Area,
    pub message: String,
    /// What to do about it, for the user and the agent.
    pub fix: String,
    pub path: Option<PathBuf>,
}

#[derive(Debug, Clone, Default)]
pub struct Report {
    /// One line per area that was looked at, e.g. "15 skills · 3 loaded in the last 30 days".
    pub checked: Vec<(Area, String)>,
    pub findings: Vec<Finding>,
}

/// How many recent sessions there were (in this project, and anywhere) and which skills they
/// loaded.
#[derive(Debug, Clone, Default)]
pub struct Usage {
    pub sessions_here: usize,
    pub sessions_all: usize,
    pub all: BTreeMap<String, usize>,
}

/// Count the skills loaded in sessions changed since `since`, across every project.
pub fn usage(root: &Path, since: SystemTime) -> Usage {
    usage_in(
        &crate::lumo_home().join("sessions"),
        &crate::session::project_dir(root),
        since,
    )
}

fn usage_in(sessions: &Path, here: &Path, since: SystemTime) -> Usage {
    let mut u = Usage::default();
    for project in context::sorted_entries(sessions) {
        let is_here = project == here;
        let files = context::sorted_entries(&project)
            .into_iter()
            .map(|p| (p, true))
            .chain(
                context::sorted_entries(&project.join("subagents"))
                    .into_iter()
                    .map(|p| (p, false)),
            );
        for (file, own) in files {
            let recent = std::fs::metadata(&file)
                .and_then(|m| m.modified())
                .is_ok_and(|t| t >= since);
            if !recent || file.extension().is_none_or(|x| x != "jsonl") {
                continue;
            }
            if own {
                u.sessions_all += 1;
                u.sessions_here += usize::from(is_here);
            }
            for name in loads(&file) {
                *u.all.entry(name).or_default() += 1;
            }
        }
    }
    u
}

/// The skills a session file loaded without an error. Only lines that mention the tool are
/// parsed: sessions run to megabytes.
fn loads(file: &Path) -> Vec<String> {
    let Ok(f) = std::fs::File::open(file) else {
        return vec![];
    };
    BufReader::new(f)
        .lines()
        .map_while(Result::ok)
        .filter(|l| l.contains("\"skills__load\"") && l.contains("tool_result"))
        .filter_map(|l| serde_json::from_str::<Value>(&l).ok())
        .filter(|e| e["kind"] == "tool_result" && e["body"]["name"] == "skills__load")
        .filter(|e| e["body"]["is_error"] != true)
        .filter_map(|e| {
            let title = e["body"]["title"].as_str()?;
            Some(title.split('/').next().unwrap_or(title).to_string())
        })
        .collect()
}

/// Look over the setup of `root` as `cx` found it. `commands` are the slash commands that win
/// over a prompt template of the same name.
pub fn vet(root: &Path, cx: &Context, commands: &[String]) -> Report {
    let now = SystemTime::now();
    let since = now - Duration::from_secs(WINDOW_DAYS * 24 * 3600);
    let usage = usage(root, since);
    let mut r = vet_with(root, &crate::lumo_home(), cx, commands, &usage, since);
    setup(&mut r);
    r.findings.sort_by_key(|f| (f.area, f.level));
    r
}

/// The programs and system features Owl relies on: git, and the sandbox when it is turned on.
fn setup(r: &mut Report) {
    let mut checks = Vec::new();
    let git = std::process::Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    checks.push(if git { "git found" } else { "git missing" });
    if !git {
        r.findings.push(Finding {
            level: Level::Warning,
            area: Area::Setup,
            message: "git isn't installed or isn't on the PATH".into(),
            fix: "install git: plugins from a git address, worktrees for agents and the git helpers need it".into(),
            path: None,
        });
    }
    if lumo_tools::sandbox::settings().enabled {
        match lumo_tools::sandbox::available() {
            Ok(how) => checks.push(if how == "seatbelt" {
                "sandbox on (seatbelt)"
            } else {
                "sandbox on (bubblewrap)"
            }),
            Err(why) => {
                checks.push("sandbox on, can't start");
                r.findings.push(Finding {
                    level: Level::Problem,
                    area: Area::Setup,
                    message: format!("the sandbox is on but can't start: {why}"),
                    fix: "install what it names, or turn it off with /sandbox off; until then no command runs".into(),
                    path: None,
                });
            }
        }
    } else {
        checks.push("sandbox off");
    }
    r.checked.push((Area::Setup, checks.join(" · ")));
}

fn vet_with(
    root: &Path,
    home: &Path,
    cx: &Context,
    commands: &[String],
    usage: &Usage,
    since: SystemTime,
) -> Report {
    let mut r = Report::default();
    config(&mut r, home, root);
    skills(&mut r, root, home, cx, usage, since);
    templates(&mut r, cx, commands);
    memory(&mut r, root, home, cx);
    mcp(&mut r, cx);
    trust(&mut r, cx);
    for w in &cx.warnings {
        let area = if w.contains("skill") {
            Area::Skills
        } else if w.contains("mcp") || w.contains("MCP") {
            Area::Mcp
        } else if w.contains("trust") {
            Area::Trust
        } else if w.contains("config.json") {
            Area::Config
        } else {
            Area::Other
        };
        let known = r.findings.iter().any(|f| w.contains(&f.message));
        let fix = if w.contains("environment variable") {
            "set it in the shell Owl starts from, or turn the server off in /mcp"
        } else if w.contains("lumo trust") {
            "review the file, then run `owl trust`"
        } else {
            "fix the file it names, then /reload"
        };
        if !known {
            r.findings.push(Finding {
                level: Level::Warning,
                area,
                message: w.clone(),
                fix: fix.into(),
                path: None,
            });
        }
    }
    r.findings.sort_by_key(|f| (f.area, f.level));
    r
}

fn push(r: &mut Report, level: Level, area: Area, message: String, fix: &str, path: &Path) {
    r.findings.push(Finding {
        level,
        area,
        message,
        fix: fix.into(),
        path: Some(path.to_path_buf()),
    });
}

fn config(r: &mut Report, home: &Path, root: &Path) {
    let mut seen = Vec::new();
    for (user, path) in [
        (true, home.join("config.json")),
        (false, root.join(".lumo/config.json")),
        (true, home.join("providers.json")),
        (true, home.join("mcp.json")),
        (false, root.join(".lumo/mcp.json")),
    ] {
        if !user && crate::users_own(root, home, &path) {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        seen.push(path.display().to_string());
        let value: Value = match serde_json::from_str(&raw) {
            Ok(v) => v,
            Err(e) => {
                push(
                    r,
                    Level::Problem,
                    Area::Config,
                    format!("{} isn't valid JSON: {e}", path.display()),
                    "fix the syntax; until then Owl ignores the file or won't start",
                    &path,
                );
                continue;
            }
        };
        let Some(object) = value.as_object() else {
            push(
                r,
                Level::Problem,
                Area::Config,
                format!("{} must be a JSON object", path.display()),
                "wrap the settings in { }",
                &path,
            );
            continue;
        };
        if path.file_name().is_none_or(|n| n != "config.json") {
            continue;
        }
        let known = if user { USER_KEYS } else { PROJECT_KEYS };
        for key in object.keys() {
            if known.contains(&key.as_str()) {
                continue;
            }
            let (message, fix) = if !user && USER_KEYS.contains(&key.as_str()) {
                (
                    format!("`{key}` in {} is ignored", path.display()),
                    "startup preferences are only read from ~/.lumo/config.json: move it there",
                )
            } else {
                (
                    format!("{} has `{key}`, which Owl doesn't read", path.display()),
                    "check the spelling against the lumo-config skill, or remove it",
                )
            };
            push(r, Level::Warning, Area::Config, message, fix, &path);
        }
        for (key, v) in object.iter().filter(|_| user) {
            if let Some(want) = type_problem(key, v) {
                push(
                    r,
                    Level::Problem,
                    Area::Config,
                    format!("`{key}` is {v} in {}, which isn't {want}", path.display()),
                    &format!("set `{key}` to {want}"),
                    &path,
                );
            }
            let extra = unknown_fields(key, v);
            if !extra.is_empty() {
                push(
                    r,
                    Level::Warning,
                    Area::Config,
                    format!(
                        "`{key}` in {} has {}, which Owl doesn't read",
                        path.display(),
                        extra.join(", ")
                    ),
                    &format!(
                        "use only: {}",
                        object_fields(key).unwrap_or_default().join(", ")
                    ),
                    &path,
                );
            }
        }
        for (key, allowed) in [
            ("mouse_selection", &["smart", "classic"][..]),
            ("theme", &["auto", "light", "dark"][..]),
        ] {
            if let Some(v) = object.get(key).filter(|_| user)
                && !v.as_str().is_some_and(|s| allowed.contains(&s))
            {
                push(
                    r,
                    Level::Problem,
                    Area::Config,
                    format!("`{key}` is {v} in {}", path.display()),
                    &format!("use one of: {}", allowed.join(", ")),
                    &path,
                );
            }
        }
    }
    r.checked.push((
        Area::Config,
        if seen.is_empty() {
            "no config files yet".into()
        } else {
            format!("{} files read", seen.len())
        },
    ));
}

fn skills(
    r: &mut Report,
    root: &Path,
    home: &Path,
    cx: &Context,
    usage: &Usage,
    since: SystemTime,
) {
    let mut first: BTreeMap<String, PathBuf> = BTreeMap::new();
    for (scope, dir) in context::skill_dirs(root, home) {
        if scope == Scope::Project && crate::users_own(root, home, &dir) {
            continue;
        }
        for sub in context::sorted_entries(&dir) {
            let hidden = context::file_name(&sub).starts_with('.');
            if !sub.is_dir() || hidden {
                continue;
            }
            let file = sub.join("SKILL.md");
            let Ok(text) = std::fs::read_to_string(&file) else {
                push(
                    r,
                    Level::Tidy,
                    Area::Skills,
                    format!("{} has no SKILL.md, so it isn't a skill", sub.display()),
                    "add a SKILL.md or remove the folder",
                    &sub,
                );
                continue;
            };
            let (meta, _) = context::frontmatter(&text);
            let name = meta
                .get("name")
                .cloned()
                .unwrap_or_else(|| context::file_name(&sub));
            if let Some(winner) = first.get(&name) {
                push(
                    r,
                    Level::Warning,
                    Area::Skills,
                    format!(
                        "`{name}` in {} is hidden by the one in {}",
                        sub.display(),
                        winner.display()
                    ),
                    "remove or rename one of them",
                    &sub,
                );
            } else {
                first.insert(name.clone(), sub.clone());
            }
            if text.len() > lumo_tools::MAX_SKILL_BYTES {
                push(
                    r,
                    Level::Warning,
                    Area::Skills,
                    format!(
                        "`{name}`'s SKILL.md is {} KB; only the first {} KB is read",
                        text.len() / 1024,
                        lumo_tools::MAX_SKILL_BYTES / 1024
                    ),
                    "move detail into other files in the skill, which it can load when needed",
                    &file,
                );
            }
        }
    }

    let plugin_of = |name: &str| {
        cx.plugins
            .iter()
            .find(|p| p.skills.iter().any(|s| s == name))
            .map(|p| p.name.as_str())
    };
    let mut listing = 0;
    let mut loaded = BTreeSet::new();
    for s in &cx.skills {
        let name = &s.info.name;
        listing += name.len() + s.info.description.len() + 4;
        let file = s.info.dir.join("SKILL.md");
        if s.info.description.chars().count() > DESCRIPTION_CHARS {
            push(
                r,
                Level::Tidy,
                Area::Skills,
                format!(
                    "`{name}` has a {}-character description; it goes into every request",
                    s.info.description.chars().count()
                ),
                "keep it to what the skill is for and when to use it",
                &file,
            );
        }
        // Matched by name across every project: a worktree's sessions are filed apart from the
        // checkout's, but load the same project skills.
        let sessions = match s.scope {
            Scope::Project => usage.sessions_here,
            Scope::User => usage.sessions_all,
            Scope::Builtin => continue,
        };
        if usage.all.contains_key(name) {
            loaded.insert(name.clone());
            continue;
        }
        let new = std::fs::metadata(&file)
            .and_then(|m| m.modified())
            .is_ok_and(|t| t >= since);
        if sessions == 0 || new {
            continue;
        }
        let here = if s.scope == Scope::Project {
            " here"
        } else {
            ""
        };
        let unused =
            format!("wasn't loaded in the last {WINDOW_DAYS} days ({sessions} sessions{here})");
        let (message, fix) = match plugin_of(name) {
            Some(p) => (
                format!("`{name}` (from the plugin `{p}`) {unused}"),
                "turn the plugin off if you don't need it; don't delete its files",
            ),
            None => (
                format!("`{name}` {unused}"),
                "remove it if you don't need it, or make its description say when to use it",
            ),
        };
        push(r, Level::Tidy, Area::Skills, message, fix, &s.info.dir);
    }
    if listing > LISTING_BYTES {
        r.findings.push(Finding {
            level: Level::Warning,
            area: Area::Skills,
            message: format!(
                "the skill list adds about {} tokens to every request",
                listing / 4
            ),
            fix: "remove skills you don't use, or shorten their descriptions".into(),
            path: None,
        });
    }
    let own = cx
        .skills
        .iter()
        .filter(|s| s.scope != Scope::Builtin)
        .count();
    r.checked.push((
        Area::Skills,
        format!(
            "{own} of your own · {} loaded in the last {WINDOW_DAYS} days",
            loaded.len()
        ),
    ));
}

fn templates(r: &mut Report, cx: &Context, commands: &[String]) {
    for t in &cx.templates {
        let command = format!("/{}", t.name);
        if commands.contains(&command) {
            r.findings.push(Finding {
                level: Level::Warning,
                area: Area::Templates,
                message: format!("{command} is a built-in command, so the template never runs"),
                fix: "rename the template's file".into(),
                path: None,
            });
        }
    }
    r.checked
        .push((Area::Templates, format!("{} found", cx.templates.len())));
}

fn memory(r: &mut Report, root: &Path, home: &Path, cx: &Context) {
    if cx.memory_disabled {
        r.checked
            .push((Area::Memory, "turned off in config.json".into()));
        return;
    }
    let mut total = 0;
    for scope in [Scope::Project, Scope::User] {
        // The home given, as for config and skills, not the process's.
        let path = match scope {
            Scope::User => home.join("memory.md"),
            _ => context::memory_path(root, scope),
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        total += text.len();
        if text.chars().count() > context::MAX_MEMORY_BYTES {
            push(
                r,
                Level::Warning,
                Area::Memory,
                format!(
                    "{} is {} KB; only the first {} KB is read",
                    path.display(),
                    text.len() / 1024,
                    context::MAX_MEMORY_BYTES / 1024
                ),
                "merge duplicate notes and drop ones that are out of date",
                &path,
            );
        }
    }
    r.checked
        .push((Area::Memory, format!("{} KB", total.div_ceil(1024))));
}

fn mcp(r: &mut Report, cx: &Context) {
    // Check every HTTP server at once, so one slow or dead host costs a single timeout rather
    // than one per server.
    let up: Vec<bool> = std::thread::scope(|scope| {
        let checks: Vec<_> = cx
            .mcp
            .iter()
            .map(|s| match &s.transport {
                crate::mcp::Transport::Http { url, .. } => Some(scope.spawn(|| reachable(url))),
                _ => None,
            })
            .collect();
        checks
            .into_iter()
            // A check that panicked is reported as unreachable.
            .map(|c| c.is_none_or(|c| c.join().unwrap_or(false)))
            .collect()
    });
    for (s, up) in cx.mcp.iter().zip(up) {
        if let crate::mcp::Transport::Stdio { command, .. } = &s.transport
            && !installed(command)
        {
            push(
                r,
                Level::Problem,
                Area::Mcp,
                format!(
                    "MCP server `{}` runs `{command}`, which isn't installed",
                    s.name
                ),
                "install it, put it on PATH, or turn the server off in /mcp",
                &s.source,
            );
        }
        if let crate::mcp::Transport::Http { url, .. } = &s.transport
            && !up
        {
            push(
                r,
                Level::Warning,
                Area::Mcp,
                format!("MCP server `{}` at {url} can't be reached", s.name),
                "check the address and your network, or turn the server off in /mcp",
                &s.source,
            );
        }
    }
    r.checked
        .push((Area::Mcp, format!("{} set up", cx.mcp.len())));
}

/// Can a TCP connection to the host of `url` be opened within a few seconds?
fn reachable(url: &str) -> bool {
    use std::net::{TcpStream, ToSocketAddrs};
    let (https, rest) = match url.split_once("://") {
        Some((scheme, rest)) => (scheme.eq_ignore_ascii_case("https"), rest),
        None => (false, url),
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    let has_port = host
        .rsplit_once(':')
        .is_some_and(|(_, p)| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    let addr = if has_port {
        host.to_string()
    } else {
        format!("{host}:{}", if https { 443 } else { 80 })
    };
    let Ok(addrs) = addr.to_socket_addrs() else {
        return false;
    };
    addrs
        .into_iter()
        .any(|a| TcpStream::connect_timeout(&a, Duration::from_secs(3)).is_ok())
}

fn trust(r: &mut Report, cx: &Context) {
    for path in &cx.untrusted {
        let mentioned = cx
            .warnings
            .iter()
            .any(|w| w.contains(&path.display().to_string()));
        if !mentioned {
            push(
                r,
                Level::Warning,
                Area::Trust,
                format!("{} waits for `owl trust`, so it's off", path.display()),
                "review it, then run `owl trust`",
                path,
            );
        }
    }
}

/// Whether `command` names a file, or a program on `PATH`.
fn installed(command: &str) -> bool {
    let path = Path::new(command);
    if path.components().count() > 1 {
        return path.is_file();
    }
    let exts: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".EXE;.CMD;.BAT".into())
            .split(';')
            .map(|e| e.to_ascii_lowercase())
            .chain([String::new()])
            .collect()
    } else {
        vec![String::new()]
    };
    std::env::var_os("PATH").is_some_and(|p| {
        std::env::split_paths(&p).any(|dir| {
            exts.iter()
                .any(|ext| dir.join(format!("{command}{ext}")).is_file())
        })
    })
}

/// The report as Markdown, for the agent `/vet fix` hands it to.
pub fn markdown(r: &Report) -> String {
    let mut s = String::from("# Owl setup check\n\n");
    for (area, line) in &r.checked {
        s.push_str(&format!("- {}: {line}\n", area.title()));
    }
    if r.findings.is_empty() {
        s.push_str("\nNothing to fix.\n");
        return s;
    }
    let mut current = None;
    for f in &r.findings {
        if current != Some(f.area) {
            current = Some(f.area);
            s.push_str(&format!("\n## {}\n\n", f.area.title()));
        }
        s.push_str(&format!("- {}: {}", f.level.label(), f.message));
        if let Some(p) = &f.path {
            s.push_str(&format!(" `{}`", p.display()));
        }
        s.push_str(&format!(". Fix: {}", f.fix));
        s.push('\n');
    }
    s
}

/// What the agent is asked to do with a report under `/vet fix`.
pub fn fix_prompt(r: &Report) -> String {
    format!(
        "Below is a check of this Owl setup. Fix what it found.\n\n\
         - Problems and warnings: read the file first, then make the smallest change that fixes \
           it. Keep every other setting in a config file as it is.\n\
         - Tidy items that remove something (unused or hidden skills, empty folders): don't \
           delete anything yet. Ask me first with user__ask, one multi-select question listing \
           them, and remove only what I pick. Skills under .claude/ or .agents/ are shared with \
           other agents: say so in the question. Never touch built-in skills or a plugin's files; \
           for those, tell me which plugin to turn off.\n\
         - Long descriptions or memory: propose the shorter text and ask before writing it.\n\
         - Finish with a short list of what you changed, and suggest /reload.\n\n{}",
        markdown(r)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(p: &Path, text: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn skill(dir: &Path, name: &str, description: &str) {
        write(
            &dir.join(name).join("SKILL.md"),
            &format!("---\nname: {name}\ndescription: {description}\n---\n\nBody\n"),
        );
    }

    fn messages(r: &Report) -> Vec<String> {
        r.findings.iter().map(|f| f.message.clone()).collect()
    }

    /// A project and home where every skill was written long ago.
    fn setup() -> (tempfile::TempDir, tempfile::TempDir) {
        let (root, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        skill(&root.path().join(".lumo/skills"), "used", "Used often");
        skill(&root.path().join(".lumo/skills"), "unused", "Never loaded");
        skill(&root.path().join(".claude/skills"), "used", "A copy");
        skill(&home.path().join("skills"), "mine", "Mine, used elsewhere");
        std::fs::create_dir_all(root.path().join(".lumo/skills/empty")).unwrap();
        (root, home)
    }

    fn context_for(root: &Path, home: &Path) -> Context {
        let mut cx = Context::default();
        for (scope, dir) in context::skill_dirs(root, home) {
            context::add_skills(
                &mut cx,
                scope,
                &dir,
                (scope == Scope::Project).then_some(root),
            );
        }
        cx
    }
    #[cfg(unix)]
    #[test]
    fn unused_hidden_and_empty_skills_are_found() {
        let (root, home) = setup();
        let cx = context_for(root.path(), home.path());
        let usage = Usage {
            sessions_here: 4,
            sessions_all: 9,
            all: [("used".to_string(), 3), ("mine".to_string(), 1)].into(),
        };
        let future = SystemTime::now() + Duration::from_secs(60);
        let r = vet_with(root.path(), home.path(), &cx, &[], &usage, future);
        let m = messages(&r);
        assert!(
            m.contains(&"`unused` wasn't loaded in the last 30 days (4 sessions here)".to_string()),
            "{m:?}"
        );
        assert!(!m.iter().any(|m| m.contains("`used` wasn't")), "{m:?}");
        assert!(!m.iter().any(|m| m.contains("`mine` wasn't")), "{m:?}");
        assert!(
            m.iter()
                .any(|m| m.starts_with("`used` in ") && m.contains(".claude/skills/used is hidden")),
            "{m:?}"
        );
        assert!(m.iter().any(|m| m.contains("has no SKILL.md")), "{m:?}");
        let (_, line) = r.checked.iter().find(|(a, _)| *a == Area::Skills).unwrap();
        assert_eq!(line, "3 of your own · 2 loaded in the last 30 days");
    }

    #[test]
    fn new_skills_and_quiet_projects_are_not_called_unused() {
        let (root, home) = setup();
        let cx = context_for(root.path(), home.path());
        let long_ago = SystemTime::UNIX_EPOCH;
        let busy = Usage {
            sessions_here: 4,
            ..Default::default()
        };
        let r = vet_with(root.path(), home.path(), &cx, &[], &busy, long_ago);
        assert!(!messages(&r).iter().any(|m| m.contains("wasn't loaded")));

        let future = SystemTime::now() + Duration::from_secs(60);
        let r = vet_with(
            root.path(),
            home.path(),
            &cx,
            &[],
            &Usage::default(),
            future,
        );
        assert!(!messages(&r).iter().any(|m| m.contains("wasn't loaded")));
    }

    #[test]
    fn a_project_in_the_home_folder_isnt_warned_about_the_users_own_files() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join(".lumo");
        write(
            &home.join("config.json"),
            r#"{"provider": "lumo", "theme": "dark"}"#,
        );
        write(
            &home.join("mcp.json"),
            r#"{"mcpServers":{"gh":{"command":"gh"}}}"#,
        );
        let r = vet_with(
            root.path(),
            &home,
            &Context::default(),
            &[],
            &Usage::default(),
            SystemTime::now(),
        );
        let m = messages(&r);
        assert!(!m.iter().any(|m| m.contains("is ignored")), "{m:?}");
    }

    #[test]
    fn config_files_are_checked() {
        let (root, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        write(
            &home.path().join("config.json"),
            r#"{"model": "lumo-max", "theem": "dark", "mouse_selection": "fancy"}"#,
        );
        write(
            &root.path().join(".lumo/config.json"),
            r#"{"theme": "dark"}"#,
        );
        write(&home.path().join("providers.json"), "{ nope");
        let r = vet_with(
            root.path(),
            home.path(),
            &Context::default(),
            &[],
            &Usage::default(),
            SystemTime::now(),
        );
        let m = messages(&r);
        assert!(
            m.iter()
                .any(|m| m.contains("has `theem`, which Owl doesn't read")),
            "{m:?}"
        );
        assert!(
            m.iter()
                .any(|m| m.contains("`mouse_selection` is \"fancy\"")),
            "{m:?}"
        );
        assert!(
            m.iter()
                .any(|m| m.starts_with("`theme` in ") && m.ends_with("is ignored")),
            "{m:?}"
        );
        assert!(
            m.iter()
                .any(|m| m.contains("providers.json isn't valid JSON")),
            "{m:?}"
        );
        assert!(!m.iter().any(|m| m.contains("`model`")), "{m:?}");
        assert!(r.findings.iter().any(|f| f.level == Level::Problem));
    }

    #[test]
    fn templates_hidden_by_commands_and_missing_mcp_commands() {
        let (root, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let mut cx = Context::default();
        context::add_templates(
            &mut cx,
            Scope::Project,
            &{
                let d = root.path().join(".lumo/prompts");
                write(&d.join("review.md"), "Review $ARGUMENTS");
                write(&d.join("standup.md"), "Standup");
                d
            },
            Some(root.path()),
        );
        write(
            &root.path().join("mcp.json"),
            r#"{"mcpServers": {"gone": {"command": "definitely-not-installed-xyz"}}}"#,
        );
        let loaded = crate::mcp::load(&root.path().join("mcp.json"), Scope::Project);
        cx.mcp = loaded.servers;
        let r = vet_with(
            root.path(),
            home.path(),
            &cx,
            &["/review".to_string()],
            &Usage::default(),
            SystemTime::now(),
        );
        let m = messages(&r);
        assert!(
            m.iter().any(|m| m.starts_with("/review is a built-in")),
            "{m:?}"
        );
        assert!(!m.iter().any(|m| m.contains("/standup")), "{m:?}");
        assert!(
            m.iter()
                .any(|m| m.contains("`definitely-not-installed-xyz`, which isn't installed")),
            "{m:?}"
        );
        assert!(installed("sh") || cfg!(windows));
    }

    #[test]
    fn loads_are_counted_per_project_from_recent_sessions() {
        let home = tempfile::tempdir().unwrap();
        let sessions = home.path().join("sessions");
        let load = |title: &str, error: bool| {
            serde_json::json!({"kind": "tool_result", "ts": 1, "body": {
                "name": "skills__load", "title": title, "is_error": error, "content": ""}})
            .to_string()
        };
        write(
            &sessions.join("here/a.jsonl"),
            &[
                load("used", false),
                load("used/ref.md", false),
                load("broken", true),
            ]
            .join("\n"),
        );
        write(
            &sessions.join("here/subagents/s.jsonl"),
            &load("sub", false),
        );
        write(&sessions.join("elsewhere/b.jsonl"), &load("mine", false));
        let u = usage_in(&sessions, &sessions.join("here"), SystemTime::UNIX_EPOCH);
        assert_eq!((u.sessions_here, u.sessions_all), (1, 2));
        assert_eq!(u.all.get("used"), Some(&2));
        assert_eq!(u.all.get("sub"), Some(&1));
        assert_eq!(u.all.get("mine"), Some(&1));
        assert!(!u.all.contains_key("broken"));
        let later = SystemTime::now() + Duration::from_secs(60);
        assert_eq!(
            usage_in(&sessions, &sessions.join("here"), later).sessions_all,
            0
        );
    }

    #[test]
    fn the_fix_prompt_asks_before_removing() {
        let r = Report {
            checked: vec![(Area::Skills, "2 of your own".into())],
            findings: vec![Finding {
                level: Level::Tidy,
                area: Area::Skills,
                message: "`x` wasn't loaded".into(),
                fix: "remove it".into(),
                path: Some("/p/x".into()),
            }],
        };
        let p = fix_prompt(&r);
        assert!(p.contains("user__ask") && p.contains("`x` wasn't loaded") && p.contains("`/p/x`"));
    }
}
