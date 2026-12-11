//! Provider listing, target languages and preset voices (cached per provider configuration).

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use lt_core::api::{ApiError, ProviderDetails, ProviderInfo};
use lt_core::config::Config;
use lt_core::provider::{ProviderErrorKind, TargetLanguages, Voice};

use crate::keys::resolve;
use crate::store::failed;
use crate::{Ctx, wait};

/// How long a voice list is used without asking the provider again.
const VOICE_CACHE: Duration = Duration::from_hours(24);

pub(crate) fn providers(ctx: &Ctx) -> Result<Vec<ProviderInfo>, ApiError> {
    let config = ctx.store.config()?;
    Ok(config
        .providers
        .iter()
        .map(|(id, provider)| ProviderInfo {
            id: id.clone(),
            provider: provider.clone(),
            details: match ctx.store.kinds.get(&provider.kind) {
                Some(kind) => Ok(ProviderDetails {
                    endpoints: kind.endpoints(provider),
                    model: kind.model(provider),
                    capabilities: kind.capabilities(),
                }),
                None => Err(format!("unknown provider kind `{}`", provider.kind)),
            },
        })
        .collect())
}

fn kind_of<'c>(
    ctx: &Ctx,
    config: &'c Config,
    id: &str,
) -> Result<
    (
        &'c lt_core::config::Provider,
        std::sync::Arc<dyn lt_core::provider::ProviderKind>,
    ),
    ApiError,
> {
    let provider = config
        .providers
        .get(id)
        .ok_or_else(|| failed(format!("unknown provider `{id}`")))?;
    let kind = ctx
        .store
        .kinds
        .get(&provider.kind)
        .cloned()
        .ok_or_else(|| {
            failed(format!(
                "provider `{id}`: unknown provider kind `{}`",
                provider.kind
            ))
        })?;
    Ok((provider, kind))
}

pub(crate) fn languages(ctx: &Ctx, id: &str) -> Result<TargetLanguages, ApiError> {
    let config = ctx.store.config()?;
    Ok(kind_of(ctx, &config, id)?.1.capabilities().target_languages)
}

/// Voices of provider `id` for `language`, through key `key` or the provider's first usable
/// key. A failed lookup falls back to the last list of the same provider configuration.
pub(crate) fn voices(
    ctx: &Ctx,
    id: &str,
    language: &str,
    key: Option<&str>,
) -> Result<Vec<Voice>, ApiError> {
    let cache_gen = ctx.voices_gen.load(Ordering::Acquire);
    let config = ctx.store.config()?;
    let (provider, kind) = kind_of(ctx, &config, id)?;
    if !kind.capabilities().voice_selection {
        return Err(failed(format!("provider `{id}` has no voice selection")));
    }
    if let Some(name) = key {
        let owner = &config
            .keys
            .get(name)
            .ok_or_else(|| failed(format!("unknown key `{name}`")))?
            .provider;
        if owner != id {
            return Err(failed(format!(
                "key `{name}` belongs to provider `{owner}`, not `{id}`"
            )));
        }
    }
    let keys = ctx.store.keys()?;
    let resolved = match key {
        Some(name) => resolve(ctx, &config, &keys, name)?,
        None => config
            .keys
            .iter()
            .filter(|(_, k)| k.provider == id)
            .find_map(|(name, _)| resolve(ctx, &config, &keys, name).ok())
            .ok_or_else(|| failed(format!("a usable key of provider `{id}` is required")))?,
    };
    let cache_key = (
        id.to_owned(),
        toml::to_string(provider).expect("provider serializes"),
        language.to_owned(),
    );
    let cached = ctx
        .voices
        .lock()
        .expect("voice cache")
        .get(&cache_key)
        .cloned();
    if let Some((at, voices)) = &cached
        && at.elapsed() < VOICE_CACHE
    {
        return Ok(voices.clone());
    }
    match wait(kind.voices(provider, language, &resolved.credential)) {
        Ok(voices) => {
            let mut cache = ctx.voices.lock().expect("voice cache");
            if ctx.voices_gen.load(Ordering::Acquire) == cache_gen {
                cache.insert(cache_key, (Instant::now(), voices.clone()));
            }
            Ok(voices)
        }
        Err(e)
            if matches!(
                e.kind,
                ProviderErrorKind::Network | ProviderErrorKind::Server
            ) =>
        {
            cached.map(|(_, v)| v).ok_or_else(|| failed(e.message))
        }
        Err(e) => Err(failed(e.message)),
    }
}

/// Drops cached voice lists whose provider was edited or removed.
pub(crate) fn invalidate_voices(ctx: &Ctx, after: &Config) {
    let mut cache = ctx.voices.lock().expect("voice cache");
    ctx.voices_gen.fetch_add(1, Ordering::AcqRel);
    cache.retain(|(id, serialized, _), _| {
        after
            .providers
            .get(id)
            .is_some_and(|p| toml::to_string(p).ok().as_deref() == Some(serialized.as_str()))
    });
}
