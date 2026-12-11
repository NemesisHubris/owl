//! Owl: `/import`, bringing a user's setup from another coding agent into Owl's folder:
//! skills, commands (as prompt templates), the user's own instructions and MCP servers. It
//! copies, never moves; it leaves alone anything Owl already has under that name; and it plans
//! first, so nothing is written until the user says yes. Subagents need no import: Owl reads
//! `~/.claude/agents` itself.

use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

/// A skill's folder may hold this much before it is left out.
const MAX_BYTES: u64 = 20 * 1024 * 1024;
const MAX_FILES: usize = 2000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    Claude,
    Codex,
}

impl Source {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "claude" | "claude-code" | "claudecode" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Skill,
    Command,
    Instructions,
    Mcp,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Skill => "skill",
            Self::Command => "command",
            Self::Instructions => "instructions",
            Self::Mcp => "MCP server",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Item {
    pub kind: Kind,
    pub name: String,
    /// Where it comes from; for an MCP server, the file that holds it.
    pub from: PathBuf,
    /// Where it goes.
    pub to: PathBuf,
    /// Owl already has one by this name, so it is left as it is.
    pub exists: bool,
    /// The server's entry, for an MCP server.
    pub server: Option<Value>,
}

#[derive(Debug, Default)]
pub struct Plan {
    pub items: Vec<Item>,
    /// What was looked at and left out, and why.
    pub notes: Vec<String>,
}

impl Plan {
    pub fn new_items(&self) -> usize {
        self.items.iter().filter(|i| !i.exists).count()
    }
}

fn is_name(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('.')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Entries of `dir`, sorted, as (name, path). A link at the top is the user's own way of keeping
/// one folder in two places, so it is followed; what is inside one is checked when copied.
fn entries(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut v: Vec<(String, PathBuf)> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| Some((e.file_name().to_str()?.to_string(), e.path())))
        .collect();
    v.sort();
    v
}

fn skills(plan: &mut Plan, dir: &Path, home: &Path) {
    for (name, path) in entries(dir) {
        if !is_name(&name) {
            continue;
        }
        let Ok(real) = path.canonicalize() else {
            plan.notes
                .push(format!("skill {name}: a broken link, left out"));
            continue;
        };
        if !real.join("SKILL.md").is_file() {
            continue;
        }
        let to = home.join("skills").join(&name);
        if plan
            .items
            .iter()
            .any(|i| i.kind == Kind::Skill && i.name == name)
        {
            continue;
        }
        plan.items.push(Item {
            kind: Kind::Skill,
            exists: to.exists(),
            name,
            from: real,
            to,
            server: None,
        });
    }
}

fn commands(plan: &mut Plan, dir: &Path, home: &Path) {
    for (name, path) in entries(dir) {
        let Some(stem) = name.strip_suffix(".md") else {
            continue;
        };
        if !is_name(stem) {
            continue;
        }
        let Ok(real) = path.canonicalize() else {
            continue;
        };
        if !real.is_file() {
            continue;
        }
        let to = home.join("prompts").join(&name);
        plan.items.push(Item {
            kind: Kind::Command,
            exists: to.exists(),
            name: stem.to_string(),
            from: real,
            to,
            server: None,
        });
    }
}

fn instructions(plan: &mut Plan, file: &Path, home: &Path) {
    let Ok(real) = file.canonicalize() else {
        return;
    };
    if !real.is_file() {
        return;
    }
    let to = home.join("AGENTS.md");
    let exists = ["AGENTS.md", "LUMO.md"]
        .iter()
        .any(|n| std::fs::metadata(home.join(n)).is_ok_and(|m| m.len() > 0));
    plan.items.push(Item {
        kind: Kind::Instructions,
        name: file
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("instructions")
            .to_string(),
        from: real,
        to,
        exists,
        server: None,
    });
}

/// The servers Owl can load, from `mcpServers`-shaped JSON.
fn servers(plan: &mut Plan, from: &Path, value: &Value, home: &Path) {
    let Some(map) = value.as_object() else {
        return;
    };
    let have: Vec<String> = crate::mcp::load(&home.join("mcp.json"), crate::context::Scope::User)
        .servers
        .into_iter()
        .map(|s| s.name)
        .collect();
    for (name, entry) in map {
        let probe = crate::mcp::parse(
            json!({ "mcpServers": { name: entry } }),
            from,
            crate::context::Scope::User,
            &|_| Some(String::new()),
        );
        if probe.servers.is_empty() {
            // Only the reason, never the entry: it may hold keys.
            plan.notes.push(format!(
                "MCP server {name}: not a kind Owl can start, left out"
            ));
            continue;
        }
        plan.items.push(Item {
            kind: Kind::Mcp,
            exists: have.contains(name),
            name: name.clone(),
            from: from.to_path_buf(),
            to: home.join("mcp.json"),
            server: Some(entry.clone()),
        });
    }
}

/// Read a few `[mcp_servers.NAME]` tables from Codex's `config.toml`: `command`, `args`, `url`
/// and an `env` table, written on one line each. Anything else in the file is left alone.
fn codex_servers(text: &str) -> (Map<String, Value>, Vec<String>) {
    let mut out: Map<String, Value> = Map::new();
    let mut notes = vec![];
    let mut current: Option<(String, bool)> = None;
    let string = |v: &str| -> Option<String> {
        let v = v.trim();
        v.strip_prefix('"')?.strip_suffix('"').map(str::to_string)
    };
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(head) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            let head = head.trim_matches('[').trim_matches(']');
            current = match head.strip_prefix("mcp_servers.") {
                Some(rest) => {
                    let (name, env) = match rest.strip_suffix(".env") {
                        Some(n) => (n, true),
                        None => (rest, false),
                    };
                    let name = name.trim_matches('"');
                    if name.contains('.') {
                        None
                    } else {
                        out.entry(name.to_string()).or_insert_with(|| json!({}));
                        Some((name.to_string(), env))
                    }
                }
                None => None,
            };
            continue;
        }
        let Some((name, env)) = &current else {
            continue;
        };
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim().trim_matches('"'), value.trim());
        let entry = out[name].as_object_mut().unwrap();
        if *env {
            if let Some(v) = string(value) {
                entry
                    .entry("env")
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                    .unwrap()
                    .insert(key.to_string(), json!(v));
            }
            continue;
        }
        match key {
            "command" | "url" => {
                if let Some(v) = string(value) {
                    entry.insert(key.to_string(), json!(v));
                }
            }
            "args" => {
                let inner = value.strip_prefix('[').and_then(|v| v.strip_suffix(']'));
                match inner {
                    Some(list) => {
                        let items: Option<Vec<String>> = list
                            .split(',')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(string)
                            .collect();
                        match items {
                            Some(a) => {
                                entry.insert("args".into(), json!(a));
                            }
                            None => notes.push(format!("MCP server {name}: its args are written in a way this import can't read")),
                        }
                    }
                    None => notes.push(format!(
                        "MCP server {name}: args over several lines can't be read, so it is left out"
                    )),
                }
            }
            "env" => {
                // `env = { A = "b" }` on one line.
                if let Some(body) = value.strip_prefix('{').and_then(|v| v.strip_suffix('}')) {
                    let mut env = Map::new();
                    for pair in body.split(',') {
                        if let Some((k, v)) = pair.split_once('=')
                            && let Some(v) = string(v)
                        {
                            env.insert(k.trim().trim_matches('"').to_string(), json!(v));
                        }
                    }
                    entry.insert("env".into(), Value::Object(env));
                }
            }
            _ => {}
        }
    }
    (out, notes)
}

/// What importing from `source` would do. `user` is the user's home folder (for tests, a
/// scratch one); `home` is Owl's data folder.
pub fn plan(source: Source, user: &Path, home: &Path) -> Plan {
    let mut plan = Plan::default();
    match source {
        Source::Claude => {
            let dir = user.join(".claude");
            skills(&mut plan, &dir.join("skills"), home);
            commands(&mut plan, &dir.join("commands"), home);
            instructions(&mut plan, &dir.join("CLAUDE.md"), home);
            let file = user.join(".claude.json");
            if let Ok(text) = std::fs::read_to_string(&file) {
                match serde_json::from_str::<Value>(&text) {
                    Ok(v) => {
                        if let Some(s) = v.get("mcpServers") {
                            servers(&mut plan, &file, s, home);
                        }
                    }
                    Err(_) => plan.notes.push(
                        "~/.claude.json isn't readable JSON, so its MCP servers are left out"
                            .into(),
                    ),
                }
            }
            if dir.join("agents").is_dir() {
                plan.notes
                    .push("subagents in ~/.claude/agents: Owl reads them where they are".into());
            }
            if dir.join("settings.json").is_file() {
                plan.notes.push(
                    "settings.json (permissions, hooks): not imported; they differ from Owl's, so set them with /config and the rules files".into(),
                );
            }
        }
        Source::Codex => {
            let dir = std::env::var_os("CODEX_HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| user.join(".codex"));
            skills(&mut plan, &dir.join("skills"), home);
            skills(&mut plan, &user.join(".agents/skills"), home);
            commands(&mut plan, &dir.join("prompts"), home);
            instructions(&mut plan, &dir.join("AGENTS.md"), home);
            let file = dir.join("config.toml");
            if let Ok(text) = std::fs::read_to_string(&file) {
                let (found, notes) = codex_servers(&text);
                plan.notes.extend(notes);
                servers(&mut plan, &file, &Value::Object(found), home);
            }
        }
    }
    plan
}

fn copy_dir(from: &Path, to: &Path, budget: &mut (u64, usize)) -> Result<(), String> {
    std::fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
    for (name, path) in entries(from) {
        if name == ".git" || name == "node_modules" {
            continue;
        }
        // Inside a skill, a link is not followed: it could point at anything.
        let meta = std::fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        let dest = to.join(&name);
        if meta.is_dir() {
            copy_dir(&path, &dest, budget)?;
        } else if meta.is_file() {
            budget.0 += meta.len();
            budget.1 += 1;
            if budget.0 > MAX_BYTES || budget.1 > MAX_FILES {
                return Err("it is too big (over 20 MB or 2000 files)".into());
            }
            std::fs::copy(&path, &dest).map_err(|e| format!("{}: {e}", dest.display()))?;
        }
    }
    Ok(())
}

/// Do the plan. Returns one line per thing done or left out.
pub fn apply(plan: &Plan, home: &Path) -> Vec<String> {
    let mut said = vec![];
    let mut servers_to_add = Map::new();
    for item in &plan.items {
        if item.exists {
            continue;
        }
        let done = match item.kind {
            Kind::Skill => {
                // Into a folder of its own name first, so a failure leaves nothing half done.
                let part = item.to.with_extension("importing");
                let _ = std::fs::remove_dir_all(&part);
                let r = copy_dir(&item.from, &part, &mut (0, 0))
                    .and_then(|()| std::fs::rename(&part, &item.to).map_err(|e| e.to_string()));
                if r.is_err() {
                    let _ = std::fs::remove_dir_all(&part);
                }
                r
            }
            Kind::Command | Kind::Instructions => item
                .to
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| std::fs::copy(&item.from, &item.to).map(|_| ()))
                .map_err(|e| e.to_string()),
            Kind::Mcp => {
                if let Some(s) = &item.server {
                    servers_to_add.insert(item.name.clone(), s.clone());
                }
                Ok(())
            }
        };
        said.push(match done {
            Ok(()) => format!("imported {} {}", item.kind.label(), item.name),
            Err(e) => format!("{} {}: not imported: {e}", item.kind.label(), item.name),
        });
    }
    if !servers_to_add.is_empty() {
        let n = servers_to_add.len();
        let r = lumo_tools::config::edit_file(&home.join("mcp.json"), |file| {
            let list = file
                .entry("mcpServers")
                .or_insert_with(|| Value::Object(Map::new()));
            if let Some(list) = list.as_object_mut() {
                for (k, v) in servers_to_add {
                    list.entry(k).or_insert(v);
                }
            }
        });
        match r {
            Ok(()) => said.push(format!("added {n} MCP server(s) to mcp.json")),
            Err(e) => said.push(format!("MCP servers: not saved: {e}")),
        }
    }
    said
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(p: &Path, text: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    #[test]
    fn claude_setup_is_planned_and_copied_without_overwriting() {
        let user = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let u = user.path();
        write(
            &u.join(".claude/skills/review/SKILL.md"),
            "---\nname: review\n---\nx",
        );
        write(&u.join(".claude/skills/review/notes/a.txt"), "a");
        write(&u.join(".claude/skills/not-a-skill/readme.md"), "x");
        write(&u.join(".claude/commands/fix.md"), "fix it");
        write(&u.join(".claude/CLAUDE.md"), "always be kind");
        write(
            &u.join(".claude.json"),
            r#"{"mcpServers":{"files":{"type":"stdio","command":"npx","args":["-y","srv"],"env":{"KEY":"abc123"}},"odd":{"type":"carrier-pigeon"}},"oauthAccount":{"x":"secret"}}"#,
        );
        write(&home.path().join("skills/old/SKILL.md"), "mine");
        let plan = plan(Source::Claude, u, home.path());
        let kinds: Vec<_> = plan
            .items
            .iter()
            .map(|i| (i.kind, i.name.as_str()))
            .collect();
        assert!(kinds.contains(&(Kind::Skill, "review")));
        assert!(!kinds.iter().any(|(_, n)| *n == "not-a-skill"));
        assert!(kinds.contains(&(Kind::Command, "fix")));
        assert!(kinds.contains(&(Kind::Mcp, "files")));
        assert!(!kinds.iter().any(|(_, n)| *n == "odd"));
        assert!(plan.notes.iter().any(|n| n.contains("odd")));
        // The notes and the plan's text never carry the key.
        assert!(!format!("{:?}", plan.notes).contains("abc123"));
        // A skill folder through a link is copied as a real folder; links inside are skipped.
        let outside = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            write(&outside.path().join("SKILL.md"), "linked");
            std::os::unix::fs::symlink(outside.path(), u.join(".claude/skills/linked")).unwrap();
            write(&outside.path().join("secret.txt"), "s");
            std::os::unix::fs::symlink("/etc/hostname", outside.path().join("peek")).unwrap();
        }
        let plan = super::plan(Source::Claude, u, home.path());
        let said = apply(&plan, home.path());
        assert!(home.path().join("skills/review/notes/a.txt").is_file());
        assert_eq!(
            std::fs::read_to_string(home.path().join("prompts/fix.md")).unwrap(),
            "fix it"
        );
        assert_eq!(
            std::fs::read_to_string(home.path().join("AGENTS.md")).unwrap(),
            "always be kind"
        );
        #[cfg(unix)]
        {
            assert!(
                home.path().join("skills/linked/SKILL.md").is_file(),
                "{said:?}"
            );
            assert!(!home.path().join("skills/linked/peek").exists());
            assert!(!home.path().join("skills/linked").is_symlink());
        }
        let mcp = std::fs::read_to_string(home.path().join("mcp.json")).unwrap();
        assert!(mcp.contains("\"files\"") && !mcp.contains("oauthAccount"));
        assert!(said.iter().any(|s| s.contains("added 1 MCP")), "{said:?}");
        // A second run changes nothing and says so by having nothing new.
        let again = super::plan(Source::Claude, u, home.path());
        assert_eq!(again.new_items(), 0);
        // What was there before is left as it was.
        assert_eq!(
            std::fs::read_to_string(home.path().join("skills/old/SKILL.md")).unwrap(),
            "mine"
        );
    }

    #[test]
    fn instructions_already_there_are_kept() {
        let user = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        write(&user.path().join(".claude/CLAUDE.md"), "theirs");
        write(&home.path().join("AGENTS.md"), "mine");
        let p = plan(Source::Claude, user.path(), home.path());
        assert_eq!(p.new_items(), 0);
        apply(&p, home.path());
        assert_eq!(
            std::fs::read_to_string(home.path().join("AGENTS.md")).unwrap(),
            "mine"
        );
    }

    #[test]
    fn codex_servers_are_read_from_its_toml() {
        let (found, notes) = codex_servers(
            r#"
model = "gpt-5"
[mcp_servers.docs]
command = "npx"
args = ["-y", "docs-mcp"]
env = { TOKEN = "t1" }

[mcp_servers.web]
url = "https://example.com/mcp"

[mcp_servers.big]
command = "x"
args = [
  "a",
]

[mcp_servers.web.env]
Q = "1"
"#,
        );
        assert_eq!(found["docs"]["command"], "npx");
        assert_eq!(found["docs"]["args"], json!(["-y", "docs-mcp"]));
        assert_eq!(found["docs"]["env"]["TOKEN"], "t1");
        assert_eq!(found["web"]["url"], "https://example.com/mcp");
        assert_eq!(found["web"]["env"]["Q"], "1");
        assert!(notes.iter().any(|n| n.contains("big")), "{notes:?}");
    }
}
