//! `SecretStore` on the OS keyring (Secret Service on Linux) with environment fallback.

use std::sync::Arc;

use keyring_core::{CredentialStore, Entry, Error};
use lt_core::Credential;
use lt_core::ports::{Origin, Resolved, SecretError, SecretStore};

const SERVICE: &str = "live-translate";

type EnvLookup = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;

pub struct KeyringSecretStore {
    /// The platform store, or why it could not be opened.
    store: Result<Arc<CredentialStore>, String>,
    env: EnvLookup,
}

impl KeyringSecretStore {
    /// The platform's secret store and the process environment.
    pub fn system() -> Self {
        let store = match keyring::Entry::store_status() {
            Ok(()) => keyring_core::get_default_store().ok_or_else(|| "no secret store".to_owned()),
            Err(e) => Err(e.to_string()),
        };
        Self::new(store, Box::new(|name| std::env::var(name).ok()))
    }

    fn new(store: Result<Arc<CredentialStore>, String>, env: EnvLookup) -> Self {
        Self { store, env }
    }

    fn entry(&self, secret_id: &str) -> Result<Entry, Error> {
        let store = self.store.as_ref().map_err(|_| Error::NoDefaultStore)?;
        Entry::new_in_store(store, SERVICE, &format!("secret/{secret_id}"))
    }

    /// The stored value; `Ok(None)` only when there is no entry.
    fn stored(&self, secret_id: &str) -> Result<Option<Credential>, String> {
        match self.entry(secret_id).and_then(|e| e.get_password()) {
            Ok(value) => Ok(Some(Credential::new(value))),
            Err(Error::NoEntry) => Ok(None),
            Err(e) => Err(self.describe(&e)),
        }
    }

    fn env_value(&self, var: Option<&str>) -> Option<(Credential, String)> {
        let var = var?;
        (self.env)(var)
            .filter(|v| !v.is_empty())
            .map(|v| (Credential::new(v), var.to_owned()))
    }

    fn describe(&self, error: &Error) -> String {
        match (&self.store, error) {
            (Err(reason), Error::NoDefaultStore) => reason.clone(),
            _ => error.to_string(),
        }
    }
}

impl SecretStore for KeyringSecretStore {
    fn get(
        &self,
        secret_id: Option<&str>,
        env: Option<&str>,
    ) -> Result<Option<Resolved>, SecretError> {
        let stored = secret_id.map_or(Ok(None), |id| self.stored(id));
        let from_env = |warning| {
            self.env_value(env).map(|(value, var)| Resolved {
                value,
                origin: Origin::Env(var),
                warning,
            })
        };
        match stored {
            Ok(Some(value)) => Ok(Some(Resolved {
                value,
                origin: Origin::SecretStore,
                warning: None,
            })),
            Ok(None) => Ok(from_env(None)),
            Err(reason) => match from_env(Some(format!(
                "secret store unavailable ({reason}); using the environment value"
            ))) {
                Some(resolved) => Ok(Some(resolved)),
                None => Err(SecretError::Unavailable(match env {
                    Some(var) => {
                        format!("{reason}; set {var} to use the key without the secret store")
                    }
                    None => format!(
                        "{reason}; set an environment variable for the key to use it without the secret store"
                    ),
                })),
            },
        }
    }

    fn set(&self, secret_id: &str, value: &Credential) -> Result<(), SecretError> {
        self.entry(secret_id)
            .and_then(|e| e.set_password(value.expose()))
            .map_err(|e| {
                let reason = self.describe(&e);
                match e {
                    Error::NoDefaultStore
                    | Error::NoStorageAccess(_)
                    | Error::PlatformFailure(_) => SecretError::Unavailable(format!(
                        "{reason}; nothing was stored, use the key's environment variable instead"
                    )),
                    _ => SecretError::Failed(reason),
                }
            })
    }

    fn delete(&self, secret_id: &str) -> Result<(), SecretError> {
        match self.entry(secret_id).and_then(|e| e.delete_credential()) {
            Ok(()) | Err(Error::NoEntry) => Ok(()),
            Err(e) => Err(SecretError::Failed(self.describe(&e))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keyring_core::error::PlatformError;
    use keyring_core::mock;
    use std::collections::HashMap;

    const ID: &str = "4f1c";

    struct Fixture {
        store: Arc<mock::Store>,
        secrets: KeyringSecretStore,
    }

    impl Fixture {
        fn new(env: &[(&str, &str)]) -> Self {
            let store = mock::Store::new().unwrap();
            let env: HashMap<String, String> = env
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect();
            let secrets = KeyringSecretStore::new(
                Ok(store.clone()),
                Box::new(move |name| env.get(name).cloned()),
            );
            Self { store, secrets }
        }

        /// The next keyring call for `ID` fails with `error`.
        fn fail_next(&self, error: Error) {
            let store: Arc<CredentialStore> = self.store.clone();
            let entry = Entry::new_in_store(&store, SERVICE, &format!("secret/{ID}")).unwrap();
            let cred: &mock::Cred = entry.as_any().downcast_ref().unwrap();
            cred.set_error(error);
        }
    }

    fn locked() -> Error {
        Error::NoStorageAccess(PlatformError::from("collection is locked"))
    }

    /// (value, origin, has warning) of a lookup, or the error text.
    type Lookup = Result<Option<(String, Origin, bool)>, String>;
    /// (stored value, keyring failure, environment, expected lookup)
    type Case = (
        Option<&'static str>,
        Option<Error>,
        &'static [(&'static str, &'static str)],
        Lookup,
    );

    fn lookup(secrets: &KeyringSecretStore, id: Option<&str>, env: Option<&str>) -> Lookup {
        secrets
            .get(id, env)
            .map(|r| r.map(|r| (r.value.expose().to_owned(), r.origin, r.warning.is_some())))
            .map_err(|e| e.to_string())
    }

    #[test]
    fn precedence_and_fallback() {
        let env_origin = Origin::Env("GEMINI_API_KEY".into());
        let cases: Vec<Case> = vec![
            (Some("stored"), None, &[("GEMINI_API_KEY", "envval")], Ok(Some(("stored".into(), Origin::SecretStore, false)))),
            (None, None, &[("GEMINI_API_KEY", "envval")], Ok(Some(("envval".into(), env_origin.clone(), false)))),
            (None, None, &[], Ok(None)),
            (None, None, &[("GEMINI_API_KEY", "")], Ok(None)),
            (Some("stored"), Some(locked()), &[("GEMINI_API_KEY", "envval")], Ok(Some(("envval".into(), env_origin, true)))),
            (
                Some("stored"),
                Some(locked()),
                &[],
                Err("secret store unavailable: Couldn't access platform storage: collection is locked; set GEMINI_API_KEY to use the key without the secret store".into()),
            ),
        ];
        for (i, (stored, failure, env, expected)) in cases.into_iter().enumerate() {
            let fixture = Fixture::new(env);
            if let Some(value) = stored {
                fixture.secrets.set(ID, &Credential::new(value)).unwrap();
            }
            if let Some(error) = failure {
                fixture.fail_next(error);
            }
            assert_eq!(
                lookup(&fixture.secrets, Some(ID), Some("GEMINI_API_KEY")),
                expected,
                "case {i}"
            );
        }
    }

    #[test]
    fn env_only_key_without_secret() {
        let fixture = Fixture::new(&[("GEMINI_API_KEY_FREE", "freeval")]);
        assert_eq!(
            lookup(&fixture.secrets, None, Some("GEMINI_API_KEY_FREE")),
            Ok(Some((
                "freeval".into(),
                Origin::Env("GEMINI_API_KEY_FREE".into()),
                false
            )))
        );
    }

    #[test]
    fn store_that_failed_to_open_falls_back_to_env() {
        let env: HashMap<String, String> = HashMap::from([("K".to_owned(), "envval".to_owned())]);
        let secrets = KeyringSecretStore::new(
            Err("no session bus".into()),
            Box::new(move |n| env.get(n).cloned()),
        );
        assert_eq!(
            lookup(&secrets, Some(ID), Some("K")),
            Ok(Some(("envval".into(), Origin::Env("K".into()), true)))
        );
        assert_eq!(
            lookup(&secrets, Some(ID), None),
            Err("secret store unavailable: no session bus; set an environment variable for the key to use it without the secret store".into())
        );
        assert_eq!(
            secrets
                .set(ID, &Credential::new("v"))
                .unwrap_err()
                .to_string(),
            "secret store unavailable: no session bus; nothing was stored, use the key's environment variable instead"
        );
    }

    #[test]
    fn delete_removes_and_surfaces_failures() {
        let fixture = Fixture::new(&[]);
        fixture.secrets.set(ID, &Credential::new("stored")).unwrap();
        fixture.fail_next(locked());
        assert!(matches!(
            fixture.secrets.delete(ID),
            Err(SecretError::Failed(_))
        ));
        assert_eq!(
            lookup(&fixture.secrets, Some(ID), None),
            Ok(Some(("stored".into(), Origin::SecretStore, false)))
        );
        fixture.secrets.delete(ID).unwrap();
        assert_eq!(lookup(&fixture.secrets, Some(ID), None), Ok(None));
        fixture.secrets.delete(ID).unwrap();
    }
}
