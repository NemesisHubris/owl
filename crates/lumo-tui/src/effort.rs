//! `/effort`: a slider for how hard the model thinks, like Claude Code's. Left and right move,
//! enter keeps the level for later sessions too, `s` for this session only, esc cancels. Owl
//! addition.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::theme;

pub const LEVELS: [&str; 6] = ["off", "low", "medium", "high", "xhigh", "max"];

const NOTES: [&str; 6] = [
    "No extra thinking: quickest, fewest tokens",
    "A little thinking: quick answers, simple work",
    "Balanced: the usual choice",
    "More thinking: better on harder problems, slower",
    "A lot of thinking: hard bugs and design, slower",
    "The most thinking allowed: slowest, heaviest on limits",
];

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Stay,
    Cancel,
    /// Use this level; `keep` also saves it as the default for new sessions.
    Apply {
        level: &'static str,
        keep: bool,
    },
}

pub struct Effort {
    at: usize,
    /// The width of the last frame, to find which level a click is on.
    width: std::cell::Cell<usize>,
}

impl Effort {
    /// Opens on `current` (a level name), or on "medium".
    pub fn new(current: Option<&str>) -> Self {
        let current = match current {
            Some("minimal") => Some("low"),
            c => c,
        };
        Self {
            at: current
                .and_then(|c| LEVELS.iter().position(|l| *l == c))
                .unwrap_or(2),
            width: Default::default(),
        }
    }

    pub fn on_key(&mut self, k: KeyEvent) -> Outcome {
        if k.kind == KeyEventKind::Release {
            return Outcome::Stay;
        }
        let level = LEVELS[self.at];
        match k.code {
            KeyCode::Esc | KeyCode::Char('q') => Outcome::Cancel,
            KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => Outcome::Cancel,
            KeyCode::Left | KeyCode::Char('h') | KeyCode::Down | KeyCode::Char('j') => {
                self.at = self.at.saturating_sub(1);
                Outcome::Stay
            }
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Up | KeyCode::Char('k') => {
                self.at = (self.at + 1).min(LEVELS.len() - 1);
                Outcome::Stay
            }
            KeyCode::Home => {
                self.at = 0;
                Outcome::Stay
            }
            KeyCode::End => {
                self.at = LEVELS.len() - 1;
                Outcome::Stay
            }
            KeyCode::Char('s') => Outcome::Apply { level, keep: false },
            KeyCode::Enter => Outcome::Apply { level, keep: true },
            _ => Outcome::Stay,
        }
    }

    /// A click at `row` (from the panel's top) and `col`: on a level's name or the track it moves
    /// the slider there; `true` if that level was already the chosen one (a second click applies
    /// it, like enter).
    pub fn click(&mut self, row: usize, col: usize) -> bool {
        if !(3..=4).contains(&row) {
            return false;
        }
        let cell = 10;
        let total = cell * LEVELS.len();
        let pad = (self.width.get().saturating_sub(total) / 2).max(2);
        let Some(x) = col.checked_sub(pad) else {
            return false;
        };
        if x >= total {
            return false;
        }
        let level = x / cell;
        let same = level == self.at;
        self.at = level;
        same
    }

    pub fn render(&self, width: usize) -> Vec<Line<'static>> {
        let width = width.max(50);
        self.width.set(width);
        // Each label sits in a cell this wide; the track runs through the cells' middles.
        let cell = 10;
        let total = cell * LEVELS.len();
        let pad = (width.saturating_sub(total) / 2).max(2);
        let indent = " ".repeat(pad);
        let mid = |i: usize| i * cell + cell / 2;
        let mut track = vec!['─'; total];
        track[mid(self.at)] = '▲';
        let track: String = track.into_iter().collect();
        let labels: String = LEVELS
            .iter()
            .map(|l| format!("{l:^cell$}"))
            .collect::<String>();
        let ends = format!("{:<half$}{:>half$}", "Faster", "Smarter", half = total / 2);
        let mut label_spans = vec![Span::raw(indent.clone())];
        for (i, l) in LEVELS.iter().enumerate() {
            let style = if i == self.at {
                theme::accent().add_modifier(Modifier::BOLD)
            } else {
                theme::muted()
            };
            label_spans.push(Span::styled(format!("{l:^cell$}"), style));
        }
        let _ = labels;
        vec![
            Line::styled("▔".repeat(width), theme::accent()),
            Line::styled("  Effort", theme::bold().fg(theme::ACCENT)),
            Line::styled(format!("{indent}{ends}"), theme::muted()),
            Line::from(vec![
                Span::raw(indent.clone()),
                Span::styled(track, Style::default().fg(theme::accent_soft())),
            ]),
            Line::from(label_spans),
            Line::styled(
                format!("{indent}{:^total$}", NOTES[self.at]),
                theme::muted(),
            ),
            Line::styled(
                "  ←/→ to adjust · s to use this session only · enter to save · esc to cancel",
                theme::muted(),
            ),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(c: KeyCode) -> KeyEvent {
        KeyEvent::new(c, KeyModifiers::NONE)
    }

    #[test]
    fn the_slider_moves_and_applies_for_the_session_or_for_keeps() {
        let mut e = Effort::new(Some("high"));
        assert_eq!(e.on_key(key(KeyCode::Right)), Outcome::Stay);
        assert_eq!(
            e.on_key(key(KeyCode::Enter)),
            Outcome::Apply {
                level: "xhigh",
                keep: true
            }
        );
        e.on_key(key(KeyCode::Left));
        e.on_key(key(KeyCode::Left));
        e.on_key(key(KeyCode::Left));
        e.on_key(key(KeyCode::Left));
        e.on_key(key(KeyCode::Left));
        e.on_key(key(KeyCode::Left));
        assert_eq!(
            e.on_key(key(KeyCode::Char('s'))),
            Outcome::Apply {
                level: "off",
                keep: false
            }
        );
        assert_eq!(e.on_key(key(KeyCode::Esc)), Outcome::Cancel);
        assert_eq!(Effort::new(None).at, 2, "medium without a level set");
        assert_eq!(Effort::new(Some("minimal")).at, 1);
    }

    #[test]
    fn the_marker_sits_under_the_chosen_level() {
        let e = Effort::new(Some("max"));
        let rows = e.render(100);
        let track = rows[3].to_string();
        let labels = rows[4].to_string();
        let marker = track.chars().position(|c| c == '▲').unwrap();
        let at = labels.find("max").unwrap();
        assert!(
            (marker as isize - (at as isize + 1)).abs() <= 1,
            "{track}\n{labels}"
        );
        assert!(rows[5].to_string().contains("most thinking"));
    }
}
