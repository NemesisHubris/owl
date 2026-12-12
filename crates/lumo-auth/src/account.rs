//! Signing in: fork a session, then unlock (or create) the account's Lumo master key.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use lumo_account::{TimerSleep, account_keys, master_key, wire};
use lumo_crypto::{AesGcmKey, MasterKey};
use proton_crypto_account::proton_crypto::new_pgp_provider;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::api::{Api, Tokens};
use crate::fork;

/// A signed-in account: what `store` keeps between runs.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub user_id: String,
    pub email: String,
    pub name: String,
    pub api_url: String,
    pub client_id: String,
    pub tokens: Tokens,
    /// Base64 AES key that wraps Lumo space keys. Decrypts Lumo data only.
    pub master_key: String,
    pub signed_in_at: u64,
    /// When `tokens` were issued; the inference client can't refresh them mid-run.
    #[serde(default)]
    pub refreshed_at: u64,
    /// The API key Lumo Code made for this machine, which Lumo requests use.
    #[serde(default)]
    pub api_key: Option<crate::keys::OwnKey>,
    /// When making `api_key` last failed, so a persistent failure isn't retried every run.
    #[serde(default)]
    pub api_key_failed_at: u64,
}

impl std::fmt::Debug for Account {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Account")
            .field("user_id", &self.user_id)
            .field("email", &self.email)
            .field("api_url", &self.api_url)
            .finish_non_exhaustive()
    }
}

impl Account {
    pub fn api(&self) -> Api {
        Api::new(&self.api_url, &self.client_id).with_tokens(self.tokens.clone())
    }

    /// [`Self::api`], saving refreshed tokens to the account in `home` as soon as they arrive.
    pub fn api_in(&self, home: &std::path::Path) -> Api {
        self.api()
            .with_store(std::sync::Arc::new(crate::store::HomeStore(
                home.to_path_buf(),
            )))
    }

    pub fn master_key(&self) -> Result<MasterKey> {
        Ok(MasterKey::from_base64(&self.master_key)?)
    }

    /// Renew the tokens if they are older than `max_age`, and save them. For clients that can't
    /// refresh on their own mid-run, like inference.
    pub async fn freshen(&mut self, home: &std::path::Path, max_age: Duration) -> Result<bool> {
        if crate::time::now_ms().saturating_sub(self.refreshed_at) < max_age.as_millis() as u64 {
            return Ok(false);
        }
        let api = self.api_in(home);
        api.refresh().await?;
        crate::store::update_tokens(home, self, api.tokens().context("no tokens after refresh")?)?;
        Ok(true)
    }

    /// Make sure this machine has an API key that's good for at least `margin_days` more, making
    /// or replacing one if not. Returns whether the account changed (a new key, or a failure to
    /// remember), in which case the caller should save it. After a failure, waits a day before
    /// trying again unless `force`.
    pub async fn ensure_api_key(&mut self, margin_days: i64, force: bool) -> Result<bool> {
        let now_ms = crate::time::now_ms();
        let now = (now_ms / 1000) as i64;
        if self
            .api_key
            .as_ref()
            .is_some_and(|k| k.expires - now > margin_days * 86_400)
        {
            return Ok(false);
        }
        if !force && now_ms.saturating_sub(self.api_key_failed_at) < 86_400_000 {
            return Ok(false);
        }
        let api = self.api();
        let made = crate::keys::create(
            &api,
            &crate::keys::own_key_name(),
            crate::keys::MAX_DAYS,
            now,
        )
        .await;
        if api.refreshed()
            && let Some(t) = api.tokens()
        {
            self.tokens = t;
            self.refreshed_at = crate::time::now_ms();
        }
        match made {
            Ok((key, secret)) => {
                if let Some(old) = self.api_key.take() {
                    let _ = crate::keys::delete(&api, &old.id).await;
                }
                self.api_key = Some(crate::keys::OwnKey {
                    id: key.id,
                    secret,
                    expires: key.expires,
                });
                self.api_key_failed_at = 0;
                Ok(true)
            }
            Err(e) => {
                self.api_key_failed_at = now_ms;
                Err(e)
            }
        }
    }

    /// Who this is, for messages: the email, or the username without one.
    pub fn label(&self) -> &str {
        if self.email.is_empty() {
            &self.name
        } else {
            &self.email
        }
    }
}

pub struct LoginOptions {
    pub api_url: String,
    /// Account's origin; derived from `api_url` when unset.
    pub account_url: Option<String>,
    pub client_id: String,
    pub poll: Duration,
    pub timeout: Duration,
}

impl LoginOptions {
    /// The defaults, with `LUMO_API_URL` and `LUMO_ACCOUNT_URL` held to Proton addresses.
    pub fn from_env() -> Result<Self> {
        let account_url = match std::env::var("LUMO_ACCOUNT_URL") {
            Ok(url) => {
                crate::proton_url(&url).context("LUMO_ACCOUNT_URL")?;
                Some(url)
            }
            Err(_) => None,
        };
        Ok(Self {
            api_url: crate::api_url()?,
            account_url,
            client_id: crate::client_id(),
            poll: Duration::from_secs(2),
            timeout: Duration::from_secs(600),
        })
    }
}

/// Reserve a fork, hand the sign-in URL to `open`, and wait for the user to finish in the browser.
pub async fn login(opts: &LoginOptions, open: impl FnOnce(&str)) -> Result<Account> {
    let anon = Api::new(&opts.api_url, &opts.client_id);
    let slot = fork::reserve(&anon).await?;
    let key = AesGcmKey::generate();
    let account = match &opts.account_url {
        Some(a) => a.clone(),
        None => fork::account_url(&opts.api_url)?,
    };
    let url = fork::login_url(&account, &slot.user_code, key.as_bytes(), &opts.client_id)?;
    open(&url);

    let deadline = tokio::time::Instant::now() + opts.timeout;
    let pulled = loop {
        if let Some(p) = fork::pull(&anon, &slot.selector).await? {
            break p;
        }
        if tokio::time::Instant::now() >= deadline {
            bail!("timed out waiting for the browser sign-in; run `owl login` to try again");
        }
        tokio::time::sleep(opts.poll).await;
    };
    let key_password = fork::key_password(
        key.as_bytes(),
        pulled
            .payload
            .as_deref()
            .context("the sign-in returned no key payload")?,
    )?;

    let api = Api::new(&opts.api_url, &opts.client_id).with_tokens(pulled.tokens());
    let user = api.get("core/v4/users").await?;
    let user = &user["User"];
    let master_key = unlock_master_key(&api, user, &key_password).await?;
    let str_of = |k: &str| user[k].as_str().unwrap_or_default().to_string();
    Ok(Account {
        user_id: str_of("ID"),
        email: str_of("Email"),
        name: str_of("Name"),
        api_url: opts.api_url.clone(),
        client_id: opts.client_id.clone(),
        tokens: api.tokens().unwrap_or_else(|| pulled.tokens()),
        master_key: BASE64.encode(master_key.as_bytes()),
        signed_in_at: crate::time::now_ms(),
        refreshed_at: crate::time::now_ms(),
        api_key: None,
        api_key_failed_at: 0,
    })
}

/// The account's Lumo master key, created if it has none yet (`lumoBootstrap.ts`).
async fn unlock_master_key(api: &Api, user: &Value, key_password: &str) -> Result<MasterKey> {
    let provider = new_pgp_provider();
    let user: wire::User =
        serde_json::from_value(user.clone()).context("unexpected user response")?;
    let user_keys =
        account_keys::unlock_user_keys(&provider, &user, key_password).map_err(|e| match e {
            lumo_account::Error::NoUserKey => anyhow::anyhow!(
                "couldn't unlock your account keys with the password from the sign-in"
            ),
            other => other.into(),
        })?;
    match master_key::resolve_master_keys(api, &TimerSleep, &provider, &user_keys, key_password)
        .await
    {
        Ok(keys) => Ok(keys.primary),
        Err(lumo_account::Error::Ineligible(_)) => bail!("Lumo isn't enabled for this account yet"),
        Err(e) => Err(e).context("could not unlock your Lumo key"),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use lumo_crypto::{aead, keys, pgp};
    use proton_crypto_account::keys::{AddressKeys, KeyFlag, KeyId, LocalAddressKey};
    use proton_crypto_account::proton_crypto::crypto::{AsPublicKeyRef, KeyGeneratorAlgorithm};
    use serde_json::json;

    use super::*;
    use crate::testing::{KEY_PASSWORD, serve, unlock_user_key as unlock, user_key};

    /// The whole browser sign-in against a fake API: reserve, a pending pull, the fork with an
    /// encrypted key password, key unlock, and first-time master key creation.
    #[tokio::test]
    async fn login_unlocks_and_creates_the_master_key() {
        let locked = user_key();
        let user_json = serde_json::to_value(&locked).unwrap();
        let fork_key: Arc<Mutex<Option<Vec<u8>>>> = Arc::default();
        let stored: Arc<Mutex<Option<String>>> = Arc::default();
        let pulls = Arc::new(Mutex::new(0));
        let (fk, st, pl) = (fork_key.clone(), stored.clone(), pulls.clone());
        let (base, log) = serve(move |r| match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/auth/v4/sessions/forks") => {
                (200, json!({"Code":1000,"Selector":"sel","UserCode":"ABCD1234"}))
            }
            ("GET", "/auth/v4/sessions/forks/sel") => {
                *pl.lock().unwrap() += 1;
                let Some(key) = fk.lock().unwrap().clone() else {
                    return (422, json!({"Code":8002,"Error":"Invalid selector"}));
                };
                let blob = json!({"type":"default","keyPassword": KEY_PASSWORD}).to_string();
                let key = aead::key_from_bytes(&key).unwrap();
                let enc = aead::encrypt_to_base64(&key, blob.as_bytes(), "fork").unwrap();
                (200, json!({"Code":1000,"UID":"uid","AccessToken":"at","RefreshToken":"rt",
                    "UserID":"user","Payload": enc}))
            }
            ("GET", "/core/v4/users") => (200, json!({"Code":1000,"User":{
                "ID":"user","Name":"user","Email":"e@proton.me","Keys":[user_json]}})),
            ("GET", "/lumo/v1/masterkeys") => {
                let keys = st.lock().unwrap().clone().map_or(vec![], |k| {
                    vec![json!({"ID":"mk1","IsLatest":true,"Version":1,"CreateTime":"2026-01-01T00:00:00Z","MasterKey":k})]
                });
                (200, json!({"Code":1000,"Eligibility":0,"MasterKeys":keys}))
            }
            ("POST", "/lumo/v1/masterkeys") => {
                *st.lock().unwrap() = r.body["MasterKey"].as_str().map(String::from);
                (200, json!({"Code":1000}))
            }
            _ => (404, json!({"Code":404,"Error":"no route"})),
        })
        .await;

        let opts = LoginOptions {
            api_url: base,
            account_url: Some("https://account.proton.me".into()),
            client_id: "cli-lumo".into(),
            poll: Duration::from_millis(20),
            timeout: Duration::from_secs(10),
        };
        let fk = fork_key.clone();
        let account = login(&opts, move |url| {
            // What account does with the URL: read the key out of the fragment.
            let frag = url.split_once("#payload=").unwrap().1.replace("%3A", ":");
            let key = frag
                .split(':')
                .nth(2)
                .unwrap()
                .replace("%2B", "+")
                .replace("%2F", "/")
                .replace("%3D", "=");
            let bytes = BASE64.decode(key).unwrap();
            let fk = fk.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(60));
                *fk.lock().unwrap() = Some(bytes);
            });
        })
        .await
        .unwrap();

        assert!(
            *pulls.lock().unwrap() >= 2,
            "should poll while the sign-in is pending"
        );
        assert_eq!(account.email, "e@proton.me");
        assert_eq!(account.tokens.access_token, "at");
        let provider = new_pgp_provider();
        let envelope = stored.lock().unwrap().clone().unwrap();
        assert_eq!(
            MasterKey::open_envelope(&provider, &envelope, &unlock(&provider, &locked)).unwrap(),
            account.master_key().unwrap()
        );
        let seen = log.lock().unwrap();
        assert!(
            seen.iter()
                .filter(|r| r.path == "/core/v4/users" || r.path == "/lumo/v1/masterkeys")
                .all(|r| r.head.contains("Bearer at"))
        );
        assert!(!format!("{account:?}").contains(&account.master_key));
    }

    /// Envelopes from before June 2025 are encrypted and signed with an address key, whose
    /// passphrase is its token, encrypted to the user key.
    #[tokio::test]
    async fn opens_legacy_address_key_envelopes() {
        let provider = new_pgp_provider();
        let locked = user_key();
        let user = unlock(&provider, &locked);
        let address = LocalAddressKey::generate(
            &provider,
            "e@proton.me",
            KeyGeneratorAlgorithm::default(),
            KeyFlag::default(),
            true,
            user.selector().primary().unwrap(),
        )
        .unwrap();
        let mut address_locked = locked.clone();
        address_locked.id = KeyId::from("address-key");
        address_locked.private_key = address.private_key;
        address_locked.token = address.token;
        address_locked.signature = address.signature;
        address_locked.flags = Some(address.flags);
        let address_keys = AddressKeys::new(vec![address_locked.clone()])
            .unlock(&provider, user.as_slice(), None)
            .unlocked_keys;
        let address_key = &address_keys[0];
        let master = MasterKey::generate();
        let legacy = BASE64.encode(
            pgp::encrypt_and_sign(
                &provider,
                address_key.as_public_key(),
                address_key.as_ref(),
                master.as_bytes(),
                keys::MASTER_KEY_SIGNATURE_CONTEXT,
            )
            .unwrap(),
        );
        let address_json = serde_json::to_value(&address_locked).unwrap();
        let (base, log) = serve(move |r| match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/lumo/v1/masterkeys") => (200, json!({"Code":1000,"Eligibility":0,"MasterKeys":[
                {"ID":"old","IsLatest":true,"Version":1,"CreateTime":1700000000,"MasterKey": legacy}]})),
            ("GET", "/core/v4/addresses") => (200, json!({"Code":1000,"Addresses":[
                {"ID":"a1","Keys":[address_json]}]})),
            _ => (404, json!({"Code":404})),
        })
        .await;
        let api = Api::new(&base, "cli-lumo");
        let user_json = json!({"Keys": [serde_json::to_value(&locked).unwrap()]});
        let key = unlock_master_key(&api, &user_json, KEY_PASSWORD)
            .await
            .unwrap();
        assert_eq!(key, master);
        assert!(
            log.lock().unwrap().iter().all(|r| r.method == "GET"),
            "an existing key is never replaced"
        );
    }

    #[tokio::test]
    async fn an_ineligible_account_says_so() {
        let (base, _log) =
            serve(|_| (200, json!({"Code":1000,"Eligibility":2,"MasterKeys":[]}))).await;
        let user_json = json!({"Keys": [serde_json::to_value(user_key()).unwrap()]});
        let err = unlock_master_key(&Api::new(&base, "cli-lumo"), &user_json, KEY_PASSWORD)
            .await
            .unwrap_err();
        assert_eq!(err.to_string(), "Lumo isn't enabled for this account yet");
    }

    /// Makes a key when there's none, keeps a good one, replaces (and revokes) one about to
    /// expire, and after a failure waits a day unless forced.
    #[tokio::test]
    async fn keeps_one_api_key_for_this_machine() {
        let user_json = serde_json::to_value(user_key()).unwrap();
        let fail = Arc::new(Mutex::new(false));
        let (f, n) = (fail.clone(), Arc::new(Mutex::new(0)));
        let (base, log) = serve(move |r| match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/core/v4/users") => (200, json!({"Code":1000,"User":{"Keys":[user_json]}})),
            ("POST", "/account/4/personal-access-token") if *f.lock().unwrap() => {
                (422, json!({"Code":2011,"Error":"nope"}))
            }
            ("POST", "/account/4/personal-access-token") => {
                let mut n = n.lock().unwrap();
                *n += 1;
                (
                    200,
                    json!({"Code":1000,"PersonalAccessToken":{"PersonalAccessTokenID": format!("p{n}"),
                        "Name": r.body["Name"], "CreateTime": 1, "ExpireTime": r.body["ExpireTime"],
                        "Token": format!("secret{n}")}}),
                )
            }
            ("DELETE", _) => (200, json!({"Code":1000})),
            _ => (404, json!({"Code":404})),
        })
        .await;
        let mut account = Account {
            user_id: "u".into(),
            email: "e@proton.me".into(),
            name: "e".into(),
            api_url: base,
            client_id: "cli-lumo".into(),
            tokens: Tokens {
                uid: "uid".into(),
                access_token: "at".into(),
                refresh_token: "rt".into(),
            },
            master_key: String::new(),
            signed_in_at: 0,
            refreshed_at: crate::time::now_ms(),
            api_key: None,
            api_key_failed_at: 0,
        };

        assert!(account.ensure_api_key(30, false).await.unwrap());
        let first = account.api_key.clone().unwrap();
        assert_eq!(first.secret, "secret1");
        assert!(
            !account.ensure_api_key(30, false).await.unwrap(),
            "still good"
        );

        account.api_key.as_mut().unwrap().expires = (crate::time::now_ms() / 1000) as i64 + 86_400;
        assert!(account.ensure_api_key(30, false).await.unwrap());
        assert_eq!(account.api_key.as_ref().unwrap().secret, "secret2");
        assert!(
            log.lock()
                .unwrap()
                .iter()
                .any(|r| r.method == "DELETE" && r.path.ends_with("/p1")),
            "the replaced key is revoked"
        );

        account.api_key = None;
        *fail.lock().unwrap() = true;
        assert!(account.ensure_api_key(30, false).await.is_err());
        assert!(account.api_key_failed_at > 0);
        let posts = || {
            log.lock()
                .unwrap()
                .iter()
                .filter(|r| r.method == "POST")
                .count()
        };
        let before = posts();
        assert!(
            !account.ensure_api_key(30, false).await.unwrap(),
            "backs off"
        );
        assert_eq!(posts(), before);
        *fail.lock().unwrap() = false;
        assert!(account.ensure_api_key(30, true).await.unwrap(), "forced");
        assert_eq!(account.api_key_failed_at, 0);
    }
}
