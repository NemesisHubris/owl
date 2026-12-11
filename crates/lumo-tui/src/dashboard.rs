//! The dashboard (`/dashboard`): every session running from this terminal, grouped by what
//! needs you, what is working and what is done, with a prompt at the bottom that starts another.
//! Enter opens one; the rest of the keys are listed at the bottom. Owl addition.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::orchestrator::{AgentRow, RowStatus};
use crate::text::{sanitize, truncate};
use crate::theme;

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Stay,
    /// Back to the session on screen.
    Close,
    Open(String),
    Start {
        prompt: String,
        isolated: bool,
    },
    Stop(String),
    CloseAgent(String),
    Pin(String),
    Rename(String, String),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Focus {
    Prompt,
    List,
}

pub struct Dashboard {
    rows: Vec<AgentRow>,
    /// Row ids in the order they are shown.
    order: Vec<usize>,
    at: usize,
    focus: Focus,
    prompt: String,
    isolated: bool,
    /// Typing a new name for the selected session.
    renaming: Option<String>,
    /// `x` once asks; `x` again closes.
    closing: Option<String>,
    folder: String,
    /// "model · mode", on the prompt's bottom edge.
    label: String,
    now_ms: u64,
    note: String,
    /// The first row of the list on screen, in lines, for scrolling.
    top: usize,
}

impl Dashboard {
    pub fn new(rows: Vec<AgentRow>, folder: String, label: String, now_ms: u64) -> Self {
        let mut d = Self {
            rows: vec![],
            order: vec![],
            at: 0,
            focus: Focus::Prompt,
            prompt: String::new(),
            isolated: false,
            renaming: None,
            closing: None,
            folder,
            label,
            now_ms,
            note: String::new(),
            top: 0,
        };
        d.set_rows(rows, now_ms);
        // Start on the one that needs you most, if any.
        if d.rows.iter().any(|r| r.status == RowStatus::NeedsYou) {
            d.focus = Focus::List;
        }
        d
    }

    /// New data for the list; the selection stays on the same session when it can.
    pub fn set_rows(&mut self, rows: Vec<AgentRow>, now_ms: u64) {
        let keep = self.selected().map(|r| r.id.clone());
        self.now_ms = now_ms;
        self.rows = rows;
        let mut order: Vec<usize> = (0..self.rows.len()).collect();
        order.sort_by(|&a, &b| {
            let (x, y) = (&self.rows[a], &self.rows[b]);
            (
                x.status,
                std::cmp::Reverse(x.pinned),
                std::cmp::Reverse(x.updated_ms),
            )
                .cmp(&(
                    y.status,
                    std::cmp::Reverse(y.pinned),
                    std::cmp::Reverse(y.updated_ms),
                ))
        });
        self.order = order;
        self.at = keep
            .and_then(|id| self.order.iter().position(|&i| self.rows[i].id == id))
            .unwrap_or_else(|| self.at.min(self.order.len().saturating_sub(1)));
        if self.order.is_empty() {
            self.focus = Focus::Prompt;
        }
    }

    pub fn note(&mut self, text: impl Into<String>) {
        self.note = text.into();
    }

    pub fn selected(&self) -> Option<&AgentRow> {
        self.order.get(self.at).map(|&i| &self.rows[i])
    }

    pub fn paste(&mut self, text: &str) {
        if self.renaming.is_some() || self.focus == Focus::Prompt {
            let clean: String = text.chars().filter(|c| !c.is_control()).collect();
            match &mut self.renaming {
                Some(r) => r.push_str(&clean),
                None => self.prompt.push_str(&clean),
            }
        }
    }

    pub fn on_key(&mut self, k: KeyEvent) -> Outcome {
        if k.kind == KeyEventKind::Release {
            return Outcome::Stay;
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && k.code == KeyCode::Char('c') {
            return Outcome::Close;
        }
        // Renaming takes the keys until enter or esc.
        if let Some(buf) = &mut self.renaming {
            match k.code {
                KeyCode::Esc => self.renaming = None,
                KeyCode::Enter => {
                    let name = std::mem::take(buf);
                    self.renaming = None;
                    if let (Some(r), false) = (self.selected(), name.trim().is_empty()) {
                        return Outcome::Rename(r.id.clone(), name.trim().to_string());
                    }
                }
                KeyCode::Backspace => {
                    buf.pop();
                }
                KeyCode::Char(c) if !ctrl => buf.push(c),
                _ => {}
            }
            return Outcome::Stay;
        }
        if k.code != KeyCode::Char('x') {
            self.closing = None;
        }
        self.note.clear();
        match (self.focus, k.code) {
            (_, KeyCode::Esc) => return Outcome::Close,
            (Focus::Prompt, KeyCode::Tab | KeyCode::Down) if !self.order.is_empty() => {
                self.focus = Focus::List;
                self.at = 0;
            }
            (Focus::Prompt, KeyCode::Enter) => {
                let prompt = self.prompt.trim().to_string();
                if !prompt.is_empty() {
                    self.prompt.clear();
                    return Outcome::Start {
                        prompt,
                        isolated: self.isolated,
                    };
                }
            }
            (Focus::Prompt, KeyCode::Backspace) => {
                self.prompt.pop();
            }
            (Focus::Prompt, KeyCode::Char('u')) if ctrl => self.prompt.clear(),
            (Focus::Prompt, KeyCode::Char('w')) if ctrl => self.isolated = !self.isolated,
            (Focus::Prompt, KeyCode::Char(c)) if !ctrl => self.prompt.push(c),
            (Focus::List, KeyCode::Tab | KeyCode::Char('i' | '/')) => self.focus = Focus::Prompt,
            (Focus::List, KeyCode::Up | KeyCode::Char('k')) => {
                if self.at == 0 {
                    self.focus = Focus::Prompt;
                } else {
                    self.at -= 1;
                }
            }
            (Focus::List, KeyCode::Down | KeyCode::Char('j')) => {
                self.at = (self.at + 1).min(self.order.len().saturating_sub(1));
            }
            (Focus::List, KeyCode::Home) => self.at = 0,
            (Focus::List, KeyCode::End) => self.at = self.order.len().saturating_sub(1),
            (Focus::List, KeyCode::Enter) => {
                if let Some(r) = self.selected() {
                    return Outcome::Open(r.id.clone());
                }
            }
            (Focus::List, KeyCode::Char('w')) => self.isolated = !self.isolated,
            (Focus::List, KeyCode::Char('s')) => {
                if let Some(r) = self.selected() {
                    return Outcome::Stop(r.id.clone());
                }
            }
            (Focus::List, KeyCode::Char('p')) => {
                if let Some(r) = self.selected() {
                    return Outcome::Pin(r.id.clone());
                }
            }
            (Focus::List, KeyCode::Char('r')) => {
                if let Some(r) = self.selected() {
                    self.renaming = Some(r.title.clone());
                }
            }
            (Focus::List, KeyCode::Char('x') | KeyCode::Delete) => {
                if let Some(r) = self.selected() {
                    if r.current {
                        self.note =
                            "this is the one on screen: open another first, then close it".into();
                    } else if self.closing.as_deref() == Some(r.id.as_str()) {
                        let id = r.id.clone();
                        self.closing = None;
                        return Outcome::CloseAgent(id);
                    } else {
                        self.closing = Some(r.id.clone());
                        self.note =
                            "x again closes this session (its work is kept in /sessions)".into();
                    }
                }
            }
            _ => {}
        }
        Outcome::Stay
    }

    /// A click on screen row `row`, counted from the top: on a session it opens it.
    pub fn click(&mut self, row: usize, height: usize) -> Outcome {
        let layout = self.layout(height);
        for (item, start) in &layout.items {
            if let Item::Row(i) = item
                && (*start..*start + ROW_LINES).contains(&(row + layout.skip))
                && let Some(pos) = self.order.iter().position(|o| o == i)
            {
                self.at = pos;
                self.focus = Focus::List;
                return Outcome::Open(self.rows[*i].id.clone());
            }
        }
        if row + 2 >= height {
            self.focus = Focus::Prompt;
        }
        Outcome::Stay
    }

    fn age(&self, ms: u64) -> String {
        let s = self.now_ms.saturating_sub(ms) / 1000;
        match s {
            0..=4 => "now".into(),
            5..=59 => format!("{s}s"),
            60..=3599 => format!("{}m", s / 60),
            3600..=86_399 => format!("{}h", s / 3600),
            _ => format!("{}d", s / 86_400),
        }
    }

    fn layout(&self, height: usize) -> Layout {
        // The list's lines: a heading per group, ROW_LINES per session.
        let mut items = vec![];
        let mut line = 0;
        let mut last = None;
        for &i in &self.order {
            let st = self.rows[i].status;
            if last != Some(st) {
                items.push((Item::Head(st), line));
                line += 1;
                last = Some(st);
            }
            items.push((Item::Row(i), line));
            line += ROW_LINES;
        }
        // Scroll so the selection is on screen.
        let room = height.saturating_sub(HEADER + FOOTER).max(ROW_LINES + 1);
        let sel = self
            .order
            .get(self.at)
            .and_then(|i| items.iter().find(|(it, _)| *it == Item::Row(*i)))
            .map(|(_, l)| *l);
        let mut skip = self.top.min(line.saturating_sub(room));
        if self.focus == Focus::List
            && let Some(l) = sel
        {
            if l < skip + 1 {
                skip = l.saturating_sub(1);
            } else if l + ROW_LINES > skip + room {
                skip = l + ROW_LINES - room;
            }
        }
        Layout { items, skip, room }
    }

    pub fn render(
        &mut self,
        width: usize,
        height: usize,
    ) -> (Vec<Line<'static>>, Option<(usize, usize)>) {
        let width = width.max(30);
        let height = height.max(10);
        let layout = self.layout(height);
        self.top = layout.skip;
        let mut out: Vec<Line<'static>> = vec![];
        // The header: what a new session is, and the worktree switch.
        let key = if self.focus == Focus::List {
            "w"
        } else {
            "ctrl+w"
        };
        let left = " + New session";
        let right = format!(
            "own worktree: {} ({key}) ",
            if self.isolated { "on" } else { "off" }
        );
        let gap = width.saturating_sub(left.chars().count() + right.chars().count());
        out.push(Line::from(vec![
            Span::styled(left, theme::accent().add_modifier(Modifier::BOLD)),
            Span::raw(" ".repeat(gap)),
            Span::styled(right, theme::muted()),
        ]));
        out.push(Line::default());

        let mut body: Vec<Line<'static>> = vec![];
        if self.order.is_empty() {
            body.push(Line::styled(
                "  Nothing is running yet. Describe a task below and press enter: it starts as its own session.",
                theme::muted(),
            ));
        }
        for (item, _) in &layout.items {
            match item {
                Item::Head(st) => {
                    let n = self
                        .order
                        .iter()
                        .filter(|&&i| self.rows[i].status == *st)
                        .count();
                    let (name, style) = match st {
                        RowStatus::NeedsYou => ("Needs you", Style::default().fg(theme::warn())),
                        RowStatus::Running => ("Running", theme::accent()),
                        RowStatus::Idle => ("Idle", theme::muted()),
                    };
                    let head = format!("▾ {name} {n} ");
                    let fill = width.saturating_sub(head.chars().count() + 1);
                    body.push(Line::from(vec![
                        Span::styled(head, style.add_modifier(Modifier::BOLD)),
                        Span::styled("─".repeat(fill), theme::muted()),
                    ]));
                }
                Item::Row(i) => {
                    let r = &self.rows[*i];
                    let on = self.focus == Focus::List && self.order.get(self.at) == Some(i);
                    let glyph = match r.status {
                        RowStatus::NeedsYou => "◆",
                        RowStatus::Running => "●",
                        RowStatus::Idle => "◇",
                    };
                    let gstyle = match r.status {
                        RowStatus::NeedsYou => Style::default().fg(theme::warn()),
                        RowStatus::Running => theme::accent(),
                        RowStatus::Idle => theme::muted(),
                    };
                    let title_style = if on {
                        theme::accent().add_modifier(Modifier::BOLD)
                    } else {
                        Style::default()
                    };
                    let mut tags = String::new();
                    if r.pinned {
                        tags.push_str("pinned · ");
                    }
                    if r.isolated {
                        tags.push_str("worktree · ");
                    }
                    if r.current {
                        tags.push_str("here · ");
                    }
                    tags.push_str(&self.age(r.updated_ms));
                    let title = match (&self.renaming, on) {
                        (Some(buf), true) => format!("{buf}▏"),
                        _ => sanitize(&r.title).to_string(),
                    };
                    let tail = format!("  {tags} ");
                    let room = width.saturating_sub(tail.chars().count() + 5);
                    let title = truncate(Line::raw(title), room);
                    let used: usize = title.spans.iter().map(|s| s.content.chars().count()).sum();
                    let mut spans = vec![
                        Span::styled(
                            if on { " ❯ " } else { "   " },
                            theme::accent().add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(format!("{glyph} "), gstyle),
                    ];
                    spans.extend(
                        title
                            .spans
                            .into_iter()
                            .map(|s| Span::styled(s.content, title_style)),
                    );
                    spans.push(Span::raw(
                        " ".repeat(width.saturating_sub(used + tail.chars().count() + 5)),
                    ));
                    spans.push(Span::styled(tail, theme::muted()));
                    body.push(Line::from(spans));
                    body.push(truncate(
                        Line::from(vec![
                            Span::raw("     "),
                            Span::styled(sanitize(&r.last).to_string(), theme::muted()),
                        ]),
                        width,
                    ));
                    body.push(Line::default());
                }
            }
        }
        let skip = layout.skip.min(body.len());
        let room = height.saturating_sub(HEADER + FOOTER);
        out.extend(body.into_iter().skip(skip).take(room));
        while out.len() + FOOTER < height {
            out.push(Line::default());
        }

        // The prompt box and the keys.
        let inner = width.saturating_sub(4);
        let folder = format!(" {} ", sanitize(&self.folder));
        out.push(Line::from(vec![
            Span::styled("╭", theme::muted()),
            Span::styled(
                "─".repeat(inner.saturating_sub(folder.chars().count()) + 2),
                theme::muted(),
            ),
            Span::styled(folder, theme::muted()),
            Span::styled("╮", theme::muted()),
        ]));
        let focus_prompt = self.focus == Focus::Prompt && self.renaming.is_none();
        let shown: String = {
            let max = inner.saturating_sub(2);
            let chars: Vec<char> = self.prompt.chars().collect();
            chars[chars.len().saturating_sub(max)..].iter().collect()
        };
        let text_len = shown.chars().count();
        let (text, st) = if self.prompt.is_empty() {
            (
                "describe a task for a new session…".to_string(),
                theme::muted(),
            )
        } else {
            (shown, Style::default())
        };
        let pad = inner.saturating_sub(2 + text.chars().count());
        let prompt_row = out.len();
        out.push(Line::from(vec![
            Span::styled("│ ", theme::muted()),
            Span::styled("› ", theme::bold().fg(theme::ACCENT)),
            Span::styled(text, st),
            Span::raw(" ".repeat(pad)),
            Span::styled(" │", theme::muted()),
        ]));
        let label = format!(" {} ", sanitize(&self.label));
        out.push(Line::from(vec![
            Span::styled("╰", theme::muted()),
            Span::styled(
                "─".repeat(inner.saturating_sub(label.chars().count()) + 2),
                theme::muted(),
            ),
            Span::styled(label, theme::muted()),
            Span::styled("╯", theme::muted()),
        ]));
        let keys = if !self.note.is_empty() {
            Line::styled(
                format!(" {}", self.note),
                Style::default().fg(theme::warn()),
            )
        } else if self.renaming.is_some() {
            Line::styled(
                " type the new name · enter saves · esc cancels",
                theme::muted(),
            )
        } else if self.focus == Focus::Prompt {
            Line::styled(
                " enter starts a session · tab list · ctrl+w worktree · esc back",
                theme::muted(),
            )
        } else {
            Line::styled(
                " enter opens · s stop · x close · p pin · r rename · w worktree · tab new · esc back",
                theme::muted(),
            )
        };
        out.push(truncate(keys, width));
        let cursor =
            focus_prompt.then_some((prompt_row, 2 + 2 + text_len.min(inner.saturating_sub(2))));
        (out, cursor)
    }
}

/// Lines a session takes in the list: its title, what it said, and a blank.
const ROW_LINES: usize = 3;
/// Lines above the list, and below it (the prompt box and the keys).
const HEADER: usize = 2;
const FOOTER: usize = 4;

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Item {
    Head(RowStatus),
    Row(usize),
}

struct Layout {
    items: Vec<(Item, usize)>,
    skip: usize,
    #[allow(dead_code)]
    room: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, status: RowStatus, updated: u64) -> AgentRow {
        AgentRow {
            id: id.into(),
            title: format!("task {id}"),
            last: format!("last of {id}"),
            status,
            updated_ms: updated,
            current: id == "a",
            pinned: false,
            isolated: false,
            folder: "/p".into(),
        }
    }

    fn key(c: KeyCode) -> KeyEvent {
        KeyEvent::new(c, KeyModifiers::NONE)
    }

    fn dash() -> Dashboard {
        Dashboard::new(
            vec![
                row("a", RowStatus::Idle, 5),
                row("b", RowStatus::Running, 9),
                row("c", RowStatus::Idle, 8),
                row("d", RowStatus::NeedsYou, 1),
            ],
            "/p".into(),
            "mock · ask".into(),
            10_000,
        )
    }

    #[test]
    fn sessions_are_grouped_and_it_starts_on_the_one_that_needs_you() {
        let d = dash();
        let order: Vec<&str> = d.order.iter().map(|&i| d.rows[i].id.as_str()).collect();
        assert_eq!(
            order,
            ["d", "b", "c", "a"],
            "needs you, running, then idle newest first"
        );
        assert_eq!(d.focus, Focus::List);
        assert_eq!(d.selected().unwrap().id, "d");
    }

    #[test]
    fn typing_in_the_prompt_starts_a_session() {
        let mut d = Dashboard::new(vec![], "/p".into(), "m".into(), 0);
        for c in "fix it".chars() {
            d.on_key(key(KeyCode::Char(c)));
        }
        d.on_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(
            d.on_key(key(KeyCode::Enter)),
            Outcome::Start {
                prompt: "fix it".into(),
                isolated: true
            }
        );
        assert_eq!(
            d.on_key(key(KeyCode::Enter)),
            Outcome::Stay,
            "empty prompt starts nothing"
        );
    }

    #[test]
    fn list_keys_open_stop_pin_and_close() {
        let mut d = dash();
        assert_eq!(d.on_key(key(KeyCode::Enter)), Outcome::Open("d".into()));
        assert_eq!(d.on_key(key(KeyCode::Char('s'))), Outcome::Stop("d".into()));
        assert_eq!(d.on_key(key(KeyCode::Char('p'))), Outcome::Pin("d".into()));
        // Closing asks first.
        assert_eq!(d.on_key(key(KeyCode::Char('x'))), Outcome::Stay);
        assert_eq!(
            d.on_key(key(KeyCode::Char('x'))),
            Outcome::CloseAgent("d".into())
        );
        // Any other key forgets the question.
        d.on_key(key(KeyCode::Char('x')));
        d.on_key(key(KeyCode::Down));
        assert_eq!(d.on_key(key(KeyCode::Char('x'))), Outcome::Stay);
        // The one on screen can't be closed.
        d.at = d.order.iter().position(|&i| d.rows[i].id == "a").unwrap();
        d.on_key(key(KeyCode::Char('x')));
        assert_eq!(d.on_key(key(KeyCode::Char('x'))), Outcome::Stay);
        assert!(d.note.contains("on screen"));
    }

    #[test]
    fn renaming_takes_the_keys_until_enter() {
        let mut d = dash();
        d.on_key(key(KeyCode::Char('r')));
        for _ in 0..20 {
            d.on_key(key(KeyCode::Backspace));
        }
        for c in "new name".chars() {
            d.on_key(key(KeyCode::Char(c)));
        }
        assert_eq!(
            d.on_key(key(KeyCode::Enter)),
            Outcome::Rename("d".into(), "new name".into())
        );
    }

    #[test]
    fn the_selection_stays_on_its_session_when_the_list_changes() {
        let mut d = dash();
        d.on_key(key(KeyCode::Down));
        assert_eq!(d.selected().unwrap().id, "b");
        // d finishes and "b" moves under it in time.
        d.set_rows(
            vec![
                row("a", RowStatus::Idle, 5),
                row("b", RowStatus::Running, 20),
                row("c", RowStatus::Idle, 8),
                row("d", RowStatus::Idle, 30),
            ],
            20_000,
        );
        assert_eq!(d.selected().unwrap().id, "b");
    }

    #[test]
    fn it_draws_every_group_and_fits_the_screen() {
        let mut d = dash();
        let (rows, cursor) = d.render(80, 24);
        assert_eq!(rows.len(), 24);
        let text: Vec<String> = rows
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        for want in [
            "Needs you 1",
            "Running 1",
            "Idle 2",
            "task d",
            "last of b",
            "describe a task",
        ] {
            assert!(
                text.iter().any(|l| l.contains(want)),
                "{want}\n{}",
                text.join("\n")
            );
        }
        assert!(cursor.is_none(), "the list has the focus");
        // A short screen scrolls instead of overflowing, keeping the selection in view.
        let mut d = dash();
        for _ in 0..3 {
            d.on_key(key(KeyCode::Down));
        }
        let (rows, _) = d.render(80, 12);
        assert_eq!(rows.len(), 12);
        let text: String = rows
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.to_string()))
            .collect();
        assert!(text.contains("task a"), "{text}");
    }
}
