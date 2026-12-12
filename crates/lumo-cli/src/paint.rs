//! Colour for what the CLI prints, in the terminal UI's palette. Plain when stdout isn't a
//! terminal or `NO_COLOR` is set.

use std::fmt::Display;
use std::io::IsTerminal;
use std::sync::OnceLock;

pub(crate) type Rgb = (u8, u8, u8);

pub(crate) const ACCENT: Rgb = (0x8a, 0x6c, 0xff);
pub(crate) const SOFT: Rgb = (0xb9, 0xa8, 0xff);
pub(crate) const OK: Rgb = (0x4c, 0xc3, 0x8a);
pub(crate) const ERR: Rgb = (0xef, 0x5b, 0x5b);
pub(crate) const WARN: Rgb = (0xf0, 0xb4, 0x29);
pub(crate) const MUTED: Rgb = (0x8b, 0x8b, 0x99);
pub(crate) const CODE: Rgb = (0x9c, 0xdc, 0xfe);
pub(crate) const INFO: Rgb = (0x6c, 0x9e, 0xf8);
pub(crate) const INK: Rgb = (0x13, 0x12, 0x19);

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| colour_allowed() && std::io::stdout().is_terminal())
}

fn on_stderr() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| colour_allowed() && std::io::stderr().is_terminal())
}

fn colour_allowed() -> bool {
    std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
}

/// Colour for one stream: `out()` for stdout, `err()` for stderr.
#[derive(Clone, Copy)]
pub(crate) struct Painter(pub(crate) bool);

pub(crate) fn out() -> Painter {
    Painter(on())
}

pub(crate) fn err() -> Painter {
    Painter(on_stderr())
}

impl Painter {
    pub(crate) fn fg(self, c: Rgb, s: impl Display) -> String {
        if !self.0 {
            return s.to_string();
        }
        format!("\x1b[38;2;{};{};{}m{s}\x1b[39m", c.0, c.1, c.2)
    }

    pub(crate) fn bold(self, s: impl Display) -> String {
        if !self.0 {
            return s.to_string();
        }
        format!("\x1b[1m{s}\x1b[22m")
    }

    pub(crate) fn dim(self, s: impl Display) -> String {
        self.fg(MUTED, s)
    }

    /// `s` with links and `code` picked out. Plain output keeps the backticks.
    pub(crate) fn highlight(self, s: &str) -> String {
        if !self.0 {
            return s.to_string();
        }
        let mut out = String::new();
        for (i, part) in s.split('`').enumerate() {
            if i % 2 == 1 {
                out.push_str(&self.fg(CODE, part));
            } else {
                out.push_str(&self.links(part));
            }
        }
        out
    }

    fn links(self, s: &str) -> String {
        let mut out = String::new();
        let mut rest = s;
        while let Some(at) = ["https://", "http://"]
            .iter()
            .filter_map(|p| rest.find(p))
            .min()
        {
            out.push_str(&rest[..at]);
            let end = rest[at..]
                .find(char::is_whitespace)
                .map_or(rest.len(), |e| at + e);
            let link = rest[at..end].trim_end_matches(['.', ',', ')', ';', ':']);
            out.push_str(&self.fg(INFO, link));
            rest = &rest[at + link.len()..];
        }
        out.push_str(rest);
        out
    }
}

pub(crate) fn fg(c: Rgb, s: impl Display) -> String {
    out().fg(c, s)
}

pub(crate) fn bold(s: impl Display) -> String {
    out().bold(s)
}

pub(crate) fn dim(s: impl Display) -> String {
    out().dim(s)
}

/// `s` as a label on a block of colour, padded to `width`; bracketed when plain.
pub(crate) fn chip(c: Rgb, s: &str, width: usize) -> String {
    if !on() {
        return format!("{:<width$}", format!("[{s}]"));
    }
    let text = format!(" {s} ");
    let pad = width.saturating_sub(text.chars().count());
    format!(
        "\x1b[1;38;2;{};{};{};48;2;{};{};{}m{text}\x1b[0m{}",
        INK.0,
        INK.1,
        INK.2,
        c.0,
        c.1,
        c.2,
        " ".repeat(pad)
    )
}

/// The terminal's width, or no limit when the output goes elsewhere.
pub(crate) fn width() -> usize {
    if !std::io::stdout().is_terminal() {
        return usize::MAX;
    }
    crossterm::terminal::size().map_or(100, |(w, _)| w as usize)
}

/// `s` cut to `n` characters, with an ellipsis when it's cut.
pub(crate) fn cut(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    let mut out: String = s.chars().take(n.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlights_links_and_code_but_not_trailing_punctuation() {
        let p = Painter(true);
        let s = p.highlight("Get it at https://x.proton.me/a?b=1, then run `owl setup`.");
        assert_eq!(
            s,
            format!(
                "Get it at {}, then run {}.",
                p.fg(INFO, "https://x.proton.me/a?b=1"),
                p.fg(CODE, "owl setup")
            )
        );
        let plain = Painter(false).highlight("run `owl login` at https://a.b");
        assert_eq!(plain, "run `owl login` at https://a.b");
    }

    #[test]
    fn cuts_with_an_ellipsis() {
        assert_eq!(cut("abcdef", 4), "abc…");
        assert_eq!(cut("abc", 4), "abc");
    }
}
