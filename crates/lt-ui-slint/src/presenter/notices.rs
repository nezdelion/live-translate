//! What the user is told while the window is hidden.

use std::collections::HashMap;
use std::mem::{Discriminant, discriminant};
use std::time::Duration;

use lt_engine::api::ApiError;
use tokio::time::Instant;

use super::model::{Caption, Cause, RowState, View};
use crate::tray::Icon;

/// A notification of the same kind and row is not repeated sooner.
const QUIET: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq)]
pub enum Notification {
    RowFailed {
        row: Caption,
        cause: Cause,
    },
    /// These applications get the user's voice without translation.
    UntranslatedVoice(Vec<String>),
    AudioLost,
    StartFailed(ApiError),
}

/// Finds what became wrong between two views.
#[derive(Default)]
pub(super) struct Notices {
    profile: Option<String>,
    failed: Vec<String>,
    voice: bool,
    audio_lost: bool,
    start_failed: bool,
    shown: HashMap<(Discriminant<Notification>, String), Instant>,
}

impl Notices {
    /// What to tell now that `view` is current, and nothing unless `hidden`.
    pub fn after(
        &mut self,
        view: &View,
        audio_lost: bool,
        start_error: Option<&ApiError>,
        hidden: bool,
    ) -> Vec<Notification> {
        let mut new = Vec::new();
        if self.profile != view.profile {
            self.profile.clone_from(&view.profile);
            self.failed.clear();
        }
        let mut failed = Vec::new();
        for row in &view.rows {
            if let RowState::Failed(cause) = &row.state {
                if !self.failed.contains(&row.id) {
                    let (caption, cause) = (row.caption.clone(), cause.clone());
                    let failure = Notification::RowFailed {
                        row: caption,
                        cause,
                    };
                    new.push((row.id.clone(), failure));
                }
                failed.push(row.id.clone());
            }
        }
        self.failed = failed;

        let voice = !view.untranslated_voice.is_empty();
        if voice && !self.voice && view.icon != Icon::Stopped {
            let applications = view.untranslated_voice.clone();
            new.push((String::new(), Notification::UntranslatedVoice(applications)));
        }
        self.voice = voice;
        if audio_lost && !self.audio_lost {
            new.push((String::new(), Notification::AudioLost));
        }
        self.audio_lost = audio_lost;
        if let Some(e) = start_error
            && !self.start_failed
        {
            new.push((String::new(), Notification::StartFailed(e.clone())));
        }
        self.start_failed = start_error.is_some();

        let now = Instant::now();
        new.retain(|(row, notification)| {
            let key = (discriminant(notification), row.clone());
            let due = hidden && self.shown.get(&key).is_none_or(|at| now - *at >= QUIET);
            if due {
                self.shown.insert(key, now);
            }
            due
        });
        new.into_iter().map(|(_, n)| n).collect()
    }
}
