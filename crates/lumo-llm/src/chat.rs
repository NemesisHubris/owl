//! OpenAI-shaped `/chat/completions` streaming client with the Lumo dialect
//! (`lumo-api-client/core/chat-completions.ts`, `lumo-infra/crates/lumo-types/src/openai.rs`).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use futures::StreamExt;
use lumo_crypto::u2l::{RequestEncryption, lumo_production_key};
use proton_crypto_account::proton_crypto::new_pgp_provider;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::sse::SseDecoder;
use crate::{
    ChatMessage, ChatRequest, EventRx, FinishReason, Image, LlmError, Provider, StreamEvent,
    ToolCall, Usage,
};

const JSON_SCHEMA_DRAFT: &str = "https://json-schema.org/draft/2020-12/schema";
/// How long a reply may go without sending anything before it counts as lost: a server that
/// stops mid-reply would otherwise leave the session waiting for ever.
const STALL: Duration = Duration::from_secs(120);

/// Top-level request fields Lumo Code sets itself, which `extra_body` may not carry.
pub const RESERVED_BODY_FIELDS: &[&str] = &[
    "model",
    "messages",
    "stream",
    "stream_options",
    "tools",
    "tool_choice",
];

/// Further fields Lumo Code sets for providers with Lumo's extensions.
pub const RESERVED_LUMO_BODY_FIELDS: &[&str] = &["reasoning_effort", "lumo"];

/// Lumo-specific request extensions. Everything else about Lumo's API is plain OpenAI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LumoExtensions {
    /// Encrypt every turn to Lumo's key and decrypt every streamed chunk (U2L).
    pub u2l: bool,
}

/// A streaming client for any OpenAI-compatible `/chat/completions` endpoint.
#[derive(Clone)]
pub struct ChatCompletions {
    id: String,
    client: reqwest::Client,
    url: String,
    models_url: String,
    api_key: Option<String>,
    headers: Vec<(String, String)>,
    extra_body: serde_json::Map<String, Value>,
    lumo: Option<LumoExtensions>,
    /// How much to think, as the user asked for it, and how this provider spells it.
    effort: Arc<std::sync::Mutex<Option<(EffortStyle, String)>>>,
    /// How this provider spells a thinking level, so `/effort` can set one later (Owl).
    effort_style: EffortStyle,
    /// Set once the provider refused the effort field: later requests leave it out.
    effort_refused: Arc<AtomicBool>,
    /// `/models`, fetched once for the vision check; `None` if that failed.
    models: std::sync::Arc<tokio::sync::OnceCell<Option<Vec<crate::ModelInfo>>>>,
}

/// How a provider takes "how hard to think" on `/chat/completions`. The user's word is passed
/// on as written (`off` becomes `none`), so a provider's own levels work too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffortStyle {
    /// `"reasoning_effort": "<level>"`: OpenAI, Gemini, Ollama, DeepSeek, Groq, vLLM and most others.
    ReasoningEffort,
    /// `"reasoning": {"effort": "<level>"}`: OpenRouter.
    OpenRouter,
    /// The provider has no such field on this endpoint (or ignores it): send nothing.
    Never,
}

impl EffortStyle {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "reasoning_effort" | "openai" => Some(Self::ReasoningEffort),
            "openrouter" => Some(Self::OpenRouter),
            "none" | "never" => Some(Self::Never),
            _ => None,
        }
    }
}

impl ChatCompletions {
    /// `base_url` is the OpenAI-style root that `/chat/completions` is appended to, e.g.
    /// `https://api.openai.com/v1` or `https://lumo.proton.me/api/ai/v1`.
    pub fn new(id: &str, base_url: &str, api_key: Option<String>) -> Self {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(30))
            .user_agent(concat!("lumo-code/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("reqwest client");
        Self {
            id: id.into(),
            client,
            url: format!("{}/chat/completions", base_url.trim_end_matches('/')),
            models_url: format!("{}/models", base_url.trim_end_matches('/')),
            api_key,
            headers: Vec::new(),
            extra_body: serde_json::Map::new(),
            lumo: None,
            effort: Arc::default(),
            effort_style: EffortStyle::Never,
            effort_refused: Arc::default(),
            models: std::sync::Arc::new(tokio::sync::OnceCell::new()),
        }
    }

    /// Whether this provider wants the model's earlier thinking sent back with its tool calls
    /// (DeepSeek's thinking mode refuses a request that leaves it out).
    fn replays_reasoning(&self) -> bool {
        self.lumo.is_none() && (self.id == "deepseek" || self.url.contains("api.deepseek.com"))
    }

    pub fn with_chat_completions_url(mut self, url: impl Into<String>) -> Self {
        self.url = url.into();
        self
    }

    pub fn with_lumo(mut self, ext: LumoExtensions) -> Self {
        self.lumo = Some(ext);
        self
    }

    /// Ask for this much thinking (`off`, `low`, `medium`, `high`, `xhigh`, `max`), spelled the way
    /// `style` says. Without it nothing about thinking is sent, which every model accepts.
    pub fn with_effort(mut self, style: EffortStyle, level: &str) -> Self {
        let level = if level == "off" { "none" } else { level };
        self.effort_style = style;
        // A new cell, so a clone made earlier isn't changed with it.
        self.effort = Arc::new(std::sync::Mutex::new(
            (style != EffortStyle::Never).then(|| (style, level.to_string())),
        ));
        self
    }

    /// How this provider spells a thinking level, without asking for one yet (Owl): `/effort`
    /// can then set it in a session.
    pub fn with_effort_style(mut self, style: EffortStyle) -> Self {
        self.effort_style = style;
        self
    }

    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// A field added to every request body. It never replaces a field Lumo Code sets itself.
    pub fn with_extra_body(mut self, name: impl Into<String>, value: Value) -> Self {
        self.extra_body.insert(name.into(), value);
        self
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    fn u2l(&self) -> bool {
        self.lumo.is_some_and(|l| l.u2l)
    }

    fn encryption(&self) -> Option<RequestEncryption> {
        self.u2l().then(RequestEncryption::generate)
    }

    pub(crate) fn build_body(
        &self,
        req: &ChatRequest,
        enc: Option<&RequestEncryption>,
    ) -> Result<Value, LlmError> {
        let lumo = self.lumo.is_some();
        // U2L encrypts only `content`, so tool calls travel as `lumo_tool_call` messages whose
        // content is the call JSON; the scheduler turns them back into native `tool_calls`.
        let lumo_roles = enc.is_some();
        let text = |role: &str, content: &str| -> Result<Value, LlmError> {
            Ok(match enc {
                Some(e) => json!({
                    "role": role,
                    "content": e.encrypt_turn(content).map_err(|e| LlmError::Crypto(e.to_string()))?,
                    "encrypted": true,
                }),
                None => json!({ "role": role, "content": content }),
            })
        };

        let mut messages = Vec::new();
        // Thinking is sent back only for the tool calls of the turn being answered.
        let this_turn = req
            .messages
            .iter()
            .rposition(|m| matches!(m, ChatMessage::User { .. }))
            .unwrap_or(0);
        for (at, m) in req.messages.iter().enumerate() {
            match m {
                ChatMessage::System { content } => messages.push(text("system", content)?),
                ChatMessage::User { content, images } if images.is_empty() => {
                    messages.push(text("user", content)?)
                }
                ChatMessage::User { content, images } => {
                    messages.push(multimodal("user", content, images, enc, lumo)?)
                }
                ChatMessage::Assistant {
                    content,
                    tool_calls,
                    images,
                    ..
                } if lumo_roles => {
                    if !images.is_empty() {
                        messages.push(multimodal("assistant", content, images, enc, lumo)?);
                    } else if !content.is_empty() {
                        messages.push(text("assistant", content)?);
                    }
                    for tc in tool_calls {
                        let args: Value = serde_json::from_str(&tc.arguments)
                            .unwrap_or_else(|_| Value::String(tc.arguments.clone()));
                        let canonical =
                            json!({ "id": tc.id, "name": tc.name, "arguments": args }).to_string();
                        messages.push(text("lumo_tool_call", &canonical)?);
                    }
                }
                ChatMessage::Assistant {
                    content,
                    tool_calls,
                    reasoning,
                    images,
                    ..
                } => {
                    // Images the assistant made go back only to Lumo, which made them.
                    let mut msg = if lumo && !images.is_empty() {
                        multimodal("assistant", content, images, enc, lumo)?
                    } else {
                        json!({ "role": "assistant", "content": content })
                    };
                    // DeepSeek's thinking mode wants the thinking behind these tool calls back.
                    if let Some(r) = reasoning.as_ref().filter(|_| {
                        at > this_turn && !tool_calls.is_empty() && self.replays_reasoning()
                    }) {
                        msg["reasoning_content"] = json!(r);
                    }
                    if !tool_calls.is_empty() {
                        msg["tool_calls"] = tool_calls
                            .iter()
                            .map(|tc| {
                                json!({
                                    "id": tc.id,
                                    "type": "function",
                                    "function": { "name": tc.name, "arguments": tc.arguments },
                                })
                            })
                            .collect();
                    }
                    messages.push(msg);
                }
                // The Lumo scheduler pairs results with the preceding `lumo_tool_call` itself.
                ChatMessage::Tool { content, .. } if lumo_roles => {
                    messages.push(text("tool", content)?)
                }
                ChatMessage::Tool {
                    tool_call_id,
                    content,
                } => messages.push(json!({
                    "role": "tool",
                    "tool_call_id": tool_call_id,
                    "content": content,
                })),
            }
        }

        let mut tools: Vec<Value> = Vec::new();
        if lumo {
            tools.extend(req.server_tools.iter().map(|n| json!({ "name": n })));
        }
        for t in &req.tools {
            let mut params = t.parameters.clone();
            if lumo && params.get("$schema").is_none() {
                params["$schema"] = json!(JSON_SCHEMA_DRAFT);
            }
            tools.push(json!({
                "type": "function",
                "function": { "name": t.name, "description": t.description, "parameters": params },
            }));
        }

        let mut body = json!({
            "model": req.model,
            "messages": messages,
            "stream": true,
            "stream_options": { "include_usage": true },
        });
        if !tools.is_empty() {
            body["tools"] = Value::Array(tools);
            body["tool_choice"] = json!(if req.no_tool_calls { "none" } else { "auto" });
        }
        if lumo {
            body["reasoning_effort"] = json!(if req.reasoning { "high" } else { "none" });
            let mut ext = json!({ "client_type": "api" });
            if let Some(e) = enc {
                let crypto = |e: lumo_crypto::Error| LlmError::Crypto(e.to_string());
                let provider = new_pgp_provider();
                let lumo_key = lumo_production_key(&provider).map_err(crypto)?;
                ext["request_key"] = json!(
                    e.encrypted_request_key(&provider, &lumo_key)
                        .map_err(crypto)?
                );
                ext["request_id"] = json!(e.request_id().to_string());
            }
            body["lumo"] = ext;
        }
        if let Some(obj) = body.as_object_mut() {
            for (k, v) in &self.extra_body {
                obj.entry(k.clone()).or_insert_with(|| v.clone());
            }
            // The user's own `extra_body` wins over `--effort`.
            let asked = self
                .effort
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some((style, level)) = asked
                .as_ref()
                .filter(|_| !lumo && !self.effort_refused.load(Ordering::Relaxed))
            {
                match style {
                    EffortStyle::ReasoningEffort => {
                        obj.entry("reasoning_effort")
                            .or_insert_with(|| json!(level));
                    }
                    EffortStyle::OpenRouter => {
                        obj.entry("reasoning")
                            .or_insert_with(|| json!({ "effort": level }));
                    }
                    EffortStyle::Never => {}
                }
            }
        }
        Ok(body)
    }
}

impl Provider for ChatCompletions {
    fn id(&self) -> &str {
        &self.id
    }

    fn encrypted(&self) -> bool {
        self.u2l()
    }

    fn effort(&self) -> Option<String> {
        (self
            .effort
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref())
        .map(|(_, level)| {
            if level == "none" {
                "off".to_string()
            } else {
                level.clone()
            }
        })
    }

    fn set_effort(&self, level: &str) -> bool {
        if self.effort_style == EffortStyle::Never || self.lumo.is_some() {
            return false;
        }
        let level = if level == "off" { "none" } else { level };
        *self.effort.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((self.effort_style, level.to_string()));
        self.effort_refused.store(false, Ordering::Relaxed);
        true
    }

    fn stream(&self, request: ChatRequest) -> EventRx {
        let (tx, rx) = mpsc::channel(256);
        let this = self.clone();
        tokio::spawn(async move {
            let run = this.run(request, &tx);
            tokio::select! {
                res = run => {
                    if let Err(e) = res {
                        let _ = tx.send(Err(e)).await;
                    }
                }
                _ = tx.closed() => {}
            }
        });
        rx
    }

    fn models(&self) -> crate::ModelsFuture {
        let this = self.clone();
        Box::pin(async move {
            let mut http = this
                .client
                .get(&this.models_url)
                .timeout(Duration::from_secs(15));
            if let Some(key) = &this.api_key {
                http = http.bearer_auth(key);
            }
            for (k, v) in &this.headers {
                http = http.header(k, v);
            }
            let resp = http
                .send()
                .await
                .map_err(|e| LlmError::Network(e.to_string()))?;
            let status = resp.status();
            if !status.is_success() {
                return Err(LlmError::Http {
                    status: status.as_u16(),
                    body: resp.text().await.unwrap_or_default(),
                });
            }
            let body: Value = resp
                .json()
                .await
                .map_err(|e| LlmError::Network(e.to_string()))?;
            Ok(crate::parse_models(&body))
        })
    }
}

impl ChatCompletions {
    /// Whether `model` takes images, as `/models` says. The image tools need it; when the list
    /// can't be had or doesn't say, the answer is yes and the API decides.
    async fn takes_images(&self, model: &str) -> bool {
        let models = (self.models)
            .get_or_init(|| async { Provider::models(self).await.ok() })
            .await;
        let listed = models.iter().flatten().find(|m| m.answers_to(model));
        listed.and_then(|m| m.vision) != Some(false)
    }

    async fn run(
        &self,
        mut request: ChatRequest,
        tx: &mpsc::Sender<Result<StreamEvent, LlmError>>,
    ) -> Result<(), LlmError> {
        let image_tool = |t: &String| crate::LUMO_IMAGE_TOOLS.contains(&t.as_str());
        if self.lumo.is_some()
            && request.server_tools.iter().any(image_tool)
            && !self.takes_images(&request.model).await
        {
            request.server_tools.retain(|t| !image_tool(t));
        }
        let enc = self.encryption();
        let body = self.build_body(&request, enc.as_ref())?;

        let mut http = self.client.post(&self.url).json(&body);
        if let Some(key) = &self.api_key {
            http = http.bearer_auth(key);
        }
        for (k, v) in &self.headers {
            http = http.header(k, v);
        }
        let resp = tokio::time::timeout(STALL, http.send())
            .await
            .map_err(|_| stalled())?
            .map_err(|e| LlmError::Network(e.to_string()))?;
        let status = resp.status();
        if !status.is_success() {
            // Owl: how long the service asked to wait, in seconds, for a message that says so.
            let wait = resp
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok())
                .filter(|s| *s > 0);
            let body = resp.text().await.unwrap_or_default();
            let body = error_message(&body).unwrap_or(body);
            // A model that has no thinking setting answers the field with a 400 (OpenAI does for
            // a model that never thinks). Say so, drop the field, and ask again once.
            let lower = body.to_ascii_lowercase();
            if matches!(status.as_u16(), 400 | 422)
                && self
                    .effort
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .is_some()
                && !self.effort_refused.swap(true, Ordering::Relaxed)
                && ["reasoning", "effort", "thinking"]
                    .iter()
                    .any(|w| lower.contains(w))
            {
                let _ = tx
                    .send(Ok(StreamEvent::Notice(format!(
                        "this model does not take a thinking level, so it is not sent (it said: {})",
                        body.chars().take(160).collect::<String>()
                    ))))
                    .await;
                return Box::pin(self.run(request, tx)).await;
            }
            return Err(if status.as_u16() == 429 {
                LlmError::RateLimited(match wait {
                    Some(s) => format!("{body} (the service asks to wait {})", wait_text(s)),
                    None => body,
                })
            } else {
                LlmError::Http {
                    status: status.as_u16(),
                    body,
                }
            });
        }

        let mut state = StreamState {
            enc,
            ..Default::default()
        };
        let mut decoder = SseDecoder::default();
        let mut bytes = resp.bytes_stream();
        let mut done = false;
        'outer: while let Some(chunk) = tokio::time::timeout(STALL, bytes.next())
            .await
            .map_err(|_| stalled())?
        {
            let chunk = chunk.map_err(|e| LlmError::Network(e.to_string()))?;
            debug_sse(&chunk);
            for data in decoder.push(&chunk) {
                if data.trim() == "[DONE]" {
                    done = true;
                    break 'outer;
                }
                for ev in state.handle(&data)? {
                    if tx.send(Ok(ev)).await.is_err() {
                        return Ok(());
                    }
                }
            }
        }
        if let Some(data) = decoder.finish().filter(|d| d.trim() != "[DONE]") {
            for ev in state.handle(&data)? {
                let _ = tx.send(Ok(ev)).await;
            }
        }
        // Closed without `[DONE]` or a finish reason: the connection dropped mid-reply.
        if !done && state.finish_reason.is_none() {
            return Err(LlmError::Network(
                "the reply stopped before it was finished".into(),
            ));
        }
        let _ = tx.send(Ok(state.finish())).await;
        Ok(())
    }
}

/// What a chunk says went wrong, if it is a failure and not a piece of the reply: an `error`
/// field (an object or plain text), or a bare `{"type":"server_error"}` / `{"type":"error"}`.
/// A server error, whether it is the chunk's type or its error's, is [`LlmError::Server`]:
/// final, so the failure shows at once instead of the stream running out and being retried.
fn stream_failure(v: &Value) -> Option<LlmError> {
    let err = v.get("error").filter(|e| !e.is_null());
    let top = v.get("type").and_then(Value::as_str);
    if err.is_none() && !matches!(top, Some("error" | "server_error")) {
        return None;
    }
    let kind = err
        .and_then(|e| e.get("type"))
        .and_then(Value::as_str)
        .or(top);
    let message = err
        .and_then(|e| e.get("message").or(Some(e)))
        .and_then(Value::as_str)
        .or_else(|| v.get("message").and_then(Value::as_str))
        .map(str::to_string);
    if kind.as_deref() == Some("server_error") {
        return Some(LlmError::Server(
            message.unwrap_or_else(|| "server_error".into()),
        ));
    }
    let message = message.unwrap_or_else(|| "unknown error".into());
    let code_value = err.and_then(|e| e.get("code"));
    let code = code_value
        .map(|c| format!(" ({c})"))
        .unwrap_or_default();
    let text = format!("{message}{code}");
    // Asking again only helps for a failure that passes: an overload, a rate limit, a timeout, or
    // the service's own "An error occurred during generation." Anything else (a model that does
    // not exist, a request that is too long, a shape this code has not met) would fail the same
    // way every time, so it is final: shown at once, not retried for minutes.
    let said = format!(
        "{} {} {}",
        kind.unwrap_or_default(),
        code_value.map(|c| c.to_string()).unwrap_or_default(),
        message
    )
    .to_ascii_lowercase();
    let passing = [
        "overloaded",
        "rate_limit",
        "rate limit",
        "timeout",
        "timed out",
        "unavailable",
        "temporarily",
        "error occurred during generation",
    ]
    .iter()
    .any(|w| said.contains(w));
    Some(if passing {
        LlmError::Stream(text)
    } else {
        LlmError::Server(text)
    })
}

fn stalled() -> LlmError {
    LlmError::Network(format!("no reply for {}s", STALL.as_secs()))
}

/// A message with images as OpenAI content parts. Under U2L each part carries its own
/// `encrypted` flag and an image's data URL holds ciphertext of the raw bytes
/// (`lumo-api-client/core/chat-completions.ts` `serializeMessages`). For Lumo, when every image
/// has an ID, the text names them with `<lumo-image id="…" />` markers, which Lumo matches to the
/// images by position, so its image tools and the model know them by the same name every turn.
fn multimodal(
    role: &str,
    content: &str,
    images: &[Image],
    enc: Option<&RequestEncryption>,
    lumo: bool,
) -> Result<Value, LlmError> {
    let crypto = |e: lumo_crypto::Error| LlmError::Crypto(e.to_string());
    let mut parts = Vec::new();
    let marked;
    let content = if lumo && images.iter().all(|i| i.id.is_some()) {
        let markers: Vec<String> = (images.iter())
            .filter_map(|i| i.id.as_deref())
            .map(|id| format!("<lumo-image id=\"{}\" />", id.replace('"', "")))
            .collect();
        marked = [content, &markers.join("\n")]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        marked.as_str()
    } else {
        content
    };
    if !content.is_empty() {
        parts.push(match enc {
            Some(e) => json!({
                "type": "text",
                "text": e.encrypt_turn(content).map_err(crypto)?,
                "encrypted": true,
            }),
            None => json!({ "type": "text", "text": content }),
        });
    }
    for image in images {
        parts.push(match enc {
            Some(e) => {
                let bytes = BASE64
                    .decode(&image.data)
                    .map_err(|e| LlmError::Image(e.to_string()))?;
                json!({
                    "type": "image_url",
                    "image_url": {
                        "url": format!(
                            "data:application/octet-stream;base64,{}",
                            e.encrypt_bytes(&bytes).map_err(crypto)?
                        ),
                        "encrypted": true,
                    },
                })
            }
            None => json!({
                "type": "image_url",
                "image_url": { "url": format!("data:{};base64,{}", image.media_type, image.data) },
            }),
        });
    }
    let mut msg = json!({ "role": role, "content": parts });
    if enc.is_some() {
        msg["encrypted"] = json!(true);
    }
    Ok(msg)
}

fn error_message(body: &str) -> Option<String> {
    let v: Value = serde_json::from_str(body).ok()?;
    v.pointer("/error/message")
        .or_else(|| v.get("Error"))
        .or_else(|| v.get("message"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// With `LUMO_DEBUG_SSE=<file>`, the response stream's bytes as they came, appended to that file:
/// for seeing what a provider actually sends. Off unless set; it holds the whole reply.
fn debug_sse(bytes: &[u8]) {
    use std::io::Write;
    static FILE: std::sync::LazyLock<Option<std::sync::Mutex<std::fs::File>>> =
        std::sync::LazyLock::new(|| {
            let path = std::env::var_os("LUMO_DEBUG_SSE").filter(|p| !p.is_empty())?;
            let file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path);
            file.ok().map(std::sync::Mutex::new)
        });
    if let Some(f) = FILE.as_ref()
        && let Ok(mut f) = f.lock()
    {
        let _ = f.write_all(bytes);
    }
}

#[derive(Default)]
pub(crate) struct StreamState {
    enc: Option<RequestEncryption>,
    model: Option<String>,
    finish_reason: Option<String>,
    calls: BTreeMap<u64, (String, String, String)>,
    announced: std::collections::HashSet<u64>,
}

impl StreamState {
    fn decrypt(&self, s: &str, encrypted: bool) -> Result<String, LlmError> {
        match (&self.enc, encrypted) {
            (Some(e), true) => e
                .decrypt_chunk(s)
                .map_err(|e| LlmError::Crypto(e.to_string())),
            _ => Ok(s.to_string()),
        }
    }

    /// A `lumo.image_data` event's image. As the API sends it (seen 2026-12-13):
    /// `{"object":"lumo.image_data","image":{"id":…,"data":<base64>,"seed":…}}`, the data a JPEG
    /// though the guide says PNG. The Lumo web client's fields (`image_id`, `is_final`, at the top
    /// level) are read too, and a preview that isn't final is skipped.
    fn image(&self, v: &Value) -> Result<Option<StreamEvent>, LlmError> {
        let body = (v.get("image").filter(|b| b.is_object()))
            .or_else(|| v.get("image_data").filter(|b| b.is_object()))
            .unwrap_or(v);
        let field = |k: &str| body.get(k).and_then(Value::as_str);
        if body.get("is_final").and_then(Value::as_bool) == Some(false) {
            return Ok(None);
        }
        let Some(data) = field("data").or_else(|| field("b64_json")) else {
            return Ok(None);
        };
        let data = data.rsplit_once(";base64,").map_or(data, |(_, d)| d);
        let bad = |e: String| LlmError::Stream(format!("bad image from lumo.image_data: {e}"));
        let encrypted = body.get("encrypted").and_then(Value::as_bool) == Some(true);
        let bytes = match (&self.enc, encrypted) {
            (Some(e), true) => {
                let plain = e
                    .decrypt_chunk_bytes(data)
                    .map_err(|e| LlmError::Crypto(e.to_string()))?;
                // The PNG itself, or its base64 as the unencrypted event carries it.
                if plain.starts_with(b"\x89PNG") || plain.starts_with(b"\xFF\xD8\xFF") {
                    plain
                } else {
                    BASE64
                        .decode(plain.trim_ascii())
                        .map_err(|e| bad(e.to_string()))?
                }
            }
            _ => BASE64.decode(data.trim()).map_err(|e| bad(e.to_string()))?,
        };
        let id = field("image_id")
            .or_else(|| field("id"))
            .unwrap_or_default()
            .to_string();
        Ok(Some(StreamEvent::Image { id, bytes }))
    }

    pub(crate) fn handle(&mut self, data: &str) -> Result<Vec<StreamEvent>, LlmError> {
        let v: Value = serde_json::from_str(data)
            .map_err(|e| LlmError::Stream(format!("bad chunk: {e}: {data}")))?;
        let mut out = Vec::new();

        if let Some(failure) = stream_failure(&v) {
            return Err(failure);
        }
        if v.get("object").and_then(Value::as_str) == Some("lumo.image_data") {
            out.extend(self.image(&v)?);
            return Ok(out);
        }
        if v.get("object").and_then(Value::as_str) == Some("chat.tool_call") {
            if let Some(name) = v.pointer("/tool_call/name").and_then(Value::as_str) {
                out.push(StreamEvent::ServerTool {
                    name: name.to_string(),
                });
            }
            return Ok(out);
        }
        if let Some(model) = v.get("model").and_then(Value::as_str)
            && self.model.as_deref() != Some(model)
        {
            self.model = Some(model.to_string());
            out.push(StreamEvent::Model(model.to_string()));
        }
        if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
            let usage: Usage = serde_json::from_value(u.clone()).unwrap_or_default();
            out.push(StreamEvent::Usage(usage));
        }

        let Some(choice) = v.get("choices").and_then(|c| c.get(0)) else {
            return Ok(out);
        };
        if let Some(r) = choice.get("finish_reason").and_then(Value::as_str) {
            self.finish_reason = Some(r.to_string());
        }
        let Some(delta) = choice.get("delta") else {
            return Ok(out);
        };
        let encrypted = delta
            .get("encrypted")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let target = delta
            .get("target")
            .or_else(|| v.get("target"))
            .and_then(Value::as_str);

        if let Some(c) = delta
            .get("content")
            .and_then(Value::as_str)
            .filter(|c| !c.is_empty())
        {
            let c = self.decrypt(c, encrypted)?;
            match target {
                None | Some("message") => out.push(StreamEvent::Text(c)),
                Some("reasoning") => out.push(StreamEvent::Reasoning(c)),
                Some(_) => {}
            }
        }
        let reasoning = delta
            .get("reasoning_content")
            .or_else(|| delta.get("reasoning"));
        if let Some(r) = reasoning.and_then(Value::as_str).filter(|r| !r.is_empty()) {
            out.push(StreamEvent::Reasoning(self.decrypt(r, encrypted)?));
        }
        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for tc in calls {
                let index = tc.get("index").and_then(Value::as_u64).unwrap_or(0);
                let entry = self.calls.entry(index).or_default();
                if let Some(id) = tc.get("id").and_then(Value::as_str) {
                    entry.0 = id.to_string();
                }
                if let Some(n) = tc.pointer("/function/name").and_then(Value::as_str) {
                    entry.1 = n.to_string();
                }
                if let Some(a) = tc.pointer("/function/arguments").and_then(Value::as_str) {
                    entry.2.push_str(a);
                }
                if !entry.1.is_empty() && self.announced.insert(index) {
                    let id = if entry.0.is_empty() {
                        format!("call_{index}")
                    } else {
                        entry.0.clone()
                    };
                    out.push(StreamEvent::ToolCallStarted {
                        id,
                        name: entry.1.clone(),
                    });
                }
            }
        }
        Ok(out)
    }

    pub(crate) fn finish(&mut self) -> StreamEvent {
        let calls: Vec<ToolCall> = std::mem::take(&mut self.calls)
            .into_iter()
            .filter(|(_, (_, name, _))| !name.is_empty())
            .map(|(index, (id, name, args))| {
                let args = if args.trim().is_empty() {
                    "{}".to_string()
                } else {
                    args
                };
                // With U2L the scheduler encrypts native tool-call arguments.
                let arguments = if serde_json::from_str::<Value>(&args).is_err() {
                    self.decrypt(&args, true).unwrap_or(args)
                } else {
                    args
                };
                let id = if id.is_empty() {
                    format!("call_{index}")
                } else {
                    id
                };
                ToolCall {
                    id,
                    name,
                    arguments,
                }
            })
            .collect();
        let reason = if !calls.is_empty() {
            FinishReason::ToolCalls
        } else {
            match self.finish_reason.as_deref() {
                Some("stop") | None => FinishReason::Stop,
                Some("length") => FinishReason::Length,
                Some("content_filter") => FinishReason::ContentFilter,
                Some("tool_calls") => FinishReason::ToolCalls,
                Some(_) => FinishReason::Other,
            }
        };
        StreamEvent::Finish {
            reason,
            tool_calls: calls,
        }
    }
}

/// A wait in seconds, in words: `45 seconds`, `5 minutes`, `2 hours`.
fn wait_text(secs: u64) -> String {
    match secs {
        0..=119 => format!("{secs} seconds"),
        120..=7199 => format!("{} minutes", secs.div_ceil(60)),
        _ => format!("{} hours", secs.div_ceil(3600)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ToolSpec;
    use lumo_crypto::{AesGcmKey, aead};
    use uuid::Uuid;

    fn request() -> ChatRequest {
        ChatRequest {
            model: "lumo-lite".into(),
            messages: vec![
                ChatMessage::System {
                    content: "sys".into(),
                },
                ChatMessage::user("read it"),
                ChatMessage::Assistant {
                    images: vec![],
                    content: String::new(),
                    tool_calls: vec![ToolCall {
                        id: "c1".into(),
                        name: "filesystem__fs_read".into(),
                        arguments: r#"{"path":"a.rs"}"#.into(),
                    }],
                    reasoning: None,
                },
                ChatMessage::Tool {
                    tool_call_id: "c1".into(),
                    content: "fn main() {}".into(),
                },
            ],
            tools: vec![ToolSpec {
                name: "filesystem__fs_read".into(),
                description: "Read".into(),
                parameters: json!({"type": "object", "properties": {}}),
            }],
            server_tools: vec!["web_search".into()],
            reasoning: false,
            no_tool_calls: false,
        }
    }

    fn lumo(u2l: bool) -> ChatCompletions {
        ChatCompletions::new("lumo", "https://x/api/ai/v1", None).with_lumo(LumoExtensions { u2l })
    }

    #[test]
    fn chat_url_override_preserves_model_discovery_url() {
        let provider = ChatCompletions::new("lumo", crate::LUMO_API_BASE_URL, None)
            .with_chat_completions_url(crate::LUMO_CHAT_COMPLETIONS_URL);
        assert_eq!(
            provider.url(),
            "https://lumo-api.proton.me/v1/chat/completions"
        );
        assert_eq!(
            provider.models_url,
            "https://lumo.proton.me/api/ai/v1/models"
        );
    }

    #[test]
    fn lumo_plaintext_body_is_plain_openai_plus_extension() {
        let p = lumo(false);
        let b = p.build_body(&request(), None).unwrap();
        assert_eq!(b["messages"][2]["role"], "assistant");
        assert_eq!(
            b["messages"][2]["tool_calls"][0]["function"]["name"],
            "filesystem__fs_read"
        );
        assert_eq!(b["messages"][3]["tool_call_id"], "c1");
        assert_eq!(b["tools"][0], json!({"name": "web_search"}));
        assert_eq!(
            b["tools"][1]["function"]["parameters"]["$schema"],
            JSON_SCHEMA_DRAFT
        );
        assert_eq!(b["lumo"]["client_type"], "api");
        assert_eq!(p.url(), "https://x/api/ai/v1/chat/completions");
    }

    #[test]
    fn a_step_that_must_answer_still_sends_the_tools() {
        let p = lumo(false);
        let mut req = request();
        assert_eq!(p.build_body(&req, None).unwrap()["tool_choice"], "auto");
        req.no_tool_calls = true;
        let b = p.build_body(&req, None).unwrap();
        assert_eq!(b["tool_choice"], "none");
        assert_eq!(b["tools"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn lumo_u2l_body_encrypts_every_turn() {
        let p = lumo(true);
        let key = AesGcmKey::generate();
        let id = Uuid::new_v4();
        let enc = RequestEncryption::new(AesGcmKey::from_bytes(key.as_bytes()).unwrap(), id);
        let b = p.build_body(&request(), Some(&enc)).unwrap();
        let roles: Vec<_> = b["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["role"].clone())
            .collect();
        assert_eq!(
            roles,
            vec![
                json!("system"),
                json!("user"),
                json!("lumo_tool_call"),
                json!("tool")
            ]
        );
        for m in b["messages"].as_array().unwrap() {
            assert_eq!(m["encrypted"], true);
            assert!(!m["content"].as_str().unwrap().contains("read"));
        }
        let sealed = b["messages"][2]["content"].as_str().unwrap().to_string();
        let plain = aead::decrypt_data(
            &key,
            &lumo_crypto::EncryptedData::Base64(sealed),
            &lumo_crypto::u2l::request_ad(&id),
        )
        .unwrap();
        let call: Value = serde_json::from_slice(&plain).unwrap();
        assert_eq!(call["arguments"]["path"], "a.rs");
        assert!(b["messages"][3].get("tool_call_id").is_none());
        assert!(b["lumo"]["request_key"].as_str().unwrap().len() > 100);
        assert_eq!(b["lumo"]["request_id"], enc.request_id().to_string());
    }

    #[test]
    fn generic_body_has_no_lumo_fields() {
        let p = ChatCompletions::new("ollama", "http://localhost:11434/v1", None);
        let b = p.build_body(&request(), None).unwrap();
        assert_eq!(
            b["messages"][2]["tool_calls"][0]["function"]["name"],
            "filesystem__fs_read"
        );
        assert!(b.get("lumo").is_none());
        assert!(b.get("reasoning_effort").is_none());
        assert_eq!(b["tools"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn extra_body_adds_fields_but_never_replaces_ours() {
        let p = ChatCompletions::new("claude", "https://x/v1", None)
            .with_extra_body("output_config", json!({"effort": "low"}))
            .with_extra_body("model", json!("other"))
            .with_extra_body("stream", json!(false));
        let b = p.build_body(&request(), None).unwrap();
        assert_eq!(b["output_config"], json!({"effort": "low"}));
        assert_eq!(b["model"], "lumo-lite");
        assert_eq!(b["stream"], true);

        let b = lumo(false)
            .with_extra_body("reasoning_effort", json!("low"))
            .build_body(&request(), None)
            .unwrap();
        assert_eq!(b["reasoning_effort"], "none");
    }

    #[test]
    fn effort_is_sent_in_the_providers_own_field_and_only_when_asked_for() {
        let plain = ChatCompletions::new("openai", "https://x/v1", None);
        assert!(
            plain
                .build_body(&request(), None)
                .unwrap()
                .get("reasoning_effort")
                .is_none()
        );

        let p = plain
            .clone()
            .with_effort(EffortStyle::ReasoningEffort, "high");
        assert_eq!(
            p.build_body(&request(), None).unwrap()["reasoning_effort"],
            "high"
        );
        let off = ChatCompletions::new("o", "https://x/v1", None)
            .with_effort(EffortStyle::ReasoningEffort, "off");
        assert_eq!(
            off.build_body(&request(), None).unwrap()["reasoning_effort"],
            "none"
        );

        let r = ChatCompletions::new("or", "https://x/v1", None)
            .with_effort(EffortStyle::OpenRouter, "low");
        let b = r.build_body(&request(), None).unwrap();
        assert_eq!(b["reasoning"], json!({"effort": "low"}));
        assert!(b.get("reasoning_effort").is_none());

        // A provider that has no such field gets nothing; the user's own extra_body wins.
        let never =
            ChatCompletions::new("a", "https://x/v1", None).with_effort(EffortStyle::Never, "high");
        assert!(
            never
                .build_body(&request(), None)
                .unwrap()
                .get("reasoning_effort")
                .is_none()
        );
        let own = ChatCompletions::new("o", "https://x/v1", None)
            .with_extra_body("reasoning_effort", json!("low"))
            .with_effort(EffortStyle::ReasoningEffort, "high");
        assert_eq!(
            own.build_body(&request(), None).unwrap()["reasoning_effort"],
            "low"
        );

        // `/effort` sets it later, through the provider, for the requests that follow, and
        // forgets an earlier refusal; a provider with no field refuses to take one.
        let live = ChatCompletions::new("l", "https://x/v1", None)
            .with_effort_style(EffortStyle::ReasoningEffort);
        assert!(live.effort().is_none());
        assert!(
            live.build_body(&request(), None)
                .unwrap()
                .get("reasoning_effort")
                .is_none()
        );
        let sent = live.clone();
        assert!(Provider::set_effort(&live, "medium"));
        assert_eq!(
            sent.build_body(&request(), None).unwrap()["reasoning_effort"],
            "medium",
            "the running request path sees it"
        );
        assert!(Provider::set_effort(&live, "off"));
        assert_eq!(live.effort().as_deref(), Some("off"));
        assert_eq!(
            live.build_body(&request(), None).unwrap()["reasoning_effort"],
            "none"
        );
        let no_field = ChatCompletions::new("n", "https://x/v1", None);
        assert!(!Provider::set_effort(&no_field, "high"));

        // Once the provider has refused the field, it is left out.
        let refused = plain.with_effort(EffortStyle::ReasoningEffort, "high");
        refused.effort_refused.store(true, Ordering::Relaxed);
        assert!(
            refused
                .build_body(&request(), None)
                .unwrap()
                .get("reasoning_effort")
                .is_none()
        );
    }

    fn with_image() -> ChatRequest {
        let mut req = request();
        req.messages = vec![ChatMessage::User {
            content: "what is this? [Image #1]".into(),
            images: vec![Image {
                id: None,
                media_type: "image/png".into(),
                data: BASE64.encode(b"\x89PNG fake"),
            }],
        }];
        req
    }

    #[test]
    fn plain_image_is_an_openai_data_url_part() {
        let p = ChatCompletions::new("openai", "https://x/v1", None);
        let b = p.build_body(&with_image(), None).unwrap();
        let m = &b["messages"][0];
        assert_eq!(
            m["content"][0],
            json!({"type": "text", "text": "what is this? [Image #1]"})
        );
        assert_eq!(m["content"][1]["type"], "image_url");
        assert_eq!(
            m["content"][1]["image_url"]["url"],
            format!("data:image/png;base64,{}", BASE64.encode(b"\x89PNG fake"))
        );
        assert!(m.get("encrypted").is_none());
    }

    #[test]
    fn u2l_image_encrypts_raw_bytes_per_part() {
        let key = AesGcmKey::generate();
        let id = Uuid::new_v4();
        let enc = RequestEncryption::new(AesGcmKey::from_bytes(key.as_bytes()).unwrap(), id);
        let b = lumo(true).build_body(&with_image(), Some(&enc)).unwrap();
        let m = &b["messages"][0];
        assert_eq!(m["encrypted"], true);
        assert_eq!(m["content"][0]["encrypted"], true);
        let img = &m["content"][1]["image_url"];
        assert_eq!(img["encrypted"], true);
        let sealed = img["url"]
            .as_str()
            .unwrap()
            .strip_prefix("data:application/octet-stream;base64,")
            .unwrap();
        let plain = aead::decrypt_data(
            &key,
            &lumo_crypto::EncryptedData::Base64(sealed.into()),
            &lumo_crypto::u2l::request_ad(&id),
        )
        .unwrap();
        assert_eq!(plain, b"\x89PNG fake");
    }

    #[test]
    fn stream_state_accumulates_and_decrypts() {
        let key = AesGcmKey::generate();
        let id = Uuid::new_v4();
        let enc = RequestEncryption::new(AesGcmKey::from_bytes(key.as_bytes()).unwrap(), id);
        let resp_ad = lumo_crypto::u2l::response_ad(&id);
        let seal = |s: &str| aead::encrypt_to_base64(&key, s.as_bytes(), &resp_ad).unwrap();

        let mut st = StreamState {
            enc: Some(enc),
            ..Default::default()
        };
        let c1 = json!({"model": "m", "choices": [{"delta": {"content": seal("Hel"), "encrypted": true}}]});
        let c2 = json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "x", "function": {"name": "bash__run", "arguments": seal(r#"{"command":"ls"}"#)}}]}, "finish_reason": "tool_calls"}]});
        let c3 = json!({"choices": [], "usage": {"completion_tokens": 5, "remaining_limits": {"lite": 9}}});
        let mut evs = st.handle(&c1.to_string()).unwrap();
        evs.extend(st.handle(&c2.to_string()).unwrap());
        evs.extend(st.handle(&c3.to_string()).unwrap());
        evs.push(st.finish());
        assert_eq!(evs[0], StreamEvent::Model("m".into()));
        assert_eq!(evs[1], StreamEvent::Text("Hel".into()));
        assert_eq!(
            evs[2],
            StreamEvent::ToolCallStarted {
                id: "x".into(),
                name: "bash__run".into()
            }
        );
        assert!(
            matches!(&evs[3], StreamEvent::Usage(u) if u.remaining_limits.as_ref().unwrap().lite == Some(9))
        );
        assert_eq!(
            evs[4],
            StreamEvent::Finish {
                reason: FinishReason::ToolCalls,
                tool_calls: vec![ToolCall {
                    id: "x".into(),
                    name: "bash__run".into(),
                    arguments: r#"{"command":"ls"}"#.into()
                }],
            }
        );
    }

    /// A server for one model list and any number of chat requests, whose bodies it keeps.
    async fn serve(models: Value) -> (String, std::sync::Arc<std::sync::Mutex<Vec<Value>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let bodies = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let kept = bodies.clone();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let (models, kept) = (models.clone(), kept.clone());
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 8192];
                    // Headers, then as much body as Content-Length says.
                    let body = loop {
                        let n = sock.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                        let text = String::from_utf8_lossy(&buf).to_string();
                        if let Some(end) = text.find("\r\n\r\n") {
                            let len = (text[..end].lines())
                                .find_map(|l| {
                                    l.to_ascii_lowercase()
                                        .strip_prefix("content-length:")
                                        .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                                })
                                .unwrap_or(0);
                            if buf.len() >= end + 4 + len {
                                break (
                                    text[..end].to_string(),
                                    buf[end + 4..end + 4 + len].to_vec(),
                                );
                            }
                        }
                    };
                    let (head, payload) = body;
                    let reply = if head.starts_with("GET") {
                        ("application/json", models.to_string())
                    } else {
                        kept.lock()
                            .unwrap()
                            .push(serde_json::from_slice(&payload).unwrap());
                        let done = r#"{"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#;
                        (
                            "text/event-stream",
                            format!("data: {done}\n\ndata: [DONE]\n\n"),
                        )
                    };
                    let _ = sock
                        .write_all(format!("HTTP/1.1 200 OK\r\ncontent-type: {}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}", reply.0, reply.1.len(), reply.1).as_bytes())
                        .await;
                });
            }
        });
        (url, bodies)
    }

    #[tokio::test]
    async fn image_tools_go_only_to_models_that_take_images() {
        let models = json!({"object": "list", "data": [
            {"id": "seer", "capabilities": {"vision": true}},
            {"id": "blind", "capabilities": {"vision": false}},
        ]});
        let (url, bodies) = serve(models).await;
        let p = ChatCompletions::new("lumo", &url, None).with_lumo(LumoExtensions { u2l: false });
        let names = |b: &Value| -> Vec<String> {
            (b["tools"].as_array().into_iter().flatten())
                .filter_map(|t| t["name"].as_str().map(String::from))
                .collect()
        };
        for model in ["seer", "blind", "unlisted"] {
            let req = ChatRequest {
                model: model.into(),
                server_tools: crate::LUMO_IMAGE_TOOLS.map(String::from).to_vec(),
                ..request()
            };
            let mut rx = p.stream(req);
            while let Some(ev) = rx.recv().await {
                ev.unwrap();
            }
        }
        let bodies = bodies.lock().unwrap();
        assert_eq!(names(&bodies[0]), crate::LUMO_IMAGE_TOOLS);
        assert!(names(&bodies[1]).is_empty(), "{}", bodies[1]);
        // A model the list doesn't name: the API decides.
        assert_eq!(names(&bodies[2]), crate::LUMO_IMAGE_TOOLS);
    }

    #[test]
    fn images_go_with_their_ids_and_made_ones_go_back_only_to_lumo() {
        let img = |id: &str| Image {
            media_type: "image/png".into(),
            data: "AAAA".into(),
            id: Some(id.into()),
        };
        let req = ChatRequest {
            messages: vec![
                ChatMessage::User {
                    content: "what is this?".into(),
                    images: vec![img("image-1")],
                },
                ChatMessage::Assistant {
                    content: "A cat. Here's a dog.".into(),
                    tool_calls: vec![],
                    reasoning: None,
                    images: vec![img("made-2")],
                },
            ],
            ..request()
        };
        let b = lumo(false).build_body(&req, None).unwrap();
        let (user, assistant) = (&b["messages"][0], &b["messages"][1]);
        assert_eq!(
            user["content"][0]["text"],
            "what is this?\n<lumo-image id=\"image-1\" />"
        );
        assert_eq!(user["content"][1]["type"], "image_url");
        assert_eq!(assistant["role"], "assistant");
        assert_eq!(
            assistant["content"][0]["text"],
            "A cat. Here's a dog.\n<lumo-image id=\"made-2\" />"
        );
        assert_eq!(assistant["content"][1]["type"], "image_url");
        // Another API gets the user's image without Lumo's markers, and the reply as text.
        let other = ChatCompletions::new("openai", "https://x/v1", None);
        let b = other.build_body(&req, None).unwrap();
        assert_eq!(b["messages"][0]["content"][0]["text"], "what is this?");
        assert_eq!(b["messages"][1]["content"], "A cat. Here's a dog.");
        // Under U2L the made image travels encrypted, like the user's.
        let enc = RequestEncryption::generate();
        let b = lumo(true).build_body(&req, Some(&enc)).unwrap();
        let made = &b["messages"][1]["content"][1]["image_url"];
        assert_eq!(made["encrypted"], true, "{b}");
    }

    #[test]
    fn image_data_events_become_images() {
        let png = b"\x89PNG\r\n\x1a\nrest";
        let b64 = BASE64.encode(png);
        let image = |evs: Vec<StreamEvent>| match evs.as_slice() {
            [StreamEvent::Image { id, bytes }] => (id.clone(), bytes.clone()),
            other => panic!("{other:?}"),
        };
        let mut st = StreamState::default();
        // As the API sent it on 2026-12-13 (a JPEG, despite the guide saying PNG).
        let jpeg = b"\xFF\xD8\xFF\xE0jpeg";
        let live = json!({"object": "lumo.image_data", "id": "chatcmpl-efiy0mw0", "created": null,
            "model": null, "image": {"id": "cd804f47", "data": BASE64.encode(jpeg), "seed": 541}});
        assert_eq!(
            image(st.handle(&live.to_string()).unwrap()),
            ("cd804f47".into(), jpeg.to_vec())
        );
        // At the top level, as the Lumo web client reads it, or nested under `image_data`.
        let top = json!({"object": "lumo.image_data", "image_id": "img-1", "data": b64, "is_final": true});
        assert_eq!(
            image(st.handle(&top.to_string()).unwrap()),
            ("img-1".into(), png.to_vec())
        );
        let nested =
            json!({"object": "lumo.image_data", "image_data": {"image_id": "img-2", "data": b64}});
        assert_eq!(
            image(st.handle(&nested.to_string()).unwrap()),
            ("img-2".into(), png.to_vec())
        );
        // A preview that isn't final is skipped; so is an event without data.
        let preview = json!({"object": "lumo.image_data", "image_id": "img-3", "data": b64, "is_final": false});
        assert!(st.handle(&preview.to_string()).unwrap().is_empty());
        let empty = json!({"object": "lumo.image_data", "image_id": "img-4"});
        assert!(st.handle(&empty.to_string()).unwrap().is_empty());
        // Broken base64 is an error, not an empty image.
        let broken = json!({"object": "lumo.image_data", "image_id": "img-5", "data": "%%%"});
        assert!(st.handle(&broken.to_string()).is_err());
    }

    #[test]
    fn stream_error_chunk() {
        let mut st = StreamState::default();
        let e = st
            .handle(r#"{"error":{"message":"context too long","code":"context_length_exceeded"}}"#);
        // An error nobody expects to pass is final, so it shows at once and is not retried.
        assert!(matches!(&e, Err(LlmError::Server(m)) if m.contains("context too long")), "{e:?}");
        assert!(!e.unwrap_err().is_transient());
    }

    #[test]
    fn a_missing_model_or_an_unknown_error_shape_is_final_a_passing_one_is_retried() {
        for chunk in [
            r#"{"error":{"message":"The model `x` does not exist","type":"invalid_request_error","code":"model_not_found"}}"#,
            r#"{"error":{"code":"model_not_found"}}"#,
            r#"{"error":{"message":"something odd"}}"#,
            r#"{"type":"error"}"#,
        ] {
            let e = StreamState::default().handle(chunk).unwrap_err();
            assert!(matches!(e, LlmError::Server(_)), "{chunk}: {e}");
            assert!(!e.is_transient(), "{chunk}");
        }
        for chunk in [
            r#"{"error":{"type":"overloaded_error","message":"Overloaded"}}"#,
            r#"{"error":{"message":"An error occurred during generation."}}"#,
            r#"{"error":{"message":"slow","code":"rate_limit_exceeded"}}"#,
        ] {
            let e = StreamState::default().handle(chunk).unwrap_err();
            assert!(matches!(e, LlmError::Stream(_)), "{chunk}: {e}");
            assert!(e.is_transient(), "{chunk}");
        }
    }

    #[test]
    fn a_server_error_chunk_is_a_final_failure_not_an_empty_one() {
        for chunk in [
            r#"{"type":"server_error"}"#,
            r#"{"type":"server_error","message":"boom"}"#,
            r#"{"error":{"type":"server_error","message":"boom"}}"#,
        ] {
            let e = StreamState::default().handle(chunk).unwrap_err();
            assert!(matches!(e, LlmError::Server(_)), "{chunk}: {e}");
            assert!(!e.is_transient(), "{chunk}");
        }
        let e = StreamState::default()
            .handle(r#"{"type":"server_error","message":"boom"}"#)
            .unwrap_err();
        assert!(e.to_string().contains("boom"), "{e}");
        // An error given as plain text, or a bare error type, still fails the stream.
        let e = StreamState::default().handle(r#"{"error":"nope"}"#).unwrap_err();
        assert!(e.to_string().contains("nope"), "{e}");
        assert!(StreamState::default().handle(r#"{"type":"error"}"#).is_err());
        // Chunks that merely have a `type` of their own are left alone.
        assert!(StreamState::default().handle(r#"{"type":"ping"}"#).unwrap().is_empty());
    }

    #[test]
    fn usage_keeps_cached_tokens_and_what_else_the_server_says() {
        let mut st = StreamState::default();
        let chunk = json!({"choices": [], "usage": {
            "prompt_tokens": 40000, "completion_tokens": 50,
            "prompt_tokens_details": {"cached_tokens": 36000},
            "prompt_cache_hit_tokens": 36000
        }});
        let evs = st.handle(&chunk.to_string()).unwrap();
        let Some(StreamEvent::Usage(u)) = evs.first() else {
            panic!("{evs:?}")
        };
        assert_eq!(u.cached_tokens(), Some(36000));
        assert_eq!(u.other["prompt_cache_hit_tokens"], 36000);
        // Without them, nothing is made up.
        let plain = json!({"choices": [], "usage": {"prompt_tokens": 10, "completion_tokens": 1}});
        let evs = st.handle(&plain.to_string()).unwrap();
        let Some(StreamEvent::Usage(u)) = evs.first() else {
            panic!("{evs:?}")
        };
        assert_eq!((u.cached_tokens(), u.other.is_empty()), (None, true));
    }

    #[test]
    fn deepseek_gets_this_turns_thinking_back_with_its_tool_calls_and_nobody_else_does() {
        let call = || ToolCall {
            id: "c1".into(),
            name: "fs__read".into(),
            arguments: "{}".into(),
        };
        let messages = vec![
            ChatMessage::user("one"),
            ChatMessage::Assistant {
                content: String::new(),
                tool_calls: vec![call()],
                reasoning: Some("old thought".into()),
                images: vec![],
            },
            ChatMessage::Tool {
                tool_call_id: "c1".into(),
                content: "x".into(),
            },
            ChatMessage::user("two"),
            ChatMessage::Assistant {
                content: String::new(),
                tool_calls: vec![call()],
                reasoning: Some("new thought".into()),
                images: vec![],
            },
        ];
        let req = ChatRequest {
            messages,
            ..request()
        };
        let deepseek = ChatCompletions::new("deepseek", "https://api.deepseek.com", None);
        let body = deepseek.build_body(&req, None).unwrap();
        let text = body.to_string();
        assert!(
            text.contains("new thought") && !text.contains("old thought"),
            "{text}"
        );
        let other = ChatCompletions::new("openai", "https://api.openai.com/v1", None);
        assert!(
            !other
                .build_body(&req, None)
                .unwrap()
                .to_string()
                .contains("thought")
        );
    }
}

#[cfg(test)]
mod wait_tests {
    use super::wait_text;

    #[test]
    fn a_wait_is_said_in_the_biggest_sensible_unit() {
        assert_eq!(wait_text(45), "45 seconds");
        assert_eq!(wait_text(300), "5 minutes");
        assert_eq!(wait_text(7200), "2 hours");
    }
}
