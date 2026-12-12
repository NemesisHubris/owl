//! Signing in to a Proton account, and saving Lumo Code sessions to it as zero-access Lumo
//! conversations that the web and desktop apps can open.
//!
//! Sign-in uses Proton's session fork: account (in the browser) pushes a child session plus the
//! user's key password, encrypted to a key only this process knows. The key password is used once,
//! to unlock the Lumo master key, and then dropped: what is stored is the session tokens and the
//! master key, which decrypts Lumo data but not the user's mail or other keys.

pub mod account;
pub mod api;
pub mod fork;
pub mod keys;
pub mod plan;
pub mod store;
pub mod sync;
#[cfg(test)]
mod testing;
pub mod time;

use anyhow::Context;

pub use account::{Account, login};
pub use api::{Api, ApiError, SessionEnded, Tokens, session_ended};

/// Lumo Code's client ID on this platform. The API only accepts registered client IDs in
/// `x-pm-appversion`, and counts each platform under its own.
const CLIENT_ID: &str = if cfg!(target_os = "macos") {
    "macos-lumo-cli"
} else if cfg!(windows) {
    "windows-lumo-cli"
} else {
    "linux-lumo-cli"
};

/// Client IDs the API no longer accepts. Sessions forked under one have to sign in again.
const RETIRED_CLIENT_IDS: &[&str] = &["cli-lumo"];

/// Client ID the forked session belongs to. Account stores the fork under it, and the pull must
/// present the same one.
pub fn client_id() -> String {
    std::env::var("LUMO_CLIENT_ID").unwrap_or_else(|_| CLIENT_ID.into())
}

/// Whether a session forked under `client_id` can no longer be used, unless `LUMO_CLIENT_ID` asks
/// for that ID on purpose.
pub fn client_id_retired(client_id: &str) -> bool {
    RETIRED_CLIENT_IDS.contains(&client_id) && client_id != self::client_id()
}

/// The Lumo Code release this build is based on. Owl has its own version numbers, but the API is
/// told this one.
const UPSTREAM_VERSION: &str = "0.6.2";

/// Version sent with the client ID in `x-pm-appversion`.
pub fn app_version() -> String {
    std::env::var("LUMO_APP_VERSION").unwrap_or_else(|_| UPSTREAM_VERSION.into())
}

/// Root of the Proton API, as seen by the Lumo web app. `LUMO_API_URL` may pick another Proton
/// environment, but nothing else: the session tokens go wherever this points.
pub fn api_url() -> anyhow::Result<String> {
    match std::env::var("LUMO_API_URL") {
        Ok(url) => {
            proton_url(&url).context("LUMO_API_URL")?;
            Ok(url)
        }
        Err(_) => Ok("https://lumo.proton.me/api".into()),
    }
}

/// Fails unless `url` is https on a Proton domain (`proton.me`, `proton.black`, `proton.dev` or
/// a subdomain). Any port is kept.
pub fn proton_url(url: &str) -> anyhow::Result<()> {
    let parsed = reqwest::Url::parse(url).with_context(|| format!("`{url}` is not a URL"))?;
    let host = parsed.host_str().unwrap_or_default();
    let under = |d: &str| host == d || host.ends_with(&format!(".{d}"));
    let proton = ["proton.me", "proton.black", "proton.dev"]
        .into_iter()
        .any(under);
    if parsed.scheme() != "https" || !proton || !parsed.username().is_empty() {
        anyhow::bail!(
            "`{url}` is not a Proton address (https on proton.me, proton.black or proton.dev)"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_platform_signs_in_under_its_own_client_id() {
        let expected = if cfg!(target_os = "macos") {
            "macos-lumo-cli"
        } else if cfg!(windows) {
            "windows-lumo-cli"
        } else {
            "linux-lumo-cli"
        };
        assert_eq!(CLIENT_ID, expected);
        assert!(!client_id_retired(CLIENT_ID));
    }

    #[test]
    fn session_tokens_only_go_to_proton_addresses() {
        for ok in [
            "https://lumo.proton.me/api",
            "https://lumo.qa.proton.black/api",
            "https://lumo.proton.dev:8443/api",
            "https://account.proton.me",
        ] {
            assert!(proton_url(ok).is_ok(), "{ok}");
        }
        for bad in [
            "http://lumo.proton.me/api",
            "https://lumo.proton.me.evil.net/api",
            "https://evilproton.me/api",
            "https://user@lumo.proton.me/api",
            "https://127.0.0.1/api",
            "lumo.proton.me/api",
        ] {
            assert!(proton_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn sessions_from_the_shared_client_id_have_to_sign_in_again() {
        if std::env::var_os("LUMO_CLIENT_ID").is_none() {
            assert!(client_id_retired("cli-lumo"));
        }
    }
}
