use std::{
    borrow::Cow,
    sync::{
        OnceLock,
        atomic::{AtomicU8, Ordering},
    },
};

use ratatui::style::{Color, Modifier, Style};

/// Owl's amber, the colour of its eyes. Soft enough for a dark background, and strong enough
/// to read on a light one.
pub const ACCENT: Color = Color::Rgb(0xe3, 0xa8, 0x4f);

/// 0 until [`detect`] runs, then 1 for dark, 2 for light. `/theme` can change it mid-run.
static LIGHT: AtomicU8 = AtomicU8::new(0);

/// What the user chose: a saved `"theme"` in config.json or `/theme`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Choice {
    #[default]
    Auto,
    Light,
    Dark,
}

impl std::str::FromStr for Choice {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Ok(Self::Auto),
            "light" => Ok(Self::Light),
            "dark" => Ok(Self::Dark),
            other => Err(format!("`{other}` isn't a theme: use light, dark or auto")),
        }
    }
}

impl Choice {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }
}

static SAVED: OnceLock<Choice> = OnceLock::new();

/// The theme saved in config.json. Call it before [`detect`]; `LUMO_THEME` still wins.
pub fn prefer(choice: Choice) {
    let _ = SAVED.set(choice);
}

/// Whether the terminal's background is light. Dark until [`detect`] says otherwise.
pub fn light() -> bool {
    // Owl is dark only. The light palette stays in the code, for Lumo Code's own tests.
    cfg!(test) && LIGHT.load(Ordering::Relaxed) == 2
}

/// Switch the palette now. Text already drawn keeps its colours.
pub fn set_light(light: bool) {
    LIGHT.store(if light { 2 } else { 1 }, Ordering::Relaxed);
}

/// Pick one palette for the run. Call it before anything is drawn, and, when it should
/// ask the terminal, with raw mode on and nothing else reading the input yet.
///
/// In order: `LUMO_THEME`, the saved theme, `COLORFGBG`, the terminal's answer to OSC 11, and
/// last, on macOS, whether the system is in light or dark mode. Many terminals follow it, and
/// it's a better guess than always dark.
pub fn detect(ask: bool) {
    // Asking waits for the terminal, up to half a second when it doesn't answer, so once a run:
    // the welcome and the session both start here.
    static ASKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !cfg!(test) {
        // Owl: always the dark palette, and the terminal is never asked what its background is.
        set_light(false);
        return;
    }
    if ask && ASKED.swap(true, Ordering::Relaxed) {
        return;
    }
    set_light(resolve(Choice::Auto, ask));
}

/// The palette for `choice`, working it out when it's `Auto`.
pub fn resolve(choice: Choice, ask: bool) -> bool {
    let chosen = match choice {
        Choice::Auto => from_env_var().or(match SAVED.get().copied().unwrap_or_default() {
            Choice::Light => Some(true),
            Choice::Dark => Some(false),
            Choice::Auto => None,
        }),
        Choice::Light => Some(true),
        Choice::Dark => Some(false),
    };
    chosen
        .or_else(from_colorfgbg)
        .or_else(|| if ask { ask_terminal() } else { None })
        .or_else(system_light)
        .unwrap_or(false)
}

/// A fresh guess for `/theme auto` mid-run, when the terminal can't be asked any more.
pub fn guess() -> bool {
    from_env_var()
        .or_else(from_colorfgbg)
        .or_else(system_light)
        .unwrap_or(false)
}

#[cfg(target_os = "macos")]
fn system_light() -> Option<bool> {
    // `AppleInterfaceStyle` is "Dark" in dark mode and missing in light mode. When the
    // appearance follows the time of day it's still set at the moment it reads dark.
    let out = std::process::Command::new("defaults")
        .args(["read", "-g", "AppleInterfaceStyle"])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    Some(
        !String::from_utf8_lossy(&out.stdout)
            .trim()
            .eq_ignore_ascii_case("dark"),
    )
}

#[cfg(not(target_os = "macos"))]
fn system_light() -> Option<bool> {
    None
}

/// `LUMO_THEME=light|dark`.
fn from_env_var() -> Option<bool> {
    match std::env::var("LUMO_THEME")
        .ok()?
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "light" => Some(true),
        "dark" => Some(false),
        _ => None,
    }
}

/// `COLORFGBG` ("fg;bg", set by some terminals; a bg of 7 or 9 to 15 is light).
fn from_colorfgbg() -> Option<bool> {
    let v = std::env::var("COLORFGBG").ok()?;
    let bg: u8 = v.rsplit(';').next()?.trim().parse().ok()?;
    Some(bg == 7 || (9..=15).contains(&bg))
}

#[cfg(unix)]
fn ask_terminal() -> Option<bool> {
    use std::io::{IsTerminal, Write};
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return None;
    }
    let mut out = std::io::stdout();
    // OSC 11 asks for the background colour; a terminal that knows answers with
    // `ESC ] 11 ; rgb:RRRR/GGGG/BBBB` and BEL or ESC \. One that doesn't says nothing. DA1
    // (`ESC [ c`) follows it: nearly every terminal answers that, and in order, so its reply
    // marks the end of whatever the colour query got. Stopping any earlier leaves a late colour
    // reply in the input, where it reads as typed text.
    out.write_all(b"\x1b]11;?\x07\x1b[c").ok()?;
    out.flush().ok()?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
    let mut reply = Vec::new();
    while !has_da1_reply(&reply) && reply.len() < 1024 {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            break;
        }
        let mut fd = libc::pollfd {
            fd: 0,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd, and a count of one.
        let ready = unsafe { libc::poll(&mut fd, 1, left.as_millis().max(1) as i32) };
        if ready <= 0 {
            break;
        }
        let mut buf = [0u8; 64];
        // SAFETY: reads at most buf.len() bytes into buf.
        let n = unsafe { libc::read(0, buf.as_mut_ptr().cast(), buf.len()) };
        if n <= 0 {
            break;
        }
        reply.extend_from_slice(&buf[..n as usize]);
    }
    is_light_reply(&String::from_utf8_lossy(&reply))
}

/// Whether `input` holds a DA1 reply, `ESC [ ? <params> c`.
fn has_da1_reply(input: &[u8]) -> bool {
    input.windows(3).enumerate().any(|(i, w)| {
        w == b"\x1b[?"
            && input[i + 3..]
                .iter()
                .find(|b| !(b.is_ascii_digit() || **b == b';'))
                .is_some_and(|b| *b == b'c')
    })
}

#[cfg(not(unix))]
fn ask_terminal() -> Option<bool> {
    None
}

/// Whether an OSC 11 reply (`rgb:RRRR/GGGG/BBBB`, 1 to 4 hex digits each) is a light colour.
fn is_light_reply(reply: &str) -> Option<bool> {
    let rest = reply.split("rgb:").nth(1)?;
    let mut parts = rest.split('/');
    let mut channel = || {
        let hex: String = parts
            .next()?
            .chars()
            .take_while(char::is_ascii_hexdigit)
            .collect();
        let max = 16f64.powi(hex.len() as i32) - 1.0;
        (!hex.is_empty()).then(|| u32::from_str_radix(&hex, 16).ok().map(|v| v as f64 / max))?
    };
    let (r, g, b) = (channel()?, channel()?, channel()?);
    Some(0.299 * r + 0.587 * g + 0.114 * b > 0.5)
}

const fn rgb(c: u32) -> Color {
    Color::Rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

/// `dark` on a dark terminal, `light` on a light one.
fn pick(dark: u32, light_: u32) -> Color {
    rgb(if light() { light_ } else { dark })
}

pub fn accent_soft() -> Color {
    pick(0xf2cd8a, 0x8a5a00)
}
pub fn ok() -> Color {
    pick(0xa6e3a1, 0x2e7d32)
}
pub fn err() -> Color {
    pick(0xf38ba8, 0xc62828)
}
pub fn warn() -> Color {
    pick(0xfab387, 0xb35c00)
}
/// Plain text: near white on the dark theme, near black on the light one.
pub fn text() -> Color {
    pick(0xfafafa, 0x15151c)
}

pub fn muted_fg() -> Color {
    pick(0x9399b2, 0x5c6070)
}
pub fn code() -> Color {
    pick(0xf9e2af, 0x8a5a00)
}
pub fn inline_code() -> Color {
    pick(0x89dceb, 0x0b62a6)
}
pub fn diff_add() -> Color {
    pick(0xa6e3a1, 0x1a7f4b)
}
pub fn diff_del() -> Color {
    pick(0xf38ba8, 0xc0392b)
}
pub fn diff_add_bg() -> Color {
    pick(0x162e22, 0xd3f0de)
}
pub fn diff_del_bg() -> Color {
    pick(0x3a1c20, 0xfadcdc)
}
pub fn diff_hunk() -> Color {
    pick(0x89b4fa, 0x2f6fdb)
}
/// Text on a solid `ok()` or `err()` chip.
pub fn on_chip() -> Color {
    pick(0x14141a, 0xffffff)
}

/// The fill behind a button: a little off the terminal's background.
pub fn surface() -> Color {
    pick(0x313244, 0xe4e6ee)
}

pub fn muted() -> Style {
    Style::default().fg(muted_fg())
}

pub fn accent() -> Style {
    Style::default().fg(ACCENT)
}

pub fn bold() -> Style {
    Style::default().add_modifier(Modifier::BOLD)
}

/// What the spinner says, one per turn, from a point in the list that differs by session. Owl
/// themed and in plain words, with the odd plain one; short enough to leave room for the timer
/// on a narrow terminal.
pub const WORKING: &[&str] = &[
    "Working",
    "Hooting softly",
    "Looking it over",
    "Ruffling feathers",
    "Perched and thinking",
    "Thinking",
    "Swivelling my head",
    "Eyes wide open",
    "Reading carefully",
    "Spotting the problem",
    "Swooping in on a fix",
    "Hunting for clues",
    "Up late for you",
    "Night-shift thinking",
    "Blinking slowly",
    "Fluffing up",
    "Listening closely",
    "Gliding through your files",
    "Gathering twigs",
    "Building the nest",
    "Preening the details",
    "Tidying the nest",
    "Who's got the answer?",
    "Wise-owl thinking",
    "Counting the stars",
    "Mulling it over",
    "Digging into it",
    "Putting it together",
    "Double-checking",
    "Taking a closer look",
    "Sorting things out",
    "Peeking inside",
    "Making a plan",
    "Trying something out",
    "Testing it out",
    "Minding the details",
    "Landing the fix",
    "Almost there",
    "Moonlit pondering",
    "Wings tucked, thinking",
];

pub const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// Friendly names for built-in tools; others show their raw name.
pub fn tool_label(name: &str) -> Cow<'static, str> {
    match name {
        "filesystem__fs_read" => "Read".into(),
        "filesystem__fs_write" => "Write".into(),
        "filesystem__fs_edit" => "Edit".into(),
        "filesystem__fs_search" => "Search".into(),
        "bash__run" => "Bash".into(),
        "web__fetch" => "Fetch".into(),
        "user__shell" => "Shell".into(),
        "agent__explore" => "Explore".into(),
        "user__ask" => "Asked".into(),
        // An MCP server's tool, `mcp-<server>__<tool>`: "grafana·list_rules".
        other if other.starts_with("mcp-") && other.contains("__") => {
            other["mcp-".len()..].replacen("__", "·", 1).into()
        }
        other if other.contains("__") => other.replace("__", "·").into(),
        other => other.to_owned().into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_terminals_background_reply() {
        // White and black, as macOS Terminal and iTerm2 answer, in 4 and 2 digit forms.
        assert_eq!(is_light_reply("\x1b]11;rgb:ffff/ffff/ffff\x07"), Some(true));
        assert_eq!(
            is_light_reply("\x1b]11;rgb:0000/0000/0000\x1b\\"),
            Some(false)
        );
        assert_eq!(is_light_reply("\x1b]11;rgb:f5/f2/ff\x07"), Some(true));
        assert_eq!(
            is_light_reply("\x1b]11;rgb:1e1e/1e1e/2e2e\x07"),
            Some(false)
        );
        // A mid purple, as the dark theme's own background would be.
        assert_eq!(is_light_reply("rgb:0b0a/0a0a/1010"), Some(false));
        assert_eq!(is_light_reply("nonsense"), None);
        assert_eq!(is_light_reply("rgb:ff/ff"), None);
    }

    /// Reading stops at the DA1 reply, not at the first pause: a focus report or a slow colour
    /// reply before it must not end the read early.
    #[test]
    fn reads_until_the_da1_reply() {
        let input = b"\x1b[I\x1b]11;rgb:213d/2743/33e3\x1b\\";
        assert!(!has_da1_reply(input));
        assert!(!has_da1_reply(b"\x1b[?62;22"));
        let all = [&input[..], b"\x1b[?62;22c"].concat();
        assert!(has_da1_reply(&all));
        assert_eq!(is_light_reply(&String::from_utf8_lossy(&all)), Some(false));
        // A terminal without OSC 11 still answers DA1, so the read ends at once.
        assert!(has_da1_reply(b"\x1b[?1;2c"));
    }

    #[test]
    fn the_light_palette_is_darker_than_the_dark_one() {
        let lum = |c: Color| match c {
            Color::Rgb(r, g, b) => 0.299 * r as f64 + 0.587 * g as f64 + 0.114 * b as f64,
            _ => unreachable!(),
        };
        for (dark, light) in [
            (0xb9a8ffu32, 0x5436d6u32),
            (0x4cc38a, 0x1a8f5a),
            (0xf0b429, 0xb7791f),
            (0x8b8b99, 0x6b6685),
            (0xd7ba7d, 0x8a5a00),
            (0x9cdcfe, 0x0b62a6),
        ] {
            assert!(lum(rgb(light)) < lum(rgb(dark)), "{light:06x}");
        }
        // Diff backgrounds flip: dark tints for dark terminals, pale ones for light.
        assert!(lum(rgb(0xd3f0de)) > 128.0 && lum(rgb(0x162e22)) < 128.0);
    }

    #[test]
    fn working_phrases_are_short_and_the_cats_dont_repeat() {
        for p in WORKING {
            // "⠋ " before, " · 120s" after: room on a 40-column terminal.
            assert!(p.chars().count() <= 28, "{p:?} is too long");
        }
        let plain = ["Working", "Thinking"];
        let mut seen = std::collections::HashSet::new();
        for p in WORKING.iter().filter(|p| !plain.contains(p)) {
            assert!(seen.insert(p), "{p:?} is there twice");
        }
        assert!(seen.len() >= 30, "plenty of phrases");
    }

    #[test]
    fn theme_choices_parse() {
        assert_eq!("Light".parse::<Choice>(), Ok(Choice::Light));
        assert_eq!(" dark ".parse::<Choice>(), Ok(Choice::Dark));
        assert_eq!("".parse::<Choice>(), Ok(Choice::Auto));
        assert!("solarized".parse::<Choice>().is_err());
        for c in [Choice::Auto, Choice::Light, Choice::Dark] {
            assert_eq!(c.as_str().parse::<Choice>(), Ok(c));
        }
    }
}
