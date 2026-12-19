//! Starting a run: lease, devices, streams and direction tasks, all or nothing.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lt_core::api::{
    ApiError, DirectionState, DirectionStatus, DirectionUsage, EventKind, PassthroughReason, RunId,
    RunStatus, StartRequest, Usage,
};
use lt_core::config::{
    Config, DeviceKind, Direction, Profile, Provider, Tier, direction_label, mic_play_sink,
};
use lt_core::cost::estimate;
use lt_core::gate::Gate;
use lt_core::ports::{Guard, OutputEvent, PlaybackTarget, RunInfo, RunLease};
use lt_core::provider::SessionConfig;
use lt_core::validate::{check_profile_feedback, different_mic_warnings, feedback_avoid_sinks};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use crate::Ctx;
use crate::direction::{DirectionShared, Note, Runner, SessionSpec, SharedOutput};
use crate::keys::{ResolvedKey, resolve};
use crate::store::{failed, host_error};

/// Name the validator sees for an ad-hoc direction.
const AD_HOC: &str = "ad-hoc";

/// A started run; owned by the engine actor.
pub(crate) struct Run {
    pub id: RunId,
    pub profile: Option<String>,
    /// Config the run started with, to tell which later changes affect it.
    pub config: Config,
    /// In A/B order.
    pub directions: Vec<RunningDirection>,
    pub cancel: watch::Sender<bool>,
    pub lease: Box<dyn RunLease>,
}

/// One direction of a run.
pub(crate) struct RunningDirection {
    pub direction: Direction,
    pub shared: Arc<DirectionShared>,
    /// `None` for providers without speech output.
    pub output: Option<SharedOutput>,
    pub task: JoinHandle<()>,
}

impl Run {
    pub fn request(&self) -> StartRequest {
        match &self.profile {
            Some(name) => StartRequest::Profile(name.clone()),
            None => StartRequest::AdHoc(self.directions[0].direction.clone()),
        }
    }

    pub fn info(&self) -> RunInfo {
        let directions: Vec<Direction> = self
            .directions
            .iter()
            .map(|d| d.direction.clone())
            .collect();
        let routes: Vec<String> = self
            .directions
            .iter()
            .filter_map(|d| d.shared.route())
            .collect();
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
        ActiveRouting {
            directions: self
                .directions
                .iter()
                .map(|d| d.direction.clone())
                .collect(),
            default_route: self
                .directions
                .iter()
                .find(|d| d.direction.output.is_none() && d.output.is_some())
                .and_then(|d| d.shared.route()),
        }
    }

    /// Computes effective passthrough targets for every device controlled by this run.
    pub fn passthrough_targets(
        &self,
        user_changed: Option<&str>,
    ) -> HashMap<String, (f64, PassthroughReason)> {
        let mut controlled: HashMap<String, bool> = HashMap::new();
        for d in &self.directions {
            if d.output.is_none() {
                continue;
            }
            let translating = !d.shared.is_translation_lost();
            if let Some(dev) = self.config.device(&d.direction.input)
                && dev.kind == DeviceKind::Speaker
                && dev.passthrough.is_some()
            {
                let entry = controlled.entry(dev.id.clone()).or_insert(false);
                *entry |= translating;
            }
            let out_sink = d.shared.route().or_else(|| {
                d.direction
                    .output
                    .as_deref()
                    .map(|o| self.config.played_sink(o))
            });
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

    /// Recomputes `avoid` sinks for every default-output direction and updates their streams.
    pub fn refresh_avoid(&self) {
        let captured: Vec<String> = self
            .directions
            .iter()
            .map(|d| self.config.played_sink(&d.direction.input))
            .collect();
        let avoid = feedback_avoid_sinks(&self.config, &captured);
        for d in &self.directions {
            if d.direction.output.is_none()
                && let Some(output) = &d.output
            {
                output.lock().expect("output").set_avoid(avoid.clone());
            }
        }
    }

    /// Re-checks default-output routes against feedback loops through speaker passthroughs.
    pub fn check_default_routes(&self, events: &crate::Publisher) {
        let profile = Profile {
            name: self.profile.clone().unwrap_or_else(|| AD_HOC.to_owned()),
            directions: self
                .directions
                .iter()
                .map(|d| d.direction.clone())
                .collect(),
        };
        for d in &self.directions {
            if d.direction.output.is_some() || d.output.is_none() {
                continue;
            }
            let Some(route) = d.shared.route() else {
                continue;
            };
            let loops = check_profile_feedback(&self.config, &profile, Some(&route));
            d.shared
                .loop_blocked(events, self.id, loops.into_iter().next());
        }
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
        .map(|d| config.keys[&d.key].provider.clone())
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
    keys: Vec<ResolvedKey>,
    lease: Box<dyn RunLease>,
    guard: Box<dyn Guard>,
}

/// Under `state.lock`: what to run, its keys, and the run lease.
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
            .ok_or_else(|| ApiError::NoDefaultProfile {
                profiles: config.profiles.iter().map(|p| p.name.clone()).collect(),
            })?,
        StartRequest::AdHoc(direction) => {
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
    let bindings = tx.keys()?;
    let keys = directions
        .iter()
        .map(|d| resolve(ctx, &config, &bindings, &d.key))
        .collect::<Result<Vec<_>, _>>()?;
    let lease = ctx
        .store
        .host
        .acquire_run_lease(&info(&config, run_id, profile.clone(), &directions, &[]))
        .map_err(host_error)?;
    Ok(Prepared {
        config,
        profile,
        directions,
        keys,
        lease,
        guard: tx.into_guard(),
    })
}

/// Where direction `d` plays: its output (a microphone's playback sink), or the default
/// output unless that would feed a source of the run (directly or through speaker passthrough).
fn target(config: &Config, directions: &[Direction], d: &Direction) -> PlaybackTarget {
    if let Some(output) = &d.output {
        PlaybackTarget::Endpoint(config.played_sink(output))
    } else {
        let captured: Vec<String> = directions
            .iter()
            .map(|d| config.played_sink(&d.input))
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
                let _ = notes.send(Note::RouteChanged { run_id });
            }
        }
        OutputEvent::Overflow(lost) => events.publish(
            Some(run_id),
            EventKind::Warning {
                direction: Some(state.label),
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
        .map_err(|e| failed(format!("direction {}: {e}", direction.label)))?;
    Ok(Arc::new(Mutex::new(output)))
}

/// A prepared run whose direction tasks have not been spawned yet.
pub(crate) struct PreparedRun {
    pub id: RunId,
    pub profile: Option<String>,
    pub config: Config,
    pub directions: Vec<(Direction, Runner)>,
    pub cancel: watch::Sender<bool>,
    pub lease: Box<dyn RunLease>,
}

impl PreparedRun {
    pub fn request(&self) -> StartRequest {
        match &self.profile {
            Some(name) => StartRequest::Profile(name.clone()),
            None => StartRequest::AdHoc(self.directions[0].0.clone()),
        }
    }

    pub fn info(&self) -> RunInfo {
        let directions: Vec<Direction> = self.directions.iter().map(|(d, _)| d.clone()).collect();
        let routes: Vec<String> = self
            .directions
            .iter()
            .filter_map(|(_, r)| r.shared.route())
            .collect();
        info(
            &self.config,
            self.id,
            self.profile.clone(),
            &directions,
            &routes,
        )
    }

    /// Spawns the direction runners and returns the active [`Run`].
    pub fn spawn(self) -> Run {
        let directions = self
            .directions
            .into_iter()
            .map(|(direction, runner)| RunningDirection {
                direction,
                shared: runner.shared.clone(),
                output: runner.output.clone(),
                task: tokio::spawn(runner.run()),
            })
            .collect();
        Run {
            id: self.id,
            profile: self.profile,
            config: self.config,
            directions,
            cancel: self.cancel,
            lease: self.lease,
        }
    }

    /// Tears down a prepared run that lost a race with stop, before releasing its lease.
    pub fn teardown_unused(self) {
        let Self {
            directions, lease, ..
        } = self;
        for (_, runner) in &directions {
            runner.shared.stop();
            if let Some(output) = &runner.output {
                output.lock().expect("output").deactivate();
            }
        }
        drop(directions);
        drop(lease);
    }
}

/// Drop guard that deactivates opened outputs if `start()` is aborted mid-preparation.
struct OutputGuard(Vec<SharedOutput>);

impl Drop for OutputGuard {
    fn drop(&mut self) {
        for output in &self.0 {
            output.lock().expect("output").deactivate();
        }
    }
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
            .enumerate()
            .map(|(i, d)| {
                let (provider, tier) = pricing(config, d).expect("prepared config has its keys");
                DirectionStatus {
                    direction: direction_label(i),
                    state: DirectionState::Starting,
                    usage: DirectionUsage {
                        direction: direction_label(i),
                        key: d.key.clone(),
                        usage: Usage::default(),
                        cost: estimate(Usage::default(), provider, tier),
                    },
                }
            })
            .collect(),
    }
}

/// Starts the run: nothing of it is left behind if any step fails.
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
        keys,
        mut lease,
        guard,
    } = prepared;
    let _ = on_preparing(preparing_status(
        &config,
        run_id,
        profile.clone(),
        &directions,
    ))
    .await;

    crate::devices::ensure(&ctx, &config, &directions).await?;
    drop(guard);

    let (cancel, cancel_rx) = watch::channel(false);
    let mut runners = Vec::new();
    let mut output_guard = OutputGuard(Vec::new());
    for (index, (d, key)) in directions.iter().zip(keys).enumerate() {
        let direction = DirectionShared::new(run_id, direction_label(index), &d.key, notes.clone());
        if let Some(warning) = &key.warning {
            ctx.events.publish(
                Some(run_id),
                EventKind::Warning {
                    direction: Some(direction.label),
                    message: warning.clone(),
                },
            );
        }
        let output = if key.kind.capabilities().speech_output {
            let target = target(&config, &directions, d);
            let out =
                open_output(&ctx, run_id, &direction, &target, d.playback_speed, &notes).await?;
            output_guard.0.push(out.clone());
            Some(out)
        } else {
            None
        };
        let capture = ctx
            .audio
            .open_capture(&d.input)
            .await
            .map_err(|e| failed(format!("direction {}: {e}", direction.label)))?;
        runners.push(Runner {
            run_id,
            shared: direction,
            events: ctx.events.clone(),
            notes: notes.clone(),
            cancel: cancel_rx.clone(),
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
        });
    }
    output_guard.0.clear();
    let profile_check = Profile {
        name: profile.clone().unwrap_or_else(|| AD_HOC.to_owned()),
        directions: directions.clone(),
    };
    let has_default_output = directions
        .iter()
        .zip(&runners)
        .any(|(d, r)| d.output.is_none() && r.output.is_some());
    let mut default_route = directions
        .iter()
        .zip(&runners)
        .find(|(d, r)| d.output.is_none() && r.output.is_some())
        .and_then(|(_, r)| r.shared.route());
    if has_default_output && default_route.is_none() {
        default_route = ctx.devices.default_sink().await.ok().flatten();
    }
    let loops = check_profile_feedback(&config, &profile_check, default_route.as_deref());
    if let Some(msg) = loops.into_iter().next() {
        for r in &runners {
            if let Some(output) = &r.output {
                output.lock().expect("output").deactivate();
            }
        }
        return Err(failed(msg));
    }
    for (label, message) in
        different_mic_warnings(&config, &profile_check, default_route.as_deref())
    {
        ctx.events.publish(
            Some(run_id),
            EventKind::Warning {
                direction: Some(label),
                message,
            },
        );
    }
    let routes: Vec<String> = runners.iter().filter_map(|r| r.shared.route()).collect();
    if let Err(e) = lease.update(&info(
        &config,
        run_id,
        profile.clone(),
        &directions,
        &routes,
    )) {
        tracing::warn!("updating run lease with resolved routes: {e}");
    }
    Ok(PreparedRun {
        id: run_id,
        profile,
        config,
        directions: directions.into_iter().zip(runners).collect(),
        cancel,
        lease,
    })
}
