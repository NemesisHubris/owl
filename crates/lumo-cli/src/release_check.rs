//! Owl's own releases: a check that tells you when a newer one exists, and `owl update`, which
//! installs it when you run it by hand.
//!
//! Nothing here runs by itself except the check, and that only if turned on: it is off until
//! `"update_check": true` is set in `~/.lumo/config.json` (it makes one request to GitHub, which
//! sees your address), and `LUMO_NO_UPDATE_CHECK` switches it off whatever the config says. A
//! session never downloads or replaces anything. `owl update` does what `install.sh` does: it
//! downloads the release's file for this system from GitHub over HTTPS, checks it against the
//! `.sha256` file beside it, and swaps it in. Owl's releases are not signed, so the file and its
//! checksum are trusted as far as the repository's GitHub account is.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

const API: &str = "https://api.github.com/repos/NemesisHubris/owl/releases?per_page=10";
const PAGE: &str = "https://github.com/NemesisHubris/owl/releases";
const STATE_FILE: &str = "owl-update.json";
const CURRENT: &str = env!("CARGO_PKG_VERSION");
const EVERY_MS: u64 = 24 * 60 * 60 * 1000;
/// More than a list of ten releases could need.
const MAX_BYTES: usize = 2 * 1024 * 1024;
/// More than any build of Owl will ever be.
const MAX_ARCHIVE: usize = 300 * 1024 * 1024;

#[derive(Default, Serialize, Deserialize)]
struct State {
    #[serde(default)]
    checked_ms: u64,
    /// The newest release's version (no leading `v`).
    #[serde(default)]
    latest: Option<String>,
}

impl State {
    fn load(home: &Path) -> Self {
        std::fs::read(home.join(STATE_FILE))
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or_default()
    }

    fn save(&self, home: &Path) {
        if let Ok(text) = serde_json::to_string(self) {
            let _ = std::fs::write(home.join(STATE_FILE), text + "\n");
        }
    }
}

/// `1.2.3`, `v1.2.3` or `v1.2.3-beta.1` as numbers. Anything else is not a release of ours.
fn core(tag: &str) -> Option<(u64, u64, u64)> {
    let tag = tag.strip_prefix('v').unwrap_or(tag);
    let (nums, rest) = match tag.find(['-', '+']) {
        Some(i) => (&tag[..i], &tag[i + 1..]),
        None => (tag, ""),
    };
    if rest.len() > 40
        || !rest
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".-+".contains(c))
    {
        return None;
    }
    let mut parts = nums.split('.');
    let mut next = || -> Option<u64> {
        let p = parts.next()?;
        (!p.is_empty() && p.len() <= 6 && p.bytes().all(|b| b.is_ascii_digit()))
            .then(|| p.parse().ok())?
    };
    let found = (next()?, next()?, next()?);
    parts.next().is_none().then_some(found)
}

/// Whether `latest` is a later version than `current`. A pre-release tag counts by its numbers
/// alone, so the next beta of a version you already have is not offered: each release needs a
/// higher version.
fn newer(latest: &str, current: &str) -> bool {
    matches!((core(latest), core(current)), (Some(l), Some(c)) if l > c)
}

/// The highest release in a GitHub releases list, as its tag without the `v`. Drafts and tags
/// that aren't versions are ignored.
fn newest(body: &[u8]) -> Option<String> {
    #[derive(Deserialize)]
    struct Release {
        #[serde(default)]
        tag_name: String,
        #[serde(default)]
        draft: bool,
    }
    let releases: Vec<Release> = serde_json::from_slice(body).ok()?;
    releases
        .iter()
        .filter(|r| !r.draft)
        .filter_map(|r| Some((core(&r.tag_name)?, &r.tag_name)))
        .max_by_key(|(c, _)| *c)
        .map(|(_, tag)| tag.strip_prefix('v').unwrap_or(tag).to_string())
}

async fn fetch_latest() -> Result<Option<String>> {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .connect_timeout(Duration::from_secs(5))
        .user_agent("owl-release-check")
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let mut response = http
        .get(API)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .context("couldn't reach GitHub")?;
    if !response.status().is_success() {
        bail!("GitHub answered {}", response.status());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        body.extend_from_slice(&chunk);
        if body.len() > MAX_BYTES {
            bail!("the answer was larger than expected");
        }
    }
    Ok(newest(&body))
}

fn opted_in(home: &Path) -> bool {
    if std::env::var_os("LUMO_NO_UPDATE_CHECK").is_some_and(|v| !v.is_empty()) {
        return false;
    }
    std::fs::read(home.join("config.json"))
        .ok()
        .and_then(|raw| serde_json::from_slice::<serde_json::Value>(&raw).ok())
        .and_then(|config| config.get("update_check")?.as_bool())
        .unwrap_or(false)
}

fn message(latest: &str) -> String {
    format!("Owl {latest} is out (you have {CURRENT}). Run `owl update` to install it: {PAGE}")
}

/// As an interactive session starts: say so if an earlier check found a newer release, and
/// start a check in the background when one is due. Does nothing unless you turned it on.
pub async fn on_start(home: &Path) -> Option<String> {
    if !opted_in(home) {
        return None;
    }
    let state = State::load(home);
    if lumo_core::now_ms().saturating_sub(state.checked_ms) >= EVERY_MS {
        let home = home.to_path_buf();
        tokio::spawn(async move {
            if let Ok(latest) = fetch_latest().await {
                State {
                    checked_ms: lumo_core::now_ms(),
                    latest,
                }
                .save(&home);
            }
        });
    }
    state
        .latest
        .filter(|l| newer(l, CURRENT))
        .map(|l| message(&l))
}

/// `owl update --check`: look now, say what was found. Installs nothing.
pub async fn check_now() -> Result<()> {
    let latest = fetch_latest().await?;
    State {
        checked_ms: lumo_core::now_ms(),
        latest: latest.clone(),
    }
    .save(&lumo_core::lumo_home());
    match latest {
        Some(l) if newer(&l, CURRENT) => {
            println!("Owl {l} is out (you have {CURRENT}). Release notes: {PAGE}");
            println!("Run `owl update` to install it.");
        }
        Some(l) => println!("You have Owl {CURRENT}; the newest release is {l}. Nothing newer."),
        None => println!("You have Owl {CURRENT}; no release was found."),
    }
    Ok(())
}

/// The release file for this system, from the target this build was made for.
fn archive_name() -> String {
    let target = env!("LUMO_TARGET");
    if target.contains("windows") {
        format!("owl-{target}.zip")
    } else {
        format!("owl-{target}.tar.gz")
    }
}

/// The hash in a `.sha256` file (`<hash>  <name>`), when it is one and names `file`.
fn checksum_for(text: &str, file: &str) -> Option<String> {
    let mut words = text.split_whitespace();
    let hash = words.next()?;
    let named = words.next().map(|n| n.trim_start_matches('*'));
    (hash.len() == 64
        && hash.bytes().all(|b| b.is_ascii_hexdigit())
        && named.is_none_or(|n| n == file))
    .then(|| hash.to_ascii_lowercase())
}

/// Download `url` (HTTPS, at most `limit` bytes).
async fn download(http: &reqwest::Client, url: &str, limit: usize) -> Result<Vec<u8>> {
    let mut response = http
        .get(url)
        .send()
        .await
        .with_context(|| format!("couldn't reach {url}"))?;
    if !response.status().is_success() {
        bail!("{url}: GitHub answered {}", response.status());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        body.extend_from_slice(&chunk);
        if body.len() > limit {
            bail!("{url} is larger than expected");
        }
    }
    Ok(body)
}

/// `owl update`: install the newest release (or `version`), when it is newer than this one or
/// `force` says to. Nothing is changed unless the download's checksum matches and the new program
/// runs.
pub async fn install_now(version: Option<&str>, force: bool) -> Result<()> {
    use sha2::Digest;
    let exe = std::env::current_exe()?;
    let exe = exe.canonicalize().unwrap_or(exe);
    crate::update::cleanup_old(&exe);
    if let Some(how) = crate::update::managed_by(&exe)
        && !force
    {
        bail!(
            "this owl ({}) was installed with {how}; use that, or pass --force",
            exe.display()
        );
    }
    let latest = match version {
        Some(v) => v.trim_start_matches('v').to_string(),
        None => fetch_latest().await?.context("no Owl release was found")?,
    };
    if core(&latest).is_none() {
        bail!("`{latest}` isn't a version");
    }
    if version.is_none() && !newer(&latest, CURRENT) && !force {
        println!("Owl {CURRENT} is up to date (the newest release is {latest}).");
        return Ok(());
    }
    if version.is_some() && core(&latest) < core(CURRENT) && !force {
        bail!(
            "{latest} is older than this Owl ({CURRENT}); nothing was changed. To go back to it, \
             run `owl update --version {latest} --force`"
        );
    }
    let http = {
        let _ = rustls::crypto::ring::default_provider().install_default();
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(300))
            .user_agent("owl-update")
            .https_only(true)
            .redirect(reqwest::redirect::Policy::limited(5))
            .build()?
    };
    let file = archive_name();
    let base = format!("https://github.com/NemesisHubris/owl/releases/download/v{latest}");
    eprintln!("Downloading Owl {latest} ({})...", env!("LUMO_TARGET"));
    let sum = download(&http, &format!("{base}/{file}.sha256"), 4096).await?;
    let want = checksum_for(&String::from_utf8_lossy(&sum), &file)
        .context("the checksum file isn't a checksum; nothing was changed")?;
    let archive = download(&http, &format!("{base}/{file}"), MAX_ARCHIVE).await?;
    let got = hex::encode(sha2::Sha256::digest(&archive));
    if got != want {
        bail!(
            "the download's checksum doesn't match (expected {want}, got {got}); nothing was changed"
        );
    }

    let dir = exe.parent().context("owl has no folder")?;
    // Unpack next to the program, so the swap stays on one filesystem.
    let tmp = tempfile::Builder::new()
        .prefix(".owl-update-")
        .tempdir_in(dir)
        .with_context(|| {
            format!(
                "can't write to {}; run the install command again, or update with the \
                 permissions that folder needs",
                dir.display()
            )
        })?;
    let archive_path = tmp.path().join(&file);
    std::fs::write(&archive_path, &archive)?;
    let status = std::process::Command::new("tar")
        .arg("-xf")
        .arg(&archive_path)
        .arg("-C")
        .arg(tmp.path())
        .status()
        .context("couldn't run `tar` to unpack the update")?;
    if !status.success() {
        bail!("`tar` couldn't unpack {file}");
    }
    let bin = if cfg!(windows) { "owl.exe" } else { "owl" };
    let new = tmp.path().join(bin);
    if !new.is_file() {
        bail!("{file} has no {bin}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755))?;
    }
    let ran = std::process::Command::new(&new)
        .arg("--version")
        .output()
        .context("the downloaded owl doesn't run on this machine")?;
    if !ran.status.success() {
        bail!("the downloaded owl doesn't run on this machine");
    }
    crate::update::replace(&new, &exe)?;
    println!(
        "Updated Owl {CURRENT} -> {latest} ({}). Open windows keep the old one until you restart them.",
        String::from_utf8_lossy(&ran.stdout).trim()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_checksum_file_is_read_only_when_it_is_one_for_this_file() {
        let hash = "a".repeat(64);
        let good = format!("{hash}  owl-x.tar.gz\n");
        assert_eq!(checksum_for(&good, "owl-x.tar.gz"), Some(hash.clone()));
        assert_eq!(checksum_for(&hash, "owl-x.tar.gz"), Some(hash.clone()));
        assert_eq!(checksum_for(&good, "owl-y.tar.gz"), None);
        assert_eq!(checksum_for("<html>not found</html>", "f"), None);
        assert_eq!(checksum_for(&"g".repeat(64), "f"), None);
        assert_eq!(checksum_for("", "f"), None);
    }

    #[test]
    fn only_version_tags_count_and_the_highest_wins() {
        assert_eq!(core("v0.6.2-beta.1"), Some((0, 6, 2)));
        assert_eq!(core("1.10.0"), Some((1, 10, 0)));
        for bad in [
            "",
            "v1.2",
            "v1.2.3.4",
            "v1.2.x",
            "latest",
            "v1.2.3-bad tag",
            "v-1.2.3",
        ] {
            assert_eq!(core(bad), None, "{bad}");
        }
        let body = br#"[
            {"tag_name":"v0.6.2-beta.1","draft":false},
            {"tag_name":"v0.9.0","draft":true},
            {"tag_name":"nightly","draft":false},
            {"tag_name":"v0.7.0-beta.2","draft":false},
            {"tag_name":"v0.10.1","draft":false}
        ]"#;
        assert_eq!(newest(body).as_deref(), Some("0.10.1"));
        assert_eq!(newest(b"not json"), None);
        assert_eq!(newest(b"[]"), None);
    }

    #[test]
    fn a_release_is_offered_only_when_its_numbers_are_higher() {
        assert!(newer("0.7.0-beta.1", "0.6.2"));
        assert!(newer("0.6.10", "0.6.9"));
        assert!(!newer("0.6.2-beta.1", "0.6.2"));
        assert!(!newer("0.6.1", "0.6.2"));
        assert!(!newer("junk", "0.6.2"));
    }

    #[test]
    fn nothing_is_checked_unless_turned_on() {
        let home = tempfile::tempdir().unwrap();
        assert!(!opted_in(home.path()));
        std::fs::write(home.path().join("config.json"), r#"{"update_check": true}"#).unwrap();
        // The environment is shared by the tests, so only the file is checked here.
        if std::env::var_os("LUMO_NO_UPDATE_CHECK").is_none() {
            assert!(opted_in(home.path()));
        }
        std::fs::write(
            home.path().join("config.json"),
            r#"{"update_check": "yes"}"#,
        )
        .unwrap();
        assert!(!opted_in(home.path()));
    }
}
