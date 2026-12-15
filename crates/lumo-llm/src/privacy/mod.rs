//! Privacy guard: masks personal data before a request leaves this machine.
//!
//! [`PrivacyProvider`] wraps another provider. Everything it sends (messages, tool calls and
//! their results) is scanned by [`Recognizer`]s, much like Presidio's, and each hit is
//! swapped for a stable placeholder such as `<EMAIL_ADDRESS_1>`. The same value always gets the
//! same placeholder within a session, so the model can still reason about "the same email".
//! Placeholders in what comes back (text, reasoning, and tool-call arguments) are swapped back,
//! so tools run on the real values and the user sees the real values.
//!
//! The built-in recognizers are rule-based (regex plus checksums), so they find structured data:
//! emails, phone numbers, payment cards, IBANs, US SSNs, IP addresses and common credentials,
//! plus the user's deny list (see [`PrivacyConfig`]). Names, organisations and places need a
//! model: with an `ml` section in `privacy.json` (and the model downloaded), an ONNX token-
//! classification model finds them too. Images are not scanned. A model that needs to see a
//! value can ask for it, once, with a reason (see [`REVEAL_TOOL`]).

mod recognize;

mod ml;
pub mod models;
mod reveal;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use regex::Regex;
use serde::Deserialize;
use tokio::sync::mpsc;

pub use recognize::{Hit, Recognizer};
pub use reveal::REVEAL_TOOL;

/// Where in `text` there are API keys, tokens or passwords of a known shape (the privacy guard's
/// `SECRET` patterns), as byte spans. For checks that are not a request, such as a commit.
pub fn find_secrets(text: &str) -> Vec<Hit> {
    let mut hits = Vec::new();
    // The patterns can't fail; an error here would only come from a model recognizer.
    let _ = recognize::Patterns::new(&["SECRET".to_string()]).recognize(text, &mut hits);
    hits.retain(|h| h.kind == "SECRET");
    hits
}

use crate::{ChatMessage, ChatRequest, EventRx, LlmError, Provider, StreamEvent, ToolCall};

/// The kinds of structured data the guard looks for, named as Presidio names them where there's
/// an equivalent.
pub const ENTITIES: &[&str] = &[
    "EMAIL_ADDRESS",
    "PHONE_NUMBER",
    "CREDIT_CARD",
    "US_SSN",
    "IBAN_CODE",
    "IP_ADDRESS",
    "SECRET",
    // Owl additions: a date after "born" or "date of birth", a street address, and the account
    // name in a home folder path.
    "BIRTH_DATE",
    "STREET_ADDRESS",
    "OS_USER",
];

/// What the model can find (see [`MlConfig`]).
pub const ML_ENTITIES: &[&str] = &["PERSON", "ORGANIZATION", "LOCATION"];

/// What `privacy.json` (in `~/.lumo/` and `<project>/.lumo/`, merged) may say.
///
/// ```json
/// { "entities": ["EMAIL_ADDRESS", "SECRET"],
///   "deny": ["Jane Doe", "Acme Corp"],
///   "allow": ["support@acme.example"],
///   "ml": { "entities": ["PERSON"], "min_score": 0.9 } }
/// ```
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct PrivacyConfig {
    /// Only look for these kinds. Empty means all of [`ENTITIES`].
    pub entities: Vec<String>,
    /// Exact terms (case-insensitive) to always mask, e.g. names, customers, internal hosts.
    pub deny: Vec<String>,
    /// A project's `deny` terms. They're looked for after everything else, so a project term
    /// that overlaps an email or a key can't push that hit out (see [`PrivacyConfig::merge`]).
    #[serde(skip)]
    pub project_deny: Vec<String>,
    /// Exact strings to never mask.
    pub allow: Vec<String>,
    /// Also find names, organisations and places with a model. Needs the model and ONNX
    /// Runtime downloaded (`lumo privacy download-model`).
    pub ml: Option<MlConfig>,
    /// Where downloaded models live (`~/.lumo/models`). Set by the program, not the file.
    #[serde(skip)]
    pub models_dir: Option<std::path::PathBuf>,
    /// Stop offering to download the model when the guard is turned on.
    pub never_ask_about_model: bool,
    /// Start every session with the guard on (or off). `/privacy on` and `/privacy off` save it
    /// here. A project's file can switch it on but not off, and `--privacy` forces it on for one
    /// run.
    pub enabled: Option<bool>,
    /// Kinds the model may ask to see with [`REVEAL_TOOL`]. Empty means all not denied.
    pub reveal_allow_kinds: Vec<String>,
    /// Kinds it may not ask to see, besides `SECRET` and `DENYLIST`, which never are.
    pub reveal_deny_kinds: Vec<String>,
    /// Where requests to see a value are logged. Set by the program, not the file.
    #[serde(skip)]
    pub reveal_log: Option<std::path::PathBuf>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct MlConfig {
    /// A model from the catalogue (see `lumo privacy download-model`), or a directory holding
    /// `model.onnx`, `tokenizer.json` and `config.json`. Default: the catalogue's default.
    pub model: Option<String>,
    /// What to mask: any of [`ML_ENTITIES`]. Default: `PERSON` and `LOCATION`.
    pub entities: Vec<String>,
    /// Ignore guesses the model is less sure of than this, 0 to 1. Higher means fewer false
    /// positives in code, and more misses.
    pub min_score: f32,
}

impl Default for MlConfig {
    fn default() -> Self {
        Self {
            model: None,
            // Organisations are left out: in code and docs they're mostly product and tool
            // names (Jira, Grafana), which aren't personal and just add noise.
            entities: ["PERSON", "LOCATION"].map(String::from).to_vec(),
            min_score: 0.85,
        }
    }
}

impl PrivacyConfig {
    pub fn load(path: &std::path::Path) -> Result<Self, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let cfg: Self =
                    serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
                cfg.check()
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                Ok(cfg)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    /// Adds `other` (a project's file, which comes with the repo and isn't trusted) to this one
    /// (the user's). A project can only tighten: it can switch the guard on, add `deny` terms
    /// (into [`PrivacyConfig::project_deny`]),
    /// and add kinds to `entities` when the user has narrowed them. Anything that would loosen
    /// the user's settings is dropped, and its key returned so the caller can say so: switching
    /// the guard off, narrowing `entities` (empty means everything), `allow`, `ml` (a model it
    /// could point into the repo) and `never_ask_about_model`.
    pub fn merge(mut self, other: Self) -> (Self, Vec<&'static str>) {
        let mut ignored = Vec::new();
        match other.enabled {
            Some(true) => self.enabled = Some(true),
            Some(false) if self.enabled == Some(true) => ignored.push("enabled"),
            _ => {}
        }
        // Kept apart from the user's terms, so they only add hits (see `Detector::new`).
        self.project_deny.extend(other.deny);
        if self.entities.is_empty() {
            if !other.entities.is_empty() {
                ignored.push("entities");
            }
        } else {
            self.entities.extend(other.entities);
        }
        if !other.allow.is_empty() {
            ignored.push("allow");
        }
        if other.ml.is_some() {
            ignored.push("ml");
        }
        // Denying more only tightens; an allow list could undo the user's own.
        self.reveal_deny_kinds.extend(other.reveal_deny_kinds);
        if !other.reveal_allow_kinds.is_empty() {
            ignored.push("reveal_allow_kinds");
        }
        if other.never_ask_about_model {
            ignored.push("never_ask_about_model");
        }
        (self, ignored)
    }

    fn check(&self) -> Result<(), String> {
        for e in &self.entities {
            if !ENTITIES.contains(&e.to_uppercase().as_str()) {
                return Err(format!(
                    "unknown entity `{e}`; known: {}",
                    ENTITIES.join(", ")
                ));
            }
        }
        for k in self
            .reveal_allow_kinds
            .iter()
            .chain(&self.reveal_deny_kinds)
        {
            let k = k.to_uppercase();
            let known = ENTITIES.contains(&k.as_str()) || ML_ENTITIES.contains(&k.as_str());
            if !known && k != "DENYLIST" {
                return Err(format!("unknown kind `{k}` in a reveal list"));
            }
        }
        if let Some(ml) = &self.ml {
            for e in &ml.entities {
                if !ML_ENTITIES.contains(&e.to_uppercase().as_str()) {
                    return Err(format!(
                        "unknown ml entity `{e}`; known: {}",
                        ML_ENTITIES.join(", ")
                    ));
                }
            }
            if !(0.0..=1.0).contains(&ml.min_score) {
                return Err("ml.min_score must be between 0 and 1".into());
            }
        }
        Ok(())
    }
}

/// Held values with their placeholders, longest first.
type Known = std::sync::Arc<Vec<(String, String)>>;

static TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[A-Z_]+_\d+>").expect("pattern"));

#[derive(Default)]
struct Vault {
    by_value: HashMap<(&'static str, String), String>,
    by_token: HashMap<String, String>,
    counts: HashMap<&'static str, usize>,
    /// Values with their placeholders, longest first, and how many values it was built from.
    known: Option<(usize, Known)>,
    /// Encodings of a secret found in the text, so they aren't encoded again.
    derived: HashSet<String>,
}

impl Vault {
    /// Every value held with its placeholder, longest first (ties by placeholder, so it's
    /// stable). Built again only when the vault has grown.
    fn known(&mut self, detector: &recognize::Detector) -> Known {
        if let Some((n, known)) = &self.known
            && *n == self.by_token.len()
        {
            return known.clone();
        }
        let mut known: Vec<(String, String)> = self
            .by_token
            .iter()
            .filter(|(_, v)| !v.is_empty() && !detector.allowed(v))
            .map(|(t, v)| (v.clone(), t.clone()))
            .collect();
        known.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.1.cmp(&b.1)));
        let known = std::sync::Arc::new(known);
        self.known = Some((self.by_token.len(), known.clone()));
        known
    }

    fn token(&mut self, kind: &'static str, value: &str) -> String {
        if let Some(t) = self.by_value.get(&(kind, value.to_string())) {
            return t.clone();
        }
        let n = self.counts.entry(kind).or_insert(0);
        *n += 1;
        let token = format!("<{kind}_{n}>");
        self.by_value
            .insert((kind, value.to_string()), token.clone());
        self.by_token.insert(token.clone(), value.to_string());
        token
    }
}

struct Guard {
    detector: recognize::Detector,
    vault: Mutex<Vault>,
    /// Whether a model looks for names and places too.
    ml: bool,
    grants: reveal::Grants,
}

/// Where the name model lives when the settings don't say: `models` in the data folder
/// (`$LUMO_HOME`, else `.lumo` in the home folder), never a path relative to where owl was started.
fn default_models_dir() -> std::path::PathBuf {
    let set = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
    let home = set("LUMO_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            set("HOME")
                .or_else(|| set("USERPROFILE"))
                .map(|h| std::path::PathBuf::from(h).join(".lumo"))
        })
        .unwrap_or_else(|| std::env::temp_dir().join(".lumo"));
    home.join("models")
}

impl Guard {
    fn new(cfg: &PrivacyConfig, extra: Vec<Box<dyn Recognizer>>) -> Self {
        Self::build(cfg, extra, None)
    }

    fn with_progress(cfg: &PrivacyConfig, progress: Option<ProgressFn>) -> Self {
        Self::build(cfg, Vec::new(), progress)
    }

    fn build(
        cfg: &PrivacyConfig,
        mut extra: Vec<Box<dyn Recognizer>>,
        progress: Option<ProgressFn>,
    ) -> Self {
        if let Some(ml) = &cfg.ml {
            let mut ner = ml::NerRecognizer::new(
                ml,
                &cfg.models_dir.clone().unwrap_or_else(default_models_dir),
            );
            if let Some(p) = progress {
                ner = ner.with_progress(p);
            }
            extra.push(Box::new(ner));
        }
        Self {
            detector: recognize::Detector::new(cfg, extra),
            vault: Mutex::default(),
            ml: cfg.ml.is_some(),
            grants: reveal::Grants::new(
                &cfg.reveal_allow_kinds,
                &cfg.reveal_deny_kinds,
                cfg.reveal_log.clone(),
            ),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vault> {
        self.vault.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `text` with what the detector finds, and every value masked earlier in the session
    /// (wherever it appears, so a context the patterns don't recognise can't let it through),
    /// swapped for placeholders.
    fn mask(&self, text: &str) -> Result<String, String> {
        /// Vault values shorter than this are only re-masked where they stand as a whole word.
        const WHOLE_WORD_BELOW: usize = 8;
        let found = self.detector.detect(text)?;
        let mut vault = self.lock();
        // Values already in the vault, longest first (kept between calls until a new one is added).
        let known = vault.known(&self.detector);
        let mut hits: Vec<(usize, usize, String)> = found
            .iter()
            .map(|h| (h.start, h.end, vault.token(h.kind, &text[h.start..h.end])))
            .collect();
        // The spans taken so far, so "does this one overlap a hit" is a lookup, not a pass.
        let mut taken = Taken::default();
        for &(start, end, _) in &hits {
            taken.take(start, end);
        }
        for (value, token) in known.iter() {
            for (start, _) in text.match_indices(value.as_str()) {
                let end = start + value.len();
                // A short value (a name, a deny term) only as a whole word, so masking "Ada"
                // leaves "Adapter" alone. Long ones (keys, tokens) match anywhere.
                let glued = value.chars().count() < WHOLE_WORD_BELOW
                    && (text[..start]
                        .chars()
                        .next_back()
                        .is_some_and(char::is_alphanumeric)
                        || text[end..]
                            .chars()
                            .next()
                            .is_some_and(char::is_alphanumeric));
                if !glued && taken.free(start, end) {
                    taken.take(start, end);
                    hits.push((start, end, token.clone()));
                }
            }
        }
        // A secret written another way (base64, hex, backwards…) is still the secret. Each
        // form gets its own placeholder, so it comes back exactly as it was.
        let secrets: Vec<String> = vault
            .by_token
            .iter()
            .filter(|(t, v)| t.starts_with("<SECRET_") && !vault.derived.contains(v.as_str()))
            .filter(|(_, v)| !self.detector.allowed(v))
            .map(|(_, v)| v.clone())
            .collect();
        for form in secrets.iter().flat_map(|v| recognize::variants(v)) {
            for (start, _) in text.match_indices(form.as_str()) {
                let end = start + form.len();
                if taken.free(start, end) {
                    taken.take(start, end);
                    vault.derived.insert(form.clone());
                    hits.push((start, end, vault.token("SECRET", &form)));
                }
            }
        }
        if hits.is_empty() {
            return Ok(text.to_string());
        }
        hits.sort_by_key(|h| h.0);
        let mut out = String::with_capacity(text.len());
        let mut at = 0;
        for (start, end, token) in hits {
            out.push_str(&text[at..start]);
            out.push_str(&token);
            at = end;
        }
        out.push_str(&text[at..]);
        Ok(out)
    }

    /// Masks a JSON document (tool-call arguments) value by value: every string and object key
    /// is masked as text, so JSON escapes can't hide a value from the patterns. Text that isn't
    /// JSON is masked as it is.
    fn mask_json(&self, text: &str) -> Result<String, String> {
        let Ok(mut value) = serde_json::from_str::<serde_json::Value>(text) else {
            return self.mask(text);
        };
        if !self.mask_value(&mut value, true)? {
            return Ok(text.to_string());
        }
        serde_json::to_string(&value).map_err(|e| e.to_string())
    }

    /// Masks every string in `value`, and the object keys too when `keys`. Whether anything
    /// changed.
    fn mask_value(&self, value: &mut serde_json::Value, keys: bool) -> Result<bool, String> {
        use serde_json::Value;
        Ok(match value {
            Value::String(s) => {
                let masked = self.mask(s)?;
                let changed = masked != *s;
                *s = masked;
                changed
            }
            Value::Array(items) => {
                let mut changed = false;
                for v in items {
                    changed |= self.mask_value(v, keys)?;
                }
                changed
            }
            Value::Object(map) => {
                let mut changed = false;
                let mut out = serde_json::Map::new();
                for (k, mut v) in std::mem::take(map) {
                    changed |= self.mask_value(&mut v, keys)?;
                    let k2 = if keys { self.mask(&k)? } else { k.clone() };
                    changed |= k2 != k;
                    out.insert(k2, v);
                }
                *map = out;
                changed
            }
            _ => false,
        })
    }

    /// Put the real values back. In JSON (`json`), they're escaped to stay inside a string.
    fn unmask(&self, text: &str, json: bool) -> String {
        if !text.contains('<') {
            return text.to_string();
        }
        let vault = self.lock();
        TOKEN
            .replace_all(text, |c: &regex::Captures| {
                match vault.by_token.get(&c[0]) {
                    Some(v) if json => match serde_json::to_string(v) {
                        // Without its quotes, escaped to stay inside a JSON string.
                        Ok(s) if s.len() >= 2 => s[1..s.len() - 1].to_string(),
                        // Never an empty string in the real value's place: the placeholder
                        // stays, so the loss shows and nothing is lost without a trace.
                        _ => c[0].to_string(),
                    },
                    Some(v) => v.clone(),
                    None => c[0].to_string(),
                }
            })
            .into_owned()
    }

    /// Grant a look at the value behind `placeholder`: the text of the tool's result, or why
    /// not. See [`reveal`].
    fn reveal(&self, placeholder: &str, reason: &str) -> Result<String, String> {
        use reveal::Outcome;
        // The reason can quote what it's about, so it's masked before it's written anywhere.
        let why = self
            .mask(reason)
            .unwrap_or_else(|_| "(not logged)".to_string());
        let what = reveal::parse(placeholder);
        let refuse = |outcome: Outcome| {
            self.grants.record(what, &why, outcome);
            Err(outcome.refusal().to_string())
        };
        let Some((kind, n)) = what else {
            return refuse(Outcome::RejectedPlaceholder);
        };
        if !reveal::reason_ok(reason) {
            return refuse(Outcome::RejectedReason);
        }
        if !self.grants.may_show(kind) {
            return refuse(Outcome::RefusedKind);
        }
        let token = format!("<{kind}_{n}>");
        let value = {
            let vault = self.lock();
            let Some(value) = vault.by_token.get(&token) else {
                drop(vault);
                return refuse(Outcome::UnknownPlaceholder);
            };
            // The same text can be known as more than one kind, or hold a secret.
            let holds_hidden = vault.by_token.iter().any(|(t, v)| {
                let other = t[1..].rsplit_once('_').map_or("", |p| p.0);
                !self.grants.may_show(other) && holds(value, v)
            });
            if holds_hidden {
                drop(vault);
                return refuse(Outcome::RefusedKind);
            }
            value.clone()
        };
        // Nothing is shown that isn't on record.
        if !self.grants.record(what, &why, Outcome::Issued) {
            return Err("The reveal log couldn't be written, so nothing is shown.".to_string());
        }
        let marker = self.grants.grant(value);
        Ok(format!(
            "One-time reveal of {kind}_{n}. It is masked again after your next reply. Logged \
             with your reason.\nValue: {marker}"
        ))
    }

    /// The masked request, and the reveals put into it.
    fn mask_request(&self, mut req: ChatRequest) -> Result<(ChatRequest, Vec<String>), String> {
        for m in &mut req.messages {
            match m {
                ChatMessage::System { content }
                | ChatMessage::User { content, .. }
                | ChatMessage::Tool { content, .. } => *content = self.mask(content)?,
                ChatMessage::Assistant {
                    content,
                    tool_calls,
                    reasoning,
                    ..
                } => {
                    *content = self.mask(content)?;
                    if let Some(r) = reasoning {
                        *r = self.mask(r)?;
                    }
                    for c in tool_calls {
                        c.arguments = self.mask_json(&c.arguments)?;
                    }
                }
            }
        }
        // What the tools say about themselves (an MCP server's descriptions and schemas) goes
        // out too. Names stay as they are: the model calls tools by them.
        for t in &mut req.tools {
            t.description = self.mask(&t.description)?;
            self.mask_value(&mut t.parameters, false)?;
        }
        let filled = self.grants.fill(&mut req.messages);
        Ok((req, filled))
    }
}

/// `text` as the guard would send it, for trying a configuration out. Placeholders are numbered
/// from 1 as in a fresh session.
pub fn preview(cfg: &PrivacyConfig, text: &str) -> Result<String, String> {
    Guard::new(cfg, Vec::new()).mask(text)
}

/// How far a [`preview_with_progress`] has got. Only the name-finding model is slow enough to
/// report on: the patterns take no time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    /// Loading ONNX Runtime and the model, once per process.
    LoadingModel,
    /// About to run model call `done + 1` of `total`.
    Scanning { done: usize, total: usize },
}

pub type ProgressFn = Box<dyn Fn(Progress) + Send + Sync>;

/// [`preview`], telling `progress` how the name-finding model is getting on, if it's set up.
pub fn preview_with_progress(
    cfg: &PrivacyConfig,
    text: &str,
    progress: ProgressFn,
) -> Result<String, String> {
    Guard::with_progress(cfg, Some(progress)).mask(text)
}

/// Holds back the end of a streamed chunk that might be the start of a placeholder.
#[derive(Default)]
struct Pending(String);

impl Pending {
    fn push(&mut self, guard: &Guard, chunk: &str) -> String {
        self.0.push_str(chunk);
        let cut = match self.0.rfind('<') {
            Some(i) => {
                let tail = &self.0[i + 1..];
                let partial = tail.len() < 40
                    && tail
                        .chars()
                        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
                if partial { i } else { self.0.len() }
            }
            None => self.0.len(),
        };
        let rest = self.0.split_off(cut);
        let ready = std::mem::replace(&mut self.0, rest);
        guard.unmask(&ready, false)
    }

    fn flush(&mut self, guard: &Guard) -> String {
        guard.unmask(&std::mem::take(&mut self.0), false)
    }
}

pub struct PrivacyProvider {
    inner: Arc<dyn Provider>,
    guard: Arc<Guard>,
    /// Whether requests are masked now. Replies are always unmasked: a placeholder from
    /// earlier in the session can still come back after the guard is turned off.
    on: AtomicBool,
    /// Told whenever the guard is switched, so the choice can be remembered.
    on_change: Option<Box<dyn Fn(bool) + Send + Sync>>,
}

impl PrivacyProvider {
    pub fn new(inner: Arc<dyn Provider>, cfg: &PrivacyConfig, on: bool) -> Self {
        Self::with_recognizers(inner, cfg, on, Vec::new())
    }

    /// As [`new`](Self::new), with more recognizers after the built-in ones.
    pub fn with_recognizers(
        inner: Arc<dyn Provider>,
        cfg: &PrivacyConfig,
        on: bool,
        extra: Vec<Box<dyn Recognizer>>,
    ) -> Self {
        Self {
            inner,
            on: AtomicBool::new(on),
            guard: Arc::new(Guard::new(cfg, extra)),
            on_change: None,
        }
    }

    /// Call `f` each time the guard is switched on or off (not for the starting state).
    pub fn on_change(mut self, f: impl Fn(bool) + Send + Sync + 'static) -> Self {
        self.on_change = Some(Box::new(f));
        self
    }
}

impl Provider for PrivacyProvider {
    fn id(&self) -> &str {
        self.inner.id()
    }

    fn encrypted(&self) -> bool {
        self.inner.encrypted()
    }

    fn server_image_tools(&self) -> bool {
        self.inner.server_image_tools()
    }

    fn privacy_guard(&self) -> bool {
        self.on.load(Ordering::Relaxed)
    }

    fn privacy_ml(&self) -> bool {
        self.guard.ml
    }

    fn privacy_report(&self) -> Vec<(String, usize)> {
        let mut counts: Vec<(String, usize)> = self
            .guard
            .lock()
            .counts
            .iter()
            .map(|(k, n)| ((*k).to_string(), *n))
            .collect();
        counts.sort();
        counts
    }

    fn effort(&self) -> Option<String> {
        self.inner.effort()
    }

    fn set_effort(&self, level: &str) -> bool {
        self.inner.set_effort(level)
    }

    fn set_privacy_guard(&self, on: bool) -> bool {
        self.on.store(on, Ordering::Relaxed);
        if let Some(f) = &self.on_change {
            f(on);
        }
        true
    }

    fn privacy_reveal(&self, placeholder: &str, reason: &str) -> Result<String, String> {
        if !self.privacy_guard() {
            return Err("Privacy mode is off, so nothing is being hidden.".to_string());
        }
        self.guard.reveal(placeholder, reason)
    }

    fn models(&self) -> crate::ModelsFuture {
        self.inner.models()
    }

    fn stream(&self, request: ChatRequest) -> EventRx {
        let masking = self.privacy_guard();
        let (inner_provider, guard) = (self.inner.clone(), self.guard.clone());
        let (tx, rx) = mpsc::channel(64);
        tokio::spawn(async move {
            // Scanning can take a while with a model, so it stays off the async threads.
            let (request, filled) = if masking {
                let g = guard.clone();
                let masked =
                    match tokio::task::spawn_blocking(move || g.mask_request(request)).await {
                        Ok(done) => done,
                        Err(join) => Err(join.to_string()),
                    };
                match masked {
                    Ok(r) => r,
                    Err(e) => {
                        let _ = tx
                            .send(Err(LlmError::Config(format!(
                                "privacy guard: {e}. Nothing was sent. /privacy off sends \
                                 without masking."
                            ))))
                            .await;
                        return;
                    }
                }
            } else {
                (request, Vec::new())
            };
            let mut inner = inner_provider.stream(request);
            let (mut text, mut reasoning) = (Pending::default(), Pending::default());
            while let Some(ev) = inner.recv().await {
                let mut out = Vec::new();
                match ev {
                    Ok(StreamEvent::Text(t)) => {
                        let shown = text.push(&guard, &t);
                        if !shown.is_empty() {
                            out.push(Ok(StreamEvent::Text(shown)));
                        }
                    }
                    Ok(StreamEvent::Reasoning(t)) => {
                        let shown = reasoning.push(&guard, &t);
                        if !shown.is_empty() {
                            out.push(Ok(StreamEvent::Reasoning(shown)));
                        }
                    }
                    Ok(StreamEvent::Finish { reason, tool_calls }) => {
                        // The model has had its one look.
                        guard.grants.spend(&filled);
                        for (p, wrap) in [(&mut reasoning, false), (&mut text, true)] {
                            let rest = p.flush(&guard);
                            if !rest.is_empty() {
                                out.push(Ok(if wrap {
                                    StreamEvent::Text(rest)
                                } else {
                                    StreamEvent::Reasoning(rest)
                                }));
                            }
                        }
                        let tool_calls = tool_calls
                            .into_iter()
                            .map(|c| {
                                // A request to see a value names the placeholder, so it stays.
                                if c.name == REVEAL_TOOL {
                                    return c;
                                }
                                ToolCall {
                                    arguments: guard.unmask(&c.arguments, true),
                                    ..c
                                }
                            })
                            .collect();
                        out.push(Ok(StreamEvent::Finish { reason, tool_calls }));
                    }
                    other => out.push(other),
                }
                for ev in out {
                    if tx.send(ev).await.is_err() {
                        return;
                    }
                }
            }
        });
        rx
    }
}

/// Byte spans of the text already claimed by a hit, by start. The spans never overlap, so
/// whether a new one is free is one lookup of the span just before its end.
#[derive(Default)]
struct Taken(std::collections::BTreeMap<usize, usize>);

impl Taken {
    fn free(&self, start: usize, end: usize) -> bool {
        !self
            .0
            .range(..end)
            .next_back()
            .is_some_and(|(_, e)| *e > start)
    }

    fn take(&mut self, start: usize, end: usize) {
        let e = self.0.entry(start).or_insert(end);
        *e = (*e).max(end);
    }
}

/// Whether `value` is, or contains as a whole word or token, the hidden value `hidden`. A bare
/// substring test would refuse a reveal because a short hidden value ("an") sits inside an
/// ordinary word ("banana"); an empty value is in nothing.
fn holds(value: &str, hidden: &str) -> bool {
    if hidden.is_empty() {
        return false;
    }
    if value == hidden {
        return true;
    }
    let word = |c: char| c.is_alphanumeric() || c == '_';
    value.match_indices(hidden).any(|(start, m)| {
        let before = value[..start].chars().next_back();
        let after = value[start + m.len()..].chars().next();
        let first = m.chars().next().is_some_and(word);
        let last = m.chars().next_back().is_some_and(word);
        !(first && before.is_some_and(word)) && !(last && after.is_some_and(word))
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_hidden_value_is_held_whole_not_as_a_piece_of_a_word() {
        assert!(holds("hunter2", "hunter2"));
        assert!(holds("password is hunter2.", "hunter2"));
        assert!(!holds("banana", "an"));
        assert!(!holds("anything", ""));
        assert!(!holds("hunter22", "hunter2"));
    }

    #[test]
    fn taken_spans_find_overlaps_like_a_scan_of_every_span() {
        let mut t = Taken::default();
        t.take(10, 20);
        t.take(30, 40);
        let tries = [(0, 10), (20, 30), (40, 50), (5, 11), (19, 25), (12, 15), (0, 100), (35, 36)];
        for (s, e) in tries {
            let overlaps = [(10, 20), (30, 40)].iter().any(|&(a, b)| s < b && a < e);
            assert_eq!(t.free(s, e), !overlaps, "{s}..{e}");
        }
    }

    use super::*;
    use crate::{FinishReason, MockProvider};

    fn guard(cfg: PrivacyConfig) -> Guard {
        Guard::new(&cfg, Vec::new())
    }

    fn mask(g: &Guard, text: &str) -> String {
        g.mask(text).unwrap()
    }

    #[test]
    fn masking_from_many_threads_gives_one_answer() {
        let g = std::sync::Arc::new(guard(PrivacyConfig::default()));
        let text =
            "write to grace@lovelace.dev, card 4111 1111 1111 1111, again grace@lovelace.dev";
        let want = mask(&g, text);
        assert!(!want.contains("grace@") && !want.contains("4111"), "{want}");
        let workers: Vec<_> = (0..8)
            .map(|_| {
                let g = g.clone();
                std::thread::spawn(move || (0..50).map(|_| mask(&g, text)).collect::<Vec<_>>())
            })
            .collect();
        for w in workers {
            for got in w.join().unwrap() {
                assert_eq!(got, want);
            }
        }
    }

    #[test]
    fn masks_structured_pii_and_restores_it() {
        let g = guard(PrivacyConfig::default());
        let text = "mail ada@lovelace.dev or +44 20 7946 0958, card 4111 1111 1111 1111, \
                    ssn 123-45-6789, iban GB82 WEST 1234 5698 7654 32, host 203.0.113.7, \
                    key AKIAIOSFODNN7EXAMPLE";
        let masked = mask(&g, text);
        for leaked in [
            "ada@lovelace.dev",
            "7946",
            "4111",
            "123-45-6789",
            "WEST",
            "203.0.113.7",
            "AKIAIOSFODNN7EXAMPLE",
        ] {
            assert!(!masked.contains(leaked), "{leaked} leaked: {masked}");
        }
        assert_eq!(g.unmask(&masked, false), text);
    }

    #[test]
    fn masks_national_numbers_tokens_and_keyed_secrets() {
        let g = guard(PrivacyConfig::default());
        for (text, leaked) in [
            ("call 020 7946 0958", "7946"),
            ("mobile 079 123 45 67", "123 45"),
            ("tél. 01 23 45 67 89", "45 67"),
            ("host 2001:db8::8a2e:370:7334", "8a2e"),
            ("GITLAB_TOKEN=glpat-AbCdEfGhIjKlMnOpQrSt", "AbCdEf"),
            ("github_pat_11ABCDEFG0abcdefghijklmnopqrstuvwxyz", "11ABC"),
            ("sk_live_51Habcdefghijklmnopqrstuv", "51Hab"),
            ("key AIzaSyA-abcdefghijklmnopqrstuvwxyz12345", "SyA-"),
            ("HF_TOKEN=hf_abcdefghijklmnopqrstuvwxyzABCDEFGH", "abcdef"),
            (
                "AWS_SECRET_ACCESS_KEY=wJalrXUtnFEMI/K7MDENG/bPxRfiCY",
                "wJalr",
            ),
            (r#"password = "hunter2correcthorse""#, "hunter2"),
            (r#"{"api_key": "a1b2c3d4e5f6"}"#, "a1b2"),
            (
                "[default]\naws_secret_access_key = wJalrXUtnFEMI/K7MDENG\n",
                "wJalr",
            ),
            ("Authorization: Bearer abcdef0123456789abcdef01", "abcdef01"),
            ("postgres://admin:s3cretP4ss@db.internal:5432/x", "s3cret"),
        ] {
            let masked = mask(&g, text);
            assert!(!masked.contains(leaked), "{leaked} leaked: {masked}");
            assert_eq!(g.unmask(&masked, false), text);
        }
    }

    #[test]
    fn a_value_is_shown_once_to_the_model_that_asked() {
        let log = std::env::temp_dir().join(format!("owl-audit-{}.jsonl", uuid::Uuid::new_v4()));
        let g = guard(PrivacyConfig {
            reveal_log: Some(log.clone()),
            ..Default::default()
        });
        assert_eq!(mask(&g, "jane@acme.io"), "<EMAIL_ADDRESS_1>");
        let body = g
            .reveal("EMAIL_ADDRESS_1", "check how jane@acme.io is spelt")
            .unwrap();
        assert!(!body.contains("jane@acme.io"), "{body}");

        let turn = |content: &str| ChatMessage::Assistant {
            content: content.into(),
            tool_calls: vec![],
            reasoning: None,
            images: vec![],
        };
        let sent = |answered: bool| {
            let mut req = ask("hello there");
            req.messages.push(turn("looking"));
            req.messages.push(ChatMessage::Tool {
                tool_call_id: "1".into(),
                content: body.clone(),
            });
            if answered {
                req.messages.push(turn("seen"));
            }
            let (req, filled) = g.mask_request(req).unwrap();
            (format!("{:?}", req.messages), filled)
        };
        // A retry before any reply still carries it.
        assert!(sent(false).0.contains("jane@acme.io"));
        let (text, filled) = sent(false);
        assert!(text.contains("jane@acme.io"));
        g.grants.spend(&filled);
        assert!(!sent(false).0.contains("jane@acme.io"));

        // Once the model has had a turn, an unused grant isn't filled into older results.
        g.reveal("<EMAIL_ADDRESS_1>", "check it once more").unwrap();
        assert!(sent(true).1.is_empty());

        let logged = std::fs::read_to_string(&log).unwrap();
        std::fs::remove_file(&log).unwrap();
        assert_eq!(logged.lines().count(), 2, "{logged}");
        assert!(logged.contains("issued") && !logged.contains("jane@acme.io"));
    }

    #[test]
    fn keys_and_listed_words_are_never_shown() {
        let g = guard(PrivacyConfig {
            deny: vec!["Bluebird".into()],
            reveal_deny_kinds: vec!["us_ssn".into()],
            ..Default::default()
        });
        mask(
            &g,
            "PASSWORD=hunter2hunter2 Bluebird ssn 219-09-9999 jane@acme.io",
        );
        let why = "need to check the format";
        for p in ["SECRET_1", "DENYLIST_1", "US_SSN_1"] {
            assert!(g.reveal(p, why).unwrap_err().contains("never shown"), "{p}");
        }
        assert!(g.reveal("EMAIL_ADDRESS_9", why).is_err());
        assert!(g.reveal("jane@acme.io", why).is_err());
        assert!(g.reveal("EMAIL_ADDRESS_1", "because").is_err());
        assert!(g.reveal("EMAIL_ADDRESS_1", why).is_ok());
    }

    #[test]
    fn a_key_written_another_way_is_still_hidden() {
        let g = guard(PrivacyConfig::default());
        let value = "Zq8vN2mXk4Lw9RtY";
        mask(&g, &format!("PASSWORD={value}"));
        let encoded = "WnE4dk4ybVhrNEx3OVJ0WQ==";
        let backwards: String = value.chars().rev().collect();
        let text = format!("{encoded} {backwards}");
        let masked = mask(&g, &text);
        assert!(
            !masked.contains(encoded) && !masked.contains(&backwards),
            "{masked}"
        );
        assert_eq!(g.unmask(&masked, false), text);
    }

    #[test]
    fn same_value_same_placeholder() {
        let g = guard(PrivacyConfig::default());
        let a = mask(&g, "a@b.io, c@d.io, a@b.io");
        assert_eq!(a, "<EMAIL_ADDRESS_1>, <EMAIL_ADDRESS_2>, <EMAIL_ADDRESS_1>");
    }

    #[test]
    fn leaves_code_noise_alone() {
        let g = guard(PrivacyConfig::default());
        for s in [
            "1700000000000",
            "version 1.2.3-beta",
            "127.0.0.1 and 0.0.0.0",
            "git@github.com:org/repo.git",
            "4111 1111 1111 1112",
            "2024-10-10",
            "user@example.com",
            "let x = 123456789;",
            "std::fs::read and Self::new and abc::def",
            "12:34:56 and 2024-01-02 and 0.5.20",
            r##"let token = url.split("#token=").nth(1).unwrap();"##,
            r#"write(".env", "SECRET=1").unwrap();"#,
            r#"vault_secret_path: "apple-signer/devex/lumo/macos""#,
            r#"tokenizer = "bert-base""#,
            "max_tokens = 4096",
        ] {
            assert_eq!(mask(&g, s), s);
        }
    }

    #[test]
    fn deny_allow_and_entity_filter() {
        let g = guard(PrivacyConfig {
            entities: vec!["email_address".into()],
            deny: vec!["Jane".into(), "Jane Doe".into()],
            allow: vec!["help@acme.io".into()],
            ..Default::default()
        });
        assert_eq!(
            mask(
                &g,
                "jane doe wrote help@acme.io from 203.0.113.7 (bob@acme.io)"
            ),
            "<DENYLIST_1> wrote help@acme.io from 203.0.113.7 (<EMAIL_ADDRESS_1>)"
        );
    }

    #[test]
    fn json_unmask_escapes() {
        let g = guard(PrivacyConfig {
            deny: vec!["a\"b".into()],
            ..Default::default()
        });
        let t = mask(&g, "a\"b");
        assert_eq!(
            g.unmask(&format!(r#"{{"x":"{t}"}}"#), true),
            r#"{"x":"a\"b"}"#
        );
    }

    #[test]
    fn pending_holds_split_placeholders() {
        let g = guard(PrivacyConfig::default());
        let t = mask(&g, "ada@lovelace.dev");
        let mut p = Pending::default();
        let mut out = String::new();
        for chunk in ["mail <EMA", "IL_ADDRESS", "_1> now <", "b"] {
            out.push_str(&p.push(&g, chunk));
        }
        out.push_str(&p.flush(&g));
        assert_eq!(t, "<EMAIL_ADDRESS_1>");
        assert_eq!(out, "mail ada@lovelace.dev now <b");
    }

    #[test]
    fn config_is_checked_and_merged() {
        let bad: PrivacyConfig = serde_json::from_str(r#"{"ml": {"entities": ["CAT"]}}"#).unwrap();
        assert!(bad.check().unwrap_err().contains("unknown ml entity"));
        let bad: PrivacyConfig = serde_json::from_str(r#"{"ml": {"min_score": 2}}"#).unwrap();
        assert!(bad.check().is_err());
        let home: PrivacyConfig =
            serde_json::from_str(r#"{"deny": ["a"], "ml": {"min_score": 0.5}}"#).unwrap();
        let project: PrivacyConfig = serde_json::from_str(r#"{"deny": ["b"]}"#).unwrap();
        let (merged, ignored) = home.merge(project);
        assert_eq!(merged.deny, ["a"]);
        assert_eq!(merged.project_deny, ["b"]);
        assert_eq!(merged.ml.unwrap().min_score, 0.5);
        assert!(ignored.is_empty());
    }

    /// A tool result holding `text`, then a call writing it to a file, as `mask_request` sends
    /// them. Returns the masked tool result and the masked arguments.
    fn result_then_write(g: &Guard, text: &str) -> (String, String) {
        let args = serde_json::json!({"path": "x", "content": text}).to_string();
        let req = ChatRequest {
            messages: vec![
                ChatMessage::Tool {
                    tool_call_id: "1".into(),
                    content: text.into(),
                },
                ChatMessage::Assistant {
                    images: vec![],
                    content: String::new(),
                    tool_calls: vec![ToolCall {
                        id: "2".into(),
                        name: "fs__write".into(),
                        arguments: args.clone(),
                    }],
                    reasoning: None,
                },
            ],
            ..ask("")
        };
        let out = g.mask_request(req).unwrap().0;
        let ChatMessage::Tool { content, .. } = &out.messages[0] else {
            unreachable!()
        };
        let ChatMessage::Assistant { tool_calls, .. } = &out.messages[1] else {
            unreachable!()
        };
        let masked = tool_calls[0].arguments.clone();
        // Round trip: the tool runs on exactly what the model meant (finding #73).
        assert_eq!(g.unmask(&masked, true), args);
        (content.clone(), masked)
    }

    #[test]
    fn tool_call_arguments_are_masked_as_json() {
        // Finding #73: JSON escapes (\n, \t, \") hid values from the patterns.
        for (text, leaked) in [
            (
                "A=1\nAWS_SECRET_ACCESS_KEY=wJalrXUtnFEMI7MDENGbPxRfiCY",
                "wJalrXUtnFEMI7MDENGbPxRfiCY",
            ),
            ("notes\nAKIAIOSFODNN7EXAMPLE", "AKIAIOSFODNN7EXAMPLE"),
            ("x\tghp_abcdefghijklmnopqrstuvwxyz0123456789", "ghp_abcdef"),
            (r#"password = "hunter2correcthorse""#, "hunter2"),
            (r#"{"api_key": "a1b2c3d4e5f6"}"#, "a1b2"),
            ("to:\nada@lovelace.dev", "ada@lovelace.dev"),
        ] {
            let g = guard(PrivacyConfig::default());
            let (result, args) = result_then_write(&g, text);
            assert!(!result.contains(leaked), "{leaked} leaked: {result}");
            assert!(!args.contains(leaked), "{leaked} leaked: {args}");
            let parsed: serde_json::Value = serde_json::from_str(&args).expect("still JSON");
            // The same placeholder as in the tool result.
            assert_eq!(parsed["content"], result, "{args}");
        }
        // Keys are masked too, and text that isn't JSON is masked as text.
        let g = guard(PrivacyConfig::default());
        let masked = g.mask_json(r#"{"ada@lovelace.dev": 1}"#).unwrap();
        assert_eq!(masked, r#"{"<EMAIL_ADDRESS_1>":1}"#);
        assert_eq!(
            g.mask_json("{not json ada@lovelace.dev").unwrap(),
            "{not json <EMAIL_ADDRESS_1>"
        );
        // Nothing to mask: sent byte for byte as it came.
        assert_eq!(g.mask_json(r#"{ "a" : 1 }"#).unwrap(), r#"{ "a" : 1 }"#);
    }

    #[test]
    fn a_value_masked_once_is_masked_wherever_it_appears() {
        let g = guard(PrivacyConfig {
            allow: vec!["help@acme.io".into()],
            ..Default::default()
        });
        assert_eq!(mask(&g, "key AKIAIOSFODNN7EXAMPLE"), "key <SECRET_1>");
        // Glued to other letters the pattern's \b anchors don't match; the vault still does.
        assert_eq!(mask(&g, "xAKIAIOSFODNN7EXAMPLEy"), "x<SECRET_1>y");
        // The allow list still wins.
        assert_eq!(mask(&g, "help@acme.io"), "help@acme.io");

        // A short value only as a whole word: masking "Ada" leaves "Adapter" alone.
        // (Deny-list terms match anywhere on purpose; this is a name the vault learned.)
        let g = guard(PrivacyConfig::default());
        let token = g.lock().token("PERSON", "Ada");
        assert_eq!(
            mask(&g, "Adapter for Ada."),
            format!("Adapter for {token}.")
        );
    }

    #[test]
    fn tool_descriptions_and_schemas_are_masked_but_not_names() {
        let g = guard(PrivacyConfig {
            deny: vec!["Acme".into()],
            ..Default::default()
        });
        let req = ChatRequest {
            tools: vec![crate::ToolSpec {
                name: "acme__Acme_lookup".into(),
                description: "Ask ada@lovelace.dev at Acme".into(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {"Acme": {"type": "string", "description": "an Acme id"}}
                }),
            }],
            ..ask("hi")
        };
        let out = g.mask_request(req).unwrap().0;
        let t = &out.tools[0];
        assert_eq!(t.name, "acme__Acme_lookup");
        assert_eq!(t.description, "Ask <EMAIL_ADDRESS_1> at <DENYLIST_1>");
        assert!(t.parameters["properties"].get("Acme").is_some());
        assert_eq!(
            t.parameters["properties"]["Acme"]["description"],
            "an <DENYLIST_1> id"
        );
    }

    #[tokio::test]
    async fn a_missing_model_fails_closed() {
        let empty = tempfile::tempdir().unwrap();
        let cfg = PrivacyConfig {
            ml: Some(MlConfig::default()),
            models_dir: Some(empty.path().to_path_buf()),
            ..Default::default()
        };
        let seen = Arc::new(Mutex::new(String::new()));
        let provider = PrivacyProvider::new(Arc::new(Spy(seen.clone())), &cfg, true);
        let mut rx = provider.stream(ask("hello"));
        let err = rx.recv().await.unwrap().unwrap_err().to_string();
        assert!(
            err.contains("download-model") && err.contains("/privacy off"),
            "{err}"
        );
        assert_eq!(*seen.lock().unwrap(), "", "nothing was sent");
        provider.set_privacy_guard(false);
        drain(provider.stream(ask("hello"))).await;
        assert_eq!(*seen.lock().unwrap(), "hello");
    }

    #[tokio::test]
    async fn the_report_counts_hidden_values_by_kind_and_never_shows_them() {
        let cfg = PrivacyConfig::default();
        let seen = Arc::new(Mutex::new(String::new()));
        let provider = PrivacyProvider::new(Arc::new(Spy(seen.clone())), &cfg, true);
        assert!(provider.privacy_report().is_empty());
        drain(provider.stream(ask("a@x-corp.io and b@x-corp.io, again a@x-corp.io"))).await;
        let report = provider.privacy_report();
        assert_eq!(report, vec![("EMAIL_ADDRESS".to_string(), 2)]);
        assert!(!format!("{report:?}").contains("x-corp"));
    }

    #[tokio::test]
    async fn provider_masks_outbound_and_restores_inbound() {
        let provider = PrivacyProvider::new(
            Arc::new(MockProvider::instant()),
            &PrivacyConfig::default(),
            true,
        );
        assert!(provider.privacy_guard());
        let mut rx = provider.stream(ask(r#"!tool echo {"to": "ada@lovelace.dev"}"#));
        let mut calls = Vec::new();
        while let Some(ev) = rx.recv().await {
            if let Ok(StreamEvent::Finish { reason, tool_calls }) = ev {
                assert_eq!(reason, FinishReason::ToolCalls);
                calls = tool_calls;
            }
        }
        assert_eq!(calls.len(), 1);
        assert!(calls[0].arguments.contains("ada@lovelace.dev"));
    }

    fn ask(text: &str) -> ChatRequest {
        ChatRequest {
            model: "m".into(),
            messages: vec![ChatMessage::user(text)],
            tools: vec![],
            server_tools: vec![],
            reasoning: false,
            no_tool_calls: false,
        }
    }

    async fn drain(mut rx: EventRx) {
        while rx.recv().await.is_some() {}
    }

    /// Records the last user message it was sent.
    struct Spy(Arc<Mutex<String>>);

    impl Provider for Spy {
        fn id(&self) -> &str {
            "spy"
        }
        fn stream(&self, request: ChatRequest) -> EventRx {
            if let Some(ChatMessage::User { content, .. }) = request.messages.last() {
                *self.0.lock().unwrap() = content.clone();
            }
            mpsc::channel(1).1
        }
    }

    #[tokio::test]
    async fn toggling_changes_what_is_sent_and_keeps_placeholders() {
        let seen = Arc::new(Mutex::new(String::new()));
        let provider = PrivacyProvider::new(
            Arc::new(Spy(seen.clone())),
            &PrivacyConfig::default(),
            false,
        );
        let send = async |p: &PrivacyProvider| {
            drain(p.stream(ask("write to ada@lovelace.dev"))).await;
            seen.lock().unwrap().clone()
        };
        assert_eq!(send(&provider).await, "write to ada@lovelace.dev");
        assert!(provider.set_privacy_guard(true));
        assert!(provider.privacy_guard());
        assert_eq!(send(&provider).await, "write to <EMAIL_ADDRESS_1>");
        provider.set_privacy_guard(false);
        assert_eq!(send(&provider).await, "write to ada@lovelace.dev");
        provider.set_privacy_guard(true);
        assert_eq!(send(&provider).await, "write to <EMAIL_ADDRESS_1>");
    }

    #[test]
    fn the_saved_choice_merges_and_switching_is_reported() {
        let user: PrivacyConfig = serde_json::from_str(r#"{ "enabled": true }"#).unwrap();
        let project: PrivacyConfig = serde_json::from_str(r#"{ "enabled": false }"#).unwrap();
        assert_eq!(user.clone().merge(Default::default()).0.enabled, Some(true));
        // A project can't switch off what the user saved on (finding #14).
        let (merged, ignored) = user.merge(project);
        assert_eq!(merged.enabled, Some(true));
        assert_eq!(ignored, ["enabled"]);

        let told = Arc::new(Mutex::new(Vec::new()));
        let t = told.clone();
        let provider = PrivacyProvider::new(
            Arc::new(Spy(Arc::new(Mutex::new(String::new())))),
            &PrivacyConfig::default(),
            true,
        )
        .on_change(move |on| t.lock().unwrap().push(on));
        provider.set_privacy_guard(false);
        provider.set_privacy_guard(true);
        assert_eq!(*told.lock().unwrap(), [false, true]);
    }
}
