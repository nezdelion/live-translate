//! The engine actor: owns the run, answers status and stop at once, and leaves every slow
//! step (start, teardown) to spawned tasks that report back tagged with their run id.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use lt_core::api::{
    ApiError, DirectionState, DirectionStatus, DirectionUsage, EventKind, FatalError, Outcome,
    RunEnd, RunId, RunStatus, ShutdownReport, StartRequest, Status,
};
use lt_core::config::{Config, Direction, Provider};
use lt_core::cost::estimate;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time;

use crate::Ctx;
use crate::direction::Note;
use crate::run::{self, PreparedRun, Run};

/// Teardown budget after a stop; unfinished work is then abandoned.
const TEARDOWN: Duration = Duration::from_secs(2);
/// Usage updates while translating.
const USAGE_EVERY: Duration = Duration::from_secs(5);

type Reply<T> = oneshot::Sender<T>;
type StartReply = Option<Reply<Result<RunId, ApiError>>>;

pub(crate) enum Command {
    Start(StartRequest, Reply<Result<RunId, ApiError>>),
    Stop(Reply<Option<RunEnd>>),
    Status(Reply<Status>),
    Shutdown(Reply<ShutdownReport>),
    /// Profile of this engine's run, if a named profile runs.
    Running(Reply<Option<String>>),
    /// The config changed; `renamed` is (old, new) profile name and `recreated` lists devices
    /// whose passthrough loopbacks were newly created or replaced on the server.
    Changed {
        after: Box<Config>,
        renamed: Option<(String, String)>,
        recreated: Vec<String>,
    },
}

enum Internal {
    Preparing(RunId, Box<RunStatus>, oneshot::Sender<()>),
    Started(RunId, Box<Result<PreparedRun, ApiError>>),
    TornDown(RunId, Vec<String>),
    ApplierShutDown(Vec<String>),
}

struct QueuedChange {
    after: Config,
    renamed: Option<(String, String)>,
    recreated: Vec<String>,
}

struct Starting {
    id: RunId,
    task: JoinHandle<()>,
    reply: StartReply,
    preparing: Option<RunStatus>,
    /// Config edits committed while this start was in flight, in order.
    changed: Vec<QueuedChange>,
}

enum State {
    Idle,
    Starting(Box<Starting>),
    Running(Box<Run>),
    TearingDown(RunId),
}

struct ShutdownState {
    replies: Vec<Reply<ShutdownReport>>,
    end: Option<RunEnd>,
    deadline: time::Instant,
    applier_started: bool,
}

pub(crate) struct Actor {
    ctx: Arc<Ctx>,
    commands: mpsc::UnboundedReceiver<Command>,
    internal: mpsc::UnboundedSender<Internal>,
    internal_rx: mpsc::UnboundedReceiver<Internal>,
    notes: mpsc::UnboundedSender<Note>,
    notes_rx: mpsc::UnboundedReceiver<Note>,
    state: State,
    /// Starts waiting for the current start or teardown.
    queue: VecDeque<(StartRequest, StartReply)>,
    last_outcome: Option<RunEnd>,
    last_id: RunId,
    shutdown: Option<ShutdownState>,
    /// Teardown work abandoned since the shutdown began.
    abandoned: Vec<String>,
}

impl Actor {
    pub fn spawn(ctx: Arc<Ctx>, commands: mpsc::UnboundedReceiver<Command>) {
        let (internal, internal_rx) = mpsc::unbounded_channel();
        let (notes, notes_rx) = mpsc::unbounded_channel();
        let actor = Self {
            ctx,
            commands,
            internal,
            internal_rx,
            notes,
            notes_rx,
            state: State::Idle,
            queue: VecDeque::new(),
            last_outcome: None,
            last_id: 0,
            shutdown: None,
            abandoned: Vec::new(),
        };
        tokio::spawn(actor.run());
    }

    async fn run(mut self) {
        let mut usage = time::interval(USAGE_EVERY);
        usage.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
        let mut commands_open = true;
        loop {
            tokio::select! {
                // Commands first: a config change committed during startup must be seen
                // before the prepared run it supersedes is accepted.
                biased;
                command = self.commands.recv(), if commands_open => {
                    if let Some(command) = command {
                        self.command(command);
                    } else {
                        commands_open = false;
                        // Every handle gone: stop like a shutdown nobody waits for.
                        if self.shutdown.is_none() {
                            self.command(Command::Shutdown(oneshot::channel().0));
                        }
                    }
                }
                Some(internal) = self.internal_rx.recv() => {
                    if self.internal(internal) {
                        return;
                    }
                }
                Some(note) = self.notes_rx.recv() => match note {
                    Note::Fatal { run_id, direction, key, error } => {
                        if matches!(&self.state, State::Running(run) if run.id == run_id) {
                            let message = format!("direction {direction} (key `{key}`): {error}");
                            self.publish(Some(run_id), EventKind::Error {
                                direction: Some(direction),
                                message: message.clone(),
                            });
                            self.halt(Outcome::Fatal(FatalError {
                                direction: Some(direction),
                                key: Some(key),
                                kind: Some(error.kind),
                                message,
                            }));
                        }
                    }
                    Note::RouteChanged { run_id } => {
                        if let State::Running(run) = &mut self.state
                            && run.id == run_id
                        {
                            let info = run.info();
                            if let Err(e) = run.lease.update(&info) {
                                tracing::warn!("updating run lease after route change: {e}");
                            }
                            *self.ctx.active_routing.lock().expect("active routing") =
                                Some(run.active_routing());
                            run.check_default_routes(&self.ctx.events);
                            sync_passthrough(&self.ctx, run, None, Vec::new());
                        }
                    }
                    Note::PassthroughChanged { run_id } => {
                        if let State::Running(run) = &self.state
                            && run.id == run_id
                        {
                            sync_passthrough(&self.ctx, run, None, Vec::new());
                        }
                    }
                },
                _ = usage.tick() => self.usage_update(),
            }
            if let Some(shutdown) = &mut self.shutdown
                && matches!(self.state, State::Idle)
                && !shutdown.applier_started
            {
                shutdown.applier_started = true;
                let rx = self.ctx.applier.shutdown(shutdown.deadline);
                let internal = self.internal.clone();
                tokio::spawn(async move {
                    let unrestored = rx.await.unwrap_or_default();
                    let _ = internal.send(Internal::ApplierShutDown(unrestored));
                });
            }
        }
    }

    fn finish_shutdown(&mut self, unrestored: Vec<String>) {
        self.abandoned.extend(unrestored);
        let Some(shutdown) = self.shutdown.take() else {
            return;
        };
        let report = ShutdownReport {
            end: shutdown.end,
            abandoned: std::mem::take(&mut self.abandoned),
        };
        *self.ctx.shutdown_report.lock().expect("shutdown report") = Some(report.clone());
        for reply in shutdown.replies {
            // The caller may have stopped waiting.
            let _ = reply.send(report.clone());
        }
        while let Ok(command) = self.commands.try_recv() {
            match command {
                Command::Shutdown(reply) => {
                    let _ = reply.send(report.clone());
                }
                Command::Status(reply) => {
                    let _ = reply.send(self.status());
                }
                Command::Stop(reply) => {
                    let _ = reply.send(None);
                }
                Command::Running(reply) => {
                    let _ = reply.send(None);
                }
                Command::Start(_, reply) => {
                    let _ = reply.send(Err(ApiError::Failed("the engine is shutting down".into())));
                }
                Command::Changed { .. } => {}
            }
        }
    }

    fn publish(&self, run_id: Option<RunId>, kind: EventKind) {
        self.ctx.events.publish(run_id, kind);
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::Start(request, reply) => {
                if self.shutdown.is_some() {
                    let _ = reply.send(Err(ApiError::Failed("the engine is shutting down".into())));
                    return;
                }
                self.queue.push_back((request, Some(reply)));
                self.next();
            }
            Command::Stop(reply) => {
                self.cancel_queue();
                let end = self.halt(Outcome::Stopped);
                let _ = reply.send(end);
            }
            Command::Status(reply) => {
                let _ = reply.send(self.status());
            }
            Command::Shutdown(reply) => {
                if let Some(shutdown) = &mut self.shutdown {
                    shutdown.replies.push(reply);
                } else {
                    let deadline = time::Instant::now() + TEARDOWN;
                    self.cancel_queue();
                    let end = self.halt_until(Outcome::Stopped, deadline);
                    self.shutdown = Some(ShutdownState {
                        replies: vec![reply],
                        end,
                        deadline,
                        applier_started: false,
                    });
                }
            }
            Command::Running(reply) => {
                let _ = reply.send(match &self.state {
                    State::Running(run) => run.profile.clone(),
                    _ => None,
                });
            }
            Command::Changed {
                after,
                renamed,
                recreated,
            } => self.changed(*after, renamed, recreated),
        }
    }

    fn cancel_queue(&mut self) {
        for (_, reply) in self.queue.drain(..) {
            if let Some(reply) = reply {
                let _ = reply.send(Err(ApiError::Failed("stopped before it started".into())));
            }
        }
    }

    /// Starts the next queued run, or switches away from the current one first.
    fn next(&mut self) {
        if self.queue.is_empty() {
            return;
        }
        match &self.state {
            State::Idle => {}
            State::Running(_) => {
                self.halt(Outcome::Stopped);
                return;
            }
            State::Starting { .. } | State::TearingDown(_) => return,
        }
        let (request, reply) = self.queue.pop_front().expect("queued start");
        self.last_id += 1;
        let id = self.last_id;
        let (ctx, notes, internal) = (self.ctx.clone(), self.notes.clone(), self.internal.clone());
        let prep_internal = internal.clone();
        let task = tokio::spawn(async move {
            let result = run::start(ctx, id, request, notes, move |status| {
                let (tx, rx) = oneshot::channel();
                let _ = prep_internal.send(Internal::Preparing(id, Box::new(status), tx));
                rx
            })
            .await;
            // The actor outlives every task it spawns.
            let _ = internal.send(Internal::Started(id, Box::new(result)));
        });
        self.state = State::Starting(Box::new(Starting {
            id,
            task,
            reply,
            preparing: None,
            changed: Vec::new(),
        }));
    }

    fn internal(&mut self, internal: Internal) -> bool {
        match internal {
            Internal::Preparing(id, status, ack) => {
                if let State::Starting(starting) = &mut self.state
                    && starting.id == id
                {
                    for d in &status.directions {
                        self.ctx.events.publish(
                            Some(id),
                            EventKind::State {
                                direction: d.direction,
                                state: DirectionState::Starting,
                                detail: None,
                            },
                        );
                    }
                    starting.preparing = Some(*status);
                }
                let _ = ack.send(());
                false
            }
            Internal::Started(id, result) => {
                self.started(id, *result);
                false
            }
            Internal::TornDown(id, abandoned) => {
                if !matches!(self.state, State::TearingDown(current) if current == id) {
                    return false;
                }
                self.state = State::Idle;
                if !abandoned.is_empty() {
                    let message = format!("teardown abandoned: {}", abandoned.join(", "));
                    self.ctx.events.publish_actor(
                        Some(id),
                        EventKind::Warning {
                            direction: None,
                            message,
                        },
                    );
                }
                self.abandoned.extend(abandoned);
                self.next();
                false
            }
            Internal::ApplierShutDown(unrestored) => {
                self.finish_shutdown(unrestored);
                true
            }
        }
    }

    fn started(&mut self, id: RunId, result: Result<PreparedRun, ApiError>) {
        let matching = matches!(&self.state, State::Starting(starting) if starting.id == id);
        if !matching {
            if let Ok(prepared) = result {
                prepared.teardown_unused();
            }
            return;
        }
        let State::Starting(starting) = std::mem::replace(&mut self.state, State::Idle) else {
            unreachable!("checked above");
        };
        let Starting { reply, changed, .. } = *starting;
        match result {
            Ok(mut prepared) => {
                let mut restart = false;
                let mut target_changed = false;
                let mut recreated = Vec::new();
                for QueuedChange {
                    after,
                    renamed,
                    recreated: rec,
                } in changed
                {
                    if let Some((old, new)) = renamed
                        && prepared.profile.as_deref() == Some(old.as_str())
                    {
                        if let Some(p) = prepared.config.profiles.iter_mut().find(|p| p.name == old)
                        {
                            p.name.clone_from(&new);
                        }
                        prepared.profile = Some(new);
                    }
                    let dirs: Vec<&Direction> =
                        prepared.directions.iter().map(|(d, _)| d).collect();
                    if affects(prepared.profile.as_deref(), &prepared.config, &dirs, &after) {
                        restart = true;
                    } else {
                        if passthrough_targets_differ(&prepared.config, &after) {
                            target_changed = true;
                        }
                        recreated.extend(rec);
                        prepared.config = after;
                    }
                }
                if restart {
                    let request = prepared.request();
                    prepared.teardown_unused();
                    self.queue.push_front((request, reply));
                } else {
                    if let Err(e) = prepared.lease.update(&prepared.info()) {
                        tracing::warn!("publishing the started run: {e}");
                    }
                    let profile = prepared.profile.clone();
                    self.publish(
                        Some(id),
                        EventKind::RunStarted {
                            profile: profile.clone(),
                        },
                    );
                    let run = prepared.spawn();
                    if target_changed {
                        run.refresh_avoid();
                        run.check_default_routes(&self.ctx.events);
                    }
                    *self.ctx.active_routing.lock().expect("active routing") =
                        Some(run.active_routing());
                    sync_passthrough(&self.ctx, &run, None, recreated);
                    self.state = State::Running(Box::new(run));
                    if let Some(name) = profile {
                        self.remember(id, name);
                    }
                    if let Some(reply) = reply {
                        let _ = reply.send(Ok(id));
                    }
                }
            }
            Err(error) => {
                self.state = State::Idle;
                self.publish(
                    Some(id),
                    EventKind::Error {
                        direction: None,
                        message: format!("start failed: {error}"),
                    },
                );
                if let Some(reply) = reply {
                    let _ = reply.send(Err(error));
                }
            }
        }
        self.next();
    }

    /// Remembers the last named profile that started.
    fn remember(&self, id: RunId, name: String) {
        *self.ctx.remember.lock().expect("remember") = Some((id, name));
        let ctx = self.ctx.clone();
        tokio::task::spawn_blocking(move || {
            let saved = ctx.store.begin().and_then(|tx| {
                let name = {
                    let guard = ctx.remember.lock().expect("remember");
                    match &*guard {
                        Some((gen_id, name)) if *gen_id == id => name.clone(),
                        _ => return Ok(()),
                    }
                };
                let before = tx.config()?;
                if !before.profiles.iter().any(|p| p.name == name) {
                    return Ok(());
                }
                let mut after = before.clone();
                after.last_profile = Some(name);
                tx.save(&before, &after)
            });
            if let Err(e) = saved {
                ctx.events.publish(
                    None,
                    EventKind::Warning {
                        direction: None,
                        message: format!("could not remember the last profile: {e}"),
                    },
                );
            }
        });
    }

    /// Ends the current run at once: no more sending, output silent, usage sealed; teardown
    /// continues in the background and keeps the lease until it is done.
    fn halt(&mut self, outcome: Outcome) -> Option<RunEnd> {
        self.halt_until(outcome, time::Instant::now() + TEARDOWN)
    }

    fn halt_until(&mut self, outcome: Outcome, deadline: time::Instant) -> Option<RunEnd> {
        match std::mem::replace(&mut self.state, State::Idle) {
            State::Running(run) => {
                let usage = Self::usage(&run, true);
                for output in run.directions.iter().filter_map(|d| d.output.as_ref()) {
                    output.lock().expect("output").deactivate();
                }
                let end = RunEnd {
                    run_id: run.id,
                    outcome,
                    usage,
                };
                self.ctx.events.with_lock(|pub_guard| {
                    for d in &run.directions {
                        let (state, detail) = match &end.outcome {
                            Outcome::Fatal(err) if err.direction == Some(d.shared.label) => {
                                (DirectionState::Error, Some(err.message.clone()))
                            }
                            _ => (DirectionState::Stopped, None),
                        };
                        pub_guard.publish(
                            Some(run.id),
                            EventKind::State {
                                direction: d.shared.label,
                                state,
                                detail,
                            },
                        );
                    }
                    pub_guard.publish_terminal(run.id, end.clone());
                });
                self.last_outcome = Some(end.clone());
                *self.ctx.active_routing.lock().expect("active routing") = None;
                self.ctx
                    .applier
                    .set_targets(None, HashMap::new(), Vec::new(), Vec::new());
                self.state = State::TearingDown(run.id);
                self.teardown(*run, deadline);
                Some(end)
            }
            State::Starting(starting) => {
                // Dropping the start task releases whatever it had taken.
                starting.task.abort();
                *self.ctx.active_routing.lock().expect("active routing") = None;
                self.ctx
                    .applier
                    .set_targets(None, HashMap::new(), Vec::new(), Vec::new());
                if let Some(reply) = starting.reply {
                    let _ = reply.send(Err(ApiError::Failed("stopped before it started".into())));
                }
                None
            }
            other => {
                self.state = other;
                None
            }
        }
    }

    fn teardown(&self, run: Run, deadline: time::Instant) {
        let internal = self.internal.clone();
        tokio::spawn(async move {
            let Run {
                id,
                mut directions,
                cancel,
                lease,
                ..
            } = run;
            // Receivers may be gone already.
            let _ = cancel.send(true);
            let mut abandoned = Vec::new();
            for d in &mut directions {
                if time::timeout_at(deadline, &mut d.task).await.is_err() {
                    d.task.abort();
                    let activity = *d.shared.activity.lock().expect("activity");
                    abandoned.push(format!("direction {}: {activity}", d.shared.label));
                }
            }
            drop(directions);
            drop(lease);
            let _ = internal.send(Internal::TornDown(id, abandoned));
        });
    }

    /// Usage and cost (at current prices) of every direction; `seal` stops counting.
    fn usage(run: &Run, seal: bool) -> Vec<DirectionUsage> {
        run.directions
            .iter()
            .map(|d| {
                let shared = &d.shared;
                let usage = if seal { shared.stop() } else { shared.usage() };
                // A change that drops the run's key or provider restarts the run.
                let (provider, tier) =
                    run::pricing(&run.config, &d.direction).expect("run config has its keys");
                DirectionUsage {
                    direction: shared.label,
                    key: shared.key.clone(),
                    usage,
                    cost: estimate(usage, provider, tier),
                }
            })
            .collect()
    }

    fn usage_update(&self) {
        if let State::Running(run) = &self.state
            && run.directions.iter().any(|d| d.shared.is_translating())
        {
            let usage = Self::usage(run, false);
            self.publish(Some(run.id), EventKind::Usage { usage });
        }
    }

    fn status(&self) -> Status {
        self.ctx.events.with_lock(|pub_guard| {
            let run = match &self.state {
                State::Starting(starting) => starting.preparing.clone(),
                State::Running(run) => Some(RunStatus {
                    run_id: run.id,
                    profile: run.profile.clone(),
                    directions: run
                        .directions
                        .iter()
                        .zip(Self::usage(run, false))
                        .map(|(d, usage)| DirectionStatus {
                            direction: d.shared.label,
                            state: d.shared.state(),
                            usage,
                        })
                        .collect(),
                }),
                _ => None,
            };
            Status {
                run,
                last_outcome: self.last_outcome.clone(),
                seq: pub_guard.seq(),
            }
        })
    }

    /// Applies a config change to the running profile: rename follows, prices recompute,
    /// live passthrough changes update routing/applier, anything else it uses restarts it.
    fn changed(
        &mut self,
        after: Config,
        renamed: Option<(String, String)>,
        recreated: Vec<String>,
    ) {
        if let State::Starting(starting) = &mut self.state {
            starting.changed.push(QueuedChange {
                after,
                renamed,
                recreated,
            });
            return;
        }
        let State::Running(run) = &mut self.state else {
            return;
        };
        if let Some((old, new)) = renamed
            && run.profile.as_deref() == Some(old.as_str())
        {
            if let Some(p) = run.config.profiles.iter_mut().find(|p| p.name == old) {
                p.name.clone_from(&new);
            }
            run.profile = Some(new);
            if let Err(e) = run.lease.update(&run.info()) {
                tracing::warn!("publishing the renamed run: {e}");
            }
        }
        let dirs: Vec<&Direction> = run.directions.iter().map(|d| &d.direction).collect();
        if affects(run.profile.as_deref(), &run.config, &dirs, &after) {
            let request = run.request();
            self.halt(Outcome::Stopped);
            self.queue.push_front((request, None));
            return;
        }
        let target_changed = passthrough_targets_differ(&run.config, &after);
        let volume_changed = passthrough_volume_changed(&run.config, &after);
        run.config = after;
        if target_changed {
            run.refresh_avoid();
            run.check_default_routes(&self.ctx.events);
        }
        if target_changed || volume_changed.is_some() || !recreated.is_empty() {
            sync_passthrough(&self.ctx, run, volume_changed.as_deref(), recreated);
        }
    }
}

/// Pushes the active run's effective passthrough targets to the applier.
fn sync_passthrough(ctx: &Ctx, run: &Run, user_changed: Option<&str>, invalidated: Vec<String>) {
    let managed: Vec<String> = run
        .config
        .devices
        .iter()
        .filter(|d| d.passthrough.is_some())
        .map(|d| d.id.clone())
        .collect();
    let targets = run.passthrough_targets(user_changed);
    ctx.applier
        .set_targets(Some(run.id), targets, managed, invalidated);
}

fn passthrough_targets_differ(before: &Config, after: &Config) -> bool {
    before.devices.len() != after.devices.len()
        || before.devices.iter().any(|b| {
            after
                .device(&b.id)
                .is_none_or(|a| a.passthrough != b.passthrough)
        })
        || after.devices.iter().any(|a| before.device(&a.id).is_none())
}

fn passthrough_volume_changed(before: &Config, after: &Config) -> Option<String> {
    after.devices.iter().find_map(|a| {
        let b = before.device(&a.id)?;
        ((b.effective_original_volume() - a.effective_original_volume()).abs()
            > crate::passthrough::VOLUME_TOLERANCE)
            .then(|| a.id.clone())
    })
}

/// Whether `after` changes what the run uses, other than prices.
fn affects(
    profile_name: Option<&str>,
    before: &Config,
    directions: &[&Direction],
    after: &Config,
) -> bool {
    let profile =
        |c: &Config| profile_name.and_then(|n| c.profiles.iter().find(|p| p.name == n).cloned());
    profile(before) != profile(after)
        || directions.iter().any(|d| {
            let key = &d.key;
            let providers = (run::pricing(before, d), run::pricing(after, d));
            before.keys.get(key) != after.keys.get(key)
                || !match providers {
                    (Some((before, _)), Some((after, _))) => same_connection(before, after),
                    (before, after) => before.is_none() && after.is_none(),
                }
        })
}

/// Whether sessions of both provider entries connect alike; prices aside.
fn same_connection(a: &Provider, b: &Provider) -> bool {
    let Provider {
        kind,
        session_endpoint,
        rest_endpoint,
        model,
        price_input_per_min: _,
        price_output_per_min: _,
    } = a;
    (kind, session_endpoint, rest_endpoint, model)
        == (&b.kind, &b.session_endpoint, &b.rest_endpoint, &b.model)
}
