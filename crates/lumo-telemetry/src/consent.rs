//! Whether events may be sent. Local opt-outs win; otherwise the Proton account decides, through
//! the same `Telemetry` setting the web and desktop apps follow.

use std::path::Path;

use serde_json::Value;

/// What the local settings allow, before asking the account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Local {
    /// Turned off on this machine; the reason is for `lumo telemetry status`.
    Off(&'static str),
    /// Up to the account's setting.
    AskAccount,
    /// `LUMO_TELEMETRY=dry-run`: build events and log them, but send nothing and ask no one.
    DryRun,
}

/// Owl: telemetry is off for good (the crate's own tests still exercise the logic).
const OWL_TELEMETRY_OFF: bool = !cfg!(test);

/// Local opt-outs, first match wins: `LUMO_TELEMETRY`, `DO_NOT_TRACK`, then `"telemetry": false`
/// in `~/.lumo/config.json`.
pub fn local(env: impl Fn(&str) -> Option<String>, home: &Path) -> Local {
    // Owl never sends telemetry to Proton or anyone else.
    if OWL_TELEMETRY_OFF {
        return Local::Off("Owl has no telemetry");
    }
    match env("LUMO_TELEMETRY").map(|v| v.trim().to_ascii_lowercase()) {
        Some(v) if v == "dry-run" => return Local::DryRun,
        Some(v) if matches!(v.as_str(), "0" | "false" | "off" | "no") => {
            return Local::Off("LUMO_TELEMETRY is off");
        }
        _ => {}
    }
    if env("DO_NOT_TRACK").is_some_and(|v| !v.trim().is_empty() && v.trim() != "0") {
        return Local::Off("DO_NOT_TRACK is set");
    }
    let config = std::fs::read_to_string(home.join("config.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok());
    if config.is_some_and(|c| c.get("telemetry") == Some(&Value::Bool(false))) {
        return Local::Off("\"telemetry\": false in config.json");
    }
    Local::AskAccount
}

/// What the account says, as far as we could find out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Yes,
    /// The setting is off: nothing may be sent, and nothing kept to send later.
    No,
    /// The settings couldn't be fetched (offline, timeout): send nothing for now.
    Unknown,
}

/// The account's answer, from a `core/v4/settings` response: `UserSettings.Telemetry` is 1 when
/// the user allows usage data. Anything else, a missing field included, means no.
pub fn account_allows(settings: &Value) -> bool {
    matches!(
        settings.pointer("/UserSettings/Telemetry"),
        Some(Value::Number(n)) if n.as_i64() == Some(1)
    ) || settings.pointer("/UserSettings/Telemetry") == Some(&Value::Bool(true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| {
            pairs
                .iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.to_string())
        }
    }

    #[test]
    fn local_opt_outs_win_in_order() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(local(env(&[]), home.path()), Local::AskAccount);
        assert_eq!(
            local(env(&[("LUMO_TELEMETRY", "0")]), home.path()),
            Local::Off("LUMO_TELEMETRY is off")
        );
        assert_eq!(
            local(env(&[("LUMO_TELEMETRY", "dry-run")]), home.path()),
            Local::DryRun
        );
        assert_eq!(
            local(env(&[("DO_NOT_TRACK", "1")]), home.path()),
            Local::Off("DO_NOT_TRACK is set")
        );
        assert_eq!(
            local(env(&[("DO_NOT_TRACK", "0")]), home.path()),
            Local::AskAccount
        );

        std::fs::write(home.path().join("config.json"), r#"{"telemetry": false}"#).unwrap();
        assert_eq!(
            local(env(&[]), home.path()),
            Local::Off("\"telemetry\": false in config.json")
        );
        // A dry run sends nothing, so it may run even where the config opts out.
        assert_eq!(
            local(env(&[("LUMO_TELEMETRY", "dry-run")]), home.path()),
            Local::DryRun
        );
    }

    #[test]
    fn only_an_explicit_yes_from_the_account_counts() {
        assert!(account_allows(
            &json!({"Code": 1000, "UserSettings": {"Telemetry": 1}})
        ));
        assert!(!account_allows(
            &json!({"Code": 1000, "UserSettings": {"Telemetry": 0}})
        ));
        assert!(!account_allows(&json!({"Code": 1000, "UserSettings": {}})));
        assert!(!account_allows(&json!(null)));
    }
}
