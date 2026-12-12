//! `skills__load`: read a skill's `SKILL.md` (and files it bundles) on demand, so only the
//! one-line descriptions of skills cost context up front.

use std::path::PathBuf;

use futures::FutureExt;
use futures::future::BoxFuture;
use lumo_llm::ToolSpec;
use serde_json::{Value, json};

use crate::path::resolve;
use crate::{Effect, Tool, ToolContext, ToolOutput, str_arg};

pub const MAX_BYTES: usize = 64 * 1024;
const MAX_LISTED: usize = 50;

#[derive(Debug, Clone, PartialEq)]
pub struct SkillInfo {
    pub name: String,
    pub description: String,
    /// The directory holding `SKILL.md`.
    pub dir: PathBuf,
    /// For skills that ship inside Lumo Code: their files as (path, text), `SKILL.md` first.
    /// When set, `dir` isn't read.
    pub builtin: &'static [(&'static str, &'static str)],
}

pub struct LoadSkill {
    pub skills: Vec<SkillInfo>,
}

impl Tool for LoadSkill {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "skills__load".into(),
            description: "Load a skill's instructions (its SKILL.md) before doing a task the skill covers. \
                Pass `file` to read another file the skill bundles, such as a script or template, by its \
                path inside the skill."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "name": {
                        "type": "string",
                        "enum": self.skills.iter().map(|s| s.name.clone()).collect::<Vec<_>>(),
                    },
                    "file": { "type": "string", "description": "A file inside the skill (default SKILL.md)" }
                },
                "required": ["name"]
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
        let name = args.get("name").and_then(Value::as_str).unwrap_or("?");
        match args.get("file").and_then(Value::as_str) {
            Some(f) => format!("{name}/{f}"),
            None => name.to_string(),
        }
    }

    fn run<'a>(&'a self, args: Value, _ctx: &'a ToolContext) -> BoxFuture<'a, ToolOutput> {
        async move { self.load(&args).unwrap_or_else(ToolOutput::error) }.boxed()
    }
}

impl LoadSkill {
    fn load(&self, args: &Value) -> Result<ToolOutput, String> {
        let name = str_arg(args, "name")?;
        let skill = self
            .skills
            .iter()
            .find(|s| s.name == name)
            .ok_or_else(|| format!("no skill named `{name}`"))?;
        let file = args
            .get("file")
            .and_then(Value::as_str)
            .unwrap_or("SKILL.md");
        let text = if skill.builtin.is_empty() {
            let path = resolve(&skill.dir, file)?;
            std::fs::read_to_string(&path).map_err(|e| format!("{file}: {e}"))?
        } else {
            let found = skill.builtin.iter().find(|(f, _)| *f == file);
            found
                .ok_or_else(|| format!("{file}: no such file in this skill"))?
                .1
                .to_string()
        };
        let cut = text.len() > MAX_BYTES;
        let text = if cut {
            let mut end = MAX_BYTES;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            &text[..end]
        } else {
            &text[..]
        };
        let mut content = format!("<skill name=\"{name}\" file=\"{file}\">\n{text}\n</skill>\n");
        if cut {
            content.push_str("(the rest of the file was cut to fit)\n");
        }
        if file == "SKILL.md" {
            let others = match skill.builtin {
                [] => bundled(&skill.dir),
                files => (files.iter().skip(1)).map(|(f, _)| f.to_string()).collect(),
            };
            if !others.is_empty() {
                content.push_str(&format!(
                    "Other files in this skill (read them with skills__load and `file`): {}\n",
                    others.join(", ")
                ));
            }
        }
        Ok(ToolOutput::ok(content, format!("loaded {name}/{file}")))
    }
}

fn bundled(dir: &std::path::Path) -> Vec<String> {
    let mut out: Vec<String> = ignore::WalkBuilder::new(dir)
        .build()
        .flatten()
        .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
        .filter_map(|e| {
            let rel = e
                .path()
                .strip_prefix(dir)
                .ok()?
                .to_string_lossy()
                .replace('\\', "/");
            (rel != "SKILL.md").then_some(rel)
        })
        .take(MAX_LISTED)
        .collect();
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn loads_skill_and_bundled_files_but_not_outside() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("release");
        std::fs::create_dir_all(dir.join("scripts")).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            "---\nname: release\n---\nRun the script.",
        )
        .unwrap();
        std::fs::write(dir.join("scripts/bump.sh"), "echo bump").unwrap();
        std::fs::write(d.path().join("secret"), "no").unwrap();
        let tool = LoadSkill {
            skills: vec![SkillInfo {
                name: "release".into(),
                description: "cut a release".into(),
                dir,
                builtin: &[],
            }],
        };
        let ctx = ToolContext {
            root: d.path().into(),
            cancel: Default::default(),
            progress: None,
            allowed_by_rule: false,
            session: None,
            permission_mode: None,
            person_said: None,
        };
        let o = tool.run(json!({"name": "release"}), &ctx).await;
        assert!(o.content.contains("Run the script.") && o.content.contains("scripts/bump.sh"));
        let o = tool
            .run(json!({"name": "release", "file": "scripts/bump.sh"}), &ctx)
            .await;
        assert!(o.content.contains("echo bump"));
        let o = tool
            .run(json!({"name": "release", "file": "../secret"}), &ctx)
            .await;
        assert!(o.is_error);
    }

    #[tokio::test]
    async fn loads_builtin_skills_from_the_binary() {
        let tool = LoadSkill {
            skills: vec![SkillInfo {
                name: "setup".into(),
                description: "set things up".into(),
                dir: PathBuf::new(),
                builtin: &[("SKILL.md", "Read the guide."), ("guide.md", "The guide.")],
            }],
        };
        let ctx = ToolContext {
            root: PathBuf::from("/nonexistent"),
            cancel: Default::default(),
            progress: None,
            allowed_by_rule: false,
            session: None,
            permission_mode: None,
            person_said: None,
        };
        let o = tool.run(json!({"name": "setup"}), &ctx).await;
        assert!(o.content.contains("Read the guide.") && o.content.contains(": guide.md"));
        let o = tool
            .run(json!({"name": "setup", "file": "guide.md"}), &ctx)
            .await;
        assert!(o.content.contains("The guide."));
        let o = tool
            .run(json!({"name": "setup", "file": "../etc"}), &ctx)
            .await;
        assert!(o.is_error);
    }
}
