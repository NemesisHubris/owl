//! Specs for the search overlay, one feature per child module. Design prose:
//! `docs/design/search.md`.
//!
//! The step parsers are all here rather than beside each feature. Here they rank as the ancestor of
//! every search feature, so one parser serves them all; in a child module they would rank with the
//! rest of the crate for its siblings, beside review's parsers, which claim some of the same lines.
//!
//! What runs drives a live `crate::search::Search` and asserts on what it draws. What is `@pending`
//! fails with the reason in the message rather than passing quietly.

mod acting;
mod navigation;
mod overlay;
mod preview;
mod sources;

use serde_json::json;
use spedri::{Action, Line, World, expect_eq, pattern};

use lumo_tools::{Tool, ToolContext};

struct Tree {
    _dir: tempfile::TempDir,
    root: std::path::PathBuf,
}

/// What the content scope found last.
struct Hits(Vec<String>);

/// What the file scope's index holds.
struct Indexed(Vec<String>);

trait OrFail<T> {
    fn fail(self) -> Result<T, spedri::Failure>;
}

impl<T> OrFail<T> for Result<T, std::io::Error> {
    fn fail(self) -> Result<T, spedri::Failure> {
        self.map_err(|e| spedri::Failure::new(e.to_string()))
    }
}

fn ctx(root: &std::path::Path) -> ToolContext {
    ToolContext {
        root: root.to_path_buf(),
        cancel: Default::default(),
        progress: None,
        allowed_by_rule: false,
        session: None,
        permission_mode: None,
        person_said: None,
    }
}

/// The jump rule's own phrases. The keys, and the picker and cursor checks it reuses, belong to
/// `overlay_nav` and `overlay_checks`; claiming them here too would make those lines ambiguous.
#[spedri::parser]
fn jump_steps(line: &Line) -> Option<Action> {
    let text = line.to_string();
    // Every number has to parse: dropping the ones that do not would quietly test a shorter list.
    if let Some(rest) = text.strip_prefix('"')
        && let Some((path, list)) = rest.split_once("\" has matches on lines ")
    {
        let Ok(lines) = list
            .split(" and ")
            .flat_map(|part| part.split(", "))
            .map(|n| n.trim().parse::<usize>())
            .collect::<Result<Vec<_>, _>>()
        else {
            return None;
        };
        if path.is_empty() || lines.contains(&0) {
            return None;
        }
        let path = path.to_string();
        return Some(Box::new(move |world: &mut World| {
            let ui = &mut world.get_mut::<Overlay>()?.ui;
            // Rewritten in the workspace already open: a workspace holding only this file would
            // make `the picker did not move` true of any jump. The fixture's files are 200 lines,
            // so this one is regrown to reach the deepest match.
            let last = lines.iter().max().copied().unwrap_or(0) + 40;
            let body: String = (1..=last)
                .map(|i| {
                    if lines.contains(&i) {
                        "fn anchor() {}\n".to_string()
                    } else {
                        format!("line {i}\n")
                    }
                })
                .collect();
            std::fs::write(ui.root().join(&path), body).fail()?;
            ui.set_matches(&path, lines.clone());
            pick(ui, &path)
        }));
    }
    // The fixture gives every file the term in its text, so a scenario has to make a result
    // name-only. The term is written out of the file as well, so the preview and the listing agree;
    // a file whose name does not match is refused, since no search could list it.
    if let Some(path) = text
        .strip_prefix('"')
        .and_then(|r| r.strip_suffix("\" matched by name alone"))
    {
        let path = path.to_string();
        return Some(Box::new(move |world: &mut World| {
            let ui = &mut world.get_mut::<Overlay>()?.ui;
            let named = ui.results().iter().any(|h| h.path() == path && h.named);
            if !named {
                return Err(spedri::Failure::new(format!(
                    "`{path}` is not listed for its name: {:?}",
                    ui.listed()
                )));
            }
            let body: String = (1..=200).map(|i| format!("line {i}\n")).collect();
            std::fs::write(ui.root().join(&path), body).fail()?;
            ui.set_matches(&path, Vec::new());
            Ok(())
        }));
    }
    // The walk's order differs between machines (CI yielded `more_anchor, anchor, app`), so a
    // scenario about "the next result" pins the order it means.
    if let Some(rest) = text.strip_prefix("the results are listed in the order ") {
        let order: Vec<String> = rest
            .split(", ")
            .map(|p| p.trim().trim_matches('"').to_string())
            .collect();
        return Some(Box::new(move |world: &mut World| {
            let ui = &mut world.get_mut::<Overlay>()?.ui;
            // Reorders, never chooses: `set_listing` drops what is not named, which would let a
            // scenario hide a result the jump ought to visit.
            let mut found = ui.listed();
            found.sort();
            let mut named = order.clone();
            named.sort();
            if found != named {
                return Err(spedri::Failure::new(format!(
                    "the search found {found:?}, not {named:?}; this step orders results, it does not pick them"
                )));
            }
            ui.set_listing(order.clone());
            ui.select(0);
            Ok(())
        }));
    }
    // A Given that parks the cursor. The check after a jump is worded `the cursor is on line N` on
    // purpose: sharing this wording would park the cursor where the scenario expects it and pass
    // whatever the jump did.
    if let Some(rest) = text.strip_prefix("the cursor is on the match at line ") {
        let Ok(line) = rest.trim().parse::<usize>() else {
            return None;
        };
        return Some(Box::new(move |world: &mut World| {
            stand_on(&mut world.get_mut::<Overlay>()?.ui, line)
        }));
    }
    // A line that answered is refused: starting on a match would test the ordinary step.
    if let Some(rest) = text.strip_prefix("the cursor is on context line ") {
        let Ok(line) = rest.trim().parse::<usize>() else {
            return None;
        };
        return Some(Box::new(move |world: &mut World| {
            let ui = &mut world.get_mut::<Overlay>()?.ui;
            let path = ui.selected_path().unwrap_or("<none>").to_string();
            let lines = matches_in(ui, &path);
            if lines.contains(&line) {
                return Err(spedri::Failure::new(format!(
                    "line {line} of `{path}` answered; context means a line that did not"
                )));
            }
            if !ui.park_at(line) {
                return Err(spedri::Failure::new(format!(
                    "cannot put the cursor on line {line} of `{path}`"
                )));
            }
            Ok(())
        }));
    }
    // Each head is matched whole, quotes included, so the other `the cursor is on the …` lines fall
    // through to the parsers that own them.
    for (head, first) in [
        ("the cursor is on the first match in ", true),
        ("the cursor is on the last match in ", false),
    ] {
        let Some(path) = text
            .strip_prefix(head)
            .and_then(|r| r.strip_prefix('"'))
            .and_then(|r| r.strip_suffix('"'))
        else {
            continue;
        };
        let path = path.to_string();
        return Some(Box::new(move |world: &mut World| {
            // The overlay already set up: a fresh fixture would drop a pinned order or a file's
            // named matches.
            let ui = &mut world.get_mut::<Overlay>()?.ui;
            pick(ui, &path)?;
            let lines = matches_in(ui, &path);
            let end = if first { lines.first() } else { lines.last() };
            let line = end.copied().ok_or_else(|| {
                spedri::Failure::new(format!("`{path}` has no matching line to stand on"))
            })?;
            stand_on(ui, line)
        }));
    }
    if let Some(rest) = text.strip_prefix("the cursor is on line ") {
        let Ok(want) = rest.trim().parse::<usize>() else {
            return None;
        };
        return Some(Box::new(move |world: &mut World| {
            let ui = &world.get::<Overlay>()?.ui;
            spedri::expect_eq(ui.preview_line(), Some(want))
        }));
    }
    // Opening a result parks the cursor two lines above its first match. A jump that forgot to move
    // the cursor afterwards lands on that context line, which looks almost right on screen.
    if text == "the cursor is on a match, not on context above it" {
        return Some(Box::new(|world: &mut World| {
            let ui = &world.get::<Overlay>()?.ui;
            let here = ui.preview_line().ok_or_else(|| {
                spedri::Failure::new("the cursor is not on a line of the file".to_string())
            })?;
            let path = ui.selected_path().unwrap_or("<none>").to_string();
            let lines = matches_in(ui, &path);
            if lines.contains(&here) {
                return Ok(());
            }
            Err(spedri::Failure::new(format!(
                "landed on line {here} of `{path}`, which never answered (matches: {lines:?})"
            )))
        }));
    }
    if text == "the line the cursor is on is on screen" {
        return Some(Box::new(|world: &mut World| {
            let ui = &mut world.get_mut::<Overlay>()?.ui;
            let here = ui.preview_line().ok_or_else(|| {
                spedri::Failure::new("the cursor is not on a line of the file".to_string())
            })?;
            // Ten rows leave the pane six lines, fewer than two match windows fill, so the far match
            // is off the first page and is painted only if the pane followed the cursor. At the usual
            // thirty every row fits, and this check could not fail.
            let rows = crate::search::render_text(ui, 120, 10);
            // The pane starts after the list's `│`; its cursor row opens with `▌`, then the
            // right-aligned line number. Reading that number, rather than finding `1936` anywhere,
            // keeps the text `line 1936` or the list's own `▌` from answering for the cursor.
            let painted = rows
                .iter()
                .filter_map(|r| r.split_once('│'))
                .find_map(|(_, pane)| pane.strip_prefix('▌'))
                .and_then(|row| row.split_whitespace().next())
                .and_then(|n| n.parse::<usize>().ok());
            if painted == Some(here) {
                return Ok(());
            }
            Err(spedri::Failure::new(format!(
                "the cursor is on line {here} but its row is not painted (cursor row shows {painted:?}): {rows:?}"
            )))
        }));
    }
    // The pane only scrolls when the line it moves to is out of view; scrolling to one already on
    // screen shifts every row under the user's eye for nothing. For this to be able to fail, the
    // scenario has to start scrolled away from where opening the file would put the pane, or a jump
    // that reopened it would land on the same scroll; and the target has to sit inside the view rather
    // than on its top row, where a jump that re-centred would agree by coincidence.
    if text == "the pane did not scroll" {
        return Some(Box::new(|world: &mut World| {
            let ui = &mut world.get_mut::<Overlay>()?.ui;
            // Read after painting: painting decides the scroll the user sees.
            crate::search::render_text(ui, 120, 30);
            spedri::expect_eq(ui.pane_scrolled(), false)
        }));
    }
    // Worded apart from `the selected file is …`, which `overlay_nav` claims as a Given that moves
    // the picker.
    if let Some(path) = text
        .strip_prefix("the selection is \"")
        .and_then(|r| r.strip_suffix('"'))
    {
        let path = path.to_string();
        return Some(Box::new(move |world: &mut World| {
            let ui = &world.get::<Overlay>()?.ui;
            spedri::expect_eq(ui.selected_path().unwrap_or("<none>"), path.as_str())
        }));
    }
    if text == "the overlay says no match to jump to" {
        return Some(Box::new(|world: &mut World| {
            if shown(world, "no match to jump to")? {
                return Ok(());
            }
            Err(miss("no match to jump to", world))
        }));
    }
    if let Some(want) = text
        .strip_prefix("the keys offered include \"")
        .and_then(|r| r.strip_suffix('"'))
    {
        let want = want.to_string();
        return Some(Box::new(move |world: &mut World| {
            let ui = &mut world.get_mut::<Overlay>()?.ui;
            // The footer alone: a lone `n` or `p` in file text or paths would be evidence of
            // nothing.
            let footer = crate::search::render_text(ui, 120, 30)
                .pop()
                .unwrap_or_default();
            // Whole keys only, split the way the hint writes them (`n/p match`): `p` sits inside
            // "scopes" and `n` inside "note", so a bare `contains` would pass on the wrong letters.
            let offered = footer
                .split(|c: char| !(c.is_alphanumeric() || c == '/'))
                .flat_map(|tok| tok.split('/'))
                .any(|k| k == want);
            if offered {
                return Ok(());
            }
            Err(spedri::Failure::new(format!(
                "`{want}` is not among the keys offered: {footer}"
            )))
        }));
    }
    None
}

/// The whole-file rule's own phrases; the keys and the cursor steps are the generic ones.
/// Whether a named file is listed, and whether a word in it is marked exactly, neither more nor less.
#[spedri::parser]
fn word_steps(line: &Line) -> Option<Action> {
    let text = line.to_string();
    for (tail, want) in [("\" is listed", true), ("\" is not listed", false)] {
        let Some(path) = text.strip_prefix('"').and_then(|r| r.strip_suffix(tail)) else {
            continue;
        };
        let path = path.to_string();
        return Some(Box::new(move |world: &mut World| {
            let ui = &world.get::<Overlay>()?.ui;
            let listed = ui.listed();
            if listed.contains(&path) == want {
                return Ok(());
            }
            Err(spedri::Failure::new(format!(
                "`{path}` {} listed: {listed:?}",
                if want { "is not" } else { "is" }
            )))
        }));
    }
    if let Some(rest) = text.strip_prefix('"')
        && let Some((word, path)) = rest.split_once("\" is marked whole in \"")
        && let Some(path) = path.strip_suffix('"')
    {
        let (word, path) = (word.to_string(), path.to_string());
        return Some(Box::new(move |world: &mut World| {
            let ui = &mut world.get_mut::<Overlay>()?.ui;
            pick(ui, &path)?;
            // Spans, not `body_marks`' rows: a row counts as marked if any of it is, which would let
            // `select` lit alone pass for `select_file`.
            let marked: Vec<String> = crate::search::marked(ui, 120, 30)
                .into_iter()
                .filter(|(_, bold)| *bold)
                .map(|(s, _)| s)
                .collect();
            if marked.contains(&word) {
                return Ok(());
            }
            Err(spedri::Failure::new(format!(
                "`{word}` is not marked whole; marked: {marked:?}"
            )))
        }));
    }
    None
}

#[spedri::parser]
fn whole_file_steps(line: &Line) -> Option<Action> {
    let text = line.to_string();
    // Pressed as a key, not set: the scenario is about what the key does, and a setter would let a
    // key that did nothing pass every scenario that starts from the whole file.
    if text == "the whole file is shown" {
        return Some(Box::new(|world: &mut World| {
            let ui = &mut world.get_mut::<Overlay>()?.ui;
            ui.on_key(char_key('f'));
            Ok(())
        }));
    }
    // `the pane shows line N` and its negation. Read off the rows the pane holds rather than parked
    // on: `park_at` grows the preview to reach any line it is asked for, so standing on line 1000
    // would prove line 1000 is shown whether or not the key did anything.
    for (head, want) in [
        ("the pane shows line ", true),
        ("the pane does not show line ", false),
    ] {
        let Some(n) = text.strip_prefix(head) else {
            continue;
        };
        let Ok(n) = n.parse::<usize>() else {
            return None;
        };
        return Some(Box::new(move |world: &mut World| {
            let ui = &world.get::<Overlay>()?.ui;
            spedri::expect_eq(ui.shows_line(n), want)
        }));
    }
    // With the whole file shown the title stops saying lines are left out, and still says how many
    // it holds, or a blank title would pass as well.
    if text == "the pane says no lines are left out" {
        return Some(Box::new(|world: &mut World| {
            let rows = drawn(world)?;
            let titled = rows.iter().any(|r| r.contains(" lines shown"));
            let hiding = rows.iter().find(|r| r.contains("more not shown"));
            match (titled, hiding) {
                (true, None) => Ok(()),
                (false, _) => Err(spedri::Failure::new(format!(
                    "the pane title does not say what it shows: {rows:?}"
                ))),
                (true, Some(r)) => Err(spedri::Failure::new(format!(
                    "the pane still leaves lines out: {r}"
                ))),
            }
        }));
    }
    None
}

/// Select `path` by name: the walk's order is not promised, so a step never counts its way to a
/// file.
fn pick(ui: &mut crate::search::Search, path: &str) -> Result<(), spedri::Failure> {
    let at = ui
        .results()
        .iter()
        .position(|h| h.path() == path)
        .ok_or_else(|| {
            spedri::Failure::new(format!(
                "`{path}` is not among the results: {:?}",
                ui.listed()
            ))
        })?;
    ui.select(at);
    Ok(())
}

fn matches_in(ui: &crate::search::Search, path: &str) -> Vec<usize> {
    ui.results()
        .iter()
        .find(|h| h.path() == path)
        .map(|h| h.lines.clone())
        .unwrap_or_default()
}

/// Park the cursor on `line`, refusing a line that did not answer: starting from context would test
/// a different jump.
fn stand_on(ui: &mut crate::search::Search, line: usize) -> Result<(), spedri::Failure> {
    let path = ui.selected_path().unwrap_or("<none>").to_string();
    let lines = matches_in(ui, &path);
    if !lines.contains(&line) {
        return Err(spedri::Failure::new(format!(
            "line {line} of `{path}` did not answer (matches: {lines:?})"
        )));
    }
    if !ui.park_at(line) {
        return Err(spedri::Failure::new(format!(
            "cannot put the cursor on line {line} of `{path}`"
        )));
    }
    Ok(())
}

/// The scope list the header prints when a search comes back empty. The broad parsers below absorb
/// or refuse most `the overlay says …` lines, and have to keep standing aside for this one: a line
/// two parsers claim is an ambiguity, whichever is declared first.
#[spedri::parser]
fn scope_list_shown_when_nothing_matched(line: &Line) -> Option<Action> {
    let text = line.to_string();
    if text == "the overlay says which scopes were searched"
        || text == "the header says which scopes it searched"
    {
        return Some(Box::new(|world: &mut World| {
            let o = world.get_mut::<Overlay>()?;
            let want = crate::search::scope_names(&o.ui.scopes);
            let screen = drawn(world)?.join(" ");
            if want.is_empty() {
                return Err(spedri::Failure::new(
                    "no scope is switched on, so there is nothing for the header to name"
                        .to_string(),
                ));
            }
            // `searched <scopes>`, not `<scopes>` alone: the header already says "0 files", which a
            // bare substring test would accept.
            let phrase = format!("searched {want}");
            if !screen.contains(&phrase) {
                return Err(spedri::Failure::new(format!(
                    "the header never says `{phrase}`: {screen}"
                )));
            }
            Ok(())
        }));
    }
    None
}

/// The content scope walks the tree as it is now, honouring .gitignore, so a checkout cannot
/// leave stale results: two files, one of them ignored.
#[spedri::parser]
fn working_tree(line: &Line) -> Option<Action> {
    let [] = pattern("the overlay shows file results", line)?;
    Some(Box::new(move |world: &mut World| {
        let dir = tempfile::tempdir().fail()?;
        let root = dir.path().to_path_buf();
        std::fs::write(root.join(".gitignore"), "gone.rs\n").fail()?;
        std::fs::write(root.join("app.rs"), "fn anchor() {}\n").fail()?;
        std::fs::write(root.join("gone.rs"), "fn anchor() {}\n").fail()?;
        world.insert(Tree { _dir: dir, root });
        Ok(())
    }))
}

#[spedri::parser]
fn checkout_swapped_the_tree(line: &Line) -> Option<Action> {
    let [] = pattern("\"git checkout\" swaps the working tree", line)?;
    // What a checkout does to the files: the ignored one arrives, the other leaves.
    Some(Box::new(move |world: &mut World| {
        let root = world.get::<Tree>()?.root.clone();
        std::fs::remove_file(root.join("app.rs")).fail()?;
        std::fs::write(root.join("gone.rs"), "fn anchor() {} // restored\n").fail()?;
        Ok(())
    }))
}

#[spedri::parser]
fn same_query_again(line: &Line) -> Option<Action> {
    let [] = pattern("the same query is run again", line)?;
    Some(Box::new(move |world: &mut World| {
        let root = world.get::<Tree>()?.root.clone();
        let out = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .fail()?
            .block_on(lumo_tools::FsSearch.run(json!({"query": "anchor"}), &ctx(&root)));
        let hits: Vec<String> = out
            .content
            .lines()
            .filter_map(|l| l.split(':').next().map(str::to_owned))
            .collect();
        world.insert(Hits(hits));
        Ok(())
    }))
}

#[spedri::parser]
fn results_come_from_now(line: &Line) -> Option<Action> {
    let [] = pattern("the results come from the files as they are now", line)?;
    // Nothing indexed the old state: the file that left is absent, the one that arrived is still
    // skipped by .gitignore.
    Some(Box::new(move |world: &mut World| {
        expect_eq(world.get::<Hits>()?.0.clone(), vec!["gone.rs".to_string()])
    }))
}

/// The file scope is the completion index, which is gitignore-aware and rescans in the background.
#[spedri::parser]
fn file_scope_index(line: &Line) -> Option<Action> {
    let [] = pattern("the file scope scans the workspace", line)?;
    Some(Box::new(move |world: &mut World| {
        let dir = tempfile::tempdir().fail()?;
        let root = dir.path().to_path_buf();
        std::fs::write(root.join(".gitignore"), "vendor/\n").fail()?;
        std::fs::create_dir_all(root.join("vendor")).fail()?;
        std::fs::write(root.join("vendor/big.rs"), "").fail()?;
        std::fs::write(root.join("app.rs"), "").fail()?;
        let index = crate::complete::FileIndex::spawn(root);
        let mut files = Vec::new();
        for _ in 0..200 {
            files = index.get().to_vec();
            if !files.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        world.insert(Indexed(files));
        Ok(())
    }))
}

#[spedri::parser]
fn index_skips_ignored(line: &Line) -> Option<Action> {
    let [] = pattern("it lists tracked files and skips ignored ones", line)?;
    Some(Box::new(move |world: &mut World| {
        let files = world.get::<Indexed>()?.0.clone();
        expect_eq(files.contains(&"app.rs".to_string()), true)?;
        expect_eq(files.iter().any(|f| f.starts_with("vendor")), false)
    }))
}

// Steps for behaviour that does not exist yet claim their lines and fail saying so: a `@pending`
// scenario has to fail for the missing behaviour, not for a step nobody wrote.

/// Setup steps: absorbed, because the check that follows is what decides the scenario.
const SETUP: &[&str] = &[
    "the prompt is empty",
    "Lumo runs with --inline",
    "session history is turned on",
    "a subagent session holds the only match",
    "docs exceeds its timeout",
    "proton-foundation-search is unavailable",
    "a session is indexed",
    "the overlay opens",
    "the search is in flight",
    "files answers at once and session history is still running",
    "another project path is added to the search",
    "session history for other projects is turned on",
    "two projects hold sessions",
    "files, contents and docs all answer within 2 seconds",
    "files answered and session history is still running",
    "session history answered after the deadline",
    "a provider returns scores it cannot compare",
    "2 seconds have passed",
    "session history answers",
    "its text is retrieved from the index",
    "the results are listed",
    "the file results are listed",
    "the cursor is on a result ranked 40th",
    "late results are waiting behind \"show more findings\"",
];

/// Checks that need the overlay, a scope registry, a result or a rendered block: none exist.
const ABSENT: &[&str] = &[
    // Not "the overlay is open": SETUP answers that one.
    "results are shown",
    "nothing is drawn into the scrollback as an overlay",
    "the results are empty",
    "the file results are already listed",
    "results from other scopes are unaffected",
    "its files and contents are searched by walking",
    "no index is written for it",
    "each project is searched by its own engine",
    "the results are ranked together",
    "they are ordered by relevance across the three sources",
    "no source is grouped ahead of another",
    "the listed results are unchanged",
    "\"show more findings\" is offered",
    "the overlay no longer says \"still searching...\"",
    "the overlay names the unranked provider",
    "those results are listed after the ranked ones",
    "the cursor is on the result it was on",
    "the cursor is on that same result",
    "the view scrolls so that result is visible",
    "session history is shown as unavailable, with the reason",
    "it equals the text in the signed trace",
    "files, contents and docs still work",
];

/// Heads whose tail names something no result or block can carry yet.
const HANDLES: &[&str] = &[
    "its handle is ",
    "the results are re-ranked across both sources",
    "the footer says ",
    // Not "the overlay says ": a head that broad would refuse the empty-result scope line, which is
    // implemented.
    "the overlay says session history",
];

/// Block-content checks live in `annotations`, which owns the message shape; search states them too
/// and defers there rather than claiming the same line twice.
const BLOCK: &[&str] = &["the block says ", "the block holds "];

/// `5 lines`, `1 KiB`: the two shapes this spec asks a block to hold.
fn is_count_or_cap(want: &str) -> bool {
    let Some((n, unit)) = want.split_once(' ') else {
        return false;
    };
    n.parse::<usize>().is_ok() && (unit == "lines" || unit == "KiB")
}

/// Whether the block quotes the line the note was made on.
fn matched_line_check() -> Action {
    Box::new(|world: &mut World| {
        let msg = &rendered_message(world)?;
        let ui = &world.get::<Overlay>()?.ui;
        let want = ui
            .notes()
            .first()
            .and_then(|(_, _, text, _)| text.lines().next().map(str::to_string));
        match want {
            None => Err(spedri::Failure::new(
                "the note quotes no text, so there is no matched line to look for".to_string(),
            )),
            Some(w) if msg.contains(&w) => Ok(()),
            Some(w) => Err(spedri::Failure::new(format!(
                "the block does not hold the matched line {w:?}"
            ))),
        }
    })
}

/// The text inside the first fenced block, which is where a snippet lives.
fn fenced_text(msg: &str) -> String {
    let mut inside = false;
    msg.lines()
        .filter(|l| {
            if l.trim_start().starts_with("```") {
                inside = !inside;
                return false;
            }
            inside
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn fenced_lines(msg: &str) -> usize {
    let mut inside = false;
    msg.lines()
        .filter(|l| {
            if l.trim_start().starts_with("```") {
                inside = !inside;
                return false;
            }
            inside
        })
        .count()
}

/// The rows of context the preview opens with, so a scenario can say where the cursor lands without
/// restating a constant it cannot see.
const CONTEXT_SHOWN: usize = crate::search::CONTEXT;

/// The message the annotations spec holds once something renders one. Search fills it from its own
/// `feedback()`; reading anything else would compare the block against a string no code produced.
fn rendered_message(world: &mut World) -> Result<String, spedri::Failure> {
    let msg = world
        .get::<crate::spec::annotations::Rendered>()?
        .0
        .clone()
        .unwrap_or_default();
    if msg.is_empty() {
        return Err(spedri::Failure::new(
            "nothing has rendered a message in this scenario".to_string(),
        ));
    }
    Ok(msg)
}

/// The annotations spec's fixture: the navigation workspace with one note of `text` on the line
/// that answers. Built here so the two specs cannot describe different fixtures under the same
/// words.
pub(crate) fn fixture_with_note(
    _world: &mut World,
    text: &str,
) -> Result<Overlay, spedri::Failure> {
    let mut o = overlay("anchor")?;
    o.ui.on_key(press("c")?);
    for ch in text.chars() {
        let name = if ch == ' ' {
            "space".to_string()
        } else {
            ch.to_string()
        };
        o.ui.on_key(press(&name)?);
    }
    o.ui.on_key(press("enter")?);
    if o.ui.note_count() != 1 {
        return Err(spedri::Failure::new(format!(
            "typed a note and the overlay holds {}",
            o.ui.note_count()
        )));
    }
    Ok(o)
}

/// The annotations fixture with the cursor on `line` of `path`, reached by keys: parking it by hand
/// would let a note anchor somewhere the scenario never mentioned.
pub(crate) fn fixture_at(
    _world: &mut World,
    path: &str,
    line: usize,
) -> Result<Overlay, spedri::Failure> {
    let mut o = overlay_long(path, line + 40)?;
    let want =
        o.ui.results()
            .iter()
            .position(|h| h.path() == path)
            .ok_or_else(|| {
                spedri::Failure::new(format!(
                    "`{path}` is not among the results: {:?}",
                    o.ui.results().iter().map(|h| h.path()).collect::<Vec<_>>()
                ))
            })?;
    // `step_picker` cycles, so the bound is the number of results, not a sentinel.
    let total = o.ui.results().len();
    for _ in 0..total {
        if o.ui.selected_path() == Some(path) {
            break;
        }
        o.ui.step_picker(1);
    }
    if o.ui.selected_path() != Some(path) {
        return Err(spedri::Failure::new(format!(
            "cannot reach `{path}` in the picker (wanted slot {want})"
        )));
    }
    // The preview opens above the match, so the offset is measured from where it lands, not
    // assumed.
    o.ui.on_key(press("enter")?);
    let Some(start) = o.ui.preview_line() else {
        return Err(spedri::Failure::new(
            "the file opened on no line".to_string(),
        ));
    };
    if !o.ui.park_at(line) {
        return Err(spedri::Failure::new(format!(
            "cannot put the cursor on line {line} of `{path}`"
        )));
    }
    let _ = start;
    Ok(o)
}

/// A workspace holding `path` with at least `lines` lines and `anchor` on line 1, for locators
/// deeper than the 200-line fixture reaches.
fn overlay_long(path: &str, lines: usize) -> Result<Overlay, spedri::Failure> {
    let say = |e: std::io::Error| spedri::Failure::new(e.to_string());
    let dir = tempfile::tempdir().map_err(say)?;
    let root = dir.path().to_path_buf();
    std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&root)
        .status()
        .map_err(say)?;
    let full = root.join(path);
    if let Some(parent) = full.parent() {
        std::fs::create_dir_all(parent).map_err(say)?;
    }
    let body: String = (1..=lines)
        .map(|i| {
            if i == 1 {
                "fn anchor() {}
"
                .to_string()
            } else {
                format!(
                    "line {i}
"
                )
            }
        })
        .collect();
    std::fs::write(full, body).map_err(say)?;
    let ui = crate::search::Search::new(root, "anchor".to_string());
    if ui.results().is_empty() {
        return Err(spedri::Failure::new(
            "the long fixture is not searchable".to_string(),
        ));
    }
    Ok(Overlay {
        _dir: std::sync::Arc::new(dir),
        ui,
    })
}

/// The workspace as found, taken before a search runs so afterwards can be compared with it.
pub(crate) struct TreeBefore(pub(crate) Vec<String>);

/// Every path under `root`, relative, ignoring `.git`. Sorted, so two listings compare by content.
fn listing(root: &std::path::Path) -> Result<Vec<String>, spedri::Failure> {
    let mut out = Vec::new();
    for e in ignore::WalkBuilder::new(root)
        .hidden(false)
        .require_git(true)
        .filter_entry(|e| e.file_name() != ".git")
        .build()
        .flatten()
    {
        if let Ok(rel) = e.path().strip_prefix(root) {
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
    out.sort();
    Ok(out)
}

/// What a scope check asks for, so one loop serves every wording.
enum Scope {
    Trio,
    Sessions(bool),
    Others(bool),
}

pub(crate) struct Overlay {
    /// Shared so a re-opened overlay can hold the same workspace while the overlay it replaces is
    /// still alive: inserting the new one drops the old, and an owned tempdir would take the files with
    /// it.
    _dir: std::sync::Arc<tempfile::TempDir>,
    ui: crate::search::Search,
}

impl Overlay {
    /// The overlay on stage, for the annotations spec to render a real message from.
    pub(crate) fn ui(&self) -> &crate::search::Search {
        &self.ui
    }

    pub(crate) fn ui_mut(&mut self) -> &mut crate::search::Search {
        &mut self.ui
    }
}

/// The workspace the search scenarios name, built and not searched: the term deep inside two files,
/// a match by name and text, an unreadable file and an ignored twin.
fn fixture() -> Result<(std::sync::Arc<tempfile::TempDir>, std::path::PathBuf), spedri::Failure> {
    let say = |e: std::io::Error| spedri::Failure::new(e.to_string());
    let dir = tempfile::tempdir().map_err(say)?;
    let root = dir.path().to_path_buf();
    let mk = |rel: &str, body: &[u8]| -> Result<(), spedri::Failure> {
        let full = root.join(rel);
        if let Some(p) = full.parent() {
            std::fs::create_dir_all(p).map_err(say)?;
        }
        std::fs::write(full, body).map_err(say)
    };
    std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&root)
        .status()
        .map_err(say)?;
    mk(".gitignore", b"vendor/\n")?;
    let deep: String = (1..=200)
        .map(|i| {
            if i == 120 {
                "fn anchor() {}\n".to_string()
            } else {
                format!("line {i}\n")
            }
        })
        .collect();
    // Named for the term the specs search, so a file-name-scoped query finds it too: `file:anchor`
    // has to return a result before a step can ask whether its preview stayed unmarked.
    mk("src/anchor.rs", deep.as_bytes())?;
    mk("src/app.rs", deep.as_bytes())?;
    // A third match, so a scenario can ask for three results and still mean distinct files.
    mk("src/more_anchor.rs", deep.as_bytes())?;
    // Named by `app` and holding it as text, so it is the fixture's answer-both-ways case.
    mk("src/apply.rs", b"fn app() {}\n")?;
    // A snake_case identifier, whose underscore a word has to keep.
    mk("src/pick.rs", b"fn select_file() {}\n")?;
    mk("vendor/app.rs", b"fn anchor() {}\n")?;
    mk("logo.png", &[0u8, 1, 2, 3])?;
    let dir = std::sync::Arc::new(dir);
    Ok((dir, root))
}

/// The same workspace with a query already run, as `/search <query>` opens it.
pub(crate) fn overlay(query: &str) -> Result<Overlay, spedri::Failure> {
    let (dir, root) = fixture()?;
    let ui = crate::search::Search::new(root, query.to_string());
    Ok(Overlay { _dir: dir, ui })
}

fn drawn(world: &mut World) -> Result<Vec<String>, spedri::Failure> {
    let ui = &mut world.get_mut::<Overlay>()?.ui;
    // Painting scrolls the pane to the answer and clamps the cursor to what fits, so record here:
    // a later "did it move" check compares against the screen the user was actually shown.
    ui.remember_query();
    Ok(crate::search::render_text(ui, 120, 30))
}

fn shown(world: &mut World, needle: &str) -> Result<bool, spedri::Failure> {
    Ok(drawn(world)?.iter().any(|l| l.contains(needle)))
}

/// The list's own row for the picked file, or `None` when the list drew none.
///
/// A substring check on the flattened frame cannot tell the list from the preview: `L120` matches a
/// line number in the file, and the pane's title repeats the path. So this keeps the row wearing
/// the picker's `▌` and cuts it at the `│` divider; the preview's cursor row wears the same glyph,
/// so the divider is what separates them. Below 100 columns the list is not drawn, which is why
/// these steps render at 120.
///
/// It takes no path on purpose: a fallback to the title when the list has no row for X would answer
/// for it.
fn row_of(ui: &mut crate::search::Search) -> Option<String> {
    // `render` clamps the cursor and advances the scroll, so reading the screen is a write. Rebase
    // the baseline afterwards, as `drawn` does, or a later `the cursor moved` compares against a
    // position this read caused.
    let frame = ui.render(120, 30).0;
    ui.remember_query();
    frame
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|sp| sp.content.as_ref())
                // Stop at the divider: past it is the preview, not the row.
                .take_while(|c| !c.starts_with('│'))
                .collect::<String>()
        })
        .find(|row| row.starts_with('▌'))
        .map(|row| row.trim_end().to_string())
}

fn miss(needle: &str, world: &mut World) -> spedri::Failure {
    let rows = match drawn(world) {
        Ok(r) => r,
        Err(e) => return e,
    };
    spedri::Failure::new(format!(
        "`{needle}` is not on screen: {:?}",
        rows.iter().take(4).cloned().collect::<Vec<_>>()
    ))
}

/// A character key, unmodified — the way it arrives while the query editor has the keyboard.
fn char_key(c: char) -> crossterm::event::KeyEvent {
    crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Char(c),
        crossterm::event::KeyModifiers::NONE,
    )
}

/// A key by the name the spec uses, including the shifted pair the picker shares with review.
pub(crate) fn key(name: &str) -> Option<crossterm::event::KeyEvent> {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    // Modifiers lead the name, as the footer writes `ctrl+f`; without this a bare `f` is pressed
    // and a test about a modifier passes by ignoring it. Names are case-folded (`Esc`, `Enter`); a
    // single character is not, since `N` and `n` are different keys.
    let lower = name.to_lowercase();
    let (mods, skip) = if lower.starts_with("ctrl+") {
        (KeyModifiers::CONTROL, "ctrl+".len())
    } else if lower.starts_with("shift+") {
        (KeyModifiers::SHIFT, "shift+".len())
    } else {
        (KeyModifiers::NONE, 0)
    };
    let (code, as_written) = (lower.get(skip..)?, name.get(skip..)?);
    let code = match code {
        "tab" => KeyCode::Tab,
        "backtab" => KeyCode::BackTab,
        "right" => KeyCode::Right,
        "left" => KeyCode::Left,
        "down" => KeyCode::Down,
        "up" => KeyCode::Up,
        "enter" => KeyCode::Enter,
        "esc" | "escape" => KeyCode::Esc,
        "backspace" => KeyCode::Backspace,
        "space" => KeyCode::Char(' '),
        _ if as_written.chars().count() == 1 => KeyCode::Char(as_written.chars().next()?),
        _ => return None,
    };
    Some(KeyEvent::new(code, mods))
}

/// [`key`] inside a step: a name it does not know fails the step with that name, rather than
/// panicking with a trace that does not say which step asked for it.
pub(crate) fn press(name: &str) -> Result<crossterm::event::KeyEvent, spedri::Failure> {
    key(name).ok_or_else(|| spedri::Failure::new(format!("no key is called `{name}`")))
}

/// Text as written, minus the quotes an Examples table wraps around a placeholder.
fn bare(text: &str) -> &str {
    text.trim().trim_matches('"')
}

#[spedri::parser]
fn overlay_nav(line: &Line) -> Option<Action> {
    let text = line.to_string();
    // Opening the editor by key rather than by construction, so a scenario exercises the switch a
    // user makes and not a state set up behind their back.
    if text == "the query editor is opened" || text == "the query is being edited" {
        return Some(Box::new(|world: &mut World| {
            world.get_mut::<Overlay>()?.ui.edit();
            Ok(())
        }));
    }
    if text == "the block holds the matched line" {
        return Some(matched_line_check());
    }
    // Both ways: a cut that went unmentioned, and a notice over a snippet that arrived whole. An
    // agent told a whole snippet is partial stops trusting it.
    if text == "the block says whether it was cut" {
        return Some(Box::new(|world: &mut World| {
            let msg = &rendered_message(world)?;
            // Decided from the snippet's length against the budget, not from the flag the block is
            // built from, which would compare the notice with the value that produced it.
            let notes = world.get::<Overlay>()?.ui.notes();
            let over_budget = notes.first().is_some_and(|(_, _, text, _)| {
                text.chars().count() >= crate::search::SNIPPET_CHARS
            });
            let says_so = msg.contains("truncated");
            match (over_budget, says_so) {
                (true, true) | (false, false) => Ok(()),
                (true, false) => Err(spedri::Failure::new(
                    "the snippet was cut and the block never says so".to_string(),
                )),
                (false, true) => Err(spedri::Failure::new(
                    "the block claims a cut on a snippet that arrived whole".to_string(),
                )),
            }
        }));
    }
    // The shape comes from the Examples table, so a row that cannot be built fails here rather than
    // quietly satisfying a later check.
    if let Some(rest) = text.strip_prefix("an annotation whose snippet is ") {
        let (l_part, b_part) = rest.split_once(" holding ")?;
        // An Examples table arrives quoted: `"200 lines" holding "100 B"`.
        let l_part = bare(l_part);
        let b_part = bare(b_part);
        let lines: usize = l_part.trim().trim_end_matches(" lines").parse().ok()?;
        let kb: usize = b_part
            .trim()
            .trim_end_matches(" KiB")
            .trim_end_matches(" B")
            .parse()
            .ok()?;
        let wide = if b_part.contains("KiB") {
            kb * 1024
        } else {
            kb
        };
        return Some(Box::new(move |world: &mut World| {
            let say = |e: std::io::Error| spedri::Failure::new(e.to_string());
            let dir = tempfile::tempdir().map_err(say)?;
            let root = dir.path().to_path_buf();
            std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(&root)
                .status()
                .map_err(say)?;
            let mid = (lines / 2).max(1);
            let body: String = (1..=lines)
                .map(|i| {
                    if i == mid {
                        format!("fn anchor {}\n", "x".repeat(wide))
                    } else {
                        format!("line {i}\n")
                    }
                })
                .collect();
            std::fs::write(root.join("big.rs"), body).map_err(say)?;
            let mut ui = crate::search::Search::new(root, "anchor".to_string());
            if ui.results().is_empty() {
                return Err(spedri::Failure::new(
                    "the fixture is not searchable".to_string(),
                ));
            }
            ui.on_key(press("c")?);
            for ch in "note".chars() {
                ui.on_key(press(&ch.to_string())?);
            }
            ui.on_key(press("enter")?);
            // The note must sit on the long line or no clamp binds, checked against the file rather
            // than the budget, since whether the budget binds is what the scenario measures. The
            // window opens two lines above the line that answered, which is where the cursor rests
            // and the note lands; stated as an offset, so a preview that opens elsewhere fails here
            // instead of the clamp rows measuring a different line.
            let mid = (lines / 2).max(1);
            let landed = ui.notes().first().map(|(_, l, _, _)| *l);
            let edge = mid.saturating_sub(CONTEXT_SHOWN).max(1);
            if landed != Some(edge) {
                return Err(spedri::Failure::new(format!(
                    "the note landed on line {landed:?}, not the match at {mid}"
                )));
            }
            if ui.note_count() != 1 {
                return Err(spedri::Failure::new(format!(
                    "{} notes, expected 1",
                    ui.note_count()
                )));
            }
            world.insert(Overlay {
                _dir: std::sync::Arc::new(dir),
                ui,
            });
            Ok(())
        }));
    }
    // Claims only the shapes this spec measures — a line count or a KiB figure. Anything else that
    // starts the same way (`the block holds the snippet`, in another spec) is left for that spec's
    // parser: claiming a bare prefix here collides with it in spedri's ambiguity check.
    if let Some(rest) = text
        .strip_prefix("the block holds ")
        .filter(|r| is_count_or_cap(bare(r)))
    {
        let want = bare(rest).to_string();
        return Some(Box::new(move |world: &mut World| {
            let msg = &rendered_message(world)?;
            let kept = fenced_text(msg);
            if want.ends_with("lines") {
                let n = want.split_whitespace().next().unwrap_or("0");
                let n: usize = n.parse().unwrap_or(0);
                let got = kept.lines().filter(|l| !l.is_empty()).count();
                return if got == n {
                    Ok(())
                } else {
                    Err(spedri::Failure::new(format!(
                        "the snippet holds {got} lines, not {n}"
                    )))
                };
            }
            if want.ends_with("KiB") {
                let kb: usize = want
                    .split_whitespace()
                    .next()
                    .unwrap_or("0")
                    .parse()
                    .unwrap_or(0);
                let budget = kb * 1024;
                let got = kept.chars().count();
                // The budget as a ceiling, not a target. Spending it to the last character would
                // mean dropping a line that fit, which is a worse snippet for the same cost — so a
                // row that fits inside passes, and only an overshoot fails.
                return if got <= budget {
                    Ok(())
                } else {
                    Err(spedri::Failure::new(format!(
                        "the snippet is {got} characters, over the {budget} the {kb} KiB clamp allows"
                    )))
                };
            }
            Err(spedri::Failure::new(format!(
                "no idea how to check a block holding {want:?}"
            )))
        }));
    }
    if text == "the block says it is truncated" {
        return Some(Box::new(|world: &mut World| {
            let msg = &rendered_message(world)?;
            // Only meaningful where a limit bound: demanding the notice over five short lines that
            // all fit would ask the overlay to lie.
            let wide = world
                .get::<Overlay>()?
                .ui
                .notes()
                .first()
                .is_some_and(|(_, _, text, _)| text.chars().count() > 1024);
            if !wide {
                return Err(spedri::Failure::new(
                    "nothing was over the budget, so the block must not claim a cut".to_string(),
                ));
            }
            if msg.contains("truncated") {
                Ok(())
            } else {
                Err(spedri::Failure::new(format!(
                    "the block never says it was cut:\n{msg}"
                )))
            }
        }));
    }
    // An annotation placed where a window has room on both sides, so "5 lines" measures the clamp
    // rather than the end of the file.
    if text == "an annotation whose match sits mid-file" {
        return Some(Box::new(|world: &mut World| {
            let mut o = overlay("anchor")?;
            let ui = &mut o.ui;
            ui.on_key(press("c")?);
            for ch in "why this".chars() {
                let name = if ch == ' ' {
                    "space".to_string()
                } else {
                    ch.to_string()
                };
                ui.on_key(press(&name)?);
            }
            ui.on_key(press("enter")?);
            // Read back where it landed: "mid-file" is a claim about the note, and asserting it here
            // stops the scenario passing on a note pinned to line 1.
            let notes = ui.notes();
            let mid = notes.first().is_some_and(|(_, line, _, _)| *line > 10);
            if !mid {
                return Err(spedri::Failure::new(format!(
                    "the note is not mid-file: {notes:?}"
                )));
            }
            world.insert(o);
            Ok(())
        }));
    }
    if text == "the block holds 5 lines" {
        return Some(Box::new(|world: &mut World| {
            let msg = &rendered_message(world)?;
            let kept = fenced_lines(msg);
            if kept == 5 {
                Ok(())
            } else {
                Err(spedri::Failure::new(format!(
                    "the snippet holds {kept} lines, not 5:\n{msg}"
                )))
            }
        }));
    }
    // A corpus big enough that "only what was annotated is sent" could not be satisfied by an
    // accident of fixture size: 40 files, two of them annotated.
    if text == "40 results of which 2 are annotated" {
        return Some(Box::new(|world: &mut World| {
            let say = |e: std::io::Error| spedri::Failure::new(e.to_string());
            let dir = tempfile::tempdir().map_err(say)?;
            let root = dir.path().to_path_buf();
            std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(&root)
                .status()
                .map_err(say)?;
            for i in 0..40 {
                std::fs::write(
                    root.join(format!("f{i}.rs")),
                    format!("fn anchor_{i}() {{}}\n"),
                )
                .map_err(say)?;
            }
            let mut ui = crate::search::Search::new(root, "anchor".to_string());
            if ui.results().len() != 40 {
                return Err(spedri::Failure::new(format!(
                    "the corpus lists {} files, not 40",
                    ui.results().len()
                )));
            }
            // Two of them, by keys, so the count under test is one the overlay itself recorded.
            for _ in 0..2 {
                ui.on_key(press("c")?);
                for ch in "note".chars() {
                    ui.on_key(press(&ch.to_string())?);
                }
                ui.on_key(press("enter")?);
                ui.on_key(press("tab")?);
            }
            if ui.note_count() != 2 {
                return Err(spedri::Failure::new(format!(
                    "{} annotations were made, not 2 — the picker walk is not what this expects",
                    ui.note_count()
                )));
            }
            world.insert(Overlay {
                _dir: std::sync::Arc::new(dir),
                ui,
            });
            Ok(())
        }));
    }
    // Sending means what the app does with it: the message `q`→`y` hands over, read from the same
    // call the app makes rather than a copy written out here.
    if text == "the annotations are sent" {
        return Some(Box::new(|world: &mut World| {
            let ui = &world.get::<Overlay>()?.ui;
            if ui.note_count() == 0 {
                return Err(spedri::Failure::new(
                    "there is nothing annotated, so sending proves nothing".to_string(),
                ));
            }
            world.insert(crate::spec::annotations::Rendered(Some(ui.feedback())));
            Ok(())
        }));
    }
    if text == "the message carries 2 blocks" {
        return Some(Box::new(|world: &mut World| {
            let msg = &rendered_message(world)?;
            // A block is a locator line: `path:line`. Counting those rather than any separator keeps
            // the preamble and the fences out of the tally.
            let blocks = msg
                .lines()
                .filter(|l| {
                    l.contains(".rs:")
                        && l.trim_start()
                            .chars()
                            .next()
                            .is_some_and(|c| c.is_alphabetic())
                })
                .count();
            if blocks == 2 {
                Ok(())
            } else {
                Err(spedri::Failure::new(format!(
                    "the message carries {blocks} blocks, not 2:\n{msg}"
                )))
            }
        }));
    }
    // Made with the keys a user presses: absorbed as a no-op, `nothing is sent` would hold over a
    // list with nothing to send.
    if text == "a result carries an annotation" {
        return Some(Box::new(|world: &mut World| {
            let ui = &mut world.get_mut::<Overlay>()?.ui;
            // A bare overlay has nothing to annotate, so search for the fixture's term first.
            if ui.results().is_empty() {
                for c in "anchor".chars() {
                    ui.type_into_query(c);
                }
                ui.run_query();
            }
            if ui.results().is_empty() {
                return Err(spedri::Failure::new(
                    "no result to annotate after searching".to_string(),
                ));
            }
            ui.on_key(press("c")?);
            for ch in "look here".chars() {
                // Typed directly: a space has to arrive as the character, not as the word "space",
                // which the named-key arm would type out.
                ui.type_into_query(ch);
            }
            ui.on_key(press("enter")?);
            if ui.mode() != crate::search::Mode::Browse {
                return Err(spedri::Failure::new(format!(
                    "annotating left the overlay in {:?} rather than reading results",
                    ui.mode()
                )));
            }
            if ui.note_count() == 0 {
                return Err(spedri::Failure::new(
                    "no annotation was made, so the scenario would prove nothing".to_string(),
                ));
            }
            Ok(())
        }));
    }
    // The verdict of the key just pressed. Pixels cannot settle this: the app drops the overlay on
    // Close, so a spec inspecting the Search it still holds sees a live view either way. What it can
    // see is what the app itself was told to do.
    if text == "the overlay closes" {
        return Some(Box::new(|world: &mut World| {
            let ui = &world.get::<Overlay>()?.ui;
            match ui.last_outcome() {
                Some(crate::search::Outcome::Close) => Ok(()),
                other => Err(spedri::Failure::new(format!(
                    "the key returned {other:?}, not Close"
                ))),
            }
        }));
    }
    if text == "nothing is sent to the agent" {
        return Some(Box::new(|world: &mut World| {
            let ui = &world.get::<Overlay>()?.ui;
            // Against a note that exists. Otherwise this passes on an empty list, where nothing was
            // sent whatever the overlay did.
            if ui.note_count() == 0 {
                return Err(spedri::Failure::new(
                    "there is no annotation, so nothing being sent proves nothing".to_string(),
                ));
            }
            match ui.last_outcome() {
                Some(crate::search::Outcome::Send(text)) => Err(spedri::Failure::new(format!(
                    "the key sent the annotation to the agent: {text:?}"
                ))),
                Some(_) => Ok(()),
                None => Err(spedri::Failure::new("no key was pressed".to_string())),
            }
        }));
    }
    if text == "it is asking for a note" || text == "it is not asking for a note" {
        let wants = text.starts_with("it is asking");
        return Some(Box::new(move |world: &mut World| {
            let open = world.get::<Overlay>()?.ui.input_open();
            if open == wants {
                Ok(())
            } else if wants {
                Err(spedri::Failure::new("no note prompt came up".to_string()))
            } else {
                Err(spedri::Failure::new("a note prompt came up".to_string()))
            }
        }));
    }
    // Inside the file, on a line a note can point at. The other `the cursor is …` lines belong to
    // the parsers that own them.
    if bare(text.strip_prefix("the cursor is ").unwrap_or_default()) == "on a line" {
        return Some(Box::new(|world: &mut World| {
            let ui = &mut world.get_mut::<Overlay>()?.ui;
            ui.remember_query();
            ui.on_key(press("down")?);
            Ok(())
        }));
    }
    // The note prompt, which swallows every key while it is open.
    if text == "a note is being written" {
        return Some(Box::new(|world: &mut World| {
            let ui = &mut world.get_mut::<Overlay>()?.ui;
            ui.remember_query();
            ui.on_key(press("down")?);
            ui.on_key(press("enter")?);
            if ui.input_open() {
                Ok(())
            } else {
                Err(spedri::Failure::new(
                    "no note prompt came up to write into".to_string(),
                ))
            }
        }));
    }
    // Every result answered from its own text, which is what a `content:` term promises: a file that
    // matched only by being named has no lines to show.
    if text == "every result answers in its text" {
        return Some(Box::new(|world: &mut World| {
            let hits = &world.get::<Overlay>()?.ui.results();
            let bare: Vec<&str> = hits
                .iter()
                .filter(|h| h.lines.is_empty())
                .map(|h| h.path())
                .collect();
            if bare.is_empty() && !hits.is_empty() {
                Ok(())
            } else if hits.is_empty() {
                Err(spedri::Failure::new("no result at all".to_string()))
            } else {
                Err(spedri::Failure::new(format!(
                    "matched by name alone, not by text: {bare:?}"
                )))
            }
        }));
    }
    // A term scoped to contents has no business marking the title.
    if text == "the file's name is not marked" {
        return Some(Box::new(|world: &mut World| {
            let ui = &mut world.get_mut::<Overlay>()?.ui;
            let path = match ui.selected_path() {
                Some(p) => p.to_string(),
                None => {
                    return Err(spedri::Failure::new("no file under the picker".to_string()));
                }
            };
            let name = path.rsplit('/').next().unwrap_or(&path).to_string();
            // The list and the title draw the picked file bold because it is picked; a marked match
            // is the accent colour, which is what this checks.
            let painted = preview_paints(ui, &name);
            if painted {
                Err(spedri::Failure::new(format!(
                    "the file's name `{name}` was painted as a match by a content term"
                )))
            } else {
                Ok(())
            }
        }));
    }
    // Both halves matter: a positive check alone can never fail, because the preview beside the
    // list prints line numbers a row could match by accident.
    if let Some(rest) = text
        .strip_prefix("its row says ")
        .or_else(|| text.strip_prefix("its row omits "))
    {
        let want = bare(rest).to_string();
        let omitted = text.starts_with("its row omits ");
        return Some(Box::new(move |world: &mut World| {
            let ui = &mut world.get_mut::<Overlay>()?.ui;
            let path = ui
                .selected_path()
                .map(str::to_string)
                .ok_or_else(|| spedri::Failure::new("no file under the picker".to_string()))?;
            // A missing row is not a row that stayed quiet: the negative check would pass on it.
            let row = match row_of(ui) {
                Some(r) => r,
                None => {
                    return Err(spedri::Failure::new(format!(
                        "the list drew no row, so `{path}` was never checked"
                    )));
                }
            };
            if !row.contains(&path) {
                return Err(spedri::Failure::new(format!(
                    "the row read is not `{path}`, so it came from outside the list: `{row}`"
                )));
            }
            match (omitted, row.contains(&want)) {
                (false, true) | (true, false) => Ok(()),
                (false, false) => Err(spedri::Failure::new(format!(
                    "the row for `{path}` does not say `{want}`: `{row}`"
                ))),
                (true, true) => Err(spedri::Failure::new(format!(
                    "the row for `{path}` says `{want}`, which belongs to the preview: `{row}`"
                ))),
            }
        }));
    }
    if text == "the note is still being written" {
        return Some(Box::new(|world: &mut World| {
            if world.get::<Overlay>()?.ui.input_open() {
                Ok(())
            } else {
                Err(spedri::Failure::new("the note prompt closed".to_string()))
            }
        }));
    }

    if let Some(rest) = text
        .strip_prefix("the overlay is in the mode that ")
        .or_else(|| {
            text.strip_prefix("the overlay is ").and_then(|r| {
                let r = bare(r);
                (r == "reading results" || r == "writing a query").then_some(r)
            })
        })
    {
        let writing = bare(rest).ends_with("writing a query");
        return Some(Box::new(move |world: &mut World| {
            let want = if writing {
                crate::search::Mode::Query
            } else {
                crate::search::Mode::Browse
            };
            spedri::expect_eq(world.get::<Overlay>()?.ui.mode(), want)
        }));
    }
    if let Some(rest) = text.strip_suffix(" is pressed three times") {
        let name = rest.trim().to_string();
        return Some(Box::new(move |world: &mut World| {
            for _ in 0..3 {
                let k =
                    key(&name).ok_or_else(|| spedri::Failure::new(format!("no key `{name}`")))?;
                world.get_mut::<Overlay>()?.ui.on_key(k);
            }
            Ok(())
        }));
    }
    if text == "the query is cleared and being edited" {
        return Some(Box::new(|world: &mut World| {
            let ui = &mut world.get_mut::<Overlay>()?.ui;
            ui.edit();
            while !ui.query().is_empty() {
                ui.on_key(press("backspace")?);
            }
            Ok(())
        }));
    }
    if text == "the overlay is still open" {
        return Some(Box::new(|world: &mut World| {
            // The overlay exists only while the app holds it; reaching this step at all means no key
            // closed it. Assert the mode too, so `q` cannot satisfy it by having quit into a new view.
            let ui = &world.get::<Overlay>()?.ui;
            if ui.mode() == crate::search::Mode::Query {
                Ok(())
            } else {
                Err(spedri::Failure::new(
                    "typing left the query editor, so a keystroke acted instead of typing"
                        .to_string(),
                ))
            }
        }));
    }
    if text == "the keys offered are for reading results"
        || text == "the keys offered are for writing the query"
    {
        let writing = text.ends_with("writing the query");
        return Some(Box::new(move |world: &mut World| {
            let ui = &mut world.get_mut::<Overlay>()?.ui;
            ui.remember_query();
            let drawn = crate::search::render_text(ui, 120, 30)
                .into_iter()
                .collect::<Vec<_>>()
                .join("\n");
            // The two modes advertise different keys: reading offers the actions that act on a row,
            // writing offers only the ways out of the editor.
            let (want, unwanted) = if writing {
                ("enter run", "q done")
            } else {
                ("q done", "enter run")
            };
            if drawn.contains(want) && !drawn.contains(unwanted) {
                Ok(())
            } else {
                Err(spedri::Failure::new(format!(
                    "the footer does not say which mode is live: `{want}` wanted, `{unwanted}` not"
                )))
            }
        }));
    }
    // Compared against what the key found, not a number copied from the fixture: "what they were"
    // has to name the thing they were, or the step only asserts the fixture still holds two files.
    if text == "the results are what they were" {
        return Some(Box::new(|world: &mut World| {
            let ui = &world.get::<Overlay>()?.ui;
            if ui.results_unchanged() {
                Ok(())
            } else {
                Err(spedri::Failure::new(format!(
                    "escape changed the results: {:?} listed",
                    ui.results().iter().map(|h| h.path()).collect::<Vec<_>>()
                )))
            }
        }));
    }
    if let Some(want) = text
        .strip_prefix("the results are for ")
        .and_then(|r| r.strip_prefix('"'))
        .and_then(|r| r.strip_suffix('"'))
    {
        let want = want.to_string();
        return Some(Box::new(move |world: &mut World| {
            let ui = &world.get::<Overlay>()?.ui;
            if ui.query() == want && !ui.results().is_empty() {
                Ok(())
            } else {
                Err(spedri::Failure::new(format!(
                    "the results are not for `{want}`: query `{}`, {} listed",
                    ui.query(),
                    ui.results().len()
                )))
            }
        }));
    }

    if text == "the answer is marked" || text == "nothing in the preview is marked" {
        let want = text == "the answer is marked";
        return Some(Box::new(move |world: &mut World| {
            let ui = &mut world.get_mut::<Overlay>()?.ui;
            ui.remember_query();
            // Only the file's own text is at issue: the title and header name the file and echo the
            // query in bold as their job, and neither is a marked answer.
            let body = body_marks(ui);
            // The fixture's answer line is `fn anchor() {}`, whose only word is `anchor`.
            let answer = body.iter().any(|(s, bold)| *bold && s.contains("anchor"));
            if answer == want {
                Ok(())
            } else if want {
                Err(spedri::Failure::new(
                    "the line that answered is drawn plain".to_string(),
                ))
            } else {
                Err(spedri::Failure::new(format!(
                    "a term scoped to another field still marked the preview: {:?}",
                    body_marks(ui)
                        .iter()
                        .filter(|(_, b)| *b)
                        .map(|(s, _)| s.as_str())
                        .collect::<Vec<_>>()
                )))
            }
        }));
    }
    if text == "the words around it are not" {
        return Some(Box::new(|world: &mut World| {
            let ui = &mut world.get_mut::<Overlay>()?.ui;
            ui.remember_query();
            // Surrounding prose stays plain: marking everything would point at nothing.
            match body_marks(ui)
                .iter()
                .find(|(s, bold)| *bold && s.contains("line 119"))
            {
                None => Ok(()),
                Some((s, _)) => Err(spedri::Failure::new(format!(
                    "a word that did not answer is marked: {s}"
                ))),
            }
        }));
    }
    // Pins the picker so later steps can name a line without depending on result order.
    if let Some(path) = text
        .strip_prefix("the picker is on ")
        .and_then(|r| r.strip_prefix('"'))
        .and_then(|r| r.strip_suffix('"'))
    {
        let path = path.to_string();
        return Some(Box::new(move |world: &mut World| {
            pick(&mut world.get_mut::<Overlay>()?.ui, &path)
        }));
    }
    if line.kind() == "Given" {
        if let Some(q) = text
            .strip_prefix("the overlay lists results for ")
            .and_then(|r| r.strip_prefix('"'))
            .and_then(|r| r.strip_suffix('"'))
        {
            let q = q.to_string();
            return Some(Box::new(move |world: &mut World| {
                world.insert(overlay(&q)?);
                Ok(())
            }));
        }
        if text == "the overlay is open with an empty query" {
            return Some(Box::new(|world: &mut World| {
                world.insert(overlay("")?);
                Ok(())
            }));
        }
        if let Some(rest) = text.strip_prefix("the selected file is ") {
            let path = rest
                .split(" whose")
                .next()
                .unwrap_or(rest)
                .trim_matches('"')
                .to_string();
            return Some(Box::new(move |world: &mut World| {
                pick(&mut world.get_mut::<Overlay>()?.ui, &path)
            }));
        }
        if text == "the cursor is past the first line shown" {
            return Some(Box::new(|world: &mut World| {
                world.get_mut::<Overlay>()?.ui.move_cursor(3);
                Ok(())
            }));
        }
        return None;
    }
    if line.kind() != "When" {
        return None;
    }
    if text == "the picker moves to the next result" {
        return Some(Box::new(|world: &mut World| {
            world.get_mut::<Overlay>()?.ui.step_picker(1);
            Ok(())
        }));
    }
    if text == "the cursor moves down" {
        return Some(Box::new(|world: &mut World| {
            world.get_mut::<Overlay>()?.ui.move_cursor(1);
            Ok(())
        }));
    }
    if let Some(name) = text.strip_suffix(" is pressed") {
        let k = key(name)?;
        return Some(Box::new(move |world: &mut World| {
            let ui = &mut world.get_mut::<Overlay>()?.ui;
            // Records query, cursor and picker, so a check can say what this key changed.
            ui.remember_query();
            ui.on_key(k);
            Ok(())
        }));
    }
    if let Some(typed) = text.strip_suffix(" is typed") {
        let typed = typed.trim_matches('"').to_string();
        return Some(Box::new(move |world: &mut World| {
            // Keys, not a setter: what a scenario says is typed should reach the overlay as keys, so
            // a keystroke that acts instead of typing shows up as the wrong query.
            let ui = &mut world.get_mut::<Overlay>()?.ui;
            for c in typed.chars() {
                ui.on_key(char_key(c));
            }
            Ok(())
        }));
    }
    None
}

#[spedri::parser]
fn overlay_checks(line: &Line) -> Option<Action> {
    if line.kind() != "And" && line.kind() != "Then" {
        return None;
    }
    let text = line.to_string();
    // Which scopes the overlay resolved. Read off the overlay, never off the scenario's wording, so a
    // config key spelled wrong shows up as a scope missing rather than as a pass.
    for (head, want) in [
        ("files, contents and docs are on", Scope::Trio),
        ("session history is on", Scope::Sessions(true)),
        ("session history is off", Scope::Sessions(false)),
        ("other projects are off", Scope::Others(false)),
    ] {
        if text == head {
            return Some(Box::new(move |world: &mut World| {
                let sc = &world.get::<Overlay>()?.ui.scopes;
                let (names, holds) = match want {
                    Scope::Trio => (
                        "files, contents and docs".to_string(),
                        sc.files && sc.contents && sc.docs && !(sc.sessions || sc.other_projects),
                    ),
                    Scope::Sessions(on) => ("session history".to_string(), sc.sessions == on),
                    Scope::Others(on) => ("other projects".to_string(), sc.other_projects == on),
                };
                if !holds {
                    return Err(spedri::Failure::new(format!(
                        "`{names}` does not hold: {}",
                        crate::search::scope_summary(sc)
                    )));
                }
                Ok(())
            }));
        }
    }

    match text.as_str() {
        "the selected file's contents are shown" | "that file's contents are shown" => {
            return Some(Box::new(|world: &mut World| {
                if shown(world, "line 1")? || shown(world, "fn anchor")? {
                    return Ok(());
                }
                Err(miss("the selected file's contents", world))
            }));
        }
        "no key was needed to open it" => {
            return Some(Box::new(|world: &mut World| {
                // True because the preview arrived with the selection: this step follows the Given
                // alone, with no run between them.
                if shown(world, "line 1")? || shown(world, "fn anchor")? {
                    return Ok(());
                }
                Err(miss("a preview of the selection", world))
            }));
        }
        "the selected file is still \"src/app.rs\"" => {
            return Some(Box::new(|world: &mut World| {
                let ui = &world.get::<Overlay>()?.ui;
                spedri::expect_eq(ui.selected_path().unwrap_or_default(), "src/app.rs")
            }));
        }
        "the cursor is one line below where it was" => {
            return Some(Box::new(|world: &mut World| {
                let ui = &world.get::<Overlay>()?.ui;
                spedri::expect_eq(ui.cursor_row_shown(), 1)
            }));
        }
        "the cursor is at the top of what is shown" => {
            return Some(Box::new(|world: &mut World| {
                let ui = &world.get::<Overlay>()?.ui;
                spedri::expect_eq(ui.cursor_row_shown(), 0)
            }));
        }
        "the line that answered is on screen" => {
            return Some(Box::new(|world: &mut World| {
                if shown(world, "fn anchor")? {
                    return Ok(());
                }
                Err(miss("the line that answered", world))
            }));
        }
        "two lines either side are on screen" => {
            return Some(Box::new(|world: &mut World| {
                if shown(world, "line 118")? && shown(world, "line 122")? {
                    return Ok(());
                }
                Err(miss("the lines around the match", world))
            }));
        }
        "the rest of the file is not shown" => {
            // Measured against the pane's own admission. Hunting for a distant line number (`line
            // 199`) could never be true, since the window sits at 118-122, and a negative that
            // cannot be true cannot fail.
            return Some(Box::new(|world: &mut World| {
                let ui = &mut world.get_mut::<Overlay>()?.ui;
                let rows = crate::search::render_text(ui, 120, 30);
                // Rows past the divider, which is where the preview begins. Counting whole frame
                // rows instead sweeps in the list row beside them, whose path contains `app` and so
                // matched a content filter for the wrong reason.
                let drawn = rows
                    .iter()
                    .filter_map(|l| l.split_once('│').map(|(_, pane)| pane))
                    .filter(|pane| pane.contains("line ") || pane.contains("fn anchor"))
                    .count();
                let hidden = rows.iter().find_map(|l| {
                    let (_, after) = l.split_once("more not shown")?;
                    let _ = after;
                    // `… · 195 more not shown`: the number is the last token before the phrase.
                    let head = l.strip_suffix(" more not shown").unwrap_or(l);
                    head.rsplit(' ')
                        .next()
                        .and_then(|n| n.trim_start_matches('·').trim().parse::<usize>().ok())
                });
                let hidden = match hidden {
                    Some(n) if n > 0 => n,
                    _ => {
                        return Err(spedri::Failure::new(
                            "the preview never said how much it hid, so nothing was checked"
                                .to_string(),
                        ));
                    }
                };
                // The fixture has one hit, so the window is that line plus two above and two below.
                // Anything wider is not a window around an answer, whatever else the scenario caught.
                if drawn > 5 {
                    return Err(spedri::Failure::new(format!(
                        "the preview drew {drawn} content rows while admitting {hidden} were hidden"
                    )));
                }
                Ok(())
            }));
        }
        "the pane says how many lines are missing" => {
            // The count is on screen, not merely in the model: a window that does not admit to being
            // one reads as a truncated file.
            return Some(Box::new(|world: &mut World| {
                if shown(world, "195 more not shown")? {
                    return Ok(());
                }
                Err(miss("how many lines are missing", world))
            }));
        }
        "the picker moved" => {
            return Some(Box::new(|world: &mut World| {
                let ui = &world.get::<Overlay>()?.ui;
                spedri::expect_eq(ui.picker_moved(), true)
            }));
        }
        "the cursor moved" | "the cursor did not move" => {
            // The line under the cursor, which is what "moved" means to someone reading the pane:
            // the pane may have scrolled to the answer when it painted, and that is not the key.
            let want = text == "the cursor moved";
            return Some(Box::new(move |world: &mut World| {
                let ui = &world.get::<Overlay>()?.ui;
                spedri::expect_eq(ui.cursor_line_changed(), want)
            }));
        }
        "the picker did not move" => {
            return Some(Box::new(|world: &mut World| {
                let ui = &world.get::<Overlay>()?.ui;
                spedri::expect_eq(ui.picker_moved(), false)
            }));
        }
        "the query is unchanged" | "the query is still \"app\"" => {
            return Some(Box::new(|world: &mut World| {
                let ui = &world.get::<Overlay>()?.ui;
                spedri::expect_eq(ui.query().to_string(), ui.query_before().to_string())
            }));
        }
        "nothing has been searched yet" => {
            return Some(Box::new(|world: &mut World| {
                spedri::expect_eq(world.get::<Overlay>()?.ui.results().is_empty(), true)
            }));
        }
        "line 120 is among the lines shown" => {
            return Some(Box::new(|world: &mut World| {
                if shown(world, "fn anchor")? {
                    return Ok(());
                }
                Err(miss("the matching line", world))
            }));
        }
        "the lines either side are shown" => {
            return Some(Box::new(|world: &mut World| {
                if shown(world, "line 118")? && shown(world, "line 122")? {
                    return Ok(());
                }
                Err(miss("the lines around the match", world))
            }));
        }
        "the file can still be annotated" => {
            // `c` opens an input despite the preview being undrawable, and what is typed becomes a
            // note about the file.
            return Some(Box::new(|world: &mut World| {
                let ui = &mut world.get_mut::<Overlay>()?.ui;
                ui.on_key(press("c")?);
                for c in "convert this".chars() {
                    ui.type_into_query(c);
                }
                let rows = drawn(world)?;
                spedri::expect_eq(
                    rows.last().is_some_and(|l| l.contains("convert this")),
                    true,
                )
            }));
        }
        "the reason is shown instead of an empty list" => {
            return Some(Box::new(|world: &mut World| {
                if shown(world, "single search term")? {
                    return Ok(());
                }
                Err(miss("why the query was declined", world))
            }));
        }
        _ => {}
    }
    if let Some(needle) = text
        .strip_prefix("the preview says ")
        .and_then(|r| r.strip_prefix('"'))
        .and_then(|r| r.strip_suffix('"'))
    {
        let needle = needle.to_string();
        return Some(Box::new(move |world: &mut World| {
            if shown(world, &needle)? {
                return Ok(());
            }
            Err(miss(&needle, world))
        }));
    }
    if let Some(rest) = text.strip_prefix("the query is ") {
        // `empty` names the state; quoting gives the literal text, which may itself be empty.
        let want = if rest.trim() == "empty" {
            String::new()
        } else {
            rest.trim_matches('"').to_string()
        };
        return Some(Box::new(move |world: &mut World| {
            let ui = &world.get::<Overlay>()?.ui;
            spedri::expect_eq(ui.query().to_string(), want)
        }));
    }
    None
}

/// Lines `overlay_steps` implements, so its absorb list can stand aside for them. A step added below
/// has to be named here too, or the list above eats it and the step quietly stops running.
fn implemented(text: &str) -> bool {
    matches!(
        text,
        "files is the only scope on"
            | "session history is turned on"
            | "the overlay is closed and opened again"
            | "the query matches nothing"
            | "the search finishes"
            | "any search is run"
            | "no index is written"
    ) || text.starts_with("config sets the scopes to ")
}

#[spedri::parser]
fn overlay_steps(line: &Line) -> Option<Action> {
    let text = line.to_string();
    // Absorbed only when nothing below wants the line. A step that is both listed and implemented
    // would be absorbed and do nothing, and the check after it would pass on whatever the fixture
    // happened to contain.
    if (SETUP.contains(&&text[..]) || text.ends_with("\" is chosen")) && !implemented(&text) {
        return Some(Box::new(|_world: &mut World| Ok(())));
    }
    // The config the overlay will read, written where it looks for it. Spelled out per scenario
    // rather than shared, because what "only files" means for docs is a decision, not a detail.
    if let Some(rest) = text
        .strip_prefix("files is the only scope on")
        .or_else(|| text.strip_prefix("config sets the scopes to "))
    {
        let json = if rest.is_empty() {
            r#"{"search":{"files":true,"contents":false,"docs":false}}"#.to_string()
        } else {
            bare(rest).to_string()
        };
        return Some(Box::new(move |world: &mut World| {
            let o = overlay("anchor")?;
            let cfg = o.ui.root().join(".lumo");
            std::fs::create_dir_all(&cfg).map_err(|e| spedri::Failure::new(e.to_string()))?;
            std::fs::write(cfg.join("config.json"), &json)
                .map_err(|e| spedri::Failure::new(e.to_string()))?;
            // Opened afresh: the scopes are read when the overlay opens, so pointing an already-open
            // one at the config would test a path nobody walks.
            let root = o.ui.root().to_path_buf();
            world.insert(Overlay {
                _dir: o._dir,
                ui: crate::search::Search::new(root, "anchor".to_string()),
            });
            Ok(())
        }));
    }
    // Opens a searched overlay: the header's scope list appears only once a query has run.
    if text == "Lumo starts with no saved scope choice" {
        return Some(Box::new(|world: &mut World| {
            world.insert(overlay("anchor")?);
            Ok(())
        }));
    }
    // No session backend exists, so this changes what the overlay claims to read and nothing more;
    // the scenarios asking for a session result fail on that rather than passing because no step
    // ran.
    if text == "session history is turned on" {
        return Some(Box::new(|world: &mut World| {
            let o = overlay("anchor")?;
            let cfg = o.ui.root().join(".lumo");
            std::fs::create_dir_all(&cfg).map_err(|e| spedri::Failure::new(e.to_string()))?;
            std::fs::write(cfg.join("config.json"), r#"{"search":{"sessions":true}}"#)
                .map_err(|e| spedri::Failure::new(e.to_string()))?;
            let root = o.ui.root().to_path_buf();
            world.insert(Overlay {
                _dir: o._dir,
                ui: crate::search::Search::new(root, "anchor".to_string()),
            });
            Ok(())
        }));
    }
    // Re-opened on the same workspace. This matters for scope scenarios and only them: the config is
    // read when an overlay opens, so the step means "resolve the scopes again", not "repaint".
    if text == "the overlay is closed and opened again" {
        return Some(Box::new(|world: &mut World| {
            let o = world.get::<Overlay>()?;
            let (root, query, dir) = (
                o.ui.root().to_path_buf(),
                o.ui.query().to_string(),
                o._dir.clone(),
            );
            world.insert(Overlay {
                _dir: dir,
                ui: crate::search::Search::new(root, query),
            });
            Ok(())
        }));
    }
    if text == "any search is run" {
        return Some(Box::new(|world: &mut World| {
            let o = world.get_mut::<Overlay>()?;
            // A bare overlay has nothing to run, and the scenario is about what a *search* leaves
            // behind, so give it a term rather than let the step pass by doing nothing.
            if o.ui.query().trim().is_empty() {
                for c in "anchor".chars() {
                    o.ui.type_into_query(c);
                }
            }
            o.ui.run_query();
            if o.ui.results().is_empty() {
                return Err(spedri::Failure::new(
                    "the search found nothing, so it had nothing to index".to_string(),
                ));
            }
            Ok(())
        }));
    }
    // Search walks the tree and reads files; it keeps nothing. Checked by listing the workspace
    // before and after rather than by trusting that nothing writes: an index added later would land in
    // some directory, and this notices.
    if text == "no index is written" {
        return Some(Box::new(|world: &mut World| {
            let before = match world.get::<TreeBefore>() {
                Ok(t) => t.0.clone(),
                Err(_) => {
                    return Err(spedri::Failure::new(String::from(
                        "nothing snapshotted the workspace",
                    )));
                }
            };
            let root = world.get::<Overlay>()?.ui.root().to_path_buf();
            let after = listing(&root)?;
            let fresh: Vec<&String> = after.iter().filter(|f| !before.contains(f)).collect();
            if fresh.is_empty() {
                Ok(())
            } else {
                Err(spedri::Failure::new(format!(
                    "the search left files behind: {fresh:?}"
                )))
            }
        }));
    }
    if text == "the search finishes" {
        return Some(Box::new(|world: &mut World| {
            let o = world.get_mut::<Overlay>()?;
            o.ui.run_query();
            Ok(())
        }));
    }
    if text == "the query matches nothing" {
        return Some(Box::new(|world: &mut World| {
            // Typed in, as a user with an empty-hit query would: this is the state the header claim
            // is about, so reaching it by typing rather than by swapping the overlay out is the point.
            let o = world.get_mut::<Overlay>()?;
            for c in "zznothingmatcheszz".chars() {
                o.ui.type_into_query(c);
            }
            o.ui.run_query();
            if !o.ui.results().is_empty() {
                return Err(spedri::Failure::new(format!(
                    "{} results for a query meant to match nothing",
                    o.ui.results().len()
                )));
            }
            Ok(())
        }));
    }
    // A note whose snippet was cut: the block has to name where the rest lives, `path:from-to` for
    // a note spanning a range.
    if let Some(rest) = text.strip_prefix("an annotation on \"") {
        let (path, tail) = rest.split_once("\" at lines ")?;
        let (from_s, to_s) = tail.split_once(" to ")?;
        let (from, to): (usize, usize) = (from_s.parse().ok()?, to_s.parse().ok()?);
        let path = path.to_string();
        return Some(Box::new(move |world: &mut World| {
            let say = |e: std::io::Error| spedri::Failure::new(e.to_string());
            let dir = tempfile::tempdir().map_err(say)?;
            let root = dir.path().to_path_buf();
            std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(&root)
                .status()
                .map_err(say)?;
            let body: String = (1..=to.max(from))
                .map(|i| {
                    if i == from {
                        format!("fn anchor {}\n", "x".repeat(4 * 1024))
                    } else {
                        format!("line {i}\n")
                    }
                })
                .collect();
            if let Some(parent) = root.join(&path).parent() {
                std::fs::create_dir_all(parent).map_err(say)?;
            }
            std::fs::write(root.join(&path), body).map_err(say)?;
            let mut ui = crate::search::Search::new(root, "anchor".to_string());
            if ui.results().is_empty() {
                return Err(spedri::Failure::new(
                    "the fixture is not searchable".to_string(),
                ));
            }
            // Put the cursor on the line the scenario names before anchoring. The preview opens two
            // lines above the line that answered, and a note anchors wherever the cursor stands, so
            // without this the locator would name the wrong passage entirely.
            if !ui.park_at(from) {
                return Err(spedri::Failure::new(format!(
                    "cannot put the cursor on line {from} of `{path}`"
                )));
            }
            ui.on_key(press("c")?);
            for ch in "why this".chars() {
                ui.type_into_query(ch);
            }
            ui.on_key(press("enter")?);
            let notes = ui.notes();
            // Assert where it anchored rather than that it anchored somewhere: the locator asserted
            // next only means anything if the note sits on the lines the user pointed at.
            let landed = notes.first().map(|(_, l, _, _)| *l);
            if landed != Some(from) {
                return Err(spedri::Failure::new(format!(
                    "the note anchored on {landed:?}, not on line {from}"
                )));
            }
            if !notes.first().is_some_and(|(_, _, _, cut)| *cut) {
                return Err(spedri::Failure::new(
                    "the snippet was not cut, so there is no rest to name the address of"
                        .to_string(),
                ));
            }
            // Widen the anchor across the passage: `v` steps one line per press, so the presses are
            // the span the scenario asked for.
            for _ in from..to {
                ui.on_key(press("v")?);
            }
            let anchor = ui.anchors().first().cloned().unwrap_or_default();
            let want = format!("{path}:{from}-{to}");
            if anchor != want {
                return Err(spedri::Failure::new(format!(
                    "widening to line {to} gave {anchor:?}, expected {want:?}"
                )));
            }
            world.insert(Overlay {
                _dir: std::sync::Arc::new(dir),
                ui,
            });
            Ok(())
        }));
    }
    if ABSENT.contains(&&text[..]) {
        let what = text.clone();
        return Some(Box::new(move |_world: &mut World| {
            Err(spedri::Failure::new(format!(
                "there is no search overlay, so `{what}` cannot hold"
            )))
        }));
    }
    if BLOCK.iter().any(|h| text.starts_with(h)) {
        return None;
    }
    for head in HANDLES {
        if text.starts_with(head) {
            let what = text.clone();
            return Some(Box::new(move |_world: &mut World| {
                Err(spedri::Failure::new(format!(
                    "search has no results and renders no block, so `{what}` cannot hold"
                )))
            }));
        }
    }
    // `a result of kind X is selected` is a check that search returns nothing of any kind yet.
    if let Some(kind) = text
        .strip_prefix("a result of kind ")
        .and_then(|r| r.strip_suffix(" is selected"))
    {
        let kind = kind.to_string();
        return Some(Box::new(move |_world: &mut World| {
            Err(spedri::Failure::new(format!(
                "search returns no results of kind {kind} yet"
            )))
        }));
    }
    for head in [
        "\"the file at the matched line\" is opened",
        "\"the transcript pager at that entry\" is opened",
        "\"the file as of that entry, from blobs\" is opened",
        "\"the diff view\" is opened",
    ] {
        if text.ends_with(head) {
            let head = head.to_string();
            return Some(Box::new(move |_world: &mut World| {
                Err(spedri::Failure::new(format!(
                    "nothing opens {head}: search has no results to navigate to"
                )))
            }));
        }
    }
    if text == "\"/search anchor\" is run" {
        return Some(Box::new(|world: &mut World| {
            world.insert(overlay("anchor")?);
            Ok(())
        }));
    }
    if text == "the overlay is open" {
        return Some(Box::new(|world: &mut World| {
            // Opened bare and counted before anything searches: `overlay("anchor")` searches as it
            // opens, so counting after it would count an index the search wrote as already there.
            let (dir, root) = fixture()?;
            let before = listing(&root)?;
            let ui = crate::search::Search::new(root.clone(), String::new());
            spedri::expect_eq(ui.mode(), crate::search::Mode::Query)?;
            world.insert(TreeBefore(before));
            world.insert(Overlay { _dir: dir, ui });
            let ui = &mut world.get_mut::<Overlay>()?.ui;
            for c in "anchor".chars() {
                ui.type_into_query(c);
            }
            ui.run_query();
            if ui.results().is_empty() {
                return Err(spedri::Failure::new(
                    "the overlay is open on an empty result list".to_string(),
                ));
            }
            Ok(())
        }));
    }
    if text == "it equals the text in the signed trace" {
        return Some(Box::new(|_world: &mut World| {
            Err(spedri::Failure::new(
                "no session text is indexed, so there is nothing to compare with the trace",
            ))
        }));
    }
    if text == "the block says it is truncated" {
        return Some(Box::new(|_world: &mut World| {
            Err(spedri::Failure::new(
                "no block is rendered, so none can say it is truncated",
            ))
        }));
    }
    None
}

/// The styled spans of the previewed file's own text, excluding the title and header rows that name
/// the file and echo the query. Those are bold by design; only the file's lines can mark an answer.
fn body_marks(ui: &mut crate::search::Search) -> Vec<(String, bool)> {
    // A rendered row arrives as several spans, the gutter first, so grouping happens before
    // filtering; every `│` closes a row. The header and the pane's title end without one and drop
    // out, which keeps a title echoing the query in bold from reading as a marked answer.
    let mut rows: Vec<(String, bool)> = Vec::new();
    let mut text = String::new();
    let mut bold = false;
    for (span, is_bold) in crate::search::marked(ui, 120, 30) {
        if span.trim().is_empty() {
            continue;
        }
        text.push_str(&span);
        bold |= is_bold;
        if span.contains('\u{2502}') {
            let row = std::mem::take(&mut text);
            let was_bold = std::mem::take(&mut bold);
            // A preview row opens with the line number; a picker row opens with the marker column.
            let head = row.trim_start();
            if head.starts_with(char::is_numeric) {
                rows.push((row, was_bold));
            }
        }
    }
    rows
}

/// Whether the highlighter painted `needle` somewhere, judged by the colour it paints with.
///
/// Location cannot decide this. The pane's title is the file's own path, so a search for `app.rs`
/// finds that string inside the preview area whatever marked it, including the header being painted.
/// Bold does not decide it either: the UI draws the path bold as its job. The highlighter's colour
/// is the only thing it brings that nothing else on screen uses.
fn preview_paints(ui: &mut crate::search::Search, needle: &str) -> bool {
    crate::search::marked_spans(ui, 120, 30)
        .into_iter()
        .any(|(span, _, fg)| span.contains(needle) && fg == crate::theme::accent_soft())
}
