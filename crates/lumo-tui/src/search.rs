//! Full-screen search over the workspace: a query line, the files it matches, their contents, and
//! notes on what is shown that go back to the agent as one message.
//!
//! The keys, the discard rules and the send path are review's (`review.rs`), deliberately: a user
//! who can comment on a diff line can annotate a search result without learning anything new. Where
//! review anchors a comment to a diff row, this anchors it to a line of a file. The shared behaviour
//! is what `src/spec/annotations.feature` holds open.
//!
//! Only plaintext is displayed. A file whose bytes are not text says so rather than showing
//! mojibake, and can still be annotated by its locator — the note is about the file, not about the
//! rendering.

use std::path::{Path, PathBuf};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthChar;

use crate::text::{line_width, sanitize, truncate};
use crate::theme;

/// Lines of context kept around a match, so a hit reads as code and not as one bare line.
pub(crate) const CONTEXT: usize = 2;
/// The most a snippet may carry, in characters. See [`Search::snippet`] for why this is not bytes.
pub(crate) const SNIPPET_CHARS: usize = 1024;
/// Bytes read from one file at most. Enough to find a match in a big source file, small enough that
/// opening a handful cannot stall the UI.
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
/// Results listed at most. More than this is noise a human cannot scan.
const MAX_RESULTS: usize = 200;
/// Columns of a file's own text kept per row, however wide the pane is. A row is truncated to the
/// pane anyway, so anything past this is built, copied and thrown away — and a generated file whose
/// lines run to megabytes costs the frame for all of it. Comfortably wider than any terminal a person
/// reads source in, so nothing they could have seen is lost.
const MAX_PREVIEW_COLS: usize = 4096;

/// What a note is anchored to. Kept as line numbers plus the text of the line, which is what tells
/// a stale anchor from a live one.
#[derive(Debug, Clone)]
struct Note {
    path: String,
    line: usize,
    /// Last line the note covers, inclusive. Equal to `line` unless `v` extended it: a note anchored to
    /// a range says so in its locator, so an agent told to read the rest knows how far the rest goes.
    line_to: usize,
    text: String,
    /// Whether `text` is shorter than the window because the character budget cut it. The block says
    /// so: a snippet that looks complete when it is not sends the agent off trusting a partial view.
    cut: bool,
    /// SHA-256 of the file as it was when the snippet was taken. Line numbers alone cannot tell a live
    /// anchor from one a checkout moved; this can, and it says what the human actually read.
    hash: String,
    note: String,
}

/// SHA-256 of a file's bytes, hex. Empty when the file cannot be read — a note on a file that has
/// already gone says so by having no hash rather than by hashing nothing into a plausible-looking value.
fn content_hash(path: &str, root: &Path) -> String {
    use sha2::{Digest, Sha256};
    let Ok(raw) = std::fs::read(root.join(path)) else {
        return String::new();
    };
    hex::encode(Sha256::digest(raw))
}

impl Note {
    /// The address the block writes and an agent follows. A range only when the note was widened: a
    /// one-line note that claimed three would send a reader to lines nobody was pointing at.
    fn locator(&self) -> String {
        let span = if self.line_to > self.line {
            format!("{}-{}", self.line, self.line_to)
        } else {
            format!("{}", self.line)
        };
        format!("{}:{span}", self.path)
    }
}

/// One file's content, prepared once when it is first opened.
struct FileView {
    /// Sanitized lines, so nothing drawn can carry control characters.
    lines: Vec<String>,
    /// The line each cursor row points at, in `lines`.
    rows: Vec<usize>,
    /// Set when the bytes are not text, holding why nothing is shown.
    note: Option<&'static str>,
}

impl FileView {
    /// Read a file for display: windows around `hits`, or every line when `full`. A file with no
    /// match is shown whole either way, so an open still shows something rather than a blank pane.
    fn load(root: &Path, path: &str, hits: &[usize], full: bool) -> Self {
        let raw = std::fs::read(root.join(path)).unwrap_or_default();
        // The same test the provider uses to decide what it searched, so a file cannot be listed as
        // a content hit and then shown as unreadable.
        if !is_plaintext(&raw) {
            return Self::empty(path, "display is not implemented yet (not a text file)");
        }
        if raw.len() as u64 > MAX_FILE_BYTES {
            return Self::empty(path, "file too large to preview");
        }
        let Ok(text) = std::str::from_utf8(&raw) else {
            return Self::empty(path, "display is not implemented yet (not a text file)");
        };
        // Capped before `sanitize`, which is where a long line is otherwise rebuilt character by
        // character. The pane truncates to its own width when it draws, so columns past this were
        // never reachable by any window size.
        let lines: Vec<String> = text
            .lines()
            .map(|l| {
                let head: String = l.chars().take(MAX_PREVIEW_COLS).collect();
                sanitize(&head)
            })
            .collect();
        let rows = match hits {
            // A window around each line that answered, merged where they touch.
            hits if !hits.is_empty() && !full => windows(hits, lines.len()),
            _ if lines.is_empty() => vec![0],
            _ => (0..lines.len()).collect(),
        };
        Self {
            lines,
            rows,
            note: None,
        }
    }

    fn empty(_path: &str, note: &'static str) -> Self {
        Self {
            lines: Vec::new(),
            rows: vec![0],
            note: Some(note),
        }
    }
}

/// Whether the overlay can show this file: valid UTF-8 with no NUL, which is what the provider
/// reads contents for too.
fn is_plaintext(raw: &[u8]) -> bool {
    !raw.contains(&0) && std::str::from_utf8(raw).is_ok()
}

/// What the config's `search` block resolved to. For a spec that has to say what it read: naming the
/// scope a check wanted, when the overlay resolved something else, is the difference between a
/// failing scenario and a misleading one.
#[cfg(test)]
pub fn scope_summary(sc: &lumo_core::plugins::SearchScopes) -> String {
    let flag = |on: bool| if on { "on" } else { "off" };
    format!(
        "files={} contents={} docs={} sessions={} other_projects={}",
        flag(sc.files),
        flag(sc.contents),
        flag(sc.docs),
        flag(sc.sessions),
        flag(sc.other_projects)
    )
}

/// The scopes switched on, as the header names them.
pub fn scope_names(sc: &lumo_core::plugins::SearchScopes) -> String {
    let mut on = Vec::new();
    if sc.files {
        on.push("files");
    }
    if sc.contents {
        on.push("contents");
    }
    if sc.docs {
        on.push("docs");
    }
    if sc.sessions {
        on.push("session history");
    }
    if sc.other_projects {
        on.push("other projects");
    }
    on.join(", ")
}

/// The lines to show: each line that answered with `CONTEXT` lines around it, merged where the
/// windows overlap and in ascending order. `hits` are 1-based, as the provider reports them.
///
/// The window is deliberately tight. The pane is a preview meant to answer "is this the file", and
/// the agent has `fs_read` for the rest; sending a wall of text would cost the main context for
/// nothing. §9 of the design doc.
fn windows(hits: &[usize], len: usize) -> Vec<usize> {
    let mut rows: Vec<usize> = Vec::new();
    for hit in hits.iter().map(|h| h.saturating_sub(1)) {
        let from = hit.saturating_sub(CONTEXT);
        let to = (hit + CONTEXT).min(len.saturating_sub(1));
        match rows.last() {
            // Touching or overlapping: extend the run already collected rather than repeat it.
            Some(last) if *last + 1 >= from => {
                if to > *last {
                    rows.extend(*last + 1..=to);
                }
            }
            _ => rows.extend(from..=to),
        }
    }
    if rows.is_empty() {
        rows.extend(0..len.min(CONTEXT));
    }
    rows
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Stay,
    Close,
    /// Close and send these notes to the agent.
    Send(String),
}

enum Confirm {
    Finish,
}

/// What the overlay is doing with the keyboard.
///
/// A mode rather than a flag because the two states want different keys and different feedback, and
/// because scope selectors (a file-type filter, a path restriction) belong to the query and will
/// need somewhere to be adjusted that is not the results list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Reading results. Single keystrokes act: `c` notes, `x` removes, `q` finishes.
    Browse,
    /// Writing the query. Every keystroke is text, including `c`, `q` and `x`; Enter runs and Esc
    /// abandons. Reached by `/`, so the switch is one deliberate key rather than a surprise.
    Query,
}

pub struct Search {
    root: PathBuf,
    /// The query as typed. It is not run on every keystroke: the workspace is walked when Enter
    /// ends the edit, so typing stays cheap on a large tree.
    query: String,
    /// Reading results, or writing the query. See [`Mode`].
    mode: Mode,
    /// Where the cursor's line and the picker stood before the last key, so a spec can say which
    /// moved.
    #[cfg(test)]
    query_before: String,
    /// The listed paths when `remember_query` last ran. Written in a `#[cfg(test)]` method and read
    /// by none outside tests, hence the gate — otherwise the release build carries a dead `Vec`.
    #[cfg(test)]
    results_before: Vec<String>,
    /// Cursor row, picker and pane scroll as `remember_query` last saw them.
    #[cfg(test)]
    where_before: Option<(usize, usize, usize)>,
    /// Why nothing is listed, when that is because the query asked something the file scope cannot
    /// answer at all. Different from "no files matched".
    declined: Option<String>,
    /// The query the listed results were produced from, which is not always [`Self::query`]: typing
    /// changes one without touching the other until Enter. Escaping the editor restores this, so the
    /// text on screen always describes the results on screen.
    ran: String,
    /// Results, each with the lines that answered a content query.
    files: Vec<lumo_tools::Hit>,
    file: usize,
    /// The file whose content is shown, once opened.
    open: Option<Box<FileView>>,
    cursor: usize,
    scroll: usize,
    notes: Vec<Note>,
    /// Whether the last snippet built was cut by the character budget, so the block can say so.
    /// Interior mutability rather than a return value: the note is stored once, at the moment the
    /// user commits it, and that is when the cut is known.
    snippet_cut: std::cell::Cell<bool>,
    /// The last key's verdict. The app reads the return value of `on_key` and acts on it; this copy
    /// exists so a spec can see the same verdict rather than infer it from pixels that happen to
    /// differ. Cheap enough to keep unconditionally, which avoids a gated field in a hot path.
    outcome: Option<Outcome>,
    input: Option<(String, Option<usize>)>,
    confirm: Option<Confirm>,
    flash: Option<String>,
    /// Whether the preview shows whole files rather than the matches in context. A setting of the
    /// overlay, so every result opens the way the last one was being read.
    full: bool,
    body_rows: usize,
    /// Which scopes this search reads, taken from config when the overlay was opened.
    pub(crate) scopes: lumo_core::plugins::SearchScopes,
}

impl Search {
    /// The workspace the search walks. A spec that has to reproduce the walk — to check the listed
    /// order against the arrival order rather than against itself — needs this.
    #[cfg(test)]
    pub fn root(&self) -> &std::path::Path {
        &self.root
    }

    /// The scopes `/search` reads, read from the user's config over the project's.
    ///
    /// Read here rather than passed in: the overlay is opened from a dozen places and every one of
    /// them would have to thread the same value through. A file read at open time is cheap next to
    /// the walk that follows it.
    pub fn scopes(root: &Path) -> lumo_core::plugins::SearchScopes {
        let mut out = lumo_core::plugins::SearchScopes::default();
        for (_, path) in lumo_core::plugins::config_files(root) {
            if let Ok(cfg) = lumo_core::plugins::read_config(&path) {
                out = cfg.search;
            }
        }
        out
    }

    pub fn new(root: PathBuf, query: String) -> Self {
        // Read before `root` moves into the struct.
        let scopes = Self::scopes(&root);
        let mut s = Self {
            root,
            mode: if query.trim().is_empty() {
                // Nothing to run: open on the editor, cursor ready.
                Mode::Query
            } else {
                // A query given on the command line means "search for this", so open on the answer.
                Mode::Browse
            },
            query,
            #[cfg(test)]
            query_before: String::new(),
            #[cfg(test)]
            results_before: Vec::new(),
            #[cfg(test)]
            where_before: None,
            declined: None,
            // Set for real by the `search` below; this is only the shape.
            ran: String::new(),
            files: Vec::new(),
            file: 0,
            open: None,
            cursor: 0,
            scroll: 0,
            notes: Vec::new(),
            snippet_cut: std::cell::Cell::new(false),
            outcome: None,
            input: None,
            confirm: None,
            flash: None,
            full: false,
            body_rows: 20,
            scopes,
        };
        s.search();
        s
    }

    /// The query as it goes to the providers: trimmed, and with the modifiers a user types to say
    /// what they meant (`path=file.txt`, `*file*`) left exactly as written.
    pub fn query(&self) -> &str {
        self.query.trim()
    }

    /// The surface the spec drives: selecting, moving the cursor, and reading back what is shown.
    /// Nothing here is used by the app itself, so it is compiled only for tests.
    #[cfg(test)]
    pub fn select(&mut self, i: usize) {
        self.select_file(i);
    }

    /// Back to the query line with what was typed kept, so it is finished rather than retyped.
    pub fn edit(&mut self) {
        self.mode = Mode::Query;
    }

    /// Whether the note prompt is open, asking what to write about the row under the cursor.
    #[cfg(test)]
    pub fn input_open(&self) -> bool {
        self.input.is_some()
    }

    /// The query is being written, not the results read. Test-only until something outside the
    /// overlay needs it; the app asks for a `Frame` and never inspects the mode.
    #[cfg(test)]
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Move the cursor within the pane, as the arrow keys do.
    #[cfg(test)]
    pub fn move_cursor(&mut self, delta: isize) {
        let last = self.row_count().saturating_sub(1) as isize;
        self.cursor = (self.cursor as isize + delta).clamp(0, last) as usize;
    }

    /// The line the preview's cursor is on, when a file is open. `None` on the list.
    #[cfg(test)]
    pub fn preview_line(&self) -> Option<usize> {
        self.cursor_line()
    }

    /// Whether the open preview has a row for `line`, 1-based.
    #[cfg(test)]
    pub fn shows_line(&self, line: usize) -> bool {
        self.open
            .as_ref()
            .is_some_and(|v| line > 0 && v.rows.contains(&(line - 1)))
    }

    /// The text the preview pane holds, when a file is open on something readable. `None` when the
    /// pane shows only a name — the list, or a file it cannot display.
    #[cfg(test)]
    pub fn preview_body(&self) -> Option<String> {
        let view = self.open.as_ref()?;
        if view.note.is_some() || view.lines.is_empty() {
            return None;
        }
        Some(view.lines.join("\n"))
    }

    /// Where the cursor sits among the rows on screen, 0 at the top of the pane.
    #[cfg(test)]
    pub fn cursor_row_shown(&self) -> usize {
        self.cursor.saturating_sub(self.scroll)
    }

    /// Whether the last picker key actually changed the selection.
    #[cfg(test)]
    pub fn picker_moved(&self) -> bool {
        self.where_before
            .is_some_and(|(_, file, _)| file != self.file)
    }

    /// Whether the pane scrolled since `remember_query`. A key that moves the cursor to a line already
    /// in view has no reason to move the view as well.
    #[cfg(test)]
    pub fn pane_scrolled(&self) -> bool {
        self.where_before
            .is_some_and(|(_, _, scroll)| scroll != self.scroll)
    }

    /// Note the query, cursor, picker, scroll and result set before a key, so a check can say what that
    /// key changed. The result list belongs here for the same reason the cursor does: "the results are
    /// what they were" has to name what they were, or it is only asserting a count.
    #[cfg(test)]
    pub fn remember_query(&mut self) {
        self.query_before = self.query.clone();
        self.where_before = Some((self.cursor, self.file, self.scroll));
        self.results_before = self.files.iter().map(|h| h.path.clone()).collect();
    }

    /// Whether the result list is the one `remember_query` saw, same files in the same order.
    #[cfg(test)]
    pub fn results_unchanged(&self) -> bool {
        self.files
            .iter()
            .map(|h| h.path.as_str())
            .eq(self.results_before.iter().map(String::as_str))
    }

    /// Whether the key just pressed moved the cursor off the line it was on.
    #[cfg(test)]
    pub fn cursor_line_changed(&self) -> bool {
        self.where_before
            .is_some_and(|(line, _, _)| line != self.cursor)
    }

    /// The query as it stood before the key being asserted on.
    #[cfg(test)]
    pub fn query_before(&self) -> &str {
        &self.query_before
    }

    /// What the last key handed back, so a spec can tell `Close` from `Send` from `Stay`. The app
    /// reads the return value instead; this is the same verdict kept for readers that cannot take
    /// ownership of it, hence the test gate.
    #[cfg(test)]
    pub fn last_outcome(&self) -> Option<Outcome> {
        self.outcome.clone()
    }

    /// The notes in the order they were made, each as (path, 1-based line or 0 for the file, the
    /// text quoted when it was made, the note).
    #[cfg(test)]
    pub fn notes(&self) -> Vec<(String, usize, String, bool)> {
        self.notes
            .iter()
            .map(|n| (n.path.clone(), n.line, n.text.clone(), n.cut))
            .collect()
    }

    /// Re-read the open file, so a note taken afterwards describes the bytes on disk rather than the ones
    /// loaded when the preview first opened. Editing elsewhere — an agent applying a fix, a git operation —
    /// otherwise leaves the overlay showing and hashing a version nobody is looking at.
    #[cfg(test)]
    pub fn reload(&mut self) {
        if self.open.is_some() {
            self.open_current();
        }
    }

    /// The content hash each note carries, alongside its path. Empty for a note whose file could not
    /// be read when it was made.
    #[cfg(test)]
    pub fn hashes(&self) -> Vec<(String, String)> {
        self.notes
            .iter()
            .map(|n| (n.path.clone(), n.hash.clone()))
            .collect()
    }

    /// The anchor each note carries, as `path:from-to`. What the block writes, and what an agent
    /// follows to read the rest of a snippet the budget cut. Read by tests and specs, never by the
    /// overlay itself, which renders `locator()` per note.
    #[cfg(test)]
    pub fn anchors(&self) -> Vec<String> {
        self.notes.iter().map(|n| n.locator()).collect()
    }

    /// Say which lines answered in `path`, replacing whatever the search found.
    ///
    /// A jump scenario has to name its own matches. Left to the fixture, every file answers once on
    /// the same line, so a jump that landed on the wrong match — or in the wrong file — would look
    /// exactly like one that landed on the right one. The open preview is rebuilt when `path` is the
    /// one showing, since its rows are windows around these lines and would otherwise describe the
    /// old ones.
    #[cfg(test)]
    pub fn set_matches(&mut self, path: &str, mut lines: Vec<usize>) {
        lines.sort_unstable();
        lines.dedup();
        if let Some(h) = self.files.iter_mut().find(|h| h.path == path) {
            h.lines = lines;
        }
        if self.selected_path() == Some(path) {
            self.open_current();
        }
    }

    /// How many notes are held, unsent. A scenario that means "nothing was sent" has to know there
    /// was something to send first, or it asserts an empty fixture.
    #[cfg(test)]
    pub fn note_count(&self) -> usize {
        self.notes.len()
    }

    /// What is listed, so a spec can say whether a query has been run at all.
    #[cfg(test)]
    pub fn results(&self) -> &[lumo_tools::Hit] {
        &self.files
    }

    /// Replace the listing with these paths, keeping whatever the search already knows about each.
    /// Results reach the overlay from more than one source and none of them owes us an order, so a
    /// scenario has to be able to hand over a shuffled one.
    #[cfg(test)]
    pub fn set_listing(&mut self, paths: Vec<String>) {
        let moved = std::mem::take(&mut self.files);
        self.files = paths
            .iter()
            .filter_map(|p| moved.iter().find(|h| h.path() == p).cloned())
            .collect();
        self.file = 0;
    }

    /// The listing as paths, in the order shown.
    #[cfg(test)]
    pub fn listed(&self) -> Vec<String> {
        self.files.iter().map(|h| h.path().to_string()).collect()
    }

    /// Type a character, into the note input if one is open and into the query otherwise.
    #[cfg(test)]
    pub fn type_into_query(&mut self, c: char) {
        if let Some((text, _)) = &mut self.input {
            text.push(c);
            return;
        }
        self.mode = Mode::Query;
        self.query.push(c);
    }

    /// Re-run the query against the file scope. A query the scope cannot answer says so; one that
    /// answers and finds nothing leaves an empty list.
    fn search(&mut self) {
        let q = self.query().to_string();
        self.ran = q.clone();
        self.open = None;
        self.cursor = 0;
        self.scroll = 0;
        match lumo_tools::find_in_workspace(&self.root, &q, MAX_RESULTS) {
            Ok(files) => {
                self.declined = None;
                self.files = files;
                self.file = 0;
                // Preview what landed under the picker, so a result is never just a name.
                self.select_file(0);
            }
            Err(e) => {
                self.declined = Some(e.explain());
                self.files = Vec::new();
            }
        }
    }

    pub fn run_query(&mut self) {
        self.mode = Mode::Browse;
        self.search();
    }

    /// The term to mark in the open file, so the preview lights what the query actually matched and
    /// stays dark when the query asked about a field this text is not (`file:x` over a line of code).
    fn term(&self) -> Option<lumo_tools::Match> {
        lumo_tools::term(self.query()).ok().flatten()
    }

    /// The file under the cursor, as listed. Public so a scenario can walk to a named result rather
    /// than assume it is the first one.
    pub fn selected_path(&self) -> Option<&str> {
        self.files.get(self.file).map(|h| h.path())
    }

    /// The lines that answered in the selected file, so it opens where the match is.
    fn current_lines(&self) -> Vec<usize> {
        self.files
            .get(self.file)
            .map(|h| h.lines.clone())
            .unwrap_or_default()
    }

    /// Park the cursor on the row pointing at `line`, growing the preview window to reach it.
    ///
    /// A fixture needs this because the preview shows a window around the lines that answered: no
    /// amount of j/k gets a cursor to a line outside it. Driving it there one key at a time would
    /// make every annotation scenario depend on how large that window happens to be.
    #[cfg(test)]
    pub fn park_at(&mut self, line: usize) -> bool {
        let Some(view) = self.open.as_mut() else {
            return false;
        };
        if !view.rows.contains(&(line - 1)) {
            view.rows.push(line - 1);
            view.rows.sort_unstable();
        }
        // Rows are rendered from `scroll`; the cursor has to be inside the painted page for the pane
        // to show it, which is what a note attaches to.
        self.cursor = view.rows.iter().position(|r| *r == line - 1).unwrap_or(0);
        let page = self.body_rows.max(2) / 2;
        self.scroll = self.cursor.saturating_sub(page / 2);
        self.cursor_line() == Some(line)
    }

    /// Move the cursor to the next (`forward`) or previous line that answered, crossing into the
    /// neighbouring result when this one runs out and wrapping at both ends of the list.
    ///
    /// Counted in matches, not rows. The preview interleaves context with the lines that answered, so
    /// a step measured in rows would land somewhere different depending on how much context fitted.
    /// Crossing is the point of the key: stopping at a file's last match sends the user to Tab and
    /// back. Wrapping is too: a list that silently stops at its end reads as a dead key.
    ///
    /// A result whose name matched but whose text did not is one stop, on its first line: it is
    /// listed because it is relevant, and passing over it would make the key skip what Tab shows.
    /// Opening it shows the top of the file, so that is where the cursor lands. Only an empty list
    /// has nowhere to go, and the footer says so. The picker follows only when the match is in
    /// another result, and the pane scrolls as it does for any cursor move — only as far as it must.
    ///
    /// Several hits on one line are one stop, because the provider lists lines, not occurrences — the
    /// same unit a note attaches to.
    pub fn jump_match(&mut self, forward: bool) {
        match self.next_match(forward) {
            Some((file, line)) => self.land_on(file, line),
            None => self.flash = Some("no match to jump to".to_string()),
        }
    }

    /// The result and line [`Self::jump_match`] lands on, read from the listing alone. `None` only
    /// when nothing is listed: every result has at least one stop, so the wrap always finds one.
    fn next_match(&self, forward: bool) -> Option<(usize, usize)> {
        let count = self.files.len() as isize;
        if count == 0 {
            return None;
        }
        let here = self.cursor_line().unwrap_or(0);
        let step = if forward { 1 } else { -1 };
        // Hop 0 is the open result, ahead of the cursor. Each later hop enters a neighbour from its near
        // end. Hop `count` is the open result again, from its far end: the wrap when it holds the only
        // matches, and the hop that `0..count` would forget.
        (0..=count).find_map(|hop| {
            let file = (self.file as isize + step * hop).rem_euclid(count) as usize;
            let lines: &[usize] = match self.files[file].lines.as_slice() {
                [] => &[1],
                lines => lines,
            };
            let line = match (hop, forward) {
                (0, true) => lines.iter().find(|l| **l > here),
                (0, false) => lines.iter().rev().find(|l| **l < here),
                (_, true) => lines.first(),
                (_, false) => lines.last(),
            };
            line.map(|l| (file, *l))
        })
    }

    /// Put the cursor on `line` of result `file`, opening that result first when it is not the one
    /// showing.
    fn land_on(&mut self, file: usize, line: usize) {
        if file != self.file || self.open.is_none() {
            self.select_file(file);
        }
        let Some(view) = self.open.as_ref() else {
            return;
        };
        // Every line that answered has a row, because the preview is built as windows around exactly
        // those lines; a name-only result shows the file from its top, so its line 1 has one too.
        // Opening a result parks the cursor on context above its first match, which is why this
        // cannot be left to `select_file`. A line past the last row means the file shrank
        // since the walk; the last row shown is as close as the pane can get.
        self.cursor = view
            .rows
            .partition_point(|r| *r + 1 < line)
            .min(view.rows.len().saturating_sub(1));
    }

    /// Switch between the matches in context and the whole file, keeping the cursor on its line.
    ///
    /// The line, not the row: rows are positions in whatever the preview holds, so keeping the row
    /// would put the cursor on a different line every time the key is pressed. Going back to the
    /// windows from a line they leave out takes the nearest line still shown, the one above on a tie.
    /// The scroll is left to the renderer, which moves it only as far as the cursor needs.
    fn toggle_full(&mut self) {
        self.full = !self.full;
        let Some(path) = self.selected_path().map(str::to_string) else {
            return;
        };
        let line = self.cursor_line();
        let view = FileView::load(&self.root, &path, &self.current_lines(), self.full);
        if let Some(line) = line {
            let at = view.rows.partition_point(|r| *r + 1 < line);
            let below = at.min(view.rows.len().saturating_sub(1));
            let above = at.saturating_sub(1);
            let distance = |i: usize| view.rows[i].abs_diff(line - 1);
            self.cursor = if distance(above) <= distance(below) {
                above
            } else {
                below
            };
        }
        self.open = Some(Box::new(view));
    }

    /// Widen the note under edit to reach the line the cursor is on. Only ever grows downwards: a
    /// range that shrank when the user moved would make the locator depend on the order of keystrokes.
    fn extend_anchor(&mut self) {
        let Some(i) = self.note_at_cursor() else {
            return;
        };
        // The furthest line covered so far is where widening continues from, so repeated `v` walks
        // down rather than re-measuring the same row.
        let Some(view) = self.open.as_ref() else {
            return;
        };
        let last = view.lines.len();
        // One line further down each press. Measuring the row under the cursor instead would do
        // nothing at all: a note is drawn *between* the lines it covers, so the cursor sits on the
        // note's own row and every press would re-read the same starting line.
        self.notes[i].line_to = self.notes[i].line_to.saturating_add(1).min(last);
    }

    /// The line the cursor points at, in the open file.
    fn cursor_line(&self) -> Option<usize> {
        let view = self.open.as_ref()?;
        view.rows.get(self.cursor).map(|r| r + 1)
    }

    fn open_current(&mut self) {
        let Some(path) = self.selected_path().map(str::to_string) else {
            return;
        };
        let hits = self.current_lines();
        self.open = Some(Box::new(FileView::load(
            &self.root, &path, &hits, self.full,
        )));
        // Put the line that answered near the top of the pane, so the reason this file is listed is
        // what the user reads first. The cursor stays at the top of what is shown, so `c` annotates
        // that line and moving down walks into the file rather than back over context.
        let at = hits
            .first()
            .and_then(|h| {
                self.open
                    .as_ref()
                    .and_then(|v| v.rows.iter().position(|r| *r + 1 == *h))
            })
            .unwrap_or(0);
        self.scroll = at.saturating_sub(CONTEXT);
        self.cursor = self.scroll;
    }

    pub fn on_key(&mut self, k: KeyEvent) -> Outcome {
        let out = self.key(k);
        self.outcome = Some(out.clone());
        out
    }

    fn key(&mut self, k: KeyEvent) -> Outcome {
        self.flash = None;
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if let Some((text, editing)) = &mut self.input {
            match k.code {
                KeyCode::Esc => self.input = None,
                KeyCode::Enter => {
                    let (text, editing) = (text.trim().to_string(), *editing);
                    self.input = None;
                    self.save_note(text, editing);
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
        if let Some(Confirm::Finish) = self.confirm {
            // Same three answers as review: send, discard, or keep going.
            if matches!(k.code, KeyCode::Char('y') | KeyCode::Char('Y')) {
                return Outcome::Send(self.feedback());
            }
            if matches!(k.code, KeyCode::Char('n') | KeyCode::Char('N')) {
                return Outcome::Close;
            }
            self.confirm = None;
            return Outcome::Stay;
        }

        // One cursor over the right pane, one picker over the results — the same split review uses
        // (`review.rs`): up/down/j/k/g/G/space move the cursor through what is shown, Tab with
        // [ ] ← → h l move the picker, and moving the picker resets the cursor.
        // Writing the query swallows everything: `q` is a letter, `c` is a letter, and the only ways
        // out are Enter (run what was typed) and Esc (abandon it, leaving the last results up).
        if self.mode == Mode::Query {
            match k.code {
                KeyCode::Enter => self.run_query(),
                // Abandon what was typed and put back the query these results came from;
                // leaving the half-written word in the header would describe a search that
                // never ran. An empty query has nothing to go back to, so it stays put.
                KeyCode::Esc if !self.files.is_empty() || self.declined.is_some() => {
                    self.query = std::mem::take(&mut self.ran);
                    self.mode = Mode::Browse;
                }
                KeyCode::Backspace => {
                    self.query.pop();
                }
                KeyCode::Char('u') if ctrl => self.query.clear(),
                KeyCode::Char(c) if !ctrl => self.query.push(c),
                _ => {}
            }
            return Outcome::Stay;
        }
        match k.code {
            KeyCode::Char('q') | KeyCode::Esc if self.notes.is_empty() => return Outcome::Close,
            KeyCode::Char('q') => {
                self.confirm = Some(Confirm::Finish);
                return Outcome::Stay;
            }
            // The spec asks only that Esc closes and sends nothing, so discarding is the reading
            // that satisfies it without inventing a third outcome. Review differs — Esc there raises
            // the same confirm `q` does — and this diverges from it deliberately: review's Esc backs
            // out of a *list* the user can reopen and re-read with the comments still on it, whereas
            // here it would back out into a half-open preview whose notes stay invisible until `q`.
            // If holding them turns out to be wanted, the fix is a confirm here too, not a silent
            // Stay that looks like a dead key.
            KeyCode::Esc => return Outcome::Close,
            KeyCode::Char('c') if ctrl => return Outcome::Close,
            _ => {}
        }
        let last = self.row_count().saturating_sub(1);
        let page = self.body_rows.max(2) / 2;
        match k.code {
            KeyCode::Down | KeyCode::Char('j') => self.cursor = (self.cursor + 1).min(last),
            KeyCode::Up | KeyCode::Char('k') => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::PageDown | KeyCode::Char(' ') => {
                self.cursor = (self.cursor + page * 2).min(last)
            }
            KeyCode::PageUp => self.cursor = self.cursor.saturating_sub(page * 2),
            KeyCode::Home | KeyCode::Char('g') => self.cursor = 0,
            KeyCode::End | KeyCode::Char('G') => self.cursor = last,
            KeyCode::Tab | KeyCode::Char(']') | KeyCode::Right | KeyCode::Char('l') => {
                self.step_picker(1)
            }
            KeyCode::BackTab | KeyCode::Char('[') | KeyCode::Left | KeyCode::Char('h') => {
                self.step_picker(-1)
            }
            KeyCode::Char('c') => self.annotate(),
            // Extend the anchor down to the line the cursor is on. A note about a passage is one
            // keystroke away, and its locator has to name the whole of it.
            KeyCode::Char('v') => self.extend_anchor(),
            // Jump between matches, across results. The send confirmation above answers `n` and `N`
            // as "discard" and returns before reaching here, so neither can jump while that question
            // is on screen.
            KeyCode::Char('n') => self.jump_match(true),
            // `N` as well as `p`, because review answers both and the overlays owe the same keys.
            KeyCode::Char('p') | KeyCode::Char('N') => self.jump_match(false),
            KeyCode::Char('f') if !ctrl => self.toggle_full(),
            // Enter annotates the row under the cursor, as it does in review. It does not open the
            // editor: a keystroke that means "commit this" in one view must not mean "start over"
            // in another that looks much the same.
            // Enter annotates, as it does in review. Except on the first row, which stands for the
            // query itself: there it opens the editor, since a note about the search is not a note
            // about a line.
            // The cursor lives inside the file, so the only way to reach the picker is the key that
            // moves between them. Enter there goes back into the file rather than opening the
            // editor: the picker stands for a result, not for the query.
            KeyCode::Enter => self.annotate(),
            KeyCode::Char('x') => self.remove_note(),
            // The query editor. `ctrl+f` is an alias because browsers and Windows apps trained the
            // habit on it; `ctrl+r` already set the precedent for a letter over F3. Some terminals
            // swallow it as forward-char, which is why `/` stays the advertised key.
            KeyCode::Char('/') => self.edit(),
            KeyCode::Char('f') if ctrl => self.edit(),
            // Backspace starts editing the query from its end: one character goes and the editor
            // takes over with the rest. The results wait for Enter like any other edit, and Esc puts
            // back the query they came from.
            KeyCode::Backspace => {
                self.query.pop();
                self.edit();
            }
            _ => {}
        }
        Outcome::Stay
    }

    /// Move the picker by `delta` results, wrapping, and preview whatever lands under it. The
    /// cursor starts again at the top of the new file, so a note can never land on a line the user
    /// was reading in a different one.
    pub fn step_picker(&mut self, delta: isize) {
        if self.files.is_empty() {
            return;
        }
        let n = self.files.len() as isize;
        let next = (self.file as isize + delta).rem_euclid(n) as usize;
        self.select_file(next);
    }

    fn annotate(&mut self) {
        if let Some(i) = self.note_at_cursor() {
            self.input = Some((self.notes[i].note.clone(), Some(i)));
        } else if self.cursor_line().is_some() {
            self.input = Some((String::new(), None));
        } else if self.open.as_deref().is_some_and(|v| v.note.is_some()) {
            // Nothing to point inside, so the note is about the file as a whole.
            self.input = Some((String::new(), None));
        } else {
            self.flash = Some(match self.selected_path() {
                Some(p) => format!("{p} has nothing to point at yet"),
                None => "no file selected".to_string(),
            });
        }
    }

    fn remove_note(&mut self) {
        if let Some(i) = self.note_at_cursor() {
            self.notes.remove(i);
            self.cursor = self.cursor.saturating_sub(1);
        }
    }

    /// Select a result. The preview follows immediately: a list of names on their own says only that
    /// something matched, which is not enough to decide where to look.
    fn select_file(&mut self, i: usize) {
        if self.files.is_empty() {
            return;
        }
        self.file = i.min(self.files.len() - 1);
        self.open_current();
    }

    /// The snippet to send with a note on `line`: that line with [`CONTEXT`] either side, then
    /// trimmed to [`SNIPPET_CHARS`] characters around the matched line. Whichever limit binds first
    /// wins, and the character count is what stops a long line reaching the agent whole.
    ///
    /// Characters, not bytes: cutting a `String` at a byte offset splits a multi-byte codepoint and
    /// panics. The budget is spent in tokens roughly proportional to characters anyway, so measuring
    /// them is both safer and closer to what actually costs.
    fn snippet(&self, path: &str, line: usize) -> Vec<String> {
        let Ok(raw) = std::fs::read(self.root.join(path)) else {
            return Vec::new();
        };
        if !is_plaintext(&raw) || raw.len() as u64 > MAX_FILE_BYTES {
            return Vec::new();
        }
        let Ok(text) = std::str::from_utf8(&raw) else {
            return Vec::new();
        };
        let lines: Vec<String> = text.lines().map(sanitize).collect();
        if line == 0 || line > lines.len() {
            return Vec::new();
        }
        let hit = line - 1;
        let from = hit.saturating_sub(CONTEXT);
        let to = (hit + CONTEXT).min(lines.len() - 1);
        let mut kept = lines[from..=to].to_vec();
        // What gets sent is these rows joined by newlines, so that joined length — not the row count
        // — is what the budget holds. Five short lines and one 4 KiB line are both five rows.
        let sent_len = |rows: &[String]| {
            rows.iter().map(|l| l.chars().count()).sum::<usize>() + rows.len().saturating_sub(1)
        };
        // Truncation is judged on the window as it was wanted, before anything is trimmed: measuring
        // the result cannot tell a snippet that fitted from one cut down to exactly what was left.
        // And a window that fits must not be called cut — an agent told a snippet is partial stops
        // trusting one that is whole.
        let cut = sent_len(&kept) > SNIPPET_CHARS;
        // Newlines are part of what is sent, so the budget pays for them first. Charging rows alone
        // let a snippet arrive `budget + rows - 1` wide, which is how the clamp overshot when wired
        // up the first time.
        let mut room = SNIPPET_CHARS.saturating_sub(kept.len().saturating_sub(1));
        // The matched line is paid first and kept whole: it is what the note refers to, and a snippet
        // whose one important line is a fragment is cheap and useless. Its neighbours share what is
        // left, above then below.
        let hit_row = to - hit;
        let hit_len = kept[hit_row].chars().count();
        if hit_len <= room {
            room -= hit_len;
        } else {
            kept[hit_row] = kept[hit_row].chars().take(room).collect();
            room = 0;
        }
        for idx in (0..hit_row).rev().chain(hit_row + 1..kept.len()) {
            let n = kept[idx].chars().count();
            if n > room {
                kept[idx] = kept[idx].chars().take(room).collect();
            }
            room -= room.min(n);
        }
        while kept.last().is_some_and(|l| l.is_empty()) {
            kept.pop();
        }
        self.snippet_cut.set(cut);
        kept
    }

    /// Test-only view onto the private window, so the edges can be driven directly.
    #[cfg(test)]
    pub fn snippet_for(&self, path: &str, line: usize) -> Vec<String> {
        self.snippet(path, line)
    }

    /// Commit a note. Empty text never becomes one, and emptying an existing one deletes it — the
    /// same two rules review applies to comments.
    fn save_note(&mut self, text: String, editing: Option<usize>) {
        if let Some(i) = editing {
            if text.is_empty() {
                self.notes.remove(i);
            } else {
                self.notes[i].note = text;
            }
            return;
        }
        if text.is_empty() {
            return;
        }
        let Some(path) = self.selected_path().map(str::to_string) else {
            return;
        };
        // A note about a file whose text cannot be shown anchors to the file itself, so it survives
        // the format gaining a preview later.
        let line = self.cursor_line().unwrap_or(0);
        // The window the pane is showing, not merely the one line under the cursor: a note sent with
        // a single line loses the context that made it worth writing.
        let text_of_line = self.snippet(&path, line).join("\n");
        let cut = self.snippet_cut.get();
        // Hashed before `path` moves into the note.
        let hash = content_hash(&path, &self.root);
        self.notes.push(Note {
            path,
            line,
            line_to: line,
            text: text_of_line,
            cut,
            hash,
            note: text,
        });
    }

    /// The note the cursor is on: either the note's own row, or the line it annotates.
    fn note_at_cursor(&self) -> Option<usize> {
        match self.row_at_cursor() {
            Some(Row::Note(i)) => Some(i),
            Some(Row::Line(line)) => {
                let path = self.selected_path()?;
                self.notes
                    .iter()
                    .position(|n| n.path == path && n.line == line)
            }
            None => None,
        }
    }

    /// The display row under the cursor, as 1-based line or an index into `notes`.
    fn row_at_cursor(&self) -> Option<Row> {
        let view = self.open.as_ref()?;
        self.rows_with_notes(view).into_iter().nth(self.cursor)
    }

    /// The notes as one message to the agent: a preamble, then one block per note grouped by file —
    /// locator, the line quoted, the note as `>` lines. Shaped like review's, so the agent reads one
    /// format whichever overlay it came from.
    pub fn feedback(&self) -> String {
        let mut s = format!("I searched for {:?}.", self.query());
        if self.notes.is_empty() {
            s.push('\n');
            return s.trim_end().to_string();
        }
        s.push_str(" Please look at these:\n");
        let mut paths: Vec<&str> = Vec::new();
        for n in &self.notes {
            if !paths.contains(&n.path.as_str()) {
                paths.push(&n.path);
            }
        }
        for p in paths {
            for n in self.notes.iter().filter(|n| n.path == p) {
                s.push_str(&format!("\n{}\n", n.locator()));
                if !n.text.trim().is_empty() {
                    // The fence costs a newline per line, so join on one and let the fences sit flush
                    // around the block: `a\nb` between markers is two lines, not three.
                    let body = n.text.trim_end_matches('\n');
                    s.push_str(&format!("```\n{body}\n```\n"));
                }
                // Only ever said about text that was actually withheld. A note on a file that cannot
                // be previewed at all quotes nothing, and calling that "truncated" would send the
                // agent to fetch lines that were never in question.
                if n.cut && !n.text.trim().is_empty() {
                    s.push_str("(snippet truncated — read the rest with fs_read)\n");
                }
                // Said only when there is a hash to say it with: a note whose file was already gone
                // hashed nothing, and `sha256=` over nothing would read as a real digest.
                if !n.hash.is_empty() {
                    s.push_str(&format!("(sha256={} of {} as seen)\n", n.hash, n.path));
                }
                for l in n.note.lines() {
                    s.push_str(&format!("> {l}\n"));
                }
            }
        }
        s.trim_end().to_string()
    }

    // ------------------------------------------------------------------------------ rendering

    pub fn render(&mut self, width: usize, height: usize) -> crate::screen::Frame {
        let width = width.max(40);
        let height = height.max(8);
        let mut out = vec![self.header(width)];
        let body = height - 3;
        self.body_rows = body;

        let rows = self.row_count();
        self.cursor = self.cursor.min(rows.saturating_sub(1));
        if self.cursor < self.scroll {
            self.scroll = self.cursor;
        }
        if self.cursor >= self.scroll + body.saturating_sub(1) {
            self.scroll = (self.cursor + 2).saturating_sub(body.saturating_sub(1));
        }

        // The selected file previews beside the list; Enter widens it to the full pane.
        let list_w = if width < 100 {
            0
        } else {
            let longest = self
                .files
                .iter()
                .map(|f| f.path().chars().count())
                .max()
                .unwrap_or(0);
            // +6 for the gutter, the note dot and padding; +8 for a tail like ` N,L123456`, which is
            // as long as a workspace path realistically gets.
            (longest + 14).clamp(24, width / 3)
        };
        let pane_w = width - list_w;
        let list = if list_w > 0 {
            self.file_list(list_w, body)
        } else {
            vec![]
        };
        let pane: Vec<Line<'static>> = match &self.open {
            Some(view) => self.content_rows(view, pane_w),
            None => self.list_rows(pane_w),
        };
        let mut body_rows = vec![if self.open.is_some() {
            self.pane_title(pane_w)
        } else {
            Line::default()
        }];
        body_rows.extend(pane.into_iter().take(body - 1));
        for r in 0..body {
            let mut spans = Vec::new();
            if list_w > 0 {
                let l = list.get(r).cloned().unwrap_or_default();
                spans.extend(pad(l, list_w - 1).spans);
                spans.push(Span::styled("│", theme::muted()));
            }
            spans.extend(body_rows.get(r).cloned().unwrap_or_default().spans);
            out.push(Line::from(spans));
        }
        out.push(Line::styled("─".repeat(width), theme::muted()));
        let (footer, cursor) = self.footer(width);
        out.push(footer);
        (out, cursor.map(|c| (height - 1, c)))
    }

    fn header(&self, width: usize) -> Line<'static> {
        let editing = self.mode == Mode::Query;
        let mut spans = vec![
            Span::styled(" Search ", theme::bold().fg(theme::ACCENT)),
            // The query is bracketed while it is being written, so the difference between "reading
            // results for x" and "writing x" is visible without hunting for a cursor.
            Span::styled(
                if editing {
                    format!("[{}]", self.query)
                } else {
                    format!("› {}", self.query)
                },
                if editing {
                    Style::default().add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                },
            ),
            Span::styled(
                if editing {
                    String::new()
                } else {
                    format!(
                        " · {} file{}",
                        self.files.len(),
                        if self.files.len() == 1 { "" } else { "s" }
                    )
                },
                theme::muted(),
            ),
        ];
        if let Some(why) = &self.declined {
            spans.push(Span::styled(
                format!(" · {why}"),
                Style::default().fg(theme::warn()),
            ));
        }
        if !self.notes.is_empty() {
            spans.push(Span::styled(
                format!(
                    " · {} note{}",
                    self.notes.len(),
                    if self.notes.len() == 1 { "" } else { "s" }
                ),
                Style::default().fg(theme::warn()),
            ));
        }
        // Nothing found is the one state where "which scopes" is the useful answer: an empty list
        // reads as a dead search unless it says what was searched.
        if self.files.is_empty() && self.declined.is_none() && !self.ran.trim().is_empty() {
            let on = scope_names(&self.scopes);
            if !on.is_empty() {
                spans.push(Span::styled(format!(" · searched {on}"), theme::muted()));
            }
        }
        truncate(Line::from(spans), width)
    }

    fn pane_title(&self, width: usize) -> Line<'static> {
        let path = self.selected_path().unwrap_or("").to_string();
        let view = match self.open.as_ref() {
            Some(v) if v.note.is_none() => v,
            _ => {
                return truncate(
                    Line::from(vec![Span::styled(format!(" {path}"), theme::bold())]),
                    width,
                );
            }
        };
        // Say what the pane holds and what it leaves out, so a window is not mistaken for the file.
        let shown = view.rows.len();
        let hidden = view.lines.len().saturating_sub(shown);
        let mut spans = vec![
            Span::styled(format!(" {path}"), theme::bold()),
            Span::styled(
                format!(" · {shown} line{} shown", if shown == 1 { "" } else { "s" }),
                theme::muted(),
            ),
        ];
        if hidden > 0 {
            spans.push(Span::styled(
                format!(" · {hidden} more not shown"),
                theme::muted(),
            ));
        }
        truncate(Line::from(spans), width)
    }

    /// The left column: the results, with the selected one held in view.
    fn file_list(&self, width: usize, rows: usize) -> Vec<Line<'static>> {
        let skip = (self.file + 1).saturating_sub(rows);
        self.files
            .iter()
            .enumerate()
            .skip(skip)
            .take(rows)
            .map(|(i, h)| {
                let sel = i == self.file;
                let n = self.notes.iter().filter(|n| n.path == h.path()).count();
                let mark = if n > 0 {
                    Span::styled("● ", Style::default().fg(theme::warn()))
                } else {
                    Span::styled("· ", theme::muted())
                };
                // How the file answered, in the search's words: `N`, `L12`, or `N,L12`. The list
                // interprets nothing — it cannot know whether a match is any good.
                let tail = h
                    .matched()
                    .label()
                    .map(|t| format!(" {t}"))
                    .unwrap_or_default();
                let name_w = width.saturating_sub(4 + tail.chars().count());
                let name = shorten(h.path(), name_w);
                let style = if sel {
                    theme::bold().fg(theme::ACCENT)
                } else {
                    Style::default()
                };
                let mut spans = vec![
                    Span::styled(if sel { "▌" } else { " " }, theme::accent()),
                    mark,
                    Span::styled(format!("{name:<name_w$}"), style),
                ];
                if !tail.is_empty() {
                    spans.push(Span::styled(tail, theme::muted()));
                }
                truncate(Line::from(spans), width)
            })
            .collect()
    }

    /// The right column while no file is open: the query's own state, so the pane is never blank
    /// for a reason the user cannot read.
    fn list_rows(&self, width: usize) -> Vec<Line<'static>> {
        let mut out = Vec::new();
        if self.files.is_empty() {
            let msg = match &self.declined {
                Some(why) => format!("  {why}"),
                None if self.query().is_empty() => "  type to search the workspace".to_string(),
                None => format!("  no file matches {:?}", self.query()),
            };
            out.push(Line::styled(msg, theme::muted()));
        } else {
            out.push(Line::styled("  tab the next result", theme::muted()));
        }
        pad_lines(out, width)
    }

    /// The open file's lines, with any note under the line it annotates.
    /// The preview: the matched lines in context, followed by a note saying how much of the file is
    /// not shown. Without that the pane reads as the whole file, and a user scrolling finds nothing.
    fn content_rows(&self, view: &FileView, width: usize) -> Vec<Line<'static>> {
        if let Some(why) = view.note {
            return pad_lines(
                vec![Line::styled(
                    format!("  {why} — you can still annotate this file with c"),
                    theme::muted(),
                )],
                width,
            );
        }
        let num_w = view
            .rows
            .last()
            .map_or(1, |r| (r + 1).to_string().len())
            .max(2);
        let term = self.term();
        let rows: Vec<Line<'static>> = self
            .rows_with_notes(view)
            .into_iter()
            .skip(self.scroll)
            .enumerate()
            .map(|(shown, row)| {
                self.row_line(view, row, shown + self.scroll, num_w, term.as_ref(), width)
            })
            .collect();
        rows
    }

    /// Display rows: each content row, with a note row under the line it annotates.
    fn rows_with_notes(&self, view: &FileView) -> Vec<Row> {
        let path = self.selected_path().unwrap_or("");
        // A note about the whole file sits first, above the lines it cannot point into.
        let head: Vec<Row> = self
            .notes
            .iter()
            .enumerate()
            .filter(|(_, n)| n.path == path && n.line == 0)
            .map(|(i, _)| Row::Note(i))
            .collect();
        if !head.is_empty() {
            return head;
        }
        view.rows
            .iter()
            .flat_map(|line| {
                let note = self
                    .notes
                    .iter()
                    .position(|n| n.path == path && n.line == *line + 1)
                    .map(Row::Note);
                std::iter::once(Row::Line(line + 1)).chain(note)
            })
            .collect()
    }

    fn row_line(
        &self,
        view: &FileView,
        row: Row,
        index: usize,
        num_w: usize,
        term: Option<&lumo_tools::Match>,
        width: usize,
    ) -> Line<'static> {
        let marker = Span::styled(
            if index == self.cursor { "▌" } else { " " },
            Style::default().fg(theme::ACCENT),
        );
        let inner = match row {
            Row::Note(i) => {
                let n = &self.notes[i];
                let mut spans = vec![Span::styled(
                    format!(" {:>num_w$} ", "›"),
                    Style::default().fg(theme::warn()),
                )];
                // The span shows whenever it covers more than one line: someone who pressed `v` three
                // times should see the note grew, not find out only from what gets sent.
                let span = if n.line_to > n.line {
                    format!(" {}-{}", n.line, n.line_to)
                } else {
                    String::new()
                };
                if let Some(l) = n.note.lines().next() {
                    spans.push(Span::styled(
                        format!("▶ {l}{span}"),
                        Style::default().fg(theme::warn()),
                    ));
                }
                return truncate(Line::from(spans), width);
            }
            Row::Line(one) => {
                let i = one - 1;
                let text = view.lines.get(i).map(String::as_str).unwrap_or("");
                let mut spans = vec![Span::styled(
                    format!("{:>num_w$} ", one),
                    theme::muted().add_modifier(Modifier::ITALIC),
                )];
                // A content line: the term's own field decides whether it lights at all.
                spans.extend(mark(text, term, lumo_tools::FIELD_CONTENT));
                spans
            }
        };
        truncate(
            Line::from(std::iter::once(marker).chain(inner).collect::<Vec<_>>()),
            width,
        )
    }

    fn footer(&self, width: usize) -> (Line<'static>, Option<usize>) {
        if let Some((text, _)) = &self.input {
            let prompt = "note › ";
            let line = Line::from(vec![
                Span::styled(prompt, theme::bold().fg(theme::warn())),
                Span::raw(text.clone()),
            ]);
            let col = (prompt.chars().count()
                + text.chars().map(|c| c.width().unwrap_or(0)).sum::<usize>())
            .min(width.saturating_sub(1));
            return (truncate(line, width), Some(col));
        }
        if self.mode == Mode::Query {
            // A different footer, not merely a hint: in this mode the keys mean something else, and
            // saying so is what tells the user their `q` will not close anything.
            let prompt = "query › ";
            let text = format!("{prompt}{}", self.query);
            let col = text.chars().map(|c| c.width().unwrap_or(0)).sum::<usize>();
            let hint = "enter run · esc browse";
            // The caret sits after the text; the hint is dropped if the row cannot hold both.
            let room = width.saturating_sub(col + 3);
            let mut spans = vec![
                Span::styled(prompt, theme::bold().fg(theme::ACCENT)),
                Span::raw(self.query.clone()),
                Span::styled("▌", Style::default().fg(theme::ACCENT)),
            ];
            if room >= hint.chars().count() {
                spans.push(Span::styled(format!("  {hint}"), theme::muted()));
            }
            return (truncate(Line::from(spans), width), Some(col));
        }
        let line = match &self.confirm {
            Some(Confirm::Finish) => Line::styled(
                format!(
                    "Send {} to the model? y send · n discard · esc keep searching",
                    match self.notes.len() {
                        1 => "1 note".to_string(),
                        n => format!("{n} notes"),
                    }
                ),
                Style::default().fg(theme::warn()),
            ),
            None => match &self.flash {
                Some(m) => Line::styled(m.clone(), Style::default().fg(theme::ok())),
                None => Line::styled(
                    "j/k line · n/p match · f full file · tab file · c/enter note · ⌫ erase · / query · q done",
                    theme::muted(),
                ),
            },
        };
        (truncate(line, width), None)
    }

    fn row_count(&self) -> usize {
        if self.mode == Mode::Query {
            return 1;
        }
        match &self.open {
            Some(view) if view.note.is_none() => self.rows_with_notes(view).len(),
            _ => 1,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Row {
    /// A 1-based line number of the open file.
    Line(usize),
    /// An index into `notes`.
    Note(usize),
}

/// One line of the open file, its matched words marked.
///
/// The decision lives in `lumo_tools::highlight_match`, so a word lights here exactly when it put
/// this file in the result list — including the case a caller cannot get right alone: a term scoped
/// to another field (`file:x` over a line of code) lights nothing rather than something plausible.
fn mark(text: &str, term: Option<&lumo_tools::Match>, field: &str) -> Vec<Span<'static>> {
    let Some(matched) = term else {
        return vec![Span::raw(text.to_string())];
    };
    let hits = lumo_tools::highlight_match(matched, text, &[field]);
    if hits.is_empty() {
        return vec![Span::raw(text.to_string())];
    }
    let marked = Style::default()
        .fg(theme::accent_soft())
        .add_modifier(Modifier::BOLD);
    let mut out = Vec::with_capacity(hits.len() * 2);
    let mut from = 0;
    for hit in hits {
        // Offsets are byte positions in `text`, always on a character boundary.
        if hit.start > from {
            out.push(Span::raw(text[from..hit.start].to_string()));
        }
        out.push(Span::styled(text[hit.start..hit.end].to_string(), marked));
        from = hit.end;
    }
    if from < text.len() {
        out.push(Span::raw(text[from..].to_string()));
    }
    out
}

/// Every styled span of the frame, as `(text, is_bold, foreground)`.
///
/// Colour is here because weight alone cannot tell a highlighted match from a filename the UI draws
/// bold as its job. Without it a spec asking "was this painted as a match?" falls back on where the
/// text sits — and the pane's title *is* the file's path, so location reads a header as content.
#[cfg(test)]
pub fn marked_spans(
    search: &mut Search,
    width: usize,
    height: usize,
) -> Vec<(String, bool, ratatui::style::Color)> {
    let mut out = Vec::new();
    for line in search.render(width, height).0.iter() {
        for span in &line.spans {
            if span.content.trim().is_empty() {
                continue;
            }
            out.push((
                span.content.to_string(),
                span.style.add_modifier.contains(Modifier::BOLD),
                span.style.fg.unwrap_or(ratatui::style::Color::Reset),
            ));
        }
    }
    out
}

/// Which words on the screen are drawn bold, for specs that only care about weight.
#[cfg(test)]
pub fn marked(search: &mut Search, width: usize, height: usize) -> Vec<(String, bool)> {
    marked_spans(search, width, height)
        .into_iter()
        .map(|(text, bold, _)| (text, bold))
        .collect()
}

/// The screen as plain text, for the spec's "is it on screen" checks.
#[cfg(test)]
pub fn render_text(search: &mut Search, width: usize, height: usize) -> Vec<String> {
    search
        .render(width, height)
        .0
        .iter()
        .map(crate::text::plain)
        .collect()
}

fn pad(mut line: Line<'static>, width: usize) -> Line<'static> {
    let w = line_width(&line);
    if w < width {
        line.spans
            .push(Span::styled(" ".repeat(width - w), theme::muted()));
    }
    line
}

fn pad_lines(lines: Vec<Line<'static>>, width: usize) -> Vec<Line<'static>> {
    lines.into_iter().map(|l| pad(l, width)).collect()
}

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
    use crossterm::event::KeyEvent;

    fn key(c: KeyCode) -> KeyEvent {
        KeyEvent::from(c)
    }

    fn ctrl(c: KeyCode) -> KeyEvent {
        KeyEvent::new(c, crossterm::event::KeyModifiers::CONTROL)
    }

    /// A workspace with a file whose match sits where a window has to be cut around it.
    fn workspace() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        // Gitignore rules only apply inside a repository, which is how the scope reads a workspace.
        std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(root)
            .status()
            .unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("vendor")).unwrap();
        std::fs::write(root.join(".gitignore"), "vendor/\n").unwrap();
        let body: String = (1..=200)
            .map(|i| {
                if i == 120 {
                    "fn anchor() {}\n".to_string()
                } else {
                    format!("line {i}\n")
                }
            })
            .collect();
        std::fs::write(root.join("src/app.rs"), &body).unwrap();
        std::fs::write(root.join("src/apply.rs"), "fn apply() {}\n").unwrap();
        std::fs::create_dir_all(root.join("vendor")).unwrap();
        std::fs::write(root.join("vendor/app.rs"), "fn vendored() {}\n").unwrap();
        std::fs::write(root.join("logo.png"), [0u8, 1, 2, 3]).unwrap();
        dir
    }

    /// Opened with `query` already run, which is what a user sees after typing it and pressing
    /// Enter.
    /// As `/search <query>` opens it: the query given, its results already up.
    fn open(query: &str) -> (tempfile::TempDir, Search) {
        let dir = workspace();
        let s = Search::new(dir.path().to_path_buf(), query.to_string());
        (dir, s)
    }

    /// Opened mid-typing, with nothing run yet — as if the user had just hit `/search`.
    fn typing(query: &str) -> (tempfile::TempDir, Search) {
        let dir = workspace();
        let mut s = Search::new(dir.path().to_path_buf(), String::new());
        s.edit();
        s.query = query.to_string();
        s.files = Vec::new();
        (dir, s)
    }

    fn screen(s: &mut Search) -> Vec<String> {
        s.render(120, 30).0.iter().map(plain).collect()
    }

    #[test]
    fn it_lists_the_files_the_query_matches_and_says_how_many() {
        let (_keep, mut s) = open("app");
        let rows = screen(&mut s);
        assert!(rows[0].contains("Search"), "{rows:?}");
        assert!(rows[0].contains("2 files"), "{rows:?}");
        assert!(rows.iter().any(|l| l.contains("src/app.rs")), "{rows:?}");
        // Ignored by git, so never offered.
        assert!(
            !rows.iter().any(|l| l.contains("vendor/app.rs")),
            "{rows:?}"
        );
    }

    #[test]
    fn typing_edits_the_query_and_enter_runs_it() {
        let (_keep, mut s) = typing("");
        assert!(s.files.is_empty(), "nothing is walked before Enter");
        for c in "appl".chars() {
            s.on_key(key(KeyCode::Char(c)));
        }
        assert_eq!(s.query, "appl");
        assert!(
            s.files.is_empty(),
            "typing alone does not walk the workspace"
        );
        s.on_key(key(KeyCode::Enter));
        assert_eq!(
            s.files.iter().map(|h| h.path()).collect::<Vec<_>>(),
            vec!["src/apply.rs"]
        );
        // Back to the query line, edit it, run again.
        s.on_key(key(KeyCode::Char('/')));
        s.on_key(key(KeyCode::Backspace));
        assert_eq!(s.query, "app");
        s.on_key(key(KeyCode::Enter));
        assert_eq!(s.files.len(), 2);
    }

    #[test]
    fn a_query_the_scope_cannot_answer_says_so_rather_than_showing_nothing() {
        let (_keep, mut s) = open("one two");
        let rows = screen(&mut s);
        assert!(
            rows.iter().any(|l| l.contains("single search term")),
            "the decline reason should be readable: {rows:?}"
        );
        assert!(s.files.is_empty());
    }

    #[test]
    fn the_selection_is_previewed_at_the_line_that_answered() {
        let (_keep, mut s) = open("anchor");
        s.select(0);
        let rows = screen(&mut s);
        assert!(rows.iter().any(|l| l.contains("fn anchor")), "{rows:?}");
        // Two lines either side, and not the whole file.
        assert!(rows.iter().any(|l| l.contains("line 118")), "{rows:?}");
        assert!(rows.iter().any(|l| l.contains("line 122")), "{rows:?}");
        assert!(!rows.iter().any(|l| l.contains("line 199")), "{rows:?}");
    }

    #[test]
    fn a_binary_file_says_display_is_not_implemented_yet() {
        let (_keep, mut s) = open("png");
        let rows = screen(&mut s);
        assert!(
            rows.iter()
                .any(|l| l.contains("display is not implemented yet")),
            "{rows:?}"
        );
    }

    #[test]
    fn c_notes_the_line_under_the_cursor_and_enter_keeps_the_overlay_open() {
        let (_keep, mut s) = open("anchor");
        s.cursor = s
            .rows_with_notes(s.open.as_ref().unwrap())
            .iter()
            .position(|r| *r == Row::Line(120))
            .unwrap();
        s.on_key(key(KeyCode::Char('c')));
        for c in "rename this".chars() {
            s.on_key(key(KeyCode::Char(c)));
        }
        s.on_key(key(KeyCode::Enter));
        assert_eq!(s.notes.len(), 1);
        assert!(s.open.is_some(), "the overlay stays open after committing");
        let rows = screen(&mut s);
        assert!(rows[0].contains("1 note"), "{rows:?}");
        assert!(rows.iter().any(|l| l.contains("rename this")), "{rows:?}");
    }

    /// A note about a passage, not a line. The locator is what an agent follows when the snippet was
    /// cut, so `path:120` sending it to one line of a five-line passage is the bug this guards.
    #[test]
    fn v_widens_the_anchor_so_the_locator_names_the_passage() {
        let (_keep, mut s) = open("anchor");
        s.cursor = s
            .rows_with_notes(s.open.as_ref().unwrap())
            .iter()
            .position(|r| *r == Row::Line(120))
            .unwrap();
        s.on_key(key(KeyCode::Char('c')));
        for c in "these four".chars() {
            s.on_key(key(KeyCode::Char(c)));
        }
        s.on_key(key(KeyCode::Enter));
        assert_eq!(s.notes.len(), 1);
        // Now widen it. `v` walks down from the line the note anchors to, so the cursor has to be on
        // that note or the line it annotates for the keystroke to mean anything.
        s.cursor = s
            .rows_with_notes(s.open.as_ref().unwrap())
            .iter()
            .position(|r| matches!(r, Row::Line(120)))
            .unwrap();
        for _ in 0..3 {
            s.on_key(key(KeyCode::Char('v')));
        }
        assert_eq!(
            s.anchors(),
            vec!["src/app.rs:120-123".to_string()],
            "the anchor should span the lines the cursor covered"
        );
        assert!(
            s.feedback().contains("src/app.rs:120-123"),
            "the message should carry the range: {:?}",
            s.feedback()
        );
    }

    /// Without `v` the locator stays a single line: a range invented for every note would point the
    /// agent at lines nobody was pointing at.
    #[test]
    fn a_note_about_one_line_is_located_by_one_line() {
        let (_keep, mut s) = open("anchor");
        s.cursor = s
            .rows_with_notes(s.open.as_ref().unwrap())
            .iter()
            .position(|r| *r == Row::Line(120))
            .unwrap();
        s.on_key(key(KeyCode::Char('c')));
        for c in "just this".chars() {
            s.on_key(key(KeyCode::Char(c)));
        }
        s.on_key(key(KeyCode::Enter));
        assert_eq!(s.anchors(), vec!["src/app.rs:120".to_string()]);
        assert!(s.feedback().contains("src/app.rs:120\n"));
    }

    /// The widened span has to be visible on the row, not only in what `q` eventually sends: a user
    /// cannot tell "this note covers four lines" from a note that covers one otherwise.
    #[test]
    fn a_widened_note_shows_its_span_on_the_row() {
        let (_keep, mut s) = open("anchor");
        s.cursor = s
            .rows_with_notes(s.open.as_ref().unwrap())
            .iter()
            .position(|r| *r == Row::Line(120))
            .unwrap();
        s.on_key(key(KeyCode::Char('c')));
        for c in "these four".chars() {
            s.on_key(key(KeyCode::Char(c)));
        }
        s.on_key(key(KeyCode::Enter));
        for _ in 0..3 {
            s.on_key(key(KeyCode::Char('v')));
        }
        let rows = screen(&mut s);
        assert!(
            rows.iter().any(|l| l.contains("these four 120-123")),
            "the row should carry the span: {rows:?}"
        );
    }

    /// The pane truncates a row to its own width, so columns past the cap were never drawable. The
    /// cap exists so a generated file with megabyte-long lines does not make the frame pay for text
    /// nobody can reach; it must not eat the answer, which sits well inside it.
    #[test]
    fn a_preview_row_keeps_only_what_a_pane_could_draw() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(root)
            .status()
            .unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        // The term at the head of a line long enough that most of it is beyond any pane.
        std::fs::write(
            root.join("src/gen.rs"),
            format!("anchor {}\n", "x".repeat(MAX_PREVIEW_COLS * 4)),
        )
        .unwrap();
        let mut s = Search::new(root.to_path_buf(), "anchor".to_string());
        s.on_key(key(KeyCode::Enter));
        let body = s.preview_body().expect("the file previews");
        let row = body.lines().next().unwrap();
        let kept = row.chars().count();
        assert!(
            kept <= MAX_PREVIEW_COLS,
            "the preview kept {kept} columns, over the {MAX_PREVIEW_COLS} cap"
        );
        assert!(
            row.starts_with("anchor"),
            "the answer itself must survive the cap: {row}"
        );
        // And it is still drawn, not silently dropped.
        let screen = screen(&mut s);
        assert!(
            screen.iter().any(|l| l.contains("anchor")),
            "the capped row vanished from the pane: {screen:?}"
        );
    }

    /// The hash is the only part of a note that can tell a live anchor from one a checkout moved, so
    /// it has to be the digest of the bytes the snippet came from — not of the snippet, which the
    /// budget cuts, and not of anything the note itself says.
    #[test]
    fn a_note_carries_the_sha256_of_the_file_it_came_from() {
        use sha2::{Digest, Sha256};
        let (keep, mut s) = open("anchor");
        s.cursor = s
            .rows_with_notes(s.open.as_ref().unwrap())
            .iter()
            .position(|r| *r == Row::Line(120))
            .unwrap();
        s.on_key(key(KeyCode::Char('c')));
        for c in "look here".chars() {
            s.on_key(key(KeyCode::Char(c)));
        }
        s.on_key(key(KeyCode::Enter));
        let raw = std::fs::read(keep.path().join("src/app.rs")).unwrap();
        let want = hex::encode(Sha256::digest(&raw));
        assert_eq!(
            s.hashes(),
            vec![("src/app.rs".to_string(), want.clone())],
            "the note should carry the file's digest"
        );
        assert!(
            s.feedback().contains(&want),
            "the block never carried it: {:?}",
            s.feedback()
        );
    }

    /// A different file is a different digest, and the same file edited is too. Otherwise the hash
    /// identifies nothing and an agent cannot tell a moved anchor from an unchanged one.
    #[test]
    fn the_digest_changes_when_the_file_does() {
        let (keep, mut s) = open("anchor");
        s.cursor = s
            .rows_with_notes(s.open.as_ref().unwrap())
            .iter()
            .position(|r| *r == Row::Line(120))
            .unwrap();
        s.on_key(key(KeyCode::Char('c')));
        s.on_key(key(KeyCode::Char('x')));
        s.on_key(key(KeyCode::Enter));
        let before = s.hashes().first().map(|(_, h)| h.clone()).unwrap();
        std::fs::write(
            keep.path().join("src/app.rs"),
            "fn anchor() {}\n// edited\n",
        )
        .unwrap();
        // Re-read the file before the second note: the overlay holds the bytes it loaded, and a note
        // taken from that buffer would hash what was on screen rather than what is on disk now.
        s.reload();
        s.cursor = s
            .rows_with_notes(s.open.as_ref().unwrap())
            .iter()
            .position(|r| matches!(r, Row::Line(_)))
            .unwrap();
        // A second note, taken after the edit.
        s.on_key(key(KeyCode::Char('c')));
        s.on_key(key(KeyCode::Char('y')));
        s.on_key(key(KeyCode::Enter));
        let after = s.hashes().last().map(|(_, h)| h.clone()).unwrap();
        assert!(!before.is_empty() && !after.is_empty());
        assert_ne!(before, after, "an edited file must not hash the same");
    }

    #[test]
    fn empty_text_never_becomes_a_note() {
        let (_keep, mut s) = open("anchor");
        s.cursor = s
            .rows_with_notes(s.open.as_ref().unwrap())
            .iter()
            .position(|r| *r == Row::Line(120))
            .unwrap();
        s.on_key(key(KeyCode::Char('c')));
        s.on_key(key(KeyCode::Enter));
        assert!(s.notes.is_empty());
    }

    #[test]
    fn editing_a_note_down_to_nothing_removes_it() {
        let (_keep, mut s) = open("anchor");
        s.cursor = s
            .rows_with_notes(s.open.as_ref().unwrap())
            .iter()
            .position(|r| *r == Row::Line(120))
            .unwrap();
        s.on_key(key(KeyCode::Char('c')));
        for c in "first draft".chars() {
            s.on_key(key(KeyCode::Char(c)));
        }
        s.on_key(key(KeyCode::Enter));
        assert_eq!(s.notes.len(), 1);
        // Same line, so `c` reopens it for editing.
        s.on_key(key(KeyCode::Char('c')));
        for _ in 0.."first draft".len() {
            s.on_key(key(KeyCode::Backspace));
        }
        s.on_key(key(KeyCode::Enter));
        assert!(s.notes.is_empty());
    }

    #[test]
    fn a_snippet_survives_the_edges_of_the_window_and_the_budget() {
        let (_keep, s) = open("app");
        let root = s.root.clone();
        // One line, one row: `to - hit` and the separator count both sit at their smallest.
        std::fs::write(root.join("one.rs"), "fn anchor() {}\n").unwrap();
        // Shorter than the window wants.
        std::fs::write(root.join("three.rs"), "a\nfn anchor() {}\nc\n").unwrap();
        // A single line past the budget: the neighbours get nothing and must not underflow.
        std::fs::write(
            root.join("huge.rs"),
            format!("fn anchor {}\n", "x".repeat(SNIPPET_CHARS * 2)),
        )
        .unwrap();
        for (name, line) in [("one.rs", 1), ("three.rs", 2), ("huge.rs", 1)] {
            let got = s.snippet_for(name, line);
            assert!(!got.is_empty(), "{name}:{line} produced no snippet");
            let sent: usize =
                got.iter().map(|l| l.chars().count()).sum::<usize>() + got.len().saturating_sub(1);
            assert!(
                sent <= SNIPPET_CHARS,
                "{name}:{line} sends {sent} over the budget"
            );
        }
        // The whole-file note (line 0) has no line to centre on and must yield nothing rather than
        // panic on `line - 1`.
        assert!(s.snippet_for("one.rs", 0).is_empty());
        // Past the end of the file, likewise.
        assert!(s.snippet_for("three.rs", 99).is_empty());
    }

    #[test]
    fn q_then_y_sends_every_note_as_one_message() {
        let (_keep, mut s) = open("app");
        // One note per file, as review's `Tab` walk allows.
        for note in ["about app", "about apply"] {
            s.on_key(key(KeyCode::Char('c')));
            for c in note.chars() {
                s.on_key(key(KeyCode::Char(c)));
            }
            s.on_key(key(KeyCode::Enter));
            s.on_key(key(KeyCode::Tab));
        }
        assert_eq!(s.notes.len(), 2);
        assert!(matches!(s.on_key(key(KeyCode::Char('q'))), Outcome::Stay));
        match s.on_key(key(KeyCode::Char('y'))) {
            Outcome::Send(msg) => {
                assert!(msg.contains("I searched for \"app\"."), "{msg}");
                assert_eq!(
                    msg.lines().filter(|l| l.starts_with("> ")).count(),
                    2,
                    "{msg}"
                );
                assert!(msg.contains("src/app.rs:"), "{msg}");
                assert!(msg.contains("src/apply.rs:"), "{msg}");
            }
            _ => panic!("y at the confirmation sends"),
        }
    }

    #[test]
    fn n_at_the_confirmation_discards_without_sending() {
        let (_keep, mut s) = open("anchor");
        s.cursor = s
            .rows_with_notes(s.open.as_ref().unwrap())
            .iter()
            .position(|r| *r == Row::Line(120))
            .unwrap();
        s.on_key(key(KeyCode::Char('c')));
        s.on_key(key(KeyCode::Char('x')));
        s.on_key(key(KeyCode::Enter));
        s.on_key(key(KeyCode::Char('q')));
        assert!(matches!(s.on_key(key(KeyCode::Char('n'))), Outcome::Close));
    }

    #[test]
    fn esc_closes_without_sending_when_there_is_nothing_to_send() {
        let (_keep, mut s) = open("app");
        assert!(matches!(s.on_key(key(KeyCode::Esc)), Outcome::Close));
    }

    #[test]
    fn the_picker_moves_on_tab_and_the_arrows_move_the_cursor() {
        let (_keep, mut s) = open("app");
        assert_eq!(s.file, 0);
        s.on_key(key(KeyCode::Tab));
        assert_eq!(s.file, 1, "tab moves the picker");
        // Review's other picker keys do the same, in both directions.
        let n = s.results().len();
        for k in [KeyCode::Right, KeyCode::Char('l'), KeyCode::Char(']')] {
            s.on_key(key(k));
        }
        assert_eq!(s.file, (1 + 3) % n);
        for k in [
            KeyCode::BackTab,
            KeyCode::Left,
            KeyCode::Char('h'),
            KeyCode::Char('['),
        ] {
            s.on_key(key(k));
        }
        assert_eq!(s.file, ((1 + 3) + n - 4) % n, "the picker wraps both ways");
    }

    #[test]
    fn the_cursor_stays_in_the_pane_when_it_moves() {
        let (_keep, mut s) = open("anchor");
        let (file, cursor) = (s.file, s.cursor);
        s.on_key(key(KeyCode::Down));
        s.on_key(key(KeyCode::Char('j')));
        assert_eq!(s.file, file, "the cursor does not change the selection");
        assert_eq!(s.cursor, cursor + 2, "and it moved through the pane");
    }

    #[test]
    fn moving_the_picker_puts_the_cursor_back_at_the_top() {
        // Otherwise a note typed after a jump lands on a line the user was reading elsewhere.
        let (_keep, mut s) = open("anchor");
        let past = s.cursor + 2;
        s.on_key(key(KeyCode::Down));
        s.on_key(key(KeyCode::Down));
        assert_eq!(s.cursor, past);
        s.on_key(key(KeyCode::Tab));
        assert_eq!(s.cursor, s.scroll, "at the top of what the new file shows");
    }

    #[test]
    fn escaping_the_editor_puts_back_the_query_the_results_came_from() {
        let (_keep, mut s) = typing("app");
        s.on_key(key(KeyCode::Enter));
        let before: Vec<String> = s.results().iter().map(|h| h.path().to_string()).collect();
        s.on_key(key(KeyCode::Char('/')));
        for c in "anchor".chars() {
            s.on_key(key(KeyCode::Char(c)));
        }
        s.on_key(key(KeyCode::Esc));
        // The half-written word is abandoned rather than left describing a search that never ran.
        assert_eq!(s.query, "app");
        assert_eq!(s.mode, Mode::Browse);
        // The same files, not merely as many of them: a count could survive the list changing.
        let after: Vec<String> = s.results().iter().map(|h| h.path().to_string()).collect();
        assert_eq!(after, before, "still the results for app");
    }

    #[test]
    fn backspace_erases_one_character_and_opens_the_editor() {
        let (_keep, mut s) = typing("app");
        s.on_key(key(KeyCode::Enter)); // run it, so the overlay is reading results
        let before = s.listed();
        s.on_key(key(KeyCode::Backspace));
        assert_eq!(
            s.query, "ap",
            "the first press erases one character, it does not clear"
        );
        assert_eq!(s.mode, Mode::Query, "and the editor takes over");
        assert_eq!(s.listed(), before, "the results wait for Enter");
    }

    #[test]
    fn enter_annotates_a_result_rather_than_opening_the_editor() {
        // In review Enter commits; in a list that looks like review it must not restart the search.
        let (_keep, mut s) = typing("app");
        s.on_key(key(KeyCode::Enter)); // run it
        s.on_key(key(KeyCode::Down)); // into the file, where a line can be pointed at
        s.on_key(key(KeyCode::Enter));
        assert_eq!(s.mode, Mode::Browse);
        assert!(s.input.is_some(), "it asked for a note instead");
    }

    #[test]
    fn a_query_of_any_word_can_be_written_in_the_editor() {
        // `q`, `c` and `x` act while reading; in the editor they are letters, or a query for
        // "quit" would be impossible to write.
        let (_keep, mut s) = typing("app");
        s.on_key(key(KeyCode::Enter));
        s.on_key(key(KeyCode::Char('/')));
        for c in "quit".chars() {
            assert!(
                matches!(s.on_key(key(KeyCode::Char(c))), Outcome::Stay),
                "{c} acted"
            );
        }
        assert_eq!(s.query, "appquit");
    }

    #[test]
    fn backspace_erases_the_query_and_never_a_result() {
        let (_keep, mut s) = typing("app");
        s.on_key(key(KeyCode::Enter));
        assert_eq!(s.results().len(), 2);
        // Back on the query line, backspace erases characters.
        s.on_key(key(KeyCode::Char('/')));
        s.on_key(key(KeyCode::Backspace));
        assert_eq!(s.query, "ap");
        assert_eq!(
            s.results().len(),
            2,
            "the list is untouched until Enter runs again"
        );
    }

    #[test]
    fn the_picker_keys_do_not_type_into_the_query() {
        let (_keep, mut s) = open("app");
        for k in [KeyCode::Tab, KeyCode::Right, KeyCode::Char('l')] {
            s.on_key(key(k));
        }
        assert_eq!(s.query, "app", "movement must not corrupt the query");
    }

    #[test]
    fn x_removes_the_note_under_the_cursor() {
        let (_keep, mut s) = open("anchor");
        s.cursor = s
            .rows_with_notes(s.open.as_ref().unwrap())
            .iter()
            .position(|r| *r == Row::Line(120))
            .unwrap();
        s.on_key(key(KeyCode::Char('c')));
        s.on_key(key(KeyCode::Char('k')));
        s.on_key(key(KeyCode::Enter));
        assert_eq!(s.notes.len(), 1);
        // The note renders under its line, so step down onto it before removing it.
        let at = s
            .rows_with_notes(s.open.as_ref().unwrap())
            .iter()
            .position(|r| matches!(r, Row::Note(_)))
            .expect("the note is a row of its own");
        s.cursor = at;
        s.on_key(key(KeyCode::Char('x')));
        assert!(s.notes.is_empty());
    }

    #[test]
    fn the_windows_around_two_close_matches_do_not_repeat_lines() {
        let dir = tempfile::tempdir().unwrap();
        let body: String = (1..=100)
            .map(|i| {
                if (40..=45).contains(&i) {
                    "hit\n".into()
                } else {
                    format!("l{i}\n")
                }
            })
            .collect();
        std::fs::write(dir.path().join("a.rs"), &body).unwrap();
        let view = FileView::load(dir.path(), "a.rs", &[40, 41], false);
        let mut sorted = view.rows.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(view.rows, sorted, "rows ascend and none repeat");
        // Matches on lines 40 and 41 (0-based 39 and 40) share one window: 37..=42, six rows, with
        // no line twice. The second match extends the run rather than being skipped as a duplicate.
        assert_eq!(view.rows, (37..=42).collect::<Vec<_>>());
    }

    #[test]
    fn an_empty_query_is_asked_for_rather_than_assumed() {
        let (_keep, mut s) = open("");
        assert!(
            s.files.is_empty(),
            "an empty query is declined, not the whole tree"
        );
        let rows = screen(&mut s);
        assert!(
            rows.iter().any(|l| l.contains("nothing to search")),
            "{rows:?}"
        );
    }

    #[test]
    fn ctrl_f_opens_the_query_the_slash_opens() {
        let (_keep, mut s) = typing("app");
        s.on_key(key(KeyCode::Enter));
        s.on_key(ctrl(KeyCode::Char('f')));
        assert_eq!(s.mode, Mode::Query);
        assert_eq!(s.query, "app", "it opens the editor, it does not clear it");
    }

    #[test]
    fn ctrl_f_is_inert_while_the_query_has_the_keyboard() {
        // Otherwise `ctrl+f` typed into a query would bounce the user out of the editor.
        let (_keep, mut s) = typing("app");
        s.on_key(key(KeyCode::Enter));
        s.on_key(key(KeyCode::Char('/')));
        s.on_key(ctrl(KeyCode::Char('f')));
        assert_eq!(s.mode, Mode::Query);
        assert_eq!(s.query, "app");
    }

    #[test]
    fn ctrl_f_does_not_leave_a_note_prompt() {
        // The note prompt swallows every key, so `ctrl+f` there is an ordinary character.
        let (_keep, mut s) = typing("app");
        s.on_key(key(KeyCode::Enter));
        s.on_key(key(KeyCode::Down));
        s.on_key(key(KeyCode::Enter));
        assert!(s.input.is_some(), "the note prompt is open");
        s.on_key(ctrl(KeyCode::Char('f')));
        assert!(s.input.is_some(), "it is still open");
        assert_eq!(s.mode, Mode::Browse, "it did not reach the query editor");
    }

    #[test]
    fn enter_on_the_first_line_annotates_it() {
        // Cursor 0 is the file's first line; there is no picker row beneath it to step over. An
        // earlier model assumed one and made Enter advance instead of annotating.
        let (_keep, mut s) = typing("app");
        s.on_key(key(KeyCode::Enter)); // run it; the cursor rests on row 0
        assert_eq!(s.cursor, 0);
        s.on_key(key(KeyCode::Enter));
        assert!(s.input.is_some(), "it asked for a note about that line");
        assert_eq!(s.cursor, 0, "and left the cursor where it was");
    }

    #[test]
    fn a_row_carries_the_search_s_own_word() {
        // The list draws what the search said, uninterpreted. Here the term sits on line 120 of the
        // fixture, so the row reads `L120` — the line the preview opens at.
        let (_keep, mut s) = typing("anchor");
        s.on_key(key(KeyCode::Enter));
        let rows = screen(&mut s);
        assert!(
            rows.iter()
                .any(|r| r.contains("src/app.rs") && r.contains("L120")),
            "{rows:?}"
        );
    }
}
