//! A session's tools, hooks and rules, built from the settings at the start and again for
//! `/reload`.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use lumo_core::context::Context;
use lumo_core::harness::Harness;
use lumo_core::{Reloaded, Reloader};
use lumo_llm::Provider;
use lumo_mcp::Mcp;
use lumo_tools::Registry;

/// The percentage of the context window MCP tools may take before servers are loaded only
/// when the model asks for them.
const MCP_SHARE: usize = 10;

pub struct Setup {
    pub root: PathBuf,
    pub user_id: Option<String>,
    pub harness: Harness,
    pub provider: Arc<dyn Provider>,
    pub model: String,
    /// The model for the `agent__explore` subagent, when not the session's (Owl addition).
    pub subagent_model: Option<String>,
    /// The model that reviews actions in auto mode, when not the session's (Owl addition).
    pub auto_model: Option<String>,
    pub reasoning: bool,
    /// Whether someone is there to answer the model's questions (`user__ask`).
    pub ask: bool,
    /// Whether this is the interactive session, which other sessions can message
    /// (`peers__list`, `peers__send`). A `lumo -p` run inside one inherits its socket, but
    /// isn't it.
    pub peers: bool,
    /// MCP servers the front end brings along (an ACP client's), after the configured ones; a
    /// configured server of the same name wins.
    pub extra_mcp: Vec<lumo_mcp::Server>,
    /// `--system-prompt`: a prompt template used in place of the harness's (Owl addition).
    pub prompt_replace: Option<String>,
    /// `--append-system-prompt`: text added after the system prompt (Owl addition).
    pub prompt_append: Option<String>,
    /// `--allowedTools`: allow rules for this run, in Owl's own form (Owl addition).
    pub allow: Vec<String>,
    /// `--disallowedTools`: deny rules for this run (Owl addition).
    pub deny: Vec<String>,
    servers: tokio::sync::Mutex<Option<Mcp>>,
    /// Whether the next reload brings in the servers the session started without, whose
    /// other warnings were shown as it started.
    connecting: AtomicBool,
}

pub struct Built {
    pub context: Context,
    pub registry: Registry,
    /// MCP problems, for the user.
    pub notices: Vec<String>,
    /// How many MCP servers [`Setup::build_without_servers`] left out.
    pub waiting: usize,
}

impl Setup {
    pub fn new(
        root: PathBuf,
        user_id: Option<String>,
        harness: Harness,
        provider: Arc<dyn Provider>,
        model: String,
        reasoning: bool,
    ) -> Self {
        Self {
            root,
            user_id,
            harness,
            provider,
            model,
            subagent_model: None,
            auto_model: None,
            reasoning,
            ask: false,
            peers: false,
            extra_mcp: vec![],
            prompt_replace: None,
            prompt_append: None,
            allow: vec![],
            deny: vec![],
            servers: Default::default(),
            connecting: AtomicBool::new(false),
        }
    }

    /// Read the settings and start their MCP servers, stopping the ones started before.
    pub async fn build(&self) -> Result<Built, String> {
        self.build_with(true).await
    }

    /// Read the settings without waiting for MCP servers, which can take seconds to connect:
    /// the interactive session starts with this, then [`Setup::connect_next`] and a quiet reload
    /// bring the servers in.
    pub async fn build_without_servers(&self) -> Result<Built, String> {
        self.build_with(false).await
    }

    /// Make the next reload the one that connects the servers.
    pub fn connect_next(&self) {
        self.connecting.store(true, Ordering::Relaxed);
    }

    async fn build_with(&self, connect: bool) -> Result<Built, String> {
        let mut context = lumo_core::context::discover(&self.root);
        context.permissions.allow.extend(self.allow.clone());
        context.permissions.deny.extend(self.deny.clone());
        if self.auto_model.is_some() {
            context.permissions.auto_model = self.auto_model.clone();
        }
        for s in &self.extra_mcp {
            if !context.mcp.iter().any(|m| m.name == s.name) {
                context.mcp.push(s.clone());
            }
        }
        let mut waiting = 0;
        let mut running = self.servers.lock().await;
        if connect {
            if let Some(old) = running.take() {
                old.shutdown().await;
            }
            *running = crate::mcp::start(&self.root, &context, self.user_id.as_deref()).await;
        } else {
            waiting = crate::mcp::servers(&context, self.user_id.as_deref())
                .0
                .len();
        }
        let mut base = lumo_core::context::registry(&context);
        let mut notices = vec![];
        let mut unavailable = vec![];
        if let Some(m) = &*running {
            let budget = lumo_core::compaction::window(None) as usize * MCP_SHARE / 100;
            context.mcp_instructions = m.register(&mut base, budget);
            notices = (m.warnings.iter())
                .map(|w| format!("MCP: {w} (`lumo mcp` for details)"))
                .collect();
            unavailable.extend(
                (m.unavailable().into_iter())
                    .map(|(s, p)| (s.name.clone(), lumo_mcp::Unavailable::Problem(p))),
            );
        }
        drop(running);
        // Servers the user has but the model can't use, so it can say why instead of that it
        // has no such tool.
        unavailable.extend(
            (crate::mcp::desktop_waiting(&context, self.user_id.as_deref()).into_iter())
                .map(|s| (s.name, lumo_mcp::Unavailable::AwaitingApproval)),
        );
        unavailable.extend(
            (context.mcp_disabled.iter()).map(|n| (n.clone(), lumo_mcp::Unavailable::Disabled)),
        );
        if let Some(u) = lumo_mcp::unavailable_section(&unavailable) {
            context.mcp_instructions = Some(match context.mcp_instructions.take() {
                Some(i) => format!("{i}\n\n{u}"),
                None => u,
            });
        }
        let mut registry = self.harness.registry(base)?;
        let explore = lumo_core::subagent::Explore::new(
            &self.root,
            self.provider.clone(),
            self.subagent_model.as_deref().unwrap_or(&self.model),
            &registry,
            &self.harness.name,
            &context,
            self.reasoning,
        );
        registry.register(Arc::new(explore));
        // Owl: agents defined in files (`.owl/agents`, `~/.lumo/agents`, `.claude/agents`).
        let agent_tools = lumo_core::agents::Run::new(
            &self.root,
            self.provider.clone(),
            self.subagent_model.as_deref().unwrap_or(&self.model),
            &registry,
            &self.harness.name,
            &context,
            self.reasoning,
        );
        if !agent_tools.agents().list.is_empty() {
            registry.register(Arc::new(agent_tools));
        }
        // After the subagent took its tools: only the session itself talks to other sessions.
        if self.peers
            && lumo_core::peers::available()
            && let Some(place) = lumo_core::peers::Place::from_env()
        {
            registry.register(Arc::new(lumo_core::peers::ListPeers(place.clone())));
            registry.register(Arc::new(lumo_core::peers::SendToPeer(place)));
        }
        registry.register(Arc::new(crate::doctools::Setup {
            home: lumo_core::lumo_home(),
        }));
        if self.ask {
            registry.register(Arc::new(lumo_core::ask::AskUser));
            registry.register(Arc::new(lumo_core::ask::ExitPlan));
        }
        Ok(Built {
            context,
            registry,
            notices,
            waiting,
        })
    }

    pub fn system_prompt(&self, built: &Built) -> String {
        let names = built.registry.names();
        let mut p = match &self.prompt_replace {
            Some(template) => lumo_core::render(template, &self.root, &names, &built.context),
            None => self
                .harness
                .system_prompt(&self.root, &names, &built.context),
        };
        if let Some(extra) = &self.prompt_append {
            p.push_str("\n\n");
            p.push_str(extra);
        }
        p
    }

    pub async fn shutdown(&self) {
        if let Some(m) = self.servers.lock().await.take() {
            m.shutdown().await;
        }
    }

    pub fn reloader(self: &Arc<Self>) -> Reloader {
        let me = self.clone();
        Arc::new(move || {
            let me = me.clone();
            Box::pin(async move {
                let built = me.build().await?;
                let mut notices = if me.connecting.swap(false, Ordering::Relaxed) {
                    vec![]
                } else {
                    built.context.warnings.clone()
                };
                notices.extend(built.notices.iter().cloned());
                Ok(Reloaded {
                    system_prompt: me.system_prompt(&built),
                    hooks: built.context.hooks,
                    permissions: built.context.permissions,
                    registry: built.registry,
                    notices,
                })
            })
        })
    }
}
