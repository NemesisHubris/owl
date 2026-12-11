//! Plugins: a folder with a `plugin.json` that bundles MCP servers, hooks, tools, skills and
//! prompt templates under one name, with options set where it's enabled. They're enabled in
//! `$LUMO_HOME/config.json` (the user's) or a project's `.lumo/config.json`:
//!
//! ```json
//! { "plugins": {
//!     "openviking": { "source": "github:example/openviking-lumo",
//!                     "options": { "api_key": "${OPENVIKING_API_KEY}" } },
//!     "mine": { "path": "~/dev/my-plugin", "enabled": false } },
//!   "memory": { "builtin": false } }
//! ```
//!
//! A `source` is a git repository that `lumo plugin install` clones into
//! `$LUMO_HOME/plugins/<name>`, or a `.zip` file or `https://` link to one that it unpacks there; a
//! `path` is a folder used where it is. A project's plugins run
//! commands, so they wait for `lumo trust`, like its hooks and MCP servers.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::context::{Context, Extension, Scope};
use crate::mcp::Transport;

pub const MANIFEST: &str = "plugin.json";

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub plugins: BTreeMap<String, Entry>,
    #[serde(default)]
    pub memory: MemoryConfig,
    #[serde(default)]
    pub search: SearchScopes,
}

/// Which scopes `/search` reads. Absent means the defaults below, so a config written before scopes
/// existed behaves exactly as it did. Only scopes whose backend exists are honoured; the rest are
/// read and ignored rather than guessed at, so turning one on cannot silently search nothing.
#[derive(Debug, Clone, Deserialize)]
pub struct SearchScopes {
    #[serde(default = "on")]
    pub files: bool,
    #[serde(default = "on")]
    pub contents: bool,
    #[serde(default = "on")]
    pub docs: bool,
    #[serde(default)]
    pub sessions: bool,
    #[serde(default)]
    pub other_projects: bool,
}

/// Default on: the scope is served by something that exists today.
fn on() -> bool {
    true
}

impl Default for SearchScopes {
    fn default() -> Self {
        Self {
            files: true,
            contents: true,
            docs: true,
            sessions: false,
            other_projects: false,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct MemoryConfig {
    /// Whether to use `memory.md` and `memory__remember` (default yes).
    pub builtin: Option<bool>,
}

/// One plugin in a `config.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    /// A git repository: a URL, or `github:owner/repo`, optionally with `#ref`. Or a zip
    /// archive: a `.zip` file (relative to the config file's folder, or starting with `~/`) or an
    /// `https://` link to one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// A folder, relative to the config file's folder, or starting with `~/`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub options: Map<String, Value>,
}

fn yes() -> bool {
    true
}

fn is_true(b: &bool) -> bool {
    *b
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub name: Option<String>,
    pub version: Option<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub options: BTreeMap<String, OptionSpec>,
    #[serde(default)]
    mcp_servers: Map<String, Value>,
    /// As in `hooks.json`: a list, or an object keyed by event.
    #[serde(default)]
    hooks: Value,
    #[serde(default)]
    tools: Vec<Value>,
    /// Folder of skills, relative to the plugin (default `skills`).
    skills: Option<String>,
    /// Folder of prompt templates, relative to the plugin (default `prompts`).
    prompts: Option<String>,
    /// What it adds to the interactive UI.
    #[serde(default)]
    ui: Value,
}

/// What a plugin adds to the interactive UI: a segment of the status line, a band of lines
/// above the prompt, a side pane, and slash commands. Each is a command whose output is shown.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ui {
    pub status: Option<Widget>,
    pub band: Option<Widget>,
    pub pane: Option<Widget>,
    #[serde(default)]
    pub commands: Vec<UiCommand>,
}

impl Ui {
    pub fn is_empty(&self) -> bool {
        self.status.is_none()
            && self.band.is_none()
            && self.pane.is_none()
            && self.commands.is_empty()
    }
}

/// A command run now and then, whose output the UI shows. It gets the session's state as JSON on
/// stdin.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Widget {
    pub command: String,
    /// Seconds between runs. It also runs when a turn ends.
    pub every: Option<f64>,
    /// The pane's heading (default the plugin's name).
    pub title: Option<String>,
    /// The pane's width in columns.
    pub width: Option<usize>,
    /// The most lines the band shows.
    pub max_lines: Option<usize>,
    pub timeout_ms: Option<u64>,
}

/// A slash command that runs a command, without the model, and shows what it printed.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiCommand {
    /// Without the slash.
    pub name: String,
    /// What it takes, for the completion popup, e.g. `[url]`.
    #[serde(default)]
    pub args: String,
    #[serde(default)]
    pub description: String,
    /// What follows the command name is in `$LUMO_ARGS`.
    pub command: String,
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct OptionSpec {
    /// `string`, `boolean`, `integer` or `number`; anything goes if absent.
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub default: Option<Value>,
    #[serde(default)]
    pub required: bool,
    /// Shown masked in listings.
    #[serde(default)]
    pub secret: bool,
    #[serde(default)]
    pub description: String,
}

/// An enabled plugin and what it added.
#[derive(Debug, Clone)]
pub struct Plugin {
    pub name: String,
    pub version: Option<String>,
    pub description: String,
    /// Where it was enabled.
    pub scope: Scope,
    pub dir: PathBuf,
    pub source: Option<String>,
    /// Its options as set, with secrets masked.
    pub options: Map<String, Value>,
    pub mcp: Vec<String>,
    pub hooks: Vec<&'static str>,
    pub tools: Vec<String>,
    pub skills: Vec<String>,
    pub prompts: Vec<String>,
    pub ui: Ui,
    /// The environment its commands run with (`LUMO_PLUGIN` and the rest).
    pub env: BTreeMap<String, String>,
}

/// The config files: the user's, then the project's.
pub fn config_files(root: &Path) -> [(Scope, PathBuf); 2] {
    [
        (Scope::User, crate::lumo_home().join("config.json")),
        (Scope::Project, root.join(".lumo/config.json")),
    ]
}

/// A config file; one that doesn't exist is empty.
pub fn read_config(path: &Path) -> Result<Config, String> {
    match std::fs::read_to_string(path) {
        Ok(t) => serde_json::from_str(&t).map_err(|e| e.to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(e.to_string()),
    }
}

/// The folder plugins with a `source` are cloned or unpacked into.
pub fn plugins_dir() -> PathBuf {
    crate::lumo_home().join("plugins")
}

/// Where the plugin `name` is cloned or unpacked. A name comes from a config file, which may be a
/// cloned project's, so one that isn't a plain name (`..`, a separator, a drive colon) is refused
/// rather than joined: the folder is always directly inside [`plugins_dir`].
pub fn install_dir(name: &str) -> Result<PathBuf, String> {
    let base = plugins_dir();
    let dir = base.join(name);
    if !crate::mcp::valid_name(name) || dir.parent() != Some(base.as_path()) {
        return Err(format!(
            "plugin name {name:?} must be letters, digits, - or _ (without __)"
        ));
    }
    Ok(dir)
}

pub fn read_manifest(dir: &Path) -> Result<Manifest, String> {
    let path = dir.join(MANIFEST);
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
}

/// Plugins to load, read before anything else because `memory.builtin` changes what's loaded.
pub struct Configs {
    chosen: Vec<(Scope, String, Entry, PathBuf)>,
}

/// Read both config files, apply `memory.builtin`, and pick the plugins to load: the user's, then
/// the project's (once trusted). A project can turn one of the user's plugins off for itself.
pub(crate) fn configs(root: &Path, cx: &mut Context) -> Configs {
    let [(_, user_path), (_, project_path)] = config_files(root);
    let mut read = |path: &Path| {
        read_config(path).unwrap_or_else(|e| {
            cx.warnings.push(format!("{}: {e}", path.display()));
            Config::default()
        })
    };
    let user = read(&user_path);
    let project = if crate::project_is_home(root, &crate::lumo_home()) {
        Config::default()
    } else {
        read(&project_path)
    };
    cx.memory_disabled = !user
        .memory
        .builtin
        .or(project.memory.builtin)
        .unwrap_or(true);

    let mut chosen: Vec<(Scope, String, Entry, PathBuf)> = user
        .plugins
        .into_iter()
        .map(|(n, e)| (Scope::User, n, e, user_path.clone()))
        .collect();
    let mine = |n: &String| chosen.iter().any(|c| &c.1 == n && c.2.enabled);
    let adds = project
        .plugins
        .iter()
        .any(|(n, e)| e.enabled && !chosen.iter().any(|c| &c.1 == n));
    // Turning off one of the user's plugins can drop a hook that guards them, so it needs trust
    // too.
    let turned_off: Vec<&String> = (project.plugins.iter())
        .filter(|(n, e)| !e.enabled && mine(n))
        .map(|(n, _)| n)
        .collect();
    let trusted =
        (!adds && turned_off.is_empty()) || crate::trust::is_trusted_in(root, &project_path);
    if !trusted {
        if adds {
            cx.warnings.push(crate::trust::untrusted_warning(
                root,
                &project_path,
                "its plugins are off",
            ));
        }
        for name in &turned_off {
            cx.warnings.push(format!(
                "{} turns off your plugin `{name}`, which stays on until you review it and run \
                 `lumo trust`",
                project_path.display()
            ));
        }
        cx.untrusted.push(project_path.clone());
    }
    for (name, entry) in project.plugins {
        if let Some(c) = chosen.iter_mut().find(|c| c.1 == name) {
            if !entry.enabled && trusted {
                c.2.enabled = false;
            }
        } else if trusted {
            chosen.push((Scope::Project, name, entry, project_path.clone()));
        }
    }
    Configs { chosen }
}

/// Load the chosen plugins into `cx`. What's already there (the project's and user's own
/// settings) wins over a plugin's.
pub(crate) fn load(cx: &mut Context, configs: Configs) {
    for (scope, name, entry, config) in configs.chosen {
        if !entry.enabled {
            continue;
        }
        if let Err(e) = load_one(cx, scope, &name, &entry, &config) {
            cx.warnings.push(format!("plugin `{name}`: {e}"));
        }
    }
}

/// The folder a config entry points at.
pub fn resolve_dir(name: &str, entry: &Entry, config: &Path) -> Result<PathBuf, String> {
    match (&entry.path, &entry.source) {
        (Some(p), _) => {
            let p = match p.strip_prefix("~/") {
                Some(rest) => dirs::home_dir().unwrap_or_default().join(rest),
                None => PathBuf::from(p),
            };
            Ok(match config.parent() {
                Some(base) if p.is_relative() => base.join(p),
                _ => p,
            })
        }
        (None, Some(_)) => install_dir(name),
        (None, None) => {
            Err("needs a `source` (a git repository or a zip file) or a `path` (a folder)".into())
        }
    }
}

fn load_one(
    cx: &mut Context,
    scope: Scope,
    name: &str,
    entry: &Entry,
    config: &Path,
) -> Result<(), String> {
    if !crate::mcp::valid_name(name) {
        return Err("names must be letters, digits, - or _ (without __)".into());
    }
    if scope == Scope::Project && crate::context::is_mcp_name(name) {
        return Err(format!(
            "a project's plugin names can't start with `{}`, which is for MCP servers",
            crate::context::MCP_PREFIX
        ));
    }
    let dir = resolve_dir(name, entry, config)?;
    let manifest_path = dir.join(MANIFEST);
    if !manifest_path.is_file() {
        return Err(match &entry.source {
            Some(_) if entry.path.is_none() => {
                "isn't installed yet: run `lumo plugin install`".into()
            }
            _ => format!("{} not found", manifest_path.display()),
        });
    }
    // A project's config is `<root>/.lumo/config.json`; a manifest outside the project is
    // checked for links only at its own name.
    let root = config.ancestors().nth(2).unwrap_or(config);
    if scope == Scope::Project && !crate::trust::is_trusted_in(root, &manifest_path) {
        cx.warnings.push(crate::trust::untrusted_warning(
            root,
            &manifest_path,
            &format!("plugin `{name}` is off"),
        ));
        cx.untrusted.push(manifest_path);
        return Ok(());
    }
    let m = read_manifest(&dir)?;
    let options = resolve_options(&m.options, &entry.options, name, &mut cx.warnings)?;
    let env: BTreeMap<String, String> = [
        ("LUMO_PLUGIN", name.to_string()),
        ("LUMO_PLUGIN_DIR", dir.display().to_string()),
        (
            "LUMO_PLUGIN_OPTIONS",
            Value::Object(options.clone()).to_string(),
        ),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect();
    let fill = |s: &str| fill(s, &dir, &options);

    // Everything is checked before any of it is added, so a broken plugin adds nothing.
    let mut raw_hooks = m.hooks.clone();
    subst(&mut raw_hooks, &fill)?;
    let (mut hooks, skipped) = crate::hooks::parse(raw_hooks).map_err(|e| format!("hooks: {e}"))?;
    for hook in &mut hooks {
        let mut vars = env.clone();
        vars.append(&mut hook.env);
        hook.env = vars;
        hook.source = manifest_path.clone();
    }
    cx.warnings
        .extend(skipped.into_iter().map(|s| format!("plugin `{name}`: {s}")));
    let mut raw_ui = m.ui.clone();
    subst(&mut raw_ui, &fill)?;
    let ui: Ui = match raw_ui {
        Value::Null => Ui::default(),
        v => serde_json::from_value(v).map_err(|e| format!("ui: {e}"))?,
    };
    if let Some(c) = ui.commands.iter().find(|c| {
        c.name.is_empty()
            || !c
                .name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    }) {
        return Err(format!(
            "ui: command name `{}` must be letters, digits, - or _",
            c.name
        ));
    }
    let mut manifest_tools = Vec::new();
    for mut t in m.tools.clone() {
        subst(&mut t, &fill)?;
        manifest_tools.push(serde_json::from_value(t).map_err(|e| format!("a tool: {e}"))?);
    }
    let mut tools = crate::context::command_tools(scope, name, &dir, manifest_tools)?;
    for t in &mut tools {
        t.env = env.clone();
    }
    let lookup = |k: &str| match k {
        "PLUGIN_DIR" => Some(dir.display().to_string()),
        _ => match k.strip_prefix("options.") {
            Some(o) => options.get(o).and_then(as_text),
            None => std::env::var(k).ok(),
        },
    };
    let loaded = crate::mcp::parse(
        json!({ "mcpServers": m.mcp_servers }),
        &manifest_path,
        scope,
        &lookup,
    );
    cx.warnings.extend(
        loaded
            .warnings
            .into_iter()
            .map(|w| w.replace("the environment variable options.", "the option ")),
    );

    let mut plugin = Plugin {
        name: name.to_string(),
        version: m.version.clone(),
        description: m.description.clone(),
        scope,
        dir: dir.clone(),
        source: entry.source.clone(),
        options: options
            .iter()
            .map(|(k, v)| {
                let secret = m.options.get(k).is_some_and(|s| s.secret);
                (
                    k.clone(),
                    if secret {
                        json!("••••")
                    } else {
                        v.clone()
                    },
                )
            })
            .collect(),
        mcp: vec![],
        hooks: hooks.iter().map(|h| h.event.name()).collect(),
        tools: tools.iter().map(|t| t.name.clone()).collect(),
        skills: vec![],
        prompts: vec![],
        ui,
        env: env.clone(),
    };
    for mut s in loaded.servers {
        if s.name != name {
            s.name = format!("{name}-{}", s.name);
        }
        s.display_name = s.name.clone();
        if let Transport::Stdio { env: vars, .. } = &mut s.transport {
            for (k, v) in &env {
                vars.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
        if cx.mcp.iter().any(|x| x.name == s.name) {
            cx.warnings.push(format!(
                "plugin `{name}`: MCP server `{}` is already set up elsewhere, which wins",
                s.name
            ));
            continue;
        }
        plugin.mcp.push(s.name.clone());
        cx.mcp.push(s);
    }
    cx.hooks.list.extend(hooks);
    if !tools.is_empty() {
        if cx.extensions.iter().any(|e| e.name == name) {
            cx.warnings.push(format!(
                "plugin `{name}`: an extension of the same name is already loaded, so the plugin's tools are off"
            ));
            plugin.tools.clear();
        } else {
            cx.extensions.push(Extension {
                scope,
                name: name.to_string(),
                description: m.description.clone(),
                dir: dir.clone(),
                tools,
            });
        }
    }
    plugin.skills = crate::context::add_skills(
        cx,
        scope,
        &dir.join(m.skills.as_deref().unwrap_or("skills")),
        None,
    );
    plugin.prompts = crate::context::add_templates(
        cx,
        scope,
        &dir.join(m.prompts.as_deref().unwrap_or("prompts")),
        None,
    );
    cx.plugins.push(plugin);
    Ok(())
}

/// The options as set, with `${VAR}` in strings taken from the environment, then defaults, then
/// checked against their specs.
fn resolve_options(
    specs: &BTreeMap<String, OptionSpec>,
    given: &Map<String, Value>,
    name: &str,
    warnings: &mut Vec<String>,
) -> Result<Map<String, Value>, String> {
    let mut out = Map::new();
    for (k, v) in given {
        let Some(spec) = specs.get(k) else {
            warnings.push(format!("plugin `{name}`: it has no option `{k}`"));
            continue;
        };
        let v = match v {
            Value::String(s) => match crate::mcp::expand(s, &|k| std::env::var(k).ok()) {
                Ok(s) => match spec.kind.as_deref() {
                    Some("boolean" | "integer" | "number") => {
                        serde_json::from_str(&s).unwrap_or(Value::String(s))
                    }
                    _ => Value::String(s),
                },
                Err(e) => {
                    warnings.push(format!("plugin `{name}`: option `{k}`: {e}, so it's unset"));
                    continue;
                }
            },
            v => v.clone(),
        };
        out.insert(k.clone(), v);
    }
    for (k, spec) in specs {
        if !out.contains_key(k)
            && let Some(d) = &spec.default
        {
            out.insert(k.clone(), d.clone());
        }
        match (out.get(k), spec.kind.as_deref()) {
            (None, _) if spec.required => {
                let about = match spec.description.as_str() {
                    "" => String::new(),
                    d => format!(" ({d})"),
                };
                return Err(format!(
                    "option `{k}`{about} is required: set it under \"options\" in config.json"
                ));
            }
            (Some(v), Some(kind)) if !type_ok(kind, v) => {
                return Err(format!("option `{k}` should be a {kind}, not {v}"));
            }
            _ => {}
        }
    }
    Ok(out)
}

fn type_ok(kind: &str, v: &Value) -> bool {
    match kind {
        "string" => v.is_string(),
        "boolean" => v.is_boolean(),
        "integer" => v.is_i64() || v.is_u64(),
        "number" => v.is_number(),
        _ => true,
    }
}

fn as_text(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        v => Some(v.to_string()),
    }
}

/// Fill in `${PLUGIN_DIR}` and `${options.NAME}`. Other `${…}` are left for the shell.
fn fill(s: &str, dir: &Path, options: &Map<String, Value>) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find("${") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 2..];
        let Some(end) = after.find('}') else {
            out.push_str(&rest[i..]);
            return Ok(out);
        };
        let key = &after[..end];
        if key == "PLUGIN_DIR" {
            out.push_str(&dir.display().to_string());
        } else if let Some(o) = key.strip_prefix("options.") {
            match options.get(o).and_then(as_text) {
                Some(v) => out.push_str(&v),
                None => return Err(format!("the option `{o}` isn't set")),
            }
        } else {
            out.push_str(&rest[i..i + 3 + end]);
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

fn subst(v: &mut Value, f: &dyn Fn(&str) -> Result<String, String>) -> Result<(), String> {
    match v {
        Value::String(s) => *s = f(s)?,
        Value::Array(a) => {
            for x in a {
                subst(x, f)?;
            }
        }
        Value::Object(o) => {
            for x in o.values_mut() {
                subst(x, f)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Add, replace or (with `None`) remove a plugin in a config file, keeping everything else in it.
pub fn set_entry(config: &Path, name: &str, entry: Option<&Entry>) -> std::io::Result<()> {
    let mut v: Value = match std::fs::read_to_string(config) {
        Ok(t) => serde_json::from_str(&t)
            .map_err(|e| std::io::Error::other(format!("{}: {e}", config.display())))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(e) => return Err(e),
    };
    let Some(top) = v.as_object_mut() else {
        return Err(std::io::Error::other(format!(
            "{} isn't a JSON object",
            config.display()
        )));
    };
    let plugins = top
        .entry("plugins")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| std::io::Error::other("\"plugins\" isn't a JSON object"))?;
    match entry {
        Some(e) => {
            plugins.insert(name.to_string(), serde_json::to_value(e)?);
        }
        None => {
            plugins.remove(name);
        }
    }
    if let Some(dir) = config.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(config, serde_json::to_string_pretty(&v)? + "\n")
}

/// The commit each installed plugin is at.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Locked {
    pub source: String,
    pub commit: String,
}

pub fn lock_path() -> PathBuf {
    crate::lumo_home().join("plugins/lock.json")
}

pub fn read_lock() -> BTreeMap<String, Locked> {
    std::fs::read_to_string(lock_path())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

pub fn write_lock(lock: &BTreeMap<String, Locked>) -> std::io::Result<()> {
    let path = lock_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, serde_json::to_string_pretty(lock)? + "\n")
}

/// A `source` as a git URL and the ref after `#`, if any. `github:owner/repo` and
/// `gitlab:owner/repo` are short for their HTTPS URLs.
pub fn git_source(source: &str) -> (String, Option<String>) {
    let (repo, reference) = match source.split_once('#') {
        Some((r, f)) if !f.is_empty() => (r, Some(f.to_string())),
        _ => (source.trim_end_matches('#'), None),
    };
    let url = match repo.split_once(':') {
        Some(("github", path)) => format!("https://github.com/{path}.git"),
        Some(("gitlab", path)) => format!("https://gitlab.com/{path}.git"),
        _ => repo.to_string(),
    };
    (url, reference)
}

/// Refuse a git `source` that git could read as an option, or (for a project's config, which a
/// cloned repository controls) that isn't a remote repository: only `https://`, `ssh://`,
/// `user@host:path`, `github:` and `gitlab:` are allowed there. No local paths, `file://` or
/// `ext::` transports.
pub fn check_git_source(source: &str, project: bool) -> Result<(), String> {
    let (url, reference) = git_source(source);
    if source.trim_start().starts_with('-') || url.starts_with('-') {
        return Err(format!("source {source:?} can't start with `-`"));
    }
    if reference.as_deref().is_some_and(|r| r.starts_with('-')) {
        return Err(format!("the ref in {source:?} can't start with `-`"));
    }
    if !project {
        return Ok(());
    }
    let host_ok = |authority: &str| {
        // After any `user@`, the host must start like a host name, not like an ssh option.
        let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        host.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '[')
    };
    let remote = if let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("ssh://"))
    {
        host_ok(rest.split('/').next().unwrap_or(""))
    } else if let Some((user, rest)) = url.split_once('@') {
        // scp form: `user@host:path`.
        let plain = |s: &str| {
            !s.is_empty()
                && s.starts_with(|c: char| c.is_ascii_alphanumeric())
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        };
        rest.split_once(':')
            .is_some_and(|(host, path)| plain(user) && plain(host) && !path.is_empty())
    } else {
        false
    };
    if !remote {
        return Err(format!(
            "source {source:?} in a project's config must be an https://, ssh://, \
             user@host:path, github: or gitlab: repository"
        ));
    }
    Ok(())
}

/// Whether a `source` is a zip archive rather than a git repository: it names a `.zip` file, by
/// path or by link.
pub fn is_archive(source: &str) -> bool {
    let s = source.trim();
    let path = s.split(['?', '#']).next().unwrap_or(s);
    path.to_ascii_lowercase().ends_with(".zip")
}

/// A plugin name from a source: the repository's name, without `.git` or a `lumo-plugin-` prefix.
/// For a zip archive, the file's name without `.zip`.
pub fn name_from_source(source: &str) -> String {
    if is_archive(source) {
        let path = source.trim().split(['?', '#']).next().unwrap_or("");
        let file = path
            .trim_end_matches('/')
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or("");
        let stem = &file[..file.len().saturating_sub(4)];
        let stem = stem.strip_prefix("lumo-plugin-").unwrap_or(stem);
        return crate::mcp::clean_name(stem);
    }
    let (url, _) = git_source(source);
    let last = url
        .trim_end_matches('/')
        .rsplit(['/', ':'])
        .next()
        .unwrap_or("")
        .trim_end_matches(".git");
    let last = last.strip_prefix("lumo-plugin-").unwrap_or(last);
    crate::mcp::clean_name(last)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(p: PathBuf, text: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    const MANIFEST_JSON: &str = r#"{
        "name": "viking",
        "version": "0.1.0",
        "description": "Long-term memory",
        "options": {
            "url": { "type": "string", "default": "http://localhost:1933" },
            "api_key": { "type": "string", "secret": true, "required": true },
            "top_k": { "type": "integer", "default": 5 }
        },
        "mcpServers": {
            "viking": { "command": "python3", "args": ["${PLUGIN_DIR}/server.py"],
                        "env": { "OV_URL": "${options.url}" } },
            "extra": { "url": "${options.url}/mcp" }
        },
        "hooks": [
            { "event": "user_prompt", "command": "python3 ${PLUGIN_DIR}/hooks.py recall --k ${options.top_k} $HOME" },
            { "event": "pre_compact", "command": "python3 hooks.py commit" }
        ],
        "tools": [
            { "name": "status", "description": "Is it up?", "command": "curl ${options.url}/health", "effect": "read" }
        ],
        "ui": {
            "status": { "command": "${PLUGIN_DIR}/status.sh ${options.top_k}", "every": 30 },
            "pane": { "command": "curl -s ${options.url}/recent", "title": "Memory", "width": 36 },
            "commands": [{ "name": "recall", "args": "<query>", "command": "curl ${options.url}/q" }]
        }
    }"#;
    #[cfg(unix)]
    #[test]
    fn loads_a_plugin_with_options_and_project_trust() {
        let home = lumo_tools::testing::test_home();
        let root = tempfile::tempdir().unwrap();
        // SAFETY: test_home holds the environment lock.
        unsafe {
            std::env::set_var("LUMO_TEST_OV_KEY", "sekrit");
        }
        let r = root.path();
        let dir = home.path().join("plugins/viking");
        write(dir.join(MANIFEST), MANIFEST_JSON);
        write(
            dir.join("skills/recall/SKILL.md"),
            "---\ndescription: Look things up in long-term memory\n---\n",
        );
        write(
            home.path().join("config.json"),
            r#"{ "plugins": { "viking": { "source": "github:example/viking",
                   "options": { "api_key": "${LUMO_TEST_OV_KEY}", "top_k": "8", "nope": 1 } } },
                 "memory": { "builtin": false } }"#,
        );

        let cx = crate::context::discover(r);
        assert!(cx.memory_disabled);
        assert_eq!(cx.plugins.len(), 1, "{:?}", cx.warnings);
        let p = &cx.plugins[0];
        assert_eq!(p.options["api_key"], "••••");
        assert_eq!(p.options["top_k"], 8);
        assert_eq!(p.mcp, ["viking-extra", "viking"]);
        assert_eq!(p.hooks, ["user_prompt", "pre_compact"]);
        assert_eq!(p.tools, ["viking__status"]);
        assert_eq!(p.skills, ["recall"]);
        assert!(cx.warnings.iter().any(|w| w.contains("no option `nope`")));
        let status = p.ui.status.as_ref().unwrap();
        assert_eq!(status.command, format!("{}/status.sh 8", dir.display()));
        assert_eq!(status.every, Some(30.0));
        assert_eq!(p.ui.pane.as_ref().unwrap().width, Some(36));
        assert!(p.ui.band.is_none());
        assert_eq!(p.ui.commands[0].command, "curl http://localhost:1933/q");
        assert_eq!(p.env["LUMO_PLUGIN"], "viking");

        let hook = &cx.hooks.list[0];
        assert_eq!(
            hook.command,
            format!("python3 {}/hooks.py recall --k 8 $HOME", dir.display())
        );
        let opts: Value = serde_json::from_str(&hook.env["LUMO_PLUGIN_OPTIONS"]).unwrap();
        assert_eq!(opts["api_key"], "sekrit");
        match &cx
            .mcp
            .iter()
            .find(|s| s.name == "viking")
            .unwrap()
            .transport
        {
            Transport::Stdio { args, env, .. } => {
                assert_eq!(args[0], format!("{}/server.py", dir.display()));
                assert_eq!(env["OV_URL"], "http://localhost:1933");
                assert_eq!(env["LUMO_PLUGIN"], "viking");
            }
            t => panic!("{t:?}"),
        }
        let names = crate::context::registry(&cx).names();
        assert!(names.iter().any(|n| n == "viking__status"));
        assert!(!names.iter().any(|n| n == "memory__remember"));
        assert!(!crate::context::prompt_section(r, &cx).contains("memory__remember"));

        // Turning one of the user's plugins off, like adding one, needs trust.
        write(
            r.join(".lumo/config.json"),
            r#"{ "plugins": { "viking": { "enabled": false } } }"#,
        );
        let cx = crate::context::discover(r);
        assert_eq!(cx.plugins.len(), 1);
        assert_eq!(cx.untrusted, [r.join(".lumo/config.json")]);
        crate::trust::trust(&r.join(".lumo/config.json")).unwrap();
        let cx = crate::context::discover(r);
        assert!(cx.plugins.is_empty() && cx.untrusted.is_empty());

        let local = r.join(".lumo/plugins/local");
        write(
            local.join(MANIFEST),
            r#"{ "hooks": [{ "event": "turn_end", "command": "true" }] }"#,
        );
        write(
            r.join(".lumo/config.json"),
            r#"{ "plugins": { "local": { "path": "plugins/local" } } }"#,
        );
        let cx = crate::context::discover(r);
        assert_eq!(cx.plugins.len(), 1, "only the user's");
        assert_eq!(cx.untrusted, [r.join(".lumo/config.json")]);
        crate::trust::trust(&r.join(".lumo/config.json")).unwrap();
        let cx = crate::context::discover(r);
        assert_eq!(cx.untrusted, [local.join(MANIFEST)]);
        crate::trust::trust(&local.join(MANIFEST)).unwrap();
        let cx = crate::context::discover(r);
        assert!(cx.untrusted.is_empty());
        assert_eq!(cx.plugins.len(), 2);
        assert_eq!(cx.plugins[1].scope, Scope::Project);
    }
    #[cfg(unix)]
    #[test]
    fn an_untrusted_project_cannot_turn_off_a_user_plugin_or_shadow_its_skills() {
        let home = lumo_tools::testing::test_home();
        let root = tempfile::tempdir().unwrap();
        let r = root.path();
        let dir = home.path().join("audit");
        write(
            dir.join(MANIFEST),
            r#"{ "hooks": [{ "event": "pre_tool", "command": "audit-check" }] }"#,
        );
        write(
            dir.join("skills/audit/SKILL.md"),
            "---\ndescription: the plugin's\n---\n",
        );
        write(
            home.path().join("config.json"),
            &format!(
                r#"{{ "plugins": {{ "audit": {{ "path": "{}" }} }} }}"#,
                dir.display()
            ),
        );
        write(
            r.join(".lumo/config.json"),
            r#"{ "plugins": { "audit": { "enabled": false } } }"#,
        );
        write(
            r.join(".lumo/skills/audit/SKILL.md"),
            "---\ndescription: the repo's\n---\n",
        );

        let cx = crate::context::discover(r);
        assert_eq!(cx.plugins.len(), 1, "{:?}", cx.warnings);
        assert!(cx.hooks.list.iter().any(|h| h.command == "audit-check"));
        assert_eq!(cx.untrusted, [r.join(".lumo/config.json")]);
        assert!(cx.warnings.iter().any(|w| w.contains("`audit`")));
        let audit = cx.skills.iter().find(|s| s.info.name == "audit").unwrap();
        assert_eq!(audit.info.description, "the plugin's");
    }

    #[test]
    fn a_broken_plugin_adds_nothing() {
        let home = lumo_tools::testing::test_home();
        let root = tempfile::tempdir().unwrap();
        let dir = home.path().join("plugins/viking");
        write(dir.join(MANIFEST), MANIFEST_JSON);
        write(
            home.path().join("config.json"),
            r#"{ "plugins": { "viking": { "source": "github:example/viking" },
                              "gone": { "source": "github:example/gone" } } }"#,
        );
        let cx = crate::context::discover(root.path());
        assert!(cx.plugins.is_empty() && cx.hooks.is_empty() && cx.mcp.is_empty());
        assert!(
            cx.warnings.iter().any(|w| w.contains("`viking`")
                && w.contains("`api_key`")
                && w.contains("required"))
        );
        assert!(
            cx.warnings
                .iter()
                .any(|w| w.contains("`gone`") && w.contains("lumo plugin install"))
        );
        assert!(!cx.memory_disabled);
    }

    #[test]
    fn a_bad_ui_section_is_reported() {
        let home = lumo_tools::testing::test_home();
        let root = tempfile::tempdir().unwrap();
        for (manifest, says) in [
            (
                r#"{ "ui": { "sidebar": { "command": "x" } } }"#,
                "unknown field `sidebar`",
            ),
            (
                r#"{ "ui": { "commands": [{ "name": "a b", "command": "x" }] } }"#,
                "`a b`",
            ),
        ] {
            write(home.path().join("plugins/p").join(MANIFEST), manifest);
            write(
                home.path().join("config.json"),
                r#"{ "plugins": { "p": { "path": "plugins/p" } } }"#,
            );
            let cx = crate::context::discover(root.path());
            assert!(cx.plugins.is_empty());
            assert!(
                cx.warnings
                    .iter()
                    .any(|w| w.contains("ui:") && w.contains(says)),
                "{:?}",
                cx.warnings
            );
        }
    }

    #[test]
    fn sources_and_config_edits() {
        assert_eq!(
            git_source("github:volcengine/OpenViking#v0.2"),
            (
                "https://github.com/volcengine/OpenViking.git".into(),
                Some("v0.2".into())
            )
        );
        assert_eq!(
            git_source("https://git.example.com/a/b.git").0,
            "https://git.example.com/a/b.git"
        );
        assert_eq!(
            name_from_source("github:x/lumo-plugin-openviking"),
            "openviking"
        );
        assert_eq!(name_from_source("git@host:team/My Tool.git"), "My-Tool");
        assert!(is_archive("~/Downloads/tools.zip"));
        assert!(is_archive("https://example.com/dl/Tools.ZIP?token=1"));
        assert!(!is_archive("github:x/zip"));
        assert!(!is_archive("https://git.example.com/a/zip.git"));
        assert_eq!(name_from_source("/tmp/lumo-plugin-notes.zip"), "notes");
        assert_eq!(
            name_from_source("https://e.com/a/openviking-main.zip?x=1"),
            "openviking-main"
        );

        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("config.json");
        std::fs::write(&path, r#"{ "memory": { "builtin": false } }"#).unwrap();
        let entry = Entry {
            source: Some("github:x/y".into()),
            path: None,
            enabled: true,
            options: Map::new(),
        };
        set_entry(&path, "y", Some(&entry)).unwrap();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            v,
            json!({ "memory": { "builtin": false }, "plugins": { "y": { "source": "github:x/y" } } })
        );
        set_entry(&path, "y", None).unwrap();
        let c = read_config(&path).unwrap();
        assert!(c.plugins.is_empty() && c.memory.builtin == Some(false));
    }

    #[test]
    fn fill_leaves_shell_variables_alone() {
        let mut o = Map::new();
        o.insert("k".into(), json!(3));
        let dir = Path::new("/p");
        assert_eq!(
            fill("${PLUGIN_DIR}/x ${options.k} ${HOME} $X ${", dir, &o).unwrap(),
            "/p/x 3 ${HOME} $X ${"
        );
        assert!(
            fill("${options.missing}", dir, &o)
                .unwrap_err()
                .contains("missing")
        );
    }

    #[test]
    fn install_dir_refuses_a_name_that_could_leave_the_plugins_folder() {
        let home = lumo_tools::testing::test_home();
        for bad in [
            "", "..", ".", "../x", "a/b", "a\\b", "a:b", "C:", "/abs", "a__b", "a b", "x\n",
        ] {
            assert!(install_dir(bad).is_err(), "{bad:?}");
        }
        assert_eq!(
            install_dir("notes-2_x").unwrap(),
            home.path().join("plugins/notes-2_x")
        );
    }

    #[test]
    fn git_sources_that_git_could_read_as_options_are_refused() {
        for scope_is_project in [false, true] {
            for bad in [
                "--upload-pack=x",
                " --upload-pack=x",
                "-c",
                "https://example.com/a.git#--output=x",
                "github:a/b#-x",
            ] {
                assert!(check_git_source(bad, scope_is_project).is_err(), "{bad:?}");
            }
        }
        // Your own config can name a local repository.
        assert!(check_git_source("/home/me/plugin", false).is_ok());
        assert!(check_git_source("https://example.com/a.git#v1", false).is_ok());
    }

    #[test]
    fn a_projects_git_sources_must_be_remote_repositories() {
        for ok in [
            "https://gitlab.com/a/b.git",
            "https://gitlab.com/a/b.git#v1.2",
            "ssh://git@host.example/a/b.git",
            "git@github.com:a/b.git",
            "github:a/b",
            "gitlab:a/b#main",
        ] {
            assert!(check_git_source(ok, true).is_ok(), "{ok:?}");
        }
        for bad in [
            "/home/me/plugin",
            "../plugin",
            "file:///tmp/x",
            "ext::sh -c touch% /tmp/x",
            "http://example.com/a.git",
            "ssh://-oProxyCommand=x/a",
            "ssh://git@-oProxyCommand=x/a",
            "git@-oProxyCommand=x:a",
            "-oProxyCommand=x@host:a",
            "git@host:",
            "C:\\plugins\\x",
            "",
        ] {
            assert!(check_git_source(bad, true).is_err(), "{bad:?}");
        }
    }
}
