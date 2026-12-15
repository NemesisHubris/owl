//! Names, organisations and places, found by an ONNX token-classification (NER) model.
//!
//! The model loads on first use, so starting a session costs nothing. Long texts are cut into
//! overlapping windows of at most [`WINDOW`] tokens. Spans the model is unsure of
//! (below `min_score`) or that look like code identifiers are dropped, because a cased NER
//! model reads `Jordan`, `Apple` and `Paris` in source code as people and places.

use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, OnceLock};

use ort::session::Session;
use ort::value::Tensor;
use regex::Regex;
use tokenizers::Tokenizer;

use super::models;
use super::{Hit, MlConfig, Progress, ProgressFn, Recognizer};

/// Content tokens per model call (BERT takes 512 including the two special tokens; shorter
/// windows are quicker, as attention cost grows with the square of the length).
const WINDOW: usize = 254;
/// Tokens two neighbouring windows share, so an entity on a boundary is whole in one of them.
const OVERLAP: usize = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Person,
    Organization,
    Location,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Person => "PERSON",
            Kind::Organization => "ORGANIZATION",
            Kind::Location => "LOCATION",
        }
    }

    /// `PER`, `ORG`, `LOC` as the CoNLL-2003 models label them; MISC and the rest aren't
    /// personal data.
    fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "PER" | "PERSON" => Some(Kind::Person),
            "ORG" | "ORGANIZATION" => Some(Kind::Organization),
            "LOC" | "LOCATION" | "GPE" => Some(Kind::Location),
            _ => None,
        }
    }
}

/// What the model says about one token.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Label {
    Outside,
    Begin(Option<Kind>),
    Inside(Option<Kind>),
}

fn parse_label(s: &str) -> Label {
    match s.split_once('-') {
        Some(("B", t)) => Label::Begin(Kind::from_tag(t)),
        Some(("I", t)) => Label::Inside(Kind::from_tag(t)),
        _ => Label::Outside,
    }
}

/// `id2label` from the model's config.json, in id order.
fn labels_of(config: &str) -> Result<Vec<Label>, String> {
    let v: serde_json::Value =
        serde_json::from_str(config).map_err(|e| format!("config.json: {e}"))?;
    let map = v
        .get("id2label")
        .and_then(|m| m.as_object())
        .ok_or("config.json has no id2label")?;
    let mut labels = vec![Label::Outside; map.len()];
    for (id, name) in map {
        let id: usize = id.parse().map_err(|_| format!("bad label id `{id}`"))?;
        *labels
            .get_mut(id)
            .ok_or_else(|| format!("label id {id} out of range"))? =
            parse_label(name.as_str().unwrap_or("O"));
    }
    Ok(labels)
}

/// One token's best guess and how sure the model is.
#[derive(Debug, Clone, Copy)]
struct Guess {
    label: Label,
    score: f32,
}

/// One stretch of text the model labelled: what kind, its bytes, its mean score, and over how
/// many tokens (so joined spans can be scored fairly).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Span {
    kind: Kind,
    start: usize,
    end: usize,
    score: f32,
    tokens: usize,
}

/// Join tokens into spans: a `B-` starts one, `I-` continues it (or starts one, if nothing of
/// that kind is open), and anything else closes it. `offsets` are byte ranges per token.
fn spans(guesses: &[Guess], offsets: &[(usize, usize)]) -> Vec<Span> {
    let mut out = Vec::new();
    // (kind, first token, last token, score sum)
    let mut open: Option<(Option<Kind>, usize, usize, f32)> = None;
    let mut close = |open: &mut Option<(Option<Kind>, usize, usize, f32)>| {
        if let Some((Some(kind), first, last, sum)) = open.take() {
            let tokens = last - first + 1;
            out.push(Span {
                kind,
                start: offsets[first].0,
                end: offsets[last].1,
                score: sum / tokens as f32,
                tokens,
            });
        }
    };
    for (i, g) in guesses.iter().enumerate() {
        match g.label {
            Label::Outside => close(&mut open),
            Label::Begin(kind) => {
                close(&mut open);
                open = Some((kind, i, i, g.score));
            }
            Label::Inside(kind) => match &mut open {
                Some((k, _, last, sum)) if *k == kind => {
                    *last = i;
                    *sum += g.score;
                }
                _ => {
                    close(&mut open);
                    open = Some((kind, i, i, g.score));
                }
            },
        }
    }
    close(&mut open);
    out
}

/// Inside a word: letters, digits, `_`, and a hyphen or apostrophe between letters
/// (`Mary-Jane`, `O'Brien`), but not a possessive `'s`.
fn joins_word(text: &str, at: usize, c: char) -> bool {
    if c.is_alphanumeric() || c == '_' {
        return true;
    }
    if !matches!(c, '-' | '\'' | '\u{2019}') {
        return false;
    }
    let before = text[..at].chars().next_back();
    let mut after = text[at + c.len_utf8()..].chars();
    let next = after.next();
    let possessive =
        c != '-' && next == Some('s') && !after.next().is_some_and(char::is_alphabetic);
    before.is_some_and(char::is_alphabetic) && next.is_some_and(char::is_alphabetic) && !possessive
}

/// Grow a span to whole words. The model labels word pieces, and often leaves a name's last
/// piece out (`Hinna` of `Hinnant`), which would leak the rest.
fn widen(text: &str, mut start: usize, mut end: usize) -> (usize, usize) {
    while let Some(c) = text[..start].chars().next_back() {
        if !joins_word(text, start - c.len_utf8(), c) {
            break;
        }
        start -= c.len_utf8();
    }
    while let Some(c) = text[end..].chars().next() {
        if !joins_word(text, end, c) {
            break;
        }
        end += c.len_utf8();
    }
    (start, end)
}

/// Join spans of one kind that overlap or touch, or that only a space, hyphen or apostrophe
/// separates. The model often splits a name (`Lin` + `us Torval`); widened, the pieces overlap,
/// and keeping only one of them would leak the rest. The joined score is the mean over all
/// their tokens. `found` is sorted by start.
fn join(text: &str, found: Vec<Span>) -> Vec<Span> {
    let mut out: Vec<Span> = Vec::new();
    for s in found {
        if let Some(last) = out.last_mut()
            && last.kind == s.kind
            && (s.start <= last.end
                || matches!(&text[last.end..s.start], " " | "-" | "'" | "\u{2019}"))
        {
            let tokens = last.tokens + s.tokens;
            last.score =
                (last.score * last.tokens as f32 + s.score * s.tokens as f32) / tokens as f32;
            last.tokens = tokens;
            last.end = last.end.max(s.end);
            continue;
        }
        out.push(s);
    }
    out
}

/// Name prefixes that put a capital inside a word (`McDonald`, `LeBron`, `DiCaprio`), so it
/// isn't taken for camelCase.
const PREFIXES: &[&str] = &[
    "Mc", "Mac", "Le", "La", "De", "Di", "Da", "Du", "Van", "Von", "Fitz", "St",
];

/// Capitalised, and not shaped like an identifier (`user_name`, `fooBar`, `x1`). Words after
/// the first may be lowercase (`van`, `de`, `bin`).
fn looks_like_a_name(s: &str) -> bool {
    let Some(first) = s.chars().next() else {
        return false;
    };
    if first.is_lowercase() || s.chars().count() < 2 {
        return false;
    }
    if s.contains('_') || s.chars().any(|c| c.is_ascii_digit()) {
        return false;
    }
    s.split(|c: char| c.is_whitespace() || matches!(c, '-' | '\'' | '\u{2019}'))
        .all(|word| {
            // A lowercase letter followed by an uppercase one: camelCase, unless what comes
            // before it is a name prefix.
            let mut prev_lower = false;
            for (i, c) in word.char_indices() {
                if prev_lower && c.is_uppercase() {
                    return PREFIXES.contains(&&word[..i])
                        && !word[i..].chars().skip(1).any(char::is_uppercase);
                }
                prev_lower = c.is_lowercase();
            }
            true
        })
}

/// A house number just before a place (`221B Baker Street`, `1600 Amphitheatre Parkway`).
static HOUSE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b\d{1,5}[A-Za-z]?[ \t]+$").expect("pattern"));
/// A postcode just after one: British (`London NW1 6XE`), or 4 or 5 digits (`CA 94043`).
static POSTCODE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^,?[ \t]+(?:[A-Z]{1,2}\d[A-Z\d]?[ \t]?\d[A-Z]{2}|\d{4,5}(?:-\d{4})?)\b")
        .expect("pattern")
});

/// Grow a place over the house number before it and the postcode after it, which identify an
/// address as much as the street does.
fn with_address(text: &str, mut start: usize, mut end: usize) -> (usize, usize) {
    let from = text[..start]
        .char_indices()
        .rev()
        .nth(11)
        .map_or(0, |(i, _)| i);
    if let Some(m) = HOUSE.find(&text[from..start]) {
        start = from + m.start();
    }
    if let Some(m) = POSTCODE.find(&text[end..]) {
        end += m.end();
    }
    (start, end)
}

static RUNTIME: OnceLock<Result<(), String>> = OnceLock::new();

/// Load ONNX Runtime once per process: from `ORT_DYLIB_PATH` if set, else the copy that
/// `lumo privacy download-model` put under `models_dir`.
fn load_runtime(models_dir: &Path) -> Result<(), String> {
    RUNTIME
        .get_or_init(|| {
            if !models::CAN_LOAD_RUNTIME {
                return Err(format!(
                    "{}; remove the \"ml\" section from ~/.lumo/privacy.json",
                    models::STATIC_BUILD
                ));
            }
            let path = match std::env::var_os("ORT_DYLIB_PATH").filter(|p| !p.is_empty()) {
                Some(p) => PathBuf::from(p),
                None => {
                    let rt = models::runtime().ok_or(
                        "there's no official ONNX Runtime build for this computer; set \
                         ORT_DYLIB_PATH to one",
                    )?;
                    if !rt.installed(models_dir) {
                        return Err("ONNX Runtime isn't downloaded; run `owl privacy \
                                    download-model`"
                            .to_string());
                    }
                    rt.path(models_dir)
                }
            };
            // The library is loaded here, so a bad one is an error and not a crash later.
            let _ = ort::init_from(&path)
                .map_err(|e| format!("loading {}: {e}", path.display()))?
                .commit();
            // `ort` frees the environment as the process exits, and ONNX Runtime aborts there
            // ("corrupted size vs. prev_size"). A handle that is never dropped keeps it alive;
            // the system takes the memory back anyway.
            let env = ort::environment::Environment::current().map_err(|e| e.to_string())?;
            std::mem::forget(env);
            Ok(())
        })
        .clone()
}

struct Engine {
    session: Mutex<Session>,
    tokenizer: Tokenizer,
    labels: Vec<Label>,
    inputs: Vec<String>,
    cls: i64,
    sep: i64,
}

impl Engine {
    fn load(dir: &Path) -> Result<Self, String> {
        let read = |name: &str| {
            std::fs::read_to_string(dir.join(name))
                .map_err(|e| format!("{}: {e}", dir.join(name).display()))
        };
        let labels = labels_of(&read("config.json")?)?;
        let mut tokenizer = Tokenizer::from_file(dir.join("tokenizer.json"))
            .map_err(|e| format!("tokenizer.json: {e}"))?;
        // Windows are cut here, not by the tokenizer.
        tokenizer
            .with_truncation(None)
            .map_err(|e| e.to_string())?
            .with_padding(None);
        let id = |t: &str| {
            tokenizer
                .token_to_id(t)
                .map(i64::from)
                .ok_or_else(|| format!("the tokenizer has no {t} token"))
        };
        let (cls, sep) = (id("[CLS]")?, id("[SEP]")?);
        let threads = std::thread::available_parallelism().map_or(2, |n| n.get().min(8));
        let session = (|| -> ort::Result<Session> {
            let mut builder = Session::builder()?.with_intra_threads(threads)?;
            builder.commit_from_file(dir.join("model.onnx"))
        })()
        .map_err(|e| format!("model.onnx: {e}"))?;
        let inputs = session
            .inputs()
            .iter()
            .map(|i| i.name().to_string())
            .collect();
        Ok(Self {
            session: Mutex::new(session),
            tokenizer,
            labels,
            inputs,
            cls,
            sep,
        })
    }

    /// The model's guess for each of `ids`, as one window.
    fn classify(&self, ids: &[u32]) -> Result<Vec<Guess>, String> {
        let n = ids.len() + 2;
        let mut input_ids = Vec::with_capacity(n);
        input_ids.push(self.cls);
        input_ids.extend(ids.iter().map(|&i| i64::from(i)));
        input_ids.push(self.sep);
        let shape = [1usize, n];
        let mut feed = Vec::new();
        for name in &self.inputs {
            let data = match name.as_str() {
                "input_ids" => input_ids.clone(),
                "attention_mask" => vec![1; n],
                "token_type_ids" => vec![0; n],
                other => return Err(format!("the model wants an input `{other}` I can't make")),
            };
            let t = Tensor::from_array((shape, data)).map_err(|e| e.to_string())?;
            feed.push((name.clone(), t));
        }
        let mut session = self.session.lock().unwrap_or_else(|e| e.into_inner());
        let outputs = session.run(feed).map_err(|e| format!("inference: {e}"))?;
        let (dims, logits) = outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| format!("inference output: {e}"))?;
        let classes = self.labels.len();
        if dims.len() != 3 || dims[2] as usize != classes || dims[1] as usize != n {
            return Err(format!("unexpected model output shape {dims:?}"));
        }
        // Skip [CLS] and [SEP].
        Ok((1..=ids.len())
            .map(|t| {
                let row = &logits[t * classes..(t + 1) * classes];
                let (best, top) = row
                    .iter()
                    .enumerate()
                    .fold((0, f32::MIN), |a, (i, &v)| if v > a.1 { (i, v) } else { a });
                let total: f32 = row.iter().map(|v| (v - top).exp()).sum();
                Guess {
                    label: self.labels[best],
                    score: 1.0 / total,
                }
            })
            .collect())
    }

    fn find(&self, text: &str, progress: Option<&ProgressFn>) -> Result<Vec<Span>, String> {
        let enc = self
            .tokenizer
            .encode(text, false)
            .map_err(|e| format!("tokenizing: {e}"))?;
        let (ids, offsets) = (enc.get_ids(), enc.get_offsets());
        let n = ids.len();
        let total = windows(n);
        let mut done = 0;
        let mut guesses: Vec<Option<Guess>> = vec![None; n];
        let mut start = 0;
        while start < n {
            if let Some(p) = progress {
                p(Progress::Scanning { done, total });
            }
            let end = (start + WINDOW).min(n);
            let window = self.classify(&ids[start..end])?;
            done += 1;
            // Use each window's middle: not the edges it shares with a neighbour.
            let (from, to) = (
                if start > 0 { start + OVERLAP / 2 } else { 0 },
                if end < n { end - OVERLAP / 2 } else { n },
            );
            for t in from..to {
                guesses[t] = Some(window[t - start]);
            }
            if end == n {
                break;
            }
            start = end - OVERLAP;
        }
        let guesses: Vec<Guess> = guesses
            .into_iter()
            .map(|g| {
                g.unwrap_or(Guess {
                    label: Label::Outside,
                    score: 0.0,
                })
            })
            .collect();
        Ok(spans(&guesses, offsets))
    }
}

/// How many model calls [`Engine::find`] makes for `n` tokens.
fn windows(n: usize) -> usize {
    if n <= WINDOW {
        1
    } else {
        1 + (n - WINDOW).div_ceil(WINDOW - OVERLAP)
    }
}

pub struct NerRecognizer {
    wanted: Vec<Kind>,
    min_score: f32,
    model: Option<String>,
    models_dir: PathBuf,
    engine: OnceLock<Result<Engine, String>>,
    progress: Option<ProgressFn>,
}

impl NerRecognizer {
    pub fn new(cfg: &MlConfig, models_dir: &Path) -> Self {
        let wanted = cfg
            .entities
            .iter()
            .filter_map(|e| Kind::from_tag(&e.to_uppercase()))
            .collect();
        Self {
            wanted,
            min_score: cfg.min_score,
            model: cfg.model.clone(),
            models_dir: models_dir.to_path_buf(),
            engine: OnceLock::new(),
            progress: None,
        }
    }

    /// Tell `progress` when the model loads and how far through the text it is.
    pub fn with_progress(mut self, progress: ProgressFn) -> Self {
        self.progress = Some(progress);
        self
    }

    fn engine(&self) -> Result<&Engine, String> {
        self.engine
            .get_or_init(|| {
                if let Some(p) = &self.progress {
                    p(Progress::LoadingModel);
                }
                // The runtime first: on a build that can't load it, downloading won't help.
                load_runtime(&self.models_dir)?;
                let dir = models::resolve(&self.models_dir, self.model.as_deref())?;
                Engine::load(&dir)
            })
            .as_ref()
            .map_err(Clone::clone)
    }
}

impl Recognizer for NerRecognizer {
    fn recognize(&self, text: &str, hits: &mut Vec<Hit>) -> Result<(), String> {
        // No letters, no names.
        if self.wanted.is_empty() || !text.chars().any(char::is_alphabetic) {
            return Ok(());
        }
        let mut found: Vec<Span> = self
            .engine()?
            .find(text, self.progress.as_ref())?
            .into_iter()
            .filter(|s| self.wanted.contains(&s.kind))
            .map(|mut s| {
                // Spans can carry leading or trailing blanks from the tokenizer's offsets.
                let raw = &text[s.start..s.end];
                let start = s.start + (raw.len() - raw.trim_start().len());
                let end = start + raw.trim().len();
                (s.start, s.end) = widen(text, start, end);
                s
            })
            .collect();
        found.sort_by_key(|s| (s.start, s.end));
        for s in join(text, found) {
            if s.score < self.min_score || !looks_like_a_name(&text[s.start..s.end]) {
                continue;
            }
            let (start, end) = match s.kind {
                Kind::Location => with_address(text, s.start, s.end),
                _ => (s.start, s.end),
            };
            hits.push(Hit {
                start,
                end,
                kind: s.kind.name(),
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::ML_ENTITIES;
    use super::*;

    fn g(label: Label, score: f32) -> Guess {
        Guess { label, score }
    }

    #[test]
    fn the_window_count_matches_the_calls_made() {
        for n in [0, 1, WINDOW - 1, WINDOW, WINDOW + 1, 2 * WINDOW, 1000, 5000] {
            let (mut calls, mut start) = (0, 0);
            loop {
                calls += 1;
                let end = (start + WINDOW).min(n);
                if end == n {
                    break;
                }
                start = end - OVERLAP;
            }
            assert_eq!(windows(n), calls, "{n} tokens");
        }
    }

    #[test]
    fn labels_follow_the_config() {
        let cfg =
            r#"{"id2label": {"0": "O", "1": "B-MISC", "2": "I-MISC", "3": "B-PER", "4": "I-PER"}}"#;
        let l = labels_of(cfg).unwrap();
        assert_eq!(l[0], Label::Outside);
        assert_eq!(l[1], Label::Begin(None));
        assert_eq!(l[4], Label::Inside(Some(Kind::Person)));
        assert!(labels_of("{}").is_err());
    }

    #[test]
    fn tokens_join_into_spans() {
        use Label::*;
        let per = Some(Kind::Person);
        let loc = Some(Kind::Location);
        //            Ada        Love       ##lace     wrote      in         Lon        ##don
        let guesses = [
            g(Begin(per), 0.9),
            g(Inside(per), 0.8),
            g(Inside(per), 0.7),
            g(Outside, 1.0),
            g(Outside, 1.0),
            g(Begin(loc), 0.99),
            g(Inside(loc), 0.97),
        ];
        let offsets = [
            (0, 3),
            (4, 8),
            (8, 12),
            (13, 18),
            (19, 21),
            (22, 25),
            (25, 28),
        ];
        let found = spans(&guesses, &offsets);
        assert_eq!(found.len(), 2);
        assert_eq!(
            (found[0].kind, found[0].start, found[0].end, found[0].tokens),
            (Kind::Person, 0, 12, 3)
        );
        assert!((found[0].score - 0.8).abs() < 1e-6);
        assert_eq!(
            (found[1].kind, found[1].start, found[1].end),
            (Kind::Location, 22, 28)
        );
    }

    #[test]
    fn a_stray_inside_starts_a_span_and_a_kind_change_splits_it() {
        use Label::*;
        let (per, org) = (Some(Kind::Person), Some(Kind::Organization));
        let guesses = [
            g(Inside(per), 0.9),
            g(Inside(org), 0.9),
            g(Begin(None), 0.9),
        ];
        let offsets = [(0, 1), (2, 3), (4, 5)];
        let found = spans(&guesses, &offsets);
        assert_eq!(
            found.iter().map(|f| f.kind).collect::<Vec<_>>(),
            [Kind::Person, Kind::Organization],
            "MISC spans are dropped"
        );
    }

    #[test]
    fn spans_grow_to_whole_words() {
        let t = "by Howard Hinnant, über_cool";
        // The model stopped after "Hinna".
        let s = t.find("Howard").unwrap();
        let e = t.find("nt,").unwrap();
        assert_eq!(&t[widen(t, s, e).0..widen(t, s, e).1], "Howard Hinnant");
        // A span that starts mid-word and ends inside a multi-byte word.
        let (a, b) = widen(t, t.find("ber").unwrap(), t.find("_cool").unwrap());
        assert_eq!(&t[a..b], "über_cool");
        assert_eq!(widen("x", 0, 1), (0, 1));
    }

    #[test]
    fn spans_grow_over_hyphens_and_apostrophes_in_names() {
        let t = "Mary-Jane met O'Brien at Ada's, re-run";
        let at = |w: &str| {
            let s = t.find(w).unwrap();
            let (a, b) = widen(t, s, s + w.len());
            &t[a..b]
        };
        assert_eq!(at("Mary"), "Mary-Jane");
        assert_eq!(at("Brien"), "O'Brien");
        assert_eq!(at("Ada"), "Ada", "a possessive isn't part of the name");
        assert_eq!(at("run"), "re-run");
    }

    #[test]
    fn pieces_of_one_name_are_joined_and_scored_together() {
        let span = |start, end, score, tokens| Span {
            kind: Kind::Person,
            start,
            end,
            score,
            tokens,
        };
        // "Linus Torvalds", labelled as "Lin" and "us Torval": widened, they overlap.
        let t = "Linus Torvalds and Ada";
        let joined = join(
            t,
            vec![
                span(0, 5, 0.8, 1),
                span(0, 14, 0.95, 3),
                span(19, 22, 0.9, 1),
            ],
        );
        assert_eq!(joined.len(), 2);
        assert_eq!(
            (joined[0].start, joined[0].end, joined[0].tokens),
            (0, 14, 4)
        );
        assert!((joined[0].score - (0.8 + 0.95 * 3.0) / 4.0).abs() < 1e-6);
        // Only a space or hyphen between them: one name. Anything more: two.
        let t = "Mary-Jane Watson, Ada";
        let joined = join(
            t,
            vec![
                span(0, 4, 0.99, 1),
                span(5, 16, 0.8, 2),
                span(18, 21, 0.9, 1),
            ],
        );
        assert_eq!(
            joined.iter().map(|s| (s.start, s.end)).collect::<Vec<_>>(),
            [(0, 16), (18, 21)]
        );
    }

    #[test]
    fn places_take_their_house_number_and_postcode() {
        let at = |t: &str, place: &str| {
            let s = t.find(place).unwrap();
            let (a, b) = with_address(t, s, s + place.len());
            t[a..b].to_string()
        };
        assert_eq!(
            at("Ship to 221B Baker Street, London", "Baker Street"),
            "221B Baker Street"
        );
        assert_eq!(
            at("Ship to 221B Baker Street, London NW1 6XE.", "London"),
            "London NW1 6XE"
        );
        assert_eq!(at("Mountain View, CA 94043-1351", "CA"), "CA 94043-1351");
        assert_eq!(at("1201 Genève", "Genève"), "1201 Genève");
        assert_eq!(at("met in Paris today", "Paris"), "Paris");
    }

    #[test]
    fn identifiers_are_not_names() {
        for ok in [
            "Ada",
            "Ada Lovelace",
            "Zoë",
            "Acme Corp",
            "München",
            "Ronald McDonald",
            "LeBron James",
            "Leonardo DiCaprio",
            "Mary-Jane Watson",
            "Seán O'Brien",
            "Ludwig van Beethoven",
        ] {
            assert!(looks_like_a_name(ok), "{ok}");
        }
        for no in [
            "jordan",
            "user_name",
            "fooBar",
            "A",
            "x1",
            "Ada2",
            "",
            "HttpClient",
            "DataFrame",
            "McDonaldsApi",
        ] {
            assert!(!looks_like_a_name(no), "{no}");
        }
    }

    /// What the model makes of real files. Prints every hit and the time:
    /// `ORT_DYLIB_PATH=<runtime> LUMO_NER_DIR=<model dir> LUMO_SCAN=<dir> cargo test -p lumo-llm
    /// --release scan -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn scan_reports_noise() {
        let dir = std::env::var("LUMO_NER_DIR").expect("LUMO_NER_DIR");
        let root = std::env::var("LUMO_SCAN").expect("LUMO_SCAN");
        let ner = NerRecognizer::new(
            &MlConfig {
                model: Some(dir),
                min_score: std::env::var("LUMO_MIN_SCORE")
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0.85),
                ..MlConfig::default()
            },
            Path::new("."),
        );
        ner.engine().unwrap();
        let mut files: Vec<PathBuf> = Vec::new();
        let mut stack = vec![PathBuf::from(root)];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if p
                    .extension()
                    .is_some_and(|x| matches!(x.to_str(), Some("rs" | "md" | "toml" | "js")))
                {
                    files.push(p);
                }
            }
        }
        files.sort();
        let (mut bytes, mut total) = (0, 0);
        let start = std::time::Instant::now();
        for f in &files {
            let Ok(text) = std::fs::read_to_string(f) else {
                continue;
            };
            bytes += text.len();
            let mut hits = Vec::new();
            ner.recognize(&text, &mut hits).unwrap();
            for h in &hits {
                total += 1;
                println!(
                    "{:<12} {:<28} {}",
                    h.kind,
                    &text[h.start..h.end],
                    f.display()
                );
            }
        }
        let secs = start.elapsed().as_secs_f32();
        println!(
            "{} files, {} KB, {total} hits, {secs:.1}s ({:.0} KB/s)",
            files.len(),
            bytes / 1024,
            bytes as f32 / 1024.0 / secs
        );
    }

    /// Needs the downloaded model and runtime: `ORT_DYLIB_PATH=<runtime> LUMO_NER_DIR=<model dir>
    /// cargo test -p lumo-llm -- --ignored`.
    #[test]
    #[ignore]
    fn finds_people_places_and_organisations() {
        let dir = std::env::var("LUMO_NER_DIR").expect("LUMO_NER_DIR");
        let ner = NerRecognizer::new(
            &MlConfig {
                model: Some(dir),
                entities: ML_ENTITIES.iter().map(|e| e.to_string()).collect(),
                ..MlConfig::default()
            },
            Path::new("."),
        );
        let find = |text: &str| {
            let mut hits = Vec::new();
            ner.recognize(text, &mut hits).unwrap();
            hits.iter()
                .map(|h| (h.kind, text[h.start..h.end].to_string()))
                .collect::<Vec<_>>()
        };
        let got = find("Ada Lovelace joined Acme Corp in London, then moved to Zürich.");
        assert!(got.contains(&("PERSON", "Ada Lovelace".into())), "{got:?}");
        assert!(
            got.contains(&("ORGANIZATION", "Acme Corp".into())),
            "{got:?}"
        );
        assert!(got.contains(&("LOCATION", "London".into())), "{got:?}");
        // Offsets stay right after multi-byte text.
        let got = find("Zoë Müller met Dr. José Álvarez in Zürich.");
        assert!(got.contains(&("PERSON", "José Álvarez".into())), "{got:?}");
        assert!(got.contains(&("LOCATION", "Zürich".into())), "{got:?}");
        // Names the model splits into pieces, or that have a capital inside: whole.
        for (text, name) in [
            ("Signed-off-by: Linus Torvalds <x@y.org>", "Linus Torvalds"),
            ("Søren Kierkegaard lives here.", "Søren Kierkegaard"),
            ("Thanks to Ronald McDonald for the fix.", "Ronald McDonald"),
            ("Mary-Jane Watson signed off.", "Mary-Jane Watson"),
            ("Seán O'Brien is on call.", "Seán O'Brien"),
        ] {
            let got = find(text);
            assert!(got.contains(&("PERSON", name.into())), "{text}: {got:?}");
        }
        let got = find("Ship to 221B Baker Street, London NW1 6XE.");
        assert!(
            got.contains(&("LOCATION", "221B Baker Street".into())),
            "{got:?}"
        );
        assert!(
            got.contains(&("LOCATION", "London NW1 6XE".into())),
            "{got:?}"
        );
        // Long input is cut into windows and still found at the end.
        let long = format!(
            "{} Grace Hopper wrote it.",
            "The build passed. ".repeat(400)
        );
        let got = find(&long);
        assert!(got.contains(&("PERSON", "Grace Hopper".into())), "{got:?}");
        // Code stays mostly alone.
        assert!(find("let x = compute_total(items);").is_empty());
    }
}
