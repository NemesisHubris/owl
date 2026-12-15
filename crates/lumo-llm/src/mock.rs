//! Deterministic offline provider for development, demos and tests.
//!
//! - A user message containing `!tool <name> <json-args>` makes the mock call that tool.
//!   Several `!tool` lines produce several calls in one turn.
//! - After tool results, the mock summarises them and stops.
//! - Anything else gets a short markdown reply, streamed word by word.
//!
//! With a [`MockScript`] (`LUMO_MOCK_SCRIPT`), prompts containing a turn's words get that turn's
//! replies and tool calls instead, one step per model call, for recording screenshots and demos.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use tokio::sync::mpsc;

use crate::{
    ChatMessage, ChatRequest, EventRx, FinishReason, Provider, StreamEvent, ToolCall, Usage,
};

/// Scripted replies, e.g.
/// `{"show_as": {"provider": "lumo", "model": "lumo-lite", "encrypted": true},
///   "turns": [{"when": ["fix"], "steps": [{"say": "Reading it.", "tools": [
///     {"name": "filesystem__fs_read", "args": {"path": "src/lib.rs"}}]}, {"say": "Done."}]}]}`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct MockScript {
    #[serde(default)]
    pub show_as: ShowAs,
    #[serde(default)]
    pub turns: Vec<ScriptTurn>,
}

/// How the session presents itself, so screenshots look like a real one.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ShowAs {
    pub provider: Option<String>,
    pub model: Option<String>,
    #[serde(default)]
    pub encrypted: bool,
    pub account: Option<String>,
    pub plan: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ScriptTurn {
    /// Used for a prompt containing any of these (case-insensitive).
    pub when: Vec<String>,
    /// One per model call: the first answers the prompt, the next the tool results, and so on.
    pub steps: Vec<ScriptStep>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ScriptStep {
    #[serde(default)]
    pub say: String,
    #[serde(default)]
    pub tools: Vec<ScriptTool>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ScriptTool {
    pub name: String,
    #[serde(default)]
    pub args: serde_json::Value,
}

impl MockScript {
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    fn turn(&self, prompt: &str) -> Option<&ScriptTurn> {
        let prompt = prompt.to_lowercase();
        self.turns
            .iter()
            .find(|t| t.when.iter().any(|w| prompt.contains(&w.to_lowercase())))
    }
}

#[derive(Debug, Clone)]
pub struct MockProvider {
    delay: Duration,
    script: Option<Arc<MockScript>>,
}

impl Default for MockProvider {
    fn default() -> Self {
        Self {
            delay: Duration::from_millis(12),
            script: None,
        }
    }
}

impl MockProvider {
    pub fn instant() -> Self {
        Self {
            delay: Duration::ZERO,
            script: None,
        }
    }

    pub fn scripted(script: MockScript) -> Self {
        Self {
            delay: Duration::from_millis(25),
            script: Some(Arc::new(script)),
        }
    }
}

/// The scripted step for this request, if the script has a turn for the latest prompt.
fn scripted(script: &MockScript, req: &ChatRequest) -> Option<(String, Vec<ToolCall>)> {
    let at = req
        .messages
        .iter()
        .rposition(|m| matches!(m, ChatMessage::User { .. }))?;
    let ChatMessage::User { content, .. } = &req.messages[at] else {
        return None;
    };
    if content.starts_with("You are compacting a conversation") {
        return None;
    }
    let turn = script.turn(content)?;
    let n = req.messages[at..]
        .iter()
        .filter(|m| matches!(m, ChatMessage::Assistant { .. }))
        .count();
    let Some(step) = turn.steps.get(n) else {
        return Some((String::new(), vec![]));
    };
    let calls = step
        .tools
        .iter()
        .enumerate()
        .map(|(i, t)| ToolCall {
            id: format!("mock_{n}_{i}"),
            name: t.name.clone(),
            arguments: t.args.to_string(),
        })
        .collect();
    Some((step.say.clone(), calls))
}

fn plan(req: &ChatRequest) -> (String, Vec<ToolCall>) {
    let tool_results: Vec<&str> = req
        .messages
        .iter()
        .rev()
        .map_while(|m| match m {
            ChatMessage::Tool { content, .. } => Some(content.as_str()),
            _ => None,
        })
        .collect();
    if !tool_results.is_empty() {
        let mut text = format!("I ran {} tool call(s). ", tool_results.len());
        for r in tool_results.iter().rev() {
            let first = r
                .lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(80)
                .collect::<String>();
            text.push_str(&format!(
                "\n\n- `{}` … ({} bytes)",
                first.replace('`', "'"),
                r.len()
            ));
        }
        return (text, vec![]);
    }

    let last_user = req.messages.iter().rev().find_map(|m| match m {
        ChatMessage::User { content, images } => Some((content.as_str(), images)),
        _ => None,
    });
    let Some((user, images)) = last_user else {
        return ("Hello from the mock provider.".into(), vec![]);
    };
    if user.starts_with("You are compacting a conversation") {
        let request = user
            .lines()
            .find_map(|l| l.strip_prefix("User: "))
            .unwrap_or("(none)");
        return (
            format!("1. Primary request and intent — {request}\n5. Current state — mock summary."),
            vec![],
        );
    }

    let calls: Vec<ToolCall> = user
        .lines()
        .filter_map(|l| l.trim().strip_prefix("!tool "))
        .enumerate()
        .map(|(i, rest)| {
            let (name, args) = rest.split_once(' ').unwrap_or((rest, "{}"));
            ToolCall {
                id: format!("mock_{i}"),
                name: name.trim().into(),
                arguments: args.trim().into(),
            }
        })
        .collect();
    if !calls.is_empty() {
        return ("Let me do that.".into(), calls);
    }

    let seen = match images.as_slice() {
        [] => String::new(),
        imgs => format!(
            " and attached {}",
            imgs.iter()
                .map(|i| format!(
                    "an image ({}, {} bytes)",
                    i.media_type,
                    i.data.len() / 4 * 3
                ))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    let text = format!(
        "## Mock reply\n\nYou said: *{}*{seen}\n\nThis is the **mock** provider, so no model was called. \
         Try `!tool filesystem__fs_search {{\"query\":\"**/*.rs\",\"mode\":\"name\"}}`.\n\n```rust\nfn main() {{\n    println!(\"hello from lumo\");\n}}\n```\n",
        user.lines().next().unwrap_or("").trim()
    );
    (text, vec![])
}

impl Provider for MockProvider {
    fn id(&self) -> &str {
        self.script
            .as_ref()
            .and_then(|s| s.show_as.provider.as_deref())
            .unwrap_or("mock")
    }

    fn encrypted(&self) -> bool {
        self.script.as_ref().is_some_and(|s| s.show_as.encrypted)
    }

    fn stream(&self, request: ChatRequest) -> EventRx {
        let (tx, rx) = mpsc::channel(64);
        let delay = self.delay;
        let script = self.script.clone();
        tokio::spawn(async move {
            let (text, calls) = script
                .as_deref()
                .and_then(|s| scripted(s, &request))
                .unwrap_or_else(|| plan(&request));
            let _ = tx.send(Ok(StreamEvent::Model(request.model.clone()))).await;
            let mut words = 0u64;
            for piece in text.split_inclusive(' ') {
                words += 1;
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                if tx
                    .send(Ok(StreamEvent::Text(piece.to_string())))
                    .await
                    .is_err()
                {
                    return;
                }
            }
            for c in &calls {
                let _ = tx
                    .send(Ok(StreamEvent::ToolCallStarted {
                        id: c.id.clone(),
                        name: c.name.clone(),
                    }))
                    .await;
            }
            let _ = tx
                .send(Ok(StreamEvent::Usage(Usage {
                    prompt_tokens: Some(request.messages.iter().map(msg_len).sum::<u64>() / 4),
                    completion_tokens: Some(words),
                    remaining_limits: None,
                    ..Default::default()
                })))
                .await;
            let reason = if calls.is_empty() {
                FinishReason::Stop
            } else {
                FinishReason::ToolCalls
            };
            let _ = tx
                .send(Ok(StreamEvent::Finish {
                    reason,
                    tool_calls: calls,
                }))
                .await;
        });
        rx
    }
}

fn msg_len(m: &ChatMessage) -> u64 {
    match m {
        ChatMessage::System { content } => content.len() as u64,
        ChatMessage::User { content, images } => {
            (content.len() + images.iter().map(|i| i.data.len()).sum::<usize>()) as u64
        }
        ChatMessage::Assistant { content, .. } => content.len() as u64,
        ChatMessage::Tool { content, .. } => content.len() as u64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(messages: Vec<ChatMessage>) -> ChatRequest {
        ChatRequest {
            model: "lumo-lite".into(),
            messages,
            tools: vec![],
            server_tools: vec![],
            reasoning: false,
            no_tool_calls: false,
        }
    }

    #[test]
    fn script_steps_through_a_turn() {
        let script: MockScript = serde_json::from_str(
            r#"{"show_as": {"provider": "lumo", "encrypted": true},
                "turns": [{"when": ["Fix"], "steps": [
                  {"say": "Reading.", "tools": [{"name": "filesystem__fs_read", "args": {"path": "a.rs"}}]},
                  {"say": "Done."}]}]}"#,
        )
        .unwrap();
        let p = MockProvider::scripted(script.clone());
        assert_eq!((p.id(), p.encrypted()), ("lumo", true));

        let mut msgs = vec![ChatMessage::user("please fix the test")];
        let (text, calls) = scripted(&script, &request(msgs.clone())).unwrap();
        assert_eq!(text, "Reading.");
        assert_eq!(calls[0].name, "filesystem__fs_read");
        assert_eq!(calls[0].arguments, r#"{"path":"a.rs"}"#);

        msgs.push(ChatMessage::Assistant {
            images: vec![],
            content: text,
            tool_calls: calls.clone(),
            reasoning: None,
        });
        msgs.push(ChatMessage::Tool {
            tool_call_id: calls[0].id.clone(),
            content: "fn a() {}".into(),
        });
        let (text, calls) = scripted(&script, &request(msgs)).unwrap();
        assert_eq!((text.as_str(), calls.len()), ("Done.", 0));

        assert!(scripted(&script, &request(vec![ChatMessage::user("hello")])).is_none());
    }
}
