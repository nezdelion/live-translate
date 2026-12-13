//! Event reducer: applies engine deliveries, status snapshots and dispatcher replies strictly
//! in order and owns the run view state.

use std::collections::BTreeMap;
use std::time::Duration;

use lt_engine::api::{
    ApiError, Delivery, DirectionState, DirectionUsage, Event, EventKind, Outcome, RunEnd, RunId,
    Status,
};
use tokio::time::Instant;

use super::run_control::{RunReply, Source};
use super::transcripts::Transcripts;

/// How long a save of the running profile waits for the restart result.
pub const SAVE_WAIT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq)]
pub struct DirectionView {
    pub label: char,
    pub state: DirectionState,
    pub detail: Option<String>,
    pub usage: Option<DirectionUsage>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RunState {
    pub run_id: RunId,
    pub profile: Option<String>,
    /// `RunStarted` was seen: the profile is marked as running.
    pub started: bool,
    pub directions: Vec<DirectionView>,
}

/// How a run ended, with the name of the profile it ran.
#[derive(Debug, Clone, PartialEq)]
pub struct Ended {
    pub profile: Option<String>,
    pub end: RunEnd,
}

/// A failed start or a fatal outcome, kept until the next start or opening settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunError {
    pub profile: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunView {
    pub run: Option<RunState>,
    /// A Start was issued and has not yet produced `RunStarted`, `RunEnded`, or failure.
    pub pending: bool,
    pub last_end: Option<Ended>,
    pub error: Option<RunError>,
    /// The tray error indicator was acknowledged by opening Settings; Run still shows `error`.
    pub error_acked: bool,
    pub transcripts: Transcripts,
    pub warning: Option<String>,
}

impl RunView {
    /// The profile marked as running.
    pub fn running(&self) -> Option<&str> {
        self.run
            .as_ref()
            .filter(|r| r.started)
            .and_then(|r| r.profile.as_deref())
    }

    /// Whether Stop can be issued (a run is active, starting, or preparing).
    pub fn stoppable(&self) -> bool {
        self.pending || self.run.is_some()
    }
}

/// Result of saving changes to a profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveOutcome {
    /// The profile was not running.
    Saved,
    Restarted,
    SavedButStopped(String),
    SavedWithoutRestart,
    /// Events were missed or no result came in time.
    Unknown,
}

impl SaveOutcome {
    pub fn message(&self) -> String {
        match self {
            Self::Saved | Self::SavedWithoutRestart => "Saved.".into(),
            Self::Restarted => "Saved; the profile restarted with the new settings.".into(),
            Self::SavedButStopped(error) => format!("Settings saved, profile stopped: {error}"),
            Self::Unknown => "Saved; the restart result is unknown (see the Run page).".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    Delivery(Delivery),
    /// A status snapshot; `generation` is taken when it was requested.
    Snapshot {
        generation: u64,
        status: Status,
    },
    Run(RunReply),
    /// A save of `profile` (renamed to `renamed`) is about to be sent; `restart` when the
    /// engine restarts the profile if it runs.
    SaveBegin {
        id: u64,
        profile: String,
        renamed: Option<String>,
        restart: bool,
    },
    /// The save call returned (`true`: succeeded).
    SaveReturned(bool),
    SettingsOpened,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// Events were lost: request a snapshot.
    Resync,
    /// A run ended; raised once per run id.
    Ended(Ended),
    StartFailed {
        profile: Option<String>,
        source: Source,
        error: ApiError,
    },
    Saved(SaveOutcome),
}

struct SaveWatch {
    id: u64,
    old_profile: String,
    profile: String,
    /// Run of the profile when the save began.
    old: Option<RunId>,
    restart: bool,
    ended: bool,
    deadline: Instant,
}

struct QueuedRestart {
    old: RunId,
    profile: String,
    ended: bool,
    deadline: Instant,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum StartErrorSource {
    #[default]
    None,
    FromEvent,
    FromReply,
    SuppressEvent,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingStart {
    /// Latest user Start was issued; waiting for its typed reply (`Started` or `Failed`).
    AwaitingReply,
    /// Latest user Start returned `Ok(run_id)`; waiting for that run to be observed or end.
    Confirmed(RunId),
}

#[derive(Default)]
pub struct Reducer {
    view: RunView,
    /// Latest event sequence reflected in the view.
    seq: u64,
    /// Latest `EventKind::Usage` sequence applied for the current run.
    usage_seq: u64,
    /// Generation of the latest applied snapshot.
    snapshot: u64,
    /// Highest run id seen; older runs never come back.
    max_id: RunId,
    /// Highest run id whose outcome was handled.
    handled: RunId,
    /// Latest user Start still waiting for its reply or first observation.
    pending_start: Option<PendingStart>,
    /// A `Lagged` arrived and any direction first appearing in the next snapshot still needs a gap marker.
    pending_gap: bool,
    start_error: StartErrorSource,
    names: BTreeMap<RunId, Option<String>>,
    save: Option<SaveWatch>,
    queued_restart: Option<QueuedRestart>,
    last_resolved_save: Option<u64>,
}

impl Reducer {
    pub fn view(&self) -> &RunView {
        &self.view
    }

    /// Highest run id whose `RunEnded` outcome has been handled.
    pub fn handled_id(&self) -> RunId {
        self.handled
    }

    /// Id of the save watch that most recently resolved into `Effect::Saved`.
    pub fn take_resolved_save(&mut self) -> Option<u64> {
        self.last_resolved_save.take()
    }

    /// When a pending save result or queued restart wait times out.
    pub fn deadline(&self) -> Option<Instant> {
        [
            self.save.as_ref().map(|s| s.deadline),
            self.queued_restart.as_ref().map(|q| q.deadline),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    pub fn apply(&mut self, input: Input, now: Instant) -> Vec<Effect> {
        let mut effects = Vec::new();
        match input {
            Input::Delivery(Delivery::Event(event)) => self.event(event, &mut effects),
            Input::Delivery(Delivery::Lagged(_)) => {
                if let Some(run) = &self.view.run {
                    for d in &run.directions {
                        self.view.transcripts.ensure(d.label);
                    }
                }
                self.view.transcripts.gap();
                self.pending_gap = true;
                self.queued_restart = None;
                self.resolve(SaveOutcome::Unknown, &mut effects);
                self.sync_pending();
                effects.push(Effect::Resync);
            }
            Input::Snapshot { generation, status } => {
                self.snapshot(generation, status, &mut effects);
            }
            Input::Run(reply) => self.apply_run(reply, &mut effects),
            Input::SaveBegin {
                id,
                profile,
                renamed,
                restart,
            } => {
                let (old, ended) = self
                    .view
                    .run
                    .as_ref()
                    .filter(|r| r.started && r.profile.as_deref() == Some(profile.as_str()))
                    .map(|r| (Some(r.run_id), false))
                    .or_else(|| {
                        self.save
                            .as_ref()
                            .filter(|w| {
                                w.old.is_some()
                                    && w.restart
                                    && (w.profile == profile || w.old_profile == profile)
                            })
                            .map(|w| (w.old, w.ended))
                    })
                    .or_else(|| {
                        self.queued_restart
                            .as_ref()
                            .filter(|q| q.profile == profile)
                            .map(|q| (Some(q.old), q.ended))
                    })
                    .unwrap_or((None, false));
                self.save = Some(SaveWatch {
                    id,
                    old_profile: profile.clone(),
                    profile: renamed.unwrap_or(profile),
                    old,
                    restart,
                    ended,
                    deadline: now + SAVE_WAIT,
                });
                self.sync_pending();
            }
            Input::SaveReturned(ok) => {
                match &self.save {
                    Some(_) if !ok => self.save = None,
                    Some(watch) if watch.old.is_none() => {
                        self.resolve(SaveOutcome::Saved, &mut effects);
                    }
                    Some(watch) if !watch.restart => {
                        self.resolve(SaveOutcome::SavedWithoutRestart, &mut effects);
                    }
                    Some(watch) => {
                        if let Some(old) = watch.old {
                            self.queued_restart = Some(QueuedRestart {
                                old,
                                profile: watch.profile.clone(),
                                ended: watch.ended,
                                deadline: watch.deadline,
                            });
                        }
                    }
                    None => {}
                }
                self.sync_pending();
            }
            Input::SettingsOpened => self.view.error_acked = true,
        }
        effects.extend(self.apply_tick(now));
        effects
    }

    /// Times out a save or queued restart that waited too long for its result.
    pub fn apply_tick(&mut self, now: Instant) -> Vec<Effect> {
        let mut effects = Vec::new();
        if self.save.as_ref().is_some_and(|s| now >= s.deadline) {
            self.queued_restart = None;
            self.resolve(SaveOutcome::Unknown, &mut effects);
        }
        if self
            .queued_restart
            .as_ref()
            .is_some_and(|q| now >= q.deadline)
        {
            self.queued_restart = None;
            self.sync_pending();
        }
        effects
    }

    fn sync_pending(&mut self) {
        let save_restarting = self
            .save
            .as_ref()
            .is_some_and(|w| w.old.is_some() && w.restart);
        self.view.pending =
            self.pending_start.is_some() || save_restarting || self.queued_restart.is_some();
    }

    fn clear_queued_restart_for(&mut self, run_id: RunId) {
        if self.queued_restart.as_ref().is_some_and(|q| run_id > q.old) {
            self.queued_restart = None;
            self.sync_pending();
        }
    }

    fn clear_confirmed_pending(&mut self, run_id: RunId) {
        if matches!(self.pending_start, Some(PendingStart::Confirmed(id)) if run_id >= id) {
            self.pending_start = None;
        }
        self.sync_pending();
    }

    fn apply_run(&mut self, reply: RunReply, effects: &mut Vec<Effect>) {
        match reply {
            RunReply::Issued { start } => {
                self.save = None;
                self.queued_restart = None;
                self.pending_start = start.then_some(PendingStart::AwaitingReply);
                self.sync_pending();
                if start {
                    self.view.error = None;
                    self.view.error_acked = false;
                    self.start_error = StartErrorSource::None;
                }
            }
            RunReply::Started(run_id) => {
                if matches!(self.pending_start, Some(PendingStart::AwaitingReply)) {
                    if self.handled >= run_id
                        || self
                            .view
                            .run
                            .as_ref()
                            .is_some_and(|r| r.run_id == run_id && r.started)
                    {
                        self.pending_start = None;
                    } else {
                        self.pending_start = Some(PendingStart::Confirmed(run_id));
                    }
                    self.sync_pending();
                }
            }
            RunReply::Stopped => {
                self.pending_start = None;
                self.queued_restart = None;
                self.sync_pending();
                effects.push(Effect::Resync);
            }
            // Auto-start without a last profile stays stopped silently.
            RunReply::Failed {
                source: Source::AutoStart,
                error: ApiError::NoDefaultProfile { .. },
                ..
            } => {
                self.pending_start = None;
                self.sync_pending();
                if self.start_error == StartErrorSource::FromEvent {
                    self.view.error = None;
                    self.view.error_acked = false;
                    self.start_error = StartErrorSource::None;
                } else {
                    self.start_error = StartErrorSource::SuppressEvent;
                }
            }
            RunReply::Failed {
                profile,
                source,
                error,
            } => {
                self.pending_start = None;
                self.sync_pending();
                self.view.error = Some(RunError {
                    profile: profile.clone(),
                    message: error.to_string(),
                });
                self.view.error_acked = false;
                self.start_error = StartErrorSource::FromReply;
                effects.push(Effect::StartFailed {
                    profile,
                    source,
                    error,
                });
            }
        }
    }

    fn resolve(&mut self, outcome: SaveOutcome, effects: &mut Vec<Effect>) {
        if let Some(watch) = self.save.take() {
            self.last_resolved_save = Some(watch.id);
            self.sync_pending();
            effects.push(Effect::Saved(outcome));
        }
    }

    /// The current run, or a new one for a newer run id; `None` for events of older runs.
    fn run_mut(&mut self, id: RunId) -> Option<&mut RunState> {
        if id > self.max_id {
            self.max_id = id;
            self.usage_seq = 0;
            self.pending_gap = false;
            self.view.transcripts = Transcripts::default();
            self.view.run = Some(RunState {
                run_id: id,
                profile: self.names.get(&id).cloned().flatten(),
                started: false,
                directions: Vec::new(),
            });
        }
        self.view.run.as_mut().filter(|r| r.run_id == id)
    }

    fn event(&mut self, event: Event, effects: &mut Vec<Effect>) {
        if event.seq <= self.seq {
            return; // already reflected in a newer snapshot
        }
        self.seq = event.seq;
        self.watch(&event, effects);
        let Some(id) = event.run_id else {
            if let EventKind::Warning { message, .. } = event.kind {
                self.view.warning = Some(message);
            }
            return;
        };
        match event.kind {
            EventKind::RunStarted { profile } => {
                self.names.insert(id, profile.clone());
                self.clear_confirmed_pending(id);
                self.clear_queued_restart_for(id);
                if let Some(run) = self.run_mut(id) {
                    run.profile = profile;
                    run.started = true;
                    self.view.error = None;
                    self.view.error_acked = false;
                    self.start_error = StartErrorSource::None;
                }
            }
            EventKind::State {
                direction,
                state,
                detail,
            } => {
                if let Some(run) = self.run_mut(id) {
                    match run.directions.iter_mut().find(|d| d.label == direction) {
                        Some(d) => (d.state, d.detail) = (state, detail),
                        None => run.directions.push(DirectionView {
                            label: direction,
                            state,
                            detail,
                            usage: None,
                        }),
                    }
                }
            }
            EventKind::Transcript {
                direction,
                kind,
                text,
            } => {
                if self.run_mut(id).is_some() {
                    self.view.transcripts.fragment(direction, kind, &text);
                }
            }
            EventKind::TurnEnd { direction } => {
                if self.run_mut(id).is_some() {
                    self.view.transcripts.turn_end(direction);
                }
            }
            EventKind::Usage { usage } => {
                if let Some(run) = self.run_mut(id) {
                    set_usage(run, usage);
                    self.usage_seq = event.seq;
                }
            }
            EventKind::Warning { message, .. } => self.view.warning = Some(message),
            EventKind::Error { message, .. } => {
                // A failed start; errors of a running run end it with a fatal outcome.
                self.clear_queued_restart_for(id);
                if self.run_mut(id).is_some_and(|r| !r.started) {
                    self.names.remove(&id);
                    self.clear_confirmed_pending(id);
                    self.view.run = None;
                    if self.pending_start.is_some() {
                        // A user Start is awaiting its typed reply; do not let an earlier
                        // or pre-reply error event clobber its state or flash an error.
                    } else if self.start_error == StartErrorSource::SuppressEvent {
                        self.start_error = StartErrorSource::None;
                    } else if !(self.start_error == StartErrorSource::FromReply
                        && self.view.error.is_some())
                    {
                        self.view.error = Some(RunError {
                            profile: None,
                            message,
                        });
                        self.view.error_acked = false;
                        self.start_error = StartErrorSource::FromEvent;
                    }
                }
            }
            EventKind::RunEnded(end) => self.end(end, effects),
        }
    }

    /// Follows the restart of a saved running profile.
    fn watch(&mut self, event: &Event, effects: &mut Vec<Effect>) {
        let Some(watch) = &mut self.save else {
            if let EventKind::RunEnded(end) = &event.kind
                && let Some(q) = &mut self.queued_restart
                && end.run_id == q.old
            {
                q.ended = true;
            }
            return;
        };
        let (Some(old), true) = (watch.old, watch.restart) else {
            return;
        };
        let newer = event.run_id.is_some_and(|id| id > old);
        let outcome = match &event.kind {
            EventKind::RunEnded(end) if end.run_id == old => {
                watch.ended = true;
                if let Some(q) = &mut self.queued_restart
                    && end.run_id == q.old
                {
                    q.ended = true;
                }
                None
            }
            EventKind::RunStarted { profile }
                if newer
                    && (*profile == Some(watch.profile.clone())
                        || *profile == Some(watch.old_profile.clone())) =>
            {
                Some(SaveOutcome::Restarted)
            }
            EventKind::Error { message, .. } if newer && watch.ended => {
                Some(SaveOutcome::SavedButStopped(message.clone()))
            }
            _ => None,
        };
        if let Some(outcome) = outcome {
            self.resolve(outcome, effects);
        }
    }

    fn end(&mut self, end: RunEnd, effects: &mut Vec<Effect>) {
        if end.run_id <= self.handled {
            return;
        }
        self.handled = end.run_id;
        self.max_id = self.max_id.max(end.run_id);
        self.clear_queued_restart_for(end.run_id);
        let profile = self.names.get(&end.run_id).cloned().flatten();
        self.names.retain(|&id, _| id > end.run_id);
        if self
            .view
            .run
            .as_ref()
            .is_some_and(|r| r.run_id == end.run_id)
        {
            self.clear_confirmed_pending(end.run_id);
            self.view.run = None;
        }
        if let Outcome::Fatal(fatal) = &end.outcome {
            self.view.error = Some(RunError {
                profile: profile.clone(),
                message: fatal.message.clone(),
            });
            self.view.error_acked = false;
            self.start_error = StartErrorSource::None;
        }
        let ended = Ended { profile, end };
        self.view.last_end = Some(ended.clone());
        effects.push(Effect::Ended(ended));
    }

    #[allow(clippy::too_many_lines)]
    fn snapshot(&mut self, generation: u64, status: Status, effects: &mut Vec<Effect>) {
        if generation <= self.snapshot {
            return; // a newer snapshot was applied
        }
        self.snapshot = generation;
        if status.seq < self.seq {
            // Older than applied events: only what changes without events (renames, prices),
            // without reverting usage from a newer Usage event.
            if let (Some(run), Some(snap)) = (&mut self.view.run, status.run)
                && run.run_id == snap.run_id
            {
                run.profile = snap.profile;
                if status.seq >= self.usage_seq {
                    set_usage(run, snap.directions.into_iter().map(|d| d.usage).collect());
                } else {
                    for d in snap.directions {
                        if let Some(dir) =
                            run.directions.iter_mut().find(|x| x.label == d.direction)
                            && dir.usage.is_none()
                        {
                            dir.usage = Some(d.usage);
                        }
                    }
                }
            }
            return;
        }
        self.seq = status.seq;
        if let Some(end) = status.last_outcome {
            self.end(end, effects);
        }
        let Some(snap) = status.run else {
            if let Some(prev) = self.view.run.take()
                && prev.run_id > self.handled
            {
                self.names.remove(&prev.run_id);
            }
            self.pending_gap = false;
            return;
        };
        self.names
            .entry(snap.run_id)
            .or_insert_with(|| snap.profile.clone());
        self.clear_confirmed_pending(snap.run_id);
        self.clear_queued_restart_for(snap.run_id);
        let any_running = snap
            .directions
            .iter()
            .any(|d| !matches!(d.state, DirectionState::Starting | DirectionState::Stopped));
        let started = any_running
            || match self.run_mut(snap.run_id) {
                Some(run) if run.started || !run.directions.is_empty() => run.started,
                // First seen in a snapshot (after missed events): assume it runs.
                _ => true,
            };
        let had_gap = std::mem::take(&mut self.pending_gap);
        if had_gap {
            for d in &snap.directions {
                if !self.view.transcripts.0.contains_key(&d.direction) {
                    self.view.transcripts.ensure(d.direction);
                    if let Some(lines) = self.view.transcripts.0.get_mut(&d.direction) {
                        lines
                            .heard
                            .lines
                            .push_back(super::transcripts::Line::Skipped);
                        lines
                            .said
                            .lines
                            .push_back(super::transcripts::Line::Skipped);
                    }
                }
            }
        }
        let prev_usage: BTreeMap<char, Option<DirectionUsage>> = self
            .view
            .run
            .as_ref()
            .filter(|r| r.run_id == snap.run_id && status.seq < self.usage_seq)
            .map_or_default(|r| {
                r.directions
                    .iter()
                    .map(|d| (d.label, d.usage.clone()))
                    .collect()
            });
        self.view.run = Some(RunState {
            run_id: snap.run_id,
            profile: snap.profile,
            started,
            directions: snap
                .directions
                .into_iter()
                .map(|d| {
                    let usage = prev_usage
                        .get(&d.direction)
                        .and_then(Clone::clone)
                        .or(Some(d.usage));
                    DirectionView {
                        label: d.direction,
                        state: d.state,
                        detail: None,
                        usage,
                    }
                })
                .collect(),
        });
    }
}

fn set_usage(run: &mut RunState, usage: Vec<DirectionUsage>) {
    for u in usage {
        if let Some(d) = run.directions.iter_mut().find(|d| d.label == u.direction) {
            d.usage = Some(u);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use lt_engine::api::{DirectionStatus, FatalError, RunStatus, TranscriptKind, Usage};
    use lt_engine::config::Tier;
    use lt_engine::cost::Cost;

    use super::*;
    use crate::presenter::transcripts::Line;

    pub fn event(run_id: RunId, seq: u64, kind: EventKind) -> Input {
        Input::Delivery(Delivery::Event(Event {
            run_id: Some(run_id),
            seq,
            kind,
        }))
    }

    pub fn started(profile: &str) -> EventKind {
        EventKind::RunStarted {
            profile: Some(profile.into()),
        }
    }

    pub fn state(direction: char, state: DirectionState) -> EventKind {
        EventKind::State {
            direction,
            state,
            detail: None,
        }
    }

    pub fn heard(text: &str) -> EventKind {
        EventKind::Transcript {
            direction: 'A',
            kind: TranscriptKind::Heard,
            text: text.into(),
        }
    }

    pub fn usage(direction: char, usd: f64, tier: Tier) -> DirectionUsage {
        DirectionUsage {
            direction,
            key: "paid".into(),
            usage: Usage::default(),
            cost: Cost {
                estimate_usd: usd,
                tier,
            },
        }
    }

    pub fn status(seq: u64, run: Option<(RunId, &str, DirectionState)>) -> Status {
        Status {
            run: run.map(|(run_id, profile, state)| RunStatus {
                run_id,
                profile: Some(profile.into()),
                directions: vec![DirectionStatus {
                    direction: 'A',
                    state,
                    usage: usage('A', 0.0, Tier::Paid),
                }],
            }),
            last_outcome: None,
            seq,
        }
    }

    fn ended(run_id: RunId, outcome: Outcome) -> EventKind {
        EventKind::RunEnded(RunEnd {
            run_id,
            outcome,
            usage: Vec::new(),
        })
    }

    fn fatal(message: &str) -> Outcome {
        Outcome::Fatal(FatalError {
            direction: Some('A'),
            key: Some("paid".into()),
            kind: None,
            message: message.into(),
        })
    }

    fn apply(r: &mut Reducer, inputs: Vec<Input>) -> Vec<Effect> {
        inputs
            .into_iter()
            .flat_map(|i| r.apply(i, Instant::now()))
            .collect()
    }

    fn heard_lines(r: &Reducer) -> Vec<Line> {
        r.view().transcripts.0[&'A']
            .heard
            .lines
            .iter()
            .cloned()
            .collect()
    }

    #[test]
    fn events_older_than_a_snapshot_after_a_gap_are_dropped() {
        let mut r = Reducer::default();
        let effects = apply(
            &mut r,
            vec![
                event(1, 1, state('A', DirectionState::Starting)),
                event(1, 2, started("video")),
                event(1, 3, heard("hello")),
                Input::Delivery(Delivery::Lagged(7)),
            ],
        );
        assert_eq!(effects, [Effect::Resync]);
        apply(
            &mut r,
            vec![
                Input::Snapshot {
                    generation: 1,
                    status: status(10, Some((1, "video", DirectionState::Translating))),
                },
                // Old events delivered after the snapshot.
                event(1, 9, state('A', DirectionState::Idle)),
                event(1, 10, heard(" old")),
            ],
        );
        let run = r.view().run.clone().unwrap();
        assert_eq!(run.directions[0].state, DirectionState::Translating);
        assert_eq!(r.view().running(), Some("video"));
        assert_eq!(heard_lines(&r), [Line::Text("hello".into()), Line::Skipped]);
    }

    #[test]
    fn a_snapshot_requested_earlier_never_replaces_a_later_one() {
        let mut r = Reducer::default();
        apply(&mut r, vec![event(1, 1, started("video"))]);
        // Same seq: a rename changes the snapshot without an event.
        apply(
            &mut r,
            vec![
                Input::Snapshot {
                    generation: 2,
                    status: status(1, Some((1, "movies", DirectionState::Idle))),
                },
                Input::Snapshot {
                    generation: 1,
                    status: status(1, Some((1, "video", DirectionState::Idle))),
                },
            ],
        );
        assert_eq!(r.view().running(), Some("movies"));
    }

    #[test]
    fn fragments_of_an_older_run_are_dropped() {
        let mut r = Reducer::default();
        apply(
            &mut r,
            vec![
                event(1, 1, started("video")),
                event(1, 2, heard("one")),
                event(2, 3, started("call")),
                event(1, 4, heard("late")),
                event(2, 5, heard("two")),
            ],
        );
        assert_eq!(heard_lines(&r), [Line::Text("two".into())]);
    }

    #[test]
    fn an_outcome_is_raised_once_with_the_name_its_run_started_under() {
        let mut r = Reducer::default();
        let effects = apply(
            &mut r,
            vec![
                event(1, 1, started("video")),
                event(1, 2, ended(1, fatal("API key not valid"))),
                event(1, 3, ended(1, fatal("API key not valid"))),
                Input::Snapshot {
                    generation: 1,
                    status: Status {
                        last_outcome: Some(RunEnd {
                            run_id: 1,
                            outcome: fatal("API key not valid"),
                            usage: Vec::new(),
                        }),
                        ..status(3, None)
                    },
                },
            ],
        );
        let ends: Vec<_> = effects
            .iter()
            .filter_map(|e| match e {
                Effect::Ended(end) => Some(end.profile.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(ends, [Some("video".to_owned())]);
        assert_eq!(
            r.view().error,
            Some(RunError {
                profile: Some("video".into()),
                message: "API key not valid".into()
            })
        );
    }

    #[test]
    fn a_missed_outcome_is_taken_from_the_snapshot() {
        let mut r = Reducer::default();
        apply(
            &mut r,
            vec![
                event(1, 1, started("video")),
                Input::Delivery(Delivery::Lagged(3)),
            ],
        );
        let effects = apply(
            &mut r,
            vec![Input::Snapshot {
                generation: 1,
                status: Status {
                    last_outcome: Some(RunEnd {
                        run_id: 1,
                        outcome: fatal("quota"),
                        usage: Vec::new(),
                    }),
                    ..status(4, None)
                },
            }],
        );
        assert!(
            matches!(&effects[..], [Effect::Ended(end)] if end.profile.as_deref() == Some("video"))
        );
        assert_eq!(r.view().running(), None);
        assert_eq!(r.view().error.as_ref().unwrap().message, "quota");
    }

    #[test]
    fn auto_start_without_a_last_profile_stays_stopped_silently() {
        let failed = |source| {
            Input::Run(RunReply::Failed {
                profile: None,
                source,
                error: ApiError::NoDefaultProfile {
                    profiles: Vec::new(),
                },
            })
        };
        let mut r = Reducer::default();
        assert_eq!(apply(&mut r, vec![failed(Source::AutoStart)]), []);
        assert_eq!(r.view().error, None);
        assert_eq!(apply(&mut r, vec![failed(Source::Tray)]).len(), 1);
        assert!(r.view().error.is_some());
    }

    fn begin_restart(r: &mut Reducer, now: Instant) {
        r.apply(event(1, 1, started("video")), now);
        r.apply(
            Input::SaveBegin {
                id: 1,
                profile: "video".into(),
                renamed: None,
                restart: true,
            },
            now,
        );
        r.apply(Input::SaveReturned(true), now);
    }

    #[test]
    fn missed_events_or_no_result_in_time_make_the_restart_unknown() {
        let now = Instant::now();
        let mut r = Reducer::default();
        begin_restart(&mut r, now);
        assert_eq!(
            r.apply(Input::Delivery(Delivery::Lagged(2)), now),
            [Effect::Saved(SaveOutcome::Unknown), Effect::Resync]
        );

        let mut r = Reducer::default();
        begin_restart(&mut r, now);
        assert_eq!(r.apply_tick(now + SAVE_WAIT - Duration::from_millis(1)), []);
        assert_eq!(
            r.apply_tick(now + SAVE_WAIT),
            [Effect::Saved(SaveOutcome::Unknown)]
        );
    }
}
