//! How Lumo Code reaches a model, chosen on the first run or with `lumo setup`: sign in to Proton
//! for Lumo, which needs a plan that includes the Lumo API, or bring your own API key for another
//! provider, with no Proton account. Full screen with the cat, or as plain lines with `--inline`.

use std::io::{IsTerminal, Write};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use lumo_auth::plan::API_PLAN_NAMES;
use lumo_auth::store;
use lumo_tui::welcome::{Choice, Welcome};

use crate::{Cli, account, preferences};

pub const OWN_KEY_HINT: &str = "Or use your own key from Claude, OpenAI or OpenRouter, or a model \
                                on this computer: run `owl setup`.";

/// The provider name that stands for "no model chosen yet": setup carries on with its other
/// questions, and Owl starts without a model until `/login` or `/setup` picks one.
pub const NO_MODEL: &str = "none";

fn no_model() -> Picked {
    Picked {
        provider: NO_MODEL.into(),
        model: None,
    }
}

/// `options` with a last one, Skip, which does nothing and carries on. `None` when it is picked.
fn choose_or_skip(
    ui: &mut impl Ui,
    title: &str,
    text: &str,
    options: &[(&str, &str)],
    default: usize,
    skip: &str,
) -> Result<Option<usize>> {
    let mut all = options.to_vec();
    all.push(("Skip", skip));
    let at = ui.choose(title, text, &all, default)?;
    Ok((at < options.len()).then_some(at))
}

/// A provider setup offers besides Lumo.
struct Offer {
    name: &'static str,
    label: &'static str,
    /// Under the label in the menu.
    detail: &'static str,
    /// Where to make a key; `None` for a model on this machine, which needs none.
    keys_at: Option<&'static str>,
    /// Suggested when the provider's models can't be listed.
    model: &'static str,
}

const OFFERS: &[Offer] = &[
    Offer {
        name: "anthropic",
        label: "Claude (Anthropic)",
        detail: "Claude models. You paste in a key from Anthropic.",
        keys_at: Some("https://console.anthropic.com/settings/keys"),
        model: "claude-sonnet-4-5",
    },
    Offer {
        name: "openai",
        label: "OpenAI",
        detail: "GPT models. You paste in a key from OpenAI.",
        keys_at: Some("https://platform.openai.com/api-keys"),
        model: "gpt-5",
    },
    Offer {
        name: "openrouter",
        label: "OpenRouter",
        detail: "Models from many companies, with one key from OpenRouter.",
        keys_at: Some("https://openrouter.ai/settings/keys"),
        model: "anthropic/claude-sonnet-4.5",
    },
    Offer {
        name: "ollama",
        label: "Ollama",
        detail: "A model that runs on this computer. No key, and nothing leaves your computer.",
        keys_at: None,
        model: "qwen3",
    },
    Offer {
        name: "lmstudio",
        label: "LM Studio",
        detail: "A model that runs on this computer. No key, and nothing leaves your computer.",
        keys_at: None,
        model: "",
    },
];

/// Longest model list offered as a menu; longer ones (OpenAI's, OpenRouter's) are typed by name.
const LISTED: usize = 20;

/// What setup chose. With no model, the provider's default is used.
#[derive(Debug, PartialEq, Eq)]
pub struct Picked {
    pub provider: String,
    pub model: Option<String>,
}

/// Whether this run could ask: in a terminal, not one-shot, and about to use Lumo with no API key.
pub fn can_offer(cli: &Cli) -> bool {
    crate::uses_lumo(cli) && cli.print.is_none() && !crate::needs_no_account(cli) && terminal()
}

/// Whether to start this run with the choice: it could ask, and nobody is signed in.
pub async fn first_run(cli: &Cli) -> bool {
    can_offer(cli) && !onboarded() && account::signed_in().await.is_none()
}

/// The key `lumo setup` saved for `provider`.
pub fn saved_key(provider: &str) -> Option<String> {
    store::secret_get(&lumo_core::lumo_home(), &secret_name(provider))
        .ok()
        .flatten()
        .filter(|k| !k.is_empty())
}

fn secret_name(provider: &str) -> String {
    format!("provider:{provider}:api_key")
}

fn terminal() -> bool {
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

/// Ask how to reach a model, set it up, and make it the default: full screen, or as plain lines.
/// `notice` says why it's asking, e.g. that the plan doesn't include the Lumo API.
pub async fn choose(home: &Path, full_screen: bool, notice: Option<&str>) -> Result<Picked> {
    if !terminal() {
        bail!(
            "Setup asks questions, so it needs a terminal. Without one, run `owl login` to sign \
             in with Proton, or pass --provider and set that company's key variable (see `owl \
             providers`)."
        );
    }
    let picked = if full_screen {
        let mut ui = Screen(Welcome::new());
        if let Some(n) = notice {
            ui.notice(n);
        }
        let picked = setup(home, &mut ui).await;
        if let Ok(p) = &picked {
            extras(home, &mut ui, p).await?;
        }
        drop(ui);
        if let Ok(p) = &picked {
            eprintln!("{}", done_message(p));
        }
        picked?
    } else {
        if let Some(n) = notice {
            eprintln!("{}\n", fill(n));
        }
        let picked = setup(home, &mut Lines).await?;
        extras(home, &mut Lines, &picked).await?;
        eprintln!("\n{}\n", fill(&done_message(&picked)));
        picked
    };
    // Whatever was chosen, even Skip: this introduction is shown once.
    mark_onboarded(home);
    Ok(picked)
}

/// Whether the introduction has been shown (`"onboarded"` in `config.json`).
pub fn onboarded() -> bool {
    std::fs::read(lumo_core::lumo_home().join("config.json"))
        .ok()
        .and_then(|raw| serde_json::from_slice::<serde_json::Value>(&raw).ok())
        .and_then(|c| c.get("onboarded")?.as_bool())
        .unwrap_or(false)
}

fn mark_onboarded(home: &Path) {
    let _ = lumo_tools::config::edit(home, |c| {
        c.insert("onboarded".into(), true.into());
    });
}

/// The rest of setting up, after a provider is chosen: which models the helpers use, and bringing
/// the setup of another coding agent along. Each can be changed later in `/config` and `/import`.
async fn extras(home: &Path, ui: &mut impl Ui, picked: &Picked) -> Result<()> {
    privacy_step(ui, picked).await?;
    helper_models(home, ui, picked)?;
    safety(home, ui)?;
    earlier_sessions(home, ui)?;
    import_setup(home, ui)
}

/// Privacy mode, for a provider whose requests are not encrypted to Lumo (an own key, or no model
/// yet), and, when it is on, the names-and-places model. Each can be changed later with
/// `/privacy` and `/privacy download-model`.
async fn privacy_step(ui: &mut impl Ui, picked: &Picked) -> Result<()> {
    if picked.provider == "lumo" {
        return Ok(());
    }
    let who = OFFERS.iter().find(|o| o.name == picked.provider);
    let options = [
        (
            "Yes, hide personal details (recommended)",
            "Emails, phone numbers, card numbers and keys are hidden before anything leaves this computer. /privacy off turns it off.",
        ),
        (
            "No, send everything as written",
            "/privacy on turns it on again.",
        ),
    ];
    let title = "Hide personal details before sending?";
    let skip = "Decide later. It stays on until you turn it off.";
    let answer = choose_or_skip(
        ui,
        title,
        &privacy_note(who.map(|o| o.label)),
        &options,
        0,
        skip,
    )?;
    let on = match answer {
        Some(at) => {
            crate::privacy::remember(at == 0);
            at == 0
        }
        None => false,
    };
    let root = std::env::current_dir().unwrap_or_default();
    if on && let Some(mb) = crate::privacy::model_to_offer(&root) {
        offer_names_model(ui, mb).await?;
    }
    Ok(())
}

/// How much Owl may do without asking, and whether commands it starts run in the sandbox.
fn safety(home: &Path, ui: &mut impl Ui) -> Result<()> {
    let options = [
        (
            "Ask first (recommended)",
            "Owl asks before it changes a file or runs a command. Looking at files is always free.",
        ),
        (
            "Edit files freely, ask before commands",
            "Faster for everyday work. Owl still asks before it runs any command.",
        ),
        (
            "Auto (a second AI checks each command)",
            "Owl edits files freely. Before each command runs, a second AI looks at it. Owl asks \
             you only when that check is unsure.",
        ),
        (
            "Look only",
            "Owl can read and plan, but changes nothing until you switch.",
        ),
    ];
    let text =
        "This decides when Owl asks you first. Change it any time with shift+tab, or in /config.";
    let skip = "Keep the usual choice (Owl asks first).";
    if let Some(at) = choose_or_skip(ui, "How careful should Owl be?", text, &options, 0, skip)? {
        let mode = ["ask", "auto-edit", "auto", "plan"][at];
        lumo_tools::config::edit(home, |c| {
            if mode == "ask" {
                c.remove("mode");
            } else {
                c.insert("mode".into(), mode.into());
            }
        })
        .map_err(anyhow::Error::msg)?;
    }
    if let Ok(how) = lumo_tools::sandbox::available() {
        let options = [
            (
                "Skip",
                "Commands can touch anything you can. Owl's questions are the only guard.",
            ),
            (
                "Turn it on, internet allowed",
                "Commands can only change files inside your project, but can download and install things.",
            ),
            (
                "Turn it on, no internet (safest)",
                "Commands can only change files inside your project and can't use the internet, so nothing can be downloaded or sent out by a command. Owl's own web search still works.",
            ),
        ];
        let text = format!(
            "A sandbox is a fence around the commands Owl runs, so a mistake can't reach the rest \
             of your computer. This computer supports one ({how}). Change it any time with /sandbox, \
             or in /config."
        );
        let at = ui.choose("Run commands in a sandbox?", &text, &options, 0)?;
        if at > 0 {
            lumo_tools::sandbox::set(
                Some(true),
                Some(if at == 1 {
                    lumo_tools::sandbox::Network::On
                } else {
                    lumo_tools::sandbox::Network::Off
                }),
            )
            .map_err(anyhow::Error::msg)?;
        }
    }
    Ok(())
}

/// Whether the model may search and read your earlier sessions in this project.
fn earlier_sessions(home: &Path, ui: &mut impl Ui) -> Result<()> {
    let options = [
        (
            "Yes (usual)",
            "When it helps, the model can look up what you did and said in earlier sessions of this project, and carry on from it.",
        ),
        (
            "No, only this session",
            "The model can look back only in the session you are in. Your earlier sessions stay saved, and you can still resume them yourself.",
        ),
    ];
    let text = "Owl keeps every session on this computer. Should the model be allowed to search and read the earlier ones? Change it any time in /config.";
    if ui.choose("Let Owl look at your earlier sessions?", text, &options, 0)? == 1 {
        lumo_tools::config::edit(home, |c| {
            c.insert("past_sessions".into(), false.into());
        })
        .map_err(anyhow::Error::msg)?;
    }
    Ok(())
}

/// The model for subagents and for the auto-mode reviewer. With Lumo, its small model does both;
/// with another provider the user may name a cheaper one.
fn helper_models(home: &Path, ui: &mut impl Ui, picked: &Picked) -> Result<()> {
    let set = |model: &str| -> Result<()> {
        lumo_tools::config::edit(home, |c| {
            for key in ["subagent_model", "auto_model"] {
                c.entry(key).or_insert_with(|| model.into());
            }
        })
        .map_err(anyhow::Error::msg)
    };
    if picked.provider == "lumo" {
        return set("lumo-lite");
    }
    let Some(main) = &picked.model else {
        return Ok(());
    };
    let options = [
        (
            "Same as my main model",
            "Simplest. The helpers use up your limit as fast as you do.",
        ),
        (
            "Pick a cheaper model for them",
            "A smaller model is usually good enough for these jobs and saves your limit.",
        ),
    ];
    let text = "Owl can hand side jobs to helpers: extra AI assistants that each take one job, \
                work on their own, and report back. In Auto mode, another one checks each \
                command before it runs. They can use a smaller, cheaper model than the one you \
                talk to.";
    let title = "Which model should the helpers use?";
    let skip = "Leave it as it is. /config changes it later.";
    if choose_or_skip(ui, title, text, &options, 0, skip)? == Some(1) {
        let model = ui.ask(
            "Helper model",
            "Type the name of a model from your provider.",
            "Model",
            false,
            main,
        )?;
        let model = model.trim();
        if !model.is_empty() {
            set(model)?;
        }
    }
    Ok(())
}

/// Offer to copy skills, commands, instructions and MCP servers from Claude Code or Codex, when
/// they are installed and have something Owl does not.
fn import_setup(home: &Path, ui: &mut impl Ui) -> Result<()> {
    use lumo_core::import::{Source, apply, plan};
    let Some(user) = std::env::var_os("HOME").map(std::path::PathBuf::from) else {
        return Ok(());
    };
    for source in [Source::Claude, Source::Codex] {
        let found = plan(source, &user, home);
        let n = found.new_items();
        if n == 0 {
            continue;
        }
        let yes = format!("Yes, copy {n} item{}", if n == 1 { "" } else { "s" });
        let options = [
            (
                yes.as_str(),
                "Copies only. Nothing of yours is changed or removed.",
            ),
            ("Skip", "`/import` does it later."),
        ];
        let title = format!("Bring your {} setup?", source.name());
        let text = format!(
            "{} is installed on this computer. Owl can copy its skills, custom commands, \
             instructions and connected tools, so you don't set them up again.",
            source.name()
        );
        if ui.choose(&title, &text, &options, 0)? == 0 {
            apply(&found, home);
        }
    }
    Ok(())
}

fn done_message(picked: &Picked) -> String {
    if picked.provider == NO_MODEL {
        return "All set. Owl has no model yet: type /login to sign in with Proton, or /setup to use \
                your own key. Everything you chose here can be changed later in /config."
            .into();
    }
    let label = OFFERS
        .iter()
        .find(|o| o.name == picked.provider)
        .map_or("Lumo", |o| o.label);
    match &picked.model {
        Some(model) => format!(
            "Owl will use {model} from {label}. Type /model to change the model, /setup to switch \
             company, and /config for the rest (how careful Owl is, the sandbox, privacy)."
        ),
        None => "Owl will use Lumo. Type /setup to switch company, and /config for the rest (how \
                 careful Owl is, the sandbox, privacy)."
            .into(),
    }
}

/// What setup asks through, so tests can answer.
trait Ui {
    /// One of `options` (label, detail), starting on `default`.
    fn choose(
        &mut self,
        title: &str,
        text: &str,
        options: &[(&str, &str)],
        default: usize,
    ) -> Result<usize>;
    /// A line of text, not shown if `hidden`; with nothing typed, `default`.
    fn ask(
        &mut self,
        title: &str,
        text: &str,
        prompt: &str,
        hidden: bool,
        default: &str,
    ) -> Result<String>;
    /// A problem to show with the next step.
    fn notice(&mut self, text: &str);
    async fn models(&mut self, provider: &str, key: Option<String>) -> Result<Vec<String>>;
    async fn sign_in(&mut self) -> Result<SignedIn>;
    /// Privacy mode's name-finding model.
    async fn download_model(&mut self) -> Result<()>;
}

/// How signing in to Proton went.
enum SignedIn {
    WithApi,
    /// The plan has no Lumo API, and what to tell the user.
    WithoutApi(String),
}

async fn setup(home: &Path, ui: &mut impl Ui) -> Result<Picked> {
    let lumo_detail = format!(
        "Lumo is Proton's AI. It keeps no logs, and your chats are saved encrypted. Needs a \
         Proton plan that includes access to the Lumo API: {API_PLAN_NAMES}."
    );
    let options = [
        ("Sign in with Proton (Lumo)", lumo_detail.as_str()),
        (
            "Use your own key from another company",
            "Claude, OpenAI, OpenRouter, or a model that runs on this computer (Ollama, LM \
             Studio). No Proton account needed.",
        ),
    ];
    let how = "Owl needs an AI model to talk to. How do you want to get one?";
    let skip = "Skip for now. In Owl, /login signs in with Proton and /setup uses your own key.";
    match choose_or_skip(ui, "Welcome to Owl", how, &options, 0, skip)? {
        Some(0) => proton(home, ui).await,
        Some(_) => own_key(home, ui).await,
        None => Ok(no_model()),
    }
}

async fn proton(home: &Path, ui: &mut impl Ui) -> Result<Picked> {
    match ui.sign_in().await? {
        SignedIn::WithApi => {
            preferences::save_provider(home, "lumo", None)?;
            Ok(lumo())
        }
        SignedIn::WithoutApi(why) => {
            let options = [
                (
                    "Use your own key instead",
                    "Claude, OpenAI, OpenRouter, or a model that runs on this computer.",
                ),
                ("Quit", "Upgrade your Proton plan, then run owl again."),
            ];
            let title = "Your Proton plan can't be used here";
            match ui.choose(title, &why, &options, 0)? {
                0 => own_key(home, ui).await,
                _ => bail!("{why}"),
            }
        }
    }
}

fn lumo() -> Picked {
    Picked {
        provider: "lumo".into(),
        model: None,
    }
}

/// A service to use with a key: one of [`OFFERS`], or one the user adds by its address.
struct Service {
    name: String,
    label: String,
    /// Where to make a key. `None` for a model on this machine; for a service the user added,
    /// the key is optional, so it is asked for differently.
    keys_at: KeyAt,
    /// Suggested when the service's models can't be listed.
    model: String,
}

enum KeyAt {
    Nowhere,
    Page(&'static str),
    Optional,
}

impl Service {
    fn from(offer: &Offer) -> Self {
        Self {
            name: offer.name.into(),
            label: offer.label.into(),
            keys_at: offer.keys_at.map_or(KeyAt::Nowhere, KeyAt::Page),
            model: offer.model.into(),
        }
    }
}

/// The word that picks "another service" in the provider menu.
const OTHER_LABEL: &str = "Another service (your own address)";

async fn own_key(home: &Path, ui: &mut impl Ui) -> Result<Picked> {
    let mut options: Vec<_> = OFFERS.iter().map(|o| (o.label, o.detail)).collect();
    options.push((
        OTHER_LABEL,
        "Any service that works like OpenAI's: a company's, one at work, or one on your own network. You give its address.",
    ));
    let skip = "Skip for now. In Owl, /login signs in with Proton and /setup uses your own key.";
    let Some(at) = choose_or_skip(
        ui,
        "Which company?",
        "Which company's model do you want to use?",
        &options,
        0,
        skip,
    )?
    else {
        return Ok(no_model());
    };
    let service = match OFFERS.get(at) {
        Some(offer) => Service::from(offer),
        None => other_service(home, ui)?,
    };
    connect(home, ui, &service).await
}

/// Ask for a name and an address, and save them as a provider in `providers.json`.
fn other_service(home: &Path, ui: &mut impl Ui) -> Result<Service> {
    let known = crate::providers()?;
    let name = loop {
        let typed = ui.ask(
            "Name this service",
            "A short name you will recognise, such as work or home-server. Use letters, numbers and dashes.",
            "Name",
            false,
            "my-service",
        )?;
        let typed = typed.trim().to_lowercase();
        let ok = !typed.is_empty()
            && typed
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !ok {
            ui.notice("Use letters, numbers and dashes only.");
        } else if OFFERS.iter().any(|o| o.name == typed) || typed == "lumo" || typed == NO_MODEL {
            ui.notice(&format!(
                "{typed} is already the name of a built-in service. Pick another."
            ));
        } else {
            break typed;
        }
    };
    let url = loop {
        let typed = ui.ask(
            "Its address",
            "The web address of the service. For most it ends in /v1, for example \
             https://llm.example.com/v1 or http://localhost:8080/v1.",
            "Address",
            false,
            known.get(&name).map_or("", |c| c.base_url.as_str()),
        )?;
        let typed = typed.trim().trim_end_matches('/').to_string();
        if typed.starts_with("https://") || typed.starts_with("http://") {
            break typed;
        }
        ui.notice(
            "The address should start with https:// (or http:// for a server on your own network).",
        );
    };
    let window = loop {
        let typed = ui.ask(
            "How much text can its model keep in mind? (optional)",
            "Leave this empty if you don't know. Owl then asks the service, and guesses a medium \
             size if it can't tell. Examples: 32k, 128k, 200k.",
            "Size",
            false,
            "",
        )?;
        let typed = typed.trim();
        if typed.is_empty() {
            break None;
        }
        match lumo_core::compaction::parse_tokens(typed) {
            Some(n) => break Some(n),
            None => ui.notice("Type a size such as 32k or 128k, or leave it empty."),
        }
    };
    save_service(home, &name, &url, window).map_err(anyhow::Error::msg)?;
    Ok(Service {
        label: name.clone(),
        name,
        keys_at: KeyAt::Optional,
        model: String::new(),
    })
}

/// Add (or replace) `name` in `providers.json`, keeping everything else in it.
fn save_service(home: &Path, name: &str, url: &str, window: Option<u64>) -> Result<(), String> {
    lumo_tools::config::edit_file(&home.join("providers.json"), |file| {
        let providers = file
            .entry("providers")
            .or_insert_with(|| serde_json::json!({}));
        if let Some(map) = providers.as_object_mut() {
            let mut entry = serde_json::json!({ "base_url": url });
            if let Some(n) = window {
                entry["context_window"] = n.into();
            }
            map.insert(name.into(), entry);
        }
    })
}

/// The key and the model for `service`, saved as the default.
async fn connect(home: &Path, ui: &mut impl Ui, service: &Service) -> Result<Picked> {
    let from_env = crate::providers()?
        .get(&service.name)
        .and_then(|cfg| Some((cfg.api_key_env.clone()?, cfg.api_key()?)));

    let mut about_key = String::new();
    let kept = || match store::default_backend() {
        store::Backend::Keychain => "in the macOS Keychain".to_string(),
        store::Backend::File => format!(
            "in {}, readable only by you",
            home.join("secrets.json").display()
        ),
    };
    let key = match (&service.keys_at, &from_env) {
        (KeyAt::Nowhere, _) => None,
        (_, Some((env, key))) => {
            about_key = format!("Using the key in {env}.");
            Some(key.clone())
        }
        (KeyAt::Page(at), None) => {
            let title = format!("Your {} key", service.label);
            let text = format!(
                "A key is a long password that lets Owl use your {} account. Make one at {at}, \
                 copy it, and paste it here. Owl saves it {}.",
                service.label,
                kept()
            );
            let key = ui.ask(&title, &text, "Key", true, "")?;
            if key.is_empty() {
                bail!("Setup stopped: no key was given. Type /setup in Owl to try again.");
            }
            Some(key)
        }
        (KeyAt::Optional, None) => {
            let text = format!(
                "A key is a long password for that service. Leave this empty if it needs none, \
                 like a model on your own network. Owl saves it {}.",
                kept()
            );
            let key = ui.ask("Its key (if it needs one)", &text, "Key", true, "")?;
            (!key.is_empty()).then_some(key)
        }
    };

    let model = match ui.models(&service.name, key.clone()).await {
        Ok(ids) if !ids.is_empty() => pick_listed(ui, &ids, service, &about_key)?,
        found => {
            match found {
                Err(e) if key.is_some() => {
                    let why = format!(
                        "{} didn't accept that key, or didn't answer: {e:#}",
                        service.label
                    );
                    let options = [
                        ("Cancel", "Stop here. /setup tries again later."),
                        (
                            "Keep the key",
                            "Use it anyway, for example if the company was just slow.",
                        ),
                    ];
                    if ui.choose("Couldn't check the key", &why, &options, 0)? == 0 {
                        bail!("Setup stopped. Type /setup in Owl to try again.");
                    }
                }
                Err(e) => ui.notice(&format!(
                    "Couldn't reach {}: {e:#}. Check that it is running.",
                    service.label
                )),
                Ok(_) => ui.notice(&format!("{} has no models to show.", service.label)),
            }
            type_model(ui, &service.model, &about_key)?
        }
    };

    if let Some(key) = &key
        && from_env.is_none()
    {
        store::secret_set(home, &secret_name(&service.name), key)
            .context("couldn't save the key")?;
    }
    preferences::save_provider(home, &service.name, Some(&model))?;

    Ok(Picked {
        provider: service.name.clone(),
        model: Some(model),
    })
}

/// `/provider`: the services Owl can use. `remove <name>` takes out one that was added with
/// `/setup`; the built-in ones stay.
pub fn provider_admin(home: &Path, arg: &str) -> Result<Vec<String>, String> {
    let file = home.join("providers.json");
    let own: Vec<String> = std::fs::read(&file)
        .ok()
        .and_then(|raw| serde_json::from_slice::<serde_json::Value>(&raw).ok())
        .and_then(|v| Some(v.get("providers")?.as_object()?.keys().cloned().collect()))
        .unwrap_or_default();
    let mut words = arg.split_whitespace();
    match (words.next(), words.next()) {
        (None, _) => {
            let all = crate::providers().map_err(|e| format!("{e:#}"))?;
            let mut lines = vec!["Services Owl can use:".to_string()];
            for (name, cfg) in &all {
                let yours = if own.contains(name) {
                    "added by you"
                } else {
                    "built in"
                };
                let key = if saved_key(name).is_some() {
                    ", key saved"
                } else {
                    ""
                };
                lines.push(format!("  {name}  {}  ({yours}{key})", cfg.base_url));
            }
            lines.push(
                "/setup adds another one. /provider remove <name> takes out one you added."
                    .to_string(),
            );
            Ok(lines)
        }
        (Some("remove" | "rm"), Some(name)) => {
            if !own.iter().any(|n| n == name) {
                return Err(format!(
                    "{name} is not one you added, so it can't be removed here; /provider lists them"
                ));
            }
            lumo_tools::config::edit_file(&file, |f| {
                if let Some(map) = f.get_mut("providers").and_then(|p| p.as_object_mut()) {
                    map.remove(name);
                }
            })?;
            let _ = store::secret_delete(home, &secret_name(name));
            let default = std::fs::read(home.join("config.json"))
                .ok()
                .and_then(|raw| serde_json::from_slice::<serde_json::Value>(&raw).ok())
                .and_then(|c| c.get("provider")?.as_str().map(|p| p == name))
                .unwrap_or(false);
            let mut lines = vec![format!("Removed {name} and its saved key.")];
            if default {
                lines.push(
                    "It was your usual service, so Owl has none to start with next time: type /setup to choose one."
                        .into(),
                );
                let _ = lumo_tools::config::edit(home, |c| {
                    c.remove("provider");
                    c.remove("model");
                });
            }
            Ok(lines)
        }
        _ => Err("use /provider to see them, or /provider remove <name>".into()),
    }
}

/// Privacy mode's patterns can't tell that `Ada Lovelace` is a person; a model can. Asked here so
/// the session doesn't stop to ask in the terminal after the welcome.
async fn offer_names_model(ui: &mut impl Ui, mb: u64) -> Result<()> {
    use crate::privacy::{ModelAnswer, remember_model_answer};
    let download = format!("Download it ({mb} MB)");
    let options = [
        (
            "Skip",
            "Emails, numbers and keys are still hidden. /privacy download-model adds this later.",
        ),
        (
            download.as_str(),
            "Saved on this computer and checked before use. Nothing is sent anywhere to find names.",
        ),
        (
            "Don't ask again",
            "/privacy download-model still works any time.",
        ),
    ];
    let text = "Privacy mode finds emails and card numbers by their shape, but it can't tell that \
                \"Ada Lovelace\" is a person or that \"Paris\" is a place. A small helper \
                program that runs on this computer can. It is a one-time download and works in \
                English only.";
    let answer = match ui.choose("Also hide names and places?", text, &options, 0)? {
        0 => ModelAnswer::NotNow,
        1 => match ui.download_model().await {
            Ok(()) => ModelAnswer::Downloaded,
            Err(e) => {
                let options = [(
                    "Continue without it",
                    "/privacy download-model tries again later.",
                )];
                ui.choose("Couldn't download it", &format!("{e:#}"), &options, 0)?;
                ModelAnswer::NotNow
            }
        },
        _ => ModelAnswer::Never,
    };
    remember_model_answer(&answer)
}

/// Why privacy mode matters when requests go to `who`, or to whichever company runs the model.
fn privacy_note(who: Option<&str>) -> String {
    let (them, rules) = match who {
        Some(who) => (who.to_string(), format!("{who}'s own rules")),
        None => (
            "the company that runs your model".to_string(),
            "That company's own rules".to_string(),
        ),
    };
    format!(
        "Everything you type, and the files Owl reads, is sent to {them} so it can answer. \
         {rules} decide how long it keeps them and whether it uses them to train its AI.\n\n\
         Privacy mode hides personal details on your computer first: email addresses, phone \
         numbers, card and bank numbers, IP addresses and secret keys. They are swapped for \
         stand-ins, and swapped back in the answer. It can't catch everything, so don't share \
         anything you wouldn't want out."
    )
}

/// A model from the provider's list: a menu, or typed by name for a long list.
fn pick_listed(ui: &mut impl Ui, ids: &[String], offer: &Service, text: &str) -> Result<String> {
    let default = ids.iter().position(|id| *id == offer.model).unwrap_or(0);
    if ids.len() <= LISTED {
        let options: Vec<_> = ids.iter().map(|id| (id.as_str(), "")).collect();
        let skip = "Use the suggested one. /model changes it later.";
        let at = choose_or_skip(ui, "Which model?", text, &options, default, skip)?;
        return Ok(ids[at.unwrap_or(default)].clone());
    }
    let text = format!(
        "{text}\n\n{} has {} models. Type the name of one. /model shows the list later.",
        offer.label,
        ids.len()
    );
    loop {
        let typed = ui.ask("Which model?", &text, "Model", false, &ids[default])?;
        if ids.contains(&typed) {
            return Ok(typed);
        }
        ui.notice(&format!("`{typed}` isn't one of {}'s models.", offer.label));
    }
}

fn type_model(ui: &mut impl Ui, suggested: &str, text: &str) -> Result<String> {
    loop {
        let typed = ui.ask("Which model?", text, "Model", false, suggested)?;
        if !typed.is_empty() {
            return Ok(typed);
        }
        ui.notice("Type the model's name.");
    }
}

/// Wrap each paragraph to the terminal, at most 92 columns.
fn fill(text: &str) -> String {
    let width = crossterm::terminal::size().map_or(92, |(w, _)| (w as usize).clamp(40, 92));
    let mut out = String::new();
    for (i, paragraph) in text.split("\n\n").enumerate() {
        if i > 0 {
            out.push_str("\n\n");
        }
        let mut column = 0;
        for word in paragraph.split_whitespace() {
            let len = word.chars().count();
            if column > 0 && column + 1 + len > width {
                out.push('\n');
                column = 0;
            } else if column > 0 {
                out.push(' ');
                column += 1;
            }
            out.push_str(word);
            column += len;
        }
    }
    out
}

/// 1 to `most`, with Enter for `default` (counted from 0).
fn number(input: &str, most: usize, default: usize) -> Option<usize> {
    if input.is_empty() {
        return Some(default);
    }
    input
        .parse::<usize>()
        .ok()
        .filter(|n| (1..=most).contains(n))
        .map(|n| n - 1)
}

async fn list_models(provider: &str, key: Option<String>) -> Result<Vec<String>> {
    let cfg = crate::providers()?
        .remove(provider)
        .with_context(|| format!("unknown provider `{provider}`"))?;
    let models = lumo_llm::Provider::models(&cfg.build(provider, key, true));
    let found = tokio::time::timeout(Duration::from_secs(15), models)
        .await
        .context("no answer after 15 seconds")??;
    Ok(found.into_iter().map(|m| m.id).collect())
}

/// Sign in in the terminal, as `lumo login` does, and check the plan.
async fn sign_in_here() -> Result<SignedIn> {
    let account = match account::signed_in().await {
        Some(a) => {
            eprintln!("Signed in as {}.", a.label());
            a
        }
        None => {
            account::login(false).await?;
            eprintln!();
            account::signed_in()
                .await
                .context("signed in, but couldn't load the account; try `owl login` again")?
        }
    };
    Ok(match account::require_plan(&account).await {
        Ok(_) => SignedIn::WithApi,
        Err(e) => {
            let why = format!("{e:#}");
            SignedIn::WithoutApi(why.trim_end_matches(OWN_KEY_HINT).trim_end().into())
        }
    })
}

/// The full-screen welcome, with the cat.
struct Screen(Welcome);

impl Ui for Screen {
    fn choose(
        &mut self,
        title: &str,
        text: &str,
        options: &[(&str, &str)],
        default: usize,
    ) -> Result<usize> {
        let options: Vec<_> = options
            .iter()
            .map(|&(label, detail)| Choice { label, detail })
            .collect();
        self.0.choose(title, text, &options, default)
    }

    fn ask(
        &mut self,
        title: &str,
        text: &str,
        prompt: &str,
        hidden: bool,
        default: &str,
    ) -> Result<String> {
        self.0.ask(title, text, prompt, hidden, default)
    }

    fn notice(&mut self, text: &str) {
        self.0.notice(text);
    }

    async fn models(&mut self, provider: &str, key: Option<String>) -> Result<Vec<String>> {
        let title = if key.is_some() {
            "Checking the key…"
        } else {
            "Looking for models…"
        };
        self.0.wait(title, list_models(provider, key)).await?
    }

    async fn sign_in(&mut self) -> Result<SignedIn> {
        // Signing in prints a link and waits on the browser, in the terminal itself.
        self.0.pause();
        sign_in_here().await
    }

    async fn download_model(&mut self) -> Result<()> {
        let status = std::sync::Mutex::default();
        let work = crate::privacy::download_quietly(&status);
        self.0
            .wait_with("Downloading the model…", &status, work)
            .await?
    }
}

/// Plain lines on stderr, for `--inline`.
struct Lines;

impl Lines {
    fn line(&mut self, prompt: &str) -> Result<String> {
        eprint!("{prompt}");
        std::io::stderr().flush()?;
        let mut line = String::new();
        if std::io::stdin().read_line(&mut line)? == 0 {
            bail!("setup cancelled");
        }
        Ok(line.trim().to_string())
    }

    fn secret(&mut self, prompt: &str) -> Result<String> {
        use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, read};
        eprint!("{prompt}");
        std::io::stderr().flush()?;
        crossterm::terminal::enable_raw_mode()?;
        let typed = (|| {
            let mut typed = String::new();
            loop {
                let mut err = std::io::stderr();
                match read()? {
                    Event::Key(k) if k.kind != KeyEventKind::Release => match k.code {
                        KeyCode::Enter => return Ok(typed),
                        KeyCode::Esc => bail!("setup cancelled"),
                        KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                            bail!("setup cancelled")
                        }
                        KeyCode::Backspace if !typed.is_empty() => {
                            typed.pop();
                            write!(err, "\u{8} \u{8}")?;
                        }
                        KeyCode::Char(c) => {
                            typed.push(c);
                            write!(err, "•")?;
                        }
                        _ => {}
                    },
                    Event::Paste(p) => {
                        typed.push_str(&p);
                        write!(err, "{}", "•".repeat(p.chars().count()))?;
                    }
                    _ => {}
                }
                err.flush()?;
            }
        })();
        crossterm::terminal::disable_raw_mode()?;
        eprintln!();
        Ok(typed?.trim().to_string())
    }
}

impl Ui for Lines {
    fn choose(
        &mut self,
        title: &str,
        text: &str,
        options: &[(&str, &str)],
        default: usize,
    ) -> Result<usize> {
        eprintln!("\n{title}\n");
        if !text.is_empty() {
            eprintln!("{}\n", fill(text));
        }
        for (i, (label, detail)) in options.iter().enumerate() {
            eprintln!("  {}. {label}", i + 1);
            for line in fill(detail).lines() {
                eprintln!("     {line}");
            }
        }
        eprintln!();
        let prompt = format!("Choose 1-{} [{}]: ", options.len(), default + 1);
        loop {
            match number(&self.line(&prompt)?, options.len(), default) {
                Some(n) => return Ok(n),
                None => eprintln!("Type a number from 1 to {}.", options.len()),
            }
        }
    }

    fn ask(
        &mut self,
        title: &str,
        text: &str,
        prompt: &str,
        hidden: bool,
        default: &str,
    ) -> Result<String> {
        eprintln!("\n{title}\n");
        if !text.is_empty() {
            eprintln!("{}\n", fill(text));
        }
        let prompt = if default.is_empty() {
            format!("{prompt}: ")
        } else {
            format!("{prompt} [{default}]: ")
        };
        let typed = if hidden {
            self.secret(&prompt)?
        } else {
            self.line(&prompt)?
        };
        Ok(if typed.is_empty() {
            default.into()
        } else {
            typed
        })
    }

    fn notice(&mut self, text: &str) {
        eprintln!("{}", fill(text));
    }

    async fn models(&mut self, provider: &str, key: Option<String>) -> Result<Vec<String>> {
        eprintln!(
            "{}",
            if key.is_some() {
                "Checking the key…"
            } else {
                "Looking for models…"
            }
        );
        list_models(provider, key).await
    }

    async fn sign_in(&mut self) -> Result<SignedIn> {
        sign_in_here().await
    }

    async fn download_model(&mut self) -> Result<()> {
        crate::privacy::download_in_session(&std::env::current_dir().unwrap_or_default())
            .await
            .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Answers in order (Enter for the default, or an option's number), and the steps' titles.
    struct Script {
        answers: std::collections::VecDeque<&'static str>,
        models: Result<Vec<String>, String>,
        plan: Option<&'static str>,
        asked: Vec<String>,
    }

    impl Script {
        fn new(answers: &[&'static str]) -> Self {
            Self {
                answers: answers.iter().copied().collect(),
                models: Ok(vec!["claude-opus-4-5".into(), "claude-sonnet-4-5".into()]),
                plan: None,
                asked: Vec::new(),
            }
        }

        fn answer(&mut self, title: &str) -> Result<&'static str> {
            self.asked.push(title.into());
            self.answers
                .pop_front()
                .with_context(|| format!("no answer for {title:?}"))
        }
    }

    impl Ui for Script {
        fn choose(
            &mut self,
            title: &str,
            _: &str,
            options: &[(&str, &str)],
            default: usize,
        ) -> Result<usize> {
            let answer = self.answer(title)?;
            number(answer, options.len(), default)
                .with_context(|| format!("{answer:?} isn't an option for {title:?}"))
        }
        fn ask(&mut self, title: &str, _: &str, _: &str, _: bool, default: &str) -> Result<String> {
            Ok(match self.answer(title)? {
                "" => default.into(),
                typed => typed.into(),
            })
        }
        fn notice(&mut self, _: &str) {}
        async fn models(&mut self, _: &str, _: Option<String>) -> Result<Vec<String>> {
            self.models.clone().map_err(anyhow::Error::msg)
        }
        async fn sign_in(&mut self) -> Result<SignedIn> {
            Ok(match self.plan {
                None => SignedIn::WithApi,
                Some(why) => SignedIn::WithoutApi(why.into()),
            })
        }
        async fn download_model(&mut self) -> Result<()> {
            self.asked.push("download".into());
            Ok(())
        }
    }

    fn config(home: &Path, file: &str) -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(home.join(file)).unwrap()).unwrap()
    }

    /// Runs setup in a fresh home with credentials in a file, holding the environment lock.
    fn with_home<T>(test: impl FnOnce(&Path) -> T) -> T {
        let home = lumo_tools::testing::test_home();
        // SAFETY: test_home holds the environment lock.
        unsafe {
            std::env::set_var("LUMO_CREDENTIALS", "file");
            for env in ["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "OPENROUTER_API_KEY"] {
                std::env::remove_var(env);
            }
        }
        test(home.path())
    }

    fn block<F: std::future::Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(f)
    }

    #[test]
    fn own_key_saves_the_key_out_of_config_and_offers_privacy_mode() {
        with_home(|home| {
            let mut ui = Script::new(&["2", "1", "sk-ant-secret", "", "", ""]);
            let picked = block(setup(home, &mut ui)).unwrap();
            assert_eq!(
                picked,
                Picked {
                    provider: "anthropic".into(),
                    model: Some("claude-sonnet-4-5".into())
                },
                "Enter takes the suggested model when the provider lists it"
            );
            assert_eq!(saved_key("anthropic").as_deref(), Some("sk-ant-secret"));
            let saved = config(home, "config.json");
            assert_eq!(saved["provider"], "anthropic");
            assert_eq!(saved["model"], "claude-sonnet-4-5");
            assert!(!saved.to_string().contains("sk-ant"));
            assert!(
                !ui.asked.iter().any(|a| a.contains("privacy")),
                "setup is only about how to reach a model"
            );
        });
    }

    #[test]
    fn skip_is_the_last_option_of_each_question_and_changes_nothing() {
        with_home(|home| {
            // Skipping the first question leaves the model for later, with nothing saved.
            let mut ui = Script::new(&["3"]);
            let picked = block(setup(home, &mut ui)).unwrap();
            assert_eq!(picked.provider, NO_MODEL);
            assert!(!home.join("config.json").exists());
            // Skipping the provider list does the same.
            let mut ui = Script::new(&["2", "7"]);
            assert_eq!(block(setup(home, &mut ui)).unwrap().provider, NO_MODEL);
            // Own key: skip the model menu (3 models listed: skip is 3).
            let mut ui = Script::new(&["2", "1", "sk-ant-secret", "3"]);
            let picked = block(setup(home, &mut ui)).unwrap();
            assert_eq!(picked.model.as_deref(), Some("claude-sonnet-4-5"));
        });
    }

    #[test]
    fn a_service_of_your_own_is_added_by_its_address_and_can_be_removed() {
        with_home(|home| {
            // Another service (6), its name, a bad address then a good one, a bad size then a good one, a key, the model.
            let mut ui = Script::new(&[
                "2",
                "6",
                "work",
                "ftp://x",
                "http://llm.example/v1/",
                "soon",
                "128k",
                "sk-work",
                "2",
            ]);
            ui.models = Ok(vec!["coder".into(), "coder-large".into()]);
            let picked = block(setup(home, &mut ui)).unwrap();
            assert_eq!(picked.provider, "work");
            assert_eq!(picked.model.as_deref(), Some("coder-large"));
            assert_eq!(saved_key("work").as_deref(), Some("sk-work"));
            let file = config(home, "providers.json");
            assert_eq!(file["providers"]["work"]["context_window"], 128_000);
            assert_eq!(
                file["providers"]["work"]["base_url"],
                "http://llm.example/v1"
            );
            assert!(
                !file.to_string().contains("sk-work"),
                "the key is not in the file"
            );
            assert_eq!(config(home, "config.json")["provider"], "work");
            // It is listed, then removed with its key.
            let lines = provider_admin(home, "").unwrap().join("\n");
            assert!(
                lines.contains("work") && lines.contains("added by you, key saved"),
                "{lines}"
            );
            assert!(provider_admin(home, "remove anthropic").is_err());
            provider_admin(home, "remove work").unwrap();
            assert_eq!(saved_key("work"), None);
            assert!(
                config(home, "providers.json")["providers"]
                    .get("work")
                    .is_none()
            );
            assert!(config(home, "config.json").get("provider").is_none());
        });
    }

    #[test]
    fn a_key_that_cant_list_models_is_only_kept_if_asked() {
        with_home(|home| {
            let mut ui = Script::new(&["2", "2", "sk-bad", ""]);
            ui.models = Err("401 Unauthorized".into());
            assert!(block(setup(home, &mut ui)).is_err());
            assert_eq!(saved_key("openai"), None);
            assert!(!home.join("config.json").exists());

            let mut ui = Script::new(&["2", "2", "sk-ok", "2", "", "", ""]);
            ui.models = Err("timed out".into());
            let picked = block(setup(home, &mut ui)).unwrap();
            assert_eq!(picked.model.as_deref(), Some("gpt-5"));
            assert_eq!(saved_key("openai").as_deref(), Some("sk-ok"));
        });
    }

    #[test]
    fn long_model_lists_are_typed_by_name() {
        with_home(|home| {
            let mut ui = Script::new(&["2", "2", "sk-ok", "nope", "m7", "", ""]);
            ui.models = Ok((0..30).map(|i| format!("m{i}")).collect());
            let picked = block(setup(home, &mut ui)).unwrap();
            assert_eq!(picked.model.as_deref(), Some("m7"));
        });
    }

    #[test]
    fn a_local_model_needs_no_key_or_privacy_question() {
        with_home(|home| {
            let mut ui = Script::new(&["2", "4", "2"]);
            ui.models = Ok(vec!["llama3".into(), "qwen3-coder".into()]);
            let picked = block(setup(home, &mut ui)).unwrap();
            assert_eq!(picked.provider, "ollama");
            assert_eq!(picked.model.as_deref(), Some("qwen3-coder"));
            assert!(
                !ui.asked
                    .iter()
                    .any(|a| a.contains("API key") || a.contains("privacy"))
            );
            assert!(!home.join("privacy.json").exists());
        });
    }

    #[test]
    fn proton_with_the_api_makes_lumo_the_default() {
        with_home(|home| {
            std::fs::write(
                home.join("config.json"),
                r#"{"provider":"openai","model":"gpt-5","theme":"dark"}"#,
            )
            .unwrap();
            let picked = block(setup(home, &mut Script::new(&[""]))).unwrap();
            assert_eq!(picked, lumo());
            let saved = config(home, "config.json");
            assert_eq!(saved["provider"], "lumo");
            assert!(saved.get("model").is_none(), "Lumo picks its own default");
            assert_eq!(saved["theme"], "dark");
        });
    }

    #[test]
    fn proton_keeps_a_lumo_model_already_saved() {
        with_home(|home| {
            std::fs::write(
                home.join("config.json"),
                r#"{"provider":"lumo","model":"lumo-max"}"#,
            )
            .unwrap();
            block(setup(home, &mut Script::new(&["1"]))).unwrap();
            assert_eq!(config(home, "config.json")["model"], "lumo-max");
        });
    }

    #[test]
    fn a_pick_replaces_a_model_saved_for_another_provider() {
        use clap::Parser;
        let mut cli = Cli::try_parse_from(["lumo"]).unwrap();
        cli.provider = Some("lumo".into());
        cli.model = Some("lumo-max".into());
        crate::apply_pick(
            &mut cli,
            Picked {
                provider: "lumo".into(),
                model: None,
            },
        );
        assert_eq!(cli.model.as_deref(), Some("lumo-max"));
        crate::apply_pick(
            &mut cli,
            Picked {
                provider: "anthropic".into(),
                model: Some("claude-sonnet-4-5".into()),
            },
        );
        assert_eq!(cli.provider.as_deref(), Some("anthropic"));
        assert_eq!(cli.model.as_deref(), Some("claude-sonnet-4-5"));
    }

    #[test]
    fn a_plan_without_the_api_can_switch_to_an_own_key() {
        with_home(|home| {
            let mut ui = Script::new(&["1", "2"]);
            ui.plan = Some("a@b.c has Lumo Plus, which doesn't include the Lumo API");
            let e = block(setup(home, &mut ui)).unwrap_err().to_string();
            assert!(e.contains("Lumo Plus"), "{e}");

            let mut ui = Script::new(&["1", "", "3", "or-key", "", "", ""]);
            ui.plan = Some("a@b.c has Lumo Plus, which doesn't include the Lumo API");
            ui.models = Ok(vec!["anthropic/claude-sonnet-4.5".into()]);
            let picked = block(setup(home, &mut ui)).unwrap();
            assert_eq!(picked.provider, "openrouter");
        });
    }

    #[test]
    fn numbers() {
        assert_eq!(number("", 2, 1), Some(1));
        assert_eq!(number("2", 2, 0), Some(1));
        assert_eq!(number("3", 2, 0), None);
        assert_eq!(number("zero", 2, 0), None);
    }

    #[test]
    fn privacy_and_the_names_model_are_part_of_setup_without_a_lumo_account() {
        with_home(|home| {
            let mut ui = Script::new(&["1", "2"]);
            block(privacy_step(&mut ui, &no_model())).unwrap();
            assert!(ui.asked.iter().any(|a| a == "download"));
            assert_eq!(config(home, "privacy.json")["enabled"], true);
            assert_eq!(config(home, "privacy.json")["ml"], serde_json::json!({}));
        });
        with_home(|home| {
            // Skip leaves the setting alone and asks nothing more.
            let mut ui = Script::new(&["3"]);
            block(privacy_step(&mut ui, &no_model())).unwrap();
            assert!(!home.join("privacy.json").exists());
            assert!(!ui.asked.iter().any(|a| a.contains("names and places")));
            // A Lumo account is encrypted end to end: nothing to ask.
            let mut ui = Script::new(&[]);
            block(privacy_step(&mut ui, &lumo())).unwrap();
            assert!(ui.asked.is_empty());
        });
    }

    #[test]
    fn the_careful_choice_is_saved_and_auto_is_one_of_them() {
        with_home(|home| {
            let mut ui = Script::new(&["2", "1"]);
            safety(home, &mut ui).unwrap();
            assert_eq!(config(home, "config.json")["mode"], "auto-edit");
            let mut ui = Script::new(&["3", "1"]);
            safety(home, &mut ui).unwrap();
            assert_eq!(config(home, "config.json")["mode"], "auto");
            let mut ui = Script::new(&["1", "1"]);
            safety(home, &mut ui).unwrap();
            assert!(config(home, "config.json").get("mode").is_none());
            // Skip, the fifth, changes nothing.
            let mut ui = Script::new(&["5", "1"]);
            safety(home, &mut ui).unwrap();
            assert!(config(home, "config.json").get("mode").is_none());
        });
    }
}
