use std::borrow::Cow;

use ratatui::style::{Color, Modifier, Style};

/// Owl's amber, the colour of its eyes.
pub const ACCENT: Color = Color::Rgb(0xe3, 0xa8, 0x4f);

const fn rgb(c: u32) -> Color {
    Color::Rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

pub fn accent_soft() -> Color {
    rgb(0xf2cd8a)
}
pub fn ok() -> Color {
    rgb(0xa6e3a1)
}
pub fn err() -> Color {
    rgb(0xf38ba8)
}
pub fn warn() -> Color {
    rgb(0xfab387)
}
/// Plain text: near white.
pub fn text() -> Color {
    rgb(0xfafafa)
}

pub fn muted_fg() -> Color {
    rgb(0x9399b2)
}
pub fn code() -> Color {
    rgb(0xf9e2af)
}
pub fn inline_code() -> Color {
    rgb(0x89dceb)
}
pub fn diff_add() -> Color {
    rgb(0xa6e3a1)
}
pub fn diff_del() -> Color {
    rgb(0xf38ba8)
}
pub fn diff_add_bg() -> Color {
    rgb(0x162e22)
}
pub fn diff_del_bg() -> Color {
    rgb(0x3a1c20)
}
pub fn diff_hunk() -> Color {
    rgb(0x89b4fa)
}
/// Text on a solid `ok()` or `err()` chip.
pub fn on_chip() -> Color {
    rgb(0x14141a)
}

/// The fill behind a button: a little off the terminal's background.
pub fn surface() -> Color {
    rgb(0x313244)
}

/// The colour a tool's name is drawn in, so kinds of call can be told apart at a glance.
pub fn tool_color(name: &str) -> Color {
    match name {
        "filesystem__fs_read" => rgb(0x89b4fa),
        "filesystem__fs_write" | "filesystem__fs_edit" | "filesystem__notebook_edit" => {
            rgb(0xfab387)
        }
        "filesystem__fs_search" => rgb(0xcba6f7),
        "bash__run" | "user__shell" => rgb(0xf9e2af),
        "web__fetch" => rgb(0x94e2d5),
        "agent__explore" => ACCENT,
        "user__ask" => rgb(0xf5c2e7),
        n if n.starts_with("mcp-") => rgb(0xf5c2e7),
        n if n.contains("web") || n.contains("search") => rgb(0x94e2d5),
        _ => rgb(0x89dceb),
    }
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
        "todo__write" => "Tasks".into(),
        "filesystem__notebook_edit" => "Notebook".into(),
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
}
