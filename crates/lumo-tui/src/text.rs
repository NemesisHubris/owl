//! Styled-line helpers: sanitising untrusted text, word wrapping to the terminal width, and
//! writing lines as ANSI.

use std::io::Write;

use crossterm::queue;
use crossterm::style::{
    Attribute, Color as CColor, Print, ResetColor, SetAttribute, SetBackgroundColor,
    SetForegroundColor,
};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Strip escape sequences and control characters (tool output and model text are untrusted),
/// expand tabs.
pub fn sanitize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => {
                // CSI: ESC [ ... final byte in @..~ ; OSC: ESC ] ... BEL or ESC \
                match chars.peek() {
                    Some('[') => {
                        chars.next();
                        for n in chars.by_ref() {
                            if ('@'..='~').contains(&n) {
                                break;
                            }
                        }
                    }
                    Some(']') => {
                        chars.next();
                        while let Some(n) = chars.next() {
                            if n == '\x07' || (n == '\x1b' && chars.peek() == Some(&'\\')) {
                                break;
                            }
                        }
                        chars.next_if_eq(&'\\');
                    }
                    _ => {
                        chars.next();
                    }
                }
            }
            '\t' => out.push_str("    "),
            '\n' => out.push('\n'),
            '\r' => {}
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// A line of a program's output as styled spans: SGR colours and attributes are kept, and
/// everything else [`sanitize`] strips is stripped.
pub fn ansi_line(s: &str) -> Line<'static> {
    let mut spans = Vec::new();
    let mut style = Style::default();
    let mut text = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\x1b' || chars.peek() != Some(&'[') {
            text.push(c);
            continue;
        }
        chars.next();
        let mut params = String::new();
        let mut last = None;
        for n in chars.by_ref() {
            if ('@'..='~').contains(&n) {
                last = Some(n);
                break;
            }
            params.push(n);
        }
        if last != Some('m') {
            continue;
        }
        if !text.is_empty() {
            spans.push(Span::styled(sanitize(&std::mem::take(&mut text)), style));
        }
        style = sgr(style, &params);
    }
    if !text.is_empty() {
        spans.push(Span::styled(sanitize(&text), style));
    }
    Line::from(spans)
}

/// `style` after an SGR sequence's parameters.
fn sgr(mut style: Style, params: &str) -> Style {
    let mut ps = params
        .split([';', ':'])
        .map(|p| p.parse::<u16>().unwrap_or(0));
    let indexed = |n: u16| Color::Indexed(n.min(255) as u8);
    let extended = |ps: &mut dyn Iterator<Item = u16>| match ps.next() {
        Some(5) => ps.next().map(indexed),
        Some(2) => {
            let (r, g, b) = (ps.next()?, ps.next()?, ps.next()?);
            Some(Color::Rgb(r as u8, g as u8, b as u8))
        }
        _ => None,
    };
    if params.is_empty() {
        return Style::default();
    }
    while let Some(p) = ps.next() {
        style = match p {
            0 => Style::default(),
            1 => style.add_modifier(Modifier::BOLD),
            2 => style.add_modifier(Modifier::DIM),
            3 => style.add_modifier(Modifier::ITALIC),
            4 => style.add_modifier(Modifier::UNDERLINED),
            7 => style.add_modifier(Modifier::REVERSED),
            9 => style.add_modifier(Modifier::CROSSED_OUT),
            22 => style.remove_modifier(Modifier::BOLD | Modifier::DIM),
            23 => style.remove_modifier(Modifier::ITALIC),
            24 => style.remove_modifier(Modifier::UNDERLINED),
            27 => style.remove_modifier(Modifier::REVERSED),
            29 => style.remove_modifier(Modifier::CROSSED_OUT),
            30..=37 => style.fg(indexed(p - 30)),
            38 => match extended(&mut ps) {
                Some(c) => style.fg(c),
                None => style,
            },
            39 => style.fg(Color::Reset),
            40..=47 => style.bg(indexed(p - 40)),
            48 => match extended(&mut ps) {
                Some(c) => style.bg(c),
                None => style,
            },
            49 => style.bg(Color::Reset),
            90..=97 => style.fg(indexed(p - 90 + 8)),
            100..=107 => style.bg(indexed(p - 100 + 8)),
            _ => style,
        };
    }
    style
}

pub fn line_width(line: &Line) -> usize {
    line.spans.iter().map(|s| s.content.width()).sum()
}

/// Marks decoration (gutters, bars, frames): drawn, but left out of copied text. `write_line`
/// never emits this modifier, so it's invisible.
const DECO: Modifier = Modifier::SLOW_BLINK;

/// A decoration span.
pub fn deco(content: impl Into<std::borrow::Cow<'static, str>>, style: Style) -> Span<'static> {
    Span::styled(content, style.remove_modifier(DECO))
}

pub fn is_deco(span: &Span) -> bool {
    span.style.sub_modifier.contains(DECO)
}

/// How a wrapped row continues the one before it, so copied text can undo the wrapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Join {
    /// It starts a new line.
    Break,
    /// It continues the line, which broke at a space.
    Space,
    /// It continues the line, which was split mid-word.
    Tight,
}

fn is_gutter(c: char) -> bool {
    matches!(c, ' ' | '│' | '▌')
}

/// Width of a list/status marker (`• `, `12. `, `✓ `…) at the start of `s`, for hanging indents.
fn marker_width(s: &str) -> usize {
    for m in ["• ", "· ", "✓ ", "✗ ", "☐ ", "☑ ", "↳ "] {
        if s.starts_with(m) {
            return m.width();
        }
    }
    let digits = s.chars().take_while(char::is_ascii_digit).count();
    if digits > 0 && s[digits..].starts_with(". ") {
        return digits + 2;
    }
    0
}

/// Greedy word wrap. Continuation rows repeat the first row's leading indentation and gutter
/// characters (`│`, `▌`) so code blocks, quotes and messages stay visually grouped, and hang
/// under the text of list items and status lines.
pub fn wrap(line: &Line<'static>, width: usize) -> Vec<Line<'static>> {
    wrap_rows(line, width).into_iter().map(|(l, _)| l).collect()
}

/// Like [`wrap`], with how each row joins the one before it. Repeated gutters and hanging
/// indents on continuation rows are decoration.
pub fn wrap_rows(line: &Line<'static>, width: usize) -> Vec<(Line<'static>, Join)> {
    let width = width.max(4);
    if line_width(line) <= width {
        return vec![(line.clone(), Join::Break)];
    }
    let mut gutter: Vec<Span<'static>> = Vec::new();
    'outer: for s in &line.spans {
        let lead: String = s.content.chars().take_while(|c| is_gutter(*c)).collect();
        let lead_len = lead.len();
        let whole = lead_len == s.content.len();
        if !lead.is_empty() {
            gutter.push(deco(lead, s.style));
        }
        if !whole {
            let hang = marker_width(&s.content[lead_len..]);
            if hang > 0 {
                gutter.push(deco(" ".repeat(hang), Style::default()));
            }
            break 'outer;
        }
    }
    let mut indent: usize = gutter.iter().map(|s| s.content.width()).sum();
    if indent > width / 2 {
        gutter.clear();
        indent = 0;
    }

    // Tokens: (text, style, is_space)
    let mut tokens: Vec<(String, Style, bool)> = Vec::new();
    for s in &line.spans {
        let mut cur = String::new();
        let mut cur_space = None;
        for c in s.content.chars() {
            let sp = c == ' ';
            if cur_space.is_some_and(|x| x != sp) {
                tokens.push((std::mem::take(&mut cur), s.style, cur_space.unwrap()));
            }
            cur_space = Some(sp);
            cur.push(c);
        }
        if !cur.is_empty() {
            tokens.push((cur, s.style, cur_space.unwrap_or(false)));
        }
    }

    let mut rows: Vec<(Line<'static>, Join)> = Vec::new();
    let mut row: Vec<Span<'static>> = Vec::new();
    let mut join = Join::Break;
    let mut w = 0usize;
    let mut after_space = false;
    let new_row = |rows: &mut Vec<(Line<'static>, Join)>,
                   row: &mut Vec<Span<'static>>,
                   w: &mut usize,
                   join: &mut Join,
                   next: Join| {
        rows.push((Line::from(std::mem::take(row)), *join));
        row.extend(gutter.iter().cloned());
        *w = indent;
        *join = next;
    };
    for (text, style, space) in tokens {
        let tw = text.width();
        if space {
            if w + tw <= width {
                row.push(Span::styled(text, style));
                w += tw;
            } else if w > indent {
                new_row(&mut rows, &mut row, &mut w, &mut join, Join::Space);
            }
            after_space = true;
            continue;
        }
        let was_space = std::mem::replace(&mut after_space, false);
        if w + tw <= width {
            row.push(Span::styled(text, style));
            w += tw;
            continue;
        }
        if tw <= width - indent && w > indent {
            // Drop trailing spaces before breaking.
            let next = if was_space { Join::Space } else { Join::Tight };
            new_row(&mut rows, &mut row, &mut w, &mut join, next);
            row.push(Span::styled(text, style));
            w += tw;
            continue;
        }
        // Hard-split a token longer than the line.
        let mut piece = String::new();
        for (i, c) in text.chars().enumerate() {
            let cw = c.width().unwrap_or(0);
            if w + cw > width {
                row.push(Span::styled(std::mem::take(&mut piece), style));
                let next = if i == 0 && was_space {
                    Join::Space
                } else {
                    Join::Tight
                };
                new_row(&mut rows, &mut row, &mut w, &mut join, next);
            }
            piece.push(c);
            w += cw;
        }
        if !piece.is_empty() {
            row.push(Span::styled(piece, style));
        }
    }
    if !row.is_empty() {
        rows.push((Line::from(row), join));
    }
    // Trim trailing whitespace spans on each row.
    for (r, _) in &mut rows {
        while r.spans.last().is_some_and(|s| s.content.trim().is_empty()) && r.spans.len() > 1 {
            r.spans.pop();
        }
    }
    rows
}

pub fn wrap_all(lines: &[Line<'static>], width: usize) -> Vec<Line<'static>> {
    lines.iter().flat_map(|l| wrap(l, width)).collect()
}

/// Truncate a row to `width` columns (for single-line UI elements).
pub fn truncate(line: Line<'static>, width: usize) -> Line<'static> {
    if line_width(&line) <= width {
        return line;
    }
    let mut out = Vec::new();
    let mut w = 0;
    for s in line.spans {
        let mut t = String::new();
        for c in s.content.chars() {
            let cw = c.width().unwrap_or(0);
            // Keep one column free for the ellipsis. The old test (`w + cw + 1 > width` followed
            // by an unconditional push) let the kept text fill all `width` columns and then
            // appended `…`, making every truncated row width + 1.
            if w + cw >= width {
                if !t.is_empty() {
                    out.push(Span::styled(t, s.style));
                }
                out.push(Span::styled("…".to_string(), s.style));
                return Line::from(out);
            }
            t.push(c);
            w += cw;
        }
        out.push(Span::styled(t, s.style));
    }
    Line::from(out)
}

fn ccolor(c: Color) -> CColor {
    match c {
        Color::Reset => CColor::Reset,
        Color::Black => CColor::Black,
        Color::Red => CColor::DarkRed,
        Color::Green => CColor::DarkGreen,
        Color::Yellow => CColor::DarkYellow,
        Color::Blue => CColor::DarkBlue,
        Color::Magenta => CColor::DarkMagenta,
        Color::Cyan => CColor::DarkCyan,
        Color::Gray => CColor::Grey,
        Color::DarkGray => CColor::DarkGrey,
        Color::LightRed => CColor::Red,
        Color::LightGreen => CColor::Green,
        Color::LightYellow => CColor::Yellow,
        Color::LightBlue => CColor::Blue,
        Color::LightMagenta => CColor::Magenta,
        Color::LightCyan => CColor::Cyan,
        Color::White => CColor::White,
        Color::Rgb(r, g, b) => CColor::Rgb { r, g, b },
        Color::Indexed(i) => CColor::AnsiValue(i),
    }
}

pub fn write_line(out: &mut impl Write, line: &Line) -> std::io::Result<()> {
    for span in &line.spans {
        let style = line.style.patch(span.style);
        queue!(out, SetAttribute(Attribute::Reset), ResetColor)?;
        // Owl: text with no colour of its own is drawn in the theme's text colour, a clear white on
        // a dark theme, not in whatever grey the terminal's own default happens to be.
        match style.fg {
            Some(Color::Reset) | None => {
                queue!(out, SetForegroundColor(ccolor(crate::theme::text())))?;
            }
            Some(fg) => queue!(out, SetForegroundColor(ccolor(fg)))?,
        }
        if let Some(bg) = style.bg {
            queue!(out, SetBackgroundColor(ccolor(bg)))?;
        }
        let m = style.add_modifier - style.sub_modifier;
        for (flag, attr) in [
            (Modifier::BOLD, Attribute::Bold),
            (Modifier::DIM, Attribute::Dim),
            (Modifier::ITALIC, Attribute::Italic),
            (Modifier::UNDERLINED, Attribute::Underlined),
            (Modifier::REVERSED, Attribute::Reverse),
            (Modifier::CROSSED_OUT, Attribute::CrossedOut),
        ] {
            if m.contains(flag) {
                queue!(out, SetAttribute(attr))?;
            }
        }
        // The last stop before the terminal: whatever a caller forgot to sanitize (or a parser
        // decoded after sanitizing, as markdown does with `&#x1b;`), no control character gets
        // through. Styling is sent as commands above, never as span text.
        let text = span.content.as_ref();
        if text.chars().any(char::is_control) {
            let text: String = text.chars().filter(|c| !c.is_control()).collect();
            queue!(out, Print(text))?;
        } else {
            queue!(out, Print(text))?;
        }
    }
    queue!(out, SetAttribute(Attribute::Reset), ResetColor)
}

/// A rendered line as plain text, for anything that asserts on what is drawn.
#[cfg(test)]
pub fn plain(line: &Line) -> String {
    line.spans.iter().map(|s| s.content.as_ref()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_line_drops_control_characters() {
        let line = Line::from(vec![
            Span::raw("a\x1b]52;c;QQ==\x07b"),
            Span::styled("\u{9b}31m\rc", Style::default().fg(Color::Red)),
        ]);
        let mut out = Vec::new();
        write_line(&mut out, &line).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(!out.contains('\x07') && !out.contains('\u{9b}') && !out.contains('\r'));
        assert!(!out.contains("\x1b]"), "{out:?}");
        assert!(out.contains("a]52;c;QQ==b"), "{out:?}");
    }

    #[test]
    fn truncation_never_exceeds_the_width() {
        // Regression: the ellipsis used to be appended after `width` columns were already used,
        // so every clipped row was one column wider than asked for.
        for width in 4..40 {
            let long = Line::from("esc interrupt · enter steer · alt+enter queue");
            let t = truncate(long.clone(), width);
            assert!(
                line_width(&t) <= width,
                "width {width}: got {} ({:?})",
                line_width(&t),
                plain(&t)
            );
            assert!(plain(&t).ends_with('…'), "{:?}", plain(&t));
        }
        assert_eq!(plain(&truncate(Line::from("/help"), 10)), "/help");
        assert_eq!(plain(&truncate(Line::from("abcdefghij"), 5)), "abcd…");
    }

    #[test]
    fn sanitizes_escapes() {
        assert_eq!(
            sanitize("a\x1b[31mred\x1b[0m\tb\x07\x1b]0;title\x07c"),
            "ared    bc"
        );
    }

    #[test]
    fn keeps_colours_from_program_output() {
        let l = ansi_line("\x1b[1;32mok\x1b[0m 3 tabs \x1b[38;5;208m●\x1b[39m\x1b]0;t\x07\x1b[2K!");
        assert_eq!(plain(&l), "ok 3 tabs ●!");
        assert_eq!(
            l.spans[0].style,
            Style::default()
                .fg(Color::Indexed(2))
                .add_modifier(Modifier::BOLD)
        );
        assert_eq!(l.spans[1].style, Style::default());
        assert_eq!(l.spans[2].style.fg, Some(Color::Indexed(208)));
        assert_eq!(l.spans[3].style.fg, Some(Color::Reset));
        let rgb = ansi_line("\x1b[48;2;1;2;3mx");
        assert_eq!(rgb.spans[0].style.bg, Some(Color::Rgb(1, 2, 3)));
    }

    #[test]
    fn wraps_words_with_hanging_indent() {
        let l = Line::from("  alpha beta gamma delta");
        let rows: Vec<String> = wrap(&l, 12).iter().map(plain).collect();
        assert_eq!(rows, vec!["  alpha beta", "  gamma", "  delta"]);
    }

    #[test]
    fn repeats_gutter_on_continuation_rows() {
        let l = Line::from(vec![
            Span::raw("  │ "),
            Span::raw("let value = compute(alpha, beta);"),
        ]);
        let rows: Vec<String> = wrap(&l, 20).iter().map(plain).collect();
        assert_eq!(
            rows,
            vec!["  │ let value =", "  │ compute(alpha,", "  │ beta);"]
        );
    }

    #[test]
    fn hard_splits_long_tokens() {
        let rows: Vec<String> = wrap(&Line::from("abcdefghij"), 4)
            .iter()
            .map(plain)
            .collect();
        assert_eq!(rows, vec!["abcd", "efgh", "ij"]);
    }

    #[test]
    fn wide_chars() {
        let rows: Vec<String> = wrap(&Line::from("日本語テキスト"), 6)
            .iter()
            .map(plain)
            .collect();
        assert_eq!(rows, vec!["日本語", "テキス", "ト"]);
    }
}
