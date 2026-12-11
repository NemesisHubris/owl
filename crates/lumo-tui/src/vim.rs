//! Owl: `/vim`, vim-style editing in the prompt. A layer over [`Editor`]: in insert mode keys
//! go to the editor as they always do; in normal mode they move and change text the way vim
//! does. Not covered: `.` repeat, visual mode, marks, named registers, `;` and `,`, and text
//! objects other than `iw` / `aw` (`:` commands are ignored).

use crate::editor::Editor;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Mode {
    #[default]
    Insert,
    Normal,
}

#[derive(Default)]
pub struct Vim {
    pub on: bool,
    pub mode: Mode,
    /// A command waiting for its next key: an operator (`d`, `c`, `y`), `g`, `r`, `f`/`t`/`F`/`T`,
    /// or `i`/`a` after an operator.
    pending: Option<char>,
    /// The operator behind a pending `i`, `a` or `g`.
    op: Option<char>,
    count: usize,
    register: String,
    linewise: bool,
    undo: Vec<(String, usize)>,
}

fn class(c: char) -> u8 {
    if c.is_whitespace() {
        0
    } else if c.is_alphanumeric() || c == '_' {
        1
    } else {
        2
    }
}

fn line_start(t: &str, at: usize) -> usize {
    t[..at].rfind('\n').map_or(0, |i| i + 1)
}

fn line_end(t: &str, at: usize) -> usize {
    t[at..].find('\n').map_or(t.len(), |i| at + i)
}

fn next(t: &str, at: usize) -> usize {
    t[at..].chars().next().map_or(at, |c| at + c.len_utf8())
}

fn prev(t: &str, at: usize) -> usize {
    t[..at].char_indices().next_back().map_or(0, |(i, _)| i)
}

fn first_nonblank(t: &str, at: usize) -> usize {
    let s = line_start(t, at);
    let e = line_end(t, at);
    t[s..e]
        .char_indices()
        .find(|(_, c)| !c.is_whitespace())
        .map_or(e, |(i, _)| s + i)
}

/// Start of the next word (`w`).
fn word_fwd(t: &str, mut at: usize) -> usize {
    let Some(first) = t[at..].chars().next() else {
        return at;
    };
    let k = class(first);
    if k != 0 {
        while let Some(c) = t[at..].chars().next().filter(|c| class(*c) == k) {
            at += c.len_utf8();
        }
    }
    while let Some(c) = t[at..].chars().next().filter(|c| class(*c) == 0) {
        at += c.len_utf8();
    }
    at
}

/// Start of this word, or the one before (`b`).
fn word_back(t: &str, mut at: usize) -> usize {
    while at > 0 && class(t[prev(t, at)..].chars().next().unwrap()) == 0 {
        at = prev(t, at);
    }
    if at == 0 {
        return 0;
    }
    let k = class(t[prev(t, at)..].chars().next().unwrap());
    while at > 0 && class(t[prev(t, at)..].chars().next().unwrap()) == k {
        at = prev(t, at);
    }
    at
}

/// The last character of this word, or the next (`e`); the offset of that character.
fn word_end(t: &str, mut at: usize) -> usize {
    at = next(t, at);
    while let Some(c) = t[at..].chars().next().filter(|c| class(*c) == 0) {
        at += c.len_utf8();
    }
    let Some(first) = t[at..].chars().next() else {
        return prev(t, t.len());
    };
    let k = class(first);
    loop {
        let n = next(t, at);
        match t[n..].chars().next() {
            Some(c) if class(c) == k => at = n,
            _ => return at,
        }
    }
}

/// The word under `at`: its range, with the space after it (or before, at the line's end) for `a`.
fn word_object(t: &str, at: usize, around: bool) -> (usize, usize) {
    let Some(c) = t[at..].chars().next() else {
        return (at, at);
    };
    let k = class(c);
    let mut s = at;
    while s > 0 && class(t[prev(t, s)..].chars().next().unwrap()) == k {
        s = prev(t, s);
    }
    let mut e = at;
    while let Some(c) = t[e..].chars().next().filter(|c| class(*c) == k) {
        e += c.len_utf8();
    }
    if around && k != 0 {
        let mut after = e;
        while let Some(c) = t[after..]
            .chars()
            .next()
            .filter(|c| *c == ' ' || *c == '\t')
        {
            after += c.len_utf8();
        }
        if after > e {
            e = after;
        } else {
            while s > 0 && matches!(t[prev(t, s)..].chars().next(), Some(' ' | '\t')) {
                s = prev(t, s);
            }
        }
    }
    (s, e)
}

impl Vim {
    pub fn label(&self) -> Option<&'static str> {
        self.on.then_some(match self.mode {
            Mode::Insert => "INSERT",
            Mode::Normal => "NORMAL",
        })
    }

    pub fn enable(&mut self, on: bool) {
        self.on = on;
        self.mode = Mode::Insert;
        self.reset();
    }

    fn reset(&mut self) {
        self.pending = None;
        self.op = None;
        self.count = 0;
    }

    fn save(&mut self, ed: &Editor) {
        self.undo.push((ed.text().to_string(), ed.cursor()));
        if self.undo.len() > 100 {
            self.undo.remove(0);
        }
    }

    fn insert_mode(&mut self) {
        self.mode = Mode::Insert;
        self.reset();
    }

    /// Cursor onto a character, as normal mode keeps it, rather than past the line's end.
    fn settle(ed: &mut Editor) {
        let (t, at) = (ed.text(), ed.cursor());
        if at > 0 && at == line_end(t, at) && at > line_start(t, at) {
            let p = prev(t, at);
            ed.move_to(p);
        }
    }

    /// Handle `k`. True when it was used here; false when the prompt should handle it as usual.
    pub fn key(&mut self, ed: &mut Editor, k: &KeyEvent) -> bool {
        if !self.on {
            return false;
        }
        if self.mode == Mode::Insert {
            if k.code == KeyCode::Esc && k.kind != KeyEventKind::Release {
                self.mode = Mode::Normal;
                let (t, at) = (ed.text(), ed.cursor());
                if at > line_start(t, at) {
                    let p = prev(t, at);
                    ed.move_to(p);
                }
                self.reset();
                return true;
            }
            return false;
        }
        if k.kind == KeyEventKind::Release {
            return true;
        }
        let m = k.modifiers;
        if m.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER) {
            return false;
        }
        let code = k.code;
        // Keys the prompt keeps in normal mode: send, history, mode.
        if matches!(
            code,
            KeyCode::Enter | KeyCode::Up | KeyCode::Down | KeyCode::BackTab | KeyCode::Tab
        ) {
            return false;
        }
        if code == KeyCode::Esc {
            if self.pending.is_some() || self.count > 0 {
                self.reset();
                return true;
            }
            return false;
        }
        let KeyCode::Char(c) = code else {
            return match code {
                KeyCode::Left => {
                    self.key(ed, &KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE))
                }
                KeyCode::Right => {
                    self.key(ed, &KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE))
                }
                KeyCode::Backspace => {
                    self.key(ed, &KeyEvent::new(KeyCode::Char('h'), KeyModifiers::NONE))
                }
                KeyCode::Delete => {
                    self.key(ed, &KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE))
                }
                KeyCode::Home => {
                    self.key(ed, &KeyEvent::new(KeyCode::Char('0'), KeyModifiers::NONE))
                }
                KeyCode::End => {
                    self.key(ed, &KeyEvent::new(KeyCode::Char('$'), KeyModifiers::NONE))
                }
                _ => true,
            };
        };
        self.normal(ed, c);
        Self::settle_unless_insert(self.mode, ed);
        true
    }

    fn settle_unless_insert(mode: Mode, ed: &mut Editor) {
        if mode == Mode::Normal {
            Self::settle(ed);
        }
    }

    fn n(&self) -> usize {
        self.count.max(1)
    }

    fn normal(&mut self, ed: &mut Editor, c: char) {
        // The key a pending command was waiting for.
        if let Some(p) = self.pending.take() {
            let op = self.op.take();
            match p {
                'r' => {
                    let (t, at) = (ed.text().to_string(), ed.cursor());
                    let n = self.n();
                    let end = line_end(&t, at);
                    // Like vim, nothing changes unless there are `n` characters to replace.
                    if t[at..end].chars().count() >= n {
                        self.save(ed);
                        let to = t[at..end]
                            .char_indices()
                            .nth(n)
                            .map_or(end, |(i, _)| at + i);
                        ed.replace((at, to), &c.to_string().repeat(n));
                        let back = prev(ed.text(), ed.cursor());
                        ed.move_to(back);
                    }
                    self.reset();
                }
                'f' | 't' | 'F' | 'T' => {
                    let t = ed.text().to_string();
                    let at = ed.cursor();
                    let target = self.find(&t, at, p, c);
                    self.reset();
                    if let Some(to) = target {
                        match op {
                            // `f` and `t` take the character they stop on; the backward ones
                            // stop short of the cursor's own.
                            Some(o) if matches!(p, 'f' | 't') => {
                                self.operate(ed, o, (at, next(&t, to)))
                            }
                            Some(o) => self.operate(ed, o, (to, at)),
                            None => ed.move_to(to),
                        }
                    }
                }
                'g' => {
                    if c == 'g' {
                        let to = 0;
                        match op {
                            Some(o) => {
                                let t = ed.text().to_string();
                                let at = ed.cursor();
                                self.lines_to(ed, o, 0, line_end(&t, at));
                            }
                            None => ed.move_to(to),
                        }
                    }
                    self.reset();
                }
                'i' | 'a' => {
                    if c == 'w' || c == 'W' {
                        let t = ed.text().to_string();
                        let r = word_object(&t, ed.cursor(), p == 'a');
                        if let Some(o) = op {
                            self.operate(ed, o, r);
                        }
                    }
                    self.reset();
                }
                // An operator: `dd`, `cc`, `yy`, or a motion.
                o => {
                    self.op_motion(ed, o, c);
                }
            }
            return;
        }
        if c.is_ascii_digit() && (c != '0' || self.count > 0) {
            self.count = self.count * 10 + c.to_digit(10).unwrap() as usize;
            return;
        }
        let t = ed.text().to_string();
        let at = ed.cursor();
        let n = self.n();
        match c {
            'h' => (0..n).for_each(|_| {
                if ed.cursor() > line_start(ed.text(), ed.cursor()) {
                    let p = prev(ed.text(), ed.cursor());
                    ed.move_to(p);
                }
            }),
            'l' => (0..n).for_each(|_| {
                let (t, at) = (ed.text(), ed.cursor());
                let nx = next(t, at);
                if nx < line_end(t, at) {
                    ed.move_to(nx);
                }
            }),
            'j' => (0..n).for_each(|_| {
                ed.down();
            }),
            'k' => (0..n).for_each(|_| {
                ed.up();
            }),
            '0' => ed.move_to(line_start(&t, at)),
            '^' => ed.move_to(first_nonblank(&t, at)),
            '$' => {
                let e = line_end(&t, at);
                ed.move_to(e);
            }
            'w' => {
                let mut p = at;
                for _ in 0..n {
                    p = word_fwd(&t, p);
                }
                ed.move_to(p);
            }
            'b' => {
                let mut p = at;
                for _ in 0..n {
                    p = word_back(&t, p);
                }
                ed.move_to(p);
            }
            'e' => {
                let mut p = at;
                for _ in 0..n {
                    p = word_end(&t, p);
                }
                ed.move_to(p);
            }
            'G' => {
                let e = t.len();
                ed.move_to(line_start(&t, e));
            }
            'g' | 'r' | 'f' | 't' | 'F' | 'T' => {
                self.pending = Some(c);
                return;
            }
            'd' | 'c' | 'y' => {
                self.pending = Some(c);
                return;
            }
            'i' => {
                self.save(ed);
                self.insert_mode();
            }
            'a' => {
                self.save(ed);
                let nx = if at < line_end(&t, at) {
                    next(&t, at)
                } else {
                    at
                };
                ed.move_to(nx);
                self.insert_mode();
            }
            'I' => {
                self.save(ed);
                ed.move_to(first_nonblank(&t, at));
                self.insert_mode();
            }
            'A' => {
                self.save(ed);
                ed.move_to(line_end(&t, at));
                self.insert_mode();
            }
            'o' => {
                self.save(ed);
                ed.move_to(line_end(&t, at));
                ed.insert('\n');
                self.insert_mode();
            }
            'O' => {
                self.save(ed);
                ed.move_to(line_start(&t, at));
                ed.insert('\n');
                ed.move_to(line_start(&t, at));
                self.insert_mode();
            }
            'x' | 's' => {
                let mut end = at;
                for _ in 0..n {
                    if end < line_end(&t, at) {
                        end = next(&t, end);
                    }
                }
                if end > at {
                    self.save(ed);
                    self.register = t[at..end].to_string();
                    self.linewise = false;
                    ed.remove((at, end));
                }
                if c == 's' {
                    self.save(ed);
                    self.insert_mode();
                }
            }
            'X' => {
                let mut start = at;
                for _ in 0..n {
                    if start > line_start(&t, at) {
                        start = prev(&t, start);
                    }
                }
                if start < at {
                    self.save(ed);
                    self.register = t[start..at].to_string();
                    self.linewise = false;
                    ed.remove((start, at));
                }
            }
            'D' | 'C' => {
                let e = line_end(&t, at);
                self.save(ed);
                self.register = t[at..e].to_string();
                self.linewise = false;
                ed.remove((at, e));
                if c == 'C' {
                    self.insert_mode();
                }
            }
            'S' => self.lines(ed, 'c', n - 1, line_start(&t, at), line_end(&t, at)),
            'p' | 'P' => self.paste(ed, c == 'p'),
            'u' => {
                for _ in 0..n {
                    if let Some((text, cur)) = self.undo.pop() {
                        let len = ed.text().len();
                        ed.replace((0, len), &text);
                        ed.move_to(cur);
                    }
                }
            }
            '~' => {
                let mut end = at;
                for _ in 0..n {
                    if end < line_end(&t, at) {
                        end = next(&t, end);
                    }
                }
                if end > at {
                    self.save(ed);
                    let swapped: String = t[at..end]
                        .chars()
                        .flat_map(|ch| {
                            if ch.is_uppercase() {
                                ch.to_lowercase().collect::<Vec<_>>()
                            } else {
                                ch.to_uppercase().collect::<Vec<_>>()
                            }
                        })
                        .collect();
                    ed.replace((at, end), &swapped);
                }
            }
            'J' => {
                let e = line_end(&t, at);
                if e < t.len() {
                    self.save(ed);
                    let mut after = e + 1;
                    while let Some(ch) = t[after..]
                        .chars()
                        .next()
                        .filter(|c| *c == ' ' || *c == '\t')
                    {
                        after += ch.len_utf8();
                    }
                    ed.replace((e, after), " ");
                    ed.move_to(e);
                }
            }
            _ => {}
        }
        self.count = 0;
    }

    /// `f`, `t`, `F`, `T` within the line: where the cursor goes.
    fn find(&self, t: &str, at: usize, kind: char, c: char) -> Option<usize> {
        let (s, e) = (line_start(t, at), line_end(t, at));
        let n = self.n();
        match kind {
            'f' | 't' => {
                let mut from = next(t, at);
                let mut hit = None;
                for _ in 0..n {
                    let i = t[from.min(e)..e].find(c)? + from.min(e);
                    hit = Some(i);
                    from = next(t, i);
                }
                hit.map(|i| if kind == 't' { prev(t, i).max(at) } else { i })
            }
            _ => {
                let mut to = at;
                let mut hit = None;
                for _ in 0..n {
                    let i = t[s..to].rfind(c)? + s;
                    hit = Some(i);
                    to = i;
                }
                hit.map(|i| if kind == 'T' { next(t, i).min(at) } else { i })
            }
        }
    }

    /// `d`, `c` or `y` followed by `c`.
    fn op_motion(&mut self, ed: &mut Editor, op: char, c: char) {
        let t = ed.text().to_string();
        let at = ed.cursor();
        let n = self.n();
        if c == op {
            return {
                self.lines(ed, op, n - 1, line_start(&t, at), line_end(&t, at));
                self.reset();
            };
        }
        let range = match c {
            'w' if op == 'c' && class(t[at..].chars().next().unwrap_or(' ')) != 0 => {
                let mut p = at;
                for _ in 0..n {
                    p = word_end(&t, p);
                }
                Some((at, next(&t, p)))
            }
            'w' => {
                let mut p = at;
                for _ in 0..n {
                    p = word_fwd(&t, p);
                }
                // The last word of a line stops at the line's end.
                Some((at, p.min(line_end(&t, at))))
            }
            'e' => {
                let mut p = at;
                for _ in 0..n {
                    p = word_end(&t, p);
                }
                Some((at, next(&t, p)))
            }
            'b' => {
                let mut p = at;
                for _ in 0..n {
                    p = word_back(&t, p);
                }
                Some((p, at))
            }
            '$' => Some((at, line_end(&t, at))),
            '0' => Some((line_start(&t, at), at)),
            '^' => {
                let f = first_nonblank(&t, at);
                Some((f.min(at), f.max(at)))
            }
            'h' => Some((
                (0..n).fold(at, |p, _| {
                    if p > line_start(&t, at) {
                        prev(&t, p)
                    } else {
                        p
                    }
                }),
                at,
            )),
            'l' => Some((
                at,
                (0..n).fold(
                    at,
                    |p, _| if p < line_end(&t, at) { next(&t, p) } else { p },
                ),
            )),
            'j' => {
                let mut e = line_end(&t, at);
                for _ in 0..n {
                    if e < t.len() {
                        e = line_end(&t, e + 1);
                    }
                }
                self.lines_to(ed, op, line_start(&t, at), e);
                self.reset();
                return;
            }
            'k' => {
                let mut s = line_start(&t, at);
                for _ in 0..n {
                    if s > 0 {
                        s = line_start(&t, s - 1);
                    }
                }
                self.lines_to(ed, op, s, line_end(&t, at));
                self.reset();
                return;
            }
            'G' => {
                self.lines_to(ed, op, line_start(&t, at), t.len());
                self.reset();
                return;
            }
            'i' | 'a' | 'g' | 'f' | 't' | 'F' | 'T' => {
                self.pending = Some(c);
                self.op = Some(op);
                return;
            }
            _ => None,
        };
        self.reset();
        if let Some(r) = range {
            self.operate(ed, op, r);
        }
    }

    /// `d` / `c` / `y` over `n + 1` whole lines from the one at `[s, e)`.
    fn lines(&mut self, ed: &mut Editor, op: char, more: usize, s: usize, e: usize) {
        let t = ed.text().to_string();
        let mut end = e;
        for _ in 0..more {
            if end < t.len() {
                end = line_end(&t, end + 1);
            }
        }
        self.lines_to(ed, op, s, end);
    }

    fn lines_to(&mut self, ed: &mut Editor, op: char, s: usize, e: usize) {
        let t = ed.text().to_string();
        self.register = t[s..e].to_string();
        self.linewise = true;
        match op {
            'y' => ed.move_to(s),
            'c' => {
                self.save(ed);
                // The text goes, the line stays, ready to be typed over.
                ed.remove((s, e));
                self.insert_mode();
            }
            _ => {
                self.save(ed);
                // The line and one newline: after it, or before it when it is the last.
                let (from, to) = if e < t.len() {
                    (s, e + 1)
                } else if s > 0 {
                    (s - 1, e)
                } else {
                    (s, e)
                };
                ed.remove((from, to));
                let at = line_start(ed.text(), ed.cursor().min(ed.text().len()));
                ed.move_to(first_nonblank(ed.text(), at));
            }
        }
    }

    /// Apply `op` to the byte range.
    fn operate(&mut self, ed: &mut Editor, op: char, (s, e): (usize, usize)) {
        let t = ed.text().to_string();
        let e = e.min(t.len());
        if s >= e {
            if op == 'c' {
                self.save(ed);
                self.insert_mode();
            }
            return;
        }
        self.register = t[s..e].to_string();
        self.linewise = false;
        match op {
            'y' => ed.move_to(s),
            'c' => {
                self.save(ed);
                ed.remove((s, e));
                self.insert_mode();
            }
            _ => {
                self.save(ed);
                ed.remove((s, e));
            }
        }
    }

    fn paste(&mut self, ed: &mut Editor, after: bool) {
        if self.register.is_empty() {
            return;
        }
        self.save(ed);
        let (t, at) = (ed.text().to_string(), ed.cursor());
        let reg = self.register.repeat(self.n());
        if self.linewise {
            if after {
                let e = line_end(&t, at);
                ed.replace((e, e), &format!("\n{reg}"));
                let s = e + 1;
                ed.move_to(first_nonblank(ed.text(), s));
            } else {
                let s = line_start(&t, at);
                ed.replace((s, s), &format!("{reg}\n"));
                ed.move_to(first_nonblank(ed.text(), s));
            }
        } else {
            let p = if after && at < line_end(&t, at) {
                next(&t, at)
            } else {
                at
            };
            ed.replace((p, p), &reg);
            let back = prev(ed.text(), ed.cursor());
            ed.move_to(back);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(v: &mut Vim, e: &mut Editor, keys: &str) {
        for c in keys.chars() {
            let k = if c == '\x1b' {
                KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)
            } else {
                KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
            };
            if !v.key(e, &k) {
                e.edit_key(&k);
            }
        }
    }

    fn set(text: &str) -> (Vim, Editor) {
        let mut v = Vim::default();
        v.enable(true);
        let mut e = Editor::default();
        e.set(text);
        (v, e)
    }

    #[test]
    fn insert_mode_types_and_escape_goes_to_normal_on_the_last_character() {
        let (mut v, mut e) = set("");
        press(&mut v, &mut e, "hello\x1b");
        assert_eq!(e.text(), "hello");
        assert_eq!(v.mode, Mode::Normal);
        assert_eq!(e.cursor(), 4);
        // Keys in normal mode don't type.
        press(&mut v, &mut e, "z");
        assert_eq!(e.text(), "hello");
    }

    #[test]
    fn motions_and_deletes_work_like_vim() {
        let (mut v, mut e) = set("one two three");
        press(&mut v, &mut e, "\x1b0wx");
        assert_eq!(e.text(), "one wo three");
        press(&mut v, &mut e, "dw");
        assert_eq!(e.text(), "one three");
        press(&mut v, &mut e, "$");
        assert_eq!(e.cursor(), "one three".len() - 1);
        press(&mut v, &mut e, "bD");
        assert_eq!(e.text(), "one ");
        press(&mut v, &mut e, "0cwuno\x1b");
        assert_eq!(e.text(), "uno ");
    }

    #[test]
    fn lines_yank_paste_and_undo() {
        let (mut v, mut e) = set("a\nb\nc");
        press(&mut v, &mut e, "\x1bggdd");
        assert_eq!(e.text(), "b\nc");
        press(&mut v, &mut e, "p");
        assert_eq!(e.text(), "b\na\nc");
        press(&mut v, &mut e, "u");
        assert_eq!(e.text(), "b\nc");
        press(&mut v, &mut e, "yyjp");
        assert_eq!(e.text(), "b\nc\nb");
        press(&mut v, &mut e, "ggOtop\x1b");
        assert_eq!(e.text(), "top\nb\nc\nb");
        press(&mut v, &mut e, "u");
        assert_eq!(e.text(), "b\nc\nb");
    }

    #[test]
    fn counts_text_objects_find_and_replace() {
        let (mut v, mut e) = set("alpha beta gamma delta");
        press(&mut v, &mut e, "\x1b02wdiw");
        assert_eq!(e.text(), "alpha beta  delta");
        press(&mut v, &mut e, "0fbrB");
        assert_eq!(e.text(), "alpha Beta  delta");
        press(&mut v, &mut e, "0dtl");
        assert_eq!(e.text(), "lpha Beta  delta");
        press(&mut v, &mut e, "3x");
        assert_eq!(e.text(), "a Beta  delta");
        press(&mut v, &mut e, "~");
        assert_eq!(e.text(), "A Beta  delta");
        press(&mut v, &mut e, "A!\x1b");
        assert_eq!(e.text(), "A Beta  delta!");
    }

    #[test]
    fn enter_and_control_keys_are_left_to_the_prompt_and_off_means_off() {
        let (mut v, mut e) = set("x");
        press(&mut v, &mut e, "\x1b");
        assert!(!v.key(&mut e, &KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
        assert!(!v.key(
            &mut e,
            &KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)
        ));
        // A second escape, with nothing pending, is the prompt's (interrupt, clear).
        assert!(!v.key(&mut e, &KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
        v.enable(false);
        assert!(!v.key(
            &mut e,
            &KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE)
        ));
        assert_eq!(v.label(), None);
    }
}
