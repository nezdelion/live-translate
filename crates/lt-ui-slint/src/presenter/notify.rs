//! Error notifications: which failures notify, at most one per kind per minute, and the
//! page each opens.

use std::collections::HashMap;
use std::time::Duration;

use lt_engine::api::{ApiError, Outcome};
use lt_engine::provider::ProviderErrorKind;
use tokio::time::Instant;

use super::Page;
use super::reducer::Ended;
use super::run_control::Source;

/// One notification per kind within this time.
pub const PER_KIND: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Key,
    Provider,
    Start,
}

impl Kind {
    pub fn page(self) -> Page {
        match self {
            Kind::Key => Page::Keys,
            Kind::Provider => Page::Providers,
            Kind::Start => Page::Run,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub kind: Kind,
    pub summary: String,
    pub body: String,
}

impl Notice {
    pub fn page(&self) -> Page {
        self.kind.page()
    }
}

/// Notifies only while the window is hidden, rate-limited per kind.
#[derive(Default)]
pub struct Policy {
    last: HashMap<Kind, Instant>,
}

impl Policy {
    fn allow(&mut self, kind: Kind, now: Instant) -> bool {
        if self.last.get(&kind).is_some_and(|&at| now < at + PER_KIND) {
            return false;
        }
        self.last.insert(kind, now);
        true
    }

    /// A run that ended by itself; the reducer raises each run once.
    pub fn ended(&mut self, end: &Ended, hidden: bool, now: Instant) -> Option<Notice> {
        let Outcome::Fatal(fatal) = &end.end.outcome else {
            return None;
        };
        let kind = match fatal.kind? {
            ProviderErrorKind::InvalidKey | ProviderErrorKind::PermissionDenied => Kind::Key,
            ProviderErrorKind::ModelConfig | ProviderErrorKind::Unsupported => Kind::Provider,
            _ => return None,
        };
        if !hidden || !self.allow(kind, now) {
            return None;
        }
        let profile = end.profile.as_deref().unwrap_or("ad-hoc run");
        let summary = match (&fatal.key, kind) {
            (Some(key), Kind::Key) => format!("{profile} stopped: key `{key}` was rejected"),
            _ => format!("{profile} stopped"),
        };
        Some(Notice {
            kind,
            summary,
            body: fatal.message.clone(),
        })
    }

    /// A failed start of the current command; starts from the window never notify.
    pub fn start_failed(
        &mut self,
        profile: Option<&str>,
        source: Source,
        error: &ApiError,
        hidden: bool,
        now: Instant,
    ) -> Option<Notice> {
        if source == Source::Window || !hidden || !self.allow(Kind::Start, now) {
            return None;
        }
        Some(Notice {
            kind: Kind::Start,
            summary: format!("{} could not start", profile.unwrap_or("The last profile")),
            body: error.to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use lt_engine::api::{FatalError, RunEnd};

    use super::*;

    fn fatal(kind: ProviderErrorKind) -> Ended {
        Ended {
            profile: Some("video".into()),
            end: RunEnd {
                run_id: 1,
                outcome: Outcome::Fatal(FatalError {
                    direction: Some('B'),
                    key: Some("work".into()),
                    kind: Some(kind),
                    message: "direction B (key `work`): API key not valid".into(),
                }),
                usage: Vec::new(),
            },
        }
    }

    #[tokio::test(start_paused = true)]
    async fn one_notification_per_kind_per_minute_while_hidden() {
        let mut policy = Policy::default();
        let start = Instant::now();
        let key = fatal(ProviderErrorKind::InvalidKey);
        let first = policy.ended(&key, true, start).unwrap();
        assert_eq!(
            (first.page(), first.summary.as_str()),
            (Page::Keys, "video stopped: key `work` was rejected")
        );
        tokio::time::advance(Duration::from_secs(30)).await;
        assert_eq!(policy.ended(&key, true, Instant::now()), None);
        // Another kind within the minute still notifies.
        let model = policy.ended(&fatal(ProviderErrorKind::ModelConfig), true, Instant::now());
        assert_eq!(model.unwrap().page(), Page::Providers);
        tokio::time::advance(Duration::from_secs(29)).await;
        assert_eq!(policy.ended(&key, true, Instant::now()), None);
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(policy.ended(&key, true, Instant::now()).is_some());
        // Visible window: no notification.
        let mut fresh = Policy::default();
        assert_eq!(fresh.ended(&key, false, Instant::now()), None);
    }

    #[tokio::test(start_paused = true)]
    async fn recoverable_ends_and_window_starts_do_not_notify() {
        let mut policy = Policy::default();
        let now = Instant::now();
        assert_eq!(
            policy.ended(&fatal(ProviderErrorKind::Network), true, now),
            None
        );
        let mut stopped = fatal(ProviderErrorKind::InvalidKey);
        stopped.end.outcome = Outcome::Stopped;
        assert_eq!(policy.ended(&stopped, true, now), None);

        let missing = ApiError::Failed("endpoint `mic` not found".into());
        assert_eq!(
            policy.start_failed(Some("call"), Source::Window, &missing, true, now),
            None
        );
        let tray = policy
            .start_failed(Some("call"), Source::Tray, &missing, true, now)
            .unwrap();
        assert_eq!(
            (tray.page(), tray.summary.as_str()),
            (Page::Run, "call could not start")
        );
        let last = Policy::default()
            .start_failed(None, Source::AutoStart, &missing, true, now)
            .unwrap();
        assert_eq!(last.summary, "The last profile could not start");
    }
}
