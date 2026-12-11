//! An operating-system sandbox for the commands the model runs (an Owl addition).
//!
//! The permission modes decide what the model may *ask* for. This decides what a command can do
//! once it runs: with the sandbox on, `bash__run` starts every command inside bubblewrap (Linux)
//! or Seatbelt (macOS), where
//!
//! - the whole disk is read-only except the project folder and the session's scratch folder;
//! - `.git`, `.owl`, `.lumo`, `.claude` and `.mcp.json` in the project stay read-only, so a command
//!   can't plant a hook or change what Owl itself loads;
//! - the places that hold secrets (`~/.ssh`, `~/.gnupg`, `~/.aws`, Owl's own home, ...) are empty;
//! - there is no network, unless `network` is turned on, or lists hosts (see below);
//! - nothing can see or signal processes outside it (Linux).
//!
//! It fails closed: when the sandbox is on and can't start (no bubblewrap, a kernel that forbids
//! user namespaces), the command is not run, with the reason. It never falls back to running
//! unconfined.
//!
//! The settings are read from `$LUMO_HOME/config.json` on every command, so `/sandbox` applies to
//! the running session and to the agents it started, and the project can't touch them: nothing
//! here reads a file inside the project.
//!
//! ```json
//! "sandbox": { "enabled": true, "network": false, "writable": ["~/.cargo", "~/.cache/pip"] }
//! ```
//!
//! `"network"` is `false` (none), `true` (all), or a list of hosts, `["github.com", "*.crates.io"]`:
//! then commands reach those names, over HTTP and HTTPS only, through a filtering proxy run by
//! Owl (`netproxy.rs`; Linux only for now). Programs that don't use the `HTTP_PROXY` variables
//! can't connect at all.
//!
//! Hooks, MCP servers, extension tools and mods are commands the user set up, so they run as the
//! user unless asked: `"also": ["hooks", "mcp", "extensions", "mods"]` (or `/sandbox also hooks on`)
//! puts the ones named inside the same sandbox, with the same folders and network rules. A server
//! that needs the network then needs `network` turned on or its host on the list.
//!
//! What it does not do: file tools (`fs__write`, ...) run inside Owl, not in the sandbox; they
//! have their own path checks.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

/// The project's own files a command can read but not change.
pub const PROTECTED_IN_PROJECT: &[&str] = &[".git", ".owl", ".lumo", ".claude", ".mcp.json"];

/// Where secrets live, under the home folder. Commands see them empty.
const HIDDEN_IN_HOME: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".kube",
    ".docker",
    ".config/gcloud",
    ".config/gh",
    ".config/op",
    ".netrc",
    ".npmrc",
    ".pypirc",
    ".git-credentials",
    ".cloakbrowser",
    ".password-store",
    ".local/share/keyrings",
    ".mozilla",
    ".config/google-chrome",
    ".config/chromium",
];

/// What a sandboxed command may reach on the network.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Network {
    #[default]
    Off,
    On,
    /// Only these names (`example.com`, `*.example.com`), by HTTP and HTTPS through the proxy.
    Hosts(Vec<String>),
}

/// A kind of command, besides the ones the model runs, that can be put in the sandbox too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Hooks,
    Mcp,
    Extensions,
    Mods,
}

impl Part {
    pub const ALL: [Part; 4] = [Part::Hooks, Part::Mcp, Part::Extensions, Part::Mods];

    pub fn name(self) -> &'static str {
        match self {
            Part::Hooks => "hooks",
            Part::Mcp => "mcp",
            Part::Extensions => "extensions",
            Part::Mods => "mods",
        }
    }

    pub fn parse(word: &str) -> Option<Part> {
        let word = word.to_ascii_lowercase();
        Part::ALL
            .into_iter()
            .find(|p| p.name() == word || (word == "mcp-servers" && *p == Part::Mcp))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Settings {
    pub enabled: bool,
    pub network: Network,
    /// Hooks, MCP servers, extensions and mods that run in the sandbox as well.
    pub also: Vec<Part>,
    /// Extra folders commands may write to (`~` is the home folder).
    pub writable: Vec<PathBuf>,
}

/// The settings now, from the user's config. A missing or broken config means off.
pub fn settings() -> Settings {
    let mut s = settings_in(&crate::lumo_home());
    // `--sandbox` (or `OWL_SANDBOX=1` in the user's own environment) turns it on for one run.
    if std::env::var_os("OWL_SANDBOX").is_some_and(|v| !v.is_empty() && v != "0") {
        s.enabled = true;
    }
    s
}

fn settings_in(home: &Path) -> Settings {
    let config = std::fs::read_to_string(home.join("config.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok());
    let Some(s) = config.as_ref().and_then(|c| c.get("sandbox")) else {
        return Settings::default();
    };
    // `"sandbox": true` is the same as `{"enabled": true}`.
    if let Some(on) = s.as_bool() {
        return Settings {
            enabled: on,
            ..Settings::default()
        };
    }
    let flag = |k: &str| s.get(k).and_then(Value::as_bool).unwrap_or(false);
    let network = match s.get("network") {
        Some(Value::Bool(true)) => Network::On,
        // Anything in the list that isn't a plain name is dropped: fewer hosts, never more.
        Some(Value::Array(list)) => Network::Hosts(
            list.iter()
                .filter_map(Value::as_str)
                .map(str::to_ascii_lowercase)
                .filter(|h| crate::hostlist::valid_pattern(h))
                .collect(),
        ),
        _ => Network::Off,
    };
    Settings {
        enabled: flag("enabled"),
        network,
        also: s
            .get("also")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter_map(Part::parse)
            .collect(),
        writable: s
            .get("writable")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(expand_home)
            .collect(),
    }
}

fn expand_home(p: &str) -> PathBuf {
    match (p.strip_prefix("~/"), dirs::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest),
        (None, Some(home)) if p == "~" => home,
        _ => PathBuf::from(p),
    }
}

/// Turn the sandbox on or off, and/or allow or refuse the network, keeping the rest of the config.
pub fn set(enabled: Option<bool>, network: Option<Network>) -> Result<(), String> {
    set_in(&crate::lumo_home(), enabled, network)
}

/// Add (`allow`) or take away a host in the network list. Adding to "off" or "all" starts a list
/// of just that host; taking the last one away leaves a list that allows nothing.
pub fn edit_hosts(host: &str, allow: bool) -> Result<(), String> {
    edit_hosts_in(&crate::lumo_home(), host, allow)
}

fn edit_hosts_in(home: &Path, host: &str, allow: bool) -> Result<(), String> {
    let host = host.to_ascii_lowercase();
    if !crate::hostlist::valid_pattern(&host) {
        return Err(format!(
            "`{host}` isn't a host name: use for example github.com, or *.crates.io for the names under one"
        ));
    }
    let mut hosts = match settings_in(home).network {
        Network::Hosts(h) => h,
        _ => Vec::new(),
    };
    if allow {
        if !hosts.contains(&host) {
            hosts.push(host);
        }
    } else {
        let before = hosts.len();
        hosts.retain(|h| *h != host);
        if hosts.len() == before {
            return Err(format!("`{host}` isn't on the list"));
        }
    }
    set_in(home, None, Some(Network::Hosts(hosts)))
}

fn set_in(home: &Path, enabled: Option<bool>, network: Option<Network>) -> Result<(), String> {
    crate::config::edit(home, |config| {
        let entry = config
            .entry("sandbox")
            .or_insert_with(|| Value::Object(Map::new()));
        // A bare `true`/`false` becomes the object form so the other keys have somewhere to go.
        if !entry.is_object() {
            let was = entry.as_bool().unwrap_or(false);
            *entry = serde_json::json!({ "enabled": was });
        }
        if let Some(on) = enabled {
            entry["enabled"] = Value::Bool(on);
        }
        if let Some(n) = network {
            entry["network"] = match n {
                Network::Off => Value::Bool(false),
                Network::On => Value::Bool(true),
                Network::Hosts(h) => serde_json::json!(h),
            };
        }
    })
}

/// Put one kind of command in or out of the sandbox, keeping the rest of the config.
pub fn set_part(part: Part, on: bool) -> Result<(), String> {
    set_part_in(&crate::lumo_home(), part, on)
}

fn set_part_in(home: &Path, part: Part, on: bool) -> Result<(), String> {
    let mut parts = settings_in(home).also;
    if on {
        if !parts.contains(&part) {
            parts.push(part);
        }
    } else {
        parts.retain(|p| *p != part);
    }
    crate::config::edit(home, |config| {
        let entry = config
            .entry("sandbox")
            .or_insert_with(|| Value::Object(Map::new()));
        if !entry.is_object() {
            let was = entry.as_bool().unwrap_or(false);
            *entry = serde_json::json!({ "enabled": was });
        }
        entry["also"] = serde_json::json!(parts.iter().map(|p| p.name()).collect::<Vec<_>>());
    })
}

/// Which mechanism this system has, by name, or why there is none. Asked once per process.
pub fn available() -> Result<&'static str, String> {
    static PROBE: std::sync::OnceLock<Result<&'static str, String>> = std::sync::OnceLock::new();
    PROBE.get_or_init(probe).clone()
}

#[cfg(target_os = "linux")]
fn probe() -> Result<&'static str, String> {
    // The same flags a command gets, around `true`: this finds a missing program and a kernel
    // that refuses user namespaces, which the program's presence alone doesn't.
    let out = std::process::Command::new("bwrap")
        .args([
            "--ro-bind",
            "/",
            "/",
            "--dev",
            "/dev",
            "--unshare-pid",
            "--unshare-net",
            "--die-with-parent",
            "--",
            "true",
        ])
        .output();
    match out {
        Ok(o) if o.status.success() => Ok("bubblewrap"),
        Ok(o) => Err(format!(
            "bubblewrap can't start here: {}",
            String::from_utf8_lossy(&o.stderr)
                .lines()
                .next()
                .unwrap_or("it exited with an error")
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(
            "bubblewrap (bwrap) isn't installed; on Fedora `dnf install bubblewrap`, on Debian and Ubuntu `apt install bubblewrap`"
                .into(),
        ),
        Err(e) => Err(format!("bubblewrap can't be run: {e}")),
    }
}

#[cfg(target_os = "macos")]
fn probe() -> Result<&'static str, String> {
    let out = std::process::Command::new("/usr/bin/sandbox-exec")
        .args(["-p", "(version 1)(allow default)", "/usr/bin/true"])
        .output();
    match out {
        Ok(o) if o.status.success() => Ok("seatbelt"),
        Ok(o) => Err(format!(
            "sandbox-exec can't start here: {}",
            String::from_utf8_lossy(&o.stderr)
                .lines()
                .next()
                .unwrap_or("it exited with an error")
        )),
        Err(e) => Err(format!("sandbox-exec can't be run: {e}")),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn probe() -> Result<&'static str, String> {
    Err("there is no sandbox for this system yet (Linux and macOS only)".into())
}

/// What a command's sandbox is made of, for one command.
struct Plan<'a> {
    root: &'a Path,
    cwd: &'a Path,
    scratch: Option<&'a Path>,
    home: Option<&'a Path>,
    lumo_home: &'a Path,
    network: bool,
    writable: &'a [PathBuf],
}

/// Like [`confine`], for a hook, MCP server, extension tool or mod: wrapped only when the sandbox
/// is on and the user asked for that kind of command to be in it. Set the command's environment
/// and folder on the result, as for `confine`.
pub fn confine_part(
    part: Part,
    cmd: tokio::process::Command,
    root: &Path,
    cwd: &Path,
) -> Result<tokio::process::Command, String> {
    let s = settings();
    if !s.enabled || !s.also.contains(&part) {
        return Ok(cmd);
    }
    confine(cmd, root, cwd).map_err(|e| format!("{e} ({} not started)", part.name()))
}

/// `cmd` (a shell about to run a script) wrapped so it runs inside the sandbox, or `Ok(cmd)`
/// unchanged when the sandbox is off. `Err` when it is on and can't be used: the command must
/// not run.
pub fn confine(
    cmd: tokio::process::Command,
    root: &Path,
    cwd: &Path,
) -> Result<tokio::process::Command, String> {
    let s = settings();
    if !s.enabled {
        return Ok(cmd);
    }
    let how = available().map_err(|why| {
        format!("the sandbox is on, but {why}. The command was not run; /sandbox off turns the sandbox off")
    })?;
    let scratch = crate::scratch::dir();
    let home = dirs::home_dir();
    let lumo_home = crate::lumo_home();
    // Folders added with `--add-dir` are part of the workspace.
    let mut writable = s.writable.clone();
    writable.extend(crate::extra_dirs());
    let plan = Plan {
        root,
        cwd,
        scratch,
        home: home.as_deref(),
        lumo_home: &lumo_home,
        network: s.network == Network::On,
        writable: &writable,
    };
    let std_cmd = cmd.as_std();
    let program = std_cmd.get_program().to_os_string();
    let args: Vec<OsString> = std_cmd.get_args().map(OsString::from).collect();
    let (launcher, mut wrapped) = if how == "bubblewrap" {
        ("bwrap", bwrap_args(&plan))
    } else {
        ("/usr/bin/sandbox-exec", seatbelt_args(&plan)?)
    };
    if let Network::Hosts(_) = s.network {
        // The command runs under `owl sandbox-bridge`, which reaches the proxy on its behalf.
        #[cfg(target_os = "linux")]
        {
            let scratch = scratch.ok_or(
                "a list of hosts needs the session's scratch folder, which couldn't be made",
            )?;
            let socket = crate::netproxy::ensure(scratch)?;
            let me = std::env::current_exe().map_err(|e| {
                format!("can't find the owl program for the sandbox's network bridge: {e}")
            })?;
            wrapped.extend([
                me.into_os_string(),
                "sandbox-bridge".into(),
                socket.into_os_string(),
                "--".into(),
            ]);
        }
        #[cfg(not(target_os = "linux"))]
        return Err(
            "a list of hosts works on Linux only for now; use /sandbox network on or off".into(),
        );
    }
    wrapped.push(program);
    wrapped.extend(args);
    let mut out = tokio::process::Command::new(launcher);
    out.args(wrapped);
    Ok(out)
}

/// bubblewrap's arguments, up to and including `--`, with the command to follow.
fn bwrap_args(p: &Plan) -> Vec<OsString> {
    let mut a: Vec<OsString> = Vec::new();
    let mut push = |items: &[&OsString]| a.extend(items.iter().map(|s| (*s).clone()));
    let flag = |s: &str| OsString::from(s);
    let path = |p: &Path| p.as_os_str().to_os_string();
    for f in [
        "--die-with-parent",
        "--new-session",
        "--unshare-pid",
        "--unshare-ipc",
        "--unshare-uts",
        "--unshare-cgroup-try",
    ] {
        push(&[&flag(f)]);
    }
    if !p.network {
        push(&[&flag("--unshare-net")]);
    }
    push(&[&flag("--ro-bind"), &flag("/"), &flag("/")]);
    push(&[&flag("--dev"), &flag("/dev")]);
    push(&[&flag("--proc"), &flag("/proc")]);
    // A private /tmp: nothing in it is shared with other programs, and nothing outlives the command.
    push(&[&flag("--tmpfs"), &flag("/tmp")]);

    // Secrets, empty. A folder is replaced by an empty one, a file by /dev/null.
    let mut hidden: Vec<PathBuf> = Vec::new();
    if let Some(home) = p.home {
        hidden.extend(HIDDEN_IN_HOME.iter().map(|h| home.join(h)));
    }
    hidden.push(p.lumo_home.to_path_buf());
    for h in hidden {
        // Never hide the folder the work is in, or one it sits inside.
        if p.root.starts_with(&h) || p.cwd.starts_with(&h) {
            continue;
        }
        match std::fs::metadata(&h) {
            Ok(m) if m.is_dir() => push(&[&flag("--tmpfs"), &path(&h)]),
            Ok(_) => push(&[&flag("--ro-bind"), &flag("/dev/null"), &path(&h)]),
            Err(_) => {}
        }
    }

    // What may be written: the project, the scratch folder, and what the user listed.
    push(&[&flag("--bind"), &path(p.root), &path(p.root)]);
    if let Some(s) = p.scratch {
        push(&[&flag("--bind"), &path(s), &path(s)]);
    }
    for w in p.writable {
        push(&[&flag("--bind-try"), &path(w), &path(w)]);
    }
    // ...except what Owl and git read their rules from, read-only on top of the project's bind.
    for name in PROTECTED_IN_PROJECT {
        let target = p.root.join(name);
        if target.symlink_metadata().is_ok() {
            push(&[&flag("--ro-bind"), &path(&target), &path(&target)]);
        }
    }
    push(&[&flag("--chdir"), &path(p.cwd)]);
    push(&[&flag("--")]);
    a
}

/// Seatbelt's arguments: the profile, then the command to follow. Not tested on a Mac.
fn seatbelt_args(p: &Plan) -> Result<Vec<OsString>, String> {
    Ok(vec!["-p".into(), seatbelt_profile(p)?.into()])
}

fn seatbelt_profile(p: &Plan) -> Result<String, String> {
    fn lit(path: &Path) -> Result<String, String> {
        let s = path.to_str().ok_or("a path that isn't text")?;
        if s.contains(['"', '\\', '\n']) {
            return Err(format!("the sandbox can't handle the path {s:?}"));
        }
        // `/tmp` and `/var` are links into `/private`, and Seatbelt matches the real path.
        let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let real = real.to_str().unwrap_or(s);
        Ok(if real == s {
            format!("(subpath \"{s}\")")
        } else {
            format!("(subpath \"{s}\") (subpath \"{real}\")")
        })
    }
    let mut out = String::from("(version 1)\n(allow default)\n(deny file-write*)\n");
    if !p.network {
        out.push_str("(deny network*)\n");
    }
    out.push_str("(allow file-write*\n  (literal \"/dev/null\") (literal \"/dev/tty\") (subpath \"/dev/fd\")\n");
    out.push_str(&format!("  {}\n", lit(p.root)?));
    if let Some(s) = p.scratch {
        out.push_str(&format!("  {}\n", lit(s)?));
    }
    for w in p.writable {
        out.push_str(&format!("  {}\n", lit(w)?));
    }
    out.push_str(")\n");
    let mut denied: Vec<PathBuf> = PROTECTED_IN_PROJECT
        .iter()
        .map(|n| p.root.join(n))
        .collect();
    if let Some(home) = p.home {
        denied.extend(HIDDEN_IN_HOME.iter().map(|h| home.join(h)));
    }
    denied.push(p.lumo_home.to_path_buf());
    for d in denied {
        if p.root.starts_with(&d) || p.cwd.starts_with(&d) {
            continue;
        }
        let protected_in_project = d.starts_with(p.root);
        let rule = if protected_in_project {
            "file-write*"
        } else {
            "file*"
        };
        out.push_str(&format!("(deny {rule} {})\n", lit(&d)?));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan<'a>(root: &'a Path, scratch: &'a Path, home: &'a Path, network: bool) -> Plan<'a> {
        Plan {
            root,
            cwd: root,
            scratch: Some(scratch),
            home: Some(home),
            lumo_home: Path::new("/nonexistent/.lumo"),
            network,
            writable: &[],
        }
    }

    fn text(args: &[OsString]) -> Vec<String> {
        args.iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn hooks_mcp_extensions_and_mods_are_in_only_when_named() {
        let home = tempfile::tempdir().unwrap();
        assert!(settings_in(home.path()).also.is_empty());
        set_part_in(home.path(), Part::Hooks, true).unwrap();
        set_part_in(home.path(), Part::Mcp, true).unwrap();
        set_part_in(home.path(), Part::Hooks, true).unwrap();
        assert_eq!(settings_in(home.path()).also, vec![Part::Hooks, Part::Mcp]);
        set_part_in(home.path(), Part::Hooks, false).unwrap();
        assert_eq!(settings_in(home.path()).also, vec![Part::Mcp]);
        std::fs::write(
            home.path().join("config.json"),
            r#"{"sandbox":{"enabled":true,"also":["Extensions","mods","nonsense",7]}}"#,
        )
        .unwrap();
        assert_eq!(
            settings_in(home.path()).also,
            vec![Part::Extensions, Part::Mods]
        );
        assert_eq!(Part::parse("mcp-servers"), Some(Part::Mcp));
        assert_eq!(Part::parse("shell"), None);
    }

    #[test]
    fn it_is_off_unless_the_user_config_turns_it_on() {
        let home = tempfile::tempdir().unwrap();
        assert!(!settings_in(home.path()).enabled);
        std::fs::write(home.path().join("config.json"), "{ broken").unwrap();
        assert!(!settings_in(home.path()).enabled);
        assert!(
            set_in(home.path(), Some(true), None).is_err(),
            "never overwrites a broken config"
        );
        std::fs::remove_file(home.path().join("config.json")).unwrap();
        set_in(home.path(), Some(true), None).unwrap();
        let s = settings_in(home.path());
        assert!(
            s.enabled && s.network == Network::Off,
            "the network stays off"
        );
        set_in(home.path(), None, Some(Network::On)).unwrap();
        assert_eq!(
            settings_in(home.path()),
            Settings {
                enabled: true,
                network: Network::On,
                also: vec![],
                writable: vec![]
            }
        );
        std::fs::write(
            home.path().join("config.json"),
            r#"{"model":"m","sandbox":{"enabled":true,"writable":["/data/cache","~/x"]}}"#,
        )
        .unwrap();
        let s = settings_in(home.path());
        assert_eq!(s.writable[0], PathBuf::from("/data/cache"));
        assert!(
            s.writable[1].ends_with("x") && s.writable[1].is_absolute()
                || dirs::home_dir().is_none()
        );
        set_in(home.path(), Some(false), None).unwrap();
        let kept = std::fs::read_to_string(home.path().join("config.json")).unwrap();
        assert!(kept.contains("\"model\""), "other settings stay: {kept}");
        std::fs::write(home.path().join("config.json"), r#"{"sandbox":true}"#).unwrap();
        assert!(settings_in(home.path()).enabled, "a bare true works");
        set_in(home.path(), None, Some(Network::On)).unwrap();
        assert!(
            settings_in(home.path()).enabled,
            "and becomes the object form"
        );
    }

    #[test]
    fn the_network_can_be_a_list_of_hosts_and_a_bad_entry_is_dropped() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join("config.json"),
            r#"{"sandbox":{"enabled":true,"network":["GitHub.com","*.crates.io","127.0.0.1","http://x.com",7,"localhost"]}}"#,
        )
        .unwrap();
        assert_eq!(
            settings_in(home.path()).network,
            Network::Hosts(vec!["github.com".into(), "*.crates.io".into()])
        );
        edit_hosts_in(home.path(), "docs.rs", true).unwrap();
        edit_hosts_in(home.path(), "github.com", false).unwrap();
        assert_eq!(
            settings_in(home.path()).network,
            Network::Hosts(vec!["*.crates.io".into(), "docs.rs".into()])
        );
        assert!(edit_hosts_in(home.path(), "nowhere.org", false).is_err());
        assert!(edit_hosts_in(home.path(), "10.0.0.1", true).is_err());
        assert!(edit_hosts_in(home.path(), "a b.com", true).is_err());
        // Taking the last away leaves a list that allows nothing, not the whole network.
        edit_hosts_in(home.path(), "docs.rs", false).unwrap();
        edit_hosts_in(home.path(), "*.crates.io", false).unwrap();
        assert_eq!(settings_in(home.path()).network, Network::Hosts(vec![]));
        // Adding from "off" starts a list of one.
        set_in(home.path(), None, Some(Network::Off)).unwrap();
        edit_hosts_in(home.path(), "github.com", true).unwrap();
        assert_eq!(
            settings_in(home.path()).network,
            Network::Hosts(vec!["github.com".into()])
        );
        set_in(home.path(), None, Some(Network::On)).unwrap();
        assert_eq!(settings_in(home.path()).network, Network::On);
    }

    #[cfg(unix)]
    #[test]
    fn bwrap_gets_a_read_only_disk_no_network_and_a_writable_project_with_protected_corners() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join(".git")).unwrap();
        std::fs::write(root.path().join(".mcp.json"), "{}").unwrap();
        let scratch = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        std::fs::create_dir(home.path().join(".ssh")).unwrap();
        std::fs::write(home.path().join(".netrc"), "x").unwrap();
        let a = text(&bwrap_args(&plan(
            root.path(),
            scratch.path(),
            home.path(),
            false,
        )));
        let has = |seq: &[&str]| a.windows(seq.len()).any(|w| w == seq);
        let r = root.path().to_str().unwrap();
        assert!(has(&["--ro-bind", "/", "/"]));
        assert!(has(&["--unshare-net"]));
        assert!(has(&["--bind", r, r]));
        assert!(has(&[
            "--bind",
            scratch.path().to_str().unwrap(),
            scratch.path().to_str().unwrap()
        ]));
        let git = format!("{r}/.git");
        assert!(has(&["--ro-bind", &git, &git]), "{a:?}");
        let mcp = format!("{r}/.mcp.json");
        assert!(has(&["--ro-bind", &mcp, &mcp]));
        assert!(!a.iter().any(|x| x.ends_with("/.owl")), "only what exists");
        let ssh = home.path().join(".ssh");
        assert!(has(&["--tmpfs", ssh.to_str().unwrap()]));
        let netrc = home.path().join(".netrc");
        assert!(has(&["--ro-bind", "/dev/null", netrc.to_str().unwrap()]));
        assert_eq!(a.last().map(String::as_str), Some("--"));
        // The project bind comes before the read-only corners, or they would be covered.
        let bind = a.iter().position(|x| x == "--bind").unwrap();
        let ro = a.iter().position(|x| *x == git).unwrap();
        assert!(bind < ro);

        let net = text(&bwrap_args(&plan(
            root.path(),
            scratch.path(),
            home.path(),
            true,
        )));
        assert!(!net.iter().any(|x| x == "--unshare-net"));
    }

    #[test]
    fn a_project_inside_a_hidden_folder_is_not_hidden() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join(".aws").join("proj");
        std::fs::create_dir_all(&root).unwrap();
        let scratch = tempfile::tempdir().unwrap();
        let a = text(&bwrap_args(&plan(
            &root,
            scratch.path(),
            home.path(),
            false,
        )));
        assert!(!a.iter().any(|x| x.ends_with("/.aws")), "{a:?}");
    }

    #[cfg(unix)]
    #[test]
    fn the_seatbelt_profile_denies_writes_and_network_and_allows_the_project() {
        let root = tempfile::tempdir().unwrap();
        let scratch = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let p = seatbelt_profile(&plan(root.path(), scratch.path(), home.path(), false)).unwrap();
        assert!(p.contains("(deny file-write*)\n"));
        assert!(p.contains("(deny network*)"));
        assert!(p.contains(root.path().to_str().unwrap()));
        assert!(p.contains(&format!(
            "(deny file-write* (subpath \"{}",
            root.path().join(".git").display()
        )));
        assert!(p.contains(&format!(
            "(deny file* (subpath \"{}",
            home.path().join(".ssh").display()
        )));
        let open = seatbelt_profile(&plan(root.path(), scratch.path(), home.path(), true)).unwrap();
        assert!(!open.contains("(deny network*)"));
        let bad = Path::new("/tmp/a\"b");
        assert!(seatbelt_profile(&plan(bad, scratch.path(), home.path(), false)).is_err());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_command_cannot_write_outside_the_project_or_reach_the_network_but_can_work_inside() {
        if available().is_err() {
            eprintln!("skipped: no working bubblewrap here");
            return;
        }
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join(".git")).unwrap();
        let outside = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let scratch = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let p = plan(root.path(), scratch.path(), home.path(), false);
        let script = format!(
            "echo ok > inside.txt; echo hi > {out}/leak.txt 2>/dev/null && echo LEAKED; \
             echo x > .git/planted 2>/dev/null && echo PLANTED; \
             (exec 3<>/dev/tcp/127.0.0.1/9) 2>/dev/null && echo NET; echo done",
            out = outside.path().display()
        );
        let mut args = bwrap_args(&p);
        args.extend(["bash".into(), "-c".into(), script.into()]);
        let o = tokio::process::Command::new("bwrap")
            .args(args)
            .output()
            .await
            .unwrap();
        let out = String::from_utf8_lossy(&o.stdout);
        assert!(
            out.contains("done"),
            "{out} {}",
            String::from_utf8_lossy(&o.stderr)
        );
        assert!(
            !out.contains("LEAKED") && !out.contains("PLANTED") && !out.contains("NET"),
            "{out}"
        );
        assert!(root.path().join("inside.txt").exists());
        assert!(!outside.path().join("leak.txt").exists());
        assert!(!root.path().join(".git/planted").exists());
    }
}
