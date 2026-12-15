//! The Hermes tool-calling protocol, for models trained on it or served without native tool
//! calls: the tools are described in the system prompt, the model writes
//! `<tool_call>{"name": …, "arguments": …}</tool_call>` in its reply, and results go back as
//! `<tool_response>` blocks.

use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::{ChatMessage, ChatRequest, EventRx, FinishReason, Provider, StreamEvent, ToolCall};

const OPEN: &str = "<tool_call>";
const CLOSE: &str = "</tool_call>";

pub struct HermesProvider {
    pub inner: Arc<dyn Provider>,
}

impl Provider for HermesProvider {
    fn id(&self) -> &str {
        self.inner.id()
    }

    fn encrypted(&self) -> bool {
        self.inner.encrypted()
    }

    fn server_image_tools(&self) -> bool {
        self.inner.server_image_tools()
    }

    fn privacy_guard(&self) -> bool {
        self.inner.privacy_guard()
    }

    fn privacy_ml(&self) -> bool {
        self.inner.privacy_ml()
    }

    fn privacy_report(&self) -> Vec<(String, usize)> {
        self.inner.privacy_report()
    }

    fn privacy_reveal(&self, placeholder: &str, reason: &str) -> Result<String, String> {
        self.inner.privacy_reveal(placeholder, reason)
    }

    fn set_privacy_guard(&self, on: bool) -> bool {
        self.inner.set_privacy_guard(on)
    }

    fn effort(&self) -> Option<String> {
        self.inner.effort()
    }

    fn set_effort(&self, level: &str) -> bool {
        self.inner.set_effort(level)
    }

    fn models(&self) -> crate::ModelsFuture {
        self.inner.models()
    }

    fn stream(&self, request: ChatRequest) -> EventRx {
        let mut inner = self.inner.stream(to_text_protocol(request));
        let (tx, rx) = mpsc::channel(64);
        tokio::spawn(async move {
            let mut filter = Filter::default();
            while let Some(ev) = inner.recv().await {
                let ev = match ev {
                    Ok(StreamEvent::Text(t)) => {
                        let shown = filter.push(&t);
                        if shown.is_empty() {
                            continue;
                        }
                        Ok(StreamEvent::Text(shown))
                    }
                    Ok(StreamEvent::Finish {
                        reason,
                        mut tool_calls,
                    }) => {
                        let (rest, calls) = std::mem::take(&mut filter).finish();
                        if !rest.is_empty() && tx.send(Ok(StreamEvent::Text(rest))).await.is_err() {
                            return;
                        }
                        let reason = if calls.is_empty() {
                            reason
                        } else {
                            FinishReason::ToolCalls
                        };
                        tool_calls.extend(calls);
                        Ok(StreamEvent::Finish { reason, tool_calls })
                    }
                    other => other,
                };
                if tx.send(ev).await.is_err() {
                    return;
                }
            }
        });
        rx
    }
}

/// Move the tools into the system prompt and turn tool calls and results into text.
pub fn to_text_protocol(mut request: ChatRequest) -> ChatRequest {
    let tools: Vec<Value> = request
        .tools
        .drain(..)
        .map(|t| {
            json!({ "type": "function", "function": {
                "name": t.name, "description": t.description, "parameters": t.parameters,
            }})
        })
        .collect();
    let preamble = format!(
        "You are a function calling AI model. You are provided with function signatures within \
         <tools></tools> XML tags. You may call one or more functions to assist with the user \
         query. Don't make assumptions about what values to plug into functions. For each \
         function call return a json object with function name and arguments within \
         <tool_call></tool_call> XML tags as follows:\n\
         <tool_call>\n{{\"name\": <function-name>, \"arguments\": <args-dict>}}\n</tool_call>\n\
         Results come back inside <tool_response></tool_response> tags.\n\
         <tools>\n{}\n</tools>",
        tools
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
    );
    let mut names = std::collections::HashMap::new();
    let mut out: Vec<ChatMessage> = Vec::new();
    for m in request.messages {
        match m {
            ChatMessage::System { content } if !tools.is_empty() => out.push(ChatMessage::System {
                content: format!("{content}\n\n{preamble}"),
            }),
            ChatMessage::Assistant {
                content,
                tool_calls,
                ..
            } => {
                let mut text = content;
                for c in &tool_calls {
                    names.insert(c.id.clone(), c.name.clone());
                    let args: Value = serde_json::from_str(&c.arguments)
                        .unwrap_or(Value::String(c.arguments.clone()));
                    if !text.is_empty() && !text.ends_with('\n') {
                        text.push('\n');
                    }
                    text.push_str(&format!(
                        "{OPEN}\n{}\n{CLOSE}",
                        json!({ "name": c.name, "arguments": args })
                    ));
                }
                out.push(ChatMessage::Assistant {
                    content: text,
                    tool_calls: vec![],
                    reasoning: None,
                    images: vec![],
                });
            }
            ChatMessage::Tool {
                tool_call_id,
                content,
            } => {
                let name = names.get(&tool_call_id).cloned().unwrap_or_default();
                let block = format!(
                    "<tool_response>\n{}\n</tool_response>",
                    json!({ "name": name, "content": content })
                );
                match out.last_mut() {
                    Some(ChatMessage::User { content, images })
                        if images.is_empty() && content.starts_with("<tool_response>") =>
                    {
                        content.push('\n');
                        content.push_str(&block);
                    }
                    _ => out.push(ChatMessage::User {
                        content: block,
                        images: vec![],
                    }),
                }
            }
            other => out.push(other),
        }
    }
    request.messages = out;
    request
}

/// Separates `<tool_call>` blocks from the text shown to the user, as it streams.
#[derive(Default)]
struct Filter {
    pending: String,
    inside: bool,
    calls: Vec<String>,
}

impl Filter {
    fn push(&mut self, chunk: &str) -> String {
        self.pending.push_str(chunk);
        let mut shown = String::new();
        loop {
            if self.inside {
                let Some(end) = self.pending.find(CLOSE) else {
                    return shown;
                };
                self.calls.push(self.pending[..end].trim().to_string());
                self.pending.drain(..end + CLOSE.len());
                self.inside = false;
            } else if let Some(start) = self.pending.find(OPEN) {
                shown.push_str(&self.pending[..start]);
                self.pending.drain(..start + OPEN.len());
                self.inside = true;
            } else {
                // Hold back a tail that could be the start of `<tool_call>`.
                let keep = (1..OPEN.len())
                    .rev()
                    .find(|&n| self.pending.ends_with(&OPEN[..n]))
                    .unwrap_or(0);
                let cut = self.pending.len() - keep;
                shown.push_str(&self.pending[..cut]);
                self.pending.drain(..cut);
                return shown;
            }
        }
    }

    fn finish(mut self) -> (String, Vec<ToolCall>) {
        if self.inside {
            self.calls
                .push(std::mem::take(&mut self.pending).trim().to_string());
        }
        let calls = self
            .calls
            .iter()
            .enumerate()
            .map(|(i, raw)| {
                let v: Value = serde_json::from_str(raw).unwrap_or(Value::Null);
                let arguments = match &v["arguments"] {
                    Value::String(s) => s.clone(),
                    Value::Null => "{}".into(),
                    a => a.to_string(),
                };
                ToolCall {
                    id: format!("call_{}_{i}", crate::short_id()),
                    name: v["name"]
                        .as_str()
                        .unwrap_or("invalid_tool_call")
                        .to_string(),
                    arguments: if v.is_null() { raw.clone() } else { arguments },
                }
            })
            .collect();
        (self.pending, calls)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ToolSpec;

    #[test]
    fn filter_hides_calls_split_across_chunks() {
        let mut f = Filter::default();
        let mut shown = String::new();
        for chunk in [
            "Let me look.\n<tool",
            "_call>\n{\"name\": \"read\", \"argu",
            "ments\": {\"path\": \"a.rs\"}}\n</tool_call>",
            " done <",
        ] {
            shown.push_str(&f.push(chunk));
        }
        let (rest, calls) = f.finish();
        assert_eq!(format!("{shown}{rest}"), "Let me look.\n done <");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "read");
        assert_eq!(calls[0].arguments, r#"{"path":"a.rs"}"#);
    }

    #[test]
    fn history_becomes_text() {
        let req = ChatRequest {
            model: "m".into(),
            messages: vec![
                ChatMessage::System {
                    content: "sys".into(),
                },
                ChatMessage::user("hi"),
                ChatMessage::Assistant {
                    images: vec![],
                    content: "ok".into(),
                    tool_calls: vec![ToolCall {
                        id: "1".into(),
                        name: "read".into(),
                        arguments: r#"{"path":"a"}"#.into(),
                    }],
                    reasoning: None,
                },
                ChatMessage::Tool {
                    tool_call_id: "1".into(),
                    content: "text".into(),
                },
            ],
            tools: vec![ToolSpec {
                name: "read".into(),
                description: "Read".into(),
                parameters: json!({"type": "object"}),
            }],
            server_tools: vec![],
            reasoning: false,
            no_tool_calls: false,
        };
        let r = to_text_protocol(req);
        assert!(r.tools.is_empty());
        let ChatMessage::System { content } = &r.messages[0] else {
            panic!()
        };
        assert!(content.starts_with("sys\n\n") && content.contains(r#""name":"read""#));
        let ChatMessage::Assistant {
            content,
            tool_calls,
            ..
        } = &r.messages[2]
        else {
            panic!()
        };
        assert!(tool_calls.is_empty());
        assert_eq!(
            content,
            "ok\n<tool_call>\n{\"arguments\":{\"path\":\"a\"},\"name\":\"read\"}\n</tool_call>"
        );
        let ChatMessage::User { content, .. } = &r.messages[3] else {
            panic!()
        };
        assert_eq!(
            content,
            "<tool_response>\n{\"content\":\"text\",\"name\":\"read\"}\n</tool_response>"
        );
    }
}
