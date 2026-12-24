//! Work on keys. A check may take long, so it runs beside the jobs. The value of a key goes to
//! the engine only: neither results nor errors carry it.

use lt_engine::api::{
    AddKey, KeyInfo, KeyProblem, KeyReport, SETUP_LISTEN_DIRECTION, SETUP_PROFILE,
};
use lt_engine::config::Tier;
use lt_engine::provider::Endpoints;
use lt_engine::{Credential, EngineHandle, is_key_rejected};

use super::model::{KeyCheck, KeyVerdict};

/// The provider of a new key, as for `lt keys add`.
pub const PROVIDER: &str = "gemini";

/// A change of the stored keys.
#[derive(Debug)]
pub enum KeyCommand {
    Add {
        name: String,
        tier: Tier,
        value: Credential,
    },
    Replace {
        name: String,
        value: Credential,
    },
    Check(String),
    /// Allows the key for the changed endpoint of its provider.
    Approve(String),
    Remove(String),
}

impl KeyCommand {
    pub(super) fn key(&self) -> &str {
        match self {
            Self::Add { name, .. }
            | Self::Replace { name, .. }
            | Self::Check(name)
            | Self::Approve(name)
            | Self::Remove(name) => name,
        }
    }
}

fn unusable(why: &impl ToString) -> KeyCheck {
    KeyCheck {
        verdict: KeyVerdict::Unusable(why.to_string()),
        warnings: Vec::new(),
    }
}

fn verdict(report: KeyReport) -> KeyCheck {
    KeyCheck {
        verdict: match report.checks.into_iter().next().map(|c| c.result) {
            Some(Ok(())) => KeyVerdict::Works,
            Some(Err(KeyProblem::Provider(e))) if is_key_rejected(&e) => KeyVerdict::Rejected(e),
            Some(Err(KeyProblem::Provider(e))) => KeyVerdict::NotChecked(e),
            Some(Err(KeyProblem::Unusable(why))) => KeyVerdict::Unusable(why),
            None => KeyVerdict::Unusable("the key was not checked".into()),
        },
        warnings: report.warnings,
    }
}

/// The addresses the provider of `key` has now.
async fn addresses(engine: &EngineHandle, key: &KeyInfo) -> Vec<String> {
    let providers = engine.providers().await.unwrap_or_default();
    let details = providers
        .into_iter()
        .find(|p| p.id == key.provider)
        .and_then(|p| p.details.ok());
    details.map_or_default(|d| listed(&d.endpoints))
}

pub(super) fn listed(endpoints: &Endpoints) -> Vec<String> {
    let session = std::iter::once(&endpoints.session);
    session.chain(&endpoints.rest).cloned().collect()
}

pub(super) async fn check(engine: &EngineHandle, name: &str) -> KeyCheck {
    let keys = match engine.keys().await {
        Ok(keys) => keys,
        Err(e) => return unusable(&e),
    };
    if let Some(key) = keys.iter().find(|k| k.name == name && !k.approved) {
        return KeyCheck {
            verdict: KeyVerdict::NotApproved(addresses(engine, key).await),
            warnings: Vec::new(),
        };
    }
    match engine.check_key(name).await {
        Ok(report) => verdict(report),
        Err(e) => unusable(&e),
    }
}

/// Stores the value of `request`, as pasted, and checks it.
pub(super) async fn store(engine: &EngineHandle, mut request: AddKey) -> KeyCheck {
    let name = request.name.clone();
    let value = request.value.as_ref().map_or("", |v| v.expose().trim());
    if value.is_empty() {
        return unusable(&"the key has no value");
    }
    request.value = Some(Credential::new(value));
    match engine.add_key(request).await {
        Ok(warnings) => check_after(engine, &name, warnings).await,
        Err(e) => unusable(&e),
    }
}

/// Checks a key whose change ended with `warnings`.
async fn check_after(engine: &EngineHandle, name: &str, warnings: Vec<String>) -> KeyCheck {
    let mut checked = check(engine, name).await;
    checked.warnings.splice(0..0, warnings);
    checked
}

pub(super) fn new_key(name: String, tier: Tier, value: Credential) -> AddKey {
    AddKey {
        name,
        provider: PROVIDER.into(),
        tier,
        env_var: None,
        value: Some(value),
        replace: false,
    }
}

/// A new value for `key`.
pub(super) fn replacement(key: &KeyInfo, value: Credential) -> AddKey {
    AddKey {
        name: key.name.clone(),
        provider: key.provider.clone(),
        tier: key.tier,
        env_var: key.env_var.clone(),
        value: Some(value),
        replace: true,
    }
}

pub(super) async fn approve(engine: &EngineHandle, name: &str) -> KeyCheck {
    match engine.approve_key(name).await {
        Ok(warnings) => check_after(engine, name, warnings).await,
        Err(e) => unusable(&e),
    }
}

/// Stores a value pasted into the wizard and checks it. It replaces that of such a key of `tier`
/// only when nothing can be lost: the key has no value, or is `rejected`.
pub(super) async fn paste(
    engine: &EngineHandle,
    tier: Tier,
    value: Credential,
    rejected: Option<&str>,
) -> (String, KeyCheck) {
    let keys = match engine.keys().await {
        Ok(keys) => keys,
        Err(e) => return (String::new(), unusable(&e)),
    };
    let free = keys.iter().find(|k| {
        k.provider == PROVIDER
            && k.tier == tier
            && k.approved
            && (k.is_empty() || rejected == Some(k.name.as_str()))
    });
    let request = match free {
        Some(key) => replacement(key, value),
        None => new_key(unused_name(&keys, tier), tier, value),
    };
    (request.name.clone(), store(engine, request).await)
}

/// `paid`, `paid_2`, `paid_3`...
fn unused_name(keys: &[KeyInfo], tier: Tier) -> String {
    let base = match tier {
        Tier::Free => "free",
        Tier::Paid => "paid",
    };
    std::iter::once(base.to_owned())
        .chain((2..u32::MAX).map(|n| format!("{base}_{n}")))
        .find(|name| keys.iter().all(|k| k.name != *name))
        .expect("some number is free")
}

/// The stored key `lt setup` would use.
pub(super) async fn find(engine: &EngineHandle) -> Option<(String, KeyCheck)> {
    let keys = engine.keys().await.ok()?;
    let profiles = engine.profiles().await.unwrap_or_default();
    let preferred = profiles
        .iter()
        .find(|p| p.name == SETUP_PROFILE)
        .and_then(|p| p.directions.iter().find(|d| d.id == SETUP_LISTEN_DIRECTION))
        .map(|d| d.key.as_str());
    let found = engine.find_working_key(&keys, preferred).await?;
    let checked = KeyCheck {
        verdict: found
            .unchecked
            .map_or(KeyVerdict::Works, KeyVerdict::NotChecked),
        warnings: found.warnings,
    };
    Some((found.name, checked))
}
