//! The engine: one frontend-neutral control surface over devices, providers, keys, profiles
//! and translation runs. Frontends use [`EngineHandle`] and the re-exported core types only.

mod actor;
mod catalog;
mod devices;
mod direction;
mod keys;
mod run;
mod store;

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::Instant;

pub use lt_core::{Credential, api, config, cost, ports, provider};
pub use store::Paths;

use lt_core::api::{
    AddKey, ApiError, Delivery, DeviceList, Draft, Event, EventKind, KeyInfo, KeyReport,
    ProviderInfo, RunEnd, RunId, Settings, ShutdownReport, StartRequest, Status,
};
use lt_core::config::{Config, Device, Profile};
use lt_core::ports::{AudioBackend, DeviceBackend, HostServices, SecretStore, SpeechOutputFactory};
use lt_core::provider::{ProviderRegistry, TargetLanguages, Voice};
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::actor::{Actor, Command};
use crate::store::{Store, failed};

/// Events kept for slow subscribers before they lag.
const EVENT_BUFFER: usize = 1024;

/// Adapters the engine runs on.
pub struct Deps {
    pub audio: Arc<dyn AudioBackend>,
    pub outputs: Arc<dyn SpeechOutputFactory>,
    pub devices: Arc<dyn DeviceBackend>,
    pub host: Arc<dyn HostServices>,
    pub secrets: Arc<dyn SecretStore>,
    pub kinds: ProviderRegistry,
    pub paths: Paths,
}

struct PublishState {
    seq: u64,
    /// Runs that have already published `RunEnded`; direction events for them are dropped.
    retired: HashSet<RunId>,
}

/// Publishes events in sequence order under a single synchronization boundary.
pub(crate) struct Publisher {
    tx: broadcast::Sender<Event>,
    state: Mutex<PublishState>,
}

pub(crate) struct PublishGuard<'a> {
    tx: &'a broadcast::Sender<Event>,
    state: std::sync::MutexGuard<'a, PublishState>,
}

impl PublishGuard<'_> {
    pub fn seq(&self) -> u64 {
        self.state.seq
    }

    pub fn publish(&mut self, run_id: Option<RunId>, kind: EventKind) {
        if run_id.is_some_and(|id| self.state.retired.contains(&id)) {
            return;
        }
        self.send(run_id, kind);
    }

    pub fn publish_terminal(&mut self, run_id: RunId, end: RunEnd) {
        self.send(Some(run_id), EventKind::RunEnded(end));
        self.state.retired.insert(run_id);
    }

    fn send(&mut self, run_id: Option<RunId>, kind: EventKind) {
        self.state.seq += 1;
        // No subscribers is fine.
        let _ = self.tx.send(Event {
            run_id,
            seq: self.state.seq,
            kind,
        });
    }
}

impl Publisher {
    pub fn with_lock<R>(&self, f: impl FnOnce(&mut PublishGuard<'_>) -> R) -> R {
        let mut guard = PublishGuard {
            tx: &self.tx,
            state: self.state.lock().expect("event sequence"),
        };
        f(&mut guard)
    }

    pub fn publish(&self, run_id: Option<RunId>, kind: EventKind) {
        self.with_lock(|g| g.publish(run_id, kind));
    }

    /// Publishes an actor-level event (such as a teardown warning) even after `RunEnded`.
    pub fn publish_actor(&self, run_id: Option<RunId>, kind: EventKind) {
        self.with_lock(|g| g.send(run_id, kind));
    }

    pub fn seq(&self) -> u64 {
        self.state.lock().expect("event sequence").seq
    }
}

type VoiceCache = HashMap<(String, String, String), (Instant, Vec<Voice>)>;

/// Everything engine operations work with.
pub(crate) struct Ctx {
    pub store: Store,
    pub secrets: Arc<dyn SecretStore>,
    pub audio: Arc<dyn AudioBackend>,
    pub outputs: Arc<dyn SpeechOutputFactory>,
    pub devices: Arc<dyn DeviceBackend>,
    pub voices: Mutex<VoiceCache>,
    /// Bumped on every voice cache invalidation so in-flight lookups cannot repopulate stale entries.
    pub voices_gen: AtomicU64,
    /// Latest successful named-profile start pending persistence as `last_profile`.
    pub remember: Mutex<Option<(RunId, String)>>,
    /// Retained shutdown report so callers racing actor exit still receive it.
    pub shutdown_report: Mutex<Option<ShutdownReport>>,
    pub events: Arc<Publisher>,
}

/// Runs an async adapter call from blocking engine code.
pub(crate) fn wait<F: Future>(future: F) -> F::Output {
    tokio::runtime::Handle::current().block_on(future)
}

/// Receives engine events; a subscriber that falls behind gets a [`Delivery::Lagged`].
pub struct Subscription(broadcast::Receiver<Event>);

impl Subscription {
    /// The next delivery; `None` once the engine is gone.
    pub async fn recv(&mut self) -> Option<Delivery> {
        match self.0.recv().await {
            Ok(event) => Some(Delivery::Event(event)),
            Err(broadcast::error::RecvError::Lagged(n)) => Some(Delivery::Lagged(n)),
            Err(broadcast::error::RecvError::Closed) => None,
        }
    }
}

/// Control surface of a running engine. Cheap to clone.
#[derive(Clone)]
pub struct EngineHandle {
    commands: mpsc::UnboundedSender<Command>,
    ctx: Arc<Ctx>,
}

/// Starts an engine on the current tokio runtime. Touches no file or device until asked.
pub fn start(deps: Deps) -> EngineHandle {
    let (tx, _) = broadcast::channel(EVENT_BUFFER);
    let ctx = Arc::new(Ctx {
        store: Store {
            host: deps.host,
            kinds: deps.kinds,
            paths: deps.paths,
        },
        secrets: deps.secrets,
        audio: deps.audio,
        outputs: deps.outputs,
        devices: deps.devices,
        voices: Mutex::new(HashMap::new()),
        voices_gen: AtomicU64::new(0),
        remember: Mutex::new(None),
        shutdown_report: Mutex::new(None),
        events: Arc::new(Publisher {
            tx,
            state: Mutex::new(PublishState {
                seq: 0,
                retired: HashSet::new(),
            }),
        }),
    });
    let (commands, rx) = mpsc::unbounded_channel();
    Actor::spawn(ctx.clone(), rx);
    EngineHandle { commands, ctx }
}

fn gone() -> ApiError {
    failed("the engine has shut down")
}

/// Changes profiles or settings under the state lock; returns the saved config.
fn mutate(
    ctx: &Ctx,
    change: impl FnOnce(&mut Config) -> Result<(), ApiError>,
) -> Result<Config, ApiError> {
    let tx = ctx.store.begin()?;
    let before = tx.config()?;
    let mut after = before.clone();
    change(&mut after)?;
    tx.save(&before, &after)?;
    Ok(after)
}

fn profile_mut<'c>(config: &'c mut Config, name: &str) -> Result<&'c mut Profile, ApiError> {
    config
        .profiles
        .iter_mut()
        .find(|p| p.name == name)
        .ok_or_else(|| ApiError::NotFound(format!("no profile `{name}`")))
}

impl EngineHandle {
    async fn ask<T>(&self, command: impl FnOnce(oneshot::Sender<T>) -> Command) -> Option<T> {
        let (tx, rx) = oneshot::channel();
        self.commands.send(command(tx)).ok()?;
        rx.await.ok()
    }

    /// Runs a blocking operation off the async runtime.
    async fn op<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Ctx) -> Result<T, ApiError> + Send + 'static,
    ) -> Result<T, ApiError> {
        let ctx = self.ctx.clone();
        tokio::task::spawn_blocking(move || f(&ctx))
            .await
            .map_err(|e| failed(e.to_string()))?
    }

    /// Like [`Self::op`] for config changes; a running profile follows the change.
    async fn change<T: Send + 'static>(
        &self,
        renamed: Option<(String, String)>,
        f: impl FnOnce(&Ctx) -> Result<(T, Config), ApiError> + Send + 'static,
    ) -> Result<T, ApiError> {
        let (value, after) = self.op(f).await?;
        // A gone actor has no run to update.
        let _ = self.commands.send(Command::Changed {
            after: Box::new(after),
            renamed,
        });
        Ok(value)
    }

    // ------------------------------------------------------------ runs

    /// Starts a profile, the last profile or an ad-hoc direction; switches if one runs.
    pub async fn start(&self, request: StartRequest) -> Result<RunId, ApiError> {
        self.ask(|reply| Command::Start(request, reply))
            .await
            .unwrap_or_else(|| Err(gone()))
    }

    /// Stops the run at once and returns its final usage; teardown continues in background.
    pub async fn stop(&self) -> Option<RunEnd> {
        self.ask(Command::Stop).await.flatten()
    }

    pub async fn status(&self) -> Status {
        self.ask(Command::Status).await.unwrap_or(Status {
            run: None,
            last_outcome: None,
            seq: self.ctx.events.seq(),
        })
    }

    pub fn subscribe(&self) -> Subscription {
        Subscription(self.ctx.events.tx.subscribe())
    }

    /// Stops the run and waits (at most the teardown budget) for its teardown.
    pub async fn shutdown(&self) -> ShutdownReport {
        if let Some(report) = self.ask(Command::Shutdown).await {
            return report;
        }
        self.ctx
            .shutdown_report
            .lock()
            .expect("shutdown report")
            .clone()
            .unwrap_or(ShutdownReport {
                end: None,
                abandoned: Vec::new(),
            })
    }

    // ------------------------------------------------------------ devices

    pub async fn devices(&self) -> Result<DeviceList, ApiError> {
        self.op(devices::list).await
    }

    pub async fn add_device(&self, device: Device) -> Result<(), ApiError> {
        self.op(move |ctx| devices::add(ctx, &device)).await
    }

    pub async fn remove_device(&self, id: &str) -> Result<(), ApiError> {
        let id = id.to_owned();
        self.op(move |ctx| devices::remove(ctx, &id)).await
    }

    pub async fn persist_device(&self, id: &str, persist: bool) -> Result<(), ApiError> {
        let id = id.to_owned();
        self.op(move |ctx| devices::persist(ctx, &id, persist))
            .await
    }

    /// Regenerates the persistence file and reports orphaned endpoints.
    pub async fn reconcile_devices(&self) -> Result<DeviceList, ApiError> {
        self.op(devices::reconcile).await
    }

    // ------------------------------------------------------------ providers

    pub async fn providers(&self) -> Result<Vec<ProviderInfo>, ApiError> {
        self.op(catalog::providers).await
    }

    pub async fn languages(&self, provider: &str) -> Result<TargetLanguages, ApiError> {
        let provider = provider.to_owned();
        self.op(move |ctx| catalog::languages(ctx, &provider)).await
    }

    pub async fn voices(
        &self,
        provider: &str,
        language: &str,
        key: Option<&str>,
    ) -> Result<Vec<Voice>, ApiError> {
        let (provider, language) = (provider.to_owned(), language.to_owned());
        let key = key.map(str::to_owned);
        self.op(move |ctx| catalog::voices(ctx, &provider, &language, key.as_deref()))
            .await
    }

    // ------------------------------------------------------------ keys

    pub async fn keys(&self) -> Result<Vec<KeyInfo>, ApiError> {
        self.op(keys::list).await
    }

    /// Adds or replaces a key; returns warnings.
    pub async fn add_key(&self, request: AddKey) -> Result<Vec<String>, ApiError> {
        self.change(None, move |ctx| keys::add(ctx, &request)).await
    }

    pub async fn set_key_env(
        &self,
        name: &str,
        env: Option<String>,
    ) -> Result<Vec<String>, ApiError> {
        let name = name.to_owned();
        self.change(None, move |ctx| keys::set_env(ctx, &name, env))
            .await
    }

    /// Approves a key for its provider's current endpoints.
    pub async fn approve_key(&self, name: &str) -> Result<Vec<String>, ApiError> {
        let name = name.to_owned();
        self.op(move |ctx| keys::approve(ctx, &name)).await
    }

    /// Removes a key; returns warnings (for example a value not yet deleted).
    pub async fn remove_key(&self, name: &str) -> Result<Vec<String>, ApiError> {
        let name = name.to_owned();
        self.change(None, move |ctx| keys::remove(ctx, &name)).await
    }

    pub async fn check_keys(&self) -> Result<KeyReport, ApiError> {
        self.op(keys::check).await
    }

    // ------------------------------------------------------------ profiles and settings

    pub async fn profiles(&self) -> Result<Vec<Profile>, ApiError> {
        self.op(|ctx| Ok(ctx.store.config()?.profiles)).await
    }

    pub async fn create_profile(&self, profile: Profile) -> Result<(), ApiError> {
        self.change(None, move |ctx| {
            let after = mutate(ctx, |c| {
                if c.profiles.iter().any(|p| p.name == profile.name) {
                    return Err(failed(format!("profile `{}` already exists", profile.name)));
                }
                c.profiles.push(profile);
                Ok(())
            })?;
            Ok(((), after))
        })
        .await
    }

    /// Saves changes to an existing profile; a running profile restarts with them.
    pub async fn update_profile(&self, profile: Profile) -> Result<(), ApiError> {
        self.change(None, move |ctx| {
            let after = mutate(ctx, |c| {
                let name = profile.name.clone();
                *profile_mut(c, &name)? = profile;
                Ok(())
            })?;
            Ok(((), after))
        })
        .await
    }

    pub async fn rename_profile(&self, old: &str, new: &str) -> Result<(), ApiError> {
        let (old, new) = (old.to_owned(), new.to_owned());
        let renamed = Some((old.clone(), new.clone()));
        self.change(renamed, move |ctx| {
            let tx = ctx.store.begin()?;
            let before = tx.config()?;
            let mut after = before.clone();
            if after.profiles.iter().any(|p| p.name == new) {
                return Err(failed(format!("profile `{new}` already exists")));
            }
            profile_mut(&mut after, &old)?.name.clone_from(&new);
            if after.last_profile.as_deref() == Some(old.as_str()) {
                after.last_profile = Some(new.clone());
            }
            tx.save(&before, &after)?;
            let mut remember = ctx.remember.lock().expect("remember");
            if let Some((_, pending)) = &mut *remember
                && *pending == old
            {
                pending.clone_from(&new);
            }
            Ok(((), after))
        })
        .await
    }

    pub async fn duplicate_profile(&self, name: &str, copy: &str) -> Result<(), ApiError> {
        let (name, copy) = (name.to_owned(), copy.to_owned());
        self.change(None, move |ctx| {
            let after = mutate(ctx, |c| {
                if c.profiles.iter().any(|p| p.name == copy) {
                    return Err(failed(format!("profile `{copy}` already exists")));
                }
                let mut duplicate = profile_mut(c, &name)?.clone();
                duplicate.name = copy;
                c.profiles.push(duplicate);
                Ok(())
            })?;
            Ok(((), after))
        })
        .await
    }

    /// Deletes a profile, stopping it first if it runs here.
    pub async fn delete_profile(&self, name: &str) -> Result<(), ApiError> {
        if self.ask(Command::Running).await.flatten().as_deref() == Some(name) {
            self.stop().await;
        }
        let name = name.to_owned();
        self.change(None, move |ctx| {
            let tx = ctx.store.begin()?;
            let before = tx.config()?;
            let mut after = before.clone();
            profile_mut(&mut after, &name)?;
            after.profiles.retain(|p| p.name != name);
            if after.last_profile.as_deref() == Some(name.as_str()) {
                after.last_profile = None;
            }
            tx.save(&before, &after)?;
            let mut remember = ctx.remember.lock().expect("remember");
            if let Some((_, pending)) = &*remember
                && *pending == name
            {
                *remember = None;
            }
            Ok(((), after))
        })
        .await
    }

    pub async fn settings(&self) -> Result<Settings, ApiError> {
        self.op(|ctx| {
            Ok(Settings {
                auto_start: ctx.store.config()?.auto_start,
            })
        })
        .await
    }

    pub async fn set_settings(&self, settings: Settings) -> Result<(), ApiError> {
        self.op(move |ctx| {
            mutate(ctx, |c| {
                c.auto_start = settings.auto_start;
                Ok(())
            })
            .map(drop)
        })
        .await
    }

    // ------------------------------------------------------------ drafts

    /// The config file as a draft, with the revision it was taken from.
    pub async fn export_draft(&self) -> Result<Draft, ApiError> {
        self.op(|ctx| ctx.store.export()).await
    }

    /// Replaces the whole config, if it is still at the draft's revision.
    pub async fn apply_draft(&self, draft: Draft) -> Result<(), ApiError> {
        self.change(None, move |ctx| {
            let after = ctx.store.begin()?.apply(&draft)?;
            catalog::invalidate_voices(ctx, &after);
            Ok(((), after))
        })
        .await
    }
}

#[cfg(test)]
mod tests;
