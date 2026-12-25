//! The engine: one frontend-neutral control surface over devices, providers, keys, profiles
//! and translation runs. Frontends use [`EngineHandle`] and the re-exported core types only.

mod actor;
mod catalog;
mod devices;
mod direction;
mod keys;
mod passthrough;
mod run;
mod store;

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::Instant;

pub use keys::{is_key_rejected, key_for_paste};
pub use lt_core::{Credential, api, config, cost, ports, provider};
pub use store::Paths;

use lt_core::api::{
    AddKey, ApiError, Delivery, DeviceList, Draft, Event, EventKind, KeyInfo, KeyProblem,
    KeyReport, ProviderInfo, RunEnd, RunId, SETUP_LISTEN_DEVICE, SETUP_LISTEN_DIRECTION,
    SETUP_SPEAK_DEVICE, SETUP_SPEAK_DIRECTION, Settings, Setup, ShutdownReport, StartRequest,
    Status, WorkingKey,
};
use lt_core::config::{Config, Device, DeviceKind, Direction, Profile};
use lt_core::ports::{
    AudioBackend, DeviceBackend, Features, HostServices, PassthroughControl, SecretStore,
    SpeechOutputFactory,
};
use lt_core::provider::{ProviderRegistry, TargetLanguages, Voice};
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::actor::{Actor, Command};
use crate::passthrough::PassthroughApplier;
use crate::run::ActiveRouting;
use crate::store::{Store, failed};

/// Events kept for slow subscribers before they lag.
const EVENT_BUFFER: usize = 1024;

/// Adapters the engine runs on.
pub struct Deps {
    pub audio: Arc<dyn AudioBackend>,
    pub outputs: Arc<dyn SpeechOutputFactory>,
    pub devices: Arc<dyn DeviceBackend>,
    pub passthrough: Arc<dyn PassthroughControl>,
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
    pub passthrough: Arc<dyn PassthroughControl>,
    pub applier: PassthroughApplier,
    /// Weak channel to the actor so committed config edits publish in lock order.
    pub commands: mpsc::WeakUnboundedSender<Command>,
    /// Active run's directions and resolved default route, for live feedback checks.
    pub active_routing: Mutex<Option<ActiveRouting>>,
    pub voices: Mutex<VoiceCache>,
    /// Bumped on every voice cache invalidation so in-flight lookups cannot repopulate stale entries.
    pub voices_gen: AtomicU64,
    /// Latest successful named-profile start pending persistence as `last_profile`.
    pub remember: Mutex<Option<(RunId, String)>>,
    /// Retained shutdown report so callers racing actor exit still receive it.
    pub shutdown_report: Mutex<Option<ShutdownReport>>,
    pub events: Arc<Publisher>,
}

impl Ctx {
    pub(crate) fn notify_changed(
        &self,
        after: Config,
        renamed: Option<(String, String)>,
        recreated: Vec<String>,
    ) {
        if let Some(tx) = self.commands.upgrade() {
            let _ = tx.send(Command::Changed {
                after: Box::new(after),
                renamed,
                recreated,
                keys_changed: Vec::new(),
            });
        }
    }

    pub(crate) fn notify_changed_keys(&self, after: Config, keys_changed: Vec<String>) {
        if let Some(tx) = self.commands.upgrade() {
            let _ = tx.send(Command::Changed {
                after: Box::new(after),
                renamed: None,
                recreated: Vec::new(),
                keys_changed,
            });
        }
    }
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
    let events = Arc::new(Publisher {
        tx,
        state: Mutex::new(PublishState {
            seq: 0,
            retired: HashSet::new(),
        }),
    });
    let applier =
        PassthroughApplier::spawn(deps.passthrough.clone(), deps.host.clone(), events.clone());
    let (commands, rx) = mpsc::unbounded_channel();
    let ctx = Arc::new(Ctx {
        store: Store {
            host: deps.host,
            kinds: deps.kinds,
            paths: deps.paths,
            active_lease: Arc::new(Mutex::new(None)),
        },
        secrets: deps.secrets,
        audio: deps.audio,
        outputs: deps.outputs,
        devices: deps.devices,
        passthrough: deps.passthrough,
        applier,
        commands: commands.downgrade(),
        active_routing: Mutex::new(None),
        voices: Mutex::new(HashMap::new()),
        voices_gen: AtomicU64::new(0),
        remember: Mutex::new(None),
        shutdown_report: Mutex::new(None),
        events,
    });
    Actor::spawn(ctx.clone(), rx);
    EngineHandle { commands, ctx }
}

fn gone() -> ApiError {
    failed("the engine has shut down")
}

/// Changes profiles or settings under the state lock and publishes the new config before
/// releasing the lock.
fn mutate(
    ctx: &Ctx,
    change: impl FnOnce(&mut Config) -> Result<(), ApiError>,
) -> Result<(), ApiError> {
    let tx = ctx.store.begin()?;
    let before = tx.config()?;
    let mut after = before.clone();
    change(&mut after)?;
    tx.save(&before, &after)?;
    ctx.notify_changed(after, None, Vec::new());
    Ok(())
}

/// Whether no direction of any profile uses a key with a value (or one that cannot be read now).
pub fn needs_setup(profiles: &[Profile], keys: &[KeyInfo]) -> bool {
    let has_value = |name: &str| keys.iter().any(|k| k.name == name && !k.is_empty());
    !profiles
        .iter()
        .flat_map(|p| &p.directions)
        .any(|d| has_value(&d.key))
}

/// The commands that set up a direction where the guided setup is not available.
pub const MANUAL_SETUP: [&str; 4] = [
    "lt keys add <key> --tier <paid|free>",
    "lt devices list",
    "lt profiles add <profile>",
    "lt profiles add-direction <profile> <id> --input <input> --language <code> --key <key> \
     --output <output>",
];

const SETUP_LISTEN_DESCRIPTION: &str = "LT · App sound";
pub const SETUP_SPEAK_DESCRIPTION: &str = "LT · Translated mic";

/// Adds device `id` to `config` or applies the `passthrough` choice to the existing one.
fn plan_device(
    config: &mut Config,
    id: &str,
    kind: DeviceKind,
    description: &str,
    target: &str,
    passthrough: Option<bool>,
) {
    if let Some(dev) = config.devices.iter_mut().find(|d| d.id == id) {
        if passthrough == Some(false) {
            dev.passthrough = None;
            dev.original_volume = None;
        } else if passthrough == Some(true) || dev.passthrough.is_some() {
            dev.passthrough = Some(target.to_owned());
        }
    } else {
        config.devices.push(Device {
            id: id.to_owned(),
            kind,
            description: description.to_owned(),
            persist: true,
            passthrough: (passthrough != Some(false)).then(|| target.to_owned()),
            original_volume: None,
        });
    }
}

/// Brings the device `id` to its state in `planned`; returns warnings.
fn set_up_device(
    ctx: &Ctx,
    planned: &Config,
    id: &str,
    passthrough: Option<bool>,
) -> Result<Vec<String>, ApiError> {
    let device = planned.device(id).expect("planned by plan_setup");
    if ctx.store.config()?.device(id).is_none() {
        return devices::add(ctx, device).map(|()| Vec::new());
    }
    let edit = match &device.passthrough {
        Some(target) => devices::PassthroughEdit::Set {
            target: Some(target),
            original_volume: None,
        },
        // Even when the config has no passthrough: the audio server may still have a loopback.
        None if passthrough == Some(false) => devices::PassthroughEdit::Remove,
        None => return Ok(Vec::new()),
    };
    devices::edit_passthrough(ctx, id, edit)
}

fn upsert_direction(
    profile: &mut Profile,
    id: &str,
    input: &str,
    target_language: &str,
    key: &str,
    output: &str,
) {
    if let Some(dir) = profile.directions.iter_mut().find(|d| d.id == id) {
        input.clone_into(&mut dir.input);
        target_language.clone_into(&mut dir.target_language);
        key.clone_into(&mut dir.key);
        dir.output = Some(output.to_owned());
        dir.enabled = true;
    } else {
        let mut dir = Direction::new(id, input, target_language, key);
        dir.output = Some(output.to_owned());
        profile.directions.push(dir);
    }
}

/// Applies `setup` to `config`: devices, profile and defaults.
fn plan_setup(ctx: &Ctx, config: &mut Config, setup: &Setup) -> Result<(), ApiError> {
    plan_device(
        config,
        SETUP_LISTEN_DEVICE,
        DeviceKind::Speaker,
        SETUP_LISTEN_DESCRIPTION,
        &setup.output,
        None,
    );
    if let Some(speech) = &setup.speech {
        plan_device(
            config,
            SETUP_SPEAK_DEVICE,
            DeviceKind::Mic,
            SETUP_SPEAK_DESCRIPTION,
            &speech.microphone,
            speech.passthrough,
        );
    }
    config.language = Some(setup.language.clone());
    config.last_profile = Some(setup.profile.clone());
    if !config.profiles.iter().any(|p| p.name == setup.profile) {
        config.profiles.push(Profile {
            name: setup.profile.clone(),
            directions: Vec::new(),
        });
    }
    let directions = &profile_mut(config, &setup.profile)?.directions;
    let key_of = |id: &str| {
        let direction = directions.iter().find(|d| d.id == id);
        direction.map(|d| d.key.clone())
    };
    let listen_key = key_of(SETUP_LISTEN_DIRECTION);
    let speak_key = match key_of(SETUP_SPEAK_DIRECTION) {
        Some(key)
            if setup.speech.is_some()
                && listen_key.as_ref() != Some(&key)
                && !keys::is_empty(ctx, config, &ctx.store.keys()?, &key) =>
        {
            key
        }
        _ => setup.key.clone(),
    };
    let profile = profile_mut(config, &setup.profile)?;
    upsert_direction(
        profile,
        SETUP_LISTEN_DIRECTION,
        SETUP_LISTEN_DEVICE,
        &setup.language,
        &setup.key,
        &setup.output,
    );
    if let Some(speech) = &setup.speech {
        upsert_direction(
            profile,
            SETUP_SPEAK_DIRECTION,
            &speech.microphone,
            &speech.language,
            &speak_key,
            SETUP_SPEAK_DEVICE,
        );
    } else if let Some(speak) = profile
        .directions
        .iter_mut()
        .find(|d| d.id == SETUP_SPEAK_DIRECTION)
    {
        speak.enabled = false;
    }
    Ok(())
}

fn set_up(ctx: &Ctx, setup: &Setup) -> Result<Vec<String>, ApiError> {
    devices::check_virtual_devices(ctx)?;
    // Refuse before touching devices; saving the profile is guarded anyway.
    let planned = {
        let tx = ctx.store.begin()?;
        if let Some(run) = tx.other_run()
            && run.profile.as_deref() == Some(setup.profile.as_str())
        {
            return Err(ApiError::RunElsewhere(run.clone()));
        }
        let mut planned = tx.config()?;
        plan_setup(ctx, &mut planned, setup)?;
        ctx.store.check(&planned)?;
        planned
    };
    let mut warnings = set_up_device(ctx, &planned, SETUP_LISTEN_DEVICE, None)?;
    if let Some(speech) = &setup.speech {
        warnings.extend(set_up_device(
            ctx,
            &planned,
            SETUP_SPEAK_DEVICE,
            speech.passthrough,
        )?);
    }
    mutate(ctx, |config| plan_setup(ctx, config, setup))?;
    Ok(warnings)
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

    /// What the platform can do.
    pub fn features(&self) -> Features {
        self.ctx.devices.features()
    }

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

    /// Sets or updates a device's passthrough target and/or `original_volume` (`None` keeps the
    /// current value) without restarting a running profile. Returns warnings (e.g. different
    /// fallback microphone).
    pub async fn set_passthrough(
        &self,
        id: &str,
        target: Option<String>,
        original_volume: Option<f64>,
    ) -> Result<Vec<String>, ApiError> {
        let id = id.to_owned();
        self.op(move |ctx| {
            devices::edit_passthrough(
                ctx,
                &id,
                devices::PassthroughEdit::Set {
                    target: target.as_deref(),
                    original_volume,
                },
            )
        })
        .await
    }

    /// Disables passthrough on device `id` without restarting a running profile.
    pub async fn remove_passthrough(&self, id: &str) -> Result<(), ApiError> {
        let id = id.to_owned();
        self.op(move |ctx| devices::edit_passthrough(ctx, &id, devices::PassthroughEdit::Remove))
            .await
            .map(drop)
    }

    /// Restores every managed passthrough stream to 100% under the state lock when no run is
    /// active. Intended for `lt run` before starting and the tray app at start.
    pub async fn restore_passthrough(&self) -> Result<(), ApiError> {
        self.op(devices::restore_passthrough).await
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
        self.op(move |ctx| keys::add(ctx, &request)).await
    }

    pub async fn set_key_env(
        &self,
        name: &str,
        env: Option<String>,
    ) -> Result<Vec<String>, ApiError> {
        let name = name.to_owned();
        self.op(move |ctx| keys::set_env(ctx, &name, env)).await
    }

    /// Approves a key for its provider's current endpoints.
    pub async fn approve_key(&self, name: &str) -> Result<Vec<String>, ApiError> {
        let name = name.to_owned();
        self.op(move |ctx| keys::approve(ctx, &name)).await
    }

    /// Removes a key; returns warnings (for example a value not yet deleted).
    pub async fn remove_key(&self, name: &str) -> Result<Vec<String>, ApiError> {
        let name = name.to_owned();
        self.op(move |ctx| keys::remove(ctx, &name)).await
    }

    pub async fn check_keys(&self) -> Result<KeyReport, ApiError> {
        self.op(keys::check).await
    }

    pub async fn check_key(&self, name: &str) -> Result<KeyReport, ApiError> {
        let name = name.to_owned();
        self.op(move |ctx| keys::check_one(ctx, &name)).await
    }

    // ------------------------------------------------------------ profiles and settings

    pub async fn profiles(&self) -> Result<Vec<Profile>, ApiError> {
        self.op(|ctx| Ok(ctx.store.config()?.profiles)).await
    }

    /// The profiles and the name of the last one that started, from one read of the config.
    pub async fn profiles_and_last(&self) -> Result<(Vec<Profile>, Option<String>), ApiError> {
        self.op(|ctx| {
            let config = ctx.store.config()?;
            Ok((config.profiles, config.last_profile))
        })
        .await
    }

    pub async fn create_profile(&self, profile: Profile) -> Result<(), ApiError> {
        self.op(move |ctx| {
            mutate(ctx, |c| {
                if c.profiles.iter().any(|p| p.name == profile.name) {
                    return Err(failed(format!("profile `{}` already exists", profile.name)));
                }
                c.profiles.push(profile);
                Ok(())
            })
        })
        .await
    }

    /// Saves changes to an existing profile; a running profile applies them per direction.
    pub async fn update_profile(&self, profile: Profile) -> Result<(), ApiError> {
        self.op(move |ctx| {
            mutate(ctx, |c| {
                let name = profile.name.clone();
                *profile_mut(c, &name)? = profile;
                Ok(())
            })
        })
        .await
    }

    /// Switches one direction of `profile` on or off under the state lock.
    pub async fn set_direction_enabled(
        &self,
        profile: &str,
        id: &str,
        enabled: bool,
    ) -> Result<(), ApiError> {
        let (profile, id) = (profile.to_owned(), id.to_owned());
        self.op(move |ctx| {
            let tx = ctx.store.begin()?;
            let before = tx.config()?;
            let mut after = before.clone();
            let p = profile_mut(&mut after, &profile)?;
            let dir = p
                .directions
                .iter_mut()
                .find(|d| d.id == id)
                .ok_or_else(|| {
                    ApiError::NotFound(format!("no direction `{id}` in profile `{profile}`"))
                })?;
            if let Some(run) = tx.other_run()
                && run.profile.as_deref() == Some(profile.as_str())
            {
                return Err(ApiError::RunElsewhere(run.clone()));
            }
            if dir.enabled == enabled {
                return Ok(());
            }
            dir.enabled = enabled;
            tx.save(&before, &after)?;
            ctx.notify_changed(after, None, Vec::new());
            Ok(())
        })
        .await
    }

    pub async fn rename_profile(&self, old: &str, new: &str) -> Result<(), ApiError> {
        let (old, new) = (old.to_owned(), new.to_owned());
        self.op(move |ctx| {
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
            ctx.notify_changed(after, Some((old, new)), Vec::new());
            Ok(())
        })
        .await
    }

    pub async fn duplicate_profile(&self, name: &str, copy: &str) -> Result<(), ApiError> {
        let (name, copy) = (name.to_owned(), copy.to_owned());
        self.op(move |ctx| {
            mutate(ctx, |c| {
                if c.profiles.iter().any(|p| p.name == copy) {
                    return Err(failed(format!("profile `{copy}` already exists")));
                }
                let mut duplicate = profile_mut(c, &name)?.clone();
                duplicate.name = copy;
                c.profiles.push(duplicate);
                Ok(())
            })
        })
        .await
    }

    /// Deletes a profile, stopping it first if it runs here.
    pub async fn delete_profile(&self, name: &str) -> Result<(), ApiError> {
        if self.ask(Command::Running).await.flatten().as_deref() == Some(name) {
            self.stop().await;
        }
        let name = name.to_owned();
        self.op(move |ctx| {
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
            ctx.notify_changed(after, None, Vec::new());
            Ok(())
        })
        .await
    }

    pub async fn settings(&self) -> Result<Settings, ApiError> {
        self.op(|ctx| {
            let config = ctx.store.config()?;
            Ok(Settings {
                auto_start: config.auto_start,
                language: config.language,
            })
        })
        .await
    }

    pub async fn set_settings(&self, settings: Settings) -> Result<(), ApiError> {
        self.op(move |ctx| {
            mutate(ctx, |c| {
                c.auto_start = settings.auto_start;
                c.language = settings.language;
                Ok(())
            })
        })
        .await
    }

    /// Creates or updates the standard virtual devices and a profile, returning warnings.
    pub async fn set_up(&self, setup: Setup) -> Result<Vec<String>, ApiError> {
        self.op(move |ctx| set_up(ctx, &setup)).await
    }

    /// Whether no direction of any profile uses a key with a value (or one that cannot be read
    /// now). Never without virtual devices, which the guided setup is made of.
    pub async fn needs_setup(&self) -> Result<bool, ApiError> {
        if !self.features().virtual_devices {
            return Ok(false);
        }
        self.op(|ctx| {
            let config = ctx.store.config()?;
            let keys = keys::list(ctx)?;
            Ok(needs_setup(&config.profiles, &keys))
        })
        .await
    }

    /// The first stored, approved key (`preferred` before the others) that its provider does not
    /// reject.
    pub async fn find_working_key(
        &self,
        keys: &[KeyInfo],
        preferred: Option<&str>,
    ) -> Option<WorkingKey> {
        let mut stored: Vec<&KeyInfo> = keys
            .iter()
            .filter(|k| matches!(k.value, Ok(Some(_))) && k.approved)
            .collect();
        stored.sort_by_key(|k| preferred != Some(k.name.as_str()));
        for key in stored {
            let Ok(report) = self.check_key(&key.name).await else {
                continue;
            };
            let unchecked = match report.checks.into_iter().next().map(|c| c.result) {
                Some(Ok(())) => None,
                Some(Err(KeyProblem::Provider(e))) if !is_key_rejected(&e) => Some(e),
                _ => continue,
            };
            return Some(WorkingKey {
                name: key.name.clone(),
                provider: key.provider.clone(),
                tier: key.tier,
                unchecked,
                warnings: report.warnings,
            });
        }
        None
    }

    // ------------------------------------------------------------ drafts

    /// The config file as a draft, with the revision it was taken from.
    pub async fn export_draft(&self) -> Result<Draft, ApiError> {
        self.op(|ctx| ctx.store.export()).await
    }

    /// Replaces the whole config, if it is still at the draft's revision.
    pub async fn apply_draft(&self, draft: Draft) -> Result<(), ApiError> {
        self.op(move |ctx| {
            let tx = ctx.store.begin()?;
            let after = tx.apply(&draft)?;
            catalog::invalidate_voices(ctx, &after);
            ctx.notify_changed(after, None, Vec::new());
            Ok(())
        })
        .await
    }
}

#[cfg(test)]
mod tests;
