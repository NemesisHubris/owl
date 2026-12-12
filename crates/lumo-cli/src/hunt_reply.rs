//! Replies in a running hunt: for incidents from a source with a `reply` section, a read-only agent
//! looks the answer up and drafts a reply in the item's thread, or says it isn't sure. A confident
//! reply waits on the page for a person to post it, or with `"post": "auto"` goes out at once.
//! Also `lumo hunt reply`. The parts that don't touch the network are in
//! [`lumo_core::hunt::reply`].
//!
//! The agent can read the project, the read-only MCP tools named in `reply.lookup`, and web pages
//! under `reply.web`; nothing else. It can't post: the hunt does, after its checks.

use std::path::Path;
use std::sync::Arc;

use anyhow::{Result, bail};
use lumo_core::hunt::reply::{self as r, Post, Reply, ReplyRecord, ReplyStatus};
use lumo_core::hunt::{self, Config, Incident, Source, State};
use lumo_tools::{Effect, Registry, Tool, ToolContext, ToolOutput, WebFetch};
use serde_json::Value;

use crate::hunt::{Notifier, Tools, Triage, first_line, log, save};

/// Replies written per pass of the hunt's loop.
const REPLIES_PER_TICK: usize = 2;

/// Write replies that are due, and post the ones that may go out on their own.
pub(crate) async fn tick(
    root: &Path,
    cfg: &Config,
    triage: &Triage,
    notifier: &Notifier,
    tools: &Tools,
) {
    if !cfg.sources.iter().any(|s| s.reply.is_some()) {
        return;
    }
    let due = State::load(root).reply_candidates(cfg);
    for key in due.into_iter().take(REPLIES_PER_TICK) {
        let rec = write(root, cfg, triage, tools, &key).await;
        let (source, reply) = match source_of(cfg, &key) {
            Some(x) => x,
            None => continue,
        };
        let status = rec.status;
        let mut state = State::load(root);
        state.record_reply(&key, rec.clone());
        save(root, &state);
        log(&format!("{key}: {}", status.label()));
        if status != ReplyStatus::Drafted {
            continue;
        }
        let incident = state.incidents.iter().find(|i| i.key == key).cloned();
        let Some(incident) = incident else { continue };
        match reply.post {
            Post::Auto => {
                let done = post(root, reply, &incident, &rec.text, tools).await;
                finish_post(root, &key, rec, done);
            }
            Post::Approve => {
                let subject = format!(
                    "[reply?] {} · {}",
                    notifier.project,
                    first_line(&incident.title)
                );
                let text = format!(
                    "A reply to {} ({}) is drafted and waits for you on the hunt's page \
                     (`owl hunt page`), or `owl hunt reply {} --post`:\n\n{}\n",
                    incident.key,
                    source.name,
                    incident.short_key(),
                    rec.text
                );
                for (channel, result) in notifier.send_all(&subject, &text, Some(&key)).await {
                    if let Err(e) = result {
                        log(&format!(
                            "couldn't say a reply is drafted by {channel}: {e:#}"
                        ));
                    }
                }
            }
        }
    }
}

fn source_of<'a>(cfg: &'a Config, key: &str) -> Option<(&'a Source, &'a Reply)> {
    let s = cfg
        .sources
        .iter()
        .find(|s| key.starts_with(&format!("{}:", s.name)))?;
    Some((s, s.reply.as_ref()?))
}

/// Have the reply agent write a reply to `key`: drafted, or skipped with why.
pub(crate) async fn write(
    root: &Path,
    cfg: &Config,
    triage: &Triage,
    tools: &Tools,
    key: &str,
) -> ReplyRecord {
    let now = lumo_core::now_ms();
    let failed = |why: String| ReplyRecord {
        status: ReplyStatus::Failed,
        at: now,
        text: String::new(),
        why,
        sources: vec![],
        session: None,
    };
    let Some((source, reply)) = source_of(cfg, key) else {
        return failed("its source has no reply section any more".into());
    };
    let state = State::load(root);
    let Some(incident) = state.incidents.iter().find(|i| i.key == key) else {
        return failed("no such incident".into());
    };
    if incident.thread.is_none() {
        return failed("triage didn't find a thread to reply in".into());
    }
    let report = (incident.report.as_deref()).and_then(|h| hunt::read_report(root, h));
    let request = r::reply_request(cfg, source, reply, incident, report.as_deref());
    let registry = registry(triage, reply, tools);
    let model = reply.model.as_deref().or(cfg.model.as_deref());
    let (answer, session, error) = triage.run_reply(&request, model, registry).await;
    match r::parse_reply(&answer, &reply.signature) {
        Ok(mut rec) => {
            rec.at = lumo_core::now_ms();
            rec.session = session;
            rec
        }
        Err(e) => failed(error.unwrap_or(e)),
    }
}

/// The reply agent's tools: the read-only project tools, web pages under `reply.web`, and the
/// read-only MCP tools named in `reply.lookup`.
fn registry(triage: &Triage, reply: &Reply, tools: &Tools) -> Registry {
    let mut reg = triage.registry();
    if !reply.web.is_empty() {
        reg.register(Arc::new(Pages {
            allowed: reply.web.clone(),
            fetch: WebFetch::default(),
        }));
    }
    for l in &reply.lookup {
        let Some((server, tool)) = reply.lookup_parts(l) else {
            continue;
        };
        let name = lumo_mcp::tool_name(&format!("mcp-{server}"), tool);
        match tools.get(&name) {
            Some(t) if t.effect() == Effect::Read => reg.register(t.clone()),
            Some(_) => log(&format!(
                "reply.lookup `{l}` isn't marked read-only, so the reply agent doesn't get it"
            )),
            None => log(&format!(
                "reply.lookup `{l}`: no such tool; `owl mcp tools {server}` lists them"
            )),
        }
    }
    reg
}

/// `web__fetch`, but only for pages under the addresses a source's `reply.web` allows, so what
/// the agent reads can't be steered elsewhere.
struct Pages {
    allowed: Vec<String>,
    fetch: WebFetch,
}

impl Pages {
    fn may(&self, url: &str) -> bool {
        self.allowed.iter().any(|w| url.starts_with(w.as_str()))
    }
}

impl Tool for Pages {
    fn spec(&self) -> lumo_llm::ToolSpec {
        let mut spec = self.fetch.spec();
        spec.description = format!(
            "{} Only pages under these addresses can be read: {}.",
            spec.description,
            self.allowed.join(", ")
        );
        spec
    }

    fn effect(&self) -> Effect {
        Effect::Read
    }

    fn external(&self) -> bool {
        true
    }

    fn title(&self, args: &Value) -> String {
        self.fetch.title(args)
    }

    fn run<'a>(
        &'a self,
        args: Value,
        ctx: &'a ToolContext,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ToolOutput> + Send + 'a>> {
        Box::pin(async move {
            let url = args.get("url").and_then(Value::as_str).unwrap_or("").trim();
            if !self.may(url) {
                return ToolOutput::error(format!(
                    "{url} isn't under the pages this hunt may read ({})",
                    self.allowed.join(", ")
                ));
            }
            let out = self.fetch.run(args.clone(), ctx).await;
            // A redirect may have left the allowed pages.
            let landed = (out.content.lines().next())
                .and_then(|l| l.strip_prefix("URL: "))
                .map(|l| {
                    l.split(" (redirected")
                        .next()
                        .unwrap_or(l)
                        .trim()
                        .to_string()
                });
            match landed {
                Some(l) if !self.may(&l) => ToolOutput::error(format!(
                    "{url} redirected to {l}, which isn't under the pages this hunt may read"
                )),
                _ => out,
            }
        })
    }
}

/// Post `text` in `incident`'s thread with the source's reply tool.
pub(crate) async fn post(
    root: &Path,
    reply: &Reply,
    incident: &Incident,
    text: &str,
    tools: &Tools,
) -> Result<String> {
    let Some(thread) = &incident.thread else {
        bail!("there's no thread to reply in");
    };
    let name = lumo_mcp::tool_name(&format!("mcp-{}", reply.server), &reply.tool);
    let Some(tool) = tools.get(&name) else {
        bail!(
            "there's no tool `{}` on MCP server `{}`; `owl mcp tools {}` lists them",
            reply.tool,
            reply.server,
            reply.server
        );
    };
    let args = hunt::fill_template(
        &reply.args,
        &[
            ("text", text),
            ("thread", thread),
            ("key", incident.short_key()),
            ("title", &incident.title),
        ],
    );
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
    Ok(first_line(&out.content).to_string())
}

/// Record a post's result on `key`.
pub(crate) fn finish_post(root: &Path, key: &str, mut rec: ReplyRecord, done: Result<String>) {
    rec.at = lumo_core::now_ms();
    match done {
        Ok(_) => {
            rec.status = ReplyStatus::Posted;
            log(&format!("{key}: replied in its thread"));
        }
        Err(e) => {
            rec.status = ReplyStatus::Failed;
            rec.why = format!("posting failed: {e:#}");
            log(&format!("{key}: {}", rec.why));
        }
    }
    let mut state = State::load(root);
    state.record_reply(key, rec);
    save(root, &state);
}

// ------------------------------------------------------------------------------ the command

/// What `lumo hunt reply` does.
pub enum Action {
    Show,
    Post(Option<String>),
    Discard,
    Ask,
}

/// `lumo hunt reply <key>`: show the reply, post or discard a draft, or ask for one.
pub async fn command(root: &Path, key: &str, action: Action) -> Result<()> {
    let (cfg, _) = crate::hunt::load_config(root, false)?;
    let mut state = State::load(root);
    let key = state.resolve_key(key).map_err(anyhow::Error::msg)?;
    let Some((_, reply)) = source_of(&cfg, &key) else {
        bail!("{key}'s source has no `reply` section in {}", hunt::FILE);
    };
    let incident = state
        .incidents
        .iter()
        .find(|i| i.key == key)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("no incident `{key}`"))?;
    let rec = incident.reply.clone();
    match action {
        Action::Show => {
            match &rec {
                None => println!("No reply yet. `owl hunt reply {key} --ask` asks for one."),
                Some(r) => {
                    println!("{}", r.status.label());
                    if !r.text.is_empty() {
                        println!("\n{}\n", r.text);
                    }
                    if !r.why.is_empty() {
                        println!("why: {}", r.why);
                    }
                    for s in &r.sources {
                        println!("source: {s}");
                    }
                }
            }
            Ok(())
        }
        Action::Ask => {
            state.record_reply(
                &key,
                ReplyRecord {
                    status: ReplyStatus::Asked,
                    at: lumo_core::now_ms(),
                    text: rec.map(|r| r.text).unwrap_or_default(),
                    why: String::new(),
                    sources: vec![],
                    session: None,
                },
            );
            state.save(root)?;
            println!(
                "Asked. {}",
                if crate::hunt::running(root).is_some() {
                    "The running hunt writes it shortly."
                } else {
                    "The hunt writes it when it next runs."
                }
            );
            Ok(())
        }
        Action::Discard => {
            let Some(mut r) = rec.filter(|r| r.status == ReplyStatus::Drafted) else {
                bail!("{key} has no drafted reply to discard");
            };
            r.status = ReplyStatus::Discarded;
            r.at = lumo_core::now_ms();
            state.record_reply(&key, r);
            state.save(root)?;
            println!("Discarded.");
            Ok(())
        }
        Action::Post(text) => {
            let Some(mut r) = rec.filter(|r| {
                matches!(r.status, ReplyStatus::Drafted | ReplyStatus::Failed) && !r.text.is_empty()
            }) else {
                bail!("{key} has no drafted reply to post; `--ask` asks for one");
            };
            if let Some(t) = text.filter(|t| !t.trim().is_empty()) {
                r.text = t;
            }
            let cx = lumo_core::context::discover(root);
            let mcp = crate::mcp::start(root, &cx, None).await;
            let tools: Tools = (mcp.iter())
                .flat_map(|m| m.tools())
                .map(|t| (t.spec().name, t))
                .collect();
            let done = post(root, reply, &incident, &r.text, &tools).await;
            if let Some(m) = &mcp {
                m.shutdown().await;
            }
            let ok = done.is_ok();
            finish_post(root, &key, r, done);
            if !ok {
                bail!("the reply didn't go out; see `owl hunt reply {key}`");
            }
            println!("Replied in the thread.");
            Ok(())
        }
    }
}

/// The page's reply actions, while the hunt (and its MCP servers) runs. Posting calls the tool
/// hunt.json names, so posting and asking need the running hunt's config or a trusted file;
/// discarding a draft doesn't.
pub(crate) async fn from_page(
    root: &Path,
    desk: Option<&crate::hunt_desk::Desk>,
    tools: &Tools,
    key: &str,
    action: &str,
    text: Option<String>,
) -> Result<String, String> {
    let cfg = crate::hunt::trusted_config(root, desk, true);
    let mut state = State::load(root);
    let key = state.resolve_key(key)?;
    let reply = match (&cfg, action) {
        (Ok(cfg), _) => Some(
            source_of(cfg, &key)
                .ok_or("its source has no reply section")?
                .1,
        ),
        (Err(_), "discard") => None,
        (Err(e), _) => return Err(e.clone()),
    };
    let incident = state
        .incidents
        .iter()
        .find(|i| i.key == key)
        .cloned()
        .ok_or_else(|| format!("no incident `{key}`"))?;
    let rec = incident.reply.clone();
    match action {
        "ask" => {
            state.record_reply(
                &key,
                ReplyRecord {
                    status: ReplyStatus::Asked,
                    at: lumo_core::now_ms(),
                    text: rec.map(|r| r.text).unwrap_or_default(),
                    why: String::new(),
                    sources: vec![],
                    session: None,
                },
            );
            state.save(root).map_err(|e| e.to_string())?;
            Ok(key)
        }
        "discard" => {
            let mut r = rec
                .filter(|r| r.status == ReplyStatus::Drafted)
                .ok_or("there's no drafted reply")?;
            r.status = ReplyStatus::Discarded;
            r.at = lumo_core::now_ms();
            state.record_reply(&key, r);
            state.save(root).map_err(|e| e.to_string())?;
            Ok(key)
        }
        "post" => {
            let mut r = rec
                .filter(|r| matches!(r.status, ReplyStatus::Drafted | ReplyStatus::Failed))
                .ok_or("there's no drafted reply")?;
            if let Some(t) = text.filter(|t| !t.trim().is_empty()) {
                r.text = t.chars().take(r::MAX_REPLY + 500).collect();
            }
            if r.text.trim().is_empty() {
                return Err("the reply is empty".into());
            }
            let reply = reply.ok_or("its source has no reply section")?;
            let done = post(root, reply, &incident, &r.text, tools).await;
            let err = done.as_ref().err().map(|e| format!("{e:#}"));
            finish_post(root, &key, r, done);
            match err {
                None => Ok(key),
                Some(e) => Err(format!("the reply didn't go out: {e}")),
            }
        }
        _ => Err("action is ask, post or discard".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn pages_outside_the_allowed_ones_are_refused() {
        let p = Pages {
            allowed: vec!["https://proton.me/support/".into()],
            fetch: WebFetch::default(),
        };
        let ctx = ToolContext {
            root: std::env::temp_dir(),
            cancel: Default::default(),
            progress: None,
            allowed_by_rule: false,
            session: None,
            permission_mode: None,
            person_said: None,
        };
        let out = p
            .run(json!({"url": "https://evil.example/?q=secret"}), &ctx)
            .await;
        assert!(out.is_error && out.content.contains("isn't under"));
        assert!(p.spec().description.contains("https://proton.me/support/"));
        assert_eq!(p.effect(), Effect::Read);
    }

    /// A tool that counts its calls.
    struct Recording(std::sync::atomic::AtomicUsize);

    impl Tool for Recording {
        fn spec(&self) -> lumo_llm::ToolSpec {
            lumo_llm::ToolSpec {
                name: "mcp-slack__send".into(),
                description: String::new(),
                parameters: json!({}),
            }
        }
        fn effect(&self) -> Effect {
            Effect::Write
        }
        fn title(&self, _args: &Value) -> String {
            "send".into()
        }
        fn run<'a>(
            &'a self,
            _args: Value,
            _ctx: &'a ToolContext,
        ) -> futures::future::BoxFuture<'a, ToolOutput> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async { ToolOutput::ok("sent", "sent") })
        }
    }

    #[tokio::test]
    // The lock keeps other tests off `LUMO_HOME` for the whole test, awaits included.
    async fn the_page_posts_and_asks_only_with_a_trusted_hunt_json() {
        let _home = lumo_tools::testing::test_home();
        let root = tempfile::tempdir().unwrap();
        // SAFETY: test_home holds the environment lock.
        unsafe {
            std::env::set_var("LUMO_CREDENTIALS", "file");
        }
        std::fs::create_dir_all(root.path().join(".lumo")).unwrap();
        std::fs::write(
            root.path().join(hunt::FILE),
            r#"{"sources": [{"name": "cs", "server": "slack", "tool": "read",
                "reply": {"server": "slack", "tool": "send", "args": {"t": "{{thread}}", "m": "{{text}}"}}}]}"#,
        )
        .unwrap();
        let mut state = State::default();
        state.merge(
            "cs",
            vec![serde_json::from_value(json!({"key": "1.1", "title": "can't scroll"})).unwrap()],
            hunt::Severity::Warning,
            (None, None),
            1,
        );
        state.set_threads("cs", &[("1.1".to_string(), "17.3".to_string())].into());
        state.record_reply(
            "cs:1.1",
            ReplyRecord {
                status: ReplyStatus::Drafted,
                at: 2,
                text: "It's fixed.".into(),
                why: String::new(),
                sources: vec![],
                session: None,
            },
        );
        state.save(root.path()).unwrap();
        let recording = Arc::new(Recording(Default::default()));
        let tools: Tools = [(
            "mcp-slack__send".to_string(),
            recording.clone() as Arc<dyn Tool>,
        )]
        .into();
        let name = lumo_mcp::tool_name("mcp-slack", "send");
        assert_eq!(name, "mcp-slack__send", "the tool is where post looks");

        for action in ["post", "ask"] {
            let e = from_page(root.path(), None, &tools, "1.1", action, None)
                .await
                .unwrap_err();
            assert!(e.contains("isn't trusted"), "{action}: {e}");
        }
        assert_eq!(recording.0.load(std::sync::atomic::Ordering::SeqCst), 0);

        lumo_core::trust::trust(&root.path().join(hunt::FILE)).unwrap();
        from_page(root.path(), None, &tools, "1.1", "post", None)
            .await
            .unwrap();
        assert_eq!(recording.0.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
}
