//! What a provider's `GET /models` says it serves. Lumo adds names, descriptions, context sizes
//! and capabilities to OpenAI's `{id, owned_by}`; other servers may send only ids.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Tokens of prompt plus reply the model can hold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_length: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vision: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    /// Set when the model is deprecated: the model to move to, or empty if none was named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced_by: Option<String>,
}

impl ModelInfo {
    pub fn label(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.id)
    }

    /// Whether `query` names this model: its id (with or without Ollama's `:latest`), an alias,
    /// its display name, or a Lumo id without the prefix (`max` for `lumo-max`), ignoring case.
    pub fn answers_to(&self, query: &str) -> bool {
        let q = query.trim().to_lowercase();
        let id = self.id.to_lowercase();
        let short = self.id.rsplit_once('-').map(|(p, s)| (p.to_lowercase(), s));
        id == q
            || id.strip_suffix(":latest") == Some(q.as_str())
            || self.aliases.iter().any(|a| a.to_lowercase() == q)
            || self.name.as_ref().is_some_and(|n| n.to_lowercase() == q)
            || short.is_some_and(|(p, s)| p == "lumo" && s.to_lowercase() == q)
    }
}

/// The models in a `/models` response, leaving out archived ones.
pub fn parse_models(body: &Value) -> Vec<ModelInfo> {
    let Some(data) = body.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    data.iter()
        .filter(|m| !m["archived"].as_bool().unwrap_or(false))
        .filter_map(|m| {
            let caps = &m["capabilities"];
            Some(ModelInfo {
                id: m["id"].as_str()?.to_string(),
                name: m["name"].as_str().map(String::from),
                description: m["description"].as_str().map(String::from),
                // Lumo and OpenRouter say `max_context_length` / `context_length`; Anthropic
                // `max_input_tokens`; vLLM `max_model_len`; some others `context_window`.
                context_length: [
                    "max_context_length",
                    "context_length",
                    "max_input_tokens",
                    "context_window",
                    "max_model_len",
                ]
                .iter()
                .find_map(|k| m[*k].as_u64()),
                vision: caps["vision"].as_bool(),
                tools: caps["function_calling"].as_bool(),
                aliases: m["aliases"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(String::from)
                            .collect()
                    })
                    .unwrap_or_default(),
                replaced_by: (!m["deprecation"].is_null()).then(|| {
                    m["deprecation_replacement_model"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string()
                }),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_lumo_models() {
        let body = json!({"object":"list","data":[
            {"object":"model","id":"lumo-lite","owned_by":"proton",
             "capabilities":{"completion_chat":true,"function_calling":true,"vision":true},
             "name":"Lumo Lite","description":"Fast, efficient model for everyday tasks.",
             "max_context_length":131072,"aliases":[],"deprecation":null,
             "deprecation_replacement_model":null,"archived":false},
            {"object":"model","id":"lumo-old","name":"Lumo Old","deprecation":{"date":"2026-01-01"},
             "deprecation_replacement_model":"lumo-max","archived":false},
            {"object":"model","id":"lumo-gone","archived":true},
            {"object":"model","id":"qwen3","owned_by":"ollama"}
        ]});
        let models = parse_models(&body);
        let ids: Vec<_> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["lumo-lite", "lumo-old", "qwen3"]);
        let lite = &models[0];
        assert_eq!(lite.label(), "Lumo Lite");
        assert_eq!(lite.context_length, Some(131_072));
        assert_eq!((lite.vision, lite.tools), (Some(true), Some(true)));
        assert_eq!(lite.replaced_by, None);
        assert_eq!(models[1].replaced_by.as_deref(), Some("lumo-max"));
        assert_eq!(models[2].label(), "qwen3");
        assert!(parse_models(&json!({"error": "nope"})).is_empty());
    }

    #[test]
    fn answers_to_ids_names_and_short_names() {
        let m = ModelInfo {
            id: "lumo-max".into(),
            name: Some("Lumo Max".into()),
            aliases: vec!["big".into()],
            ..Default::default()
        };
        for q in ["lumo-max", "LUMO-MAX", "Lumo Max", "max", "big"] {
            assert!(m.answers_to(q), "{q}");
        }
        assert!(!m.answers_to("lite"));
        let other = ModelInfo {
            id: "qwen3-coder".into(),
            ..Default::default()
        };
        assert!(!other.answers_to("coder"));
        let tagged = ModelInfo {
            id: "qwen3:latest".into(),
            ..Default::default()
        };
        assert!(tagged.answers_to("qwen3"));
    }
}
