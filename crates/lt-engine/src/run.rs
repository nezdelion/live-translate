//! Starting a run and individual directions: lease, devices, streams and direction tasks.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lt_core::api::{
    ApiError, DirectionState, DirectionStatus, DirectionUsage, EventKind, FatalError,
    PassthroughReason, RunId, RunStatus, StartRequest, Usage,
};
use lt_core::config::{
    ADHOC_DIRECTION_ID, Config, DeviceKind, Direction, Profile, Provider, Tier, mic_play_sink,
};
use lt_core::cost::{Cost, estimate};
use lt_core::gate::Gate;
use lt_core::ports::{Guard, HostServices, OutputEvent, PlaybackTarget, RunInfo, RunLease};
use lt_core::provider::SessionConfig;
use lt_core::validate::{check_directions_feedback, different_mic_warning, feedback_avoid_sinks};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use crate::Ctx;
use crate::direction::{DirectionShared, Note, Runner, SessionSpec, SharedOutput};
use crate::keys::{ResolvedKey, resolve};
use crate::store::{ActiveLease, KeyState, failed, host_error};

/// Name the validator sees for an ad-hoc direction.
const AD_HOC: &str = "ad-hoc";

/// Frozen usage and cost from before a key/provider change or direction removal.
#[derive(Debug, Clone)]
pub(crate) struct ClosedSegment {
    pub key: String,
    pub tier: Tier,
    pub usage: Usage,
    pub estimate_usd: f64,
}

/// Accumulated usage for one direction id over the whole run.
#[derive(Debug, Clone)]
pub(crate) struct DirectionLedger {
    pub key: String,
    pub provider: String,
    pub tier: Tier,
    pub closed: Vec<ClosedSegment>,
    /// Sealed usage from the current key+provider segment, still priced at current provider prices.
    pub open_sealed: Usage,
    /// True if this direction ever ended with a fatal error during this run.
    pub fatal: bool,
}

impl DirectionLedger {
    pub fn new(config: &Config, d: &Direction) -> Self {
        let (provider, tier) = config.keys.get(&d.key).map_or_else(
            || (String::new(), Tier::Free),
            |k| (k.provider.clone(), k.tier),
        );
        Self {
            key: d.key.clone(),
            provider,
            tier,
            closed: Vec::new(),
            open_sealed: Usage::default(),
            fatal: false,
        }
    }

    pub fn add_sealed(&mut self, usage: Usage) {
        self.open_sealed.sent += usage.sent;
        self.open_sealed.received += usage.received;
    }

    /// Freezes the open segment using `config`'s current provider prices.
    pub fn freeze_open(&mut self, config: &Config) {
        if self.open_sealed.sent > 0.0 || self.open_sealed.received > 0.0 {
            let estimate_usd = config.providers.get(&self.provider).map_or(0.0, |p| {
                estimate(self.open_sealed, p, self.tier).estimate_usd
            });
            self.closed.push(ClosedSegment {
                key: self.key.clone(),
                tier: self.tier,
                usage: self.open_sealed,
                estimate_usd,
            });
            self.open_sealed = Usage::default();
        }
    }

    /// Switches this ledger to `d`'s key/provider/tier under `new_config`, freezing the open
    /// segment under `old_config` if key, provider or tier changed.
    pub fn update_key(&mut self, old_config: &Config, new_config: &Config, d: &Direction) {
        let (new_provider, new_tier) = new_config.keys.get(&d.key).map_or_else(
            || (String::new(), Tier::Free),
            |k| (k.provider.clone(), k.tier),
        );
        if self.key != d.key || self.provider != new_provider || self.tier != new_tier {
            self.freeze_open(old_config);
            self.key.clone_from(&d.key);
            self.provider = new_provider;
            self.tier = new_tier;
        }
    }

    /// Computes the current usage and estimated cost, including `live` usage from an active runner.
    pub fn snapshot(&self, config: &Config, id: &str, live: Usage) -> DirectionUsage {
        let open = Usage {
            sent: self.open_sealed.sent + live.sent,
            received: self.open_sealed.received + live.received,
        };
        let open_used = open.sent > 0.0 || open.received > 0.0;
        let closed_sent: f64 = self.closed.iter().map(|s| s.usage.sent).sum();
        let closed_received: f64 = self.closed.iter().map(|s| s.usage.received).sum();
        let closed_cost: f64 = self.closed.iter().map(|s| s.estimate_usd).sum();
        let open_cost = config
            .providers
            .get(&self.provider)
            .map_or(0.0, |p| estimate(open, p, self.tier).estimate_usd);
        let estimate_usd = closed_cost + open_cost;
        let free_tier_used = self.closed.iter().any(|s| s.tier == Tier::Free)
            || (self.tier == Tier::Free && open_used);
        let cost_tier = if estimate_usd > 0.0 {
            Tier::Paid
        } else {
            self.tier
        };
        let mut used_keys: Vec<String> = Vec::new();
        for s in &self.closed {
            if !used_keys.contains(&s.key) {
                used_keys.push(s.key.clone());
            }
        }
        if open_used && !used_keys.contains(&self.key) {
            used_keys.push(self.key.clone());
        }
        let keys = if used_keys.is_empty() || (used_keys.len() == 1 && used_keys[0] == self.key) {
            Vec::new()
        } else {
            used_keys
        };
        DirectionUsage {
            direction: id.to_owned(),
            key: self.key.clone(),
            keys,
            usage: Usage {
                sent: closed_sent + open.sent,
                received: closed_received + open.received,
            },
            cost: Cost {
                estimate_usd,
                tier: cost_tier,
                free_tier_used,
            },
            fatal: self.fatal,
        }
    }
}

/// A running direction whose sending/output has been silenced and whose task/capture
/// cancellation is deferred until its replacement opens (for seamless restarts) or teardown runs.
pub(crate) struct StoppedRunner {
    pub running: RunningDirection,
    pub deactivate: Option<JoinHandle<()>>,
}

/// Lifecycle slot of one direction currently in the running profile.
pub(crate) enum DirectionSlot {
    /// Disabled (`enabled = false`).
    Off,
    /// Starting asynchronously during a live add/enable/restart.
    Starting {
        generation: u64,
        task: JoinHandle<()>,
        /// True when restarting a previously running direction so passthrough keeps it translating.
        restarting: bool,
        direction: Direction,
        speech_output: bool,
        /// Previous resolved default playback sink when restarting a default-output direction.
        previous_route: Option<String>,
        /// Silenced previous runner held until the replacement opens capture or this start ends.
        replacing: Option<Box<StoppedRunner>>,
    },
    /// Actively running.
    Running(RunningDirection),
    /// Stopped due to a fatal session error or failed start/restart.
    Error(FatalError),
}

/// One actively running direction of a run.
pub(crate) struct RunningDirection {
    pub direction: Direction,
    pub shared: Arc<DirectionShared>,
    /// `None` for providers without speech output.
    pub output: Option<SharedOutput>,
    /// Previous resolved default route kept after a restart until the first `Routed` event.
    pub previous_route: Option<String>,
    pub cancel: watch::Sender<bool>,
    pub task: JoinHandle<()>,
}

impl RunningDirection {
    /// Current confirmed route, falling back to the pre-restart route until the first `Routed`.
    pub fn effective_route(&self) -> Option<String> {
        self.shared.route().or_else(|| self.previous_route.clone())
    }
}

/// Owns the slot entry in `Store::active_lease` while a run is being prepared; drops the lease
/// if preparation fails or is discarded before `LeaseHandle` takes over.
pub(crate) struct LeaseToken {
    slot: Arc<Mutex<Option<ActiveLease>>>,
    run_id: RunId,
    armed: bool,
}

impl LeaseToken {
    pub fn install(
        slot: Arc<Mutex<Option<ActiveLease>>>,
        run_id: RunId,
        lease: Box<dyn RunLease>,
        initial_info: RunInfo,
    ) -> Self {
        *slot.lock().expect("active lease") = Some(ActiveLease {
            run_id,
            lease,
            last_published: initial_info,
        });
        Self {
            slot,
            run_id,
            armed: true,
        }
    }

    pub fn into_handle(mut self, host: Arc<dyn HostServices>) -> LeaseHandle {
        self.armed = false;
        LeaseHandle::spawn(host, self.slot.clone(), self.run_id)
    }

    pub fn update_locked(&self, info: &RunInfo) -> Result<(), String> {
        let mut guard = self.slot.lock().expect("active lease");
        let Some(active) = guard.as_mut().filter(|a| a.run_id == self.run_id) else {
            return Ok(());
        };
        if active.last_published == *info {
            return Ok(());
        }
        active
            .lease
            .update(info)
            .map_err(|e| format!("updating run lease: {e}"))?;
        active.last_published = info.clone();
        Ok(())
    }
}

impl Drop for LeaseToken {
    fn drop(&mut self) {
        if self.armed {
            let mut guard = self.slot.lock().expect("active lease");
            if guard.as_ref().is_some_and(|a| a.run_id == self.run_id) {
                guard.take();
            }
        }
    }
}

enum LeaseCmd {
    Update {
        info: RunInfo,
        waiters: Vec<oneshot::Sender<Result<(), String>>>,
    },
    Release(oneshot::Sender<()>),
}

async fn release_slot(slot: &Arc<Mutex<Option<ActiveLease>>>, run_id: RunId) {
    if let Ok(mut guard) = slot.try_lock() {
        if guard.as_ref().is_some_and(|a| a.run_id == run_id) {
            guard.take();
        }
        return;
    }
    let slot = slot.clone();
    let _ = tokio::task::spawn_blocking(move || {
        let mut guard = slot.lock().expect("active lease");
        if guard.as_ref().is_some_and(|a| a.run_id == run_id) {
            guard.take();
        }
    })
    .await;
}

/// Non-blocking handle to the background worker that owns the run lease.
#[derive(Clone)]
pub(crate) struct LeaseHandle {
    tx: mpsc::UnboundedSender<LeaseCmd>,
    slot: Arc<Mutex<Option<ActiveLease>>>,
    run_id: RunId,
}

impl LeaseHandle {
    pub fn spawn(
        host: Arc<dyn HostServices>,
        slot: Arc<Mutex<Option<ActiveLease>>>,
        run_id: RunId,
    ) -> Self {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let worker_slot = slot.clone();
        tokio::spawn(async move {
            while let Some(cmd) = rx.recv().await {
                match cmd {
                    LeaseCmd::Release(done) => {
                        release_slot(&worker_slot, run_id).await;
                        let _ = done.send(());
                        break;
                    }
                    LeaseCmd::Update {
                        mut info,
                        mut waiters,
                    } => {
                        let mut release = None;
                        while let Ok(next) = rx.try_recv() {
                            match next {
                                LeaseCmd::Update {
                                    info: newer,
                                    waiters: more,
                                } => {
                                    info = newer;
                                    waiters.extend(more);
                                }
                                LeaseCmd::Release(done) => {
                                    release = Some(done);
                                    break;
                                }
                            }
                        }
                        if let Some(done) = release {
                            for waiter in waiters {
                                let _ = waiter.send(Err("run stopped".to_owned()));
                            }
                            release_slot(&worker_slot, run_id).await;
                            let _ = done.send(());
                            break;
                        }
                        if let Ok(guard) = worker_slot.try_lock() {
                            match guard.as_ref().filter(|a| a.run_id == run_id) {
                                None => {
                                    for waiter in waiters {
                                        let _ = waiter.send(Err("run stopped".to_owned()));
                                    }
                                    break;
                                }
                                Some(active) if active.last_published == info => {
                                    for waiter in waiters {
                                        let _ = waiter.send(Ok(()));
                                    }
                                    continue;
                                }
                                _ => {}
                            }
                        }
                        let host = host.clone();
                        let slot_for_task = worker_slot.clone();
                        let info_for_task = info.clone();
                        let updated = tokio::task::spawn_blocking(move || {
                            let _state_guard = host.state_lock().map_err(|e| {
                                format!("acquiring state lock for lease update: {e}")
                            })?;
                            let mut guard = slot_for_task.lock().expect("active lease");
                            let Some(active) = guard.as_mut().filter(|a| a.run_id == run_id) else {
                                return Err("run stopped".to_owned());
                            };
                            if active.last_published == info_for_task {
                                return Ok(());
                            }
                            active
                                .lease
                                .update(&info_for_task)
                                .map_err(|e| format!("updating run lease: {e}"))?;
                            active.last_published = info_for_task;
                            Ok(())
                        })
                        .await;
                        let result = match updated {
                            Ok(res) => res,
                            Err(e) => Err(format!("lease update task failed: {e}")),
                        };
                        if let Err(ref e) = result {
                            tracing::warn!("{e}");
                        }
                        for waiter in waiters {
                            let _ = waiter.send(result.clone());
                        }
                    }
                }
            }
            release_slot(&worker_slot, run_id).await;
        });
        Self { tx, slot, run_id }
    }

    pub fn update(&self, info: RunInfo) {
        let _ = self.tx.send(LeaseCmd::Update {
            info,
            waiters: Vec::new(),
        });
    }

    pub fn update_and_wait(
        &self,
        info: RunInfo,
        waiters: Vec<oneshot::Sender<Result<(), String>>>,
    ) {
        let _ = self.tx.send(LeaseCmd::Update { info, waiters });
    }

    /// Releases the run lease immediately if idle, or returns a receiver that resolves once
    /// an in-flight lease update finishes and drops the lease.
    pub fn release(&self) -> Option<oneshot::Receiver<()>> {
        if let Ok(mut guard) = self.slot.try_lock() {
            if guard.as_ref().is_some_and(|a| a.run_id == self.run_id) {
                guard.take();
            }
            drop(guard);
            let (tx, _rx) = oneshot::channel();
            let _ = self.tx.send(LeaseCmd::Release(tx));
            return None;
        }
        let (tx, rx) = oneshot::channel();
        let _ = self.tx.send(LeaseCmd::Release(tx));
        Some(rx)
    }
}

/// A started run; owned by the engine actor.
pub(crate) struct Run {
    pub id: RunId,
    pub profile: Option<String>,
    /// Current config snapshot.
    pub config: Config,
    /// Directions of the active profile in profile order (or `[adhoc]` for ad-hoc).
    pub profile_directions: Vec<Direction>,
    /// State of each direction in `profile_directions`, keyed by direction id.
    pub slots: HashMap<String, DirectionSlot>,
    /// Usage ledger per direction id (kept even after removal).
    pub ledgers: HashMap<String, DirectionLedger>,
    /// Direction ids removed from the profile during this run, in removal order.
    pub removed_order: Vec<String>,
    /// Next generation number for starting a direction.
    pub next_gen: u64,
    /// Background teardowns of directions stopped during this run.
    pub pending_teardowns: Vec<JoinHandle<Option<String>>>,
    pub lease: LeaseHandle,
}

impl Run {
    pub fn running_directions(&self) -> Vec<&RunningDirection> {
        self.profile_directions
            .iter()
            .filter_map(|d| match self.slots.get(&d.id) {
                Some(DirectionSlot::Running(r)) => Some(r),
                _ => None,
            })
            .collect()
    }

    pub fn info(&self) -> RunInfo {
        let mut directions = Vec::new();
        let mut routes = Vec::new();
        for d in &self.profile_directions {
            match self.slots.get(&d.id) {
                Some(DirectionSlot::Running(r)) => {
                    directions.push(r.direction.clone());
                    if let Some(route) = r.effective_route() {
                        routes.push(route);
                    }
                }
                Some(DirectionSlot::Starting { direction, .. }) => {
                    directions.push(direction.clone());
                }
                _ => {}
            }
        }
        info(
            &self.config,
            self.id,
            self.profile.clone(),
            &directions,
            &routes,
        )
    }

    /// Snapshot of active routing for live passthrough feedback checks.
    pub fn active_routing(&self) -> ActiveRouting {
        let running = self.running_directions();
        ActiveRouting {
            directions: running.iter().map(|r| r.direction.clone()).collect(),
            default_route: running
                .iter()
                .find(|r| r.direction.output.is_none() && r.output.is_some())
                .and_then(|r| r.effective_route()),
        }
    }

    /// Computes effective passthrough targets for every device controlled by running directions.
    pub fn passthrough_targets(
        &self,
        user_changed: Option<&str>,
    ) -> HashMap<String, (f64, PassthroughReason)> {
        let mut controlled: HashMap<String, bool> = HashMap::new();
        for d in &self.profile_directions {
            let (direction, out_sink, translating) = match self.slots.get(&d.id) {
                Some(DirectionSlot::Running(r)) if r.output.is_some() => (
                    &r.direction,
                    r.effective_route().or_else(|| {
                        r.direction
                            .output
                            .as_deref()
                            .map(|o| self.config.played_sink(o))
                    }),
                    !r.shared.is_translation_lost(),
                ),
                Some(DirectionSlot::Starting {
                    restarting: true,
                    direction,
                    speech_output: true,
                    previous_route,
                    ..
                }) => (
                    direction,
                    direction
                        .output
                        .as_deref()
                        .map(|o| self.config.played_sink(o))
                        .or_else(|| previous_route.clone()),
                    true,
                ),
                _ => continue,
            };
            if let Some(dev) = self.config.device(&direction.input)
                && dev.kind == DeviceKind::Speaker
                && dev.passthrough.is_some()
            {
                let entry = controlled.entry(dev.id.clone()).or_insert(false);
                *entry |= translating;
            }
            if let Some(out_sink) = out_sink {
                for dev in &self.config.devices {
                    if dev.kind == DeviceKind::Mic
                        && dev.passthrough.is_some()
                        && mic_play_sink(&dev.id) == out_sink
                    {
                        let entry = controlled.entry(dev.id.clone()).or_insert(false);
                        *entry |= translating;
                    }
                }
            }
        }
        controlled
            .into_iter()
            .filter_map(|(id, translating)| {
                let dev = self.config.device(&id)?;
                let (vol, reason) = if translating {
                    let reason = if user_changed == Some(id.as_str()) {
                        PassthroughReason::UserChange
                    } else {
                        PassthroughReason::Translating
                    };
                    (dev.effective_original_volume(), reason)
                } else {
                    (1.0, PassthroughReason::TranslationLost)
                };
                Some((id, (vol, reason)))
            })
            .collect()
    }

    /// Recomputes `avoid` sinks for every running default-output direction and updates their streams.
    pub fn refresh_avoid(&self) {
        let running = self.running_directions();
        let captured: Vec<String> = running
            .iter()
            .map(|r| self.config.played_sink(&r.direction.input))
            .collect();
        let avoid = feedback_avoid_sinks(&self.config, &captured);
        for r in running {
            if r.direction.output.is_none()
                && let Some(output) = &r.output
            {
                output.lock().expect("output").set_avoid(avoid.clone());
            }
        }
    }

    /// Re-checks default-output routes against feedback loops through speaker passthroughs.
    pub fn check_default_routes(&self, events: &crate::Publisher) {
        let running = self.running_directions();
        let dirs: Vec<&Direction> = running.iter().map(|r| &r.direction).collect();
        for r in &running {
            if r.direction.output.is_some() || r.output.is_none() {
                continue;
            }
            let Some(route) = r.effective_route() else {
                continue;
            };
            let loops = check_directions_feedback(&self.config, &dirs, Some(&route));
            r.shared
                .loop_blocked(events, self.id, loops.into_iter().next());
        }
    }

    /// Drops completed background teardown handles.
    pub fn prune_teardowns(&mut self) {
        self.pending_teardowns.retain(|h| !h.is_finished());
    }
}

/// Active run's directions and resolved default route, shared with `devices::set_passthrough`
/// for live feedback checks.
#[derive(Clone, Debug)]
pub(crate) struct ActiveRouting {
    pub directions: Vec<Direction>,
    pub default_route: Option<String>,
}

/// Provider entry and tier of `direction`'s key under `config`.
pub(crate) fn pricing<'c>(
    config: &'c Config,
    direction: &Direction,
) -> Option<(&'c Provider, Tier)> {
    let key = config.keys.get(&direction.key)?;
    Some((config.providers.get(&key.provider)?, key.tier))
}

fn info(
    config: &Config,
    run_id: RunId,
    profile: Option<String>,
    directions: &[Direction],
    routes: &[String],
) -> RunInfo {
    let mut keys: Vec<String> = directions.iter().map(|d| d.key.clone()).collect();
    keys.dedup();
    let mut providers: Vec<String> = directions
        .iter()
        .filter_map(|d| config.keys.get(&d.key).map(|k| k.provider.clone()))
        .collect();
    providers.dedup();
    let mut endpoints = crate::devices::endpoints(config, directions);
    for route in routes {
        if !endpoints.contains(route) {
            endpoints.push(route.clone());
        }
    }
    RunInfo {
        pid: std::process::id(),
        run_id,
        profile,
        endpoints,
        keys,
        providers,
    }
}

struct Prepared {
    config: Config,
    profile: Option<String>,
    directions: Vec<Direction>,
    bindings: KeyState,
    initial_info: RunInfo,
    lease: LeaseToken,
    guard: Box<dyn Guard>,
}

/// Under `state.lock`: what to run, its key bindings, and the run lease.
fn prepare(ctx: &Ctx, run_id: RunId, request: StartRequest) -> Result<Prepared, ApiError> {
    let tx = ctx.store.begin()?;
    if let Some(run) = tx.other_run() {
        return Err(ApiError::RunElsewhere(run.clone()));
    }
    let config = tx.config()?;
    let named = |name: &str| {
        config
            .profiles
            .iter()
            .find(|p| p.name == name)
            .map(|p| (Some(p.name.clone()), p.directions.clone()))
    };
    let (profile, directions) = match request {
        StartRequest::Profile(name) => {
            named(&name).ok_or_else(|| failed(format!("no profile `{name}`")))?
        }
        StartRequest::Last => config
            .last_profile
            .as_deref()
            .and_then(named)
            .or_else(|| match config.profiles.as_slice() {
                [only] => named(&only.name),
                _ => None,
            })
            .ok_or_else(|| ApiError::NoDefaultProfile {
                profiles: config.profiles.iter().map(|p| p.name.clone()).collect(),
            })?,
        StartRequest::AdHoc(mut direction) => {
            ADHOC_DIRECTION_ID.clone_into(&mut direction.id);
            direction.enabled = true;
            let mut probe = config.clone();
            probe.profiles.retain(|p| p.name != AD_HOC);
            probe.profiles.push(Profile {
                name: AD_HOC.into(),
                directions: vec![direction.clone()],
            });
            ctx.store.check(&probe)?;
            (None, vec![direction])
        }
    };
    let enabled: Vec<Direction> = directions.iter().filter(|d| d.enabled).cloned().collect();
    if enabled.is_empty() {
        return Err(failed("nothing to run: profile has no enabled directions"));
    }
    let bindings = tx.keys()?;
    let initial_info = info(&config, run_id, profile.clone(), &enabled, &[]);
    let lease = ctx
        .store
        .host
        .acquire_run_lease(&initial_info)
        .map_err(host_error)?;
    let lease = LeaseToken::install(
        ctx.store.active_lease.clone(),
        run_id,
        lease,
        initial_info.clone(),
    );
    Ok(Prepared {
        config,
        profile,
        directions,
        bindings,
        initial_info,
        lease,
        guard: tx.into_guard(),
    })
}

/// Where direction `d` plays: its output (a microphone's playback sink), or the default
/// output unless that would feed a source of the run (directly or through speaker passthrough).
fn target(config: &Config, active_directions: &[&Direction], d: &Direction) -> PlaybackTarget {
    if let Some(output) = &d.output {
        PlaybackTarget::Endpoint(config.played_sink(output))
    } else {
        let captured: Vec<String> = active_directions
            .iter()
            .map(|dir| config.played_sink(&dir.input))
            .collect();
        PlaybackTarget::Default {
            avoid: feedback_avoid_sinks(config, &captured),
        }
    }
}

async fn open_output(
    ctx: &Ctx,
    run_id: RunId,
    direction: &Arc<DirectionShared>,
    target: &PlaybackTarget,
    speed: f64,
    notes: &mpsc::UnboundedSender<Note>,
) -> Result<SharedOutput, ApiError> {
    let (state, events, notes) = (direction.clone(), ctx.events.clone(), notes.clone());
    let report = Arc::new(move |event| match event {
        OutputEvent::Available => state.output_down(&events, run_id, None),
        OutputEvent::Unavailable(why) => state.output_down(&events, run_id, Some(why)),
        OutputEvent::Routed(name) => {
            if state.set_route(name) {
                let _ = notes.send(Note::RouteChanged {
                    run_id,
                    direction: state.id.clone(),
                    generation: state.generation,
                });
            }
        }
        OutputEvent::Overflow(lost) => state.publish(
            &events,
            EventKind::Warning {
                direction: Some(state.id.clone()),
                message: format!(
                    "dropped {:.1} s of translated audio over the output capacity",
                    lost.as_secs_f64()
                ),
            },
        ),
    });
    let output = ctx
        .outputs
        .open(target, speed, report)
        .await
        .map_err(|e| failed(format!("direction {}: {e}", direction.id)))?;
    Ok(Arc::new(Mutex::new(output)))
}

/// One direction ready to be spawned.
pub(crate) struct PreparedDirection {
    pub direction: Direction,
    pub runner: Runner,
    pub cancel: watch::Sender<bool>,
    pub warnings: Vec<String>,
}

impl PreparedDirection {
    pub fn spawn(self, previous_route: Option<String>) -> RunningDirection {
        let shared = self.runner.shared.clone();
        let output = self.runner.output.clone();
        let previous_route = if self.direction.output.is_none() && shared.route().is_none() {
            previous_route
        } else {
            None
        };
        let task = tokio::spawn(self.runner.run());
        RunningDirection {
            direction: self.direction,
            shared,
            output,
            previous_route,
            cancel: self.cancel,
            task,
        }
    }

    pub fn teardown_unused(self) {
        let Self { runner, cancel, .. } = self;
        runner.shared.stop();
        let _ = cancel.send(true);
        tokio::task::spawn_blocking(move || {
            if let Some(output) = &runner.output {
                output.lock().expect("output").deactivate();
            }
            drop(runner);
        });
    }
}

/// Per-direction outcome of `run::start`.
pub(crate) enum StartOutcome {
    Off,
    Ready(Box<PreparedDirection>),
    Failed(FatalError),
}

/// A prepared run whose direction tasks have not been spawned yet.
pub(crate) struct PreparedRun {
    pub id: RunId,
    pub profile: Option<String>,
    pub config: Config,
    pub profile_directions: Vec<Direction>,
    pub outcomes: HashMap<String, StartOutcome>,
    pub next_gen: u64,
    pub lease: LeaseToken,
}

impl PreparedRun {
    /// Spawns the ready direction runners and returns the active [`Run`] plus any initial
    /// warnings and failed-direction errors to publish after `RunStarted`.
    pub fn spawn(
        self,
        host: Arc<dyn HostServices>,
    ) -> (Run, Vec<(String, String)>, Vec<FatalError>) {
        let mut slots = HashMap::new();
        let mut ledgers = HashMap::new();
        let mut warnings = Vec::new();
        let mut failures = Vec::new();
        let mut outcomes = self.outcomes;
        for d in &self.profile_directions {
            let mut ledger = DirectionLedger::new(&self.config, d);
            match outcomes.remove(&d.id).unwrap_or(StartOutcome::Off) {
                StartOutcome::Off => {
                    slots.insert(d.id.clone(), DirectionSlot::Off);
                }
                StartOutcome::Ready(prepared) => {
                    for w in &prepared.warnings {
                        warnings.push((d.id.clone(), w.clone()));
                    }
                    slots.insert(d.id.clone(), DirectionSlot::Running(prepared.spawn(None)));
                }
                StartOutcome::Failed(err) => {
                    ledger.fatal = true;
                    failures.push(err.clone());
                    slots.insert(d.id.clone(), DirectionSlot::Error(err));
                }
            }
            ledgers.insert(d.id.clone(), ledger);
        }
        let run = Run {
            id: self.id,
            profile: self.profile,
            config: self.config,
            profile_directions: self.profile_directions,
            slots,
            ledgers,
            removed_order: Vec::new(),
            next_gen: self.next_gen,
            pending_teardowns: Vec::new(),
            lease: self.lease.into_handle(host),
        };
        (run, warnings, failures)
    }

    /// Tears down a prepared run that lost a race with stop, off the actor thread and before
    /// releasing its lease.
    pub fn teardown_unused(self) -> JoinHandle<()> {
        let Self {
            outcomes, lease, ..
        } = self;
        tokio::task::spawn_blocking(move || {
            for outcome in outcomes.into_values() {
                if let StartOutcome::Ready(prepared) = outcome {
                    prepared.runner.shared.stop();
                    let _ = prepared.cancel.send(true);
                    if let Some(output) = &prepared.runner.output {
                        output.lock().expect("output").deactivate();
                    }
                    drop(prepared);
                }
            }
            drop(lease);
        })
    }
}

/// Drop guard that deactivates an opened output if starting a direction fails mid-way.
struct OutputGuard(Option<SharedOutput>);

impl Drop for OutputGuard {
    fn drop(&mut self) {
        if let Some(output) = self.0.take() {
            output.lock().expect("output").deactivate();
        }
    }
}

fn direction_fatal(d: &Direction, message: String) -> FatalError {
    FatalError {
        direction: Some(d.id.clone()),
        key: Some(d.key.clone()),
        kind: None,
        message,
    }
}

/// Opens output and capture, checks loops against `other_directions`, and builds a `Runner`
/// for one direction. Used by both `run::start` and live per-direction starts.
#[allow(clippy::too_many_arguments)]
async fn start_direction(
    ctx: &Ctx,
    run_id: RunId,
    generation: u64,
    config: &Config,
    d: &Direction,
    key: ResolvedKey,
    other_directions: &[&Direction],
    existing_default_route: Option<&str>,
    notes: &mpsc::UnboundedSender<Note>,
) -> Result<PreparedDirection, FatalError> {
    let (cancel, cancel_rx) = watch::channel(false);
    let shared = DirectionShared::new(run_id, d.id.clone(), generation, &d.key, notes.clone());
    let mut warnings = Vec::new();
    if let Some(warning) = key.warning {
        warnings.push(warning);
    }

    let mut all_dirs: Vec<&Direction> = other_directions.to_vec();
    all_dirs.push(d);

    let mut output_guard = OutputGuard(None);
    let output = if key.kind.capabilities().speech_output {
        let target = target(config, &all_dirs, d);
        let out = open_output(ctx, run_id, &shared, &target, d.playback_speed, notes)
            .await
            .map_err(|e| direction_fatal(d, e.to_string()))?;
        output_guard.0 = Some(out.clone());
        Some(out)
    } else {
        None
    };

    let capture = ctx
        .audio
        .open_capture(&d.input)
        .await
        .map_err(|e| direction_fatal(d, format!("direction {}: {e}", d.id)))?;

    let needs_default = (d.output.is_none() && output.is_some())
        || other_directions.iter().any(|o| o.output.is_none());
    let mut default_route = if d.output.is_none() {
        shared.route()
    } else {
        None
    }
    .or_else(|| existing_default_route.map(str::to_owned));
    if needs_default && default_route.is_none() {
        default_route = ctx.devices.default_sink().await.ok().flatten();
    }

    let loops = check_directions_feedback(config, &all_dirs, default_route.as_deref());
    if let Some(msg) = loops.into_iter().next() {
        return Err(direction_fatal(d, msg));
    }

    if let Some(w) = different_mic_warning(config, d, default_route.as_deref()) {
        warnings.push(w);
    }

    output_guard.0 = None;
    Ok(PreparedDirection {
        direction: d.clone(),
        runner: Runner {
            run_id,
            shared,
            events: ctx.events.clone(),
            notes: notes.clone(),
            cancel: cancel_rx,
            capture,
            output,
            spec: Arc::new(SessionSpec {
                kind: key.kind,
                provider: key.provider,
                config: SessionConfig {
                    target: d.target_language.clone(),
                    source_language: d.source_language.clone(),
                    echo: d.echo_target_language,
                    voice: d.voice.clone(),
                },
                key: key.credential,
            }),
            gate_db: d.silence_threshold_db,
            gate: Gate::new(Duration::from_secs_f64(d.close_after_silence_s)),
        },
        cancel,
        warnings,
    })
}

/// Starts one direction during an already active run (add, enable, restart).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn start_one_live(
    ctx: Arc<Ctx>,
    run_id: RunId,
    generation: u64,
    config: Config,
    d: Direction,
    other_directions: Vec<Direction>,
    existing_default_route: Option<String>,
    lease_ready: oneshot::Receiver<Result<(), String>>,
    notes: mpsc::UnboundedSender<Note>,
) -> Result<PreparedDirection, FatalError> {
    match lease_ready.await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Err(direction_fatal(&d, e)),
        Err(_) => return Err(direction_fatal(&d, "run stopped".to_owned())),
    }

    let blocking_ctx = ctx.clone();
    let key_name = d.key.clone();
    let (fresh_config, resolved, guard) = tokio::task::spawn_blocking(move || {
        let tx = blocking_ctx.store.begin()?;
        let fresh_config = tx.config()?;
        let bindings = tx.keys()?;
        let resolved = resolve(&blocking_ctx, &fresh_config, &bindings, &key_name)?;
        Ok::<_, ApiError>((fresh_config, resolved, tx.into_guard()))
    })
    .await
    .map_err(|e| direction_fatal(&d, e.to_string()))?
    .map_err(|e| direction_fatal(&d, e.to_string()))?;

    let ensured = crate::devices::ensure(&ctx, &fresh_config, std::slice::from_ref(&d)).await;
    drop(guard);
    ensured.map_err(|e| direction_fatal(&d, e.to_string()))?;

    let other_refs: Vec<&Direction> = other_directions.iter().collect();
    start_direction(
        &ctx,
        run_id,
        generation,
        &config,
        &d,
        resolved,
        &other_refs,
        existing_default_route.as_deref(),
        &notes,
    )
    .await
}

fn preparing_status(
    config: &Config,
    run_id: RunId,
    profile: Option<String>,
    directions: &[Direction],
) -> RunStatus {
    RunStatus {
        run_id,
        profile,
        directions: directions
            .iter()
            .map(|d| {
                let (provider, tier) = pricing(config, d).expect("prepared config has its keys");
                DirectionStatus {
                    direction: d.id.clone(),
                    state: if d.enabled {
                        DirectionState::Starting
                    } else {
                        DirectionState::Off
                    },
                    usage: DirectionUsage {
                        direction: d.id.clone(),
                        key: d.key.clone(),
                        keys: Vec::new(),
                        usage: Usage::default(),
                        cost: estimate(Usage::default(), provider, tier),
                        fatal: false,
                    },
                    error: None,
                }
            })
            .collect(),
        removed_usage: Vec::new(),
    }
}

/// Starts the run: each enabled direction starts independently; fails as a whole only when
/// nothing is enabled or no enabled direction starts.
#[allow(clippy::too_many_lines)]
pub(crate) async fn start(
    ctx: Arc<Ctx>,
    run_id: RunId,
    request: StartRequest,
    notes: mpsc::UnboundedSender<Note>,
    on_preparing: impl FnOnce(RunStatus) -> oneshot::Receiver<()>,
) -> Result<PreparedRun, ApiError> {
    let blocking = ctx.clone();
    let prepared = tokio::task::spawn_blocking(move || prepare(&blocking, run_id, request))
        .await
        .map_err(|e| failed(e.to_string()))??;
    let Prepared {
        config,
        profile,
        directions,
        bindings,
        initial_info,
        lease,
        guard,
    } = prepared;
    let _ = on_preparing(preparing_status(
        &config,
        run_id,
        profile.clone(),
        &directions,
    ))
    .await;

    // Resolve keys and ensure devices per enabled direction while holding `state.lock`.
    let mut prechecked: Vec<(Direction, Result<ResolvedKey, FatalError>)> = Vec::new();
    for d in &directions {
        if !d.enabled {
            continue;
        }
        let key_res = resolve(&ctx, &config, &bindings, &d.key)
            .map_err(|e| direction_fatal(d, e.to_string()));
        let checked = match key_res {
            Ok(key) => match crate::devices::ensure(&ctx, &config, std::slice::from_ref(d)).await {
                Ok(()) => Ok(key),
                Err(e) => Err(direction_fatal(d, e.to_string())),
            },
            Err(err) => Err(err),
        };
        prechecked.push((d.clone(), checked));
    }
    drop(guard);

    let mut outcomes: HashMap<String, StartOutcome> = HashMap::new();
    for d in &directions {
        if !d.enabled {
            outcomes.insert(d.id.clone(), StartOutcome::Off);
        }
    }

    let mut next_gen = 0u64;
    let mut ready_dirs: Vec<Direction> = Vec::new();
    let mut first_error: Option<String> = None;
    let mut default_route: Option<String> = None;

    for (d, checked) in prechecked {
        let key = match checked {
            Ok(k) => k,
            Err(err) => {
                if first_error.is_none() {
                    first_error = Some(err.message.clone());
                }
                outcomes.insert(d.id.clone(), StartOutcome::Failed(err));
                continue;
            }
        };
        next_gen += 1;
        let other_refs: Vec<&Direction> = ready_dirs.iter().collect();
        match start_direction(
            &ctx,
            run_id,
            next_gen,
            &config,
            &d,
            key,
            &other_refs,
            default_route.as_deref(),
            &notes,
        )
        .await
        {
            Ok(prep) => {
                if default_route.is_none() && d.output.is_none() && prep.runner.output.is_some() {
                    default_route = prep.runner.shared.route();
                }
                ready_dirs.push(d.clone());
                outcomes.insert(d.id.clone(), StartOutcome::Ready(Box::new(prep)));
            }
            Err(err) => {
                if first_error.is_none() {
                    first_error = Some(err.message.clone());
                }
                outcomes.insert(d.id.clone(), StartOutcome::Failed(err));
            }
        }
    }

    if ready_dirs.is_empty() {
        return Err(failed(
            first_error.unwrap_or_else(|| "no enabled direction started".to_owned()),
        ));
    }

    // Refresh `avoid` across all started default-output directions now that all active inputs are known.
    let captured: Vec<String> = ready_dirs
        .iter()
        .map(|d| config.played_sink(&d.input))
        .collect();
    let avoid = feedback_avoid_sinks(&config, &captured);
    let mut routes = Vec::new();
    for outcome in outcomes.values() {
        if let StartOutcome::Ready(prep) = outcome {
            if prep.direction.output.is_none()
                && let Some(output) = &prep.runner.output
            {
                output.lock().expect("output").set_avoid(avoid.clone());
            }
            if let Some(route) = prep.runner.shared.route() {
                routes.push(route);
            }
        }
    }

    let final_info = info(&config, run_id, profile.clone(), &ready_dirs, &routes);
    let lease = if final_info == initial_info {
        lease
    } else {
        let host = ctx.store.host.clone();
        let update_info = final_info;
        tokio::task::spawn_blocking(move || {
            match host.state_lock() {
                Ok(_guard) => {
                    if let Err(e) = lease.update_locked(&update_info) {
                        tracing::warn!("{e}");
                    }
                }
                Err(e) => {
                    tracing::warn!("acquiring state lock for run lease update: {e}");
                }
            }
            lease
        })
        .await
        .map_err(|e| failed(e.to_string()))?
    };

    Ok(PreparedRun {
        id: run_id,
        profile,
        config,
        profile_directions: directions,
        outcomes,
        next_gen,
        lease,
    })
}
