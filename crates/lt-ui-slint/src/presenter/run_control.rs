//! Run control: Start, switch and Stop from the window, the tray menu and auto-start reach
//! the engine in the order the user issued them.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use lt_engine::EngineHandle;
use lt_engine::api::{ApiError, RunEnd, RunId, StartRequest};
use tokio::sync::{mpsc, oneshot, watch};

use super::reducer::Input;

/// Who asked for a start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Window,
    Tray,
    AutoStart,
}

/// What the dispatcher reports to the event reducer.
#[derive(Debug, Clone, PartialEq)]
pub enum RunReply {
    /// The user issued a command; from now on it defines the run state.
    Issued { start: bool },
    /// The latest start succeeded and produced this run id.
    Started(RunId),
    /// The latest stop finished; reconcile the view with engine status.
    Stopped,
    /// The latest start failed; replies of older commands are dropped. `profile` is the
    /// requested profile, `None` for the last one.
    Failed {
        profile: Option<String>,
        source: Source,
        error: ApiError,
    },
}

pub(super) enum Command {
    Start(StartRequest, Source),
    Stop(Option<oneshot::Sender<bool>>),
    Close(Option<oneshot::Sender<()>>),
    Generation(oneshot::Sender<Option<u64>>),
    MarkPendingRestart {
        expected_gen: u64,
        profile: String,
        ack: oneshot::Sender<bool>,
    },
    CancelRestart {
        expected_gen: u64,
        ack: oneshot::Sender<Option<u64>>,
    },
    RestartIf {
        expected_gen: u64,
        profile: String,
        ack: oneshot::Sender<bool>,
    },
}

enum Done {
    Start {
        generation: u64,
        result: Result<RunId, ApiError>,
    },
    Stop {
        generation: u64,
        ack: Option<oneshot::Sender<bool>>,
    },
    CancelRestart {
        generation: u64,
        ack: oneshot::Sender<Option<u64>>,
    },
    Restart {
        profile: String,
        result: Result<RunId, ApiError>,
    },
}

/// What the latest issued command was.
enum Last {
    Start {
        profile: Option<String>,
        source: Source,
        pending: bool,
        confirmed: bool,
    },
    Stop,
}

/// Sends run commands to the dispatcher task. Cheap to clone.
#[derive(Clone)]
pub struct RunControl {
    pub(super) tx: mpsc::UnboundedSender<Command>,
    pub(super) closed: Arc<AtomicBool>,
}

impl RunControl {
    /// Starts the dispatcher. `running` is the profile the UI marks as running.
    #[cfg(test)]
    pub fn spawn(
        engine: EngineHandle,
        running: watch::Receiver<Option<String>>,
        replies: mpsc::UnboundedSender<Input>,
    ) -> Self {
        Self::spawn_with(
            engine,
            running,
            replies,
            Arc::default(),
            Arc::default(),
            Arc::default(),
            Arc::default(),
        )
    }

    /// Starts the dispatcher, recording any `RunEnd` returned directly by `engine.stop()`.
    pub(super) fn spawn_with(
        engine: EngineHandle,
        running: watch::Receiver<Option<String>>,
        replies: mpsc::UnboundedSender<Input>,
        stopped_ends: Arc<Mutex<Vec<RunEnd>>>,
        run_names: Arc<Mutex<BTreeMap<RunId, Option<String>>>>,
        ended_up_to: Arc<AtomicU64>,
        pending_restart: Arc<Mutex<Option<(String, u64)>>>,
    ) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let closed = Arc::new(AtomicBool::new(false));
        tokio::spawn(dispatch(
            engine,
            running,
            replies,
            rx,
            closed.clone(),
            stopped_ends,
            run_names,
            ended_up_to,
            pending_restart,
        ));
        Self { tx, closed }
    }

    /// Whether [`close`](Self::close) has been called.
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Rejects any further run commands (called when Quit begins).
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let _ = self.tx.send(Command::Close(None));
    }

    /// Rejects any further run commands and waits until already-issued Stop calls have
    /// recorded their `RunEnd`.
    pub async fn close_and_drain(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        if self.tx.send(Command::Close(Some(tx))).is_ok() {
            let _ = rx.await;
        }
    }

    pub fn start(&self, request: StartRequest, source: Source) {
        if self.closed.load(Ordering::SeqCst) {
            return;
        }
        let _ = self.tx.send(Command::Start(request, source));
    }

    pub fn stop(&self) {
        if self.closed.load(Ordering::SeqCst) {
            return;
        }
        let _ = self.tx.send(Command::Stop(None));
    }

    /// Stops and waits until the engine has stopped the run. Returns `false` if run
    /// control was closed before the stop was issued.
    pub async fn stop_and_wait(&self) -> bool {
        if self.closed.load(Ordering::SeqCst) {
            return false;
        }
        let (tx, rx) = oneshot::channel();
        if self.tx.send(Command::Stop(Some(tx))).is_ok() {
            rx.await.unwrap_or(false)
        } else {
            false
        }
    }

    /// Current run-control generation, or `None` once closed.
    pub(super) async fn generation(&self) -> Option<u64> {
        if self.closed.load(Ordering::SeqCst) {
            return None;
        }
        let (tx, rx) = oneshot::channel();
        if self.tx.send(Command::Generation(tx)).is_ok() {
            rx.await.ok().flatten()
        } else {
            None
        }
    }

    /// Records a pending save restart for `profile` only while run control is still open
    /// and at `expected_gen`.
    pub(super) async fn mark_pending_restart(&self, expected_gen: u64, profile: String) -> bool {
        if self.closed.load(Ordering::SeqCst) {
            return false;
        }
        let (tx, rx) = oneshot::channel();
        if self
            .tx
            .send(Command::MarkPendingRestart {
                expected_gen,
                profile,
                ack: tx,
            })
            .is_ok()
        {
            rx.await.unwrap_or(false)
        } else {
            false
        }
    }

    /// Cancels a save's queued restart only while run control is still open and at
    /// `expected_gen`. Returns `Some(expected_gen)` if no newer Start/Stop/Close intervened.
    pub(super) async fn cancel_restart(&self, expected_gen: u64) -> Option<u64> {
        if self.closed.load(Ordering::SeqCst) {
            return None;
        }
        let (tx, rx) = oneshot::channel();
        if self
            .tx
            .send(Command::CancelRestart {
                expected_gen,
                ack: tx,
            })
            .is_ok()
        {
            rx.await.ok().flatten()
        } else {
            None
        }
    }

    /// Enqueues a save's replacement restart only while run control is still open and at
    /// `expected_gen`.
    pub(super) async fn restart_if(&self, expected_gen: u64, profile: String) -> bool {
        if self.closed.load(Ordering::SeqCst) {
            return false;
        }
        let (tx, rx) = oneshot::channel();
        if self
            .tx
            .send(Command::RestartIf {
                expected_gen,
                profile,
                ack: tx,
            })
            .is_ok()
        {
            rx.await.unwrap_or(false)
        } else {
            false
        }
    }
}

type Pending = FuturesUnordered<Pin<Box<dyn Future<Output = Done> + Send>>>;

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn dispatch(
    engine: EngineHandle,
    mut running: watch::Receiver<Option<String>>,
    replies: mpsc::UnboundedSender<Input>,
    mut commands: mpsc::UnboundedReceiver<Command>,
    shared_closed: Arc<AtomicBool>,
    stopped_ends: Arc<Mutex<Vec<RunEnd>>>,
    run_names: Arc<Mutex<BTreeMap<RunId, Option<String>>>>,
    ended_up_to: Arc<AtomicU64>,
    pending_restart: Arc<Mutex<Option<(String, u64)>>>,
) {
    let mut pending: Pending = FuturesUnordered::new();
    let mut generation = 0;
    let mut last: Option<Last> = None;
    let mut user_acted = false;
    let mut closed = false;
    let mut in_flight_stops: usize = 0;
    let mut close_acks: Vec<oneshot::Sender<()>> = Vec::new();
    loop {
        tokio::select! {
            // Pending engine calls first: every new call reaches the engine (on its first
            // poll) before the next command is taken, which keeps the user's order.
            biased;
            Some(done) = pending.next(), if !pending.is_empty() => match done {
                Done::Start { generation: g, result } => {
                    // The latest command of this generation is its start.
                    let (true, Some(Last::Start { profile, source, pending, confirmed })) = (g == generation, &mut last) else {
                        continue; // superseded or cancelled
                    };
                    *pending = false;
                    match result {
                        Ok(run_id) => {
                            if let Some(name) = profile.clone() {
                                let mut names = run_names.lock().expect("run names");
                                if run_id > ended_up_to.load(Ordering::SeqCst) {
                                    names.entry(run_id).or_insert(Some(name));
                                }
                            }
                            let changed = running.has_changed().unwrap_or(false);
                            let matches = running.borrow().as_deref() == profile.as_deref();
                            *confirmed = !changed || matches;
                            let _ = replies.send(Input::Run(RunReply::Started(run_id)));
                        }
                        Err(error) => {
                            let reply = RunReply::Failed { profile: profile.take(), source: *source, error };
                            last = None;
                            let _ = replies.send(Input::Run(reply));
                        }
                    }
                }
                Done::Stop { generation: g, ack } => {
                    in_flight_stops = in_flight_stops.saturating_sub(1);
                    if g == generation {
                        let _ = replies.send(Input::Run(RunReply::Stopped));
                    }
                    if let Some(ack) = ack {
                        let _ = ack.send(true);
                    }
                    if closed && in_flight_stops == 0 {
                        for ack in close_acks.drain(..) {
                            let _ = ack.send(());
                        }
                    }
                }
                Done::CancelRestart { generation: g, ack } => {
                    in_flight_stops = in_flight_stops.saturating_sub(1);
                    let is_closed = closed || shared_closed.load(Ordering::SeqCst);
                    let still_valid = !is_closed && g == generation;
                    let _ = ack.send(still_valid.then_some(g));
                    if closed && in_flight_stops == 0 {
                        for ack in close_acks.drain(..) {
                            let _ = ack.send(());
                        }
                    }
                }
                Done::Restart { profile, result } => {
                    if let Ok(run_id) = result {
                        let mut names = run_names.lock().expect("run names");
                        if run_id > ended_up_to.load(Ordering::SeqCst) {
                            names.entry(run_id).or_insert(Some(profile));
                        }
                    }
                }
            },
            command = commands.recv() => {
                let Some(command) = command else { return };
                let is_closed = closed || shared_closed.load(Ordering::SeqCst);
                if is_closed {
                    *pending_restart.lock().expect("pending restart") = None;
                }
                match command {
                    Command::Close(ack) => {
                        closed = true;
                        *pending_restart.lock().expect("pending restart") = None;
                        if let Some(ack) = ack {
                            if in_flight_stops == 0 {
                                let _ = ack.send(());
                            } else {
                                close_acks.push(ack);
                            }
                        }
                    }
                    Command::Generation(ack) | Command::CancelRestart { ack, .. } if is_closed => {
                        let _ = ack.send(None);
                    }
                    Command::MarkPendingRestart { ack, .. } | Command::RestartIf { ack, .. }
                        if is_closed =>
                    {
                        let _ = ack.send(false);
                    }
                    Command::Start(..) if is_closed => {}
                    Command::Stop(Some(ack)) if closed => {
                        let _ = ack.send(false);
                    }
                    Command::Stop(None) if closed => {}
                    Command::Generation(ack) => {
                        let _ = ack.send(Some(generation));
                    }
                    Command::MarkPendingRestart {
                        expected_gen,
                        profile,
                        ack,
                    } => {
                        if generation != expected_gen {
                            let _ = ack.send(false);
                            continue;
                        }
                        *pending_restart.lock().expect("pending restart") =
                            Some((profile, generation));
                        let _ = ack.send(true);
                    }
                    Command::CancelRestart { expected_gen, ack } => {
                        if generation != expected_gen {
                            let _ = ack.send(None);
                            continue;
                        }
                        in_flight_stops += 1;
                        let (engine, g, ends) = (engine.clone(), generation, stopped_ends.clone());
                        pending.push(Box::pin(async move {
                            if let Some(end) = engine.stop().await {
                                let mut ends = ends.lock().expect("stopped ends");
                                ends.retain(|e| !crate::shutdown::UsageLog::is_logged(e.run_id));
                                if !crate::shutdown::UsageLog::is_logged(end.run_id) {
                                    ends.push(end);
                                }
                            }
                            Done::CancelRestart { generation: g, ack }
                        }));
                    }
                    Command::RestartIf {
                        expected_gen,
                        profile,
                        ack,
                    } => {
                        if generation != expected_gen {
                            let _ = ack.send(false);
                            continue;
                        }
                        *pending_restart.lock().expect("pending restart") =
                            Some((profile.clone(), generation));
                        let (engine, name, shared_closed) =
                            (engine.clone(), profile, shared_closed.clone());
                        pending.push(Box::pin(async move {
                            if shared_closed.load(Ordering::SeqCst) {
                                return Done::Restart {
                                    profile: name,
                                    result: Err(ApiError::Failed("the app is shutting down".into())),
                                };
                            }
                            let result = engine.start(StartRequest::Profile(name.clone())).await;
                            Done::Restart {
                                profile: name,
                                result,
                            }
                        }));
                        let _ = ack.send(true);
                    }
                    Command::Start(request, source) => {
                        if source == Source::AutoStart && user_acted {
                            continue;
                        }
                        if source != Source::AutoStart {
                            user_acted = true;
                        }
                        let profile = match &request {
                            StartRequest::Profile(name) => Some(name.clone()),
                            _ => None,
                        };
                        if profile.is_some() && runs_already(last.as_ref(), &running, profile.as_deref()) {
                            continue;
                        }
                        let _ = running.borrow_and_update();
                        *pending_restart.lock().expect("pending restart") = None;
                        generation += 1;
                        last = Some(Last::Start { profile, source, pending: true, confirmed: false });
                        let _ = replies.send(Input::Run(RunReply::Issued { start: true }));
                        let (engine, g) = (engine.clone(), generation);
                        pending.push(Box::pin(async move {
                            let result = engine.start(request).await;
                            Done::Start { generation: g, result }
                        }));
                    }
                    Command::Stop(ack) => {
                        user_acted = true;
                        *pending_restart.lock().expect("pending restart") = None;
                        generation += 1;
                        last = Some(Last::Stop);
                        in_flight_stops += 1;
                        let _ = replies.send(Input::Run(RunReply::Issued { start: false }));
                        let (engine, g, ends) = (engine.clone(), generation, stopped_ends.clone());
                        pending.push(Box::pin(async move {
                            if let Some(end) = engine.stop().await {
                                let mut ends = ends.lock().expect("stopped ends");
                                ends.retain(|e| !crate::shutdown::UsageLog::is_logged(e.run_id));
                                if !crate::shutdown::UsageLog::is_logged(end.run_id) {
                                    ends.push(end);
                                }
                            }
                            Done::Stop { generation: g, ack }
                        }));
                    }
                }
            }
        }
    }
}

/// Picking the profile that already runs (or is being started) is a no-op.
fn runs_already(
    last: Option<&Last>,
    running: &watch::Receiver<Option<String>>,
    profile: Option<&str>,
) -> bool {
    let changed = running.has_changed().unwrap_or(false);
    let running = running.borrow();
    match last {
        Some(Last::Stop) => false,
        Some(Last::Start {
            profile: started,
            pending: true,
            ..
        }) => started.as_deref() == profile,
        Some(Last::Start {
            profile: started,
            confirmed: true,
            ..
        }) if !changed => running.as_deref() == profile || started.as_deref() == profile,
        _ => running.as_deref() == profile,
    }
}
