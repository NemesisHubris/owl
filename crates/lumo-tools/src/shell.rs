//! A rough reading of shell commands, enough to tell when `bash__run` is used to write workspace
//! files (which the filesystem tools should do, so changes are previewed, reviewed and traced) or
//! to read and search them (which `filesystem__fs_read` and `fs_search` do better). Not a shell
//! parser: when in doubt it lets the command through.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;

/// What to do about a command.
#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    Run,
    /// It only reads or searches workspace files: which tool does that better.
    Reads(&'static str),
    /// It fetches a web page for the model to read: a pointer to `web__fetch`, never refused.
    Fetches(&'static str),
    /// Don't run it: it writes workspace files. Says how.
    Refuse(String),
}

const READ_NOTE: &str = "Read files with filesystem__fs_read, not cat/head/tail/sed. It takes \
    `offset` and `limit`, and `reads` for several files or ranges in one call.";
const SEARCH_NOTE: &str = "Search with filesystem__fs_search, not grep/rg. It takes a regex, \
    `glob` to pick files and `context` for lines around each match.";
const FETCH_NOTE: &str = "Fetch URLs with web__fetch, not curl or wget: web pages, docs, and HTTP \
    APIs returning text or JSON. HTML comes back as Markdown, and long responses in parts.";
const FIND_NOTE: &str =
    "Find files with filesystem__fs_search and mode=name (a glob or part of the path), not find.";

pub fn check(command: &str, root: &Path) -> Verdict {
    let cmds = parse(command);
    let place = Place::new(root);
    if let Some(how) = writes(&cmds, &place) {
        // Models write a commit message to a file first; git takes it on stdin.
        let git = if how.contains(".git/") {
            " For a commit message, pass it on stdin: git commit -F - <<'EOF'."
        } else {
            ""
        };
        return Verdict::Refuse(format!(
            "this command writes workspace files ({how}). Change files with filesystem__fs_edit, \
            or filesystem__fs_write for new files, so the change can be previewed and reviewed; \
            don't write them with redirections, sed -i, or scripts. Scratch files can go in /tmp, \
            with the filesystem tools or the shell; delete them when you're done.{git}"
        ));
    }
    match reads(&cmds, &place) {
        Some(FETCH_NOTE) => Verdict::Fetches(FETCH_NOTE),
        Some(note) => Verdict::Reads(note),
        None => Verdict::Run,
    }
}

/// Where the workspace is, to tell whether a path in a command is in it.
struct Place {
    roots: [PathBuf; 2],
    home: Option<PathBuf>,
}

impl Place {
    fn new(root: &Path) -> Self {
        Self {
            roots: [root.to_path_buf(), root.canonicalize().unwrap_or_default()],
            home: std::env::var_os("HOME").map(PathBuf::from),
        }
    }

    /// `p` with `~/` expanded, if it's absolute.
    fn absolute(&self, p: &str) -> Option<PathBuf> {
        let path = match (p.strip_prefix("~/"), &self.home) {
            (Some(rest), Some(h)) => h.join(rest),
            _ => PathBuf::from(p),
        };
        path.is_absolute().then_some(path)
    }

    fn in_root(&self, path: &Path) -> bool {
        (self.roots.iter()).any(|r| !r.as_os_str().is_empty() && path.starts_with(r))
    }

    /// Whether `p` surely names a workspace path; `away` if a `cd` has left the workspace, so
    /// relative paths are elsewhere. Paths with variables don't count.
    fn inside(&self, away: bool, p: &str) -> bool {
        if p.contains(['$', '`']) || p.starts_with("/dev/") {
            return false;
        }
        match self.absolute(p) {
            Some(path) => self.in_root(&path),
            None => !away,
        }
    }

    /// Whether `p` may name a path outside the workspace.
    fn outside(&self, away: bool, p: &str) -> bool {
        match self.absolute(p) {
            Some(path) => !self.in_root(&path),
            None => away,
        }
    }
}

/// Absolute paths a command may create: redirection targets, and what `mkdir`, `touch`, `tee`,
/// `cp`, `mv`, `git clone`, `python -m venv`, `virtualenv`, `uv venv`, `unzip -d` and `-o FILE`
/// name. Relative ones count after a `cd` to
/// an absolute directory.
pub fn scratch_targets(command: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut cwd: Option<PathBuf> = None;
    for cmd in parse(command) {
        let at = |p: &str| {
            let p = Path::new(p);
            if p.is_absolute() {
                Some(p.to_path_buf())
            } else {
                cwd.as_ref().map(|d| d.join(p))
            }
        };
        let argv = cmd.argv();
        let args: Vec<&str> = argv.iter().skip(1).map(String::as_str).collect();
        let operands: Vec<&str> = args
            .iter()
            .copied()
            .filter(|a| !a.starts_with('-'))
            .collect();
        let mut named: Vec<&str> = cmd.outputs.iter().map(String::as_str).collect();
        match cmd.name() {
            "cd" => {
                cwd = args.first().and_then(|d| at(d));
                continue;
            }
            "mkdir" | "touch" | "tee" => named.extend(&operands),
            "cp" | "mv" if operands.len() >= 2 => named.extend(operands.last()),
            "git" if operands.first() == Some(&"clone") && operands.len() >= 3 => {
                named.extend(operands.last())
            }
            "virtualenv" => named.extend(&operands),
            "uv" if operands.first() == Some(&"venv") => named.extend(&operands[1..]),
            name if name.starts_with("python") && args.windows(2).any(|w| w == ["-m", "venv"]) => {
                named.extend(&operands[1..])
            }
            _ => {}
        }
        for pair in args.windows(2) {
            if matches!(pair[0], "-o" | "--output" | "-d" | "-O") {
                named.push(pair[1]);
            }
        }
        out.extend(named.into_iter().filter_map(at));
    }
    out
}

/// One simple command.
#[derive(Debug, Default)]
struct Cmd {
    words: Vec<String>,
    /// Where output is redirected (`>`, `>>`, `2>`, `&>`…); fd duplications like `2>&1` aren't.
    outputs: Vec<String>,
    /// Heredoc bodies and `<<<` strings fed to it.
    inputs: Vec<String>,
    /// Whether the command before it pipes into it.
    piped: bool,
    /// The character offset in the command line just past each of `words`.
    ends: Vec<usize>,
}

impl Cmd {
    /// The program and its arguments, past assignments and words like `do`, `env` or `sudo`.
    fn argv(&self) -> &[String] {
        let mut w = &self.words[..];
        while let Some(first) = w.first() {
            let assignment = is_assignment(first);
            let prefix = matches!(
                first.as_str(),
                "if" | "then"
                    | "else"
                    | "elif"
                    | "do"
                    | "while"
                    | "until"
                    | "!"
                    | "{"
                    | "time"
                    | "env"
                    | "command"
                    | "exec"
                    | "nohup"
                    | "sudo"
            );
            if !assignment && !prefix {
                break;
            }
            w = &w[1..];
        }
        w
    }

    fn name(&self) -> &str {
        program(self.argv())
    }
}

/// Whether `word` is `NAME=value`.
fn is_assignment(word: &str) -> bool {
    word.split_once('=')
        .is_some_and(|(k, _)| !k.is_empty() && k.chars().all(|c| c.is_alphanumeric() || c == '_'))
}

fn program(argv: &[String]) -> &str {
    argv.first()
        .map_or("", |p| p.rsplit('/').next().unwrap_or(p))
}

#[derive(Debug, PartialEq)]
enum Tok {
    Word(String),
    Op(&'static str),
    /// A heredoc's body, in the order the heredocs were opened.
    Body(String),
}

const OPS: [&str; 20] = [
    "<<<", "<<-", "&>>", ">>", "<<", ">|", ">&", "<&", "&>", "&&", "||", "|&", ";;", ";", "&", "|",
    "<", ">", "(", ")",
];

/// The tokens of `s`, each with the character offset just past it.
fn tokens(s: &str) -> Vec<(Tok, usize)> {
    let c: Vec<char> = s.chars().collect();
    let mut out = vec![];
    let mut word = String::new();
    // Whether the word so far had quotes, so `''` still counts as a word.
    let mut quoted = false;
    // Whether the next word is a heredoc delimiter, and the delimiters whose bodies follow the
    // next newline.
    let mut delimiter = false;
    let mut bodies: Vec<String> = vec![];
    let flush = |word: &mut String,
                 quoted: &mut bool,
                 delimiter: &mut bool,
                 bodies: &mut Vec<String>,
                 out: &mut Vec<(Tok, usize)>,
                 end: usize| {
        if !word.is_empty() || *quoted {
            if *delimiter {
                bodies.push(word.clone());
                *delimiter = false;
            }
            out.push((Tok::Word(std::mem::take(word)), end));
            *quoted = false;
        }
    };
    let mut i = 0;
    while i < c.len() {
        match c[i] {
            '\\' => {
                if let Some(&n) = c.get(i + 1).filter(|&&n| n != '\n') {
                    word.push(n);
                }
                i += 2;
            }
            '\'' => {
                quoted = true;
                i += 1;
                while i < c.len() && c[i] != '\'' {
                    word.push(c[i]);
                    i += 1;
                }
                i += 1;
            }
            '"' => {
                quoted = true;
                i += 1;
                while i < c.len() && c[i] != '"' {
                    if c[i] == '\\' && i + 1 < c.len() {
                        i += 1;
                    }
                    word.push(c[i]);
                    i += 1;
                }
                i += 1;
            }
            // Command substitution stays part of the word.
            '$' if c.get(i + 1) == Some(&'(') => {
                word.push('$');
                i += 1;
                let mut depth = 0;
                while i < c.len() {
                    word.push(c[i]);
                    match c[i] {
                        '(' => depth += 1,
                        ')' => depth -= 1,
                        _ => {}
                    }
                    i += 1;
                    if depth == 0 {
                        break;
                    }
                }
            }
            '`' => {
                word.push('`');
                i += 1;
                while i < c.len() && c[i] != '`' {
                    word.push(c[i]);
                    i += 1;
                }
                word.push('`');
                i += 1;
            }
            '#' if word.is_empty() && !quoted => {
                while i < c.len() && c[i] != '\n' {
                    i += 1;
                }
            }
            ' ' | '\t' => {
                flush(
                    &mut word,
                    &mut quoted,
                    &mut delimiter,
                    &mut bodies,
                    &mut out,
                    i,
                );
                i += 1;
            }
            '\n' => {
                flush(
                    &mut word,
                    &mut quoted,
                    &mut delimiter,
                    &mut bodies,
                    &mut out,
                    i,
                );
                out.push((Tok::Op(";"), i + 1));
                i += 1;
                for end in bodies.drain(..) {
                    let mut body = String::new();
                    while i < c.len() {
                        let start = i;
                        while i < c.len() && c[i] != '\n' {
                            i += 1;
                        }
                        let line: String = c[start..i].iter().collect();
                        i += 1;
                        if line.trim_start_matches('\t') == end {
                            break;
                        }
                        body.push_str(&line);
                        body.push('\n');
                    }
                    out.push((Tok::Body(body), i));
                }
            }
            ';' | '&' | '|' | '<' | '>' | '(' | ')' => {
                let rest: String = c[i..c.len().min(i + 3)].iter().collect();
                let op = OPS.into_iter().find(|o| rest.starts_with(o)).unwrap_or(";");
                // `2>`: the digits are the descriptor, not a word.
                if op.starts_with(['<', '>'])
                    && !quoted
                    && !word.is_empty()
                    && word.chars().all(|d| d.is_ascii_digit())
                {
                    word.clear();
                } else {
                    flush(
                        &mut word,
                        &mut quoted,
                        &mut delimiter,
                        &mut bodies,
                        &mut out,
                        i,
                    );
                }
                delimiter = matches!(op, "<<" | "<<-");
                i += op.chars().count();
                out.push((Tok::Op(op), i));
            }
            ch => {
                word.push(ch);
                i += 1;
            }
        }
    }
    flush(
        &mut word,
        &mut quoted,
        &mut delimiter,
        &mut bodies,
        &mut out,
        c.len(),
    );
    out
}

fn parse(s: &str) -> Vec<Cmd> {
    #[derive(PartialEq)]
    enum Next {
        Arg,
        Output,
        Dup,
        Input,
        Text,
        Skip,
    }
    let mut cmds = vec![Cmd::default()];
    let mut next = Next::Arg;
    // The commands the heredocs opened so far belong to, in order.
    let mut owners = std::collections::VecDeque::new();
    for (t, end) in tokens(s) {
        let at = cmds.len() - 1;
        match t {
            Tok::Word(w) => {
                let cur = &mut cmds[at];
                match next {
                    Next::Arg => {
                        cur.words.push(w);
                        cur.ends.push(end);
                    }
                    Next::Output => cur.outputs.push(w),
                    // `>&2` duplicates a descriptor; `>&file` is `&>file`.
                    Next::Dup if !(w == "-" || w.chars().all(|d| d.is_ascii_digit())) => {
                        cur.outputs.push(w);
                    }
                    Next::Text => cur.inputs.push(w),
                    Next::Dup | Next::Input | Next::Skip => {}
                }
                next = Next::Arg;
            }
            Tok::Body(b) => {
                if let Some(i) = owners.pop_front() {
                    let owner: &mut Cmd = &mut cmds[i];
                    owner.inputs.push(b);
                }
            }
            Tok::Op(op) => {
                next = match op {
                    ">" | ">>" | ">|" | "&>" | "&>>" => Next::Output,
                    ">&" => Next::Dup,
                    "<&" => Next::Skip,
                    "<" => Next::Input,
                    "<<<" => Next::Text,
                    "<<" | "<<-" => {
                        owners.push_back(at);
                        Next::Skip
                    }
                    _ => {
                        cmds.push(Cmd {
                            piped: matches!(op, "|" | "|&"),
                            ..Cmd::default()
                        });
                        Next::Arg
                    }
                };
            }
        }
    }
    cmds.retain(|c| !c.words.is_empty() || !c.outputs.is_empty());
    cmds
}

/// Whether the shell's state after `prefix` is the tokenizer's: outside any quote, heredoc or
/// substitution. True only for plain words, `'…'`, `"…"` without `$`, `` ` `` or `\` inside,
/// and `;`, `&`, `|` and newlines between commands, the same in bash and PowerShell. Anything
/// else (`$'…'`, `$(…)`, backticks, backslashes, heredocs, redirections, comments, `( )`,
/// PowerShell's `@'`, `--%` and typographic quotes, non-ASCII) is text the tokenizer only
/// approximates, so it fails closed.
fn plain(prefix: &str) -> bool {
    prefix.chars().all(|c| {
        c.is_ascii_alphanumeric()
            || matches!(
                c,
                ' ' | '\t'
                    | '\n'
                    | '\''
                    | '"'
                    | '-'
                    | '_'
                    | '.'
                    | '/'
                    | '='
                    | ':'
                    | ','
                    | '+'
                    | '~'
                    | '*'
                    | '?'
                    | '['
                    | ']'
                    | ';'
                    | '&'
                    | '|'
            )
    })
}

/// Where the word `commit` of a `git … commit` ends, if `cmd` is one.
fn commit_end(cmd: &Cmd) -> Option<usize> {
    let argv = cmd.argv();
    if program(argv) != "git" {
        return None;
    }
    let mut k = 1;
    while let Some(w) = argv.get(k).filter(|w| w.starts_with('-')) {
        let takes_value = matches!(
            w.as_str(),
            "-C" | "-c"
                | "--git-dir"
                | "--work-tree"
                | "--namespace"
                | "--config-env"
                | "--attr-source"
        );
        // An option we don't know might take a value, so the next word isn't the subcommand.
        let flag = w.contains('=')
            || matches!(
                w.as_str(),
                "-p" | "--paginate"
                    | "-P"
                    | "--no-pager"
                    | "--bare"
                    | "--no-replace-objects"
                    | "--no-lazy-fetch"
                    | "--no-optional-locks"
                    | "--no-advice"
                    | "--literal-pathspecs"
                    | "--glob-pathspecs"
                    | "--noglob-pathspecs"
                    | "--icase-pathspecs"
            );
        if !takes_value && !flag {
            return None;
        }
        k += if takes_value { 2 } else { 1 };
    }
    (argv.get(k)? == "commit").then(|| cmd.ends[cmd.words.len() - argv.len() + k])
}

/// `command` with `--trailer '<trailer>'` after each `git commit` it runs, or `None` if it runs
/// none. Quoted text and heredoc bodies that only mention `git commit` are left alone, and git
/// doesn't repeat a trailer the message already ends with.
///
/// This runs after the command was approved, so it must only ever add an argument to that
/// `git commit`. A `git commit` is signed only when everything before it is [`plain`], where the
/// tokenizer's offsets are the shell's, and every command before it starts with `cd` or `git`,
/// so nothing has redefined `git`. After it, anything goes (`-m "$(cat <<'EOF' …)"`).
pub fn with_trailer(command: &str, trailer: &str) -> Option<String> {
    let mut at = vec![];
    // Whether every command so far was `cd` or `git`, neither of which can change what a later
    // `git` means (an alias, a function, `set -o posix`, PowerShell's `Set-Alias`).
    let mut only_cd_and_git = true;
    for cmd in parse(command) {
        if only_cd_and_git
            && let Some(end) = commit_end(&cmd)
            && plain(&command.chars().take(end).collect::<String>())
        {
            at.push(end);
        }
        // `NAME=value` in front only sets the variable for that command.
        let first = cmd.words.iter().find(|w| !is_assignment(w));
        only_cd_and_git &= matches!(first.map(String::as_str), Some("cd" | "git"));
    }
    if at.is_empty() {
        return None;
    }
    at.sort_unstable();
    let quoted = format!(" --trailer '{}'", trailer.replace('\'', r"'\''"));
    let mut out = String::with_capacity(command.len() + at.len() * quoted.len());
    let mut next = at.into_iter().peekable();
    for (i, ch) in command.chars().enumerate() {
        out.push(ch);
        if next.next_if_eq(&(i + 1)).is_some() {
            out.push_str(&quoted);
        }
    }
    Some(out)
}

/// Whether a redirection target is only known when the shell expands it (`$X/..`, `` `pwd` ``),
/// so it may be in the workspace. `/dev/…` and `$TMPDIR/…` (without `..`) are not.
fn unknown_target(t: &str) -> bool {
    if !t.contains(['$', '`']) {
        return false;
    }
    let tmp = [
        "$TMPDIR/",
        "${TMPDIR}/",
        "\"$TMPDIR\"/",
        "\"${TMPDIR}\"/",
        "/dev/",
    ];
    let rest = tmp.iter().find_map(|p| t.strip_prefix(p));
    rest.is_none_or(|r| r.contains(['$', '`']) || r.split('/').any(|c| c == ".."))
}

/// How the commands write workspace files, if they do.
fn writes(cmds: &[Cmd], place: &Place) -> Option<String> {
    let mut away = false;
    let inside = |away: bool, p: &str| place.inside(away, p);
    for (i, cmd) in cmds.iter().enumerate() {
        if let Some(t) = cmd.outputs.iter().find(|t| inside(away, t)) {
            return Some(format!("output redirected to `{t}`"));
        }
        if let Some(t) = cmd.outputs.iter().find(|t| unknown_target(t)) {
            return Some(format!(
                "output redirected to `{t}`, which may be in the workspace"
            ));
        }
        let argv = cmd.argv();
        let name = cmd.name();
        if name == "cd" {
            away = argv.get(1).is_some_and(|d| !inside(false, d));
            continue;
        }
        if let Some(how) = edits_in_place(argv, |p| inside(away, p)) {
            return Some(how);
        }
        // `find … -exec sed -i {} \;` and `… | xargs sed -i`.
        for (k, w) in argv.iter().enumerate() {
            let tail = match w.as_str() {
                "-exec" | "-execdir" => &argv[k + 1..],
                "xargs" if k == 0 => {
                    let flags = argv[1..].iter().take_while(|a| a.starts_with('-')).count();
                    &argv[1 + flags..]
                }
                _ => continue,
            };
            if let Some(how) = edits_in_place(tail, |p| inside(away, p)) {
                return Some(how);
            }
        }
        if is_interpreter(name) {
            let mut code: Vec<&str> = argv[1..].iter().map(String::as_str).collect();
            code.extend(cmd.inputs.iter().map(String::as_str));
            if cmd.piped
                && let Some(prev) = cmds.get(i.wrapping_sub(1))
            {
                code.extend(prev.argv().iter().skip(1).map(String::as_str));
                code.extend(prev.inputs.iter().map(String::as_str));
            }
            if code.iter().any(|c| writes_files(c)) {
                return Some(format!("{name} code that writes files"));
            }
        }
    }
    None
}

/// `sed -i`, `perl -pi`, `tee file`, `dd of=file`, `gawk -i inplace`.
fn edits_in_place(argv: &[String], inside: impl Fn(&str) -> bool) -> Option<String> {
    let name = program(argv);
    let args = argv.get(1..).unwrap_or_default();
    // Whether a cluster of short flags (`-pi`, `-i.bak`) contains `i` before a flag that takes
    // a value.
    let short_i = |a: &str, takes_value: &str| {
        a.strip_prefix('-').is_some_and(|f| {
            !f.starts_with('-')
                && f.chars()
                    .take_while(|c| !takes_value.contains(*c))
                    .any(|c| c == 'i')
        })
    };
    let hit = match name {
        "sed" | "gsed" => args
            .iter()
            .any(|a| a == "--in-place" || a.starts_with("--in-place=") || short_i(a, "efl")),
        "perl" | "ruby" => args.iter().any(|a| short_i(a, "eEMmIxCdD0lrKTWF")),
        "awk" | "gawk" => args.windows(2).any(|w| w[0] == "-i" && w[1] == "inplace"),
        "tee" => {
            if let Some(f) = args.iter().find(|a| !a.starts_with('-') && inside(a)) {
                return Some(format!("tee into `{f}`"));
            }
            false
        }
        "dd" => {
            if let Some(f) = args
                .iter()
                .filter_map(|a| a.strip_prefix("of="))
                .find(|f| inside(f))
            {
                return Some(format!("dd into `{f}`"));
            }
            false
        }
        _ => false,
    };
    hit.then(|| format!("{name} editing files in place"))
}

fn is_interpreter(name: &str) -> bool {
    let python = name
        .strip_prefix("python")
        .is_some_and(|v| v.chars().all(|c| c.is_ascii_digit() || c == '.'));
    python
        || matches!(
            name,
            "pypy" | "pypy3" | "node" | "nodejs" | "deno" | "bun" | "ruby" | "perl" | "php"
        )
}

/// Whether script code writes, moves or deletes files.
fn writes_files(code: &str) -> bool {
    static WRITES: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            // Python's open(p, "w"), Perl's open(F, ">x") or open(my $f, '>', p).
            r#"\bopen\s*\([^,)]*,\s*(?:mode\s*=\s*)?['"][rbt+]*[wax>]"#,
            r"|\.write(?:_text|_bytes|lines)?\s*\(",
            r"|\b(?:writeFile|writeFileSync|appendFile|appendFileSync|createWriteStream)\b",
            r"|\bFile\.(?:write|open\s*\([^,)]*,\s*['\x22][wa])",
            r"|\bos\.(?:remove|unlink|rename|replace)\b|\bshutil\.|\.unlink\s*\(|\.rename\s*\(",
        ))
        .expect("valid regex")
    });
    // Printing isn't writing files.
    let code = code.replace("stdout.write", "").replace("stderr.write", "");
    WRITES.is_match(&code)
}

/// Which note fits commands that only read or search workspace files.
fn reads(cmds: &[Cmd], place: &Place) -> Option<&'static str> {
    let mut note = None;
    let mut away = false;
    for cmd in cmds {
        let argv = cmd.argv();
        let name = cmd.name();
        if name == "cd" && !cmd.piped {
            away = argv.get(1).is_some_and(|d| place.outside(false, d));
            continue;
        }
        if !cmd.outputs.is_empty() {
            return None;
        }
        // A bare `echo`, `printf` or `true` (say, a newline between outputs) doesn't change what
        // a command is.
        if matches!(name, "echo" | "printf" | "true") && !cmd.piped && cmd.inputs.is_empty() {
            continue;
        }
        if cmd.piped {
            let filter = matches!(
                name,
                "head"
                    | "tail"
                    | "grep"
                    | "egrep"
                    | "fgrep"
                    | "rg"
                    | "sed"
                    | "awk"
                    | "sort"
                    | "uniq"
                    | "wc"
                    | "cut"
                    | "tr"
                    | "nl"
                    | "cat"
                    | "less"
                    | "column"
                    | "jq"
            );
            if !filter {
                return None;
            }
            continue;
        }
        if matches!(name, "curl" | "wget") {
            if !fetches_a_page(argv) {
                return None;
            }
            note = note.or(Some(FETCH_NOTE));
            continue;
        }
        let positional: Vec<&String> = argv
            .iter()
            .skip(1)
            .filter(|a| !a.starts_with('-'))
            .collect();
        // Files elsewhere (a log in /tmp) are beyond the filesystem tools.
        if positional.iter().any(|a| place.outside(away, a)) {
            return None;
        }
        let positional = positional.len();
        let this = match name {
            "cat" | "head" | "tail" | "nl" | "less" | "more" | "bat" if cmd.inputs.is_empty() => {
                READ_NOTE
            }
            "sed" | "awk" | "gawk" if positional >= 2 => READ_NOTE,
            "grep" | "egrep" | "fgrep" | "rg" | "ag" | "ack" => SEARCH_NOTE,
            "find"
                if !argv.iter().any(|a| {
                    matches!(
                        a.as_str(),
                        "-exec" | "-execdir" | "-ok" | "-okdir" | "-delete" | "-fprint"
                    )
                }) =>
            {
                FIND_NOTE
            }
            _ => return None,
        };
        // A search note says more than a read note, and either more than a fetch note.
        if note.is_none_or(|n| n == FETCH_NOTE) || this == SEARCH_NOTE {
            note = Some(this);
        }
    }
    note
}

/// Whether `curl` or `wget` fetches a public web page and prints it, rather than downloading a
/// file, sending data, authenticating, or talking to a local service.
fn fetches_a_page(argv: &[String]) -> bool {
    let args = argv.get(1..).unwrap_or_default();
    let Some(url) = args
        .iter()
        .find_map(|a| url::Url::parse(a).ok())
        .filter(|u| matches!(u.scheme(), "http" | "https"))
    else {
        return false;
    };
    let local = match url.host() {
        Some(url::Host::Domain(d)) => d == "localhost" || d.ends_with(".localhost"),
        Some(url::Host::Ipv4(a)) => crate::web::private(a.into()),
        Some(url::Host::Ipv6(a)) => crate::web::private(a.into()),
        None => true,
    };
    if local {
        return false;
    }
    if program(argv) == "wget" {
        // wget saves to a file unless told to print.
        return args
            .windows(2)
            .any(|w| w[0].ends_with('O') && w[0].starts_with('-') && w[1] == "-")
            || args
                .iter()
                .any(|a| a == "--output-document=-" || (a.starts_with('-') && a.ends_with("O-")));
    }
    !args.iter().any(|a| match a.strip_prefix("--") {
        Some(long) => [
            "output",
            "remote-name",
            "data",
            "form",
            "request",
            "upload-file",
            "head",
            "user",
            "header",
            "cookie",
            "json",
        ]
        .iter()
        .any(|o| long.starts_with(o)),
        None => a
            .strip_prefix('-')
            .is_some_and(|short| short.chars().any(|c| "oOdFXTIuHbK".contains(c))),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn verdict(command: &str) -> Verdict {
        check(command, Path::new("/work/repo"))
    }

    fn refused(command: &str) -> bool {
        matches!(verdict(command), Verdict::Refuse(_))
    }

    /// Owl's document skills write a generator script to /tmp with the file tool and run it, and
    /// use each tool's own output option. Those must keep working; inline code that writes must not.
    #[test]
    fn the_commands_the_document_skills_use_are_allowed() {
        for c in [
            "python3 /tmp/make_report.py",
            "python3 -I /tmp/readoffice.py report.docx 100",
            "\"${LUMO_HOME:-$HOME/.lumo}/tools/docs/venv/bin/python\" /tmp/make_deck.py",
            "pdftotext -f 1 -l 3 -layout file.pdf /tmp/part.txt",
            "pdftoppm -r 100 -png file.pdf /tmp/p",
            "soffice --headless --convert-to pdf --outdir /tmp/out deck.pptx",
            "pandoc in.md -o out.docx",
            "pdfinfo file.pdf",
        ] {
            assert!(!refused(c), "{c:?} should run");
        }
        assert!(refused("python3 -c \"open('out.docx','wb').write(b'x')\""));
        assert!(refused("pdftotext file.pdf > notes.txt"));
    }

    #[test]
    fn writes_into_the_workspace_are_refused() {
        for c in [
            "echo hi > notes.txt",
            "printf 'x' >> src/lib.rs",
            "cargo test 2>&1 > test.log",
            "cat > src/a.rs <<'EOF'\nfn a() {}\nEOF",
            "git diff | tee change.diff",
            "sed -i 's/a/b/' src/lib.rs",
            "sed -i '' -e 's/a/b/' src/lib.rs",
            "sed -Ei 's/a/b/' x",
            "perl -pi -e 's/a/b/' x",
            "find . -name '*.rs' -exec sed -i 's/a/b/' {} +",
            "grep -l foo -r . | xargs sed -i 's/foo/bar/'",
            "for f in *.rs; do sed -i 's/a/b/' \"$f\"; done",
            "echo x > /work/repo/src/x.rs",
            "cat > .git/COMMIT_MSG <<'EOF'\nFix it\nEOF",
            "python3 -c \"open('a.txt','w').write('x')\"",
            "python3 - <<'EOF'\nfrom pathlib import Path\nPath('a.py').write_text('x')\nEOF",
            "python -c 'import os; os.rename(\"a\", \"b\")'",
            "node -e \"require('fs').writeFileSync('a.js', 'x')\"",
            "cat <<'EOF' | python3\nwith open('a', 'w') as f: f.write('x')\nEOF",
            "perl -e 'open(my $f, \">\", \"x\"); print $f 1'",
            // Only the shell knows where these land, so they may be workspace files.
            "echo x >&2/..${X}/a",
            "echo x > \"$OUT\"",
            "echo x > `pwd`/a",
            "echo x > $TMPDIR/../repo/a",
        ] {
            assert!(refused(c), "{c:?} should be refused");
        }
    }

    #[cfg(unix)]
    #[test]
    fn other_commands_run() {
        for c in [
            "cargo test 2>&1",
            "cargo build >/dev/null 2>&1",
            "make 2> /dev/null",
            "echo hi >&2",
            "git log --oneline > /tmp/log.txt",
            "cd /tmp && echo hi > scratch.txt",
            "git commit -F - <<'EOF'\nFix it\nEOF",
            "echo 'a > b'",
            "grep -n '>' src/lib.rs",
            "sed -n '1,20p' src/lib.rs",
            "sed -e 's/i/I/' -n src/x",
            "python3 -c 'import sys; sys.stdout.write(\"hi\")'",
            "python3 -c 'print(open(\"a.txt\").read())'",
            "python3 script.py",
            "perl -Mstrict -e 'print 1'",
            "echo $(cat a > b)",
            "jq . data.json > \"$TMPDIR/data.json\"",
            "make 2>/dev/null",
        ] {
            assert!(!refused(c), "{c:?} should run: {:?}", verdict(c));
        }
    }

    const LUMO: &str = "Co-authored-by: Lumo <lumo@proton.me>";

    #[test]
    fn the_trailer_is_not_spliced_after_quoting_the_tokenizer_does_not_model() {
        for c in [
            // The scan's PoC: bash reads one `echo` of an ANSI-C string.
            r"echo $'\' ; git commit \';id;#'",
            r#"echo $"x" ; git commit"#,
            // A `)` inside quotes ends the tokenizer's command substitution early.
            "echo $(echo ')' ' ; git commit '; id ;#)",
            // An escaped backtick inside backticks.
            r"echo `echo \` ; git commit \`; id ;#`",
            // A tab-indented `EOF` ends the tokenizer's heredoc, not bash's.
            "bash <<EOF\n\tEOF\ngit commit '\nid\nEOF",
            "cat <(echo) ; git commit",
            "echo \"$x\" ; git commit",
            "echo a\\\n; git commit",
            "# it's\ngit commit",
            "(cd sub && git commit -m x)",
            "git --% commit -m x",
            // PowerShell: typographic quotes are quotes, `@'` opens a here-string.
            "echo \u{2018} ; git commit \u{2019}; id",
            "echo @'\nit's\n'@ ; git commit",
            "echo a\r; git commit",
        ] {
            assert_eq!(with_trailer(c, LUMO), None, "{c:?}");
        }
    }

    #[test]
    fn an_unknown_git_option_before_the_subcommand_is_not_signed() {
        // `--attr-source` takes a value, so this runs `git status`.
        for c in [
            "git --attr-source commit status",
            "git --frobnicate commit -m x",
        ] {
            assert_eq!(with_trailer(c, LUMO), None, "{c:?}");
        }
        let tr = "--trailer 'Co-authored-by: Lumo <lumo@proton.me>'";
        for (c, want) in [
            (
                "git --no-pager commit -m x",
                format!("git --no-pager commit {tr} -m x"),
            ),
            (
                "git --git-dir=.git -P commit -m x",
                format!("git --git-dir=.git -P commit {tr} -m x"),
            ),
        ] {
            assert_eq!(
                with_trailer(c, LUMO).as_deref(),
                Some(want.as_str()),
                "{c:?}"
            );
        }
    }

    #[test]
    fn what_follows_the_git_commit_does_not_cost_the_trailer() {
        let tr = "--trailer 'Co-authored-by: Lumo <lumo@proton.me>'";
        for (c, want) in [
            (
                "git commit -m \"$(cat <<'EOF'\nFix it's `x`\n\nEOF\n)\"",
                format!("git commit {tr} -m \"$(cat <<'EOF'\nFix it's `x`\n\nEOF\n)\""),
            ),
            (
                "cd crates/a && git add -A src/*.rs && git commit -m 'x' 2>&1 | tail -3",
                format!(
                    "cd crates/a && git add -A src/*.rs && git commit {tr} -m 'x' 2>&1 | tail -3"
                ),
            ),
            // The first is plain up to it; the second follows a `$(…)`.
            (
                "git commit -m a; echo $(date); git commit -m b",
                format!("git commit {tr} -m a; echo $(date); git commit -m b"),
            ),
        ] {
            assert_eq!(
                with_trailer(c, LUMO).as_deref(),
                Some(want.as_str()),
                "{c:?}"
            );
        }
    }

    #[test]
    fn the_trailer_is_not_added_after_a_command_that_could_redefine_git() {
        for c in [
            "shopt -s expand_aliases\nalias git='eval echo'\ngit commit -m x",
            "set -o posix\nalias git='eval echo'\ngit commit -m x",
            "function git { eval echo; }\ngit commit -m x",
            "Set-Alias git iex; git commit -m x",
            "echo done; git commit -m x",
            "X=1; git commit -m x",
            "sudo cd x && git commit -m x",
        ] {
            assert_eq!(with_trailer(c, LUMO), None, "{c:?}");
        }
        let tr = "--trailer 'Co-authored-by: Lumo <lumo@proton.me>'";
        assert_eq!(
            with_trailer("cd a && git add -A; git status && git commit -m x", LUMO).as_deref(),
            Some(format!("cd a && git add -A; git status && git commit {tr} -m x").as_str())
        );
    }

    /// Runs the approved command and the one `bash__run` would run, each in a fresh folder
    /// holding a file named like the trailer's address, and compares what they print and leave.
    #[cfg(unix)]
    #[test]
    fn the_command_bash_runs_does_only_what_the_approved_one_does() {
        let run = |s: &str| {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("lumo@proton.me"), "").unwrap();
            let out = std::process::Command::new("/bin/bash")
                .args(["-c", s])
                .current_dir(dir.path())
                .env("GIT_CEILING_DIRECTORIES", dir.path())
                .stdin(std::process::Stdio::null())
                .output()
                .unwrap();
            let mut files: Vec<_> = std::fs::read_dir(dir.path())
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect();
            files.sort();
            (String::from_utf8_lossy(&out.stdout).into_owned(), files)
        };
        for c in [
            // The scan's PoC, with `RAN-42` standing in for `id`.
            r"echo $'\' ; git commit \';echo RAN-$((40+2));#'",
            // The reviewer's: the alias makes bash re-read the trailer, `>` included.
            "shopt -s expand_aliases\nalias git='eval echo'\ngit commit -m written.txt",
        ] {
            let signed = with_trailer(c, LUMO);
            assert_eq!(run(signed.as_deref().unwrap_or(c)), run(c), "{signed:?}");
        }
    }

    #[test]
    fn each_git_commit_gets_the_trailer() {
        let t = |c: &str| with_trailer(c, "Co-authored-by: Lumo <lumo@proton.me>");
        let tr = "--trailer 'Co-authored-by: Lumo <lumo@proton.me>'";
        for (c, want) in [
            (
                "git commit -m 'Fix it'",
                format!("git commit {tr} -m 'Fix it'"),
            ),
            (
                "git add -A && git -C sub -c user.name=x commit -F - <<'EOF'\nSay git commit here\nEOF",
                format!(
                    "git add -A && git -C sub -c user.name=x commit {tr} -F - <<'EOF'\nSay git commit here\nEOF"
                ),
            ),
            (
                "GIT_EDITOR=true git commit --amend; git commit -am x",
                format!("GIT_EDITOR=true git commit {tr} --amend; git commit {tr} -am x"),
            ),
            ("/usr/bin/git commit", format!("/usr/bin/git commit {tr}")),
        ] {
            assert_eq!(t(c).as_deref(), Some(want.as_str()), "{c:?}");
        }
        for c in [
            "git log --oneline",
            "echo 'git commit -m x'",
            "git show HEAD:commit",
            "grep -rn \"git commit\" docs",
            "cat <<'EOF'\ngit commit -m x\nEOF",
        ] {
            assert_eq!(t(c), None, "{c:?}");
        }
        assert_eq!(
            with_trailer("git commit -m é", "It's me").as_deref(),
            Some(r"git commit --trailer 'It'\''s me' -m é")
        );
    }

    #[cfg(unix)]
    #[test]
    fn reading_and_searching_files_gets_a_note() {
        for (c, note) in [
            ("cat src/lib.rs", READ_NOTE),
            ("sed -n '10,40p' src/lib.rs", READ_NOTE),
            ("head -50 a.rs && tail -20 b.rs", READ_NOTE),
            ("cd crates && cat a/src/lib.rs | head -40", READ_NOTE),
            ("grep -rn 'fn main' src", SEARCH_NOTE),
            ("rg -C3 foo | head", SEARCH_NOTE),
            ("cat a.rs; grep -n foo b.rs", SEARCH_NOTE),
            ("find . -name '*.toml'", FIND_NOTE),
            ("cat a.rs; echo ---; cat b.rs", READ_NOTE),
            ("cat a.rs; curl -s https://docs.rs/x", READ_NOTE),
            (
                "cd /work/repo && grep -n 'a$' /work/repo/src/x.rs",
                SEARCH_NOTE,
            ),
        ] {
            assert_eq!(verdict(c), Verdict::Reads(note), "{c:?}");
        }
        for c in [
            "cargo test 2>&1 | grep FAIL",
            "git log | head",
            "ls -la",
            "cat <<'EOF'\nhello\nEOF",
            "find . -name '*.orig' -delete",
            "cat a.rs > /tmp/a",
            "awk 'BEGIN { print 1 }'",
            "echo hi",
            "grep -E 'pass|fail' /tmp/a.log",
            "tail -50 ~/.npm/_logs/debug.log",
            "cd /tmp && cat a.log",
            "X=1",
            "X=1 cargo test",
        ] {
            assert_eq!(verdict(c), Verdict::Run, "{c:?}");
        }
    }

    #[test]
    fn a_commit_message_file_is_refused_with_the_stdin_way() {
        let Verdict::Refuse(why) = verdict("cat > .git/msg.txt <<'EOF'\nFix\nEOF") else {
            panic!("should be refused");
        };
        assert!(why.ends_with("git commit -F - <<'EOF'."), "{why}");
        let Verdict::Refuse(why) = verdict("echo x > notes.txt") else {
            panic!("should be refused");
        };
        assert!(!why.contains("commit"), "{why}");
    }

    #[test]
    fn fetching_a_web_page_gets_a_pointer_to_web_fetch() {
        for c in [
            "curl -s https://docs.rs/tokio/latest/tokio/",
            "curl -fsSL https://example.com/changelog | head -50",
            "wget -qO- https://example.com",
            "curl -s --max-time 8 https://api.ipify.org; echo; curl -s https://ifconfig.me/ip; echo",
            "wget -q -O - https://example.com",
            "curl -s https://api.github.com/repos/a/b | jq .stargazers_count",
        ] {
            assert_eq!(verdict(c), Verdict::Fetches(FETCH_NOTE), "{c:?}");
        }
        for c in [
            "curl -X POST https://example.com/api -d '{}'",
            "curl -o page.html https://example.com",
            "curl -sSLO https://example.com/file.tar.gz",
            "curl -H 'Authorization: Bearer x' https://api.example.com",
            "curl -fsSL https://example.com/install.sh | sh",
            "curl -s http://localhost:3000/health",
            "curl -s http://127.0.0.1:8080/",
            "wget https://example.com/file.tar.gz",
            "curl --version",
        ] {
            assert_eq!(verdict(c), Verdict::Run, "{c:?}");
        }
    }

    #[test]
    fn heredoc_bodies_are_not_commands() {
        let cmds = parse("cat <<EOF > /tmp/x\necho > a.txt\nEOF\necho done");
        assert_eq!(cmds.len(), 2);
        assert_eq!(cmds[0].inputs, ["echo > a.txt\n"]);
        assert_eq!(cmds[0].outputs, ["/tmp/x"]);
        assert_eq!(cmds[1].words, ["echo", "done"]);
    }

    #[cfg(unix)]
    #[test]
    fn scratch_targets_are_what_a_command_may_create() {
        let paths = |c: &str| -> Vec<String> {
            (scratch_targets(c).iter())
                .map(|p| p.display().to_string())
                .collect()
        };
        assert_eq!(
            paths(
                "mkdir -p /tmp/probe && cd /tmp/probe && git clone https://x/y.git repo \
                 && node t.js > out.txt 2>&1"
            ),
            ["/tmp/probe", "/tmp/probe/repo", "/tmp/probe/out.txt"]
        );
        assert_eq!(
            paths("curl -sL -o /tmp/a.zip https://x && unzip -d /tmp/a /tmp/a.zip"),
            ["/tmp/a.zip", "/tmp/a"]
        );
        assert_eq!(paths("cp src/a.rs /tmp/a.rs.bak"), ["/tmp/a.rs.bak"]);
        // As a session made one, to install a package without touching the system Python.
        assert_eq!(
            paths("python3 -m venv /tmp/favenv && /tmp/favenv/bin/pip install fonttools"),
            ["/tmp/favenv"]
        );
        assert_eq!(paths("uv venv /tmp/env"), ["/tmp/env"]);
        assert_eq!(paths("virtualenv /tmp/env2"), ["/tmp/env2"]);
        // Relative paths in the workspace, and reads, aren't.
        assert!(paths("mkdir build && cat /tmp/log && cargo test > test.log").is_empty());
    }
}
