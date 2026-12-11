//! Owl's own release check: tells you when a newer Owl release exists, and nothing more.
//!
//! It never downloads or replaces anything. Owl's releases are not signed, so a program that
//! installed whatever the release page offered would trust that page completely; installing stays
//! with `install.sh`, which checks the downloaded file's checksum. The check is off until
//! `"update_check": true` is set in `~/.lumo/config.json` (it makes one request to GitHub, which
//! sees your address), `owl update --check` runs it once on request, and `LUMO_NO_UPDATE_CHECK`
//! switches it off whatever the config says.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

const API: &str = "https://api.github.com/repos/NemesisHubris/owl/releases?per_page=10";
const PAGE: &str = "https://github.com/NemesisHubris/owl/releases";
const INSTALL: &str = "https://raw.githubusercontent.com/NemesisHubris/owl/main/install.sh";
const STATE_FILE: &str = "owl-update.json";
const CURRENT: &str = env!("CARGO_PKG_VERSION");
const EVERY_MS: u64 = 24 * 60 * 60 * 1000;
/// More than a list of ten releases could need.
const MAX_BYTES: usize = 2 * 1024 * 1024;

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
    format!(
        "Owl {latest} is out (you have {CURRENT}). Owl doesn't update itself: see {PAGE}, or \
         run owl update --check for the install line (it checks the file's checksum)."
    )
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
            println!("Owl doesn't update itself. To install it, run:");
            println!("  curl -fsSL {INSTALL} | OWL_VERSION={l} sh");
            println!("(On Windows, see the README. The installer checks the file's checksum.)");
        }
        Some(l) => println!("You have Owl {CURRENT}; the newest release is {l}. Nothing newer."),
        None => println!("You have Owl {CURRENT}; no release was found."),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
