//! A subagent opened from the list under the prompt: what it has done so far, a box to send it a
//! message (its task named on the box's top rule, as in Claude Code), and the same list of agents
//! underneath, to move to another agent or back to the main one. Esc goes back. Owl addition.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use lumo_core::{AgentState, AgentStatus};
use ratatui::style::Style;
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
    /// The list's cursor moves by this many rows (↑ and ↓).
    Move(isize),
    /// Enter on the list with nothing typed: the row the cursor is on.
    Pick,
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
    /// Which row of the last drawing is which row of the list (0 is main), for clicks.
    drawn: std::cell::RefCell<Vec<(usize, usize)>>,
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
            drawn: Default::default(),
        }
    }

    /// The list row (0 is main) drawn on panel row `row`, if one is.
    pub fn select_row(&self, row: usize) -> Option<usize> {
        self.drawn
            .borrow()
            .iter()
            .find(|(r, _)| *r == row)
            .map(|(_, i)| *i)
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
            KeyCode::Up => return Outcome::Move(-1),
            KeyCode::Down => return Outcome::Move(1),
            KeyCode::PageUp => self.up += 10,
            KeyCode::PageDown => self.up = self.up.saturating_sub(10),
            KeyCode::End => self.up = 0,
            KeyCode::Enter => {
                let text = self.input.trim().to_string();
                if !text.is_empty() {
                    self.input.clear();
                    return Outcome::Say(text);
                }
                return Outcome::Pick;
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

    /// The view `height` rows tall for the agent `status`: what it did, the box with its task on
    /// the top rule, and `list` (the rows of the agent list, drawn by the app) under it.
    pub fn render(
        &self,
        status: &AgentStatus,
        width: usize,
        height: usize,
        list: Vec<(Option<usize>, Line<'static>)>,
    ) -> Vec<Line<'static>> {
        let width = width.max(30);
        let height = height.max(8);
        let running = status.state == AgentState::Running;
        let (state, style) = match status.state {
            AgentState::Running => ("running", Style::default().fg(theme::accent_soft())),
            AgentState::Done => ("finished", Style::default().fg(theme::ok())),
            AgentState::Failed => ("failed", Style::default().fg(theme::err())),
            AgentState::Stopped => ("stopped", theme::muted()),
        };
        // The box: a rule with the task on a tab at its right end, the line to type in, a rule.
        let label = format!(
            " {} ",
            sanitize(&status.task)
                .chars()
                .take(width / 2)
                .collect::<String>()
        );
        let fill = width.saturating_sub(label.chars().count() + 1);
        let top = Line::from(vec![
            Span::styled("─".repeat(fill), theme::accent()),
            Span::styled(
                label,
                Style::default()
                    .fg(ratatui::style::Color::Black)
                    .bg(theme::ACCENT),
            ),
            Span::styled("─", theme::accent()),
        ]);
        let typed = if self.input.is_empty() {
            Span::styled(
                if running {
                    format!("Message @{}…", sanitize(&status.name))
                } else {
                    format!(
                        "Ask the main agent about @{}'s work…",
                        sanitize(&status.name)
                    )
                },
                theme::muted(),
            )
        } else {
            Span::raw(format!("{}▏", self.input))
        };
        let input = truncate(
            Line::from(vec![
                Span::styled("› ", theme::bold().fg(theme::ACCENT)),
                typed,
            ]),
            width,
        );
        let bottom = Line::styled("─".repeat(width), theme::accent());
        let status_row = Line::from(vec![
            Span::styled(format!("  {} {state}", sanitize(&status.name)), style),
            Span::styled(
                format!(
                    "  ·  {} tool call{} · {} tok",
                    status.tool_calls,
                    if status.tool_calls == 1 { "" } else { "s" },
                    status.tokens,
                ),
                theme::muted(),
            ),
        ]);
        let extra = usize::from(!self.note.is_empty());
        let fixed = 4 + list.len() + extra;
        let room = height.saturating_sub(fixed);
        let body = wrap_all(&self.lines, width.saturating_sub(2));
        let end = body
            .len()
            .saturating_sub(self.up.min(body.len().saturating_sub(1)));
        let start = end.saturating_sub(room);
        let mut out: Vec<Line<'static>> = Vec::new();
        out.extend(body[start..end].iter().cloned().map(|l| {
            let mut spans = vec![Span::raw("  ")];
            spans.extend(l.spans);
            Line::from(spans)
        }));
        // The transcript starts at the top and the screen is filled down to the box, as Claude
        // Code's is.
        while out.len() < room {
            out.push(Line::default());
        }
        out.push(truncate(status_row, width));
        if !self.note.is_empty() {
            out.push(Line::styled(
                format!("  {}", sanitize(&self.note)),
                Style::default().fg(theme::warn()),
            ));
        }
        out.push(top);
        out.push(input);
        out.push(bottom);
        let mut drawn = self.drawn.borrow_mut();
        drawn.clear();
        for (index, line) in list {
            if let Some(i) = index {
                drawn.push((out.len(), i));
            }
            out.push(line);
        }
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
        // Enter with nothing typed is the list's choice, ↑ ↓ move its cursor.
        assert_eq!(
            v.on_key(key(KeyCode::Enter, KeyModifiers::NONE)),
            Outcome::Pick
        );
        assert_eq!(
            v.on_key(key(KeyCode::Down, KeyModifiers::NONE)),
            Outcome::Move(1)
        );
        assert_eq!(
            v.on_key(key(KeyCode::Up, KeyModifiers::NONE)),
            Outcome::Move(-1)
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
