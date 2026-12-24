//! Quit: the engine shuts down, the final usage and abandoned work go to the app log, and the
//! process exits within 3 s.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::FutureExt;
use lt_engine::EngineHandle;
use lt_engine::api::{Delivery, DirectionUsage, Event, EventKind, Outcome, RunEnd, RunId, Status};
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout, timeout_at};

/// Everything quit waits for from the engine, whose own teardown takes up to 2 s.
const BUDGET: Duration = Duration::from_millis(2500);

/// The part of it for the status, which only adds to the log.
const STATUS_WAIT: Duration = Duration::from_millis(50);

/// How long quit still waits for the window size to be stored once the engine is down.
const SAVE_GRACE: Duration = Duration::from_millis(100);

/// For writing the last log lines after that.
const LOG_GRACE: Duration = Duration::from_millis(100);

/// The process ends this long after Quit (plus [`LOG_GRACE`]) even when the runtime is blocked.
const EXIT_AFTER: Duration = Duration::from_millis(2700);

fn usage_text(usage: &[DirectionUsage]) -> String {
    let mut text = String::new();
    for u in usage {
        let _ = write!(
            text,
            "; {} (key {}): sent {:.1} s, received {:.1} s, ~${:.4}",
            u.direction, u.key, u.usage.sent, u.usage.received, u.cost.estimate_usd
        );
        if let Some(note) = u.cost.note() {
            let _ = write!(text, " ({note})");
        }
    }
    text
}

#[derive(Default)]
struct Runs {
    profiles: BTreeMap<RunId, String>,
    logged: BTreeSet<RunId>,
}

impl Runs {
    fn log(&mut self, end: &RunEnd) {
        if !self.logged.insert(end.run_id) {
            return;
        }
        let profile = self
            .profiles
            .remove(&end.run_id)
            .map_or_default(|p| format!(" (profile `{p}`)"));
        let outcome = match &end.outcome {
            Outcome::Stopped => "stopped".to_owned(),
            Outcome::Fatal(fatal) => format!("error: {}", fatal.message),
        };
        tracing::info!(
            "run {}{profile} ended, {outcome}; final usage{}",
            end.run_id,
            usage_text(&end.usage)
        );
    }
}

/// Writes the end of each run to the app log once, whether an event or a status tells of it.
#[derive(Default)]
pub struct UsageLog(Mutex<Runs>);

impl UsageLog {
    pub fn event(&self, event: &Event) {
        let mut runs = self.0.lock().expect("usage log");
        match (&event.kind, event.run_id) {
            (EventKind::RunStarted { profile: Some(p) }, Some(id)) => {
                runs.profiles.insert(id, p.clone());
            }
            (EventKind::RunEnded(end), _) => runs.log(end),
            _ => {}
        }
    }

    pub fn status(&self, status: &Status) {
        let mut runs = self.0.lock().expect("usage log");
        if let Some(run) = &status.run
            && let Some(profile) = &run.profile
        {
            runs.profiles.insert(run.run_id, profile.clone());
        }
        if let Some(end) = &status.last_outcome {
            runs.log(end);
        }
    }
}

/// Shuts the engine down within the budget, waits for `saving` the window size, and logs how
/// the run ended and what was abandoned.
pub async fn shutdown(engine: &EngineHandle, usage: &Arc<UsageLog>, saving: JoinHandle<()>) {
    let deadline = Instant::now() + BUDGET;
    let mut events = engine.subscribe();
    let status = timeout(STATUS_WAIT, engine.status()).await;
    let report = timeout_at(deadline, engine.shutdown()).await;
    let saved = timeout(SAVE_GRACE, saving).await;
    let usage = usage.clone();
    let log = tokio::task::spawn_blocking(move || {
        if let Ok(status) = status {
            usage.status(&status);
        }
        while let Some(Some(delivery)) = events.recv().now_or_never() {
            if let Delivery::Event(event) = delivery {
                usage.event(&event);
            }
        }
        match report {
            Ok(report) => {
                for work in report.abandoned {
                    tracing::warn!("shutdown abandoned {work}");
                }
            }
            Err(_) => {
                tracing::warn!("shutdown abandoned: engine did not finish within {BUDGET:?}");
            }
        }
        if saved.is_err() {
            tracing::warn!("shutdown abandoned: saving the window size");
        }
    });
    let _ = timeout(LOG_GRACE, log).await;
}

/// Ends the process in time on threads of its own, whatever blocks the runtime.
pub fn exit_in_time() {
    std::thread::spawn(|| {
        std::thread::sleep(EXIT_AFTER);
        // The log may be what is blocked.
        std::thread::spawn(|| {
            tracing::warn!("shutdown abandoned: the app did not finish within {EXIT_AFTER:?}");
        });
        std::thread::sleep(LOG_GRACE);
        exit()
    });
}

/// Exits without waiting for the runtime to drain.
pub fn exit() -> ! {
    std::process::exit(0)
}

#[cfg(test)]
mod tests;
