//! A settings panel for `/config`: a few rows, each a name and its current value. Up and down
//! move, space or enter changes the value to the next one, esc closes. A change takes effect on
//! closing the panel, by running the same command you would type (`/privacy on`), with no note per change. Owl addition; meant for the
//! handful of settings that deserve a screen, not for every command.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};

use crate::screen::Frame;
use crate::text::{sanitize, truncate};
use crate::theme;

pub struct Setting {
    /// The command that changes it, without the slash: `privacy` runs `/privacy <value>`.
    pub command: &'static str,
    pub label: &'static str,
    pub hint: &'static str,
    /// A sentence for each value, shown instead of `hint` while that value is the current one.
    pub notes: Vec<&'static str>,
    pub values: Vec<String>,
    pub at: usize,
    /// The value when the panel opened, so closing applies only what changed.
    pub start: usize,
}

pub struct Settings {
    rows: Vec<Setting>,
    at: usize,
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Stay,
    Close,
}

impl Settings {
    pub fn new(mut rows: Vec<Setting>) -> Self {
        for r in &mut rows {
            r.start = r.at;
        }
        Self { rows, at: 0 }
    }

    /// The rows whose value is not what it was on opening, as command and value.
    pub fn changes(&self) -> Vec<(&'static str, String)> {
        (self.rows.iter())
            .filter(|r| r.at != r.start)
            .filter_map(|r| r.values.get(r.at).map(|v| (r.command, v.clone())))
            .collect()
    }

    pub fn on_key(&mut self, k: KeyEvent) -> Outcome {
        if k.kind == KeyEventKind::Release {
            return Outcome::Stay;
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let last = self.rows.len().saturating_sub(1);
        match k.code {
            KeyCode::Esc | KeyCode::Char('q') => return Outcome::Close,
            KeyCode::Char('c') if ctrl => return Outcome::Close,
            KeyCode::Up | KeyCode::Char('k') => self.at = self.at.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => self.at = (self.at + 1).min(last),
            KeyCode::Home => self.at = 0,
            KeyCode::End => self.at = last,
            KeyCode::Char(' ') | KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => {
                return self.step(1);
            }
            KeyCode::Left | KeyCode::Char('h') => return self.step(-1),
            _ => {}
        }
        Outcome::Stay
    }

    fn step(&mut self, by: isize) -> Outcome {
        let Some(row) = self.rows.get_mut(self.at) else {
            return Outcome::Stay;
        };
        let n = row.values.len() as isize;
        if n < 2 {
            return Outcome::Stay;
        }
        row.at = (row.at as isize + by).rem_euclid(n) as usize;
        Outcome::Stay
    }

    pub fn render(&self, width: usize, height: usize) -> Frame {
        let width = width.max(30);
        let mut out: Vec<Line<'static>> = Vec::new();
        out.push(Line::styled("─".repeat(width), theme::accent()));
        out.push(Line::styled("Settings", theme::bold().fg(theme::ACCENT)));
        out.push(Line::styled(
            "Changes apply when you close this. Everything else lives in ~/.lumo/config.json.",
            theme::muted(),
        ));
        let label_w = self
            .rows
            .iter()
            .map(|r| r.label.chars().count())
            .max()
            .unwrap_or(0)
            + 3;
        let value_w = self
            .rows
            .iter()
            .flat_map(|r| r.values.iter().map(|v| v.chars().count()))
            .max()
            .unwrap_or(0)
            + 3;
        for (n, r) in self.rows.iter().enumerate() {
            let on = n == self.at;
            let st = if on {
                theme::accent().add_modifier(Modifier::BOLD)
            } else {
                ratatui::style::Style::default()
            };
            let value = r.values.get(r.at).map(String::as_str).unwrap_or("");
            let mut spans = vec![
                Span::styled(
                    if on { "❯ " } else { "  " },
                    theme::accent().add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!("{:<label_w$}", r.label), st),
                Span::styled(format!("{:<value_w$}", sanitize(value)), st),
            ];
            if on {
                spans.push(Span::styled(
                    r.notes.get(r.at).copied().unwrap_or(r.hint),
                    theme::muted(),
                ));
            }
            out.push(truncate(Line::from(spans), width));
        }
        while out.len() + 1 < height {
            out.push(Line::default());
        }
        out.push(Line::styled(
            "↑/↓ to navigate · space to change · esc to close",
            theme::muted(),
        ));
        (out, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows() -> Vec<Setting> {
        vec![
            Setting {
                command: "privacy",
                label: "Privacy guard",
                hint: "",
                values: vec!["off".into(), "on".into()],
                at: 0,
                start: 0,
                notes: vec![],
            },
            Setting {
                command: "theme",
                label: "Theme",
                hint: "",
                values: vec!["dark".into(), "light".into(), "auto".into()],
                at: 0,
                start: 0,
                notes: vec![],
            },
        ]
    }

    fn key(c: KeyCode) -> KeyEvent {
        KeyEvent::new(c, KeyModifiers::NONE)
    }

    #[test]
    fn space_changes_the_row_you_are_on() {
        let mut s = Settings::new(rows());
        assert_eq!(s.on_key(key(KeyCode::Char(' '))), Outcome::Stay);
        assert_eq!(s.on_key(key(KeyCode::Down)), Outcome::Stay);
        assert_eq!(s.on_key(key(KeyCode::Left)), Outcome::Stay);
        // Nothing runs until the panel closes, and then only what changed.
        assert_eq!(
            s.changes(),
            [("privacy", "on".to_string()), ("theme", "auto".to_string())]
        );
        assert_eq!(s.on_key(key(KeyCode::Esc)), Outcome::Close);
        s.on_key(key(KeyCode::Left));
        s.on_key(key(KeyCode::Right));
        assert_eq!(s.changes().len(), 2);
    }
}
