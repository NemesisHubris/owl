//! A full-screen welcome before the session starts, with the cat: menus, a text field (hidden for
//! keys), and a spinner while something loads. `lumo` uses it to set up how it reaches a model.

use std::future::Future;
use std::io::Write;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use crossterm::cursor::{Hide, Show};
use crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEventKind, KeyModifiers,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::screen::{Frame, draw_fullscreen};
use crate::{splash, text, theme};

/// Widest the text runs, so paragraphs stay readable on a wide terminal.
const TEXT_WIDTH: usize = 72;

/// An option in a menu, with a line or two about it.
pub struct Choice<'a> {
    pub label: &'a str,
    pub detail: &'a str,
}

enum View<'a> {
    Menu(&'a [Choice<'a>], usize),
    Field {
        prompt: &'a str,
        value: &'a str,
        hidden: bool,
        default: &'a str,
    },
    Waiting(usize),
}

pub struct Welcome {
    started: Instant,
    last: Option<Frame>,
    on_screen: bool,
    notice: Option<String>,
}

impl Welcome {
    /// Nothing is drawn until the first step.
    pub fn new() -> Self {
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            leave();
            hook(info);
        }));
        Self {
            started: Instant::now(),
            last: None,
            on_screen: false,
            notice: None,
        }
    }

    /// Shown above the next step, in the warning colour.
    pub fn notice(&mut self, text: &str) {
        self.notice = Some(text.into());
    }

    /// Hand the terminal back, e.g. to sign in; the next step takes it again.
    pub fn pause(&mut self) {
        if self.on_screen {
            leave();
            self.on_screen = false;
        }
    }

    /// Pick one of `options`, starting on `default`. Esc cancels.
    pub fn choose(
        &mut self,
        title: &str,
        text: &str,
        options: &[Choice],
        default: usize,
    ) -> Result<usize> {
        let mut at = default.min(options.len().saturating_sub(1));
        loop {
            self.draw(title, text, View::Menu(options, at))?;
            let Some(key) = self.key()? else { continue };
            match key.code {
                KeyCode::Up | KeyCode::Char('k') | KeyCode::BackTab => {
                    at = at.checked_sub(1).unwrap_or(options.len() - 1);
                }
                KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => at = (at + 1) % options.len(),
                KeyCode::Enter => break,
                KeyCode::Char(c) if options.len() <= 9 => {
                    if let Some(n) = c.to_digit(10).map(|n| n as usize)
                        && (1..=options.len()).contains(&n)
                    {
                        at = n - 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        self.notice = None;
        Ok(at)
    }

    /// A line of text; Enter with nothing typed takes `default`, if there is one.
    pub fn ask(
        &mut self,
        title: &str,
        text: &str,
        prompt: &str,
        hidden: bool,
        default: &str,
    ) -> Result<String> {
        let mut value = String::new();
        loop {
            let view = View::Field {
                prompt,
                value: &value,
                hidden,
                default,
            };
            self.draw(title, text, view)?;
            match self.event()? {
                Some(Event::Paste(p)) => value.push_str(p.trim()),
                Some(Event::Key(k)) => match k.code {
                    KeyCode::Enter if !value.trim().is_empty() => break,
                    KeyCode::Enter if !default.is_empty() => {
                        value = default.into();
                        break;
                    }
                    KeyCode::Backspace => {
                        value.pop();
                    }
                    KeyCode::Char('u') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                        value.clear()
                    }
                    KeyCode::Char(c) if !k.modifiers.contains(KeyModifiers::CONTROL) => {
                        value.push(c)
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        self.notice = None;
        Ok(value.trim().to_string())
    }

    /// Run `work` with a spinner under `title`.
    pub async fn wait<T>(&mut self, title: &str, work: impl Future<Output = T>) -> Result<T> {
        self.wait_with(title, &Mutex::default(), work).await
    }

    /// Run `work` with a spinner under `title`, and `status` (which `work` updates) above it.
    pub async fn wait_with<T>(
        &mut self,
        title: &str,
        status: &Mutex<String>,
        work: impl Future<Output = T>,
    ) -> Result<T> {
        let mut work = std::pin::pin!(work);
        let mut tick = tokio::time::interval(Duration::from_millis(80));
        let mut spin = 0;
        loop {
            tokio::select! {
                out = &mut work => return Ok(out),
                _ = tick.tick() => {
                    let text = status.lock().map(|s| s.clone()).unwrap_or_default();
                    self.draw(title, &text, View::Waiting(spin))?;
                    spin += 1;
                }
            }
        }
    }

    fn draw(&mut self, title: &str, text: &str, view: View) -> Result<()> {
        if !self.on_screen {
            enter()?;
            self.on_screen = true;
            self.last = None;
        }
        let (w, h) = crate::size();
        let frame = splash::frame_at(self.started.elapsed());
        let rows = render(title, text, self.notice.as_deref(), &view, w, h, frame);
        draw_fullscreen(&mut std::io::stdout(), self.last.as_ref(), &rows, None)?;
        self.last = Some((rows, None));
        Ok(())
    }

    /// The next event within a frame's time, so the cat keeps moving. Esc and ctrl+c cancel.
    fn event(&mut self) -> Result<Option<Event>> {
        if !event::poll(Duration::from_millis(80))? {
            return Ok(None);
        }
        let event = event::read()?;
        match &event {
            Event::Key(k) if k.kind == KeyEventKind::Release => return Ok(None),
            Event::Key(k)
                if k.code == KeyCode::Esc
                    || (k.code == KeyCode::Char('c')
                        && k.modifiers.contains(KeyModifiers::CONTROL)) =>
            {
                bail!("setup cancelled")
            }
            Event::Resize(..) => self.last = None,
            _ => {}
        }
        Ok(Some(event))
    }

    fn key(&mut self) -> Result<Option<event::KeyEvent>> {
        Ok(match self.event()? {
            Some(Event::Key(k)) => Some(k),
            _ => None,
        })
    }
}

impl Default for Welcome {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Welcome {
    fn drop(&mut self) {
        self.pause();
    }
}

fn enter() -> Result<()> {
    enable_raw_mode()?;
    execute!(
        std::io::stdout(),
        EnterAlternateScreen,
        EnableBracketedPaste,
        Hide
    )?;
    Ok(())
}

fn leave() {
    let mut out = std::io::stdout();
    let _ = execute!(out, DisableBracketedPaste, Show, LeaveAlternateScreen);
    let _ = out.flush();
    let _ = disable_raw_mode();
}

/// The whole screen: the cat, the step, and a hint on the last row.
fn render(
    title: &str,
    body: &str,
    notice: Option<&str>,
    view: &View,
    width: usize,
    height: usize,
    frame: usize,
) -> Vec<Line<'static>> {
    let wrap = width.saturating_sub(4).clamp(20, TEXT_WIDTH);
    let mut lines = vec![Line::styled(title.to_string(), theme::bold())];
    for paragraph in body.split("\n\n").filter(|p| !p.trim().is_empty()) {
        lines.push(Line::default());
        lines.extend(paragraphs(paragraph, wrap, Style::default()));
    }
    if let Some(notice) = notice {
        lines.push(Line::default());
        lines.extend(paragraphs(notice, wrap, Style::default().fg(theme::warn())));
    }
    lines.push(Line::default());
    let hint = match view {
        View::Menu(options, at) => {
            for (i, option) in options.iter().enumerate() {
                let chosen = i == *at;
                let (marker, style) = if chosen {
                    ("❯ ", theme::accent().add_modifier(Modifier::BOLD))
                } else {
                    ("  ", Style::default())
                };
                lines.push(Line::from(vec![
                    Span::styled(marker, theme::accent()),
                    Span::styled(option.label.to_string(), style),
                ]));
                for detail in paragraphs(option.detail, wrap.saturating_sub(2), theme::muted()) {
                    let mut spans = vec![Span::raw("  ")];
                    spans.extend(detail.spans);
                    lines.push(Line::from(spans));
                }
                if !option.detail.is_empty() && i + 1 < options.len() {
                    lines.push(Line::default());
                }
            }
            "↑↓ move · enter choose · esc quit"
        }
        View::Field {
            prompt,
            value,
            hidden,
            default,
        } => {
            let shown = if *hidden {
                "•".repeat(value.chars().count())
            } else {
                value.to_string()
            };
            let mut spans = vec![
                Span::styled(format!("{prompt} "), theme::muted()),
                Span::styled("› ", theme::accent()),
                Span::raw(shown),
                Span::styled("▏", theme::accent()),
            ];
            if value.is_empty() && !default.is_empty() {
                spans.push(Span::styled(default.to_string(), theme::muted()));
            }
            lines.push(Line::from(spans));
            if value.is_empty() && !default.is_empty() {
                "enter keeps the suggestion · esc quit"
            } else {
                "enter continue · esc quit"
            }
        }
        View::Waiting(spin) => {
            lines.push(Line::styled(
                theme::SPINNER[spin % theme::SPINNER.len()].to_string(),
                theme::accent(),
            ));
            ""
        }
    };
    let mut rows = splash::screen(lines, width, height.saturating_sub(1), frame);
    rows.extend(splash::centre(
        vec![Line::styled(hint.to_string(), theme::muted())],
        width,
    ));
    rows
}

fn paragraphs(text: &str, width: usize, style: Style) -> Vec<Line<'static>> {
    text.split("\n\n")
        .enumerate()
        .flat_map(|(i, p)| {
            let mut out = if i > 0 { vec![Line::default()] } else { vec![] };
            let joined = p.split_whitespace().collect::<Vec<_>>().join(" ");
            out.extend(text::wrap(&Line::styled(joined, style), width));
            out
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(rows: &[Line]) -> String {
        rows.iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    const OPTIONS: &[Choice] = &[
        Choice {
            label: "Sign in with Proton and use Lumo",
            detail: "Needs a plan that includes the Lumo API.",
        },
        Choice {
            label: "Use your own API key",
            detail: "Claude, OpenAI, OpenRouter, or a model on this computer.",
        },
    ];

    #[test]
    fn a_menu_sits_under_the_cat_with_the_choice_marked() {
        let rows = render(
            "Welcome to Lumo Code",
            "How should it reach a model?",
            None,
            &View::Menu(OPTIONS, 1),
            100,
            40,
            0,
        );
        assert_eq!(rows.len(), 40);
        let text = plain(&rows);
        let cat = text.find('▀').expect("the cat is drawn on a big terminal");
        let title = text.find("Welcome to Lumo Code").unwrap();
        assert!(cat < title);
        assert!(text.contains("❯ Use your own API key"), "{text}");
        assert!(text.contains("  Sign in with Proton"));
        assert!(text.lines().last().unwrap().contains("esc quit"));
    }

    #[test]
    fn small_terminals_drop_the_cat_but_keep_the_step() {
        let rows = render("Title", "Body", None, &View::Menu(OPTIONS, 0), 50, 16, 0);
        let text = plain(&rows);
        assert!(!text.contains('▀'));
        assert!(text.contains("❯ Sign in with Proton"));
    }

    #[test]
    fn hidden_fields_show_dots_and_notices_show_up() {
        let view = View::Field {
            prompt: "API key",
            value: "sk-secret",
            hidden: true,
            default: "",
        };
        let rows = render("Key", "", Some("That key didn't work."), &view, 100, 40, 0);
        let text = plain(&rows);
        assert!(text.contains("API key › •••••••••"), "{text}");
        assert!(!text.contains("sk-secret"));
        assert!(text.contains("That key didn't work."));
    }

    #[test]
    fn long_text_wraps_to_a_readable_width() {
        let long = "word ".repeat(60);
        let rows = render("T", &long, None, &View::Waiting(0), 200, 60, 0);
        let widest = rows
            .iter()
            .filter(|l| plain(std::slice::from_ref(l)).contains("word"))
            .map(|l| plain(std::slice::from_ref(l)).trim().chars().count())
            .max()
            .unwrap();
        assert!(widest <= TEXT_WIDTH, "{widest}");
    }
}
