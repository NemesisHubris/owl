//! Syntax highlighting for code blocks and diffs (syntect with bat's grammar set).
//!
//! A streaming reply re-renders its unfinished tail on every tick, so the highlighter keeps
//! the parse state after each complete line of the most recent block and resumes from there
//! when the next render shares the same prefix.

use std::cell::RefCell;
use std::sync::OnceLock;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;
use syntect::easy::HighlightLines;
use syntect::highlighting::{FontStyle, HighlightState, Theme};
use syntect::parsing::{ParseState, SyntaxReference, SyntaxSet};

fn syntaxes() -> &'static SyntaxSet {
    static SET: OnceLock<SyntaxSet> = OnceLock::new();
    SET.get_or_init(two_face::syntax::extra_newlines)
}

fn theme() -> &'static Theme {
    static DARK: OnceLock<Theme> = OnceLock::new();
    DARK.get_or_init(|| {
        two_face::theme::extra()
            .get(two_face::theme::EmbeddedThemeName::OneHalfDark)
            .clone()
    })
}

/// Load the grammars and theme ahead of the first code block (slow in debug builds).
pub fn warm() {
    let _ = (syntaxes(), theme());
}

fn by_token(lang: &str) -> Option<&'static SyntaxReference> {
    let lang = lang.trim().to_ascii_lowercase();
    if lang.is_empty() {
        return None;
    }
    let token = match lang.as_str() {
        "shell" | "console" | "zsh" => "bash",
        "tsx" => "typescriptreact",
        "jsx" => "javascript",
        "text" | "txt" | "plain" | "plaintext" => return None,
        other => other,
    };
    let set = syntaxes();
    set.find_syntax_by_token(token)
        .or_else(|| set.find_syntax_by_name(&lang))
}

fn by_path(path: &str) -> Option<&'static SyntaxReference> {
    let set = syntaxes();
    let name = path.rsplit('/').next().unwrap_or(path);
    let ext = name.rsplit_once('.').map(|(_, e)| e).unwrap_or(name);
    set.find_syntax_by_extension(name)
        .or_else(|| set.find_syntax_by_extension(ext))
}

fn to_style(s: syntect::highlighting::Style) -> Style {
    let c = s.foreground;
    let mut st = Style::default().fg(Color::Rgb(c.r, c.g, c.b));
    if s.font_style.contains(FontStyle::BOLD) {
        st = st.add_modifier(Modifier::BOLD);
    }
    if s.font_style.contains(FontStyle::ITALIC) {
        st = st.add_modifier(Modifier::ITALIC);
    }
    st
}

fn spans(h: &mut HighlightLines, line: &str) -> Vec<Span<'static>> {
    let with_nl = format!("{line}\n");
    match h.highlight_line(&with_nl, syntaxes()) {
        Ok(regions) => regions
            .into_iter()
            .filter_map(|(s, t)| {
                let t = t.trim_end_matches('\n');
                (!t.is_empty()).then(|| Span::styled(t.to_string(), to_style(s)))
            })
            .collect(),
        Err(_) => vec![Span::raw(line.to_string())],
    }
}

struct Cached {
    syntax: String,
    lines: Vec<String>,
    spans: Vec<Vec<Span<'static>>>,
    state: (HighlightState, ParseState),
}

thread_local! {
    static CACHE: RefCell<Option<Cached>> = const { RefCell::new(None) };
}

fn highlight_with(syntax: &'static SyntaxReference, lines: &[&str]) -> Vec<Vec<Span<'static>>> {
    let Some((last, complete)) = lines.split_last() else {
        return Vec::new();
    };
    CACHE.with_borrow_mut(|cache| {
        let reusable = cache.as_ref().is_some_and(|c| {
            c.syntax == syntax.name
                && c.lines.len() <= complete.len()
                && c.lines.iter().zip(complete).all(|(a, b)| a == b)
        });
        if !reusable {
            let h = HighlightLines::new(syntax, theme());
            *cache = Some(Cached {
                syntax: syntax.name.clone(),
                lines: Vec::new(),
                spans: Vec::new(),
                state: h.state(),
            });
        }
        let c = cache.as_mut().expect("cache initialised above");
        let (hs, ps) = c.state.clone();
        let mut h = HighlightLines::from_state(theme(), hs, ps);
        for line in &complete[c.lines.len()..] {
            c.spans.push(spans(&mut h, line));
            c.lines.push(line.to_string());
        }
        c.state = h.state();
        // The final line may still be growing, so highlight it from a copy of the state.
        let (hs, ps) = c.state.clone();
        let mut h = HighlightLines::from_state(theme(), hs, ps);
        let mut out = c.spans.clone();
        out.push(spans(&mut h, last));
        out
    })
}

/// Highlighted spans per line of `code`, or `None` if the language isn't recognised.
pub fn code(code: &str, lang: &str) -> Option<Vec<Vec<Span<'static>>>> {
    let syntax = by_token(lang)?;
    let lines: Vec<&str> = code.split('\n').collect();
    Some(highlight_with(syntax, &lines))
}

/// Highlight diff lines (with their leading `+`/`-`/` ` marker removed) using the grammar for
/// `path`. Returns `None` if the file type isn't recognised.
pub fn diff(path: &str, lines: &[&str]) -> Option<Vec<Vec<Span<'static>>>> {
    let syntax = by_path(path)?;
    let mut h = HighlightLines::new(syntax, theme());
    Some(lines.iter().map(|l| spans(&mut h, l)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(spans: &[Span]) -> String {
        spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn highlights_known_languages_only() {
        let out = code("fn main() {\n    let x = 1;\n}", "rust").unwrap();
        assert_eq!(out.len(), 3);
        assert_eq!(text(&out[1]), "    let x = 1;");
        let colours: std::collections::HashSet<_> =
            out.iter().flatten().filter_map(|s| s.style.fg).collect();
        assert!(
            colours.len() > 2,
            "expected several colours, got {colours:?}"
        );
        assert!(code("x", "no-such-language").is_none());
        assert!(code("x", "").is_none());
        assert!(code("x", "ts").is_some());
        assert!(code("x", "sh").is_some());
    }

    #[test]
    fn incremental_matches_fresh() {
        let full = "/* a\n comment */\nlet s = \"str\";\nconst y = 2;";
        let fresh = {
            CACHE.with_borrow_mut(|c| *c = None);
            code(full, "js").unwrap()
        };
        CACHE.with_borrow_mut(|c| *c = None);
        let mut last = Vec::new();
        for end in 1..=full.len() {
            if full.is_char_boundary(end) {
                last = code(&full[..end], "js").unwrap();
            }
        }
        assert_eq!(last, fresh);
    }

    #[test]
    fn diff_by_path() {
        assert!(diff("src/main.rs", &["fn a() {}"]).is_some());
        assert!(diff("Dockerfile", &["FROM rust"]).is_some());
        assert!(diff("notes.unknownext", &["x"]).is_none());
    }
}
