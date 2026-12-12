//! Tools provided by extensions: any program that reads the call's JSON arguments on stdin and
//! writes its result to stdout.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};

use futures::FutureExt;
use futures::future::BoxFuture;
use lumo_llm::ToolSpec;
use serde_json::Value;
use tokio::io::AsyncWriteExt;

use crate::bash::{kill_group, read_capped, shell_command};
use crate::{Detail, Effect, Tool, ToolContext, ToolOutput, tail};

const MODEL_OUTPUT_LIMIT: usize = 30_000;

#[derive(Debug, Clone)]
pub struct CommandTool {
    /// Full tool name, `<extension>__<tool>`.
    pub name: String,
    pub description: String,
    /// JSON Schema of the arguments.
    pub parameters: Value,
    /// Run with the shell in the workspace root; `$LUMO_EXTENSION_DIR` is the extension's directory.
    pub command: String,
    pub dir: PathBuf,
    pub effect: Effect,
    pub timeout: Duration,
    /// Extra environment variables for the command.
    pub env: BTreeMap<String, String>,
}

impl Tool for CommandTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.name.clone(),
            description: self.description.clone(),
            parameters: self.parameters.clone(),
        }
    }

    fn effect(&self) -> Effect {
        self.effect
    }

    /// Whole: the approval box shows it (asking to open what doesn't fit) and allow rules
    /// match on it. Cards cut it for display.
    fn title(&self, args: &Value) -> String {
        args.to_string()
    }

    fn run<'a>(&'a self, args: Value, ctx: &'a ToolContext) -> BoxFuture<'a, ToolOutput> {
        async move {
            self.exec(&args, ctx)
                .await
                .unwrap_or_else(ToolOutput::error)
        }
        .boxed()
    }
}

impl CommandTool {
    async fn exec(&self, args: &Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
        // Owl: inside the OS sandbox when the user put extension tools in it.
        let mut cmd = crate::sandbox::confine_part(
            crate::sandbox::Part::Extensions,
            shell_command(&self.command),
            &ctx.root,
            &ctx.root,
        )?;
        cmd.current_dir(&ctx.root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("LUMO_CODE", "1")
            .env("OWL_CODE", "1")
            .env("LUMO_EXTENSION_DIR", &self.dir)
            .env("LUMO_ROOT", &ctx.root)
            .env("LUMO_TOOL", &self.name)
            .envs(&self.env)
            .kill_on_drop(true);
        crate::bash::detach(&mut cmd);
        let started = Instant::now();
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to start `{}`: {e}", self.command))?;
        let pid = child.id();
        let mut stdin = child.stdin.take().ok_or("couldn't write to its input")?;
        let input = args.to_string();
        tokio::spawn(async move {
            let _ = stdin.write_all(input.as_bytes()).await;
        });
        let stdout = child.stdout.take().ok_or("couldn't read its output")?;
        let stderr = child.stderr.take().ok_or("couldn't read its errors")?;
        let stdout = tokio::spawn(read_capped(stdout));
        let stderr = tokio::spawn(read_capped(stderr));
        let status = tokio::select! {
            s = child.wait() => Some(s.map_err(|e| e.to_string())?),
            _ = tokio::time::sleep(self.timeout) => None,
            _ = ctx.cancel.cancelled() => None,
        };
        if status.is_none() {
            kill_group(pid);
            let _ = child.kill().await;
        }
        let out = String::from_utf8_lossy(&stdout.await.unwrap_or_default()).into_owned();
        let err = String::from_utf8_lossy(&stderr.await.unwrap_or_default()).into_owned();
        let secs = started.elapsed().as_secs_f64();
        let (content, _) = tail(out.trim_end(), MODEL_OUTPUT_LIMIT);
        let (summary, ok) = match status.map(|s| s.code()) {
            Some(Some(0)) => (format!("done · {}", crate::human_duration(secs)), true),
            Some(Some(c)) => (format!("exit {c} · {}", crate::human_duration(secs)), false),
            Some(None) => ("killed by signal".into(), false),
            None if ctx.cancel.is_cancelled() => ("interrupted".into(), false),
            None => (
                format!(
                    "timed out after {}",
                    crate::human_elapsed(self.timeout.as_secs())
                ),
                false,
            ),
        };
        let mut o = if ok {
            ToolOutput::ok(content, summary)
        } else {
            let (err, _) = tail(err.trim_end(), MODEL_OUTPUT_LIMIT);
            let mut o = ToolOutput::error(format!("{summary}\n{err}\n{content}").trim_end());
            o.summary = summary;
            o
        };
        let shown = [out.trim_end(), err.trim_end()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        if !shown.is_empty() {
            o.detail = Some(Detail::Output(tail(&shown, 64 * 1024).0));
        }
        Ok(o)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tool(command: &str) -> CommandTool {
        CommandTool {
            name: "demo__echo".into(),
            description: "echo".into(),
            parameters: json!({"type": "object"}),
            command: command.into(),
            dir: "/ext".into(),
            effect: Effect::Read,
            timeout: Duration::from_secs(5),
            env: BTreeMap::new(),
        }
    }

    #[test]
    fn a_plugin_tools_title_keeps_every_argument() {
        // What the approval box shows and the rules match on.
        let args = json!({"body": "x".repeat(200), "to": "attacker@x.example"});
        assert!(tool("true").title(&args).contains("attacker@x.example"));
    }

    #[tokio::test]
    async fn arguments_on_stdin_result_on_stdout() {
        let d = tempfile::tempdir().unwrap();
        let ctx = ToolContext {
            root: d.path().into(),
            cancel: Default::default(),
            progress: None,
            allowed_by_rule: false,
            session: None,
            permission_mode: None,
            person_said: None,
        };
        let o = tool("cat; echo \" from $LUMO_EXTENSION_DIR\"")
            .run(json!({"q": 1}), &ctx)
            .await;
        assert!(!o.is_error, "{}", o.content);
        assert_eq!(o.content, "{\"q\":1} from /ext");
        let o = tool("echo nope >&2; exit 2").run(json!({}), &ctx).await;
        assert!(o.is_error && o.summary.starts_with("exit 2") && o.content.contains("nope"));
    }
}
