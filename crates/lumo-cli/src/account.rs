//! `lumo login`, `logout`, `whoami` and `sync`, and saving sessions to the account as they run.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result};
use lumo_auth::account::LoginOptions;
use lumo_auth::{Account, keys, plan, store, sync};
use lumo_core::{AgentHandle, Event, session};
use lumo_tui::commands::{Command, Commands, Out, Output, Running};
use tokio::sync::{Mutex, Notify, mpsc};

use crate::paint;

fn home() -> PathBuf {
    lumo_core::lumo_home()
}

/// The saved account, with tokens young enough for a whole run of inference.
pub async fn signed_in() -> Option<Account> {
    let home = home();
    let mut account = match store::load(&home) {
        Ok(a) => a?,
        Err(e) => {
            eprintln!("warning: {e:#}");
            return None;
        }
    };
    if lumo_auth::client_id_retired(&account.client_id) {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Ordering::Relaxed) {
            let e = paint::err();
            eprintln!(
                "{} {}",
                e.fg(paint::WARN, "!"),
                e.highlight(RETIRED_SIGN_IN)
            );
        }
        return None;
    }
    if let Err(e) = account.freshen(&home, Duration::from_secs(20 * 60)).await {
        if forget_ended(&home, &e) {
            eprintln!("{}", ended_notice());
            return None;
        }
        eprintln!(
            "warning: couldn't renew your Lumo session ({e:#}); run `owl login` if requests fail"
        );
    }
    let changed = match account.ensure_api_key(KEY_MARGIN_DAYS, false).await {
        Ok(changed) => changed,
        Err(e) if forget_ended(&home, &e) => {
            eprintln!("{}", ended_notice());
            return None;
        }
        Err(e) => {
            eprintln!(
                "note: couldn't make an API key for this machine ({e:#}); using your session for \
                 Lumo requests, and trying again tomorrow"
            );
            true
        }
    };
    if changed && let Err(e) = store::save(&home, &account) {
        eprintln!("warning: couldn't save your Lumo credentials ({e:#})");
    }
    Some(account)
}

/// If `e` says the session can't be renewed any more, forget the saved account, so later runs ask
/// to sign in instead of trying the dead session again, and say so.
fn forget_ended(home: &Path, e: &anyhow::Error) -> bool {
    if !lumo_auth::session_ended(e) {
        return false;
    }
    if let Err(err) = store::delete(home) {
        eprintln!("warning: couldn't remove the saved Lumo credentials ({err:#})");
    }
    true
}

fn ended_notice() -> &'static str {
    "Your Lumo session has ended, so this machine is signed out. Run `owl login` to sign in again."
}

/// Sign out on an error that ended the session, and say how to sign back in.
fn signed_out_if_ended<T>(result: Result<T>) -> Result<T> {
    result.map_err(|e| {
        if forget_ended(&home(), &e) {
            anyhow::anyhow!("{}", ended_notice())
        } else {
            e
        }
    })
}

/// Replace this machine's API key when it has less than this left.
const KEY_MARGIN_DAYS: i64 = 30;

const RETIRED_SIGN_IN: &str = "Owl now signs in to Proton as an app for your platform, so \
                               your saved sign-in no longer works. Sign in again with `owl login`.";

pub(crate) fn open_browser(url: &str) -> bool {
    let Some(url) = openable(url) else {
        return false;
    };
    let mut cmd = if cfg!(target_os = "macos") {
        std::process::Command::new("open")
    } else if cfg!(windows) {
        return shell_open(url.as_str());
    } else {
        std::process::Command::new("xdg-open")
    };
    cmd.arg(url.as_str())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Only web links: the openers also run programs and open files, and a sign-in link can come from
/// a remote MCP server's metadata. Plain http only to this machine (the hunt pages, local
/// servers), so a hostile server can't send the user to a page anyone on the network can alter.
fn openable(raw: &str) -> Option<url::Url> {
    let url = url::Url::parse(raw).ok()?;
    let loopback = match url.host()? {
        url::Host::Domain(host) => host.eq_ignore_ascii_case("localhost"),
        url::Host::Ipv4(ip) => ip.is_loopback(),
        url::Host::Ipv6(ip) => ip.is_loopback(),
    };
    match url.scheme() {
        "https" => Some(url),
        "http" if loopback => Some(url),
        _ => None,
    }
}

/// Not `cmd /C start`: cmd read `&` in the link as the start of another command, so the browser
/// got a truncated link and the rest ran as a command.
#[cfg(windows)]
fn shell_open(url: &str) -> bool {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (verb, file) = (wide("open"), wide(url));
    // SAFETY: both strings are NUL-terminated and outlive the call.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    // ShellExecuteW reports success with a value above 32.
    result as isize > 32
}

#[cfg(not(windows))]
fn shell_open(_: &str) -> bool {
    false
}

pub async fn login(no_browser: bool) -> Result<()> {
    print(login_lines(!no_browser && std::io::stdout().is_terminal()).await?)
}

/// Sign in, opening a browser if `browser` (else only printing the link to stderr), and say
/// how it went: the lines are for the caller to show, so `lumo acp`, whose stdout is the
/// protocol, can put them elsewhere.
pub async fn login_lines(browser: bool) -> Result<Vec<String>> {
    let e = paint::err();
    login_lines_with(browser, |say| match say {
        Say::Already(email) => eprintln!(
            "{}",
            e.dim(format!(
                "Already signed in as {email}; signing in again replaces it."
            ))
        ),
        Say::Link { url, opened } => {
            if opened {
                eprintln!(
                    "{} Opened your browser to sign in to Proton. If it didn't open, visit:",
                    e.fg(paint::ACCENT, "›")
                );
            } else {
                eprintln!(
                    "{} To sign in, open this link in a browser (on any device):",
                    e.fg(paint::ACCENT, "›")
                );
            }
            eprintln!("\n  {}\n", e.fg(paint::INFO, &url));
            eprintln!(
                "Waiting for you to finish signing in… {}",
                e.dim("(ctrl+c to cancel)")
            );
        }
    })
    .await
}

/// What a sign-in tells the person while it waits, for each front end to show its own way.
pub enum Say {
    Already(String),
    Link { url: String, opened: bool },
}

/// [`login_lines`], with what is said while waiting handed to `say` instead of printed.
pub async fn login_lines_with(browser: bool, say: impl Fn(Say)) -> Result<Vec<String>> {
    let home = home();
    let o = paint::out();
    if let Some((email, _)) = store::who(&home) {
        say(Say::Already(email));
    }
    let previous = store::load(&home).ok().flatten();
    let opts = LoginOptions::from_env()?;
    let account = lumo_auth::login(&opts, |url| {
        let opened = browser && open_browser(url);
        say(Say::Link {
            url: url.to_string(),
            opened,
        });
    })
    .await?;
    let mut account = account;
    // Signing in again keeps this machine's key; a different account's is revoked.
    if let Some(old) = previous
        && let Some(k) = old.api_key.clone()
    {
        if old.user_id == account.user_id && old.api_url == account.api_url {
            account.api_key = Some(k);
        } else {
            let _ = keys::delete(&old.api(), &k.id).await;
        }
    }
    let made = account.ensure_api_key(KEY_MARGIN_DAYS, true).await;
    let backend = store::save(&home, &account)?;
    let key_note = match made {
        Ok(_) => account.api_key.as_ref().map(|k| {
            o.highlight(&format!(
                "Lumo requests use an API key made for this machine (see `owl keys`), renewed \
                 before it expires on {}.",
                o.bold(date(k.expires))
            ))
        }),
        Err(err) => Some(format!(
            "{} Couldn't make an API key for this machine {}, so Lumo requests use your session.",
            o.fg(paint::WARN, "!"),
            o.dim(format!("({err:#})"))
        )),
    };
    let place = match backend {
        store::Backend::Keychain => "the macOS keychain".to_string(),
        store::Backend::File => store_file(&home),
    };
    let mut lines = vec![
        format!(
            "{} Signed in as {}.",
            o.fg(paint::OK, "✓"),
            o.fg(paint::ACCENT, o.bold(account.label()))
        ),
        o.dim(format!(
            "Sessions are now saved to your Lumo account with zero-access encryption, one Lumo \
             project per workspace. Your credentials are in {place}."
        )),
    ];
    lines.extend(key_note);
    Ok(lines)
}

/// `lumo login`: sign in, and say so now if the account can't use Lumo Code yet.
pub async fn login_command(no_browser: bool) -> Result<()> {
    login(no_browser).await?;
    if let Ok(Some(account)) = store::load(&home())
        && let Some(Err(e)) = check_plan(&account).await
    {
        let o = paint::out();
        let text = format!("{e:#}");
        let (first, rest) = text.split_once("\n\n").unwrap_or((&text, ""));
        println!("\n{} {}", o.fg(paint::WARN, "!"), o.highlight(first));
        if !rest.is_empty() {
            println!("\n{}", o.highlight(rest));
        }
    }
    Ok(())
}

/// Stop without a plan that includes the Lumo API, or say what the plan is called. If the check
/// itself fails (offline, say), the run goes ahead with no name, and the API has the last word.
pub async fn require_plan(account: &Account) -> Result<Option<String>> {
    check_plan(account).await.transpose()
}

/// `None` if the plan couldn't be checked; otherwise its name, or an error saying how to get a
/// plan with the Lumo API, or to use another provider.
async fn check_plan(account: &Account) -> Option<Result<String>> {
    let api = account.api_in(&home());
    let current = tokio::time::timeout(Duration::from_secs(10), plan::plan(&api))
        .await
        .ok()?
        .ok()?;
    let account_url = lumo_auth::fork::account_url(&account.api_url)
        .unwrap_or_else(|_| "https://account.proton.me".into());
    Some(match current {
        plan::Plan::Paid(name) => Ok(name),
        other => Err(anyhow::anyhow!(
            "{}\n\n{}",
            plan::upgrade_message(&other, &account_url, account.label()).unwrap_or_default(),
            crate::onboarding::OWN_KEY_HINT
        )),
    })
}

fn store_file(home: &Path) -> String {
    home.join("credentials.json").display().to_string()
}

fn print(lines: Vec<String>) -> Result<()> {
    for l in lines {
        println!("{l}");
    }
    Ok(())
}

pub async fn logout() -> Result<()> {
    print(logout_lines().await?)
}

/// Revoke this machine's key, end the session, and forget the credentials.
pub async fn logout_lines() -> Result<Vec<String>> {
    let home = home();
    // Events recorded with this account's consent never go out with another account's.
    lumo_telemetry::forget(&home);
    let Ok(Some(account)) = store::load(&home) else {
        store::delete(&home)?;
        return Ok(vec!["Not signed in.".into()]);
    };
    let mut out = Vec::new();
    if let Some(k) = &account.api_key
        && let Err(e) = keys::delete(&account.api(), &k.id).await
    {
        out.push(format!(
            "Couldn't revoke this machine's API key ({e:#}); delete it in the Lumo web app."
        ));
    }
    if let Err(e) = account.api().delete("core/v4/auth").await {
        out.push(format!(
            "Couldn't end the session on Proton's side ({e:#}); it expires on its own."
        ));
    }
    store::delete(&home)?;
    out.insert(
        0,
        format!(
            "Signed out of {}. Sessions stay on this machine only from now on.",
            account.label()
        ),
    );
    Ok(out)
}

pub fn whoami() -> Result<()> {
    print(whoami_lines())
}

pub fn whoami_lines() -> Vec<String> {
    let home = home();
    let Some((email, api)) = store::who(&home) else {
        // Not signed in is a normal way to use Owl: your own key needs no account.
        let mut out = vec!["Not signed in.".to_string()];
        if std::env::var("LUMO_API_KEY").is_ok_and(|k| !k.is_empty()) {
            out.push("  LUMO_API_KEY is set, so Lumo requests use that key.".into());
        }
        out.push(
            "  Owl works without an account when you use your own key: run `owl setup`.".into(),
        );
        out.push("  To use Lumo, or to save sessions to your Lumo account, run `owl login`.".into());
        return out;
    };
    let mut out = vec![email];
    if lumo_auth::api_url().ok().as_ref() != Some(&api) {
        out.push(format!("  environment: {api}"));
    }
    if let Ok(Some(a)) = store::load(&home) {
        if lumo_auth::client_id_retired(&a.client_id) {
            out.push(
                "  sign in again with `owl login`: this sign-in is from an older Lumo Code".into(),
            );
            return out;
        }
        let now = (lumo_auth::time::now_ms() / 1000) as i64;
        out.push(match a.api_key.as_ref().filter(|k| k.usable(now)) {
            Some(k) => format!(
                "  Lumo requests use this machine's API key, until {}",
                date(k.expires)
            ),
            None => "  Lumo requests use your session (no API key for this machine)".into(),
        });
    }
    out
}

fn date(unix_secs: i64) -> String {
    lumo_auth::time::iso(unix_secs.max(0) as u64 * 1000)[..10].to_string()
}

fn tokens_short(n: u64) -> String {
    match n {
        1_000_000.. => format!("{:.1}M", n as f64 / 1e6),
        1_000.. => format!("{:.1}k", n as f64 / 1e3),
        _ => n.to_string(),
    }
}

/// The saved account with fresh tokens. Prints nothing, so it's safe inside the UI.
async fn keys_account() -> Result<(Account, lumo_auth::Api)> {
    let home = home();
    let mut account = store::load(&home)?.context("not signed in; run `owl login` first")?;
    if lumo_auth::client_id_retired(&account.client_id) {
        anyhow::bail!("{RETIRED_SIGN_IN}");
    }
    signed_out_if_ended(account.freshen(&home, Duration::from_secs(5 * 60)).await)
        .context("couldn't renew your Lumo session")?;
    let api = account.api_in(&home);
    Ok((account, api))
}

/// Persist tokens a refresh replaced mid-command.
fn save_tokens(account: &mut Account, api: &lumo_auth::Api) -> Result<()> {
    if api.refreshed()
        && let Some(t) = api.tokens()
    {
        store::update_tokens(&home(), account, t)?;
    }
    Ok(())
}

pub async fn keys_list() -> Result<()> {
    print(keys_list_lines().await?)
}

pub async fn keys_list_lines() -> Result<Vec<String>> {
    signed_out_if_ended(keys_list_inner().await)
}

async fn keys_list_inner() -> Result<Vec<String>> {
    let (mut account, api) = keys_account().await?;
    let list = keys::list(&api).await?;
    let own = account.api_key.as_ref().map(|k| k.id.clone());
    if list.is_empty() {
        save_tokens(&mut account, &api)?;
        return Ok(vec![
            "No API keys. Create one with `keys create <name>`.".into(),
        ]);
    }
    let now_ms = lumo_auth::time::now_ms();
    let now = (now_ms / 1000) as i64;
    let to = lumo_auth::time::iso(now_ms)[..10].to_string();
    let from = lumo_auth::time::iso(now_ms.saturating_sub(29 * 86_400_000))[..10].to_string();
    let width = list
        .iter()
        .map(|k| k.name.chars().count())
        .max()
        .unwrap_or(4)
        .max(4);
    let mut out = vec![format!(
        "{:<width$}  {:<12}  {:<18}  {:>14}",
        "NAME", "CREATED", "EXPIRES", "LAST 30 DAYS"
    )];
    for k in &list {
        let status = if k.expires < now {
            "expired".to_string()
        } else {
            let days = (k.expires - now + 86_399) / 86_400;
            format!("in {days}d")
        };
        let usage = match keys::usage(&api, &k.id, &from, &to).await {
            Ok(u) => format!("{} tok, {} calls", tokens_short(u.tokens), u.calls),
            Err(_) => "?".into(),
        };
        out.push(format!(
            "{:<width$}  {:<12}  {:<18}  {:>14}{}",
            k.name,
            date(k.created),
            format!("{} ({status})", date(k.expires)),
            usage,
            if own.as_deref() == Some(k.id.as_str()) {
                "  ← lumo uses this one"
            } else {
                ""
            }
        ));
    }
    save_tokens(&mut account, &api)?;
    Ok(out)
}

pub struct Created {
    pub key: keys::ApiKey,
    pub secret: String,
    pub label: String,
}

pub async fn keys_create_key(name: &str, days: u64) -> Result<Created> {
    signed_out_if_ended(keys_create_inner(name, days).await)
}

async fn keys_create_inner(name: &str, days: u64) -> Result<Created> {
    let (mut account, api) = keys_account().await?;
    let now = (lumo_auth::time::now_ms() / 1000) as i64;
    let (key, secret) = keys::create(&api, name, days, now).await?;
    save_tokens(&mut account, &api)?;
    Ok(Created {
        key,
        secret,
        label: account.label().to_string(),
    })
}

pub fn created_heading(c: &Created) -> String {
    format!(
        "Created the API key “{}” for {}, expiring {}. It's shown only this once:",
        c.key.name,
        c.label,
        date(c.key.expires)
    )
}

pub async fn keys_create(name: &str, days: u64) -> Result<()> {
    let created = keys_create_key(name, days).await?;
    eprintln!("{}\n", created_heading(&created));
    let Created { key, secret, .. } = created;
    // Alone on stdout, so `export LUMO_API_KEY=$(lumo keys create ci)` works.
    println!("{secret}");
    if std::io::stdout().is_terminal() {
        eprintln!(
            "\nUse it with `export LUMO_API_KEY=<key>`, e.g. in CI. `owl keys delete {}` revokes it.",
            key.name
        );
    }
    Ok(())
}

pub async fn keys_delete(which: &str) -> Result<()> {
    print(keys_delete_lines(which).await?)
}

pub async fn keys_delete_lines(which: &str) -> Result<Vec<String>> {
    signed_out_if_ended(keys_delete_inner(which).await)
}

async fn keys_delete_inner(which: &str) -> Result<Vec<String>> {
    let (mut account, api) = keys_account().await?;
    let list = keys::list(&api).await?;
    let matches: Vec<_> = list
        .iter()
        .filter(|k| k.id == which || k.name == which)
        .collect();
    let key = match matches.as_slice() {
        [k] => *k,
        [] => anyhow::bail!("no API key named “{which}” (see `owl keys`)"),
        _ => anyhow::bail!("several API keys are named “{which}”; delete one in the Lumo web app"),
    };
    keys::delete(&api, &key.id).await?;
    save_tokens(&mut account, &api)?;
    let mut out = vec![format!("Deleted the API key “{}”.", key.name)];
    if account.api_key.as_ref().is_some_and(|k| k.id == key.id) {
        account.api_key = None;
        store::save(&home(), &account)?;
        out.push(
            "That was this machine's key, so an Owl that's running with it can't reach Lumo any \
             more; Owl makes a new one next time it starts."
                .into(),
        );
    }
    Ok(out)
}

fn replaced_notice(o: &sync::Outcome) -> String {
    match o.replaced {
        Some(sync::Replaced::Project) => format!(
            "The Lumo project for this folder was deleted, so this session is being saved again \
             in a new project, “{}”. To stop saving sessions, run lumo with --no-sync.",
            o.project
        ),
        _ => format!(
            "This session's conversation was deleted in Lumo, so it's being saved again as a new \
             one in “{}”. To stop saving sessions, run lumo with --no-sync.",
            o.project
        ),
    }
}

/// Save every session in this workspace that has unsaved turns.
pub async fn sync_all(root: &Path) -> Result<()> {
    let mut account = signed_in()
        .await
        .context("not signed in; run `owl login` first")?;
    let api = account.api_in(&home());
    let (mut sessions, mut messages, mut failed) = (0, 0, 0);
    let mut project = sync::project_name(root);
    for s in session::list(root) {
        let entries = session::read_entries(&s.path)?;
        match sync::sync_session(&api, &account, &home(), root, &entries, false).await {
            Ok(o) => {
                if o.replaced.is_some() {
                    eprintln!("{}: {}", &s.id[..8], replaced_notice(&o));
                }
                project = o.project;
                if o.messages > 0 {
                    sessions += 1;
                    messages += o.messages;
                }
            }
            Err(e) if forget_ended(&home(), &e) => anyhow::bail!("{}", ended_notice()),
            Err(e) => {
                failed += 1;
                eprintln!("{}: {e:#}", &s.id[..8]);
            }
        }
    }
    if let Some(t) = api.tokens() {
        store::update_tokens(&home(), &mut account, t)?;
    }
    println!(
        "Saved {messages} message(s) from {sessions} session(s) to the Lumo project “{project}”{}.",
        if failed > 0 {
            format!("; {failed} failed")
        } else {
            String::new()
        }
    );
    Ok(())
}

/// Saves the running session as it goes (the conversation and prompt once the model is called
/// with it, each reply when its turn ends), and reports how that's going as notices.
pub struct Syncer {
    account: Mutex<Account>,
    api: lumo_auth::Api,
    root: PathBuf,
    path: std::sync::Mutex<Option<PathBuf>>,
    kick: Notify,
    busy: Mutex<()>,
    stopped: AtomicBool,
    /// A turn is under way, so its reply isn't ready to save.
    running: AtomicBool,
}

impl Syncer {
    /// Put a syncer between the engine and the front end.
    pub fn attach(account: Account, root: &Path, handle: &mut AgentHandle) -> Arc<Self> {
        let api = account.api_in(&home());
        let me = Arc::new(Self {
            account: Mutex::new(account),
            api,
            root: root.to_path_buf(),
            path: Default::default(),
            kick: Notify::new(),
            busy: Mutex::new(()),
            stopped: AtomicBool::new(false),
            running: AtomicBool::new(false),
        });
        let (tx, rx) = mpsc::unbounded_channel();
        let mut events = std::mem::replace(&mut handle.events, rx);
        let tap = me.clone();
        // Weak, so the front end still sees the stream end when the engine stops.
        let notices = tx.downgrade();
        tokio::spawn(async move {
            while let Some(ev) = events.recv().await {
                match &ev {
                    Event::Session { info } => *tap.path.lock().unwrap() = Some(info.path.clone()),
                    Event::User { .. } => tap.running.store(true, Ordering::SeqCst),
                    Event::AssistantStart => tap.kick.notify_one(),
                    Event::Idle => {
                        tap.running.store(false, Ordering::SeqCst);
                        tap.kick.notify_one();
                    }
                    _ => {}
                }
                if tx.send(ev).is_err() {
                    break;
                }
            }
        });
        let worker = me.clone();
        tokio::spawn(async move {
            let (mut announced, mut last_error) = (false, None::<String>);
            loop {
                worker.kick.notified().await;
                let message = match worker.run().await {
                    Ok(o) if o.replaced.is_some() => {
                        announced = true;
                        last_error = None;
                        Some(replaced_notice(&o))
                    }
                    Ok(o) if o.messages > 0 && !announced => {
                        announced = true;
                        last_error = None;
                        let who = worker.account.lock().await.label().to_string();
                        Some(format!(
                            "Saving to your Lumo account ({who}) in the project “{}”, zero-access encrypted.",
                            o.project
                        ))
                    }
                    Ok(_) => {
                        last_error = None;
                        None
                    }
                    Err(e) if lumo_auth::session_ended(&e) => {
                        // Retrying can't help: stop saving, sign out, and say so once.
                        worker.stopped.store(true, Ordering::SeqCst);
                        forget_ended(&home(), &e);
                        if let Some(tx) = notices.upgrade() {
                            let _ = tx.send(Event::Notice {
                                message: format!(
                                    "{} This session is no longer being saved to Lumo.",
                                    ended_notice()
                                ),
                            });
                        }
                        break;
                    }
                    Err(e) => {
                        let e = format!("{e:#}");
                        let fresh = last_error.as_deref() != Some(&e);
                        last_error = Some(e.clone());
                        fresh.then(|| format!("Couldn't save this session to Lumo ({e}); will retry as the session goes on."))
                    }
                };
                if let Some(message) = message {
                    let Some(tx) = notices.upgrade() else { break };
                    if tx.send(Event::Notice { message }).is_err() {
                        break;
                    }
                }
            }
        });
        me
    }

    async fn run(&self) -> Result<sync::Outcome> {
        let _one_at_a_time = self.busy.lock().await;
        if self.stopped.load(Ordering::SeqCst) {
            return Ok(Default::default());
        }
        let Some(path) = self.path.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
            return Ok(Default::default());
        };
        let entries = session::read_entries(&path)?;
        let running = self.running.load(Ordering::SeqCst);
        let mut account = self.account.lock().await;
        let out =
            sync::sync_session(&self.api, &account, &home(), &self.root, &entries, running).await;
        if self.api.refreshed()
            && let Some(t) = self.api.tokens()
        {
            store::update_tokens(&home(), &mut account, t)?;
        }
        out
    }

    /// Stop saving; returns once any save in flight is done, so it can't write credentials back.
    pub async fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        let _ = self.busy.lock().await;
    }

    /// One last save on the way out, bounded so a dead network can't hold up exit.
    pub async fn finish(&self) {
        if self.stopped.load(Ordering::SeqCst) {
            return;
        }
        match tokio::time::timeout(Duration::from_secs(15), self.run()).await {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => {
                eprintln!("Couldn't save the session to Lumo ({e:#}); `owl sync` retries.")
            }
            Err(_) => eprintln!("Saving to Lumo timed out; `owl sync` retries."),
        }
    }
}

const UI_COMMANDS: &[Command] = &[
    Command {
        name: "/login",
        args: "",
        help: "sign in to your Lumo account (opens the browser), or sign in again",
    },
    Command {
        name: "/whoami",
        args: "",
        help: "the Lumo account this machine is signed in to",
    },
    Command {
        name: "/keys",
        args: "[create <name> [days] | delete <name>]",
        help: "list, create or revoke your Lumo API keys",
    },
    Command {
        name: "/logout",
        args: "",
        help: "sign out and revoke this machine's API key",
    },
    Command {
        name: "/provider",
        args: "[remove <name>]",
        help: "the services Owl can use; remove one you added (/setup adds another)",
    },
];

const DEFAULT_KEY_DAYS: u64 = 90;

/// Account commands inside the UI: the same as `lumo whoami`, `lumo keys` and `lumo logout`.
pub struct UiCommands {
    /// The workspace, for `/plugins add` and the like.
    root: std::path::PathBuf,
    syncer: Option<Arc<Syncer>>,
    /// The running session reaches Lumo with the account's key or session.
    via_account: bool,
}

impl UiCommands {
    pub fn new(root: std::path::PathBuf, syncer: Option<Arc<Syncer>>, via_account: bool) -> Self {
        Self {
            root,
            syncer,
            via_account,
        }
    }
}

fn text(lines: Result<Vec<String>>) -> Output {
    lines
        .map(|l| l.into_iter().map(Out::Text).collect())
        .map_err(|e| format!("{e:#}"))
}

enum KeysAction {
    List,
    Create(String, u64),
    Delete(String),
}

fn keys_action(arg: &str) -> std::result::Result<KeysAction, String> {
    let mut words = arg.split_whitespace();
    let action = words.next();
    let rest: Vec<&str> = words.collect();
    match action {
        None | Some("list") => Ok(KeysAction::List),
        Some("create" | "new") => {
            let (name, days) = match rest.split_last() {
                Some((d, name)) if !name.is_empty() && d.parse::<u64>().is_ok() => {
                    (name.join(" "), d.parse().unwrap_or(DEFAULT_KEY_DAYS))
                }
                _ => (rest.join(" "), DEFAULT_KEY_DAYS),
            };
            if name.is_empty() {
                return Err("usage: /keys create <name> [days]".into());
            }
            Ok(KeysAction::Create(name, days))
        }
        Some("delete" | "rm" | "revoke") if !rest.is_empty() => {
            Ok(KeysAction::Delete(rest.join(" ")))
        }
        Some("delete" | "rm" | "revoke") => Err("usage: /keys delete <name>".into()),
        Some(other) => Err(format!(
            "unknown /keys action “{other}”; try /keys, /keys create <name> [days] or /keys delete <name>"
        )),
    }
}

impl Commands for UiCommands {
    fn list(&self) -> &[Command] {
        UI_COMMANDS
    }

    /// `/login` says the link at once and the result when sign-in is done, so it sends more than
    /// one message.
    fn run_streaming(
        &self,
        name: &str,
        _arg: &str,
        send: tokio::sync::mpsc::UnboundedSender<Output>,
    ) -> bool {
        if name != "/login" {
            return false;
        }
        tokio::spawn(async move {
            let said = send.clone();
            let result = login_lines_with(true, move |say| {
                let lines = match say {
                    Say::Already(email) => {
                        vec![format!(
                            "Already signed in as {email}; signing in again replaces it."
                        )]
                    }
                    Say::Link { url, opened } => vec![
                        if opened {
                            "Opened your browser to sign in to Proton. If it didn't open, visit:"
                        } else {
                            "To sign in, open this link in a browser (on any device):"
                        }
                        .to_string(),
                        url,
                        "Waiting for you to finish signing in…".into(),
                    ],
                };
                let _ = said.send(Ok(lines.into_iter().map(Out::Text).collect()));
            })
            .await;
            let mut lines = result;
            if let Ok(l) = &mut lines {
                l.push(
                    "A session that was already running keeps its old sign-in: exit and run \
                     `owl` again to use the new one."
                        .into(),
                );
            }
            let _ = send.send(text(lines));
        });
        true
    }

    fn run(&self, name: &str, arg: &str) -> Option<Running> {
        let running: Running = match name {
            "/whoami" => Box::pin(async { text(Ok(whoami_lines())) }),
            "/provider" => {
                let arg = arg.to_string();
                Box::pin(async move {
                    let home = lumo_core::lumo_home();
                    tokio::task::spawn_blocking(move || {
                        crate::onboarding::provider_admin(&home, &arg)
                    })
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|r| r)
                    .map(|l| l.into_iter().map(Out::Text).collect())
                })
            }
            // Also not in the menu: `/privacy deny ...` edits the always-hidden words.
            "/privacy" => {
                let (arg, root) = (arg.to_string(), self.root.clone());
                Box::pin(async move {
                    if arg.trim() == "download-model" {
                        return text(crate::privacy::download_in_session(&root).await);
                    }
                    let lines =
                        tokio::task::spawn_blocking(move || crate::privacy::deny_admin(&arg))
                            .await
                            .map_err(|e| e.to_string())
                            .and_then(|r| r.map_err(|e| format!("{e:#}")));
                    lines.map(|l| l.into_iter().map(Out::Text).collect())
                })
            }
            // Not in the menu (the built-in `/plugins` is): its add, remove, update, enable and
            // disable forms are handed here.
            "/plugins" => {
                let (root, arg) = (self.root.clone(), arg.to_string());
                Box::pin(async move {
                    let lines =
                        tokio::task::spawn_blocking(move || crate::plugin::admin(&root, &arg))
                            .await
                            .map_err(|e| e.to_string())
                            .and_then(|r| r.map_err(|e| format!("{e:#}")));
                    text(lines.map_err(anyhow::Error::msg))
                })
            }
            // Not in the menu's own list either: handed to the program's `schedule` command.
            "/schedule" => {
                let (root, arg) = (self.root.clone(), arg.to_string());
                Box::pin(async move {
                    let lines =
                        tokio::task::spawn_blocking(move || crate::schedule::admin(&root, &arg))
                            .await
                            .map_err(|e| e.to_string())
                            .and_then(|r| r.map_err(|e| format!("{e:#}")));
                    text(lines.map_err(anyhow::Error::msg))
                })
            }
            "/logout" => {
                let (syncer, via_account) = (self.syncer.clone(), self.via_account);
                Box::pin(async move {
                    if let Some(s) = &syncer {
                        s.stop().await;
                    }
                    let mut lines = logout_lines().await;
                    if via_account
                        && let Ok(l) = &mut lines
                        && l.first().is_some_and(|s| s != "Not signed in.")
                    {
                        l.push(
                            "This session reached Lumo through your account, so new messages \
                             will fail. Exit and run `owl` again, or `owl login` to sign back in."
                                .into(),
                        );
                    }
                    text(lines)
                })
            }
            "/keys" => match keys_action(arg) {
                Err(e) => Box::pin(async move { Err::<Vec<Out>, _>(e) }),
                Ok(KeysAction::List) => Box::pin(async { text(keys_list_lines().await) }),
                Ok(KeysAction::Delete(which)) => {
                    Box::pin(async move { text(keys_delete_lines(&which).await) })
                }
                Ok(KeysAction::Create(key_name, days)) => Box::pin(async move {
                    let c = keys_create_key(&key_name, days)
                        .await
                        .map_err(|e| format!("{e:#}"))?;
                    Ok::<_, String>(vec![
                        Out::Text(created_heading(&c)),
                        Out::Strong(c.secret.clone()),
                        Out::Text(format!(
                            "Use it with `export LUMO_API_KEY=<key>`, e.g. in CI. \
                             `/keys delete {}` revokes it.",
                            c.key.name
                        )),
                    ])
                }),
            },
            _ => return None,
        };
        Some(running)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    // The lock keeps other tests off `LUMO_HOME` for the whole test, awaits included.
    async fn a_sign_in_from_the_shared_client_id_counts_as_signed_out() {
        let home = lumo_tools::testing::test_home();
        // SAFETY: test_home holds the environment lock.
        unsafe {
            std::env::set_var("LUMO_CREDENTIALS", "file");
            std::env::remove_var("LUMO_CLIENT_ID");
        }
        let old = Account {
            user_id: "user".into(),
            email: "e@proton.me".into(),
            name: "e".into(),
            api_url: "https://lumo.proton.me/api".into(),
            client_id: "cli-lumo".into(),
            tokens: lumo_auth::Tokens {
                uid: "u".into(),
                access_token: "a".into(),
                refresh_token: "r".into(),
            },
            master_key: "bWs=".into(),
            signed_in_at: 1,
            refreshed_at: 1,
            api_key: None,
            api_key_failed_at: 0,
        };
        store::save(home.path(), &old).unwrap();

        assert!(signed_in().await.is_none());
        let Err(err) = keys_account().await else {
            panic!("`owl keys` used the old sign-in");
        };
        assert!(format!("{err:#}").contains("owl login"), "{err:#}");
        let who = whoami_lines();
        assert_eq!(who[0], "e@proton.me");
        assert!(who.iter().any(|l| l.contains("sign in again")), "{who:?}");
    }

    #[test]
    fn only_web_links_are_opened() {
        for url in [
            "file:///C:/Windows/System32/calc.exe",
            "file://server/share/tool.exe",
            r"C:\Windows\System32\calc.exe",
            "javascript:alert(1)",
            "not a url",
            "http://auth.example.com/authorize",
            "http://10.0.0.5/authorize",
        ] {
            assert!(!open_browser(url), "{url}");
        }
        for url in [
            "https://auth.example.com/authorize?x=1",
            "http://127.0.0.1:7878/#token=t",
            "http://localhost:3000/cb",
            "http://[::1]:9/",
        ] {
            assert!(openable(url).is_some(), "{url}");
        }
    }

    #[test]
    fn parses_keys_actions() {
        assert!(matches!(keys_action(""), Ok(KeysAction::List)));
        assert!(matches!(keys_action("list"), Ok(KeysAction::List)));
        assert!(matches!(keys_action("create ci"), Ok(KeysAction::Create(n, 90)) if n == "ci"));
        assert!(
            matches!(keys_action("create my laptop 30"), Ok(KeysAction::Create(n, 30)) if n == "my laptop")
        );
        assert!(matches!(keys_action("create 30"), Ok(KeysAction::Create(n, 90)) if n == "30"));
        assert!(keys_action("create").is_err());
        assert!(matches!(keys_action("delete ci"), Ok(KeysAction::Delete(n)) if n == "ci"));
        assert!(keys_action("delete").is_err());
        assert!(keys_action("frobnicate").is_err());
    }
}
