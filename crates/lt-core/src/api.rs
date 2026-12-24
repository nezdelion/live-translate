//! Frontend-neutral API types: requests, events, status and outcomes.

use serde::{Deserialize, Serialize};

use crate::config::{Device, Direction, Provider, Tier};
use crate::cost::Cost;
use crate::credential::Credential;
use crate::ports::{Endpoint, Origin, RunInfo};
use crate::provider::{Capabilities, Endpoints, ProviderError, ProviderErrorKind};
use crate::validate::ValidationError;

/// Identifies one run; events of retired runs can be told apart.
pub type RunId = u64;

/// What to start.
#[derive(Debug, Clone, PartialEq)]
pub enum StartRequest {
    Profile(String),
    /// The last profile that started successfully.
    Last,
    /// One unsaved direction; the last profile stays unchanged.
    AdHoc(Direction),
}

/// Adds or replaces a key. Not serializable: it carries the value.
#[derive(Debug)]
pub struct AddKey {
    pub name: String,
    pub provider: String,
    pub tier: Tier,
    pub env_var: Option<String>,
    pub value: Option<Credential>,
    pub replace: bool,
}

/// A whole-config replacement based on the file revision it was exported from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Draft {
    pub revision: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub auto_start: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

// Names of the objects the setup owns.
pub const SETUP_PROFILE: &str = "main";
pub const SETUP_LISTEN_DEVICE: &str = "lt_listen";
pub const SETUP_SPEAK_DEVICE: &str = "lt_speak";
pub const SETUP_LISTEN_DIRECTION: &str = "listen";
pub const SETUP_SPEAK_DIRECTION: &str = "speak";

/// Request for the engine's one-step setup of a profile and its virtual devices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Setup {
    pub profile: String,
    pub key: String,
    pub language: String,
    pub output: String,
    /// Translating the user's own speech; `None` sets up listening only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speech: Option<Speech>,
}

/// Speech-translation part of [`Setup`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Speech {
    pub language: String,
    pub microphone: String,
    /// Whether `lt_speak` has passthrough; `None` keeps an existing device's state and turns it on
    /// for a new one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passthrough: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectionState {
    Off,
    Stopped,
    Starting,
    Idle,
    Translating,
    Reconnecting,
    SourceUnavailable,
    OutputUnavailable,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptKind {
    Heard,
    Said,
}

/// Audio counted for billing over a whole run, in seconds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub sent: f64,
    pub received: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DirectionUsage {
    pub direction: String,
    pub key: String,
    /// Keys that accrued usage when different from `[key]` alone (empty otherwise).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<String>,
    pub usage: Usage,
    pub cost: Cost,
    /// Whether this direction ended with a fatal error at any point during the run.
    #[serde(default)]
    pub fatal: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Outcome {
    Stopped,
    Fatal(FatalError),
}

/// Why a run ended by itself. Never contains a key value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FatalError {
    pub direction: Option<String>,
    pub key: Option<String>,
    pub kind: Option<ProviderErrorKind>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunEnd {
    pub run_id: RunId,
    pub outcome: Outcome,
    pub usage: Vec<DirectionUsage>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub run_id: Option<RunId>,
    pub seq: u64,
    pub kind: EventKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventKind {
    RunStarted {
        profile: Option<String>,
    },
    State {
        direction: String,
        state: DirectionState,
        detail: Option<String>,
    },
    Transcript {
        direction: String,
        kind: TranscriptKind,
        text: String,
    },
    TurnEnd {
        direction: String,
    },
    Usage {
        usage: Vec<DirectionUsage>,
    },
    Warning {
        direction: Option<String>,
        message: String,
    },
    Error {
        direction: Option<String>,
        message: String,
    },
    Passthrough {
        device: String,
        target_volume: f64,
        applied: bool,
        reason: PassthroughReason,
    },
    RunEnded(RunEnd),
}

/// Why a device's passthrough has its current target volume.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PassthroughReason {
    Translating,
    TranslationLost,
    NoRun,
    UserChange,
}

impl std::fmt::Display for PassthroughReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PassthroughReason::Translating => f.write_str("translating"),
            PassthroughReason::TranslationLost => f.write_str("translation lost"),
            PassthroughReason::NoRun => f.write_str("no run"),
            PassthroughReason::UserChange => f.write_str("user change"),
        }
    }
}

/// Link state of a passthrough loopback on the audio server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PassthroughLink {
    Linked,
    Waiting,
    Missing,
}

impl std::fmt::Display for PassthroughLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PassthroughLink::Linked => f.write_str("linked"),
            PassthroughLink::Waiting => f.write_str("waiting"),
            PassthroughLink::Missing => f.write_str("missing"),
        }
    }
}

/// Observed and desired passthrough state of a managed device.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PassthroughStatus {
    pub target: String,
    pub original_volume: f64,
    /// Current linear amplitude (0.0-1.0) read from the server; `None` when the stream is missing.
    pub volume: Option<f64>,
    /// Effective target volume from this process's applier; `None` while another process runs.
    pub target_volume: Option<f64>,
    /// Reason for `target_volume`; `None` while another process runs.
    pub reason: Option<PassthroughReason>,
    /// Whether `target_volume` has been applied; `None` while another process runs.
    pub applied: Option<bool>,
    pub link: PassthroughLink,
    /// Active run in another process, when this process does not know its targets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<RunInfo>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DirectionStatus {
    pub direction: String,
    pub state: DirectionState,
    pub usage: DirectionUsage,
    /// Why the direction is in `Error`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<FatalError>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunStatus {
    pub run_id: RunId,
    pub profile: Option<String>,
    pub directions: Vec<DirectionStatus>,
    /// Usage of directions that were removed from the profile during this run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed_usage: Vec<DirectionUsage>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Status {
    pub run: Option<RunStatus>,
    pub last_outcome: Option<RunEnd>,
    /// Sequence number of the latest published event.
    pub seq: u64,
}

/// What a subscriber receives: events in order, or how many it missed by falling behind.
#[derive(Debug, Clone, PartialEq)]
pub enum Delivery {
    Event(Event),
    /// This many events were lost; resynchronize from `status()`.
    Lagged(u64),
}

/// Result of an engine shutdown.
#[derive(Debug, Clone, PartialEq)]
pub struct ShutdownReport {
    /// How the run ended, if one was active.
    pub end: Option<RunEnd>,
    /// Teardown work still unfinished at the deadline, abandoned.
    pub abandoned: Vec<String>,
}

// ---------------------------------------------------------------- devices

#[derive(Debug, Clone, PartialEq)]
pub struct DeviceList {
    /// Every sink and source on the audio server.
    pub endpoints: Vec<Endpoint>,
    /// Managed devices of the config.
    pub devices: Vec<DeviceStatus>,
    /// Managed ids found on the server but not in the config (left by a crash).
    pub orphans: Vec<String>,
    /// System default audio output endpoint, if known.
    pub default_sink: Option<String>,
    /// The run of another process, if one is active.
    pub other_run: Option<RunInfo>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DeviceStatus {
    pub device: Device,
    pub presence: Presence,
    pub passthrough: Option<PassthroughStatus>,
    /// Application names of non-managed streams currently linked to this device.
    pub clients: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presence {
    Present,
    Missing,
    /// Some endpoints exist, some do not; removing again completes the removal.
    Partial,
}

// ---------------------------------------------------------------- providers and keys

#[derive(Debug, Clone, PartialEq)]
pub struct ProviderInfo {
    pub id: String,
    pub provider: Provider,
    /// Effective endpoints, model and capabilities, or why the provider is unavailable.
    pub details: Result<ProviderDetails, String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProviderDetails {
    pub endpoints: Endpoints,
    pub model: String,
    pub capabilities: Capabilities,
}

/// A key as frontends may show it: never the value.
#[derive(Debug, Clone, PartialEq)]
pub struct KeyInfo {
    pub name: String,
    pub provider: String,
    pub tier: Tier,
    pub env_var: Option<String>,
    /// Where the value would come from, and its length; `None` without a value, an error when
    /// the secret store cannot be read.
    pub value: Result<Option<(Origin, usize)>, String>,
    /// Usable with the provider's current endpoints.
    pub approved: bool,
    /// Warning from resolving the value (for example secret-store fallback to env).
    pub warning: Option<String>,
}

impl KeyInfo {
    /// Known to have no value, unlike a value that cannot be read now.
    pub fn is_empty(&self) -> bool {
        self.value == Ok(None)
    }

    /// Data-use note of free keys.
    pub fn note(&self) -> Option<&'static str> {
        self.tier.note()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct KeyCheck {
    pub name: String,
    pub provider: String,
    pub tier: Tier,
    /// `Ok` when the provider accepted the key; otherwise why it is unusable.
    pub result: Result<(), KeyProblem>,
}

impl KeyCheck {
    /// Data-use note of free keys.
    pub fn note(&self) -> Option<&'static str> {
        self.tier.note()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum KeyProblem {
    /// Rejected or not reachable at the provider; the message is sanitized.
    Provider(ProviderError),
    /// Not checked: no value, not approved, unknown kind.
    Unusable(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct KeyReport {
    pub checks: Vec<KeyCheck>,
    /// For example two keys of different tiers sharing one value.
    pub warnings: Vec<String>,
}

/// A stored key usable by setup: verified by its provider, or left unchecked after a
/// non-rejection failure (for example no network or exhausted quota).
#[derive(Debug, Clone, PartialEq)]
pub struct WorkingKey {
    pub name: String,
    pub provider: String,
    pub tier: Tier,
    /// `None` when the provider accepted the key; `Some(error)` when it could not be checked.
    pub unchecked: Option<ProviderError>,
    pub warnings: Vec<String>,
}

/// Target key for a pasted API key value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyTarget {
    pub name: String,
    pub provider: String,
    pub tier: Tier,
    pub env_var: Option<String>,
    pub replace: bool,
}

/// Why a pasted API key value cannot be stored into the target key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyTargetError {
    NotApproved { name: String, provider: String },
    Unreadable { name: String, error: String },
}

/// Error returned by engine commands; frontends map it to exit codes and messages.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ApiError {
    #[error("{}", join(.0))]
    Invalid(Vec<ValidationError>),
    #[error("{0}")]
    RunElsewhere(RunInfo),
    #[error("no default profile")]
    NoDefaultProfile { profiles: Vec<String> },
    #[error("config changed meanwhile")]
    StaleDraft,
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Failed(String),
}

fn join(errors: &[ValidationError]) -> String {
    errors
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}
