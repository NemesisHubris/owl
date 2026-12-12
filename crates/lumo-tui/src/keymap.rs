//! `keybindings` in `config.json`: other keys for Owl's global shortcuts. Each action keeps its usual key,
//! and the keys you add press it too. Only keys with ctrl or alt (or a function key, or
//! shift+tab) can be added, so typing is never taken over, and ctrl+c, ctrl+d and esc can't be
//! used. They are the `"keybindings"` object in `$LUMO_HOME/config.json`: `{"editor": "ctrl+e", "pane": ["f2", "alt+p"]}`.
//! Owl addition.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::collections::BTreeMap;
use std::path::Path;

/// A shortcut Owl has: its name in the file, its usual key, and what it does.
pub const ACTIONS: &[(&str, &str, &str)] = &[
    ("mode", "shift+tab", "cycle the permission mode"),
    ("editor", "ctrl+g", "write the prompt in your editor"),
    ("transcript", "ctrl+o", "show or hide the whole transcript"),
    ("review", "ctrl+r", "review the changes the session made"),
    (
        "background",
        "ctrl+b",
        "send the running command to the background",
    ),
    ("pane", "ctrl+t", "switch between the panes"),
    ("clear", "ctrl+l", "clear the screen"),
    ("newline", "shift+enter", "new line in the prompt"),
    ("queue", "alt+enter", "queue the prompt for after this turn"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Chord {
    code: KeyCode,
    mods: KeyModifiers,
}

impl Chord {
    fn of(k: &KeyEvent) -> Chord {
        // shift on a letter is part of the letter, and the terminal may or may not say it.
        Chord {
            code: k.code,
            mods: k.modifiers & (KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT),
        }
    }

    fn event(self, like: &KeyEvent) -> KeyEvent {
        let mut e = *like;
        e.code = self.code;
        e.modifiers = self.mods;
        e
    }
}

/// Read a key such as `ctrl+e`, `alt+enter`, `shift+tab` or `f5`.
fn parse(text: &str) -> Result<Chord, String> {
    let lower = text.trim().to_ascii_lowercase();
    let mut mods = KeyModifiers::NONE;
    let mut parts: Vec<&str> = lower.split('+').collect();
    let key = parts.pop().unwrap_or("");
    for m in parts {
        mods |= match m {
            "ctrl" | "control" => KeyModifiers::CONTROL,
            "alt" | "option" => KeyModifiers::ALT,
            "shift" => KeyModifiers::SHIFT,
            _ => return Err(format!("`{m}` isn't ctrl, alt or shift")),
        };
    }
    let code = match key {
        "enter" | "return" => KeyCode::Enter,
        "tab" if mods.contains(KeyModifiers::SHIFT) => {
            mods -= KeyModifiers::SHIFT;
            KeyCode::BackTab
        }
        "tab" => KeyCode::Tab,
        "esc" | "escape" => KeyCode::Esc,
        "space" => KeyCode::Char(' '),
        k if k.starts_with('f') && k[1..].parse::<u8>().is_ok_and(|n| (1..=12).contains(&n)) => {
            KeyCode::F(k[1..].parse().unwrap_or(1))
        }
        k if k.chars().count() == 1 => KeyCode::Char(k.chars().next().unwrap_or(' ')),
        other => return Err(format!("don't know the key `{other}`")),
    };
    Ok(Chord { code, mods })
}

/// Whether an extra key is allowed: it must not be something typed, or one that stops Owl.
fn allowed(c: Chord) -> Result<(), String> {
    let (ctrl, alt) = (
        c.mods.contains(KeyModifiers::CONTROL),
        c.mods.contains(KeyModifiers::ALT),
    );
    match c.code {
        KeyCode::Char('c' | 'd') if ctrl => Err("ctrl+c and ctrl+d can't be changed".into()),
        KeyCode::Esc => Err("esc can't be used".into()),
        KeyCode::F(_) | KeyCode::BackTab => Ok(()),
        KeyCode::Enter if alt || c.mods.contains(KeyModifiers::SHIFT) => Ok(()),
        _ if ctrl || alt => Ok(()),
        _ => {
            Err("use a key with ctrl or alt, or a function key, so typing isn't taken over".into())
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct Keymap {
    /// Added key, and the usual key of the action it stands for.
    added: Vec<(Chord, Chord)>,
    /// What is wrong with the file, for `/keybindings`.
    pub problems: Vec<String>,
    /// Action name to the keys you added, as written.
    pub yours: BTreeMap<String, Vec<String>>,
}

impl Keymap {
    /// Read the `"keybindings"` object of `config.json` in `home`; a `keybindings.json` there is
    /// still read when `config.json` has none. No settings is no bindings; a bad entry is skipped
    /// and listed in `problems`.
    pub fn load(home: &Path) -> Keymap {
        let mut map = Keymap::default();
        let in_config = std::fs::read_to_string(home.join("config.json"))
            .ok()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
            .and_then(|c| c.get("keybindings").cloned());
        let value = if let Some(v) = in_config {
            v
        } else {
            let path = home.join("keybindings.json");
            let raw = match std::fs::read_to_string(&path) {
                Ok(r) => r,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return map,
                Err(e) => {
                    map.problems
                        .push(format!("can't read {}: {e}", path.display()));
                    return map;
                }
            };
            match serde_json::from_str(&raw) {
                Ok(v) => v,
                Err(e) => {
                    map.problems
                        .push(format!("{} isn't valid JSON: {e}", path.display()));
                    return map;
                }
            }
        };
        let Some(object) = value.as_object() else {
            map.problems
                .push("keybindings must be an object: {\"editor\": \"ctrl+e\"}".into());
            return map;
        };
        for (name, keys) in object {
            let Some((_, usual, _)) = ACTIONS.iter().find(|(n, ..)| n == name) else {
                map.problems
                    .push(format!("`{name}` isn't an action (see /keybindings)"));
                continue;
            };
            let usual = parse(usual).expect("usual keys parse");
            let keys: Vec<&str> = match keys {
                serde_json::Value::String(s) => vec![s.as_str()],
                serde_json::Value::Array(a) => a.iter().filter_map(|v| v.as_str()).collect(),
                _ => {
                    map.problems
                        .push(format!("`{name}`: give a key or a list of keys"));
                    continue;
                }
            };
            for key in keys {
                match parse(key).and_then(|c| allowed(c).map(|()| c)) {
                    Ok(c) if map.added.iter().any(|(a, _)| *a == c) => {
                        map.problems.push(format!("`{key}` is used twice"));
                    }
                    Ok(c)
                        if ACTIONS
                            .iter()
                            .any(|(_, u, _)| parse(u).is_ok_and(|u| u == c)) =>
                    {
                        map.problems.push(format!(
                            "`{key}` is already the usual key of another action"
                        ));
                    }
                    Ok(c) => {
                        map.added.push((c, usual));
                        map.yours
                            .entry(name.clone())
                            .or_default()
                            .push(key.to_string());
                    }
                    Err(why) => map.problems.push(format!("`{name}`: `{key}`: {why}")),
                }
            }
        }
        map
    }

    /// The key an event stands for: the usual key of the action it was added for, or itself.
    pub fn translate(&self, k: &KeyEvent) -> KeyEvent {
        let c = Chord::of(k);
        match self.added.iter().find(|(a, _)| *a == c) {
            Some((_, usual)) => usual.event(k),
            None => *k,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.added.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, mods)
    }

    #[test]
    fn keys_are_read_checked_and_translated() {
        assert_eq!(
            parse("Ctrl+E").unwrap(),
            Chord {
                code: KeyCode::Char('e'),
                mods: KeyModifiers::CONTROL
            }
        );
        assert_eq!(parse("shift+tab").unwrap().code, KeyCode::BackTab);
        assert_eq!(parse("f5").unwrap().code, KeyCode::F(5));
        assert!(parse("f13").is_err());
        assert!(parse("hyper+x").is_err());
        assert!(allowed(parse("x").unwrap()).is_err());
        assert!(allowed(parse("ctrl+c").unwrap()).is_err());
        assert!(allowed(parse("esc").unwrap()).is_err());
        assert!(allowed(parse("alt+x").unwrap()).is_ok());

        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("keybindings.json"),
            r#"{"editor": "ctrl+e", "pane": ["f2", "x"], "nope": "ctrl+k", "clear": "ctrl+g"}"#,
        )
        .unwrap();
        let map = Keymap::load(d.path());
        assert_eq!(map.problems.len(), 3, "{:?}", map.problems);
        let sent = map.translate(&key(KeyCode::Char('e'), KeyModifiers::CONTROL));
        assert_eq!(
            (sent.code, sent.modifiers),
            (KeyCode::Char('g'), KeyModifiers::CONTROL)
        );
        let sent = map.translate(&key(KeyCode::F(2), KeyModifiers::NONE));
        assert_eq!(
            (sent.code, sent.modifiers),
            (KeyCode::Char('t'), KeyModifiers::CONTROL)
        );
        let other = key(KeyCode::Char('z'), KeyModifiers::NONE);
        assert_eq!(map.translate(&other), other);
        // The same object inside config.json wins over the old file.
        std::fs::write(
            d.path().join("config.json"),
            r#"{"keybindings": {"editor": "ctrl+h"}}"#,
        )
        .unwrap();
        let map = Keymap::load(d.path());
        assert!(map.problems.len() <= 1, "{:?}", map.problems);
        assert_eq!(map.yours.len(), 1);
        std::fs::remove_file(d.path().join("config.json")).unwrap();
        // No file, no bindings; a broken file is reported, never fatal.
        assert!(Keymap::load(&d.path().join("missing")).is_empty());
        std::fs::write(d.path().join("keybindings.json"), "{").unwrap();
        assert_eq!(Keymap::load(d.path()).problems.len(), 1);
    }
}
