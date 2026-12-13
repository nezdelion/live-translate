//! Keys page: verification states that never show a stale result, add rules and endpoint
//! approval with a re-check.

use std::collections::BTreeMap;

use lt_engine::Credential;
use lt_engine::api::{AddKey, ApiError, KeyCheck, KeyInfo, KeyProblem, KeyReport, ProviderInfo};
use lt_engine::config::Tier;
use lt_engine::ports::Origin;
use lt_engine::provider::{Endpoints, ProviderErrorKind};

use super::ApproveError;
use super::profile_form::Catalog;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verification {
    NotChecked,
    Checking,
    Valid,
    /// Label (invalid key, permission denied, ...) and the sanitized reason.
    Failed(&'static str, String),
}

pub fn verification(check: &KeyCheck) -> Verification {
    match &check.result {
        Ok(()) => Verification::Valid,
        Err(KeyProblem::Unusable(reason)) => {
            Verification::Failed("could not check", reason.clone())
        }
        Err(KeyProblem::Provider(error)) => Verification::Failed(
            match error.kind {
                ProviderErrorKind::InvalidKey => "invalid key",
                ProviderErrorKind::PermissionDenied => "permission denied",
                ProviderErrorKind::ModelConfig | ProviderErrorKind::Unsupported => {
                    "model or configuration error"
                }
                ProviderErrorKind::Quota => "quota exceeded",
                ProviderErrorKind::Network => "network or TLS error",
                ProviderErrorKind::Server => "could not check",
            },
            error.message.clone(),
        ),
    }
}

/// What a verification result depends on: the key entry and its provider.
#[derive(Debug, Clone, PartialEq)]
struct Fingerprint(KeyInfo, Option<ProviderInfo>);

fn fingerprint(key: &KeyInfo, providers: &[ProviderInfo]) -> Fingerprint {
    let provider = providers.iter().find(|p| p.id == key.provider).cloned();
    let mut key = key.clone();
    key.warning = None;
    Fingerprint(key, provider)
}

/// Verification results by key, each valid only for the key and provider it was taken on.
#[derive(Default)]
pub struct KeyChecks {
    results: BTreeMap<String, (Fingerprint, Verification)>,
    /// The check in progress.
    run: Option<u64>,
    started: u64,
    pub warnings: Vec<String>,
    /// Failure of the whole check.
    pub error: Option<String>,
}

impl KeyChecks {
    /// Starts a check of every key; returns its id for [`Self::finish`].
    pub fn begin(&mut self, keys: &[KeyInfo], providers: &[ProviderInfo]) -> u64 {
        self.started += 1;
        self.run = Some(self.started);
        self.error = None;
        self.warnings.clear();
        for key in keys {
            self.results.insert(
                key.name.clone(),
                (fingerprint(key, providers), Verification::Checking),
            );
        }
        self.started
    }

    pub fn checking(&self) -> bool {
        self.run.is_some()
    }

    /// The UI changed `key` (value, env, approval): its result, or the one being taken,
    /// no longer holds.
    pub fn touch(&mut self, key: &str) {
        self.results.remove(key);
    }

    /// Takes the report of check `id`; reports of older checks are ignored, and keys that
    /// changed since the check began stay "not checked".
    pub fn finish(
        &mut self,
        id: u64,
        report: Result<KeyReport, ApiError>,
        keys: &[KeyInfo],
        providers: &[ProviderInfo],
    ) {
        if self.run.take_if(|&mut r| r == id).is_none() {
            return;
        }
        let report = match report {
            Ok(report) => report,
            Err(e) => {
                self.error = Some(e.to_string());
                self.results
                    .retain(|_, (_, v)| *v != Verification::Checking);
                return;
            }
        };
        self.warnings = report.warnings;
        for check in &report.checks {
            let Some(key) = keys.iter().find(|k| k.name == check.name) else {
                continue;
            };
            let now = fingerprint(key, providers);
            let unchanged = self
                .results
                .get(&check.name)
                .is_some_and(|(before, _)| *before == now);
            if unchanged {
                self.results
                    .insert(check.name.clone(), (now, verification(check)));
            } else {
                self.results.remove(&check.name);
            }
        }
        self.results
            .retain(|_, (_, v)| *v != Verification::Checking);
    }

    /// What to show for `key` now.
    pub fn state(&self, key: &KeyInfo, providers: &[ProviderInfo]) -> Verification {
        match self.results.get(&key.name) {
            Some((before, v)) if *before == fingerprint(key, providers) => v.clone(),
            _ => Verification::NotChecked,
        }
    }
}

/// The Add (or Replace) form of the Keys page; the value is passed through, never kept.
pub struct AddForm<'a> {
    pub name: &'a str,
    /// Index into the catalog's providers; ignored when replacing.
    #[cfg_attr(not(test), allow(dead_code))]
    pub provider: usize,
    pub free: bool,
    pub value: &'a str,
    pub env: &'a str,
    /// Replace the value of an existing key, keeping its provider, tier and env.
    pub replace: bool,
}

impl AddForm<'_> {
    /// What to send, with a note to show after it succeeded; `Err` says what to fill in.
    /// Adding needs a value or an environment variable, replacing a new value.
    /// `running` lists the keys of the running profile.
    #[cfg(test)]
    pub fn request(
        &self,
        catalog: &Catalog,
        running: &[String],
    ) -> Result<(AddKey, Option<&'static str>), &'static str> {
        let provider = catalog.providers.get(self.provider).map(|p| p.id.as_str());
        self.request_for_provider(provider, None, catalog, running)
    }

    /// Like [`Self::request`], binding to `shown_provider` (the id rendered in the picker at
    /// click time) and verifying its endpoints still match `shown_endpoints` when provided.
    pub fn request_for_provider(
        &self,
        shown_provider: Option<&str>,
        shown_endpoints: Option<&Endpoints>,
        catalog: &Catalog,
        running: &[String],
    ) -> Result<(AddKey, Option<&'static str>), &'static str> {
        if self.value.is_empty() && self.env.trim().is_empty() {
            return Err("enter a value or an environment variable");
        }
        if self.replace && self.value.is_empty() {
            return Err("enter the new value");
        }
        let name = self.name.trim();
        let existing = catalog.keys.iter().find(|k| k.name == name);
        let provider = match (self.replace, existing) {
            (true, Some(key)) => key.provider.clone(),
            _ => match shown_provider {
                Some(id) => {
                    let Some(info) = catalog.providers.iter().find(|p| p.id == id) else {
                        return Err(
                            "the selected provider is no longer available; choose a provider again",
                        );
                    };
                    if let Some(expected) = shown_endpoints {
                        let current = info.details.as_ref().ok().map(|d| &d.endpoints);
                        if current != Some(expected) {
                            return Err(
                                "the selected provider's endpoints changed; check them and try again",
                            );
                        }
                    }
                    info.id.clone()
                }
                None => {
                    return Err(
                        "the selected provider is no longer available; choose a provider again",
                    );
                }
            },
        };
        let note = (self.replace && running.iter().any(|k| k == name)).then_some(RUNNING_KEEPS_OLD);
        let request = AddKey {
            name: name.to_owned(),
            provider,
            tier: if self.free { Tier::Free } else { Tier::Paid },
            env: super::optional(self.env),
            value: (!self.value.is_empty()).then(|| Credential::new(self.value)),
            replace: self.replace,
        };
        Ok((request, note))
    }
}

/// What the user is asked to approve: a key for its provider's current endpoints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approval {
    pub key: String,
    pub provider: String,
    pub endpoints: Endpoints,
}

/// The approval to show for `key`; `Err` (Approve disabled) with the reason when its
/// provider is unknown or unavailable.
pub fn approval(key: &KeyInfo, providers: &[ProviderInfo]) -> Result<Approval, String> {
    let provider = providers
        .iter()
        .find(|p| p.id == key.provider)
        .ok_or_else(|| format!("unknown provider `{}`", key.provider))?;
    let details = provider.details.as_ref().map_err(Clone::clone)?;
    Ok(Approval {
        key: key.name.clone(),
        provider: provider.id.clone(),
        endpoints: details.endpoints.clone(),
    })
}

/// Before approving: the key must still exist, belong to the same provider, and that
/// provider must still have the endpoints shown.
pub fn recheck(
    shown: &Approval,
    keys: &[KeyInfo],
    providers: &[ProviderInfo],
) -> Result<(), ApproveError> {
    let Some(key) = keys.iter().find(|k| k.name == shown.key) else {
        return Err(ApproveError::Unavailable(format!(
            "key `{}` was removed",
            shown.key
        )));
    };
    match approval(key, providers) {
        Ok(now) if now == *shown => Ok(()),
        Ok(now) => Err(ApproveError::Changed(now)),
        Err(why) => Err(ApproveError::Unavailable(why)),
    }
}

/// Endpoints as the approval lists them; REST may be "none".
pub fn endpoints_text(endpoints: &Endpoints) -> (String, String) {
    (
        endpoints.session.clone(),
        endpoints.rest.clone().unwrap_or_else(|| "none".into()),
    )
}

/// Where the value comes from, or why it cannot be read.
pub fn origin_text(key: &KeyInfo) -> String {
    match &key.value {
        Ok((Origin::SecretStore, _)) => "keyring".into(),
        Ok((Origin::Env(var), _)) => format!("env {var}"),
        Err(reason) => format!("value unavailable: {reason}"),
    }
}

/// Shown after replacing the value of a key the running profile uses.
pub const RUNNING_KEEPS_OLD: &str = "the running profile keeps the old value until restarted";

#[cfg(test)]
mod tests {
    use lt_engine::api::ProviderDetails;
    use lt_engine::config::{Provider, Tier};
    use lt_engine::provider::ProviderError;

    use super::*;

    fn key(name: &str, provider: &str) -> KeyInfo {
        KeyInfo {
            name: name.into(),
            provider: provider.into(),
            tier: Tier::Paid,
            env: None,
            value: Ok((Origin::SecretStore, 8)),
            approved: true,
            warning: None,
        }
    }

    fn provider(id: &str, rest: Option<&str>, model: &str) -> ProviderInfo {
        ProviderInfo {
            id: id.into(),
            provider: Provider {
                kind: "fake".into(),
                endpoint: None,
                rest_endpoint: rest.map(Into::into),
                model: Some(model.into()),
                price_in: 0.0,
                price_out: 0.0,
            },
            details: Ok(ProviderDetails {
                endpoints: Endpoints {
                    session: format!("wss://{id}"),
                    rest: rest.map(Into::into),
                },
                model: model.into(),
                capabilities: lt_testkit::full_capabilities(),
            }),
        }
    }

    fn check(name: &str, result: Result<(), KeyProblem>) -> KeyCheck {
        KeyCheck {
            name: name.into(),
            provider: "p".into(),
            tier: Tier::Paid,
            result,
        }
    }

    #[test]
    fn every_verification_outcome_has_its_label() {
        let provider = |kind| Err(KeyProblem::Provider(ProviderError::new(kind, "why")));
        let cases = [
            (Ok(()), Verification::Valid),
            (
                provider(ProviderErrorKind::InvalidKey),
                Verification::Failed("invalid key", "why".into()),
            ),
            (
                provider(ProviderErrorKind::PermissionDenied),
                Verification::Failed("permission denied", "why".into()),
            ),
            (
                provider(ProviderErrorKind::ModelConfig),
                Verification::Failed("model or configuration error", "why".into()),
            ),
            (
                provider(ProviderErrorKind::Unsupported),
                Verification::Failed("model or configuration error", "why".into()),
            ),
            (
                provider(ProviderErrorKind::Quota),
                Verification::Failed("quota exceeded", "why".into()),
            ),
            (
                provider(ProviderErrorKind::Network),
                Verification::Failed("network or TLS error", "why".into()),
            ),
            (
                provider(ProviderErrorKind::Server),
                Verification::Failed("could not check", "why".into()),
            ),
            (
                Err(KeyProblem::Unusable("no value".into())),
                Verification::Failed("could not check", "no value".into()),
            ),
        ];
        for (result, expected) in cases {
            assert_eq!(verification(&check("k", result)), expected);
        }
        let mut unreadable = key("k", "p");
        unreadable.value = Err("keyring locked".into());
        assert_eq!(
            origin_text(&unreadable),
            "value unavailable: keyring locked"
        );
        assert_eq!(origin_text(&key("k", "p")), "keyring");
    }

    #[test]
    fn results_of_keys_changed_during_the_check_are_dropped() {
        let keys = [key("a", "p"), key("b", "p"), key("c", "q")];
        let providers = [provider("p", None, "m1"), provider("q", None, "m1")];
        let mut checks = KeyChecks::default();
        let id = checks.begin(&keys, &providers);
        assert!(checks.checking());
        assert_eq!(checks.state(&keys[0], &providers), Verification::Checking);

        // `a` replaced from the UI, `c`'s provider got another model elsewhere.
        checks.touch("a");
        let providers_now = [provider("p", None, "m1"), provider("q", None, "m2")];
        let report = KeyReport {
            checks: keys.iter().map(|k| check(&k.name, Ok(()))).collect(),
            warnings: vec!["same value under two tiers".into()],
        };
        checks.finish(id, Ok(report), &keys, &providers_now);
        let states: Vec<_> = keys
            .iter()
            .map(|k| checks.state(k, &providers_now))
            .collect();
        assert_eq!(
            states,
            [
                Verification::NotChecked,
                Verification::Valid,
                Verification::NotChecked
            ]
        );
        assert_eq!(checks.warnings, ["same value under two tiers"]);
        assert!(!checks.checking());
    }

    #[test]
    fn a_stale_report_is_ignored_and_a_failed_check_ends_progress() {
        let keys = [key("a", "p")];
        let providers = [provider("p", None, "m")];
        let mut checks = KeyChecks::default();
        let first = checks.begin(&keys, &providers);
        let second = checks.begin(&keys, &providers);
        let valid = KeyReport {
            checks: vec![check("a", Ok(()))],
            warnings: Vec::new(),
        };
        checks.finish(first, Ok(valid), &keys, &providers);
        assert_eq!(checks.state(&keys[0], &providers), Verification::Checking);
        checks.finish(
            second,
            Err(ApiError::Failed("keyring unavailable".into())),
            &keys,
            &providers,
        );
        assert_eq!(checks.error.as_deref(), Some("keyring unavailable"));
        assert!(!checks.checking());
        assert_eq!(checks.state(&keys[0], &providers), Verification::NotChecked);
    }

    #[test]
    fn approval_is_asked_again_when_key_or_endpoints_moved() {
        let providers = [
            provider("a", Some("https://a"), "m"),
            provider("b", None, "m"),
        ];
        let shown = approval(&key("work", "a"), &providers).unwrap();
        assert_eq!(recheck(&shown, &[key("work", "a")], &providers), Ok(()));

        // Key moved from provider A to B.
        let Err(ApproveError::Changed(moved)) = recheck(&shown, &[key("work", "b")], &providers)
        else {
            panic!("asked again");
        };
        assert_eq!(moved.provider, "b");
        // Only the REST endpoint changed.
        let rest = [provider("a", None, "m")];
        let Err(ApproveError::Changed(changed)) = recheck(&shown, &[key("work", "a")], &rest)
        else {
            panic!("asked again");
        };
        assert_eq!(endpoints_text(&changed.endpoints).1, "none");
        // Key removed.
        assert!(matches!(
            recheck(&shown, &[], &providers),
            Err(ApproveError::Unavailable(_))
        ));
    }

    #[test]
    fn an_unknown_provider_kind_disables_approve() {
        let mut unknown = provider("a", None, "m");
        unknown.details = Err("unknown provider kind `retired`".into());
        assert_eq!(
            approval(&key("work", "a"), &[unknown]),
            Err("unknown provider kind `retired`".into())
        );
    }

    #[test]
    fn add_and_replace_requests() {
        let catalog = Catalog {
            keys: vec![key("work", "b")],
            providers: vec![provider("a", None, "m"), provider("b", None, "m")],
        };
        let add = |value, env, replace| AddForm {
            name: " work ",
            provider: 0,
            free: true,
            value,
            env,
            replace,
        };
        let request = |form: AddForm, running: &[String]| form.request(&catalog, running);
        assert_eq!(
            request(add("", " ", false), &[]).unwrap_err(),
            "enter a value or an environment variable"
        );
        let (by_env, note) = request(add("", " GEMINI_API_KEY ", false), &[]).unwrap();
        assert_eq!(
            (by_env.name.as_str(), by_env.provider.as_str(), by_env.tier),
            ("work", "a", Tier::Free)
        );
        assert_eq!(
            (by_env.env.as_deref(), by_env.value.is_none(), note),
            (Some("GEMINI_API_KEY"), true, None)
        );
        assert_eq!(
            request(add("", "GEMINI_API_KEY", true), &[]).unwrap_err(),
            "enter the new value"
        );

        // A replacement keeps the key's provider; the running profile keeps the old value.
        let (replaced, note) = request(add("secret", "", true), &["work".into()]).unwrap();
        assert_eq!(
            (replaced.provider.as_str(), replaced.env, replaced.replace),
            ("b", None, true)
        );
        assert_eq!(replaced.value.unwrap().expose(), "secret");
        assert_eq!(note, Some(RUNNING_KEEPS_OLD));
        assert_eq!(request(add("secret", "", true), &[]).unwrap().1, None);
    }
}
