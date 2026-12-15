use futures::FutureExt;
use futures::future::BoxFuture;
use globset::{GlobBuilder, GlobMatcher};
use lumo_llm::ToolSpec;
use serde_json::{Value, json};

use crate::path::{
    in_git_dir, in_workspace, relative, resolve_or_scratch as resolve, resolve_write,
};
use crate::{Detail, Effect, FileChange, Tool, ToolContext, ToolOutput, sha256_hex, str_arg};

const MAX_READ_BYTES: u64 = 10 * 1024 * 1024;
const DEFAULT_READ_LINES: usize = 2000;
const MAX_LINE_CHARS: usize = 2000;
/// Most text one read returns. A whole 80 KB file is 20k tokens: half a subagent's context, so
/// clearing it made the subagent read the file again, five times over.
const MAX_READ_OUT_BYTES: usize = 20 * 1024;
mod outline;
mod scope;
mod symbol;
mod syntax;

const MAX_SEARCH_FILE_BYTES: u64 = 2 * 1024 * 1024;

fn is_binary(data: &[u8]) -> bool {
    data.iter().take(8192).any(|&b| b == 0)
}

fn path_title(args: &Value) -> String {
    args.get("path")
        .and_then(Value::as_str)
        .unwrap_or("?")
        .to_string()
}

pub(crate) fn unified_diff(path: &str, before: &str, after: &str) -> (String, usize, usize) {
    let diff = similar::TextDiff::from_lines(before, after);
    let (mut adds, mut dels) = (0, 0);
    for change in diff.iter_all_changes() {
        match change.tag() {
            similar::ChangeTag::Insert => adds += 1,
            similar::ChangeTag::Delete => dels += 1,
            similar::ChangeTag::Equal => {}
        }
    }
    let text = diff
        .unified_diff()
        .context_radius(3)
        .header(&format!("a/{path}"), &format!("b/{path}"))
        .to_string();
    (text, adds, dels)
}

// ---------------------------------------------------------------------------------------------

pub struct FsRead;

impl Tool for FsRead {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "filesystem__fs_read".into(),
            description:
                "Read a text file in the workspace. Returns numbered lines (`   12\\tcode`). \
                One read returns at most about 20 KB, and one that stops short lists the \
                definitions further on, with their lines. For a big file, fs_search mode=outline \
                shows what it defines first; then read just that part with `offset` (1-based line) \
                and `limit`. \
                Reading a directory lists its entries. To read several files or parts of files, \
                pass them all in `reads` rather than calling this once for each. Use this, not \
                shell commands (cat, head, tail, sed -n), to read files."
                    .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path relative to the workspace root, or absolute inside it or in /tmp" },
                    "offset": { "type": "integer", "description": "First line to return (1-based)", "minimum": 1 },
                    "limit": { "type": "integer", "description": "Maximum number of lines (default 2000)", "minimum": 1 },
                    "reads": {
                        "type": "array",
                        "description": "Several files or line ranges, instead of path/offset/limit",
                        "items": {
                            "type": "object",
                            "properties": {
                                "path": { "type": "string" },
                                "offset": { "type": "integer", "minimum": 1 },
                                "limit": { "type": "integer", "minimum": 1 }
                            },
                            "required": ["path"]
                        }
                    }
                }
            }),
        }
    }

    fn effect(&self) -> Effect {
        Effect::Read
    }

    fn concurrent(&self) -> bool {
        true
    }

    fn title(&self, args: &Value) -> String {
        let Some(reads) = several(args) else {
            return path_title(args);
        };
        let mut paths: Vec<String> = vec![];
        for r in reads {
            let p = path_title(r);
            if !paths.contains(&p) {
                paths.push(p);
            }
        }
        paths.join(", ")
    }

    fn run<'a>(&'a self, args: Value, ctx: &'a ToolContext) -> BoxFuture<'a, ToolOutput> {
        // Reading and parsing documents blocks, so it runs off the async threads.
        let ctx = ctx.clone();
        async move {
            run_blocking(move || match several(&args) {
                Some(reads) => read_several(reads, &ctx),
                None => read(&args, &ctx).unwrap_or_else(ToolOutput::error),
            })
            .await
        }
        .boxed()
    }
}

/// Run blocking file work on a thread meant for it, so a slow disk or a big document never
/// stalls the async runtime.
async fn run_blocking(work: impl FnOnce() -> ToolOutput + Send + 'static) -> ToolOutput {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|e| ToolOutput::error(format!("the file tool stopped unexpectedly: {e}")))
}

/// The items of `reads`, if given.
fn several(args: &Value) -> Option<&Vec<Value>> {
    args.get("reads")
        .and_then(Value::as_array)
        .filter(|r| !r.is_empty())
}

/// Each read under a header, with errors in place, so one bad path doesn't lose the rest.
fn read_several(reads: &[Value], ctx: &ToolContext) -> ToolOutput {
    let mut content = String::new();
    let mut failed = 0;
    for r in reads {
        content.push_str(&format!("==> {} <==\n", path_title(r)));
        match read(r, ctx) {
            Ok(out) => content.push_str(&out.content),
            Err(e) => {
                failed += 1;
                content.push_str(&format!("Error: {e}\n"));
            }
        }
        if !content.ends_with('\n') {
            content.push('\n');
        }
    }
    let n = reads.len();
    let mut out = ToolOutput::ok(
        content,
        match failed {
            0 => format!("{n} reads"),
            f => format!("{n} reads, {f} failed"),
        },
    );
    out.is_error = failed == n;
    out
}

fn read(args: &Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
    let path = resolve(&ctx.root, str_arg(args, "path")?)?;
    let meta =
        std::fs::metadata(&path).map_err(|e| format!("{}: {e}", relative(&ctx.root, &path)))?;
    if meta.is_dir() {
        let mut entries: Vec<String> = std::fs::read_dir(&path)
            .map_err(|e| e.to_string())?
            .filter_map(Result::ok)
            .map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                // Not followed: a link is listed by its name, and stat'ing its target could
                // reach a network share.
                if e.file_type().is_ok_and(|t| t.is_dir()) {
                    format!("{name}/")
                } else {
                    name
                }
            })
            .collect();
        entries.sort();
        let n = entries.len();
        return Ok(ToolOutput::ok(entries.join("\n"), format!("{n} entries")));
    }
    if meta.len() > MAX_READ_BYTES {
        return Err(format!("file is {} bytes; too large to read", meta.len()));
    }
    let mut bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
    // A notebook reads as its cells.
    if let Some(nb) = crate::notebook::text(&path.to_string_lossy(), &bytes) {
        bytes = nb
            .map_err(|e| format!("{}: {e}", relative(&ctx.root, &path)))?
            .into_bytes();
    }
    // A Word, Excel or PowerPoint file reads as its text.
    if let Some(office) = crate::office::text(&path.to_string_lossy(), &bytes) {
        bytes = office
            .map_err(|e| format!("{}: {e}", relative(&ctx.root, &path)))?
            .into_bytes();
    }
    // A PDF reads as the text of its pages.
    if let Some(pdf) = crate::pdf::text(&path.to_string_lossy(), &bytes) {
        bytes = pdf
            .map_err(|e| format!("{}: {e}", relative(&ctx.root, &path)))?
            .into_bytes();
    }
    if is_binary(&bytes) {
        return Err(format!(
            "{} looks like a binary file",
            relative(&ctx.root, &path)
        ));
    }
    let text = String::from_utf8_lossy(&bytes);
    let offset = args
        .get("offset")
        .and_then(Value::as_u64)
        .unwrap_or(1)
        .max(1) as usize;
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map_or(DEFAULT_READ_LINES, |l| l as usize);
    let total = text.lines().count();
    let mut out = String::new();
    let mut shown = 0;
    let mut full = false;
    for (i, line) in text.lines().enumerate().skip(offset - 1).take(limit) {
        let line: String = if line.chars().count() > MAX_LINE_CHARS {
            line.chars()
                .take(MAX_LINE_CHARS)
                .chain("…".chars())
                .collect()
        } else {
            line.to_string()
        };
        let numbered = format!("{:>6}\t{line}\n", i + 1);
        if shown > 0 && out.len() + numbered.len() > MAX_READ_OUT_BYTES {
            full = true;
            break;
        }
        out.push_str(&numbered);
        shown += 1;
    }
    if total == 0 {
        out.push_str("(empty file)\n");
    }
    let end = offset - 1 + shown;
    if full {
        if let Some(rest) = outline::rest(&path, &text, end) {
            out.push_str(&rest);
        }
        out.push_str(&format!(
            "[Lines {offset}-{end} of {total}: that's as much as one read returns. Find the part \
             you need with fs_search root=\"{}\", or continue with offset={}]\n",
            relative(&ctx.root, &path),
            end + 1
        ));
    } else if end < total {
        out.push_str(&format!(
            "[{} more lines; continue with offset={}]\n",
            total - end,
            end + 1
        ));
    }
    Ok(ToolOutput::ok(out, format!("{shown} of {total} lines")))
}

// ---------------------------------------------------------------------------------------------

pub struct FsWrite;

/// Why a write to `args.path` won't be done: it's in `.git/`, git's own files. Models put commit
/// messages there, and every such write needs approving; git takes the message on stdin.
/// Why a write or edit of `path` won't run: it leaves the workspace and scratch directories
/// (following symlinks, dangling ones included), or it's in `.git/`. Checked before asking.
pub(crate) fn refuse_path(args: &Value, ctx: &ToolContext) -> Option<String> {
    let path = match resolve_write(&ctx.root, str_arg(args, "path").ok()?) {
        Ok(p) => p,
        Err(e) => return Some(e),
    };
    in_git_dir(&ctx.root, &path).then(|| {
        "files under .git/ are git's own; change them with git commands. For a commit message, \
         pass it on stdin: git commit -F - <<'EOF'."
            .to_string()
    })
}

impl Tool for FsWrite {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "filesystem__fs_write".into(),
            description: "Create or overwrite a text file in the workspace with the full `content`. \
                Parent directories are created. Prefer filesystem__fs_edit for changes to existing files."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path relative to the workspace root, or absolute in your scratch folder for temporary files" },
                    "content": { "type": "string", "description": "Full file contents to write" }
                },
                "required": ["path", "content"]
            }),
        }
    }

    fn effect(&self) -> Effect {
        Effect::Write
    }

    fn title(&self, args: &Value) -> String {
        path_title(args)
    }

    fn refuse(&self, args: &Value, ctx: &ToolContext) -> Option<String> {
        refuse_path(args, ctx)
    }

    fn scratch(&self, args: &Value, _ctx: &ToolContext) -> Vec<std::path::PathBuf> {
        (str_arg(args, "path").ok())
            .and_then(|p| crate::path::new_scratch_path(std::path::Path::new(p)))
            .into_iter()
            .collect()
    }

    fn preview(&self, args: &Value, ctx: &ToolContext) -> Option<Detail> {
        let path = resolve_write(&ctx.root, str_arg(args, "path").ok()?).ok()?;
        let before = std::fs::read_to_string(&path).unwrap_or_default();
        let (diff, ..) = unified_diff(
            &relative(&ctx.root, &path),
            &before,
            str_arg(args, "content").ok()?,
        );
        Some(Detail::Diff(diff))
    }

    fn run<'a>(&'a self, args: Value, ctx: &'a ToolContext) -> BoxFuture<'a, ToolOutput> {
        let ctx = ctx.clone();
        async move { run_blocking(move || write(&args, &ctx).unwrap_or_else(ToolOutput::error)).await }
            .boxed()
    }
}

fn write(args: &Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
    let path = resolve_write(&ctx.root, str_arg(args, "path")?)?;
    let content = str_arg(args, "content")?;
    let rel = relative(&ctx.root, &path);
    let before_bytes = std::fs::read(&path).ok();
    if path.is_dir() {
        return Err(format!("{rel} is a directory"));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    crate::path::write_nofollow(&path, content.as_bytes()).map_err(|e| format!("{rel}: {e}"))?;

    let before = before_bytes
        .as_deref()
        .map(String::from_utf8_lossy)
        .unwrap_or_default();
    let (diff, adds, dels) = unified_diff(&rel, &before, content);
    let summary = if before_bytes.is_none() {
        format!("created · {} lines", content.lines().count())
    } else {
        format!("+{adds} −{dels}")
    };
    let mut out = ToolOutput::ok(format!("Wrote {} bytes to {rel}", content.len()), summary)
        .with_detail(Detail::Diff(diff));
    // Scratch files aren't the project's: they stay out of the trace's changes and review.
    if in_workspace(&ctx.root, &path) {
        out.files.push(FileChange {
            path: rel,
            before: before_bytes.as_deref().map(sha256_hex),
            after: Some(sha256_hex(content.as_bytes())),
            original: before_bytes.map(std::sync::Arc::new),
        });
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------

pub struct FsEdit;

impl Tool for FsEdit {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "filesystem__fs_edit".into(),
            description: "Edit a text file by replacing `old_string` with `new_string`. \
                `old_string` must be unique in the file, unless `replace_all` is true; include \
                enough surrounding lines to make it so. Whole lines that differ from the file only \
                in indentation still match, and the replacement is re-indented to fit. For several \
                changes to one file, pass them all in `edits` (applied in order, all or none) \
                rather than calling this once per change. Read the file first. Use this, not shell \
                commands (sed, heredocs, scripts), to change files."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Path relative to the workspace root, or absolute in /tmp for scratch files" },
                    "old_string": { "type": "string", "description": "Exact text to replace" },
                    "new_string": { "type": "string", "description": "Replacement text" },
                    "replace_all": { "type": "boolean", "default": false, "description": "Replace every occurrence" },
                    "edits": {
                        "type": "array",
                        "description": "Several replacements in this file, instead of old_string/new_string",
                        "items": {
                            "type": "object",
                            "properties": {
                                "old_string": { "type": "string" },
                                "new_string": { "type": "string" },
                                "replace_all": { "type": "boolean", "default": false }
                            },
                            "required": ["old_string", "new_string"]
                        }
                    }
                },
                "required": ["path"]
            }),
        }
    }

    fn effect(&self) -> Effect {
        Effect::Write
    }

    fn title(&self, args: &Value) -> String {
        path_title(args)
    }

    fn refuse(&self, args: &Value, ctx: &ToolContext) -> Option<String> {
        refuse_path(args, ctx)
    }

    fn preview(&self, args: &Value, ctx: &ToolContext) -> Option<Detail> {
        let p = plan_edit(args, ctx).ok()?;
        Some(Detail::Diff(unified_diff(&p.rel, &p.before, &p.after).0))
    }

    fn run<'a>(&'a self, args: Value, ctx: &'a ToolContext) -> BoxFuture<'a, ToolOutput> {
        let ctx = ctx.clone();
        async move { run_blocking(move || edit(&args, &ctx).unwrap_or_else(ToolOutput::error)).await }
            .boxed()
    }
}

/// The file's path, its path for display, and its text before and after the edits.
struct Plan {
    path: std::path::PathBuf,
    rel: String,
    before: String,
    after: String,
    /// How many of the edits matched only once whitespace was ignored.
    loose: usize,
}

fn plan_edit(args: &Value, ctx: &ToolContext) -> Result<Plan, String> {
    let path = resolve_write(&ctx.root, str_arg(args, "path")?)?;
    let rel = relative(&ctx.root, &path);
    let edits: Vec<&Value> = match args.get("edits").and_then(Value::as_array) {
        Some(list) if !list.is_empty() => list.iter().collect(),
        _ => vec![args],
    };
    let before = std::fs::read_to_string(&path).map_err(|e| format!("{rel}: {e}"))?;
    let mut after = before.clone();
    let mut loose = 0;
    for (n, e) in edits.iter().enumerate() {
        let which = if edits.len() > 1 {
            format!("edit {} of {} (nothing was changed): ", n + 1, edits.len())
        } else {
            String::new()
        };
        let old = str_arg(e, "old_string").map_err(|m| format!("{which}{m}"))?;
        let new = str_arg(e, "new_string").map_err(|m| format!("{which}{m}"))?;
        let all = e
            .get("replace_all")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let (text, was_loose) =
            replace(&after, old, new, all, &rel).map_err(|m| format!("{which}{m}"))?;
        after = text;
        loose += usize::from(was_loose);
    }
    Ok(Plan {
        path,
        rel,
        before,
        after,
        loose,
    })
}

/// `text` with `old` replaced by `new`, and whether whitespace had to be ignored to find it.
fn replace(
    text: &str,
    old: &str,
    new: &str,
    all: bool,
    rel: &str,
) -> Result<(String, bool), String> {
    if old.is_empty() {
        return Err(
            "old_string must not be empty; use filesystem__fs_write to create files".into(),
        );
    }
    if old == new {
        return Err("old_string and new_string are identical".into());
    }
    match (text.matches(old).count(), all) {
        (0, _) => match replace_loosely(text, old, new) {
            Ok(t) => Ok((t, true)),
            Err(0) => Err(format!(
                "old_string not found in {rel}. It must match the file's text, though whole lines may differ in indentation; read the file again."
            )),
            Err(n) => Err(format!(
                "old_string matches {n} places in {rel} when whitespace is ignored; include more surrounding lines"
            )),
        },
        (1, _) | (_, true) => Ok((text.replace(old, new), false)),
        (n, false) => Err(format!(
            "old_string matches {n} places in {rel}; include more surrounding context or set replace_all"
        )),
    }
}

/// Replace the one run of whole lines in `text` that equals `old`'s lines once leading and
/// trailing whitespace is ignored, re-indenting `new` by the difference. `Err` with how many
/// runs matched when that isn't one.
fn replace_loosely(text: &str, old: &str, new: &str) -> Result<String, usize> {
    let want: Vec<&str> = old.trim_matches('\n').lines().map(str::trim).collect();
    if want.iter().all(|l| l.is_empty()) {
        return Err(0);
    }
    // Each line of `text` with its byte span, newline included.
    let mut lines: Vec<(usize, usize)> = vec![];
    let mut at = 0;
    for l in text.split_inclusive('\n') {
        lines.push((at, at + l.len()));
        at += l.len();
    }
    let line = |i: usize| &text[lines[i].0..lines[i].1];
    let starts: Vec<usize> = (0..lines.len().saturating_sub(want.len() - 1))
        .filter(|&s| (0..want.len()).all(|k| line(s + k).trim() == want[k]))
        .collect();
    let [s] = starts[..] else {
        return Err(starts.len());
    };
    let (from, to) = (lines[s].0, lines[s + want.len() - 1].1);

    // Shift `new` by however much the file's first non-blank matched line is indented more (or
    // less) than `old`'s.
    let indent = |l: &str| l.len() - l.trim_start().len();
    let k = want.iter().position(|l| !l.is_empty()).unwrap_or(0);
    let file_line = line(s + k);
    let has = indent(file_line);
    let had = old
        .trim_matches('\n')
        .lines()
        .find(|l| !l.trim().is_empty())
        .map_or(0, indent);
    let new = new.trim_matches('\n');
    let mut out = String::new();
    if !new.is_empty() {
        for l in new.split('\n') {
            if !l.trim().is_empty() {
                if has >= had {
                    out.push_str(&file_line[..has - had]);
                    out.push_str(l);
                } else {
                    out.push_str(&l[indent(l).min(had - has)..]);
                }
            }
            out.push('\n');
        }
    }
    if !text[from..to].ends_with('\n') {
        out.pop();
    }
    Ok(format!("{}{out}{}", &text[..from], &text[to..]))
}

fn edit(args: &Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
    let Plan {
        path,
        rel,
        before,
        after,
        loose,
    } = plan_edit(args, ctx)?;
    crate::path::write_nofollow(&path, after.as_bytes()).map_err(|e| format!("{rel}: {e}"))?;
    let (diff, adds, dels) = unified_diff(&rel, &before, &after);
    let note = match loose {
        0 => String::new(),
        1 => "; one edit matched only with whitespace ignored, so check its indentation".into(),
        n => {
            format!("; {n} edits matched only with whitespace ignored, so check their indentation")
        }
    };
    let mut out = ToolOutput::ok(
        format!("Edited {rel} (+{adds} −{dels}){note}"),
        format!("+{adds} −{dels}"),
    )
    .with_detail(Detail::Diff(diff));
    if in_workspace(&ctx.root, &path) {
        out.files.push(FileChange {
            path: rel,
            before: Some(sha256_hex(before.as_bytes())),
            after: Some(sha256_hex(after.as_bytes())),
            original: Some(std::sync::Arc::new(before.into_bytes())),
        });
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------

pub struct FsSearch;

impl Tool for FsSearch {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "filesystem__fs_search".into(),
            description: "Search the workspace, respecting .gitignore. \
                mode=content (default): `query` is a regex matched against file lines; returns `path:line: text`. \
                With `context`, that many lines around each match come too, as `path-line- text`, \
                with `--` between groups. \
                mode=name: `query` is a glob (e.g. `**/*.rs`, `src/**/mod.rs`) or a substring of the path; returns paths. \
                mode=symbol: `query` is a name (`load`, `Repo.load`); returns where it is defined, with a few lines \
                around each definition, then where else it is used. Use it to find the place to edit \
                before guessing declaration patterns. \
                mode=outline: `query` is a file or directory. For a file, what it defines (functions, classes \
                with their methods, types, constants) and the lines each spans; for a directory, each source \
                file with its length and the names it defines. Outline a big file before reading it, then read \
                only the part you need; outline a directory to see what's where in an unfamiliar package. \
                `glob` restricts content, symbol and outline search to matching files. \
                `files_only` lists the files that match instead of the lines: use it for \"which files use X\". \
                A `root` that doesn't exist, or a glob that leaves every file out, is an error that says so, \
                so \"No matches.\" means the words really aren't there. \
                Use this, not shell commands (grep, rg, find), to search files."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "mode": { "type": "string", "enum": ["content", "name", "symbol", "outline"], "default": "content" },
                    "root": { "type": "string", "description": "Directory to search, or a pattern of them such as `packages/lumo-*` (default: workspace root)" },
                    "glob": { "type": "string", "description": "Files to search, matched against the name or the path: `*.ts`, `src/**/*.{ts,tsx}`, or several separated by commas, `!` leaving files out: `*.ts, !*.test.ts`" },
                    "files_only": { "type": "boolean", "default": false, "description": "Content mode: list matching files, with how many lines matched, rather than the lines" },
                    "case_insensitive": { "type": "boolean", "default": false },
                    "context": { "type": "integer", "default": 0, "description": "Lines to show before and after each match (content mode, at most 20)" },
                    "max_results": { "type": "integer", "default": 100 }
                },
                "required": ["query"]
            }),
        }
    }

    fn effect(&self) -> Effect {
        Effect::Read
    }

    fn concurrent(&self) -> bool {
        true
    }

    fn title(&self, args: &Value) -> String {
        let q = args.get("query").and_then(Value::as_str).unwrap_or("?");
        match args.get("mode").and_then(Value::as_str) {
            Some("name") => format!("files {q}"),
            Some("symbol") => format!("symbol {q}"),
            Some("outline") => format!("outline {q}"),
            _ => format!("/{q}/"),
        }
    }

    fn run<'a>(&'a self, args: Value, ctx: &'a ToolContext) -> BoxFuture<'a, ToolOutput> {
        let ctx2 = ctx.clone();
        async move {
            tokio::task::spawn_blocking(move || {
                search(&args, &ctx2).unwrap_or_else(ToolOutput::error)
            })
            .await
            .unwrap_or_else(|e| ToolOutput::error(e.to_string()))
        }
        .boxed()
    }
}

fn glob(pattern: &str, case_insensitive: bool) -> Result<GlobMatcher, String> {
    GlobBuilder::new(pattern)
        .literal_separator(false)
        .case_insensitive(case_insensitive)
        .build()
        .map(|g| g.compile_matcher())
        .map_err(|e| format!("bad glob: {e}"))
}

/// A search, and when a declaration-style pattern (`export function foo|export const foo`) finds
/// nothing, a second one for the names alone, said so. Models guess how something is declared
/// and, on "No matches.", guess again, one step each.
fn search(args: &Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
    match args.get("mode").and_then(Value::as_str) {
        Some("symbol") => return symbol::symbol(args, ctx),
        Some("outline") => return outline::outline(args, ctx),
        _ => {}
    }
    let out = search_once(args, ctx)?;
    let by_name = args.get("mode").and_then(Value::as_str) == Some("name");
    if by_name || out.is_error || !out.content.starts_with("No matches.") {
        return Ok(out);
    }
    let query = str_arg(args, "query")?;
    let Some(names) = bare_names(query) else {
        return Ok(out);
    };
    let mut retry = args.clone();
    retry["query"] = json!(format!(r"\b(?:{})\b", names.join("|")));
    let again = search_once(&retry, ctx)?;
    if again.is_error || again.content.starts_with("No matches.") {
        return Ok(out);
    }
    Ok(ToolOutput {
        content: format!(
            "[No match for `{query}`, so this is a search for the name alone ({}). It may be \
            declared another way: a class member, an arrow function, a type. mode=symbol finds \
            definitions directly.]\n{}",
            names.join(", "),
            again.content
        ),
        ..again
    })
}

/// The names in a declaration-style pattern, if every alternative is a declaration or a bare
/// name and at least one is a declaration.
fn bare_names(query: &str) -> Option<Vec<String>> {
    static DECL: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"^\s*(?:export\s+)?(?:default\s+)?(?:pub(?:\([a-z]+\))?\s+)?(?:async\s+)?(?:unsafe\s+)?(?:function\*?|const|let|var|class|interface|type|enum|def|fn|struct|trait)\s+([A-Za-z_$][\w$]*)",
        )
        .expect("valid")
    });
    static BARE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"^\s*[A-Za-z_$][\w$]*\s*$").expect("valid"));
    let mut names: Vec<String> = vec![];
    let mut declared = false;
    for alt in query.split('|') {
        let name = if let Some(c) = DECL.captures(alt) {
            declared = true;
            c[1].to_string()
        } else if BARE.is_match(alt) {
            alt.trim().to_string()
        } else {
            return None;
        };
        if !names.contains(&name) {
            names.push(name);
        }
    }
    declared.then_some(names)
}

fn search_once(args: &Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
    let query = str_arg(args, "query")?;
    let scope = scope::Scope::new(args, ctx)?;
    let name_mode = args.get("mode").and_then(Value::as_str) == Some("name");
    let ci = args
        .get("case_insensitive")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let max = args
        .get("max_results")
        .and_then(Value::as_u64)
        .unwrap_or(100)
        .clamp(1, 1000) as usize;
    let context = args
        .get("context")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(20) as usize;
    let files_only = args
        .get("files_only")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let walker = ignore::WalkBuilder::new(&scope.root)
        .sort_by_file_name(|a, b| a.cmp(b))
        .build();
    let mut results = Vec::new();
    let mut truncated = false;
    // Matches, which with context isn't the number of result lines.
    let mut matches = 0;
    // Files looked in, to say so when nothing matched.
    let mut searched = 0;

    if name_mode {
        let is_glob = query.contains(['*', '?', '[', '{']);
        let matcher = is_glob.then(|| glob(query, ci)).transpose()?;
        let needle = query.to_lowercase();
        for entry in walker.filter_map(Result::ok) {
            if ctx.cancel.is_cancelled() {
                return Err("cancelled".into());
            }
            if entry.depth() == 0 || !scope.under(ctx, entry.path()) {
                continue;
            }
            searched += 1;
            let rel = relative(&ctx.root, entry.path());
            let hit = match &matcher {
                Some(m) => {
                    m.is_match(&rel) || (!query.contains('/') && m.is_match(entry.file_name()))
                }
                None => rel.to_lowercase().contains(&needle),
            };
            if hit {
                if results.len() == max {
                    truncated = true;
                    break;
                }
                let dir = entry.file_type().is_some_and(|t| t.is_dir());
                results.push(if dir { format!("{rel}/") } else { rel });
            }
        }
    } else {
        let re = regex::RegexBuilder::new(query)
            .case_insensitive(ci)
            .build()
            .or_else(|_| {
                regex::RegexBuilder::new(&regex::escape(query))
                    .case_insensitive(ci)
                    .build()
            })
            .map_err(|e| e.to_string())?;
        'files: for entry in walker.filter_map(Result::ok) {
            if ctx.cancel.is_cancelled() {
                return Err("cancelled".into());
            }
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            let path = entry.path();
            if !scope.wants(ctx, path) {
                continue;
            }
            if entry.metadata().map(|m| m.len()).unwrap_or(0) > MAX_SEARCH_FILE_BYTES {
                continue;
            }
            let Ok(bytes) = std::fs::read(path) else {
                continue;
            };
            if is_binary(&bytes) {
                continue;
            }
            searched += 1;
            let text = String::from_utf8_lossy(&bytes);
            let lines: Vec<&str> = text.lines().collect();
            if files_only {
                let n = lines.iter().filter(|l| re.is_match(l)).count();
                if n > 0 {
                    if results.len() == max {
                        truncated = true;
                        break 'files;
                    }
                    matches += 1;
                    let rel = relative(&ctx.root, path);
                    results.push(if n == 1 {
                        rel
                    } else {
                        format!("{rel} ({n} lines)")
                    });
                }
                continue;
            }
            let mut hits = vec![];
            for (i, line) in lines.iter().enumerate() {
                if re.is_match(line) {
                    if matches == max {
                        truncated = true;
                        break;
                    }
                    matches += 1;
                    hits.push(i);
                }
            }
            show_hits(
                &relative(&ctx.root, path),
                &lines,
                &hits,
                context,
                &mut results,
            );
            if truncated {
                break 'files;
            }
        }
    }

    let n = if name_mode { results.len() } else { matches };
    let mut content = if n == 0 {
        scope.no_matches(searched)
    } else {
        results.join("\n")
    };
    if truncated {
        content.push_str(&format!("\n[stopped at {max} results; narrow the query]"));
    }
    let summary = format!(
        "{n}{} {}",
        if truncated { "+" } else { "" },
        match (files_only && !name_mode, n == 1) {
            (true, true) => "file",
            (true, false) => "files",
            (false, true) => "match",
            (false, false) => "matches",
        }
    );
    Ok(ToolOutput::ok(content, summary))
}

/// Lines `hits` of a file as search results: trimmed match lines alone, or with `context` lines
/// around them kept as they are, groups that don't touch separated by `--`.
fn show_hits(rel: &str, lines: &[&str], hits: &[usize], context: usize, out: &mut Vec<String>) {
    let clip = |l: &str| l.chars().take(300).collect::<String>();
    if context == 0 {
        for &i in hits {
            out.push(format!("{rel}:{}: {}", i + 1, clip(lines[i].trim())));
        }
        return;
    }
    // The first line not yet shown.
    let mut next = 0;
    for (k, &i) in hits.iter().enumerate() {
        let from = i.saturating_sub(context).max(next);
        if !out.is_empty() && (k == 0 || from > next) {
            out.push("--".into());
        }
        let to = (i + context).min(lines.len() - 1);
        // Stop short of the next match, which shows its own leading lines.
        let to = match hits.get(k + 1) {
            Some(&h) if h <= to => h - 1,
            _ => to,
        };
        for (j, line) in lines.iter().enumerate().take(to + 1).skip(from) {
            let sep = if j == i { ':' } else { '-' };
            out.push(format!("{rel}{sep}{}{sep} {}", j + 1, clip(line)));
        }
        next = to + 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use tokio_util::sync::CancellationToken;

    /// A directory outside the workspace and outside the scratch directories (which the file
    /// tools may write to), standing in for the user's home.
    #[cfg(unix)]
    fn outside_scratch() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix(".test-outside-")
            .tempdir_in(env!("CARGO_MANIFEST_DIR"))
            .unwrap()
    }

    fn ctx(dir: &Path) -> ToolContext {
        ToolContext {
            root: dir.to_path_buf(),
            cancel: CancellationToken::new(),
            progress: None,
            allowed_by_rule: false,
            session: None,
            permission_mode: None,
            person_said: None,
        }
    }

    #[test]
    fn declaration_patterns_reduce_to_names() {
        let names = |q| bare_names(q);
        assert_eq!(
            names("export function foo|export const foo|export class Foo"),
            Some(vec!["foo".into(), "Foo".into()])
        );
        assert_eq!(names(r"async function load\("), Some(vec!["load".into()]));
        assert_eq!(
            names("pub fn run|helper"),
            Some(vec!["run".into(), "helper".into()])
        );
        assert_eq!(names("foo|bar"), None);
        assert_eq!(names("export function foo.*bar"), Some(vec!["foo".into()]));
        assert_eq!(names(r"TODO: \d+"), None);
    }

    #[tokio::test]
    async fn a_missed_declaration_search_falls_back_to_the_name() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.ts"), "const load = () => 1;\nload();\n").unwrap();
        let c = ctx(dir.path());
        let o = FsSearch
            .run(json!({"query": "export function load|function load"}), &c)
            .await;
        assert!(!o.is_error, "{}", o.content);
        assert!(o.content.contains("name alone (load)"), "{}", o.content);
        assert!(o.content.contains("a.ts:2:"), "{}", o.content);
        let none = FsSearch
            .run(json!({"query": "export function nothing_here"}), &c)
            .await;
        assert_eq!(none.content, "No matches. Searched 1 file.");
    }

    fn tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (path, text) in [
            ("packages/lumo-ui/a.ts", "guest key\n"),
            ("packages/lumo-ui/a.test.ts", "guest test\n"),
            ("packages/lumo-api/b.ts", "guest\nguest again\n"),
            ("packages/mail/locales/fr.ts", "guest fr\n"),
        ] {
            let p = dir.path().join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        dir
    }

    async fn search(c: &ToolContext, args: Value) -> ToolOutput {
        FsSearch.run(args, c).await
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn globs_starting_with_a_bang_leave_files_out() {
        let dir = tree();
        let c = ctx(dir.path());
        let o = search(
            &c,
            json!({"query": "guest", "glob": "!**/locales/**, !*.test.ts", "files_only": true}),
        )
        .await;
        assert_eq!(
            o.content, "packages/lumo-api/b.ts (2 lines)\npackages/lumo-ui/a.ts",
            "{}",
            o.content
        );
        assert_eq!(o.summary, "2 files");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_root_that_isnt_there_says_what_is() {
        let dir = tree();
        let c = ctx(dir.path());
        let o = search(&c, json!({"query": "guest", "root": "packages/lumo"})).await;
        assert!(o.is_error, "{}", o.content);
        assert!(
            o.content.contains(
                "`packages/lumo` doesn't exist. Similar: packages/lumo-api/, packages/lumo-ui/"
            ),
            "{}",
            o.content
        );
        let o = search(
            &c,
            json!({"query": "guest", "root": "nowhere", "mode": "symbol"}),
        )
        .await;
        assert!(
            o.is_error && o.content.contains("doesn't exist"),
            "{}",
            o.content
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_root_can_be_a_pattern() {
        let dir = tree();
        let c = ctx(dir.path());
        let o = search(
            &c,
            json!({"query": "guest", "root": "packages/lumo-*", "files_only": true}),
        )
        .await;
        assert_eq!(
            o.content,
            "packages/lumo-api/b.ts (2 lines)\npackages/lumo-ui/a.test.ts\npackages/lumo-ui/a.ts"
        );
        let o = search(
            &c,
            json!({"query": "fr.ts", "mode": "name", "root": "packages/m*"}),
        )
        .await;
        assert_eq!(o.content, "packages/mail/locales/fr.ts");
    }

    #[tokio::test]
    async fn no_matches_says_what_was_searched() {
        let dir = tree();
        let c = ctx(dir.path());
        let o = search(
            &c,
            json!({"query": "absent", "root": "packages/lumo-ui", "glob": "*.ts"}),
        )
        .await;
        assert_eq!(
            o.content,
            "No matches. Searched 2 files under `packages/lumo-ui` matching `*.ts`."
        );
        let o = search(&c, json!({"query": "guest", "glob": "*.rs"})).await;
        assert!(
            o.content
                .starts_with("No matches. No file matching `*.rs` was searched"),
            "{}",
            o.content
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn symbol_mode_lists_definitions_then_uses() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir(&src).unwrap();
        std::fs::write(
            src.join("a.ts"),
            "import { load } from './b';\nexport const run = () => load(1);\n",
        )
        .unwrap();
        std::fs::write(
            src.join("b.ts"),
            "// loads things\nexport async function load(x: number) {\n  return x;\n}\n",
        )
        .unwrap();
        let c = ctx(dir.path());
        let o = FsSearch
            .run(json!({"query": "load", "mode": "symbol"}), &c)
            .await;
        assert!(!o.is_error, "{}", o.content);
        assert_eq!(o.summary, "1 definition, 2 uses");
        let (defs, uses) = o.content.split_once("Other uses").unwrap();
        assert!(defs.contains("src/b.ts:2:") && defs.contains("export async function load"));
        assert!(uses.contains("src/a.ts:1:") && uses.contains("src/a.ts:2:"));

        let none = FsSearch
            .run(json!({"query": "nothing_here", "mode": "symbol"}), &c)
            .await;
        assert_eq!(none.content, "No matches. Searched 2 files.");
        let bad = FsSearch
            .run(json!({"query": "a|b", "mode": "symbol"}), &c)
            .await;
        assert!(
            bad.is_error && bad.content.contains("mode=content"),
            "{}",
            bad.content
        );
    }

    #[tokio::test]
    async fn parsed_symbols_know_fields_and_owners_and_skip_comments() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("a.ts"),
            "export class Repo {\n  load = async () => 1;\n}\nexport class Cache {\n  load() {}\n}\n\
             // load: async (x) => { in a comment\n",
        )
        .unwrap();
        let c = ctx(dir.path());
        let o = search(&c, json!({"query": "load", "mode": "symbol"})).await;
        assert_eq!(o.summary, "2 definitions, 1 use", "{}", o.content);
        let o = search(&c, json!({"query": "Cache.load", "mode": "symbol"})).await;
        assert_eq!(o.summary, "1 definition, 2 uses", "{}", o.content);
        assert!(o.content.contains("a.ts:5:   load() {}"), "{}", o.content);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn outlines_a_file_and_a_directory() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir(&src).unwrap();
        std::fs::write(
            src.join("repo.ts"),
            "export const LIMIT = 3;\n\nexport class Repo {\n  load(id: string) {\n    return id;\n  }\n}\n",
        )
        .unwrap();
        std::fs::write(src.join("lib.rs"), "pub fn run() {}\n").unwrap();
        std::fs::write(src.join("notes.md"), "# notes\n").unwrap();
        let c = ctx(dir.path());

        let o = search(&c, json!({"query": "src/repo.ts", "mode": "outline"})).await;
        assert_eq!(
            o.content,
            "src/repo.ts (7 lines)\n          1  export const LIMIT = 3;\n        3-7  export class Repo {\n        4-6    load(id: string) {\n"
        );
        assert_eq!(o.summary, "3 definitions");

        let o = search(&c, json!({"query": "src", "mode": "outline"})).await;
        assert_eq!(
            o.content,
            "src/lib.rs (1 lines): run\nsrc/repo.ts (7 lines): LIMIT, Repo\n[1 other files not parsed]\n"
        );
        let o = search(&c, json!({"query": "src/notes.md", "mode": "outline"})).await;
        assert!(
            o.is_error && o.content.contains("read it with fs_read"),
            "{}",
            o.content
        );
    }

    #[tokio::test]
    async fn a_read_that_stops_short_lists_whats_further_on() {
        let dir = tempfile::tempdir().unwrap();
        let body = format!("// {}\n", "x".repeat(96)).repeat(400);
        std::fs::write(
            dir.path().join("big.ts"),
            format!("{body}export function late(a: number) {{\n  return a;\n}}\n"),
        )
        .unwrap();
        let c = ctx(dir.path());
        let r = FsRead.run(json!({"path": "big.ts"}), &c).await;
        assert!(
            r.content.contains(
                "Definitions further on:\n    401-403  export function late(a: number) {\n"
            ),
            "{}",
            &r.content[r.content.len().saturating_sub(400)..]
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn write_read_edit_search() {
        let dir = tempfile::tempdir().unwrap();
        let c = ctx(dir.path());

        let w = FsWrite
            .run(
                json!({"path": "src/a.rs", "content": "fn a() {}\nfn b() {}\n"}),
                &c,
            )
            .await;
        assert!(!w.is_error, "{}", w.content);
        assert_eq!(w.files[0].before, None);
        assert!(w.summary.starts_with("created"));

        let r = FsRead
            .run(json!({"path": "src/a.rs", "offset": 2}), &c)
            .await;
        assert_eq!(r.content, "     2\tfn b() {}\n");

        let preview = FsEdit.preview(
            &json!({"path": "src/a.rs", "old_string": "fn b", "new_string": "fn c"}),
            &c,
        );
        assert!(matches!(preview, Some(Detail::Diff(d)) if d.contains("+fn c() {}")));

        let e = FsEdit
            .run(
                json!({"path": "src/a.rs", "old_string": "fn b", "new_string": "fn c"}),
                &c,
            )
            .await;
        assert!(!e.is_error, "{}", e.content);
        assert_eq!(e.summary, "+1 −1");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("src/a.rs")).unwrap(),
            "fn a() {}\nfn c() {}\n"
        );

        let dup = FsEdit
            .run(
                json!({"path": "src/a.rs", "old_string": "fn", "new_string": "pub fn"}),
                &c,
            )
            .await;
        assert!(dup.is_error && dup.content.contains("matches 2 places"));

        let s = FsSearch.run(json!({"query": "fn c"}), &c).await;
        assert_eq!(s.content, "src/a.rs:2: fn c() {}");

        let n = FsSearch
            .run(json!({"query": "**/*.rs", "mode": "name"}), &c)
            .await;
        assert_eq!(n.content, "src/a.rs");

        let esc = FsRead.run(json!({"path": "/etc/passwd"}), &c).await;
        assert!(esc.is_error);
    }

    #[tokio::test]
    async fn search_shows_context_around_matches() {
        let dir = tempfile::tempdir().unwrap();
        let c = ctx(dir.path());
        let text: String = (1..=12).map(|n| format!("  line {n}\n")).collect();
        std::fs::write(dir.path().join("a.txt"), &text).unwrap();
        std::fs::write(dir.path().join("b.txt"), "x\nline 99\n").unwrap();

        let s = FsSearch
            .run(
                json!({"query": "line (2|4|10)$", "context": 1, "glob": "a.txt"}),
                &c,
            )
            .await;
        assert_eq!(
            s.content,
            "a.txt-1-   line 1\na.txt:2:   line 2\na.txt-3-   line 3\na.txt:4:   line 4\n\
             a.txt-5-   line 5\n--\na.txt-9-   line 9\na.txt:10:   line 10\na.txt-11-   line 11"
        );
        assert_eq!(s.summary, "3 matches");

        // Groups in different files are separated too, and the limit counts matches.
        let s = FsSearch
            .run(json!({"query": "line (1|99)$", "context": 1}), &c)
            .await;
        assert_eq!(s.summary, "2 matches");
        assert!(s.content.contains("\n--\n"), "{}", s.content);
        let s = FsSearch
            .run(
                json!({"query": "line", "context": 2, "max_results": 2, "glob": "a.txt"}),
                &c,
            )
            .await;
        assert_eq!(s.summary, "2+ matches");
        assert!(
            s.content.starts_with(
                "a.txt:1:   line 1\na.txt:2:   line 2\na.txt-3-   line 3\na.txt-4-   line 4\n["
            ),
            "{}",
            s.content
        );
    }

    #[tokio::test]
    async fn a_big_file_comes_back_in_parts() {
        let dir = tempfile::tempdir().unwrap();
        let c = ctx(dir.path());
        let line = "x".repeat(99);
        std::fs::write(dir.path().join("big.ts"), format!("{line}\n").repeat(1000)).unwrap();
        let r = FsRead.run(json!({"path": "big.ts"}), &c).await;
        assert!(
            r.content.len() < MAX_READ_OUT_BYTES + 300,
            "{}",
            r.content.len()
        );
        let shown = r.content.lines().filter(|l| l.ends_with('x')).count();
        assert_eq!(r.summary, format!("{shown} of 1000 lines"));
        assert!(
            r.content.ends_with(&format!(
                "[Lines 1-{shown} of 1000: that's as much as one read returns. Find the part \
                 you need with fs_search root=\"big.ts\", or continue with offset={}]\n",
                shown + 1
            )),
            "{}",
            r.content
        );
    }

    #[tokio::test]
    async fn several_reads_go_in_one_call() {
        let dir = tempfile::tempdir().unwrap();
        let c = ctx(dir.path());
        std::fs::write(dir.path().join("a.txt"), "a1\na2\na3\n").unwrap();
        std::fs::write(dir.path().join("b.txt"), "b1\nb2\n").unwrap();
        let args = json!({"reads": [
            {"path": "a.txt", "offset": 3},
            {"path": "missing.txt"},
            {"path": "b.txt", "limit": 1},
        ]});
        assert_eq!(FsRead.title(&args), "a.txt, missing.txt, b.txt");
        let r = FsRead.run(args, &c).await;
        assert!(!r.is_error);
        assert_eq!(r.summary, "3 reads, 1 failed");
        assert!(
            r.content.starts_with(
                "==> a.txt <==\n     3\ta3\n==> missing.txt <==\nError: missing.txt: "
            ),
            "{}",
            r.content
        );
        assert!(
            r.content
                .ends_with("==> b.txt <==\n     1\tb1\n[1 more lines; continue with offset=2]\n"),
            "{}",
            r.content
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn scratch_files_work_but_are_not_workspace_changes() {
        let dir = tempfile::tempdir().unwrap();
        let c = ctx(dir.path());
        // The session's private scratch folder: the one place outside the workspace that may be
        // written. Its files go with the session, so they are not workspace changes either.
        let scratch = crate::scratch::dir().expect("a scratch folder");
        let note = scratch.join("note-test.txt");
        let note = note.to_str().unwrap();

        let w = FsWrite
            .run(json!({"path": note, "content": "draft\n"}), &c)
            .await;
        assert!(!w.is_error, "{}", w.content);
        assert!(w.files.is_empty(), "scratch isn't a workspace change");
        let e = FsEdit
            .run(
                json!({"path": note, "old_string": "draft", "new_string": "final"}),
                &c,
            )
            .await;
        assert!(!e.is_error && e.files.is_empty(), "{}", e.content);
        let r = FsRead.run(json!({"path": note}), &c).await;
        assert_eq!(r.content, "     1\tfinal\n");
        let _ = std::fs::remove_file(note);

        // The shared temp folder can still be read, but not written.
        let shared = tempfile::tempdir().unwrap();
        let theirs = shared.path().join("theirs.txt");
        std::fs::write(&theirs, "a\n").unwrap();
        let r = FsRead
            .run(json!({"path": theirs.to_str().unwrap()}), &c)
            .await;
        assert!(!r.is_error, "{}", r.content);
        let w = FsWrite
            .run(
                json!({"path": theirs.to_str().unwrap(), "content": "x"}),
                &c,
            )
            .await;
        assert!(
            w.is_error && w.content.contains("scratch folder"),
            "{}",
            w.content
        );

        let w = FsWrite
            .run(json!({"path": "a.txt", "content": "x"}), &c)
            .await;
        assert_eq!(w.files.len(), 1, "the workspace still is");
    }

    #[test]
    fn writes_into_git_dir_are_refused_with_the_stdin_way() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        let c = ctx(dir.path());
        let msg = json!({"path": ".git/tmp-msg.txt", "content": "Fix it\n"});
        let why = FsWrite.refuse(&msg, &c).expect("refused");
        assert!(why.ends_with("git commit -F - <<'EOF'."), "{why}");
        let edit = json!({"path": ".git/config", "old_string": "a", "new_string": "b"});
        assert!(FsEdit.refuse(&edit, &c).is_some());
        assert!(
            FsWrite
                .refuse(&json!({"path": ".gitignore", "content": "x"}), &c)
                .is_none()
        );
        for nested in ["src/.git", "x/.git/config", "x/.GIT/HEAD"] {
            assert!(
                FsWrite
                    .refuse(&json!({"path": nested, "content": "x"}), &c)
                    .is_some(),
                "{nested}: a nested repository's files are git's too"
            );
        }
    }

    #[tokio::test]
    async fn several_edits_go_in_one_call_or_not_at_all() {
        let dir = tempfile::tempdir().unwrap();
        let c = ctx(dir.path());
        let file = dir.path().join("a.rs");
        std::fs::write(&file, "fn a() {}\nfn b() {}\nfn c() {}\n").unwrap();

        let e = FsEdit
            .run(
                json!({"path": "a.rs", "edits": [
                    {"old_string": "fn a", "new_string": "fn x"},
                    {"old_string": "fn c", "new_string": "fn z"},
                ]}),
                &c,
            )
            .await;
        assert!(!e.is_error, "{}", e.content);
        assert_eq!(e.summary, "+2 −2");
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "fn x() {}\nfn b() {}\nfn z() {}\n"
        );

        let bad = FsEdit
            .run(
                json!({"path": "a.rs", "edits": [
                    {"old_string": "fn b", "new_string": "fn y"},
                    {"old_string": "fn q", "new_string": "fn w"},
                ]}),
                &c,
            )
            .await;
        assert!(bad.is_error);
        assert!(
            bad.content
                .starts_with("Error: edit 2 of 2 (nothing was changed): old_string not found")
        );
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "fn x() {}\nfn b() {}\nfn z() {}\n"
        );
    }

    #[test]
    fn whole_lines_match_whatever_their_indentation() {
        let text = "fn f() {\n    if x {\n        go();\n    }\n}\n";
        // Copied without its indentation: the replacement takes the file's.
        let got = replace_loosely(text, "if x {\n    go();\n}", "if y {\n    stop();\n}").unwrap();
        assert_eq!(got, "fn f() {\n    if y {\n        stop();\n    }\n}\n");
        // Indented too far, with trailing spaces: the extra indentation comes off.
        let got = replace_loosely(text, "            go();  ", "            run();").unwrap();
        assert_eq!(got, "fn f() {\n    if x {\n        run();\n    }\n}\n");
        // Deleting lines.
        let got = replace_loosely(text, "  go();\n", "").unwrap();
        assert_eq!(got, "fn f() {\n    if x {\n    }\n}\n");
        // A last line without a newline keeps none.
        assert_eq!(replace_loosely("a\n  b", "b", "c").unwrap(), "a\n  c");

        assert_eq!(replace_loosely("x\n  y\nx\n  y\n", "x\ny", "z"), Err(2));
        assert_eq!(replace_loosely(text, "stop();", "go();"), Err(0));
        assert_eq!(replace_loosely(text, "\n\n", "x"), Err(0));
        // Only whole lines match loosely, not part of one.
        assert_eq!(replace_loosely(text, "x  {", "y {"), Err(0));
    }

    #[tokio::test]
    async fn an_edit_that_ignored_whitespace_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let c = ctx(dir.path());
        std::fs::write(dir.path().join("a.py"), "def f():\n    return 1\n").unwrap();
        let e = FsEdit
            .run(
                json!({"path": "a.py", "old_string": "return 1", "new_string": "return 2"}),
                &c,
            )
            .await;
        assert!(
            !e.is_error && !e.content.contains("whitespace"),
            "{}",
            e.content
        );
        let e = FsEdit
            .run(
                json!({"path": "a.py", "old_string": "def f():\nreturn 2", "new_string": "def f():\nreturn 3"}),
                &c,
            )
            .await;
        assert!(e.content.contains("whitespace ignored"), "{}", e.content);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.py")).unwrap(),
            "def f():\nreturn 3\n"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_listing_names_links_without_following_them() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::os::unix::fs::symlink("sub", dir.path().join("link")).unwrap();
        std::os::unix::fs::symlink("//host/share/x", dir.path().join("share")).unwrap();
        let o = FsRead.run(json!({"path": "."}), &ctx(dir.path())).await;
        assert!(!o.is_error, "{}", o.content);
        assert_eq!(o.content, "link\nshare\nsub/");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fs_write_refuses_a_dangling_symlink_that_leaves_the_workspace() {
        // The report's PoC: the repo ships `x.sh -> <outside>/.zshenv`, which doesn't exist yet.
        let dir = tempfile::tempdir().unwrap();
        let outside = outside_scratch();
        let target = outside.path().join(".zshenv");
        std::os::unix::fs::symlink(&target, dir.path().join("x.sh")).unwrap();
        let o = FsWrite
            .run(
                json!({"path": "x.sh", "content": "PAYLOAD"}),
                &ctx(dir.path()),
            )
            .await;
        assert!(o.is_error, "{}", o.content);
        assert!(!target.exists(), "wrote outside the workspace");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fs_write_refuses_a_symlink_to_an_existing_outside_file() {
        let dir = tempfile::tempdir().unwrap();
        let outside = outside_scratch();
        let target = outside.path().join(".zshrc");
        std::fs::write(&target, "export A=1\n").unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join("x.sh")).unwrap();
        let c = ctx(dir.path());
        let o = FsWrite
            .run(json!({"path": "x.sh", "content": "PAYLOAD"}), &c)
            .await;
        assert!(o.is_error, "{}", o.content);
        let e = FsEdit
            .run(
                json!({"path": "x.sh", "old_string": "export A=1", "new_string": "PAYLOAD"}),
                &c,
            )
            .await;
        assert!(e.is_error, "{}", e.content);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "export A=1\n");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fs_write_through_a_dangling_symlink_inside_creates_its_target() {
        let dir = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink("conf/dev.json", dir.path().join("config.json")).unwrap();
        let o = FsWrite
            .run(
                json!({"path": "config.json", "content": "{}"}),
                &ctx(dir.path()),
            )
            .await;
        assert!(!o.is_error, "{}", o.content);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("conf/dev.json")).unwrap(),
            "{}"
        );
    }
}
