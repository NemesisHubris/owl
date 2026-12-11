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

#[derive(Default)]
pub struct Setting {
    /// The section it is listed under.
    pub group: &'static str,
    /// The command that changes it, without the slash: `privacy` runs `/privacy <value>`. Empty
    /// for a setting that only lives in the settings file.
    pub command: &'static str,
    /// The key in `config.json` a change is written to (settings with no command, and the ones
    /// a command does not save itself).
    pub config: Option<&'static str>,
    pub label: &'static str,
    /// What the setting does, in a sentence or two: shown under the list for the row you are on.
    pub hint: &'static str,
    /// A sentence for each value, shown instead of `hint` while that value is the current one.
    pub notes: Vec<&'static str>,
    pub values: Vec<String>,
    pub at: usize,
    /// The value when the panel opened, so closing applies only what changed.
    pub start: usize,
    /// When a change takes effect, if not at once ("new sessions").
    pub when: &'static str,
}

/// What closing the panel applies for a row that changed.
#[derive(Debug, PartialEq)]
pub struct Change {
    pub command: &'static str,
    pub config: Option<&'static str>,
    pub value: String,
    pub when: &'static str,
}

pub struct Settings {
    rows: Vec<Setting>,
    at: usize,
    /// The setting each row of the last frame shows (none for a heading or a gap), for clicks.
    drawn: std::cell::RefCell<Vec<Option<usize>>>,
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
        Self {
            rows,
            at: 0,
            drawn: Default::default(),
        }
    }

    /// The rows whose value is not what it was on opening.
    pub fn changes(&self) -> Vec<Change> {
        (self.rows.iter())
            .filter(|r| r.at != r.start)
            .filter_map(|r| {
                r.values.get(r.at).map(|v| Change {
                    command: r.command,
                    config: r.config,
                    value: v.clone(),
                    when: r.when,
                })
            })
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

    /// A click on row `row` of the panel (from its top rule): the setting there is selected.
    /// `false` if no setting is there.
    pub fn select_row(&mut self, row: usize) -> bool {
        let hit = self.drawn.borrow().get(row).copied().flatten();
        if let Some(n) = hit {
            self.at = n;
        }
        hit.is_some()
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
        let height = height.max(8);
        let mut out: Vec<Line<'static>> = Vec::new();
        out.push(Line::styled("─".repeat(width), theme::accent()));
        out.push(Line::styled("Settings", theme::bold().fg(theme::ACCENT)));
        out.push(Line::styled(
            "The picture version of ~/.lumo/config.json. Changes apply when you close this.",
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
            .min(36)
            + 3;
        // The list, with a heading before each group, and where the current row is in it.
        let mut body: Vec<Line<'static>> = Vec::new();
        let mut owners: Vec<Option<usize>> = Vec::new();
        let mut at_line = 0;
        let mut group = "";
        for (n, r) in self.rows.iter().enumerate() {
            if r.group != group {
                group = r.group;
                if !body.is_empty() {
                    body.push(Line::default());
                    owners.push(None);
                }
                body.push(Line::styled(
                    group.to_string(),
                    theme::bold().fg(theme::accent_soft()),
                ));
                owners.push(None);
            }
            let on = n == self.at;
            if on {
                at_line = body.len();
            }
            let st = if on {
                theme::accent().add_modifier(Modifier::BOLD)
            } else {
                ratatui::style::Style::default()
            };
            let value = r.values.get(r.at).map(String::as_str).unwrap_or("");
            let changed = r.at != r.start;
            owners.push(Some(n));
            body.push(truncate(
                Line::from(vec![
                    Span::styled(
                        if on { "❯ " } else { "  " },
                        theme::accent().add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(format!("{:<label_w$}", r.label), st),
                    Span::styled(
                        format!("{:<value_w$}", sanitize(value)),
                        if changed {
                            ratatui::style::Style::default().fg(theme::ok())
                        } else {
                            st
                        },
                    ),
                    Span::styled(
                        if changed && !r.when.is_empty() {
                            format!("({})", r.when)
                        } else {
                            String::new()
                        },
                        theme::muted(),
                    ),
                ]),
                width,
            ));
        }
        // Room for the list: the heading above, and a divider, two lines of explanation and the
        // keys below.
        let room = height.saturating_sub(out.len() + 4).max(3);
        let top = if body.len() <= room {
            0
        } else {
            at_line.saturating_sub(room / 2).min(body.len() - room)
        };
        let list_end = out.len() + room;
        {
            let mut drawn = vec![None; out.len()];
            drawn.extend(owners.iter().skip(top).take(room).copied());
            drawn.resize(list_end, None);
            *self.drawn.borrow_mut() = drawn;
        }
        out.extend(body.into_iter().skip(top).take(room));
        while out.len() < list_end {
            out.push(Line::default());
        }
        // What the row you are on does.
        out.push(Line::styled("─".repeat(width), theme::muted()));
        if let Some(r) = self.rows.get(self.at) {
            let text = r
                .notes
                .get(r.at)
                .copied()
                .filter(|n| !n.is_empty())
                .unwrap_or(r.hint);
            let plain = ratatui::style::Style::default().fg(theme::text());
            let mut lines = crate::text::wrap_all(&[Line::styled(text.to_string(), plain)], width);
            lines.truncate(2);
            out.extend(lines);
            if !r.when.is_empty() {
                out.push(Line::styled(
                    format!("Takes effect: {}", r.when),
                    theme::muted(),
                ));
            }
        }
        while out.len() + 1 < height {
            out.push(Line::default());
        }
        out.push(Line::styled(
            "↑/↓ to navigate · space or ←/→ to change · esc to close and apply",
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
                group: "Safety",
                command: "privacy",
                label: "Privacy guard",
                values: vec!["off".into(), "on".into()],
                ..Default::default()
            },
            Setting {
                group: "Display",
                command: "theme",
                label: "Theme",
                values: vec!["dark".into(), "light".into(), "auto".into()],
                ..Default::default()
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
        let changes: Vec<(&str, String)> = (s.changes().into_iter())
            .map(|c| (c.command, c.value))
            .collect();
        assert_eq!(
            changes,
            [("privacy", "on".to_string()), ("theme", "auto".to_string())]
        );
        assert_eq!(s.on_key(key(KeyCode::Esc)), Outcome::Close);
        s.on_key(key(KeyCode::Left));
        s.on_key(key(KeyCode::Right));
        assert_eq!(s.changes().len(), 2);
    }

    #[test]
    fn a_long_list_scrolls_to_the_row_you_are_on_and_explains_it() {
        let many: Vec<Setting> = (0..30)
            .map(|n| Setting {
                group: if n < 15 { "One" } else { "Two" },
                label: Box::leak(format!("row {n}").into_boxed_str()),
                hint: Box::leak(format!("what row {n} does").into_boxed_str()),
                values: vec!["a".into(), "b".into()],
                when: if n == 29 { "new sessions" } else { "" },
                ..Default::default()
            })
            .collect();
        let mut s = Settings::new(many);
        let text = |s: &Settings| -> String {
            s.render(70, 20)
                .0
                .iter()
                .map(|l| format!("{l}\n"))
                .collect()
        };
        let first = text(&s);
        assert!(
            first.contains("❯ row 0") && first.contains("what row 0 does") && first.contains("One"),
            "{first}"
        );
        assert!(!first.contains("row 29"));
        s.on_key(key(KeyCode::End));
        let last = text(&s);
        assert!(
            last.contains("❯ row 29") && last.contains("what row 29 does"),
            "{last}"
        );
        assert!(last.contains("Takes effect: new sessions"), "{last}");
        assert!(!last.contains("row 0 "));
        assert_eq!(s.render(70, 20).0.len(), 20);
    }

    #[test]
    fn a_click_selects_the_row_drawn_there_and_not_a_heading() {
        let mut s = Settings::new(rows());
        let drawn = s.render(60, 20).0.len();
        assert!(drawn > 0);
        let text: Vec<String> = s
            .render(60, 20)
            .0
            .iter()
            .map(|l| l.spans.iter().map(|x| x.content.as_ref()).collect())
            .collect();
        let theme_row = text.iter().position(|l| l.contains("Theme")).unwrap();
        let heading = text.iter().position(|l| l.trim() == "Display").unwrap();
        assert!(!s.select_row(heading));
        assert!(s.select_row(theme_row));
        s.on_key(key(KeyCode::Enter));
        assert_eq!(s.rows[1].at, 1);
    }
}
