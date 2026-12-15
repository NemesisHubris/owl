//! `owl config`: look at, change and edit the settings file (`config.json`) from the terminal.
//! An Owl addition. The file stays plain JSON, and nothing here is needed to use it: this only
//! makes it easy to see every setting with what it does, change one without opening the file,
//! and catch a typo before Owl refuses to start on it.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value};

#[derive(Clone, Copy)]
enum Kind {
    Text,
    Bool,
    Choice(&'static [&'static str]),
    /// A number of tokens: `200000`, `200k`.
    Tokens,
    /// A share or a token count: `70%`, `100k`.
    Trigger,
    List,
    /// An object, or `true` / `false`; typed as JSON.
    Json(&'static str),
    /// Changed by another command, listed here so nothing in the file is a mystery.
    Managed(&'static str),
}

struct Setting {
    group: &'static str,
    name: &'static str,
    kind: Kind,
    default: &'static str,
    what: &'static str,
}

const MODES: &[&str] = &["ask", "auto-edit", "auto", "plan"];
const EFFORTS: &[&str] = &["off", "minimal", "low", "medium", "high", "xhigh", "max"];

const SETTINGS: &[Setting] = &[
    Setting {
        group: "Models",
        name: "provider",
        kind: Kind::Text,
        default: "lumo",
        what: "The service a new session talks to. `owl providers` lists them.",
    },
    Setting {
        group: "Models",
        name: "model",
        kind: Kind::Text,
        default: "the service's usual model",
        what: "The model a new session starts with. `owl models` lists them.",
    },
    Setting {
        group: "Models",
        name: "subagent_model",
        kind: Kind::Text,
        default: "the session's model",
        what: "The model for subagents: helpers Owl hands one job to. A cheaper model saves money.",
    },
    Setting {
        group: "Models",
        name: "auto_model",
        kind: Kind::Text,
        default: "the session's model",
        what: "The model that checks each command in auto mode.",
    },
    Setting {
        group: "Models",
        name: "custom_models",
        kind: Kind::List,
        default: "none",
        what: "Model names you added to the model list, for a service that doesn't list its own.",
    },
    Setting {
        group: "Models",
        name: "hidden_models",
        kind: Kind::List,
        default: "none",
        what: "Model names you took out of the model list.",
    },
    Setting {
        group: "Models",
        name: "effort",
        kind: Kind::Choice(EFFORTS),
        default: "the model's own",
        what: "How hard the model thinks before it answers. More is slower and costs more.",
    },
    Setting {
        group: "Models",
        name: "context_window",
        kind: Kind::Tokens,
        default: "asked from the service",
        what: "How much text the model can keep in mind, if the service doesn't say. Example: 128k.",
    },
    Setting {
        group: "Safety",
        name: "mode",
        kind: Kind::Choice(MODES),
        default: "ask",
        what: "How careful Owl is when it starts: ask (ask before changes), auto-edit (edit files freely), auto (a second AI checks commands) or plan (look only).",
    },
    Setting {
        group: "Safety",
        name: "sandbox",
        kind: Kind::Json(
            "true, false, or an object such as {\"enabled\": true, \"network\": false}",
        ),
        default: "off",
        what: "Run the commands Owl starts inside a fence, so a mistake can't reach the rest of your computer.",
    },
    Setting {
        group: "Safety",
        name: "shell",
        kind: Kind::Json("an object such as {\"pass_env\": [\"GH_TOKEN\"]}"),
        default: "secrets are kept out of commands",
        what: "Which of your environment variables commands may see. By default ones that look like secrets are hidden.",
    },
    Setting {
        group: "Safety",
        name: "trust",
        kind: Kind::Json("{\"all_folders\": true}"),
        default: "ask per folder",
        what: "Treat every folder as trusted, so a project's own instructions are always read. Risky.",
    },
    Setting {
        group: "Conversation",
        name: "terse",
        kind: Kind::Bool,
        default: "true",
        what: "Ask the model for short replies.",
    },
    Setting {
        group: "Conversation",
        name: "web_search",
        kind: Kind::Bool,
        default: "true",
        what: "Let Lumo search the web (Lumo only). After a search Owl treats the session as having read the web.",
    },
    Setting {
        group: "Conversation",
        name: "past_sessions",
        kind: Kind::Bool,
        default: "true",
        what: "Let the model search and read this project's earlier sessions. Off: it can only look back in the current one.",
    },
    Setting {
        group: "Conversation",
        name: "compact_at",
        kind: Kind::Trigger,
        default: "Owl's own choice",
        what: "When Owl summarises a long conversation by itself: a share such as 70%, or a size such as 100k.",
    },
    Setting {
        group: "Conversation",
        name: "git",
        kind: Kind::Json("{\"co_author\": true}"),
        default: "off",
        what: "Whether commits Owl makes end with a Co-authored-by line.",
    },
    Setting {
        group: "Conversation",
        name: "memory",
        kind: Kind::Json("{\"builtin\": false}"),
        default: "on",
        what: "Turn Owl's built-in memory off with {\"builtin\": false}.",
    },
    Setting {
        group: "Screen",
        name: "details",
        kind: Kind::Choice(&["compact", "regular", "full"]),
        default: "compact",
        what: "How much of each tool call shows in the conversation.",
    },
    Setting {
        group: "Screen",
        name: "mouse_selection",
        kind: Kind::Choice(&["smart", "classic"]),
        default: "smart",
        what: "How dragging the mouse selects text. Smart is the usual choice.",
    },
    Setting {
        group: "Screen",
        name: "editorMode",
        kind: Kind::Choice(&["vim"]),
        default: "normal keys",
        what: "Vim keys in the prompt. `owl config unset editorMode` goes back to normal keys.",
    },
    Setting {
        group: "Screen",
        name: "statusLine",
        kind: Kind::Text,
        default: "Owl's own status line",
        what: "A command whose first line of output replaces the status line.",
    },
    Setting {
        group: "Screen",
        name: "keybindings",
        kind: Kind::Json("{\"editor\": \"ctrl+h\"}"),
        default: "Owl's own keys",
        what: "Your own shortcuts. `/keybindings` in Owl lists the names you can change.",
    },
    Setting {
        group: "Other",
        name: "update_check",
        kind: Kind::Bool,
        default: "false",
        what: "Once a day, ask GitHub whether a newer Owl exists. It makes one request; off unless you set it.",
    },
    Setting {
        group: "Other",
        name: "onboarded",
        kind: Kind::Bool,
        default: "false",
        what: "Whether the first-run questions were answered. `owl config unset onboarded` asks them again.",
    },
    Setting {
        group: "Other",
        name: "plugins",
        kind: Kind::Managed("owl plugin"),
        default: "none",
        what: "The plugins you added and where they came from.",
    },
    Setting {
        group: "Other",
        name: "telemetry",
        kind: Kind::Managed("nothing: Owl never sends usage data"),
        default: "off",
        what: "Left over from Lumo Code. Owl sends no usage data, whatever this says.",
    },
];

fn find(name: &str) -> Option<&'static Setting> {
    SETTINGS.iter().find(|s| s.name.eq_ignore_ascii_case(name))
}

fn path(home: &Path) -> PathBuf {
    home.join("config.json")
}

fn read(home: &Path) -> Result<Map<String, Value>> {
    let file = path(home);
    match std::fs::read(&file) {
        Ok(raw) => match serde_json::from_slice::<Value>(&raw) {
            Ok(Value::Object(m)) => Ok(m),
            Ok(_) => bail!(
                "{} must hold one JSON object, like {{ \"effort\": \"high\" }}",
                file.display()
            ),
            Err(e) => bail!("{} is not valid JSON: {e}", file.display()),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Map::new()),
        Err(e) => Err(e).with_context(|| format!("couldn't read {}", file.display())),
    }
}

/// What the value is allowed to be, in words.
fn allowed(kind: Kind) -> String {
    match kind {
        Kind::Text => "a name or text".into(),
        Kind::Bool => "true or false".into(),
        Kind::Choice(c) => c.join(", "),
        Kind::Tokens => "a size such as 128k or 200000".into(),
        Kind::Trigger => "a share such as 70%, or a size such as 100k".into(),
        Kind::List => "model names, separated by spaces or commas".into(),
        Kind::Json(example) => example.to_string(),
        Kind::Managed(by) => format!("changed with `{by}`"),
    }
}

/// Is a value already in the file one Owl can read? `Err` says what is wrong.
fn check(s: &Setting, v: &Value) -> Result<(), String> {
    let bad = || Err(format!("`{}` should be {}", s.name, allowed(s.kind)));
    match s.kind {
        Kind::Text => v.is_string().then_some(()).map_or_else(bad, Ok),
        Kind::Bool => v.is_boolean().then_some(()).map_or_else(bad, Ok),
        Kind::Choice(c) => match v.as_str() {
            Some(x) if c.contains(&x) => Ok(()),
            Some("none") if s.name == "effort" => Ok(()),
            Some("yolo") if s.name == "mode" => Ok(()), // ignored on reading, never an error
            _ => bad(),
        },
        Kind::Tokens => v
            .as_u64()
            .filter(|n| *n >= 1000)
            .map(|_| ())
            .map_or_else(bad, Ok),
        Kind::Trigger => v
            .as_str()
            .filter(|t| t.is_empty() || t.parse::<lumo_core::compaction::Trigger>().is_ok())
            .map(|_| ())
            .map_or_else(bad, Ok),
        Kind::List => v
            .as_array()
            .filter(|a| a.iter().all(Value::is_string))
            .map(|_| ())
            .map_or_else(bad, Ok),
        Kind::Json(_) => {
            let extra = lumo_core::vet::unknown_fields(s.name, v);
            if extra.is_empty() {
                Ok(())
            } else {
                Err(format!("`{}` has fields Owl doesn't read: {}", s.name, extra.join(", ")))
            }
        }
        Kind::Managed(_) => Ok(()),
    }
}

/// The value typed on the command line, as it should be stored.
fn parse(s: &Setting, words: &[String]) -> Result<Value, String> {
    let text = words.join(" ");
    let text = text.trim();
    if text.is_empty() {
        return Err(format!(
            "give a value for `{}`: {}. To remove it, use `owl config unset {}`.",
            s.name,
            allowed(s.kind),
            s.name
        ));
    }
    let wrong = || {
        format!(
            "`{text}` doesn't fit `{}`. It should be {}.",
            s.name,
            allowed(s.kind)
        )
    };
    let word = text.to_ascii_lowercase();
    match s.kind {
        Kind::Text => Ok(Value::String(text.into())),
        Kind::Bool => match word.as_str() {
            "true" | "yes" | "on" | "1" => Ok(true.into()),
            "false" | "no" | "off" | "0" => Ok(false.into()),
            _ => Err(wrong()),
        },
        Kind::Choice(choices) => {
            if s.name == "mode" && word == "yolo" {
                return Err("yolo is never saved: Owl would ask no questions every time it starts. Start it that way on purpose with `owl --yolo`.".into());
            }
            let word = if s.name == "effort" && word == "none" {
                "off".to_string()
            } else {
                word
            };
            choices
                .contains(&word.as_str())
                .then_some(Value::String(word))
                .ok_or_else(wrong)
        }
        Kind::Tokens => lumo_core::compaction::parse_tokens(text)
            .filter(|n| *n >= 1000)
            .map(Value::from)
            .ok_or_else(wrong),
        Kind::Trigger => text
            .parse::<lumo_core::compaction::Trigger>()
            .map(|_| Value::String(text.into()))
            .map_err(|_| wrong()),
        Kind::List => {
            let mut names: Vec<String> = Vec::new();
            for n in words.iter().flat_map(|w| w.split(',')).map(str::trim) {
                if !n.is_empty() && !names.iter().any(|x| x.eq_ignore_ascii_case(n)) {
                    names.push(n.into());
                }
            }
            Ok(Value::from(names))
        }
        Kind::Json(_) => match serde_json::from_str::<Value>(text) {
            Ok(v) if v.is_object() || v.is_boolean() => {
                let extra = lumo_core::vet::unknown_fields(s.name, &v);
                if extra.is_empty() {
                    Ok(v)
                } else {
                    Err(format!(
                        "`{}` has no field {}. It can hold: {}.",
                        s.name,
                        extra.join(", "),
                        lumo_core::vet::object_fields(s.name)
                            .unwrap_or_default()
                            .join(", ")
                    ))
                }
            }
            _ => match word.as_str() {
                "on" | "yes" => Ok(true.into()),
                "off" | "no" => Ok(false.into()),
                _ => Err(wrong()),
            },
        },
        Kind::Managed(by) => Err(format!("`{}` is changed with `{by}`.", s.name)),
    }
}

fn shown(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// `owl config`: the file, then every setting with its value and what it does.
pub fn show(home: &Path, out: &mut impl std::io::Write) -> Result<()> {
    let file = read(home)?;
    writeln!(out, "Your settings file: {}", path(home).display())?;
    writeln!(
        out,
        "  owl config set <name> <value>   change one      owl config unset <name>   put one back"
    )?;
    writeln!(
        out,
        "  owl config get <name>           print one value, for scripts"
    )?;
    writeln!(
        out,
        "  owl config edit                 open the file   (inside Owl, /config is the same as a screen)"
    )?;
    let mut group = "";
    for s in SETTINGS {
        if s.group != group {
            group = s.group;
            writeln!(out, "\n{group}")?;
        }
        let value = match file.get(s.name) {
            Some(v) => shown(v),
            None => format!("(not set: {})", s.default),
        };
        writeln!(out, "  {:<16}{value}", s.name)?;
        writeln!(out, "  {:<16}{}", "", s.what)?;
        if let Some(v) = file.get(s.name)
            && let Err(problem) = check(s, v)
        {
            writeln!(out, "  {:<16}PROBLEM: {problem}", "")?;
        }
    }
    let unknown: Vec<&String> = file.keys().filter(|k| find(k).is_none()).collect();
    if !unknown.is_empty() {
        writeln!(out, "\nIn the file, but not something Owl reads:")?;
        for k in unknown {
            writeln!(out, "  {k}")?;
        }
    }
    Ok(())
}

pub fn set(home: &Path, name: &str, words: &[String], out: &mut impl std::io::Write) -> Result<()> {
    let Some(s) = find(name) else {
        bail!("{}", unknown(name));
    };
    let value = parse(s, words).map_err(anyhow::Error::msg)?;
    if matches!(&value, Value::Array(a) if a.is_empty()) {
        return unset(home, name, out);
    }
    read(home)?; // a broken file is reported, not overwritten
    lumo_tools::config::edit(home, |c| {
        c.insert(s.name.into(), value.clone());
    })
    .map_err(anyhow::Error::msg)?;
    writeln!(out, "{} = {}", s.name, shown(&value))?;
    if matches!(s.name, "subagent_model" | "auto_model")
        && let Some(model) = value.as_str()
        && !known_model(home, model)
    {
        writeln!(
            out,
            "Warning: `{model}` isn't a model Owl knows. It is saved anyway, since a custom \
             provider may have it; add it to `custom_models` to stop this warning."
        )?;
    }
    writeln!(
        out,
        "Saved in {}. New sessions use it; one already open keeps what it had.",
        path(home).display()
    )?;
    Ok(())
}

/// `owl config get <name>`: only the value, so a script can use it. A setting that isn't in the
/// file prints its default, and says so on stderr.
pub fn get(home: &Path, name: &str, out: &mut impl std::io::Write) -> Result<()> {
    let Some(s) = find(name) else {
        bail!("{}", unknown(name));
    };
    match read(home)?.get(s.name) {
        Some(v) => writeln!(out, "{}", shown(v))?,
        None => {
            writeln!(out, "{}", s.default)?;
            eprintln!("{} is not set; that is its default.", s.name);
        }
    }
    Ok(())
}

pub fn unset(home: &Path, name: &str, out: &mut impl std::io::Write) -> Result<()> {
    let Some(s) = find(name) else {
        bail!("{}", unknown(name));
    };
    let had = read(home)?.contains_key(s.name);
    if had {
        lumo_tools::config::edit(home, |c| {
            c.remove(s.name);
        })
        .map_err(anyhow::Error::msg)?;
        writeln!(out, "{} removed. It is back to: {}.", s.name, s.default)?;
    } else {
        writeln!(out, "{} was not set. It is: {}.", s.name, s.default)?;
    }
    Ok(())
}

/// Model families the built-in providers serve. A name outside these, the main `model` and
/// `custom_models` gets a warning, never an error.
const MODEL_FAMILIES: &[&str] = &[
    "claude", "gpt", "o1", "o3", "o4", "gemini", "lumo", "mistral", "codestral", "llama",
    "qwen", "deepseek", "grok", "kimi", "glm", "mock",
];

fn known_model(home: &Path, name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let base = lower.rsplit('/').next().unwrap_or(&lower);
    let file = read(home).unwrap_or_default();
    file.get("model").and_then(Value::as_str) == Some(name)
        || lumo_tools::config::names(home, "custom_models")
            .iter()
            .any(|m| m == name)
        || MODEL_FAMILIES.iter().any(|f| base.starts_with(f))
}

fn distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.iter().enumerate() {
        let mut diag = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let up = row[j + 1];
            row[j + 1] = (diag + usize::from(x != y)).min(up + 1).min(row[j] + 1);
            diag = up;
        }
    }
    row[b.len()]
}

fn unknown(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    let close = SETTINGS
        .iter()
        .map(|s| (distance(&lower, &s.name.to_ascii_lowercase()), s.name))
        .min()
        .filter(|(d, _)| *d <= 2);
    match close {
        Some((_, n)) => {
            format!("`{name}` isn't a setting. Did you mean `{n}`? `owl config` lists them all.")
        }
        None => format!("`{name}` isn't a setting. `owl config` lists them all."),
    }
}

/// `owl config edit`: open the file in your editor, then say whether Owl can still read it.
pub fn edit(home: &Path, out: &mut impl std::io::Write) -> Result<()> {
    let file = path(home);
    std::fs::create_dir_all(home)?;
    if !file.exists() {
        std::fs::write(&file, "{}\n")?;
    }
    let backup = home.join("config.json.bak");
    std::fs::copy(&file, &backup).context("couldn't keep a copy of the file first")?;
    let editor = std::env::var("VISUAL")
        .ok()
        .filter(|e| !e.trim().is_empty())
        .or_else(|| {
            std::env::var("EDITOR")
                .ok()
                .filter(|e| !e.trim().is_empty())
        })
        .unwrap_or_else(|| "vi".into());
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!("{editor} \"$1\""))
        .arg("sh")
        .arg(&file)
        .status()
        .with_context(|| format!("couldn't start `{editor}`"))?;
    if !status.success() {
        bail!(
            "`{editor}` stopped with an error. Your file is as the editor left it; the old one is {}",
            backup.display()
        );
    }
    match read(home) {
        Ok(map) => {
            let problems: Vec<String> = map
                .iter()
                .filter_map(|(k, v)| find(k).and_then(|s| check(s, v).err()))
                .collect();
            if problems.is_empty() {
                writeln!(out, "Saved. Owl can read {}.", file.display())?;
            } else {
                writeln!(out, "Saved, but Owl will complain about:")?;
                for p in problems {
                    writeln!(out, "  {p}")?;
                }
                writeln!(out, "The file from before is {}.", backup.display())?;
            }
            Ok(())
        }
        Err(e) => bail!(
            "{e}\nThe file from before you edited is {}. Copy it back over config.json to undo.",
            backup.display()
        ),
    }
}

pub fn where_is(home: &Path, out: &mut impl std::io::Write) -> Result<()> {
    writeln!(out, "{}", path(home).display())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn vet_knows_every_setting() {
        for s in SETTINGS {
            assert!(lumo_core::vet::USER_KEYS.contains(&s.name), "{}", s.name);
        }
    }

    use super::*;

    fn words(w: &[&str]) -> Vec<String> {
        w.iter().map(|s| s.to_string()).collect()
    }

    fn run(f: impl FnOnce(&mut Vec<u8>) -> Result<()>) -> String {
        let mut out = Vec::new();
        f(&mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn every_setting_owl_config_lists_is_a_key_vet_knows() {
        for s in SETTINGS {
            assert!(
                lumo_core::vet::USER_KEYS.contains(&s.name),
                "`{}` is listed by `owl config` but `owl vet` would flag it",
                s.name
            );
        }
    }

    #[test]
    fn get_prints_the_value_or_the_default_and_rejects_unknown_names() {
        let home = tempfile::tempdir().unwrap();
        run(|o| set(home.path(), "effort", &words(&["high"]), o));
        assert_eq!(run(|o| get(home.path(), "effort", o)), "high\n");
        let default = find("web_search").unwrap().default;
        assert_eq!(run(|o| get(home.path(), "web_search", o)), format!("{default}\n"));
        assert!(get(home.path(), "no_such_setting", &mut Vec::new()).is_err());
    }

    #[test]
    fn a_setting_is_changed_shown_and_put_back_without_touching_the_rest() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join("config.json"),
            r#"{"provider":"openai","onboarded":true}"#,
        )
        .unwrap();
        run(|o| set(home.path(), "effort", &words(&["HIGH"]), o));
        run(|o| set(home.path(), "context_window", &words(&["200k"]), o));
        run(|o| set(home.path(), "custom_models", &words(&["a,b", "c", "A"]), o));
        run(|o| set(home.path(), "web_search", &words(&["off"]), o));
        run(|o| set(home.path(), "sandbox", &words(&["on"]), o));
        run(|o| set(home.path(), "git", &words(&[r#"{"co_author":true}"#]), o));
        let file: Value =
            serde_json::from_slice(&std::fs::read(home.path().join("config.json")).unwrap())
                .unwrap();
        assert_eq!(file["effort"], "high");
        assert_eq!(file["context_window"], 200_000);
        assert_eq!(file["custom_models"], serde_json::json!(["a", "b", "c"]));
        assert_eq!(file["web_search"], false);
        assert_eq!(file["sandbox"], true);
        assert_eq!(file["git"]["co_author"], true);
        assert_eq!(file["provider"], "openai", "other settings are kept");
        let shown = run(|o| show(home.path(), o));
        assert!(shown.contains("effort          high"), "{shown}");
        assert!(shown.contains("(not set: ask)"), "{shown}");
        run(|o| unset(home.path(), "effort", o));
        run(|o| set(home.path(), "custom_models", &words(&[","]), o));
        let file: Value =
            serde_json::from_slice(&std::fs::read(home.path().join("config.json")).unwrap())
                .unwrap();
        assert!(file.get("effort").is_none() && file.get("custom_models").is_none());
    }

    #[test]
    fn a_wrong_value_is_refused_in_words_and_nothing_is_written() {
        let home = tempfile::tempdir().unwrap();
        let mut out = Vec::new();
        for (name, value, says) in [
            ("effort", "loud", "off, minimal"),
            ("terse", "maybe", "true or false"),
            ("context_window", "5", "128k"),
            ("compact_at", "soon", "70%"),
            ("mode", "yolo", "owl --yolo"),
            ("plugins", "x", "owl plugin"),
            ("efort", "high", "Did you mean `effort`"),
        ] {
            let e = set(home.path(), name, &words(&[value]), &mut out)
                .unwrap_err()
                .to_string();
            assert!(e.contains(says), "{name}: {e}");
        }
        assert!(!home.path().join("config.json").exists());
    }

    #[test]
    fn a_file_owl_cannot_read_is_reported_and_left_alone() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("config.json"), "{ not json").unwrap();
        let mut out = Vec::new();
        let e = set(home.path(), "effort", &words(&["high"]), &mut out)
            .unwrap_err()
            .to_string();
        assert!(e.contains("not valid JSON"), "{e}");
        assert_eq!(
            std::fs::read_to_string(home.path().join("config.json")).unwrap(),
            "{ not json"
        );
    }

    #[test]
    fn show_flags_a_value_owl_would_refuse_and_lists_keys_it_does_not_know() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join("config.json"),
            r#"{"effort":"loud","terse":"yes","mystery":1}"#,
        )
        .unwrap();
        let shown = run(|o| show(home.path(), o));
        assert!(shown.contains("PROBLEM: `effort` should be"), "{shown}");
        assert!(
            shown.contains("PROBLEM: `terse` should be true or false"),
            "{shown}"
        );
        assert!(
            shown.contains("not something Owl reads:\n  mystery"),
            "{shown}"
        );
    }

    #[test]
    fn every_setting_in_the_list_is_documented_in_config_md() {
        let docs = include_str!("../../../docs/CONFIG.md");
        for s in SETTINGS {
            assert!(
                docs.contains(&format!("`{}`", s.name)),
                "{} is missing from docs/CONFIG.md",
                s.name
            );
        }
    }
}
