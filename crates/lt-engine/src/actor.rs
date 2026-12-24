//! The engine actor: owns the run, answers status and stop at once, and leaves every slow
//! step (start, per-direction start, teardown) to spawned tasks tagged with run id and generation.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use lt_core::api::{
    ApiError, DirectionState, DirectionStatus, DirectionUsage, EventKind, FatalError, Outcome,
    RunEnd, RunId, RunStatus, ShutdownReport, StartRequest, Status, Usage,
};
use lt_core::config::{Config, Direction, Provider};
use lt_core::validate::check_directions_feedback;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time;

use crate::Ctx;
use crate::direction::Note;
use crate::run::{
    self, DirectionLedger, DirectionSlot, LeaseHandle, PreparedDirection, PreparedRun, Run,
    RunningDirection, StartOutcome, StoppedRunner,
};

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
    /// The config or key state changed; `renamed` is (old, new) profile name, `recreated` lists
    /// devices whose passthrough loopbacks were newly created or replaced on the server, and
    /// `keys_changed` lists keys whose value or approval changed.
    Changed {
        after: Box<Config>,
        renamed: Option<(String, String)>,
        recreated: Vec<String>,
        keys_changed: Vec<String>,
    },
}

enum Internal {
    Preparing(RunId, Box<RunStatus>, oneshot::Sender<()>),
    Started(RunId, Box<Result<PreparedRun, ApiError>>),
    DirectionStarted {
        run_id: RunId,
        id: String,
        generation: u64,
        result: Box<Result<PreparedDirection, FatalError>>,
    },
    DirectionTornDown(RunId, Option<String>),
    StartAborted(RunId, Vec<String>),
    TornDown(RunId, Vec<String>),
    ApplierShutDown(Vec<String>),
}

struct QueuedChange {
    after: Config,
    renamed: Option<(String, String)>,
    recreated: Vec<String>,
    keys_changed: Vec<String>,
}

struct Starting {
    id: RunId,
    task: JoinHandle<()>,
    reply: StartReply,
    preparing: Option<RunStatus>,
    /// Config edits committed while this start was in flight, in order.
    changed: Vec<QueuedChange>,
}

enum TeardownKind {
    Run,
    CancelledStart { deadline: time::Instant },
}

enum State {
    Idle,
    Starting(Box<Starting>),
    Running(Box<Run>),
    TearingDown(RunId, TeardownKind),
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
                Some(note) = self.notes_rx.recv() => self.on_note(note),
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

    fn on_note(&mut self, note: Note) {
        match note {
            Note::Fatal {
                run_id,
                direction,
                generation,
                key,
                error,
            } => {
                let State::Running(run) = &mut self.state else {
                    return;
                };
                if run.id != run_id || !matches_generation(run, &direction, generation) {
                    return;
                }
                let message = format!("direction {direction} (key `{key}`): {error}");
                let fatal = FatalError {
                    direction: Some(direction.clone()),
                    key: Some(key),
                    kind: Some(error.kind),
                    message: message.clone(),
                };
                if let Some(DirectionSlot::Running(running)) = run.slots.remove(&direction) {
                    let sealed = stop_running_direction(
                        &self.internal,
                        run.id,
                        running,
                        &mut run.pending_teardowns,
                    );
                    if let Some(ledger) = run.ledgers.get_mut(&direction) {
                        ledger.add_sealed(sealed);
                        ledger.fatal = true;
                    }
                }
                run.slots
                    .insert(direction.clone(), DirectionSlot::Error(fatal.clone()));
                self.ctx.events.with_lock(|pub_guard| {
                    pub_guard.publish(
                        Some(run_id),
                        EventKind::Error {
                            direction: Some(direction.clone()),
                            message: message.clone(),
                        },
                    );
                    pub_guard.publish(
                        Some(run_id),
                        EventKind::State {
                            direction,
                            state: DirectionState::Error,
                            detail: Some(message),
                        },
                    );
                });
                run.refresh_avoid();
                *self.ctx.active_routing.lock().expect("active routing") =
                    Some(run.active_routing());
                update_lease(&self.ctx, run);
                sync_passthrough(&self.ctx, run, None, Vec::new());
                self.check_run_end(Some(fatal));
            }
            Note::RouteChanged {
                run_id,
                direction,
                generation,
            } => {
                if let State::Running(run) = &mut self.state
                    && run.id == run_id
                    && matches_generation(run, &direction, generation)
                {
                    if let Some(DirectionSlot::Running(r)) = run.slots.get_mut(&direction) {
                        r.previous_route = None;
                    }
                    update_lease(&self.ctx, run);
                    *self.ctx.active_routing.lock().expect("active routing") =
                        Some(run.active_routing());
                    run.check_default_routes(&self.ctx.events);
                    sync_passthrough(&self.ctx, run, None, Vec::new());
                }
            }
            Note::PassthroughChanged {
                run_id,
                direction,
                generation,
            } => {
                if let State::Running(run) = &self.state
                    && run.id == run_id
                    && matches_generation(run, &direction, generation)
                {
                    sync_passthrough(&self.ctx, run, None, Vec::new());
                }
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
                let (end, deactivate_dones) =
                    self.halt_until(Outcome::Stopped, time::Instant::now() + TEARDOWN);
                if deactivate_dones.is_empty() {
                    let _ = reply.send(end);
                } else {
                    tokio::spawn(async move {
                        let _ = time::timeout(Duration::from_millis(20), async {
                            for rx in deactivate_dones {
                                let _ = rx.await;
                            }
                        })
                        .await;
                        let _ = reply.send(end);
                    });
                }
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
                    let (end, _) = self.halt_until(Outcome::Stopped, deadline);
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
                keys_changed,
            } => self.changed(*after, renamed, recreated, keys_changed),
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
            State::Starting { .. } | State::TearingDown(_, _) => return,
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
                        if d.state == DirectionState::Starting {
                            self.ctx.events.publish(
                                Some(id),
                                EventKind::State {
                                    direction: d.direction.clone(),
                                    state: DirectionState::Starting,
                                    detail: None,
                                },
                            );
                        }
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
            Internal::DirectionStarted {
                run_id,
                id,
                generation,
                result,
            } => {
                self.direction_started(run_id, id, generation, *result);
                false
            }
            Internal::DirectionTornDown(run_id, abandoned) => {
                if let Some(what) = abandoned {
                    self.ctx.events.publish_actor(
                        Some(run_id),
                        EventKind::Warning {
                            direction: None,
                            message: format!("teardown abandoned: {what}"),
                        },
                    );
                }
                false
            }
            Internal::StartAborted(id, abandoned) => {
                if !matches!(
                    self.state,
                    State::TearingDown(current, TeardownKind::CancelledStart { .. })
                        if current == id
                ) {
                    return false;
                }
                self.finish_teardown(id, abandoned);
                false
            }
            Internal::TornDown(id, abandoned) => {
                if !matches!(
                    self.state,
                    State::TearingDown(current, TeardownKind::Run) if current == id
                ) {
                    return false;
                }
                self.finish_teardown(id, abandoned);
                false
            }
            Internal::ApplierShutDown(unrestored) => {
                self.finish_shutdown(unrestored);
                true
            }
        }
    }

    fn finish_teardown(&mut self, id: RunId, abandoned: Vec<String>) {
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
    }

    fn discard_prepared(&mut self, id: RunId, prepared: PreparedRun) {
        let done = prepared.teardown_unused();
        let deadline = match self.state {
            State::Idle => Some(time::Instant::now() + TEARDOWN),
            State::TearingDown(current, TeardownKind::CancelledStart { deadline })
                if current == id =>
            {
                Some(deadline)
            }
            _ => None,
        };
        if let Some(deadline) = deadline {
            self.state = State::TearingDown(id, TeardownKind::Run);
            let internal = self.internal.clone();
            tokio::spawn(async move {
                let abandoned = if time::timeout_at(deadline, done).await.is_err() {
                    vec!["discarded start teardown".to_owned()]
                } else {
                    Vec::new()
                };
                let _ = internal.send(Internal::TornDown(id, abandoned));
            });
        }
    }

    fn started(&mut self, id: RunId, result: Result<PreparedRun, ApiError>) {
        let matching = matches!(&self.state, State::Starting(starting) if starting.id == id);
        if !matching {
            if let Ok(prepared) = result {
                self.discard_prepared(id, prepared);
            }
            return;
        }
        let State::Starting(starting) = std::mem::replace(&mut self.state, State::Idle) else {
            unreachable!("checked above");
        };
        let Starting { reply, changed, .. } = *starting;
        match result {
            Ok(mut prepared) => {
                // Drop any prepared direction already superseded by changes queued during start
                // so it never opens a stale session before `changed()` restarts it.
                drop_superseded(&mut prepared, &changed);
                let profile = prepared.profile.clone();
                self.publish(
                    Some(id),
                    EventKind::RunStarted {
                        profile: profile.clone(),
                    },
                );
                let (run, warnings, failures) = prepared.spawn(self.ctx.store.host.clone());
                for (dir_id, message) in warnings {
                    self.publish(
                        Some(id),
                        EventKind::Warning {
                            direction: Some(dir_id),
                            message,
                        },
                    );
                }
                for fatal in failures {
                    self.ctx.events.with_lock(|pub_guard| {
                        pub_guard.publish(
                            Some(id),
                            EventKind::Error {
                                direction: fatal.direction.clone(),
                                message: fatal.message.clone(),
                            },
                        );
                        if let Some(dir_id) = fatal.direction {
                            pub_guard.publish(
                                Some(id),
                                EventKind::State {
                                    direction: dir_id,
                                    state: DirectionState::Error,
                                    detail: Some(fatal.message),
                                },
                            );
                        }
                    });
                }
                *self.ctx.active_routing.lock().expect("active routing") =
                    Some(run.active_routing());
                sync_passthrough(&self.ctx, &run, None, Vec::new());
                self.state = State::Running(Box::new(run));
                for QueuedChange {
                    after,
                    renamed,
                    recreated,
                    keys_changed,
                } in changed
                {
                    self.changed(after, renamed, recreated, keys_changed);
                }
                if let State::Running(run) = &self.state
                    && let Some(name) = run.profile.clone()
                {
                    self.remember(id, name);
                }
                if let Some(reply) = reply {
                    let _ = reply.send(Ok(id));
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

    #[allow(clippy::too_many_lines)]
    fn direction_started(
        &mut self,
        run_id: RunId,
        id: String,
        generation: u64,
        result: Result<PreparedDirection, FatalError>,
    ) {
        let State::Running(run) = &mut self.state else {
            if let Ok(prep) = result {
                prep.teardown_unused();
            }
            return;
        };
        let matching = run.id == run_id
            && matches!(
                run.slots.get(&id),
                Some(DirectionSlot::Starting { generation: g, .. }) if *g == generation
            );
        if !matching {
            if let Ok(prep) = result {
                prep.teardown_unused();
            }
            return;
        }
        let (previous_route, replacing) = match run.slots.remove(&id) {
            Some(DirectionSlot::Starting {
                previous_route,
                replacing,
                ..
            }) => (previous_route, replacing),
            _ => (None, None),
        };
        // Final loop check against the currently running directions (guards concurrent starts).
        let result = match result {
            Ok(prep) => {
                let mut active: Vec<&Direction> = run
                    .running_directions()
                    .into_iter()
                    .map(|r| &r.direction)
                    .collect();
                active.push(&prep.direction);
                let default_route = prep
                    .direction
                    .output
                    .is_none()
                    .then(|| prep.runner.shared.route())
                    .flatten()
                    .or_else(|| run.active_routing().default_route);
                let loops =
                    check_directions_feedback(&run.config, &active, default_route.as_deref());
                if let Some(msg) = loops.into_iter().next() {
                    let key = prep.direction.key.clone();
                    prep.teardown_unused();
                    Err(FatalError {
                        direction: Some(id.clone()),
                        key: Some(key),
                        kind: None,
                        message: msg,
                    })
                } else {
                    Ok(prep)
                }
            }
            Err(err) => Err(err),
        };

        match result {
            Ok(prep) => {
                for message in &prep.warnings {
                    self.ctx.events.publish(
                        Some(run_id),
                        EventKind::Warning {
                            direction: Some(id.clone()),
                            message: message.clone(),
                        },
                    );
                }
                let running = prep.spawn(previous_route);
                run.slots.insert(id, DirectionSlot::Running(running));
                if let Some(old) = replacing {
                    finish_stopping_direction(
                        &self.internal,
                        run.id,
                        *old,
                        &mut run.pending_teardowns,
                    );
                }
                run.refresh_avoid();
                run.check_default_routes(&self.ctx.events);
                *self.ctx.active_routing.lock().expect("active routing") =
                    Some(run.active_routing());
                update_lease(&self.ctx, run);
                sync_passthrough(&self.ctx, run, None, Vec::new());
            }
            Err(fatal) => {
                if let Some(ledger) = run.ledgers.get_mut(&id) {
                    ledger.fatal = true;
                }
                if let Some(old) = replacing {
                    finish_stopping_direction(
                        &self.internal,
                        run.id,
                        *old,
                        &mut run.pending_teardowns,
                    );
                }
                run.slots
                    .insert(id.clone(), DirectionSlot::Error(fatal.clone()));
                self.ctx.events.with_lock(|pub_guard| {
                    pub_guard.publish(
                        Some(run_id),
                        EventKind::Error {
                            direction: Some(id.clone()),
                            message: fatal.message.clone(),
                        },
                    );
                    pub_guard.publish(
                        Some(run_id),
                        EventKind::State {
                            direction: id,
                            state: DirectionState::Error,
                            detail: Some(fatal.message.clone()),
                        },
                    );
                });
                run.refresh_avoid();
                *self.ctx.active_routing.lock().expect("active routing") =
                    Some(run.active_routing());
                update_lease(&self.ctx, run);
                sync_passthrough(&self.ctx, run, None, Vec::new());
                self.check_run_end(Some(fatal));
            }
        }
    }

    /// Ends the run with a fatal outcome when at least one direction is enabled and every
    /// enabled direction is in `Error`.
    fn check_run_end(&mut self, trigger: Option<FatalError>) {
        let State::Running(run) = &self.state else {
            return;
        };
        let mut enabled_count = 0usize;
        let mut fallback_error: Option<FatalError> = None;
        for d in &run.profile_directions {
            if !d.enabled {
                continue;
            }
            enabled_count += 1;
            match run.slots.get(&d.id) {
                Some(DirectionSlot::Error(err)) => {
                    fallback_error = Some(err.clone());
                }
                _ => return,
            }
        }
        if enabled_count >= 1 {
            let err = trigger.or(fallback_error).expect("at least one error");
            self.halt(Outcome::Fatal(err));
        }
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
                tx.save_last_profile(&before, &after)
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
        self.halt_until(outcome, time::Instant::now() + TEARDOWN).0
    }

    fn halt_until(
        &mut self,
        outcome: Outcome,
        deadline: time::Instant,
    ) -> (Option<RunEnd>, Vec<oneshot::Receiver<()>>) {
        match std::mem::replace(&mut self.state, State::Idle) {
            State::Running(mut run) => {
                let mut to_teardown = Vec::new();
                let mut deactivate_tasks = Vec::new();
                let mut deactivate_dones = Vec::new();
                let mut stopped_ids = Vec::new();
                for d in &run.profile_directions {
                    match run.slots.remove(&d.id) {
                        Some(DirectionSlot::Running(running)) => {
                            let sealed = running.shared.stop();
                            let _ = running.cancel.send(true);
                            if let Some(output) = running.output.clone() {
                                let dir_id = running.shared.id.clone();
                                let (done_tx, done_rx) = oneshot::channel();
                                let handle = tokio::task::spawn_blocking(move || {
                                    output.lock().expect("output").deactivate();
                                    let _ = done_tx.send(());
                                });
                                deactivate_tasks.push((dir_id, handle));
                                deactivate_dones.push(done_rx);
                            }
                            if let Some(ledger) = run.ledgers.get_mut(&d.id) {
                                ledger.add_sealed(sealed);
                            }
                            stopped_ids.push(d.id.clone());
                            to_teardown.push(running);
                        }
                        Some(DirectionSlot::Starting {
                            task, replacing, ..
                        }) => {
                            task.abort();
                            if let Some(old) = replacing {
                                let _ = old.running.cancel.send(true);
                                if let Some(handle) = old.deactivate {
                                    deactivate_tasks.push((old.running.shared.id.clone(), handle));
                                }
                                to_teardown.push(old.running);
                            }
                            stopped_ids.push(d.id.clone());
                        }
                        _ => {}
                    }
                }
                let usage = Self::all_usage(&run);
                let end = RunEnd {
                    run_id: run.id,
                    outcome,
                    usage,
                };
                self.ctx.events.with_lock(|pub_guard| {
                    for dir_id in &stopped_ids {
                        pub_guard.publish(
                            Some(run.id),
                            EventKind::State {
                                direction: dir_id.clone(),
                                state: DirectionState::Stopped,
                                detail: None,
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
                self.state = State::TearingDown(run.id, TeardownKind::Run);
                self.teardown(
                    run.id,
                    to_teardown,
                    deactivate_tasks,
                    run.pending_teardowns,
                    run.lease,
                    deadline,
                );
                (Some(end), deactivate_dones)
            }
            State::Starting(starting) => {
                self.cancel_start(*starting, deadline);
                (None, Vec::new())
            }
            other => {
                self.state = other;
                (None, Vec::new())
            }
        }
    }

    fn cancel_start(&mut self, starting: Starting, deadline: time::Instant) {
        // Keep the actor in `TearingDown` until the aborted start task finishes (or its
        // already-queued `PreparedRun` finishes tearing down) so a queued start cannot
        // race with the old lease.
        let id = starting.id;
        let task = starting.task;
        task.abort();
        *self.ctx.active_routing.lock().expect("active routing") = None;
        self.ctx
            .applier
            .set_targets(None, HashMap::new(), Vec::new(), Vec::new());
        if let Some(reply) = starting.reply {
            let _ = reply.send(Err(ApiError::Failed("stopped before it started".into())));
        }
        self.state = State::TearingDown(id, TeardownKind::CancelledStart { deadline });
        let internal = self.internal.clone();
        tokio::spawn(async move {
            let abandoned = if time::timeout_at(deadline, task).await.is_err() {
                vec!["cancelled start".to_owned()]
            } else {
                Vec::new()
            };
            let _ = internal.send(Internal::StartAborted(id, abandoned));
        });
    }

    fn teardown(
        &self,
        id: RunId,
        mut directions: Vec<RunningDirection>,
        deactivate_tasks: Vec<(String, JoinHandle<()>)>,
        pending_teardowns: Vec<JoinHandle<Option<String>>>,
        lease: LeaseHandle,
        deadline: time::Instant,
    ) {
        let internal = self.internal.clone();
        tokio::spawn(async move {
            for d in &directions {
                let _ = d.cancel.send(true);
            }
            let mut abandoned = Vec::new();
            for d in &mut directions {
                if time::timeout_at(deadline, &mut d.task).await.is_err() {
                    d.task.abort();
                    let activity = *d.shared.activity.lock().expect("activity");
                    abandoned.push(format!("direction {}: {activity}", d.shared.id));
                }
            }
            for (dir_id, handle) in deactivate_tasks {
                if time::timeout_at(deadline, handle).await.is_err() {
                    abandoned.push(format!("direction {dir_id}: output deactivate"));
                }
            }
            for mut handle in pending_teardowns {
                match time::timeout_at(deadline, &mut handle).await {
                    Ok(Ok(Some(what))) => abandoned.push(what),
                    Ok(_) => {}
                    Err(_) => {
                        handle.abort();
                        abandoned.push("previous direction teardown".to_owned());
                    }
                }
            }
            drop(directions);
            if let Some(rx) = lease.release() {
                let _ = time::timeout_at(deadline, rx).await;
            }
            let _ = internal.send(Internal::TornDown(id, abandoned));
        });
    }

    /// Usage of every profile direction (in profile order) plus removed directions.
    fn all_usage(run: &Run) -> Vec<DirectionUsage> {
        let mut out: Vec<DirectionUsage> = run
            .profile_directions
            .iter()
            .map(|d| Self::direction_usage(run, &d.id))
            .collect();
        for id in &run.removed_order {
            if let Some(ledger) = run.ledgers.get(id) {
                out.push(ledger.snapshot(&run.config, id, Usage::default()));
            }
        }
        out
    }

    fn direction_usage(run: &Run, id: &str) -> DirectionUsage {
        let live = match run.slots.get(id) {
            Some(DirectionSlot::Running(r)) => r.shared.usage(),
            _ => Usage::default(),
        };
        run.ledgers[id].snapshot(&run.config, id, live)
    }

    fn usage_update(&self) {
        if let State::Running(run) = &self.state
            && run
                .running_directions()
                .iter()
                .any(|d| d.shared.is_translating())
        {
            let usage = Self::all_usage(run);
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
                        .profile_directions
                        .iter()
                        .map(|d| {
                            let (state, error) = match run.slots.get(&d.id) {
                                Some(DirectionSlot::Off) | None => (DirectionState::Off, None),
                                Some(DirectionSlot::Starting { .. }) => {
                                    (DirectionState::Starting, None)
                                }
                                Some(DirectionSlot::Running(r)) => (r.shared.state(), None),
                                Some(DirectionSlot::Error(fatal)) => {
                                    (DirectionState::Error, Some(fatal.clone()))
                                }
                            };
                            DirectionStatus {
                                direction: d.id.clone(),
                                state,
                                usage: Self::direction_usage(run, &d.id),
                                error,
                            }
                        })
                        .collect(),
                    removed_usage: run
                        .removed_order
                        .iter()
                        .filter_map(|id| {
                            run.ledgers
                                .get(id)
                                .map(|l| l.snapshot(&run.config, id, Usage::default()))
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

    /// Applies a config or key change to the running profile per direction.
    #[allow(clippy::too_many_lines)]
    fn changed(
        &mut self,
        after: Config,
        renamed: Option<(String, String)>,
        recreated: Vec<String>,
        keys_changed: Vec<String>,
    ) {
        if let State::Starting(starting) = &mut self.state {
            starting.changed.push(QueuedChange {
                after,
                renamed,
                recreated,
                keys_changed,
            });
            return;
        }
        let State::Running(run) = &mut self.state else {
            return;
        };
        let mut lease_dirty = false;
        let mut routing_dirty = false;
        if let Some((old, new)) = renamed
            && run.profile.as_deref() == Some(old.as_str())
        {
            if let Some(p) = run.config.profiles.iter_mut().find(|p| p.name == old) {
                p.name.clone_from(&new);
            }
            run.profile = Some(new);
            lease_dirty = true;
        }

        let old_config = run.config.clone();
        let old_dirs: HashMap<String, Direction> = run
            .profile_directions
            .iter()
            .map(|d| (d.id.clone(), d.clone()))
            .collect();
        let new_dirs: Vec<Direction> = match &run.profile {
            Some(name) => after
                .profiles
                .iter()
                .find(|p| p.name == *name)
                .map_or_default(|p| p.directions.clone()),
            None => run.profile_directions.clone(),
        };
        let new_ids: std::collections::HashSet<&str> =
            new_dirs.iter().map(|d| d.id.as_str()).collect();

        let target_changed = passthrough_targets_differ(&old_config, &after);
        let volume_changed = passthrough_volume_changed(&old_config, &after);

        // Step A: stop and archive removed directions.
        for old_dir in &run.profile_directions {
            if new_ids.contains(old_dir.id.as_str()) {
                continue;
            }
            let id = &old_dir.id;
            match run.slots.remove(id) {
                Some(DirectionSlot::Running(running)) => {
                    let sealed = stop_running_direction(
                        &self.internal,
                        run.id,
                        running,
                        &mut run.pending_teardowns,
                    );
                    if let Some(ledger) = run.ledgers.get_mut(id) {
                        ledger.add_sealed(sealed);
                    }
                    self.ctx.events.publish(
                        Some(run.id),
                        EventKind::State {
                            direction: id.clone(),
                            state: DirectionState::Stopped,
                            detail: None,
                        },
                    );
                    lease_dirty = true;
                    routing_dirty = true;
                }
                Some(DirectionSlot::Starting {
                    task, replacing, ..
                }) => {
                    task.abort();
                    if let Some(old) = replacing {
                        finish_stopping_direction(
                            &self.internal,
                            run.id,
                            *old,
                            &mut run.pending_teardowns,
                        );
                    }
                    self.ctx.events.publish(
                        Some(run.id),
                        EventKind::State {
                            direction: id.clone(),
                            state: DirectionState::Stopped,
                            detail: None,
                        },
                    );
                    lease_dirty = true;
                    routing_dirty = true;
                }
                _ => {}
            }
            if let Some(ledger) = run.ledgers.get_mut(id) {
                ledger.freeze_open(&old_config);
            }
            if !run.removed_order.contains(id) {
                run.removed_order.push(id.clone());
            }
        }

        // Step B: diff directions in `new_dirs`.
        let mut to_start: Vec<PendingStart> = Vec::new();
        for new_dir in &new_dirs {
            let id = &new_dir.id;
            run.removed_order.retain(|r| r != id);
            run.ledgers
                .entry(id.clone())
                .or_insert_with(|| DirectionLedger::new(&after, new_dir));

            if !new_dir.enabled {
                match run.slots.remove(id) {
                    Some(DirectionSlot::Running(running)) => {
                        let sealed = stop_running_direction(
                            &self.internal,
                            run.id,
                            running,
                            &mut run.pending_teardowns,
                        );
                        if let Some(ledger) = run.ledgers.get_mut(id) {
                            ledger.add_sealed(sealed);
                            ledger.update_key(&old_config, &after, new_dir);
                        }
                        run.slots.insert(id.clone(), DirectionSlot::Off);
                        self.ctx.events.publish(
                            Some(run.id),
                            EventKind::State {
                                direction: id.clone(),
                                state: DirectionState::Off,
                                detail: None,
                            },
                        );
                        lease_dirty = true;
                        routing_dirty = true;
                    }
                    Some(DirectionSlot::Starting {
                        task, replacing, ..
                    }) => {
                        task.abort();
                        if let Some(old) = replacing {
                            finish_stopping_direction(
                                &self.internal,
                                run.id,
                                *old,
                                &mut run.pending_teardowns,
                            );
                        }
                        if let Some(ledger) = run.ledgers.get_mut(id) {
                            ledger.update_key(&old_config, &after, new_dir);
                        }
                        run.slots.insert(id.clone(), DirectionSlot::Off);
                        self.ctx.events.publish(
                            Some(run.id),
                            EventKind::State {
                                direction: id.clone(),
                                state: DirectionState::Off,
                                detail: None,
                            },
                        );
                        lease_dirty = true;
                        routing_dirty = true;
                    }
                    Some(DirectionSlot::Error(_)) => {
                        if let Some(ledger) = run.ledgers.get_mut(id) {
                            ledger.update_key(&old_config, &after, new_dir);
                        }
                        run.slots.insert(id.clone(), DirectionSlot::Off);
                        self.ctx.events.publish(
                            Some(run.id),
                            EventKind::State {
                                direction: id.clone(),
                                state: DirectionState::Off,
                                detail: None,
                            },
                        );
                    }
                    _ => {
                        if let Some(ledger) = run.ledgers.get_mut(id) {
                            ledger.update_key(&old_config, &after, new_dir);
                        }
                        run.slots.insert(id.clone(), DirectionSlot::Off);
                    }
                }
                continue;
            }

            let was_running = matches!(run.slots.get(id), Some(DirectionSlot::Running(_)));
            let was_starting_restart = matches!(
                run.slots.get(id),
                Some(DirectionSlot::Starting {
                    restarting: true,
                    ..
                })
            );
            let was_off_or_new = matches!(run.slots.get(id), None | Some(DirectionSlot::Off));
            let changed = direction_changed(
                old_dirs.get(id),
                new_dir,
                &old_config,
                &after,
                &keys_changed,
            );

            if was_off_or_new || changed {
                let restarting = was_running || was_starting_restart;
                let (previous_route, replacing) = match run.slots.remove(id) {
                    Some(DirectionSlot::Running(running)) => {
                        let route = if running.direction.output.is_none() {
                            running.effective_route()
                        } else {
                            None
                        };
                        let (sealed, stopped) = begin_stopping_direction(running);
                        if let Some(ledger) = run.ledgers.get_mut(id) {
                            ledger.add_sealed(sealed);
                        }
                        (route, Some(Box::new(stopped)))
                    }
                    Some(DirectionSlot::Starting {
                        task,
                        previous_route,
                        replacing,
                        ..
                    }) => {
                        task.abort();
                        (previous_route, replacing)
                    }
                    _ => (None, None),
                };
                if let Some(ledger) = run.ledgers.get_mut(id) {
                    ledger.update_key(&old_config, &after, new_dir);
                }
                to_start.push(PendingStart {
                    direction: new_dir.clone(),
                    restarting,
                    previous_route,
                    replacing,
                });
                lease_dirty = true;
                routing_dirty = true;
            }
        }

        run.config = after;
        run.profile_directions = new_dirs;

        // Step C: spawn async starts for added / enabled / restarted directions.
        let mut lease_waiters = Vec::new();
        if !to_start.is_empty() {
            let other_dirs: Vec<Direction> = run
                .running_directions()
                .into_iter()
                .map(|r| r.direction.clone())
                .collect();
            let existing_default_route = run
                .running_directions()
                .into_iter()
                .find(|r| r.direction.output.is_none() && r.output.is_some())
                .and_then(RunningDirection::effective_route);
            for PendingStart {
                direction: d,
                restarting,
                previous_route,
                replacing,
            } in to_start
            {
                run.next_gen += 1;
                let generation = run.next_gen;
                let speech_output = run
                    .config
                    .keys
                    .get(&d.key)
                    .and_then(|k| run.config.providers.get(&k.provider))
                    .and_then(|p| self.ctx.store.kinds.get(&p.kind))
                    .is_some_and(|k| k.capabilities().speech_output);
                let (lease_tx, lease_rx) = oneshot::channel();
                lease_waiters.push(lease_tx);
                let run_id = run.id;
                let dir_id = d.id.clone();
                let ctx = self.ctx.clone();
                let config = run.config.clone();
                let others = other_dirs.clone();
                let route = existing_default_route.clone();
                let notes = self.notes.clone();
                let internal = self.internal.clone();
                let d_for_task = d.clone();
                let task = tokio::spawn(async move {
                    let result = run::start_one_live(
                        ctx, run_id, generation, config, d_for_task, others, route, lease_rx, notes,
                    )
                    .await;
                    let _ = internal.send(Internal::DirectionStarted {
                        run_id,
                        id: dir_id,
                        generation,
                        result: Box::new(result),
                    });
                });
                let dir_id = d.id.clone();
                run.slots.insert(
                    dir_id.clone(),
                    DirectionSlot::Starting {
                        generation,
                        task,
                        restarting,
                        direction: d,
                        speech_output,
                        previous_route,
                        replacing,
                    },
                );
                self.ctx.events.publish(
                    Some(run.id),
                    EventKind::State {
                        direction: dir_id,
                        state: DirectionState::Starting,
                        detail: None,
                    },
                );
            }
        }

        // Step D: sync routing, lease, passthrough, and check run end.
        run.prune_teardowns();
        if routing_dirty || target_changed {
            run.refresh_avoid();
            run.check_default_routes(&self.ctx.events);
            *self.ctx.active_routing.lock().expect("active routing") = Some(run.active_routing());
        }
        if !lease_waiters.is_empty() {
            run.lease.update_and_wait(run.info(), lease_waiters);
        } else if lease_dirty {
            update_lease(&self.ctx, run);
        }
        if routing_dirty || target_changed || volume_changed.is_some() || !recreated.is_empty() {
            sync_passthrough(&self.ctx, run, volume_changed.as_deref(), recreated);
        }
        self.check_run_end(None);
    }
}

fn drop_superseded(prepared: &mut PreparedRun, changed: &[QueuedChange]) {
    if changed.is_empty() {
        return;
    }
    let mut sim_cfg = prepared.config.clone();
    let mut sim_profile = prepared.profile.clone();
    let mut superseded = std::collections::HashSet::new();
    for q in changed {
        if let Some((old, new)) = &q.renamed
            && sim_profile.as_deref() == Some(old.as_str())
        {
            if let Some(p) = sim_cfg.profiles.iter_mut().find(|p| p.name == *old) {
                p.name.clone_from(new);
            }
            sim_profile = Some(new.clone());
        }
        let new_dirs: Vec<Direction> = match &sim_profile {
            Some(name) => q
                .after
                .profiles
                .iter()
                .find(|p| p.name == *name)
                .map_or_default(|p| p.directions.clone()),
            None => prepared.profile_directions.clone(),
        };
        for d in &prepared.profile_directions {
            match new_dirs.iter().find(|nd| nd.id == d.id) {
                None => {
                    superseded.insert(d.id.clone());
                }
                Some(nd)
                    if !nd.enabled
                        || direction_changed(Some(d), nd, &sim_cfg, &q.after, &q.keys_changed) =>
                {
                    superseded.insert(d.id.clone());
                }
                _ => {}
            }
        }
        sim_cfg = q.after.clone();
    }
    for id in superseded {
        if let Some(StartOutcome::Ready(prep)) = prepared.outcomes.remove(&id) {
            prep.teardown_unused();
        }
    }
}

fn begin_stopping_direction(mut running: RunningDirection) -> (Usage, StoppedRunner) {
    let sealed = running.shared.stop();
    let deactivate = running.output.take().map(|output| {
        tokio::task::spawn_blocking(move || {
            output.lock().expect("output").deactivate();
        })
    });
    (
        sealed,
        StoppedRunner {
            running,
            deactivate,
        },
    )
}

struct PendingStart {
    direction: Direction,
    restarting: bool,
    previous_route: Option<String>,
    replacing: Option<Box<StoppedRunner>>,
}

fn finish_stopping_direction(
    internal: &mpsc::UnboundedSender<Internal>,
    run_id: RunId,
    mut stopped: StoppedRunner,
    pending_teardowns: &mut Vec<JoinHandle<Option<String>>>,
) {
    let _ = stopped.running.cancel.send(true);
    let deadline = time::Instant::now() + TEARDOWN;
    let internal = internal.clone();
    let handle = tokio::spawn(async move {
        let mut abandoned = if time::timeout_at(deadline, &mut stopped.running.task)
            .await
            .is_err()
        {
            stopped.running.task.abort();
            let activity = *stopped.running.shared.activity.lock().expect("activity");
            Some(format!(
                "direction {}: {activity}",
                stopped.running.shared.id
            ))
        } else {
            None
        };
        if let Some(deactivate) = stopped.deactivate
            && time::timeout_at(deadline, deactivate).await.is_err()
            && abandoned.is_none()
        {
            abandoned = Some(format!(
                "direction {}: output deactivate",
                stopped.running.shared.id
            ));
        }
        drop(stopped.running);
        let _ = internal.send(Internal::DirectionTornDown(run_id, abandoned.clone()));
        abandoned
    });
    pending_teardowns.push(handle);
}

fn stop_running_direction(
    internal: &mpsc::UnboundedSender<Internal>,
    run_id: RunId,
    running: RunningDirection,
    pending_teardowns: &mut Vec<JoinHandle<Option<String>>>,
) -> Usage {
    let (sealed, stopped) = begin_stopping_direction(running);
    finish_stopping_direction(internal, run_id, stopped, pending_teardowns);
    sealed
}

fn matches_generation(run: &Run, id: &str, generation: u64) -> bool {
    matches!(
        run.slots.get(id),
        Some(DirectionSlot::Running(r)) if r.shared.generation == generation
    )
}

fn update_lease(_ctx: &Ctx, run: &Run) {
    run.lease.update(run.info());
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

/// Whether a single direction's settings, key entry, key value/approval, or provider connection
/// changed between `before` and `after` (prices excluded).
pub(crate) fn direction_changed(
    old_dir: Option<&Direction>,
    new_dir: &Direction,
    before: &Config,
    after: &Config,
    keys_changed: &[String],
) -> bool {
    let Some(old_dir) = old_dir else {
        return true;
    };
    if old_dir != new_dir {
        return true;
    }
    if keys_changed.iter().any(|k| k == &new_dir.key) {
        return true;
    }
    if before.keys.get(&new_dir.key) != after.keys.get(&new_dir.key) {
        return true;
    }
    let providers = (run::pricing(before, old_dir), run::pricing(after, new_dir));
    !match providers {
        (Some((b, _)), Some((a, _))) => same_connection(b, a),
        (b, a) => b.is_none() && a.is_none(),
    }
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
