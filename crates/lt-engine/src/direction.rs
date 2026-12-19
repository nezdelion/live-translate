//! One translation direction: capture -> gate -> provider session -> speech output, with
//! reconnects, backoff and GoAway handover.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use lt_core::Credential;
use lt_core::api::{DirectionState, EventKind, RunId, TranscriptKind, Usage};
use lt_core::audio::{
    CHUNK_DURATION, Chunk, INPUT_BACKLOG_CHUNKS, INPUT_RATE, OUTPUT_BACKLOG_SAMPLES, OUTPUT_RATE,
    level_dbfs, seconds,
};
use lt_core::config::Provider;
use lt_core::gate::{Gate, GateAction, Reconnect};
use lt_core::ports::{CaptureEvent, CaptureStream, SpeechOutput};
use lt_core::provider::{
    Connected, ProviderError, ProviderKind, SessionConfig, SessionEvent, SessionEvents,
    TranslatorSession,
};
use tokio::sync::{Notify, mpsc, watch};
use tokio::time;

use crate::Publisher;

/// A session that ran this long resets the backoff.
const STABLE: Duration = Duration::from_secs(10);
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// Oldest audio admitted at send time (matches the 5 s input window).
const INPUT_WINDOW: Duration = Duration::from_secs(5);
/// Time from first unanswered loud chunk before translation counts as lost.
const UNANSWERED_DEADLINE: Duration = Duration::from_secs(4);
/// Minimum cumulative loud audio captured since last answer for unanswered speech to trigger.
const UNANSWERED_MIN_LOUD: Duration = Duration::from_secs(2);

pub(crate) type SharedOutput = Arc<Mutex<Box<dyn SpeechOutput>>>;

/// What a direction reports to the engine.
pub(crate) enum Note {
    Fatal {
        run_id: RunId,
        direction: String,
        generation: u64,
        key: String,
        error: ProviderError,
    },
    RouteChanged {
        run_id: RunId,
        direction: String,
        generation: u64,
    },
    PassthroughChanged {
        run_id: RunId,
        direction: String,
        generation: u64,
    },
}

#[derive(Default)]
struct Unanswered {
    first_loud: Option<Instant>,
    loud_total: Duration,
    lost: bool,
    last_answer_at: Option<Instant>,
}

/// State of a direction shared with the engine: usage, displayed state, current activity.
pub(crate) struct DirectionShared {
    pub id: String,
    pub generation: u64,
    pub key: String,
    pub run_id: RunId,
    notes: mpsc::UnboundedSender<Note>,
    stopped: AtomicBool,
    stop_notify: Notify,
    usage: Mutex<Usage>,
    status: Mutex<Status>,
    unanswered: Mutex<Unanswered>,
    deadline_notify: Notify,
    /// Resolved playback sink name when routed (for example the default sink).
    route: Mutex<Option<String>>,
    /// What the direction is doing, for the teardown report.
    pub activity: Mutex<&'static str>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Starting,
    Idle,
    Translating,
    Reconnecting,
}

struct Status {
    phase: Phase,
    source_down: Option<String>,
    output_down: Option<String>,
    loop_blocked: Option<String>,
}

impl Status {
    /// The displayed state and its reason: an unavailable source, then an unavailable output
    /// (playback down or feedback loop), override the phase.
    fn shown(&self) -> (DirectionState, Option<&str>) {
        match (
            &self.source_down,
            self.output_down.as_deref().or(self.loop_blocked.as_deref()),
        ) {
            (Some(why), _) => (DirectionState::SourceUnavailable, Some(why)),
            (None, Some(why)) => (DirectionState::OutputUnavailable, Some(why)),
            (None, None) => (
                match self.phase {
                    Phase::Starting => DirectionState::Starting,
                    Phase::Idle => DirectionState::Idle,
                    Phase::Translating => DirectionState::Translating,
                    Phase::Reconnecting => DirectionState::Reconnecting,
                },
                None,
            ),
        }
    }
}

fn state_loses_translation(state: DirectionState) -> bool {
    matches!(
        state,
        DirectionState::Error
            | DirectionState::SourceUnavailable
            | DirectionState::OutputUnavailable
            | DirectionState::Stopped
    )
}

impl DirectionShared {
    pub fn new(
        run_id: RunId,
        id: String,
        generation: u64,
        key: &str,
        notes: mpsc::UnboundedSender<Note>,
    ) -> Arc<Self> {
        Arc::new(Self {
            id,
            generation,
            key: key.to_owned(),
            run_id,
            notes,
            stopped: AtomicBool::new(false),
            stop_notify: Notify::new(),
            usage: Mutex::new(Usage::default()),
            status: Mutex::new(Status {
                phase: Phase::Starting,
                source_down: None,
                output_down: None,
                loop_blocked: None,
            }),
            unanswered: Mutex::new(Unanswered::default()),
            deadline_notify: Notify::new(),
            route: Mutex::new(None),
            activity: Mutex::new("start"),
        })
    }

    /// True when this direction cannot currently be heard as translation (error, unavailable
    /// source/output, stopped, or unanswered speech past the 4 s / 2 s loud threshold).
    pub fn is_translation_lost(&self) -> bool {
        state_loses_translation(self.state()) || self.unanswered.lock().expect("unanswered").lost
    }

    /// Records a loud captured chunk; returns whether the unanswered-speech timer needs arming.
    pub fn on_loud_chunk(&self, captured_at: Instant) {
        let mut notify_actor = false;
        let mut notify_timer = false;
        {
            let mut u = self.unanswered.lock().expect("unanswered");
            if !u.lost && u.last_answer_at.is_none_or(|ans| captured_at >= ans) {
                let first = *u.first_loud.get_or_insert(captured_at);
                u.loud_total += CHUNK_DURATION;
                if u.loud_total >= UNANSWERED_MIN_LOUD {
                    let deadline = first + UNANSWERED_DEADLINE;
                    if now() >= deadline {
                        u.lost = true;
                        notify_actor = true;
                    } else {
                        notify_timer = true;
                    }
                }
            }
        }
        if notify_timer {
            self.deadline_notify.notify_one();
        }
        if notify_actor {
            let _ = self.notes.send(Note::PassthroughChanged {
                run_id: self.run_id,
                direction: self.id.clone(),
                generation: self.generation,
            });
        }
    }

    /// Records non-empty translated audio received from the current provider session.
    pub fn on_translated_audio(&self) {
        let was_lost = {
            let mut u = self.unanswered.lock().expect("unanswered");
            let prev = u.lost;
            u.first_loud = None;
            u.loud_total = Duration::ZERO;
            u.lost = false;
            u.last_answer_at = Some(now());
            prev
        };
        self.deadline_notify.notify_one();
        if was_lost {
            let _ = self.notes.send(Note::PassthroughChanged {
                run_id: self.run_id,
                direction: self.id.clone(),
                generation: self.generation,
            });
        }
    }

    fn next_unanswered_deadline(&self) -> Option<Instant> {
        let u = self.unanswered.lock().expect("unanswered");
        if !u.lost && u.loud_total >= UNANSWERED_MIN_LOUD {
            u.first_loud.map(|t0| t0 + UNANSWERED_DEADLINE)
        } else {
            None
        }
    }

    fn fire_unanswered_if_due(&self) {
        let tripped = {
            let mut u = self.unanswered.lock().expect("unanswered");
            if !u.lost
                && u.loud_total >= UNANSWERED_MIN_LOUD
                && u.first_loud
                    .is_some_and(|t0| now() >= t0 + UNANSWERED_DEADLINE)
            {
                u.lost = true;
                true
            } else {
                false
            }
        };
        if tripped {
            let _ = self.notes.send(Note::PassthroughChanged {
                run_id: self.run_id,
                direction: self.id.clone(),
                generation: self.generation,
            });
        }
    }

    /// Stops sending and playing at once and returns the final usage.
    pub fn stop(&self) -> Usage {
        let usage = self.usage.lock().expect("usage");
        self.stopped.store(true, Ordering::Release);
        self.stop_notify.notify_waiters();
        *usage
    }

    pub fn stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    /// Publishes an event for this direction only if this generation has not been stopped,
    /// checked under the publisher's lock so stale events cannot land after `Off` or restart.
    pub fn publish(&self, events: &Publisher, kind: EventKind) {
        events.with_lock(|pub_guard| {
            if !self.stopped() {
                pub_guard.publish(Some(self.run_id), kind);
            }
        });
    }

    pub fn usage(&self) -> Usage {
        *self.usage.lock().expect("usage")
    }

    fn count(&self, add: impl FnOnce(&mut Usage)) {
        let mut usage = self.usage.lock().expect("usage");
        if !self.stopped() {
            add(&mut usage);
        }
    }

    pub fn state(&self) -> DirectionState {
        if self.stopped() {
            DirectionState::Stopped
        } else {
            self.status.lock().expect("status").shown().0
        }
    }

    /// True while this direction has an active translating session (even if output is down).
    pub fn is_translating(&self) -> bool {
        !self.stopped() && self.status.lock().expect("status").phase == Phase::Translating
    }

    /// Applies `change` and publishes the displayed state if it changed, under the
    /// publisher's synchronization lock so status snapshots agree with `seq`.
    fn update(&self, events: &Publisher, run_id: RunId, change: impl FnOnce(&mut Status)) {
        let mut passthrough_changed = false;
        events.with_lock(|pub_guard| {
            let mut status = self.status.lock().expect("status");
            let before = status.shown().0;
            change(&mut status);
            let (shown, detail) = status.shown();
            if shown != before && !self.stopped() {
                if state_loses_translation(before) != state_loses_translation(shown) {
                    passthrough_changed = true;
                }
                pub_guard.publish(
                    Some(run_id),
                    EventKind::State {
                        direction: self.id.clone(),
                        state: shown,
                        detail: detail.map(str::to_owned),
                    },
                );
            }
        });
        if passthrough_changed {
            let _ = self.notes.send(Note::PassthroughChanged {
                run_id,
                direction: self.id.clone(),
                generation: self.generation,
            });
        }
    }

    pub fn output_down(&self, events: &Publisher, run_id: RunId, why: Option<String>) {
        self.update(events, run_id, |s| s.output_down = why);
    }

    pub fn loop_blocked(&self, events: &Publisher, run_id: RunId, why: Option<String>) {
        self.update(events, run_id, |s| s.loop_blocked = why);
    }

    pub fn set_route(&self, name: String) -> bool {
        let mut route = self.route.lock().expect("route");
        if route.as_deref() == Some(name.as_str()) {
            false
        } else {
            *route = Some(name);
            true
        }
    }

    pub fn route(&self) -> Option<String> {
        self.route.lock().expect("route").clone()
    }
}

/// How to open sessions for a direction.
pub(crate) struct SessionSpec {
    pub kind: Arc<dyn ProviderKind>,
    pub provider: Provider,
    pub config: SessionConfig,
    pub key: Credential,
}

type Connecting = Pin<Box<dyn Future<Output = Result<Connected, ProviderError>> + Send>>;

struct Live {
    session: Box<dyn TranslatorSession>,
    events: Box<dyn SessionEvents>,
    since: Instant,
}

/// The current session of a direction.
enum Session {
    /// None; the next loud chunk opens one.
    Waiting,
    Connecting(Connecting),
    Live(Live),
    /// None until the next connect attempt at this instant.
    Backoff(time::Instant),
}

impl Session {
    async fn wake(&mut self) -> Wake {
        match self {
            Session::Waiting => std::future::pending().await,
            Session::Connecting(connecting) => Wake::Connected(connecting.await),
            Session::Live(live) => Wake::Session(live.events.next().await),
            Session::Backoff(at) => {
                time::sleep_until(*at).await;
                Wake::Retry
            }
        }
    }
}

/// An item held for replay after older draining sessions finish.
enum Held {
    Event(SessionEvent),
    /// Turn boundary left by a session that closed while an older session was still draining.
    EndTurn,
}

/// An old session after a GoAway, receiving until it ends.
struct Draining {
    _session: Box<dyn TranslatorSession>,
    events: Box<dyn SessionEvents>,
    /// Output events from this session held while an older session was draining ahead of it.
    held: VecDeque<Held>,
    /// This session's event stream has ended, waiting for older drains ahead of it to finish.
    closed: bool,
    /// A replacement failed to connect; its retry waits until this session is gone.
    retry: bool,
}

enum Out {
    Audio(Chunk),
    End,
}

enum Wake {
    Cancel,
    StopConnecting,
    Capture(Option<(Chunk, bool)>, Duration),
    Tick,
    Connected(Result<Connected, ProviderError>),
    Retry,
    Session(Option<Result<SessionEvent, ProviderError>>),
    Drain(usize, Option<Result<SessionEvent, ProviderError>>),
}

struct CaptureQueue {
    chunks: VecDeque<(Chunk, bool)>,
    dropped: Duration,
    closed: bool,
}

/// Bounded queue fed by the capture reader task so speech accounting and source availability
/// stay live even while provider sends or flushes are blocked.
struct CaptureInbox {
    queue: Mutex<CaptureQueue>,
    notify: Notify,
}

impl CaptureInbox {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            queue: Mutex::new(CaptureQueue {
                chunks: VecDeque::new(),
                dropped: Duration::ZERO,
                closed: false,
            }),
            notify: Notify::new(),
        })
    }

    fn push(&self, chunk: Chunk, loud: bool) {
        let mut q = self.queue.lock().expect("capture queue");
        if q.chunks.len() == INPUT_BACKLOG_CHUNKS {
            q.chunks.pop_front();
            q.dropped += CHUNK_DURATION;
        }
        q.chunks.push_back((chunk, loud));
        drop(q);
        self.notify.notify_one();
    }

    fn close(&self) {
        self.queue.lock().expect("capture queue").closed = true;
        self.notify.notify_one();
    }

    async fn next(&self) -> (Option<(Chunk, bool)>, Duration) {
        loop {
            let notified = self.notify.notified();
            {
                let mut q = self.queue.lock().expect("capture queue");
                if let Some(item) = q.chunks.pop_front() {
                    let dropped = std::mem::take(&mut q.dropped);
                    return (Some(item), dropped);
                }
                if q.closed {
                    let dropped = std::mem::take(&mut q.dropped);
                    return (None, dropped);
                }
            }
            notified.await;
        }
    }
}

pub(crate) struct Runner {
    pub run_id: RunId,
    pub shared: Arc<DirectionShared>,
    pub events: Arc<Publisher>,
    pub notes: mpsc::UnboundedSender<Note>,
    pub cancel: watch::Receiver<bool>,
    pub capture: Box<dyn CaptureStream>,
    pub output: Option<SharedOutput>,
    pub spec: Arc<SessionSpec>,
    pub gate_db: f64,
    pub gate: Gate,
}

struct DirectionCore {
    run_id: RunId,
    shared: Arc<DirectionShared>,
    events: Arc<Publisher>,
    notes: mpsc::UnboundedSender<Note>,
    cancel: watch::Receiver<bool>,
    output: Option<SharedOutput>,
    spec: Arc<SessionSpec>,
    gate: Gate,
}

impl DirectionCore {
    fn activity(&self, what: &'static str) {
        *self.shared.activity.lock().expect("activity") = what;
    }

    fn publish(&self, kind: EventKind) {
        self.shared.publish(&self.events, kind);
    }

    fn warn(&self, message: String) {
        self.publish(EventKind::Warning {
            direction: Some(self.shared.id.clone()),
            message,
        });
    }
}

/// Mutable loop state of a running direction.
struct Direction {
    r: DirectionCore,
    inbox: Arc<CaptureInbox>,
    capture_closed: bool,
    session: Session,
    /// Oldest-first draining sessions (at most 2: never more than two open sessions).
    draining: VecDeque<Draining>,
    /// A GoAway replacement was deferred because two sessions were already draining.
    defer_connect: bool,
    failures: u32,
    pending: VecDeque<Out>,
    /// Audio lost from `pending` since the last report.
    lost: Duration,
    /// Output events of the replacement session, held until all draining sessions have ended.
    held: VecDeque<Held>,
    turn: u64,
    done: bool,
}

/// Capture time scale of the gate: the tokio clock (paused in tests) as `std` instant.
fn now() -> Instant {
    time::Instant::now().into_std()
}

/// Delay before connect attempt `failures + 1`: 1 s doubling, +/-20 %, at most 30 s.
fn backoff(failures: u32) -> Duration {
    let base = Duration::from_secs(1u64 << failures.saturating_sub(1).min(5));
    base.mul_f64(0.8 + 0.4 * fastrand::f64()).min(MAX_BACKOFF)
}

fn spawn_capture_reader(
    run_id: RunId,
    gate_db: f64,
    mut capture: Box<dyn CaptureStream>,
    inbox: Arc<CaptureInbox>,
    shared: Arc<DirectionShared>,
    events: Arc<Publisher>,
    mut cancel: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let event = tokio::select! {
                biased;
                _ = cancel.changed() => break,
                event = capture.next() => event,
            };
            match event {
                None => {
                    inbox.close();
                    break;
                }
                Some(CaptureEvent::Chunk(chunk)) => {
                    let loud = level_dbfs(&chunk.pcm) > gate_db;
                    if loud {
                        shared.on_loud_chunk(chunk.captured_at);
                    }
                    inbox.push(chunk, loud);
                }
                Some(CaptureEvent::Dropped(lost)) => {
                    shared.publish(
                        &events,
                        EventKind::Warning {
                            direction: Some(shared.id.clone()),
                            message: format!(
                                "dropped {:.1} s of captured audio that could not be sent in time",
                                lost.as_secs_f64()
                            ),
                        },
                    );
                }
                Some(CaptureEvent::Unavailable(why)) => {
                    shared.update(&events, run_id, |s| s.source_down = Some(why));
                }
                Some(CaptureEvent::Available) => {
                    shared.update(&events, run_id, |s| s.source_down = None);
                }
            }
        }
    })
}

struct TaskGuard(Option<tokio::task::JoinHandle<()>>);

impl TaskGuard {
    async fn finish(mut self) {
        if let Some(task) = self.0.take() {
            task.abort();
            let _ = task.await;
        }
    }
}

impl Drop for TaskGuard {
    fn drop(&mut self) {
        if let Some(task) = self.0.take() {
            task.abort();
        }
    }
}

impl Runner {
    pub async fn run(self) {
        let Runner {
            run_id,
            shared,
            events,
            notes,
            cancel,
            capture,
            output,
            spec,
            gate_db,
            gate,
        } = self;
        let watcher = TaskGuard(Some({
            let shared = shared.clone();
            let mut cancel = cancel.clone();
            tokio::spawn(async move {
                loop {
                    let deadline = shared.next_unanswered_deadline();
                    match deadline {
                        Some(at) => {
                            let target = time::Instant::from_std(at);
                            tokio::select! {
                                biased;
                                _ = cancel.changed() => break,
                                () = time::sleep_until(target) => shared.fire_unanswered_if_due(),
                                () = shared.deadline_notify.notified() => {}
                            }
                        }
                        None => {
                            tokio::select! {
                                biased;
                                _ = cancel.changed() => break,
                                () = shared.deadline_notify.notified() => {}
                            }
                        }
                    }
                }
            })
        }));
        let inbox = CaptureInbox::new();
        let capture_task = TaskGuard(Some(spawn_capture_reader(
            run_id,
            gate_db,
            capture,
            inbox.clone(),
            shared.clone(),
            events.clone(),
            cancel.clone(),
        )));
        let mut direction = Direction {
            r: DirectionCore {
                run_id,
                shared,
                events,
                notes,
                cancel,
                output,
                spec,
                gate,
            },
            inbox,
            capture_closed: false,
            session: Session::Waiting,
            draining: VecDeque::new(),
            defer_connect: false,
            failures: 0,
            pending: VecDeque::new(),
            lost: Duration::ZERO,
            held: VecDeque::new(),
            turn: 0,
            done: false,
        };
        direction.run().await;
        direction.r.activity("capture close");
        capture_task.finish().await;
        watcher.finish().await;
        direction.r.activity("done");
    }
}

impl Direction {
    async fn run(&mut self) {
        self.phase(Phase::Idle);
        let mut tick = time::interval(CHUNK_DURATION);
        tick.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
        while !self.done {
            match self.wake(&mut tick).await {
                Wake::Cancel => break,
                Wake::StopConnecting => {
                    self.session = Session::Waiting;
                    self.pending.clear();
                    self.defer_connect = false;
                }
                Wake::Capture(item, dropped) => self.on_capture(item, dropped).await,
                Wake::Tick => {
                    let actions = self.r.gate.on_tick(now());
                    self.act(actions).await;
                }
                Wake::Connected(result) => self.on_connected(result).await,
                Wake::Retry => {
                    self.session = Session::Waiting;
                    if self.r.gate.on_session_ended(now()) == Reconnect::Now {
                        self.admit_connect(Phase::Reconnecting);
                    } else {
                        self.pending.clear();
                        self.phase(Phase::Idle);
                    }
                }
                Wake::Session(event) => self.on_session(event),
                Wake::Drain(index, event) => self.on_drain(index, event),
            }
        }
        if let Session::Live(mut live) = std::mem::replace(&mut self.session, Session::Waiting) {
            self.r.activity("session close");
            live.session.close().await;
        }
    }

    async fn wake(&mut self, tick: &mut time::Interval) -> Wake {
        let Self {
            r,
            inbox,
            capture_closed,
            session,
            draining,
            ..
        } = self;
        let connecting = matches!(session, Session::Connecting(_));
        let stop_notified = r.shared.stop_notify.notified();
        tokio::pin!(stop_notified);
        if connecting {
            stop_notified.as_mut().enable();
            if r.shared.stopped() {
                return Wake::StopConnecting;
            }
        }
        let has_drain = draining.iter().any(|d| !d.closed);
        tokio::select! {
            biased;
            _ = r.cancel.changed() => Wake::Cancel,
            () = &mut stop_notified, if connecting => Wake::StopConnecting,
            wake = session.wake() => wake,
            (index, event) = next_drain(draining), if has_drain => Wake::Drain(index, event),
            (item, dropped) = inbox.next(), if !*capture_closed => Wake::Capture(item, dropped),
            _ = tick.tick() => Wake::Tick,
        }
    }

    fn phase(&self, phase: Phase) {
        self.r
            .shared
            .update(&self.r.events, self.r.run_id, |s| s.phase = phase);
    }

    fn publish(&self, kind: EventKind) {
        self.r.publish(kind);
    }

    async fn on_capture(&mut self, item: Option<(Chunk, bool)>, dropped: Duration) {
        self.lost += dropped;
        match item {
            None => self.capture_closed = true,
            Some(_) if self.r.shared.stopped() => {}
            Some((chunk, loud)) => {
                let actions = self.r.gate.on_chunk(chunk, loud);
                self.act(actions).await;
            }
        }
    }

    async fn act(&mut self, actions: Vec<lt_core::gate::GateAction>) {
        for action in actions {
            match action {
                GateAction::Open => {
                    if matches!(self.session, Session::Waiting) {
                        self.admit_connect(Phase::Translating);
                    }
                }
                GateAction::Send(chunk) => self.send(Out::Audio(chunk)).await,
                GateAction::EndStream => self.send(Out::End).await,
                GateAction::IdleClose => self.idle_close().await,
            }
        }
    }

    fn admit_connect(&mut self, phase: Phase) {
        if self.r.shared.stopped() {
            self.session = Session::Waiting;
            return;
        }
        if self.draining.len() < 2 {
            self.connect(phase);
        } else {
            self.defer_connect = true;
            self.phase(phase);
        }
    }

    fn connect(&mut self, phase: Phase) {
        if self.r.shared.stopped() {
            return;
        }
        let spec = self.r.spec.clone();
        self.session = Session::Connecting(Box::pin(async move {
            spec.kind
                .connect(&spec.provider, &spec.config, &spec.key)
                .await
        }));
        self.r.activity("connect");
        self.phase(phase);
    }

    async fn idle_close(&mut self) {
        self.pending.clear();
        self.failures = 0;
        self.defer_connect = false;
        for drain in &mut self.draining {
            drain.retry = false;
        }
        if let Session::Live(mut live) = std::mem::replace(&mut self.session, Session::Waiting) {
            self.seal_generation();
            self.r.activity("session close");
            live.session.close().await;
        }
        self.r.activity("idle");
        self.phase(Phase::Idle);
    }

    async fn send(&mut self, out: Out) {
        if self.pending.len() == INPUT_BACKLOG_CHUNKS
            && let Some(Out::Audio(_)) = self.pending.pop_front()
        {
            self.lost += CHUNK_DURATION;
        }
        self.pending.push_back(out);
        self.flush().await;
    }

    /// Sends what waits, in capture order, to a live session while it takes it.
    async fn flush(&mut self) {
        let Session::Live(live) = &mut self.session else {
            return;
        };
        while let Some(out) = self.pending.pop_front() {
            if self.r.shared.stopped() {
                return;
            }
            if let Out::Audio(chunk) = &out
                && now().saturating_duration_since(chunk.captured_at) > INPUT_WINDOW
            {
                self.lost += CHUNK_DURATION;
                continue;
            }
            if !self.lost.is_zero() {
                let lost = std::mem::take(&mut self.lost);
                self.r.warn(format!(
                    "dropped {:.1} s of audio captured while no session was ready",
                    lost.as_secs_f64()
                ));
            }
            self.r.activity("send");
            let sent = match &out {
                Out::Audio(chunk) => live.session.send_audio(&chunk.pcm).await,
                Out::End => live.session.end_stream().await,
            };
            self.r.activity("translate");
            match sent {
                Ok(()) => {
                    if let Out::Audio(chunk) = out {
                        let secs = seconds(chunk.pcm.len(), INPUT_RATE);
                        self.r.shared.count(|u| u.sent += secs);
                    }
                }
                Err(error) => return self.ended(Some(&error)),
            }
        }
        if !self.lost.is_zero() {
            let lost = std::mem::take(&mut self.lost);
            self.r.warn(format!(
                "dropped {:.1} s of audio captured while no session was ready",
                lost.as_secs_f64()
            ));
        }
    }

    async fn on_connected(&mut self, result: Result<Connected, ProviderError>) {
        self.session = Session::Waiting;
        if self.r.shared.stopped() {
            if let Ok(mut connected) = result {
                self.r.activity("session close");
                connected.session.close().await;
            }
            return;
        }
        match result {
            Ok(connected) => {
                self.session = Session::Live(Live {
                    session: connected.session,
                    events: connected.events,
                    since: now(),
                });
                self.r.activity("translate");
                self.phase(Phase::Translating);
                // Drain events already queued from the setup acknowledgement (for example
                // a coalesced GoAway) before releasing buffered input to this session.
                while !self.done {
                    let next = {
                        let Session::Live(live) = &mut self.session else {
                            break;
                        };
                        let mut fut = live.events.next();
                        let mut cx = Context::from_waker(Waker::noop());
                        match fut.as_mut().poll(&mut cx) {
                            Poll::Ready(event) => Some(event),
                            Poll::Pending => None,
                        }
                    };
                    let Some(event) = next else {
                        break;
                    };
                    self.on_session(event);
                }
                if !self.done {
                    self.flush().await;
                }
            }
            Err(error) if error.kind.is_fatal() => self.fatal(error),
            Err(error) => {
                self.r.warn(format!("connecting failed: {error}"));
                self.failures += 1;
                if let Some(draining) = self.draining.front_mut() {
                    // Never more than two sessions: retry once the old one is gone.
                    draining.retry = true;
                } else {
                    self.session = Session::Backoff(time::Instant::now() + backoff(self.failures));
                }
                self.phase(Phase::Reconnecting);
            }
        }
    }

    fn count_received(&self, event: &SessionEvent) {
        if let SessionEvent::Audio(pcm) = event {
            let secs = seconds(pcm.len(), OUTPUT_RATE);
            self.r.shared.count(|u| u.received += secs);
        }
    }

    fn on_session(&mut self, event: Option<Result<SessionEvent, ProviderError>>) {
        match event {
            Some(Ok(SessionEvent::GoAway)) => {
                let Session::Live(live) = std::mem::replace(&mut self.session, Session::Waiting)
                else {
                    unreachable!("session events come from a live session");
                };
                if now().saturating_duration_since(live.since) >= STABLE {
                    self.failures = 0;
                }
                self.draining.push_back(Draining {
                    _session: live.session,
                    events: live.events,
                    held: std::mem::take(&mut self.held),
                    closed: false,
                    retry: false,
                });
                self.phase(Phase::Reconnecting);
                if self.r.gate.on_session_ended(now()) == Reconnect::Now {
                    self.admit_connect(Phase::Reconnecting);
                } else {
                    self.pending.clear();
                    self.phase(Phase::Idle);
                }
            }
            Some(Ok(event)) => {
                if matches!(&event, SessionEvent::Audio(pcm) if !pcm.is_empty()) {
                    self.r.shared.on_translated_audio();
                }
                self.count_received(&event);
                let hold = !self.draining.is_empty();
                self.on_event(event, hold);
            }
            Some(Err(error)) => self.ended(Some(&error)),
            None => self.ended(None),
        }
    }

    fn on_drain(&mut self, index: usize, event: Option<Result<SessionEvent, ProviderError>>) {
        match event {
            Some(Ok(event)) => {
                self.count_received(&event);
                if index == 0 {
                    self.on_event(event, false);
                } else {
                    self.on_held_event(index, event);
                }
            }
            Some(Err(error)) if error.kind.is_fatal() => self.fatal(error),
            Some(Err(_)) | None => {
                if index > 0 {
                    if let Some(d) = self.draining.get_mut(index) {
                        d.closed = true;
                    }
                    return;
                }
                let mut retry = false;
                if let Some(finished) = self.draining.pop_front() {
                    retry |= finished.retry;
                    self.end_turn();
                }
                while let Some(front) = self.draining.front_mut() {
                    let held = std::mem::take(&mut front.held);
                    let closed = front.closed;
                    self.replay_held(held);
                    if closed {
                        let finished = self.draining.pop_front().expect("front exists");
                        retry |= finished.retry;
                        self.end_turn();
                    } else {
                        break;
                    }
                }
                if self.draining.is_empty() {
                    let held = std::mem::take(&mut self.held);
                    self.replay_held(held);
                }
                if self.defer_connect
                    && self.draining.len() < 2
                    && matches!(self.session, Session::Waiting)
                {
                    self.defer_connect = false;
                    if self.r.gate.on_session_ended(now()) == Reconnect::Now {
                        self.connect(Phase::Reconnecting);
                    } else {
                        self.pending.clear();
                        self.phase(Phase::Idle);
                    }
                } else if retry
                    && self.draining.is_empty()
                    && matches!(self.session, Session::Waiting)
                {
                    if self.r.gate.on_session_ended(now()) == Reconnect::Now {
                        self.session =
                            Session::Backoff(time::Instant::now() + backoff(self.failures));
                    } else {
                        self.pending.clear();
                        self.phase(Phase::Idle);
                    }
                }
            }
        }
    }

    /// The current session ended by itself (closed, dropped, failed).
    fn ended(&mut self, error: Option<&ProviderError>) {
        if let Some(error) = error {
            if error.kind.is_fatal() {
                return self.fatal(error.clone());
            }
            self.r.warn(format!("session ended: {error}"));
        }
        let Session::Live(live) = std::mem::replace(&mut self.session, Session::Waiting) else {
            unreachable!("only a live session ends");
        };
        self.seal_generation();
        let stable = now().saturating_duration_since(live.since) >= STABLE;
        if stable {
            self.failures = 0;
        } else {
            if error.is_none() {
                self.r
                    .warn("session ended: closed by the service shortly after setup".to_owned());
            }
            self.failures += 1;
        }
        match self.r.gate.on_session_ended(now()) {
            Reconnect::Now if self.failures == 0 => {
                self.admit_connect(Phase::Reconnecting);
            }
            Reconnect::Now => {
                self.session = Session::Backoff(time::Instant::now() + backoff(self.failures));
                self.phase(Phase::Reconnecting);
            }
            Reconnect::WaitForSound => {
                self.pending.clear();
                self.phase(Phase::Idle);
            }
        }
    }

    fn fatal(&mut self, error: ProviderError) {
        let _ = self.r.notes.send(Note::Fatal {
            run_id: self.r.run_id,
            direction: self.r.shared.id.clone(),
            generation: self.r.shared.generation,
            key: self.r.shared.key.clone(),
            error,
        });
        self.done = true;
    }

    /// Handles an event of the session whose output plays now, or holds it.
    fn on_event(&mut self, event: SessionEvent, hold: bool) {
        let id = self.r.shared.id.clone();
        match event {
            SessionEvent::Heard(text) => self.publish(EventKind::Transcript {
                direction: id,
                kind: TranscriptKind::Heard,
                text,
            }),
            SessionEvent::Said(text) => self.publish(EventKind::Transcript {
                direction: id,
                kind: TranscriptKind::Said,
                text,
            }),
            SessionEvent::Warning(message) => self.r.warn(message),
            SessionEvent::GoAway => {}
            event if hold => self.hold(event),
            SessionEvent::Audio(pcm) => {
                if !pcm.is_empty()
                    && let Some(output) = &self.r.output
                    && !self.r.shared.stopped()
                {
                    output.lock().expect("output").push(self.turn, &pcm);
                }
            }
            SessionEvent::TurnComplete => {
                self.end_turn();
                self.publish(EventKind::TurnEnd { direction: id });
            }
            SessionEvent::Interrupted => {
                if let Some(output) = &self.r.output {
                    output.lock().expect("output").cancel_turn(self.turn);
                }
                self.turn += 1;
            }
        }
    }

    fn end_turn(&mut self) {
        if let Some(output) = &self.r.output {
            output.lock().expect("output").end_turn(self.turn);
        }
        self.turn += 1;
    }

    fn seal_generation(&mut self) {
        if self.draining.is_empty() {
            self.end_turn();
        } else if !self.held.is_empty() {
            self.held.push_back(Held::EndTurn);
        }
    }

    fn replay_held(&mut self, held: VecDeque<Held>) {
        for item in held {
            match item {
                Held::Event(event) => self.on_event(event, false),
                Held::EndTurn => self.end_turn(),
            }
        }
    }

    /// Handles an event from a newer draining session (`index > 0`), publishing transcripts
    /// immediately and holding audio/turn events in that session's own queue.
    fn on_held_event(&mut self, index: usize, event: SessionEvent) {
        let id = self.r.shared.id.clone();
        match event {
            SessionEvent::Heard(text) => self.publish(EventKind::Transcript {
                direction: id,
                kind: TranscriptKind::Heard,
                text,
            }),
            SessionEvent::Said(text) => self.publish(EventKind::Transcript {
                direction: id,
                kind: TranscriptKind::Said,
                text,
            }),
            SessionEvent::Warning(message) => self.r.warn(message),
            SessionEvent::GoAway => {}
            other => {
                let backlog = self
                    .r
                    .output
                    .as_ref()
                    .map_or(Duration::ZERO, |o| o.lock().expect("output").backlog());
                let room = OUTPUT_BACKLOG_SAMPLES
                    .saturating_sub((backlog.as_secs_f64() * f64::from(OUTPUT_RATE)) as usize);
                if let Some(drain) = self.draining.get_mut(index) {
                    let dropped = push_held(&mut drain.held, other, room);
                    if dropped > 0 {
                        self.r.warn(format!(
                            "dropped {:.1} s of translated audio over the output capacity",
                            seconds(dropped, OUTPUT_RATE)
                        ));
                    }
                }
            }
        }
    }

    /// Holds replacement output during a drain; held audio counts toward the output capacity.
    fn hold(&mut self, event: SessionEvent) {
        let backlog = self
            .r
            .output
            .as_ref()
            .map_or(Duration::ZERO, |o| o.lock().expect("output").backlog());
        let room = OUTPUT_BACKLOG_SAMPLES
            .saturating_sub((backlog.as_secs_f64() * f64::from(OUTPUT_RATE)) as usize);
        let dropped = push_held(&mut self.held, event, room);
        if dropped > 0 {
            self.r.warn(format!(
                "dropped {:.1} s of translated audio over the output capacity",
                seconds(dropped, OUTPUT_RATE)
            ));
        }
    }
}

fn push_held(queue: &mut VecDeque<Held>, event: SessionEvent, room: usize) -> usize {
    queue.push_back(Held::Event(event));
    let held = |q: &VecDeque<Held>| {
        q.iter()
            .map(|e| match e {
                Held::Event(SessionEvent::Audio(pcm)) => pcm.len(),
                _ => 0,
            })
            .sum::<usize>()
    };
    let mut dropped = 0;
    while held(queue) > room {
        let Some(index) = queue
            .iter()
            .position(|e| matches!(e, Held::Event(SessionEvent::Audio(_))))
        else {
            break;
        };
        if let Some(Held::Event(SessionEvent::Audio(pcm))) = queue.remove(index) {
            dropped += pcm.len();
        }
    }
    dropped
}

/// Polls the open draining sessions (at most two), returning the index and event of whichever
/// produces an event first.
async fn next_drain(
    draining: &mut VecDeque<Draining>,
) -> (usize, Option<Result<SessionEvent, ProviderError>>) {
    let (first, second) = draining.as_mut_slices();
    let (d0, d1) = match (first.split_first_mut(), second.split_first_mut()) {
        (Some((a, rest)), _) => (Some(a), rest.first_mut().or_else(|| second.first_mut())),
        (None, Some((a, rest))) => (Some(a), rest.first_mut()),
        (None, None) => (None, None),
    };
    let p0 = d0.as_ref().is_some_and(|d| !d.closed);
    let p1 = d1.as_ref().is_some_and(|d| !d.closed);
    tokio::select! {
        biased;
        event = async { d0.expect("d0").events.next().await }, if p0 => (0, event),
        event = async { d1.expect("d1").events.next().await }, if p1 => (1, event),
    }
}
