//! Full-screen review of everything a session changed: one diff per file against its version
//! before the session (however many edits it took), with a file list, syntax highlighting,
//! unified or side-by-side layout, and line comments that go back to the agent as one message.

use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use lumo_core::changes::{self, Changed, Original};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use similar::{ChangeTag, TextDiff};
use unicode_width::UnicodeWidthChar;

use crate::highlight;
use crate::text::{line_width, sanitize, truncate};
use crate::theme;

const CONTEXT: usize = 3;
const FULL: usize = 1_000_000;
const LIST_MIN_WIDTH: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Tag {
    Ctx,
    Add,
    Del,
}

#[derive(Debug, Clone)]
struct DiffLine {
    tag: Tag,
    old: Option<usize>,
    new: Option<usize>,
    text: String,
}

#[derive(Debug, Clone)]
enum Row {
    Hunk {
        old: usize,
        new: usize,
        scope: String,
    },
    Line(DiffLine),
}

/// Where a comment is anchored, stable across layout and context changes.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Anchor {
    New(usize),
    Old(usize),
    Hunk(usize),
}

#[derive(Debug, Clone)]
struct Comment {
    path: String,
    anchor: Anchor,
    code: String,
    text: String,
}

struct FileView {
    change: Changed,
    rows: Vec<Row>,
    adds: usize,
    dels: usize,
    old_hl: Option<Vec<Vec<Span<'static>>>>,
    new_hl: Option<Vec<Vec<Span<'static>>>>,
    note: Option<&'static str>,
    viewed: bool,
}

impl FileView {
    fn new(change: Changed, context: usize) -> Self {
        let binary = |b: &[u8]| b[..b.len().min(8192)].contains(&0);
        let orig_binary = matches!(&change.original, Original::Content(b) if binary(b));
        let cur_binary = change.current.as_deref().is_some_and(binary);
        let (old, note) = match change.original_text() {
            _ if orig_binary || cur_binary => (None, Some("binary file")),
            Some(t) => (Some(t), None),
            None => (
                Some(String::new()),
                Some("original not kept · showing the whole current file"),
            ),
        };
        let mut v = Self {
            rows: Vec::new(),
            adds: 0,
            dels: 0,
            old_hl: None,
            new_hl: None,
            note,
            viewed: false,
            change,
        };
        if let Some(old) = old {
            let new = sanitize(&v.change.current_text());
            let old = sanitize(&old);
            v.rows = diff_rows(&old, &new, context);
            let (ol, nl): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
            v.old_hl = highlight::diff(&v.change.path, &ol);
            v.new_hl = highlight::diff(&v.change.path, &nl);
            for r in &v.rows {
                if let Row::Line(l) = r {
                    match l.tag {
                        Tag::Add => v.adds += 1,
                        Tag::Del => v.dels += 1,
                        Tag::Ctx => {}
                    }
                }
            }
        }
        v
    }

    fn status(&self) -> &'static str {
        match (&self.change.original, &self.change.current) {
            (Original::New, _) => "new file",
            (_, None) => "deleted",
            _ => "modified",
        }
    }
}

/// Hunks with `context` lines around each change, and git's heuristic for the enclosing scope
/// (the nearest earlier line that starts with a letter, `_` or `$`).
/// Screen rows plus where to put the cursor (row, column), if anywhere.
pub type Frame = (Vec<Line<'static>>, Option<(usize, usize)>);

fn diff_rows(old: &str, new: &str, context: usize) -> Vec<Row> {
    let diff = TextDiff::from_lines(old, new);
    let new_lines: Vec<&str> = new.lines().collect();
    let mut rows = Vec::new();
    for group in diff.grouped_ops(context) {
        let (o, n) = (group[0].old_range().start, group[0].new_range().start);
        let scope = new_lines[..n.min(new_lines.len())]
            .iter()
            .rev()
            .find(|l| l.starts_with(|c: char| c.is_alphabetic() || c == '_' || c == '$'))
            .map(|l| l.trim_end().to_string())
            .unwrap_or_default();
        rows.push(Row::Hunk {
            old: o + 1,
            new: n + 1,
            scope,
        });
        for op in &group {
            for c in diff.iter_changes(op) {
                rows.push(Row::Line(DiffLine {
                    tag: match c.tag() {
                        ChangeTag::Equal => Tag::Ctx,
                        ChangeTag::Insert => Tag::Add,
                        ChangeTag::Delete => Tag::Del,
                    },
                    old: c.old_index().map(|i| i + 1),
                    new: c.new_index().map(|i| i + 1),
                    text: c.value().trim_end_matches(['\n', '\r']).to_string(),
                }));
            }
        }
    }
    rows
}

/// One visible row of the diff pane.
#[derive(Debug, Clone, PartialEq)]
enum Disp {
    Hunk(usize),
    Uni(usize),
    Pair(Option<usize>, Option<usize>),
    Comment(usize),
}

enum Confirm {
    Revert,
    Finish,
}

pub enum Outcome {
    Stay,
    Close,
    /// Close and send this feedback to the agent.
    Send(String),
}

pub struct Review {
    root: PathBuf,
    files: Vec<FileView>,
    file: usize,
    cursor: usize,
    scroll: usize,
    split: bool,
    full: bool,
    comments: Vec<Comment>,
    reverted: Vec<String>,
    input: Option<(String, Option<usize>)>,
    confirm: Option<Confirm>,
    flash: Option<String>,
    body_rows: usize,
}

impl Review {
    pub fn new(root: PathBuf, changes: Vec<Changed>) -> Self {
        Self {
            root,
            files: changes
                .into_iter()
                .map(|c| FileView::new(c, CONTEXT))
                .collect(),
            file: 0,
            cursor: 0,
            scroll: 0,
            split: false,
            full: false,
            comments: Vec::new(),
            reverted: Vec::new(),
            input: None,
            confirm: None,
            flash: None,
            body_rows: 20,
        }
    }

    fn current(&self) -> Option<&FileView> {
        self.files.get(self.file)
    }

    fn anchor_of(row: &Row) -> Anchor {
        match row {
            Row::Hunk { new, .. } => Anchor::Hunk(*new),
            Row::Line(l) => match (l.tag, l.new, l.old) {
                (Tag::Del, _, Some(o)) => Anchor::Old(o),
                (_, Some(n), _) => Anchor::New(n),
                (_, _, o) => Anchor::Old(o.unwrap_or(0)),
            },
        }
    }

    fn comments_at(&self, f: &FileView, row: usize) -> impl Iterator<Item = usize> + '_ {
        let anchor = Self::anchor_of(&f.rows[row]);
        let path = f.change.path.clone();
        self.comments
            .iter()
            .enumerate()
            .filter(move |(_, c)| c.path == path && c.anchor == anchor)
            .map(|(i, _)| i)
    }

    fn display(&self) -> Vec<Disp> {
        self.current().map_or_else(Vec::new, |f| self.display_of(f))
    }

    /// The rows `f` is drawn as in the current layout, whether or not it is the open file.
    fn display_of(&self, f: &FileView) -> Vec<Disp> {
        let mut out = Vec::new();
        let push = |out: &mut Vec<Disp>, d: Disp, anchor_row: usize| {
            out.push(d);
            out.extend(self.comments_at(f, anchor_row).map(Disp::Comment));
        };
        if !self.split {
            for (i, r) in f.rows.iter().enumerate() {
                let d = match r {
                    Row::Hunk { .. } => Disp::Hunk(i),
                    Row::Line(_) => Disp::Uni(i),
                };
                push(&mut out, d, i);
            }
            return out;
        }
        let mut i = 0;
        while i < f.rows.len() {
            match &f.rows[i] {
                Row::Hunk { .. } => {
                    push(&mut out, Disp::Hunk(i), i);
                    i += 1;
                }
                Row::Line(l) if l.tag == Tag::Ctx => {
                    push(&mut out, Disp::Pair(Some(i), Some(i)), i);
                    i += 1;
                }
                Row::Line(_) => {
                    let tag_at = |j: usize| match f.rows.get(j) {
                        Some(Row::Line(l)) => Some(l.tag),
                        _ => None,
                    };
                    let mut dels = Vec::new();
                    while tag_at(i) == Some(Tag::Del) {
                        dels.push(i);
                        i += 1;
                    }
                    let mut adds = Vec::new();
                    while tag_at(i) == Some(Tag::Add) {
                        adds.push(i);
                        i += 1;
                    }
                    for k in 0..dels.len().max(adds.len()) {
                        let (d, a) = (dels.get(k).copied(), adds.get(k).copied());
                        push(&mut out, Disp::Pair(d, a), a.or(d).unwrap_or(0));
                    }
                }
            }
        }
        out
    }

    /// The file row the cursor points at (for comments).
    fn cursor_row(&self, disp: &[Disp]) -> Option<usize> {
        match disp.get(self.cursor)? {
            Disp::Hunk(i) | Disp::Uni(i) => Some(*i),
            Disp::Pair(d, a) => a.or(*d),
            Disp::Comment(_) => None,
        }
    }

    fn select_file(&mut self, i: usize) {
        if !self.files.is_empty() {
            self.file = i.min(self.files.len() - 1);
            self.cursor = 0;
            self.scroll = 0;
        }
    }

    fn rebuild(&mut self) {
        let context = if self.full { FULL } else { CONTEXT };
        for f in &mut self.files {
            let viewed = f.viewed;
            *f = FileView::new(f.change.clone(), context);
            f.viewed = viewed;
        }
        self.cursor = 0;
        self.scroll = 0;
    }

    /// Move the cursor to the next (`forward`) or previous change, crossing into the neighbouring
    /// file when this one runs out and wrapping at both ends of the list. Search's match jump behaves
    /// the same way, so the two overlays are one thing to learn.
    ///
    /// A stop is the first row of a run of changed lines. Hunk headers would be the obvious stops and
    /// are the wrong ones: how lines group into hunks depends on how much context is shown, and with
    /// the whole file on screen a file is a single hunk whose changes no jump could reach. Runs are
    /// read off the display, so unified and side by side stop on the same changes.
    ///
    /// A file with no change to show as lines, a binary, is one stop on its first row: it is listed
    /// for review, and skipping it would hide what Tab shows. Only an empty review has nowhere to
    /// go, and the footer says so. The selection follows only when the change is in another file;
    /// the scroll is left to the renderer, which moves it only when the cursor is out of view.
    fn jump_change(&mut self, forward: bool) {
        let count = self.files.len() as isize;
        if count == 0 {
            self.flash = Some("no change to jump to".to_string());
            return;
        }
        let step = if forward { 1 } else { -1 };
        // Hop 0 is the open file, ahead of the cursor. Each later hop enters a neighbour from its near
        // end. Hop `count` is the open file again, from its far end: the wrap when it holds the only
        // changes. Every file has at least one stop, so the wrap always finds one.
        let landing = (0..=count).find_map(|hop| {
            let file = (self.file as isize + step * hop).rem_euclid(count) as usize;
            let stops = self.stops(file);
            let row = match (hop, forward) {
                (0, true) => stops.iter().find(|r| **r > self.cursor),
                (0, false) => stops.iter().rev().find(|r| **r < self.cursor),
                (_, true) => stops.first(),
                (_, false) => stops.last(),
            };
            row.map(|r| (file, *r))
        });
        if let Some((file, row)) = landing {
            if file != self.file {
                self.select_file(file);
            }
            self.cursor = row;
        }
    }

    /// The display rows of `file` that start a run of changed lines, or its first row when it has
    /// none. Comments render between the rows they follow, so they neither break a run nor start one.
    fn stops(&self, file: usize) -> Vec<usize> {
        let f = &self.files[file];
        let mut stops = Vec::new();
        let mut in_run = false;
        for (i, d) in self.display_of(f).iter().enumerate() {
            if matches!(d, Disp::Comment(_)) {
                continue;
            }
            let changed = Self::changed_line(f, d).is_some();
            if changed && !in_run {
                stops.push(i);
            }
            in_run = changed;
        }
        if stops.is_empty() {
            stops.push(0);
        }
        stops
    }

    /// The line a display row shows changed, when it shows a change: the new side's number, or the
    /// original's for a removal. `None` for context, hunk headers and comments.
    fn changed_line(f: &FileView, d: &Disp) -> Option<usize> {
        let changed = |i: &Option<usize>| match i.map(|i| &f.rows[i]) {
            Some(Row::Line(l)) if l.tag != Tag::Ctx => l.new.or(l.old),
            _ => None,
        };
        match d {
            Disp::Uni(i) => changed(&Some(*i)),
            Disp::Pair(old, new) => changed(new).or_else(|| changed(old)),
            Disp::Hunk(_) | Disp::Comment(_) => None,
        }
    }

    fn code_at(&self, row: usize) -> String {
        match self.current().map(|f| &f.rows[row]) {
            Some(Row::Line(l)) => l.text.clone(),
            Some(Row::Hunk { scope, .. }) => scope.clone(),
            None => String::new(),
        }
    }

    pub fn on_key(&mut self, k: KeyEvent) -> Outcome {
        self.flash = None;
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if let Some((text, editing)) = &mut self.input {
            match k.code {
                KeyCode::Esc => self.input = None,
                KeyCode::Enter => {
                    let (text, editing) = (text.trim().to_string(), *editing);
                    self.input = None;
                    self.save_comment(text, editing);
                }
                KeyCode::Backspace => {
                    text.pop();
                }
                KeyCode::Char('u') if ctrl => text.clear(),
                KeyCode::Char(c) if !ctrl => text.push(c),
                _ => {}
            }
            return Outcome::Stay;
        }
        if let Some(c) = &self.confirm {
            let yes = matches!(k.code, KeyCode::Char('y') | KeyCode::Char('Y'));
            let no = matches!(k.code, KeyCode::Char('n') | KeyCode::Char('N'));
            return match c {
                Confirm::Revert => {
                    self.confirm = None;
                    if yes {
                        self.revert_current();
                    }
                    Outcome::Stay
                }
                Confirm::Finish if yes => Outcome::Send(self.feedback()),
                Confirm::Finish if no => Outcome::Close,
                Confirm::Finish => {
                    self.confirm = None;
                    Outcome::Stay
                }
            };
        }

        let disp = self.display();
        let last = disp.len().saturating_sub(1);
        let page = self.body_rows.max(2) / 2;
        match k.code {
            KeyCode::Char('q') | KeyCode::Esc => {
                if self.comments.is_empty() && self.reverted.is_empty() {
                    return Outcome::Close;
                }
                self.confirm = Some(Confirm::Finish);
            }
            KeyCode::Char('c') if ctrl => return Outcome::Close,
            KeyCode::Down | KeyCode::Char('j') => self.cursor = (self.cursor + 1).min(last),
            KeyCode::Up | KeyCode::Char('k') => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::PageDown | KeyCode::Char(' ') => {
                self.cursor = (self.cursor + page * 2).min(last)
            }
            KeyCode::PageUp => self.cursor = self.cursor.saturating_sub(page * 2),
            KeyCode::Char('d') if ctrl => self.cursor = (self.cursor + page).min(last),
            KeyCode::Char('u') if ctrl => self.cursor = self.cursor.saturating_sub(page),
            KeyCode::Home | KeyCode::Char('g') => self.cursor = 0,
            KeyCode::End | KeyCode::Char('G') => self.cursor = last,
            KeyCode::Char('n') => self.jump_change(true),
            KeyCode::Char('N') | KeyCode::Char('p') => self.jump_change(false),
            KeyCode::Tab | KeyCode::Char(']') | KeyCode::Right | KeyCode::Char('l') => {
                self.select_file((self.file + 1) % self.files.len().max(1))
            }
            KeyCode::BackTab | KeyCode::Char('[') | KeyCode::Left | KeyCode::Char('h') => {
                let n = self.files.len().max(1);
                self.select_file((self.file + n - 1) % n)
            }
            KeyCode::Char('v') => {
                if let Some(f) = self.files.get_mut(self.file) {
                    f.viewed = !f.viewed;
                    if f.viewed
                        && let Some(next) = (1..self.files.len())
                            .map(|d| (self.file + d) % self.files.len())
                            .find(|&i| !self.files[i].viewed)
                    {
                        self.select_file(next);
                    }
                }
            }
            KeyCode::Char('s') => {
                self.split = !self.split;
                self.cursor = 0;
                self.scroll = 0;
            }
            KeyCode::Char('f') => {
                self.full = !self.full;
                self.rebuild();
            }
            KeyCode::Char('c') | KeyCode::Enter => match disp.get(self.cursor) {
                Some(Disp::Comment(i)) => {
                    self.input = Some((self.comments[*i].text.clone(), Some(*i)))
                }
                Some(_) if self.cursor_row(&disp).is_some() => {
                    self.input = Some((String::new(), None))
                }
                _ => {}
            },
            KeyCode::Char('x') => {
                if let Some(Disp::Comment(i)) = disp.get(self.cursor) {
                    self.comments.remove(*i);
                    self.cursor = self.cursor.saturating_sub(1);
                }
            }
            KeyCode::Char('R') if self.current().is_some() => self.confirm = Some(Confirm::Revert),
            _ => {}
        }
        Outcome::Stay
    }

    fn save_comment(&mut self, text: String, editing: Option<usize>) {
        if let Some(i) = editing {
            if text.is_empty() {
                self.comments.remove(i);
            } else {
                self.comments[i].text = text;
            }
            return;
        }
        if text.is_empty() {
            return;
        }
        let disp = self.display();
        let (Some(row), Some(f)) = (self.cursor_row(&disp), self.current()) else {
            return;
        };
        let comment = Comment {
            path: f.change.path.clone(),
            anchor: Self::anchor_of(&f.rows[row]),
            code: self.code_at(row),
            text,
        };
        self.comments.push(comment);
        // Keep the cursor on the commented line; the comment renders below it.
    }

    fn revert_current(&mut self) {
        let Some(f) = self.files.get(self.file) else {
            return;
        };
        match changes::revert(&self.root, &f.change) {
            Ok(()) => {
                let path = f.change.path.clone();
                self.flash = Some(format!("reverted {path}"));
                self.comments.retain(|c| c.path != path);
                self.reverted.push(path);
                self.files.remove(self.file);
                self.select_file(self.file.min(self.files.len().saturating_sub(1)));
            }
            Err(e) => self.flash = Some(format!("couldn't revert: {e}")),
        }
    }

    /// The review as a message to the agent.
    pub fn feedback(&self) -> String {
        let mut s = String::from("I reviewed your changes.");
        if !self.comments.is_empty() {
            s.push_str(" Please address these comments:\n");
            let mut paths: Vec<&str> = Vec::new();
            for c in &self.comments {
                if !paths.contains(&c.path.as_str()) {
                    paths.push(&c.path);
                }
            }
            for p in paths {
                for c in self.comments.iter().filter(|c| c.path == p) {
                    let at = match c.anchor {
                        Anchor::New(n) => format!("{p}:{n}"),
                        Anchor::Old(n) => format!("{p} (removed line {n} of the original)"),
                        Anchor::Hunk(n) => format!("{p} (the change at line {n})"),
                    };
                    s.push_str(&format!("\n{at}\n"));
                    if !c.code.trim().is_empty() {
                        s.push_str(&format!("```\n{}\n```\n", c.code));
                    }
                    for l in c.text.lines() {
                        s.push_str(&format!("> {l}\n"));
                    }
                }
            }
        } else {
            s.push('\n');
        }
        if !self.reverted.is_empty() {
            s.push_str(&format!(
                "\nI reverted these files to how they were before this session: {}. Don't redo those changes unless I ask.\n",
                self.reverted.join(", ")
            ));
        }
        s.trim_end().to_string()
    }

    // ------------------------------------------------------------------------------ rendering

    /// Every row of the screen, and where the cursor goes (only while typing a comment).
    pub fn render(&mut self, width: usize, height: usize) -> Frame {
        let width = width.max(40);
        let height = height.max(8);
        let mut out = vec![self.header(width)];
        let body = height - 3;
        self.body_rows = body;

        let disp = self.display();
        self.cursor = self.cursor.min(disp.len().saturating_sub(1));
        if self.cursor < self.scroll {
            self.scroll = self.cursor;
        }
        if self.cursor >= self.scroll + body.saturating_sub(1) {
            self.scroll = (self.cursor + 2).saturating_sub(body.saturating_sub(1));
        }

        let list_w = if width >= LIST_MIN_WIDTH {
            let longest = self
                .files
                .iter()
                .map(|f| f.change.path.chars().count())
                .max()
                .unwrap_or(0);
            (longest + 16).clamp(24, width / 3)
        } else {
            0
        };
        let pane_w = width - list_w;
        let list = if list_w > 0 {
            self.file_list(list_w, body)
        } else {
            vec![]
        };
        let mut pane = vec![self.file_title(pane_w)];
        pane.extend(
            disp.iter()
                .enumerate()
                .skip(self.scroll)
                .take(body - 1)
                .map(|(i, d)| self.disp_line(d, i == self.cursor, pane_w)),
        );
        if self.files.is_empty() {
            pane.push(Line::styled("  nothing left to review", theme::muted()));
        }
        for r in 0..body {
            let mut spans = Vec::new();
            if list_w > 0 {
                let l = list.get(r).cloned().unwrap_or_default();
                spans.extend(pad(l, list_w - 1).spans);
                spans.push(Span::styled("│", theme::muted()));
            }
            spans.extend(pane.get(r).cloned().unwrap_or_default().spans);
            out.push(Line::from(spans));
        }
        out.push(Line::styled("─".repeat(width), theme::muted()));
        let (footer, cursor) = self.footer(width);
        out.push(footer);
        (out, cursor.map(|c| (height - 1, c)))
    }

    fn header(&self, width: usize) -> Line<'static> {
        let (adds, dels) = self
            .files
            .iter()
            .fold((0, 0), |(a, d), f| (a + f.adds, d + f.dels));
        let viewed = self.files.iter().filter(|f| f.viewed).count();
        let mut spans = vec![
            Span::styled(" Review ", theme::bold().fg(theme::ACCENT)),
            Span::styled(
                format!(
                    "· {} file{} · ",
                    self.files.len(),
                    if self.files.len() == 1 { "" } else { "s" }
                ),
                theme::muted(),
            ),
            Span::styled(format!("+{adds}"), Style::default().fg(theme::diff_add())),
            Span::raw(" "),
            Span::styled(format!("−{dels}"), Style::default().fg(theme::diff_del())),
            Span::styled(
                format!(" · {viewed}/{} viewed", self.files.len()),
                theme::muted(),
            ),
        ];
        if !self.comments.is_empty() {
            spans.push(Span::styled(
                format!(
                    " · {} comment{}",
                    self.comments.len(),
                    if self.comments.len() == 1 { "" } else { "s" }
                ),
                Style::default().fg(theme::warn()),
            ));
        }
        let layout = format!(
            "{} · {} ",
            if self.split { "split" } else { "unified" },
            if self.full {
                "full file"
            } else {
                "changes only"
            }
        );
        let lw = line_width(&Line::from(spans.clone()));
        if lw + layout.len() + 2 <= width {
            spans.push(Span::raw(" ".repeat(width - lw - layout.chars().count())));
            spans.push(Span::styled(layout, theme::muted()));
        }
        truncate(Line::from(spans), width)
    }

    fn file_list(&self, width: usize, rows: usize) -> Vec<Line<'static>> {
        let skip = (self.file + 1).saturating_sub(rows);
        self.files
            .iter()
            .enumerate()
            .skip(skip)
            .take(rows)
            .map(|(i, f)| {
                let sel = i == self.file;
                let n = self
                    .comments
                    .iter()
                    .filter(|c| c.path == f.change.path)
                    .count();
                let mark = if f.viewed {
                    Span::styled("✓ ", Style::default().fg(theme::ok()))
                } else if n > 0 {
                    Span::styled("● ", Style::default().fg(theme::warn()))
                } else {
                    Span::styled("· ", theme::muted())
                };
                let counts = format!(" +{} −{}", f.adds, f.dels);
                let name_w = width.saturating_sub(4 + counts.chars().count());
                let name = shorten(&f.change.path, name_w);
                let name_style = if sel {
                    theme::bold().fg(theme::ACCENT)
                } else if f.viewed {
                    theme::muted()
                } else {
                    Style::default()
                };
                let spans = vec![
                    Span::styled(if sel { "▌" } else { " " }, theme::accent()),
                    mark,
                    Span::styled(format!("{name:<name_w$}"), name_style),
                    Span::styled(counts, theme::muted()),
                ];
                truncate(Line::from(spans), width)
            })
            .collect()
    }

    fn file_title(&self, width: usize) -> Line<'static> {
        let Some(f) = self.current() else {
            return Line::default();
        };
        let mut spans = vec![
            Span::styled(format!(" {} ", f.change.path), theme::bold()),
            Span::styled(
                format!(
                    "{} · {} edit{}",
                    f.status(),
                    f.change.edits,
                    if f.change.edits == 1 { "" } else { "s" }
                ),
                theme::muted(),
            ),
        ];
        if let Some(n) = f.note {
            spans.push(Span::styled(
                format!(" · {n}"),
                Style::default().fg(theme::warn()),
            ));
        }
        if self.files.len() > 1 {
            spans.push(Span::styled(
                format!("  ({}/{})", self.file + 1, self.files.len()),
                theme::muted(),
            ));
        }
        truncate(Line::from(spans), width)
    }

    fn num_width(f: &FileView) -> usize {
        let max = f
            .rows
            .iter()
            .filter_map(|r| match r {
                Row::Line(l) => l.old.max(l.new),
                _ => None,
            })
            .max()
            .unwrap_or(1);
        max.to_string().len().max(3)
    }

    fn code_spans(f: &FileView, l: &DiffLine) -> Vec<Span<'static>> {
        let hl = match l.tag {
            Tag::Del => l.old.and_then(|n| f.old_hl.as_ref()?.get(n - 1).cloned()),
            _ => l.new.and_then(|n| f.new_hl.as_ref()?.get(n - 1).cloned()),
        };
        match hl {
            Some(spans) if l.tag == Tag::Ctx => spans
                .into_iter()
                .map(|s| s.patch_style(Style::default().add_modifier(Modifier::DIM)))
                .collect(),
            Some(spans) => spans,
            None => vec![Span::styled(
                l.text.clone(),
                if l.tag == Tag::Ctx {
                    theme::muted()
                } else {
                    Style::default()
                },
            )],
        }
    }

    fn side(f: &FileView, row: Option<usize>, old: bool, nw: usize, width: usize) -> Line<'static> {
        let Some(Row::Line(l)) = row.map(|i| &f.rows[i]) else {
            return pad(Line::styled(" ".repeat(nw + 3), theme::muted()), width);
        };
        let (sign, fg, bg) = tag_style(l.tag);
        let num = if old { l.old } else { l.new };
        let mut spans = vec![
            Span::styled(
                format!("{:>nw$} ", num.map_or(String::new(), |n| n.to_string())),
                theme::muted(),
            ),
            Span::styled(format!("{sign} "), Style::default().fg(fg)),
        ];
        spans.extend(Self::code_spans(f, l));
        let line = with_bg(truncate(Line::from(spans), width), bg);
        pad_bg(line, width, bg)
    }

    fn disp_line(&self, d: &Disp, at_cursor: bool, width: usize) -> Line<'static> {
        let f = self.current().expect("display rows imply a file");
        let nw = Self::num_width(f);
        let marker = Span::styled(
            if at_cursor { "▌" } else { " " },
            Style::default().fg(theme::ACCENT),
        );
        let inner = width.saturating_sub(1);
        let body = match d {
            Disp::Hunk(i) => {
                let Row::Hunk { old, new, scope } = &f.rows[*i] else {
                    unreachable!()
                };
                let mut spans = vec![Span::styled(
                    format!("@@ -{old} +{new} @@"),
                    Style::default().fg(theme::diff_hunk()),
                )];
                if !scope.is_empty() {
                    spans.push(Span::styled(format!(" {scope}"), theme::muted()));
                }
                truncate(Line::from(spans), inner)
            }
            Disp::Uni(i) => {
                let Row::Line(l) = &f.rows[*i] else {
                    unreachable!()
                };
                let (sign, fg, bg) = tag_style(l.tag);
                let n = |v: Option<usize>| v.map_or(" ".repeat(nw), |v| format!("{v:>nw$}"));
                let mut spans = vec![
                    Span::styled(format!("{} {} ", n(l.old), n(l.new)), theme::muted()),
                    Span::styled(format!("{sign} "), Style::default().fg(fg)),
                ];
                spans.extend(Self::code_spans(f, l));
                pad_bg(with_bg(truncate(Line::from(spans), inner), bg), inner, bg)
            }
            Disp::Pair(a, b) => {
                let half = inner.saturating_sub(1) / 2;
                let mut spans = Self::side(f, *a, true, nw, half).spans;
                spans.push(Span::styled("│", theme::muted()));
                spans.extend(Self::side(f, *b, false, nw, inner - half - 1).spans);
                Line::from(spans)
            }
            Disp::Comment(i) => {
                let c = &self.comments[*i];
                let indent = if self.split { nw + 3 } else { nw * 2 + 4 };
                truncate(
                    Line::from(vec![
                        Span::raw(" ".repeat(indent)),
                        Span::styled("┃ ", Style::default().fg(theme::warn())),
                        Span::styled(
                            c.text.replace('\n', " "),
                            Style::default().fg(theme::warn()),
                        ),
                    ]),
                    inner,
                )
            }
        };
        let mut spans = vec![marker];
        spans.extend(body.spans);
        Line::from(spans)
    }

    fn footer(&self, width: usize) -> (Line<'static>, Option<usize>) {
        if let Some((text, _)) = &self.input {
            let prompt = "comment › ";
            let line = Line::from(vec![
                Span::styled(prompt, theme::bold().fg(theme::warn())),
                Span::raw(text.clone()),
            ]);
            let col = (prompt.chars().count()
                + text.chars().map(|c| c.width().unwrap_or(0)).sum::<usize>())
            .min(width.saturating_sub(1));
            return (truncate(line, width), Some(col));
        }
        let line = match &self.confirm {
            Some(Confirm::Revert) => Line::styled(
                format!(
                    "Revert {} to how it was before this session? y / n",
                    self.current().map_or("", |f| f.change.path.as_str())
                ),
                Style::default().fg(theme::warn()),
            ),
            Some(Confirm::Finish) => Line::styled(
                format!(
                    "Send {} to the model? y send · n discard · esc keep reviewing",
                    match (self.comments.len(), self.reverted.len()) {
                        (0, r) => format!("a note about {r} reverted file(s)"),
                        (1, _) => "1 comment".to_string(),
                        (n, _) => format!("{n} comments"),
                    }
                ),
                Style::default().fg(theme::warn()),
            ),
            None => match &self.flash {
                Some(m) => Line::styled(m.clone(), Style::default().fg(theme::ok())),
                None => Line::styled(
                    "j/k move · n/p change · tab file · c comment · v viewed · s split · f full file · R revert · q done",
                    theme::muted(),
                ),
            },
        };
        (truncate(line, width), None)
    }
}

/// The surface the spec drives. Nothing here is used by the app itself, so it is compiled only for
/// tests.
#[cfg(test)]
impl Review {
    /// Select the file listed as `path`. A scenario names files rather than counting its way to them.
    pub fn select_path(&mut self, path: &str) -> bool {
        let Some(i) = self.files.iter().position(|f| f.change.path == path) else {
            return false;
        };
        self.select_file(i);
        true
    }

    pub fn selected_path(&self) -> Option<&str> {
        self.current().map(|f| f.change.path.as_str())
    }

    /// Put the cursor on the first row showing `line` changed, in the open file.
    pub fn park_on_change(&mut self, line: usize) -> bool {
        let Some(f) = self.current() else {
            return false;
        };
        let Some(at) = self
            .display()
            .iter()
            .position(|d| Self::changed_line(f, d) == Some(line))
        else {
            return false;
        };
        self.cursor = at;
        true
    }

    /// The line the cursor shows changed. `None` on context, a hunk header or a comment, so a jump
    /// that landed beside a change does not read as landing on it.
    pub fn cursor_change_line(&self) -> Option<usize> {
        let f = self.current()?;
        Self::changed_line(f, self.display().get(self.cursor)?)
    }

    /// Selected file, cursor row and pane scroll, for checks that say what a key changed.
    pub fn position(&self) -> (usize, usize, usize) {
        (self.file, self.cursor, self.scroll)
    }
}

fn tag_style(
    t: Tag,
) -> (
    &'static str,
    ratatui::style::Color,
    Option<ratatui::style::Color>,
) {
    match t {
        Tag::Add => ("+", theme::diff_add(), Some(theme::diff_add_bg())),
        Tag::Del => ("-", theme::diff_del(), Some(theme::diff_del_bg())),
        Tag::Ctx => (" ", theme::muted_fg(), None),
    }
}

fn with_bg(line: Line<'static>, bg: Option<ratatui::style::Color>) -> Line<'static> {
    match bg {
        None => line,
        Some(bg) => Line::from(
            line.spans
                .into_iter()
                .map(|s| s.patch_style(Style::default().bg(bg)))
                .collect::<Vec<_>>(),
        ),
    }
}

fn pad(line: Line<'static>, width: usize) -> Line<'static> {
    pad_bg(line, width, None)
}

fn pad_bg(
    mut line: Line<'static>,
    width: usize,
    bg: Option<ratatui::style::Color>,
) -> Line<'static> {
    let w = line_width(&line);
    if w < width {
        let style = bg.map_or(Style::default(), |b| Style::default().bg(b));
        line.spans.push(Span::styled(" ".repeat(width - w), style));
    }
    line
}

/// Keep the end of a long path: `…/review/src/main.rs`.
fn shorten(path: &str, width: usize) -> String {
    let n = path.chars().count();
    if n <= width || width < 2 {
        return path.to_string();
    }
    let tail: String = path.chars().skip(n - (width - 1)).collect();
    format!("…{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::plain;

    fn key(c: KeyCode) -> KeyEvent {
        KeyEvent::from(c)
    }

    fn changed(path: &str, before: Option<&str>, after: &str) -> Changed {
        Changed {
            path: path.into(),
            original: before.map_or(Original::New, |b| Original::Content(b.into())),
            current: Some(after.into()),
            edits: 2,
        }
    }

    fn sample() -> Review {
        let before = "fn add(a: i32, b: i32) -> i32 {\n    a - b\n}\n\nfn main() {\n    println!(\"{}\", add(1, 2));\n}\n";
        let after = "fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n\nfn main() {\n    println!(\"{}\", add(1, 2));\n    println!(\"done\");\n}\n";
        Review::new(
            "/nonexistent".into(),
            vec![
                changed("src/main.rs", Some(before), after),
                changed("NOTES.md", None, "# Notes\n\nfixed add\n"),
            ],
        )
    }

    fn screen(r: &mut Review, w: usize, h: usize) -> String {
        let (rows, _) = r.render(w, h);
        rows.iter()
            .map(|l| plain(l).trim_end().to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn unified_with_file_list() {
        let mut r = sample();
        insta::assert_snapshot!(screen(&mut r, 110, 18));
    }

    #[test]
    fn split_on_a_narrow_screen() {
        let mut r = sample();
        r.on_key(key(KeyCode::Char('s')));
        insta::assert_snapshot!(screen(&mut r, 90, 14));
    }

    #[test]
    fn comments_become_feedback() {
        let mut r = sample();
        // Down to the `a + b` line and comment on it.
        let disp = r.display();
        let target = disp
            .iter()
            .position(|d| matches!(d, Disp::Uni(i) if matches!(&r.files[0].rows[*i], Row::Line(l) if l.text.contains("a + b"))))
            .unwrap();
        for _ in 0..target {
            r.on_key(key(KeyCode::Down));
        }
        r.on_key(key(KeyCode::Char('c')));
        for c in "use checked_add".chars() {
            r.on_key(key(KeyCode::Char(c)));
        }
        r.on_key(key(KeyCode::Enter));
        let text = screen(&mut r, 110, 18);
        assert!(text.contains("┃ use checked_add"), "{text}");
        assert!(text.contains("1 comment"), "{text}");

        assert!(matches!(r.on_key(key(KeyCode::Char('q'))), Outcome::Stay));
        match r.on_key(key(KeyCode::Char('y'))) {
            Outcome::Send(msg) => {
                assert!(msg.contains("src/main.rs:2"), "{msg}");
                assert!(msg.contains("    a + b"), "{msg}");
                assert!(msg.contains("> use checked_add"), "{msg}");
            }
            _ => panic!("expected feedback"),
        }
    }

    #[test]
    fn viewed_moves_on_and_revert_restores() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "new\n").unwrap();
        std::fs::write(dir.path().join("b.txt"), "made\n").unwrap();
        let mut r = Review::new(
            dir.path().to_path_buf(),
            vec![
                changed("a.txt", Some("old\n"), "new\n"),
                changed("b.txt", None, "made\n"),
            ],
        );
        r.on_key(key(KeyCode::Char('v')));
        assert_eq!(r.file, 1);
        r.on_key(key(KeyCode::Char('R')));
        r.on_key(key(KeyCode::Char('y')));
        assert!(!dir.path().join("b.txt").exists());
        assert_eq!(r.files.len(), 1);
        r.select_file(0);
        r.on_key(key(KeyCode::Char('R')));
        r.on_key(key(KeyCode::Char('y')));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "old\n"
        );
        r.on_key(key(KeyCode::Char('q')));
        match r.on_key(key(KeyCode::Char('y'))) {
            Outcome::Send(msg) => {
                assert!(msg.contains("reverted these files") && msg.contains("a.txt"))
            }
            _ => panic!("expected a note about reverts"),
        }
    }
}
