//! The start-up splash: the pixel-art Owl drawn with half-block characters (two pixels per
//! cell), then a block of facts about the session.

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

use crate::text::line_width;
use crate::theme;

type Frame = [&'static str; 32];

/// The Owl, sitting on a branch: Owl's own pixel art, drawn with half-block characters. `.` is
/// transparent.
const PIXELS: Frame = [
    "........................",
    "..oo................oo..",
    "..obo..............obo..",
    ".obabo............obabo.",
    ".obabbo..........obbabo.",
    ".obbbbboooooooooobbbbbo.",
    "obbbbbbbbbbbbbbbbbbbbbbo",
    "obbbbbbbbbbbbbbbbbbbbbbo",
    "obbbfffffffoofffffffbbbo",
    "obbfyyyyyyffffyyyyyyfbbo",
    "obbfyzzzzyffffyzzzzyfbbo",
    "obbfyzppphyffyhpppzyfbbo",
    "obbfyzppppyffyppppzyfbbo",
    "obbfyzppppyffyppppzyfbbo",
    ".obfyzzzzyffffyzzzzyfbo.",
    ".obbfyyyyffffffyyyyfbbo.",
    ".obbbffffffkkffffffbbbo.",
    ".obbbbbbbfkkkkfbbbbbbbo.",
    "obsbbbbbbbbkkbbbbbbbbsbo",
    "obsblbclbclbblcblcblbsbo",
    "osssllclllcllclllcllssso",
    "osssbllllllccllllllbssso",
    "osssbclbllbllbllblcbssso",
    "osssbblllcllllclllbbssso",
    "obsssbbllllccllllbbsssbo",
    ".osssbbbllcllcllbbbssso.",
    ".ossbbbbbbllllbbbbbbsso.",
    "..oosbbbbbbbbbbbbbbsoo..",
    "...gggoobbggggbbooggg...",
    "..gggggbrrggggrrbggggg..",
    "rrrrrrrrrrrrrrrrrrrrrrrr",
    "dddddddddddeeddddddddddd",
];

const BLINK: Frame = [
    "........................",
    "..oo................oo..",
    "..obo..............obo..",
    ".obabo............obabo.",
    ".obabbo..........obbabo.",
    ".obbbbboooooooooobbbbbo.",
    "obbbbbbbbbbbbbbbbbbbbbbo",
    "obbbbbbbbbbbbbbbbbbbbbbo",
    "obbbfffffffoofffffffbbbo",
    "obbffffffffffffffffffbbo",
    "obbffffffffffffffffffbbo",
    "obbffffffffffffffffffbbo",
    "obbfooooooffffoooooofbbo",
    "obbffffffffffffffffffbbo",
    ".obffffffffffffffffffbo.",
    ".obbffffffffffffffffbbo.",
    ".obbbffffffkkffffffbbbo.",
    ".obbbbbbbfkkkkfbbbbbbbo.",
    "obsbbbbbbbbkkbbbbbbbbsbo",
    "obsblbclbclbblcblcblbsbo",
    "osssllclllcllclllcllssso",
    "osssbllllllccllllllbssso",
    "osssbclbllbllbllblcbssso",
    "osssbblllcllllclllbbssso",
    "obsssbbllllccllllbbsssbo",
    ".osssbbbllcllcllbbbssso.",
    ".ossbbbbbbllllbbbbbbsso.",
    "..oosbbbbbbbbbbbbbbsoo..",
    "...gggoobbggggbbooggg...",
    "..gggggbrrggggrrbggggg..",
    "rrrrrrrrrrrrrrrrrrrrrrrr",
    "dddddddddddeeddddddddddd",
];

const LOOK_LEFT: Frame = [
    "........................",
    "..oo................oo..",
    "..obo..............obo..",
    ".obabo............obabo.",
    ".obabbo..........obbabo.",
    ".obbbbboooooooooobbbbbo.",
    "obbbbbbbbbbbbbbbbbbbbbbo",
    "obbbbbbbbbbbbbbbbbbbbbbo",
    "obbbfffffffoofffffffbbbo",
    "obbfyyyyyyffffyyyyyyfbbo",
    "obbfyzzzzyffffyzzzzyfbbo",
    "obbfyppphzyffhpppzzyfbbo",
    "obbfyppppzyffppppzzyfbbo",
    "obbfyppppzyffppppzzyfbbo",
    ".obfyzzzzyffffyzzzzyfbo.",
    ".obbfyyyyffffffyyyyfbbo.",
    ".obbbffffffkkffffffbbbo.",
    ".obbbbbbbfkkkkfbbbbbbbo.",
    "obsbbbbbbbbkkbbbbbbbbsbo",
    "obsblbclbclbblcblcblbsbo",
    "osssllclllcllclllcllssso",
    "osssbllllllccllllllbssso",
    "osssbclbllbllbllblcbssso",
    "osssbblllcllllclllbbssso",
    "obsssbbllllccllllbbsssbo",
    ".osssbbbllcllcllbbbssso.",
    ".ossbbbbbbllllbbbbbbsso.",
    "..oosbbbbbbbbbbbbbbsoo..",
    "...gggoobbggggbbooggg...",
    "..gggggbrrggggrrbggggg..",
    "rrrrrrrrrrrrrrrrrrrrrrrr",
    "dddddddddddeeddddddddddd",
];

const LOOK_RIGHT: Frame = [
    "........................",
    "..oo................oo..",
    "..obo..............obo..",
    ".obabo............obabo.",
    ".obabbo..........obbabo.",
    ".obbbbboooooooooobbbbbo.",
    "obbbbbbbbbbbbbbbbbbbbbbo",
    "obbbbbbbbbbbbbbbbbbbbbbo",
    "obbbfffffffoofffffffbbbo",
    "obbfyyyyyyffffyyyyyyfbbo",
    "obbfyzzzzyffffyzzzzyfbbo",
    "obbfyzzppphffyzhpppyfbbo",
    "obbfyzzppppffyzppppyfbbo",
    "obbfyzzppppffyzppppyfbbo",
    ".obfyzzzzyffffyzzzzyfbo.",
    ".obbfyyyyffffffyyyyfbbo.",
    ".obbbffffffkkffffffbbbo.",
    ".obbbbbbbfkkkkfbbbbbbbo.",
    "obsbbbbbbbbkkbbbbbbbbsbo",
    "obsblbclbclbblcblcblbsbo",
    "osssllclllcllclllcllssso",
    "osssbllllllccllllllbssso",
    "osssbclbllbllbllblcbssso",
    "osssbblllcllllclllbbssso",
    "obsssbbllllccllllbbsssbo",
    ".osssbbbllcllcllbbbssso.",
    ".ossbbbbbbllllbbbbbbsso.",
    "..oosbbbbbbbbbbbbbbsoo..",
    "...gggoobbggggbbooggg...",
    "..gggggbrrggggrrbggggg..",
    "rrrrrrrrrrrrrrrrrrrrrrrr",
    "dddddddddddeeddddddddddd",
];

/// The sitting loop: each frame and how long it shows, in milliseconds. A blink early on, so it
/// shows while the splash is still up, then a look to each side.
const LOOP: [(&Frame, u128); 8] = [
    (&PIXELS, 1500),
    (&BLINK, 150),
    (&PIXELS, 1200),
    (&LOOK_LEFT, 900),
    (&PIXELS, 800),
    (&LOOK_RIGHT, 900),
    (&PIXELS, 1400),
    (&BLINK, 150),
];

fn colour(c: u8) -> Option<Color> {
    let (r, g, b) = match c {
        b'o' => (58, 44, 56),    // outline
        b'b' => (150, 112, 82),  // feathers
        b's' => (104, 76, 60),   // wing shadow
        b't' => (188, 148, 108), // feather highlight
        b'c' => (176, 136, 100), // belly marks
        b'a' => (226, 184, 140), // inside the ear tufts
        b'l' => (232, 214, 184), // chest
        b'f' => (214, 192, 158), // face disc
        b'y' => (255, 196, 64),  // eye ring
        b'z' => (214, 138, 30),  // iris
        b'p' => (14, 10, 18),    // pupil
        b'h' => (255, 255, 255), // shine
        b'k' => (244, 150, 48),  // beak
        b'g' => (226, 164, 58),  // feet
        b'r' => (96, 66, 46),    // branch
        b'd' => (64, 44, 34),    // branch shadow
        b'e' => (120, 86, 62),   // branch highlight
        _ => return None,
    };
    Some(Color::Rgb(r, g, b))
}

pub const LOGO_WIDTH: usize = PIXELS[0].len();
pub const LOGO_HEIGHT: usize = PIXELS.len() / 2;

/// Which step of the sitting loop shows `elapsed` into the splash.
pub fn frame_at(elapsed: std::time::Duration) -> usize {
    let total: u128 = LOOP.iter().map(|(_, ms)| ms).sum();
    let mut t = elapsed.as_millis() % total;
    LOOP.iter()
        .position(|(_, ms)| {
            let here = t < *ms;
            t = t.saturating_sub(*ms);
            here
        })
        .unwrap_or(0)
}

/// The owl at step `frame` of the sitting loop, `LOGO_WIDTH`×`LOGO_HEIGHT` cells.
fn drawn(frame: usize) -> Vec<Line<'static>> {
    let (rows, _) = LOOP[frame % LOOP.len()];
    let pixels: Vec<Vec<u8>> = rows.iter().map(|r| r.as_bytes().to_vec()).collect();
    half_blocks(&pixels)
}

/// Columns between the owl and the facts when they sit side by side.
const BESIDE_GAP: usize = 4;

/// The facts block plus the logo, padded with blank rows so it fills `rows` and sits in the
/// middle. The owl goes above the facts, or beside them on a short terminal, and is left out
/// when there isn't room for either.
pub fn screen(
    facts: Vec<Line<'static>>,
    width: usize,
    rows: usize,
    frame: usize,
) -> Vec<Line<'static>> {
    let facts_width = facts.iter().map(line_width).max().unwrap_or(0);
    let (w, h) = (LOGO_WIDTH, LOGO_HEIGHT);
    let mut body = Vec::new();
    if width >= w + 4 && rows >= h + facts.len() + 3 {
        body.extend(centre(drawn(frame), width));
        body.push(Line::default());
        body.extend(centre(facts, width));
    } else if width >= w + BESIDE_GAP + facts_width + 4 && rows >= h.max(facts.len()) + 2 {
        body.extend(centre(beside(drawn(frame), w, facts), width));
    } else {
        body.extend(centre(facts, width));
    }
    let spare = rows.saturating_sub(body.len());
    let top = spare / 2;
    let mut out = vec![Line::default(); top];
    out.extend(body);
    out.extend(std::iter::repeat_n(Line::default(), spare - top));
    out
}

/// The owl with the facts to its right, the facts centred against it.
fn beside(
    cat: Vec<Line<'static>>,
    cat_width: usize,
    facts: Vec<Line<'static>>,
) -> Vec<Line<'static>> {
    let height = cat.len().max(facts.len());
    let (cat_top, facts_top) = ((height - cat.len()) / 2, (height - facts.len()) / 2);
    let mut cat = std::iter::repeat_n(Line::default(), cat_top).chain(cat);
    let mut facts = std::iter::repeat_n(Line::default(), facts_top).chain(facts);
    (0..height)
        .map(|_| {
            let mut line = cat.next().unwrap_or_default();
            let fact = facts.next().unwrap_or_default();
            if !fact.spans.is_empty() {
                let pad = cat_width + BESIDE_GAP - line_width(&line);
                line.spans.push(Span::raw(" ".repeat(pad)));
                line.spans.extend(fact.spans);
            }
            line
        })
        .collect()
}

/// Two pixels per cell. A cell with both halves coloured is a lower half block on the upper
/// colour, never an upper one: terminals that take block glyphs from the font (Terminal.app among
/// them) draw them a little low, and an upper block then shows a sliver of its background along
/// the top of the cell, which across the owl reads as stray lines through the eyes and collar. A
/// lower block that sits low only nudges where the halves meet. Reverse video can't stand in for a
/// lower block over an empty top: some terminals paint the reversed default background a shade off
/// the window's. So a cell with only its top coloured keeps the upper block; those are almost all
/// outline, where a sliver of window shows least.
fn half_blocks(pixels: &[Vec<u8>]) -> Vec<Line<'static>> {
    pixels
        .chunks(2)
        .map(|pair| {
            let (top, bottom) = (&pair[0], &pair[1]);
            let spans: Vec<Span<'static>> = top
                .iter()
                .zip(bottom)
                .map(|(&t, &b)| match (colour(t), colour(b)) {
                    (None, None) => Span::raw(" "),
                    (Some(t), None) => Span::styled("▀", Style::default().fg(t)),
                    (None, Some(b)) => Span::styled("▄", Style::default().fg(b)),
                    // A background fills the line spacing that some terminals leave between rows.
                    (Some(t), Some(b)) if t == b => Span::styled(" ", Style::default().bg(t)),
                    (Some(t), Some(b)) => Span::styled("▄", Style::default().fg(b).bg(t)),
                })
                .collect();
            Line::from(merge(spans))
        })
        .collect()
}

/// Join neighbouring spans with the same style so each row is a handful of spans.
fn merge(spans: Vec<Span<'static>>) -> Vec<Span<'static>> {
    let mut out: Vec<Span<'static>> = Vec::new();
    for s in spans {
        match out.last_mut() {
            Some(last) if last.style == s.style => {
                last.content = format!("{}{}", last.content, s.content).into();
            }
            _ => out.push(s),
        }
    }
    let trailing_blank = out
        .last()
        .is_some_and(|s| s.style == Style::default() && s.content.trim().is_empty());
    if trailing_blank {
        out.pop();
    }
    out
}

/// `[Label]   value` rows, with the values aligned.
pub fn facts(rows: Vec<(&str, Vec<Span<'static>>)>) -> Vec<Line<'static>> {
    let label_w = rows.iter().map(|(l, _)| l.len() + 2).max().unwrap_or(0) + 3;
    rows.into_iter()
        .map(|(label, value)| {
            let mut spans = vec![Span::styled(
                format!("{:<label_w$}", format!("[{label}]")),
                theme::muted(),
            )];
            spans.extend(value);
            Line::from(spans)
        })
        .collect()
}

/// Indent every line by the same amount so the widest is centred in `width`.
pub fn centre(lines: Vec<Line<'static>>, width: usize) -> Vec<Line<'static>> {
    let widest = lines.iter().map(line_width).max().unwrap_or(0);
    let pad = width.saturating_sub(widest) / 2;
    lines
        .into_iter()
        .map(|mut l| {
            if pad > 0 && !l.spans.is_empty() {
                l.spans.insert(0, Span::raw(" ".repeat(pad)));
            }
            l
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_are_rectangular_and_even() {
        assert_eq!(PIXELS.len() % 2, 0);
        for (frame, _) in LOOP {
            assert!(frame.iter().all(|r| r.len() == LOGO_WIDTH));
            for c in frame.iter().flat_map(|r| r.bytes()) {
                assert!(
                    c == b'.' || colour(c).is_some(),
                    "unknown pixel {:?}",
                    c as char
                );
            }
        }
        for frame in 0..LOOP.len() {
            let rows = drawn(frame);
            assert_eq!(rows.len(), LOGO_HEIGHT);
            assert!(rows.iter().all(|r| line_width(r) <= LOGO_WIDTH));
        }
    }

    /// The cell rows where `frame` differs from the owl sitting still.
    fn changed_rows(frame: usize) -> Vec<usize> {
        let (still, moved) = (drawn(0), drawn(frame));
        (0..LOGO_HEIGHT).filter(|&i| still[i] != moved[i]).collect()
    }

    #[test]
    fn a_blink_or_a_look_only_changes_the_eyes() {
        for frame in [1, 3, 5] {
            let changed = changed_rows(frame);
            assert!(!changed.is_empty(), "frame {frame}");
            assert!(
                changed.iter().all(|r| (4..=8).contains(r)),
                "{frame}: {changed:?}"
            );
        }
    }

    #[test]
    fn blinks_are_short_and_rare() {
        use std::time::Duration;
        let shut = (0..60_000u64)
            .step_by(10)
            .filter(|&ms| matches!(frame_at(Duration::from_millis(ms)), 1 | 7))
            .count();
        assert_eq!(frame_at(Duration::ZERO), 0);
        assert!((100..300).contains(&shut), "{shut} of 6000 samples shut");
    }

    #[test]
    fn screen_fills_the_rows_it_is_given() {
        let facts = vec![Line::raw("a"), Line::raw("b")];
        assert_eq!(screen(facts.clone(), 120, 60, 0).len(), 60);
        assert_eq!(screen(facts.clone(), 120, 20, 0).len(), 20);
        // Too small for any owl: just the facts.
        assert_eq!(screen(facts, 20, 4, 0).len(), 4);
    }

    #[test]
    fn a_short_wide_screen_puts_the_cat_beside_the_facts() {
        let facts: Vec<Line> = (0..8).map(|i| Line::raw(format!("fact {i}"))).collect();
        let out = screen(facts.clone(), 100, 20, 0);
        assert_eq!(out.len(), 20);
        let text: Vec<String> = out
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        let with_fact = text.iter().filter(|l| l.contains("fact")).count();
        assert_eq!(with_fact, 8);
        let fact_0 = text.iter().position(|l| l.contains("fact 0")).unwrap();
        assert!(has_owl(&out[fact_0]), "the owl should be on the same rows");
        assert!(out.iter().all(|l| line_width(l) <= 100));
        // Narrow and short: no room either way.
        let text_only = screen(facts, 30, 20, 0);
        assert!(!text_only.iter().any(has_owl));
    }

    fn has_owl(line: &Line) -> bool {
        line.spans
            .iter()
            .any(|s| s.style.fg.is_some() || s.style.bg.is_some())
    }

    #[test]
    fn mixed_cells_use_lower_blocks() {
        for frame in 0..LOOP.len() {
            for s in drawn(frame).iter().flat_map(|r| &r.spans) {
                if s.style.fg.is_some() && s.style.bg.is_some() {
                    assert!(s.content.chars().all(|c| c == '▄'), "{:?}", s.content);
                }
            }
        }
    }

    #[test]
    fn solid_cells_are_drawn_with_a_background() {
        for row in drawn(0) {
            for s in row.spans {
                assert!(!s.content.contains('█'), "{:?}", s.content);
                if s.content.trim().is_empty() && s.style.bg.is_some() {
                    assert_eq!(s.style.fg, None);
                }
            }
        }
    }
}
