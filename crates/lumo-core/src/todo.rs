//! `todo__write`: the task list the model keeps for a piece of work with several steps. Each call
//! gives the whole list; the screen shows it under the conversation and ticks steps off as the
//! model reports them. It changes nothing on disk, so it needs no approval and works in plan
//! mode. Subagents don't get it. Owl addition.

use futures::FutureExt;
use futures::future::BoxFuture;
use lumo_llm::ToolSpec;
use lumo_tools::{Effect, Tool, ToolContext, ToolOutput};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const NAME: &str = "todo__write";
/// Items in a list, and characters in one item.
pub const MAX_ITEMS: usize = 30;
const MAX_CHARS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pending,
    InProgress,
    Completed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub content: String,
    pub status: Status,
}

/// The list in a call's arguments, checked: `Err` says what is wrong, for the model.
pub fn parse(args: &Value) -> Result<Vec<Item>, String> {
    let list = args
        .get("todos")
        .and_then(Value::as_array)
        .ok_or("missing `todos`: a list of {content, status}")?;
    if list.len() > MAX_ITEMS {
        return Err(format!("at most {MAX_ITEMS} items; merge small steps"));
    }
    let mut items = Vec::new();
    for v in list {
        let content = v
            .get("content")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .ok_or("every item needs a non-empty `content`")?;
        let status = match v.get("status").and_then(Value::as_str).unwrap_or("pending") {
            "pending" => Status::Pending,
            "in_progress" => Status::InProgress,
            "completed" => Status::Completed,
            other => {
                return Err(format!(
                    "status `{other}` is not one of pending, in_progress, completed"
                ));
            }
        };
        items.push(Item {
            content: content.chars().take(MAX_CHARS).collect(),
            status,
        });
    }
    if items
        .iter()
        .filter(|i| i.status == Status::InProgress)
        .count()
        > 1
    {
        return Err("only one item can be in_progress at a time".into());
    }
    Ok(items)
}

/// "2 of 5 done".
pub fn progress(items: &[Item]) -> String {
    let done = items
        .iter()
        .filter(|i| i.status == Status::Completed)
        .count();
    format!("{done} of {} done", items.len())
}

pub struct TodoWrite;

impl Tool for TodoWrite {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: NAME.into(),
            description: "Keep a visible task list for work with three or more steps, or when \
                the user gives you several things to do. Send the whole list each time (it \
                replaces the last one). Each item is {content, status}: status is pending, \
                in_progress (only one at a time) or completed. Mark an item in_progress before \
                you start it and completed as soon as it is done, not in a batch at the end. Add \
                items you discover as you go and drop ones that stopped mattering. Do not use \
                it for a single simple step or for questions."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "todos": {
                        "type": "array",
                        "maxItems": MAX_ITEMS,
                        "items": {
                            "type": "object",
                            "properties": {
                                "content": { "type": "string", "description": "The step, in the imperative: \"Run the tests\"" },
                                "status": { "type": "string", "enum": ["pending", "in_progress", "completed"] }
                            },
                            "required": ["content", "status"]
                        }
                    }
                },
                "required": ["todos"]
            }),
        }
    }

    fn effect(&self) -> Effect {
        Effect::Read
    }

    fn concurrent(&self) -> bool {
        false
    }

    fn title(&self, args: &Value) -> String {
        let now = parse(args)
            .ok()
            .and_then(|i| i.into_iter().find(|t| t.status == Status::InProgress))
            .map(|t| t.content);
        now.unwrap_or_else(|| "update the list".into())
    }

    fn run<'a>(&'a self, args: Value, _ctx: &'a ToolContext) -> BoxFuture<'a, ToolOutput> {
        async move {
            match parse(&args) {
                Ok(items) => ToolOutput::ok(
                    "Task list updated. Carry on with the item in progress; keep the list current.",
                    progress(&items),
                ),
                Err(e) => ToolOutput::error(e),
            }
        }
        .boxed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_is_checked() {
        let ok = parse(&json!({"todos": [
            {"content": "read", "status": "completed"},
            {"content": "write", "status": "in_progress"},
            {"content": "test"}
        ]}))
        .unwrap();
        assert_eq!(progress(&ok), "1 of 3 done");
        assert_eq!(ok[2].status, Status::Pending);
        assert!(parse(&json!({})).is_err());
        assert!(parse(&json!({"todos": [{"content": " "}]})).is_err());
        assert!(parse(&json!({"todos": [{"content": "a", "status": "nope"}]})).is_err());
        let two = json!({"todos": [
            {"content": "a", "status": "in_progress"},
            {"content": "b", "status": "in_progress"}]});
        assert!(parse(&two).unwrap_err().contains("only one"));
        let many: Vec<Value> = (0..31)
            .map(|i| json!({"content": format!("s{i}")}))
            .collect();
        assert!(parse(&json!({"todos": many})).is_err());
    }
}
