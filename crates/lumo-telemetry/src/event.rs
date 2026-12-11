//! The events Lumo Code reports, and the fields every one of them carries.
//!
//! Events are a closed enum on purpose: every field that leaves the machine is written here, so a
//! new one is a visible change in review. Counts, categories and settings only; never prompts,
//! replies, paths, commands or error text.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{Map, Value};

/// How the session was started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Surface {
    /// The interactive terminal UI.
    Tui,
    /// `lumo -p`: one prompt, no UI.
    Headless,
    /// `lumo acp`: driven by an editor.
    Acp,
    /// A subcommand such as `lumo mcp add` or `lumo hunt run`.
    Cli,
}

/// What a run knows about itself, for the events to pick from: every event says which
/// [`Surface`] it came from, and the ones adoption is measured on also describe the [`Setup`].
/// The rest stay small, like the web app's custom events.
#[derive(Debug, Clone, PartialEq)]
pub struct Common {
    pub surface: Surface,
    pub setup: Setup,
}

/// The install and session setup, sent with [`Event::DailyActive`] and
/// [`Event::SessionStarted`] only.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Setup {
    pub version: String,
    pub os: &'static str,
    pub arch: &'static str,
    /// How the binary was installed: `script`, `brew`, `cargo`, `nix` or `source`.
    pub install: &'static str,
    /// `lumo`, a hosted provider's name, `local` or `other`; see [`provider_kind`].
    pub provider_kind: &'static str,
}

impl Common {
    pub fn new(surface: Surface, install: &'static str, provider: &str) -> Self {
        Self {
            surface,
            setup: Setup {
                version: env!("CARGO_PKG_VERSION").into(),
                os: std::env::consts::OS,
                arch: std::env::consts::ARCH,
                install,
                provider_kind: provider_kind(provider),
            },
        }
    }
}

/// A provider id reduced to something safe to report: the hosted providers Lumo Code knows by
/// name, `local` for models on this machine, and `other` for anything configured by hand (whose
/// name could be a company's internal endpoint).
pub fn provider_kind(provider: &str) -> &'static str {
    match provider {
        "lumo" => "lumo",
        "anthropic" => "anthropic",
        "openai" => "openai",
        "openrouter" => "openrouter",
        "ollama" | "lmstudio" => "local",
        "mock" => "mock",
        _ => "other",
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// Once a day per install, at the first launch that day. Gives daily actives even when
    /// sessions don't end cleanly. Sent at every launch; the sender drops repeats.
    DailyActive,
    SessionStarted(SessionStarted),
    /// An MCP server was saved, from `/mcp` or `lumo mcp add`.
    ConnectorAdded(ConnectorAdded),
    /// An MCP server was removed, from `/mcp` or `lumo mcp remove`.
    ConnectorRemoved(ConnectorRemoved),
    /// The conversation was compacted to fit the model's context.
    Compacted(Compacted),
    /// `lumo hunt run` (or `start`, which runs it in the background) began polling. Only that
    /// it did: nothing about what the hunt watches, which would say what it's used for.
    HuntStarted,
    /// A session ended: what happened in it, as counts.
    SessionEnded(SessionEnded),
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionStarted {
    pub resumed: bool,
    pub forked: bool,
    /// `ask`, `auto-edit`, `plan` or `yolo`.
    pub mode: String,
    /// Only for Lumo's own models; `None` for other providers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub harness: String,
    pub encrypted: bool,
    pub privacy_guard: bool,
    pub privacy_ml: bool,
    /// This launch went through onboarding.
    pub first_run: bool,
}

/// A session, from start to end, as counts. Only this run of it: a resumed session's earlier
/// runs aren't counted again.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SessionEnded {
    /// From start to end, idle time included.
    pub duration_s: u64,
    /// Time spent in turns, from the prompt to the agent being idle again.
    pub active_s: u64,
    /// Prompts the user sent; messages joining a running turn don't count.
    pub turns: u32,
    /// Tool calls that got a result, an error included. Refused ones are in `denied`.
    pub tool_calls: u32,
    /// Different tools among them (every MCP tool counts apart, though they're reported as one).
    pub distinct_tools: u32,
    /// Calls per tool, by [`tool_label`]: never a name the user or a server chose.
    pub tools: BTreeMap<&'static str, u32>,
    /// Tool calls whose result was an error.
    pub tool_errors: u32,
    /// Tool calls the user (or the run's settings) refused.
    pub denied: u32,
    /// Errors by category (`model_network`, `storage`…), only those that happened.
    pub errors: BTreeMap<String, u32>,
    /// Turns that ended with an error.
    pub failed_turns: u32,
    /// Running turns the user stopped.
    pub interrupts: u32,
    /// Times the conversation was compacted, whatever started it.
    pub compactions: u32,
    /// How it ended. In the UI: `quit`, `ctrl_c`, `hangup` (the terminal was closed), `stopped`
    /// (the engine or the input ended on their own) or `error`. With `-p`: `ok` or `failed`.
    /// Over ACP: `closed` (by the editor), `reloaded` (opened again), `disconnected` (the
    /// editor went away with the session open) or `failed` (it stopped as it started).
    pub exit: &'static str,
}

/// Lumo Code's own tools, whose names are fixed in the code and so safe to report as they are.
/// A test in lumo-cli checks every built-in tool is here.
pub const BUILTIN_TOOLS: [&str; 22] = [
    "agent__explore",
    "bash__output",
    "bash__task_output",
    "bash__task_stop",
    "config__set",
    "bash__run",
    "filesystem__fs_edit",
    "filesystem__fs_read",
    "filesystem__fs_search",
    "filesystem__fs_write",
    "filesystem__notebook_edit",
    "fix__ask",
    "fix__decline",
    "fix__propose",
    "gitlab__merge_requests",
    "memory__remember",
    "peers__list",
    "peers__send",
    "skills__load",
    "user__ask",
    "user__shell",
    "web__fetch",
];

/// A tool's name as reported: a built-in tool's own name, or for anything named by the user, a
/// plugin or a server, its kind alone. `known` is whether the session has a tool by that name
/// (the model can make names up).
pub fn tool_label(name: &str, known: bool) -> &'static str {
    if let Some(builtin) = BUILTIN_TOOLS.iter().find(|b| **b == name) {
        return builtin;
    }
    if name.starts_with("mcp-") || name.starts_with("mcp__") {
        "mcp"
    } else if name.starts_with("hunt__") {
        // Named after the hunt's sources.
        "hunt"
    } else if known {
        // Extensions, also those plugins bring.
        "extension"
    } else {
        "unknown"
    }
}

/// [`ConnectorAdded`]'s counterpart, with the same fields bar `connected`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConnectorRemoved {
    /// `catalog` or `custom`, as for [`ConnectorAdded::kind`]. Never which connector.
    pub kind: &'static str,
    /// `http` or `stdio`.
    pub transport: &'static str,
    /// `user` or `project`.
    pub scope: &'static str,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Compacted {
    /// What started it: `user` (`/compact`), `auto` (the conversation neared the context
    /// window) or `overflow` (the model refused the request as too long, so it was compacted
    /// and sent again).
    pub trigger: &'static str,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConnectorAdded {
    /// `catalog` for one of Lumo Code's catalog connectors, `custom` for one given by URL or
    /// command. Never which connector: that would say what it's used for.
    pub kind: &'static str,
    /// `http` or `stdio`.
    pub transport: &'static str,
    /// `user` (all projects) or `project`.
    pub scope: &'static str,
    /// Connecting to it worked right away (after signing in, if it asked).
    pub connected: bool,
}

impl Event {
    /// The event type as Proton Analytics stores it. Prefixed `lumo-code-`, one per action, like
    /// the web app's `lumo-skill-added`.
    pub fn name(&self) -> &'static str {
        match self {
            Event::DailyActive => "lumo-code-daily-active",
            Event::SessionStarted(_) => "lumo-code-session-started",
            Event::ConnectorAdded(_) => "lumo-code-connector-added",
            Event::ConnectorRemoved(_) => "lumo-code-connector-removed",
            Event::Compacted(_) => "lumo-code-compacted",
            Event::HuntStarted => "lumo-code-hunt-started",
            Event::SessionEnded(_) => "lumo-code-session-ended",
        }
    }

    /// Whether this event is one adoption is measured on, and so describes the [`Setup`]. A
    /// match rather than a default, so each new event decides.
    fn carries_setup(&self) -> bool {
        match self {
            Event::DailyActive | Event::SessionStarted(_) => true,
            Event::ConnectorAdded(_)
            | Event::ConnectorRemoved(_)
            | Event::Compacted(_)
            | Event::HuntStarted
            | Event::SessionEnded(_) => false,
        }
    }

    /// This event's `properties.data`: the surface, the setup for the events adoption is
    /// measured on, then the event's own fields.
    pub fn data(&self, common: &Common) -> Map<String, Value> {
        let mut data = Map::new();
        data.insert("surface".into(), to_value(&common.surface));
        let own = match self {
            Event::DailyActive | Event::HuntStarted => Map::new(),
            Event::SessionStarted(s) => to_map(s),
            Event::ConnectorAdded(c) => to_map(c),
            Event::ConnectorRemoved(c) => to_map(c),
            Event::Compacted(c) => to_map(c),
            Event::SessionEnded(e) => to_map(e),
        };
        if self.carries_setup() {
            data.extend(to_map(&common.setup));
        }
        data.extend(own);
        data
    }
}

fn to_value(value: &impl Serialize) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

fn to_map(value: &impl Serialize) -> Map<String, Value> {
    match to_value(value) {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn common() -> Common {
        Common {
            surface: Surface::Tui,
            setup: Setup {
                version: "1.2.3".into(),
                os: "macos",
                arch: "aarch64",
                install: "brew",
                provider_kind: "lumo",
            },
        }
    }

    #[test]
    fn session_started_carries_the_setup_and_its_own_fields() {
        let event = Event::SessionStarted(SessionStarted {
            resumed: true,
            forked: false,
            mode: "plan".into(),
            model: None,
            harness: "lumo".into(),
            encrypted: true,
            privacy_guard: false,
            privacy_ml: false,
            first_run: false,
        });
        assert_eq!(event.name(), "lumo-code-session-started");
        assert_eq!(
            Value::Object(event.data(&common())),
            json!({
                "version": "1.2.3", "os": "macos", "arch": "aarch64",
                "surface": "tui", "install": "brew", "provider_kind": "lumo",
                "resumed": true, "forked": false, "mode": "plan", "harness": "lumo",
                "encrypted": true, "privacy_guard": false, "privacy_ml": false, "first_run": false
            })
        );
    }

    #[test]
    fn small_events_carry_only_the_surface_and_their_own_fields() {
        let event = Event::ConnectorAdded(ConnectorAdded {
            kind: "custom",
            transport: "http",
            scope: "user",
            connected: true,
        });
        assert_eq!(event.name(), "lumo-code-connector-added");
        assert_eq!(
            Value::Object(event.data(&common())),
            json!({
                "surface": "tui", "kind": "custom", "transport": "http", "scope": "user",
                "connected": true
            })
        );
        let event = Event::ConnectorRemoved(ConnectorRemoved {
            kind: "catalog",
            transport: "stdio",
            scope: "project",
        });
        assert_eq!(event.name(), "lumo-code-connector-removed");
        assert_eq!(
            Value::Object(event.data(&common())),
            json!({ "surface": "tui", "kind": "catalog", "transport": "stdio", "scope": "project" })
        );
        let event = Event::Compacted(Compacted { trigger: "auto" });
        assert_eq!(event.name(), "lumo-code-compacted");
        assert_eq!(
            Value::Object(event.data(&common())),
            json!({ "surface": "tui", "trigger": "auto" })
        );
        let event = Event::HuntStarted;
        assert_eq!(event.name(), "lumo-code-hunt-started");
        assert_eq!(
            Value::Object(event.data(&common())),
            json!({ "surface": "tui" })
        );
    }

    #[test]
    fn session_ended_carries_counts_only() {
        let event = Event::SessionEnded(SessionEnded {
            duration_s: 600,
            active_s: 120,
            turns: 3,
            tool_calls: 4,
            distinct_tools: 3,
            tools: BTreeMap::from([("bash__run", 2), ("mcp", 2)]),
            tool_errors: 1,
            denied: 0,
            errors: BTreeMap::from([("model_network".into(), 1)]),
            failed_turns: 1,
            interrupts: 0,
            compactions: 1,
            exit: "quit",
        });
        assert_eq!(event.name(), "lumo-code-session-ended");
        assert_eq!(
            Value::Object(event.data(&common())),
            json!({
                "surface": "tui", "duration_s": 600, "active_s": 120, "turns": 3,
                "tool_calls": 4, "distinct_tools": 3, "tools": { "bash__run": 2, "mcp": 2 },
                "tool_errors": 1, "denied": 0, "errors": { "model_network": 1 },
                "failed_turns": 1, "interrupts": 0, "compactions": 1, "exit": "quit"
            })
        );
    }

    #[test]
    fn only_built_in_tools_are_named() {
        assert_eq!(tool_label("bash__run", true), "bash__run");
        assert_eq!(tool_label("mcp-github__list_issues", true), "mcp");
        assert_eq!(tool_label("mcp__enable", true), "mcp");
        assert_eq!(tool_label("hunt__my_secret_feed", true), "hunt");
        assert_eq!(tool_label("acme__deploy", true), "extension");
        assert_eq!(tool_label("acme__deploy", false), "unknown");
    }

    #[test]
    fn hand_configured_providers_are_not_named() {
        assert_eq!(provider_kind("lmstudio"), "local");
        assert_eq!(provider_kind("acme-internal-gateway"), "other");
    }
}
