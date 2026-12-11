use std::path::{Path, PathBuf};

use anyhow::Result;
use lumo_tui::commands::{Command, Commands, Running};

fn save_model(home: &Path, provider: &str, model: &str) -> Result<()> {
    save(home, &[("model", model), ("provider", provider)])
}

/// Make `provider` the default, with `model`. Without one, a model saved for the same provider
/// stays, and one saved for another is dropped, so the provider's own default is used.
pub(crate) fn save_provider(home: &Path, provider: &str, model: Option<&str>) -> Result<()> {
    edit(home, |object| {
        let same = object.get("provider").and_then(|p| p.as_str()) == Some(provider);
        object.insert("provider".into(), provider.into());
        match model {
            Some(m) => {
                object.insert("model".into(), m.into());
            }
            None if !same => {
                object.remove("model");
            }
            None => {}
        }
    })
}

/// Set top-level keys in `config.json`, keeping everything else in it.
fn save(home: &Path, keys: &[(&str, &str)]) -> Result<()> {
    edit(home, |object| {
        for (k, v) in keys {
            object.insert((*k).into(), (*v).into());
        }
    })
}

fn edit(
    home: &Path,
    change: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>),
) -> Result<()> {
    lumo_tools::config::edit(home, change).map_err(anyhow::Error::msg)
}

/// Add persistence for explicit /model selections without coupling it to account commands.
pub(crate) struct RememberModel<C> {
    inner: C,
    home: PathBuf,
    provider: String,
    connectors: Option<std::sync::Arc<dyn lumo_tui::connectors::Connectors>>,
}

impl<C> RememberModel<C> {
    pub(crate) fn new(inner: C, home: PathBuf, provider: String) -> Self {
        Self {
            inner,
            home,
            provider,
            connectors: None,
        }
    }

    /// What `/mcp` manages.
    pub(crate) fn with_connectors(
        self,
        connectors: std::sync::Arc<dyn lumo_tui::connectors::Connectors>,
    ) -> Self {
        Self {
            connectors: Some(connectors),
            ..self
        }
    }
}

impl<C: Commands> Commands for RememberModel<C> {
    fn list(&self) -> &[Command] {
        self.inner.list()
    }
    fn run(&self, name: &str, arg: &str) -> Option<Running> {
        self.inner.run(name, arg)
    }
    fn run_streaming(
        &self,
        name: &str,
        arg: &str,
        send: tokio::sync::mpsc::UnboundedSender<lumo_tui::commands::Output>,
    ) -> bool {
        self.inner.run_streaming(name, arg, send)
    }
    fn save_model(&self, model: &str) -> std::result::Result<(), String> {
        save_model(&self.home, &self.provider, model).map_err(|e| format!("{e:#}"))
    }
    fn save_preference(&self, key: &str, value: &str) -> std::result::Result<(), String> {
        save(&self.home, &[(key, value)]).map_err(|e| format!("{e:#}"))
    }
    fn command_usage(&self) -> Vec<(String, u32)> {
        std::fs::read_to_string(self.home.join("command-usage.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<std::collections::BTreeMap<String, u32>>(&t).ok())
            .map(|m| m.into_iter().collect())
            .unwrap_or_default()
    }
    fn save_command_usage(&self, counts: &[(String, u32)]) {
        let map: std::collections::BTreeMap<&str, u32> =
            counts.iter().map(|(n, c)| (n.as_str(), *c)).collect();
        if let Ok(text) = serde_json::to_string_pretty(&map) {
            let _ = std::fs::write(self.home.join("command-usage.json"), text);
        }
    }
    fn connectors(&self) -> Option<std::sync::Arc<dyn lumo_tui::connectors::Connectors>> {
        self.connectors.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    struct Empty;
    impl Commands for Empty {
        fn list(&self) -> &[Command] {
            &[]
        }
        fn run(&self, _: &str, _: &str) -> Option<Running> {
            None
        }
    }

    #[test]
    fn model_selection_preserves_other_settings_and_saves_its_provider() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("config.json");
        std::fs::write(&path, r#"{"mouse_selection":"classic","plugins":{"example":{"enabled":true}},"model":"lumo-lite"}"#).unwrap();
        RememberModel::new(Empty, home.path().to_path_buf(), "ollama".into())
            .save_model("qwen3")
            .unwrap();
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["model"], "qwen3");
        assert_eq!(saved["provider"], "ollama");
        assert_eq!(saved["mouse_selection"], "classic");
        assert_eq!(saved["plugins"]["example"]["enabled"], true);
        let mut cli = crate::Cli::try_parse_from(["lumo"]).unwrap();
        crate::apply_preferences(&mut cli, home.path()).unwrap();
        assert_eq!(cli.model.as_deref(), Some("qwen3"));
        assert_eq!(cli.provider.as_deref(), Some("ollama"));
    }

    #[test]
    fn model_selection_creates_missing_user_configuration() {
        let parent = tempfile::tempdir().unwrap();
        let home = parent.path().join("new-home");
        save_model(&home, "lumo", "lumo-max").unwrap();
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(home.join("config.json")).unwrap()).unwrap();
        assert_eq!(
            saved,
            serde_json::json!({"model":"lumo-max", "provider":"lumo"})
        );
    }

    #[test]
    fn model_selection_never_overwrites_invalid_configuration() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("config.json");
        for original in ["{invalid", "[]", "null"] {
            std::fs::write(&path, original).unwrap();
            assert!(save_model(home.path(), "lumo", "lumo-max").is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        }
    }
}
