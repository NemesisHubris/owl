//! `/vet`'s report as transcript rows: what was looked at, then what was found, grouped by area.

use std::path::Path;

use lumo_core::vet::{Level, Report};
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use crate::text::sanitize;
use crate::theme;

/// The rows for `report`, with paths under `root` and `home` shortened.
pub fn lines(report: &Report, root: &Path, home: &Path) -> Vec<Line<'static>> {
    let short = |s: &str| {
        let s = s.replace(&format!("{}/", root.display()), "");
        sanitize(&s.replace(&home.display().to_string(), "~"))
    };
    let count = |level| report.findings.iter().filter(|f| f.level == level).count();
    let tally: Vec<String> = [
        (Level::Problem, "problem", "problems"),
        (Level::Warning, "warning", "warnings"),
        (Level::Tidy, "to tidy", "to tidy"),
    ]
    .into_iter()
    .filter_map(|(level, one, many)| match count(level) {
        0 => None,
        1 => Some(format!("1 {one}")),
        n => Some(format!("{n} {many}")),
    })
    .collect();
    let mut out = vec![Line::from(vec![
        Span::styled("Vet", theme::bold()),
        Span::styled(
            if tally.is_empty() {
                "  all good".to_string()
            } else {
                format!("  {}", tally.join(" · "))
            },
            theme::muted(),
        ),
    ])];
    let label_w = report
        .checked
        .iter()
        .map(|(a, _)| a.title().len())
        .max()
        .unwrap_or(0);
    for (area, line) in &report.checked {
        out.push(Line::from(vec![
            Span::raw(format!("  {:<label_w$}  ", area.title())),
            Span::styled(line.clone(), theme::muted()),
        ]));
    }
    let mut current = None;
    for f in &report.findings {
        if current != Some(f.area) {
            current = Some(f.area);
            out.push(Line::default());
            out.push(Line::styled(f.area.title(), theme::bold()));
        }
        let (mark, colour) = match f.level {
            Level::Problem => ("✗ ", Style::default().fg(theme::err())),
            Level::Warning => ("! ", Style::default().fg(theme::warn())),
            Level::Tidy => ("· ", theme::muted()),
        };
        out.push(Line::from(vec![
            Span::styled(format!("  {mark}"), colour),
            Span::raw(short(&f.message)),
        ]));
        out.push(Line::styled(format!("    {}", f.fix), theme::muted()));
    }
    if report.findings.is_empty() {
        out.push(Line::default());
        out.push(Line::styled("Nothing to fix.", theme::muted()));
    }
    if !report.findings.is_empty() {
        out.push(Line::default());
        out.push(Line::styled(
            "/vet fix has the agent fix these; it asks before removing anything",
            theme::muted(),
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumo_core::vet::{Area, Finding};

    fn plain(lines: &[Line]) -> String {
        lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn findings_are_grouped_with_their_fixes_and_short_paths() {
        let report = Report {
            checked: vec![
                (Area::Config, "2 files read".into()),
                (
                    Area::Skills,
                    "3 of your own · 1 loaded in the last 30 days".into(),
                ),
            ],
            findings: vec![
                Finding {
                    level: Level::Problem,
                    area: Area::Config,
                    message: "/home/me/.lumo/providers.json isn't valid JSON".into(),
                    fix: "fix the syntax".into(),
                    path: None,
                },
                Finding {
                    level: Level::Tidy,
                    area: Area::Skills,
                    message: "`old` in /work/app/.lumo/skills/old wasn't loaded".into(),
                    fix: "remove it if you don't need it".into(),
                    path: None,
                },
            ],
        };
        let text = plain(&lines(
            &report,
            Path::new("/work/app"),
            Path::new("/home/me"),
        ));
        assert_eq!(
            text,
            "Vet  1 problem · 1 to tidy\n\
             \x20 Config  2 files read\n\
             \x20 Skills  3 of your own · 1 loaded in the last 30 days\n\
             \n\
             Config\n\
             \x20 ✗ ~/.lumo/providers.json isn't valid JSON\n\
             \x20   fix the syntax\n\
             \n\
             Skills\n\
             \x20 · `old` in .lumo/skills/old wasn't loaded\n\
             \x20   remove it if you don't need it\n\
             \n\
             /vet fix has the agent fix these; it asks before removing anything"
        );
    }

    #[test]
    fn a_clean_setup_says_so() {
        let report = Report {
            checked: vec![(Area::Memory, "2 KB".into())],
            findings: vec![],
        };
        let text = plain(&lines(&report, Path::new("/r"), Path::new("/h")));
        assert_eq!(text, "Vet  all good\n  Memory  2 KB\n\nNothing to fix.");
    }
}
