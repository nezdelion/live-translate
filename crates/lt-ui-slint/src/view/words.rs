//! Plain words for the values of the presenter.

use lt_engine::config::{DeviceKind, Tier};

use crate::notifier::Notice;
use crate::presenter::{Caption, Cause, LtDevice, Notification, View};
use crate::texts::{Texts, fill};

pub fn caption(t: &Texts, caption: &Caption) -> String {
    match caption {
        Caption::IHear => t.i_hear.into(),
        Caption::Named(name) => name.clone(),
        Caption::TheyHearMe => t.they_hear_me.into(),
        Caption::Translation => t.translation.into(),
    }
}

/// Why a row stopped, and what the engine said when nothing better is known.
pub fn cause(t: &Texts, cause: &Cause) -> (&'static str, Option<String>) {
    match cause {
        Cause::KeyRejected => (t.state_key_rejected, None),
        Cause::KeyEmpty => (t.state_key_empty, None),
        Cause::KeyNotApproved => (t.state_key_address, None),
        Cause::Other(message) => (t.state_failed, Some(details(t, message))),
        Cause::Unknown => (t.state_failed, None),
    }
}

pub fn details(t: &Texts, what: &impl ToString) -> String {
    fill(t.details, &what.to_string())
}

pub fn key_kind(t: &Texts, tier: Tier) -> &'static str {
    match tier {
        Tier::Free => t.free_key,
        Tier::Paid => t.paid_key,
    }
}

/// Where a key of `provider` goes, unless that is the usual address.
pub fn goes_to(t: &Texts, view: &View, provider: &str) -> String {
    let addresses = view.changed_addresses.get(provider);
    addresses.map_or_default(|addresses| fill(t.key_goes_to, &addresses.join("\n")))
}

/// What to pick in the application.
pub fn pick(t: &Texts, device: &LtDevice) -> String {
    let text = match device.kind {
        DeviceKind::Speaker => t.hint_pick_output,
        DeviceKind::Mic => t.hint_pick_microphone,
    };
    fill(text, &device.description)
}

pub fn voice(t: &Texts, applications: &[String]) -> String {
    fill(t.voice_hears, &applications.join(", "))
}

pub fn notice(t: &Texts, notification: &Notification) -> Notice {
    let (summary, body) = match notification {
        Notification::RowFailed { row, cause: why } => {
            let (text, detail) = cause(t, why);
            let body = detail.map_or(text.into(), |detail| format!("{text}. {detail}"));
            (fill(t.row_failed, &caption(t, row)), body)
        }
        Notification::UntranslatedVoice(applications) => {
            (t.voice_title.into(), voice(t, applications))
        }
        Notification::AudioLost => (t.problem_audio.into(), t.audio_lost_wait.into()),
        Notification::StartFailed(e) => (t.problem_start.into(), details(t, e)),
    };
    Notice { summary, body }
}
