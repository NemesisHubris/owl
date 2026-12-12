//! Plugins from zip archives: a `.zip` file, or an `https://` link to one. The archive is
//! unpacked into `$LUMO_HOME/plugins/<name>`, as a git source is cloned there. Unpacking refuses
//! anything that could land outside that folder (absolute paths, `..`, links), and caps the size,
//! so a plugin archive can't write elsewhere or fill the disk. The archive's SHA-256 is kept in the
//! lock file, so `lumo plugin update` knows whether it changed.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use lumo_core::plugins;

/// The largest archive read or downloaded.
const MAX_ARCHIVE: u64 = 50 * 1024 * 1024;
/// The most it may unpack to.
const MAX_UNPACKED: u64 = 200 * 1024 * 1024;
/// The most files it may hold.
const MAX_ENTRIES: usize = 10_000;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(120);

/// Where a local archive is, for a `source` written in a config file in `base`.
pub fn local_path(source: &str, base: Option<&Path>) -> PathBuf {
    let s = source.trim();
    let s = s.strip_prefix("file://").unwrap_or(s);
    let p = match s.strip_prefix("~/") {
        Some(rest) => dirs::home_dir().unwrap_or_default().join(rest),
        None => PathBuf::from(s),
    };
    match base {
        Some(b) if p.is_relative() => b.join(p),
        _ => p,
    }
}

fn is_link(source: &str) -> bool {
    let s = source.trim();
    s.starts_with("https://") || s.starts_with("http://")
}

/// The archive's bytes, read from disk or downloaded.
pub fn fetch(source: &str, base: Option<&Path>) -> Result<Vec<u8>> {
    if !is_link(source) {
        let path = local_path(source, base);
        let meta = std::fs::metadata(&path).with_context(|| format!("{}", path.display()))?;
        if meta.len() > MAX_ARCHIVE {
            bail!(
                "{} is over {} MiB, which is too big for a plugin",
                path.display(),
                MAX_ARCHIVE / 1024 / 1024
            );
        }
        return std::fs::read(&path).with_context(|| format!("{}", path.display()));
    }
    let url = source.trim();
    if url.starts_with("http://") {
        bail!("{url}: use an https:// link, so the archive can't be changed on the way");
    }
    println!("Downloading {}…", without_query(url));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let client = reqwest::Client::builder()
            .timeout(DOWNLOAD_TIMEOUT)
            .build()?;
        let mut r = client
            .get(url)
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("{}: {}", without_query(url), e.without_url()))?;
        if !r.status().is_success() {
            bail!("{} answered {}", without_query(url), r.status());
        }
        let mut bytes = vec![];
        while let Some(chunk) = r.chunk().await.map_err(|e| e.without_url())? {
            bytes.extend_from_slice(&chunk);
            if bytes.len() as u64 > MAX_ARCHIVE {
                bail!(
                    "{} is over {} MiB, which is too big for a plugin",
                    without_query(url),
                    MAX_ARCHIVE / 1024 / 1024
                );
            }
        }
        Ok(bytes)
    })
}

/// A link without its query, which may hold a token, for messages.
fn without_query(url: &str) -> &str {
    url.split(['?', '#']).next().unwrap_or(url)
}

/// What the lock file keeps for an archive: its SHA-256.
pub fn digest(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

/// Unpack `bytes` into a new folder beside `$LUMO_HOME/plugins`, and give back the folder the
/// plugin is in: the top, or the one folder at the top when the manifest is in it (as in GitHub's
/// "Download ZIP"). The caller moves it into place.
pub fn unpack(bytes: &[u8]) -> Result<Unpacked> {
    let parent = plugins::plugins_dir();
    std::fs::create_dir_all(&parent)?;
    let scratch = tempfile::Builder::new()
        .prefix(".unpack-")
        .tempdir_in(&parent)?;
    extract(bytes, scratch.path())?;
    let root = plugin_root(scratch.path())?;
    Ok(Unpacked { scratch, root })
}

pub struct Unpacked {
    /// Removed when dropped, with whatever wasn't moved out of it.
    scratch: tempfile::TempDir,
    /// Where `plugin.json` is, inside `scratch`.
    pub root: PathBuf,
}

impl Unpacked {
    /// Move the plugin to `dir`, replacing what's there.
    pub fn install(self, dir: &Path) -> Result<()> {
        let old = dir.with_file_name(format!(
            ".{}.old",
            dir.file_name().unwrap_or_default().to_string_lossy()
        ));
        let _ = std::fs::remove_dir_all(&old);
        let had = dir.exists();
        if had {
            std::fs::rename(dir, &old)?;
        }
        if let Err(e) = std::fs::rename(&self.root, dir) {
            if had {
                let _ = std::fs::rename(&old, dir);
            }
            return Err(e.into());
        }
        let _ = std::fs::remove_dir_all(&old);
        drop(self.scratch);
        Ok(())
    }
}

/// Write the archive's files under `into`, refusing any that would land outside it.
fn extract(bytes: &[u8], into: &Path) -> Result<()> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .context("it isn't a zip archive, or it's damaged")?;
    if zip.len() > MAX_ENTRIES {
        bail!("the archive has over {MAX_ENTRIES} files, which is too many for a plugin");
    }
    let mut total = 0u64;
    for i in 0..zip.len() {
        let mut f = zip.by_index(i)?;
        // Only for the messages below.
        let name = f
            .name()
            .map_or_else(|_| "a name that isn't readable".into(), |n| n.into_owned());
        let Some(rel) = f.enclosed_name() else {
            bail!(
                "the archive has a file that would land outside its folder (`{}`), so it isn't unpacked",
                name
            );
        };
        let mode = f.unix_mode();
        if mode.is_some_and(|m| m & 0o170000 == 0o120000) {
            bail!(
                "the archive has a link (`{}`), which plugins can't hold, so it isn't unpacked",
                name
            );
        }
        let path = into.join(&rel);
        if f.is_dir() {
            std::fs::create_dir_all(&path)?;
            continue;
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut out = std::fs::File::create(&path)?;
        let left = MAX_UNPACKED - total;
        let n = std::io::copy(&mut (&mut f).take(left + 1), &mut out)?;
        total += n;
        if total > MAX_UNPACKED {
            bail!(
                "the archive unpacks to over {} MiB, which is too big for a plugin",
                MAX_UNPACKED / 1024 / 1024
            );
        }
        #[cfg(unix)]
        if let Some(m) = mode {
            use std::os::unix::fs::PermissionsExt;
            // Keep scripts runnable; nothing more than the owner's read, write and run bits.
            let perms = std::fs::Permissions::from_mode(
                0o644 | (m & 0o100) | ((m & 0o100) >> 3) | ((m & 0o100) >> 6),
            );
            std::fs::set_permissions(&path, perms)?;
        }
    }
    Ok(())
}

/// Where the manifest is: at the top, or in the one folder at the top.
fn plugin_root(top: &Path) -> Result<PathBuf> {
    if top.join(plugins::MANIFEST).is_file() {
        return Ok(top.to_path_buf());
    }
    let entries: Vec<PathBuf> = std::fs::read_dir(top)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            let n = p.file_name().unwrap_or_default().to_string_lossy();
            n != "__MACOSX" && n != ".DS_Store"
        })
        .collect();
    if let [only] = &entries[..]
        && only.is_dir()
        && only.join(plugins::MANIFEST).is_file()
    {
        return Ok(only.clone());
    }
    bail!(
        "the archive has no {} at its top level, or in a single folder there, so it isn't an Owl \
         Code plugin",
        plugins::MANIFEST
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    fn archive(files: &[(&str, &str)]) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(vec![]));
        for (name, body) in files {
            if name.ends_with('/') {
                w.add_directory(*name, SimpleFileOptions::default())
                    .unwrap();
            } else {
                w.start_file(*name, SimpleFileOptions::default().unix_permissions(0o755))
                    .unwrap();
                w.write_all(body.as_bytes()).unwrap();
            }
        }
        w.finish().unwrap().into_inner()
    }

    #[test]
    fn unpacks_at_the_top_or_in_one_folder() {
        let _home = lumo_tools::testing::test_home();

        let flat = archive(&[
            ("plugin.json", r#"{"name": "notes"}"#),
            ("hooks/run.sh", "echo"),
        ]);
        let u = unpack(&flat).unwrap();
        let dir = plugins::install_dir("notes").unwrap();
        u.install(&dir).unwrap();
        assert!(dir.join("plugin.json").is_file() && dir.join("hooks/run.sh").is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join("hooks/run.sh"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o755);
        }

        let nested = archive(&[
            ("notes-main/", ""),
            (
                "notes-main/plugin.json",
                r#"{"name": "notes", "version": "2"}"#,
            ),
            ("__MACOSX/._x", ""),
        ]);
        let u = unpack(&nested).unwrap();
        u.install(&dir).unwrap();
        assert!(
            std::fs::read_to_string(dir.join("plugin.json"))
                .unwrap()
                .contains("\"2\"")
        );
        assert!(!dir.join("hooks").exists(), "an update replaces the folder");
        // Nothing is left behind beside the plugins.
        let left: Vec<_> = std::fs::read_dir(dir.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(left, vec!["notes"]);
    }

    #[test]
    fn refuses_what_could_land_elsewhere_or_isnt_a_plugin() {
        let home = lumo_tools::testing::test_home();

        let escape = archive(&[("plugin.json", "{}"), ("../../evil.sh", "rm -rf ~")]);
        let e = unpack(&escape).err().unwrap().to_string();
        assert!(e.contains("outside"), "{e}");
        assert!(!home.path().join("evil.sh").exists());

        let mut w = zip::ZipWriter::new(std::io::Cursor::new(vec![]));
        w.start_file("plugin.json", SimpleFileOptions::default())
            .unwrap();
        w.write_all(b"{}").unwrap();
        w.add_symlink("link", "/etc/passwd", SimpleFileOptions::default())
            .unwrap();
        let linked = w.finish().unwrap().into_inner();
        let e = unpack(&linked).err().unwrap().to_string();
        assert!(e.contains("link"), "{e}");

        let not = archive(&[("README.md", "hi"), ("src/", "")]);
        assert!(
            unpack(&not)
                .err()
                .unwrap()
                .to_string()
                .contains("plugin.json")
        );
        assert!(unpack(b"not a zip").is_err());
        assert_eq!(&digest(b"abc")[..15], "sha256:ba7816bf");
    }

    #[test]
    fn finds_local_archives_and_refuses_plain_http() {
        let base = Path::new("/work/.lumo");
        assert_eq!(
            local_path("../dl/t.zip", Some(base)),
            base.join("../dl/t.zip")
        );
        assert_eq!(
            local_path("/abs/t.zip", Some(base)),
            PathBuf::from("/abs/t.zip")
        );
        assert_eq!(
            local_path("file:///abs/t.zip", None),
            PathBuf::from("/abs/t.zip")
        );
        let e = fetch("http://example.com/t.zip", None)
            .err()
            .unwrap()
            .to_string();
        assert!(e.contains("https"), "{e}");
        assert_eq!(
            without_query("https://e.com/t.zip?token=s3cret"),
            "https://e.com/t.zip"
        );
    }
}
