//! Discover in a running hunt: reading signals sources into themes, writing briefs for themes
//! that clear the bar (or that someone asked for), running `discover.after`, and sending the
//! digest. Also the `lumo hunt themes`, `theme`, `brief` and `digest` commands. The parts that
//! don't touch the network are in [`lumo_core::hunt::discover`].

use std::path::Path;
use std::sync::Arc;

use anyhow::{Result, bail};
use lumo_core::hunt::discover::{self, Shown, ThemeFeedback};
use lumo_core::hunt::{self, Config, Source, State, ThemeStatus, ThemeVerdict};
use lumo_tools::ToolContext;

use crate::hunt::{Notifier, Step, Tools, Triage, first_line, log, save};

/// Briefs written per pass of the hunt's loop, so a backlog doesn't hold up the polls.
const BRIEFS_PER_TICK: usize = 2;

/// Read what's new in a signals source's `output` into themes.
pub(crate) async fn read(
    root: &Path,
    cfg: &Config,
    source: &Source,
    output: &str,
    hash: &str,
    triage: &Triage,
) {
    let mut state = State::load(root);
    let polled = state.polled.entry(source.name.clone()).or_default();
    let (shown, prints) = discover::unread_items(output, &polled.seen);
    if shown.is_empty() {
        polled.hash = Some(hash.to_string());
        polled.hushed = false;
        log(&format!(
            "{}: nothing new ({} items, all read before)",
            source.name,
            prints.len()
        ));
        save(root, &state);
        return;
    }
    let shown = match mask(root, cfg, shown) {
        Ok(s) => s,
        Err(e) => {
            log(&format!(
                "{}: not read, because personal data couldn't be masked: {e}",
                source.name
            ));
            return;
        }
    };
    let request = discover::discover_request(cfg, source, &shown, &state);
    if let Err(e) = hunt::save_report(root, hash, output) {
        log(&format!("couldn't keep the report: {e}"));
    }
    let (reply, session, error) = triage.run_text(&request, model(cfg), Step::Discover).await;
    let (found, notes) = match discover::parse_discoveries(&reply, &shown) {
        Ok(r) => r,
        Err(e) => {
            log(&format!(
                "{}: the discover step failed: {}",
                source.name,
                error.unwrap_or(e)
            ));
            return;
        }
    };
    for n in &notes {
        log(&format!("{}: {n}", source.name));
    }
    // Read again: feedback may have come in while the lens ran.
    let mut state = State::load(root);
    let polled = state.polled.entry(source.name.clone()).or_default();
    polled.hash = Some(hash.to_string());
    polled.triaged += 1;
    polled.hushed = false;
    polled.saw(prints);
    let n = found.len();
    let done = state.absorb(&source.name, found, session.as_deref(), lumo_core::now_ms());
    log(&format!(
        "{}: {} new item(s), {n} placed in themes: {} new, {} grew",
        source.name,
        shown.len(),
        done.new.len(),
        done.grew.len()
    ));
    save(root, &state);
}

/// The items with personal data swapped for placeholders, unless `discover.privacy` is off.
/// Only the patterns and `deny` terms are used here, not the name-finding model.
fn mask(root: &Path, cfg: &Config, shown: Vec<Shown>) -> Result<Vec<Shown>, String> {
    if !cfg.discover_settings().privacy {
        return Ok(shown);
    }
    let pc = crate::privacy::config(root)?;
    shown
        .into_iter()
        .map(|s| {
            Ok(Shown {
                text: lumo_llm::privacy::preview(&pc, &s.text)?,
                id: s.id,
            })
        })
        .collect()
}

fn model(cfg: &Config) -> Option<&str> {
    (cfg.discover.as_ref())
        .and_then(|d| d.model.as_deref())
        .or(cfg.model.as_deref())
}

/// The discover work between polls: briefs that are due, and the digest.
pub(crate) async fn tick(
    root: &Path,
    cfg: &Config,
    triage: &Triage,
    notifier: &Notifier,
    tools: &Tools,
) {
    let state = State::load(root);
    if !cfg.discovers() && state.themes.is_empty() {
        return;
    }
    for key in state.briefs_due(cfg).into_iter().take(BRIEFS_PER_TICK) {
        match write_brief(root, cfg, triage, Some(tools), &key).await {
            Ok(path) => log(&format!("{key}: brief written to {path}")),
            Err(e) => {
                log(&format!("{key}: couldn't write the brief: {e}"));
                let mut state = State::load(root);
                state.brief_failed(&key, &e, lumo_core::now_ms());
                save(root, &state);
            }
        }
    }
    let now = lumo_core::now_ms();
    let mut state = State::load(root);
    if !state.digest_due(cfg, now) {
        return;
    }
    let since = state.digested_at.unwrap_or(0);
    match state.digest(since, &cfg.discover_settings().evidence) {
        Some(text) => {
            send_digest(notifier, &text).await;
        }
        None => log("discover: nothing changed for the digest"),
    }
    state.digested_at = Some(now);
    save(root, &state);
}

async fn send_digest(notifier: &Notifier, text: &str) -> bool {
    let subject = format!("[discover] {} · what people asked for", notifier.project);
    let body = format!(
        "Lumo Code's hunt in {} grouped what people asked for into themes.\n\n{text}\
         `owl hunt themes` lists them; the hunt's page has a Discover view.\n",
        notifier.project
    );
    let results = notifier.send_all(&subject, &body, None).await;
    let mut any = false;
    for (channel, r) in results {
        match r {
            Ok(()) => {
                any = true;
                log(&format!("digest sent by {channel}"));
            }
            Err(e) => log(&format!("couldn't send the digest by {channel}: {e:#}")),
        }
    }
    any
}

/// Write `key`'s brief and record it. With `tools`, `discover.after` runs too.
pub(crate) async fn write_brief(
    root: &Path,
    cfg: &Config,
    triage: &Triage,
    tools: Option<&Tools>,
    key: &str,
) -> Result<String, String> {
    let state = State::load(root);
    let theme = state.theme(key).cloned().ok_or("no such theme")?;
    let request = discover::brief_request(cfg, &theme);
    let (reply, _, error) = triage.run_text(&request, model(cfg), Step::Brief).await;
    let parts = discover::parse_brief(&reply).map_err(|e| error.unwrap_or(e))?;
    let now = lumo_core::now_ms();
    let project = root
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let md = discover::brief_markdown(&theme, &parts, &project, now);
    let rel = discover::brief_path(cfg, key);
    let path = root.join(&rel);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    std::fs::write(&path, &md).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut state = State::load(root);
    state.briefed(key, &rel, now);
    save(root, &state);
    match tools {
        Some(t) => after(root, cfg, &theme, &md, &rel, t).await,
        None if !cfg.discover_settings().after.is_empty() => log(&format!(
            "{key}: discover.after runs only in the hunt, not for a brief written from the command line"
        )),
        None => {}
    }
    Ok(rel)
}

/// `discover.after`, for a theme whose brief was just written.
async fn after(
    root: &Path,
    cfg: &Config,
    theme: &hunt::Theme,
    brief: &str,
    path: &str,
    tools: &Tools,
) {
    let ctx = ToolContext {
        root: root.to_path_buf(),
        cancel: Default::default(),
        progress: None,
        allowed_by_rule: false,
        session: None,
        permission_mode: None,
        person_said: None,
    };
    let links: Vec<&str> = (theme.evidence.iter())
        .filter_map(|e| e.link.as_deref())
        .collect();
    let evidence = links.join("\n");
    let vars = [
        ("key", theme.key.as_str()),
        ("title", theme.title.as_str()),
        ("need", theme.need.as_str()),
        ("brief", brief),
        ("brief_path", path),
        ("evidence", evidence.as_str()),
    ];
    let sources = theme.sources();
    for a in
        cfg.discover_settings().after.iter().filter(|a| {
            a.sources.is_empty() || a.sources.iter().any(|s| sources.contains(s.as_str()))
        })
    {
        let name = lumo_mcp::tool_name(&format!("mcp-{}", a.server), &a.tool);
        let Some(tool) = tools.get(&name) else {
            log(&format!(
                "{}: discover.after: no tool `{}` on MCP server `{}`",
                theme.key, a.tool, a.server
            ));
            continue;
        };
        let out = tool.run(hunt::fill_template(&a.args, &vars), &ctx).await;
        log(&format!(
            "{}: discover.after {}·{}: {}",
            theme.key,
            a.server,
            a.tool,
            if out.is_error {
                first_line(&out.content).to_string()
            } else {
                "done".into()
            }
        ));
    }
}

/// For a dry run or the setup page's preview: what the lens makes of a signals source's
/// output, against a copy of the state. Each theme it touched, with its signals.
pub(crate) async fn preview(
    root: &Path,
    cfg: &Config,
    source: &Source,
    output: &str,
    triage: &Triage,
    state: &mut State,
) -> Result<Vec<crate::hunt::PreviewFinding>, String> {
    let (shown, _) = discover::unread_items(output, &[]);
    let shown = mask(root, cfg, shown)?;
    if shown.is_empty() {
        return Ok(vec![]);
    }
    let request = discover::discover_request(cfg, source, &shown, state);
    let (reply, _, error) = triage.run_text(&request, model(cfg), Step::Discover).await;
    let (found, _) = discover::parse_discoveries(&reply, &shown).map_err(|e| error.unwrap_or(e))?;
    let done = state.absorb(&source.name, found, None, lumo_core::now_ms());
    let bar = cfg.discover_settings().evidence;
    Ok((done.new.iter().chain(&done.grew))
        .filter_map(|k| state.theme(k))
        .map(|t| crate::hunt::PreviewFinding {
            key: t.key.clone(),
            severity: hunt::Severity::Info,
            title: format!("theme: {}", t.title),
            summary: format!(
                "{}{}{}",
                if t.need.is_empty() {
                    String::new()
                } else {
                    format!("{} · ", t.need)
                },
                if t.signals() == 0 && !t.competitors.is_empty() {
                    "a competitor announced it (context, not demand)".to_string()
                } else {
                    format!(
                        "{} signal(s) from {} source(s)",
                        t.signals(),
                        t.sources().len()
                    )
                },
                if t.clears(&bar) {
                    ", clears the bar for a brief"
                } else {
                    ""
                }
            ),
            files: t.files.clone(),
            alert: None,
            muted: false,
        })
        .collect())
}

// ------------------------------------------------------------------------------ commands

/// `lumo hunt themes`.
pub fn themes(root: &Path, all: bool) -> Result<()> {
    use crate::paint::{bold, dim, fg};
    let state = State::load(root);
    let bar = Config::load(root, &|k| crate::hunt::secret(root, k))
        .map(|c| c.discover_settings().evidence)
        .unwrap_or_default();
    let mut list: Vec<&hunt::Theme> = (state.themes.iter())
        .filter(|t| {
            all || !matches!(
                t.status,
                ThemeStatus::Merged | ThemeStatus::Dropped | ThemeStatus::Planned
            )
        })
        .collect();
    if list.is_empty() {
        println!(
            "No themes yet. A source with \"kind\": \"signals\" in {} collects them.",
            hunt::FILE
        );
        return Ok(());
    }
    list.sort_by_key(|t| {
        (
            std::cmp::Reverse(t.signals()),
            std::cmp::Reverse(t.last_seen),
        )
    });
    for t in list {
        let colour = match t.status {
            ThemeStatus::Briefed | ThemeStatus::Bet => crate::paint::ACCENT,
            ThemeStatus::Shipped => crate::paint::OK,
            ThemeStatus::Collecting if t.clears(&bar) => crate::paint::WARN,
            _ => crate::paint::INFO,
        };
        println!(
            "{} {} {}  {}",
            crate::paint::chip(colour, t.status.label(), 10),
            bold(&t.title),
            dim(format!("({})", t.key)),
            dim(format!(
                "{} signals · {} source(s){}",
                t.signals(),
                t.sources().len(),
                if t.competitors.is_empty() {
                    String::new()
                } else {
                    format!(" · {} competitor", t.competitors.len())
                }
            )),
        );
        if !t.need.is_empty() {
            println!("      {}", t.need);
        }
        if let Some(b) = &t.brief {
            println!("      {} {}", dim("brief:"), fg(crate::paint::CODE, b));
        }
    }
    Ok(())
}

pub struct ThemeArgs<'a> {
    pub key: &'a str,
    pub verdict: ThemeVerdict,
    pub note: String,
    pub with: Option<String>,
    pub items: Vec<String>,
    pub title: Option<String>,
    pub link: Option<String>,
}

/// `lumo hunt theme <key> <verdict>`.
pub fn theme(root: &Path, a: ThemeArgs) -> Result<()> {
    let mut state = State::load(root);
    let fb = ThemeFeedback {
        at: lumo_core::now_ms(),
        verdict: a.verdict,
        note: a.note.trim().to_string(),
        with: a.with,
        items: a.items,
        title: a.title,
        link: a.link,
    };
    let key = state
        .theme_feedback(a.key, fb)
        .map_err(anyhow::Error::msg)?;
    state.save(root)?;
    let t = state
        .theme(&key)
        .ok_or_else(|| anyhow::anyhow!("no theme `{key}`"))?;
    println!("{key}: {} ({})", a.verdict.label(), t.status.label());
    if a.verdict == ThemeVerdict::WorthABrief {
        println!(
            "{}",
            if crate::hunt::running(root).is_some() {
                "The running hunt writes the brief shortly."
            } else {
                "The hunt writes it when it next runs; `owl hunt brief` writes it now."
            }
        );
    }
    Ok(())
}

/// `lumo hunt brief <key>`: show the brief, or write it now when there isn't one.
pub async fn brief(root: &Path, key: &str, triage: Option<Triage>) -> Result<()> {
    let state = State::load(root);
    let key = state.resolve_theme(key).map_err(anyhow::Error::msg)?;
    let t = state
        .theme(&key)
        .ok_or_else(|| anyhow::anyhow!("no theme `{key}`"))?;
    if let Some(b) = &t.brief
        && let Ok(text) = std::fs::read_to_string(root.join(b))
    {
        println!("{text}");
        eprintln!("({b}; `owl hunt theme {key} worth-a-brief` asks for a new one)");
        return Ok(());
    }
    let Some(triage) = triage else {
        bail!("there's no brief for {key} yet, and no model to write one");
    };
    let (cfg, _) = crate::hunt::load_config(root, false)?;
    eprintln!("Writing the brief for {key}…");
    match write_brief(root, &cfg, &triage, None, &key).await {
        Ok(rel) => {
            println!("{}", std::fs::read_to_string(root.join(&rel))?);
            eprintln!("({rel})");
            Ok(())
        }
        Err(e) => bail!("couldn't write the brief: {e}"),
    }
}

/// The first message of a session started from a brief: plan how to build it.
pub fn session_prompt(root: &Path, key: &str) -> Result<String> {
    let state = State::load(root);
    let key = state.resolve_theme(key).map_err(anyhow::Error::msg)?;
    let t = state
        .theme(&key)
        .ok_or_else(|| anyhow::anyhow!("no theme `{key}`"))?;
    let Some(b) = &t.brief else {
        bail!("there's no brief for {key} yet; `owl hunt brief {key}` writes one");
    };
    let text = std::fs::read_to_string(root.join(b))?;
    Ok(format!(
        "Here's a brief the hunt wrote from what people asked for ({b}). Read the code it points \
         at and propose a plan for building it: the smallest version worth shipping, the files \
         it touches, the risks, and what you'd need decided first. Don't change anything yet.\n\n\
         {text}"
    ))
}

/// `lumo hunt digest`: print the next digest, or send it now.
pub async fn digest(root: &Path, dry_run: bool) -> Result<()> {
    let (cfg, _) = crate::hunt::load_config(root, false)?;
    let mut state = State::load(root);
    let since = state.digested_at.unwrap_or(0);
    let Some(text) = state.digest(since, &cfg.discover_settings().evidence) else {
        println!("Nothing changed in the themes since the last digest.");
        return Ok(());
    };
    if dry_run {
        print!("{text}");
        return Ok(());
    }
    let cx = lumo_core::context::discover(root);
    let mcp = (crate::mcp::start(root, &cx, None).await).map(Arc::new);
    let servers = Arc::new(crate::hunt::Servers {
        problems: cx.warnings.clone(),
        mcp: mcp.clone(),
    });
    let n = Notifier::new(root, &cfg, &servers);
    let sent = send_digest(&n, &text).await;
    if let Some(m) = &mcp {
        m.shutdown().await;
    }
    if !sent {
        bail!("the digest didn't go out; `owl hunt test` checks the alert channels");
    }
    state.digested_at = Some(lumo_core::now_ms());
    state.save(root)?;
    Ok(())
}
