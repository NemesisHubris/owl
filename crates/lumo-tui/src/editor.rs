//! Multi-line prompt editor with history.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthChar;

#[derive(Default)]
pub struct Editor {
    text: String,
    /// Byte offset of the cursor.
    cursor: usize,
    history: Vec<String>,
    hist: Option<usize>,
    draft: String,
    /// A mouse selection: where it started and where it ends now, as byte offsets.
    selection: Option<(usize, usize)>,
}

impl Editor {
    /// The line-editing keys every text field shares; false if `k` isn't one. Word moves come
    /// as alt (option) + arrows, or as the ESC-b / ESC-f terminals send for them; cmd (which
    /// the keyboard protocol reports as super) + arrows go to the start or end, as on a Mac.
    pub fn edit_key(&mut self, k: &KeyEvent) -> bool {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        let cmd = k.modifiers.contains(KeyModifiers::SUPER);
        match k.code {
            KeyCode::Backspace if cmd => self.kill_to_start(),
            KeyCode::Backspace if alt || ctrl => self.delete_word(),
            KeyCode::Backspace => self.backspace(),
            KeyCode::Delete => self.delete(),
            KeyCode::Left if cmd => self.home(),
            KeyCode::Right if cmd => self.end(),
            KeyCode::Left if alt || ctrl => self.word_left(),
            KeyCode::Right if alt || ctrl => self.word_right(),
            KeyCode::Char('b') if alt => self.word_left(),
            KeyCode::Char('f') if alt => self.word_right(),
            KeyCode::Left => self.left(),
            KeyCode::Right => self.right(),
            KeyCode::Home => self.home(),
            KeyCode::End => self.end(),
            KeyCode::Char('a') if ctrl => self.home(),
            KeyCode::Char('e') if ctrl => self.end(),
            KeyCode::Char('u') if ctrl => self.kill_to_start(),
            KeyCode::Char('k') if ctrl => self.kill_to_end(),
            KeyCode::Char('w') if ctrl => self.delete_word(),
            KeyCode::Char(c) if !ctrl && !cmd => self.insert(c),
            _ => return false,
        }
        true
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// The prompts sent so far, oldest first.
    pub fn history(&self) -> &[String] {
        &self.history
    }

    /// Select from byte `anchor` to byte `head`, as a drag does.
    pub fn select(&mut self, anchor: usize, head: usize) {
        let fit = |b: usize| {
            let mut b = b.min(self.text.len());
            while !self.text.is_char_boundary(b) {
                b -= 1;
            }
            b
        };
        self.selection = Some((fit(anchor), fit(head)));
    }

    /// Where the selection started, while there is one.
    pub fn anchor(&self) -> Option<usize> {
        self.selection.map(|(a, _)| a)
    }

    pub fn clear_selection(&mut self) {
        self.selection = None;
    }

    /// End the selection, returning the bytes it covers in order, if any.
    pub fn take_selection(&mut self) -> Option<(usize, usize)> {
        let (a, b) = self.selection.take()?;
        (a != b).then(|| (a.min(b), a.max(b)))
    }

    /// The selected text, as typed: real line breaks, not the rows it wraps over.
    pub fn selected(&self) -> Option<&str> {
        let (a, b) = self.selection?;
        let (a, b) = (a.min(b), a.max(b));
        (a < b).then(|| &self.text[a..b])
    }

    /// Put the cursor at byte `at`, as a click does.
    pub fn move_to(&mut self, at: usize) {
        let mut at = at.min(self.text.len());
        while !self.text.is_char_boundary(at) {
            at -= 1;
        }
        self.cursor = at;
    }

    /// The byte offset at `(row, col)` of [`render`](Self::render)'s rows, for a click: the
    /// character under it (or after it, past its middle), the row's end past the text, and the
    /// text's end below it.
    pub fn offset_at(&self, width: usize, prompt_width: usize, row: usize, col: usize) -> usize {
        let avail = width.saturating_sub(prompt_width + 1).max(4);
        let (mut r, mut w) = (0, 0);
        for (byte, c) in self.text.char_indices() {
            if c == '\n' {
                if r == row {
                    return byte;
                }
                r += 1;
                w = 0;
                continue;
            }
            let cw = c.width().unwrap_or(0);
            if w + cw > avail {
                if r == row {
                    return byte;
                }
                r += 1;
                w = 0;
            }
            if r == row && col < prompt_width + w + cw.div_ceil(2) {
                return byte;
            }
            w += cw;
        }
        self.text.len()
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// Replace a byte range and put the cursor after the replacement.
    pub fn replace(&mut self, range: (usize, usize), with: &str) {
        self.text.replace_range(range.0..range.1, with);
        self.cursor = range.0 + with.len();
        self.hist = None;
    }

    pub fn set(&mut self, text: &str) {
        self.text = text.to_string();
        self.cursor = self.text.len();
        self.hist = None;
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
        self.hist = None;
    }

    /// Take the text, recording it in history.
    pub fn take(&mut self) -> String {
        let t = std::mem::take(&mut self.text);
        self.cursor = 0;
        self.hist = None;
        self.record(t.clone());
        t
    }

    /// Clear the text, recording it in history along with the draft set aside while browsing
    /// it, so ↑ brings back whatever was typed.
    pub fn discard(&mut self) {
        if let Some(i) = self.hist {
            let draft = std::mem::take(&mut self.draft);
            self.record(draft);
            // An entry recalled unchanged is in the history already.
            if self.history.get(i) == Some(&self.text) {
                self.text.clear();
            }
        }
        self.take();
    }

    fn record(&mut self, t: String) {
        if !t.trim().is_empty() && self.history.last() != Some(&t) {
            self.history.push(t);
        }
    }

    pub fn insert_str(&mut self, s: &str) {
        let s = s.replace("\r\n", "\n").replace('\r', "\n");
        self.text.insert_str(self.cursor, &s);
        self.cursor += s.len();
    }

    pub fn insert(&mut self, c: char) {
        self.text.insert(self.cursor, c);
        self.cursor += c.len_utf8();
    }

    fn prev_boundary(&self) -> Option<usize> {
        self.text[..self.cursor]
            .char_indices()
            .next_back()
            .map(|(i, _)| i)
    }

    fn next_boundary(&self) -> Option<usize> {
        self.text[self.cursor..]
            .chars()
            .next()
            .map(|c| self.cursor + c.len_utf8())
    }

    pub fn backspace(&mut self) {
        if let Some(p) = self.prev_boundary() {
            self.text.replace_range(p..self.cursor, "");
            self.cursor = p;
        }
    }

    /// Remove a byte range and put the cursor at its start. Unlike `replace`, an entry recalled
    /// from history stays recalled, as with `backspace`, so ↓ still brings back the draft.
    pub fn remove(&mut self, range: (usize, usize)) {
        self.text.replace_range(range.0..range.1, "");
        self.cursor = range.0;
    }

    pub fn delete(&mut self) {
        if let Some(n) = self.next_boundary() {
            self.text.replace_range(self.cursor..n, "");
        }
    }

    pub fn left(&mut self) {
        if let Some(p) = self.prev_boundary() {
            self.cursor = p;
        }
    }

    pub fn right(&mut self) {
        if let Some(n) = self.next_boundary() {
            self.cursor = n;
        }
    }

    fn line_start(&self) -> usize {
        self.text[..self.cursor].rfind('\n').map_or(0, |i| i + 1)
    }

    fn line_end(&self) -> usize {
        self.text[self.cursor..]
            .find('\n')
            .map_or(self.text.len(), |i| self.cursor + i)
    }

    pub fn home(&mut self) {
        self.cursor = self.line_start();
    }

    pub fn end(&mut self) {
        self.cursor = self.line_end();
    }

    pub fn kill_to_start(&mut self) {
        let s = self.line_start();
        self.text.replace_range(s..self.cursor, "");
        self.cursor = s;
    }

    pub fn kill_to_end(&mut self) {
        let e = self.line_end();
        self.text.replace_range(self.cursor..e, "");
    }

    pub fn delete_word(&mut self) {
        let sep = |c: char| c.is_whitespace() || "/.,:;()[]{}\"'".contains(c);
        // As on a Mac: spaces, then punctuation right before the caret, then the word before it —
        // so `cd src/` loses `src/` rather than nothing.
        let before = self.text[..self.cursor].trim_end_matches(char::is_whitespace);
        let before = before.trim_end_matches(|c: char| sep(c) && !c.is_whitespace());
        // The punctuation can sit right after a space (`Hello, world,`): that space goes with it,
        // otherwise the next press finds the caret on a boundary and deletes nothing.
        let before = before.trim_end_matches(char::is_whitespace);
        let start = before.trim_end_matches(|c: char| !sep(c)).len();
        self.text.replace_range(start..self.cursor, "");
        self.cursor = start;
    }

    pub fn word_left(&mut self) {
        let before = &self.text[..self.cursor];
        let trimmed = before.trim_end();
        // Not `rfind(..) + 1`: a space such as U+3000 or U+00A0 is more than one byte.
        self.cursor = trimmed.trim_end_matches(|c: char| !c.is_whitespace()).len();
    }

    pub fn word_right(&mut self) {
        let after = &self.text[self.cursor..];
        let skip_ws = after.len() - after.trim_start().len();
        let rest = &after[skip_ws..];
        let word = rest.find(char::is_whitespace).unwrap_or(rest.len());
        self.cursor += skip_ws + word;
    }

    fn column(&self) -> usize {
        self.text[self.line_start()..self.cursor].chars().count()
    }

    fn move_to_column_in_line(&mut self, start: usize, col: usize) {
        let line = &self.text[start..];
        let end = line.find('\n').unwrap_or(line.len());
        let off = line[..end].char_indices().nth(col).map_or(end, |(i, _)| i);
        self.cursor = start + off;
    }

    /// Returns false if already on the first line (caller may recall history).
    pub fn up(&mut self) -> bool {
        let start = self.line_start();
        if start == 0 {
            return false;
        }
        let col = self.column();
        let prev_start = self.text[..start - 1].rfind('\n').map_or(0, |i| i + 1);
        self.move_to_column_in_line(prev_start, col);
        true
    }

    pub fn down(&mut self) -> bool {
        let end = self.line_end();
        if end == self.text.len() {
            return false;
        }
        let col = self.column();
        self.move_to_column_in_line(end + 1, col);
        true
    }

    /// Like [`up`](Self::up), over [`render`](Self::render)'s rows, so a wrapped line isn't left
    /// for history in one press.
    pub fn up_row(&mut self, width: usize, prompt_width: usize) -> bool {
        self.step_row(width, prompt_width, false)
    }

    /// Like [`down`](Self::down), over [`render`](Self::render)'s rows.
    pub fn down_row(&mut self, width: usize, prompt_width: usize) -> bool {
        self.step_row(width, prompt_width, true)
    }

    fn step_row(&mut self, width: usize, prompt_width: usize, down: bool) -> bool {
        let layout = |e: &Self| e.render(width, Span::raw(" ".repeat(prompt_width)), "");
        let (rows, (row, col)) = layout(self);
        let target = match (down, row) {
            (false, 0) => return false,
            (false, r) => r - 1,
            (true, r) if r + 1 >= rows.len() => return false,
            (true, r) => r + 1,
        };
        self.cursor = self.offset_at(width, prompt_width, target, col);
        // Past the end of a full row, offset_at gives the next row's first character.
        if layout(self).1.0 > target {
            self.left();
        }
        true
    }

    pub fn history_prev(&mut self) {
        if self.history.is_empty() {
            return;
        }
        let i = match self.hist {
            None => {
                self.draft = self.text.clone();
                self.history.len() - 1
            }
            Some(0) => 0,
            Some(i) => i - 1,
        };
        self.hist = Some(i);
        self.text = self.history[i].clone();
        self.cursor = self.text.len();
    }

    pub fn history_next(&mut self) {
        match self.hist {
            None => {}
            Some(i) if i + 1 >= self.history.len() => {
                self.hist = None;
                self.text = std::mem::take(&mut self.draft);
                self.cursor = self.text.len();
            }
            Some(i) => {
                self.hist = Some(i + 1);
                self.text = self.history[i + 1].clone();
                self.cursor = self.text.len();
            }
        }
    }

    /// Hard-wrapped rows and the cursor (row, column). `prompt` is shown on the first row and
    /// continuation rows are indented to match.
    pub fn render(
        &self,
        width: usize,
        prompt: Span<'static>,
        placeholder: &str,
    ) -> (Vec<Line<'static>>, (usize, usize)) {
        let pw = prompt
            .content
            .chars()
            .map(|c| c.width().unwrap_or(0))
            .sum::<usize>();
        let avail = width.saturating_sub(pw + 1).max(4);
        let indent = " ".repeat(pw);
        let mut rows: Vec<Line<'static>> = Vec::new();
        let mut cursor = (0, pw);

        if self.text.is_empty() {
            rows.push(Line::from(vec![
                prompt,
                Span::styled(placeholder.to_string(), crate::theme::muted()),
            ]));
            return (rows, cursor);
        }

        let mut row = String::new();
        let mut w = 0;
        let mut byte = 0;
        let mut first = true;
        let selected = self.selection.map(|(a, b)| (a.min(b), a.max(b)));
        let picked = Style::default().add_modifier(Modifier::REVERSED);
        // The row's text so far: finished spans, and the run being built with whether it's
        // selected.
        let mut done: Vec<Span<'static>> = Vec::new();
        let mut on = false;
        let push_row = |rows: &mut Vec<Line<'static>>,
                        done: &mut Vec<Span<'static>>,
                        row: &mut String,
                        on: bool,
                        first: &mut bool| {
            let lead = if *first {
                prompt.clone()
            } else {
                Span::raw(indent.clone())
            };
            let mut spans = vec![lead];
            spans.append(done);
            spans.push(Span::styled(
                std::mem::take(row),
                if on { picked } else { Style::default() },
            ));
            rows.push(Line::from(spans));
            *first = false;
        };
        for c in self.text.chars() {
            let now = selected.is_some_and(|(a, b)| byte >= a && byte < b);
            if now != on && !row.is_empty() {
                done.push(Span::styled(
                    std::mem::take(&mut row),
                    if on { picked } else { Style::default() },
                ));
            }
            on = now;
            if byte == self.cursor {
                cursor = (rows.len(), pw + w);
            }
            if c == '\n' {
                push_row(&mut rows, &mut done, &mut row, on, &mut first);
                w = 0;
            } else {
                let cw = c.width().unwrap_or(0);
                if w + cw > avail {
                    push_row(&mut rows, &mut done, &mut row, on, &mut first);
                    w = 0;
                    if byte == self.cursor {
                        cursor = (rows.len(), pw);
                    }
                }
                row.push(c);
                w += cw;
            }
            byte += c.len_utf8();
        }
        if self.cursor == self.text.len() {
            // `avail` leaves one spare column, so the cursor fits after a full row.
            cursor = (rows.len(), pw + w);
        }
        push_row(&mut rows, &mut done, &mut row, on, &mut first);
        (rows, cursor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p() -> Span<'static> {
        Span::raw("› ")
    }

    #[test]
    fn a_click_finds_its_place_in_the_text_over_wrapped_and_broken_rows() {
        // Width 10 with a 2-column marker leaves 7 columns a row: "abcdefg" "hi", then "xyz".
        let mut e = Editor::default();
        e.insert_str("abcdefghi\nxyz");
        let at = |row, col| e.offset_at(10, 2, row, col);
        assert_eq!(at(0, 0), 0, "on the marker: the row's start");
        assert_eq!(at(0, 2), 0);
        assert_eq!(at(0, 4), 2, "on `c`");
        assert_eq!(at(0, 9), 7, "past the row: where it wraps");
        assert_eq!(at(1, 3), 8, "on `i`, after the wrap");
        assert_eq!(at(1, 9), 9, "past the row: the line break");
        assert_eq!(at(2, 3), 11, "on `y`");
        assert_eq!(at(5, 0), e.text().len(), "below the text: its end");
    }

    #[test]
    fn up_and_down_step_one_drawn_row_at_a_time() {
        // Width 10 leaves 7 columns a row: "abcdefg", "hijklmn", then "xyz".
        let mut e = Editor::default();
        e.insert_str("abcdefghijklmn\nxyz");
        e.move_to(14);
        // At the end of the full second row: the row above has no column 9, so its last
        // character, not the second row's first.
        assert!(e.up_row(10, 2));
        assert_eq!(e.cursor(), 6);
        assert!(!e.up_row(10, 2), "first row: history");
        assert!(e.down_row(10, 2));
        assert_eq!(e.cursor(), 13);
        assert!(e.down_row(10, 2));
        assert_eq!(e.cursor(), 18, "past `xyz`: its end");
        assert!(!e.down_row(10, 2), "last row: history");
    }

    #[test]
    fn a_selection_is_the_text_as_typed_and_is_highlighted() {
        let mut e = Editor::default();
        e.insert_str("abcdefghi\nxyz");
        e.select(11, 2);
        assert_eq!(
            e.selected(),
            Some("cdefghi\nx"),
            "line breaks kept, either direction"
        );
        let (rows, _) = e.render(10, p(), "");
        let picked: Vec<String> = rows
            .iter()
            .flat_map(|r| &r.spans)
            .filter(|s| s.style.add_modifier.contains(Modifier::REVERSED))
            .map(|s| s.content.to_string())
            .collect();
        assert_eq!(picked, ["cdefg", "hi", "x"]);
        e.select(3, 3);
        assert_eq!(e.selected(), None, "a click selects nothing");
    }

    #[test]
    fn delete_word_takes_punctuation_before_the_caret_with_its_word() {
        for (text, left) in [
            ("cd src/", "cd "),
            ("see the docs.", "see the "),
            ("call foo()", "call "),
            ("a/b/c/", "a/b/"),
            ("say \"hi\"  ", "say \""),
            ("...", ""),
        ] {
            let mut e = Editor::default();
            e.insert_str(text);
            e.delete_word();
            assert_eq!(e.text(), left, "{text:?}");
        }
    }

    #[test]
    fn delete_word_keeps_working_after_a_trailing_comma() {
        // `Hello, world|` loses `world`, then `Hello,` — a press must never stall.
        let mut e = Editor::default();
        e.insert_str("Hello, world");
        e.delete_word();
        assert_eq!(e.text(), "Hello, ");
        e.delete_word();
        assert_eq!(e.text(), "");
        e.delete_word();
        assert_eq!(e.text(), "");
    }

    #[test]
    fn editing_and_cursor() {
        let mut e = Editor::default();
        e.insert_str("hello world");
        e.delete_word();
        assert_eq!(e.text(), "hello ");
        e.insert_str("there\nline two");
        assert!(e.up());
        assert_eq!(e.column(), 8.min("hello there".len()));
        e.end();
        e.backspace();
        assert_eq!(e.text(), "hello ther\nline two");
        let (rows, cur) = e.render(40, p(), "");
        assert_eq!(rows.len(), 2);
        assert_eq!(cur, (0, 2 + 10));
    }

    #[test]
    fn wraps_and_tracks_cursor() {
        let mut e = Editor::default();
        e.insert_str("abcdefghij");
        let (rows, cur) = e.render(8, p(), "");
        // avail = 8 - 3 = 5 columns
        assert_eq!(rows.len(), 2);
        assert_eq!(cur, (1, 2 + 5));
    }

    #[test]
    fn history() {
        let mut e = Editor::default();
        e.insert_str("one");
        e.take();
        e.insert_str("two");
        e.take();
        e.insert_str("draft");
        e.history_prev();
        assert_eq!(e.text(), "two");
        e.history_prev();
        assert_eq!(e.text(), "one");
        e.history_next();
        e.history_next();
        assert_eq!(e.text(), "draft");
    }

    #[test]
    fn discard_keeps_what_was_typed_in_history() {
        let mut e = Editor::default();
        e.insert_str("old");
        e.take();
        // A recalled entry, edited, with a draft set aside.
        e.insert_str("draft");
        e.history_prev();
        e.insert_str(" edited");
        e.discard();
        assert_eq!(e.text(), "");
        e.history_prev();
        assert_eq!(e.text(), "old edited");
        e.history_prev();
        assert_eq!(e.text(), "draft");
        e.history_prev();
        assert_eq!(e.text(), "old");
    }

    #[test]
    fn edit_keys_move_by_word_and_to_either_end_as_on_a_mac() {
        let key = |code, m| KeyEvent::new(code, m);
        let mut e = Editor::default();
        e.set("one two three");
        // Option+arrows (alt), and the ESC-b / ESC-f some terminals send for them.
        assert!(e.edit_key(&key(KeyCode::Left, KeyModifiers::ALT)));
        assert_eq!(e.cursor(), "one two ".len());
        e.edit_key(&key(KeyCode::Char('b'), KeyModifiers::ALT));
        assert_eq!(e.cursor(), "one ".len());
        e.edit_key(&key(KeyCode::Char('f'), KeyModifiers::ALT));
        assert_eq!(e.cursor(), "one two".len());
        // Cmd+arrows (super) go to the start and the end.
        e.edit_key(&key(KeyCode::Left, KeyModifiers::SUPER));
        assert_eq!(e.cursor(), 0);
        e.edit_key(&key(KeyCode::Right, KeyModifiers::SUPER));
        assert_eq!(e.cursor(), e.text().len());
        // Cmd+backspace deletes back to the start; a cmd+letter shortcut types nothing.
        assert!(!e.edit_key(&key(KeyCode::Char('c'), KeyModifiers::SUPER)));
        e.edit_key(&key(KeyCode::Backspace, KeyModifiers::SUPER));
        assert_eq!(e.text(), "");
    }
}
