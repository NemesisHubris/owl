//! What finds personal data in text: recognizers, and the detector that combines them.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, LazyLock, Mutex};

use regex::{Regex, RegexBuilder};
use sha2::{Digest, Sha256};

use super::{ENTITIES, PrivacyConfig};

/// A span of text to mask, and what kind of data it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub start: usize,
    pub end: usize,
    pub kind: &'static str,
}

/// Finds one family of personal data. Spans are byte offsets into `text`.
///
/// Recognizers run in order, and when hits overlap the earlier recognizer's hit wins, so put
/// the precise ones (checksummed patterns) before the fuzzy ones (models).
pub trait Recognizer: Send + Sync {
    /// Add every hit in `text` to `hits`. An error stops the request: masking that can't be
    /// done must not be skipped quietly.
    fn recognize(&self, text: &str, hits: &mut Vec<Hit>) -> Result<(), String>;
}

macro_rules! re {
    ($p:expr) => {
        LazyLock::new(|| Regex::new($p).expect("valid pattern"))
    };
}

static EMAIL: LazyLock<Regex> =
    re!(r"\b[A-Za-z0-9._%+\-]+@[A-Za-z0-9\-]+(?:\.[A-Za-z0-9\-]+)*\.[A-Za-z]{2,}\b");
static PHONE_INTL: LazyLock<Regex> = re!(r"\+\d{1,3}(?:[ .\-]?\(?\d{1,4}\)?){2,5}");
static PHONE_US: LazyLock<Regex> = re!(r"(?:\(\d{3}\)|\b\d{3})[ .\-]\d{3}[ .\-]\d{4}\b");
/// A national number with its trunk 0 and separators: `020 7946 0958`, `079 123 45 67`,
/// `01 23 45 67 89`. The digits are counted after matching.
static PHONE_NATIONAL: LazyLock<Regex> = re!(r"\b0\d{1,4}(?:[ .\-]\d{2,6}){1,4}\b");
/// A seven-digit local number, `NXX-XXXX`: no area code, so alone it is any code or id. See
/// `local_phone_ok` for when it counts.
static PHONE_LOCAL: LazyLock<Regex> = re!(r"\b[2-9]\d{2}[ .\-]\d{4}\b");
/// A nine-digit or ten-digit number is only a social security or phone number when the text
/// around it says so: codes, part numbers and test data share those shapes (see `around`).
static SSN_CONTEXT: LazyLock<Regex> =
    re!(r"(?i)(?:^|[^a-z])(?:ssns?|social[ _.\-]?security|tax[ _.\-]?id|itin|tin)(?:[^a-z]|$)");
static PHONE_CONTEXT: LazyLock<Regex> = re!(concat!(
    r"(?i)(?:^|[^a-z])(?:(?:cell|tele)?phones?(?:number)?|tel|mobile|cell|fax|call(?:ed|s)?",
    r"|contact|reach|sms|whatsapp|signal|numbers?|dial|available|at|is",
    r"|t[eé]l[eé]?(?:phone|fono|efon)?|portable|handy|num[eé]ro|n[uú]mero)(?:[^a-z]|$)",
    r"|(?:^|[^a-z])ph ?:",
));
static CARD: LazyLock<Regex> = re!(r"\b(?:\d[ \-]?){12,18}\d\b");
static SSN: LazyLock<Regex> = re!(r"\b(\d{3})-(\d{2})-(\d{4})\b");
static IBAN: LazyLock<Regex> = re!(r"\b[A-Z]{2}\d{2}(?: ?[A-Z0-9]{4}){2,7}(?: ?[A-Z0-9]{1,3})?\b");
static IPV4: LazyLock<Regex> = re!(r"\b(?:\d{1,3}\.){3}\d{1,3}\b");
/// Candidates only: what parses as an address is kept (see `ipv6_ok`).
static IPV6: LazyLock<Regex> = re!(r"[0-9A-Fa-f]{0,4}(?::[0-9A-Fa-f]{0,4}){2,7}");
/// A date written after a word that says it is a birth date (Owl addition). Only the date is masked.
static BIRTH_DATE: LazyLock<Regex> = LazyLock::new(|| {
    const MONTH: &str = r"(?:Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Sept|Oct|Nov|Dec)[a-z]*\.?";
    let date = format!(
        r"\d{{4}}-\d{{1,2}}-\d{{1,2}}|\d{{1,2}}[/.\-]\d{{1,2}}[/.\-]\d{{2,4}}|(?:\d{{1,2}}(?:st|nd|rd|th)? )?{MONTH} (?:\d{{1,2}}(?:st|nd|rd|th)?,? )?\d{{4}}|\d{{1,2}}(?:st|nd|rd|th)? (?:of )?{MONTH},? \d{{4}}"
    );
    RegexBuilder::new(&format!(
        r"\b(?:born(?: on)?|date of birth|birth ?date|birthday|d\.?o\.?b\.?|geboren(?: am)?|nacido(?: el)?|n[ée]e? le)\b[\s:=\-]{{0,4}}(?P<v>{date})"
    ))
    .case_insensitive(true)
    .build()
    .expect("valid pattern")
});
/// A house number and street (`221 Baker Street`, `Hauptstraße 12`). Names must be capitalised.
static STREET: LazyLock<Regex> = re!(concat!(
    r"\b\d{1,5}[A-Za-z]?,? (?:[A-Z][a-z]+ ){1,3}(?:Street|St|Avenue|Ave|Road|Rd|Lane|Ln|Drive|Boulevard|Blvd|Court|Terrace|Square)\b\.?",
    r"|\b[A-ZÄÖÜ][a-zäöüß]+(?:straße|strasse|gasse|allee|platz|straat|laan) \d{1,4}[a-z]?\b",
));
/// The account name in a home folder (`/home/ada/…`, `C:\Users\Ada\…`): the name is masked.
static OS_USER: LazyLock<Regex> =
    re!(r#"(?:/home/|/Users/|(?i:[A-Z]:\\Users\\))(?P<v>[A-Za-z0-9][A-Za-z0-9._\-]{1,31})"#);
/// Accounts that name nobody.
const SHARED_ACCOUNTS: &[&str] = &[
    "runner", "root", "user", "users", "ubuntu", "vscode", "node", "shared", "public", "default",
    "guest", "admin", "nobody", "builder", "build", "ci", "git", "app", "www-data", "player",
    "name", "username", "you", "me", "example", "foo", "bar",
];
static SECRET: LazyLock<Regex> = re!(concat!(
    r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z ]*PRIVATE KEY-----",
    r"|\bAKIA[0-9A-Z]{16}\b",
    r"|\bgh[pousr]_[A-Za-z0-9]{36,}",
    r"|\bgithub_pat_[A-Za-z0-9_]{22,}",
    r"|\bgl(?:pat|dt|rt|ptt|cbt|ft|imt|oas|soat)-[A-Za-z0-9_\-]{20,}",
    r"|\b[rs]k_(?:live|test)_[A-Za-z0-9]{16,}",
    r"|\bAIza[0-9A-Za-z_\-]{35}",
    r"|\bhf_[A-Za-z0-9]{30,}",
    r"|\bnpm_[A-Za-z0-9]{36}\b",
    r"|\bxox[abprs]-[A-Za-z0-9\-]{10,}",
    r"|\bsk-[A-Za-z0-9_\-]{20,}",
    r"|\bxai-[A-Za-z0-9]{40,}",
    r"|\bgsk_[A-Za-z0-9]{40,}",
    r"|\bpplx-[A-Za-z0-9]{40,}",
    r"|\br8_[A-Za-z0-9]{30,}",
    r"|\bfw_[A-Za-z0-9]{20,}",
    r"|\bdapi[0-9a-f]{32}\b",
    r"|\bSG\.[A-Za-z0-9_\-]{22}\.[A-Za-z0-9_\-]{43}",
    r"|\bdop_v1_[a-f0-9]{64}",
    r"|\bshp(?:at|ca|pa|ss)_[a-f0-9]{32}",
    r"|\beyJ[A-Za-z0-9_\-]{8,}\.eyJ[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}",
));

/// Values whose key says they're secret, in the group `v`: `password = "…"` and
/// `"api_key": "…"` (quoted), `DB_PASSWORD=…` (environment style), `aws_secret_access_key = …`
/// alone on a line (ini and YAML style), a Bearer token, and the password in a URL
/// (`postgres://user:password@host`). Only the value is masked, and only one that looks like a
/// credential (see `secret_value_ok`) under a key that isn't about one (`secret_path`).
static KEYED_SECRETS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    const KEY: &str = r"[a-z0-9_.\-]*(?:password|passwd|pwd|secret|token|api_?key|access_?key|private_?key)[a-z0-9_]*";
    // Unquoted values stop at what would make them code: quotes, brackets, `;` and `,`.
    const BARE: &str = r#"[^\s"'`$<>{}()\[\];,]{8,}"#;
    [
        format!(r#"(?i)\b(?P<key>{KEY})["']?[ \t]*[:=][ \t]*["'](?P<v>[^\s"'`$<{{]{{8,}})["']"#),
        format!(r"\b(?P<key>[A-Z0-9_]*(?:PASSWORD|PASSWD|SECRET|TOKEN|API_?KEY|ACCESS_?KEY|PRIVATE_?KEY)[A-Z0-9_]*)=(?P<v>{BARE})"),
        format!(r"(?im)^[ \t]*(?P<key>{KEY})[ \t]*[=:][ \t]*(?P<v>{BARE})[ \t]*$"),
        r"(?i)\bbearer[ \t]+(?P<v>[A-Za-z0-9\-._~+/]{16,}=*)".to_string(),
        r"(?i)\b[a-z][a-z0-9+.\-]*://[^\s:/@]+:(?P<v>[^\s/@]+)@".to_string(),
    ]
    .iter()
    .map(|p| Regex::new(p).expect("valid pattern"))
    .collect()
});

/// Keys that name where a secret is, or something about it, rather than holding it.
fn secret_key_ok(key: &str) -> bool {
    let key = key.to_lowercase();
    ![
        "_path", "_file", "_name", "_url", "_uri", "_id", "_env", "_dir", "_ref", "_type", "_len",
        "_length", "_count", "_header", "_field", "_ttl", "-path", "-file", "-name",
    ]
    .iter()
    .any(|s| key.ends_with(s))
}

/// A credential has letters and digits, or is long; `tokenizer = "bert-base"` and
/// `password: "changeme"` aren't worth hiding, and hiding them confuses the model.
fn secret_value_ok(v: &str) -> bool {
    let digits = v.chars().any(|c| c.is_ascii_digit());
    let letters = v.chars().any(char::is_alphabetic);
    (digits && letters) || v.len() >= 20
}

/// Whether the match is all the text says (ignoring spaces and quotes): a number given on its
/// own is a number, with no word around it to say so.
fn stands_alone(text: &str, start: usize, end: usize) -> bool {
    let blank = |t: &str| t.trim_matches(|c: char| c.is_whitespace() || c == '"' || c == '\'').is_empty();
    blank(&text[..start]) && blank(&text[end..])
}

/// Whether a seven-digit `NXX-XXXX` match is a local phone number: the text near it says phone,
/// or it stands alone, and it is neither the end of a longer number (`555-867-5309`, `(555)
/// 867-5309`, `123-4567-8901`) nor one of the 555-01XX lines reserved for fiction.
fn local_phone_ok(text: &str, start: usize, end: usize) -> bool {
    let sep = |c: char| matches!(c, ' ' | '.' | '-');
    let mut before = text[..start].chars().rev();
    let prev = before.next();
    let glued_on = prev.is_some_and(|c| sep(c) || c == '(' || c == ')')
        && before.next().is_some_and(|c| c.is_ascii_digit() || c == ')');
    if glued_on {
        return false;
    }
    let mut after = text[end..].chars();
    if after.next().is_some_and(sep) && after.next().is_some_and(|c| c.is_ascii_digit()) {
        return false;
    }
    if text[start..].starts_with("555") && text[start + 4..].starts_with("01") {
        return false;
    }
    stands_alone(text, start, end)
        || PHONE_CONTEXT.is_match(around(text, start, end, 80))
}

/// The match and up to `reach` characters on each side of it.
fn around(text: &str, start: usize, end: usize, reach: usize) -> &str {
    let from = text[..start]
        .char_indices()
        .rev()
        .nth(reach - 1)
        .map_or(0, |(i, _)| i);
    let to = text[end..]
        .char_indices()
        .nth(reach)
        .map_or(text.len(), |(i, _)| end + i);
    &text[from..to]
}

/// A North American number in the 555 area code, which is made up for examples.
fn made_up_phone(number: &str) -> bool {
    let digits: String = number.chars().filter(char::is_ascii_digit).collect();
    let national = match digits.len() {
        11 => digits.strip_prefix('1'),
        10 if !number.starts_with('+') => Some(digits.as_str()),
        _ => None,
    };
    national.is_some_and(|d| d.starts_with("555"))
}

/// A colour or a commit id rather than a key: hex of eight characters or fewer, or hex under a
/// name that says which it is. Longer hex stays hidden, since many real keys are hex.
fn hash_or_colour(key: &str, value: &str) -> bool {
    let hex = value.strip_prefix('#').unwrap_or(value);
    let key = key.to_lowercase();
    hex.chars().all(|c| c.is_ascii_hexdigit())
        && (hex.len() <= 8
            || ["_sha", "_commit", "_color", "_colour"]
                .iter()
                .any(|s| key.ends_with(s)))
}

fn ipv6_ok(text: &str, m: &regex::Match) -> bool {
    let s = m.as_str();
    // Not part of something longer (`a::b::c`, `x:1:2:3`), and not a Rust or C++ path.
    let before = text[..m.start()].chars().next_back();
    let after = text[m.end()..].chars().next();
    let edge = |c: Option<char>| c.is_none_or(|c| !(c.is_alphanumeric() || c == ':' || c == '_'));
    let groups = s.split(':').filter(|g| !g.is_empty()).count();
    edge(before)
        && edge(after)
        && groups >= 3
        && s.parse::<std::net::Ipv6Addr>()
            .is_ok_and(|a| !a.is_loopback() && !a.is_unspecified())
}

fn luhn(digits: &[u32]) -> bool {
    let sum: u32 = digits
        .iter()
        .rev()
        .enumerate()
        .map(|(i, &d)| {
            if i % 2 == 1 {
                let d = d * 2;
                if d > 9 { d - 9 } else { d }
            } else {
                d
            }
        })
        .sum();
    // `is_multiple_of` is newer than our MSRV.
    #[allow(unknown_lints, clippy::manual_is_multiple_of)]
    let ok = sum % 10 == 0;
    ok
}

fn iban_ok(s: &str) -> bool {
    let s: String = s.chars().filter(|c| *c != ' ').collect();
    if !(15..=34).contains(&s.len()) {
        return false;
    }
    let (head, tail) = s.split_at(4);
    let mut rem = 0u32;
    for c in tail.chars().chain(head.chars()) {
        let Some(v) = c.to_digit(36) else {
            return false;
        };
        rem = if v >= 10 {
            (rem * 100 + v) % 97
        } else {
            (rem * 10 + v) % 97
        };
    }
    rem == 1
}

fn ssn_ok(c: &regex::Captures) -> bool {
    let (area, group, serial) = (&c[1], &c[2], &c[3]);
    !(area == "000" || area == "666" || area.starts_with('9') || group == "00" || serial == "0000")
}

fn ipv4_ok(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    parts.len() == 4
        && parts
            .iter()
            .all(|p| p.parse::<u8>().is_ok() && (p.len() == 1 || !p.starts_with('0')))
        // Loopback, "any", broadcast and private network addresses identify nothing.
        && !(parts[0] == "127" || s == "0.0.0.0" || s == "255.255.255.255")
        && !s.parse::<std::net::Ipv4Addr>().is_ok_and(|a| a.is_private())
}

/// Mailbox names that stand for a role or an example rather than a person.
const ROLE_MAILBOXES: &[&str] = &[
    "git",
    "test",
    "user",
    "admin",
    "example",
    "demo",
    "sample",
    "foo",
    "bar",
    "baz",
    "info",
    "support",
    "hello",
    "contact",
    "mail",
    "email",
    "someone",
    "anyone",
    "postmaster",
    "webmaster",
    "hostmaster",
    "abuse",
    "noreply",
    "no-reply",
    "no_reply",
];

/// Email addresses that are placeholders or tooling conventions rather than people.
fn email_ok(s: &str) -> bool {
    let lower = s.to_lowercase();
    let (local, domain) = lower.split_once('@').unwrap_or((&lower, ""));
    !ROLE_MAILBOXES.contains(&local)
        && !matches!(
            domain,
            "example.com" | "example.org" | "example.net" | "localhost"
        )
}

/// Structured data: patterns, checked where there's a checksum to check.
pub struct Patterns {
    /// Empty means all of [`ENTITIES`].
    entities: Vec<&'static str>,
}

impl Patterns {
    pub fn new(wanted: &[String]) -> Self {
        let entities = wanted
            .iter()
            .filter_map(|e| ENTITIES.iter().find(|k| k.eq_ignore_ascii_case(e)).copied())
            .collect();
        Self { entities }
    }

    fn on(&self, kind: &str) -> bool {
        self.entities.is_empty() || self.entities.contains(&kind)
    }
}

/// Characters that draw nothing. Put inside an address or number, they would split it so the
/// patterns miss it, while the reader still sees the whole thing.
fn invisible(c: char) -> bool {
    matches!(
        c,
        '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{2060}' | '\u{FEFF}' | '\u{00AD}'
            // Direction marks, combining grapheme joiner and invisible math operators.
            | '\u{200E}' | '\u{200F}' | '\u{034F}' | '\u{2061}' | '\u{2062}' | '\u{2063}' | '\u{2064}'
            // The whole tag block, which draws nothing but can carry hidden text.
            | '\u{E0000}'..='\u{E007F}'
    )
}

impl Recognizer for Patterns {
    fn recognize(&self, text: &str, hits: &mut Vec<Hit>) -> Result<(), String> {
        if !text.chars().any(invisible) {
            self.find(text, hits);
            return Ok(());
        }
        // Scan a copy without the invisible characters, then map each span back onto `text`.
        // `at[i]` is the byte in `text` where byte `i` of the copy came from.
        let mut clean = String::with_capacity(text.len());
        let mut at = Vec::with_capacity(text.len() + 1);
        for (i, c) in text.char_indices().filter(|(_, c)| !invisible(*c)) {
            clean.push(c);
            at.extend(i..i + c.len_utf8());
        }
        at.push(text.len());
        let mut found = Vec::new();
        self.find(&clean, &mut found);
        hits.extend(found.into_iter().filter(|h| h.start < h.end).map(|h| {
            debug_assert!(h.end <= at.len());
            Hit {
                start: at[h.start],
                end: at[h.end - 1] + 1,
                kind: h.kind,
            }
        }));
        Ok(())
    }
}

impl Patterns {
    fn find(&self, text: &str, hits: &mut Vec<Hit>) {
        let mut add = |kind: &'static str, m: regex::Match| {
            hits.push(Hit {
                start: m.start(),
                end: m.end(),
                kind,
            })
        };
        if self.on("SECRET") {
            SECRET.find_iter(text).for_each(|m| add("SECRET", m));
            for re in KEYED_SECRETS.iter() {
                for c in re.captures_iter(text) {
                    let key = c.name("key").map_or("", |k| k.as_str());
                    if let Some(m) = c.name("v").filter(|v| {
                        secret_key_ok(key)
                            && secret_value_ok(v.as_str())
                            && !hash_or_colour(key, v.as_str())
                    }) {
                        add("SECRET", m);
                    }
                }
            }
        }
        if self.on("CREDIT_CARD") {
            for m in CARD.find_iter(text) {
                let digits: Vec<u32> = m.as_str().chars().filter_map(|c| c.to_digit(10)).collect();
                if (13..=19).contains(&digits.len()) && matches!(digits[0], 3..=6) && luhn(&digits)
                {
                    add("CREDIT_CARD", m);
                }
            }
        }
        if self.on("IBAN_CODE") {
            for m in IBAN.find_iter(text) {
                if iban_ok(m.as_str()) {
                    add("IBAN_CODE", m);
                }
            }
        }
        if self.on("US_SSN") {
            for c in SSN.captures_iter(text) {
                if let Some(m) = c.get(0).filter(|m| {
                    ssn_ok(&c) && SSN_CONTEXT.is_match(around(text, m.start(), m.end(), 60))
                }) {
                    add("US_SSN", m);
                }
            }
        }
        if self.on("EMAIL_ADDRESS") {
            for m in EMAIL.find_iter(text) {
                if email_ok(m.as_str()) {
                    add("EMAIL_ADDRESS", m);
                }
            }
        }
        if self.on("PHONE_NUMBER") {
            for m in PHONE_INTL.find_iter(text) {
                let n = m.as_str().chars().filter(char::is_ascii_digit).count();
                if (8..=15).contains(&n) && !made_up_phone(m.as_str()) {
                    add("PHONE_NUMBER", m);
                }
            }
            for m in PHONE_US.find_iter(text) {
                if !made_up_phone(m.as_str())
                    && PHONE_CONTEXT.is_match(around(text, m.start(), m.end(), 80))
                {
                    add("PHONE_NUMBER", m);
                }
            }
            for m in PHONE_NATIONAL.find_iter(text) {
                let n = m.as_str().chars().filter(char::is_ascii_digit).count();
                // Dates, version strings and firmware ids share this shape, so it takes a
                // word that says phone nearby, as a US number does, unless it stands alone.
                if (9..=11).contains(&n)
                    && (stands_alone(text, m.start(), m.end())
                        || PHONE_CONTEXT.is_match(around(text, m.start(), m.end(), 80)))
                {
                    add("PHONE_NUMBER", m);
                }
            }
            for m in PHONE_LOCAL.find_iter(text) {
                if local_phone_ok(text, m.start(), m.end()) {
                    add("PHONE_NUMBER", m);
                }
            }
        }
        if self.on("BIRTH_DATE") {
            for c in BIRTH_DATE.captures_iter(text) {
                if let Some(m) = c.name("v") {
                    add("BIRTH_DATE", m);
                }
            }
        }
        if self.on("STREET_ADDRESS") {
            STREET
                .find_iter(text)
                .for_each(|m| add("STREET_ADDRESS", m));
        }
        if self.on("OS_USER") {
            for c in OS_USER.captures_iter(text) {
                if let Some(m) = c
                    .name("v")
                    .filter(|m| !SHARED_ACCOUNTS.contains(&m.as_str().to_lowercase().as_str()))
                {
                    add("OS_USER", m);
                }
            }
        }
        if self.on("IP_ADDRESS") {
            for m in IPV4.find_iter(text) {
                if ipv4_ok(m.as_str()) {
                    add("IP_ADDRESS", m);
                }
            }
            for m in IPV6.find_iter(text) {
                if ipv6_ok(text, &m) {
                    add("IP_ADDRESS", m);
                }
            }
        }
    }
}

/// Terms the user listed (names, customers, internal hosts), matched case-insensitively.
pub struct Deny(Regex);

impl Deny {
    pub fn new(terms: &[String]) -> Option<Self> {
        let mut terms: Vec<String> = terms
            .iter()
            .filter(|t| !t.trim().is_empty())
            .map(|t| regex::escape(t.trim()))
            .collect();
        if terms.is_empty() {
            return None;
        }
        // Longest first, so "Jane Doe" wins over "Jane".
        terms.sort_by_key(|t| std::cmp::Reverse(t.len()));
        let re = RegexBuilder::new(&format!(r"(?:{})", terms.join("|")))
            .case_insensitive(true)
            .build()
            .expect("escaped terms");
        Some(Self(re))
    }
}

impl Recognizer for Deny {
    fn recognize(&self, text: &str, hits: &mut Vec<Hit>) -> Result<(), String> {
        hits.extend(self.0.find_iter(text).map(|m| Hit {
            start: m.start(),
            end: m.end(),
            kind: "DENYLIST",
        }));
        Ok(())
    }
}

/// The values of the user's own environment variables that look like secrets (`FOO_API_KEY`,
/// `DB_PASSWORD`), so a key with no recognisable shape is still hidden when it shows up in a file
/// or a command's output.
pub struct EnvSecrets(Deny);

impl EnvSecrets {
    pub fn from_env() -> Option<Self> {
        Self::new(std::env::vars())
    }

    fn new(vars: impl Iterator<Item = (String, String)>) -> Option<Self> {
        let values: Vec<String> = vars
            .filter(|(name, value)| {
                let up = name.to_ascii_uppercase();
                // Where a secret lives, or who it belongs to, isn't the secret.
                let about = [
                    "_PATH", "_FILE", "_DIR", "_SOCK", "_SOCKET", "_HOME", "_URL", "_URI", "_NAME",
                    "_USER", "_TYPE", "_MODE",
                ]
                .iter()
                .any(|s| up.ends_with(s));
                let named = up.split(['_', '-', '.']).any(|w| {
                    matches!(
                        w,
                        "KEY"
                            | "TOKEN"
                            | "SECRET"
                            | "PASSWORD"
                            | "PASSWD"
                            | "APIKEY"
                            | "AUTH"
                            | "COOKIE"
                            | "PAT"
                    )
                }) || ["APIKEY", "TOKEN", "SECRET", "PASSWORD"]
                    .iter()
                    .any(|e| up.ends_with(e));
                // Short or plain values (`1`, `true`, `none`) would mask ordinary words.
                named
                    && !about
                    && value.len() >= 12
                    && value.chars().any(|c| c.is_ascii_digit())
                    && !value.contains(char::is_whitespace)
            })
            .flat_map(|(_, v)| {
                let mut forms = variants(&v);
                forms.push(v);
                forms
            })
            .collect();
        Deny::new(&values).map(Self)
    }
}

impl Recognizer for EnvSecrets {
    fn recognize(&self, text: &str, hits: &mut Vec<Hit>) -> Result<(), String> {
        hits.extend(self.0.0.find_iter(text).map(|m| Hit {
            start: m.start(),
            end: m.end(),
            kind: "SECRET",
        }));
        Ok(())
    }
}

/// Other ways a secret gets written: base64, hex, URL and JSON escaping, backwards, one
/// character at a time, and all one case. Short values are left alone, as their forms would
/// match ordinary words.
pub(super) fn variants(value: &str) -> Vec<String> {
    use base64::Engine as _;
    use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE_NO_PAD};

    if value.chars().count() < 8 {
        return Vec::new();
    }
    let bytes = value.as_bytes();
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let url: String = bytes
        .iter()
        .map(|&b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                char::from(b).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect();
    let json = serde_json::to_string(value).unwrap_or_default();
    let spaced: Vec<String> = value.chars().map(String::from).collect();
    let mut forms = vec![
        STANDARD.encode(bytes),
        STANDARD_NO_PAD.encode(bytes),
        URL_SAFE_NO_PAD.encode(bytes),
        hex.to_uppercase(),
        hex,
        url,
        json.get(1..json.len().saturating_sub(1))
            .unwrap_or_default()
            .to_string(),
        value.chars().rev().collect(),
        value.to_uppercase(),
        value.to_lowercase(),
        spaced.join(" "),
    ];
    // Longest first, so padded base64 is taken whole.
    forms.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    forms.dedup();
    forms.retain(|f| f != value && !f.is_empty());
    forms
}

/// Texts shorter than this aren't worth a cache entry: scanning them costs less than hashing.
const CACHE_MIN: usize = 48;
const CACHE_MAX: usize = 4096;

/// Results by SHA-256 of the text. The whole conversation is rescanned on every request, so
/// without this a slow recognizer (a model) would redo every earlier message each turn.
#[derive(Default)]
struct Cache {
    map: HashMap<[u8; 32], Arc<Vec<Hit>>>,
    order: VecDeque<[u8; 32]>,
}

impl Cache {
    fn put(&mut self, key: [u8; 32], hits: Arc<Vec<Hit>>) {
        if self.map.insert(key, hits).is_none() {
            self.order.push_back(key);
            if self.order.len() > CACHE_MAX
                && let Some(old) = self.order.pop_front()
            {
                self.map.remove(&old);
            }
        }
    }
}

/// Runs the recognizers over a text and settles overlaps: the first-listed hit of any overlap
/// wins (the user's deny terms last, so they never cut another hit short), then hits read left
/// to right.
pub struct Detector {
    recognizers: Vec<Box<dyn Recognizer>>,
    allow: Vec<String>,
    cache: Mutex<Cache>,
}

impl Detector {
    /// The built-in recognizers (the user's deny list, then patterns), then `extra` in order,
    /// then a project's deny terms. Deny terms are settled after every other hit, so a term such
    /// as `@` or `jane` can't push an email's hit out and leave the rest unmasked.
    pub fn new(cfg: &PrivacyConfig, extra: Vec<Box<dyn Recognizer>>) -> Self {
        let mut recognizers: Vec<Box<dyn Recognizer>> = Vec::new();
        if let Some(deny) = Deny::new(&cfg.deny) {
            recognizers.push(Box::new(deny));
        }
        recognizers.push(Box::new(Patterns::new(&cfg.entities)));
        if (cfg.entities.is_empty() || cfg.entities.iter().any(|e| e == "SECRET"))
            && let Some(env) = EnvSecrets::from_env()
        {
            recognizers.push(Box::new(env));
        }
        recognizers.extend(extra);
        if let Some(deny) = Deny::new(&cfg.project_deny) {
            recognizers.push(Box::new(deny));
        }
        Self {
            recognizers,
            allow: cfg.allow.clone(),
            cache: Mutex::default(),
        }
    }

    pub fn detect(&self, text: &str) -> Result<Arc<Vec<Hit>>, String> {
        let key: Option<[u8; 32]> =
            (text.len() >= CACHE_MIN).then(|| Sha256::digest(text.as_bytes()).into());
        if let Some(k) = &key
            && let Some(hits) = self.lock().map.get(k)
        {
            return Ok(hits.clone());
        }
        let hits = Arc::new(self.scan(text)?);
        if let Some(k) = key {
            self.lock().put(k, hits.clone());
        }
        Ok(hits)
    }

    /// Whether `text` is on the allow list, so is never masked.
    pub fn allowed(&self, text: &str) -> bool {
        self.allow.iter().any(|a| a == text)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Cache> {
        self.cache.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn scan(&self, text: &str) -> Result<Vec<Hit>, String> {
        let mut all = Vec::new();
        for r in &self.recognizers {
            r.recognize(text, &mut all)?;
        }
        all.retain(|h| {
            text.is_char_boundary(h.start)
                && text.is_char_boundary(h.end)
                && h.start < h.end
                && !self.allowed(&text[h.start..h.end])
        });
        let mut kept: Vec<Hit> = Vec::new();
        // The first-listed hit of an overlap wins, except that deny terms go last: a term inside
        // an email or key must not claim part of it and leave the rest in the clear. The email
        // or key keeps its whole span, and is marked as a deny hit so it is never shown to the
        // model; a term that sticks out past it only fills what the other hits left free.
        // `spans` maps the start of each kept hit to its end and its place in `kept`; kept hits
        // never overlap, so the overlap test is one lookup instead of a pass over every hit.
        let (deny, rest): (Vec<_>, Vec<_>) = all.into_iter().partition(|h| h.kind == "DENYLIST");
        let mut spans: std::collections::BTreeMap<usize, (usize, usize)> =
            std::collections::BTreeMap::new();
        for h in rest {
            let clash = spans
                .range(..h.end)
                .next_back()
                .is_some_and(|(_, (end, _))| *end > h.start);
            if !clash {
                spans.insert(h.start, (h.end, kept.len()));
                kept.push(h);
            }
        }
        for h in deny {
            let mut over: Vec<(usize, usize, usize)> = spans
                .range(..h.end)
                .rev()
                .take_while(|(_, (end, _))| *end > h.start)
                .map(|(&start, &(end, at))| (start, end, at))
                .collect();
            over.reverse();
            let mut free = Vec::new();
            let mut at = h.start;
            for (start, end, index) in over {
                kept[index].kind = "DENYLIST";
                if start > at {
                    free.push((at, start));
                }
                at = at.max(end);
            }
            if at < h.end {
                free.push((at, h.end));
            }
            for (start, end) in free {
                let mut piece = h.clone();
                piece.start = start;
                piece.end = end;
                spans.insert(start, (end, kept.len()));
                kept.push(piece);
            }
        }
        kept.sort_by_key(|h| h.start);
        Ok(kept)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    struct Counting(Arc<AtomicUsize>);

    impl Recognizer for Counting {
        fn recognize(&self, text: &str, hits: &mut Vec<Hit>) -> Result<(), String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            if let Some(start) = text.find("Ada") {
                hits.push(Hit {
                    start,
                    end: start + 3,
                    kind: "PERSON",
                });
            }
            Ok(())
        }
    }

    fn found(text: &str, kind: &str) -> Vec<String> {
        let mut hits = vec![];
        Patterns::new(&[]).recognize(text, &mut hits).unwrap();
        hits.iter()
            .filter(|h| h.kind == kind)
            .map(|h| text[h.start..h.end].to_string())
            .collect()
    }

    #[test]
    fn birth_dates_are_found_after_a_word_that_says_so_and_nowhere_else() {
        assert_eq!(
            found("Born on 12 March 1985 in Ulm", "BIRTH_DATE"),
            ["12 March 1985"]
        );
        assert_eq!(found("DOB: 1985-03-12", "BIRTH_DATE"), ["1985-03-12"]);
        assert_eq!(
            found("date of birth 12/03/1985", "BIRTH_DATE"),
            ["12/03/1985"]
        );
        assert_eq!(
            found("Birthday: March 12, 1985", "BIRTH_DATE"),
            ["March 12, 1985"]
        );
        assert!(found("released on 2024-05-01, built 12/03/2024", "BIRTH_DATE").is_empty());
    }

    #[test]
    fn bare_numbers_are_only_found_when_the_text_says_what_they_are() {
        for text in [
            "SSN: 219-09-9999",
            "user_ssn = 219-09-9999",
            "219-09-9999 (tax id)",
        ] {
            assert_eq!(found(text, "US_SSN"), ["219-09-9999"], "{text}");
        }
        assert_eq!(found("field_ssn: 219-09-9999", "US_SSN"), ["219-09-9999"]);
        assert!(found("assign 219-09-9999", "US_SSN").is_empty());
        assert!(found("part 219-09-9999 in the testing table", "US_SSN").is_empty());
        let far = format!("ssn{}219-09-9999", " ".repeat(70));
        assert!(found(&far, "US_SSN").is_empty());

        for text in [
            "call 212-867-5309",
            "phone_number: (212) 867-5309",
            "tel. 212.867.5309",
        ] {
            assert_eq!(found(text, "PHONE_NUMBER").len(), 1, "{text}");
        }
        assert!(found("build 212-867-5309 shipped", "PHONE_NUMBER").is_empty());
        assert!(found("hotel 212-867-5309", "PHONE_NUMBER").is_empty());
        assert_eq!(
            found("+1 212 867 5309", "PHONE_NUMBER"),
            ["+1 212 867 5309"]
        );
        assert!(found("call 555-867-5309 or +1 555 867 5309", "PHONE_NUMBER").is_empty());
    }

    #[test]
    fn national_and_local_numbers_need_a_word_that_says_phone_or_to_stand_alone() {
        // Dates, versions and firmware ids have the national shape.
        for text in [
            "released 01-02-2024 with 0.1.2",
            "firmware 0123 456 789 rev",
            "see build 012 345 6789 notes",
            "ticket 555-1234 closed",
        ] {
            assert!(found(text, "PHONE_NUMBER").is_empty(), "{text}");
        }
        assert_eq!(found("call 020 7946 0958", "PHONE_NUMBER").len(), 1);
        assert_eq!(found("tél. 01 23 45 67 89", "PHONE_NUMBER").len(), 1);
        assert_eq!(found("020 7946 0958", "PHONE_NUMBER").len(), 1);
        // Seven digits: masked alone or after a word that says phone, not as the end of a longer
        // number, and not the 555-01XX lines kept for fiction.
        assert_eq!(found("555-1234", "PHONE_NUMBER"), ["555-1234"]);
        assert_eq!(found("\"555-1234\"", "PHONE_NUMBER"), ["555-1234"]);
        assert_eq!(found("call 867-5309 after five", "PHONE_NUMBER"), ["867-5309"]);
        // "at", "available" and "is" lead into a number as often as "call" does.
        assert_eq!(found("I'm available at 867-5309", "PHONE_NUMBER"), ["867-5309"]);
        assert_eq!(found("my number is 867-5309", "PHONE_NUMBER"), ["867-5309"]);
        assert!(found("call 555-0142", "PHONE_NUMBER").is_empty());
        assert!(found("build 867-5309 shipped", "PHONE_NUMBER").is_empty());
        assert!(found("call 555-867-5309", "PHONE_NUMBER").is_empty());
        assert!(found("call 123-4567-8901", "PHONE_NUMBER").is_empty());
    }

    #[test]
    fn invisible_characters_do_not_hide_an_address_or_number() {
        let text = "mail jane.doe\u{200B}@gmail.com or jane\u{00AD}.doe@gmail.com";
        let mut hits = vec![];
        Patterns::new(&[]).recognize(text, &mut hits).unwrap();
        let emails: Vec<&str> = hits
            .iter()
            .filter(|h| h.kind == "EMAIL_ADDRESS")
            .map(|h| &text[h.start..h.end])
            .collect();
        assert_eq!(emails, ["jane.doe\u{200B}@gmail.com", "jane\u{00AD}.doe@gmail.com"]);
    }

    #[test]
    fn direction_marks_joiners_and_tag_characters_are_invisible_too() {
        for c in ['\u{200E}', '\u{200F}', '\u{034F}', '\u{2061}', '\u{2062}', '\u{2063}', '\u{2064}', '\u{E0000}', '\u{E0041}', '\u{E007F}'] {
            assert!(invisible(c), "{c:?}");
        }
        assert!(!invisible('a') && !invisible(' ') && !invisible('\u{E0080}'));
    }

    #[test]
    fn uri_prefixes_do_not_hide_an_address_or_number() {
        assert_eq!(found("mailto:jane.doe@gmail.com", "EMAIL_ADDRESS"), ["jane.doe@gmail.com"]);
        assert_eq!(found("tel:+442079460958", "PHONE_NUMBER"), ["+442079460958"]);
        assert_eq!(found("sip:+442079460958", "PHONE_NUMBER"), ["+442079460958"]);
    }

    #[test]
    fn parallel_scans_give_the_same_kinds() {
        let text = "SSN: 078-05-1120, phone: +44 20 7946 0958";
        let want = found(text, "US_SSN");
        let phones = found(text, "PHONE_NUMBER");
        assert_eq!(want.len(), 1);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    for _ in 0..200 {
                        assert_eq!(found(text, "US_SSN"), want);
                        assert_eq!(found(text, "PHONE_NUMBER"), phones);
                    }
                });
            }
        });
    }

    #[test]
    fn role_mailboxes_private_hosts_and_short_hex_are_left_alone() {
        let roles = "info@acme.io admin@acme.io Test@acme.io noreply@acme.io no-reply@acme.io no_reply@acme.io";
        assert!(found(roles, "EMAIL_ADDRESS").is_empty());
        assert_eq!(found("jane@acme.io", "EMAIL_ADDRESS"), ["jane@acme.io"]);
        assert!(found("10.1.2.3 172.31.0.9 192.168.1.1", "IP_ADDRESS").is_empty());
        assert_eq!(found("172.32.0.1", "IP_ADDRESS"), ["172.32.0.1"]);
        assert!(found("TOKEN=1a2b3c4d", "SECRET").is_empty());
        assert!(
            found(
                "TOKEN_SHA=9f8e7d6c5b4a39281706f5e4d3c2b1a09f8e7d6c",
                "SECRET"
            )
            .is_empty()
        );
        assert!(!found("SECRET_KEY=9f8e7d6c5b4a39281706f5e4", "SECRET").is_empty());
    }

    #[test]
    fn street_addresses_are_found() {
        assert_eq!(
            found("lives at 221 Baker Street, London", "STREET_ADDRESS"),
            ["221 Baker Street"]
        );
        assert_eq!(
            found("42 Elm Park Ave.", "STREET_ADDRESS"),
            ["42 Elm Park Ave."]
        );
        assert_eq!(
            found("Hauptstraße 12 in Ulm", "STREET_ADDRESS"),
            ["Hauptstraße 12"]
        );
        assert!(found("line 12 of the file, 3 items", "STREET_ADDRESS").is_empty());
    }

    #[test]
    fn the_account_name_in_a_home_path_is_found_but_not_shared_accounts() {
        assert_eq!(found("/home/ada/project/src", "OS_USER"), ["ada"]);
        assert_eq!(
            found("open /Users/Lovelace.A/Desktop", "OS_USER"),
            ["Lovelace.A"]
        );
        assert_eq!(found(r"C:\Users\Ada\Documents", "OS_USER"), ["Ada"]);
        assert!(found("/home/runner/work and /home/root", "OS_USER").is_empty());
        assert!(found("~/project and /home/$USER/x", "OS_USER").is_empty());
    }

    #[test]
    fn more_key_formats_are_found() {
        let p = Patterns::new(&[]);
        let key =
            |prefix: &str, n: usize| format!("{prefix}{}", &"aB3dE5gH7j".repeat(n / 10 + 1)[..n]);
        for secret in [
            key("xai-", 60),
            key("gsk_", 52),
            key("pplx-", 48),
            key("r8_", 40),
            key("fw_", 24),
            format!("dapi{}", "0123456789abcdef".repeat(2)),
            format!("SG.{}.{}", "a".repeat(22), "b".repeat(43)),
            format!("dop_v1_{}", "f".repeat(64)),
            format!("shpat_{}", "0".repeat(32)),
        ] {
            let text = format!("the key is {secret} ok");
            let mut hits = vec![];
            p.recognize(&text, &mut hits).unwrap();
            assert!(
                hits.iter()
                    .any(|h| h.kind == "SECRET" && text[h.start..h.end] == secret),
                "{secret} not found: {hits:?}"
            );
        }
    }

    #[test]
    fn a_secret_from_the_environment_is_hidden_wherever_it_shows_up() {
        let vars = [
            ("MISTRAL_API_KEY", "Zq8vN2mXk4Lw9RtY6uPe3HsB"),
            ("EDITOR", "vim-with-a-long-name-123"),
            ("DEBUG_TOKEN", "short"),
            ("MY_SECRET", "no digits in this one"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()));
        let env = EnvSecrets::new(vars.into_iter()).unwrap();
        let text = "export X=Zq8vN2mXk4Lw9RtY6uPe3HsB; use vim-with-a-long-name-123";
        let mut hits = vec![];
        env.recognize(text, &mut hits).unwrap();
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(
            &text[hits[0].start..hits[0].end],
            "Zq8vN2mXk4Lw9RtY6uPe3HsB"
        );
    }

    #[test]
    fn the_environment_names_and_values_that_are_not_secrets_are_left_alone() {
        let vars = [
            ("EMPTY_API_KEY", ""),
            ("GREETING_TOKEN", "hello"),
            ("SSH_AUTH_SOCK", "/run/user/1000/keyring/ssh-1234567890"),
            ("GNUPGHOME", "/home/user/.gnupg-1234567890"),
            ("API_KEY_FILE", "/home/user/secrets/key-1234567890"),
            ("REAL_API_KEY", "Zq8vN2mXk4Lw9RtY6uPe3HsB"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()));
        let env = EnvSecrets::new(vars.into_iter()).unwrap();
        let text = "Zq8vN2mXk4Lw9RtY6uPe3HsB hello /run/user/1000/keyring/ssh-1234567890";
        let mut hits = vec![];
        env.recognize(text, &mut hits).unwrap();
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(
            &text[hits[0].start..hits[0].end],
            "Zq8vN2mXk4Lw9RtY6uPe3HsB"
        );
    }

    #[test]
    fn caches_by_text_and_skips_short_ones() {
        let calls = Arc::new(AtomicUsize::new(0));
        let d = Detector::new(
            &PrivacyConfig::default(),
            vec![Box::new(Counting(calls.clone()))],
        );
        let long = "Ada wrote the first program for the Analytical Engine in 1843.";
        let first = d.detect(long).unwrap();
        assert_eq!(first.len(), 1);
        for _ in 0..3 {
            assert_eq!(d.detect(long).unwrap(), first);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        d.detect("Ada").unwrap();
        d.detect("Ada").unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        // A different text is a different entry.
        d.detect(&format!("{long} Again.")).unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn the_cache_is_bounded() {
        let mut c = Cache::default();
        for i in 0..(CACHE_MAX + 10) {
            c.put(Sha256::digest(i.to_string()).into(), Arc::default());
        }
        assert_eq!((c.map.len(), c.order.len()), (CACHE_MAX, CACHE_MAX));
    }

    #[test]
    fn earlier_recognizers_win_overlaps() {
        struct Everything;
        impl Recognizer for Everything {
            fn recognize(&self, text: &str, hits: &mut Vec<Hit>) -> Result<(), String> {
                hits.push(Hit {
                    start: 0,
                    end: text.len(),
                    kind: "PERSON",
                });
                Ok(())
            }
        }
        let d = Detector::new(&PrivacyConfig::default(), vec![Box::new(Everything)]);
        let hits = d.detect("mail ada@lovelace.dev now").unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].kind, "EMAIL_ADDRESS");
    }

    #[test]
    fn a_deny_term_inside_an_email_does_not_leave_the_rest_in_the_clear() {
        let cfg = PrivacyConfig {
            deny: vec!["jane".into()],
            ..PrivacyConfig::default()
        };
        let d = Detector::new(&cfg, vec![]);
        let text = "write to jane.doe@acme.example today";
        let hits = d.detect(text).unwrap();
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(&text[hits[0].start..hits[0].end], "jane.doe@acme.example");
        // It holds a deny term, so it is never one the model may ask to see.
        assert_eq!(hits[0].kind, "DENYLIST");
    }

    #[test]
    fn a_deny_term_sticking_out_of_a_hit_is_masked_where_it_sticks_out() {
        let cfg = PrivacyConfig {
            deny: vec!["acme.example corp".into()],
            ..PrivacyConfig::default()
        };
        let d = Detector::new(&cfg, vec![]);
        let text = "jane@acme.example corp";
        let hits = d.detect(text).unwrap();
        let masked: Vec<&str> = hits.iter().map(|h| &text[h.start..h.end]).collect();
        assert_eq!(masked.concat(), text, "{masked:?}");
    }

    #[test]
    fn many_overlapping_hits_are_settled_without_a_pass_per_hit() {
        struct Many;
        impl Recognizer for Many {
            fn recognize(&self, text: &str, hits: &mut Vec<Hit>) -> Result<(), String> {
                for start in (0..text.len().saturating_sub(4)).step_by(2) {
                    hits.push(Hit {
                        start,
                        end: start + 4,
                        kind: "PERSON",
                    });
                }
                Ok(())
            }
        }
        let d = Detector::new(&PrivacyConfig::default(), vec![Box::new(Many)]);
        let text = "x".repeat(40_000);
        let hits = d.detect(&text).unwrap();
        assert!(hits.len() >= 9_999, "{}", hits.len());
        assert!(hits.windows(2).all(|w| w[0].end <= w[1].start));
    }

    #[test]
    fn a_failing_recognizer_fails_the_scan() {
        struct Broken;
        impl Recognizer for Broken {
            fn recognize(&self, _: &str, _: &mut Vec<Hit>) -> Result<(), String> {
                Err("model missing".into())
            }
        }
        let d = Detector::new(&PrivacyConfig::default(), vec![Box::new(Broken)]);
        assert_eq!(d.detect("hello").unwrap_err(), "model missing");
    }
}
