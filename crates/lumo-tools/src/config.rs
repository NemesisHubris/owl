//! Changing `$LUMO_HOME/config.json`, which holds the model, provider, theme, plugins and other
//! settings side by side.

use std::io::Write;
use std::path::Path;

use futures::FutureExt;
use futures::future::BoxFuture;
use serde_json::{Map, Value, json};

use crate::{Effect, Tool, ToolContext, ToolOutput, ToolSpec};

/// Apply `change` to the object in `home/config.json` (an empty one if there's no file), keeping
/// everything else in it. A file that isn't a JSON object is left as it is.
pub fn edit(home: &Path, change: impl FnOnce(&mut Map<String, Value>)) -> Result<(), String> {
    edit_file(&home.join("config.json"), change)
}

/// The names listed under `key` in `home/config.json` (such as `custom_models`), or none.
pub fn names(home: &Path, key: &str) -> Vec<String> {
    std::fs::read(home.join("config.json"))
        .ok()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .and_then(|c| {
            c.get(key)?.as_array().map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
        })
        .unwrap_or_default()
}

/// Add `name` to the list under `key` in `home/config.json`, or take it out. Keeps the rest of
/// the file, and drops the key when the list ends up empty.
pub fn set_name(home: &Path, key: &str, name: &str, present: bool) -> Result<(), String> {
    let mut list = names(home, key);
    list.retain(|n| !n.eq_ignore_ascii_case(name));
    if present {
        list.push(name.to_string());
    }
    edit(home, |c| {
        if list.is_empty() {
            c.remove(key);
        } else {
            c.insert(key.into(), json!(list));
        }
    })
}

/// [`edit`] for any JSON object file, such as `mcp.json`. Written private to the user (0600) by
/// way of the temporary file it is replaced from.
pub fn edit_file(path: &Path, change: impl FnOnce(&mut Map<String, Value>)) -> Result<(), String> {
    let home = path.parent().unwrap_or(Path::new("."));
    let path = path.to_path_buf();
    let mut value: Value = match std::fs::read(&path) {
        Ok(raw) => serde_json::from_slice(&raw)
            .map_err(|e| format!("{} is not valid JSON: {e}", path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Value::Object(Map::new()),
        Err(e) => return Err(format!("couldn't read {}: {e}", path.display())),
    };
    let object = value
        .as_object_mut()
        .ok_or_else(|| format!("{} must be a JSON object", path.display()))?;
    change(object);
    let save = || -> std::io::Result<()> {
        std::fs::create_dir_all(home)?;
        // Replace atomically so an interrupted write cannot truncate the user's other settings.
        let mut temp = tempfile::NamedTempFile::new_in(home)?;
        serde_json::to_writer_pretty(&mut temp, &value)?;
        temp.write_all(b"\n")?;
        temp.as_file().sync_all()?;
        temp.persist(&path)?;
        Ok(())
    };
    save().map_err(|e| format!("couldn't save {}: {e}", path.display()))
}

/// The settings the model may change for the user, with what each takes. Everything else in the
/// file (the sandbox, trust, plugins, the status line command, telemetry) stays the user's own.
const SETTABLE: &[(&str, &str)] = &[
    ("model", "a model name"),
    (
        "subagent_model",
        "a model name, or \"default\" for the same as the main model",
    ),
    (
        "auto_model",
        "a model name, or \"default\" for the same as the main model",
    ),
    ("effort", "off, minimal, low, medium, high, xhigh or max"),
    ("mode", "ask, auto-edit, auto or plan (never yolo)"),
    (
        "compact_at",
        "a share such as 70%, a token count such as 100k, or \"default\"",
    ),
    ("mouse_selection", "smart or classic"),
];

/// The value to store for `key`, or why it is refused.
fn check(key: &str, value: &str) -> Result<Option<Value>, String> {
    let value = value.trim();
    let word = |v: &str| !v.is_empty() && v.len() <= 100 && v.chars().all(|c| c.is_ascii_graphic());
    let choice = |options: &[&str]| {
        if options.contains(&value) {
            Ok(Some(json!(value)))
        } else {
            Err(format!("`{key}` takes one of: {}", options.join(", ")))
        }
    };
    match key {
        "model" if word(value) => Ok(Some(json!(value))),
        "subagent_model" | "auto_model" if value == "default" => Ok(None),
        "subagent_model" | "auto_model" if word(value) => Ok(Some(json!(value))),
        "model" | "subagent_model" | "auto_model" => {
            Err(format!("`{key}` takes a model name without spaces"))
        }
        "effort" => choice(&["off", "minimal", "low", "medium", "high", "xhigh", "max"]),
        "mode" => choice(&["ask", "auto-edit", "auto", "plan"]),
        "mouse_selection" => choice(&["smart", "classic"]),
        "compact_at" if value == "default" => Ok(None),
        "compact_at" => {
            let digits = value.trim_end_matches(['%', 'k']);
            if !digits.is_empty()
                && digits.len() <= 7
                && digits.chars().all(|c| c.is_ascii_digit())
                && (value.ends_with('%') || value.ends_with('k') || digits.len() > 3)
            {
                Ok(Some(json!(value)))
            } else {
                Err("`compact_at` takes a share such as 70%, a token count such as 100k, or default"
                    .into())
            }
        }
        _ => Err(format!(
            "`{key}` can't be changed from here. It can be: {}. Anything else is the user's to edit in /config.",
            SETTABLE
                .iter()
                .map(|(k, _)| *k)
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// `config__set`: change one of the user's settings, after they approve it. Owl addition.
pub struct ConfigSet;

impl Tool for ConfigSet {
    fn spec(&self) -> ToolSpec {
        let keys: Vec<String> = SETTABLE.iter().map(|(k, v)| format!("{k} ({v})")).collect();
        ToolSpec {
            name: "config__set".into(),
            description: format!(
                "Change one of the user's Owl settings, saved for new sessions. The user is asked to approve each change. Settings: {}.",
                keys.join("; ")
            ),
            parameters: json!({
                "type": "object",
                "properties": {
                    "key": { "type": "string", "enum": SETTABLE.iter().map(|(k, _)| *k).collect::<Vec<_>>() },
                    "value": { "type": "string" }
                },
                "required": ["key", "value"]
            }),
        }
    }

    fn effect(&self) -> Effect {
        Effect::Execute
    }

    fn title(&self, args: &Value) -> String {
        let get = |k| args.get(k).and_then(Value::as_str).unwrap_or("?");
        format!("set {} to {}", get("key"), get("value"))
    }

    fn run<'a>(&'a self, args: Value, _ctx: &'a ToolContext) -> BoxFuture<'a, ToolOutput> {
        async move {
            let (Some(key), Some(value)) = (
                args.get("key").and_then(Value::as_str),
                args.get("value").and_then(Value::as_str),
            ) else {
                return ToolOutput::error("`key` and `value` are both needed");
            };
            let stored = match check(key, value) {
                Ok(v) => v,
                Err(e) => return ToolOutput::error(e),
            };
            let key = key.to_string();
            let saved = edit(&crate::lumo_home(), |c| match &stored {
                Some(v) => {
                    c.insert(key.clone(), v.clone());
                }
                None => {
                    c.remove(&key);
                }
            });
            match saved {
                Ok(()) => {
                    let msg = format!(
                        "Saved {key} = {}. It applies to new sessions.",
                        stored.as_ref().map_or("default".into(), |v| v.to_string())
                    );
                    ToolOutput::ok(msg.clone(), msg)
                }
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
    fn only_listed_settings_with_sensible_values_are_accepted() {
        assert_eq!(check("effort", "high").unwrap(), Some(json!("high")));
        assert_eq!(check("mode", "plan").unwrap(), Some(json!("plan")));
        assert!(check("mode", "yolo").is_err(), "yolo is never saved");
        assert!(check("effort", "extreme").is_err());
        assert_eq!(check("compact_at", "70%").unwrap(), Some(json!("70%")));
        assert_eq!(check("compact_at", "100k").unwrap(), Some(json!("100k")));
        assert_eq!(check("compact_at", "default").unwrap(), None);
        assert!(check("compact_at", "soon").is_err());
        assert_eq!(check("subagent_model", "default").unwrap(), None);
        assert!(check("model", "two words").is_err());
        for key in [
            "sandbox",
            "trust",
            "plugins",
            "statusLine",
            "telemetry",
            "shell",
        ] {
            assert!(
                check(key, "x").unwrap_err().contains("can't be changed"),
                "{key}"
            );
        }
    }

    #[tokio::test]
    async fn a_change_keeps_the_rest_of_the_file() {
        let home = crate::testing::test_home();
        edit(home.path(), |c| {
            c.insert("sandbox".into(), json!(true));
        })
        .unwrap();
        let ctx = ToolContext {
            root: home.path().to_path_buf(),
            cancel: tokio_util::sync::CancellationToken::new(),
            progress: None,
            allowed_by_rule: false,
            session: None,
            permission_mode: None,
            person_said: None,
        };
        let out = ConfigSet
            .run(json!({"key": "effort", "value": "low"}), &ctx)
            .await;
        assert!(!out.is_error, "{out:?}");
        let saved: Value =
            serde_json::from_slice(&std::fs::read(home.path().join("config.json")).unwrap())
                .unwrap();
        assert_eq!(saved, json!({"sandbox": true, "effort": "low"}));
    }
}
