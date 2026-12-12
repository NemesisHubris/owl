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

pub const OWN_KEY_HINT: &str = "Or use Lumo Code with your own API key for Claude, OpenAI, \
                                OpenRouter or a local model: run `lumo setup`.";

/// The provider name that stands for "no model chosen yet": setup carries on with its other
/// questions, and Owl starts without a model until `owl login` or `owl setup` picks one.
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
    /// Who sees the requests, for the privacy note.
    who: &'static str,
    /// Where to make a key; `None` for a model on this machine, which needs none.
    keys_at: Option<&'static str>,
    /// Suggested when the provider's models can't be listed.
    model: &'static str,
}

const OFFERS: &[Offer] = &[
    Offer {
        name: "anthropic",
        label: "Claude (Anthropic)",
        detail: "Claude models, with an Anthropic API key.",
        who: "Anthropic",
        keys_at: Some("https://console.anthropic.com/settings/keys"),
        model: "claude-sonnet-4-5",
    },
    Offer {
        name: "openai",
        label: "OpenAI",
        detail: "GPT models, with an OpenAI API key.",
        who: "OpenAI",
        keys_at: Some("https://platform.openai.com/api-keys"),
        model: "gpt-5",
    },
    Offer {
        name: "openrouter",
        label: "OpenRouter",
        detail: "Many providers' models with one key.",
        who: "OpenRouter and the provider behind the model",
        keys_at: Some("https://openrouter.ai/settings/keys"),
        model: "anthropic/claude-sonnet-4.5",
    },
    Offer {
        name: "ollama",
        label: "Ollama",
        detail: "A model running on this computer. No key, and nothing leaves it.",
        who: "",
        keys_at: None,
        model: "qwen3",
    },
    Offer {
        name: "lmstudio",
        label: "LM Studio",
        detail: "A model running on this computer. No key, and nothing leaves it.",
        who: "",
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
    can_offer(cli) && account::signed_in().await.is_none()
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
            "`lumo setup` asks questions, so it needs a terminal. Without one, run `lumo login` \
             for Lumo, or pass --provider and set that provider's API key variable (see `lumo \
             providers`)."
        );
    }
    if full_screen {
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
        picked
    } else {
        if let Some(n) = notice {
            eprintln!("{}\n", fill(n));
        }
        let picked = setup(home, &mut Lines).await?;
        extras(home, &mut Lines, &picked).await?;
        eprintln!("\n{}\n", fill(&done_message(&picked)));
        Ok(picked)
    }
}

/// The rest of setting up, after a provider is chosen: which models the helpers use, and bringing
/// the setup of another coding agent along. Each can be changed later in `/config` and `/import`.
async fn extras(home: &Path, ui: &mut impl Ui, picked: &Picked) -> Result<()> {
    helper_models(home, ui, picked)?;
    safety(home, ui)?;
    import_setup(home, ui)?;
    names_model_step(ui).await
}

/// The last question of setup, for whichever way the model was chosen (or skipped): the names
/// model, when privacy mode is on and nothing has asked about it yet. Setup never leaves the
/// question to a prompt in the terminal after it.
async fn names_model_step(ui: &mut impl Ui) -> Result<()> {
    use crate::privacy::{ModelAnswer, already_asked, remember_model_answer};
    if already_asked() {
        return Ok(());
    }
    let root = std::env::current_dir().unwrap_or_default();
    let on = crate::privacy::config(&root)
        .ok()
        .and_then(|c| c.enabled)
        .unwrap_or(false);
    match crate::privacy::model_to_offer(&root) {
        Some(mb) if on => offer_names_model(ui, mb).await,
        _ => remember_model_answer(&ModelAnswer::NotNow),
    }
}

/// How much Owl may do without asking, and whether commands it starts run in the sandbox.
fn safety(home: &Path, ui: &mut impl Ui) -> Result<()> {
    let options = [
        (
            "Ask before changes (recommended)",
            "Owl asks before it edits a file or runs a command. Reading is free.",
        ),
        (
            "Edit files freely, ask before commands",
            "Faster for everyday work; commands still need your yes.",
        ),
        (
            "Auto: a second check decides commands",
            "Edits files freely. Each command is first judged by a second model call, and Owl \
             asks you only when unsure.",
        ),
        (
            "Read only",
            "Owl may look and plan, and changes nothing until you switch mode.",
        ),
    ];
    let text = "You can change this any time with shift+tab, or in /config.";
    let skip = "Leave it as it is (Owl asks before changes).";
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
                "Commands run as you, with your permission prompts as the only guard.",
            ),
            (
                "Turn the sandbox on",
                "Commands Owl starts can only write inside the project and have no network. /sandbox or /config turns it off.",
            ),
        ];
        let text = format!("This computer can sandbox commands ({how}).");
        if ui.choose("Run commands in a sandbox?", &text, &options, 0)? == 1 {
            lumo_tools::sandbox::set(Some(true), None).map_err(anyhow::Error::msg)?;
        }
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
            "Same as the main model",
            "Simple. Helpers cost as much as your own questions.",
        ),
        (
            "Choose a cheaper model for them",
            "Helpers only search and read, and the auto-mode reviewer checks actions: a smaller model is usually enough.",
        ),
    ];
    let text = "Owl starts helper agents to search and read for you, and in auto mode a second \
                model checks each action. They can use a smaller, cheaper model than the one \
                you talk to. /config changes this later.";
    let title = "Which model should the helpers use?";
    let skip = "Leave it as it is.";
    if choose_or_skip(ui, title, text, &options, 0, skip)? == Some(1) {
        let model = ui.ask(
            "Helper model",
            "The name of a model your provider offers.",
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
                "Copies, never moves. Nothing of yours is changed or removed.",
            ),
            ("Skip", "`/import` does it later."),
        ];
        let title = format!("Bring your {} setup?", source.name());
        let text = format!(
            "{} is installed here. Owl can copy its skills, commands, instructions and MCP servers.",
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
        return "No model is set up yet. Close Owl and run `owl login` to sign in to Lumo, or `owl setup` to \
                choose another provider. Setup asks again on the next start until you do."
            .into();
    }
    let label = OFFERS
        .iter()
        .find(|o| o.name == picked.provider)
        .map_or("Lumo", |o| o.label);
    match &picked.model {
        Some(model) => format!(
            "Lumo Code will use {model} through {label}. `/model` changes the model, and `lumo \
             setup` switches provider."
        ),
        None => "Lumo Code will use Lumo. `lumo setup` switches provider.".into(),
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
        "Requests are encrypted to Lumo, which keeps no logs, and sessions are saved to your \
         account with zero-access encryption. Needs a plan that includes the Lumo API: \
         {API_PLAN_NAMES}."
    );
    let options = [
        ("Sign in with Proton and use Lumo", lumo_detail.as_str()),
        (
            "Use your own API key, without a Proton account",
            "Claude, OpenAI, OpenRouter, or a model on this computer (Ollama, LM Studio).",
        ),
    ];
    let how = "How should Lumo Code reach a model?";
    let skip = "Choose later with `owl login` or `owl setup`.";
    match choose_or_skip(ui, "Welcome to Lumo Code", how, &options, 0, skip)? {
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
                    "Use your own API key instead",
                    "Claude, OpenAI, OpenRouter, or a model on this computer.",
                ),
                ("Quit", "Upgrade your plan, then run lumo again."),
            ];
            let title = "Your plan doesn't include the Lumo API";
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

async fn own_key(home: &Path, ui: &mut impl Ui) -> Result<Picked> {
    let options: Vec<_> = OFFERS.iter().map(|o| (o.label, o.detail)).collect();
    let skip = "Choose later with `owl login` or `owl setup`.";
    let Some(at) = choose_or_skip(ui, "Which provider?", "", &options, 0, skip)? else {
        return Ok(no_model());
    };
    let offer = &OFFERS[at];
    let from_env = crate::providers()?
        .get(offer.name)
        .and_then(|cfg| Some((cfg.api_key_env.clone()?, cfg.api_key()?)));

    let mut about_key = String::new();
    let key = match (offer.keys_at, &from_env) {
        (None, _) => None,
        (Some(_), Some((env, key))) => {
            about_key = format!("Using the key in {env}.");
            Some(key.clone())
        }
        (Some(at), None) => {
            let kept = match store::default_backend() {
                store::Backend::Keychain => "in the macOS Keychain".to_string(),
                store::Backend::File => format!(
                    "in {}, readable only by you",
                    home.join("secrets.json").display()
                ),
            };
            let title = format!("Your {} API key", offer.label);
            let text = format!("Make a key at {at} and paste it here. It's saved {kept}.");
            let key = ui.ask(&title, &text, "API key", true, "")?;
            if key.is_empty() {
                bail!("setup cancelled: no API key. Run `lumo setup` to try again.");
            }
            Some(key)
        }
    };

    let model = match ui.models(offer.name, key.clone()).await {
        Ok(ids) if !ids.is_empty() => pick_listed(ui, &ids, offer, &about_key)?,
        found => {
            match found {
                Err(e) if key.is_some() => {
                    let why = format!(
                        "{} didn't list its models with that key: {e:#}",
                        offer.label
                    );
                    let options = [
                        ("Cancel", "Run `lumo setup` to try again."),
                        (
                            "Keep the key",
                            "If you're sure it's right, e.g. the provider was just slow.",
                        ),
                    ];
                    if ui.choose("Couldn't check the key", &why, &options, 0)? == 0 {
                        bail!("setup cancelled. Run `lumo setup` to try again.");
                    }
                }
                Err(e) => ui.notice(&format!(
                    "Couldn't reach {}: {e:#}. Make sure it's running.",
                    offer.label
                )),
                Ok(_) => ui.notice(&format!("{} has no models to list.", offer.label)),
            }
            type_model(ui, offer.model, &about_key)?
        }
    };

    if let Some(key) = &key
        && from_env.is_none()
    {
        store::secret_set(home, &secret_name(offer.name), key)
            .context("couldn't save the API key")?;
    }
    preferences::save_provider(home, offer.name, Some(&model))?;

    if offer.keys_at.is_some() {
        let options = [
            (
                "Turn on privacy mode (recommended)",
                "Mask personal data before requests leave this computer. `/privacy off` turns it \
                 off.",
            ),
            (
                "Leave it off",
                "Send text as written. `/privacy on` turns it on later.",
            ),
        ];
        let title = "Turn on privacy mode?";
        let skip = "Leave privacy mode as it is for now. `/privacy on` turns it on later.";
        let answer = choose_or_skip(ui, title, &privacy_note(offer.who), &options, 0, skip)?;
        let root = std::env::current_dir().unwrap_or_default();
        let on = match answer {
            Some(at) => {
                let on = at == 0;
                crate::privacy::remember(on);
                on
            }
            // Skip leaves the setting alone: the model is still worth offering if it is on.
            None => crate::privacy::config(&root)
                .ok()
                .and_then(|c| c.enabled)
                .unwrap_or(false),
        };
        match crate::privacy::model_to_offer(&root) {
            Some(mb) if on => offer_names_model(ui, mb).await?,
            // Setup asked about privacy; the session mustn't ask about the model on its own.
            _ => crate::privacy::remember_model_answer(&crate::privacy::ModelAnswer::NotNow)?,
        }
    }
    Ok(Picked {
        provider: offer.name.into(),
        model: Some(model),
    })
}

/// Privacy mode's patterns can't tell that `Ada Lovelace` is a person; a model can. Asked here so
/// the session doesn't stop to ask in the terminal after the welcome.
async fn offer_names_model(ui: &mut impl Ui, mb: u64) -> Result<()> {
    use crate::privacy::{ModelAnswer, remember_model_answer};
    let download = format!("Download it ({mb} MB)");
    let options = [
        (
            "Skip",
            "The patterns still catch emails, numbers and keys. `lumo privacy download-model` \
             adds the model later.",
        ),
        (
            download.as_str(),
            "It runs on this computer. Downloaded once, and checked against checksums built into \
             Lumo Code.",
        ),
        ("Don't ask again", ""),
    ];
    let text = "Privacy mode's patterns catch emails, card numbers, keys and the like, but not \
                names or places. A model that runs on this computer can.";
    let answer = match ui.choose("Also mask names and places?", text, &options, 0)? {
        0 => ModelAnswer::NotNow,
        1 => match ui.download_model().await {
            Ok(()) => ModelAnswer::Downloaded,
            Err(e) => {
                let options = [(
                    "Continue without it",
                    "`lumo privacy download-model` tries again.",
                )];
                ui.choose(
                    "Couldn't download the model",
                    &format!("{e:#}"),
                    &options,
                    0,
                )?;
                ModelAnswer::NotNow
            }
        },
        _ => ModelAnswer::Never,
    };
    remember_model_answer(&answer)
}

fn privacy_note(who: &str) -> String {
    format!(
        "Requests go straight to {who}. They aren't encrypted to Lumo, and {who}'s terms decide \
         what's kept, for how long, and whether it's used for training. Requests carry your \
         messages and the code and files the agent reads.\n\n\
         Privacy mode masks personal data on your computer before anything is sent: email \
         addresses, phone numbers, card and bank numbers, IP addresses, and secrets such as API \
         keys. Replies come back with the real values. It can't catch everything, so be careful \
         what you share, and keep secrets out of what the agent reads."
    )
}

/// A model from the provider's list: a menu, or typed by name for a long list.
fn pick_listed(ui: &mut impl Ui, ids: &[String], offer: &Offer, text: &str) -> Result<String> {
    let default = ids.iter().position(|id| id == offer.model).unwrap_or(0);
    if ids.len() <= LISTED {
        let options: Vec<_> = ids.iter().map(|id| (id.as_str(), "")).collect();
        let skip = "Use the suggested model; `/model` changes it later.";
        let at = choose_or_skip(ui, "Which model?", text, &options, default, skip)?;
        return Ok(ids[at.unwrap_or(default)].clone());
    }
    let text = format!(
        "{text}\n\n{} has {} models. Type the name of one; `/model` lists them later.",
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
                .context("signed in, but couldn't load the account; try `lumo login` again")?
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
        crate::privacy::download_model_here().await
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
            assert_eq!(config(home, "privacy.json")["enabled"], true);
            assert!(ui.asked.iter().any(|a| a.contains("privacy mode")));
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
            let mut ui = Script::new(&["2", "6"]);
            assert_eq!(block(setup(home, &mut ui)).unwrap().provider, NO_MODEL);
            // Own key: skip the model menu (3 models listed: skip is 3) and the privacy question.
            let mut ui = Script::new(&["2", "1", "sk-ant-secret", "3", "3"]);
            let picked = block(setup(home, &mut ui)).unwrap();
            assert_eq!(picked.model.as_deref(), Some("claude-sonnet-4-5"));
            assert!(
                !home.join("privacy.json").exists(),
                "skipping the privacy question leaves the setting alone"
            );
            // Skipping the safety questions keeps the defaults.
            let mut ui = Script::new(&["5", "1"]);
            safety(home, &mut ui).unwrap();
            assert!(config(home, "config.json").get("mode").is_none());
        });
    }

    #[test]
    fn the_names_model_is_offered_with_privacy_mode_and_not_asked_again() {
        with_home(|home| {
            let mut ui = Script::new(&["2", "1", "sk-ant-secret", "", "", "2"]);
            block(setup(home, &mut ui)).unwrap();
            assert!(ui.asked.iter().any(|a| a == "download"));
            assert_eq!(config(home, "privacy.json")["ml"], serde_json::json!({}));

            let mut ui = Script::new(&["2", "1", "sk-ant-secret", "", ""]);
            block(setup(home, &mut ui)).unwrap();
            assert!(
                !ui.asked.iter().any(|a| a.contains("names and places")),
                "once the model is set up, it isn't offered"
            );
        });
    }

    #[test]
    fn skipping_the_privacy_question_still_offers_the_names_model_when_privacy_is_on() {
        with_home(|home| {
            std::fs::write(home.join("privacy.json"), r#"{"enabled": true}"#).unwrap();
            let mut ui = Script::new(&["2", "1", "sk-ant-secret", "", "3", "1"]);
            block(setup(home, &mut ui)).unwrap();
            assert!(
                ui.asked.iter().any(|a| a.contains("names and places")),
                "asked: {:?}",
                ui.asked
            );
            assert!(!ui.asked.iter().any(|a| a == "download"));
        });
    }

    #[test]
    fn declining_privacy_mode_is_remembered() {
        with_home(|home| {
            let mut ui = Script::new(&["2", "1", "sk-ant-secret", "1", "2"]);
            let picked = block(setup(home, &mut ui)).unwrap();
            assert_eq!(picked.model.as_deref(), Some("claude-opus-4-5"));
            assert_eq!(config(home, "privacy.json")["enabled"], false);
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
    fn lumo_sets_its_small_model_for_helpers_without_overriding_a_choice() {
        with_home(|home| {
            let mut ui = Script::new(&[]);
            helper_models(home, &mut ui, &lumo()).unwrap();
            let saved = config(home, "config.json");
            assert_eq!(saved["subagent_model"], "lumo-lite");
            assert_eq!(saved["auto_model"], "lumo-lite");
            lumo_tools::config::edit(home, |c| {
                c.insert("subagent_model".into(), "lumo-max".into());
            })
            .unwrap();
            helper_models(home, &mut ui, &lumo()).unwrap();
            assert_eq!(config(home, "config.json")["subagent_model"], "lumo-max");
            assert!(ui.asked.is_empty(), "no question for Lumo");
        });
    }

    #[test]
    fn another_provider_may_name_a_cheaper_helper_model() {
        with_home(|home| {
            let picked = Picked {
                provider: "anthropic".into(),
                model: Some("claude-sonnet-4-5".into()),
            };
            let mut same = Script::new(&["1"]);
            helper_models(home, &mut same, &picked).unwrap();
            assert!(!home.join("config.json").exists());
            let mut cheaper = Script::new(&["2", "claude-haiku-4-5"]);
            helper_models(home, &mut cheaper, &picked).unwrap();
            let saved = config(home, "config.json");
            assert_eq!(saved["subagent_model"], "claude-haiku-4-5");
            assert_eq!(saved["auto_model"], "claude-haiku-4-5");
        });
    }

    #[test]
    fn the_careful_choice_is_saved_and_ask_leaves_the_default() {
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
        });
    }
}
