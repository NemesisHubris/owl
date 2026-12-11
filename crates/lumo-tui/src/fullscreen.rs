//! Full-screen mode: the transcript is kept here and drawn in the alternate screen with the
//! input pinned to the bottom. The wheel and PgUp/PgDn scroll it, and a mouse selection is
//! copied as plain text (decoration left out, wrapped lines joined back up) with a toast. A
//! double-click selects and copies the word or URL under it, as a terminal would. Scrolled back,
//! a pill at the bottom says so ("Jump to bottom", or how many new messages came in meanwhile),
//! and clicking it follows the end again.

use std::time::{Duration, Instant};

use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::app::{Fold, FoldKind, Live, fold_hint};
use crate::text::{Join, is_deco, wrap_rows};
use crate::theme;

const TOAST_FOR: Duration = Duration::from_secs(2);
const WHEEL_ROWS: isize = 3;
/// Two clicks on the same cell this close together are a double-click. Terminals report each
/// click on its own, so the view counts them.
const DOUBLE_CLICK: Duration = Duration::from_millis(400);

/// A cell in the transcript: (row, column).
type Pos = (usize, usize);

#[derive(Clone, Copy)]
struct Selection {
    anchor: Pos,
    head: Pos,
    dragging: bool,
}

impl Selection {
    fn ordered(&self) -> (Pos, Pos) {
        if self.anchor <= self.head {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }
}

struct Toast {
    text: String,
    ok: bool,
    at: Instant,
}

#[derive(Default)]
pub struct View {
    /// Finished lines, unwrapped, so they can be wrapped again when the width changes.
    history: Vec<Line<'static>>,
    /// `history` wrapped at `width`.
    rows: Vec<(Line<'static>, Join)>,
    width: usize,
    /// The scrolling part of the live region, wrapped, as of the last frame.
    live: Vec<(Line<'static>, Join)>,
    /// The first row on screen when scrolled back; `None` follows the end.
    top: Option<usize>,
    /// The first row on screen, and how many transcript rows fit, as of the last frame.
    shown: usize,
    body: usize,
    selection: Option<Selection>,
    toast: Option<Toast>,
    /// When and where the left button last went down, to tell a double-click.
    last_click: Option<(Instant, Pos)>,
    /// Entries (messages, runs of tool calls) that came in while scrolled back.
    unseen: usize,
    /// Where the "jump to bottom" pill was drawn in the last frame: its row and columns.
    pill: Option<(usize, std::ops::Range<usize>)>,
    /// Tool cards and runs of calls drawn as `/details` and clicks say, by where their lines
    /// start in `history`, in order.
    folds: Vec<Fold>,
    /// `/details` is on: cards show their output, and runs each call's card.
    details: bool,
    /// The rows of each folded run in `rows` (its line, and its calls when unfolded), with its
    /// index in `folds`.
    fold_rows: Vec<(std::ops::Range<usize>, usize)>,
    /// The rows of the live run, as of the last frame, and whether it was clicked since.
    live_fold: Option<std::ops::Range<usize>>,
    live_clicked: bool,
    /// The prompt's rows on screen in the last frame: the first (above the screen when the
    /// prompt is cut), and how many.
    prompt: (isize, usize),
    /// A selection in the prompt is being dragged; its mouse events go to the app.
    prompt_drag: bool,
    /// A mouse event on the prompt, at its row and column, for the app.
    prompt_event: Option<(MouseEventKind, usize, usize)>,
    /// Buttons in the transcript: their row in `rows` plus live, their columns and the command.
    buttons: Vec<(usize, std::ops::Range<usize>, &'static str)>,
    /// A button was clicked since the last call.
    button_clicked: Option<&'static str>,
    /// The agent bar's rows on screen: the first, and how many; and the row clicked.
    agents: (isize, usize),
    agent_clicked: Option<usize>,
    /// The open panel's rows on screen (a list, the settings, the rewind panel) and the command
    /// menu's: the first row and how many; and the row clicked in each, counted from its first.
    panel: (isize, usize),
    panel_clicked: Option<(usize, usize)>,
    menu: (isize, usize),
    menu_clicked: Option<usize>,
}

impl View {
    #[cfg(test)]
    pub fn push(&mut self, lines: Vec<Line<'static>>) {
        self.push_folded(lines, vec![]);
    }

    /// Push `lines`, some of which are runs of tool calls that fold (`Fold::at` counts from the
    /// first of `lines`).
    pub fn push_folded(&mut self, lines: Vec<Line<'static>>, folds: Vec<Fold>) {
        let from = self.history.len();
        self.folds.extend(folds.into_iter().map(|f| Fold {
            at: from + f.at,
            ..f
        }));
        self.history.extend(lines);
        if self.width > 0 {
            let mut i = from;
            while i < self.history.len() {
                i += self.wrap_line(i);
            }
        }
    }

    /// Add the rows from history line `i`, and say how many lines they stand for: a card or run
    /// of calls (`folds`) as `/details` and clicks say, else the line itself.
    fn wrap_line(&mut self, i: usize) -> usize {
        let width = self.width;
        let Ok(k) = self.folds.binary_search_by_key(&i, |f| f.at) else {
            self.rows.extend(wrap_rows(&self.history[i], width));
            return 1;
        };
        let fold = &self.folds[k];
        let mut clickable = false;
        let lines: Vec<Line<'static>> = match &fold.kind {
            FoldKind::Card { detailed, .. } | FoldKind::Run { detailed, .. } if self.details => {
                detailed.clone()
            }
            FoldKind::Card { compact, .. } => compact.clone(),
            FoldKind::Run {
                line,
                body,
                open,
                clicks,
                ..
            } => {
                let mut line = line.clone();
                if *clicks {
                    line.spans.push(fold_hint(*open));
                }
                clickable = *clicks;
                let mut lines = vec![line];
                if *open {
                    lines.extend(body.iter().cloned());
                }
                lines
            }
        };
        let len = fold.len.max(1);
        let start = self.rows.len();
        self.rows
            .extend(lines.iter().flat_map(|l| wrap_rows(l, width)));
        if clickable {
            self.fold_rows.push((start..self.rows.len(), k));
        }
        len
    }

    /// Wrap the whole history again: at a new width, after a click, or as `/details` changed.
    fn rewrap(&mut self) {
        self.rows.clear();
        self.fold_rows.clear();
        let mut i = 0;
        while i < self.history.len() {
            i += self.wrap_line(i);
        }
        self.selection = None;
    }

    /// `/details` as the app has it: draw the cards and runs already shown to match.
    pub fn set_details(&mut self, details: bool) {
        if details != self.details {
            self.details = details;
            if self.width > 0 {
                self.rewrap();
            }
        }
    }

    /// The live run of tool calls was clicked since the last call.
    pub fn take_live_click(&mut self) -> bool {
        std::mem::take(&mut self.live_clicked)
    }

    /// A click on row `row`: unfold or fold the run of tool calls it's part of.
    fn click(&mut self, row: usize) {
        if let Some(&(_, k)) = self.fold_rows.iter().find(|(r, _)| r.contains(&row)) {
            if let FoldKind::Run { open, .. } = &mut self.folds[k].kind {
                *open = !*open;
            }
            self.rewrap();
        } else if self.live_fold.as_ref().is_some_and(|r| r.contains(&row)) {
            self.live_clicked = true;
        }
    }

    pub fn clear(&mut self) {
        self.history.clear();
        self.rows.clear();
        self.folds.clear();
        self.fold_rows.clear();
        self.top = None;
        self.unseen = 0;
        self.selection = None;
    }

    /// `entries` new messages were pushed; counted while scrolled back.
    pub fn arrived(&mut self, entries: usize) {
        if self.top.is_some() {
            self.unseen += entries;
        }
    }

    /// Follow the end again.
    pub fn jump_to_bottom(&mut self) {
        self.top = None;
        self.unseen = 0;
    }

    /// A toast is showing, so the screen needs redrawing when it goes.
    pub fn animating(&self) -> bool {
        self.toast.is_some()
    }

    pub fn toast(&mut self, text: impl Into<String>, ok: bool) {
        self.toast = Some(Toast {
            text: text.into(),
            ok,
            at: Instant::now(),
        });
    }

    fn row(&self, i: usize) -> Option<&(Line<'static>, Join)> {
        self.rows
            .get(i)
            .or_else(|| self.live.get(i.checked_sub(self.rows.len())?))
    }

    fn max_top(&self) -> usize {
        (self.rows.len() + self.live.len()).saturating_sub(self.body)
    }

    pub fn scroll(&mut self, rows: isize) {
        let max = self.max_top();
        let top = self.top.unwrap_or(max).saturating_add_signed(rows).min(max);
        self.top = (top < max).then_some(top);
        if self.top.is_none() {
            self.unseen = 0;
        }
        self.shown = top;
    }

    /// Rows to scroll for PgUp/PgDn.
    pub fn page(&self) -> isize {
        self.body.saturating_sub(2).max(1) as isize
    }

    pub fn clear_selection(&mut self) {
        if !self.selection.is_some_and(|s| s.dragging) {
            self.selection = None;
        }
    }

    /// The whole screen, and where the cursor goes.
    pub fn frame(
        &mut self,
        live: Live,
        width: usize,
        height: usize,
    ) -> (Vec<Line<'static>>, Option<(usize, usize)>) {
        let width = width.max(20);
        if width != self.width {
            self.width = width;
            self.rewrap();
        }
        self.live.clear();
        self.live_fold = None;
        let mut starts = Vec::new();
        for (i, l) in live.body.iter().enumerate() {
            let row = self.rows.len() + self.live.len();
            starts.push(row);
            self.live.extend(wrap_rows(l, width));
            if live.fold.as_ref().is_some_and(|f| f.contains(&i)) {
                let end = self.rows.len() + self.live.len();
                let start = self.live_fold.as_ref().map_or(row, |r| r.start);
                self.live_fold = Some(start..end);
            }
        }
        self.buttons = live
            .buttons
            .iter()
            .filter_map(|(i, cols, cmd)| starts.get(*i).map(|row| (*row, cols.clone(), *cmd)))
            .collect();
        let mut bottom = live.bottom;
        let mut cursor = live.cursor;
        let room = height.saturating_sub(1).max(1);
        let mut prompt_top = live.prompt.0 as isize;
        let mut agents_top = live.agents.0 as isize;
        let mut menu_top = live.menu.0 as isize;
        if bottom.len() > room {
            let drop = bottom.len() - room;
            agents_top -= drop as isize;
            menu_top -= drop as isize;
            bottom.drain(..drop);
            cursor = cursor.and_then(|(r, c)| Some((r.checked_sub(drop)?, c)));
            prompt_top -= drop as isize;
        }
        self.body = height.saturating_sub(bottom.len());
        self.prompt = (self.body as isize + prompt_top, live.prompt.1);
        self.agents = (self.body as isize + agents_top, live.agents.1);
        self.menu = (self.body as isize + menu_top, live.menu.1);
        self.panel = (
            self.body as isize,
            if live.panel { bottom.len() } else { 0 },
        );
        let max = self.max_top();
        if self.top.is_some_and(|t| t >= max) {
            self.jump_to_bottom();
        }
        self.shown = self.top.unwrap_or(max);

        let selected = self.selection.map(|s| s.ordered());
        let mut out: Vec<Line<'static>> = (self.shown..self.shown + self.body)
            .map(|i| {
                let line = self.row(i).map(|(l, _)| l.clone()).unwrap_or_default();
                match selected {
                    Some((a, b)) if (a.0..=b.0).contains(&i) => {
                        let (from, to) = span_of(i, a, b);
                        highlight(line, from, to)
                    }
                    _ => line,
                }
            })
            .collect();

        self.pill = None;
        if self.top.is_some()
            && let Some(last) = out.last_mut()
        {
            let text = match self.unseen {
                0 => " ↓ Jump to bottom ".to_string(),
                1 => " ↓ 1 new message ".to_string(),
                n => format!(" ↓ {n} new messages "),
            };
            let pill = Span::styled(
                text,
                Style::default()
                    .fg(theme::on_chip())
                    .bg(theme::ACCENT)
                    .add_modifier(Modifier::BOLD),
            );
            let w = pill.content.width();
            let at = width.saturating_sub(w) / 2;
            *last = splice(std::mem::take(last), pill, at);
            self.pill = Some((self.body - 1, at..at + w));
        }
        if self
            .toast
            .as_ref()
            .is_some_and(|t| t.at.elapsed() >= TOAST_FOR)
        {
            self.toast = None;
        }
        if let Some(t) = &self.toast
            && let Some(row) = out.get_mut(if self.body > 1 { 1 } else { 0 })
        {
            let (mark, bg) = if t.ok {
                ("✓", theme::ok())
            } else {
                ("✗", theme::err())
            };
            let chip = Span::styled(
                format!(" {mark} {} ", t.text),
                Style::default()
                    .fg(theme::on_chip())
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            );
            *row = overlay(std::mem::take(row), chip, width);
        }

        let cursor = cursor.map(|(r, c)| (self.body + r, c));
        out.extend(bottom);
        (out, cursor)
    }

    /// The row of the open panel clicked since the last call, from its first row.
    pub fn take_panel(&mut self) -> Option<(usize, usize)> {
        self.panel_clicked.take()
    }

    /// The row of the command menu clicked since the last call, from its first row.
    pub fn take_menu(&mut self) -> Option<usize> {
        self.menu_clicked.take()
    }

    /// The agent bar row (from 0) clicked since the last call.
    pub fn take_agent(&mut self) -> Option<usize> {
        self.agent_clicked.take()
    }

    /// The command of the button clicked since the last call.
    pub fn take_button(&mut self) -> Option<&'static str> {
        self.button_clicked.take()
    }

    /// A mouse event on the prompt since the last call, at its row and column there.
    pub fn take_prompt_mouse(&mut self) -> Option<(MouseEventKind, usize, usize)> {
        self.prompt_event.take()
    }

    /// Scrolls, or selects; returns the text to copy when a selection is finished. Presses on
    /// the prompt, and the drag that follows, are for the app (`take_prompt_mouse`).
    pub fn on_mouse(&mut self, m: MouseEvent) -> Option<String> {
        let (row, col) = (m.row as usize, m.column as usize);
        let (top, rows) = self.prompt;
        let in_prompt = row as isize - top;
        let pressed = matches!(m.kind, MouseEventKind::Down(MouseButton::Left));
        if (pressed && (0..rows as isize).contains(&in_prompt))
            || (self.prompt_drag
                && matches!(
                    m.kind,
                    MouseEventKind::Drag(MouseButton::Left) | MouseEventKind::Up(MouseButton::Left)
                ))
        {
            self.prompt_drag = !matches!(m.kind, MouseEventKind::Up(_));
            self.selection = None;
            let at = in_prompt.clamp(0, rows.saturating_sub(1) as isize) as usize;
            self.prompt_event = Some((m.kind, at, col));
            return None;
        }
        let on_panel = row as isize - self.panel.0;
        if pressed && self.panel.1 > 0 && (0..self.panel.1 as isize).contains(&on_panel) {
            self.panel_clicked = Some((on_panel as usize, col));
            return None;
        }
        let on_menu = row as isize - self.menu.0;
        if pressed && self.menu.1 > 0 && (0..self.menu.1 as isize).contains(&on_menu) {
            self.menu_clicked = Some(on_menu as usize);
            return None;
        }
        let on_agent = row as isize - self.agents.0;
        if pressed && self.agents.1 > 0 && (0..self.agents.1 as isize).contains(&on_agent) {
            self.agent_clicked = Some(on_agent as usize);
            return None;
        }
        if pressed
            && let Some(cmd) = self
                .buttons
                .iter()
                .find(|(r, cols, _)| *r == self.shown + row && cols.contains(&col))
                .map(|b| b.2)
        {
            self.button_clicked = Some(cmd);
            return None;
        }
        match m.kind {
            MouseEventKind::ScrollUp => self.scroll(-WHEEL_ROWS),
            MouseEventKind::ScrollDown => self.scroll(WHEEL_ROWS),
            MouseEventKind::Down(MouseButton::Left)
                if self
                    .pill
                    .as_ref()
                    .is_some_and(|(r, cols)| *r == row && cols.contains(&col)) =>
            {
                self.jump_to_bottom();
                self.selection = None;
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let at = (self.shown + row, col);
                let double = self
                    .last_click
                    .is_some_and(|(t, p)| p == at && t.elapsed() < DOUBLE_CLICK);
                if double && row < self.body {
                    self.last_click = None;
                    let (a, b) = self.word_at(at)?;
                    self.selection = Some(Selection {
                        anchor: a,
                        head: b,
                        dragging: false,
                    });
                    return Some(self.text(a, b)).filter(|t| !t.is_empty());
                }
                self.last_click = Some((Instant::now(), at));
                self.selection = (row < self.body).then_some(Selection {
                    anchor: at,
                    head: at,
                    dragging: true,
                });
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let s = self.selection.filter(|s| s.dragging)?;
                let last = self.body.saturating_sub(1);
                if row == 0 && s.anchor.0 > self.shown {
                    self.scroll(-1);
                } else if row >= last {
                    self.scroll(1);
                }
                let col = if row > last { usize::MAX / 2 } else { col };
                let head = (self.shown + row.min(last), col);
                self.selection = Some(Selection { head, ..s });
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let s = self.selection.as_mut().filter(|s| s.dragging)?;
                s.dragging = false;
                if s.anchor == s.head {
                    let row = s.anchor.0;
                    self.selection = None;
                    self.click(row);
                    return None;
                }
                let (a, b) = s.ordered();
                let text = self.text(a, b);
                return (!text.trim().is_empty()).then_some(text);
            }
            _ => {}
        }
        None
    }

    /// The first and last cells of the word or URL at `at`: the run of non-space text around it,
    /// across rows it was wrapped over mid-word, without the brackets, quotes and punctuation
    /// that usually surround one in prose.
    fn word_at(&self, at: Pos) -> Option<(Pos, Pos)> {
        let tight = |i: usize| self.row(i).is_some_and(|(_, j)| *j == Join::Tight);
        let mut first = at.0;
        while first > 0 && tight(first) {
            first -= 1;
        }
        let mut last = at.0;
        while tight(last + 1) {
            last += 1;
        }
        let mut cells: Vec<(Pos, char)> = Vec::new();
        for i in first..=last {
            let (line, _) = self.row(i)?;
            let mut col = 0;
            for s in &line.spans {
                let deco = is_deco(s);
                for c in s.content.chars() {
                    if !deco {
                        cells.push(((i, col), c));
                    }
                    col += c.width().unwrap_or(0);
                }
            }
        }
        let hit = cells.iter().position(|&((r, c), ch)| {
            r == at.0 && c <= at.1 && at.1 < c + ch.width().unwrap_or(0).max(1)
        })?;
        let word = |i: usize| !cells[i].1.is_whitespace();
        if !word(hit) {
            return None;
        }
        let (mut a, mut b) = (hit, hit);
        while a > 0 && word(a - 1) {
            a -= 1;
        }
        while b + 1 < cells.len() && word(b + 1) {
            b += 1;
        }
        let text: String = cells[a..=b].iter().map(|(_, c)| c).collect();
        let (lead, len) = trim_word(&text);
        if len == 0 {
            return None;
        }
        Some((cells[a + lead].0, cells[a + lead + len - 1].0))
    }

    /// The selected text, without decoration, with wrapped rows joined back into lines.
    fn text(&self, a: Pos, b: Pos) -> String {
        let mut out = String::new();
        let mut started = false;
        for i in a.0..=b.0 {
            let Some((line, join)) = self.row(i) else {
                break;
            };
            if !line.spans.is_empty()
                && line
                    .spans
                    .iter()
                    .all(|s| is_deco(s) || s.content.is_empty())
            {
                continue;
            }
            if started {
                match join {
                    Join::Break => out.push('\n'),
                    Join::Space => {
                        out.truncate(out.trim_end().len());
                        out.push(' ');
                    }
                    Join::Tight => {}
                }
            }
            started = true;
            let (from, to) = span_of(i, a, b);
            out.push_str(&cells(line, from, to));
        }
        out.lines()
            .map(str::trim_end)
            .collect::<Vec<_>>()
            .join("\n")
            .trim_matches('\n')
            .to_string()
    }
}

/// Where the word in `token` starts and how many chars it has, leaving out what surrounds a word
/// or URL in prose: opening brackets and quotes before it; sentence punctuation, quotes and
/// closing brackets after it, except a `)` the word opened (`…/Rust_(language)`).
fn trim_word(token: &str) -> (usize, usize) {
    let chars: Vec<char> = token.chars().collect();
    let mut a = 0;
    while a < chars.len() && "([{<\"'`“‘*_".contains(chars[a]) {
        a += 1;
    }
    let mut b = chars.len();
    while b > a {
        let c = chars[b - 1];
        let unopened = |open: char| {
            let word = &chars[a..b];
            word.iter().filter(|&&x| x == c).count() > word.iter().filter(|&&x| x == open).count()
        };
        let trim = match c {
            ')' => unopened('('),
            ']' => unopened('['),
            '}' => unopened('{'),
            '>' => unopened('<'),
            _ => ".,;:!?\"'`”’*_".contains(c),
        };
        if !trim {
            break;
        }
        b -= 1;
    }
    (a, b - a)
}

/// The columns of row `i` inside the selection from `a` to `b`: `from..to`.
fn span_of(i: usize, a: Pos, b: Pos) -> (usize, usize) {
    let from = if i == a.0 { a.1 } else { 0 };
    let to = if i == b.0 {
        b.1.saturating_add(1)
    } else {
        usize::MAX
    };
    (from, to)
}

/// The text of the columns `from..to`, leaving decoration out.
fn cells(line: &Line, from: usize, to: usize) -> String {
    let mut out = String::new();
    let mut col = 0;
    for s in &line.spans {
        let deco = is_deco(s);
        for c in s.content.chars() {
            if !deco && col >= from && col < to {
                out.push(c);
            }
            col += c.width().unwrap_or(0);
        }
    }
    out
}

/// Reverse the text (not the decoration) in the columns `from..to`, to show what will be copied.
fn highlight(line: Line<'static>, from: usize, to: usize) -> Line<'static> {
    let mut spans = Vec::new();
    let mut col = 0;
    for s in line.spans {
        if is_deco(&s) {
            col += s.content.width();
            spans.push(s);
            continue;
        }
        let mut cur = String::new();
        let mut cur_on = false;
        for c in s.content.chars() {
            let on = col >= from && col < to;
            if on != cur_on && !cur.is_empty() {
                spans.push(styled(std::mem::take(&mut cur), s.style, cur_on));
            }
            cur_on = on;
            cur.push(c);
            col += c.width().unwrap_or(0);
        }
        if !cur.is_empty() {
            spans.push(styled(cur, s.style, cur_on));
        }
    }
    Line::from(spans).style(line.style)
}

fn styled(text: String, style: Style, on: bool) -> Span<'static> {
    Span::styled(
        text,
        if on {
            style.add_modifier(Modifier::REVERSED)
        } else {
            style
        },
    )
}

/// `line` with `chip` drawn over it from column `at`; what's either side stays, styles and all.
fn splice(line: Line<'static>, chip: Span<'static>, at: usize) -> Line<'static> {
    let end = at + chip.content.width();
    let (mut left, mut right) = (Vec::new(), Vec::new());
    let mut col = 0;
    for s in line.spans {
        let (mut l, mut r) = (String::new(), String::new());
        for c in s.content.chars() {
            let w = c.width().unwrap_or(0);
            if col + w <= at {
                l.push(c);
            } else if col >= end {
                r.push(c);
            } else {
                // Under the chip; a wide character it only partly covers leaves spaces.
                l.push_str(&" ".repeat(at.saturating_sub(col)));
                r.push_str(&" ".repeat((col + w).saturating_sub(end)));
            }
            col += w;
        }
        left.push(Span::styled(l, s.style));
        right.push(Span::styled(r, s.style));
    }
    let short = at.saturating_sub(col.min(at));
    left.push(Span::raw(" ".repeat(short)));
    left.push(chip);
    left.extend(right);
    Line::from(left).style(line.style)
}

/// `line` cut to make room for `chip` one column in from the right edge.
fn overlay(line: Line<'static>, chip: Span<'static>, width: usize) -> Line<'static> {
    let keep = width.saturating_sub(chip.content.width() + 1);
    let mut spans = Vec::new();
    let mut col = 0;
    'spans: for s in line.spans {
        let mut t = String::new();
        for c in s.content.chars() {
            let w = c.width().unwrap_or(0);
            if col + w > keep {
                spans.push(Span::styled(t, s.style));
                break 'spans;
            }
            t.push(c);
            col += w;
        }
        spans.push(Span::styled(t, s.style));
    }
    spans.push(Span::raw(" ".repeat(keep - col)));
    spans.push(chip);
    spans.push(Span::raw(" "));
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::deco;
    use crossterm::event::KeyModifiers;

    fn plain(l: &Line) -> String {
        l.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn live() -> Live {
        Live {
            prompt: (0, 1),
            body: vec![],
            fold: None,
            bottom: vec![Line::from("› "), Line::from("status")],
            cursor: Some((0, 2)),
            buttons: vec![],
            agents: (0, 0),
            panel: false,
            menu: (0, 0),
        }
    }

    fn drag(v: &mut View, from: (u16, u16), to: (u16, u16)) -> Option<String> {
        let left = MouseButton::Left;
        v.on_mouse(mouse(MouseEventKind::Down(left), from.0, from.1));
        v.on_mouse(mouse(MouseEventKind::Drag(left), to.0, to.1));
        v.on_mouse(mouse(MouseEventKind::Up(left), to.0, to.1))
    }

    fn code_block() -> Vec<Line<'static>> {
        vec![
            Line::from("Here's the fix:"),
            Line::from(deco("  ╭─ rust", theme::muted())),
            Line::from(vec![
                deco("  │ ", theme::muted()),
                Span::raw("fn add(a: i32) {"),
            ]),
            Line::from(vec![deco("  │ ", theme::muted()), Span::raw("    a + 1")]),
            Line::from(vec![deco("  │ ", theme::muted()), Span::raw("}")]),
            Line::from(deco("  ╰─", theme::muted())),
        ]
    }

    #[test]
    fn copies_code_without_the_frame() {
        let mut v = View::default();
        v.push(code_block());
        let (rows, cursor) = v.frame(live(), 40, 10);
        assert_eq!(rows.len(), 10);
        assert_eq!(plain(&rows[8]), "› ");
        assert_eq!(cursor, Some((8, 2)));
        let text = drag(&mut v, (0, 1), (30, 5)).unwrap();
        assert_eq!(text, "fn add(a: i32) {\n    a + 1\n}");
        let (rows, _) = v.frame(live(), 40, 10);
        let lit: String = rows[3]
            .spans
            .iter()
            .filter(|s| s.style.add_modifier.contains(Modifier::REVERSED))
            .map(|s| s.content.as_ref())
            .collect();
        assert_eq!(lit, "    a + 1");
    }

    #[test]
    fn joins_wrapped_rows_back_up() {
        let mut v = View::default();
        v.push(vec![
            Line::from(vec![
                deco("▌ ", theme::accent()),
                Span::raw("please fix the flaky test in the parser module"),
            ]),
            Line::from("next"),
        ]);
        v.frame(live(), 20, 12);
        assert!(v.rows.len() > 3);
        let text = drag(&mut v, (0, 0), (10, 5)).unwrap();
        assert_eq!(text, "please fix the flaky test in the parser module\nnext");
    }

    fn double_click(v: &mut View, col: u16, row: u16) -> Option<String> {
        let left = MouseButton::Left;
        v.on_mouse(mouse(MouseEventKind::Down(left), col, row));
        v.on_mouse(mouse(MouseEventKind::Up(left), col, row));
        let text = v.on_mouse(mouse(MouseEventKind::Down(left), col, row));
        assert_eq!(v.on_mouse(mouse(MouseEventKind::Up(left), col, row)), None);
        text
    }

    #[test]
    fn a_double_click_copies_the_word_or_url_under_it() {
        let mut v = View::default();
        v.push(vec![
            Line::from("See (https://en.wikipedia.org/wiki/Rust_(language)). Then hello, world"),
            Line::from(vec![
                deco("  │ ", theme::muted()),
                Span::raw("src/app.rs:42"),
            ]),
        ]);
        v.frame(live(), 100, 10);
        assert_eq!(
            double_click(&mut v, 20, 0).as_deref(),
            Some("https://en.wikipedia.org/wiki/Rust_(language)")
        );
        // Highlighted until the next click or key.
        let (rows, _) = v.frame(live(), 100, 10);
        let lit: String = rows[0]
            .spans
            .iter()
            .filter(|s| s.style.add_modifier.contains(Modifier::REVERSED))
            .map(|s| s.content.as_ref())
            .collect();
        assert_eq!(lit, "https://en.wikipedia.org/wiki/Rust_(language)");
        assert_eq!(double_click(&mut v, 62, 0).as_deref(), Some("hello"));
        // Inside a gutter's frame, only the text; on a space, nothing.
        assert_eq!(double_click(&mut v, 8, 1).as_deref(), Some("src/app.rs:42"));
        assert_eq!(double_click(&mut v, 3, 0), None);
    }

    #[test]
    fn a_double_click_takes_a_url_whole_across_the_rows_it_wraps_over() {
        let url = "https://gitlab.example.com/lumo/lumo-code/-/merge_requests/24";
        let mut v = View::default();
        v.push(vec![Line::from(vec![
            deco("▌ ", theme::accent()),
            Span::raw(format!("open {url} please")),
        ])]);
        v.frame(live(), 30, 12);
        assert!(v.rows.len() >= 3, "the URL wraps");
        assert_eq!(double_click(&mut v, 10, 1).as_deref(), Some(url));
        assert_eq!(
            double_click(&mut v, 10, 0).as_deref(),
            Some(url),
            "from its first row too"
        );
    }

    #[test]
    fn two_clicks_on_different_cells_are_not_a_double_click() {
        let mut v = View::default();
        v.push(vec![Line::from("hello world")]);
        v.frame(live(), 40, 10);
        let left = MouseButton::Left;
        v.on_mouse(mouse(MouseEventKind::Down(left), 1, 0));
        v.on_mouse(mouse(MouseEventKind::Up(left), 1, 0));
        assert_eq!(v.on_mouse(mouse(MouseEventKind::Down(left), 7, 0)), None);
        assert_eq!(v.on_mouse(mouse(MouseEventKind::Up(left), 7, 0)), None);
    }

    #[test]
    fn a_click_copies_nothing() {
        let mut v = View::default();
        v.push(vec![Line::from("hello")]);
        v.frame(live(), 40, 10);
        assert_eq!(drag(&mut v, (1, 0), (1, 0)), None);
        assert!(v.selection.is_none());
    }

    #[test]
    fn wheel_scrolls_back_and_follows_again() {
        let mut v = View::default();
        v.push((0..30).map(|i| Line::from(format!("line {i}"))).collect());
        let (rows, _) = v.frame(live(), 40, 10);
        assert_eq!(plain(&rows[7]), "line 29");
        v.on_mouse(mouse(MouseEventKind::ScrollUp, 0, 0));
        let (rows, _) = v.frame(live(), 40, 10);
        assert_eq!(plain(&rows[0]), "line 19");
        assert!(plain(&rows[7]).contains("↓ Jump to bottom"));
        v.push(vec![Line::from("line 30")]);
        let (rows, _) = v.frame(live(), 40, 10);
        assert_eq!(plain(&rows[0]), "line 19", "stays put while scrolled back");
        v.scroll(v.page() * 10);
        let (rows, _) = v.frame(live(), 40, 10);
        assert_eq!(plain(&rows[7]), "line 30");
    }

    #[test]
    fn scrolled_back_a_pill_counts_new_messages_and_a_click_on_it_jumps_to_the_end() {
        let mut v = View::default();
        v.push((0..30).map(|i| Line::from(format!("line {i}"))).collect());
        v.arrived(30);
        v.frame(live(), 40, 10);
        v.on_mouse(mouse(MouseEventKind::ScrollUp, 0, 0));
        v.push(vec![
            Line::from("reply"),
            Line::default(),
            Line::from("tool"),
        ]);
        v.arrived(2);
        let (rows, _) = v.frame(live(), 40, 10);
        let pill = plain(&rows[7]);
        assert!(pill.contains(" ↓ 2 new messages "), "{pill:?}");
        // Centred, with the row's own text still left of it.
        assert!(pill.starts_with("line 26"), "{pill:?}");
        assert_eq!(pill.find('↓'), Some(12), "{pill:?}");
        let col = pill.find('↓').unwrap() as u16;

        // A click beside it selects as usual; on it, follows the end again.
        v.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 0, 7));
        v.on_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 0, 7));
        assert!(v.top.is_some());
        v.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, 7));
        v.on_mouse(mouse(MouseEventKind::Up(MouseButton::Left), col, 7));
        let (rows, _) = v.frame(live(), 40, 10);
        assert_eq!(plain(&rows[7]), "tool");
        assert!(rows.iter().all(|r| !plain(r).contains('↓')));

        // Messages that come while following aren't "new" next time.
        v.arrived(5);
        v.on_mouse(mouse(MouseEventKind::ScrollUp, 0, 0));
        let (rows, _) = v.frame(live(), 40, 10);
        assert!(plain(&rows[7]).contains("↓ Jump to bottom"));
    }

    #[test]
    fn splice_keeps_both_sides_and_pads_under_wide_characters() {
        let line = Line::from(vec![Span::raw("ab"), Span::raw("界cdef")]);
        assert_eq!(plain(&splice(line.clone(), Span::raw("XY"), 1)), "aXY cdef");
        assert_eq!(plain(&splice(line.clone(), Span::raw("XY"), 3)), "ab XYdef");
        assert_eq!(plain(&splice(line, Span::raw("XY"), 4)), "ab界XYef");
        assert_eq!(plain(&splice(Line::from("a"), Span::raw("X"), 3)), "a  X");
    }

    #[test]
    fn toast_sits_top_right() {
        let mut v = View::default();
        v.push(vec![Line::from("a"), Line::from("b")]);
        v.toast("Copied 3 lines", true);
        let (rows, _) = v.frame(live(), 40, 10);
        let row = plain(&rows[1]);
        assert!(row.starts_with('b'), "{row}");
        assert!(row.ends_with(" ✓ Copied 3 lines  "), "{row:?}");
        assert_eq!(row.width(), 40);
    }
}
