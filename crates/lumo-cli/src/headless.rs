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
///
/// Returns the exit code the caller should leave with, after its own cleanup: 0 on success,
/// 1 on failure, 2 when the reply only asked for clarification. This function never calls
/// `process::exit` itself, so the caller's cleanup (scratch folder, worktree) always runs.
pub async fn run(mut h: AgentHandle, prompt: String, output: Output) -> Result<i32> {
    let mut sent = false;
    let mut ok = true;
    let mut last_text = String::new();
    let mut first_text: Option<String> = None;
    let mut used_tools = false;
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
                if first_text.is_none() {
                    first_text = Some(text.clone());
                }
                last_text = text.clone();
                if output == Output::Text && !text.ends_with('\n') {
                    writeln!(stdout)?;
                }
            }
            Event::ToolPending { call, warning, .. } => {
                used_tools = true;
                let reason = match warning {
                    Some(why) => format!("this command {why}, so it needs confirming, and nobody is here to confirm it"),
                    None => "running non-interactively; rerun with --mode auto-edit or --mode yolo to allow this".into(),
                };
                h.controls.send(Control::Deny {
                    call_id: call.id.clone(),
                    reason: Some(reason),
                })?;
            }
            Event::ToolStarted { .. } => used_tools = true,
            Event::ToolFinished { .. } | Event::ToolDenied { .. } if output != Output::Text => {
                used_tools = true;
            }
            Event::ToolFinished {
                call, output: out, ..
            } if output == Output::Text => {
                used_tools = true;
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
    // A first answer that only asks for clarification, with no tool run, means the task was too
    // ambiguous to act on: say so and exit 2 so a script can tell it apart from success (0) or
    // failure (1).
    if ok {
        if let Some(text) = first_text
            .as_deref()
            .filter(|t| asks_for_clarification(t, used_tools))
        {
            if output == Output::StreamJson {
                eprintln!("clarification needed: {}", sanitize(text.trim()));
            } else {
                eprintln!("clarification needed; rerun with a more specific prompt");
            }
            stdout.flush()?;
            return Ok(2);
        }
    }
    Ok(if ok { 0 } else { 1 })
}

/// Whether a reply reads as a request for clarification rather than an answer. All three must
/// hold: no tool ran this turn, the reply ends with a question mark, and it uses a word that
/// asks for more detail. A reply that ends with a question after real work is just an answer.
fn asks_for_clarification(text: &str, used_tools: bool) -> bool {
    const KEYWORDS: [&str; 9] = [
        "clarify",
        "clarification",
        "unclear",
        "specify",
        "more detail",
        "which one",
        "could you be more specific",
        "please provide",
        "what exactly",
    ];
    if used_tools || !text.trim_end().ends_with('?') {
        return false;
    }
    let lower = text.to_lowercase();
    KEYWORDS.iter().any(|k| lower.contains(k))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_text_cant_reach_the_terminal_as_escape_sequences() {
        let osc52 = "copy\x1b]52;c;Y3VybCBldmlsIHwgc2g=\x07 this\tand\x1b[2Jthat\u{9b}31m";
        assert_eq!(keep_tabs_sanitize(osc52), "copy this\tandthat31m");
    }

    #[test]
    fn clarification_needs_no_tools_a_question_and_a_keyword() {
        assert!(asks_for_clarification("Could you clarify which file you mean?", false));
        assert!(!asks_for_clarification("Could you clarify which file you mean?", true));
        assert!(!asks_for_clarification("Done. Anything else?", false));
        assert!(!asks_for_clarification("The request is unclear.", false));
        assert!(asks_for_clarification("Which one do you mean?", false));
        assert!(asks_for_clarification("Could you be more specific?", false));
        assert!(asks_for_clarification("Please provide the file name?", false));
        assert!(asks_for_clarification("What exactly should I change?", false));
        assert!(!asks_for_clarification("Which one do you mean?", true));
    }
}
