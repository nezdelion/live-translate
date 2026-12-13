//! Tray icon level and tooltip, derived from the run view.

use std::time::Duration;

use lt_engine::api::DirectionState;
use lt_engine::config::Tier;
use tokio::time::Instant;

use super::reducer::RunView;

/// The cost part of the tooltip changes at most this often.
pub const COST_EVERY: Duration = Duration::from_secs(5);

pub const FREE_NOTE: &str = "free tier (data may be used by the provider)";

/// The five tray icons; `Idle` also shows a starting run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Icon {
    Stopped,
    Idle,
    Translating,
    Degraded,
    Error,
}

/// Priority of a direction state; higher wins.
fn level(state: DirectionState) -> u8 {
    match state {
        DirectionState::Stopped => 0,
        DirectionState::Idle => 1,
        DirectionState::Starting => 2,
        DirectionState::Translating => 3,
        DirectionState::Reconnecting
        | DirectionState::SourceUnavailable
        | DirectionState::OutputUnavailable => 4,
        DirectionState::Error => 5,
    }
}

fn icon(state: DirectionState) -> Icon {
    match level(state) {
        0 => Icon::Stopped,
        1 | 2 => Icon::Idle,
        3 => Icon::Translating,
        4 => Icon::Degraded,
        _ => Icon::Error,
    }
}

pub fn state_name(state: DirectionState) -> &'static str {
    match state {
        DirectionState::Stopped => "stopped",
        DirectionState::Starting => "starting",
        DirectionState::Idle => "idle",
        DirectionState::Translating => "translating",
        DirectionState::Reconnecting => "reconnecting",
        DirectionState::SourceUnavailable => "source unavailable",
        DirectionState::OutputUnavailable => "output unavailable",
        DirectionState::Error => "error",
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayState {
    pub icon: Icon,
    /// `<profile> - <state>`, `stopped` or the retained error.
    pub head: String,
    /// `~$<cost>` with the free-tier note, while a run is shown.
    pub cost: Option<String>,
}

impl TrayState {
    pub fn tooltip(&self) -> String {
        match &self.cost {
            Some(cost) => format!("{} - {cost}", self.head),
            None => self.head.clone(),
        }
    }
}

/// Paid directions summed, plus the free-tier note when a direction uses a free key.
pub fn cost_text(view: &RunView) -> Option<String> {
    let run = view.run.as_ref()?;
    let usage: Vec<_> = run
        .directions
        .iter()
        .filter_map(|d| d.usage.as_ref())
        .collect();
    let paid: f64 = usage
        .iter()
        .filter(|u| u.cost.tier == Tier::Paid)
        .map(|u| u.cost.estimate_usd)
        .sum();
    let mut text = format!("~${paid:.4}");
    if usage.iter().any(|u| u.cost.tier == Tier::Free) {
        text.push_str(" + ");
        text.push_str(FREE_NOTE);
    }
    Some(text)
}

pub fn tray_state(view: &RunView) -> TrayState {
    if !view.error_acked
        && let Some(error) = &view.error
    {
        let head = match &error.profile {
            Some(profile) => format!("{profile} - error: {}", error.message),
            None => format!("error: {}", error.message),
        };
        return TrayState {
            icon: Icon::Error,
            head,
            cost: None,
        };
    }
    let Some(run) = &view.run else {
        return TrayState {
            icon: Icon::Stopped,
            head: "stopped".into(),
            cost: None,
        };
    };
    // Highest level wins; on ties the first direction (A).
    let top = run
        .directions
        .iter()
        .map(|d| d.state)
        .reduce(|a, b| if level(b) > level(a) { b } else { a })
        .unwrap_or(DirectionState::Starting);
    let profile = run.profile.as_deref().unwrap_or("ad-hoc");
    TrayState {
        icon: icon(top),
        head: format!("{profile} - {}", state_name(top)),
        cost: cost_text(view),
    }
}

/// Passes state changes at once and cost-only changes at most every [`COST_EVERY`].
#[derive(Default)]
pub struct TrayThrottle {
    shown: Option<TrayState>,
    cost_at: Option<Instant>,
    held: Option<TrayState>,
}

impl TrayThrottle {
    /// What to show now, if anything changed.
    pub fn update(&mut self, state: TrayState, now: Instant) -> Option<TrayState> {
        let shown = self.shown.as_ref();
        if shown == Some(&state) {
            self.held = None;
            return None;
        }
        let cost_only = shown.is_some_and(|s| s.icon == state.icon && s.head == state.head);
        if cost_only && self.cost_at.is_some_and(|at| now < at + COST_EVERY) {
            self.held = Some(state);
            return None;
        }
        self.cost_at = Some(now);
        self.held = None;
        self.shown = Some(state.clone());
        Some(state)
    }

    /// When a held cost change is due.
    pub fn due(&self) -> Option<Instant> {
        self.held
            .as_ref()
            .and(self.cost_at)
            .map(|at| at + COST_EVERY)
    }

    /// Releases a held cost change once it is due.
    pub fn poll(&mut self, now: Instant) -> Option<TrayState> {
        let held = self.held.take()?;
        self.update(held, now)
    }
}

#[cfg(test)]
mod tests {
    use lt_engine::config::Tier;

    use super::*;
    use crate::presenter::reducer::tests::usage;
    use crate::presenter::reducer::{DirectionView, RunError, RunState};

    const ALL: [DirectionState; 8] = [
        DirectionState::Stopped,
        DirectionState::Starting,
        DirectionState::Idle,
        DirectionState::Translating,
        DirectionState::Reconnecting,
        DirectionState::SourceUnavailable,
        DirectionState::OutputUnavailable,
        DirectionState::Error,
    ];

    fn view(states: &[(DirectionState, f64, Tier)]) -> RunView {
        RunView {
            run: Some(RunState {
                run_id: 1,
                profile: Some("call".into()),
                started: true,
                directions: states
                    .iter()
                    .zip(['A', 'B'])
                    .map(|(&(state, usd, tier), label)| DirectionView {
                        label,
                        state,
                        detail: None,
                        usage: Some(usage(label, usd, tier)),
                    })
                    .collect(),
            }),
            ..RunView::default()
        }
    }

    /// The spec's table: error > degraded > translating > starting > idle.
    fn rank(state: DirectionState) -> (usize, Icon) {
        match state {
            DirectionState::Error => (0, Icon::Error),
            DirectionState::Reconnecting
            | DirectionState::SourceUnavailable
            | DirectionState::OutputUnavailable => (1, Icon::Degraded),
            DirectionState::Translating => (2, Icon::Translating),
            DirectionState::Starting => (3, Icon::Idle),
            DirectionState::Idle => (4, Icon::Idle),
            DirectionState::Stopped => (5, Icon::Stopped),
        }
    }

    #[test]
    fn the_highest_state_of_both_directions_wins_and_a_wins_ties() {
        for a in ALL {
            for b in ALL {
                let state = tray_state(&view(&[(a, 0.0, Tier::Paid), (b, 0.0, Tier::Paid)]));
                let top = if rank(b).0 < rank(a).0 { b } else { a };
                assert_eq!(state.icon, rank(top).1, "{a:?}/{b:?}");
                assert_eq!(
                    state.head,
                    format!("call - {}", state_name(top)),
                    "{a:?}/{b:?}"
                );
            }
        }
        let duplex = tray_state(&view(&[
            (DirectionState::Translating, 0.0, Tier::Paid),
            (DirectionState::Reconnecting, 0.0, Tier::Paid),
        ]));
        assert_eq!(
            (duplex.icon, duplex.head.as_str()),
            (Icon::Degraded, "call - reconnecting")
        );
    }

    #[test]
    fn tooltip_sums_paid_costs_and_notes_free_keys() {
        let paid = view(&[(DirectionState::Translating, 0.0123, Tier::Paid)]);
        assert_eq!(tray_state(&paid).tooltip(), "call - translating - ~$0.0123");
        let mixed = view(&[
            (DirectionState::Translating, 0.02, Tier::Paid),
            (DirectionState::Idle, 0.0, Tier::Free),
        ]);
        assert_eq!(
            tray_state(&mixed).tooltip(),
            "call - translating - ~$0.0200 + free tier (data may be used by the provider)"
        );
        assert_eq!(tray_state(&RunView::default()).tooltip(), "stopped");
    }

    #[test]
    fn a_retained_error_shows_the_error_icon_and_message() {
        let failed = RunView {
            error: Some(RunError {
                profile: Some("video".into()),
                message: "API key not valid".into(),
            }),
            ..RunView::default()
        };
        let state = tray_state(&failed);
        assert_eq!(state.icon, Icon::Error);
        assert_eq!(state.tooltip(), "video - error: API key not valid");
    }

    #[test]
    fn cost_changes_pass_at_most_every_five_seconds_state_changes_at_once() {
        let t0 = Instant::now();
        let mut throttle = TrayThrottle::default();
        let at = |usd, state| tray_state(&view(&[(state, usd, Tier::Paid)]));
        let translating = DirectionState::Translating;
        assert!(throttle.update(at(0.01, translating), t0).is_some());
        assert_eq!(
            throttle.update(at(0.02, translating), t0 + Duration::from_secs(1)),
            None
        );
        assert_eq!(throttle.due(), Some(t0 + COST_EVERY));
        let idle = throttle.update(at(0.02, DirectionState::Idle), t0 + Duration::from_secs(2));
        assert_eq!(idle.unwrap().head, "call - idle");
        assert_eq!(
            throttle.update(at(0.03, DirectionState::Idle), t0 + Duration::from_secs(3)),
            None
        );
        assert_eq!(throttle.poll(t0 + Duration::from_secs(6)), None);
        let released = throttle.poll(t0 + Duration::from_secs(7)).unwrap();
        assert_eq!(released.cost.as_deref(), Some("~$0.0300"));
    }
}
