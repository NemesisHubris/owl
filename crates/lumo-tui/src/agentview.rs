//! A subagent opened from the agent bar: what it has done so far, a line to send it a message,
//! and keys to stop it or close it. Esc goes back to the conversation. Owl addition.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use lumo_core::{AgentState, AgentStatus};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::text::{sanitize, truncate, wrap_all};
use crate::theme;

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Stay,
    /// Back to the conversation.
    Back,
    /// Stop the agent; leave it in the bar.
    Stop,
    /// Stop it if it runs, take it out of the bar, and go back.
    Close,
    /// A message for the agent.
    Say(String),
}

pub struct AgentView {
    /// The tool call it belongs to and its number in that call: how the bar finds it again.
    pub call: String,
    pub index: usize,
    input: String,
    /// Rows scrolled up from the end of what it did.
    up: usize,
    /// What it did, as of the last refresh.
    lines: Vec<Line<'static>>,
    /// A line to show under the body: what the last key did.
    note: String,
}

impl AgentView {
    pub fn new(call: String, index: usize, lines: Vec<Line<'static>>) -> Self {
        Self {
            call,
            index,
            input: String::new(),
            up: 0,
            lines,
            note: String::new(),
        }
    }

    pub fn set_lines(&mut self, lines: Vec<Line<'static>>) {
        self.lines = lines;
    }

    pub fn set_note(&mut self, note: impl Into<String>) {
        self.note = note.into();
    }

    pub fn paste(&mut self, text: &str) {
        let first = text.lines().next().unwrap_or("");
        self.input.extend(first.chars().filter(|c| !c.is_control()));
    }

    pub fn on_key(&mut self, k: KeyEvent) -> Outcome {
        if k.kind == KeyEventKind::Release {
            return Outcome::Stay;
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match k.code {
            KeyCode::Esc => return Outcome::Back,
            KeyCode::Char('c') if ctrl => return Outcome::Back,
            KeyCode::Char('s') if ctrl => return Outcome::Stop,
            KeyCode::Char('x') if ctrl => return Outcome::Close,
            KeyCode::Char('u') if ctrl => self.input.clear(),
            KeyCode::Up => self.up += 1,
            KeyCode::Down => self.up = self.up.saturating_sub(1),
            KeyCode::PageUp => self.up += 10,
            KeyCode::PageDown => self.up = self.up.saturating_sub(10),
            KeyCode::End => self.up = 0,
            KeyCode::Enter => {
                let text = self.input.trim().to_string();
                if !text.is_empty() {
                    self.input.clear();
                    return Outcome::Say(text);
                }
            }
            KeyCode::Backspace => {
                self.input.pop();
            }
            KeyCode::Char(c) if !ctrl && !k.modifiers.contains(KeyModifiers::ALT) => {
                self.input.push(c);
            }
            _ => {}
        }
        Outcome::Stay
    }

    /// The panel `height` rows tall for the agent `status`.
    pub fn render(&self, status: &AgentStatus, width: usize, height: usize) -> Vec<Line<'static>> {
        let width = width.max(30);
        let height = height.max(8);
        let running = status.state == AgentState::Running;
        let (state, style) = match status.state {
            AgentState::Running => ("running", Style::default().fg(theme::accent_soft())),
            AgentState::Done => ("finished", Style::default().fg(theme::ok())),
            AgentState::Failed => ("failed", Style::default().fg(theme::err())),
            AgentState::Stopped => ("stopped", theme::muted()),
        };
        let head = vec![
            Line::styled("─".repeat(width), theme::accent()),
            truncate(
                Line::from(vec![
                    Span::styled(sanitize(&status.name), theme::bold().fg(theme::ACCENT)),
                    Span::styled(format!("  {state}"), style),
                    Span::styled(
                        format!(
                            "  ·  {} tool call{} · {} tok  ·  {}",
                            status.tool_calls,
                            if status.tool_calls == 1 { "" } else { "s" },
                            status.tokens,
                            sanitize(&status.task)
                        ),
                        theme::muted(),
                    ),
                ]),
                width,
            ),
        ];
        let body = wrap_all(&self.lines, width.saturating_sub(2));
        let typed = if self.input.is_empty() {
            Span::styled(
                if running {
                    "tell this agent something…"
                } else {
                    "ask about its work (goes to the main agent, it is finished)…"
                },
                theme::muted(),
            )
        } else {
            Span::raw(format!("{}▏", self.input))
        };
        let input = truncate(
            Line::from(vec![
                Span::styled("  ❯ ", theme::accent().add_modifier(Modifier::BOLD)),
                typed,
            ]),
            width,
        );
        let keys = Line::styled(
            if running {
                "  enter sends · ctrl+s stops it · ctrl+x closes it · ↑↓ scroll · esc goes back"
            } else {
                "  enter sends · ctrl+x takes it off the bar · ↑↓ scroll · esc goes back"
            },
            theme::muted(),
        );
        let extra = usize::from(!self.note.is_empty());
        let room = height.saturating_sub(head.len() + 2 + extra);
        let end = body
            .len()
            .saturating_sub(self.up.min(body.len().saturating_sub(1)));
        let start = end.saturating_sub(room);
        let mut out = head;
        out.extend(body[start..end].iter().cloned().map(|l| {
            let mut spans = vec![Span::raw("  ")];
            spans.extend(l.spans);
            Line::from(spans)
        }));
        if !self.note.is_empty() {
            out.push(Line::styled(
                format!("  {}", sanitize(&self.note)),
                Style::default().fg(theme::warn()),
            ));
        }
        out.push(input);
        out.push(keys);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(c: KeyCode, m: KeyModifiers) -> KeyEvent {
        KeyEvent::new(c, m)
    }

    fn view() -> AgentView {
        AgentView::new("c1".into(), 1, vec![Line::raw("read a.rs")])
    }

    #[test]
    fn typing_then_enter_sends_and_the_ctrl_keys_stop_and_close() {
        let mut v = view();
        for c in "look at b.rs".chars() {
            v.on_key(key(KeyCode::Char(c), KeyModifiers::NONE));
        }
        assert_eq!(
            v.on_key(key(KeyCode::Enter, KeyModifiers::NONE)),
            Outcome::Say("look at b.rs".into())
        );
        assert_eq!(
            v.on_key(key(KeyCode::Enter, KeyModifiers::NONE)),
            Outcome::Stay
        );
        assert_eq!(
            v.on_key(key(KeyCode::Char('s'), KeyModifiers::CONTROL)),
            Outcome::Stop
        );
        assert_eq!(
            v.on_key(key(KeyCode::Char('x'), KeyModifiers::CONTROL)),
            Outcome::Close
        );
        assert_eq!(
            v.on_key(key(KeyCode::Esc, KeyModifiers::NONE)),
            Outcome::Back
        );
    }

    #[test]
    fn the_letters_s_and_x_are_typed_not_commands() {
        let mut v = view();
        assert_eq!(
            v.on_key(key(KeyCode::Char('s'), KeyModifiers::NONE)),
            Outcome::Stay
        );
        assert_eq!(v.input, "s");
    }
}
