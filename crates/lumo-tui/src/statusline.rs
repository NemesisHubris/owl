//! Owl: `/statusline`, a command whose first line of output is shown in place of the usual
//! status line. It is the same setting Claude Code uses, so a script written for that works here:
//! `"statusLine": {"type": "command", "command": "~/bin/line.sh"}` in `$LUMO_HOME/config.json`.
//! The command gets one JSON object on its input (model, mode, folder, session) and runs about
//! every two seconds; one that fails, hangs past two seconds or says nothing leaves the usual
//! line in place.

use serde_json::{Map, Value, json};
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How often the command runs.
pub const EVERY: Duration = Duration::from_secs(2);
const LIMIT: Duration = Duration::from_secs(2);

#[derive(Default)]
pub struct StatusLine {
    command: Option<String>,
    out: Arc<Mutex<Option<String>>>,
    busy: Arc<AtomicBool>,
}

fn command_in(home: &std::path::Path) -> Option<String> {
    let text = std::fs::read_to_string(home.join("config.json")).ok()?;
    let config: Value = serde_json::from_str(&text).ok()?;
    let line = config.get("statusLine")?;
    let command = match line {
        Value::String(s) => s.as_str(),
        _ => line.get("command")?.as_str()?,
    };
    let command = command.trim();
    (!command.is_empty()).then(|| command.to_string())
}

/// Write (or with `None` remove) the setting.
fn save(home: &std::path::Path, command: Option<&str>) -> Result<(), String> {
    lumo_tools::config::edit(home, |config: &mut Map<String, Value>| match command {
        Some(c) => {
            config.insert(
                "statusLine".into(),
                json!({ "type": "command", "command": c }),
            );
        }
        None => {
            config.remove("statusLine");
        }
    })
}

impl StatusLine {
    pub fn load() -> Self {
        Self {
            command: command_in(&lumo_tools::lumo_home()),
            ..Self::default()
        }
    }

    pub fn command(&self) -> Option<&str> {
        self.command.as_deref()
    }

    /// Set the command (`None` turns it off) and keep it for next time.
    pub fn set(&mut self, command: Option<String>) -> Result<(), String> {
        save(&lumo_tools::lumo_home(), command.as_deref())?;
        self.command = command;
        *self.out.lock().unwrap_or_else(|e| e.into_inner()) = None;
        Ok(())
    }

    /// The last output, when there is a command and it said something.
    pub fn shown(&self) -> Option<String> {
        self.command.as_ref()?;
        self.out.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Run the command once in the background, unless it is still running from before.
    pub fn refresh(&self, input: Value) {
        let Some(command) = self.command.clone() else {
            return;
        };
        if self.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let (out, busy) = (self.out.clone(), self.busy.clone());
        std::thread::spawn(move || {
            let line = run(&command, &input);
            *out.lock().unwrap_or_else(|e| e.into_inner()) = line;
            busy.store(false, Ordering::SeqCst);
        });
    }
}

/// The command's first non-empty line of output, with control characters taken out.
fn run(command: &str, input: &Value) -> Option<String> {
    #[cfg(unix)]
    let mut cmd = {
        let mut c = Command::new("sh");
        c.arg("-c").arg(command);
        c
    };
    #[cfg(not(unix))]
    let mut cmd = {
        let mut c = Command::new("cmd");
        c.arg("/C").arg(command);
        c
    };
    let mut child = cmd
        .env("LUMO_CODE", "1")
        .env("OWL_CODE", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input.to_string().as_bytes());
    }
    let mut stdout = child.stdout.take()?;
    // Read on another thread so a command that never ends can still be stopped.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut stdout).take(8192).read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    let started = Instant::now();
    let bytes = loop {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(b) => break b,
            Err(_) if started.elapsed() > LIMIT => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Err(_) => {}
        }
    };
    let _ = child.wait();
    let text = String::from_utf8_lossy(&bytes);
    text.lines()
        .map(|l| crate::text::sanitize(l).trim().to_string())
        .find(|l| !l.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_is_read_in_claude_codes_form_or_as_plain_text() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.json");
        assert_eq!(command_in(dir.path()), None);
        std::fs::write(
            &file,
            r#"{"statusLine":{"type":"command","command":"echo hi"}}"#,
        )
        .unwrap();
        assert_eq!(command_in(dir.path()).as_deref(), Some("echo hi"));
        std::fs::write(&file, r#"{"statusLine":"echo plain"}"#).unwrap();
        assert_eq!(command_in(dir.path()).as_deref(), Some("echo plain"));
        std::fs::write(&file, r#"{"statusLine":{"command":"  "}}"#).unwrap();
        assert_eq!(command_in(dir.path()), None);
        save(dir.path(), Some("echo saved")).unwrap();
        assert_eq!(command_in(dir.path()).as_deref(), Some("echo saved"));
        save(dir.path(), None).unwrap();
        assert_eq!(command_in(dir.path()), None);
    }

    #[cfg(unix)]
    #[test]
    fn the_first_line_of_output_is_shown_and_a_hung_command_is_stopped() {
        let input = json!({"model": {"id": "m-1"}});
        assert_eq!(
            run("printf '\\n\\033[31mhello\\033[0m\\nsecond'", &input).as_deref(),
            Some("hello")
        );
        // The command reads what it was given.
        let said = run("cat | tr -d '\\n' | cut -c1-20", &input).unwrap();
        assert!(said.starts_with("{\"model\""), "{said}");
        assert_eq!(run("exit 3", &input), None);
        let t = Instant::now();
        assert_eq!(run("sleep 30", &input), None);
        assert!(t.elapsed() < Duration::from_secs(5));
    }
}
