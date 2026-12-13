//! The reducer task: one loop applies engine events, snapshots and dispatcher replies in
//! delivery order; only publishing to the view is batched.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::FutureExt;
use lt_engine::api::{Delivery, EventKind, RunEnd, RunId};
use lt_engine::{EngineHandle, Subscription};
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, sleep_until};

use super::reducer::{Effect, Input, Reducer, RunView};
use super::tray_state::{TrayState, TrayThrottle, tray_state};

/// Batching interval of view updates.
pub const BATCH: Duration = Duration::from_millis(100);

/// What the reducer task publishes.
#[derive(Debug, Clone, PartialEq)]
pub enum Output {
    View(RunView),
    Tray(TrayState),
    /// The profile marked as running or whether Stop is enabled changed.
    Running {
        profile: Option<String>,
        can_stop: bool,
    },
    Effect(Effect),
}

/// Requests status snapshots, tagged with a generation taken at request time.
#[derive(Clone)]
pub struct Snapshots {
    engine: EngineHandle,
    generation: Arc<AtomicU64>,
    inbox: mpsc::UnboundedSender<Input>,
}

impl Snapshots {
    pub fn new(engine: EngineHandle, inbox: mpsc::UnboundedSender<Input>) -> Self {
        Self {
            engine,
            generation: Arc::new(AtomicU64::new(0)),
            inbox,
        }
    }

    pub fn request(&self) {
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let (engine, inbox) = (self.engine.clone(), self.inbox.clone());
        tokio::spawn(async move {
            let status = engine.status().await;
            let _ = inbox.send(Input::Snapshot { generation, status });
        });
    }
}

/// Shared presenter tables updated by the event loop.
pub struct Shared {
    pub run_names: Arc<Mutex<BTreeMap<RunId, Option<String>>>>,
    pub ended_up_to: Arc<AtomicU64>,
    pub stopped_ends: Arc<Mutex<Vec<RunEnd>>>,
    pub resolved_saves: Arc<Mutex<VecDeque<u64>>>,
    pub pending_restart: Arc<Mutex<Option<(String, u64)>>>,
}

fn observe_input(input: &Input, shared: &Shared, snapshots: &Snapshots) {
    match input {
        Input::Delivery(Delivery::Event(e)) => {
            if let (Some(_), EventKind::RunStarted { .. }) = (e.run_id, &e.kind) {
                *shared.pending_restart.lock().expect("pending restart") = None;
                snapshots.request();
            } else if e.run_id.is_some() && matches!(e.kind, EventKind::Error { .. }) {
                *shared.pending_restart.lock().expect("pending restart") = None;
            }
        }
        Input::Run(super::run_control::RunReply::Issued { .. }) => {
            *shared.pending_restart.lock().expect("pending restart") = None;
        }
        _ => {}
    }
}

fn sync_run_names(
    reducer: &Reducer,
    shared: &Shared,
    before_run_id: Option<RunId>,
    started_run: Option<RunId>,
    was_snapshot: bool,
) {
    let mut names = shared.run_names.lock().expect("run names");
    let after_run_id = reducer.view().run.as_ref().map(|r| r.run_id);
    if let Some(prev_id) = before_run_id
        && after_run_id != Some(prev_id)
        && prev_id > reducer.handled_id()
    {
        names.remove(&prev_id);
    }
    let ended_up_to = shared
        .ended_up_to
        .fetch_max(reducer.handled_id(), Ordering::SeqCst)
        .max(reducer.handled_id());
    let Some(run) = &reducer.view().run else {
        return;
    };
    if run.run_id <= ended_up_to {
        return;
    }
    if started_run == Some(run.run_id) {
        names.insert(run.run_id, run.profile.clone());
    } else if was_snapshot {
        names
            .entry(run.run_id)
            .or_insert_with(|| run.profile.clone());
    }
}

fn emit_effect(
    effect: Effect,
    reducer: &mut Reducer,
    snapshots: &Snapshots,
    shared: &Shared,
    out: &mut impl FnMut(Output),
) {
    if effect == Effect::Resync {
        snapshots.request();
        return;
    }
    if matches!(effect, Effect::Saved(_))
        && let Some(id) = reducer.take_resolved_save()
    {
        shared
            .resolved_saves
            .lock()
            .expect("resolved saves")
            .push_back(id);
    }
    let ended_id = match &effect {
        Effect::Ended(ended) => Some(ended.end.run_id),
        _ => None,
    };
    out(Output::Effect(effect));
    if let Some(id) = ended_id
        && crate::shutdown::UsageLog::is_logged(id)
    {
        shared
            .stopped_ends
            .lock()
            .expect("stopped ends")
            .retain(|e| e.run_id != id);
        let mut names = shared.run_names.lock().expect("run names");
        shared.ended_up_to.fetch_max(id, Ordering::SeqCst);
        names.remove(&id);
    }
}

/// Runs until the engine or the inbox is gone. `running` mirrors the running profile for the
/// dispatcher.
pub async fn run(
    mut events: Subscription,
    mut inbox: mpsc::UnboundedReceiver<Input>,
    snapshots: Snapshots,
    running: watch::Sender<Option<String>>,
    shared: Shared,
    mut out: impl FnMut(Output) + Send,
) {
    let mut reducer = Reducer::default();
    let mut tray = TrayThrottle::default();
    let mut flush: Option<Instant> = None;
    loop {
        let wake = [flush, reducer.deadline(), tray.due()]
            .into_iter()
            .flatten()
            .min();
        let input = tokio::select! {
            // Inbox first: a save registered before its engine call is seen before the
            // events the call causes.
            biased;
            input = inbox.recv() => match input {
                Some(input) => input,
                None => return,
            },
            delivery = events.recv() => match delivery {
                Some(delivery) => Input::Delivery(delivery),
                None => return,
            },
            () = sleep_until(wake.unwrap_or_else(Instant::now)), if wake.is_some() => {
                let now = Instant::now();
                let before_stop = reducer.view().stoppable();
                // Lets a save or queued restart wait time out.
                for effect in reducer.apply_tick(now) {
                    emit_effect(effect, &mut reducer, &snapshots, &shared, &mut out);
                }
                let after_stop = reducer.view().stoppable();
                if before_stop != after_stop {
                    out(Output::Running {
                        profile: reducer.view().running().map(str::to_owned),
                        can_stop: after_stop,
                    });
                    flush.get_or_insert(now);
                }
                if flush.is_some_and(|at| at <= now) {
                    flush = None;
                    out(Output::View(reducer.view().clone()));
                    if let Some(state) = tray.update(tray_state(reducer.view()), now) {
                        out(Output::Tray(state));
                    }
                }
                if let Some(state) = tray.poll(now) {
                    out(Output::Tray(state));
                }
                continue;
            }
        };
        let mut inputs = vec![input];
        if matches!(inputs[0], Input::Snapshot { .. }) {
            // Every event up to the snapshot's sequence is buffered already: apply those first.
            while let Some(Some(delivery)) = events.recv().now_or_never() {
                inputs.insert(inputs.len() - 1, Input::Delivery(delivery));
            }
        }
        for input in inputs {
            let started_run = match &input {
                Input::Delivery(Delivery::Event(e))
                    if matches!(e.kind, EventKind::RunStarted { .. }) =>
                {
                    e.run_id
                }
                _ => None,
            };
            let was_snapshot = matches!(input, Input::Snapshot { .. });
            observe_input(&input, &shared, &snapshots);
            let now = Instant::now();
            let before_run_id = reducer.view().run.as_ref().map(|r| r.run_id);
            let before = reducer.view().running().map(str::to_owned);
            let before_stop = reducer.view().stoppable();
            for effect in reducer.apply(input, now) {
                emit_effect(effect, &mut reducer, &snapshots, &shared, &mut out);
            }
            sync_run_names(&reducer, &shared, before_run_id, started_run, was_snapshot);
            let after = reducer.view().running().map(str::to_owned);
            let after_stop = reducer.view().stoppable();
            if before != after {
                running.send_replace(after.clone());
            }
            if before != after || before_stop != after_stop {
                out(Output::Running {
                    profile: after,
                    can_stop: after_stop,
                });
            }
        }
        flush.get_or_insert_with(|| Instant::now() + BATCH);
    }
}
