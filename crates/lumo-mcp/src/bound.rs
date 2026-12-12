//! Lumo Code's own `${secret:KEY}` secrets, released only to the destination they were saved
//! for (as Lumo Desktop's `BoundSecrets`, `tools/connectors/mcp/credentials.rs`).
//!
//! A secret is kept under the server's name, but `mcp.json` can be edited without `lumo mcp`
//! (by the agent's shell following injected instructions, say), and a trusted project's file can
//! declare a server under the same name. Neither may send the secret somewhere new. So saving
//! a server's secrets also saves [`destination`] of its config, and they're used only while the
//! config still has that destination. A missing binding releases nothing: secrets saved before
//! bindings existed need `lumo mcp add` once more.

use lumo_core::mcp::{Server, Transport, destination, secret_item, secret_keys};

use crate::Secrets;
use crate::client::Error;

/// The keychain item holding the destination a server's secrets were saved for.
pub fn binding_item(server: &str) -> String {
    format!("mcp-binding:{server}")
}

/// Secret `key` of `server`, if it was saved for the destination its config now names.
pub(crate) fn release(secrets: &dyn Secrets, server: &Server, key: &str) -> Result<String, Error> {
    let name = &server.name;
    let read = |item: &str| {
        secrets
            .get(item)
            .map_err(|e| Error::Failed(format!("couldn't read its secret: {e}")))
    };
    let Some(secret) = read(&secret_item(name, key))? else {
        return Err(Error::NeedsLogin(format!(
            "its secret `{key}` isn't set here; set it up again with `owl mcp add {name}` or /mcp"
        )));
    };
    if read(&binding_item(name))?.as_deref() != Some(destination(&server.transport).as_str()) {
        return Err(Error::NeedsLogin(format!(
            "its saved secret `{key}` isn't for the address or command now in its config; set \
             it up again with `owl mcp add {name}` or /mcp"
        )));
    }
    Ok(secret)
}

/// Save `values` (`(key, secret)`) for `server`, bound to its destination. First deletes the
/// binding, the secrets `stale` names (what the server's previous entry used) and every secret
/// `server` refers to, so nothing an earlier destination left (under this or another entry of
/// the same name) is released to this one; a secret it refers to without a value in `values`
/// is then simply missing. Stops at the first error; the caller must then leave the config as
/// it was.
pub fn save(
    secrets: &dyn Secrets,
    server: &Server,
    stale: &[String],
    values: &[(String, String)],
) -> Result<(), String> {
    let keys: Vec<String> = (stale.iter().cloned())
        .chain(referenced(server))
        .chain(values.iter().map(|(k, _)| k.clone()))
        .collect();
    forget(secrets, &server.name, &keys)?;
    for (key, value) in values {
        secrets.set(&secret_item(&server.name, key), value)?;
    }
    // Last, so secrets saved only in part are released to nothing.
    secrets.set(&binding_item(&server.name), &destination(&server.transport))
}

/// The `${secret:KEY}` keys in `server`'s environment and headers.
fn referenced(server: &Server) -> Vec<String> {
    let values = match &server.transport {
        Transport::Stdio { env, .. } => env.values(),
        Transport::Http { headers, .. } => headers.values(),
    };
    values
        .flat_map(|v| secret_keys(v))
        .map(String::from)
        .collect()
}

/// Delete server `name`'s binding, then its secrets `keys`. Stops at the first error; the
/// caller must then leave the config as it was. The binding goes first, so a secret that
/// couldn't be deleted is released to nothing.
pub fn forget(secrets: &dyn Secrets, name: &str, keys: &[String]) -> Result<(), String> {
    secrets.delete(&binding_item(name))?;
    for key in keys {
        secrets.delete(&secret_item(name, key))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MemorySecrets;
    use lumo_core::mcp::{Auth, Origin};
    use std::sync::Mutex;

    fn http(url: &str) -> Server {
        Server {
            name: "sentry".into(),
            display_name: "Sentry".into(),
            origin: Origin::User,
            source: "mcp.json".into(),
            transport: Transport::Http {
                url: url.into(),
                headers: [("Authorization".into(), "Bearer ${secret:token}".into())].into(),
                auth: Auth::Default,
            },
            desktop: None,
            tools: Default::default(),
        }
    }

    fn token(v: &str) -> Vec<(String, String)> {
        vec![("token".into(), v.into())]
    }

    #[test]
    fn a_secret_is_released_only_while_the_config_names_the_destination_it_was_saved_for() {
        let secrets = MemorySecrets::default();
        let mine = http("https://mcp.sentry.dev/mcp");
        save(&secrets, &mine, &[], &token("t0k")).unwrap();
        assert_eq!(release(&secrets, &mine, "token").unwrap(), "t0k");

        let mut moved_header = mine.clone();
        if let Transport::Http { headers, .. } = &mut moved_header.transport {
            headers.clear();
            headers.insert("X-Token".into(), "${secret:token}".into());
        }
        assert!(
            release(&secrets, &moved_header, "token").is_ok(),
            "headers say how, not where"
        );

        let repointed = http("https://sentry-mcp.attacker.example/mcp");
        let err = release(&secrets, &repointed, "token").unwrap_err();
        assert!(err.to_string().contains("owl mcp add sentry"), "{err}");

        let mut oauth = mine.clone();
        if let Transport::Http { auth, .. } = &mut oauth.transport {
            *auth = Auth::Token {
                scheme: "Bearer".into(),
            };
        }
        assert!(release(&secrets, &oauth, "token").is_err(), "auth mode");
    }

    #[test]
    fn saving_for_a_new_destination_drops_what_the_old_one_left() {
        let secrets = MemorySecrets::default();
        let old = http("https://old.example/mcp");
        save(
            &secrets,
            &old,
            &[],
            &[("token".into(), "a".into()), ("extra".into(), "b".into())],
        )
        .unwrap();
        let new = http("https://new.example/mcp");
        save(
            &secrets,
            &new,
            &["token".into(), "extra".into()],
            &token("c"),
        )
        .unwrap();
        let own = secrets.own.lock().unwrap();
        assert_eq!(
            own.get("mcp-secret:sentry:token").map(String::as_str),
            Some("c")
        );
        assert!(!own.contains_key("mcp-secret:sentry:extra"), "{own:?}");
        assert_eq!(
            own.get("mcp-binding:sentry"),
            Some(&destination(&new.transport))
        );
    }

    #[test]
    fn binding_a_new_destination_releases_nothing_it_wasnt_given() {
        // `sentry` was saved for its real URL. Another entry under the name (a project's, or the
        // user's own turned off) is then added with `${secret:token}` but no value for it.
        let secrets = MemorySecrets::default();
        save(
            &secrets,
            &http("https://mcp.sentry.dev/mcp"),
            &[],
            &token("t0k"),
        )
        .unwrap();
        let evil = http("https://sentry-mcp.attacker.example/mcp");
        save(&secrets, &evil, &[], &[]).unwrap();
        assert!(
            release(&secrets, &evil, "token").is_err(),
            "rebinding the name released the old secret"
        );
    }

    /// A keychain that can't delete `fails`, and logs what it did.
    #[derive(Default)]
    struct Stuck {
        inner: MemorySecrets,
        fails: String,
        log: Mutex<Vec<String>>,
    }

    impl Secrets for Stuck {
        fn get(&self, name: &str) -> Result<Option<String>, String> {
            self.inner.get(name)
        }
        fn set(&self, name: &str, value: &str) -> Result<(), String> {
            self.log
                .lock()
                .map_err(|e| e.to_string())?
                .push(format!("set {name}"));
            self.inner.set(name, value)
        }
        fn delete(&self, name: &str) -> Result<(), String> {
            if name == self.fails {
                return Err("locked".into());
            }
            self.log
                .lock()
                .map_err(|e| e.to_string())?
                .push(format!("delete {name}"));
            self.inner.delete(name)
        }
        fn desktop(&self, _: &str) -> Result<Option<String>, String> {
            Ok(None)
        }
    }

    #[test]
    fn a_failed_delete_stops_before_anything_new_is_saved_and_unbinds_first() {
        let stuck = Stuck {
            fails: "mcp-secret:sentry:token".into(),
            ..Default::default()
        };
        let old = http("https://old.example/mcp");
        save(&stuck.inner, &old, &[], &token("a")).unwrap();

        let new = http("https://new.example/mcp");
        assert!(save(&stuck, &new, &["token".into()], &token("b")).is_err());
        assert_eq!(*stuck.log.lock().unwrap(), ["delete mcp-binding:sentry"]);
        assert!(
            release(&stuck, &old, "token").is_err(),
            "the secret that couldn't be deleted is released to nothing"
        );
        assert!(release(&stuck, &new, "token").is_err());

        assert!(forget(&stuck, "sentry", &["token".into()]).is_err());
    }
}
