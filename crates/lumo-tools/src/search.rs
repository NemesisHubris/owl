//! Search providers: one query, many places to look.
//!
//! A query is a Foundation Search expression string, parsed once and handed to every provider that
//! can answer it. Parsing is the provider's own decision, not the caller's: a provider declares
//! which expression shapes it satisfies, and one that cannot is *declined* rather than asked to
//! return nothing. That keeps "nothing matched" and "I can't do that" two different facts, which
//! matters once several sources are merged into one list — otherwise a provider without an index
//! would look like an empty workspace.
//!
//! Only a single term is answered today, on its own or scoped to a field the provider knows.
//! Conjunctions, disjunctions, negations, comparisons and ranges are declined whole: answering half
//! a query silently would report something the user never asked for. Widening a provider means
//! accepting more shapes, one at a time, with the query string as the fixed input throughout.

use std::path::Path;

use proton_foundation_search::query::expression::{Expression, Func, TermValuePart};

/// What a provider was asked for, once it decided it could answer. Owns its field name and value
/// parts: the query outlives the parse, and a provider may hold the term while it works.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Match {
    /// A single term, as the provider should match it against its own fields.
    Term {
        /// The field the query names, when the term is scoped.
        field: Option<String>,
        /// How the value was written: `=` asked for an exact value, nothing asked for a match.
        function: Function,
        /// The value split into literal runs and wildcards, in order.
        parts: Vec<Part>,
    },
}

/// Whether the query asked for an exact value. Both spell the same thing on a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Function {
    /// `~`, or nothing written at all.
    Matches,
    /// `=`.
    Equals,
}

/// One piece of a term's value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    /// Characters that must appear.
    Text(String),
    /// `*` (or `?`, which Foundation Search treats identically today).
    Any,
}

impl Part {
    fn is_text(&self) -> bool {
        matches!(self, Part::Text(_))
    }
}

impl Match {
    /// The field the term is scoped to, if any.
    pub fn field(&self) -> Option<&str> {
        match self {
            Match::Term { field, .. } => field.as_deref(),
        }
    }

    /// The value's literal runs and wildcards, in order.
    pub fn parts(&self) -> &[Part] {
        match self {
            Match::Term { parts, .. } => parts,
        }
    }
}

/// Why a provider will not answer a query. Distinct from finding nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Declined {
    /// The query parses to a shape this provider does not implement.
    UnsupportedShape,
    /// The query scopes to a field this provider does not have.
    UnknownField(String),
    /// The query asks for a value type this provider cannot hold (an integer, a range).
    UnsupportedValue,
    /// The query is empty, so it asks for nothing.
    Empty,
    /// The query string does not parse.
    Parse(String),
}

impl Declined {
    pub fn explain(&self) -> String {
        match self {
            Declined::UnsupportedShape => "only a single search term is supported here".into(),
            Declined::UnknownField(f) => format!("this source has no `{f}` to search"),
            Declined::UnsupportedValue => "this source cannot compare values".into(),
            Declined::Empty => "nothing to search for".into(),
            Declined::Parse(e) => format!("the query could not be read: {e}"),
        }
    }
}

/// The fields a provider offers, and what a query may ask of them.
pub trait Provider {
    /// Fields a term may be scoped to. `None` means a term may name no field at all.
    fn fields(&self) -> &[&'static str];

    /// Whether this provider answers `query`. Called before any work: a provider that declines is
    /// never searched, so its silence is never mistaken for an empty result.
    fn supports(&self, query: &Match) -> Result<(), Declined> {
        let Match::Term { field, .. } = query;
        match field {
            None => Ok(()),
            Some(f) if self.fields().iter().any(|k| k == f) => Ok(()),
            Some(f) => Err(Declined::UnknownField((*f).to_string())),
        }
    }
}

/// Parse a query string and read it as a single term. Anything else is declined, so a provider that
/// understands one shape cannot quietly answer a different question.
pub fn term(query: &str) -> Result<Option<Match>, Declined> {
    if query.trim().is_empty() {
        return Err(Declined::Empty);
    }
    let expr: Expression = query.parse().map_err(
        |e: proton_foundation_search::query::expression::QueryParseError| {
            Declined::Parse(e.to_string())
        },
    )?;
    // A shape the provider has no reading for is declined before anything is searched, so its
    // silence is never mistaken for "nothing matched".
    shaped(&expr)?.map(Some).ok_or(Declined::UnsupportedShape)
}

/// The single-term reading of an already-parsed expression.
pub fn shaped(expr: &Expression) -> Result<Option<Match>, Declined> {
    let Expression::Term {
        field,
        function,
        value,
        ..
    } = expr
    else {
        return Ok(None);
    };
    // A value type no text field can hold — an integer, a boolean, a range — declines first: the
    // query asked a typed question, whatever operator it was wrapped in.
    let parts = match value.wildcard_text() {
        Some(parts) => parts,
        None => return Err(Declined::UnsupportedValue),
    };
    if !parts.iter().any(|p| matches!(p, TermValuePart::Text(_))) {
        // `*` and friends ask for everything, which is not a search.
        return Ok(None);
    }
    let function = match function {
        Func::Equals => Function::Equals,
        // `~`, a bare term, and `:` all mean "match".
        Func::Matches | Func::Implicit => Function::Matches,
        // Comparisons belong to integer-backed fields, which a path is not.
        Func::LessThan | Func::LessThanOrEqual | Func::GreaterThan | Func::GreaterThanOrEqual => {
            return Err(Declined::UnsupportedValue);
        }
    };
    let parts = parts
        .iter()
        .map(|p| match p {
            TermValuePart::Wildcard => Part::Any,
            TermValuePart::Text(t) => Part::Text(t.to_string()),
        })
        .collect::<Vec<_>>();
    Ok(Some(Match::Term {
        field: field.as_deref().map(str::to_string),
        function,
        parts,
    }))
}

/// Whether `haystack` holds the term, ignoring case. A wildcard stands for any run of characters,
/// including none, and literal runs must appear in order.
pub fn matches(parts: &[Part], haystack: &str) -> bool {
    let hay = haystack.to_lowercase();
    let mut rest = hay.as_str();
    let mut open = true;
    for part in parts {
        match part {
            Part::Any => open = true,
            Part::Text(needle) => {
                let needle = needle.to_lowercase();
                match if open {
                    rest.find(&needle)
                } else {
                    rest.find(&needle).filter(|i| *i == 0)
                } {
                    Some(i) => {
                        rest = &rest[i + needle.len()..];
                        // Without a wildcard between them, the next run must abut this one.
                        open = false;
                    }
                    None => return false,
                }
            }
        }
    }
    true
}

/// Whether the term matches a path: the whole relative path, or its file name alone when the query
/// names no directory. `path` is what a user would type, so `/src/app.rs` and `src/app.rs` agree.
pub fn matches_path(parts: &[Part], rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    let strip = |p: &Part| match p {
        Part::Text(t) => Part::Text(t.trim_start_matches('/').to_string()),
        other => other.clone(),
    };
    let owned: Vec<Part> = parts.iter().map(strip).collect();
    let leads_with_name = !rel.contains('/') || parts.first().is_some_and(|p| !p.is_text());
    matches(&owned, rel) || (leads_with_name && matches(&owned, name))
}

/// Each field by name, so a caller describing one never spells it out.
pub const FIELD_PATH: &str = "path";
pub const FIELD_FILE: &str = "file";
/// The file's text. The only one of the three a name-only search declines to answer: it is what
/// makes [`find_in_workspace`] read a file at all, so a term scoped to it is answered by lines and
/// never by a name.
pub const FIELD_CONTENT: &str = "content";

/// The fields a workspace search understands: the two names of where a file is, and its contents.
pub const FILE_FIELDS: &[&str] = &[FIELD_PATH, FIELD_FILE, FIELD_CONTENT];

/// The workspace file list, matched against a query.
pub fn file_paths<'a>(
    paths: impl Iterator<Item = &'a str>,
    query: &Match,
) -> Result<Vec<String>, Declined> {
    struct Files;
    impl Provider for Files {
        fn fields(&self) -> &[&'static str] {
            FILE_FIELDS
        }
    }
    Files.supports(query)?;
    let Match::Term { field, parts, .. } = query;
    // A term scoped to contents asks about text, which no path is, so it matches nothing here.
    // `find_in_workspace` is what reads files; this function only sorts names.
    if field.as_deref() == Some(FIELD_CONTENT) {
        return Ok(Vec::new());
    }
    Ok(paths
        .filter(|p| match field.as_deref() {
            Some(FIELD_FILE) => matches(parts, p.rsplit('/').next().unwrap_or(p)),
            _ => matches_path(parts, p),
        })
        .map(str::to_string)
        .collect())
}

/// Where a query's literal text was found: a path, and the lines of it that hold it.
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub path: String,
    /// 1-based line numbers holding the term, empty when the path itself is what matched.
    pub lines: Vec<usize>,
    /// What the search says about this hit, in the search's own words. A UI draws it beside the
    /// path and adds nothing: only the producer knows whether a hit came from a name or a line.
    /// Derived, never stored — see [`Hit::matched`].
    pub named: bool,
}

impl Hit {
    pub fn path(&self) -> &str {
        &self.path
    }

    /// How this file answered, read off the two facts that decide it. Computed rather than stored
    /// so a hit cannot display `L99` while its preview opens at line 2: `lines` is the only place a
    /// line number lives, and the first of them is what the preview scrolls to.
    pub fn matched(&self) -> Matched {
        match (self.named, self.lines.first()) {
            (true, Some(n)) => Matched::Both(*n),
            (false, Some(n)) => Matched::Line(*n),
            (true, None) => Matched::Name,
            (false, None) => Matched::Unknown,
        }
    }
}

/// How a file answered the query. Named for the question, because the row already has a `mark`: the
/// dot that says a file carries notes.
///
/// A closed enum rather than a `String`, because the vocabulary is finite and a provider that says
/// something meaningless should have to widen this, not improvise. A later provider — session
/// history, a document corpus — has neither name nor line and will widen it deliberately.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Matched {
    /// The path is what matched; no line of the file did.
    Name,
    /// A line matched, at this 1-based number — the first, which is where the preview opens.
    Line(usize),
    /// Both, name first: it is the coarser claim.
    Both(usize),
    /// Answered by neither. Reachable only from a hand-built `Hit`; drawn as nothing, so a hit that
    /// claims nothing shows nothing rather than a placeholder read as a measurement.
    Unknown,
}

impl Matched {
    /// How it answered, as one short word: `N`, `L12`, `N,L12`. Compact because it shares a narrow
    /// column with a path. A rank will read beside it, not inside it, once something computes one.
    pub fn label(self) -> Option<String> {
        match self {
            Matched::Name => Some("N".to_string()),
            Matched::Line(n) => Some(format!("L{n}")),
            Matched::Both(n) => Some(format!("N,L{n}")),
            Matched::Unknown => None,
        }
    }
}

/// Paths in `root` a query matches by name, gitignore respected, files only, shallowest first.
pub fn find_files(root: &Path, query: &str, limit: usize) -> Result<Vec<String>, Declined> {
    let query = term(query)?.ok_or(Declined::UnsupportedShape)?;
    let all: Vec<String> = walk(root).take(SCAN_FILES).collect();
    let mut hits = file_paths(all.iter().map(String::as_str), &query)?;
    hits.truncate(limit);
    Ok(hits)
}

/// The workspace's files, relative to `root`, gitignore respected.
fn walk(root: &Path) -> impl Iterator<Item = String> {
    ignore::WalkBuilder::new(root)
        .hidden(false)
        .require_git(true)
        .filter_entry(|e| e.file_name() != ".git")
        .build()
        .flatten()
        .filter(|e| e.depth() > 0 && e.file_type().is_some_and(|t| t.is_file()))
        .filter_map(move |e| {
            let rel = e.path().strip_prefix(root).ok()?;
            Some(rel.to_string_lossy().replace('\\', "/"))
        })
}

/// How much of a workspace one search looks through before it gives back what it has: files, and
/// time. Run from a home folder or a drive root there are millions of files and no `.gitignore` to
/// skip the caches, and the screen waits for the answer. Owl addition.
const SCAN_FILES: usize = 100_000;
const SCAN_TIME: std::time::Duration = std::time::Duration::from_millis(1500);

/// Bytes read per file when looking inside it. Enough for a source file, bounded so a search over a
/// workspace cannot read the disk dry.
const MAX_SCAN_BYTES: u64 = 2 * 1024 * 1024;

/// What a query matches across `root`: the files it matches, each with the lines of it that hold
/// the term.
///
/// A plain term is asked of names and contents together, because someone typing `anchor` means
/// "find it" and does not know whether they named a file or a line. The two stay told apart — a
/// match on the name alone lists no lines — so a UI can open a content hit at the right line and a
/// name hit at the top.
///
/// Only plaintext is read for contents. A file that is not text answers a content query no more
/// than an empty one does — there is nothing to point at — so it appears for its name alone.
pub fn find_in_workspace(root: &Path, query: &str, limit: usize) -> Result<Vec<Hit>, Declined> {
    let matched = term(query)?.ok_or(Declined::UnsupportedShape)?;
    // `Match` has one shape today; matched by field so a second one forces this to be read.
    let (field, parts) = match &matched {
        Match::Term { field, parts, .. } => (field.clone(), parts.clone()),
    };
    // Contents are searched when the term is unscoped, and when it names contents outright:
    // `content:anchor` asks about a file's text and must not answer for its name alone. A wildcard
    // is excluded either way — `app*` spans `/`, which no single line holds — and a term scoped to a
    // file field (`file:app*`) never touches contents.
    let content_only = field.as_deref() == Some(FIELD_CONTENT);
    // Contents are read for a term that asks about text: unscoped, or `content:` outright. A term
    // scoped to a file field asks nothing of a file's text. Wildcards stay in: `content:anch*` names
    // contents and means them, and the per-line matcher decides what answers — excluding wildcards
    // here silently dropped every such query's content hits.
    let reads_contents = field.is_none() || content_only;
    let mut hits: Vec<Hit> = Vec::new();
    let started = std::time::Instant::now();
    for (seen, entry) in walk(root).enumerate() {
        if seen >= SCAN_FILES || started.elapsed() > SCAN_TIME {
            break;
        }
        let lines = if reads_contents {
            content_lines(&root.join(&entry), &matched)
        } else {
            Vec::new()
        };
        // Either the name answers the query or a line of it does; a file that answers neither is
        // not a result. A term scoped to contents asks nothing of names, so `logo.png` cannot answer
        // `content:logo` by being called that.
        let named = !content_only && matches_path(&parts, &entry);
        if !named && lines.is_empty() {
            continue;
        }
        hits.push(Hit {
            path: entry,
            lines,
            named,
        });
        if hits.len() >= limit {
            break;
        }
    }
    Ok(hits)
}

/// The lines of `path` holding `needle`, case-insensitive. Nothing for a file that is not text or
/// too large to read.
fn content_lines(path: &Path, matched: &Match) -> Vec<usize> {
    let Ok(raw) = std::fs::read(path) else {
        return Vec::new();
    };
    if raw.len() as u64 > MAX_SCAN_BYTES || raw.contains(&0) || std::str::from_utf8(&raw).is_err() {
        return Vec::new();
    }
    String::from_utf8_lossy(&raw)
        .lines()
        .enumerate()
        // Asked the same way the preview will answer it. A substring test here listed `fn
        // anchorage()` as an answer to `content=anchor`, which asks for the word entire — so the
        // overlay opened on a line it then refused to light, presenting a match its own rules deny.
        // One matcher on both sides of that seam is the only thing that keeps them agreeing.
        .filter(|(_, l)| !highlight_match(matched, l, &[FIELD_CONTENT]).is_empty())
        .map(|(i, _)| i + 1)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term_of(q: &str) -> Match {
        term(q).unwrap().expect("a single term")
    }

    fn parts(q: &str) -> Vec<Part> {
        term_of(q).parts().to_vec()
    }

    #[test]
    fn a_bare_term_is_a_term_with_no_field() {
        let q = term_of("anchor");
        assert_eq!(
            q,
            Match::Term {
                field: None,
                function: Function::Matches,
                parts: vec![Part::Text("anchor".into())]
            }
        );
    }

    #[test]
    fn a_scoped_term_carries_its_field() {
        let q = term_of("path:src/main.rs");
        assert_eq!(q.field(), Some("path"));
        assert_eq!(q.parts(), [Part::Text("src/main.rs".into())]);
    }

    #[test]
    fn a_path_is_one_term_not_an_operator_chain() {
        // The v3 grammar admits `/` in a value, so a path stays whole.
        assert_eq!(parts("/src/app.rs"), [Part::Text("/src/app.rs".into())]);
        assert_eq!(
            parts("docs/report.pdf"),
            [Part::Text("docs/report.pdf".into())]
        );
    }

    #[test]
    fn wildcards_split_the_value_in_order() {
        assert_eq!(
            parts("rev*tion"),
            [
                Part::Text("rev".into()),
                Part::Any,
                Part::Text("tion".into())
            ]
        );
        assert_eq!(
            parts("*app*"),
            [Part::Any, Part::Text("app".into()), Part::Any]
        );
        // Proton's internal build of the search library read `?` as an alias for `*`. The public
        // 3.0.0 that Owl builds against keeps it as text, so `a?b` stays one literal.
        assert_eq!(parts("a?b"), [Part::Text("a?b".into())]);
    }

    #[test]
    fn an_escaped_star_is_a_literal_star() {
        assert_eq!(parts(r"a\*b"), [Part::Text("a*b".into())]);
    }

    #[test]
    fn anything_wider_than_one_term_is_declined() {
        for q in [
            "one two",
            "one & two",
            "one OR two",
            "!draft",
            "-draft",
            "(a b)",
        ] {
            assert_eq!(
                term(q),
                Err(Declined::UnsupportedShape),
                "`{q}` is not a single term"
            );
        }
    }

    #[test]
    fn comparisons_and_ranges_are_declined_as_values() {
        for q in ["size>100", "size>=100", "size<100", "size:[1,10]"] {
            assert_eq!(
                term(q),
                Err(Declined::UnsupportedValue),
                "`{q}` asks for a typed value"
            );
        }
    }

    #[test]
    fn an_empty_query_asks_for_nothing() {
        assert_eq!(term(""), Err(Declined::Empty));
        assert_eq!(term("   "), Err(Declined::Empty));
    }

    #[test]
    fn a_lone_wildcard_is_declined_not_treated_as_a_search() {
        // It parses, and upstream treats it as an existence check over indexed text. There is no
        // literal to match on, so a provider declines it instead of listing the world.
        assert_eq!(term("*"), Err(Declined::UnsupportedShape));
        assert_eq!(term("***"), Err(Declined::UnsupportedShape));
    }

    #[test]
    fn a_quoted_value_with_spaces_is_one_term() {
        assert_eq!(
            parts("\"meeting minutes\""),
            [Part::Text("meeting minutes".into())]
        );
    }

    #[test]
    fn a_provider_takes_only_its_own_fields() {
        struct Files;
        impl Provider for Files {
            fn fields(&self) -> &[&'static str] {
                FILE_FIELDS
            }
        }
        assert_eq!(Files.supports(&term_of("path:app")), Ok(()));
        assert_eq!(Files.supports(&term_of("file:app")), Ok(()));
        assert_eq!(Files.supports(&term_of("app")), Ok(()));
        assert_eq!(
            Files.supports(&term_of("subject:hello")),
            Err(Declined::UnknownField("subject".into()))
        );
    }

    #[test]
    fn a_term_matches_a_path_by_any_segment() {
        let hit = |q: &str, p: &str| matches_path(&parts(q), p);
        assert!(hit("app", "src/app.rs"));
        assert!(hit("src/app.rs", "src/app.rs"));
        assert!(hit("/src/app.rs", "src/app.rs"));
        assert!(hit("path=src/app.rs", "src/app.rs"));
        assert!(hit("APP", "src/app.rs"));
        assert!(hit("*app*", "src/app.rs"));
        assert!(hit("app*", "src/app.rs"));
        assert!(hit("*app.rs", "src/app.rs"));
        assert!(hit("*.rs", "src/app.rs"));
        assert!(!hit("zip", "src/app.rs"));
        assert!(!hit("src/zip.rs", "src/app.rs"));
        assert!(!hit("*zip*", "src/app.rs"));
        // A typo parses as a term and simply matches nothing.
        assert!(!hit("zpp", "src/app.rs"));
    }

    #[test]
    fn a_leading_directory_in_the_query_anchors_it_to_the_path() {
        // `app` may name the file wherever it lives; `src/app` says where.
        assert!(matches_path(&parts("app"), "vendor/app.rs"));
        assert!(!matches_path(&parts("src/app"), "vendor/app.rs"));
        assert!(matches_path(&parts("src/app"), "src/app.rs"));
    }

    #[test]
    fn literal_runs_must_abut_without_a_wildcard_between_them() {
        assert!(matches(&parts("src/app.rs"), "src/app.rs"));
        assert!(!matches(&parts("srcapp"), "src/app.rs"));
    }

    #[test]
    fn the_file_provider_matches_paths_and_respects_its_field() {
        let paths = ["src/app.rs", "src/apply.rs", "vendor/app.rs", "README.md"];
        let run = |q: &str| {
            file_paths(paths.into_iter(), &term_of(q)).unwrap_or_else(|_| panic!("{q} declined"))
        };
        assert_eq!(run("app"), ["src/app.rs", "src/apply.rs", "vendor/app.rs"]);
        assert_eq!(run("src/app*"), ["src/app.rs", "src/apply.rs"]);
        assert_eq!(
            run("file:app*"),
            ["src/app.rs", "src/apply.rs", "vendor/app.rs"]
        );
        assert_eq!(run("*.md"), ["README.md"]);
        assert!(run("zip").is_empty());
        // A field it has not got declines the whole query rather than returning nothing.
        assert_eq!(
            file_paths(paths.into_iter(), &term_of("subject:hello")),
            Err(Declined::UnknownField("subject".into()))
        );
    }

    #[test]
    fn find_files_walks_the_workspace_and_skips_what_git_ignores() {
        let dir = git_workspace();
        let root = dir.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("target")).unwrap();
        std::fs::write(root.join(".gitignore"), "target/\n").unwrap();
        std::fs::write(root.join("src/app.rs"), "fn main() {}\n").unwrap();
        std::fs::write(root.join("target/app.rs"), "fn main() {}\n").unwrap();
        std::fs::write(root.join("README.md"), "# hi\n").unwrap();

        assert_eq!(find_files(root, "app", 10).unwrap(), ["src/app.rs"]);
        assert_eq!(find_files(root, "*.md", 10).unwrap(), ["README.md"]);
        assert!(find_files(root, "zip", 10).unwrap().is_empty());
        // Declined before the walk does any work, so it is never read as "no files".
        assert_eq!(
            find_files(root, "one two", 10),
            Err(Declined::UnsupportedShape)
        );
        assert_eq!(find_files(root, "", 10), Err(Declined::Empty));
    }

    #[test]
    fn a_lone_wildcard_lists_nothing_rather_than_everything() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "").unwrap();
        assert_eq!(
            find_files(dir.path(), "*", 10),
            Err(Declined::UnsupportedShape)
        );
    }

    /// A real repository: gitignore rules only apply inside one, which is how the file provider
    /// reads a workspace.
    fn git_workspace() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(dir.path())
            .status()
            .unwrap();
        dir
    }

    #[test]
    fn a_limit_caps_the_results() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..5 {
            std::fs::write(dir.path().join(format!("f{i}.txt")), "").unwrap();
        }
        assert_eq!(find_files(dir.path(), "f*.txt", 2).unwrap().len(), 2);
    }

    #[test]
    fn a_declined_query_says_why_in_words_a_user_can_read() {
        assert!(
            Declined::UnsupportedShape
                .explain()
                .contains("single search term")
        );
        assert!(
            Declined::UnknownField("subject".into())
                .explain()
                .contains("subject")
        );
    }
}

#[cfg(test)]
mod contents {
    use super::*;

    /// `src/app.rs` with the term on lines 2 and 4, plus a name match elsewhere and an ignored twin.
    fn tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(root)
            .status()
            .unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join("vendor")).unwrap();
        std::fs::write(root.join(".gitignore"), "vendor/\n").unwrap();
        std::fs::write(
            root.join("src/app.rs"),
            "line one\nfn anchor() {}\nline three\nANCHOR again\n",
        )
        .unwrap();
        std::fs::write(root.join("vendor/app.rs"), "fn anchor() {}\n").unwrap();
        std::fs::write(root.join("logo.png"), [0u8, 1, 2, 3]).unwrap();
        dir
    }

    fn hit<'a>(hits: &'a [Hit], path: &str) -> Option<&'a Hit> {
        hits.iter().find(|h| h.path == path)
    }

    #[test]
    fn a_term_finds_the_lines_that_hold_it() {
        let dir = tree();
        let hits = find_in_workspace(dir.path(), "anchor", 10).unwrap();
        assert_eq!(hit(&hits, "src/app.rs").unwrap().lines, vec![2, 4]);
    }

    /// An identifier is one word, so a term spelled with its underscore finds it, and a whole-word term
    /// does not reach inside it.
    #[test]
    fn a_snake_case_identifier_is_one_word() {
        let dir = tree();
        std::fs::write(dir.path().join("src/app.rs"), "fn select_file() {}\n").unwrap();
        let hits = find_in_workspace(dir.path(), "select_file", 10).unwrap();
        assert_eq!(hit(&hits, "src/app.rs").unwrap().lines, vec![1]);
        let hits = find_in_workspace(dir.path(), "content=select", 10).unwrap();
        assert!(hit(&hits, "src/app.rs").is_none(), "{hits:?}");
    }

    /// A line is the unit a match is listed by, as it is the unit a note attaches to. Listed once per
    /// occurrence, `anchor = anchor()` would take the overlay's match jump two presses to leave, the
    /// second landing where the cursor already is.
    #[test]
    fn a_line_holding_the_term_twice_is_listed_once() {
        let dir = tree();
        std::fs::write(
            dir.path().join("src/app.rs"),
            "line one\nlet anchor = anchor();\nline three\n",
        )
        .unwrap();
        let hits = find_in_workspace(dir.path(), "anchor", 10).unwrap();
        assert_eq!(hit(&hits, "src/app.rs").unwrap().lines, vec![2]);
    }

    #[test]
    fn the_search_is_case_insensitive_both_ways() {
        let dir = tree();
        assert_eq!(
            find_in_workspace(dir.path(), "ANCHOR", 10)
                .unwrap()
                .first()
                .unwrap()
                .lines,
            vec![2, 4]
        );
    }

    #[test]
    fn a_name_match_and_a_content_match_are_told_apart() {
        let dir = tree();
        // `app` names the file; it is not a word inside it.
        let hits = find_in_workspace(dir.path(), "app", 10).unwrap();
        assert_eq!(hit(&hits, "src/app.rs").unwrap().lines, Vec::<usize>::new());
    }

    #[test]
    fn gitignored_files_never_appear_whether_matched_by_name_or_contents() {
        let dir = tree();
        for q in ["app", "anchor"] {
            let hits = find_in_workspace(dir.path(), q, 10).unwrap();
            assert!(
                hit(&hits, "vendor/app.rs").is_none(),
                "`{q}` reached an ignored file"
            );
        }
    }

    #[test]
    fn a_binary_file_contributes_no_lines() {
        let dir = tree();
        // The bytes are not text, so nothing is claimed about their contents.
        let hits = find_in_workspace(dir.path(), "png", 10).unwrap();
        assert_eq!(hit(&hits, "logo.png").unwrap().lines, Vec::<usize>::new());
    }

    #[test]
    fn a_field_scoped_to_file_names_reads_nothing() {
        let dir = tree();
        let hits = find_in_workspace(dir.path(), "file:app*", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].lines, Vec::<usize>::new());
    }

    #[test]
    fn a_wildcard_matches_names_only_since_it_spans_newlines() {
        let dir = tree();
        let hits = find_in_workspace(dir.path(), "*app*", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].lines, Vec::<usize>::new());
    }

    #[test]
    fn a_query_that_is_not_a_term_is_declined_before_anything_is_read() {
        let dir = tree();
        assert_eq!(
            find_in_workspace(dir.path(), "one two", 10),
            Err(Declined::UnsupportedShape)
        );
        assert_eq!(find_in_workspace(dir.path(), "", 10), Err(Declined::Empty));
    }

    #[test]
    fn a_content_term_finds_the_lines_holding_it() {
        // Scoped to contents, so it behaves as the plain term does for contents and reports the
        // lines: `src/app.rs` holds `anchor` twice, `vendor/app.rs` is ignored, `logo.png` is not
        // text and answers nothing at all.
        let hits = find_in_workspace(tree().path(), "content:anchor", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].path, "src/app.rs");
        assert_eq!(
            hits[0].lines,
            vec![2, 4],
            "both lines that hold it, any case"
        );
    }

    #[test]
    fn a_content_term_asks_nothing_of_names() {
        // `anchor` sits in no path here, so a content query finds only what holds it as text.
        // `logo.png` names nothing relevant and is not text besides; either way it cannot answer.
        let hits = find_in_workspace(tree().path(), "content:anchor", 10).unwrap();
        assert_eq!(hits.len(), 1, "only the file whose lines hold it: {hits:?}");
        assert_eq!(hits[0].path, "src/app.rs");
        // And the converse: a term that only ever names files answers nothing when contents are
        // asked. `logo` is a name here, never a line.
        assert!(
            find_in_workspace(tree().path(), "content:logo", 10)
                .unwrap()
                .is_empty(),
            "a name-only match leaked into a content query"
        );
    }

    #[test]
    fn a_file_term_still_leaves_contents_unsearched() {
        // The counterpart: scoping to a file field must not start reading files, or the field means
        // nothing. `anchor` is in no path here.
        assert!(
            find_in_workspace(tree().path(), "file:anchor", 10)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_content_term_over_a_name_only_search_finds_nothing() {
        // `find_files` sorts names and reads no file. It accepts `content:` — the field is one the
        // source understands — and answers it with nothing, which is honest: no name is a line of
        // text. A search that wants contents goes through `find_in_workspace`.
        let dir = tree();
        assert!(
            find_files(dir.path(), "content:anchor", 10)
                .unwrap()
                .is_empty()
        );
        // Whereas the same term over the search that reads files finds the lines.
        assert_eq!(
            find_in_workspace(dir.path(), "content:anchor", 10)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn a_hit_says_how_it_answered() {
        // `anchor` names no file here and sits inside one, so that hit answered by its text.
        let hits = find_in_workspace(tree().path(), "anchor", 10).unwrap();
        assert_eq!(
            hit(&hits, "src/app.rs").unwrap().matched(),
            Matched::Line(2)
        );
        // `logo` names a file and appears in no text, so the name alone answered.
        let hits = find_in_workspace(tree().path(), "logo", 10).unwrap();
        assert_eq!(hit(&hits, "logo.png").unwrap().matched(), Matched::Name);
    }

    #[test]
    fn a_hit_answered_both_ways_claims_both() {
        // The same word naming a file and sitting inside it — the only way to reach `N,L1`.
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(root)
            .status()
            .unwrap();
        std::fs::write(root.join("app.txt"), "app is here\n").unwrap();
        let hits = find_in_workspace(root, "app", 10).unwrap();
        let h = hit(&hits, "app.txt").expect("the file both named and holding it");
        assert_eq!(h.matched(), Matched::Both(1));
    }

    #[test]
    fn what_answered_is_read_off_the_lines_never_stated_separately() {
        // A stored mark could disagree with `lines` and print `L99` over a preview opened at 2.
        // Deriving it makes that unrepresentable: build the hit, ask how it answered.
        let h = Hit {
            path: "x".into(),
            lines: vec![2, 4],
            named: true,
        };
        assert_eq!(
            h.matched(),
            Matched::Both(2),
            "the first line, which is where it opens"
        );
        let h = Hit {
            path: "x".into(),
            lines: Vec::new(),
            named: true,
        };
        assert_eq!(h.matched(), Matched::Name);
    }

    #[test]
    fn a_word_per_way_it_answered() {
        assert_eq!(Matched::Name.label().as_deref(), Some("N"));
        assert_eq!(Matched::Line(12).label().as_deref(), Some("L12"));
        assert_eq!(Matched::Both(12).label().as_deref(), Some("N,L12"));
        // Nothing to say is drawn as nothing, not as a placeholder read as a measurement.
        assert_eq!(Matched::Unknown.label(), None);
    }

    #[test]
    fn a_limit_caps_the_hits() {
        let dir = tree();
        assert_eq!(find_in_workspace(dir.path(), "app", 1).unwrap().len(), 1);
    }
}

/// A run of text the query matched, as byte offsets into the string it was found in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    /// First byte of the matched word.
    pub start: usize,
    /// One past its last byte.
    pub end: usize,
}

impl Span {
    /// The matched text itself.
    pub fn get<'a>(&self, text: &'a str) -> &'a str {
        &text[self.start..self.end]
    }
}

/// Which words of `text` the query matches, as spans into it.
///
/// Shorthand for parsing and then [`highlight_match`], for a caller holding the query as typed.
pub fn highlight(query: &str, text: &str, fields: &[&str]) -> Vec<Span> {
    let Ok(Some(matched)) = term(query) else {
        return Vec::new();
    };
    highlight_match(&matched, text, fields)
}

/// Which words of `text` the query matched, as spans into it.
///
/// The preview pane lights these rather than re-showing the query, so a reader sees *where* a file
/// answered. `fields` names what `text` is — `path` and `file` for a path, [`FIELD_CONTENT`] for a
/// line — and a term scoped to anything else lights nothing. That scoping is the reason this lives
/// beside the matcher instead of in the caller: `file:x` over a line of code must stay dark, and a
/// substring test cannot know that.
///
/// Words are maximal runs of letters and digits, so `src/anchor.rs` offers `src`, `anchor` and `rs`.
/// A term naming a whole path or a dotted name matches no word and lights nothing — pointing at the
/// piece the query reached is the honest answer, and the result list is where the full spelling
/// matched. Case is ignored in the decision; spans address the text as written, so the caller styles
/// the original.
///
/// A query that is not a single searchable term — a conjunction, a comparison, a field this provider
/// declines — yields no spans rather than guessing. Lighting text the query did not ask for is worse
/// than lighting none.
pub fn highlight_match(matched: &Match, text: &str, fields: &[&str]) -> Vec<Span> {
    let Match::Term {
        field,
        function,
        parts,
    } = matched;
    // Scoped to a field this text is not: the query asked about something else, and answering about
    // this would be a lie. Unscoped answers about whatever it is given.
    if matches!(field, Some(scope) if !fields.iter().any(|f| f == scope)) {
        return Vec::new();
    }
    // Lowered here once, so a word is compared against a needle in the same case; the spans still
    // point into the text as written.
    let needle = parts
        .iter()
        .map(|p| match p {
            Part::Text(t) => t.to_lowercase(),
            Part::Any => "*".to_string(),
        })
        .collect::<String>();
    let wild = parts.iter().any(|p| matches!(p, Part::Any));
    let lit: Vec<Span> = words(text)
        .into_iter()
        .filter(|(_, word)| word_answers(function, word, &needle, wild))
        .map(|(span, _)| span)
        .collect();
    lit
}

/// The pieces of `text` a query can match, each with its span.
///
/// Split on every character that is not a letter, digit or underscore, so `src/anchor.rs` offers
/// `src`, `anchor` and `rs`, and a sentence offers its own words and is never itself one. The
/// underscore stays inside a word because an identifier is one: split there, `select_file` would offer
/// `select` and `file`, and no piece would ever hold the name as it is typed. Nothing longer is
/// offered: a term naming a whole path or a dotted name — `src/anchor.rs`, `anchor.rs` — names
/// something no piece of the text is, and lighting a piece for it would claim a match the query did
/// not get. Those spellings are what the *result list*'s matcher accepts, not what a reader needs
/// pointed at inside a line.
fn words(text: &str) -> Vec<(Span, &str)> {
    let mut out: Vec<(Span, &str)> = Vec::new();
    let mut start: Option<usize> = None;
    let mut end = 0;
    for (at, c) in text.char_indices() {
        if c.is_alphanumeric() || c == '_' {
            start.get_or_insert(at);
            end = at + c.len_utf8();
        } else if let Some(from) = start.take() {
            out.push((Span { start: from, end }, &text[from..end]));
        }
    }
    if let Some(from) = start {
        out.push((Span { start: from, end }, &text[from..end]));
    }
    out
}

/// Whether one candidate answers the term.
///
/// `=` wants the candidate entire; a wildcard is containment over the runs it separates; a plain
/// term wants the candidate to hold it. Holding means *as spelled*: `anchor` reaches inside
/// `anchor.rs`, but `anchor.rs` names a dotted name this candidate does not spell and must pass —
/// another candidate, or the path offered whole, answers it if anything does. Without that, a
/// substring rule would light `anchor` for a query asking about a different file.
fn word_answers(function: &Function, word: &str, needle: &str, wild: bool) -> bool {
    let word = word.to_lowercase();
    match (function, wild) {
        (_, true) => contains_in_order(&word, needle),
        (Function::Equals, false) => word == needle,
        (Function::Matches, false) => word.contains(needle),
    }
}

/// Whether `word` holds `needle`'s literal runs, split on `*`, in order.
fn contains_in_order(word: &str, needle: &str) -> bool {
    let mut rest = word;
    for run in needle.split('*').filter(|r| !r.is_empty()) {
        match rest.find(run) {
            Some(at) => rest = &rest[at + run.len()..],
            None => return false,
        }
    }
    true
}

#[cfg(test)]
mod highlight_tests {
    use super::*;

    /// The words `query` matches in `text`, as the text itself — what a reader would see lit.
    fn lit(query: &str, text: &str, fields: &[&str]) -> Vec<String> {
        highlight(query, text, fields)
            .iter()
            .map(|s| s.get(text).to_string())
            .collect()
    }

    const CONTENT: &[&str] = &["content"];
    const FILES: &[&str] = &["path", "file"];

    #[test]
    fn a_bare_term_lights_the_words_holding_it() {
        assert_eq!(lit("anchor", "the anchor holds", CONTENT), ["anchor"]);
    }

    #[test]
    fn spans_point_at_the_text_as_written() {
        // Case is ignored in the decision, kept in the span, so the caller styles the original.
        assert_eq!(lit("ANCHOR", "the Anchor holds", CONTENT), ["Anchor"]);
    }

    #[test]
    fn a_term_scoped_elsewhere_lights_nothing() {
        // `file:` asks about a name. Told this text is content, the honest answer is nothing —
        // falling back to unscoped would light what the query specifically did not ask for.
        assert!(lit("file:anchor", "the anchor holds", CONTENT).is_empty());
        assert_eq!(lit("file:anchor", "src/anchor.rs", FILES), ["anchor"]);
    }

    #[test]
    fn an_unknown_field_lights_nothing() {
        assert!(lit("subject:anchor", "the anchor holds", CONTENT).is_empty());
    }

    #[test]
    fn an_unscoped_term_answers_whatever_it_is_given() {
        assert_eq!(lit("anchor", "src/anchor.rs", FILES), ["anchor"]);
        assert_eq!(lit("anchor", "the anchor holds", CONTENT), ["anchor"]);
    }

    #[test]
    fn a_path_offers_its_parts_and_its_whole_spelling() {
        // A path is read three ways, so a term finds it however it was written.
        assert_eq!(lit("src", "src/anchor.rs", FILES), ["src"]);
        // A term naming a whole path or a dotted name matches no *piece* of the text, so it lights
        // nothing here; that spelling is what the result list accepts, not what a reader needs
        // pointed at inside a line.
        assert!(lit("anchor.rs", "src/anchor.rs", FILES).is_empty());
        assert!(lit("src/anchor.rs", "src/anchor.rs", FILES).is_empty());
        // A wildcard is containment over the runs it separates, so `*anchor*` reaches the piece the
        // term landed on. `*anchor.rs` asks for the dotted name and finds no piece spelling it.
        assert_eq!(lit("*anchor*", "src/anchor.rs", FILES), ["anchor"]);
    }

    #[test]
    fn a_listed_content_hit_actually_holds_the_term_on_a_line() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(root)
            .status()
            .unwrap();
        // A line where the term is only part of a word, and a line where it stands alone.
        std::fs::write(
            root.join("mixed.rs"),
            "fn anchorage() {}\nlet anchor = 1;\nfn anchor() {}\n",
        )
        .unwrap();
        for q in ["anchor", "content=anchor", "content:anch*"] {
            let hits = find_in_workspace(root, q, 10).unwrap();
            let hit = hits
                .iter()
                .find(|h| h.path() == "mixed.rs")
                .unwrap_or_else(|| panic!("{q}: mixed.rs not listed at all"));
            // Whatever the list claims, the lines it names must answer on their own.
            let body = std::fs::read_to_string(root.join("mixed.rs")).unwrap();
            let lines: Vec<&str> = body.lines().collect();
            for n in &hit.lines {
                let line = &lines[n - 1];
                assert!(
                    !highlight(q, line, &[FIELD_CONTENT]).is_empty(),
                    "{q}: lists {line:?} as an answer but highlights nothing in it"
                );
            }
        }
    }

    #[test]
    fn equals_demands_the_word_entire() {
        assert!(lit("content=anchor", "the anchorage", CONTENT).is_empty());
        assert_eq!(lit("content=anchor", "the anchor", CONTENT), ["anchor"]);
    }

    #[test]
    fn a_plain_term_is_satisfied_by_a_word_holding_it() {
        assert_eq!(lit("anchor", "the anchorage", CONTENT), ["anchorage"]);
    }

    #[test]
    fn a_wildcard_is_containment_over_the_runs_it_separates() {
        assert_eq!(lit("content:app*", "apples and pears", CONTENT), ["apples"]);
        assert_eq!(lit("content:*ears", "apples and pears", CONTENT), ["pears"]);
        assert_eq!(
            lit("content:*appl*", "apples and pears", CONTENT),
            ["apples"]
        );
        // A gap the term did not write is not crossed: the word is `crab`, and `app` anchored at
        // its start does not reach it.
        assert!(lit("content:app*", "crab", CONTENT).is_empty());
    }

    #[test]
    fn a_bare_wildcard_lights_nothing() {
        // `*` matches every word, so honouring it would light the whole line.
        assert!(lit("content:*", "anything at all", CONTENT).is_empty());
        assert!(lit("*", "anything at all", CONTENT).is_empty());
    }

    #[test]
    fn a_query_that_cannot_be_read_lights_nothing() {
        for query in ["", "one two", "a & b", "!x", "size>100"] {
            assert!(
                lit(query, "anything at all", CONTENT).is_empty(),
                "{query} lit something"
            );
        }
    }

    #[test]
    fn a_negated_term_lights_nothing_and_leaves_its_neighbour_dark() {
        // Only one term survives a parse to here, so `alpha AND !beta` declines as a shape and
        // nothing lights. Lighting `alpha` alone would suggest the query asked for it.
        assert!(lit("alpha AND !beta", "alpha then beta", CONTENT).is_empty());
    }

    #[test]
    fn spans_are_in_order_and_do_not_overlap() {
        // `an*` is a prefix, so it takes `and` too — correct, and the reason a prefix query lights a
        // busy line.
        let text = "anchors and anchors";
        let spans = highlight("content:an*", text, CONTENT);
        assert_eq!(
            spans.iter().map(|s| s.get(text)).collect::<Vec<_>>(),
            ["anchors", "and", "anchors"]
        );
        assert!(spans.windows(2).all(|w| w[0].end <= w[1].start));
    }

    #[test]
    fn a_path_lights_the_piece_a_term_reached_and_never_the_whole_line() {
        // The temptation is to widen a hit to the whole path because that reads nicer. It also
        // claims the query matched `src/anchor.rs` when it matched `anchor`.
        let text = "src/anchor.rs";
        assert_eq!(
            highlight("anchor", text, FILES),
            vec![Span { start: 4, end: 10 }]
        );
        assert_eq!(
            highlight("src", text, FILES),
            vec![Span { start: 0, end: 3 }]
        );
    }

    #[test]
    fn non_ascii_words_light_too() {
        assert_eq!(lit("couleur", "la couleur bleue", CONTENT), ["couleur"]);
        assert_eq!(lit("café", "un café crème", CONTENT), ["café"]);
    }

    #[test]
    fn a_word_appearing_twice_lights_both_times() {
        assert_eq!(
            lit("anchor", "anchor at the anchor", CONTENT),
            ["anchor", "anchor"]
        );
    }
}
