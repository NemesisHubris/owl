//! Instructions that belong to one folder of a project: when the model reads or changes a file
//! in a folder below the project root that has its own `AGENTS.md`, that file's text goes with
//! the result, once per session. The root's own `AGENTS.md` is in the system prompt already.
//! Only in a folder the user trusted, like the root's. Owl addition.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

const MAX_BYTES: u64 = 8 * 1024;

/// The files a file-tool call names (`path`, or `reads: [{path}]`).
pub fn paths(args: &serde_json::Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(p) = args.get("path").and_then(|p| p.as_str()) {
        out.push(p.to_string());
    }
    if let Some(reads) = args.get("reads").and_then(|r| r.as_array()) {
        out.extend(
            reads
                .iter()
                .filter_map(|r| r.get("path").and_then(|p| p.as_str()).map(String::from)),
        );
    }
    out
}

/// The text of the nearest `AGENTS.md` between `file` and `root` (the root's own excluded) that
/// has not been shown yet, with the folder it belongs to.
pub fn for_file(
    root: &Path,
    file: &Path,
    shown: &mut HashSet<PathBuf>,
) -> Option<(PathBuf, String)> {
    let root = root.canonicalize().ok()?;
    let file = if file.is_absolute() {
        file.to_path_buf()
    } else {
        root.join(file)
    };
    let mut dir = file.parent()?.canonicalize().ok()?;
    while dir != root && dir.starts_with(&root) {
        let candidate = dir.join("AGENTS.md");
        if let Ok(meta) = std::fs::symlink_metadata(&candidate)
            && meta.is_file()
            && meta.len() <= MAX_BYTES
        {
            if !shown.insert(candidate.clone()) {
                return None;
            }
            let text = std::fs::read_to_string(&candidate).ok()?;
            return Some((dir, text));
        }
        dir = dir.parent()?.to_path_buf();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_nearest_folder_file_is_found_once_and_the_roots_is_skipped() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        std::fs::write(root.join("AGENTS.md"), "root").unwrap();
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::fs::write(root.join("a/AGENTS.md"), "for a").unwrap();
        std::fs::write(root.join("a/b/x.rs"), "").unwrap();
        let mut shown = HashSet::new();
        let (dir, text) = for_file(root, Path::new("a/b/x.rs"), &mut shown).unwrap();
        assert_eq!(text, "for a");
        assert!(dir.ends_with("a"));
        assert!(
            for_file(root, Path::new("a/b/x.rs"), &mut shown).is_none(),
            "once"
        );
        assert!(
            for_file(root, Path::new("top.rs"), &mut shown).is_none(),
            "root's is not repeated"
        );
        assert!(for_file(root, Path::new("/etc/hosts"), &mut shown).is_none());
    }

    #[test]
    fn paths_come_from_path_and_reads() {
        let args = serde_json::json!({"path": "a.rs", "reads": [{"path": "b.rs"}, {"x": 1}]});
        assert_eq!(paths(&args), ["a.rs", "b.rs"]);
    }
}
