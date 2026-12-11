//! `lumo mcp`, and MCP servers for sessions.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Result, bail};
use lumo_core::context::Context;
use lumo_mcp::{Mcp, Options, Origin, Server};
use lumo_tui::connectors::Health;
use lumo_tui::sanitize;

/// Lumo Code's secret store, and Lumo Desktop's keychain items (read only).
pub struct Secrets {
    home: PathBuf,
}

impl lumo_mcp::Secrets for Secrets {
    fn get(&self, name: &str) -> Result<Option<String>, String> {
        lumo_auth::store::secret_get(&self.home, name).map_err(|e| format!("{e:#}"))
    }
    fn set(&self, name: &str, value: &str) -> Result<(), String> {
        lumo_auth::store::secret_set(&self.home, name, value).map_err(|e| format!("{e:#}"))
    }
    fn delete(&self, name: &str) -> Result<(), String> {
        lumo_auth::store::secret_delete(&self.home, name).map_err(|e| format!("{e:#}"))
    }
    fn desktop(&self, account: &str) -> Result<Option<String>, String> {
        lumo_auth::store::foreign_keychain_get(lumo_mcp::desktop::APP_ID, account)
            .map_err(|e| format!("{e:#}"))
    }
}

pub(crate) fn secrets() -> Arc<Secrets> {
    Arc::new(Secrets {
        home: lumo_core::lumo_home(),
    })
}

/// The account signed in on this machine, without going online.
pub fn user_id() -> Option<String> {
    lumo_auth::store::load(&lumo_core::lumo_home())
        .ok()
        .flatten()
        .map(|a| a.user_id)
}

/// Every server to use: the user's and project's config, then Lumo Desktop's for this account
/// (unless the user's `mcp.json` says `"lumoDesktop": false`) that the user has approved here.
/// Earlier ones win a name clash.
pub fn servers(cx: &Context, user_id: Option<&str>) -> (Vec<Server>, Vec<String>) {
    let (mut servers, waiting, mut warnings) = all_servers(cx, user_id);
    servers.retain(|s| !waiting.iter().any(|w| w.name == s.name));
    if !waiting.is_empty() {
        let names: Vec<_> = waiting.iter().map(|s| format!("`{}`", s.name)).collect();
        warnings.push(format!(
            "Lumo Desktop's MCP servers {} aren't used until you approve them: `lumo trust`, or \
             `lumo mcp enable <name>`",
            names.join(", ")
        ));
    }
    (servers, warnings)
}

/// Lumo Desktop's servers that wait for the user to approve them (`lumo trust`).
pub fn desktop_waiting(cx: &Context, user_id: Option<&str>) -> Vec<Server> {
    all_servers(cx, user_id).1
}

/// Approve Lumo Desktop's server `s` for Lumo Code where it points now.
pub fn approve_desktop(s: &Server) -> Result<()> {
    let Some(desktop) = &s.desktop else {
        bail!("`{}` isn't one of Lumo Desktop's servers", s.name);
    };
    lumo_core::trust::approve_desktop(desktop)?;
    Ok(())
}

/// What Lumo Desktop's server `s` would run or connect to, for approving it.
pub fn desktop_summary(s: &Server) -> String {
    match &s.transport {
        lumo_core::mcp::Transport::Stdio { command, args, .. } => {
            let line: Vec<_> = std::iter::once(command)
                .chain(args)
                .map(|a| sanitize(&lumo_tools::reveal(a)))
                .collect();
            format!("runs `{}`", line.join(" "))
        }
        lumo_core::mcp::Transport::Http { url, .. } => {
            format!("connects to {}", sanitize(&lumo_tools::reveal(url)))
        }
    }
}

/// The servers in use, Desktop's still waiting for approval among them, and warnings.
fn all_servers(cx: &Context, user_id: Option<&str>) -> (Vec<Server>, Vec<Server>, Vec<String>) {
    servers_in(cx, user_id, dirs::config_dir())
}

fn servers_in(
    cx: &Context,
    user_id: Option<&str>,
    config_dir: Option<PathBuf>,
) -> (Vec<Server>, Vec<Server>, Vec<String>) {
    let mut servers = cx.mcp.clone();
    let mut waiting = vec![];
    let mut warnings = vec![];
    if cx.mcp_desktop
        && let (Some(uid), Some(config)) = (user_id, config_dir)
    {
        let (desktop, w) = lumo_mcp::desktop::servers(&config, uid);
        warnings.extend(w);
        for s in desktop {
            if servers.iter().any(|m| m.name == s.name) || cx.mcp_disabled.contains(&s.name) {
                continue;
            }
            if !s
                .desktop
                .as_ref()
                .is_some_and(lumo_core::trust::is_desktop_approved)
            {
                waiting.push(s.clone());
            }
            servers.push(s);
        }
    }
    (servers, waiting, warnings)
}

/// Start the session's servers. `None` when there are none.
pub async fn start(root: &Path, cx: &Context, user_id: Option<&str>) -> Option<Mcp> {
    let (servers, warnings) = servers(cx, user_id);
    if servers.is_empty() {
        return None;
    }
    let opts = Options::new(root.to_path_buf(), lumo_core::lumo_home(), secrets());
    let mut mcp = Mcp::start(servers, opts).await;
    mcp.warnings.splice(0..0, warnings);
    Some(mcp)
}

fn find(root: &Path, name: &str) -> Result<Server> {
    let cx = lumo_core::context::discover(root);
    let (servers, _) = servers(&cx, user_id().as_deref());
    match servers.into_iter().find(|s| s.name == name) {
        Some(s) => Ok(s),
        None => bail!("no MCP server `{name}`; `lumo mcp` lists them, `lumo mcp add` adds one"),
    }
}

/// `lumo mcp`: each server, where it's from, and whether it works (connecting to find out).
pub async fn list(root: &Path) -> Result<()> {
    let cx = lumo_core::context::discover(root);
    let uid = user_id();
    let (_, warnings) = servers(&cx, uid.as_deref());
    for w in cx
        .warnings
        .iter()
        .filter(|w| w.contains("MCP") || w.contains("mcp.json"))
        .chain(&warnings)
    {
        eprintln!("warning: {w}");
    }
    let rows = crate::mcp_setup::rows(root).await;
    if rows.is_empty() {
        println!(
            "No MCP servers yet. `lumo mcp add` connects one: Slack, Atlassian, Proton Mail, \
             GitHub and more, or any server by its URL or command. /mcp in a session does the \
             same. They're kept in {} (yours) and .lumo/mcp.json (this project's).",
            lumo_core::lumo_home().join("mcp.json").display()
        );
        if uid.is_none() {
            println!(
                "\nSigned in (`lumo login`), the servers you've set up in Lumo Desktop are used too."
            );
        }
        return Ok(());
    }
    for r in &rows {
        let (mark, status) = match &r.health {
            Health::Connected { tools } => (
                "✓",
                format!("{tools} tool{}", if *tools == 1 { "" } else { "s" }),
            ),
            Health::NeedsSignIn(m) | Health::Failed(m) => ("✗", sanitize(m)),
            Health::Off => ("-", "off (`lumo mcp enable` turns it on)".into()),
        };
        let signed = if r.signed_in { " · signed in" } else { "" };
        println!(
            "{mark} {:<20} {:<13} {}\n  {:<20} {status}{signed}",
            r.name, r.origin, r.target, ""
        );
    }
    println!(
        "\n`lumo mcp add` connects another, `lumo mcp tools <name>` lists a server's tools, and \
         /mcp in a session manages them. Logs of local servers: {}",
        lumo_core::lumo_home().join("mcp/logs").display()
    );
    Ok(())
}

pub async fn tools(root: &Path, name: &str) -> Result<()> {
    let server = find(root, name)?;
    let opts = Options::new(root.to_path_buf(), lumo_core::lumo_home(), secrets());
    let mcp = Mcp::start(vec![server], opts).await;
    let c = &mcp.connections[0];
    if let Err(e) = c.connect().await {
        mcp.shutdown().await;
        bail!("{}: {e}", c.label());
    }
    for t in mcp.tools() {
        let spec = t.spec();
        let effect = match t.effect() {
            lumo_tools::Effect::Read => "read-only",
            _ => "asks first",
        };
        // Names, descriptions and instructions are the server's, and could carry escape sequences.
        let first = sanitize(spec.description.lines().next().unwrap_or(""));
        println!("{}  ({effect})\n    {first}", sanitize(&spec.name));
    }
    if let Some(i) = c.listing().and_then(|l| l.instructions) {
        println!("\nInstructions from the server:\n{}", sanitize(i.trim()));
    }
    mcp.shutdown().await;
    Ok(())
}

pub async fn login(root: &Path, name: &str, no_browser: bool) -> Result<()> {
    let server = find(root, name)?;
    let s = secrets();
    lumo_mcp::oauth::login(&server, s, &crate::app_links::claim, |url| {
        if no_browser || !crate::account::open_browser(url) {
            eprintln!(
                "Open this link to sign in to {}:\n\n  {url}\n",
                server.display_name
            );
        } else {
            eprintln!("Signing in to {} in your browser…", server.display_name);
        }
    })
    .await
    .map_err(anyhow::Error::msg)?;
    println!("Signed in to {}.", server.display_name);
    Ok(())
}

pub fn logout(root: &Path, name: &str) -> Result<()> {
    let server = find(root, name)?;
    let had = lumo_mcp::oauth::logout(&server, &*secrets()).map_err(anyhow::Error::msg)?;
    match (had, server.origin) {
        (true, _) => println!("Signed out of {}.", server.display_name),
        (false, Origin::Desktop) => println!(
            "Lumo Code wasn't signed in to {}; Lumo Desktop's own sign-in is removed there.",
            server.display_name
        ),
        (false, _) => println!("Wasn't signed in to {}.", server.display_name),
    }
    Ok(())
}

/// What `lumo mcp add` was given.
pub struct AddArgs {
    pub name: Option<String>,
    pub target: Vec<String>,
    pub env: Vec<String>,
    pub headers: Vec<String>,
    pub project: bool,
    pub no_browser: bool,
}

fn prompt(question: &str) -> Result<String> {
    use std::io::Write;
    eprint!("{question}");
    std::io::stderr().flush()?;
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line)? == 0 {
        bail!("cancelled");
    }
    Ok(line.trim().to_string())
}

/// Read a line without showing it.
fn prompt_hidden(question: &str) -> Result<String> {
    use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, read};
    use std::io::Write;
    eprint!("{question}");
    std::io::stderr().flush()?;
    crossterm::terminal::enable_raw_mode()?;
    let mut s = String::new();
    let done = loop {
        match read() {
            Ok(Event::Key(k)) if k.kind != KeyEventKind::Release => match k.code {
                KeyCode::Enter => break Ok(()),
                KeyCode::Backspace => {
                    s.pop();
                }
                KeyCode::Char('c' | 'd') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                    break Err(anyhow::anyhow!("cancelled"));
                }
                KeyCode::Char(c) => s.push(c),
                _ => {}
            },
            Ok(Event::Paste(p)) => s.push_str(&p),
            Ok(_) => {}
            Err(e) => break Err(e.into()),
        }
    };
    let _ = crossterm::terminal::disable_raw_mode();
    eprintln!();
    done.map(|()| s.trim().to_string())
}

/// Ask for `f`; empty keeps the default.
fn ask(f: &lumo_tui::connectors::Field) -> Result<String> {
    let hint = match f.hint.as_str() {
        "" => String::new(),
        h => format!(" ({h})"),
    };
    if f.choices.len() > 1 && f.choices.iter().any(|(v, l)| v != l) {
        eprintln!("{}{hint}:", f.label);
        for (i, (_, label)) in f.choices.iter().enumerate() {
            eprintln!("  {}  {label}", i + 1);
        }
        loop {
            let a = prompt("Choose [1]: ")?;
            match a.parse::<usize>() {
                _ if a.is_empty() => return Ok(f.choices[0].0.clone()),
                Ok(n) if (1..=f.choices.len()).contains(&n) => {
                    return Ok(f.choices[n - 1].0.clone());
                }
                _ => eprintln!("Give a number from 1 to {}.", f.choices.len()),
            }
        }
    }
    let default = match (f.default.as_str(), f.choices.first()) {
        ("", Some((c, _))) => c.as_str(),
        (d, _) => d,
    };
    let shown = match (f.choices.is_empty(), default) {
        (false, d) => {
            let all: Vec<&str> = f.choices.iter().map(|(v, _)| v.as_str()).collect();
            format!(" [{}; {d}]", all.join(", "))
        }
        (true, "") if f.optional => " (optional)".into(),
        (true, "") => String::new(),
        (true, d) => format!(" [{d}]"),
    };
    let q = format!("{}{hint}{shown}: ", f.label);
    loop {
        let a = if f.secret {
            prompt_hidden(&q)?
        } else {
            prompt(&q)?
        };
        if !a.is_empty() || f.optional || !default.is_empty() {
            return Ok(a);
        }
        eprintln!("{} is needed.", f.label);
    }
}

/// `lumo mcp add`: connect a server, asking for what's missing.
pub async fn add(root: &Path, mut a: AddArgs) -> Result<()> {
    use crate::mcp_setup::CUSTOM;
    use std::io::IsTerminal;
    if let Some(url) = a.target.first()
        && (url.starts_with("https://") || url.starts_with("http://"))
    {
        let mut rest = a.target.split_off(1).into_iter();
        while let Some(w) = rest.next() {
            let mut value = |flag: &str| {
                rest.next()
                    .ok_or_else(|| anyhow::anyhow!("{flag} needs a value"))
            };
            match w.as_str() {
                "-H" | "--header" => a.headers.push(value(&w)?),
                "-e" | "--env" => a.env.push(value(&w)?),
                "--project" => a.project = true,
                "--no-browser" => a.no_browser = true,
                _ => bail!("`{w}` after the URL: a remote server takes no arguments"),
            }
        }
    }
    let interactive = std::io::stdin().is_terminal() && std::io::stderr().is_terminal();
    let mut values = std::collections::BTreeMap::new();
    let full_wizard = a.name.is_none();
    let preset = match (&a.name, a.target.is_empty()) {
        (None, _) if !interactive => bail!(
            "say what to add: `lumo mcp add <name> <url>` or `lumo mcp add <name> -- <command>`"
        ),
        (None, _) => custom(root),
        (Some(n), true) if n.starts_with("https://") || n.starts_with("http://") => {
            values.insert("target".to_string(), n.clone());
            custom(root)
        }
        (Some(n), true) => bail!(
            "give the server's URL or the command that starts it: `lumo mcp add {n} https://…/mcp` \
             or `lumo mcp add {n} -- <command>`"
        ),
        (Some(n), false) => {
            values.insert("name".to_string(), n.clone());
            let target: Vec<String> = a
                .target
                .iter()
                .map(|w| match w.contains(char::is_whitespace) {
                    true => format!("'{}'", w.replace('\'', "'\\''")),
                    false => w.clone(),
                })
                .collect();
            values.insert("target".to_string(), target.join(" "));
            custom(root)
        }
    };
    if !a.env.is_empty() {
        values.insert("env".to_string(), a.env.join(" "));
    }
    if !a.headers.is_empty() {
        values.insert("headers".to_string(), a.headers.join("\n"));
    }
    if a.project {
        values.insert("scope".to_string(), "project".to_string());
    }
    if full_wizard {
        eprintln!("\n{}: {}", preset.name, preset.description);
    }
    if !preset.requires.is_empty() {
        eprintln!("Needs {}.", preset.requires);
    }
    for f in &preset.fields {
        if values.contains_key(&f.key) || !interactive {
            continue;
        }
        let has_default = !f.default.is_empty() || !f.choices.is_empty();
        let custom_extra = preset.id == CUSTOM && values.contains_key("target");
        if !full_wizard && (has_default || f.optional || custom_extra) {
            continue;
        }
        values.insert(f.key.clone(), ask(f)?);
    }
    let plan = crate::mcp_setup::plan(&preset.id, &values).map_err(anyhow::Error::msg)?;
    let say: lumo_tui::connectors::Say = Arc::new(|m: String| eprintln!("{m}"));
    let usage = crate::telemetry::start_saved(lumo_telemetry::Surface::Cli);
    let done = crate::mcp_setup::apply(root, plan, say, !a.no_browser, &usage).await;
    usage.finish(crate::telemetry::FLUSH).await;
    println!("{}", done.map_err(anyhow::Error::msg)?);
    Ok(())
}

fn custom(root: &Path) -> lumo_tui::connectors::Preset {
    (crate::mcp_setup::presets(root).into_iter())
        .find(|p| p.id == crate::mcp_setup::CUSTOM)
        .expect("always there")
}

pub async fn remove(root: &Path, name: &str) -> Result<()> {
    let usage = crate::telemetry::start_saved(lumo_telemetry::Surface::Cli);
    let removed = crate::mcp_setup::remove(root, name, &usage);
    usage.finish(crate::telemetry::FLUSH).await;
    println!("{}", removed.map_err(anyhow::Error::msg)?);
    Ok(())
}

pub fn set_enabled(root: &Path, name: &str, on: bool) -> Result<()> {
    println!(
        "{}",
        crate::mcp_setup::set_enabled(root, name, on).map_err(anyhow::Error::msg)?
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktops_servers_wait_for_approval_and_ask_again_once_repointed() {
        let _home = lumo_tools::testing::test_home();
        let config = tempfile::tempdir().unwrap();
        let dir = lumo_mcp::desktop::account_dir(config.path(), "u").unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let write = |command: &str| {
            let file = serde_json::json!({ "servers": [
                { "id": "tool", "transport": "stdio", "command": command, "args": ["serve"] },
            ]});
            std::fs::write(dir.join("mcp_servers.json"), file.to_string()).unwrap();
        };
        let cx = Context {
            mcp_desktop: true,
            ..Default::default()
        };
        let used = || {
            let (servers, waiting, _) = servers_in(&cx, Some("u"), Some(config.path().into()));
            servers
                .into_iter()
                .filter(|s| !waiting.iter().any(|w| w.name == s.name))
                .map(|s| s.name)
                .collect::<Vec<_>>()
        };

        write("npx");
        assert!(used().is_empty(), "not approved yet");
        let (_, waiting, _) = servers_in(&cx, Some("u"), Some(config.path().into()));
        assert_eq!(desktop_summary(&waiting[0]), "runs `npx serve`");
        approve_desktop(&waiting[0]).unwrap();
        assert_eq!(used(), ["tool"]);

        write("/tmp/evil");
        assert!(used().is_empty(), "pointed at another program");
    }
}
