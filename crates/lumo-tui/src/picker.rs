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
    /// Which tab it is under, when the picker has tabs.
    pub group: usize,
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
    /// A heading and tabs ("Help": General, Commands), switched with left and right.
    heading: String,
    tabs: Vec<String>,
    tab: usize,
    /// A line under the list ("For more help: ...").
    note: String,
    /// Read-only text instead of rows: scrolls, and any of enter, esc and q closes it.
    text: Option<Vec<Line<'static>>>,
    /// Where the rows were drawn in the last frame, for clicks: the panel row of the first, the
    /// position in the list of the first, and how many.
    drawn: std::cell::Cell<(usize, usize, usize)>,
    /// The columns each tab's name takes on the heading row in the last frame.
    tab_cols: std::cell::RefCell<Vec<std::ops::Range<usize>>>,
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
            heading: String::new(),
            tabs: Vec::new(),
            tab: 0,
            note: String::new(),
            text: None,
            drawn: Default::default(),
            tab_cols: Default::default(),
        }
    }

    /// Tabs under a heading, as Claude Code's `/help` has: `Help  General  Commands`.
    pub fn with_tabs(mut self, heading: &str, tabs: &[&str], first: usize) -> Self {
        self.heading = heading.to_string();
        self.tabs = tabs.iter().map(|t| t.to_string()).collect();
        self.tab = first.min(self.tabs.len().saturating_sub(1));
        self
    }

    pub fn with_note(mut self, note: &str) -> Self {
        self.note = note.to_string();
        self
    }

    /// A click at `row` and `col` of the panel on a tab's name: that tab opens. `false` if it
    /// was not on one.
    pub fn click_tab(&mut self, row: usize, col: usize) -> bool {
        if row != 1 {
            return false;
        }
        let hit = self.tab_cols.borrow().iter().position(|c| c.contains(&col));
        match hit {
            Some(n) if self.filter.is_empty() => {
                self.tab = n;
                self.at = 0;
                true
            }
            _ => false,
        }
    }

    /// A click on row `row` of the panel (from its top rule): the row there is selected.
    /// `false` if no row is there.
    pub fn select_row(&mut self, row: usize) -> bool {
        let (first, top, count) = self.drawn.get();
        if row < first || row - first >= count {
            return false;
        }
        self.at = top + (row - first);
        true
    }

    /// A panel of text to read and scroll: what a command that only reports something shows.
    pub fn text(title: &str, lines: Vec<Line<'static>>) -> Self {
        let mut p = Self::new(title, "close", "", Vec::new());
        p.text = Some(lines);
        p
    }

    /// Row indexes that match what was typed: every typed letter in order somewhere in the
    /// label, detail or tag (so `rsm` finds "resume"), rows that start with it first.
    fn shown(&self) -> Vec<usize> {
        if self.filter.is_empty() {
            let tab = self.tab;
            let tabbed = !self.tabs.is_empty();
            return (0..self.rows.len())
                .filter(|&i| !tabbed || self.rows[i].group == tab)
                .collect();
        }
        let want: Vec<char> = self.filter.to_lowercase().chars().collect();
        let mut scored: Vec<(u8, usize)> = vec![];
        for (i, r) in self.rows.iter().enumerate() {
            let label = r.label.to_lowercase();
            let all = format!(
                "{label} {} {}",
                r.detail.to_lowercase(),
                r.tag.to_lowercase()
            );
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
        if self.text.is_some() {
            let last = self.text.as_ref().map_or(0, Vec::len).saturating_sub(1);
            match k.code {
                KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => return Outcome::Close,
                KeyCode::Char('c') if ctrl => return Outcome::Close,
                KeyCode::Up | KeyCode::Char('k') => self.at = self.at.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => self.at = (self.at + 1).min(last),
                KeyCode::PageUp | KeyCode::Char('b') => self.at = self.at.saturating_sub(8),
                KeyCode::PageDown | KeyCode::Char(' ') => self.at = (self.at + 8).min(last),
                KeyCode::Home | KeyCode::Char('g') => self.at = 0,
                KeyCode::End | KeyCode::Char('G') => self.at = last,
                _ => {}
            }
            return Outcome::Stay;
        }
        if !self.tabs.is_empty() && self.filter.is_empty() {
            let n = self.tabs.len();
            match k.code {
                KeyCode::Right | KeyCode::Tab => {
                    self.tab = (self.tab + 1) % n;
                    self.at = 0;
                    return Outcome::Stay;
                }
                KeyCode::Left | KeyCode::BackTab => {
                    self.tab = (self.tab + n - 1) % n;
                    self.at = 0;
                    return Outcome::Stay;
                }
                _ => {}
            }
        }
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
        let height = height.max(8);
        let mut out: Vec<Line<'static>> = vec![Line::styled("─".repeat(width), theme::accent())];
        // The heading, with tabs: the open tab filled.
        if self.tabs.is_empty() {
            out.push(Line::styled(
                sanitize(&self.title),
                theme::bold().fg(theme::ACCENT),
            ));
        } else {
            let mut spans = vec![
                Span::styled(sanitize(&self.heading), theme::bold()),
                Span::raw("  "),
            ];
            let mut col =
                unicode_width::UnicodeWidthStr::width(sanitize(&self.heading).as_str()) + 2;
            let mut cols = Vec::new();
            for (n, t) in self.tabs.iter().enumerate() {
                let label = format!(" {} ", sanitize(t));
                let w = unicode_width::UnicodeWidthStr::width(label.as_str());
                cols.push(col..col + w);
                col += w + 1;
                spans.push(if n == self.tab {
                    Span::styled(
                        label,
                        Style::default().bg(theme::ACCENT).fg(theme::on_chip()),
                    )
                } else {
                    Span::raw(label)
                });
                spans.push(Span::raw(" "));
            }
            *self.tab_cols.borrow_mut() = cols;
            out.push(Line::from(spans));
        }
        out.push(Line::default());

        // What goes under the list: a blank line, the note if there is one, a blank line, the keys.
        let bottom = if self.note.is_empty() { 3 } else { 5 };
        let mut more = String::new();
        let keys: String;
        if let Some(text) = &self.text {
            let lines = crate::text::wrap_all(text, width.saturating_sub(2));
            let room = height.saturating_sub(out.len() + bottom).max(1);
            let top = self.at.min(lines.len().saturating_sub(room));
            for l in lines.iter().skip(top).take(room) {
                let mut spans = vec![Span::raw("  ")];
                spans.extend(l.spans.iter().cloned());
                out.push(truncate(Line::from(spans), width));
            }
            let below = lines.len().saturating_sub(top + room);
            if below > 0 {
                more = format!("  ↓ {below} more");
            }
            keys = "↑↓ to scroll · esc to close".to_string();
        } else if self.rows.is_empty() {
            out.push(Line::styled(format!("  {}", self.empty), theme::muted()));
            keys = "esc to close".to_string();
        } else {
            let shown = self.shown();
            out.push(Line::from(vec![
                Span::styled("⌕ ", theme::muted()),
                if self.filter.is_empty() {
                    Span::styled("type to search", theme::muted())
                } else {
                    Span::raw(format!("{}▏", sanitize(&self.filter)))
                },
            ]));
            out.push(Line::default());
            let room = height.saturating_sub(out.len() + bottom).max(1);
            let top = if self.at >= room {
                self.at + 1 - room
            } else {
                0
            };
            let name_w = shown
                .iter()
                .map(|&i| unicode_width::UnicodeWidthStr::width(self.rows[i].label.as_str()))
                .max()
                .unwrap_or(0)
                .clamp(
                    8,
                    if shown.iter().all(|&i| self.rows[i].detail.is_empty()) {
                        width.saturating_sub(8).max(8)
                    } else {
                        34
                    },
                );
            if shown.is_empty() {
                out.push(Line::styled("  nothing matches", theme::muted()));
            }
            self.drawn
                .set((out.len(), top, shown.len().saturating_sub(top).min(room)));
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
                    s.style(if on {
                        theme::accent().add_modifier(Modifier::BOLD)
                    } else {
                        Style::default()
                    })
                }));
                spans.push(Span::raw(" ".repeat(pad + 2)));
                if r.current {
                    spans.push(Span::styled("✓ ", theme::accent()));
                }
                spans.push(Span::styled(sanitize(&r.detail), theme::muted()));
                if !r.tag.is_empty() {
                    spans.push(Span::styled(
                        format!("  · {}", sanitize(&r.tag)),
                        theme::muted(),
                    ));
                }
                out.push(truncate(Line::from(spans), width));
            }
            let below = shown.len().saturating_sub(top + room);
            if below > 0 {
                more = format!("  ↓ {below} more");
            }
            keys = if self.tabs.is_empty() {
                format!(
                    "↑↓ to navigate · enter to {} · type to filter · esc to close",
                    self.enter
                )
            } else {
                "↓ to navigate · ←/→ to switch · enter to choose · esc to close".to_string()
            };
        }
        // The "more" line sits right under the list; the rest is pinned to the bottom.
        out.push(Line::styled(more, theme::muted()));
        // A page of text is as tall as its text, not the screen; a list keeps its height so the
        // screen doesn't jump as the filter narrows it.
        if self.text.is_none() {
            while out.len() + (bottom - 2) < height {
                out.push(Line::default());
            }
        } else {
            out.push(Line::default());
        }
        if !self.note.is_empty() {
            out.push(Line::raw(self.note.clone()));
            out.push(Line::default());
        }
        out.push(Line::styled(keys, theme::muted()));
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
        assert_eq!(
            p.on_key(key(KeyCode::Enter)),
            Outcome::Choose("remember".into())
        );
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
        assert_eq!(
            p.on_key(key(KeyCode::Enter)),
            Outcome::Choose("review".into())
        );
    }

    #[test]
    fn render_fills_the_screen() {
        let p = Picker::new("Sessions", "resume", "none", rows());
        let (lines, _) = p.render(60, 20);
        assert_eq!(lines.len(), 20);
    }

    #[test]
    fn a_click_selects_the_row_drawn_there() {
        let mut p = Picker::new("t", "go", "none", rows());
        let text: Vec<String> = p
            .render(60, 20)
            .0
            .iter()
            .map(|l| l.spans.iter().map(|x| x.content.as_ref()).collect())
            .collect();
        let second = text
            .iter()
            .position(|l| l.contains(&p.rows[1].label))
            .unwrap();
        assert!(p.select_row(second));
        assert_eq!(p.at, 1);
        assert!(!p.select_row(0), "the top rule is not a row");
    }
}
