//! A one-line-per-item list that opens over the conversation: type to search, arrows to move,
//! enter to choose, esc to leave. Owl uses it for `/resume`, `/skills`, `/plugins`, `/hooks` and
//! the other lists that used to scroll away as text. The caller says what choosing a row does.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::screen::Frame;
use crate::text::{line_width, sanitize, truncate};
use crate::theme;

/// One row. `id` is handed back when the row is chosen.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Row {
    pub id: String,
    pub label: String,
    pub detail: String,
    /// Short text kept to the right of the row, such as a scope or an age.
    pub tag: String,
    /// A row the user is already on, drawn with a mark.
    pub current: bool,
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Stay,
    Close,
    Choose(String),
}

pub struct Picker {
    title: String,
    /// Shown instead of the list when there are no rows at all.
    empty: String,
    /// What enter does, for the footer ("resume", "details").
    enter: String,
    rows: Vec<Row>,
    filter: String,
    /// Index into the filtered rows.
    at: usize,
}

impl Picker {
    pub fn new(title: &str, enter: &str, empty: &str, rows: Vec<Row>) -> Self {
        let at = rows.iter().position(|r| r.current).unwrap_or(0);
        Self {
            title: title.to_string(),
            empty: empty.to_string(),
            enter: enter.to_string(),
            rows,
            filter: String::new(),
            at,
        }
    }

    /// Row indexes that match what was typed: every typed letter in order somewhere in the
    /// label, detail or tag (so `rsm` finds "resume"), rows that start with it first.
    fn shown(&self) -> Vec<usize> {
        if self.filter.is_empty() {
            return (0..self.rows.len()).collect();
        }
        let want: Vec<char> = self.filter.to_lowercase().chars().collect();
        let mut scored: Vec<(u8, usize)> = vec![];
        for (i, r) in self.rows.iter().enumerate() {
            let label = r.label.to_lowercase();
            let all = format!("{label} {} {}", r.detail.to_lowercase(), r.tag.to_lowercase());
            let typed = self.filter.to_lowercase();
            let rank = if label.starts_with(&typed) {
                0
            } else if label.contains(&typed) {
                1
            } else if want.len() >= 3 && in_order(&label, &want) {
                2
            } else if all.contains(&typed) {
                3
            } else {
                continue;
            };
            scored.push((rank, i));
        }
        scored.sort();
        scored.into_iter().map(|(_, i)| i).collect()
    }

    pub fn on_key(&mut self, k: KeyEvent) -> Outcome {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        let n = self.shown().len();
        let last = n.saturating_sub(1);
        match k.code {
            KeyCode::Char('c') if ctrl => return Outcome::Close,
            KeyCode::Esc if self.filter.is_empty() => return Outcome::Close,
            KeyCode::Esc => {
                self.filter.clear();
                self.at = 0;
            }
            KeyCode::Char('q') if self.filter.is_empty() && !ctrl && !alt => return Outcome::Close,
            KeyCode::Up | KeyCode::Char('p') if ctrl || k.code == KeyCode::Up => {
                self.at = self.at.saturating_sub(1)
            }
            KeyCode::Down | KeyCode::Char('n') if ctrl || k.code == KeyCode::Down => {
                self.at = (self.at + 1).min(last)
            }
            KeyCode::Char('k') if self.filter.is_empty() && !ctrl && !alt => {
                self.at = self.at.saturating_sub(1)
            }
            KeyCode::Char('j') if self.filter.is_empty() && !ctrl && !alt => {
                self.at = (self.at + 1).min(last)
            }
            KeyCode::PageUp => self.at = self.at.saturating_sub(8),
            KeyCode::PageDown => self.at = (self.at + 8).min(last),
            KeyCode::Home => self.at = 0,
            KeyCode::End => self.at = last,
            KeyCode::Enter => {
                let shown = self.shown();
                if let Some(&i) = shown.get(self.at) {
                    return Outcome::Choose(self.rows[i].id.clone());
                }
            }
            KeyCode::Backspace => {
                self.filter.pop();
                self.at = 0;
            }
            KeyCode::Char(c) if !ctrl && !alt => {
                self.filter.push(c);
                self.at = 0;
            }
            _ => {}
        }
        Outcome::Stay
    }

    pub fn paste(&mut self, s: &str) {
        self.filter.extend(s.chars().filter(|c| !c.is_control()));
        self.at = 0;
    }

    pub fn render(&self, width: usize, height: usize) -> Frame {
        let width = width.max(20);
        let height = height.max(6);
        let mut out: Vec<Line<'static>> = vec![];
        let t = format!("── {} ", sanitize(&self.title));
        let fill = width.saturating_sub(unicode_width::UnicodeWidthStr::width(t.as_str()));
        out.push(Line::from(vec![
            Span::styled(t, theme::bold()),
            Span::styled("─".repeat(fill), theme::muted()),
        ]));
        let shown = self.shown();
        if self.rows.is_empty() {
            out.push(Line::styled(format!("  {}", self.empty), theme::muted()));
        } else {
            out.push(Line::from(vec![
                Span::styled("  search ", theme::muted()),
                Span::raw(sanitize(&self.filter)),
                Span::styled(
                    if self.filter.is_empty() { "type to filter" } else { "▏" },
                    theme::muted(),
                ),
            ]));
            // Room for the rows: everything but the title, search and footer.
            let room = height.saturating_sub(out.len() + 1).max(1);
            let top = if self.at >= room { self.at + 1 - room } else { 0 };
            let name_w = shown
                .iter()
                .map(|&i| unicode_width::UnicodeWidthStr::width(self.rows[i].label.as_str()))
                .max()
                .unwrap_or(0)
                .clamp(8, if shown.iter().all(|&i| self.rows[i].detail.is_empty()) { width.saturating_sub(8).max(8) } else { 34 });
            if shown.is_empty() {
                out.push(Line::styled("  nothing matches", theme::muted()));
            }
            for (pos, &i) in shown.iter().enumerate().skip(top).take(room) {
                let r = &self.rows[i];
                let on = pos == self.at;
                let label = truncate(Line::raw(sanitize(&r.label)), name_w);
                let pad = name_w.saturating_sub(line_width(&label));
                let mut spans = vec![Span::styled(
                    if on { "❯ " } else { "  " },
                    theme::accent().add_modifier(Modifier::BOLD),
                )];
                spans.extend(label.spans.into_iter().map(|s| {
                    s.style(if on { theme::accent().add_modifier(Modifier::BOLD) } else { Style::default() })
                }));
                spans.push(Span::raw(" ".repeat(pad + 2)));
                if r.current {
                    spans.push(Span::styled("✓ ", theme::accent()));
                }
                spans.push(Span::styled(sanitize(&r.detail), theme::muted()));
                if !r.tag.is_empty() {
                    spans.push(Span::styled(format!("  · {}", sanitize(&r.tag)), theme::muted()));
                }
                out.push(truncate(Line::from(spans), width));
            }
        }
        while out.len() + 1 < height {
            out.push(Line::default());
        }
        let count = if self.rows.is_empty() {
            String::new()
        } else {
            format!(" · {} of {}", (self.at + 1).min(shown.len().max(1)), shown.len())
        };
        out.push(Line::styled(
            format!("↑↓ select · enter {} · type to filter · esc close{count}", self.enter),
            theme::muted(),
        ));
        (out, None)
    }
}

/// Every char of `want`, in order, somewhere in `text`.
fn in_order(text: &str, want: &[char]) -> bool {
    let mut it = want.iter();
    let mut next = it.next();
    for c in text.chars() {
        match next {
            Some(w) if *w == c => next = it.next(),
            Some(_) => {}
            None => break,
        }
    }
    next.is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEvent;

    fn rows() -> Vec<Row> {
        ["resume", "review", "remember", "model"]
            .iter()
            .map(|n| Row {
                id: n.to_string(),
                label: format!("/{n}"),
                detail: format!("{n} detail"),
                ..Default::default()
            })
            .collect()
    }

    fn key(c: KeyCode) -> KeyEvent {
        KeyEvent::new(c, KeyModifiers::NONE)
    }

    #[test]
    fn typing_filters_and_enter_chooses() {
        let mut p = Picker::new("t", "open", "none", rows());
        for c in "rmb".chars() {
            p.on_key(key(KeyCode::Char(c)));
        }
        assert_eq!(p.on_key(key(KeyCode::Enter)), Outcome::Choose("remember".into()));
    }

    #[test]
    fn esc_clears_the_filter_before_closing() {
        let mut p = Picker::new("t", "open", "none", rows());
        p.on_key(key(KeyCode::Char('m')));
        assert_eq!(p.on_key(key(KeyCode::Esc)), Outcome::Stay);
        assert_eq!(p.on_key(key(KeyCode::Esc)), Outcome::Close);
    }

    #[test]
    fn jk_move_only_while_the_search_is_empty() {
        let mut p = Picker::new("t", "open", "none", rows());
        p.on_key(key(KeyCode::Char('j')));
        assert_eq!(p.on_key(key(KeyCode::Enter)), Outcome::Choose("review".into()));
    }

    #[test]
    fn render_fills_the_screen() {
        let p = Picker::new("Sessions", "resume", "none", rows());
        let (lines, _) = p.render(60, 20);
        assert_eq!(lines.len(), 20);
    }
}
