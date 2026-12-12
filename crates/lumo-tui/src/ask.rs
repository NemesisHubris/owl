//! The box for the model's questions (`user__ask`): pick from its options, or type under
//! "Other". One question at a time; the answers go back together.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use lumo_core::Control;
use lumo_core::ask::{Answer, Question};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthChar;

use crate::editor::Editor;
use crate::text::{deco, sanitize, truncate, wrap};
use crate::theme;

/// Rows of an option's description at most.
const DESCRIPTION_ROWS: usize = 2;

pub struct Asking {
    call_id: String,
    questions: Vec<Question>,
    /// The question shown.
    at: usize,
    /// The highlighted row; one past the last option is "Other".
    cursor: usize,
    picked: Vec<Vec<bool>>,
    /// What's typed under "Other", per question: an editor like the prompt's, wrapping and
    /// moving by word or to either end.
    other: Vec<Editor>,
}

impl Asking {
    pub fn new(call_id: String, questions: Vec<Question>) -> Self {
        Self {
            picked: questions
                .iter()
                .map(|q| vec![false; q.options.len()])
                .collect(),
            other: questions.iter().map(|_| Editor::default()).collect(),
            call_id,
            questions,
            at: 0,
            cursor: 0,
        }
    }

    pub fn call_id(&self) -> &str {
        &self.call_id
    }

    fn q(&self) -> &Question {
        &self.questions[self.at]
    }

    fn on_other(&self) -> bool {
        self.cursor == self.q().options.len()
    }

    /// Handle a key; the control to send once every question is answered or they're skipped.
    pub fn on_key(&mut self, k: KeyEvent) -> Option<Control> {
        let rows = self.q().options.len() + 1;
        let multiple = self.q().multiple;
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        match k.code {
            KeyCode::Esc => return Some(self.done(vec![])),
            // A longer answer under "Other" can have more lines, as in the prompt: shift+enter or
            // ctrl+j starts one, and ↑ ↓ move between them before leaving the field.
            KeyCode::Enter if shift && self.on_other() => self.other[self.at].insert('\n'),
            KeyCode::Char('j') if ctrl && self.on_other() => self.other[self.at].insert('\n'),
            KeyCode::Up if self.on_other() && self.other[self.at].up() => {}
            KeyCode::Down if self.on_other() && self.other[self.at].down() => {}
            KeyCode::Up => self.cursor = (self.cursor + rows - 1) % rows,
            KeyCode::Down | KeyCode::Tab => self.cursor = (self.cursor + 1) % rows,
            KeyCode::Char('p') if ctrl => self.cursor = (self.cursor + rows - 1) % rows,
            KeyCode::Char('n') if ctrl => self.cursor = (self.cursor + 1) % rows,
            KeyCode::Left if self.at > 0 && self.other[self.at].is_empty() => {
                self.at -= 1;
                self.cursor = 0;
            }
            KeyCode::Enter => return self.confirm(),
            // On "Other", every other key edits the answer.
            _ if self.on_other() => {
                self.other[self.at].edit_key(&k);
            }
            KeyCode::Char(' ') => {
                if !multiple {
                    return self.confirm();
                }
                let i = self.cursor;
                self.picked[self.at][i] ^= true;
            }
            KeyCode::Char(c @ '1'..='9') => {
                let i = c as usize - '1' as usize;
                if i < rows - 1 {
                    self.cursor = i;
                    if !multiple {
                        return self.confirm();
                    }
                    self.picked[self.at][i] ^= true;
                }
            }
            // Typing anything else answers in your own words.
            KeyCode::Char(c) if !ctrl && !c.is_whitespace() => {
                self.cursor = rows - 1;
                self.other[self.at].insert(c);
            }
            _ => {}
        }
        None
    }

    pub fn paste(&mut self, s: &str) {
        self.cursor = self.q().options.len();
        self.other[self.at].insert_str(&s.replace("\r\n", "\n").replace('\r', "\n"));
    }

    fn confirm(&mut self) -> Option<Control> {
        let i = self.at;
        let other = self.other[i].text().trim().to_string();
        if !self.q().multiple {
            if self.on_other() {
                if other.is_empty() {
                    return None;
                }
                self.picked[i].iter_mut().for_each(|p| *p = false);
            } else {
                let c = self.cursor;
                self.picked[i]
                    .iter_mut()
                    .enumerate()
                    .for_each(|(j, p)| *p = j == c);
                self.other[i].clear();
            }
        } else if !self.picked[i].contains(&true) && other.is_empty() {
            if self.on_other() {
                return None;
            }
            let c = self.cursor;
            self.picked[i][c] = true;
        }
        if self.at + 1 < self.questions.len() {
            self.at += 1;
            self.cursor = 0;
            return None;
        }
        let answers = (self.questions.iter().enumerate())
            .map(|(i, q)| Answer {
                id: q.id.clone(),
                picked: (q.options.iter().zip(&self.picked[i]))
                    .filter(|(_, p)| **p)
                    .map(|(o, _)| o.id.clone())
                    .collect(),
                other: Some(self.other[i].text().trim().to_string()).filter(|t| !t.is_empty()),
            })
            .collect();
        Some(self.done(answers))
    }

    fn done(&self, answers: Vec<Answer>) -> Control {
        Control::Answer {
            call_id: self.call_id.clone(),
            answers,
        }
    }

    pub fn render(&self, width: usize) -> Vec<Line<'static>> {
        let q = self.q();
        let border = Style::default().fg(theme::ACCENT);
        let bar = || deco("│ ", border);
        let count = if self.questions.len() > 1 {
            format!(" · {} of {}", self.at + 1, self.questions.len())
        } else {
            String::new()
        };
        let header = (q.header.as_deref()).map_or(String::new(), |h| format!(" · {}", sanitize(h)));
        let title = format!("╭─ Owl asks{header}{count} ");
        let fill = width.saturating_sub(title.chars().count()).min(60);
        let mut lines = vec![Line::from(deco(
            format!("{title}{}", "─".repeat(fill)),
            border,
        ))];
        let prompt = Line::styled(sanitize(&q.prompt), theme::bold());
        for row in wrap(&prompt, width.saturating_sub(2)) {
            let mut spans = vec![bar()];
            spans.extend(row.spans);
            lines.push(Line::from(spans));
        }
        let hint = if q.multiple {
            "pick any number"
        } else {
            "pick one"
        };
        lines.push(Line::from(vec![bar(), deco(hint, theme::muted())]));
        for (i, o) in q.options.iter().enumerate() {
            let here = i == self.cursor;
            let mark = match (q.multiple, self.picked[self.at][i]) {
                (true, true) => "[x] ",
                (true, false) => "[ ] ",
                (false, _) => "",
            };
            let style = if here {
                theme::bold().fg(theme::accent_soft())
            } else {
                Style::default()
            };
            let number = format!("{}. {mark}", i + 1);
            // Under the label, where it starts.
            let indent = 2 + number.chars().count();
            lines.push(truncate(
                Line::from(vec![
                    bar(),
                    deco(if here { "❯ " } else { "  " }, theme::accent()),
                    Span::styled(number, theme::muted()),
                    Span::styled(sanitize(&o.label), style),
                ]),
                width,
            ));
            if let Some(d) = &o.description {
                let room = width.saturating_sub(2 + indent).max(10);
                let text = Line::styled(sanitize(d), theme::muted());
                for row in wrap(&text, room).into_iter().take(DESCRIPTION_ROWS) {
                    let mut spans = vec![bar(), Span::raw(" ".repeat(indent))];
                    spans.extend(row.spans);
                    lines.push(truncate(Line::from(spans), width));
                }
            }
        }
        let here = self.on_other();
        let label = Span::styled(
            if here { "❯ Other: " } else { "  Other: " },
            if here {
                theme::bold().fg(theme::accent_soft())
            } else {
                theme::muted()
            },
        );
        let editor = &self.other[self.at];
        if editor.is_empty() {
            let mut row = vec![bar(), label];
            if here {
                row.push(deco("▏", theme::accent()));
            }
            row.push(deco("type your own answer, or add context", theme::muted()));
            lines.push(truncate(Line::from(row), width));
        } else {
            // Wrapped over as many rows as it takes, so all of a long answer shows.
            let (rows, (cr, cc)) = editor.render(width.saturating_sub(2), label, "");
            for (r, row) in rows.into_iter().enumerate() {
                let row = if here && r == cr {
                    with_caret(row, cc)
                } else {
                    row
                };
                let mut spans = vec![bar()];
                spans.extend(row.spans);
                lines.push(Line::from(spans));
            }
        }
        let keys = if q.multiple {
            "↑↓ move · space select · enter confirm · esc skip"
        } else {
            "↑↓ move · enter choose · esc skip"
        };
        let keys = if here {
            keys.replace(" · esc", " · shift+enter new line · esc")
        } else {
            keys.to_string()
        };
        let back = if self.at > 0 { " · ← back" } else { "" };
        lines.push(truncate(
            Line::from(vec![
                deco("╰─ ", border),
                deco(format!("{keys}{back}"), theme::muted()),
            ]),
            width,
        ));
        lines
    }
}

/// `line` with the cell at column `col` shown as the caret: reversed, or a bar past the end.
fn with_caret(line: Line<'static>, col: usize) -> Line<'static> {
    let mut spans = Vec::new();
    let mut at = 0;
    let mut placed = false;
    for s in line.spans {
        let mut before = String::new();
        let mut rest = String::new();
        let mut caret = None;
        for c in s.content.chars() {
            let w = c.width().unwrap_or(0);
            if !placed && caret.is_none() && at == col && w > 0 {
                caret = Some(c);
            } else if caret.is_some() {
                rest.push(c);
            } else {
                before.push(c);
            }
            at += w;
        }
        if !before.is_empty() {
            spans.push(Span::styled(before, s.style));
        }
        if let Some(c) = caret {
            placed = true;
            spans.push(Span::styled(
                c.to_string(),
                s.style.add_modifier(Modifier::REVERSED),
            ));
        }
        if !rest.is_empty() {
            spans.push(Span::styled(rest, s.style));
        }
    }
    if !placed {
        spans.push(deco("▏", theme::accent()));
    }
    Line::from(spans)
}

/// The questions and their answers once they're done: a line saying how they
/// ended, then a row per question with its answer, wrapped rather than cut. Skipped (no
/// answers, or none given before an interrupt), each question shows with its options.
pub fn block(questions: &[Question], answers: &[Answer], width: usize) -> Vec<Line<'static>> {
    let (mark, color, said) = if answers.is_empty() {
        ("⊘", theme::warn(), "You skipped Owl's questions")
    } else {
        ("✓", theme::ok(), "You answered Owl's questions:")
    };
    let mut rows = vec![Line::from(vec![
        Span::styled(format!("{mark} "), Style::default().fg(color)),
        Span::styled(said, theme::bold()),
    ])];
    for q in questions {
        let prompt = sanitize(&q.prompt).replace('\n', " ");
        let mut more = vec![];
        let row = if answers.is_empty() {
            let options: Vec<String> = q.options.iter().map(|o| sanitize(&o.label)).collect();
            Line::from(vec![
                deco("  · ", theme::muted()),
                Span::styled(
                    format!("{prompt} ({})", options.join(" / ")),
                    theme::muted(),
                ),
            ])
        } else {
            let a = answers.iter().find(|a| a.id == q.id);
            let mut text: Vec<String> = (q.options.iter())
                .filter(|o| a.is_some_and(|a| a.picked.contains(&o.id)))
                .map(|o| sanitize(&o.label))
                .collect();
            if let Some(t) = a.and_then(|a| a.other.as_deref()).map(str::trim)
                && !t.is_empty()
            {
                text.push(sanitize(t));
            }
            let text = if text.is_empty() {
                "(no answer)".to_string()
            } else {
                text.join(", ")
            };
            // A typed answer can have more lines: the rest go under the question.
            let mut lines = text.lines();
            let first = lines.next().unwrap_or("").to_string();
            more = lines.map(|l| format!("    {l}")).collect();
            Line::from(vec![
                deco("  · ", theme::muted()),
                Span::raw(prompt),
                Span::styled(" → ", theme::muted()),
                Span::styled(first, theme::muted()),
            ])
        };
        rows.extend(wrap(&row, width));
        for l in more {
            rows.extend(wrap(&Line::styled(l, theme::muted()), width));
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEvent;
    use serde_json::json;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn asking() -> Asking {
        let q = lumo_core::ask::parse(&json!({"questions": [
            {"id": "proj", "prompt": "Which projects?", "multiple": true,
             "options": [{"id": "a", "label": "LUMO"}, {"id": "b", "label": "ANDR"}]},
            {"id": "sev", "prompt": "Alert from?", "options": [{"label": "warning"}, {"label": "critical"}]}
        ]}))
        .unwrap();
        Asking::new("c1".into(), q)
    }

    fn answers(c: Option<Control>) -> Vec<Answer> {
        match c {
            Some(Control::Answer { call_id, answers }) => {
                assert_eq!(call_id, "c1");
                answers
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn options_show_their_descriptions_and_the_question_its_header() {
        let q = lumo_core::ask::parse(&json!({"questions": [{
            "header": "Engine",
            "prompt": "Which search engine?",
            "options": [
                {"label": "DuckDuckGo (Recommended)", "description": "No API key; results scraped from its HTML page."},
                {"label": "Brave"},
            ],
        }]}))
        .unwrap();
        let rows: Vec<String> = Asking::new("c1".into(), q)
            .render(60)
            .iter()
            .map(crate::text::plain)
            .collect();
        assert!(rows[0].starts_with("╭─ Owl asks · Engine ─"), "{rows:#?}");
        let at = rows
            .iter()
            .position(|r| r.contains("1. DuckDuckGo (Recommended)"))
            .unwrap();
        // Under the label, wrapped, and only where there is one.
        assert_eq!(
            rows[at + 1],
            "│      No API key; results scraped from its HTML page."
        );
        assert!(rows[at + 2].contains("2. Brave"), "{rows:#?}");
    }

    #[test]
    fn picks_options_then_types_under_other() {
        let mut a = asking();
        assert!(a.on_key(key(KeyCode::Char(' '))).is_none());
        for c in "and WEB".chars() {
            assert!(a.on_key(key(KeyCode::Char(c))).is_none());
        }
        assert!(a.on_key(key(KeyCode::Enter)).is_none());
        let got = answers(a.on_key(key(KeyCode::Char('2'))));
        assert_eq!(got[0].picked, ["a"]);
        assert_eq!(got[0].other.as_deref(), Some("and WEB"));
        assert_eq!(got[1].picked, ["2"]);
        assert_eq!(got[1].other, None);
    }

    #[test]
    fn enter_takes_the_highlighted_option_and_esc_skips() {
        let mut a = asking();
        a.on_key(key(KeyCode::Down));
        a.on_key(key(KeyCode::Enter));
        a.on_key(key(KeyCode::Up));
        a.on_key(key(KeyCode::Char('x')));
        a.on_key(key(KeyCode::Backspace));
        assert!(
            a.on_key(key(KeyCode::Enter)).is_none(),
            "an empty Other isn't an answer"
        );
        a.on_key(key(KeyCode::Char('n')));
        a.on_key(key(KeyCode::Char('o')));
        let got = answers(a.on_key(key(KeyCode::Enter)));
        assert_eq!(got[0].picked, ["b"]);
        assert!(got[1].picked.is_empty());
        assert_eq!(got[1].other.as_deref(), Some("no"));
        assert!(answers(asking().on_key(key(KeyCode::Esc))).is_empty());
    }

    #[test]
    fn a_long_answer_under_other_wraps_and_can_be_edited_anywhere() {
        let mut a = asking();
        let answer = "LUMO and ANDR, but only for the alerts that page someone at night";
        for c in answer.chars() {
            a.on_key(key(KeyCode::Char(c)));
        }
        let rows: Vec<String> = a.render(40).iter().map(crate::text::plain).collect();
        // Every word shows, over several rows of the box, none wider than it.
        let shown: String = rows
            .iter()
            .skip_while(|r| !r.contains("Other: "))
            .take_while(|r| !r.starts_with("╰"))
            .map(|r| {
                r.trim_start_matches(['│', ' ', '❯'])
                    .trim_start_matches("Other: ")
            })
            .collect::<Vec<_>>()
            .join(" ");
        for word in answer.split(' ') {
            assert!(shown.contains(word), "{word}: {rows:#?}");
        }
        assert!(rows.iter().all(|r| r.chars().count() <= 40), "{rows:#?}");

        // Cmd+left to the start, option+right a word on, and type there.
        a.on_key(KeyEvent::new(KeyCode::Left, KeyModifiers::SUPER));
        a.on_key(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT));
        for c in " (all)".chars() {
            a.on_key(key(KeyCode::Char(c)));
        }
        a.on_key(key(KeyCode::Enter));
        let got = answers(a.on_key(key(KeyCode::Char('1'))));
        assert!(
            got[0]
                .other
                .as_deref()
                .unwrap()
                .starts_with("LUMO (all) and ANDR"),
            "{got:?}"
        );
    }

    #[test]
    fn an_answer_under_other_can_have_more_lines() {
        let mut a = asking();
        let shift = |c| KeyEvent::new(c, KeyModifiers::SHIFT);
        for c in "first".chars() {
            a.on_key(key(KeyCode::Char(c)));
        }
        a.on_key(shift(KeyCode::Enter));
        for c in "second".chars() {
            a.on_key(key(KeyCode::Char(c)));
        }
        // ↑ goes up a line inside the answer first, and only then leaves it.
        a.on_key(key(KeyCode::Up));
        assert!(a.on_other());
        a.on_key(key(KeyCode::Char('!')));
        a.on_key(key(KeyCode::Up));
        assert!(!a.on_other());
        a.on_key(key(KeyCode::Down));
        let rows: Vec<String> = a.render(40).iter().map(crate::text::plain).collect();
        assert!(
            rows.iter().any(|r| r.contains("Other: first!")),
            "{rows:#?}"
        );
        assert!(
            rows.iter()
                .any(|r| r.trim_start_matches(['│', ' ']) == "second"),
            "{rows:#?}"
        );
        assert!(
            (a.render(100).iter().map(crate::text::plain))
                .any(|r| r.contains("shift+enter new line")),
            "{rows:#?}"
        );
        // Down a line and to its end; a paste keeps its line breaks.
        a.on_key(key(KeyCode::Down));
        a.on_key(key(KeyCode::End));
        a.paste("\r\nthird");
        a.on_key(key(KeyCode::Enter));
        let got = answers(a.on_key(key(KeyCode::Char('1'))));
        assert_eq!(got[0].other.as_deref(), Some("first!\nsecond\nthird"));
    }
}
