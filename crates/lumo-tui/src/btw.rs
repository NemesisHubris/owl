//! `/btw`: a side question in a small panel at the bottom of the screen. It is answered from the
//! conversation so far while the main task carries on, with no tools; nothing is saved to the
//! session. Follow-ups are typed under the answer. Owl addition.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::text::{sanitize, truncate, wrap_all};
use crate::theme::{self, SPINNER};

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Stay,
    Close,
    /// Ask the model: the question and the side questions and answers before it.
    Ask {
        id: u64,
        question: String,
        thread: Vec<(String, String)>,
    },
    /// Put this text in the main prompt and close.
    Use(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    Waiting,
    Streaming,
    Done,
    Failed(String),
}

#[derive(Debug, Clone)]
struct Turn {
    id: u64,
    question: String,
    answer: String,
    state: State,
}

#[derive(Default)]
pub struct Btw {
    turns: Vec<Turn>,
    input: String,
    next: u64,
    /// Tokens the side questions used: new prompt, cached part of it, and answers.
    input_tokens: u64,
    cached: u64,
    output: u64,
}

impl Btw {
    /// A panel with its first question already asked.
    pub fn asking(question: &str) -> (Self, Outcome) {
        let mut b = Self::default();
        let out = b.ask(question.to_string());
        (b, out)
    }

    /// A question asked with `/btw` while the panel is open. Ignored while one is being answered.
    pub fn follow_up(&mut self, question: &str) -> Outcome {
        if self.busy() {
            return Outcome::Stay;
        }
        self.ask(question.to_string())
    }

    fn busy(&self) -> bool {
        self.turns
            .last()
            .is_some_and(|t| matches!(t.state, State::Waiting | State::Streaming))
    }

    /// Whether an answer is still arriving, for the animation.
    pub fn working(&self) -> bool {
        self.busy()
    }

    fn ask(&mut self, question: String) -> Outcome {
        let thread = (self.turns.iter())
            .filter(|t| t.state == State::Done)
            .map(|t| (t.question.clone(), t.answer.clone()))
            .collect();
        self.next += 1;
        self.turns.push(Turn {
            id: self.next,
            question: question.clone(),
            answer: String::new(),
            state: State::Waiting,
        });
        Outcome::Ask {
            id: self.next,
            question,
            thread,
        }
    }

    pub fn text(&mut self, id: u64, delta: &str) {
        if let Some(t) = self.turns.iter_mut().find(|t| t.id == id) {
            t.answer.push_str(delta);
            t.state = State::Streaming;
        }
    }

    pub fn done(&mut self, id: u64, input: u64, output: u64, cached: u64) {
        if let Some(t) = self.turns.iter_mut().find(|t| t.id == id) {
            t.state = State::Done;
            self.input_tokens += input;
            self.output += output;
            self.cached += cached;
        }
    }

    pub fn failed(&mut self, id: u64, message: String) {
        if let Some(t) = self.turns.iter_mut().find(|t| t.id == id) {
            t.state = State::Failed(message);
        }
    }

    pub fn paste(&mut self, text: &str) {
        let first = text.lines().next().unwrap_or("");
        self.input.extend(first.chars().filter(|c| !c.is_control()));
    }

    fn last_answer(&self) -> Option<&str> {
        (self.turns.iter().rev())
            .find(|t| t.state == State::Done && !t.answer.trim().is_empty())
            .map(|t| t.answer.trim())
    }

    pub fn on_key(&mut self, k: KeyEvent) -> Outcome {
        if k.kind == KeyEventKind::Release {
            return Outcome::Stay;
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match k.code {
            KeyCode::Esc => return Outcome::Close,
            KeyCode::Char('c') if ctrl => return Outcome::Close,
            KeyCode::Char('u') if ctrl => self.input.clear(),
            KeyCode::Tab => {
                if let Some(a) = self.last_answer() {
                    return Outcome::Use(a.to_string());
                }
            }
            KeyCode::Enter => {
                let q = self.input.trim().to_string();
                if !q.is_empty() && !self.busy() {
                    self.input.clear();
                    return self.ask(q);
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

    fn cost_line(&self) -> String {
        if self.input_tokens + self.output == 0 {
            return "no tools · nothing is saved".into();
        }
        format!(
            "{} in ({} cached) · {} out · no tools · nothing is saved",
            kilo(self.input_tokens),
            kilo(self.cached),
            kilo(self.output)
        )
    }

    /// The panel `height` rows tall. `waiting` says what the main task is waiting for, if it is
    /// waiting on the user, so the panel doesn't hide that.
    pub fn render(
        &self,
        width: usize,
        height: usize,
        waiting: Option<&str>,
        tick: usize,
    ) -> Vec<Line<'static>> {
        let width = width.max(30);
        let height = height.max(8);
        let mut head: Vec<Line<'static>> = vec![
            Line::styled("─".repeat(width), theme::accent()),
            Line::from(vec![
                Span::styled("Side question", theme::bold().fg(theme::ACCENT)),
                Span::styled(format!("  ·  {}", self.cost_line()), theme::muted()),
            ]),
        ];
        if let Some(w) = waiting {
            head.push(Line::styled(
                format!("  the main task is waiting for you: {w} · esc goes back to it"),
                Style::default().fg(theme::warn()),
            ));
        }
        head.push(Line::default());

        // The conversation, wrapped; the newest rows stay in view.
        let mut body: Vec<Line<'static>> = vec![];
        for t in &self.turns {
            body.extend(wrap_all(
                &[Line::from(vec![
                    Span::styled("  › ", theme::accent()),
                    Span::styled(sanitize(&t.question), theme::bold()),
                ])],
                width,
            ));
            match &t.state {
                State::Waiting => body.push(Line::styled(
                    format!("  {} thinking…", SPINNER[tick % SPINNER.len()]),
                    theme::muted(),
                )),
                State::Failed(e) => body.push(Line::styled(
                    format!("  couldn't answer: {}", sanitize(e)),
                    Style::default().fg(theme::err()),
                )),
                State::Streaming | State::Done => {
                    let md = crate::markdown::render(&t.answer);
                    let indented: Vec<Line<'static>> = md
                        .into_iter()
                        .map(|l| {
                            let mut spans = vec![Span::raw("  ")];
                            spans.extend(l.spans);
                            Line::from(spans)
                        })
                        .collect();
                    body.extend(wrap_all(&indented, width));
                }
            }
            body.push(Line::default());
        }

        let busy = self.busy();
        let typed = if self.input.is_empty() {
            Span::styled(
                if self.turns.is_empty() || busy {
                    "ask a follow-up…".to_string()
                } else {
                    "ask a follow-up, or esc to go back…".to_string()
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
            if self.last_answer().is_some() {
                "  enter asks · tab puts the answer in your prompt · esc closes"
            } else {
                "  enter asks · esc closes"
            },
            theme::muted(),
        );

        let fixed = head.len() + 2;
        let room = height.saturating_sub(fixed);
        let skip = body.len().saturating_sub(room);
        let mut out = head;
        out.extend(body.into_iter().skip(skip));
        out.push(input);
        out.push(keys);
        out
    }
}

fn kilo(n: u64) -> String {
    if n >= 1000 {
        format!("{:.1}k", n as f64 / 1000.0)
    } else {
        n.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(c: KeyCode) -> KeyEvent {
        KeyEvent::new(c, KeyModifiers::NONE)
    }

    fn type_text(b: &mut Btw, s: &str) {
        for c in s.chars() {
            b.on_key(key(KeyCode::Char(c)));
        }
    }

    fn text_of(rows: &[Line<'static>]) -> String {
        rows.iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn a_follow_up_carries_the_earlier_questions_and_answers() {
        let (mut b, first) = Btw::asking("what does the retry loop do?");
        assert_eq!(
            first,
            Outcome::Ask {
                id: 1,
                question: "what does the retry loop do?".into(),
                thread: vec![]
            }
        );
        b.text(1, "It tries ");
        b.text(1, "three times.");
        b.done(1, 1200, 20, 1000);
        type_text(&mut b, "why three?");
        assert_eq!(
            b.on_key(key(KeyCode::Enter)),
            Outcome::Ask {
                id: 2,
                question: "why three?".into(),
                thread: vec![(
                    "what does the retry loop do?".into(),
                    "It tries three times.".into()
                )]
            }
        );
    }

    #[test]
    fn it_waits_for_an_answer_before_the_next_question() {
        let (mut b, _) = Btw::asking("one");
        type_text(&mut b, "two");
        assert_eq!(
            b.on_key(key(KeyCode::Enter)),
            Outcome::Stay,
            "still answering"
        );
        b.done(1, 10, 1, 0);
        assert!(matches!(
            b.on_key(key(KeyCode::Enter)),
            Outcome::Ask { id: 2, .. }
        ));
    }

    #[test]
    fn tab_puts_the_last_answer_in_the_prompt_and_esc_closes() {
        let (mut b, _) = Btw::asking("q");
        assert_eq!(b.on_key(key(KeyCode::Tab)), Outcome::Stay, "no answer yet");
        b.text(1, "  the answer \n");
        b.done(1, 1, 1, 0);
        assert_eq!(
            b.on_key(key(KeyCode::Tab)),
            Outcome::Use("the answer".into())
        );
        assert_eq!(b.on_key(key(KeyCode::Esc)), Outcome::Close);
    }

    #[test]
    fn it_shows_the_cost_the_answer_and_what_the_main_task_waits_for() {
        let (mut b, _) = Btw::asking("what is x?");
        b.text(1, "x is **seven**.");
        b.done(1, 12_400, 30, 12_000);
        let shown = text_of(&b.render(80, 14, Some("approve a write"), 0));
        for want in [
            "Side question",
            "12.4k in (12.0k cached)",
            "30 out",
            "what is x?",
            "x is seven.",
            "waiting for you: approve a write",
            "tab puts the answer",
        ] {
            assert!(shown.contains(want), "{want}\n{shown}");
        }
    }

    #[test]
    fn a_long_answer_keeps_its_newest_rows_and_the_prompt_in_view() {
        let (mut b, _) = Btw::asking("list things");
        let list: String = (1..=40).map(|i| format!("{i}. thing\n")).collect();
        b.text(1, &list);
        b.done(1, 1, 1, 0);
        let rows = b.render(60, 12, None, 0);
        assert!(rows.len() <= 12, "{}", rows.len());
        let shown = text_of(&rows);
        assert!(
            shown.contains("40. thing") && shown.contains("enter asks"),
            "{shown}"
        );
    }
}
