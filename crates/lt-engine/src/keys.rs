//! Named keys: values in the secret store under random ids, bindings and approvals in
//! `keys.toml`, references in the config. Ordered so that no failure leaves a removed or
//! replaced value resolvable or a new value orphaned.

use std::sync::Arc;

use lt_core::Credential;
use lt_core::api::{
    AddKey, ApiError, KeyCheck, KeyInfo, KeyProblem, KeyReport, KeyTarget, KeyTargetError,
};
use lt_core::config::{Config, Key, Provider, Tier};
use lt_core::ports::SecretError;
use lt_core::provider::{ProviderError, ProviderErrorKind, ProviderKind};
use url::Url;

use crate::store::{Binding, KeyState, Tx, default_endpoints, endpoints, failed};
use crate::{Ctx, wait};

/// A key ready for use with its provider.
pub(crate) struct ResolvedKey {
    pub provider: Provider,
    pub kind: Arc<dyn ProviderKind>,
    pub tier: Tier,
    pub credential: Credential,
    /// The secret store failed and the environment value is used.
    pub warning: Option<String>,
}

fn secret_error(name: &str, env: Option<&str>, error: &SecretError) -> ApiError {
    match (error, env) {
        (SecretError::Unavailable(e), Some(var)) => failed(format!(
            "secret store unavailable ({e}); key `{name}` can use environment variable `{var}` instead"
        )),
        (SecretError::Unavailable(e), None) => failed(format!(
            "secret store unavailable ({e}); give key `{name}` an environment variable instead"
        )),
        (SecretError::Failed(e), _) => failed(format!("key `{name}`: {e}")),
    }
}

fn unknown_key(name: &str) -> ApiError {
    ApiError::NotFound(format!("unknown key `{name}`"))
}

/// Hosts of the endpoints in `current` that `approved` does not cover, for messages.
fn unapproved(current: &[String], approved: &[String]) -> String {
    current
        .iter()
        .filter(|e| !approved.contains(e))
        .map(|e| {
            Url::parse(e)
                .ok()
                .and_then(|u| u.host_str().map(str::to_owned))
                .unwrap_or_else(|| e.clone())
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Provider, kind and approval of key `name`, without touching its value.
fn usable<'c>(
    ctx: &Ctx,
    config: &'c Config,
    keys: &KeyState,
    name: &str,
) -> Result<(&'c Key, &'c Provider, Arc<dyn ProviderKind>), ApiError> {
    let key = config.keys.get(name).ok_or_else(|| unknown_key(name))?;
    let provider = &config.providers[&key.provider];
    let kind = ctx
        .store
        .kinds
        .get(&provider.kind)
        .cloned()
        .ok_or_else(|| {
            failed(format!(
                "provider `{}`: unknown provider kind `{}`",
                key.provider, provider.kind
            ))
        })?;
    let current = endpoints(&ctx.store, provider).expect("kind is known");
    let approved = keys
        .binding(&key.provider, name)
        .map(|b| b.approved_endpoints.clone())
        .or_else(|| default_endpoints(&ctx.store, provider))
        .expect("kind is known");
    if current != approved {
        return Err(failed(format!(
            "key `{name}` is not approved for {}; approve it for the provider's new endpoints",
            unapproved(&current, &approved)
        )));
    }
    Ok((key, provider, kind))
}

/// Only these say that the key itself is wrong; other failures leave it undecided.
pub fn is_key_rejected(error: &ProviderError) -> bool {
    matches!(
        error.kind,
        ProviderErrorKind::InvalidKey | ProviderErrorKind::PermissionDenied
    )
}

/// Picks the key that receives a pasted value for `tier`, refusing to overwrite a key that is
/// waiting for endpoint approval or cannot be read now.
pub fn key_for_paste(keys: &[KeyInfo], tier: Tier) -> Result<KeyTarget, KeyTargetError> {
    if let Some(key) = keys.iter().find(|k| k.tier == tier) {
        if let Err(error) = &key.value {
            return Err(KeyTargetError::Unreadable {
                name: key.name.clone(),
                error: error.clone(),
            });
        }
        if !key.approved {
            return Err(KeyTargetError::NotApproved {
                name: key.name.clone(),
                provider: key.provider.clone(),
            });
        }
        return Ok(KeyTarget {
            name: key.name.clone(),
            provider: key.provider.clone(),
            tier,
            env_var: key.env_var.clone(),
            replace: true,
        });
    }
    let name = match tier {
        Tier::Free => "free",
        Tier::Paid => "paid",
    };
    Ok(KeyTarget {
        name: name.to_owned(),
        provider: "gemini".to_owned(),
        tier,
        env_var: None,
        replace: false,
    })
}

/// Known to have no value, unlike a value that cannot be read now.
pub(crate) fn is_empty(ctx: &Ctx, config: &Config, keys: &KeyState, name: &str) -> bool {
    let Some(key) = config.keys.get(name) else {
        return true;
    };
    let secret_id = keys
        .binding(&key.provider, name)
        .and_then(|b| b.secret_id.as_deref());
    matches!(ctx.secrets.get(secret_id, key.env_var.as_deref()), Ok(None))
}

/// Key `name` with its value, approved for its provider's current endpoints.
pub(crate) fn resolve(
    ctx: &Ctx,
    config: &Config,
    keys: &KeyState,
    name: &str,
) -> Result<ResolvedKey, ApiError> {
    let (key, provider, kind) = usable(ctx, config, keys, name)?;
    let secret_id = keys
        .binding(&key.provider, name)
        .and_then(|b| b.secret_id.as_deref());
    let resolved = ctx
        .secrets
        .get(secret_id, key.env_var.as_deref())
        .map_err(|e| secret_error(name, key.env_var.as_deref(), &e))?
        .ok_or_else(|| {
            failed(match &key.env_var {
                Some(var) => format!(
                    "key `{name}` has no value: store one or set environment variable `{var}`"
                ),
                None => format!(
                    "key `{name}` has no value: store one or give it an environment variable"
                ),
            })
        })?;
    Ok(ResolvedKey {
        provider: provider.clone(),
        kind,
        tier: key.tier,
        credential: resolved.value,
        warning: resolved.warning,
    })
}

/// Refuses a key change while another process runs with the key.
fn guard_other(tx: &Tx, name: &str) -> Result<(), ApiError> {
    match tx.other_run() {
        Some(run) if run.keys.iter().any(|k| k == name) => Err(ApiError::RunElsewhere(run.clone())),
        _ => Ok(()),
    }
}

/// Stores `value` under a new secret id.
fn store_secret(
    ctx: &Ctx,
    name: &str,
    env: Option<&str>,
    value: &Credential,
) -> Result<String, ApiError> {
    let id = uuid::Uuid::new_v4().to_string();
    ctx.secrets
        .set(&id, value)
        .map_err(|e| secret_error(name, env, &e))?;
    Ok(id)
}

/// Deletes secrets no binding references; failures stay listed for the next key command.
fn collect_garbage(ctx: &Ctx, tx: &Tx, keys: &mut KeyState) -> Vec<String> {
    let mut warnings = Vec::new();
    let before = keys.pending_delete.len();
    let referenced: Vec<String> = keys
        .bindings
        .iter()
        .filter_map(|b| b.secret_id.clone())
        .collect();
    keys.pending_delete.retain(|id| {
        if referenced.contains(id) {
            return false;
        }
        match ctx.secrets.delete(id) {
            Ok(()) => false,
            Err(e) => {
                warnings.push(format!(
                    "a removed key value could not be deleted yet ({e}); it is never used again \
                     and deletion is retried with the next key command"
                ));
                true
            }
        }
    });
    if keys.pending_delete.len() != before
        && let Err(e) = tx.save_keys(keys)
    {
        warnings.push(e.to_string());
    }
    warnings
}

/// Adds key `request.name`, or replaces its value with `request.replace`. Returns warnings
/// and the saved config.
pub(crate) fn add(ctx: &Ctx, request: &AddKey) -> Result<Vec<String>, ApiError> {
    let tx = ctx.store.begin()?;
    let before = tx.config()?;
    let mut keys = tx.keys()?;
    let name = &request.name;
    let provider = before
        .providers
        .get(&request.provider)
        .ok_or_else(|| failed(format!("unknown provider `{}`", request.provider)))?;
    let existing = before.keys.get(name);
    match (existing, request.replace) {
        (Some(_), false) => return Err(failed(format!("key `{name}` already exists"))),
        (None, true) => return Err(unknown_key(name)),
        (Some(key), true) if key.provider != request.provider => {
            return Err(failed(format!(
                "key `{name}` belongs to provider `{}`",
                key.provider
            )));
        }
        (Some(_), true) if request.value.is_none() => {
            return Err(failed("replacing a key needs a value"));
        }
        _ => {}
    }
    guard_other(&tx, name)?;
    let approved = endpoints(&ctx.store, provider).ok_or_else(|| {
        failed(format!(
            "provider `{}`: unknown provider kind `{}`",
            request.provider, provider.kind
        ))
    })?;

    let mut after = before.clone();
    if !request.replace {
        after.keys.insert(
            name.clone(),
            Key {
                provider: request.provider.clone(),
                tier: request.tier,
                env_var: request.env_var.clone(),
            },
        );
    }
    ctx.store.check(&after)?;

    let secret_id = request
        .value
        .as_ref()
        .map(|v| store_secret(ctx, name, request.env_var.as_deref(), v))
        .transpose()?;
    let keys_before = keys.clone();
    let old = keys.binding(&request.provider, name).cloned();
    keys.unbind(&request.provider, name);
    keys.bindings.push(Binding {
        provider: request.provider.clone(),
        key: name.clone(),
        secret_id: secret_id.clone(),
        approved_endpoints: if request.replace {
            old.map(|b| b.approved_endpoints)
                .or_else(|| default_endpoints(&ctx.store, provider))
                .expect("kind is known")
        } else {
            approved
        },
    });
    let saved = tx
        .save_keys_durable(&keys)
        .and_then(|durable| tx.commit(&before, &after).map(|()| durable));
    match saved {
        Err(e) => {
            // Back to the old binding; the new value goes to the delete list.
            let mut restore = keys_before;
            restore.pending_delete.extend(secret_id);
            match tx.save_keys_durable(&restore) {
                Ok(true) => {
                    collect_garbage(ctx, &tx, &mut restore);
                }
                Ok(false) => {
                    tracing::warn!("restored key bindings not synced; deferring secret cleanup");
                }
                Err(restore_error) => {
                    tracing::warn!("restoring key bindings: {restore_error}");
                }
            }
            Err(e)
        }
        Ok(durable) => {
            let warnings = if durable {
                collect_garbage(ctx, &tx, &mut keys)
            } else {
                Vec::new()
            };
            let changed_keys = request
                .value
                .as_ref()
                .map(|_| name.clone())
                .into_iter()
                .collect();
            ctx.notify_changed_keys(after, changed_keys);
            Ok(warnings)
        }
    }
}

/// Removes key `name`: it stops resolving at once, its value is deleted. Returns warnings.
pub(crate) fn remove(ctx: &Ctx, name: &str) -> Result<Vec<String>, ApiError> {
    let tx = ctx.store.begin()?;
    let before = tx.config()?;
    let key = before.keys.get(name).ok_or_else(|| unknown_key(name))?;
    guard_other(&tx, name)?;
    if tx
        .run
        .as_ref()
        .is_some_and(|r| r.keys.iter().any(|k| k == name))
    {
        return Err(failed(format!(
            "key `{name}` is used by the running translation"
        )));
    }
    let users: Vec<_> = before
        .profiles
        .iter()
        .filter(|p| p.directions.iter().any(|d| d.key == name))
        .map(|p| format!("`{}`", p.name))
        .collect();
    if !users.is_empty() {
        return Err(failed(format!(
            "key `{name}` is used by profile {}",
            users.join(", ")
        )));
    }
    let mut keys = tx.keys()?;
    let mut after = before.clone();
    after.keys.shift_remove(name);
    // Remove from config first so an uncommitted config write never destroys the working binding.
    tx.save(&before, &after)?;
    keys.unbind(&key.provider, name);
    let durable = tx.save_keys_durable(&keys)?;
    let warnings = if durable {
        collect_garbage(ctx, &tx, &mut keys)
    } else {
        Vec::new()
    };
    ctx.notify_changed(after, None, Vec::new());
    Ok(warnings)
}

/// Sets or clears the environment variable of key `name`. Returns warnings.
pub(crate) fn set_env(ctx: &Ctx, name: &str, env: Option<String>) -> Result<Vec<String>, ApiError> {
    let tx = ctx.store.begin()?;
    let before = tx.config()?;
    let mut after = before.clone();
    after
        .keys
        .get_mut(name)
        .ok_or_else(|| unknown_key(name))?
        .env_var = env;
    tx.save(&before, &after)?;
    let warnings = collect_garbage(ctx, &tx, &mut tx.keys()?);
    ctx.notify_changed(after, None, Vec::new());
    Ok(warnings)
}

/// Approves key `name` for its provider's current endpoints.
pub(crate) fn approve(ctx: &Ctx, name: &str) -> Result<Vec<String>, ApiError> {
    let tx = ctx.store.begin()?;
    let config = tx.config()?;
    let key = config.keys.get(name).ok_or_else(|| unknown_key(name))?;
    guard_other(&tx, name)?;
    let provider = &config.providers[&key.provider];
    let approved = endpoints(&ctx.store, provider).ok_or_else(|| {
        failed(format!(
            "provider `{}`: unknown provider kind `{}`",
            key.provider, provider.kind
        ))
    })?;
    let mut keys = tx.keys()?;
    match keys
        .bindings
        .iter_mut()
        .find(|b| b.provider == key.provider && b.key == *name)
    {
        Some(binding) => binding.approved_endpoints = approved,
        None => keys.bindings.push(Binding {
            provider: key.provider.clone(),
            key: name.to_owned(),
            secret_id: None,
            approved_endpoints: approved,
        }),
    }
    tx.save_keys(&keys)?;
    let warnings = collect_garbage(ctx, &tx, &mut keys);
    ctx.notify_changed_keys(config, vec![name.to_owned()]);
    Ok(warnings)
}

pub(crate) fn list(ctx: &Ctx) -> Result<Vec<KeyInfo>, ApiError> {
    let config = ctx.store.config()?;
    let keys = ctx.store.keys()?;
    Ok(config
        .keys
        .iter()
        .map(|(name, key)| {
            let approved = usable(ctx, &config, &keys, name).is_ok();
            let secret_id = keys
                .binding(&key.provider, name)
                .and_then(|b| b.secret_id.as_deref());
            let (value, warning) = match ctx.secrets.get(secret_id, key.env_var.as_deref()) {
                Ok(Some(r)) => (Ok(Some((r.origin, r.value.expose().len()))), r.warning),
                Ok(None) => (Ok(None), None),
                Err(e) => (Err(e.to_string()), None),
            };
            KeyInfo {
                name: name.clone(),
                provider: key.provider.clone(),
                tier: key.tier,
                env_var: key.env_var.clone(),
                value,
                approved,
                warning,
            }
        })
        .collect())
}

/// Verifies every key with its own provider, and warns about values shared across tiers.
pub(crate) fn check(ctx: &Ctx) -> Result<KeyReport, ApiError> {
    let config = ctx.store.config()?;
    let keys = ctx.store.keys()?;
    let mut checks = Vec::new();
    let mut resolved: Vec<(String, Tier, Credential)> = Vec::new();
    let mut warnings = Vec::new();
    for (name, key) in &config.keys {
        let result = match resolve(ctx, &config, &keys, name) {
            Ok(r) => {
                if let Some(warning) = r.warning {
                    warnings.push(format!("key `{name}`: {warning}"));
                }
                let verified = wait(r.kind.verify(&r.provider, &r.credential));
                resolved.push((name.clone(), r.tier, r.credential));
                verified.map_err(KeyProblem::Provider)
            }
            Err(e) => Err(KeyProblem::Unusable(e.to_string())),
        };
        checks.push(KeyCheck {
            name: name.clone(),
            provider: key.provider.clone(),
            tier: key.tier,
            result,
        });
    }
    for (i, (a, tier_a, value_a)) in resolved.iter().enumerate() {
        for (b, tier_b, value_b) in &resolved[i + 1..] {
            if tier_a != tier_b && value_a.same_value(value_b) {
                warnings.push(format!("keys `{a}` and `{b}` use the same key value"));
            }
        }
    }
    Ok(KeyReport { checks, warnings })
}

/// Verifies a single named key with its provider and returns only the warnings that concern it
/// (env fallback, value shared with a key of another tier). Other keys are never verified.
pub(crate) fn check_one(ctx: &Ctx, name: &str) -> Result<KeyReport, ApiError> {
    let config = ctx.store.config()?;
    let key = config.keys.get(name).ok_or_else(|| unknown_key(name))?;
    let keys = ctx.store.keys()?;
    let mut warnings = Vec::new();
    let result = match resolve(ctx, &config, &keys, name) {
        Ok(r) => {
            if let Some(warning) = r.warning {
                warnings.push(format!("key `{name}`: {warning}"));
            }
            let verified = wait(r.kind.verify(&r.provider, &r.credential));
            for (other_name, other_key) in &config.keys {
                if other_name == name || other_key.tier == key.tier {
                    continue;
                }
                let secret_id = keys
                    .binding(&other_key.provider, other_name)
                    .and_then(|b| b.secret_id.as_deref());
                if let Ok(Some(other)) = ctx.secrets.get(secret_id, other_key.env_var.as_deref())
                    && r.credential.same_value(&other.value)
                {
                    warnings.push(format!(
                        "keys `{name}` and `{other_name}` use the same key value"
                    ));
                }
            }
            verified.map_err(KeyProblem::Provider)
        }
        Err(e) => Err(KeyProblem::Unusable(e.to_string())),
    };
    Ok(KeyReport {
        checks: vec![KeyCheck {
            name: name.to_owned(),
            provider: key.provider.clone(),
            tier: key.tier,
            result,
        }],
        warnings,
    })
}
