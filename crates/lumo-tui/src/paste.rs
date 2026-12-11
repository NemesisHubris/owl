//! What a paste means: dropped image files, a long text blob to fold, or plain text. Terminals
//! only ever paste text, so clipboard images are fetched from the OS on ctrl+v. Full-screen mode
//! captures the mouse, so the terminal never pastes on a right-click; on Windows the clipboard text
//! is read from the OS instead.

use std::path::PathBuf;
use std::process::{Command, Stdio};

use anyhow::{Result, bail};

/// Pastes longer than this are folded into a `[Pasted text #n +l lines]` placeholder.
pub const FOLD_LINES: usize = 10;
pub const FOLD_CHARS: usize = 1000;

pub fn should_fold(text: &str) -> bool {
    text.lines().count() > FOLD_LINES || text.chars().count() > FOLD_CHARS
}

/// Split a paste into shell-style words: `'quoted'`, `"quoted"` and `back\ slashed` spaces, as
/// terminals produce when files are dragged in.
fn words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote = None;
    let mut chars = s.trim().chars();
    let mut any = false;
    while let Some(c) = chars.next() {
        match (quote, c) {
            (None, '\'' | '"') => {
                quote = Some(c);
                any = true;
            }
            (Some(q), c) if c == q => quote = None,
            (None | Some('"'), '\\') => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            (None, c) if c.is_whitespace() => {
                if any || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                any = false;
            }
            (_, c) => cur.push(c),
        }
    }
    if any || !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// If the paste is nothing but paths to existing image files, those paths.
pub fn image_paths(s: &str) -> Option<Vec<PathBuf>> {
    if s.trim().is_empty() || s.lines().count() > 50 {
        return None;
    }
    let paths: Vec<PathBuf> = words(s)
        .into_iter()
        .map(|w| {
            let w = w.strip_prefix("file://").map(percent_decode).unwrap_or(w);
            match w.strip_prefix("~/") {
                Some(rest) => dirs_home().map_or_else(|| PathBuf::from(&w), |h| h.join(rest)),
                None => PathBuf::from(w),
            }
        })
        .collect();
    let all = !paths.is_empty()
        && paths
            .iter()
            .all(|p| p.is_file() && lumo_core::images::is_image_path(p));
    all.then_some(paths)
}

fn dirs_home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let Some(v) = s
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn run(cmd: &str, args: &[&str]) -> Option<Vec<u8>> {
    let out = Command::new(cmd)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    (out.status.success() && !out.stdout.is_empty()).then_some(out.stdout)
}

/// The text on the Windows clipboard, empty when there is none. Sent as base64 of its UTF-8 so
/// the console code page can't mangle it on the way.
pub fn clipboard_text() -> String {
    let script = "$t = Get-Clipboard -Raw; \
        if ($t) { [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes($t)) }";
    use base64::Engine;
    run("powershell", &["-NoProfile", "-Command", script])
        .and_then(|out| {
            let b64 = String::from_utf8_lossy(&out).trim().to_string();
            base64::engine::general_purpose::STANDARD.decode(b64).ok()
        })
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default()
}

/// What the clipboard commands of this system are, for what they hold of a given kind: the
/// command and its arguments, in the order to try them.
fn clipboard_readers(mime: Option<&str>) -> Vec<(&'static str, Vec<String>)> {
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
    let wl = {
        let mut a = vec!["--no-newline".to_string()];
        if let Some(m) = mime {
            a.extend(["--type".into(), m.into()]);
        }
        ("wl-paste", a)
    };
    let x = {
        let mut a = vec!["-selection".to_string(), "clipboard".into()];
        if let Some(m) = mime {
            a.extend(["-t".into(), m.into()]);
        }
        a.push("-o".into());
        ("xclip", a)
    };
    if wayland { vec![wl, x] } else { vec![x, wl] }
}

/// Paths of files copied in a file manager (Linux: the `text/uri-list` the clipboard holds;
/// macOS: the file Finder copied). Empty when there are none.
pub fn clipboard_files() -> Vec<PathBuf> {
    if cfg!(target_os = "macos") {
        let script = "POSIX path of (the clipboard as «class furl»)";
        return run("osascript", &["-e", script])
            .map(|o| String::from_utf8_lossy(&o).trim().to_string())
            .filter(|p| p.starts_with('/'))
            .map(|p| vec![PathBuf::from(p)])
            .unwrap_or_default();
    }
    if !cfg!(target_os = "linux") {
        return vec![];
    }
    for (cmd, args) in clipboard_readers(Some("text/uri-list")) {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        if let Some(out) = run(cmd, &args) {
            let files = uri_list(&String::from_utf8_lossy(&out));
            if !files.is_empty() {
                return files;
            }
        }
    }
    vec![]
}

/// The `file://` lines of a `text/uri-list`, as paths that exist.
fn uri_list(s: &str) -> Vec<PathBuf> {
    s.lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.strip_prefix("file://"))
        // `file://host/path` and `file:///path`: the path starts at the next slash.
        .filter_map(|l| l.find('/').map(|at| percent_decode(&l[at..])))
        .map(PathBuf::from)
        .filter(|p| p.exists())
        .collect()
}

/// The plain text on the clipboard of this system (not Windows, see [`clipboard_text`]).
pub fn clipboard_plain_text() -> Option<String> {
    if cfg!(target_os = "windows") {
        return Some(clipboard_text()).filter(|t| !t.is_empty());
    }
    let out = if cfg!(target_os = "macos") {
        run("pbpaste", &[])
    } else {
        clipboard_readers(None).into_iter().find_map(|(cmd, args)| {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            run(cmd, &args)
        })
    }?;
    Some(String::from_utf8_lossy(&out).into_owned()).filter(|t| !t.trim().is_empty())
}

/// The image on the system clipboard, if there is one.
pub fn clipboard_image() -> Result<Option<Vec<u8>>> {
    if cfg!(target_os = "macos") {
        let Some(out) = run("osascript", &["-e", "the clipboard as «class PNGf»"]) else {
            return Ok(None);
        };
        return Ok(parse_applescript_data(&String::from_utf8_lossy(&out)));
    }
    if cfg!(target_os = "linux") {
        let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
        let tries: [(&str, &[&str]); 2] = [
            ("wl-paste", &["--no-newline", "--type", "image/png"]),
            (
                "xclip",
                &["-selection", "clipboard", "-t", "image/png", "-o"],
            ),
        ];
        let order: Vec<_> = if wayland {
            tries.iter().collect()
        } else {
            tries.iter().rev().collect()
        };
        for (cmd, args) in order {
            if let Some(bytes) = run(cmd, args) {
                return Ok(Some(bytes));
            }
        }
        if which("wl-paste").is_none() && which("xclip").is_none() {
            bail!("reading images from the clipboard needs wl-paste (Wayland) or xclip (X11)");
        }
        return Ok(None);
    }
    if cfg!(target_os = "windows") {
        let script = "Add-Type -AssemblyName System.Windows.Forms; \
            $i = [System.Windows.Forms.Clipboard]::GetImage(); \
            if ($i) { $m = New-Object System.IO.MemoryStream; \
            $i.Save($m, [System.Drawing.Imaging.ImageFormat]::Png); \
            [Convert]::ToBase64String($m.ToArray()) }";
        let Some(out) = run("powershell", &["-NoProfile", "-Command", script]) else {
            return Ok(None);
        };
        use base64::Engine;
        let b64 = String::from_utf8_lossy(&out).trim().to_string();
        return Ok(base64::engine::general_purpose::STANDARD.decode(b64).ok());
    }
    bail!("clipboard images aren't supported on this platform; drag the image file in instead")
}

fn which(cmd: &str) -> Option<PathBuf> {
    std::env::var_os("PATH")?
        .to_str()?
        .split(':')
        .map(|d| PathBuf::from(d).join(cmd))
        .find(|p| p.is_file())
}

/// `«data PNGf89504E47…»` → bytes.
fn parse_applescript_data(s: &str) -> Option<Vec<u8>> {
    let hex = s
        .trim()
        .strip_prefix("«data ")?
        .get(4..)?
        .strip_suffix('»')?;
    hex::decode(hex).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_uri_list_gives_the_files_that_exist() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("my file.txt");
        std::fs::write(&a, "x").unwrap();
        let list = format!(
            "# comment\nfile://{}\nfile:///no/such/file\nhttps://example.com/x\n",
            a.to_string_lossy().replace(' ', "%20")
        );
        assert_eq!(uri_list(&list), [a]);
        assert!(uri_list("").is_empty());
    }

    #[test]
    fn splits_dragged_paths() {
        assert_eq!(
            words("/tmp/My\\ Shot.png '/tmp/a b.jpg' \"/tmp/c.gif\" "),
            ["/tmp/My Shot.png", "/tmp/a b.jpg", "/tmp/c.gif"]
        );
    }

    #[cfg(unix)]
    #[test]
    fn only_existing_images_count() {
        let dir = tempfile::tempdir().unwrap();
        let img = dir.path().join("shot one.png");
        std::fs::write(&img, b"\x89PNG").unwrap();
        let txt = dir.path().join("notes.txt");
        std::fs::write(&txt, "hi").unwrap();
        let escaped = img.display().to_string().replace(' ', "\\ ");
        assert_eq!(image_paths(&format!("{escaped} ")), Some(vec![img.clone()]));
        let uri = format!("file://{}", img.display().to_string().replace(' ', "%20"));
        assert_eq!(image_paths(&uri), Some(vec![img.clone()]));
        assert_eq!(image_paths(&format!("{escaped} {}", txt.display())), None);
        assert_eq!(image_paths("look at this"), None);
    }

    #[test]
    fn applescript_hex() {
        assert_eq!(
            parse_applescript_data("«data PNGf89504E47»\n"),
            Some(vec![0x89, 0x50, 0x4E, 0x47])
        );
        assert_eq!(parse_applescript_data("error"), None);
    }

    #[test]
    fn folding() {
        assert!(!should_fold("one line"));
        assert!(should_fold(&"x\n".repeat(FOLD_LINES + 1)));
        assert!(should_fold(&"x".repeat(FOLD_CHARS + 1)));
    }
}
