//! Output styles (`/output-style`): a few lines added to the system prompt that change how the
//! model answers (how much it explains, whether it teaches) without changing what it can do.
//! Three come with Owl; your own are Markdown files in `$LUMO_HOME/output-styles/` and
//! `.lumo/output-styles/` in the project (the file name is the style's name). Owl addition.

use std::path::{Path, PathBuf};

/// The longest style text taken from a file, in characters.
const MAX_CHARS: usize = 8000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Style {
    pub name: String,
    pub description: String,
    /// `built in`, `yours` or `project`.
    pub source: &'static str,
}

const BUILT_IN: &[(&str, &str, &str)] = &[
    ("default", "Owl's usual replies", ""),
    (
        "concise",
        "Very short: the answer or the change, nothing else",
        "Output style: concise. Lead with the answer or the result. Leave out background, \
         alternatives and recaps unless they change what the user should do. One short paragraph \
         or a few bullets is the usual size. Code, commands, paths and errors stay exact.",
    ),
    (
        "explanatory",
        "Adds short notes on why: the choices and the codebase's patterns",
        "Output style: explanatory. While you work, add a short \"Why\" note (one to three \
         sentences) when you make a choice that has a real alternative, or when the codebase \
         follows a pattern the user would benefit from knowing. Say what you saw in the code, not \
         general advice. Keep the notes out of the code itself and keep the rest of the reply as \
         short as usual.",
    ),
    (
        "learning",
        "Teaches as you go and leaves small pieces for you to write",
        "Output style: learning. The user wants to learn the code as it is changed. Explain the \
         approach before changing anything, in a few sentences. For a piece of real design \
         (a choice of structure, a rule, a name), leave a clearly marked small function or block \
         with a `TODO(you)` comment and a one-line description, stop, and ask the user to write \
         it; carry on after they have. Do the routine parts yourself. Be encouraging and exact; \
         never invent facts about the code.",
    ),
];

fn valid(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 40
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn dirs(root: &Path, home: &Path) -> [(PathBuf, &'static str); 2] {
    [
        (home.join("output-styles"), "yours"),
        (root.join(".lumo").join("output-styles"), "project"),
    ]
}

/// The text of a style file: the first line is its description when it starts with `# `.
fn read(path: &Path) -> Option<(String, String)> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > 256 * 1024 {
        return None;
    }
    let raw = std::fs::read_to_string(path).ok()?;
    let text: String = raw.trim().chars().take(MAX_CHARS).collect();
    if text.is_empty() {
        return None;
    }
    let first = text.lines().next().unwrap_or("");
    let description = first.strip_prefix("# ").unwrap_or("your own style").trim();
    Some((description.chars().take(100).collect(), text))
}

/// Every style that can be picked: the built-in ones, then yours, then the project's. A file with
/// a built-in's name does not replace it.
pub fn list(root: &Path, home: &Path) -> Vec<Style> {
    let mut out: Vec<Style> = BUILT_IN
        .iter()
        .map(|(n, d, _)| Style {
            name: (*n).into(),
            description: (*d).into(),
            source: "built in",
        })
        .collect();
    for (dir, source) in dirs(root, home) {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut found: Vec<_> = rd.filter_map(Result::ok).map(|e| e.path()).collect();
        found.sort();
        for path in found {
            let Some(name) = path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.strip_suffix(".md"))
            else {
                continue;
            };
            if !valid(name) || out.iter().any(|s| s.name == name) {
                continue;
            }
            if let Some((description, _)) = read(&path) {
                out.push(Style {
                    name: name.into(),
                    description,
                    source,
                });
            }
        }
    }
    out
}

/// The text added to the system prompt for a style, `None` for an unknown name and an empty
/// string for the default.
pub fn text(name: &str, root: &Path, home: &Path) -> Option<String> {
    if let Some((_, _, t)) = BUILT_IN.iter().find(|(n, ..)| *n == name) {
        return Some((*t).into());
    }
    if !valid(name) {
        return None;
    }
    for (dir, _) in dirs(root, home) {
        if let Some((_, t)) = read(&dir.join(format!("{name}.md"))) {
            return Some(t);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_and_your_own_styles() {
        let d = tempfile::tempdir().unwrap();
        let (root, home) = (d.path().join("p"), d.path().join("h"));
        std::fs::create_dir_all(home.join("output-styles")).unwrap();
        std::fs::create_dir_all(root.join(".lumo/output-styles")).unwrap();
        std::fs::write(
            home.join("output-styles/pirate.md"),
            "# Talk like a pirate\nArr.",
        )
        .unwrap();
        std::fs::write(home.join("output-styles/concise.md"), "mine").unwrap();
        std::fs::write(root.join(".lumo/output-styles/Bad Name.md"), "x").unwrap();
        std::fs::write(root.join(".lumo/output-styles/team.md"), "Be formal.").unwrap();
        let names: Vec<_> = list(&root, &home).into_iter().map(|s| s.name).collect();
        assert_eq!(
            names,
            [
                "default",
                "concise",
                "explanatory",
                "learning",
                "pirate",
                "team"
            ]
        );
        let pirate = list(&root, &home).into_iter().find(|s| s.name == "pirate");
        assert_eq!(pirate.unwrap().description, "Talk like a pirate");
        assert_eq!(text("default", &root, &home).as_deref(), Some(""));
        assert!(text("concise", &root, &home).unwrap().contains("concise"));
        assert_eq!(text("team", &root, &home).as_deref(), Some("Be formal."));
        assert_eq!(text("nope", &root, &home), None);
        assert_eq!(text("../x", &root, &home), None);
    }
}
