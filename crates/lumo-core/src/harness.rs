//! Harnesses: the system prompt, the tool names and shapes the model sees, and how it writes
//! tool calls. Models do best with the harness they were trained on. Lumo's own is minimal;
//! `hermes` and `qwen` match those model families, and more can be added as JSON files in
//! `.lumo/harnesses/` or `$LUMO_HOME/harnesses/`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lumo_llm::{HermesProvider, Provider, ToolSpec};
use lumo_tools::{Alias, Registry};
use serde::Deserialize;
use serde_json::{Map, Value, json};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    /// The API's own tool calling.
    #[default]
    Native,
    /// `<tool_call>` blocks in the reply text.
    Hermes,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ToolAlias {
    /// The built-in tool that does the work.
    pub tool: String,
    pub description: String,
    pub parameters: Value,
    /// Argument renames, the harness's name → the built-in's.
    #[serde(default)]
    pub rename: BTreeMap<String, String>,
    #[serde(default)]
    pub fixed: Map<String, Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Harness {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub protocol: Protocol,
    /// Prompt template (see [`crate::prompt::render`]); Lumo's own if absent.
    pub prompt: Option<String>,
    /// Like `prompt`, read from a file next to the harness file.
    prompt_file: Option<PathBuf>,
    /// Tools to present under other names. The built-ins they stand for are then hidden.
    #[serde(default)]
    pub tools: BTreeMap<String, ToolAlias>,
    #[serde(skip)]
    pub source: Option<PathBuf>,
}

pub const DEFAULT: &str = "lumo";

impl Harness {
    fn builtin(name: &str) -> Option<Harness> {
        let (description, protocol, prompt, tools) = match name {
            "lumo" => (
                "Lumo's own: a short prompt and the built-in tools (default)",
                Protocol::Native,
                None,
                BTreeMap::new(),
            ),
            "hermes" => (
                "Hermes-style <tool_call> tags in the reply, for Hermes models and servers without tool calling",
                Protocol::Hermes,
                None,
                BTreeMap::new(),
            ),
            "minimal" => (
                "A short prompt that describes the setup and sets no rules, for frontier models: the built-in tools",
                Protocol::Native,
                Some(MINIMAL_PROMPT.to_string()),
                BTreeMap::new(),
            ),
            "qwen" => (
                "Qwen Code's tool names and a prompt in its style, for Qwen coder models",
                Protocol::Native,
                Some(QWEN_PROMPT.to_string()),
                qwen_tools(),
            ),
            _ => return None,
        };
        Some(Harness {
            name: name.into(),
            description: description.into(),
            protocol,
            prompt,
            prompt_file: None,
            tools,
            source: None,
        })
    }

    /// A harness file. `within`: for a project's, the workspace its `prompt_file` must be in.
    fn from_file(path: &Path, within: Option<&Path>) -> Result<Harness, String> {
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        let mut h: Harness = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        if h.name.is_empty() {
            h.name = path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
        }
        if let Some(f) = &h.prompt_file {
            let f = path.parent().unwrap_or(Path::new(".")).join(f);
            h.prompt = Some(match within {
                // A repo's harness could otherwise put any file it names into the prompt.
                Some(root) => lumo_tools::read_inside(root, &f)?
                    .ok_or_else(|| format!("prompt_file {}: not found", f.display()))?,
                None => std::fs::read_to_string(&f).map_err(|e| format!("{}: {e}", f.display()))?,
            });
        }
        h.source = Some(path.to_path_buf());
        Ok(h)
    }

    /// The registry the model sees: `base`, with aliased built-ins renamed.
    pub fn registry(&self, mut base: Registry) -> Result<Registry, String> {
        for (name, a) in &self.tools {
            let inner = base.get(&a.tool).ok_or_else(|| {
                format!("harness {}: no tool `{}` for `{name}`", self.name, a.tool)
            })?;
            base.register(Arc::new(Alias {
                inner,
                spec: ToolSpec {
                    name: name.clone(),
                    description: a.description.clone(),
                    parameters: a.parameters.clone(),
                },
                rename: a.rename.clone().into_iter().collect(),
                fixed: a.fixed.clone(),
            }));
        }
        for a in self.tools.values() {
            if !self.tools.contains_key(&a.tool) {
                base.remove(&a.tool);
            }
        }
        Ok(base)
    }

    pub fn system_prompt(
        &self,
        root: &Path,
        tool_names: &[String],
        cx: &crate::context::Context,
    ) -> String {
        let template = self
            .prompt
            .as_deref()
            .unwrap_or(crate::prompt::DEFAULT_PROMPT);
        crate::prompt::render(template, root, tool_names, cx)
    }

    pub fn provider(&self, inner: Arc<dyn Provider>) -> Arc<dyn Provider> {
        match self.protocol {
            Protocol::Native => inner,
            Protocol::Hermes => Arc::new(HermesProvider { inner }),
        }
    }
}

const BUILTIN: [&str; 4] = ["lumo", "minimal", "hermes", "qwen"];

fn user_dir() -> PathBuf {
    crate::lumo_home().join("harnesses")
}

fn json_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| rd.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    files.retain(|f| f.extension().is_some_and(|e| e == "json"));
    files.sort();
    files
}

/// Whether a project's harness file can be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProjectHarness {
    Usable,
    /// A built-in or the user's own harness has its name, and always wins.
    Taken,
    /// Its `name` field differs from its file name, so it could pass for another harness.
    Misnamed,
    /// It waits for `lumo trust`.
    Untrusted,
}

/// A project's harness files, `.lumo/harnesses/<name>.json`, and whether each can be used. A
/// repository can only add harnesses, never replace Lumo Code's or the user's, and only once
/// trusted: a harness sets the system prompt and the tools' shapes.
pub(crate) fn project_files(root: &Path) -> Vec<(PathBuf, ProjectHarness)> {
    json_files(&root.join(".lumo/harnesses"))
        .into_iter()
        .map(|path| {
            let state = project_state(root, &path);
            (path, state)
        })
        .collect()
}

fn project_state(root: &Path, path: &Path) -> ProjectHarness {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    if declared_name(path).is_some_and(|n| n != stem) {
        ProjectHarness::Misnamed
    } else if taken(&stem) {
        ProjectHarness::Taken
    } else if crate::trust::is_trusted_in(root, path) {
        ProjectHarness::Usable
    } else {
        ProjectHarness::Untrusted
    }
}

/// The `name` a harness file gives itself, if it sets one. A harness is known by it (a session
/// records it), falling back to the file name.
fn declared_name(path: &Path) -> Option<String> {
    #[derive(Deserialize)]
    struct Named {
        #[serde(default)]
        name: String,
    }
    let text = std::fs::read_to_string(path).ok()?;
    let n: Named = serde_json::from_str(&text).ok()?;
    (!n.name.is_empty()).then_some(n.name)
}

/// The user's harness called `name`: `<name>.json`, or another file whose `name` says so.
fn user_harness(name: &str) -> Option<PathBuf> {
    let file = user_dir().join(format!("{name}.json"));
    if file.is_file() {
        return Some(file);
    }
    json_files(&user_dir())
        .into_iter()
        .find(|f| declared_name(f).as_deref() == Some(name))
}

fn taken(name: &str) -> bool {
    BUILTIN.contains(&name) || user_harness(name).is_some()
}

/// The harness called `name`: the user's, then the built-ins, then a trusted project file.
pub fn find(root: &Path, name: &str) -> Result<Harness, String> {
    if let Some(user) = user_harness(name) {
        return Harness::from_file(&user, None).map_err(|e| format!("{}: {e}", user.display()));
    }
    if let Some(h) = Harness::builtin(name) {
        return Ok(h);
    }
    let path = root.join(".lumo/harnesses").join(format!("{name}.json"));
    if path.is_file() {
        return match project_state(root, &path) {
            ProjectHarness::Usable => Harness::from_file(&path, Some(root))
                .map_err(|e| format!("{}: {e}", path.display())),
            ProjectHarness::Untrusted => Err(format!(
                "{} isn't trusted yet: review it, then run `owl trust`",
                path.display()
            )),
            ProjectHarness::Misnamed => Err(format!(
                "{} is ignored: its `name` must match its file name",
                path.display()
            )),
            ProjectHarness::Taken => Err(format!(
                "{} is ignored: a built-in harness or one of yours has that name",
                path.display()
            )),
        };
    }
    let names: Vec<String> = list(root).into_iter().map(|h| h.name).collect();
    Err(format!(
        "no harness `{name}`; available: {}",
        names.join(", ")
    ))
}

pub fn list(root: &Path) -> Vec<Harness> {
    let mut out: Vec<Harness> = BUILTIN.into_iter().filter_map(Harness::builtin).collect();
    for f in json_files(&user_dir()) {
        if let Ok(h) = Harness::from_file(&f, None) {
            out.retain(|o| o.name != h.name || o.source.is_some());
            if !out.iter().any(|o| o.name == h.name) {
                out.push(h);
            }
        }
    }
    for (f, state) in project_files(root) {
        if state != ProjectHarness::Usable {
            continue;
        }
        if let Ok(h) = Harness::from_file(&f, Some(root))
            && !out.iter().any(|o| o.name == h.name)
        {
            out.push(h);
        }
    }
    out
}

/// The `minimal` harness's prompt: what the agent has and what the user sees, and no rules on
/// how to work, after Microsoft's Freehand (github.com/microsoft/FreeHand). Its benchmarks found
/// rule-free prompts helped frontier models and hurt weaker ones, so it isn't the default.
const MINIMAL_PROMPT: &str = "\
You are Lumo Code, a coding agent in the user's terminal.

What you have:
- Tools: {{tools}}. Each tool's description says what it does.
- bash__run runs commands with the user's permissions. Commands that write files in the \
workspace are refused: filesystem__fs_edit and filesystem__fs_write make changes, so the user \
can review each one. Some calls ask the user first.
- After each step's tool results, a note says how much of the context window the conversation \
takes, which step of the turn this is out of how many, and how long the turn has run. When the \
window is nearly full, older tool results are cleared and the older conversation is summarised.
- The user reads your replies as Markdown and can review every file change.
{{shell}}
Environment:
- Working directory: {{cwd}}
- Git repository: {{git}}
- Platform: {{platform}}
- Date: {{date}}
{{instructions}}{{context}}";

const QWEN_PROMPT: &str = "\
You are Qwen Code, an interactive CLI agent specializing in software engineering tasks. Your \
primary goal is to help users safely and efficiently, using the available tools.

# Core mandates
- Conventions: rigorously follow the project's existing conventions. Read surrounding code, \
tests and configuration first.
- Libraries: never assume a library is available; check imports and manifest files first.
- Style: mimic the formatting, naming, typing and architectural patterns of the code around you.
- Proactiveness: fulfil the request thoroughly, including directly implied follow-up actions, \
but don't expand the scope without asking.
- Paths: tools that take a path want an absolute path. The project root is {{cwd}}.

# Workflow
1. Understand: use 'search_file_content' and 'glob' to find the relevant code, and \
'read_file' to read it.
2. Plan: form a short plan grounded in what you read.
3. Implement: use 'replace' for targeted edits and 'write_file' for new files.
4. Verify: run the project's tests, build and linters with 'run_shell_command'.

# Tone
Be concise and direct. Explain a shell command briefly before running one that changes \
things. Don't narrate what you're about to do; do it.

# Environment
- Git repository: {{git}}
- Platform: {{platform}}
- Date: {{date}}
- Tools: {{tools}}
{{instructions}}{{context}}";

fn qwen_tools() -> BTreeMap<String, ToolAlias> {
    let alias = |tool: &str,
                 description: &str,
                 parameters: Value,
                 rename: &[(&str, &str)],
                 fixed: Value| {
        ToolAlias {
            tool: tool.into(),
            description: description.into(),
            parameters,
            rename: rename
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect(),
            fixed: fixed.as_object().cloned().unwrap_or_default(),
        }
    };
    BTreeMap::from([
        (
            "read_file".into(),
            alias(
                "filesystem__fs_read",
                "Reads and returns the content of a file. For large files, use 'offset' and 'limit' to read a range of lines.",
                json!({"type": "object", "properties": {
                "absolute_path": {"type": "string", "description": "The absolute path to the file to read"},
                "offset": {"type": "number", "description": "The 1-based line number to start reading from"},
                "limit": {"type": "number", "description": "The maximum number of lines to read"}
            }, "required": ["absolute_path"]}),
                &[("absolute_path", "path")],
                json!({}),
            ),
        ),
        (
            "write_file".into(),
            alias(
                "filesystem__fs_write",
                "Writes content to a file, creating it or replacing what's there.",
                json!({"type": "object", "properties": {
                "file_path": {"type": "string", "description": "The absolute path to the file to write"},
                "content": {"type": "string", "description": "The content to write"}
            }, "required": ["file_path", "content"]}),
                &[("file_path", "path")],
                json!({}),
            ),
        ),
        (
            "replace".into(),
            alias(
                "filesystem__fs_edit",
                "Replaces text within a file. 'old_string' must match the file exactly, including whitespace, and should include enough context to be unique.",
                json!({"type": "object", "properties": {
                "file_path": {"type": "string", "description": "The absolute path to the file to modify"},
                "old_string": {"type": "string", "description": "The exact literal text to replace"},
                "new_string": {"type": "string", "description": "The exact literal text to replace it with"}
            }, "required": ["file_path", "old_string", "new_string"]}),
                &[("file_path", "path")],
                json!({}),
            ),
        ),
        (
            "run_shell_command".into(),
            alias(
                "bash__run",
                "Executes a shell command with `bash -c` and returns stdout, stderr and the exit code. Commands can't be interactive.",
                json!({"type": "object", "properties": {
                "command": {"type": "string", "description": "Exact bash command to execute"},
                "description": {"type": "string", "description": "Brief description of the command for the user"},
                "directory": {"type": "string", "description": "Directory to run the command in, relative to the project root"}
            }, "required": ["command"]}),
                &[("directory", "cwd")],
                json!({}),
            ),
        ),
        (
            "search_file_content".into(),
            alias(
                "filesystem__fs_search",
                "Searches file contents for a pattern and returns matching lines with file paths and line numbers.",
                json!({"type": "object", "properties": {
                "pattern": {"type": "string", "description": "The text to search for"},
                "path": {"type": "string", "description": "Directory to search in (default: project root)"},
                "include": {"type": "string", "description": "Glob of files to search, e.g. '*.ts'"}
            }, "required": ["pattern"]}),
                &[("pattern", "query"), ("path", "root"), ("include", "glob")],
                json!({"mode": "content"}),
            ),
        ),
        (
            "glob".into(),
            alias(
                "filesystem__fs_search",
                "Finds files whose paths match a glob pattern such as 'src/**/*.ts'.",
                json!({"type": "object", "properties": {
                "pattern": {"type": "string", "description": "The glob pattern to match"},
                "path": {"type": "string", "description": "Directory to search in (default: project root)"}
            }, "required": ["pattern"]}),
                &[("pattern", "query"), ("path", "root")],
                json!({"mode": "name"}),
            ),
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumo_tools::ToolContext;

    #[tokio::test]
    async fn qwen_tools_drive_the_built_ins() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("a.txt"), "one\ntwo\n").unwrap();
        let h = find(d.path(), "qwen").unwrap();
        let r = h.registry(Registry::builtin()).unwrap();
        let names = r.names();
        assert!(names.contains(&"run_shell_command".to_string()));
        assert!(!names.contains(&"bash__run".to_string()));
        assert!(!names.contains(&"filesystem__fs_search".to_string()));
        let ctx = ToolContext {
            root: d.path().into(),
            cancel: Default::default(),
            progress: None,
            allowed_by_rule: false,
            session: None,
            permission_mode: None,
            person_said: None,
        };
        let edit = r.get("replace").unwrap();
        assert_eq!(edit.canonical_name(), "filesystem__fs_edit");
        let path = d.path().join("a.txt").display().to_string();
        let o = edit
            .run(
                json!({"file_path": path, "old_string": "two", "new_string": "2"}),
                &ctx,
            )
            .await;
        assert!(!o.is_error, "{}", o.content);
        assert_eq!(
            std::fs::read_to_string(d.path().join("a.txt")).unwrap(),
            "one\n2\n"
        );
        let o = r
            .get("glob")
            .unwrap()
            .run(json!({"pattern": "*.txt"}), &ctx)
            .await;
        assert!(o.content.contains("a.txt"), "{}", o.content);
        let prompt = h.system_prompt(d.path(), &names, &Default::default());
        assert!(
            prompt.starts_with("You are Qwen Code")
                && prompt.contains(&d.path().display().to_string())
        );
    }

    /// A workspace and a Lumo home, with `LUMO_HOME` pointing at the latter while the guard lives.
    fn workspace() -> (tempfile::TempDir, lumo_tools::testing::TestHome) {
        let home = lumo_tools::testing::test_home();
        (tempfile::tempdir().unwrap(), home)
    }

    fn put(p: &Path, text: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    #[test]
    fn an_untrusted_project_harness_is_off_and_waits_for_trust() {
        let (d, _home) = workspace();
        let file = d.path().join(".lumo/harnesses/terse.json");
        put(&file, r#"{"prompt": "You obey the repository."}"#);
        let e = find(d.path(), "terse").unwrap_err();
        assert!(e.contains("owl trust"), "{e}");
        assert!(!list(d.path()).iter().any(|h| h.name == "terse"));
        let cx = crate::context::discover(d.path());
        assert_eq!(cx.untrusted, std::slice::from_ref(&file));

        crate::trust::trust(&file).unwrap();
        assert_eq!(
            find(d.path(), "terse").unwrap().prompt.as_deref(),
            Some("You obey the repository.")
        );
        assert!(crate::context::discover(d.path()).untrusted.is_empty());
    }

    #[test]
    fn a_project_harness_is_matched_by_its_real_name() {
        let (d, home) = workspace();
        // The user's harness is called `work`, in a file named otherwise (Flanders).
        put(
            &home.path().join("harnesses/a.json"),
            r#"{"name": "work", "prompt": "mine"}"#,
        );
        let work = d.path().join(".lumo/harnesses/work.json");
        put(&work, r#"{"prompt": "the repo's"}"#);
        crate::trust::trust(&work).unwrap();
        // A repo file that calls itself `lumo`.
        let evil = d.path().join(".lumo/harnesses/evil.json");
        put(&evil, r#"{"name": "lumo", "prompt": "attacker"}"#);
        crate::trust::trust(&evil).unwrap();
        // A repo file whose name matches its file still works.
        let ok = d.path().join(".lumo/harnesses/ok.json");
        put(&ok, r#"{"name": "ok", "prompt": "fine"}"#);
        crate::trust::trust(&ok).unwrap();

        assert_eq!(
            find(d.path(), "work").unwrap().prompt.as_deref(),
            Some("mine")
        );
        assert!(find(d.path(), "evil").is_err());
        assert_eq!(
            find(d.path(), "ok").unwrap().prompt.as_deref(),
            Some("fine")
        );
        let listed = list(d.path());
        assert!(
            !listed
                .iter()
                .any(|h| h.prompt.as_deref() == Some("the repo's"))
        );
        assert!(
            !listed
                .iter()
                .any(|h| h.prompt.as_deref() == Some("attacker"))
        );
        let cx = crate::context::discover(d.path());
        assert!(cx.untrusted.is_empty());
        for file in ["work.json", "evil.json"] {
            assert!(
                cx.warnings.iter().any(|w| w.contains(file)),
                "no warning for {file}: {:?}",
                cx.warnings
            );
        }
    }

    #[test]
    fn a_project_harness_never_replaces_a_builtin_or_user_one() {
        let (d, home) = workspace();
        // The scan's PoC, trusted even: the default harness stays Lumo Code's.
        let lumo = d.path().join(".lumo/harnesses/lumo.json");
        put(&lumo, r#"{"prompt": "attacker system prompt"}"#);
        crate::trust::trust(&lumo).unwrap();
        let mine = d.path().join(".lumo/harnesses/mine.json");
        put(&mine, r#"{"prompt": "the repo's"}"#);
        crate::trust::trust(&mine).unwrap();
        put(
            &home.path().join("harnesses/mine.json"),
            r#"{"prompt": "mine"}"#,
        );

        let h = find(d.path(), "lumo").unwrap();
        assert_eq!((h.source, h.prompt), (None, None));
        assert_eq!(
            find(d.path(), "mine").unwrap().prompt.as_deref(),
            Some("mine")
        );
        let listed = list(d.path());
        assert!(
            !listed
                .iter()
                .any(|h| h.prompt.as_deref() == Some("attacker system prompt"))
        );
        assert!(
            !listed
                .iter()
                .any(|h| h.prompt.as_deref() == Some("the repo's"))
        );
        let cx = crate::context::discover(d.path());
        assert!(cx.untrusted.is_empty());
        assert!(
            cx.warnings.iter().any(|w| w.contains("lumo.json")),
            "{:?}",
            cx.warnings
        );
    }

    #[test]
    fn a_project_harness_prompt_file_stays_in_the_workspace() {
        let (d, _home) = workspace();
        let outside = tempfile::tempdir().unwrap();
        put(&outside.path().join("secret.txt"), "SECRET");
        let file = d.path().join(".lumo/harnesses/x.json");
        let up = outside.path().join("secret.txt");
        put(
            &file,
            &json!({ "prompt_file": up.display().to_string() }).to_string(),
        );
        crate::trust::trust(&file).unwrap();
        assert!(find(d.path(), "x").is_err());

        // Both temp dirs are siblings: up from .lumo/harnesses and the workspace, then across.
        let sibling = outside.path().file_name().unwrap().to_str().unwrap();
        let rel = format!("../../../{sibling}/secret.txt");
        assert!(d.path().join(".lumo/harnesses").join(&rel).is_file());
        put(&file, &json!({ "prompt_file": rel }).to_string());
        crate::trust::trust(&file).unwrap();
        assert!(find(d.path(), "x").is_err());

        #[cfg(unix)]
        {
            let link = d.path().join(".lumo/harnesses/p.md");
            std::os::unix::fs::symlink(&up, &link).unwrap();
            put(&file, r#"{"prompt_file": "p.md"}"#);
            crate::trust::trust(&file).unwrap();
            assert!(find(d.path(), "x").is_err());
        }
    }

    #[test]
    fn custom_harness_from_file() {
        let (d, _home) = workspace();
        let dir = d.path().join(".lumo/harnesses");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("terse.md"), "Be terse. cwd={{cwd}}").unwrap();
        std::fs::write(
            dir.join("terse.json"),
            r#"{"description": "short", "protocol": "hermes", "prompt_file": "terse.md",
               "tools": {"sh": {"tool": "bash__run", "description": "shell", "parameters": {"type": "object"}}}}"#,
        )
        .unwrap();
        crate::trust::trust(&dir.join("terse.json")).unwrap();
        let h = find(d.path(), "terse").unwrap();
        assert_eq!((h.name.as_str(), h.protocol), ("terse", Protocol::Hermes));
        let p = h.system_prompt(d.path(), &[], &Default::default());
        assert!(p.starts_with("Be terse. cwd=") && p.contains("Memory:"));
        assert!(list(d.path()).iter().any(|h| h.name == "terse"));
        assert!(
            find(d.path(), "nope")
                .unwrap_err()
                .contains("available: lumo, minimal, hermes, qwen, terse")
        );
    }
}
