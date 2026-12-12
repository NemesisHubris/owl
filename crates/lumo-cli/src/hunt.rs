//! `lumo hunt`: watch the project's sources (MCP tools set up in `.lumo/hunt.json`) in the
//! background, triage what changes, and alert on Slack, by email or on the desktop.

use std::collections::HashMap;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use lumo_core::hunt::{self, Alert, Config, Finding, FixStatus, Severity, Source, State, Status};
use lumo_core::{AgentConfig, Control, Event, Mode};
use lumo_llm::Provider;
use lumo_tools::{Effect, Registry, Tool, ToolContext};

/// Failed polls in a row before the source itself becomes an incident.
const FAILURES_BEFORE_ALERT: u32 = 3;
const TRIAGE_TIMEOUT: Duration = Duration::from_secs(600);
const NO_APPROVALS: &str = "Triage runs unattended and can only read, so this call was refused.";

pub struct Options {
    pub provider: Arc<dyn Provider>,
    pub model: String,
    pub reasoning: bool,
    pub user_id: Option<String>,
    /// Poll every source once, then exit (for cron or CI).
    pub once: bool,
    /// For the page; 0 picks a free one.
    pub port: u16,
    /// Poll and triage once, and print what would be alerted, without sending or saving.
    pub dry_run: bool,
}

pub(crate) fn log(message: &str) {
    let secs = lumo_core::now_ms() / 1000;
    let (h, m, s) = ((secs / 3600) % 24, (secs / 60) % 60, secs % 60);
    eprintln!("{h:02}:{m:02}:{s:02}Z {message}");
}

fn config_path(root: &Path) -> PathBuf {
    root.join(hunt::FILE)
}

/// The hunt's config, and whether it's trusted. Only a dry run may use an untrusted one.
pub(crate) fn load_config(root: &Path, dry_run: bool) -> Result<(Config, bool)> {
    let path = config_path(root);
    if !path.is_file() {
        bail!("{}", not_set_up(root));
    }
    let trusted = lumo_core::trust::is_trusted_in(root, &path);
    if !trusted && !dry_run {
        bail!(
            "{} isn't trusted yet: it decides where this project's errors are sent. Review it \
             (`owl hunt run --dry-run` shows what it would find), then run `owl trust`",
            path.display()
        );
    }
    let cfg = Config::load(root, &|k| secret(root, k)).map_err(anyhow::Error::msg)?;
    Ok((cfg, trusted))
}

/// What the page says when it won't act on hunt.json.
pub(crate) const UNTRUSTED: &str = "hunt.json isn't trusted";

/// hunt.json for the page to act on: the running hunt's own (`desk`, only ever a trusted one),
/// else the file, only if it's trusted. `strict` fails on a `${NAME}` that isn't set; otherwise
/// one that isn't set reads as `unset`, for showing a config whose secrets are set elsewhere.
pub(crate) fn trusted_config(
    root: &Path,
    desk: Option<&crate::hunt_desk::Desk>,
    strict: bool,
) -> std::result::Result<Config, String> {
    if let Some(cfg) = desk.and_then(|d| d.config()) {
        return Ok(cfg);
    }
    if !lumo_core::trust::is_trusted_in(root, &config_path(root)) {
        return Err(UNTRUSTED.into());
    }
    Config::load(root, &|k| {
        secret(root, k).or_else(|| (!strict).then(|| "unset".into()))
    })
}

/// A `${NAME}` in hunt.json: from the environment, or else stored for this project by the
/// setup page. Stored ones are per project so another repository's hunt.json can't ask for them.
pub(crate) fn secret(root: &Path, name: &str) -> Option<String> {
    (std::env::var(name).ok().filter(|v| !v.is_empty())).or_else(|| stored_secret(root, name))
}

fn secret_key(root: &Path, name: &str) -> String {
    let dir = hunt::dir(root);
    let project = (dir.parent().and_then(|p| p.file_name()))
        .map_or_else(String::new, |p| p.to_string_lossy().into_owned());
    format!("hunt:{project}:{name}")
}

pub(crate) fn stored_secret(root: &Path, name: &str) -> Option<String> {
    let home = lumo_core::lumo_home();
    (lumo_auth::store::secret_get(&home, &secret_key(root, name))
        .ok()
        .flatten())
    .filter(|v| !v.is_empty())
}

/// Store `value` as `${name}` for this project's hunt, and say where it went.
pub(crate) fn store_secret(root: &Path, name: &str, value: &str) -> Result<&'static str> {
    let home = lumo_core::lumo_home();
    lumo_auth::store::secret_set(&home, &secret_key(root, name), value)?;
    Ok(match lumo_auth::store::default_backend() {
        lumo_auth::store::Backend::Keychain => "keychain",
        lumo_auth::store::Backend::File => "file",
    })
}

/// With no hunt.json, someone at a terminal: `lumo hunt start` then opens the setup page, which
/// can connect what to watch, rather than failing.
pub fn offer_setup(root: &Path) -> bool {
    if config_path(root).is_file() || !std::io::stdout().is_terminal() {
        return false;
    }
    eprintln!("No hunt is set up here yet, so here's the setup page.");
    true
}

/// Says how to set up a hunt, with the MCP servers it could watch.
fn not_set_up(root: &Path) -> String {
    let cx = lumo_core::context::discover(root);
    let (servers, _) = crate::mcp::servers(&cx, crate::mcp::user_id().as_deref());
    let mut out = format!(
        "no hunt is set up here. Run `owl hunt setup` at a terminal and it opens a page that sets \
         one up in {} from your MCP servers, with ready-made sources for Sentry, Grafana, \
         GitHub, GitLab and more. Or `owl hunt init` has the agent do it.",
        hunt::FILE
    );
    if servers.is_empty() {
        out.push_str(
            "\n\nYou have no MCP servers yet. The setup page asks what you want watched and \
             connects what it needs (Sentry, Grafana, GitHub, Jira, Slack and more), or \
             `owl mcp add sentry` connects one here.",
        );
        return out;
    }
    out.push_str("\n\nYour MCP servers:");
    for s in &servers {
        match hunt::looks_like(&s.name) {
            Some(kind) => out.push_str(&format!("\n  {:<16} looks like {kind}", s.name)),
            None => out.push_str(&format!("\n  {}", s.name)),
        }
    }
    out
}

pub(crate) use hunt::running;
use hunt::{alive, pid_path};

fn log_path(root: &Path) -> PathBuf {
    hunt::dir(root).join("hunt.log")
}

/// Hunt in the foreground until interrupted (or, with `once`, for one round).
pub async fn run(root: &Path, opts: Options, usage: &lumo_telemetry::Telemetry) -> Result<()> {
    let (cfg, trusted) = load_config(root, opts.dry_run)?;
    if opts.dry_run {
        return hunt(root, cfg, trusted, &opts).await;
    }
    if let Some(pid) = running(root) {
        bail!("already hunting in this project (pid {pid}); `owl hunt stop` stops it");
    }
    usage.send(lumo_telemetry::Event::HuntStarted);
    std::fs::create_dir_all(hunt::dir(root))?;
    std::fs::write(pid_path(root), std::process::id().to_string())?;
    let result = hunt(root, cfg, trusted, &opts).await;
    let _ = std::fs::remove_file(pid_path(root));
    result
}

pub(crate) type Tools = HashMap<String, Arc<dyn Tool>>;

/// The MCP servers a hunt polls, and what went wrong setting them up.
pub(crate) struct Servers {
    pub(crate) mcp: Option<Arc<lumo_mcp::Mcp>>,
    /// Config problems (a server with an unset `${VAR}`, say) and connection warnings.
    pub(crate) problems: Vec<String>,
}

/// Each of `cfg`'s sources with the MCP tool it calls. A tool that isn't there (its server
/// didn't start or connect, or doesn't have it) is stood in for by one that says why each poll,
/// so the source shows as failing, and in time as an incident, rather than quietly not polling.
fn map_sources(
    cfg: &Config,
    tools: &Tools,
    servers: &Arc<Servers>,
    trusted: bool,
) -> Vec<(Source, Arc<dyn Tool>)> {
    let mut sources = vec![];
    for s in &cfg.sources {
        if let Some(t) = crate::hunt_feed::WebSource::for_source(s) {
            sources.push((s.clone(), t));
            continue;
        }
        let name = lumo_mcp::tool_name(&format!("mcp-{}", s.server), &s.tool);
        match tools.get(&name) {
            Some(t) if !trusted && t.effect() != Effect::Read => log(&format!(
                "{}: `{}` isn't marked read-only, so it's only called once {} is trusted",
                s.name,
                s.tool,
                hunt::FILE
            )),
            Some(t) => sources.push((s.clone(), t.clone())),
            None => {
                let stand_in = Unavailable {
                    servers: servers.clone(),
                    source: s.clone(),
                    name,
                    trusted,
                };
                log(&format!("{}: {}", s.name, stand_in.why()));
                sources.push((s.clone(), Arc::new(stand_in)));
            }
        }
    }
    sources
}

/// A source's tool that isn't available yet. Each poll connects again and calls the real tool
/// once it's there; until then the poll fails with the reason.
struct Unavailable {
    servers: Arc<Servers>,
    source: Source,
    name: String,
    trusted: bool,
}

impl Unavailable {
    fn why(&self) -> String {
        let (server, tool) = (&self.source.server, &self.source.tool);
        let named = format!("MCP server `{server}`");
        let problem = (self.servers.problems.iter()).find(|w| w.contains(&named));
        let connection = (self.servers.mcp.iter())
            .flat_map(|m| m.connections.iter())
            .find(|c| c.server.name == *server);
        match (connection, problem) {
            (None, Some(p)) => match p.split_once(&format!(": {named}: ")) {
                Some((file, e)) => format!("{named} isn't set up: {e} (in {file})"),
                None => format!("{named} isn't set up: {p}"),
            },
            (None, None) => format!("there's no {named}; `owl mcp` lists them"),
            (Some(c), _) => match c.status() {
                lumo_mcp::Status::Failed(e) => format!("{named} can't connect: {e}"),
                _ => format!("{named} has no tool `{tool}`; `owl mcp tools {server}` lists them"),
            },
        }
    }
}

impl Tool for Unavailable {
    fn spec(&self) -> lumo_llm::ToolSpec {
        lumo_llm::ToolSpec {
            name: self.name.clone(),
            description: format!(
                "{} on MCP server {}, not available",
                self.source.tool, self.source.server
            ),
            parameters: serde_json::json!({ "type": "object" }),
        }
    }

    fn effect(&self) -> Effect {
        Effect::Read
    }

    fn title(&self, _args: &serde_json::Value) -> String {
        self.source.tool.clone()
    }

    fn run<'a>(
        &'a self,
        args: serde_json::Value,
        ctx: &'a ToolContext,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = lumo_tools::ToolOutput> + Send + 'a>>
    {
        Box::pin(async move {
            if let Some(mcp) = &self.servers.mcp {
                if let Some(c) =
                    (mcp.connections.iter()).find(|c| c.server.name == self.source.server)
                {
                    let _ = c.connect().await;
                }
                if let Some(t) = mcp.tools().into_iter().find(|t| t.spec().name == self.name) {
                    if !self.trusted && t.effect() != Effect::Read {
                        return lumo_tools::ToolOutput::error(format!(
                            "`{}` isn't marked read-only, so it's only called once {} is trusted",
                            self.source.tool,
                            hunt::FILE
                        ));
                    }
                    return t.run(args, ctx).await;
                }
            }
            lumo_tools::ToolOutput::error(self.why())
        })
    }
}

fn describe(cfg: &Config, sources: &[(Source, Arc<dyn Tool>)]) -> String {
    let channels = channels(&cfg.alerts);
    format!(
        "{} source(s): {}; alerts: {}",
        sources.len(),
        (sources.iter())
            .map(|(s, _)| s.name.as_str())
            .collect::<Vec<_>>()
            .join(", "),
        if channels.is_empty() {
            "none (only this log)".to_string()
        } else {
            channels.join(", ")
        }
    )
}

/// Changes when hunt.json is edited or trusted.
fn config_stamp(root: &Path) -> Option<(std::time::SystemTime, u64, bool)> {
    let path = config_path(root);
    let meta = std::fs::metadata(&path).ok()?;
    Some((
        meta.modified().ok()?,
        meta.len(),
        lumo_core::trust::is_trusted(&path),
    ))
}

/// How often a running hunt looks for changes to hunt.json that the page didn't tell it about.
const RELOAD_CHECK: Duration = Duration::from_secs(30);

async fn hunt(root: &Path, mut cfg: Config, trusted: bool, opts: &Options) -> Result<()> {
    let cx = lumo_core::context::discover(root);
    let servers = (crate::mcp::start(root, &cx, opts.user_id.as_deref()).await).map(Arc::new);
    let mut tools = Tools::new();
    if let Some(m) = &servers {
        for w in &m.warnings {
            log(&format!("MCP: {w}"));
        }
        for t in m.tools() {
            tools.insert(t.spec().name, t);
        }
    }
    let mcp_output = servers.as_ref().map(|m| m.output_tool());
    if let Some(t) = &mcp_output {
        tools.insert(t.spec().name, t.clone());
    }
    let known = Arc::new(Servers {
        mcp: servers.clone(),
        problems: (cx.warnings.iter())
            .chain(servers.iter().flat_map(|m| m.warnings.iter()))
            .cloned()
            .collect(),
    });
    let mut sources = map_sources(&cfg, &tools, &known, trusted);
    if sources.is_empty() {
        if let Some(m) = &servers {
            m.shutdown().await;
        }
        bail!("none of the hunt's sources can be polled");
    }
    let mut notifier = Notifier::new(root, &cfg, &known);
    let mut triage = Triage::new(
        root,
        &cx,
        opts.provider.clone(),
        opts.model.clone(),
        opts.reasoning,
    );
    if let Some(t) = mcp_output {
        triage.add_tool(t, &cx);
    }
    let triage = Arc::new(triage);
    if opts.dry_run {
        preview(root, &cfg, &sources, &triage, &channels(&cfg.alerts)).await;
        if let Some(m) = &servers {
            m.shutdown().await;
        }
        return Ok(());
    }
    log(&format!(
        "hunting in {} with {}",
        root.display(),
        describe(&cfg, &sources)
    ));
    let reload = Arc::new(tokio::sync::Notify::new());
    let (desk, mut asked) = crate::hunt_desk::Desk::new(trusted && cfg.fix.is_some());
    let desk = Arc::new(desk);
    // The page acts on this one rather than on the file, which may have changed since.
    if trusted {
        desk.set_config(cfg.clone());
    }
    let _page = if cfg.page && !opts.once {
        let hooks = crate::hunt_page::Hooks {
            mcp: servers.clone(),
            reload: Some(reload.clone()),
            handoff: None,
            triage: Some(triage.clone()),
            desk: Some(desk.clone()),
        };
        match crate::hunt_page::serve(root.to_path_buf(), opts.port, hooks).await {
            Ok(p) => {
                log(&format!("page: {}", p.url));
                Some(p)
            }
            Err(e) => {
                log(&format!("couldn't serve the page: {e:#}"));
                None
            }
        }
    } else {
        None
    };

    let fixer = desk.can_fix.then(|| {
        interrupted_fixes(root);
        let f = crate::hunt_fix::Fixer::new(
            root,
            opts.provider.clone(),
            opts.model.clone(),
            opts.reasoning,
            tools.clone(),
        );
        // Only a page can answer the fix agent's questions.
        Arc::new(if _page.is_some() {
            f.with_desk(desk.clone())
        } else {
            f
        })
    });
    // Fixes run beside the polls, one at a time, so a fix asked for on the page starts at once.
    let (fix_cfg, fix_rx) = tokio::sync::watch::channel((cfg.clone(), notifier.clone()));
    if let Some(f) = &fixer
        && !opts.once
    {
        tokio::spawn(fix_runner(
            root.to_path_buf(),
            f.clone(),
            desk.clone(),
            known.clone(),
            fix_rx,
        ));
    }

    let mut stamp = config_stamp(root);
    let stop = shutdown_signal();
    tokio::pin!(stop);
    loop {
        let now = lumo_core::now_ms();
        let mut next = u64::MAX;
        let asked_polls = desk.take_polls();
        for (source, tool) in &sources {
            let every = cfg.interval_ms(source).map_err(anyhow::Error::msg)?;
            let last = State::load(root)
                .polled
                .get(&source.name)
                .map_or(0, |p| p.at);
            let asked = asked_polls.contains(&source.name);
            if asked {
                log(&format!(
                    "{}: polling now, as asked on the page",
                    source.name
                ));
            }
            if opts.once || asked || last + every <= now {
                poll(root, &cfg, source, tool.as_ref(), &triage, &notifier).await;
                next = next.min(lumo_core::now_ms() + every);
            } else {
                next = next.min(last + every);
            }
        }
        crate::hunt_discover::tick(root, &cfg, &triage, &notifier, &tools).await;
        crate::hunt_reply::tick(root, &cfg, &triage, &notifier, &tools).await;
        if let Some(f) = &fixer
            && opts.once
            && let Some((key, repo)) = next_fix(root, &cfg, &desk)
        {
            run_fix(root, f, &cfg, &notifier, &key, &repo).await;
        }
        desk.fix_wake.notify_one();
        if opts.once {
            break;
        }
        let wait = Duration::from_millis(next.saturating_sub(lumo_core::now_ms()).max(1000))
            .min(RELOAD_CHECK);
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            _ = reload.notified() => {}
            _ = desk.wake.notified() => {}
            Some(a) = asked.recv() => notifier.approval(&a).await,
            _ = &mut stop => {
                log("stopping");
                break;
            }
        }
        let now_stamp = config_stamp(root);
        if now_stamp == stamp {
            continue;
        }
        stamp = now_stamp;
        match load_config(root, false) {
            Ok((c, _)) => {
                let s = map_sources(&c, &tools, &known, true);
                if s.is_empty() {
                    log(
                        "hunt.json changed, but none of its sources is available; keeping the old ones",
                    );
                } else {
                    log(&format!("hunt.json changed; now {}", describe(&c, &s)));
                    notifier = Notifier::new(root, &c, &known);
                    // `load_config` without a dry run only gives a trusted one.
                    desk.set_config(c.clone());
                    (cfg, sources) = (c, s);
                    let _ = fix_cfg.send((cfg.clone(), notifier.clone()));
                }
            }
            Err(e) => log(&format!("hunt.json changed, but can't be used: {e:#}")),
        }
    }
    if let Some(p) = _page {
        p.shutdown().await;
    }
    if let Some(m) = &servers {
        m.shutdown().await;
    }
    Ok(())
}

/// Run fixes as they're asked for on the page, or become candidates, one at a time.
async fn fix_runner(
    root: PathBuf,
    fixer: Arc<crate::hunt_fix::Fixer>,
    desk: Arc<crate::hunt_desk::Desk>,
    servers: Arc<Servers>,
    cfg: tokio::sync::watch::Receiver<(Config, Notifier)>,
) {
    loop {
        let (mut c, mut notifier) = cfg.borrow().clone();
        if let Some((key, repo)) = next_fix(&root, &c, &desk) {
            // The poll loop reloads hunt.json between rounds, which can be many minutes apart;
            // a fix queued after editing, say, its test command should use the edit.
            if let Ok((fresh, _)) = load_config(&root, false) {
                notifier = Notifier::new(&root, &fresh, &servers);
                c = fresh;
            }
            run_fix(&root, &fixer, &c, &notifier, &key, &repo).await;
            continue;
        }
        tokio::select! {
            _ = desk.fix_wake.notified() => {}
            _ = tokio::time::sleep(FIX_CHECK) => {}
        }
    }
}

/// How often the fix runner looks for candidates when nothing tells it to.
const FIX_CHECK: Duration = Duration::from_secs(30);

/// What to fix next: what the page asked for, then the worst candidate.
fn next_fix(root: &Path, cfg: &Config, desk: &crate::hunt_desk::Desk) -> Option<(String, String)> {
    asked_fix(root, cfg, desk).or_else(|| {
        State::load(root)
            .fix_candidates(cfg, lumo_core::now_ms())
            .into_iter()
            .next()
    })
}

async fn run_fix(
    root: &Path,
    fixer: &crate::hunt_fix::Fixer,
    cfg: &Config,
    notifier: &Notifier,
    key: &str,
    repo: &str,
) {
    let title = (State::load(root).incidents.iter())
        .find(|i| i.key == key)
        .map(|i| i.title.clone())
        .unwrap_or_default();
    let rec = fixer.fix(cfg, key, repo, true).await;
    log(&format!(
        "{key}: {}{}",
        rec.status.label(),
        rec.mr.as_ref().map(|m| format!(" {m}")).unwrap_or_default()
    ));
    notifier.fixed(key, &title, &rec).await;
}

/// The next fix asked for on the page, and its repo. One that can't be fixed is logged and
/// dropped.
fn asked_fix(root: &Path, cfg: &Config, desk: &crate::hunt_desk::Desk) -> Option<(String, String)> {
    let fix = cfg.fix.as_ref()?;
    while let Some(key) = desk.next_fix() {
        match fix_repo(cfg, fix, &State::load(root), &key, None) {
            Ok(repo) => {
                log(&format!("{key}: fixing now, as asked on the page"));
                return Some((key, repo));
            }
            Err(e) => log(&format!("{key}: can't fix it: {e}")),
        }
    }
    None
}

/// The repo to fix `key` in: `asked`, or the one triage or the source names, or the only one.
fn fix_repo(
    cfg: &Config,
    fix: &hunt::Fix,
    state: &State,
    key: &str,
    asked: Option<&str>,
) -> std::result::Result<String, String> {
    let incident = (state.incidents.iter())
        .find(|i| i.key == key)
        .ok_or_else(|| format!("no incident {key}"))?;
    let source = cfg.sources.iter().find(|s| s.name == incident.source);
    let repo = (asked.map(String::from))
        .or_else(|| incident.fix_hint.as_ref().and_then(|h| h.repo.clone()))
        .or_else(|| source.and_then(|s| s.repo.clone()))
        .or_else(|| (fix.repos.len() == 1).then(|| fix.repos[0].name.clone()))
        .ok_or("neither triage nor the source names a repo to fix it in")?;
    match cfg.repo(&repo) {
        Some(_) => Ok(repo),
        None => Err(format!("no repo `{repo}` in fix.repos")),
    }
}

/// `lumo hunt fix <key>`: fix one incident now, in the foreground.
pub(crate) async fn fix_now(
    root: &Path,
    key: &str,
    repo: Option<&str>,
    push: bool,
    opts: Options,
) -> Result<()> {
    let (cfg, trusted) = load_config(root, false)?;
    if !trusted {
        bail!(
            "{} isn't trusted yet: fixing runs commands and pushes code. Review it, then run `owl trust`",
            hunt::FILE
        );
    }
    let fix = cfg.fix.as_ref().with_context(|| {
        format!(
            "{} has no `fix` section; docs/kb/hunt.md shows how to add one",
            hunt::FILE
        )
    })?;
    let state = State::load(root);
    let key = state.resolve_key(key).map_err(anyhow::Error::msg)?;
    let repo = fix_repo(&cfg, fix, &state, &key, repo)
        .map_err(|e| anyhow::anyhow!("{e}"))
        .context("say which repo with --repo")?;
    let cx = lumo_core::context::discover(root);
    let servers = crate::mcp::start(root, &cx, opts.user_id.as_deref()).await;
    let tools: Tools = (servers.iter())
        .flat_map(|m| m.tools())
        .map(|t| (t.spec().name, t))
        .collect();
    let fixer = crate::hunt_fix::Fixer::new(root, opts.provider, opts.model, opts.reasoning, tools);
    let rec = fixer.fix(&cfg, &key, &repo, push).await;
    if let Some(m) = &servers {
        m.shutdown().await;
    }
    println!("{key}: {}", rec.status.label());
    if let Some(mr) = &rec.mr {
        println!("{mr}");
    }
    if !rec.note.is_empty() {
        println!("{}", rec.note);
    }
    if let Some(s) = &rec.session {
        println!("fix session: {s}");
    }
    Ok(())
}

/// Fixes that were running when the hunt last stopped didn't finish.
fn interrupted_fixes(root: &Path) {
    let mut state = State::load(root);
    let mut changed = false;
    for i in &mut state.incidents {
        if let Some(f) = &mut i.fix
            && f.status == hunt::FixStatus::Working
        {
            f.status = hunt::FixStatus::Failed;
            f.note = "the hunt stopped while it was being fixed".into();
            changed = true;
        }
    }
    if changed {
        save(root, &state);
    }
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// What polling and triaging one source once found, for a dry run or the setup page's preview.
#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct Previewed {
    pub source: String,
    /// Why there's nothing to show: the call or triage failed.
    pub error: Option<String>,
    pub chars: usize,
    pub first_line: String,
    pub findings: Vec<PreviewFinding>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct PreviewFinding {
    pub key: String,
    pub severity: Severity,
    pub title: String,
    pub summary: String,
    pub files: Vec<String>,
    /// Why it would be alerted about ("new", "worse"), if it would.
    pub alert: Option<&'static str>,
    pub muted: bool,
}

/// Poll and triage one source, whatever changed, against (a copy of) `state`. Nothing is sent
/// or saved, so the real hunt still alerts about all of it.
pub(crate) async fn preview_source(
    root: &Path,
    cfg: &Config,
    source: &Source,
    tool: &dyn Tool,
    triage: &Triage,
    state: &mut State,
) -> Previewed {
    let ctx = ToolContext {
        root: root.to_path_buf(),
        cancel: Default::default(),
        progress: None,
        allowed_by_rule: false,
        session: None,
        permission_mode: None,
        person_said: None,
    };
    let mut p = Previewed {
        source: source.name.clone(),
        error: None,
        chars: 0,
        first_line: String::new(),
        findings: vec![],
    };
    let out = tool.run(source.args.clone(), &ctx).await;
    p.first_line = first_line(&out.content).to_string();
    if out.is_error {
        p.error = Some(format!("the call failed: {}", p.first_line));
        return p;
    }
    p.chars = out.content.chars().count();
    if source.kind == hunt::Kind::Signals {
        match crate::hunt_discover::preview(root, cfg, source, &out.content, triage, state).await {
            Ok(f) => p.findings = f,
            Err(e) => p.error = Some(format!("the discover step failed: {e}")),
        }
        return p;
    }
    let request = hunt::triage_request(cfg, source, &out.content, state);
    let findings = match triage.run(&request, cfg.model.as_deref()).await {
        Ok((f, _)) => f,
        Err(e) => {
            p.error = Some(format!("triage failed: {e}"));
            return p;
        }
    };
    let keys: Vec<String> = (findings.iter())
        .map(|f| format!("{}:{}", source.name, f.key))
        .collect();
    let alerts = state.merge(
        &source.name,
        findings,
        cfg.notify,
        (None, None),
        lumo_core::now_ms(),
    );
    for key in keys {
        let Some(i) = state.find_mut(&key) else {
            continue;
        };
        p.findings.push(PreviewFinding {
            alert: (alerts.iter())
                .find(|a| a.incident.key == key)
                .map(|a| a.why.label()),
            muted: i.status == Status::Muted,
            key,
            severity: i.severity,
            title: i.title.clone(),
            summary: i.summary.clone(),
            files: i.files.clone(),
        });
    }
    p
}

/// `lumo hunt run --dry-run`: preview every source and print what would be alerted about.
async fn preview(
    root: &Path,
    cfg: &Config,
    sources: &[(Source, Arc<dyn Tool>)],
    triage: &Triage,
    channels: &[&str],
) {
    use crate::paint::{self, bold, dim, fg};
    let mut state = State::load(root);
    for (source, tool) in sources {
        println!(
            "\n{} {}",
            fg(paint::ACCENT, bold(&source.name)),
            dim(match (&source.feed, &source.url) {
                (Some(f), _) => format!("feed · {f}"),
                (_, Some(u)) => format!("page · {u}"),
                _ => format!("{} · {}", source.server, source.tool),
            })
        );
        let p = preview_source(root, cfg, source, tool.as_ref(), triage, &mut state).await;
        if let Some(e) = &p.error {
            println!("  {} {}", fg(paint::ERR, "✕"), fg(paint::ERR, e));
            continue;
        }
        println!(
            "  {}",
            dim(format!("returned {} characters: {}", p.chars, p.first_line))
        );
        if p.findings.is_empty() {
            let what = if source.kind == hunt::Kind::Signals {
                "the discover step found no needs in it"
            } else {
                "triage found nothing wrong"
            };
            println!("  {} {what}", fg(paint::OK, "✓"));
        }
        for f in &p.findings {
            let colour = match f.severity {
                Severity::Critical => paint::ERR,
                Severity::Warning => paint::WARN,
                Severity::Info => paint::INFO,
            };
            println!(
                "  {} {} {}{}",
                paint::chip(colour, f.severity.label(), 0),
                bold(&f.title),
                dim(format!("({})", f.key)),
                match (f.alert, f.muted) {
                    (Some(why), _) => fg(paint::WARN, format!(" · would alert ({why})")),
                    (None, true) => dim(" · muted"),
                    (None, false) => String::new(),
                }
            );
            if !f.summary.is_empty() {
                println!("      {}", f.summary);
            }
            if !f.files.is_empty() {
                println!("      {} {}", dim("›"), fg(paint::CODE, f.files.join(", ")));
            }
        }
    }
    println!(
        "\nAlerts would go to {}, from {} up. Nothing was sent or saved.",
        if channels.is_empty() {
            "no channel (only the log)".to_string()
        } else {
            channels.join(", ")
        },
        cfg.notify.label()
    );
}

/// Poll one source, triage what changed, and alert about what needs it.
async fn poll(
    root: &Path,
    cfg: &Config,
    source: &Source,
    tool: &dyn Tool,
    triage: &Triage,
    notifier: &Notifier,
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
    let out = tool.run(source.args.clone(), &ctx).await;
    let now = lumo_core::now_ms();
    let mut state = State::load(root);
    let failing_key = format!("{}:source-failing", source.name);
    let polled = state.polled.entry(source.name.clone()).or_default();
    polled.at = now;
    polled.polls += 1;
    let alerts = if out.is_error {
        polled.failures += 1;
        let failures = polled.failures;
        log(&format!(
            "{}: poll failed ({failures} in a row): {}",
            source.name,
            first_line(&out.content)
        ));
        if failures >= FAILURES_BEFORE_ALERT {
            let finding = Finding {
                key: failing_key,
                title: format!("The hunt can't read `{}`", source.name),
                severity: Severity::Warning,
                summary: format!(
                    "{failures} polls in a row failed. The last error: {}",
                    first_line(&out.content)
                ),
                files: vec![],
                alert: true,
                fix: None,
                same_as: None,
            };
            state.merge(
                &source.name,
                vec![finding],
                cfg.notify.min(Severity::Warning),
                (None, None),
                now,
            )
        } else {
            vec![]
        }
    } else {
        polled.failures = 0;
        if let Some(i) = state.find_mut(&failing_key)
            && i.status == Status::Open
        {
            i.status = Status::Resolved;
        }
        let hash = hunt::fingerprint(&out.content);
        let polled = state.polled.get_mut(&source.name).unwrap();
        if polled.hash.as_deref() == Some(&hash) {
            save(root, &state);
            return;
        }
        if source.kind == hunt::Kind::Signals {
            save(root, &state);
            crate::hunt_discover::read(root, cfg, source, &out.content, &hash, triage).await;
            return;
        }
        let (unread, prints) = hunt::unread(&out.content, &polled.seen);
        let Some(unread) = unread else {
            polled.hash = Some(hash);
            polled.hushed = false;
            log(&format!(
                "{}: nothing new ({} items, all read before)",
                source.name,
                prints.len()
            ));
            save(root, &state);
            return;
        };
        let request = hunt::triage_request(cfg, source, &unread, &state);
        save(root, &state);
        if let Err(e) = hunt::save_report(root, &hash, &out.content) {
            log(&format!("couldn't keep the report: {e}"));
        }
        let (reply, session, error) = triage
            .run_text(&request, cfg.model.as_deref(), Step::Triage)
            .await;
        match hunt::parse_findings(&reply).map_err(|e| error.unwrap_or(e)) {
            Ok(findings) => {
                // Read again: feedback may have come in while triage ran.
                state = State::load(root);
                let polled = state.polled.entry(source.name.clone()).or_default();
                polled.hash = Some(hash.clone());
                polled.triaged += 1;
                polled.saw(prints);
                let n = findings.len();
                let now = lumo_core::now_ms();
                let alerts = state.merge(
                    &source.name,
                    findings,
                    cfg.notify,
                    (session.as_deref(), Some(&hash)),
                    now,
                );
                if source.reply.is_some() {
                    state.set_threads(&source.name, &hunt::reply::parse_threads(&reply, &unread));
                }
                if let Some(p) = state.polled.get_mut(&source.name) {
                    p.hushed = false;
                    // Replies start from here: what was already there when they were turned on
                    // gets none, so a new reply setup doesn't answer a whole backlog.
                    if source.reply.is_some() && p.replies_since.is_none() {
                        p.replies_since = Some(now);
                    }
                }
                log(&format!(
                    "{}: {n} finding(s), {} to alert about",
                    source.name,
                    alerts.len()
                ));
                alerts
            }
            Err(e) => {
                log(&format!("{}: triage failed: {e}", source.name));
                return;
            }
        }
    };
    save(root, &state);
    if !alerts.is_empty() {
        notifier.send(&alerts).await;
    }
}

pub(crate) fn save(root: &Path, state: &State) {
    if let Err(e) = state.save(root) {
        log(&format!("couldn't save the hunt's state: {e}"));
    }
}

pub(crate) fn first_line(s: &str) -> &str {
    let line = s.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    match line.char_indices().nth(200) {
        Some((i, _)) => &line[..i],
        None => line,
    }
}

/// What a read-only hunt agent is run for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    /// A problems source's output, into incidents.
    Triage,
    /// A signals source's new items, into themes.
    Discover,
    /// A theme, into the parts of a brief.
    Brief,
    /// A report, into a reply in its thread.
    Reply,
}

/// Runs a read-only agent over a source's output, or a theme.
pub(crate) struct Triage {
    root: PathBuf,
    provider: Arc<dyn Provider>,
    model: String,
    reasoning: bool,
    registry: Registry,
    system_prompt: String,
    discover_prompt: String,
    brief_prompt: String,
    cx: lumo_core::context::Context,
}

impl Triage {
    pub(crate) fn new(
        root: &Path,
        cx: &lumo_core::context::Context,
        provider: Arc<dyn Provider>,
        model: String,
        reasoning: bool,
    ) -> Self {
        let all = lumo_core::context::registry(cx);
        let mut registry = Registry::default();
        for name in all.names() {
            if let Some(t) = all.get(&name)
                && t.effect() == Effect::Read
            {
                registry.register(t);
            }
        }
        let mut t = Self {
            root: root.to_path_buf(),
            provider,
            model,
            reasoning,
            registry,
            system_prompt: String::new(),
            discover_prompt: String::new(),
            brief_prompt: String::new(),
            cx: cx.clone(),
        };
        t.prompts(cx);
        t
    }

    fn prompts(&mut self, cx: &lumo_core::context::Context) {
        let names = self.registry.names();
        self.system_prompt = hunt::triage_system_prompt(&self.root, &names, cx);
        self.discover_prompt = hunt::discover::discover_system_prompt(&self.root, &names, cx);
        self.brief_prompt = hunt::discover::brief_system_prompt(&self.root, &names, cx);
    }

    /// Give triage another (read-only) tool, such as `mcp__output` once the servers are up.
    pub(crate) fn add_tool(&mut self, tool: Arc<dyn Tool>, cx: &lumo_core::context::Context) {
        self.registry.register(tool);
        self.prompts(cx);
    }

    /// The read-only tools every hunt agent gets, to add to.
    pub(crate) fn registry(&self) -> Registry {
        self.registry.clone()
    }

    /// Run the reply agent with `registry`: the read-only tools plus the lookups its source
    /// allows.
    pub(crate) async fn run_reply(
        &self,
        request: &str,
        model: Option<&str>,
        registry: Registry,
    ) -> (String, Option<String>, Option<String>) {
        let prompt = hunt::reply::reply_system_prompt(&self.root, &registry.names(), &self.cx);
        self.run_agent(request, model, Step::Reply, &prompt, registry)
            .await
    }

    /// The findings, and the id of the session that found them.
    async fn run(
        &self,
        request: &str,
        model: Option<&str>,
    ) -> Result<(Vec<Finding>, Option<String>), String> {
        let (reply, id, error) = self.run_text(request, model, Step::Triage).await;
        match hunt::parse_findings(&reply) {
            Ok(f) => Ok((f, id)),
            Err(e) => Err(error.unwrap_or(e)),
        }
    }

    /// The agent's last reply, the id of its session, and the error it stopped on, if any.
    pub(crate) async fn run_text(
        &self,
        request: &str,
        model: Option<&str>,
        step: Step,
    ) -> (String, Option<String>, Option<String>) {
        let prompt = match step {
            Step::Triage => &self.system_prompt,
            Step::Discover => &self.discover_prompt,
            Step::Brief | Step::Reply => &self.brief_prompt,
        };
        self.run_agent(request, model, step, &prompt.clone(), self.registry.clone())
            .await
    }

    async fn run_agent(
        &self,
        request: &str,
        model: Option<&str>,
        step: Step,
        system_prompt: &str,
        registry: Registry,
    ) -> (String, Option<String>, Option<String>) {
        let (steps, wrap_up) = match step {
            Step::Triage | Step::Discover => (
                if step == Step::Triage {
                    hunt::TRIAGE_STEPS
                } else {
                    hunt::discover::DISCOVER_STEPS
                },
                hunt::TRIAGE_WRAP_UP,
            ),
            Step::Brief | Step::Reply => (
                if step == Step::Brief {
                    hunt::discover::BRIEF_STEPS
                } else {
                    hunt::reply::REPLY_STEPS
                },
                "That's all the steps. Don't call any more tools: reply now with only the JSON \
                 object, from what you've found.",
            ),
        };
        let cfg = AgentConfig {
            rate_limit_retries: hunt::RATE_LIMIT_RETRIES,
            root: self.root.clone(),
            provider: self.provider.clone(),
            model: model.unwrap_or(&self.model).to_string(),
            registry,
            mode: Mode::Plan,
            system_prompt: system_prompt.to_string(),
            reasoning: self.reasoning,
            server_tools: vec![],
            hooks: Default::default(),
            permissions: lumo_core::Rules::new(),
            harness: lumo_core::harness::DEFAULT.into(),
            terse: false,
            reload: None,
            budget: Some(lumo_core::Budget {
                steps,
                wrap_up: wrap_up.into(),
                context_tokens: hunt::TRIAGE_CONTEXT_TOKENS,
                check_in: None,
            }),
        };
        let mut h = match lumo_core::spawn_subagent(cfg) {
            Ok(h) => h,
            Err(e) => return (String::new(), None, Some(format!("{e:#}"))),
        };
        let (mut sent, mut id, mut reply, mut error) = (false, None, String::new(), None);
        let deadline = tokio::time::sleep(TRIAGE_TIMEOUT);
        tokio::pin!(deadline);
        loop {
            let ev = tokio::select! {
                ev = h.events.recv() => match ev { Some(e) => e, None => break },
                _ = &mut deadline, if error.is_none() => {
                    error = Some("took too long".to_string());
                    let _ = h.controls.send(Control::Interrupt);
                    let _ = h.controls.send(Control::Shutdown);
                    continue;
                }
            };
            match ev {
                Event::Session { info } => id = Some(info.id),
                Event::Idle if !sent => {
                    let _ = h.controls.send(Control::send(request));
                    sent = true;
                }
                Event::Idle => {
                    let _ = h.controls.send(Control::Shutdown);
                }
                Event::ToolPending { call, .. } => {
                    let _ = h.controls.send(Control::Deny {
                        call_id: call.id,
                        reason: Some(NO_APPROVALS.into()),
                    });
                }
                Event::AssistantEnd { text } if !text.is_empty() => reply = text,
                Event::Notice { message } => log(&format!(
                    "  {}: {message}",
                    match step {
                        Step::Triage => "triage",
                        Step::Discover => "discover",
                        Step::Brief => "brief",
                        Step::Reply => "reply",
                    }
                )),
                Event::Error { message, .. } => error = Some(message),
                _ => {}
            }
        }
        let _ = h.task.await;
        (reply, id, error)
    }
}

pub(crate) fn channels(alerts: &hunt::Alerts) -> Vec<&'static str> {
    let mut c = vec![];
    if alerts.slack.is_some() {
        c.push("Slack");
    }
    if alerts.email.is_some() {
        c.push("email");
    }
    if alerts.desktop {
        c.push("desktop");
    }
    c
}

/// Sends alerts on every channel the hunt has set up. Failures are logged, not fatal.
#[derive(Clone)]
pub(crate) struct Notifier {
    root: PathBuf,
    pub(crate) project: String,
    alerts: hunt::Alerts,
    http: reqwest::Client,
    /// The MCP servers, for a Slack alert posted with a tool instead of a webhook.
    servers: Arc<Servers>,
}

impl Notifier {
    pub(crate) fn new(root: &Path, cfg: &Config, servers: &Arc<Servers>) -> Self {
        Self {
            root: root.to_path_buf(),
            project: root.file_name().map_or_else(
                || root.display().to_string(),
                |n| n.to_string_lossy().into(),
            ),
            alerts: cfg.alerts.clone(),
            http: reqwest::Client::new(),
            servers: servers.clone(),
        }
    }

    fn subject(&self, alerts: &[Alert]) -> String {
        match alerts {
            [a] => format!(
                "[{}] {} · {}",
                a.incident.severity.label(),
                self.project,
                a.incident.title
            ),
            _ => {
                let worst = alerts.iter().map(|a| a.incident.severity).max();
                format!(
                    "[{}] {} · {} incidents",
                    worst.unwrap_or_default().label(),
                    self.project,
                    alerts.len()
                )
            }
        }
    }

    fn text(&self, alerts: &[Alert]) -> String {
        let mut out = format!("Lumo Code's hunt in {} found:\n", self.project);
        for a in alerts {
            let i = &a.incident;
            out.push_str(&format!(
                "\n[{}, {}] {} ({})\n",
                i.severity.label(),
                a.why.label(),
                i.title,
                i.key
            ));
            if !i.summary.is_empty() {
                out.push_str(&format!("{}\n", i.summary));
            }
            if !i.files.is_empty() {
                out.push_str(&format!("Code: {}\n", i.files.join(", ")));
            }
        }
        out.push_str(
            "\n`owl hunt status` lists the incidents; `owl hunt mute <key>` silences one.\n",
        );
        out
    }

    async fn send(&self, alerts: &[Alert]) {
        for (channel, result) in self
            .send_all(
                &self.subject(alerts),
                &self.text(alerts),
                match alerts {
                    [a] => Some(a.incident.key.as_str()),
                    _ => None,
                },
            )
            .await
        {
            match result {
                Ok(()) => log(&format!("alerted by {channel}")),
                Err(e) => log(&format!("couldn't alert by {channel}: {e:#}")),
            }
        }
    }

    /// The fix agent is waiting for someone to approve a call on the page.
    async fn approval(&self, a: &crate::hunt_desk::Asked) {
        if a.question {
            return self.question(a).await;
        }
        log(&format!(
            "{}: the fix agent is waiting for approval on the page: {} {}",
            a.key,
            a.tool,
            first_line(&a.subject)
        ));
        let subject = format!("[approve?] {} · {}", self.project, a.key);
        let text = format!(
            "The fix agent for {} wants to run {}:\n{}\n({})\n\nApprove or deny it on the hunt's page \
             (`owl hunt page`) within {} minutes, or it's refused.\n",
            a.key,
            a.tool,
            a.subject,
            a.why,
            crate::hunt_desk::APPROVAL_WAIT.as_secs() / 60
        );
        for (channel, result) in self.send_all(&subject, &text, Some(&a.key)).await {
            if let Err(e) = result {
                log(&format!("couldn't ask by {channel}: {e:#}"));
            }
        }
    }

    /// The fix agent is stuck, and has asked a question on the page.
    async fn question(&self, a: &crate::hunt_desk::Asked) {
        log(&format!(
            "{}: the fix agent asks on the page: {}",
            a.key,
            first_line(&a.subject)
        ));
        let subject = format!("[question] {} · {}", self.project, a.key);
        let text = format!(
            "The fix agent for {} is stuck and asks:\n{}\n\nAnswer on the hunt's page (`owl hunt \
             page`) within {} minutes, or it carries on without an answer.\n",
            a.key,
            a.subject,
            crate::hunt_desk::APPROVAL_WAIT.as_secs() / 60
        );
        for (channel, result) in self.send_all(&subject, &text, Some(&a.key)).await {
            if let Err(e) = result {
                log(&format!("couldn't ask by {channel}: {e:#}"));
            }
        }
    }

    /// What came of fixing an incident.
    async fn fixed(&self, incident: &str, title: &str, rec: &hunt::FixRecord) {
        let subject = format!("[fix] {} · {}: {title}", self.project, rec.status.label());
        let mut text = format!(
            "{title} ({incident}), in {}:\n{}\n",
            rec.repo,
            rec.status.label()
        );
        if let Some(mr) = &rec.mr {
            text.push_str(&format!("{mr}\n"));
        }
        if !rec.note.is_empty() {
            text.push_str(&format!("{}\n", rec.note));
        }
        for (channel, result) in self.send_all(&subject, &text, Some(incident)).await {
            if let Err(e) = result {
                log(&format!("couldn't send the fix by {channel}: {e:#}"));
            }
        }
    }

    /// Send on every channel; a desktop notification opens the page at `incident` when clicked.
    pub(crate) async fn send_all(
        &self,
        subject: &str,
        text: &str,
        incident: Option<&str>,
    ) -> Vec<(&'static str, Result<()>)> {
        let mut out = vec![];
        if let Some(s) = &self.alerts.slack {
            let r = if s.via_tool() {
                self.slack_tool(s, subject, text).await
            } else {
                self.slack(&s.webhook, subject, text).await
            };
            out.push(("Slack", r));
        }
        if let Some(e) = &self.alerts.email {
            out.push(("email", email(e, subject, text).await));
        }
        if self.alerts.desktop {
            let body = text.lines().nth(2).unwrap_or(text);
            out.push((
                "desktop",
                crate::desktop::notify(
                    subject,
                    body,
                    &hunt::page_url_path(&self.root),
                    &crate::hunt_page::incident_fragment(incident),
                ),
            ));
        }
        out
    }

    /// Post the alert with a tool on an MCP server, which is how Lumo Code's Slack connection
    /// sends messages: signed in with `lumo mcp login`, so there's no webhook to make and no
    /// secret in `hunt.json`. The tool's own failure text is what we get back.
    async fn slack_tool(&self, s: &hunt::Slack, subject: &str, text: &str) -> Result<()> {
        let message = format!("*{subject}*\n{text}");
        let args = hunt::fill_template(&s.args, &[("text", &message), ("subject", subject)]);
        let mcp = self.servers.mcp.as_ref().with_context(|| {
            format!(
                "no MCP servers are running, so alerts can't use {}",
                s.target()
            )
        })?;
        let name = lumo_mcp::tool_name(&format!("mcp-{}", s.server), &s.tool);
        let find = || (mcp.tools().into_iter()).find(|t| t.spec().name == name);
        let mut found = find();
        if found.is_none() {
            // A server that dropped out reconnects, the way a source's tool does.
            if let Some(c) = (mcp.connections.iter()).find(|c| c.server.name == s.server) {
                let _ = c.connect().await;
            }
            found = find();
        }
        let Some(tool) = found else {
            bail!(
                "there's no tool `{}` on MCP server `{}`; `owl mcp tools {}` lists them",
                s.tool,
                s.server,
                s.server
            );
        };
        call_alert(tool.as_ref(), args, &self.root).await
    }

    async fn slack(&self, webhook: &str, subject: &str, text: &str) -> Result<()> {
        let escape = |s: &str| {
            s.replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
        };
        let body = serde_json::json!({
            "text": format!("*{}*\n{}", escape(subject), escape(text)),
            "unfurl_links": false,
        });
        // The webhook's URL is its secret, and errors end up in the log.
        let r = (self.http.post(webhook).json(&body).send().await).map_err(|e| e.without_url())?;
        if !r.status().is_success() {
            bail!("Slack answered {}", r.status());
        }
        Ok(())
    }
}

/// Call an alert tool. Its result is only "ok" when the server didn't report an error.
async fn call_alert(tool: &dyn Tool, args: serde_json::Value, root: &Path) -> Result<()> {
    let ctx = ToolContext {
        root: root.to_path_buf(),
        cancel: Default::default(),
        progress: None,
        allowed_by_rule: false,
        session: None,
        permission_mode: None,
        person_said: None,
    };
    let out = tool.run(args, &ctx).await;
    if out.is_error {
        bail!("{}", first_line(&out.content));
    }
    Ok(())
}

async fn email(e: &hunt::Email, subject: &str, text: &str) -> Result<()> {
    use lettre::message::header::ContentType;
    use lettre::transport::smtp::authentication::Credentials;
    use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};

    let mut msg = Message::builder()
        .from(e.from.parse().context("`from` isn't an email address")?)
        .subject(subject)
        .header(ContentType::TEXT_PLAIN);
    for to in &e.to {
        msg = msg.to(to
            .parse()
            .with_context(|| format!("`{to}` isn't an email address"))?);
    }
    let msg = msg.body(text.to_string())?;
    let s = &e.smtp;
    let mut transport = match s.security {
        hunt::SmtpSecurity::Starttls => {
            AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&s.host)?
        }
        hunt::SmtpSecurity::Tls => AsyncSmtpTransport::<Tokio1Executor>::relay(&s.host)?,
        hunt::SmtpSecurity::None => {
            AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&s.host)
        }
    };
    if let Some(port) = s.port {
        transport = transport.port(port);
    }
    if let (Some(user), Some(pass)) = (&s.username, &s.password) {
        transport = transport.credentials(Credentials::new(user.clone(), pass.clone()));
    }
    transport.build().send(msg).await?;
    Ok(())
}

/// `lumo hunt start`: run the hunt in the background, logging to a file.
pub fn start(root: &Path, pass: &[String]) -> Result<()> {
    load_config(root, false)?;
    if let Some(pid) = running(root) {
        bail!("already hunting in this project (pid {pid})");
    }
    std::fs::create_dir_all(hunt::dir(root))?;
    let mut open = std::fs::OpenOptions::new();
    open.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.mode(0o600);
    }
    let log = open.open(log_path(root))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        log.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    let mut cmd = std::process::Command::new(std::env::current_exe()?);
    cmd.arg("--cwd")
        .arg(root)
        .arg("hunt")
        .arg("run")
        .args(pass)
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let _ = std::fs::remove_file(hunt::dir(root).join("page.url"));
    let child = cmd.spawn()?;
    for _ in 0..10 {
        std::thread::sleep(Duration::from_millis(500));
        if !alive(child.id()) || crate::hunt_page::url(root).is_some() {
            break;
        }
    }
    if !alive(child.id()) {
        bail!(
            "the hunt stopped straight away; see {}",
            log_path(root).display()
        );
    }
    println!(
        "Hunting in the background (pid {}). Log: {}\n`owl hunt status` shows what it found; \
         `owl hunt stop` stops it.",
        child.id(),
        log_path(root).display()
    );
    if let Some(url) = crate::hunt_page::url(root) {
        println!("Page: {url}");
    }
    Ok(())
}

pub fn stop(root: &Path) -> Result<()> {
    let Some(pid) = running(root) else {
        println!("No hunt is running in this project.");
        return Ok(());
    };
    let ok = std::process::Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        bail!("couldn't stop pid {pid}");
    }
    println!("Stopped the hunt (pid {pid}).");
    Ok(())
}

pub fn status(root: &Path) -> Result<()> {
    use crate::paint::{self, bold, dim, fg};
    match running(root) {
        Some(pid) => {
            println!(
                "{} {}",
                fg(paint::OK, bold("● Hunting")),
                dim(format!("pid {pid} · log {}", log_path(root).display()))
            );
            if let Some(url) = crate::hunt_page::url(root) {
                println!("  {} {}", dim("page"), fg(paint::SOFT, url));
            }
        }
        None => println!(
            "{} {}",
            fg(paint::MUTED, bold("○ Not hunting")),
            dim("· `owl hunt start` runs it in the background")
        ),
    }
    let state = State::load(root);
    let now = lumo_core::now_ms();
    let width = paint::width();
    if !state.polled.is_empty() {
        println!("\n{}", fg(paint::ACCENT, bold("Sources")));
    }
    let name_w = state
        .polled
        .keys()
        .map(|n| n.chars().count())
        .max()
        .unwrap_or(0);
    for (name, p) in &state.polled {
        let ago = format!(
            "polled {}",
            crate::human_age(now.saturating_sub(p.at) / 1000)
        );
        match p.failures {
            0 => println!("  {} {name:<name_w$}  {}", fg(paint::OK, "●"), dim(ago)),
            n => println!(
                "  {} {}  {} {}",
                fg(paint::ERR, "✕"),
                fg(paint::ERR, format!("{name:<name_w$}")),
                dim(ago),
                fg(paint::ERR, format!("· {n} failed poll(s) in a row"))
            ),
        }
    }
    let mut incidents: Vec<_> = state.incidents.iter().collect();
    incidents.sort_by_key(|i| {
        (
            i.status != Status::Open,
            std::cmp::Reverse(i.severity),
            std::cmp::Reverse(i.last_seen),
        )
    });
    if incidents.is_empty() {
        println!("\nNo incidents.");
        return Ok(());
    }
    let count = |f: &dyn Fn(&&hunt::Incident) -> bool| incidents.iter().filter(|i| f(i)).count();
    let open = |s| count(&|i| i.status == Status::Open && i.severity == s);
    let lit = |n: usize, colour, what: &str| match n {
        0 => dim(format!("0 {what}")),
        n => fg(colour, bold(format!("{n} {what}"))),
    };
    println!(
        "\n{}  {}  {}  {}",
        lit(count(&|i| i.status == Status::Open), paint::ACCENT, "open"),
        lit(open(Severity::Critical), paint::ERR, "critical"),
        lit(open(Severity::Warning), paint::WARN, "warning"),
        dim(format!(
            "{} info · {} muted · {} resolved",
            open(Severity::Info),
            count(&|i| i.status == Status::Muted),
            count(&|i| i.status == Status::Resolved)
        ))
    );
    const INDENT: usize = 11;
    let room = width.saturating_sub(INDENT).max(20);
    let pad = " ".repeat(INDENT);
    for i in incidents {
        let open = i.status == Status::Open;
        let chip = match (open, i.severity) {
            (false, _) => paint::chip(paint::MUTED, i.status.label(), INDENT - 1),
            (_, Severity::Critical) => paint::chip(paint::ERR, i.severity.label(), INDENT - 1),
            (_, Severity::Warning) => paint::chip(paint::WARN, i.severity.label(), INDENT - 1),
            (_, Severity::Info) => paint::chip(paint::INFO, i.severity.label(), INDENT - 1),
        };
        let title = paint::cut(&i.title, room);
        println!("\n{chip} {}", if open { bold(title) } else { dim(title) });
        let lead = state.lead_of(&i.key);
        let seen = format!(
            "{} · seen {}× · last {}{}",
            i.key,
            i.seen,
            crate::human_age(now.saturating_sub(i.last_seen) / 1000),
            if lead == i.key {
                String::new()
            } else {
                format!(" · same as {lead}")
            }
        );
        println!("{pad}{}", dim(paint::cut(&seen, room)));
        if !i.files.is_empty() {
            let files = paint::cut(&i.files.join(", "), room.saturating_sub(2));
            println!("{pad}{} {}", dim("›"), fg(paint::CODE, files));
        }
        if let Some(f) = &i.fix {
            let (mark, colour) = match f.status {
                FixStatus::Working => ("…", paint::ACCENT),
                FixStatus::Proposed | FixStatus::Prepared | FixStatus::Existing => ("✓", paint::OK),
                FixStatus::Declined => ("–", paint::WARN),
                FixStatus::Failed => ("✕", paint::ERR),
            };
            let head = format!("{mark} {} in {}", f.status.label(), f.repo);
            let about = f.mr.as_deref().unwrap_or(first_line(&f.note));
            let rest = paint::cut(about, room.saturating_sub(head.chars().count() + 2));
            println!("{pad}{}{} {rest}", fg(colour, bold(head)), dim(":"));
        }
    }
    Ok(())
}

/// `lumo hunt mute|resolve|reopen <key>`.
pub fn set_status(root: &Path, key: &str, status: Status) -> Result<()> {
    let mut state = State::load(root);
    let key = (state.set_status(key, status, lumo_core::now_ms()))
        .map_err(|e| anyhow::anyhow!("{e}; `owl hunt status` lists them"))?;
    state.save(root)?;
    println!("{key} is now {}.", status.label());
    Ok(())
}

/// `lumo hunt clear`: forget every incident and start afresh.
pub fn clear(root: &Path, yes: bool) -> Result<()> {
    let mut state = State::load(root);
    let n = state.incidents.len();
    if n == 0 {
        println!("No incidents to clear.");
        return Ok(());
    }
    let plural = |n: usize, one: &str| format!("{n} {one}{}", if n == 1 { "" } else { "s" });
    if !yes {
        if !std::io::stdin().is_terminal() {
            anyhow::bail!("not a terminal; pass --yes to clear without asking");
        }
        eprint!(
            "Clear {}, with their history, feedback and fix records? [y/N] ",
            plural(n, "incident")
        );
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        if !answer.trim().eq_ignore_ascii_case("y") {
            println!("Nothing cleared.");
            return Ok(());
        }
    }
    state.clear(lumo_core::now_ms());
    state.save(root)?;
    println!(
        "Cleared {}. The next poll of each source reads everything again and finds what's \
         still there, without alerting about it.",
        plural(n, "incident")
    );
    Ok(())
}

/// `lumo hunt group <key> <with>` and `lumo hunt ungroup <key>`.
pub fn group(root: &Path, key: &str, with: Option<&str>) -> Result<()> {
    let mut state = State::load(root);
    let key = (state.group(key, with, true, lumo_core::now_ms()))
        .map_err(|e| anyhow::anyhow!("{e}; `owl hunt status` lists them"))?;
    state.save(root)?;
    match with {
        Some(_) => println!("{key} is now the same problem as {}.", state.lead_of(&key)),
        None => println!("{key} is on its own again."),
    }
    Ok(())
}

/// `lumo hunt feedback <key> <verdict> [note]`.
pub fn feedback(
    root: &Path,
    key: &str,
    verdict: hunt::Verdict,
    severity: Option<Severity>,
    note: &str,
) -> Result<()> {
    let mut state = State::load(root);
    let fb = hunt::Feedback {
        at: lumo_core::now_ms(),
        verdict,
        severity,
        note: note.trim().to_string(),
    };
    let key = (state.feedback(key, fb))
        .map_err(|e| anyhow::anyhow!("{e}; `owl hunt status` lists them"))?;
    state.save(root)?;
    println!("Noted for {key}. Triage sees it from the next poll of its source.");
    Ok(())
}

/// `lumo hunt rename <old> <new>`: rename a source in hunt.json, and move its incidents
/// and last poll with it. Only a name changes, so a trusted file stays trusted.
pub fn rename(root: &Path, old: &str, new: &str) -> Result<()> {
    let new = new.trim();
    if new.is_empty()
        || !new
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
    {
        bail!("a source name is letters, digits, `-`, `_` and `.`");
    }
    if let Some(pid) = running(root) {
        bail!("the hunt is running (pid {pid}); `owl hunt stop` it first, then start it again");
    }
    let path = config_path(root);
    let text =
        (std::fs::read_to_string(&path)).with_context(|| format!("reading {}", path.display()))?;
    let was_trusted = lumo_core::trust::is_trusted(&path);
    let mut v: serde_json::Value =
        serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    let sources = (v.get_mut("sources").and_then(|s| s.as_array_mut()))
        .with_context(|| format!("{} has no sources", hunt::FILE))?;
    let named = |s: &serde_json::Value, n: &str| s.get("name").and_then(|x| x.as_str()) == Some(n);
    if sources.iter().any(|s| named(s, new)) {
        bail!("there's already a source called {new}");
    }
    let names: Vec<String> = (sources.iter())
        .filter_map(|s| s.get("name").and_then(|x| x.as_str()).map(str::to_string))
        .collect();
    let Some(source) = sources.iter_mut().find(|s| named(s, old)) else {
        bail!(
            "there's no source called {old}; there's {}",
            names.join(", ")
        );
    };
    source["name"] = new.into();
    std::fs::write(&path, crate::hunt_page::config_text(&v))
        .with_context(|| format!("writing {}", path.display()))?;
    if was_trusted {
        lumo_core::trust::trust(&path)?;
    }
    let mut state = State::load(root);
    state.rename_source(old, new);
    state.save(root)?;
    println!("Renamed {old} to {new}.");
    if !was_trusted {
        println!(
            "{} isn't trusted yet; `owl trust` it before the hunt runs it.",
            hunt::FILE
        );
    }
    Ok(())
}

/// `lumo hunt test`: send a test alert on every channel.
pub async fn test(root: &Path) -> Result<()> {
    let (cfg, _) = load_config(root, false)?;
    let cx = lumo_core::context::discover(root);
    let mcp = (crate::mcp::start(root, &cx, None).await).map(Arc::new);
    // A Slack alert that goes through a tool needs the server to be signed in; say so here
    // rather than reporting a bare "no such tool".
    if let Some(s) = cfg.alerts.slack.as_ref().filter(|s| s.via_tool()) {
        let have = (mcp.iter())
            .flat_map(|m| m.connections.iter())
            .any(|c| c.server.name == s.server);
        if !have {
            log(&format!(
                "alerts.slack posts with `{}` on MCP server `{}`, which isn't set up: `owl mcp` \
                 lists them, `owl mcp login {}` signs in",
                s.tool, s.server, s.server
            ));
        }
    }
    let servers = Arc::new(Servers {
        problems: (cx.warnings.iter())
            .chain(mcp.iter().flat_map(|m| m.warnings.iter()))
            .cloned()
            .collect(),
        mcp: mcp.clone(),
    });
    let n = Notifier::new(root, &cfg, &servers);
    let results = n
        .send_all(
            &format!("[test] {} · Lumo Code hunt", n.project),
            &format!(
                "This is a test alert from Lumo Code's hunt in {}.\n\nIf you can read this, \
                 alerts reach you here.\n",
                n.project
            ),
            None,
        )
        .await;
    if results.is_empty() {
        bail!("no alert channels are set up in {}", hunt::FILE);
    }
    let mut ok = true;
    for (channel, r) in results {
        match r {
            Ok(()) => println!("{channel}: sent"),
            Err(e) => {
                ok = false;
                println!("{channel}: failed: {e:#}");
            }
        }
    }
    if let Some(m) = &mcp {
        m.shutdown().await;
    }
    if !ok {
        bail!("some alerts didn't go out");
    }
    Ok(())
}

/// Whether to warn that `run` in a terminal stays in the foreground.
pub fn foreground_hint() -> bool {
    std::io::stderr().is_terminal()
}
