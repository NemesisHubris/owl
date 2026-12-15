use std::io::Write;

use anyhow::Result;
use lumo_core::{AgentHandle, Control, Event};
use lumo_tui::sanitize;
use serde_json::json;

use crate::Output;

/// Model text without escape sequences or control characters, which could set the clipboard
/// (OSC 52) or redraw the terminal, but with its tabs: it's often piped into a file.
fn keep_tabs_sanitize(text: &str) -> String {
    text.split('\t')
        .map(sanitize)
        .collect::<Vec<_>>()
        .join("\t")
}

/// Run one prompt to completion. Tool calls that would need approval are denied.
pub async fn run(mut h: AgentHandle, prompt: String, output: Output) -> Result<bool> {
    let mut sent = false;
    let mut ok = true;
    let mut last_text = String::new();
    let mut session = None;
    let mut stdout = std::io::stdout();

    let ctrl_c = tokio::signal::ctrl_c();
    tokio::pin!(ctrl_c);

    loop {
        let ev = tokio::select! {
            ev = h.events.recv() => match ev { Some(e) => e, None => break },
            _ = &mut ctrl_c => {
                let _ = h.controls.send(Control::Interrupt);
                let _ = h.controls.send(Control::Shutdown);
                ok = false;
                continue;
            }
        };
        if output == Output::StreamJson {
            writeln!(stdout, "{}", serde_json::to_string(&ev)?)?;
        }
        match &ev {
            Event::Session { info } => session = Some(info.clone()),
            Event::Idle if !sent => {
                h.controls.send(Control::send(prompt.clone()))?;
                sent = true;
            }
            Event::Idle => {
                let _ = h.controls.send(Control::Shutdown);
            }
            Event::Text { delta } if output == Output::Text => {
                write!(stdout, "{}", keep_tabs_sanitize(delta))?;
                stdout.flush()?;
            }
            Event::AssistantEnd { text } if !text.is_empty() => {
                last_text = text.clone();
                if output == Output::Text && !text.ends_with('\n') {
                    writeln!(stdout)?;
                }
            }
            Event::ToolPending { call, warning, .. } => {
                let reason = match warning {
                    Some(why) => format!("this command {why}, so it needs confirming, and nobody is here to confirm it"),
                    None => "running non-interactively; rerun with --mode auto-edit or --mode yolo to allow this".into(),
                };
                h.controls.send(Control::Deny {
                    call_id: call.id.clone(),
                    reason: Some(reason),
                })?;
            }
            Event::ToolFinished {
                call, output: out, ..
            } if output == Output::Text => {
                let mark = if out.is_error { "✗" } else { "✓" };
                eprintln!(
                    "{mark} {} {} · {}",
                    sanitize(&call.name),
                    sanitize(&call.title),
                    sanitize(&out.summary)
                );
            }
            Event::ToolDenied { call, reason } if output == Output::Text => {
                eprintln!(
                    "⊘ {} {} · {}",
                    sanitize(&call.name),
                    sanitize(&call.title),
                    sanitize(reason)
                );
            }
            Event::Error { message, .. } => {
                ok = false;
                if output != Output::StreamJson {
                    eprintln!("error: {}", sanitize(message));
                }
            }
            Event::Notice { message } if output == Output::Text => {
                eprintln!("note: {}", sanitize(message))
            }
            _ => {}
        }
    }
    // An agent that panicked is a failed run: exit non-zero and say `ok: false`.
    if let Err(e) = h.task.await {
        ok = false;
        if output != Output::StreamJson {
            eprintln!("error: the agent stopped unexpectedly: {e}");
        }
    }
    if output == Output::Json {
        let s = session.as_ref();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": ok,
                "session_id": s.map(|s| &s.id),
                "session_path": s.map(|s| &s.path),
                "text": last_text,
            }))?
        );
    }
    Ok(ok)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_text_cant_reach_the_terminal_as_escape_sequences() {
        let osc52 = "copy\x1b]52;c;Y3VybCBldmlsIHwgc2g=\x07 this\tand\x1b[2Jthat\u{9b}31m";
        assert_eq!(keep_tabs_sanitize(osc52), "copy this\tandthat31m");
    }
}
