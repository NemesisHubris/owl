//! Sign-ins whose client was registered with an app's URL rather than a local address, like the
//! Lumo AI Slack app's `proton-lumo://oauth/callback`. While one waits, the system opens such
//! links with Lumo Code (`lumo oauth-callback <url>`, or Lumo Code.app on macOS), which looks up
//! the waiting sign-in by the link's `state` and passes the link on to its local port.
//!
//! The waiting sign-ins are files named by their state, holding the port. Lumo Code.app reads
//! the same directory: keep [`dir`] in step with `notifier/main.swift`.

use std::path::{Path, PathBuf};

/// Where waiting sign-ins are kept.
pub fn dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(lumo_core::lumo_home)
        .join("lumo-code")
        .join("oauth-callbacks")
}

/// OAuth states are random and URL-safe; anything else can't name a file here.
fn valid_state(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 256
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn param(url: &reqwest::Url, key: &str) -> Option<String> {
    url.query_pairs()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
}

/// A sign-in waiting for its link; it stops waiting when dropped.
pub struct Waiting(PathBuf);

impl Waiting {
    /// Wait for the link carrying the `state` in `auth_url`, the sign-in page's address.
    pub fn start(auth_url: &str, port: u16) -> Result<Self, String> {
        Self::start_in(&dir(), auth_url, port)
    }

    fn start_in(dir: &Path, auth_url: &str, port: u16) -> Result<Self, String> {
        let state = reqwest::Url::parse(auth_url)
            .ok()
            .and_then(|u| param(&u, "state"))
            .filter(|s| valid_state(s))
            .ok_or("the sign-in page's address has no usable `state`")?;
        let path = dir.join(state);
        std::fs::create_dir_all(dir)
            .and_then(|()| std::fs::write(&path, port.to_string()))
            .map_err(|e| format!("couldn't note the sign-in in {}: {e}", dir.display()))?;
        Ok(Self(path))
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// The local address to pass `link` on to, if a sign-in is waiting for it.
fn target(dir: &Path, link: &str) -> Result<Option<String>, String> {
    let url = reqwest::Url::parse(link).map_err(|e| format!("`{link}` isn't a link: {e}"))?;
    let Some(state) = param(&url, "state").filter(|s| valid_state(s)) else {
        return Ok(None);
    };
    let Ok(port) = std::fs::read_to_string(dir.join(state)) else {
        return Ok(None);
    };
    let port: u16 = port
        .trim()
        .parse()
        .map_err(|_| "a waiting sign-in's port is unreadable".to_string())?;
    let query = url.query().unwrap_or("");
    Ok(Some(format!("http://127.0.0.1:{port}/callback?{query}")))
}

/// Pass `link` on to the sign-in waiting for it. `false` when none is, e.g. a link meant for
/// Lumo Desktop.
pub async fn forward(link: &str) -> Result<bool, String> {
    let Some(target) = target(&dir(), link)? else {
        return Ok(false);
    };
    reqwest::Client::builder()
        .no_proxy()
        .build()
        .map_err(|e| e.to_string())?
        .get(&target)
        .send()
        .await
        .map_err(|e| format!("couldn't reach the sign-in waiting in Owl: {e}"))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const AUTH: &str = "https://slack.com/oauth/v2_user/authorize?client_id=c&state=Ab-c_9&x=1";

    #[test]
    fn a_waiting_sign_in_gets_its_link_until_it_stops() {
        let d = tempfile::tempdir().unwrap();
        let w = Waiting::start_in(d.path(), AUTH, 4242).unwrap();
        let link = "proton-lumo://oauth/callback?code=xyz&state=Ab-c_9";
        assert_eq!(
            target(d.path(), link).unwrap().as_deref(),
            Some("http://127.0.0.1:4242/callback?code=xyz&state=Ab-c_9")
        );
        drop(w);
        assert_eq!(target(d.path(), link).unwrap(), None);
    }

    #[test]
    fn links_for_other_sign_ins_or_with_odd_states_are_left_alone() {
        let d = tempfile::tempdir().unwrap();
        let _w = Waiting::start_in(d.path(), AUTH, 4242).unwrap();
        for link in [
            "proton-lumo://oauth/callback?code=xyz&state=other",
            "proton-lumo://oauth/callback?code=xyz",
            "proton-lumo://oauth/callback?code=xyz&state=..%2FAb-c_9",
            "proton-lumo://login?state=",
        ] {
            assert_eq!(target(d.path(), link).unwrap(), None, "{link}");
        }
        assert!(Waiting::start_in(d.path(), "https://x/authorize?state=a/b", 1).is_err());
    }
}
