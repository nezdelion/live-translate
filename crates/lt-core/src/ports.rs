//! Platform and adapter ports the engine is written against.

use std::collections::HashMap;
use std::fmt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::api::PassthroughLink;
use crate::audio::Chunk;
use crate::config::Device;
use crate::credential::Credential;

/// Error of an audio or device backend.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PlatformError {
    #[error("audio server unavailable: {0}")]
    ServerUnavailable(String),
    #[error("unsupported on this platform")]
    Unsupported,
    #[error("endpoint `{0}` not found")]
    NotFound(String),
    #[error("endpoint `{0}` already exists")]
    Conflict(String),
    #[error("`{0}` is not managed by live-translate")]
    NotManaged(String),
    #[error("device `{0}` partially removed; retry to complete the removal")]
    PartiallyRemoved(String),
    #[error("{0}")]
    Failed(String),
}

// ---------------------------------------------------------------- audio streams

/// Opens capture and playback streams on named endpoints with strict routing.
#[async_trait]
pub trait AudioBackend: Send + Sync {
    /// Captures `endpoint` (a source, or the monitor of a sink) as 16 kHz mono chunks.
    async fn open_capture(&self, endpoint: &str) -> Result<Box<dyn CaptureStream>, PlatformError>;
    /// Plays blocks pulled from `source` at `rate` into `target`.
    async fn open_playback(
        &self,
        target: &PlaybackTarget,
        rate: u32,
        source: Box<dyn BlockSource>,
        events: PlaybackEvents,
    ) -> Result<Box<dyn PlaybackStream>, PlatformError>;
}

/// Where a playback stream plays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaybackTarget {
    /// A named sink; nothing plays while it is missing or linked elsewhere.
    Endpoint(String),
    /// The system default output, followed when it changes and refused (reported as
    /// unavailable) while it is one of `avoid`, the run's sources.
    Default { avoid: Vec<String> },
}

#[derive(Debug, Clone, PartialEq)]
pub enum CaptureEvent {
    Chunk(Chunk),
    /// Audio was lost before reaching the consumer (queue overflow or ring overrun).
    Dropped(Duration),
    Available,
    Unavailable(String),
}

#[async_trait]
pub trait CaptureStream: Send {
    /// The next event; `None` after the stream is closed.
    async fn next(&mut self) -> Option<CaptureEvent>;
}

/// Pre-rendered audio pulled by the platform's real-time callback. Must not block or allocate.
pub trait BlockSource: Send {
    /// Fills `out` completely, with silence where nothing is ready.
    fn fill(&mut self, out: &mut [i16]);
}

/// Receives availability changes of a playback stream.
pub type PlaybackEvents = Arc<dyn Fn(PlaybackEvent) + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaybackEvent {
    Available,
    Unavailable(String),
    /// Resolved sink name the stream is currently routed to (for example the default sink).
    Routed(String),
}

pub trait PlaybackStream: Send {
    /// Updates the sink names a `PlaybackTarget::Default` stream must avoid routing to.
    fn set_avoid(&mut self, avoid: Vec<String>);
    /// Disconnects without draining audio queued in the audio server.
    fn deactivate(&mut self);
}

// ---------------------------------------------------------------- speech output

/// Opens paced speech outputs for directions.
#[async_trait]
pub trait SpeechOutputFactory: Send + Sync {
    async fn open(
        &self,
        target: &PlaybackTarget,
        base_speed: f64,
        events: OutputEvents,
    ) -> Result<Box<dyn SpeechOutput>, PlatformError>;
}

/// Receives warnings and availability changes of a speech output.
pub type OutputEvents = Arc<dyn Fn(OutputEvent) + Send + Sync>;

#[derive(Debug, Clone, PartialEq)]
pub enum OutputEvent {
    Available,
    Unavailable(String),
    /// Resolved sink name the output is currently routed to.
    Routed(String),
    /// Oldest unplayed audio was dropped to stay within the output capacity.
    Overflow(Duration),
}

/// Translated speech of one direction, organised in turns that play in push order.
pub trait SpeechOutput: Send {
    /// Appends 24 kHz s16le mono audio to `turn`; an id other than the newest turn's opens
    /// a new turn behind it.
    fn push(&self, turn: u64, pcm: &[i16]);
    /// No more audio will arrive for `turn`.
    fn end_turn(&self, turn: u64);
    /// Drops the unplayed audio of `turn`.
    fn cancel_turn(&self, turn: u64);
    /// Pending playback time at base speed.
    fn backlog(&self) -> Duration;
    /// Updates the sink names a default-output stream must avoid routing to.
    fn set_avoid(&mut self, avoid: Vec<String>);
    /// Drops all unplayed audio at once and disconnects without draining the audio server.
    fn deactivate(&mut self);
}

// ---------------------------------------------------------------- devices

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Endpoint {
    pub name: String,
    pub description: String,
    pub kind: EndpointKind,
    /// Managed device id this endpoint belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EndpointKind {
    /// Output applications play into.
    Sink,
    /// Input or microphone.
    Source,
}

/// Single audio-server snapshot: endpoints, managed passthroughs, clients, and default sink.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ObservedDevices {
    pub endpoints: Vec<Endpoint>,
    pub passthroughs: Vec<PassthroughStreamInfo>,
    /// Managed device id -> sorted, deduplicated client application names.
    pub clients: HashMap<String, Vec<String>>,
    /// System default audio output endpoint, if known.
    pub default_sink: Option<String>,
}

/// What the platform can do beyond streams on existing endpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Features {
    /// Virtual speakers and microphones can be created.
    pub virtual_devices: bool,
    /// The sound of a single application can be captured.
    pub apps: bool,
}

/// Lists endpoints and manages virtual devices on the host audio server.
#[async_trait]
pub trait DeviceBackend: Send + Sync {
    /// Without `virtual_devices` only `list`, `observe` and `default_sink` have to work.
    fn features(&self) -> Features;
    /// All sinks and sources, without sink monitors.
    async fn list(&self) -> Result<Vec<Endpoint>, PlatformError>;
    /// Lists endpoints, managed passthrough loopbacks and device clients from a single snapshot.
    async fn observe(&self) -> Result<ObservedDevices, PlatformError>;
    /// Current default audio sink name on the server, if known.
    async fn default_sink(&self) -> Result<Option<String>, PlatformError>;
    /// Creates the endpoints of `device`: a sink `<id>`, or for a microphone the playback
    /// sink `<id>_play` and the source `<id>`. Nothing is left behind on failure.
    async fn create(&self, device: &Device) -> Result<(), PlatformError>;
    /// Removes every endpoint of managed device `id`; returns whether any existed.
    async fn remove(&self, id: &str) -> Result<bool, PlatformError>;
    /// Checks that the persistence file can be overwritten (absent or generated by us).
    async fn check_persistence(&self) -> Result<(), PlatformError>;
    /// Regenerates the persistence file from the persistent devices among `devices`.
    async fn write_persistence(&self, devices: &[Device]) -> Result<(), PlatformError>;
    /// Reads the current persistence file bytes (or `None` if absent) for rollback.
    async fn snapshot_persistence(&self) -> Result<Option<Vec<u8>>, PlatformError>;
    /// Restores the persistence file to an earlier snapshot (`None` removes it).
    async fn restore_persistence(&self, bytes: Option<&[u8]>) -> Result<(), PlatformError>;
}

// ---------------------------------------------------------------- passthrough

/// One managed passthrough loopback observed on the audio server.
#[derive(Debug, Clone, PartialEq)]
pub struct PassthroughStreamInfo {
    /// Managed device id (`live-translate.managed`).
    pub device_id: String,
    /// Target endpoint name the loopback is configured for (`target.object`).
    pub target: Option<String>,
    /// Current linear amplitude (0.0-1.0) of the sink input.
    pub volume: Option<f64>,
    /// Whether the loopback is linked to its target, waiting for it, or missing.
    pub link: PassthroughLink,
}

/// Manages audio-server passthrough loopbacks and their volumes.
#[async_trait]
pub trait PassthroughControl: Send + Sync {
    /// Makes the server's passthrough loopbacks for `devices` match their config in a single
    /// snapshot: creates missing loopbacks, replaces ones with a different target, unloads
    /// duplicates or removes all when `device.passthrough` is `None`. Leaves a waiting loopback
    /// with matching target alone. Returns the ids of devices whose server loopbacks changed.
    async fn sync_passthroughs(&self, devices: &[Device]) -> Result<Vec<String>, PlatformError>;
    /// Sets the linear amplitude volume (0.0-1.0) of `device_id`'s passthrough stream.
    async fn set_volume(&self, device_id: &str, volume: f64) -> Result<(), PlatformError>;
    /// Reads the current linear amplitude volume (0.0-1.0) of every managed passthrough stream.
    async fn get_volumes(&self) -> Result<Vec<(String, f64)>, PlatformError>;
}

// ---------------------------------------------------------------- host services

/// Owner of the per-user run lease, as published for other processes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunInfo {
    pub pid: u32,
    pub run_id: u64,
    /// `None` for ad-hoc runs.
    pub profile: Option<String>,
    pub endpoints: Vec<String>,
    pub keys: Vec<String>,
    pub providers: Vec<String>,
}

impl fmt::Display for RunInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.profile {
            Some(profile) => write!(f, "profile `{profile}` runs in process {}", self.pid),
            None => write!(f, "an ad-hoc run runs in process {}", self.pid),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HostError {
    #[error("{0}")]
    RunElsewhere(RunInfo),
    #[error("{0}")]
    Failed(String),
}

/// Result of a durable file replacement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteOutcome {
    Committed,
    /// Failed before the rename: the old file is intact.
    NotCommitted(String),
    /// Renamed, but the directory sync failed: either file may be visible after a crash.
    Uncertain(String),
}

/// Held for as long as the guarded state must stay exclusive; released on drop.
pub trait Guard: Send {}

pub trait RunLease: Send {
    /// Republishes the owner info, for example after renaming the running profile.
    fn update(&mut self, info: &RunInfo) -> Result<(), HostError>;
}

/// Cross-process coordination and durable writes. Blocking; call off the async runtime.
pub trait HostServices: Send + Sync {
    /// Takes the per-user run lease and publishes `info`; fails with `RunElsewhere` when held.
    fn acquire_run_lease(&self, info: &RunInfo) -> Result<Box<dyn RunLease>, HostError>;
    /// The run of another process, if one holds the lease.
    fn active_run(&self) -> Result<Option<RunInfo>, HostError>;
    /// Exclusive lock around "check active run, then mutate"; blocks until taken.
    fn state_lock(&self) -> Result<Box<dyn Guard>, HostError>;
    fn atomic_write(&self, path: &Path, bytes: &[u8]) -> WriteOutcome;
}

// ---------------------------------------------------------------- secrets

/// Where a key value was found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    SecretStore,
    Env(String),
}

pub struct Resolved {
    pub value: Credential,
    pub origin: Origin,
    /// Set when the secret store failed and the environment value was used instead.
    pub warning: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SecretError {
    #[error("secret store unavailable: {0}")]
    Unavailable(String),
    #[error("{0}")]
    Failed(String),
}

/// Key values in the OS secret store under opaque ids, with environment fallback.
/// Blocking; call off the async runtime.
pub trait SecretStore: Send + Sync {
    /// The stored value of `secret_id`, else the non-empty value of `env`.
    fn get(
        &self,
        secret_id: Option<&str>,
        env: Option<&str>,
    ) -> Result<Option<Resolved>, SecretError>;
    fn set(&self, secret_id: &str, value: &Credential) -> Result<(), SecretError>;
    /// Deleting a missing entry succeeds.
    fn delete(&self, secret_id: &str) -> Result<(), SecretError>;
}
