//! Look back over recent sessions for wasted effort: commands that keep failing, edits that
//! don't apply, the same call made again and again, calls the user denied, and the commands the
//! agent rediscovers every session. `lumo insights` prints the report; with `--apply` an agent
//! turns it into memory notes so the next sessions don't repeat it.

use std::collections::{BTreeMap, BTreeSet};

use lumo_trace::Entry;
use serde::Serialize;
use serde_json::Value;

const REPEAT_THRESHOLD: usize = 3;
const APPLY_OPENING: &str = "Below is an analysis of recent Owl sessions";
const SLOW_MS: u64 = 60_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Signal {
    FailingCommand,
    FailedEdit,
    Repeated,
    Denied,
    Interrupted,
    Slow,
    Rediscovered,
}

impl Signal {
    pub fn advice(self) -> &'static str {
        match self {
            Signal::FailingCommand => {
                "a command that keeps failing: record the right invocation, or the setup it needs"
            }
            Signal::FailedEdit => {
                "edits that didn't apply: the agent edited from stale or guessed contents; read first"
            }
            Signal::Repeated => "the same call made again and again in one session",
            Signal::Denied => "calls you denied: say what to do instead in memory or AGENTS.md",
            Signal::Interrupted => "turns you interrupted: often the agent went the wrong way",
            Signal::Slow => "slow tool calls: record a faster, narrower command if there is one",
            Signal::Rediscovered => {
                "commands run in many sessions: worth remembering so they aren't rediscovered"
            }
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Finding {
    pub signal: Signal,
    /// The tool and its title (usually the command or path).
    pub subject: String,
    pub count: usize,
    pub sessions: usize,
    /// A short excerpt of the error or of what the user asked, when there is one.
    pub example: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Report {
    pub sessions: usize,
    pub turns: usize,
    pub tool_calls: usize,
    pub tool_errors: usize,
    pub findings: Vec<Finding>,
}

#[derive(Default)]
struct Acc {
    count: usize,
    sessions: BTreeSet<usize>,
    example: String,
}

type Found = BTreeMap<(Signal, String), Acc>;

fn note(acc: &mut Found, sig: Signal, subject: String, session: usize, example: &str) {
    let a = acc.entry((sig, subject)).or_default();
    a.count += 1;
    a.sessions.insert(session);
    if a.example.is_empty() {
        a.example = excerpt(example);
    }
}

/// Analyse the entries (per session) recorded at or after `since_ms`.
pub fn analyse(sessions: &[Vec<Entry>], since_ms: u64) -> Report {
    let mut r = Report::default();
    let mut acc = Found::new();
    let mut ok_commands: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();

    for (s, entries) in sessions.iter().enumerate() {
        let recent: Vec<&Entry> = entries.iter().filter(|e| e.ts >= since_ms).collect();
        let first_user = recent.iter().find(|e| e.kind == "user");
        let Some(first_user) = first_user else {
            continue;
        };
        if first_user.body["text"]
            .as_str()
            .is_some_and(|t| t.starts_with(APPLY_OPENING))
        {
            continue;
        }
        r.sessions += 1;
        let mut calls: BTreeMap<String, (String, String)> = BTreeMap::new();
        let mut per_session: BTreeMap<String, usize> = BTreeMap::new();
        let mut last_user = String::new();
        for e in recent {
            let b = &e.body;
            let str_of = |k: &str| b.get(k).and_then(Value::as_str).unwrap_or("").to_string();
            match e.kind.as_str() {
                "user" => {
                    r.turns += 1;
                    last_user = str_of("text");
                }
                "assistant" => {
                    for c in b
                        .get("tool_calls")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                    {
                        let id = c.get("id").and_then(Value::as_str).unwrap_or("");
                        let name = c.get("name").and_then(Value::as_str).unwrap_or("");
                        let args = c.get("arguments").and_then(Value::as_str).unwrap_or("");
                        calls.insert(id.into(), (name.into(), args.into()));
                    }
                }
                "tool_result" => {
                    r.tool_calls += 1;
                    let name = str_of("name");
                    let subject = format!("{name} {}", str_of("title")).trim().to_string();
                    let failed = b.get("is_error").and_then(Value::as_bool) == Some(true);
                    let content = str_of("content");
                    *per_session.entry(subject.clone()).or_default() += 1;
                    if failed {
                        r.tool_errors += 1;
                        let sig = if name.ends_with("fs_edit") {
                            Signal::FailedEdit
                        } else {
                            Signal::FailingCommand
                        };
                        let excerpt_of = content.strip_prefix("Error: ").unwrap_or(&content);
                        let subject = if sig == Signal::FailedEdit {
                            format!("{name} {}", first_line(excerpt_of))
                        } else {
                            subject.clone()
                        };
                        let example = if sig == Signal::FailedEdit {
                            ""
                        } else {
                            excerpt_of
                        };
                        if !content.contains("denied") {
                            note(&mut acc, sig, subject, s, example);
                        }
                    } else if name == "bash__run" {
                        ok_commands.entry(subject.clone()).or_default().insert(s);
                    }
                    if b.get("duration_ms").and_then(Value::as_u64).unwrap_or(0) >= SLOW_MS {
                        note(&mut acc, Signal::Slow, subject, s, "");
                    }
                }
                "approval" if str_of("decision") == "denied" && str_of("by") == "user" => {
                    let call = calls.get(&str_of("call_id"));
                    let subject = call.map_or_else(
                        || "a tool call".to_string(),
                        |(n, a)| format!("{n} {}", excerpt(a)),
                    );
                    note(&mut acc, Signal::Denied, subject, s, &last_user);
                }
                "interrupted" => note(&mut acc, Signal::Interrupted, "turn".into(), s, &last_user),
                _ => {}
            }
        }
        for (subject, n) in per_session {
            if n >= REPEAT_THRESHOLD {
                let a = acc.entry((Signal::Repeated, subject)).or_default();
                a.count += n;
                a.sessions.insert(s);
            }
        }
    }
    for (subject, in_sessions) in ok_commands {
        if in_sessions.len() >= 2 {
            acc.insert(
                (Signal::Rediscovered, subject),
                Acc {
                    count: in_sessions.len(),
                    sessions: in_sessions,
                    example: String::new(),
                },
            );
        }
    }

    r.findings = acc
        .into_iter()
        .map(|((signal, subject), a)| Finding {
            signal,
            subject,
            count: a.count,
            sessions: a.sessions.len(),
            example: a.example,
        })
        .collect();
    r.findings
        .sort_by(|a, b| a.signal.cmp(&b.signal).then(b.count.cmp(&a.count)));
    r
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 { word.to_string() } else { format!("{word}s") }
}

/// The report as Markdown, for people and for the agent that applies it.
pub fn markdown(r: &Report, since: &str) -> String {
    let mut s = format!(
        "# Owl insights, last {since}\n\n{} {} · {} {} · {} {} · {} failed\n",
        r.sessions,
        plural(r.sessions, "session"),
        r.turns,
        plural(r.turns, "prompt"),
        r.tool_calls,
        plural(r.tool_calls, "tool call"),
        r.tool_errors
    );
    if r.findings.is_empty() {
        s.push_str("\nNothing stood out.\n");
        return s;
    }
    let mut current = None;
    for f in &r.findings {
        if current != Some(f.signal) {
            current = Some(f.signal);
            s.push_str(&format!("\n## {}\n\n", f.signal.advice()));
        }
        let across = if f.sessions > 1 {
            format!(" in {} sessions", f.sessions)
        } else {
            String::new()
        };
        if f.signal == Signal::Interrupted {
            // The subject is only a label; what matters is what you had asked for.
            s.push_str(&format!("- turn interrupted ×{}{across}", f.count));
            if !f.example.is_empty() {
                s.push_str(&format!(", while you were asking: \"{}\"", f.example));
            }
            s.push('\n');
            continue;
        }
        s.push_str(&format!("- `{}` ×{}{across}", f.subject, f.count));
        if !f.example.is_empty() {
            s.push_str(&format!(": {}", f.example));
        }
        s.push('\n');
    }
    s
}

/// What the agent is asked to do with a report under `--apply`.
pub fn apply_prompt(report_md: &str) -> String {
    format!(
        "{APPLY_OPENING} in this project. Turn it into memory so future sessions avoid the same \
         wasted effort.\n\n\
         - Read the relevant files first (the build files, AGENTS.md, .lumo/memory.md) so you \
           record facts, not guesses.\n\
         - For each durable lesson, call memory__remember once with a short, specific note: the \
           correct command and its flags, a file to read before editing another, a thing the user \
           doesn't want done.\n\
         - Skip one-off problems and anything already in memory. Don't edit any other files.\n\
         - Finish with a short list of what you remembered.\n\n{report_md}"
    )
}

/// Parse `90m`, `24h`, `7d` (or a plain number of hours) into milliseconds.
pub fn parse_since(s: &str) -> Option<u64> {
    let s = s.trim();
    let (n, unit) = match s.char_indices().find(|(_, c)| !c.is_ascii_digit()) {
        Some((i, _)) => (&s[..i], &s[i..]),
        None => (s, "h"),
    };
    let n: u64 = n.parse().ok()?;
    let ms = match unit {
        "m" | "min" => 60_000,
        "h" => 3_600_000,
        "d" => 86_400_000,
        "w" => 7 * 86_400_000,
        _ => return None,
    };
    Some(n * ms)
}

fn first_line(s: &str) -> String {
    excerpt(s.lines().next().unwrap_or(""))
}

fn excerpt(s: &str) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() > 100 {
        format!("{}…", s.chars().take(99).collect::<String>())
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn e(ts: u64, kind: &str, body: Value) -> Entry {
        Entry {
            seq: 0,
            ts,
            prev: String::new(),
            kind: kind.into(),
            body,
            hash: String::new(),
        }
    }

    fn result(name: &str, title: &str, err: Option<&str>) -> Entry {
        e(
            100,
            "tool_result",
            json!({
                "call_id": "c", "name": name, "title": title,
                "is_error": err.is_some(),
                "content": err.map_or("ok".into(), |m| format!("Error: {m}")),
                "duration_ms": 10,
            }),
        )
    }

    #[test]
    fn finds_failures_repeats_denials_and_rediscovery() {
        let user = |t: &str| e(100, "user", json!({ "text": t }));
        let s1 = vec![
            e(1, "user", json!({"text": "too old, ignored"})),
            user("fix the build"),
            result(
                "bash__run",
                "npm test",
                Some("Exit code: 1\nmissing script"),
            ),
            result(
                "bash__run",
                "npm test",
                Some("Exit code: 1\nmissing script"),
            ),
            result(
                "filesystem__fs_edit",
                "src/a.ts",
                Some("old_string not found in src/a.ts"),
            ),
            result("filesystem__fs_read", "src/a.ts", None),
            result("filesystem__fs_read", "src/a.ts", None),
            result("filesystem__fs_read", "src/a.ts", None),
            result("bash__run", "pnpm test", None),
            e(
                100,
                "assistant",
                json!({"tool_calls": [{"id": "d1", "name": "bash__run", "arguments": "{\"command\":\"rm -rf dist\"}"}]}),
            ),
            e(
                100,
                "approval",
                json!({"call_id": "d1", "decision": "denied", "by": "user"}),
            ),
        ];
        let s2 = vec![
            user("add a feature"),
            result("bash__run", "pnpm test", None),
            e(100, "interrupted", json!({})),
        ];
        let applied = vec![user(&apply_prompt("# report"))];
        let r = analyse(&[s1, s2, applied], 50);
        assert_eq!(
            (r.sessions, r.turns, r.tool_calls, r.tool_errors),
            (2, 2, 8, 3)
        );
        let got: Vec<(Signal, &str, usize)> = r
            .findings
            .iter()
            .map(|f| (f.signal, f.subject.as_str(), f.count))
            .collect();
        assert_eq!(
            got,
            [
                (Signal::FailingCommand, "bash__run npm test", 2),
                (
                    Signal::FailedEdit,
                    "filesystem__fs_edit old_string not found in src/a.ts",
                    1
                ),
                (Signal::Repeated, "filesystem__fs_read src/a.ts", 3),
                (Signal::Denied, "bash__run {\"command\":\"rm -rf dist\"}", 1),
                (Signal::Interrupted, "turn", 1),
                (Signal::Rediscovered, "bash__run pnpm test", 2),
            ]
        );
        assert_eq!(r.findings[0].example, "Exit code: 1 missing script");
        assert_eq!(r.findings[3].example, "fix the build");
        let md = markdown(&r, "24h");
        assert!(md.contains("- `bash__run pnpm test` ×2 in 2 sessions"));
    }

    #[test]
    fn since() {
        assert_eq!(parse_since("24h"), Some(86_400_000));
        assert_eq!(parse_since("7d"), Some(604_800_000));
        assert_eq!(parse_since("90m"), Some(5_400_000));
        assert_eq!(parse_since("12"), Some(43_200_000));
        assert_eq!(parse_since("soon"), None);
    }
}
