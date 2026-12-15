//! Fitting a long conversation back into the model's context window, the way the Lumo web app
//! does it (`llm/compaction`). Old tool results are cleared first. If that isn't enough, the
//! model summarises the older part of the conversation, which is replaced by the summary; the
//! recent part stays word for word.

use lumo_llm::ChatMessage;

/// Compact once the conversation fills this share of the context window (percent), unless
/// [`configure`] says otherwise.
pub const AUTO_PERCENT: u64 = 85;
/// The least a trigger may be: below this, compacting would run on nearly every step.
pub const MIN_TRIGGER_TOKENS: u64 = 8_000;
/// Clearing tool results is enough if it brings the conversation under this share (percent).
pub const TARGET_PERCENT: u64 = 50;
/// Recent conversation kept word for word (at most a fifth of the window).
pub const KEEP_RECENT_TOKENS: u64 = 24_000;
/// Tool results left intact when old ones are cleared.
pub const KEEP_RECENT_TOOL_RESULTS: usize = 3;
/// The most transcript the summariser is given (at most 60% of the window).
pub const MAX_SUMMARY_INPUT_TOKENS: u64 = 90_000;
/// For models whose window the provider doesn't say.
pub const DEFAULT_WINDOW: u64 = 128_000;

/// When to compact: a number of tokens (`100k`, `100000`) or a share of the window (`70%`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    Tokens(u64),
    Percent(u64),
}

impl std::str::FromStr for Trigger {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        let bad = || {
            format!("`{s}` isn't a size: use tokens such as 100k or 100000, or a share such as 70%")
        };
        let s = s.trim().to_lowercase().replace('_', "");
        if let Some(p) = s.strip_suffix('%') {
            let p: u64 = p.trim().parse().map_err(|_| bad())?;
            return if (10..=95).contains(&p) {
                Ok(Self::Percent(p))
            } else {
                Err("a share of the window must be between 10% and 95%".into())
            };
        }
        let n = parse_tokens(&s).ok_or_else(bad)?;
        if n < MIN_TRIGGER_TOKENS {
            return Err(format!(
                "compacting below {MIN_TRIGGER_TOKENS} tokens would be constant"
            ));
        }
        Ok(Self::Tokens(n))
    }
}

/// `128000`, `128k`, `1.5m`.
pub fn parse_tokens(s: &str) -> Option<u64> {
    let s = s.trim().to_lowercase().replace('_', "");
    let (digits, unit) = match s.strip_suffix('k') {
        Some(d) => (d, 1_000.0),
        None => match s.strip_suffix('m') {
            Some(d) => (d, 1_000_000.0),
            None => (s.as_str(), 1.0),
        },
    };
    let n: f64 = digits.parse().ok()?;
    (n.is_finite() && n > 0.0).then_some((n * unit).round() as u64)
}

#[derive(Debug, Default, Clone, Copy)]
struct Overrides {
    window: Option<u64>,
    trigger: Option<Trigger>,
}

static OVERRIDES: std::sync::RwLock<Overrides> = std::sync::RwLock::new(Overrides {
    window: None,
    trigger: None,
});

/// Set once at startup (`--context-window`, `--compact-at`): what to treat as the model's
/// window, which for an external model the provider often doesn't say, and when to compact.
/// Sessions and subagents in the process all follow it.
pub fn configure(window: Option<u64>, trigger: Option<Trigger>) {
    if let Ok(mut o) = OVERRIDES.write() {
        *o = Overrides { window, trigger };
    }
}

/// Change when to compact while running (`/autocompact`); `None` goes back to the default.
/// Owl addition.
pub fn set_trigger(trigger: Option<Trigger>) {
    if let Ok(mut o) = OVERRIDES.write() {
        o.trigger = trigger;
    }
}

/// The trigger now in force, if one was set.
pub fn trigger() -> Option<Trigger> {
    OVERRIDES.read().ok().and_then(|o| o.trigger)
}

static PROVIDER_WINDOW: std::sync::OnceLock<u64> = std::sync::OnceLock::new();

/// The window from `providers.json`, used when the server doesn't report one. Kept apart from
/// [`configure`]'s settings, which are set at startup even when no flag is given. Only the first
/// one set in the process counts, which is why it isn't tested here: the global is shared.
pub fn set_window(window: u64) {
    let _ = PROVIDER_WINDOW.set(window);
}

/// The context window: `--context-window`, else the server's, else `providers.json`'s, else
/// [`DEFAULT_WINDOW`].
pub fn window(reported: Option<u64>) -> u64 {
    let o = OVERRIDES.read().map(|o| *o).unwrap_or_default();
    o.window
        .or(reported)
        .or(PROVIDER_WINDOW.get().copied())
        .unwrap_or(DEFAULT_WINDOW)
}

/// The conversation size, in tokens, at which to compact a model with this `window`.
pub fn trigger_tokens(window: u64) -> u64 {
    match trigger() {
        Some(Trigger::Tokens(n)) => n.min(window),
        Some(Trigger::Percent(p)) => window * p / 100,
        None => window * AUTO_PERCENT / 100,
    }
}

const CHARS_PER_TOKEN: u64 = 4;
const IMAGE_TOKENS: u64 = 2_000;
const MESSAGE_OVERHEAD: u64 = 4;
/// Clearing a result shorter than this reclaims nothing worth losing it for.
const MIN_CLEARABLE_TOKENS: u64 = 100;
const TRANSCRIPT_RESULT_CHARS: usize = 2_000;
const TRANSCRIPT_ARGS_CHARS: usize = 500;

pub const CLEARED: &str =
    "[Old tool result cleared to reclaim context; sessions__read with session `current` has it]";
pub const SUMMARY_PREFIX: &str = "[Conversation summary — earlier messages were condensed to fit \
     the context window. Treat the following as an accurate record of the prior conversation.]";

/// A rough token count: four characters a token, as the web app estimates.
pub fn tokens(text: &str) -> u64 {
    (text.chars().count() as u64).div_ceil(CHARS_PER_TOKEN)
}

pub fn message_tokens(m: &ChatMessage) -> u64 {
    MESSAGE_OVERHEAD
        + match m {
            ChatMessage::System { content } | ChatMessage::Tool { content, .. } => tokens(content),
            ChatMessage::User { content, images } => {
                tokens(content) + images.len() as u64 * IMAGE_TOKENS
            }
            ChatMessage::Assistant {
                content,
                tool_calls,
                images,
                ..
            } => {
                tokens(content)
                    + images.len() as u64 * IMAGE_TOKENS
                    + tool_calls
                        .iter()
                        .map(|c| tokens(&c.name) + tokens(&c.arguments))
                        .sum::<u64>()
            }
        }
}

pub fn estimate(msgs: &[ChatMessage]) -> u64 {
    msgs.iter().map(message_tokens).sum()
}

pub fn is_summary(m: &ChatMessage) -> bool {
    matches!(m, ChatMessage::User { content, .. } if content.starts_with(SUMMARY_PREFIX))
}

/// The message that stands in for the summarised part of the conversation.
pub fn summary_message(summary: &str) -> ChatMessage {
    ChatMessage::user(format!("{SUMMARY_PREFIX}\n\n{}", summary.trim()))
}

fn system_len(msgs: &[ChatMessage]) -> usize {
    msgs.iter()
        .take_while(|m| matches!(m, ChatMessage::System { .. }))
        .count()
}

/// Replace all but the newest `keep` tool results with a placeholder. Returns how many it cleared.
pub fn clear_old_tool_results(msgs: &mut [ChatMessage], keep: usize) -> usize {
    let results: Vec<usize> = msgs
        .iter()
        .enumerate()
        .filter(|(_, m)| matches!(m, ChatMessage::Tool { .. }))
        .map(|(i, _)| i)
        .collect();
    let old = results.len().saturating_sub(keep);
    let mut cleared = 0;
    for &i in &results[..old] {
        if let ChatMessage::Tool { content, .. } = &mut msgs[i]
            && content != CLEARED
            && tokens(content) >= MIN_CLEARABLE_TOKENS
        {
            *content = CLEARED.to_string();
            cleared += 1;
        }
    }
    cleared
}

/// Where the word-for-word tail starts: the latest point that keeps at least `keep` tokens and
/// two messages of recent conversation, without separating tool results from the call that
/// asked for them. `None` if nothing before it is worth summarising.
pub fn split_point(msgs: &[ChatMessage], keep: u64) -> Option<usize> {
    let start = system_len(msgs);
    // A head that is only the previous summary has nothing new to summarise.
    let first_new = start + msgs.get(start).is_some_and(is_summary) as usize;
    let mut tail = 0;
    for i in (first_new + 1..msgs.len()).rev() {
        tail += message_tokens(&msgs[i]);
        let enough = tail >= keep && msgs.len() - i >= 2;
        if enough && !matches!(msgs[i], ChatMessage::Tool { .. }) {
            return Some(i);
        }
    }
    None
}

fn clip(text: &str, max: usize) -> String {
    let n = text.chars().count();
    if n <= max {
        return text.to_string();
    }
    let kept: String = text.chars().take(max).collect();
    format!("{kept}… ({} more characters)", n - max)
}

/// The conversation as plain text for the summariser, with long tool output cut short.
pub fn transcript(msgs: &[ChatMessage]) -> String {
    let mut parts = Vec::new();
    for m in msgs {
        match m {
            ChatMessage::System { .. } => {}
            ChatMessage::User { content, .. } if is_summary(m) => parts.push(format!(
                "Summary of earlier conversation:\n{}",
                content[SUMMARY_PREFIX.len()..].trim()
            )),
            ChatMessage::User { content, images } => {
                let mut s = format!("User: {content}");
                if !images.is_empty() {
                    s.push_str(&format!(" [{} image(s) attached]", images.len()));
                }
                parts.push(s);
            }
            ChatMessage::Assistant {
                content,
                tool_calls,
                ..
            } => {
                if !content.trim().is_empty() {
                    parts.push(format!("Assistant: {content}"));
                }
                for c in tool_calls {
                    parts.push(format!(
                        "Assistant called {}: {}",
                        c.name,
                        clip(&c.arguments, TRANSCRIPT_ARGS_CHARS)
                    ));
                }
            }
            ChatMessage::Tool { content, .. } => parts.push(format!(
                "Tool result: {}",
                clip(content, TRANSCRIPT_RESULT_CHARS)
            )),
        }
    }
    parts.join("\n\n")
}

/// Cut `text` to about `max_tokens`, keeping the start and the end (60/40), as the web app does.
pub fn fit(text: &str, max_tokens: u64) -> String {
    let max = (max_tokens * CHARS_PER_TOKEN) as usize;
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max {
        return text.to_string();
    }
    let head = max * 6 / 10;
    let tail = max - head;
    let mut out: String = chars[..head].iter().collect();
    out.push_str("\n\n[... middle of conversation omitted for length ...]\n\n");
    out.extend(&chars[chars.len() - tail..]);
    out
}

/// The web app's compaction prompt, with the details a coding session needs to carry on.
pub fn prompt(transcript: &str, instructions: Option<&str>) -> String {
    let mut parts = vec![
        "You are compacting a conversation between a user and a coding agent to fit within a \
         context window. Do NOT continue the conversation, answer the user, or call any tools. \
         Produce ONLY a faithful, information-dense summary of the conversation so far."
            .to_string(),
        "Summarize the conversation using these sections, omitting any that do not apply:\n\n\
         1. Primary request and intent — what the user is ultimately trying to accomplish, and \
         their latest request, quoted if it is short.\n\
         2. Key facts and decisions — concrete details, constraints, and conclusions established.\n\
         3. Files, code, and commands — the files read or changed and how, important functions \
         and identifiers, commands run and notable results.\n\
         4. Errors and resolutions — problems hit and how they were fixed.\n\
         5. Current state — where things stand right now.\n\
         6. Pending work / next steps — anything outstanding.\n\n\
         Preserve specific values (names, numbers, IDs, paths, code, decisions) verbatim where \
         they matter. Be concise but lossless on anything required to continue the task."
            .to_string(),
    ];
    if let Some(i) = instructions.map(str::trim).filter(|i| !i.is_empty()) {
        parts.push(format!("Additional guidance: {i}"));
    }
    parts.push(format!("Conversation to summarize:\n\n{transcript}"));
    parts.push(
        "Output the summary as plain prose under the headings above. Do not add commentary \
         before or after the summary."
            .to_string(),
    );
    parts.join("\n\n")
}

/// Whether a failed request means the conversation no longer fits the model.
pub fn is_overflow(error: &str) -> bool {
    let e = error.to_lowercase();
    [
        "context_length_exceeded",
        "context length",
        "context window",
        "context too long",
        "maximum context",
        "prompt is too long",
        "too many tokens",
    ]
    .iter()
    .any(|p| e.contains(p))
}

#[cfg(test)]
mod tests {
    #[test]
    fn triggers_parse_as_tokens_or_shares() {
        assert_eq!("100k".parse(), Ok(Trigger::Tokens(100_000)));
        assert_eq!("100_000".parse(), Ok(Trigger::Tokens(100_000)));
        assert_eq!("1.5m".parse(), Ok(Trigger::Tokens(1_500_000)));
        assert_eq!("70%".parse(), Ok(Trigger::Percent(70)));
        for bad in ["", "abc", "5%", "99%", "2k", "-3k", "0"] {
            assert!(bad.parse::<Trigger>().is_err(), "{bad:?}");
        }
        assert_eq!(parse_tokens("32K"), Some(32_000));
    }

    use super::*;
    use lumo_llm::ToolCall;

    fn call(id: &str) -> ChatMessage {
        ChatMessage::Assistant {
            images: vec![],
            content: String::new(),
            tool_calls: vec![ToolCall {
                id: id.into(),
                name: "fs__read".into(),
                arguments: r#"{"path":"src/main.rs"}"#.into(),
            }],
            reasoning: None,
        }
    }

    fn result(id: &str, chars: usize) -> ChatMessage {
        ChatMessage::Tool {
            tool_call_id: id.into(),
            content: "x".repeat(chars),
        }
    }

    fn conversation() -> Vec<ChatMessage> {
        let mut m = vec![
            ChatMessage::System {
                content: "system".into(),
            },
            ChatMessage::user("fix the bug"),
        ];
        for i in 0..6 {
            m.push(call(&format!("c{i}")));
            m.push(result(&format!("c{i}"), 4_000));
        }
        m.push(ChatMessage::Assistant {
            images: vec![],
            content: "Fixed it.".into(),
            tool_calls: vec![],
            reasoning: None,
        });
        m
    }

    #[test]
    fn estimates_text_and_images() {
        assert_eq!(tokens(""), 0);
        assert_eq!(tokens("abcd"), 1);
        assert_eq!(tokens("abcde"), 2);
        let img = ChatMessage::User {
            content: "abcd".into(),
            images: vec![lumo_llm::Image {
                id: None,
                media_type: "image/png".into(),
                data: String::new(),
            }],
        };
        assert_eq!(message_tokens(&img), 4 + 1 + 2_000);
    }

    #[test]
    fn clears_all_but_the_newest_results() {
        let mut m = conversation();
        assert_eq!(clear_old_tool_results(&mut m, 3), 3);
        let contents: Vec<&str> = m
            .iter()
            .filter_map(|m| match m {
                ChatMessage::Tool { content, .. } => Some(content.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(&contents[..3], [CLEARED; 3]);
        assert!(contents[3..].iter().all(|c| c.len() == 4_000));
        assert_eq!(clear_old_tool_results(&mut m, 3), 0, "already cleared");
    }

    #[test]
    fn split_keeps_calls_with_their_results() {
        let m = conversation();
        let cut = split_point(&m, 2_500).unwrap();
        assert!(!matches!(m[cut], ChatMessage::Tool { .. }));
        assert!(estimate(&m[cut..]) >= 2_500);
        assert!(cut > 1, "the head has something to summarise");
        assert_eq!(split_point(&m, 1_000_000), None);
        assert_eq!(split_point(&m[..2], 0), None, "too short");
        let mut again = vec![m[0].clone(), summary_message("earlier")];
        again.extend(m[cut..].iter().cloned());
        let c2 = split_point(&again, 0).unwrap();
        assert!(c2 > 2, "a lone summary isn't worth re-summarising");
    }

    #[test]
    fn transcript_and_prompt() {
        let mut m = conversation();
        m.insert(1, summary_message("We set up the repo."));
        let t = transcript(&m);
        assert!(t.starts_with("Summary of earlier conversation:\nWe set up the repo."));
        assert!(t.contains("User: fix the bug"));
        assert!(t.contains(r#"Assistant called fs__read: {"path":"src/main.rs"}"#));
        assert!(t.contains("… (2000 more characters)"));
        assert!(!t.contains("system"));
        let p = prompt(&t, Some(" keep the test names "));
        assert!(p.contains("Additional guidance: keep the test names\n"));
        assert!(p.ends_with("Do not add commentary before or after the summary."));
        assert!(!prompt(&t, Some("  ")).contains("Additional guidance"));
    }

    #[test]
    fn fit_keeps_both_ends() {
        let text = format!("{}{}", "a".repeat(1_000), "b".repeat(1_000));
        let f = fit(&text, 100);
        assert!(f.starts_with(&"a".repeat(240)));
        assert!(f.ends_with(&"b".repeat(160)));
        assert!(f.contains("middle of conversation omitted"));
        assert_eq!(fit("short", 100), "short");
    }

    #[test]
    fn recognises_overflow_errors() {
        assert!(is_overflow("HTTP 400: context too long"));
        assert!(is_overflow(
            "This model's maximum context length is 8192 tokens"
        ));
        assert!(!is_overflow("HTTP 500: internal error"));
    }
}
