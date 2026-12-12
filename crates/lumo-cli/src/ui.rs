//! `lumo ui`: push to a running session's UI from a plugin, hook or script, through the socket
//! in `$LUMO_SOCKET` (see `lumo_tui::mods`).

use std::io::Read;

use anyhow::{Context, Result, bail};
use lumo_tui::mods::Message;

use crate::UiAction;

pub fn run(plugin: Option<String>, action: &UiAction) -> Result<()> {
    let plugin = || {
        plugin
            .clone()
            .context("say which plugin this is for with --plugin (or $LUMO_PLUGIN)")
    };
    let message = match action {
        UiAction::Toast { text, error } => Message::Toast {
            text: text.join(" "),
            error: *error,
        },
        UiAction::Status { text } => Message::Status {
            plugin: plugin()?,
            text: text.join(" "),
        },
        UiAction::Band { lines } => Message::Band {
            plugin: plugin()?,
            lines: lines_or_stdin(lines)?,
        },
        UiAction::Pane { lines } => Message::Pane {
            plugin: plugin()?,
            lines: lines_or_stdin(lines)?,
        },
        UiAction::Open { close } => Message::Open {
            plugin: plugin()?,
            open: !close,
        },
        UiAction::Send { text, steer } => Message::Send {
            text: text.join(" "),
            steer: *steer,
            plugin: plugin().ok(),
        },
    };
    send(&message)
}

/// `-` reads the lines from stdin.
fn lines_or_stdin(lines: &[String]) -> Result<Vec<String>> {
    if lines != ["-"] {
        return Ok(lines.to_vec());
    }
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text)?;
    Ok(text.lines().map(String::from).collect())
}

#[cfg(unix)]
fn send(message: &Message) -> Result<()> {
    use std::io::{BufRead, BufReader, Write};
    let Some(path) = std::env::var_os("LUMO_SOCKET") else {
        bail!(
            "no Owl session to send to: $LUMO_SOCKET is set inside one, for its plugins, hooks and commands"
        );
    };
    let mut stream = std::os::unix::net::UnixStream::connect(&path)
        .with_context(|| format!("couldn't reach the session at {}", path.display()))?;
    writeln!(stream, "{}", serde_json::to_string(message)?)?;
    let mut reply = String::new();
    BufReader::new(stream).read_line(&mut reply)?;
    let reply: serde_json::Value = serde_json::from_str(&reply).unwrap_or_default();
    match reply["ok"].as_bool() {
        Some(true) => Ok(()),
        _ => bail!(
            "the session said no: {}",
            reply["error"].as_str().unwrap_or("no reply")
        ),
    }
}

#[cfg(not(unix))]
fn send(_message: &Message) -> Result<()> {
    bail!("`lumo ui` isn't available on Windows yet")
}
