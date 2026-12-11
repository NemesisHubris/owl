//! Commands the model runs don't get the user's secrets. Variables whose names look like keys,
//! tokens, passwords or credentials are taken out of their environment, so a command (or
//! something it prints) can't hand them to the model. `"shell": { "pass_env": ["GH_TOKEN"] }` in
//! `$LUMO_HOME/config.json` lets named ones through; `"shell": { "keep_secrets": true }` turns
//! this off. Read from the user's config on every command. Owl addition.

use std::collections::BTreeSet;
use std::path::Path;

use serde_json::Value;

/// Names that look secret but commands need: the ssh agent's socket is a path, not a secret.
const ALWAYS_PASSED: &[&str] = &["SSH_AUTH_SOCK", "GPG_AGENT_INFO", "GPG_TTY"];

/// Words in a name (split at `_`, `-` and `.`) that mark a secret.
const WORDS: &[&str] = &[
    "KEY",
    "KEYS",
    "TOKEN",
    "TOKENS",
    "SECRET",
    "SECRETS",
    "PASSWORD",
    "PASSWD",
    "PASSPHRASE",
    "CREDENTIAL",
    "CREDENTIALS",
    "AUTH",
    "APIKEY",
    "PAT",
    "COOKIE",
    "BEARER",
];

/// Endings that mark a secret when the name is one word run together (`GITHUBTOKEN`, `MYAPIKEY`).
const ENDINGS: &[&str] = &["APIKEY", "TOKEN", "SECRET", "PASSWORD", "PASSPHRASE"];

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Settings {
    pub keep_secrets: bool,
    pub pass: BTreeSet<String>,
}

pub fn looks_secret(name: &str) -> bool {
    let up = name.to_ascii_uppercase();
    if ALWAYS_PASSED.contains(&up.as_str()) {
        return false;
    }
    up.split(['_', '-', '.']).any(|w| WORDS.contains(&w)) || ENDINGS.iter().any(|e| up.ends_with(e))
}

fn settings_in(home: &Path) -> Settings {
    let config = std::fs::read_to_string(home.join("config.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok());
    let Some(shell) = config.as_ref().and_then(|c| c.get("shell")) else {
        return Settings::default();
    };
    Settings {
        keep_secrets: shell
            .get("keep_secrets")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        pass: shell
            .get("pass_env")
            .and_then(Value::as_array)
            .map(|a| {
                (a.iter())
                    .filter_map(Value::as_str)
                    .map(str::to_ascii_uppercase)
                    .collect()
            })
            .unwrap_or_default(),
    }
}

/// The variables of this process's environment that a command must not get.
pub fn hidden() -> Vec<String> {
    hidden_from(
        std::env::vars_os().filter_map(|(k, _)| k.into_string().ok()),
        &settings_in(&crate::lumo_home()),
    )
}

fn hidden_from(names: impl Iterator<Item = String>, s: &Settings) -> Vec<String> {
    if s.keep_secrets {
        return vec![];
    }
    names
        .filter(|n| looks_secret(n) && !s.pass.contains(&n.to_ascii_uppercase()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_recognises_secret_names_and_leaves_ordinary_ones() {
        for secret in [
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "GITHUB_TOKEN",
            "GH_TOKEN",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_SESSION_TOKEN",
            "NPM_TOKEN",
            "DB_PASSWORD",
            "MYAPIKEY",
            "GITHUBTOKEN",
            "docker_auth",
            "LUMO_API_KEY",
            "GITLAB_PAT",
            "PRIVATE_KEY",
        ] {
            assert!(looks_secret(secret), "{secret}");
        }
        for plain in [
            "PATH",
            "HOME",
            "SHELL",
            "EDITOR",
            "KEYBOARD_LAYOUT",
            "XKB_DEFAULT_LAYOUT",
            "SSH_AUTH_SOCK",
            "LESSKEY",
            "PATHEXT",
            "TERM",
            "LANG",
            "OWL_CODE",
            "LUMO_HOME",
            "GPG_TTY",
        ] {
            assert!(!looks_secret(plain), "{plain}");
        }
    }

    #[test]
    fn the_user_can_let_names_through_or_turn_it_off() {
        let names = || {
            ["GH_TOKEN", "OPENAI_API_KEY", "PATH"]
                .map(String::from)
                .into_iter()
        };
        let home = tempfile::tempdir().unwrap();
        assert_eq!(
            hidden_from(names(), &settings_in(home.path())),
            ["GH_TOKEN", "OPENAI_API_KEY"]
        );
        std::fs::write(
            home.path().join("config.json"),
            r#"{"shell":{"pass_env":["gh_token"]}}"#,
        )
        .unwrap();
        assert_eq!(
            hidden_from(names(), &settings_in(home.path())),
            ["OPENAI_API_KEY"]
        );
        std::fs::write(
            home.path().join("config.json"),
            r#"{"shell":{"keep_secrets":true}}"#,
        )
        .unwrap();
        assert!(hidden_from(names(), &settings_in(home.path())).is_empty());
        // A broken config hides, never shows.
        std::fs::write(home.path().join("config.json"), "{ nope").unwrap();
        assert_eq!(hidden_from(names(), &settings_in(home.path())).len(), 2);
    }
}
