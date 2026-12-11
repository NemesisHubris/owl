//! What a session changed on disk, for review. Before a tool first changes a file, the engine
//! keeps the original content in a content-addressed blob store (`$LUMO_HOME/blobs`); the trace
//! already records its hash. Reviewing compares that original with the file as it is now, so
//! several edits to one file read as one change.

use std::path::{Path, PathBuf};

use lumo_tools::{FileChange, sha256_hex};
use lumo_trace::Entry;

fn blob_dir() -> PathBuf {
    crate::lumo_home().join("blobs")
}

/// Keep `bytes` under their hash. Returns the hash.
pub fn put_blob(bytes: &[u8]) -> std::io::Result<String> {
    let sha = sha256_hex(bytes);
    let path = blob_dir().join(&sha);
    if !path.exists() {
        std::fs::create_dir_all(blob_dir())?;
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, &path)?;
    }
    Ok(sha)
}

/// The blob with this hash, if it's stored and intact.
pub fn get_blob(sha: &str) -> Option<Vec<u8>> {
    let bytes = std::fs::read(blob_dir().join(sha)).ok()?;
    (sha256_hex(&bytes) == sha).then_some(bytes)
}

#[derive(Debug, Clone, PartialEq)]
pub enum Original {
    /// The session created the file.
    New,
    Content(Vec<u8>),
    /// The trace has the hash but the content wasn't kept (e.g. an older session).
    Unavailable,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Changed {
    /// Relative to the workspace root.
    pub path: String,
    pub original: Original,
    /// The file now, `None` if it has been deleted.
    pub current: Option<Vec<u8>>,
    /// How many tool calls touched it.
    pub edits: usize,
}

impl Changed {
    pub fn original_text(&self) -> Option<String> {
        match &self.original {
            Original::Content(b) => Some(String::from_utf8_lossy(b).into_owned()),
            Original::New => Some(String::new()),
            Original::Unavailable => None,
        }
    }

    pub fn current_text(&self) -> String {
        self.current
            .as_deref()
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .unwrap_or_default()
    }
}

/// Files the session's tools changed that still differ from their original, in the order they
/// were first touched.
pub fn changes(root: &Path, entries: &[Entry]) -> Vec<Changed> {
    changes_after(root, entries, 0)
}

/// As [`changes`], for the tool calls recorded after entry `after` only: each file as it was
/// before the first of those calls touched it (Owl addition, for `/rewind`).
pub fn changes_after(root: &Path, entries: &[Entry], after: u64) -> Vec<Changed> {
    let mut out: Vec<(Changed, Option<String>)> = Vec::new();
    for e in entries
        .iter()
        .filter(|e| e.kind == "tool_result" && e.seq > after)
    {
        let files: Vec<FileChange> = e
            .body
            .get("files")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        for f in files {
            if let Some((c, _)) = out.iter_mut().find(|(c, _)| c.path == f.path) {
                c.edits += 1;
                continue;
            }
            let original = match &f.before {
                None => Original::New,
                Some(h) => get_blob(h).map_or(Original::Unavailable, Original::Content),
            };
            out.push((
                Changed {
                    path: f.path.clone(),
                    original,
                    current: None,
                    edits: 1,
                },
                f.before,
            ));
        }
    }
    out.into_iter()
        .filter_map(|(mut c, before)| {
            c.current = std::fs::read(root.join(&c.path)).ok();
            let now = c.current.as_deref().map(sha256_hex);
            (now != before).then_some(c)
        })
        .collect()
}

impl Changed {
    /// Lines that putting the original back would add and remove (Owl addition).
    pub fn restore_delta(&self) -> (usize, usize) {
        let (now, then) = (
            self.current_text(),
            self.original_text().unwrap_or_default(),
        );
        let (mut plus, mut minus) = (0, 0);
        for d in similar::TextDiff::from_lines(&now, &then).iter_all_changes() {
            match d.tag() {
                similar::ChangeTag::Insert => plus += 1,
                similar::ChangeTag::Delete => minus += 1,
                similar::ChangeTag::Equal => {}
            }
        }
        (plus, minus)
    }
}

/// What putting several files back did (Owl addition).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Restored {
    pub restored: Vec<String>,
    pub removed: Vec<String>,
    pub failed: Vec<(String, String)>,
}

/// Put each of `changed` back as it was; files stay inside `root`, and one that can't be put
/// back is reported and the rest go on.
pub fn revert_all(root: &Path, changed: &[Changed]) -> Restored {
    let mut out = Restored::default();
    for c in changed {
        match revert(root, c) {
            Ok(()) if c.original == Original::New => out.removed.push(c.path.clone()),
            Ok(()) => out.restored.push(c.path.clone()),
            Err(e) => out.failed.push((c.path.clone(), e.to_string())),
        }
    }
    out
}

/// Put a file back the way it was before the session touched it.
pub fn revert(root: &Path, c: &Changed) -> std::io::Result<()> {
    let path = lumo_tools::resolve(root, &c.path).map_err(std::io::Error::other)?;
    match &c.original {
        Original::New => match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        },
        Original::Content(b) => std::fs::write(&path, b),
        Original::Unavailable => Err(std::io::Error::other(
            "the original content of this file wasn't kept",
        )),
    }
}

/// Keep the originals of the files a tool call changed.
pub(crate) fn keep_originals(files: &[FileChange]) -> Option<String> {
    for f in files {
        if let Some(bytes) = &f.original
            && let Err(e) = put_blob(bytes)
        {
            return Some(format!("couldn't keep the original of {}: {e}", f.path));
        }
    }
    None
}
