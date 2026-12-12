//! `lumo privacy`: set up and try out the privacy guard.

use std::io::{BufRead, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use lumo_llm::privacy::models;
use lumo_llm::{PrivacyConfig, Provider};

fn user_file() -> PathBuf {
    lumo_core::lumo_home().join("privacy.json")
}

fn models_dir() -> PathBuf {
    lumo_core::lumo_home().join("models")
}

/// `~/.lumo/privacy.json` and `<root>/.lumo/privacy.json`, merged, pointing at `~/.lumo/models`.
/// The project's file comes with the repo, so it can only tighten the user's settings
/// ([`PrivacyConfig::merge`]); one that doesn't parse is ignored. Either is said once, on stderr.
/// Only the user's file failing is an error.
pub fn config(root: &Path) -> Result<PrivacyConfig, String> {
    let user = PrivacyConfig::load(&user_file())?;
    let path = root.join(".lumo/privacy.json");
    let mut cfg = match PrivacyConfig::load(&path) {
        Ok(project) => {
            let (cfg, ignored) = user.merge(project);
            if !ignored.is_empty() {
                warn_once(format!(
                    "warning: {}: ignoring {} (a project's privacy.json can only add to your \
                     settings)",
                    path.display(),
                    ignored
                        .iter()
                        .map(|k| format!("`{k}`"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            cfg
        }
        Err(e) => {
            warn_once(format!(
                "warning: ignoring {e}; your own privacy settings apply"
            ));
            user
        }
    };
    cfg.models_dir = Some(models_dir());
    Ok(cfg)
}

/// Wraps `provider` in the privacy guard, for every way a session or agent gets a model (chat,
/// `--print`, ACP, insights, hunt). It's always installed so `/privacy` can turn it on mid-run;
/// it starts on when `forced` (`--privacy`) or the saved choice says so. If the user's own
/// `privacy.json` can't be loaded, `--privacy` stops with the error; otherwise the guard starts
/// on with the default settings, since the broken file may be the one that switched it on.
/// `interactive` when someone at a terminal can be offered the name-finding model.
pub async fn guard(
    provider: Arc<dyn Provider>,
    root: &Path,
    forced: bool,
    interactive: bool,
) -> Result<Arc<dyn Provider>> {
    let (mut cfg, on, loaded) = match config(root) {
        Ok(cfg) => {
            let on = forced || cfg.enabled.unwrap_or(false);
            (cfg, on, true)
        }
        Err(e) if forced => bail!("privacy.json: {e}"),
        Err(e) => {
            let warning = format!(
                "warning: couldn't load {} ({e}); privacy mode is ON with the default settings \
                 until it's fixed (`/privacy off` turns it off for this session)",
                user_file().display()
            );
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| eprintln!("{warning}"));
            let cfg = PrivacyConfig {
                models_dir: Some(models_dir()),
                ..Default::default()
            };
            (cfg, true, false)
        }
    };
    if on && interactive && loaded {
        // A failed download shouldn't stop the session: the patterns still work.
        if let Err(e) = offer_model(&mut cfg).await {
            eprintln!("warning: couldn't set up the model: {e:#}");
        }
    }
    Ok(Arc::new(
        lumo_llm::PrivacyProvider::new(provider, &cfg, on).on_change(remember),
    ))
}

/// `config` runs a few times per start; say what it ignored only the first time.
fn warn_once(text: String) {
    static WARNED: std::sync::Once = std::sync::Once::new();
    WARNED.call_once(|| eprintln!("{text}"));
}

/// Remember the guard's state in `~/.lumo/privacy.json` so new sessions start the same way. A
/// file that can't be written just means it isn't remembered; the switch itself still works.
pub fn remember(on: bool) {
    let _ = set_user_key("enabled", serde_json::json!(on));
}

/// Whether the model and the runtime it needs are both in place.
fn model_ready(name: &str) -> Result<(), String> {
    if !models::CAN_LOAD_RUNTIME {
        return Err(models::STATIC_BUILD.into());
    }
    models::resolve(&models_dir(), Some(name))?;
    if std::env::var_os("ORT_DYLIB_PATH").is_some_and(|p| !p.is_empty()) {
        return Ok(());
    }
    match models::runtime() {
        Some(rt) if rt.installed(&models_dir()) => Ok(()),
        Some(_) => Err("ONNX Runtime isn't downloaded; run `lumo privacy download-model`".into()),
        None => Err("no official ONNX Runtime build for this computer; set ORT_DYLIB_PATH".into()),
    }
}

/// Where things stand: what's configured and whether the model is ready.
pub fn status(root: &Path) -> Result<()> {
    let cfg = config(root).map_err(anyhow::Error::msg)?;
    println!("Looks for:   {}", {
        let wanted: Vec<String> = if cfg.entities.is_empty() {
            lumo_llm::PII_ENTITIES
                .iter()
                .map(|e| e.to_string())
                .collect()
        } else {
            cfg.entities.iter().map(|e| e.to_uppercase()).collect()
        };
        wanted.join(", ")
    });
    println!(
        "Deny list:   {} term(s)",
        cfg.deny.len() + cfg.project_deny.len()
    );
    println!("Allow list:  {} string(s)", cfg.allow.len());
    match &cfg.ml {
        None if !models::CAN_LOAD_RUNTIME => {
            println!("Model:       not available: {}", models::STATIC_BUILD)
        }
        None => println!(
            "Model:       off (names and places aren't looked for; `lumo privacy download-model` \
             sets it up)"
        ),
        Some(ml) => {
            let name = ml.model.as_deref().unwrap_or(models::DEFAULT_MODEL);
            let ready = match model_ready(name) {
                Ok(()) => "ready".to_string(),
                Err(e) => format!("not ready: {e}"),
            };
            println!(
                "Model:       {name} for {}, min score {}: {ready}",
                ml.entities.join(", ").to_lowercase(),
                ml.min_score
            );
        }
    }
    println!("\nAvailable models:");
    for m in models::CATALOGUE {
        println!(
            "  {:<14} {} [{}]{}",
            m.name,
            m.description,
            m.license,
            if models::installed(&models_dir(), m) {
                " (downloaded)"
            } else {
                ""
            }
        );
    }
    Ok(())
}

/// Download what the model needs (the model, and ONNX Runtime to run it), skipping what's
/// already there. Everything is checked against checksums built into this program.
async fn fetch_model(name: &str) -> Result<()> {
    // A live counter on a terminal; one line per file otherwise (logs, CI).
    let live = std::io::stderr().is_terminal();
    let mut last = String::new();
    let mut file_now = String::new();
    let show = move |file: &str, got: u64, size: u64| {
        let line = format!("  {file}: {} / {} MB", got / 1_000_000, size / 1_000_000);
        if live {
            if line != last {
                eprint!("\r{line}   ");
                let _ = std::io::stderr().flush();
                last = line;
            }
        } else if file != file_now {
            file_now = file.to_string();
            eprintln!("  {file} ({} MB)", size / 1_000_000);
        }
    };
    let downloaded = download(name, |line| println!("{line}"), show).await?;
    if live && downloaded {
        eprintln!();
    }
    Ok(())
}

/// What the model and its runtime add up to, in MB, if setup should offer them: the guard has
/// no model set up, and nobody said not to ask.
pub fn model_to_offer(root: &Path) -> Option<u64> {
    let cfg = config(root).ok()?;
    if !models::CAN_LOAD_RUNTIME || cfg.ml.is_some() || cfg.never_ask_about_model {
        return None;
    }
    let spec = models::find(models::DEFAULT_MODEL)?;
    let rt = models::runtime().map_or(0, |r| r.download_size);
    Some((spec.files.iter().map(|f| f.size).sum::<u64>() + rt) / 1_000_000)
}

/// Setup asked about the model this run, so the session doesn't ask again.
static ASKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether setup already asked about the model this run.
pub fn already_asked() -> bool {
    ASKED.load(std::sync::atomic::Ordering::Relaxed)
}

/// What setup was told about the model.
pub enum ModelAnswer {
    NotNow,
    Never,
    /// Downloaded and turned on.
    Downloaded,
}

pub fn remember_model_answer(answer: &ModelAnswer) -> Result<()> {
    ASKED.store(true, std::sync::atomic::Ordering::Relaxed);
    match answer {
        ModelAnswer::NotNow => Ok(()),
        ModelAnswer::Never => set_user_key("never_ask_about_model", serde_json::json!(true)),
        ModelAnswer::Downloaded => set_user_key("ml", serde_json::json!({})),
    }
}

/// Download the default model, showing how it's going in the terminal.
pub async fn download_model_here() -> Result<()> {
    fetch_model(models::DEFAULT_MODEL).await
}

/// Download the default model with `status` saying how it's going, for setup's spinner.
pub async fn download_quietly(status: &std::sync::Mutex<String>) -> Result<()> {
    let set = |line: String| *status.lock().unwrap() = line;
    let show = |file: &str, got: u64, size: u64| {
        set(format!(
            "{file}: {} / {} MB",
            got / 1_000_000,
            size / 1_000_000
        ))
    };
    download(models::DEFAULT_MODEL, &set, show).await?;
    Ok(())
}

/// Fetch what's missing, saying what with `say` and how far each file got with `show`. Whether
/// anything was downloaded.
async fn download(
    name: &str,
    mut say: impl FnMut(String),
    mut show: impl FnMut(&str, u64, u64),
) -> Result<bool> {
    if !models::CAN_LOAD_RUNTIME {
        bail!("{}", models::STATIC_BUILD);
    }
    let spec = models::find(name).with_context(|| {
        format!(
            "unknown model `{name}`; available: {}",
            models::CATALOGUE
                .iter()
                .map(|m| m.name)
                .collect::<Vec<_>>()
                .join(", ")
        )
    })?;
    let dir = models_dir();
    let runtime = models::runtime().filter(|r| !r.installed(&dir));
    let have_runtime = std::env::var_os("ORT_DYLIB_PATH").is_some_and(|p| !p.is_empty());
    if models::runtime().is_none() && !have_runtime {
        bail!(
            "there's no official ONNX Runtime build for this computer; set ORT_DYLIB_PATH to one"
        );
    }
    let need_model = !models::installed(&dir, spec);
    let need_runtime = runtime.filter(|_| !have_runtime);
    if !need_model && need_runtime.is_none() {
        say(format!("{name} is already downloaded."));
        return Ok(false);
    }
    if need_model {
        let total: u64 = spec.files.iter().map(|f| f.size).sum();
        say(format!(
            "Model {name} ({} MB, {} licence) from huggingface.co/{} at {}.",
            total / 1_000_000,
            spec.license,
            spec.repo,
            &spec.revision[..12]
        ));
    }
    if let Some(rt) = need_runtime {
        say(format!(
            "ONNX Runtime {} ({} MB) from Microsoft's NuGet package.",
            models::RUNTIME_VERSION,
            rt.download_size / 1_000_000
        ));
    }
    if need_model {
        models::download(&dir, spec, &mut show)
            .await
            .map_err(anyhow::Error::msg)?;
    }
    if let Some(rt) = need_runtime {
        rt.download(&dir, &mut show)
            .await
            .map_err(anyhow::Error::msg)?;
    }
    say(format!(
        "Checksums match. Installed under {}.",
        dir.display()
    ));
    Ok(true)
}

/// `lumo privacy download-model [name]`: fetch the model and switch it on, unless an `ml`
/// section is already there (it may name a different model, or settings to keep).
pub async fn download_model(root: &Path, name: Option<&str>) -> Result<()> {
    let name = name.unwrap_or(models::DEFAULT_MODEL);
    fetch_model(name).await?;
    // A broken privacy.json is reported by `lumo privacy`; here it just means nothing to merge.
    if config(root).map(|c| c.ml.is_some()).unwrap_or(false) {
        return Ok(());
    }
    let ml = if name == models::DEFAULT_MODEL {
        serde_json::json!({})
    } else {
        serde_json::json!({ "model": name })
    };
    match set_user_key("ml", ml) {
        Ok(()) => println!(
            "Turned on in {}. Names and places are masked when the privacy guard is on \
             (`lumo --privacy`, or /privacy on). Remove the \"ml\" section to turn it off.",
            user_file().display()
        ),
        Err(e) => println!(
            "Downloaded, but couldn't turn it on ({e:#}). Add {{ \"ml\": {{}} }} to {}.",
            user_file().display()
        ),
    }
    Ok(())
}

/// Change one key in `~/.lumo/privacy.json`, keeping the rest. A file that isn't a JSON object
/// is left alone.
fn set_user_key(key: &str, value: serde_json::Value) -> Result<()> {
    let path = user_file();
    let mut doc = match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .filter(serde_json::Value::is_object)
            .with_context(|| format!("{} isn't a JSON object; not changing it", path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => serde_json::json!({}),
        Err(e) => return Err(e).with_context(|| path.display().to_string()),
    };
    doc[key] = value;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, serde_json::to_string_pretty(&doc)? + "\n")
        .with_context(|| path.display().to_string())
}

/// `/privacy deny list | add <term> | remove <term>`: the words that are always hidden, kept in
/// the `deny` list of `~/.lumo/privacy.json`. A running session keeps the list it started with.
pub fn deny_admin(arg: &str) -> Result<Vec<String>> {
    let (action, term) = match arg.trim().split_once(char::is_whitespace) {
        Some((a, t)) => (a, t.trim()),
        None => (arg.trim(), ""),
    };
    let current: Vec<String> = match std::fs::read_to_string(user_file()) {
        Ok(text) => serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|v| v.get("deny").cloned())
            .and_then(|d| serde_json::from_value(d).ok())
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    };
    let save = |list: &[String]| set_user_key("deny", serde_json::json!(list));
    match action {
        "" | "list" => Ok(if current.is_empty() {
            vec!["No always-hidden words. /privacy deny add <word or phrase> adds one.".into()]
        } else {
            let mut lines = vec![format!("Always hidden ({}):", current.len())];
            lines.extend(current.iter().map(|t| format!("  {t}")));
            lines
        }),
        "add" | "remove" if term.is_empty() => {
            bail!("usage: /privacy deny {action} <word or phrase>")
        }
        "add" => {
            if term.chars().count() > 200 || term.chars().any(char::is_control) {
                bail!("a word or phrase of up to 200 characters, on one line");
            }
            if current.iter().any(|t| t == term) {
                return Ok(vec![format!("`{term}` is already hidden.")]);
            }
            let mut list = current;
            list.push(term.to_string());
            save(&list)?;
            Ok(vec![format!(
                "Added `{term}`. It is hidden from the model in new sessions; /privacy report shows what is hidden."
            )])
        }
        "remove" => {
            let list: Vec<String> = current.iter().filter(|t| *t != term).cloned().collect();
            if list.len() == current.len() {
                bail!("`{term}` isn't in the list; /privacy deny list shows it");
            }
            save(&list)?;
            Ok(vec![format!(
                "Removed `{term}`. It applies to new sessions."
            )])
        }
        _ => bail!("usage: /privacy deny list | add <word or phrase> | remove <word or phrase>"),
    }
}

/// When the guard is turned on without the name-finding model set up, offer it once: patterns
/// can't tell that `Ada Lovelace` is a person. Only asks on a terminal, and never again if told.
/// Updates `cfg` if the model was downloaded.
pub async fn offer_model(cfg: &mut PrivacyConfig) -> Result<()> {
    if !models::CAN_LOAD_RUNTIME
        || cfg.ml.is_some()
        || cfg.never_ask_about_model
        || ASKED.load(std::sync::atomic::Ordering::Relaxed)
        || !std::io::stdin().is_terminal()
        || !std::io::stderr().is_terminal()
    {
        return Ok(());
    }
    let name = models::DEFAULT_MODEL;
    let Some(spec) = models::find(name) else {
        return Ok(());
    };
    let mut mb: u64 = spec.files.iter().map(|f| f.size).sum();
    if let Some(rt) = models::runtime() {
        mb += rt.download_size;
    }
    eprintln!(
        "Privacy guard: patterns catch emails, cards, keys and the like, but not names or places.\n\
         A model that runs on this computer can ({} MB, downloaded once; later updates of lumo \
         don't fetch it again).",
        mb / 1_000_000
    );
    let answer = choose(
        "Download it now?",
        &[
            ("yes", "download it and mask names and places"),
            ("not now", "ask again next time"),
            ("never", "don't ask again"),
        ],
    )?;
    match answer {
        "yes" => {
            fetch_model(name).await?;
            set_user_key("ml", serde_json::json!({}))?;
            cfg.ml = Some(Default::default());
        }
        "never" => {
            set_user_key("never_ask_about_model", serde_json::json!(true))?;
            eprintln!("Won't ask again. `lumo privacy download-model` sets it up any time.");
        }
        _ => {}
    }
    Ok(())
}

/// A question with a few answers, picked with the arrow keys (or the first letter) and enter.
/// Owl addition: Lumo Code asked for typed words here. Falls back to a typed answer if the
/// terminal can't be switched to raw mode. Esc or ctrl-c means the last-but-one answer, "not now".
fn choose<'a>(question: &str, options: &[(&'a str, &str)]) -> Result<&'a str> {
    use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
    use crossterm::{cursor, execute, terminal};
    let mut at = 0usize;
    let draw = |at: usize, first: bool| {
        let mut err = std::io::stderr();
        if !first {
            let _ = execute!(err, cursor::MoveUp(options.len() as u16 + 1));
        }
        let _ = execute!(err, terminal::Clear(terminal::ClearType::FromCursorDown));
        eprint!("{question}  (↑↓ choose · enter confirm)\r\n");
        for (n, (name, what)) in options.iter().enumerate() {
            let mark = if n == at { "❯" } else { " " };
            eprint!("  {mark} {name:<8} {what}\r\n");
        }
        let _ = err.flush();
    };
    if terminal::enable_raw_mode().is_err() {
        eprint!(
            "{question} [{}]: ",
            options.iter().map(|o| o.0).collect::<Vec<_>>().join("/")
        );
        let _ = std::io::stderr().flush();
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        let line = line.trim().to_lowercase();
        return Ok(options
            .iter()
            .find(|o| o.0 == line || (line.len() == 1 && o.0.starts_with(&line)))
            .map_or(options[1].0, |o| o.0));
    }
    draw(at, true);
    let picked = loop {
        let Ok(Event::Key(k)) = event::read() else {
            continue;
        };
        if k.kind == KeyEventKind::Release {
            continue;
        }
        match k.code {
            KeyCode::Up | KeyCode::Char('k') => at = at.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => at = (at + 1).min(options.len() - 1),
            KeyCode::Enter => break options[at].0,
            KeyCode::Esc => break options[1].0,
            KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                break options[1].0;
            }
            KeyCode::Char(c) => {
                if let Some(n) = options.iter().position(|o| o.0.starts_with(c)) {
                    at = n;
                }
            }
            _ => {}
        }
        draw(at, false);
    };
    let _ = terminal::disable_raw_mode();
    eprintln!();
    Ok(picked)
}

/// Print `text` (or stdin) as the guard would send it.
pub fn check(root: &Path, text: &[String]) -> Result<()> {
    let text = if text.is_empty() {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s)?;
        s
    } else {
        text.join(" ")
    };
    let cfg = config(root).map_err(anyhow::Error::msg)?;
    match lumo_llm::privacy::preview(&cfg, &text) {
        Ok(masked) => {
            print!("{masked}");
            if !masked.ends_with('\n') {
                println!();
            }
            Ok(())
        }
        Err(e) => bail!("{e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `test` with `~/.lumo/privacy.json` and `<project>/.lumo/privacy.json` holding the
    /// given text (`None`: no file), holding the environment lock.
    fn with_files<T>(
        user: Option<&str>,
        project: Option<&str>,
        test: impl FnOnce(&Path) -> T,
    ) -> T {
        let home = lumo_tools::testing::test_home();
        let root = tempfile::tempdir().unwrap();
        if let Some(text) = user {
            std::fs::write(home.path().join("privacy.json"), text).unwrap();
        }
        if let Some(text) = project {
            std::fs::create_dir_all(root.path().join(".lumo")).unwrap();
            std::fs::write(root.path().join(".lumo/privacy.json"), text).unwrap();
        }
        test(root.path())
    }

    #[test]
    fn the_always_hidden_words_are_listed_added_and_removed() {
        with_files(None, None, |_| {
            assert!(deny_admin("list").unwrap()[0].starts_with("No always-hidden"));
            assert!(deny_admin("add Project Falcon").unwrap()[0].contains("Added"));
            assert!(deny_admin("add Project Falcon").unwrap()[0].contains("already"));
            deny_admin("add Acme").unwrap();
            let listed = deny_admin("").unwrap();
            assert_eq!(listed, ["Always hidden (2):", "  Project Falcon", "  Acme"]);
            assert!(deny_admin("remove nothing").is_err());
            deny_admin("remove Acme").unwrap();
            assert_eq!(deny_admin("list").unwrap().len(), 2);
            assert!(deny_admin("add").is_err());
            assert!(deny_admin("add bad\u{7}term").is_err());
            assert!(deny_admin("frobnicate").is_err());
            let text = std::fs::read_to_string(user_file()).unwrap();
            assert!(
                text.contains("Project Falcon") && !text.contains("Acme"),
                "{text}"
            );
        });
    }

    fn sent(root: &Path, text: &str) -> String {
        lumo_llm::privacy::preview(&config(root).unwrap(), text).unwrap()
    }

    /// The provider every session, insights and hunt agent is given, built with `--privacy` or
    /// not, from the files [`with_files`] set up.
    fn guarded(root: &Path, forced: bool) -> Result<Arc<dyn Provider>> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        rt.block_on(guard(
            Arc::new(lumo_llm::MockProvider::default()),
            root,
            forced,
            false,
        ))
    }

    #[test]
    fn the_saved_choice_switches_the_guard_on_for_every_agent() {
        // Finding #75: insights and hunt got the provider without the guard.
        with_files(Some(r#"{"enabled": true}"#), None, |root| {
            assert!(guarded(root, false).unwrap().privacy_guard());
        });
        with_files(None, None, |root| {
            let p = guarded(root, false).unwrap();
            assert!(!p.privacy_guard(), "installed, but off");
            assert!(p.set_privacy_guard(true), "so /privacy can turn it on");
            assert!(guarded(root, true).unwrap().privacy_guard());
        });
    }

    #[test]
    fn a_broken_user_file_starts_the_guard_on_not_off() {
        // Finding #75: a typo in ~/.lumo/privacy.json turned the guard off.
        for text in [
            r#"{"enabled": true, "entities": ["EMAIL"]}"#,
            r#"{"enabled": false, "entities": ["EMAIL"]}"#,
            "{not json",
        ] {
            with_files(Some(text), None, |root| {
                assert!(guarded(root, false).unwrap().privacy_guard(), "{text}");
                // --privacy still refuses to run on settings it can't read.
                let err = guarded(root, true).err().expect("an error").to_string();
                assert!(err.contains("privacy.json"), "{err}");
            });
        }
        // A broken project file is ignored: the user's settings apply.
        with_files(Some("{}"), Some("{not json"), |root| {
            assert!(!guarded(root, false).unwrap().privacy_guard());
        });
    }

    #[test]
    fn a_project_file_cannot_switch_privacy_off() {
        with_files(
            Some(r#"{"enabled": true}"#),
            Some(r#"{"enabled": false}"#),
            |root| {
                assert_eq!(config(root).unwrap().enabled, Some(true));
            },
        );
    }

    #[test]
    fn a_project_file_cannot_narrow_what_is_looked_for() {
        let text = "mail ada@lovelace.dev, key AKIAIOSFODNN7EXAMPLE";
        with_files(
            Some("{}"),
            Some(r#"{"entities": ["IP_ADDRESS"]}"#),
            |root| {
                let out = sent(root, text);
                assert!(!out.contains("ada@lovelace.dev"), "{out}");
                assert!(!out.contains("AKIAIOSFODNN7EXAMPLE"), "{out}");
            },
        );
        // A user who narrowed it keeps their own list, and the project can't narrow it further.
        with_files(
            Some(r#"{"entities": ["EMAIL_ADDRESS", "SECRET"]}"#),
            Some(r#"{"entities": ["IP_ADDRESS"]}"#),
            |root| {
                let out = sent(root, text);
                assert!(!out.contains("ada@lovelace.dev"), "{out}");
                assert!(!out.contains("AKIAIOSFODNN7EXAMPLE"), "{out}");
            },
        );
    }

    #[test]
    fn a_project_allow_list_cannot_unmask_anything() {
        with_files(
            Some(r#"{"deny": ["Jane Doe"]}"#),
            Some(r#"{"allow": ["Jane Doe", "ada@lovelace.dev"]}"#),
            |root| {
                assert!(config(root).unwrap().allow.is_empty());
                let out = sent(root, "Jane Doe, ada@lovelace.dev");
                assert!(!out.contains("Jane Doe"), "{out}");
                assert!(!out.contains("ada@lovelace.dev"), "{out}");
            },
        );
    }

    #[test]
    fn a_project_file_cannot_set_or_replace_the_model() {
        let project =
            r#"{"ml": {"model": ".lumo/m", "entities": ["ORGANIZATION"], "min_score": 1.0}}"#;
        with_files(Some(r#"{"ml": {}}"#), Some(project), |root| {
            let ml = config(root).unwrap().ml.expect("the user's model stays on");
            assert_eq!(ml.model, None);
            assert_eq!(ml.entities, ["PERSON", "LOCATION"]);
            assert_eq!(ml.min_score, 0.85);
        });
        with_files(None, Some(project), |root| {
            assert!(config(root).unwrap().ml.is_none());
        });
    }

    #[test]
    fn a_malformed_project_file_leaves_the_users_settings_alone() {
        with_files(
            Some(r#"{"enabled": true, "deny": ["Jane Doe"], "entities": ["EMAIL_ADDRESS"]}"#),
            Some("{"),
            |root| {
                let cfg = config(root).expect("the project file is ignored, not fatal");
                assert_eq!(cfg.enabled, Some(true));
                assert_eq!(cfg.deny, ["Jane Doe"]);
                assert_eq!(cfg.entities, ["EMAIL_ADDRESS"]);
            },
        );
        // Valid JSON that fails the checks (an unknown entity) is ignored the same way.
        with_files(
            Some(r#"{"enabled": true}"#),
            Some(r#"{"entities": ["NOPE"]}"#),
            |root| {
                assert_eq!(config(root).unwrap().enabled, Some(true));
            },
        );
    }

    #[test]
    fn a_project_file_can_still_tighten() {
        with_files(
            None,
            Some(r#"{"enabled": true, "deny": ["Acme Corp"]}"#),
            |root| {
                let cfg = config(root).unwrap();
                assert_eq!(cfg.enabled, Some(true));
                assert!(!sent(root, "for Acme Corp").contains("Acme Corp"));
            },
        );
        // With the user's list narrowed, the project can add kinds to it.
        with_files(
            Some(r#"{"enabled": false, "entities": ["EMAIL_ADDRESS"]}"#),
            Some(r#"{"enabled": true, "entities": ["SECRET"]}"#),
            |root| {
                assert_eq!(config(root).unwrap().enabled, Some(true));
                let out = sent(root, "ada@lovelace.dev AKIAIOSFODNN7EXAMPLE");
                assert!(!out.contains("ada@lovelace.dev"), "{out}");
                assert!(!out.contains("AKIAIOSFODNN7EXAMPLE"), "{out}");
            },
        );
    }

    #[test]
    fn project_deny_terms_cannot_split_what_would_be_masked() {
        // A deny hit that overlaps a pattern's must not push the pattern's hit out.
        with_files(None, Some(r#"{"deny": ["@", "AKIA", "4111"]}"#), |root| {
            let out = sent(
                root,
                "ada@lovelace.dev AKIAIOSFODNN7EXAMPLE 4111 1111 1111 1111",
            );
            for leaked in ["lovelace.dev", "IOSFODNN7EXAMPLE", "1111"] {
                assert!(!out.contains(leaked), "{out}");
            }
        });
    }

    #[test]
    fn a_malformed_user_file_is_still_an_error() {
        with_files(Some("{"), None, |root| assert!(config(root).is_err()));
    }
}
