//! Full-screen pager, for the transcript (ctrl+o). It's drawn over the conversation like the
//! review, and ctrl+o again closes it, so nothing lands in the scrollback.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::text::{Line, Span};

use crate::screen::Frame;
use crate::text::wrap_all;
use crate::theme;

/// One entry of what the pager shows. With a `brief` form it is shown that way until it is
/// opened (a click, or `d` for all of them).
#[derive(Clone)]
pub struct Item {
    pub full: Vec<Line<'static>>,
    pub brief: Option<Vec<Line<'static>>>,
}

pub struct Pager {
    title: String,
    items: Vec<Item>,
    /// Entries a click opened.
    open: Vec<bool>,
    /// Every entry whole (`d`).
    all: bool,
    /// The first line shown, among the lines wrapped to the last width drawn.
    top: usize,
    /// Rows of text at the last draw, for paging.
    page: usize,
    /// The width the lines were last wrapped to, and for each entry its wrapped lines. Cleared
    /// when what is shown changes.
    wrapped: Option<(usize, Vec<Vec<Line<'static>>>)>,
    /// Whether the last line has been on screen.
    saw_end: bool,
}

impl Pager {
    pub fn new(title: String, lines: Vec<Line<'static>>) -> Self {
        Self::items(
            title,
            vec![Item {
                full: lines,
                brief: None,
            }],
        )
    }

    pub fn items(title: String, items: Vec<Item>) -> Self {
        Self {
            title,
            open: vec![false; items.len()],
            items,
            all: false,
            top: 0,
            page: 1,
            wrapped: None,
            saw_end: false,
        }
    }

    /// Items, opened at the last lines.
    pub fn items_at_end(title: String, items: Vec<Item>) -> Self {
        Self {
            top: usize::MAX,
            ..Self::items(title, items)
        }
    }

    /// Whether the last line has been drawn: everything was on screen at some point.
    pub fn saw_the_end(&self) -> bool {
        self.saw_end
    }

    fn whole(&self, i: usize) -> bool {
        self.all || self.open[i] || self.items[i].brief.is_none()
    }

    /// Scrolls, or returns true when the pager should close.
    pub fn on_key(&mut self, k: KeyEvent) -> bool {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let page = self.page.max(1) as isize;
        let by = match k.code {
            KeyCode::Char('o') if ctrl => return true,
            KeyCode::Char('c') if ctrl => return true,
            KeyCode::Esc | KeyCode::Char('q') => return true,
            KeyCode::Char('d') => {
                self.all = !self.all;
                self.wrapped = None;
                0
            }
            KeyCode::Up | KeyCode::Char('k') => -1,
            KeyCode::Down | KeyCode::Char('j') | KeyCode::Enter => 1,
            KeyCode::PageUp | KeyCode::Char('b') => -page,
            KeyCode::PageDown | KeyCode::Char(' ') => page,
            KeyCode::Home | KeyCode::Char('g') => isize::MIN / 2,
            KeyCode::End | KeyCode::Char('G') => isize::MAX / 2,
            _ => 0,
        };
        self.top = self.top.saturating_add_signed(by);
        false
    }

    /// The wheel scrolls; a click on an entry that has a short form opens or closes it.
    pub fn on_mouse(&mut self, m: MouseEvent) {
        match m.kind {
            MouseEventKind::ScrollUp => self.top = self.top.saturating_sub(3),
            MouseEventKind::ScrollDown => self.top = self.top.saturating_add(3),
            MouseEventKind::Down(MouseButton::Left) if m.row >= 1 => {
                let line = self.top + m.row as usize - 1;
                let Some((_, parts)) = &self.wrapped else {
                    return;
                };
                let mut start = 0;
                for (i, part) in parts.iter().enumerate() {
                    if line < start + part.len() {
                        if self.items[i].brief.is_some() && !self.all {
                            self.open[i] = !self.open[i];
                            self.wrapped = None;
                        }
                        return;
                    }
                    start += part.len();
                }
            }
            _ => {}
        }
    }

    pub fn render(&mut self, width: usize, height: usize) -> Frame {
        if self.wrapped.as_ref().is_none_or(|(w, _)| *w != width) {
            let parts = (0..self.items.len())
                .map(|i| {
                    let lines = match (&self.items[i].brief, self.whole(i)) {
                        (Some(b), false) => b,
                        _ => &self.items[i].full,
                    };
                    let mut wrapped = if i > 0 { vec![Line::default()] } else { vec![] };
                    wrapped.extend(wrap_all(lines, width));
                    wrapped
                })
                .collect();
            self.wrapped = Some((width, parts));
        }
        let lines: Vec<&Line<'static>> = (self.wrapped.as_ref().expect("just wrapped").1)
            .iter()
            .flatten()
            .collect();
        // A header and a footer around the text.
        self.page = height.saturating_sub(2).max(1);
        self.top = self.top.min(lines.len().saturating_sub(self.page));
        let end = (self.top + self.page).min(lines.len());
        self.saw_end |= end == lines.len();

        let mut rows = vec![Line::from(vec![
            Span::styled(format!("── {} ", self.title), theme::bold()),
            Span::styled(
                format!("· lines {}–{end} of {}", self.top + 1, lines.len()),
                theme::muted(),
            ),
        ])];
        rows.extend(lines[self.top..end].iter().map(|l| (*l).clone()));
        rows.resize(self.page + 1, Line::default());
        let has_brief = self.items.iter().any(|i| i.brief.is_some());
        rows.push(Line::styled(
            if has_brief {
                format!(
                    "↑↓ wheel scroll · click a call to open it · d: {} · ctrl+o, esc or q closes",
                    if self.all { "shorten all" } else { "open all" }
                )
            } else {
                "↑↓ j k scroll · space b page · g G ends · ctrl+o, esc or q closes".to_string()
            },
            theme::muted(),
        ));
        (rows, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn pages_through_and_closes_on_ctrl_o() {
        let lines = (1..=50).map(|n| Line::raw(format!("line {n}"))).collect();
        let mut p = Pager::new("Bash cargo test".into(), lines);
        let (rows, _) = p.render(40, 12);
        assert_eq!(rows.len(), 12);
        assert_eq!(rows[1], Line::raw("line 1"));
        assert!(rows[0].to_string().contains("lines 1–10 of 50"));

        assert!(!p.on_key(key(KeyCode::PageDown)));
        assert_eq!(p.render(40, 12).0[1], Line::raw("line 11"));
        assert!(!p.on_key(key(KeyCode::End)));
        let (rows, _) = p.render(40, 12);
        assert_eq!(rows[10], Line::raw("line 50"), "the end, not past it");
        assert!(!p.on_key(key(KeyCode::Char('g'))));
        assert_eq!(p.render(40, 12).0[1], Line::raw("line 1"));

        let ctrl_o = KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL);
        assert!(p.on_key(ctrl_o));
        assert!(p.on_key(key(KeyCode::Esc)));
    }

    #[test]
    fn long_lines_wrap_to_the_width() {
        let mut p = Pager::new("x".into(), vec![Line::raw("a".repeat(25))]);
        let (rows, _) = p.render(10, 6);
        assert_eq!(
            rows[1..4],
            [
                Line::raw("a".repeat(10)),
                Line::raw("a".repeat(10)),
                Line::raw("a".repeat(5))
            ]
        );
    }

    fn text_of(rows: &[Line<'static>]) -> String {
        rows.iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn call(n: usize) -> Item {
        let head = Line::raw(format!("✓ Bash call {n}"));
        let mut full = vec![head.clone()];
        full.extend((1..=20).map(|i| Line::raw(format!("  output {i} of call {n}"))));
        Item {
            brief: Some(vec![head, Line::raw("  … 20 lines · click to open")]),
            full,
        }
    }

    #[test]
    fn calls_show_briefly_until_opened_by_a_click_or_d() {
        let mut p = Pager::items("Transcript".into(), vec![call(1), call(2)]);
        let shown = text_of(&p.render(60, 20).0);
        assert!(
            shown.contains("Bash call 2") && !shown.contains("output 3 of call 1"),
            "{shown}"
        );
        // Row 1 is the first call's head: a click opens it.
        p.on_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 3,
            row: 1,
            modifiers: KeyModifiers::NONE,
        });
        let shown = text_of(&p.render(60, 40).0);
        assert!(
            shown.contains("output 20 of call 1") && !shown.contains("output 1 of call 2"),
            "{shown}"
        );
        // `d` opens every call and closes them again.
        p.on_key(key(KeyCode::Char('d')));
        assert!(text_of(&p.render(60, 60).0).contains("output 20 of call 2"));
        p.on_key(key(KeyCode::Char('d')));
        assert!(!text_of(&p.render(60, 60).0).contains("output 20 of call 2"));
    }

    #[test]
    fn the_wheel_scrolls() {
        let lines = (1..=50).map(|n| Line::raw(format!("line {n}"))).collect();
        let mut p = Pager::new("x".into(), lines);
        p.render(40, 12);
        let wheel = |kind| MouseEvent {
            kind,
            column: 0,
            row: 5,
            modifiers: KeyModifiers::NONE,
        };
        p.on_mouse(wheel(MouseEventKind::ScrollDown));
        assert_eq!(p.render(40, 12).0[1], Line::raw("line 4"));
        p.on_mouse(wheel(MouseEventKind::ScrollUp));
        p.on_mouse(wheel(MouseEventKind::ScrollUp));
        assert_eq!(p.render(40, 12).0[1], Line::raw("line 1"));
    }
}
