//! Letting the model see one masked value, once, when it says why (Owl addition).
//!
//! The tool's result holds only a marker. [`Grants::fill`] puts the value in its place in the
//! one outgoing request that answers the tool call, so the value is never in the session's
//! history or on disk. Every request is written to a log, without the value.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::ChatMessage;

/// The tool a model calls to see a value.
pub const REVEAL_TOOL: &str = "privacy__reveal";

/// Kinds that are never shown, whatever the settings say: keys and passwords, and the words the
/// user listed to be always hidden.
const NEVER: &[&str] = &["SECRET", "DENYLIST"];

/// How long an unused grant is good for.
const TTL: Duration = Duration::from_secs(600);

struct Grant {
    marker: String,
    value: String,
    at: Instant,
}

/// What a request for a value came to, as it's logged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Outcome {
    Issued,
    RejectedPlaceholder,
    RejectedReason,
    RefusedKind,
    UnknownPlaceholder,
}

impl Outcome {
    fn name(self) -> &'static str {
        match self {
            Self::Issued => "issued",
            Self::RejectedPlaceholder => "rejected_placeholder",
            Self::RejectedReason => "rejected_reason",
            Self::RefusedKind => "refused_kind",
            Self::UnknownPlaceholder => "unknown_placeholder",
        }
    }

    /// What the model is told when it's turned down.
    pub(super) fn refusal(self) -> &'static str {
        match self {
            Self::Issued => "",
            Self::RejectedPlaceholder => {
                "Not a placeholder. Give its name without the angle brackets, like EMAIL_ADDRESS_1."
            }
            Self::RejectedReason => {
                "Say why you need to see it, in a few words (at least two words, 12 characters)."
            }
            Self::RefusedKind => {
                "This kind of value is never shown. Pass the placeholder to a tool instead: tools \
                 get the real value."
            }
            Self::UnknownPlaceholder => "No value has that placeholder in this session.",
        }
    }
}

/// `EMAIL_ADDRESS_1` or `<EMAIL_ADDRESS_1>` as its kind and number.
pub(super) fn parse(placeholder: &str) -> Option<(&str, u64)> {
    let inner = placeholder.trim();
    let inner = inner
        .strip_prefix('<')
        .and_then(|s| s.strip_suffix('>'))
        .unwrap_or(inner);
    let (kind, n) = inner.rsplit_once('_')?;
    let named = !kind.is_empty() && kind.chars().all(|c| c.is_ascii_uppercase() || c == '_');
    named.then_some((kind, n.parse().ok()?))
}

pub(super) fn reason_ok(reason: &str) -> bool {
    reason.split_whitespace().count() >= 2 && reason.trim().chars().count() >= 12
}

/// The reveals granted and not yet used, the kinds that may be asked for, and the log.
pub(super) struct Grants {
    open: Mutex<Vec<Grant>>,
    /// Empty means every kind not denied.
    allow: Vec<String>,
    deny: Vec<String>,
    log: Option<PathBuf>,
}

impl Grants {
    pub(super) fn new(allow: &[String], deny: &[String], log: Option<PathBuf>) -> Self {
        Self {
            open: Mutex::default(),
            allow: allow.to_vec(),
            deny: deny.to_vec(),
            log,
        }
    }

    pub(super) fn may_show(&self, kind: &str) -> bool {
        let listed = |l: &[String]| l.iter().any(|k| k.eq_ignore_ascii_case(kind));
        !NEVER.contains(&kind)
            && !listed(&self.deny)
            && (self.allow.is_empty() || listed(&self.allow))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Grant>> {
        self.open.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The marker to stand for `value` in the tool's result.
    pub(super) fn grant(&self, value: String) -> String {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let marker = format!("[reveal {}]", &id[..12]);
        let mut open = self.lock();
        open.retain(|g| g.at.elapsed() < TTL);
        open.push(Grant {
            marker: marker.clone(),
            value,
            at: Instant::now(),
        });
        marker
    }

    /// Put granted values into the messages that follow the model's last turn: the results of
    /// the calls it just made. Requests with no turn of its own (a side question, a reviewer)
    /// get none. Returns the markers filled, to [`spend`](Self::spend) once a reply came.
    pub(super) fn fill(&self, messages: &mut [ChatMessage]) -> Vec<String> {
        let mut filled = Vec::new();
        let Some(last) = messages
            .iter()
            .rposition(|m| matches!(m, ChatMessage::Assistant { .. }))
        else {
            return filled;
        };
        let mut open = self.lock();
        open.retain(|g| g.at.elapsed() < TTL);
        for m in &mut messages[last + 1..] {
            let (ChatMessage::Tool { content, .. } | ChatMessage::User { content, .. }) = m else {
                continue;
            };
            for g in open.iter() {
                if content.contains(&g.marker) {
                    *content = content.replace(&g.marker, &g.value);
                    filled.push(g.marker.clone());
                }
            }
        }
        filled
    }

    pub(super) fn spend(&self, markers: &[String]) {
        self.lock().retain(|g| !markers.contains(&g.marker));
    }

    /// Append one line. `what` is the placeholder's kind and number, absent when it wasn't one
    /// (what was passed then could be the value itself); `reason` must already be masked. False
    /// when a log is set and couldn't be written.
    pub(super) fn record(&self, what: Option<(&str, u64)>, reason: &str, outcome: Outcome) -> bool {
        let Some(path) = &self.log else {
            return true;
        };
        let line = serde_json::json!({
            "t": SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()),
            "kind": what.map(|w| w.0),
            "n": what.map(|w| w.1),
            "reason": reason,
            "outcome": outcome.name(),
        });
        append(path, &format!("{line}\n")).is_ok()
    }
}

/// Add `line` to a file only its owner can read.
fn append(path: &Path, line: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(line.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grants(log: Option<PathBuf>) -> Grants {
        Grants::new(&[], &[], log)
    }

    /// An assistant turn, then the result of its call holding `marker`.
    fn turn(marker: &str) -> Vec<ChatMessage> {
        vec![
            ChatMessage::User {
                content: "hi".into(),
                images: vec![],
            },
            ChatMessage::Assistant {
                content: String::new(),
                tool_calls: vec![],
                reasoning: None,
                images: vec![],
            },
            ChatMessage::Tool {
                tool_call_id: "c1".into(),
                content: format!("value: {marker}"),
            },
        ]
    }

    fn tool_text(messages: &[ChatMessage]) -> &str {
        match messages.last() {
            Some(ChatMessage::Tool { content, .. }) => content,
            _ => panic!("no tool result"),
        }
    }

    #[test]
    fn a_granted_value_is_filled_into_the_answering_request_once() {
        let g = grants(None);
        let marker = g.grant("the-value".into());
        let mut messages = turn(&marker);
        let filled = g.fill(&mut messages);
        assert_eq!(tool_text(&messages), "value: the-value");
        assert_eq!(filled, vec![marker.clone()]);
        // The reply came: the grant is spent.
        g.spend(&filled);
        let mut again = turn(&marker);
        assert!(g.fill(&mut again).is_empty());
        assert_eq!(tool_text(&again), format!("value: {marker}"));
    }

    #[test]
    fn a_grant_is_not_filled_before_the_model_has_a_turn() {
        let g = grants(None);
        let marker = g.grant("the-value".into());
        let mut messages = vec![ChatMessage::Tool {
            tool_call_id: "c1".into(),
            content: marker.clone(),
        }];
        assert!(g.fill(&mut messages).is_empty());
        assert_eq!(tool_text(&messages), marker);
    }

    #[test]
    fn a_marker_the_model_made_up_or_echoed_is_not_filled() {
        let g = grants(None);
        let real = g.grant("the-value".into());
        // A marker that was never granted.
        let mut guessed = turn("[reveal 0123456789ab]");
        assert!(g.fill(&mut guessed).is_empty());
        assert_eq!(tool_text(&guessed), "value: [reveal 0123456789ab]");
        // A real marker in the model's own words is not its result: only what follows its last
        // turn is filled.
        let mut echoed = vec![
            ChatMessage::Tool {
                tool_call_id: "c1".into(),
                content: real.clone(),
            },
            ChatMessage::Assistant {
                content: format!("it said {real}"),
                tool_calls: vec![],
                reasoning: None,
                images: vec![],
            },
        ];
        assert!(g.fill(&mut echoed).is_empty());
        assert!(
            matches!(&echoed[1], ChatMessage::Assistant { content, .. } if content.contains(&real))
        );
        assert_eq!(tool_text(&echoed[..1]), real);
    }

    #[test]
    fn an_unused_grant_expires() {
        let g = grants(None);
        let marker = g.grant("the-value".into());
        let old = Instant::now()
            .checked_sub(TTL + Duration::from_secs(1))
            .expect("the clock has run long enough");
        g.lock()[0].at = old;
        let mut messages = turn(&marker);
        assert!(g.fill(&mut messages).is_empty());
        assert_eq!(tool_text(&messages), format!("value: {marker}"));
        assert!(g.lock().is_empty(), "the expired grant is dropped");
    }

    #[test]
    fn keys_and_deny_words_are_never_shown_whatever_the_settings_say() {
        let allow_all = Grants::new(&["SECRET".into(), "DENYLIST".into()], &[], None);
        assert!(!allow_all.may_show("SECRET"));
        assert!(!allow_all.may_show("DENYLIST"));
        let g = grants(None);
        assert!(g.may_show("EMAIL_ADDRESS"));
        let denied = Grants::new(&[], &["EMAIL_ADDRESS".into()], None);
        assert!(!denied.may_show("email_address"));
        let only = Grants::new(&["PERSON".into()], &[], None);
        assert!(only.may_show("PERSON"));
        assert!(!only.may_show("EMAIL_ADDRESS"));
    }

    #[test]
    fn placeholders_and_reasons_are_checked() {
        let name = ["EMAIL_ADDRESS", "_3"].concat();
        assert_eq!(parse(&name), Some(("EMAIL_ADDRESS", 3)));
        assert_eq!(parse(&format!("<{name}>")), Some(("EMAIL_ADDRESS", 3)));
        assert_eq!(parse("<EMAIL_ADDRESS_1>"), Some(("EMAIL_ADDRESS", 1)));
        assert_eq!(parse("lowercase_1"), None);
        assert!(reason_ok("to check the address format"));
        assert!(!reason_ok("because"));
        assert!(!reason_ok("a b"));
    }

    #[test]
    fn a_request_is_logged_without_the_value_in_a_private_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("audit.jsonl");
        let g = grants(Some(path.clone()));
        assert!(g.record(
            Some(("EMAIL_ADDRESS", 1)),
            "checking the format",
            Outcome::Issued
        ));
        assert!(g.record(None, "a second request", Outcome::RejectedPlaceholder));
        let log = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<serde_json::Value> = log
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["outcome"], "issued");
        assert_eq!(lines[0]["kind"], "EMAIL_ADDRESS");
        assert_eq!(lines[1]["outcome"], "rejected_placeholder");
        assert!(lines[1]["kind"].is_null());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn a_log_that_cannot_be_written_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a-file");
        std::fs::write(&file, "x").unwrap();
        // The log's folder would have to be inside a file.
        let g = grants(Some(file.join("audit.jsonl")));
        assert!(!g.record(Some(("EMAIL_ADDRESS", 1)), "checking it", Outcome::Issued));
        // No log set is not a failure.
        assert!(grants(None).record(None, "x", Outcome::Issued));
    }
}
