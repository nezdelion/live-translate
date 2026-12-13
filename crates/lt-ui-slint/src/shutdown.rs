//! Quit: no more writes, the one in progress finishes, the engine shuts down, the final usage
//! and abandoned work go to the app log, and the process exits within 3 s.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use lt_engine::api::{DirectionUsage, Outcome, RunId};
use tokio::sync::watch;

use crate::presenter::Core;
use crate::presenter::reducer::Ended;

/// Everything quit waits for, in total.
pub const BUDGET: Duration = Duration::from_millis(2500);

/// Portion of [`BUDGET`] reserved for an in-flight config write before moving on to engine
/// shutdown (leaving room for the engine's 2 s teardown within [`BUDGET`]).
const WRITE_BUDGET: Duration = Duration::from_millis(300);

/// Floor for writing shutdown log lines when the main deadline has already elapsed.
const LOG_GRACE: Duration = Duration::from_millis(100);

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

/// Writes the end of each run to the app log once.
pub struct UsageLog {
    logged: &'static Mutex<BTreeSet<RunId>>,
}

impl Default for UsageLog {
    fn default() -> Self {
        Self {
            logged: logged_runs(),
        }
    }
}

fn logged_runs() -> &'static Mutex<BTreeSet<RunId>> {
    static LOGGED: OnceLock<Mutex<BTreeSet<RunId>>> = OnceLock::new();
    LOGGED.get_or_init(|| Mutex::new(BTreeSet::new()))
}

fn active_logs() -> &'static watch::Sender<usize> {
    static ACTIVE: OnceLock<watch::Sender<usize>> = OnceLock::new();
    ACTIVE.get_or_init(|| watch::channel(0).0)
}

struct ActiveLogGuard;

impl Drop for ActiveLogGuard {
    fn drop(&mut self) {
        active_logs().send_modify(|n| *n = n.saturating_sub(1));
    }
}

impl UsageLog {
    pub fn log(&self, end: &Ended) {
        {
            let mut logged = self.logged.lock().expect("usage log");
            if !logged.insert(end.end.run_id) {
                return;
            }
        }
        active_logs().send_modify(|n| *n += 1);
        let _guard = ActiveLogGuard;
        let Ended { profile, end } = end;
        let profile = profile
            .as_deref()
            .map_or_else(|| "ad-hoc".to_owned(), |p| format!("profile `{p}`"));
        let outcome = match &end.outcome {
            Outcome::Stopped => "stopped".to_owned(),
            Outcome::Fatal(fatal) => format!("error: {}", fatal.message),
        };
        tracing::info!(
            "run {} ({profile}) ended, {outcome}; final usage{}",
            end.run_id,
            usage_text(&end.usage)
        );
    }

    /// Whether `run_id` has already been written to the app log.
    pub(crate) fn is_logged(run_id: RunId) -> bool {
        logged_runs().lock().expect("usage log").contains(&run_id)
    }

    /// Writes `end` on a blocking thread, waiting at most until `deadline`.
    async fn log_until(&self, end: Ended, deadline: tokio::time::Instant) {
        let log = Self {
            logged: self.logged,
        };
        let handle = tokio::task::spawn_blocking(move || log.log(&end));
        let _ = tokio::time::timeout_at(deadline, handle).await;
    }

    /// Waits for any in-flight [`log`](Self::log) call to finish writing, up to `deadline`.
    pub async fn sync_until(&self, deadline: tokio::time::Instant) {
        let mut rx = active_logs().subscribe();
        let _ = tokio::time::timeout_at(deadline, rx.wait_for(|&n| n == 0)).await;
    }
}

async fn warn_until(message: String, deadline: tokio::time::Instant) {
    let handle = tokio::task::spawn_blocking(move || tracing::warn!("{message}"));
    let _ = tokio::time::timeout_at(deadline, handle).await;
}

/// Shuts down within [`BUDGET`]; `profile` names the current run, `busy` lists UI work
/// (such as a key verification) that is abandoned.
#[cfg(test)]
pub async fn shutdown(core: &Core, usage: &UsageLog, profile: Option<String>, busy: &[&str]) {
    shutdown_until(
        core,
        usage,
        profile,
        busy,
        tokio::time::Instant::now() + BUDGET,
    )
    .await;
}

/// Like [`shutdown`], with the deadline already started when Quit was requested.
pub async fn shutdown_until(
    core: &Core,
    usage: &UsageLog,
    profile: Option<String>,
    busy: &[&str],
    deadline: tokio::time::Instant,
) {
    core.control.close();
    core.writes.close_now();

    let write_deadline = (tokio::time::Instant::now() + WRITE_BUDGET).min(deadline);
    if tokio::time::timeout_at(write_deadline, core.writes.close())
        .await
        .is_err()
    {
        warn_until(
            format!("shutdown abandoned: config write did not finish within {WRITE_BUDGET:?}"),
            deadline,
        )
        .await;
    }

    let status_deadline = (tokio::time::Instant::now() + Duration::from_millis(50)).min(deadline);
    if let Ok(status) = tokio::time::timeout_at(status_deadline, core.engine.status()).await
        && let Some(run) = status.run
    {
        core.remember_run_name(run.run_id, run.profile);
    }

    let (report, _) = tokio::join!(
        tokio::time::timeout_at(deadline, core.engine.shutdown()),
        tokio::time::timeout_at(deadline, core.control.close_and_drain()),
    );

    let log_deadline = deadline.max(tokio::time::Instant::now() + LOG_GRACE);
    if let Ok(report) = report {
        for end in core.take_stopped_ends() {
            let name = core.run_name_or(end.run_id, profile.clone());
            usage
                .log_until(Ended { profile: name, end }, log_deadline)
                .await;
        }
        if let Some(end) = report.end {
            let name = core.run_name_or(end.run_id, profile.clone());
            usage
                .log_until(Ended { profile: name, end }, log_deadline)
                .await;
        }
        for work in report.abandoned {
            warn_until(format!("shutdown abandoned {work}"), log_deadline).await;
        }
    } else {
        for end in core.take_stopped_ends() {
            let name = core.run_name_or(end.run_id, profile.clone());
            usage
                .log_until(Ended { profile: name, end }, log_deadline)
                .await;
        }
        warn_until(
            format!("shutdown abandoned: engine did not finish within {BUDGET:?}"),
            log_deadline,
        )
        .await;
    }

    usage.sync_until(log_deadline).await;
    for work in busy {
        warn_until(format!("shutdown abandoned: {work}"), log_deadline).await;
    }
}

/// Exits without waiting for the runtime to drain.
pub fn exit() -> ! {
    std::process::exit(0)
}

#[cfg(test)]
mod tests;
