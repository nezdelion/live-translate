//! Per-engine passthrough volume applier: latest-wins volume writes, periodic reconcile
//! during runs, lease-guarded restore after runs, and bounded shutdown reporting.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lt_core::api::{EventKind, PassthroughReason, RunId};
use lt_core::ports::{HostServices, PassthroughControl};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time;

use crate::Publisher;

/// Linear volume comparison tolerance (Pulse rounds 0.15 to ~0.149997; 0.004 vs 0 is corrected).
pub(crate) const VOLUME_TOLERANCE: f64 = 0.001;
/// Reconcile interval during an active run and retry interval after a run ends.
const RECONCILE_EVERY: Duration = Duration::from_secs(5);

/// Snapshot of one device's target state, read by `devices()` without blocking on the applier.
#[derive(Debug, Clone)]
pub(crate) struct DeviceTarget {
    pub target_volume: f64,
    pub reason: PassthroughReason,
    pub applied: bool,
}

enum Cmd {
    SetTargets {
        run_id: Option<RunId>,
        targets: HashMap<String, (f64, PassthroughReason)>,
        managed_passthroughs: Vec<String>,
        invalidated: Vec<String>,
    },
    Invalidate(Vec<String>),
    Shutdown {
        deadline: time::Instant,
        reply: oneshot::Sender<Vec<String>>,
    },
}

struct ReconcileDone {
    generation: u64,
    volumes: Option<Vec<(String, f64)>>,
}

struct WriteDone {
    device: String,
    revision: u64,
    ok: bool,
}

struct Entry {
    target_volume: f64,
    reason: PassthroughReason,
    applied: bool,
    /// Last `applied` value published for the current `revision` (None until first attempt).
    reported_applied: Option<bool>,
    revision: u64,
    in_flight: Option<(u64, JoinHandle<()>)>,
}

/// Handle to the engine's single passthrough applier task.
#[derive(Clone)]
pub(crate) struct PassthroughApplier {
    tx: mpsc::UnboundedSender<Cmd>,
    snapshot: Arc<Mutex<HashMap<String, DeviceTarget>>>,
}

impl PassthroughApplier {
    pub fn spawn(
        passthrough: Arc<dyn PassthroughControl>,
        host: Arc<dyn HostServices>,
        events: Arc<Publisher>,
    ) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let snapshot = Arc::new(Mutex::new(HashMap::new()));
        let task = ApplierTask {
            passthrough,
            host,
            events,
            snapshot: snapshot.clone(),
            rx,
            run_id: None,
            entries: HashMap::new(),
            reconcile_pending: false,
            reconcile_queued: false,
            reconcile_gen: 0,
        };
        tokio::spawn(task.run());
        Self { tx, snapshot }
    }

    pub fn snapshot(&self) -> HashMap<String, DeviceTarget> {
        self.snapshot.lock().expect("passthrough snapshot").clone()
    }

    pub fn set_targets(
        &self,
        run_id: Option<RunId>,
        targets: HashMap<String, (f64, PassthroughReason)>,
        managed_passthroughs: Vec<String>,
        invalidated: Vec<String>,
    ) {
        let _ = self.tx.send(Cmd::SetTargets {
            run_id,
            targets,
            managed_passthroughs,
            invalidated,
        });
    }

    pub fn invalidate(&self, devices: Vec<String>) {
        if !devices.is_empty() {
            let _ = self.tx.send(Cmd::Invalidate(devices));
        }
    }

    pub fn shutdown(&self, deadline: time::Instant) -> oneshot::Receiver<Vec<String>> {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self
            .tx
            .send(Cmd::Shutdown {
                deadline,
                reply: reply_tx,
            })
            .is_err()
        {
            let (tx, rx) = oneshot::channel();
            let _ = tx.send(Vec::new());
            return rx;
        }
        reply_rx
    }
}

struct ApplierTask {
    passthrough: Arc<dyn PassthroughControl>,
    host: Arc<dyn HostServices>,
    events: Arc<Publisher>,
    snapshot: Arc<Mutex<HashMap<String, DeviceTarget>>>,
    rx: mpsc::UnboundedReceiver<Cmd>,
    run_id: Option<RunId>,
    entries: HashMap<String, Entry>,
    reconcile_pending: bool,
    reconcile_queued: bool,
    reconcile_gen: u64,
}

impl ApplierTask {
    async fn run(mut self) {
        let (done_tx, mut done_rx) = mpsc::unbounded_channel::<WriteDone>();
        let (rec_tx, mut rec_rx) = mpsc::unbounded_channel::<ReconcileDone>();
        let mut ticker = time::interval(RECONCILE_EVERY);
        ticker.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
        // Consume the immediate first tick so reconcile waits a full interval unless triggered.
        ticker.tick().await;

        loop {
            tokio::select! {
                biased;
                cmd = self.rx.recv() => match cmd {
                    Some(Cmd::SetTargets { run_id, targets, managed_passthroughs, invalidated }) => {
                        self.on_set_targets(run_id, targets, &managed_passthroughs, &invalidated, &done_tx, &rec_tx);
                    }
                    Some(Cmd::Invalidate(devices)) => {
                        self.on_invalidate(&devices, &done_tx, &rec_tx);
                    }
                    Some(Cmd::Shutdown { deadline, reply }) => {
                        let abandoned = self.on_shutdown(deadline, &mut done_rx, &done_tx).await;
                        let _ = reply.send(abandoned);
                        return;
                    }
                    None => {
                        self.abort_all();
                        return;
                    }
                },
                Some(done) = done_rx.recv() => {
                    self.on_write_done(&done, &done_tx);
                }
                Some(rec) = rec_rx.recv() => {
                    self.reconcile_pending = false;
                    if rec.generation == self.reconcile_gen
                        && let Some(volumes) = rec.volumes
                    {
                        self.on_reconcile_result(volumes, &done_tx);
                    }
                    if self.reconcile_queued && self.run_id.is_some() {
                        self.start_reconcile(&rec_tx);
                    }
                }
                _ = ticker.tick() => {
                    if self.run_id.is_some() {
                        self.start_reconcile(&rec_tx);
                    } else if self.has_unrestored() {
                        self.retry_restore(&done_tx);
                    }
                }
            }
        }
    }

    fn sync_snapshot(&self) {
        let mut snap = self.snapshot.lock().expect("passthrough snapshot");
        snap.clear();
        for (id, entry) in &self.entries {
            snap.insert(
                id.clone(),
                DeviceTarget {
                    target_volume: entry.target_volume,
                    reason: entry.reason,
                    applied: entry.applied,
                },
            );
        }
    }

    fn publish_event(&self, device: &str, entry: &Entry) {
        self.events.publish_actor(
            self.run_id,
            EventKind::Passthrough {
                device: device.to_owned(),
                target_volume: entry.target_volume,
                applied: entry.applied,
                reason: entry.reason,
            },
        );
    }

    fn on_set_targets(
        &mut self,
        run_id: Option<RunId>,
        targets: HashMap<String, (f64, PassthroughReason)>,
        managed_passthroughs: &[String],
        invalidated: &[String],
        done_tx: &mpsc::UnboundedSender<WriteDone>,
        rec_tx: &mpsc::UnboundedSender<ReconcileDone>,
    ) {
        self.run_id = run_id;
        if !invalidated.is_empty() {
            self.reconcile_gen += 1;
            for id in invalidated {
                if let Some(entry) = self.entries.get_mut(id) {
                    entry.applied = false;
                    entry.reported_applied = None;
                    entry.revision += 1;
                }
            }
        }
        if run_id.is_some() {
            // Drop devices that no longer have passthrough configured.
            self.entries.retain(|id, e| {
                let keep = managed_passthroughs.contains(id) || targets.contains_key(id);
                if !keep && let Some((_, handle)) = e.in_flight.take() {
                    handle.abort();
                }
                keep
            });
            for id in managed_passthroughs {
                let (vol, reason) = targets
                    .get(id)
                    .copied()
                    .unwrap_or((1.0, PassthroughReason::NoRun));
                self.update_entry(id, vol, reason, done_tx, false);
            }
            for (id, (vol, reason)) in targets {
                if !managed_passthroughs.contains(&id) {
                    self.update_entry(&id, vol, reason, done_tx, false);
                }
            }
            self.sync_snapshot();
            self.start_reconcile(rec_tx);
        } else {
            // Run ended: every controlled or unrestored device returns to 1.0 under lease guard.
            let ids: Vec<String> = self.entries.keys().cloned().collect();
            for id in ids {
                let needs = self.entries.get(&id).is_some_and(|e| {
                    (e.target_volume - 1.0).abs() > VOLUME_TOLERANCE
                        || !e.applied
                        || e.reason != PassthroughReason::NoRun
                });
                if needs {
                    self.update_entry(&id, 1.0, PassthroughReason::NoRun, done_tx, true);
                }
            }
            self.sync_snapshot();
        }
    }

    fn on_invalidate(
        &mut self,
        devices: &[String],
        done_tx: &mpsc::UnboundedSender<WriteDone>,
        rec_tx: &mpsc::UnboundedSender<ReconcileDone>,
    ) {
        if devices.is_empty() {
            return;
        }
        self.reconcile_gen += 1;
        let guarded = self.run_id.is_none();
        for id in devices {
            let should_write = if let Some(entry) = self.entries.get_mut(id) {
                entry.applied = false;
                entry.reported_applied = None;
                entry.revision += 1;
                entry.in_flight.is_none()
            } else {
                false
            };
            if should_write {
                self.spawn_write(id, done_tx, guarded);
            }
        }
        self.sync_snapshot();
        if self.run_id.is_some() {
            self.start_reconcile(rec_tx);
        }
    }

    fn update_entry(
        &mut self,
        id: &str,
        target_volume: f64,
        reason: PassthroughReason,
        done_tx: &mpsc::UnboundedSender<WriteDone>,
        guarded: bool,
    ) {
        let entry = self.entries.entry(id.to_owned()).or_insert_with(|| Entry {
            target_volume: 1.0,
            reason: PassthroughReason::NoRun,
            applied: true,
            reported_applied: None,
            revision: 0,
            in_flight: None,
        });
        let changed = (entry.target_volume - target_volume).abs() > VOLUME_TOLERANCE
            || entry.reason != reason;
        if !changed && entry.applied {
            return;
        }
        if changed {
            entry.target_volume = target_volume;
            entry.reason = reason;
            entry.applied = false;
            entry.reported_applied = None;
            entry.revision += 1;
        }
        if entry.in_flight.is_none() {
            self.spawn_write(id, done_tx, guarded);
        }
    }

    fn spawn_write(&mut self, id: &str, done_tx: &mpsc::UnboundedSender<WriteDone>, guarded: bool) {
        let Some(entry) = self.entries.get_mut(id) else {
            return;
        };
        let revision = entry.revision;
        let volume = entry.target_volume;
        let device = id.to_owned();
        let passthrough = self.passthrough.clone();
        let host = self.host.clone();
        let done_tx = done_tx.clone();
        let handle = tokio::spawn(async move {
            let ok = if guarded {
                write_guarded(&passthrough, &host, &device, volume).await
            } else {
                passthrough.set_volume(&device, volume).await.is_ok()
            };
            let _ = done_tx.send(WriteDone {
                device,
                revision,
                ok,
            });
        });
        entry.in_flight = Some((revision, handle));
    }

    fn on_write_done(&mut self, done: &WriteDone, done_tx: &mpsc::UnboundedSender<WriteDone>) {
        let Some(entry) = self.entries.get_mut(&done.device) else {
            return;
        };
        if entry
            .in_flight
            .as_ref()
            .is_some_and(|(r, _)| *r == done.revision)
        {
            entry.in_flight = None;
        }
        if entry.revision != done.revision {
            // A newer target arrived while this write was in flight: latest wins.
            let guarded = self.run_id.is_none();
            self.spawn_write(&done.device, done_tx, guarded);
            return;
        }
        entry.applied = done.ok;
        let should_publish = entry.reported_applied != Some(done.ok);
        entry.reported_applied = Some(done.ok);
        let snapshot_entry = Entry {
            target_volume: entry.target_volume,
            reason: entry.reason,
            applied: entry.applied,
            reported_applied: entry.reported_applied,
            revision: entry.revision,
            in_flight: None,
        };
        self.sync_snapshot();
        if should_publish {
            self.publish_event(&done.device, &snapshot_entry);
        }
    }

    fn start_reconcile(&mut self, rec_tx: &mpsc::UnboundedSender<ReconcileDone>) {
        if self.reconcile_pending {
            self.reconcile_queued = true;
            return;
        }
        self.reconcile_pending = true;
        self.reconcile_queued = false;
        let generation = self.reconcile_gen;
        let passthrough = self.passthrough.clone();
        let rec_tx = rec_tx.clone();
        tokio::spawn(async move {
            let volumes = passthrough.get_volumes().await.ok();
            let _ = rec_tx.send(ReconcileDone {
                generation,
                volumes,
            });
        });
    }

    fn on_reconcile_result(
        &mut self,
        volumes: Vec<(String, f64)>,
        done_tx: &mpsc::UnboundedSender<WriteDone>,
    ) {
        if self.run_id.is_none() {
            return;
        }
        for (id, actual) in volumes {
            let entry = self.entries.entry(id.clone()).or_insert_with(|| Entry {
                target_volume: 1.0,
                reason: PassthroughReason::NoRun,
                applied: true,
                reported_applied: Some(true),
                revision: 0,
                in_flight: None,
            });
            if entry.in_flight.is_some() {
                continue;
            }
            if (actual - entry.target_volume).abs() > VOLUME_TOLERANCE {
                entry.applied = false;
                self.spawn_write(&id, done_tx, false);
            } else if !entry.applied {
                entry.applied = true;
                let should_publish = entry.reported_applied != Some(true);
                entry.reported_applied = Some(true);
                let snapshot_entry = Entry {
                    target_volume: entry.target_volume,
                    reason: entry.reason,
                    applied: true,
                    reported_applied: Some(true),
                    revision: entry.revision,
                    in_flight: None,
                };
                self.sync_snapshot();
                if should_publish {
                    self.publish_event(&id, &snapshot_entry);
                }
            }
        }
        self.sync_snapshot();
    }

    fn has_unrestored(&self) -> bool {
        self.entries.values().any(|e| !e.applied)
    }

    fn retry_restore(&mut self, done_tx: &mpsc::UnboundedSender<WriteDone>) {
        let ids: Vec<String> = self
            .entries
            .iter()
            .filter(|(_, e)| !e.applied && e.in_flight.is_none())
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            self.spawn_write(&id, done_tx, true);
        }
    }

    async fn on_shutdown(
        &mut self,
        deadline: time::Instant,
        done_rx: &mut mpsc::UnboundedReceiver<WriteDone>,
        done_tx: &mpsc::UnboundedSender<WriteDone>,
    ) -> Vec<String> {
        self.run_id = None;
        let ids: Vec<String> = self.entries.keys().cloned().collect();
        for id in ids {
            let needs = self
                .entries
                .get(&id)
                .is_some_and(|e| (e.target_volume - 1.0).abs() > VOLUME_TOLERANCE || !e.applied);
            if needs {
                self.update_entry(&id, 1.0, PassthroughReason::NoRun, done_tx, true);
            }
        }
        self.sync_snapshot();

        while self
            .entries
            .values()
            .any(|e| !e.applied || e.in_flight.is_some())
        {
            let remaining = deadline.saturating_duration_since(time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            match time::timeout(remaining, done_rx.recv()).await {
                Ok(Some(done)) => {
                    self.on_write_done(&done, done_tx);
                    // If all in-flight writes finished and some failed, no need to spin forever.
                    if self.entries.values().all(|e| e.in_flight.is_none()) {
                        break;
                    }
                }
                _ => break,
            }
        }
        let mut abandoned: Vec<String> = self
            .entries
            .iter()
            .filter(|(_, e)| !e.applied)
            .map(|(id, _)| format!("passthrough `{id}`"))
            .collect();
        abandoned.sort();
        self.abort_all();
        abandoned
    }

    fn abort_all(&mut self) {
        for entry in self.entries.values_mut() {
            if let Some((_, handle)) = entry.in_flight.take() {
                handle.abort();
            }
        }
    }
}

/// Writes `volume` under the state lock, only when no other process holds an active run
/// (an unreadable lease counts as active and skips the write).
async fn write_guarded(
    passthrough: &Arc<dyn PassthroughControl>,
    host: &Arc<dyn HostServices>,
    device: &str,
    volume: f64,
) -> bool {
    let host_check = host.clone();
    let guard = tokio::task::spawn_blocking(move || {
        let guard = host_check.state_lock().ok()?;
        match host_check.active_run() {
            Ok(None) => Some(guard),
            Ok(Some(run)) if run.pid == std::process::id() => Some(guard),
            // Foreign active run or unreadable lease: do not touch volumes.
            Ok(Some(_)) | Err(_) => None,
        }
    })
    .await
    .ok()
    .flatten();
    let Some(_guard) = guard else {
        // Another process owns the run now: consider our restore no longer needed so we
        // don't keep retrying against their run.
        return true;
    };
    passthrough.set_volume(device, volume).await.is_ok()
}
