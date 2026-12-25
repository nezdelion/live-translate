//! What the window shows: values only, the texts for them belong to the view.

use std::collections::BTreeMap;

use lt_engine::api::{ApiError, KeyInfo};
use lt_engine::config::{DeviceKind, Tier};
use lt_engine::ports::{Endpoint, RunInfo};
use lt_engine::provider::{Language, ProviderError};

use super::wizard::Wizard;
use crate::tray::Icon;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct View {
    /// The config has been read, or could not be.
    pub loaded: bool,
    /// The system has no virtual devices: no wizard and no new rows.
    pub manual_setup: bool,
    /// That set up the first translation of the profile in the terminal, where only they can.
    pub commands: Vec<String>,
    pub profiles: Vec<String>,
    /// The active profile, whose rows are shown.
    pub profile: Option<String>,
    pub rows: Vec<Row>,
    pub control: Control,
    pub problem: Option<Problem>,
    /// Applications that get the user's voice without translation.
    pub untranslated_voice: Vec<String>,
    /// LT listens to a real microphone.
    pub microphone_in_use: bool,
    /// Estimate for the current or the last run; `None` when it is zero.
    pub cost_usd: Option<f64>,
    pub icon: Icon,
    /// Choices for the rows.
    pub keys: Vec<KeyInfo>,
    pub outputs: Vec<Endpoint>,
    pub microphones: Vec<Endpoint>,
    /// Shown instead of the profile.
    pub wizard: Option<Wizard>,
    pub new_row: NewRowOptions,
    pub addition: Addition,
    /// What came of the last command for a key, by its name.
    pub key_results: BTreeMap<String, KeyResult>,
    /// Where the keys of a provider are sent, by its id, when the config changes that.
    pub changed_addresses: BTreeMap<String, Vec<String>>,
    pub settings: Settings,
}

/// What the Start/Stop button does, or why it is disabled.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Control {
    #[default]
    NoProfile,
    AllRowsOff,
    RunsElsewhere(RunInfo),
    Start,
    Stop,
}

/// A failure that belongs to no row.
#[derive(Debug, Clone, PartialEq)]
pub enum Problem {
    Config(ApiError),
    Audio(ApiError),
    Start(ApiError),
    /// Something of a removed row, profile or key is still there.
    Leftover(ApiError),
    /// The original could not be restored at start and may be silent.
    Restore(ApiError),
    /// Stored keys cannot be read now.
    Keys(String),
}

/// What a row added to the active profile gets, and what may be added.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NewRowOptions {
    /// The profile does not translate the user's voice yet.
    pub my_voice: bool,
    /// Of the key the row gets; `None` when there is no key for it.
    pub tier: Option<Tier>,
    /// As [`Row::languages`].
    pub languages: Vec<Language>,
}

/// What came of adding a row.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum Addition {
    #[default]
    None,
    Saving,
    /// With what to pick in the application.
    Added(LtDevice),
    Refused(ApiError),
}

/// Whether a key can be used.
#[derive(Debug, Clone, PartialEq)]
pub enum KeyVerdict {
    Works,
    Rejected(ProviderError),
    /// The provider could not tell, for example without network.
    NotChecked(ProviderError),
    /// The provider of the key has other addresses now: these.
    NotApproved(Vec<String>),
    Unusable(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct KeyCheck {
    pub verdict: KeyVerdict,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum KeyResult {
    Working,
    Checked(KeyCheck),
    /// Not removed: these rows use it.
    InUse(Vec<KeyUser>),
    /// Not removed.
    Refused(ApiError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyUser {
    pub profile: String,
    pub row: Caption,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Settings {
    pub launch_at_login: bool,
    /// Start the last profile when the app starts.
    pub start_last_profile: bool,
    /// Why the last change of the two was refused.
    pub refused: Option<ApiError>,
    /// The profile being deleted.
    pub deleting: Option<String>,
    /// The profile that was not deleted, and why.
    pub not_deleted: Option<(String, ApiError)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    /// Direction id.
    pub id: String,
    pub caption: Caption,
    /// Route by device descriptions; `from` is `None` when there is no such device, `to` for
    /// the system output.
    pub from: Option<String>,
    pub to: Option<String>,
    pub language: String,
    /// What the key's provider translates into; empty when any code is accepted.
    pub languages: Vec<Language>,
    pub key: String,
    pub key_empty: bool,
    pub enabled: bool,
    pub state: RowState,
    pub device: RowDevice,
    /// What to pick in the application.
    pub lt_device: Option<LtDevice>,
    pub original: Original,
    /// A change is being saved.
    pub saving: bool,
    /// Why the last change was refused.
    pub refused: Option<ApiError>,
    /// Why the original does not play where the translation does.
    pub original_problem: Option<OriginalProblem>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Caption {
    IHear,
    Named(String),
    TheyHearMe,
    Translation,
}

/// The real device of a row, by endpoint name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowDevice {
    /// The devices have not been read yet.
    Unknown,
    /// `None`: the system output.
    Output(Option<String>),
    Microphone(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LtDevice {
    pub description: String,
    pub kind: DeviceKind,
}

/// The original under the translation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Original {
    /// The row has no LT device.
    Unavailable,
    Off,
    On {
        volume: f64,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum OriginalProblem {
    /// There is no system output to play it into, or that is an LT device.
    NoDevice,
    Failed(ApiError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowState {
    Off,
    Stopped,
    Failed(Cause),
    /// The device is missing; with the engine's reason unless its event was missed.
    NoSource(Option<String>),
    NoOutput(Option<String>),
    NoAnswer {
        original_plays: bool,
    },
    Reconnecting,
    Starting,
    /// No application uses the row's LT device.
    NothingConnected,
    Translating {
        /// The last translated phrase of the run.
        phrase: Option<String>,
    },
    WaitingForSpeech,
}

impl RowState {
    /// The user has to look at the row.
    pub fn needs_attention(&self) -> bool {
        matches!(
            self,
            Self::Failed(_) | Self::NoSource(_) | Self::NoOutput(_) | Self::NoAnswer { .. }
        )
    }
}

/// Why a row stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cause {
    KeyRejected,
    KeyEmpty,
    KeyNotApproved,
    Other(String),
    /// The event was missed.
    Unknown,
}
