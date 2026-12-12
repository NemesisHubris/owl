//! Where a signed-in account lives between runs.
//!
//! `$LUMO_HOME/account.json` holds what isn't secret (who, which environment, where the secrets
//! are). The tokens and master key go to the macOS keychain, or elsewhere to
//! `$LUMO_HOME/credentials.json` readable only by the user. `LUMO_CREDENTIALS=file` forces the file.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::account::Account;

const SERVICE: &str = "me.proton.lumo-code";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    Keychain,
    File,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Meta {
    user_id: String,
    email: String,
    name: String,
    api_url: String,
    client_id: String,
    signed_in_at: u64,
    #[serde(default)]
    refreshed_at: u64,
    #[serde(default)]
    api_key_failed_at: u64,
    store: Backend,
}

#[derive(Serialize, Deserialize)]
struct Secrets {
    tokens: crate::Tokens,
    master_key: String,
    #[serde(default)]
    api_key: Option<crate::keys::OwnKey>,
}

fn meta_path(home: &Path) -> PathBuf {
    home.join("account.json")
}

fn file_path(home: &Path) -> PathBuf {
    home.join("credentials.json")
}

pub fn default_backend() -> Backend {
    let forced_file = std::env::var("LUMO_CREDENTIALS").is_ok_and(|v| v == "file");
    if cfg!(target_os = "macos") && !forced_file {
        Backend::Keychain
    } else {
        Backend::File
    }
}

/// Who is signed in, without touching the secrets.
pub fn who(home: &Path) -> Option<(String, String)> {
    let meta: Meta = serde_json::from_slice(&std::fs::read(meta_path(home)).ok()?).ok()?;
    Some((meta.email, meta.api_url))
}

pub fn save(home: &Path, account: &Account) -> Result<Backend> {
    let backend = default_backend();
    std::fs::create_dir_all(home)?;
    let secrets = serde_json::to_string(&Secrets {
        tokens: account.tokens.clone(),
        master_key: account.master_key.clone(),
        api_key: account.api_key.clone(),
    })?;
    match backend {
        Backend::Keychain => keychain::set(&account.user_id, &secrets)?,
        Backend::File => write_private(&file_path(home), secrets.as_bytes())?,
    }
    let meta = Meta {
        user_id: account.user_id.clone(),
        email: account.email.clone(),
        name: account.name.clone(),
        api_url: account.api_url.clone(),
        client_id: account.client_id.clone(),
        signed_in_at: account.signed_in_at,
        refreshed_at: account.refreshed_at,
        api_key_failed_at: account.api_key_failed_at,
        store: backend.clone(),
    };
    std::fs::write(meta_path(home), serde_json::to_vec_pretty(&meta)?)?;
    Ok(backend)
}

pub fn load(home: &Path) -> Result<Option<Account>> {
    let Ok(raw) = std::fs::read(meta_path(home)) else {
        return Ok(None);
    };
    let meta: Meta = serde_json::from_slice(&raw).context("account.json is not valid")?;
    // account.json isn't secret and anything can edit it; the tokens follow `api_url`.
    crate::proton_url(&meta.api_url).with_context(|| {
        format!(
            "account.json sends your session to {}; run `owl login` again",
            meta.api_url
        )
    })?;
    let secrets = match meta.store {
        Backend::Keychain => keychain::get(&meta.user_id)?,
        Backend::File => std::fs::read_to_string(file_path(home)).ok(),
    };
    let Some(secrets) = secrets else {
        bail!(
            "signed in as {}, but the saved credentials are missing; run `owl login`",
            meta.email
        );
    };
    let s: Secrets = serde_json::from_str(&secrets).context("saved credentials are not valid")?;
    Ok(Some(Account {
        user_id: meta.user_id,
        email: meta.email,
        name: meta.name,
        api_url: meta.api_url,
        client_id: meta.client_id,
        tokens: s.tokens,
        master_key: s.master_key,
        signed_in_at: meta.signed_in_at,
        refreshed_at: meta.refreshed_at,
        api_key: s.api_key,
        api_key_failed_at: meta.api_key_failed_at,
    }))
}

/// The saved account's tokens, for [`crate::Api::with_store`]: refreshes are saved as they
/// happen, and one another `lumo` did is picked up rather than ending the session. Does nothing
/// once signed out, so a refresh in flight can't bring deleted credentials back.
pub struct HomeStore(pub PathBuf);

impl crate::api::TokenStore for HomeStore {
    fn load(&self) -> Option<crate::Tokens> {
        load(&self.0).ok().flatten().map(|a| a.tokens)
    }

    fn save(&self, tokens: &crate::Tokens) -> Result<()> {
        match load(&self.0)? {
            Some(mut a) if a.tokens.uid == tokens.uid => {
                update_tokens(&self.0, &mut a, tokens.clone())
            }
            _ => Ok(()),
        }
    }
}

/// Keep refreshed tokens.
pub fn update_tokens(home: &Path, account: &mut Account, tokens: crate::Tokens) -> Result<()> {
    if account.tokens != tokens {
        account.tokens = tokens;
        account.refreshed_at = crate::time::now_ms();
        save(home, account)?;
    }
    Ok(())
}

pub fn delete(home: &Path) -> Result<()> {
    if let Ok(raw) = std::fs::read(meta_path(home))
        && let Ok(meta) = serde_json::from_slice::<Meta>(&raw)
        && meta.store == Backend::Keychain
    {
        keychain::delete(&meta.user_id)?;
    }
    for p in [meta_path(home), file_path(home)] {
        match std::fs::remove_file(&p) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    Ok(())
}

fn secrets_path(home: &Path) -> PathBuf {
    home.join("secrets.json")
}

fn secrets_file(home: &Path) -> std::collections::BTreeMap<String, String> {
    std::fs::read(secrets_path(home))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// A named secret of Lumo Code's own that isn't the account's (MCP sign-ins, say): in the
/// keychain on macOS, otherwise in `$LUMO_HOME/secrets.json`, readable only by the user.
pub fn secret_get(home: &Path, name: &str) -> Result<Option<String>> {
    match default_backend() {
        Backend::Keychain => keychain::get(&format!("secret:{name}")),
        Backend::File => Ok(secrets_file(home).remove(name)),
    }
}

pub fn secret_set(home: &Path, name: &str, value: &str) -> Result<()> {
    match default_backend() {
        Backend::Keychain => keychain::set(&format!("secret:{name}"), value),
        Backend::File => {
            let mut all = secrets_file(home);
            all.insert(name.to_string(), value.to_string());
            std::fs::create_dir_all(home)?;
            write_private(&secrets_path(home), &serde_json::to_vec_pretty(&all)?)
        }
    }
}

pub fn secret_delete(home: &Path, name: &str) -> Result<()> {
    match default_backend() {
        Backend::Keychain => keychain::delete(&format!("secret:{name}")),
        Backend::File => {
            let mut all = secrets_file(home);
            if all.remove(name).is_some() {
                write_private(&secrets_path(home), &serde_json::to_vec_pretty(&all)?)?;
            }
            Ok(())
        }
    }
}

/// Another app's secret, as it stored it: the macOS keychain, or the Secret Service on Linux;
/// `None` elsewhere. Only ever read: writing would change who may use the item and could lock
/// that app out of it.
pub fn foreign_keychain_get(service: &str, account: &str) -> Result<Option<String>> {
    if cfg!(target_os = "macos") {
        return keychain::get_raw(service, account);
    }
    #[cfg(target_os = "linux")]
    return secret_service::get(service, account);
    #[allow(unreachable_code)]
    Ok(None)
}

/// The Secret Service (GNOME Keyring, KWallet and the like) over D-Bus, as Lumo Desktop's
/// `keyring` crate uses it: items found by their `service` and `username` attributes. Not
/// `secret-tool`, which many distributions leave out, so a missing tool read as a missing secret.
#[cfg(target_os = "linux")]
mod secret_service {
    use anyhow::{Context, Result, anyhow};

    pub fn get(service: &str, account: &str) -> Result<Option<String>> {
        let (service, account) = (service.to_string(), account.to_string());
        // A thread and runtime of its own, so it can be called from async code and plain alike.
        std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(lookup(&service, &account))
        })
        .join()
        .map_err(|_| anyhow!("reading the Secret Service failed"))?
    }

    async fn lookup(service: &str, account: &str) -> Result<Option<String>> {
        use ::secret_service::{EncryptionType, SecretService};
        let ss = SecretService::connect(EncryptionType::Dh).await.context(
            "couldn't reach the Secret Service; is a keyring (GNOME Keyring, KWallet) running?",
        )?;
        let found = ss
            .search_items([("service", service), ("username", account)].into())
            .await
            .context("couldn't search the Secret Service")?;
        let item = match (found.unlocked.first(), found.locked.first()) {
            (Some(item), _) => item,
            (None, Some(item)) => {
                // As `secret-tool lookup` does: the keyring may ask for its password.
                item.unlock().await.context("the keyring stayed locked")?;
                item
            }
            (None, None) => return Ok(None),
        };
        let secret = item
            .get_secret()
            .await
            .context("couldn't read the secret")?;
        Ok(Some(String::from_utf8_lossy(&secret).into_owned()))
    }
}

fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    use std::io::Write;
    let tmp = path.with_extension("tmp");
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(&tmp)?;
    f.write_all(data)?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// The login keychain through `/usr/bin/security`. The secret goes in over stdin (`security -i`),
/// never on a command line other processes could read, and hex-encoded so it needs no quoting.
mod keychain {
    use std::io::Write;
    use std::process::{Command, Stdio};

    use anyhow::{Context, Result, bail};

    use super::SERVICE;

    /// `security -i` cuts each line it reads at about 4,000 characters, so a longer secret (an
    /// MCP server's OAuth tokens, say) is split over several items of this many hex digits. The
    /// first item then holds `CHUNKED` and how many parts follow, in `<account>#1`, `#2`, ….
    const CHUNK: usize = 3000;
    const CHUNKED: &str = "chunked:";

    fn quoted(s: &str) -> String {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
    }

    fn part(account: &str, i: usize) -> String {
        format!("{account}#{i}")
    }

    pub fn set(account: &str, secret: &str) -> Result<()> {
        let stale = parts(account);
        let encoded = hex::encode(secret);
        let mut items = vec![];
        if encoded.len() <= CHUNK {
            items.push((account.to_string(), encoded));
        } else {
            let chunks: Vec<&str> = (0..encoded.len())
                .step_by(CHUNK)
                .map(|i| &encoded[i..(i + CHUNK).min(encoded.len())])
                .collect();
            items.push((account.to_string(), format!("{CHUNKED}{}", chunks.len())));
            for (i, c) in chunks.iter().enumerate() {
                items.push((part(account, i + 1), c.to_string()));
            }
        }
        let mut child = Command::new("/usr/bin/security")
            .arg("-i")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .context("could not run /usr/bin/security to use the keychain")?;
        let mut script = String::new();
        for (account, value) in &items {
            script.push_str(&format!(
                "add-generic-password -U -s {} -a {} -l {} -w {}\n",
                quoted(SERVICE),
                quoted(account),
                quoted("Lumo Code"),
                value
            ));
        }
        (child.stdin.take())
            .context("could not write to /usr/bin/security")?
            .write_all(script.as_bytes())?;
        let out = child.wait_with_output()?;
        for i in items.len()..=stale {
            if i > 0 {
                remove(&part(account, i));
            }
        }
        if get(account).ok().flatten().as_deref() != Some(secret) {
            bail!(
                "could not save to the keychain: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(())
    }

    fn read(account: &str) -> Result<Option<String>> {
        let out = Command::new("/usr/bin/security")
            .args(["find-generic-password", "-s", SERVICE, "-a", account, "-w"])
            .stderr(Stdio::null())
            .output()
            .context("could not run /usr/bin/security to use the keychain")?;
        if !out.status.success() {
            return Ok(None);
        }
        Ok(Some(
            String::from_utf8_lossy(&out.stdout).trim().to_string(),
        ))
    }

    /// How many parts `account` is split into (0 when it isn't).
    fn parts(account: &str) -> usize {
        match read(account) {
            Ok(Some(text)) => (text.strip_prefix(CHUNKED))
                .and_then(|n| n.parse().ok())
                .unwrap_or(0),
            _ => 0,
        }
    }

    pub fn get(account: &str) -> Result<Option<String>> {
        let Some(mut text) = read(account)? else {
            return Ok(None);
        };
        if let Some(n) = text.strip_prefix(CHUNKED) {
            let n: usize = n
                .parse()
                .context("keychain item is not what Lumo Code saved")?;
            let mut joined = String::new();
            for i in 1..=n {
                match read(&part(account, i))? {
                    Some(c) => joined.push_str(&c),
                    None => bail!("part {i} of {n} of the keychain item is missing"),
                }
            }
            text = joined;
        }
        let bytes = hex::decode(&text).context("keychain item is not what Lumo Code saved")?;
        Ok(Some(String::from_utf8(bytes)?))
    }

    fn remove(account: &str) {
        let _ = Command::new("/usr/bin/security")
            .args(["delete-generic-password", "-s", SERVICE, "-a", account])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    pub fn get_raw(service: &str, account: &str) -> Result<Option<String>> {
        let out = Command::new("/usr/bin/security")
            .args(["find-generic-password", "-s", service, "-a", account, "-w"])
            .stderr(Stdio::null())
            .output()
            .context("could not run /usr/bin/security to use the keychain")?;
        if !out.status.success() {
            return Ok(None);
        }
        let text = String::from_utf8_lossy(&out.stdout);
        Ok(Some(text.strip_suffix('\n').unwrap_or(&text).to_string()))
    }

    pub fn delete(account: &str) -> Result<()> {
        for i in 1..=parts(account) {
            remove(&part(account, i));
        }
        remove(account);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account() -> Account {
        Account {
            user_id: "user".into(),
            email: "e@proton.me".into(),
            name: "e".into(),
            api_url: "https://lumo.proton.me/api".into(),
            client_id: "cli-lumo".into(),
            tokens: crate::Tokens {
                uid: "u".into(),
                access_token: "a".into(),
                refresh_token: "r".into(),
            },
            master_key: "bWs=".into(),
            signed_in_at: 1,
            refreshed_at: 1,
            api_key: Some(crate::keys::OwnKey {
                id: "k".into(),
                secret: "lumo_pat_secret".into(),
                expires: 2,
            }),
            api_key_failed_at: 0,
        }
    }

    /// Touches the real login keychain, so only with `LUMO_KEYCHAIN_TEST=1`.
    #[cfg(target_os = "macos")]
    #[test]
    fn keychain_round_trips() {
        if std::env::var("LUMO_KEYCHAIN_TEST").is_err() {
            return;
        }
        let account = format!("selftest-{}", uuid::Uuid::new_v4());
        let secret = r#"{"tokens":{"uid":"a b","access_token":"\"q\""},"master_key":"x/y+z="}"#;
        keychain::set(&account, secret).unwrap();
        assert_eq!(keychain::get(&account).unwrap().as_deref(), Some(secret));
        keychain::set(&account, "second").unwrap();
        assert_eq!(keychain::get(&account).unwrap().as_deref(), Some("second"));
        keychain::delete(&account).unwrap();
        assert_eq!(keychain::get(&account).unwrap(), None);

        // Longer than `security -i` takes on one line, like an MCP server's OAuth tokens.
        let long = format!(r#"{{"access_token":"{}"}}"#, "t".repeat(7000));
        keychain::set(&account, &long).unwrap();
        assert_eq!(
            keychain::get(&account).unwrap().as_deref(),
            Some(long.as_str())
        );
        keychain::set(&account, "short again").unwrap();
        assert_eq!(
            keychain::get(&account).unwrap().as_deref(),
            Some("short again")
        );
        assert_eq!(keychain::get(&format!("{account}#1")).unwrap(), None);
        keychain::set(&account, &long).unwrap();
        keychain::delete(&account).unwrap();
        assert_eq!(keychain::get(&account).unwrap(), None);
        assert_eq!(keychain::get(&format!("{account}#1")).unwrap(), None);
    }

    #[test]
    fn file_store_round_trips_and_keeps_secrets_private() {
        // SAFETY: the only test in this crate that touches the environment.
        unsafe { std::env::set_var("LUMO_CREDENTIALS", "file") };
        let home = tempfile::tempdir().unwrap();
        assert!(load(home.path()).unwrap().is_none());
        assert_eq!(save(home.path(), &account()).unwrap(), Backend::File);
        assert_eq!(load(home.path()).unwrap().unwrap(), account());
        assert_eq!(who(home.path()).unwrap().0, "e@proton.me");
        let meta = std::fs::read_to_string(home.path().join("account.json")).unwrap();
        assert!(
            !meta.contains("bWs=") && !meta.contains("\"a\"") && !meta.contains("lumo_pat_secret"),
            "{meta}"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(home.path().join("credentials.json"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        // Editing account.json must not send the saved tokens to another host.
        let repointed = meta.replace("https://lumo.proton.me/api", "https://evil.example/api");
        std::fs::write(home.path().join("account.json"), repointed).unwrap();
        let err = load(home.path()).unwrap_err();
        assert!(format!("{err:#}").contains("evil.example"), "{err:#}");
        assert!(crate::api::TokenStore::load(&HomeStore(home.path().into())).is_none());

        delete(home.path()).unwrap();
        assert!(load(home.path()).unwrap().is_none());
    }

    /// Needs a running Secret Service holding an item stored as Lumo Desktop stores one, e.g.
    /// `secret-tool store --label=x service me.proton.lumo-test username connector:u:mcp-x:binding`
    /// with the value `bound`. Run with `cargo test -p lumo-auth -- --ignored secret_service`.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore]
    fn reads_another_apps_secret_from_the_secret_service() {
        let get = |account| foreign_keychain_get("me.proton.lumo-test", account).unwrap();
        assert_eq!(get("connector:u:mcp-x:binding").as_deref(), Some("bound"));
        assert_eq!(get("connector:u:mcp-x:missing"), None);
    }
}
