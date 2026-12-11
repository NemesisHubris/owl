//! `/rewind`: a panel that goes back to just before one of your messages, in two steps. First
//! the list of messages (what each would undo under it, `(current)` at the end), then what to
//! do from that message: restore the code and/or the conversation, or summarise from or up to it.
//! Owl addition.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use lumo_core::RewindPoint;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use std::cell::Cell;

use crate::screen::Frame;
use crate::text::{sanitize, truncate};
use crate::theme;

/// What closing the panel with a choice asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Rewind {
        turn: usize,
        code: bool,
        conversation: bool,
    },
    Summarize {
        turn: usize,
        from: bool,
    },
    /// Branch from now instead, keeping the summary the conversation was compacted to.
    Branch,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Stay,
    Close,
    Do(Action),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Step {
    Pick,
    Confirm,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Option_ {
    CodeAndConversation,
    Conversation,
    Code,
    /// A point from before a compaction: carry on from the summary instead.
    FromSummary,
    SummarizeFrom,
    SummarizeUpTo,
    NeverMind,
}

impl Option_ {
    fn label(self) -> &'static str {
        match self {
            Self::CodeAndConversation => "Restore code and conversation",
            Self::Conversation => "Restore conversation",
            Self::Code => "Restore code",
            Self::FromSummary => "Branch from the summary instead",
            Self::SummarizeFrom => "Summarize from here",
            Self::SummarizeUpTo => "Summarize up to here",
            Self::NeverMind => "Never mind",
        }
    }
}

pub struct Rewind {
    points: Vec<RewindPoint>,
    /// The row on the first step: a message, or `points.len()` for `(current)`.
    at: usize,
    step: Step,
    choice: usize,
    now_ms: u64,
    /// The height of the panel as last drawn, for working out which row a click is on.
    height: Cell<usize>,
}

impl Rewind {
    pub fn new(points: Vec<RewindPoint>, now_ms: u64) -> Self {
        let at = points.len();
        Self {
            points,
            at,
            step: Step::Pick,
            choice: 0,
            now_ms,
            height: Cell::new(24),
        }
    }

    fn point(&self) -> Option<&RewindPoint> {
        self.points.get(self.at)
    }

    /// The choices on the second step: the code ones only where files changed.
    fn options(&self) -> Vec<Option_> {
        let mut v = vec![];
        if self.point().is_some_and(|p| p.files > 0) {
            v.push(Option_::CodeAndConversation);
            v.push(Option_::Conversation);
            v.push(Option_::Code);
        } else {
            v.push(Option_::Conversation);
        }
        if self.point().is_some_and(|p| p.before_compaction) {
            v.push(Option_::FromSummary);
        }
        v.extend([
            Option_::SummarizeFrom,
            Option_::SummarizeUpTo,
            Option_::NeverMind,
        ]);
        v
    }

    pub fn on_key(&mut self, k: KeyEvent) -> Outcome {
        if k.kind == KeyEventKind::Release {
            return Outcome::Stay;
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match self.step {
            Step::Pick => {
                let last = self.points.len();
                match k.code {
                    KeyCode::Esc | KeyCode::Char('q') => return Outcome::Close,
                    KeyCode::Char('c') if ctrl => return Outcome::Close,
                    KeyCode::Up | KeyCode::Char('k') => self.at = self.at.saturating_sub(1),
                    KeyCode::Down | KeyCode::Char('j') => self.at = (self.at + 1).min(last),
                    KeyCode::Home => self.at = 0,
                    KeyCode::End => self.at = last,
                    KeyCode::Enter => {
                        if self.at >= last {
                            return Outcome::Close;
                        }
                        self.step = Step::Confirm;
                        self.choice = 0;
                    }
                    _ => {}
                }
            }
            Step::Confirm => {
                let options = self.options();
                match k.code {
                    KeyCode::Esc => self.step = Step::Pick,
                    KeyCode::Char('c') if ctrl => return Outcome::Close,
                    KeyCode::Up | KeyCode::Char('k') => self.choice = self.choice.saturating_sub(1),
                    KeyCode::Down | KeyCode::Char('j') => {
                        self.choice = (self.choice + 1).min(options.len() - 1);
                    }
                    KeyCode::Char(c) if c.is_ascii_digit() => {
                        let n = c.to_digit(10).unwrap_or(0) as usize;
                        if (1..=options.len()).contains(&n) {
                            self.choice = n - 1;
                            return self.confirm();
                        }
                    }
                    KeyCode::Enter => return self.confirm(),
                    _ => {}
                }
            }
        }
        Outcome::Stay
    }

    fn confirm(&self) -> Outcome {
        let Some(p) = self.point() else {
            return Outcome::Close;
        };
        let turn = p.turn;
        match self.options().get(self.choice) {
            Some(Option_::CodeAndConversation) => Outcome::Do(Action::Rewind {
                turn,
                code: true,
                conversation: true,
            }),
            Some(Option_::Conversation) => Outcome::Do(Action::Rewind {
                turn,
                code: false,
                conversation: true,
            }),
            Some(Option_::Code) => Outcome::Do(Action::Rewind {
                turn,
                code: true,
                conversation: false,
            }),
            Some(Option_::FromSummary) => Outcome::Do(Action::Branch),
            Some(Option_::SummarizeFrom) => Outcome::Do(Action::Summarize { turn, from: true }),
            Some(Option_::SummarizeUpTo) => Outcome::Do(Action::Summarize { turn, from: false }),
            _ => Outcome::Close,
        }
    }

    /// Click on panel row `row` (counted from the panel's top rule): the step's own rows.
    #[allow(dead_code)] // wired to the mouse with the other panels
    pub fn click(&mut self, row: usize) -> Outcome {
        match self.step {
            Step::Pick => {
                if let Some(i) = self.row_at(row) {
                    self.at = i;
                    return self.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                }
            }
            Step::Confirm => {
                if let Some(i) = self.option_row(row) {
                    self.choice = i;
                    return self.confirm();
                }
            }
        }
        Outcome::Stay
    }

    // Row positions as drawn, for clicks: see `render`.
    fn row_at(&self, row: usize) -> Option<usize> {
        let (first, shown) = self.window(self.room(self.height.get()));
        let body = row.checked_sub(Self::PICK_TOP)?;
        let slot = body / 3;
        (slot < shown).then_some(first + slot)
    }

    fn option_row(&self, row: usize) -> Option<usize> {
        let top = self.confirm_options_top();
        let i = row.checked_sub(top)?;
        (i < self.options().len()).then_some(i)
    }

    /// Rows above the first message on the first step: rule, title, subtitle, blank.
    const PICK_TOP: usize = 4;

    fn confirm_lines(&self) -> Vec<Line<'static>> {
        let Some(p) = self.point() else {
            return vec![];
        };
        let code = p.files > 0;
        let mut out = vec![
            Line::styled(
                if code {
                    "Restore the code and/or conversation to the point before you sent this message:"
                } else {
                    "Restore the conversation to the point before you sent this message:"
                },
                Style::default(),
            ),
            Line::default(),
        ];
        let mut quote = sanitize(p.text.lines().next().unwrap_or("")).to_string();
        if p.text.lines().count() > 1 {
            quote.push_str(" …");
        }
        out.push(Line::from(vec![
            Span::styled("│ ", theme::muted()),
            Span::styled(quote, theme::bold()),
        ]));
        out.push(Line::from(vec![
            Span::styled("│ ", theme::muted()),
            Span::styled(format!("({})", self.age(p.at_ms)), theme::muted()),
        ]));
        out.push(Line::default());
        out.push(Line::styled(
            "The conversation goes back to before this message; the original stays as a branch.",
            theme::muted(),
        ));
        out.push(Line::styled(
            if code {
                format!("The code will be restored: {}.", change_text(p, true))
            } else {
                "The code will be unchanged.".to_string()
            },
            theme::muted(),
        ));
        if p.before_compaction {
            out.push(Line::styled(
                "From before a compaction: going back restores the full older text, not the summary.",
                Style::default().fg(theme::warn()),
            ));
        }
        if p.lost > 0 {
            out.push(Line::styled(
                format!(
                    "{} file(s) can't be put back: their original wasn't kept.",
                    p.lost
                ),
                Style::default().fg(theme::warn()),
            ));
        }
        out.push(Line::default());
        out
    }

    fn confirm_options_top(&self) -> usize {
        // rule, title, blank, then the lines above the options.
        3 + self.confirm_lines().len()
    }

    fn age(&self, at_ms: u64) -> String {
        let secs = self.now_ms.saturating_sub(at_ms) / 1000;
        match secs {
            0..=59 => "just now".into(),
            60..=3599 => format!("{}m ago", secs / 60),
            3600..=86_399 => format!("{}h ago", secs / 3600),
            _ => format!("{}d ago", secs / 86_400),
        }
    }

    /// How many message slots (three rows each) fit in a panel `height` rows tall.
    fn room(&self, height: usize) -> usize {
        // rule, title, subtitle, blank above; the (current) row, blank and keys line below.
        (height.saturating_sub(Self::PICK_TOP + 3) / 3).max(1)
    }

    /// The first message shown and how many, keeping the selection in view.
    fn window(&self, room: usize) -> (usize, usize) {
        let total = self.points.len();
        let shown = room.min(total);
        let first = if self.at < shown {
            0
        } else {
            (self.at + 1 - shown).min(total.saturating_sub(shown))
        };
        (first, shown)
    }

    pub fn render(&self, width: usize, height: usize) -> Frame {
        let width = width.max(30);
        let height = height.max(10);
        self.height.set(height);
        let mut out: Vec<Line<'static>> = vec![
            Line::styled("─".repeat(width), theme::accent()),
            Line::styled("Rewind", theme::bold().fg(theme::ACCENT)),
        ];
        match self.step {
            Step::Pick => {
                out.push(Line::styled(
                    "Restore the code and/or conversation to the point before…",
                    Style::default(),
                ));
                out.push(Line::default());
                let (first, shown) = self.window(self.room(height));
                if first > 0 {
                    // The marker takes the place of the blank row above the first message.
                    out.pop();
                    out.push(Line::styled(format!("  ↑ {first} earlier"), theme::muted()));
                }
                for i in first..first + shown {
                    let p = &self.points[i];
                    let on = i == self.at;
                    let st = if on {
                        theme::accent().add_modifier(Modifier::BOLD)
                    } else {
                        Style::default()
                    };
                    let mark = if on { "❯ " } else { "  " };
                    out.push(truncate(
                        Line::from(vec![
                            Span::styled(mark, theme::accent().add_modifier(Modifier::BOLD)),
                            Span::styled(
                                sanitize(p.text.lines().next().unwrap_or("")).to_string(),
                                st,
                            ),
                        ]),
                        width,
                    ));
                    out.push(truncate(
                        Line::from(vec![
                            Span::raw("    "),
                            Span::styled(code_line(p), theme::muted()),
                        ]),
                        width,
                    ));
                    out.push(Line::default());
                }
                let on = self.at == self.points.len();
                out.push(Line::from(vec![
                    Span::styled(
                        if on { "❯ " } else { "  " },
                        theme::accent().add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        "(current)",
                        if on {
                            theme::accent().add_modifier(Modifier::BOLD)
                        } else {
                            theme::muted()
                        },
                    ),
                ]));
                while out.len() + 2 < height {
                    out.push(Line::default());
                }
                out.push(Line::default());
                out.push(Line::styled(
                    "↑/↓ to navigate · enter to continue · esc to cancel",
                    theme::muted(),
                ));
            }
            Step::Confirm => {
                out.push(Line::default());
                for l in self.confirm_lines() {
                    out.push(truncate(l, width));
                }
                for (i, o) in self.options().iter().enumerate() {
                    let on = i == self.choice;
                    out.push(Line::from(vec![
                        Span::styled(
                            if on { "❯ " } else { "  " },
                            theme::accent().add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            format!("{}. {}", i + 1, o.label()),
                            if on {
                                theme::accent().add_modifier(Modifier::BOLD)
                            } else {
                                Style::default()
                            },
                        ),
                    ]));
                }
                while out.len() + 2 < height {
                    out.push(Line::default());
                }
                out.push(Line::default());
                out.push(Line::styled(
                    "enter to confirm · esc to go back",
                    theme::muted(),
                ));
            }
        }
        // Everything under the rule is indented two columns, as in Claude Code's panel.
        for l in out.iter_mut().skip(1) {
            if !l.spans.is_empty() {
                l.spans.insert(0, Span::raw("  "));
                *l = truncate(l.clone(), width);
            }
        }
        (out, None)
    }
}

/// `3 files +14 −3`, or the file's name for one: what the agent's changes since this message
/// came to (the restore adds the lines the agent removed, so the numbers swap).
fn change_text(p: &RewindPoint, _for_restore: bool) -> String {
    let what = if p.files == 1 {
        "1 file".to_string()
    } else {
        format!("{} files", p.files)
    };
    format!("{what} +{} −{}", p.minus, p.plus)
}

fn code_line(p: &RewindPoint) -> String {
    if p.files == 0 {
        "⚠ No code restore".to_string()
    } else {
        change_text(p, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(turn: usize, text: &str, files: usize) -> RewindPoint {
        RewindPoint {
            turn,
            text: text.into(),
            at_ms: 0,
            files,
            plus: 1,
            minus: 4,
            lost: 0,
            before_compaction: false,
        }
    }

    fn key(c: KeyCode) -> KeyEvent {
        KeyEvent::new(c, KeyModifiers::NONE)
    }

    #[test]
    fn it_starts_on_current_and_walks_up_to_a_message() {
        let mut r = Rewind::new(vec![point(1, "a", 0), point(2, "b", 0)], 1000);
        assert_eq!(r.on_key(key(KeyCode::Enter)), Outcome::Close);
        r.on_key(key(KeyCode::Up));
        assert_eq!(r.point().unwrap().turn, 2);
        assert_eq!(r.on_key(key(KeyCode::Enter)), Outcome::Stay);
        assert_eq!(r.step, Step::Confirm);
        // Without changed files, the code choices aren't offered.
        assert_eq!(
            r.options().iter().map(|o| o.label()).collect::<Vec<_>>(),
            [
                "Restore conversation",
                "Summarize from here",
                "Summarize up to here",
                "Never mind"
            ]
        );
        assert_eq!(
            r.on_key(key(KeyCode::Enter)),
            Outcome::Do(Action::Rewind {
                turn: 2,
                code: false,
                conversation: true
            })
        );
    }

    #[test]
    fn code_choices_appear_when_files_changed_and_digits_choose() {
        let mut r = Rewind::new(vec![point(1, "a", 2)], 0);
        r.on_key(key(KeyCode::Up));
        r.on_key(key(KeyCode::Enter));
        assert_eq!(r.options().len(), 6);
        assert_eq!(
            r.on_key(key(KeyCode::Char('3'))),
            Outcome::Do(Action::Rewind {
                turn: 1,
                code: true,
                conversation: false
            })
        );
        assert_eq!(
            r.on_key(key(KeyCode::Char('5'))),
            Outcome::Do(Action::Summarize {
                turn: 1,
                from: false
            })
        );
        assert_eq!(r.on_key(key(KeyCode::Char('6'))), Outcome::Close);
    }

    #[test]
    fn esc_goes_back_a_step_then_closes() {
        let mut r = Rewind::new(vec![point(1, "a", 0)], 0);
        r.on_key(key(KeyCode::Up));
        r.on_key(key(KeyCode::Enter));
        assert_eq!(r.on_key(key(KeyCode::Esc)), Outcome::Stay);
        assert_eq!(r.step, Step::Pick);
        assert_eq!(r.on_key(key(KeyCode::Esc)), Outcome::Close);
    }

    #[test]
    fn a_long_list_keeps_the_selection_in_view() {
        let pts: Vec<_> = (1..=30).map(|n| point(n, &format!("m{n}"), 0)).collect();
        let mut r = Rewind::new(pts, 0);
        for _ in 0..30 {
            r.on_key(key(KeyCode::Up));
        }
        assert_eq!(r.at, 0);
        let room = r.room(16);
        assert_eq!(r.window(room).0, 0);
        r.at = 29;
        let (first, shown) = r.window(room);
        assert!(first + shown > 29);
    }

    #[test]
    fn a_click_on_a_message_opens_the_choices_and_a_click_on_a_choice_does_it() {
        let mut r = Rewind::new(vec![point(1, "a", 0), point(2, "b", 0)], 0);
        // Rows: 4 above, then three rows per message.
        assert_eq!(r.click(Rewind::PICK_TOP), Outcome::Stay);
        assert_eq!(r.step, Step::Confirm);
        assert_eq!(r.point().unwrap().turn, 1);
        let top = r.confirm_options_top();
        assert_eq!(
            r.click(top),
            Outcome::Do(Action::Rewind {
                turn: 1,
                code: false,
                conversation: true
            })
        );
    }

    #[test]
    fn a_point_from_before_a_compaction_offers_the_summary() {
        let mut old = point(1, "first", 0);
        old.before_compaction = true;
        let mut r = Rewind::new(vec![old, point(2, "second", 0)], 0);
        r.at = 0;
        r.step = Step::Confirm;
        let labels: Vec<&str> = r.options().into_iter().map(Option_::label).collect();
        assert!(
            labels.contains(&"Branch from the summary instead"),
            "{labels:?}"
        );
        r.choice = labels
            .iter()
            .position(|l| *l == "Branch from the summary instead")
            .unwrap();
        assert_eq!(r.confirm(), Outcome::Do(Action::Branch));
        // A point after it doesn't.
        r.at = 1;
        assert!(!r.options().contains(&Option_::FromSummary));
    }
}
