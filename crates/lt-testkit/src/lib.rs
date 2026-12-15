//! Fake adapters for engine and frontend tests: scripted provider sessions, controllable
//! capture, recording outputs, in-memory devices and secrets, and the real host on a temp
//! runtime dir with injectable write faults. Used only as a dev-dependency.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use lt_core::Credential;
use lt_core::audio::{CHUNK_SAMPLES, Chunk};
use lt_core::config::{Device, DeviceKind, Provider};
use lt_core::ports::{
    AudioBackend, BlockSource, CaptureEvent, CaptureStream, DeviceBackend, Endpoint, EndpointKind,
    Guard, HostError, HostServices, Origin, OutputEvent, OutputEvents, PlatformError,
    PlaybackEvents, PlaybackStream, PlaybackTarget, Resolved, RunInfo, RunLease, SecretError,
    SecretStore, SpeechOutput, SpeechOutputFactory, WriteOutcome,
};
use lt_core::provider::{
    Capabilities, Connected, Endpoints, ProviderError, ProviderErrorKind, ProviderKind,
    SessionConfig, SessionEvent, SessionEvents, TargetLanguages, TranslatorSession, Voice,
};
use tokio::sync::{mpsc, oneshot};

pub const FAKE: &str = "fake";

pub fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().expect("fake state")
}

// ---------------------------------------------------------------- provider kind

/// What the next `connect` does.
pub enum Connect {
    Accept,
    WithInitialEvent(SessionEvent),
    /// Accepts setup, then the first read is this error.
    WithInitialError(ProviderError),
    Gated(oneshot::Receiver<()>),
    Fail(ProviderError),
    /// Never returns.
    Hang,
}

/// Behaviour of sessions this kind opens.
#[derive(Default)]
pub struct SessionFaults {
    pub hang_send: AtomicBool,
    pub hang_close: AtomicBool,
    send_gate: Mutex<Option<OpenGate>>,
}

type EventGate = (oneshot::Sender<()>, std::sync::mpsc::Receiver<()>);

/// One opened session, controlled by the test.
pub struct FakeSessionHandle {
    pub events: mpsc::UnboundedSender<Result<SessionEvent, ProviderError>>,
    /// First sample of every audio chunk sent, `None` for an end of stream.
    pub sent: Arc<Mutex<Vec<Option<i16>>>>,
    pub closed: Arc<AtomicBool>,
    pub config: SessionConfig,
    pub model: String,
    next_event_gate: Arc<Mutex<Option<EventGate>>>,
}

impl FakeSessionHandle {
    pub fn emit(&self, event: SessionEvent) {
        let _ = self.events.send(Ok(event));
    }

    pub fn fail(&self, error: ProviderError) {
        let _ = self.events.send(Err(error));
    }

    /// Holds one event after the provider read is ready in the current poll.
    /// Drive this from a multi-thread runtime so other tasks can continue.
    pub fn gate_next_event(&self) -> (oneshot::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (read, ready) = oneshot::channel();
        let (release, gate) = std::sync::mpsc::channel();
        *lock(&self.next_event_gate) = Some((read, gate));
        (ready, release)
    }

    pub fn sent(&self) -> Vec<Option<i16>> {
        lock(&self.sent).clone()
    }
}

pub struct FakeKind {
    pub id: &'static str,
    pub capabilities: Capabilities,
    pub script: Mutex<VecDeque<Connect>>,
    pub sessions: Mutex<Vec<FakeSessionHandle>>,
    pub connects: AtomicUsize,
    pub faults: Arc<SessionFaults>,
    /// Credential values seen by `verify`.
    pub verified: Mutex<Vec<String>>,
    pub voice_calls: AtomicUsize,
    pub voices_fail: AtomicBool,
    pub voices_error: Mutex<Option<ProviderError>>,
    pub voice_keys: Mutex<Vec<String>>,
    voices_gate: Mutex<Option<OpenGate>>,
}

pub fn full_capabilities() -> Capabilities {
    Capabilities {
        speech_output: true,
        voice_selection: true,
        voice_replication: true,
        echo: true,
        source_auto_detect: true,
        source_selection: false,
        target_languages: TargetLanguages::Any,
    }
}

impl FakeKind {
    pub fn new(id: &'static str, capabilities: Capabilities) -> Arc<Self> {
        Arc::new(Self {
            id,
            capabilities,
            script: Mutex::new(VecDeque::new()),
            sessions: Mutex::new(Vec::new()),
            connects: AtomicUsize::new(0),
            faults: Arc::new(SessionFaults::default()),
            verified: Mutex::new(Vec::new()),
            voice_calls: AtomicUsize::new(0),
            voices_fail: AtomicBool::new(false),
            voices_error: Mutex::new(None),
            voice_keys: Mutex::new(Vec::new()),
            voices_gate: Mutex::new(None),
        })
    }

    pub fn script(&self, connect: Connect) {
        lock(&self.script).push_back(connect);
    }

    pub fn gate_connect(&self) -> oneshot::Sender<()> {
        let (release, gate) = oneshot::channel();
        self.script(Connect::Gated(gate));
        release
    }

    /// Holds the next audio send after it has started.
    pub fn gate_send(&self) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (entered, wait) = oneshot::channel();
        let (release, gate) = oneshot::channel();
        *lock(&self.faults.send_gate) = Some((entered, gate));
        (wait, release)
    }

    /// Holds the next voice lookup once it has reached the provider.
    pub fn gate_voices(&self) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (entered, wait) = oneshot::channel();
        let (release, gate) = oneshot::channel();
        *lock(&self.voices_gate) = Some((entered, gate));
        (wait, release)
    }

    pub fn session_count(&self) -> usize {
        lock(&self.sessions).len()
    }

    pub fn with_session<T>(&self, index: usize, f: impl FnOnce(&FakeSessionHandle) -> T) -> T {
        f(&lock(&self.sessions)[index])
    }

    /// The service ends session `index` normally.
    pub fn end(&self, index: usize) {
        lock(&self.sessions)[index].events = mpsc::unbounded_channel().0;
    }
}

struct FakeSession {
    sent: Arc<Mutex<Vec<Option<i16>>>>,
    closed: Arc<AtomicBool>,
    faults: Arc<SessionFaults>,
}

impl FakeSession {
    async fn maybe_hang(&self, flag: &AtomicBool) {
        if flag.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
    }
}

#[async_trait]
impl TranslatorSession for FakeSession {
    async fn send_audio(&mut self, pcm: &[i16]) -> Result<(), ProviderError> {
        self.maybe_hang(&self.faults.hang_send).await;
        let gate = lock(&self.faults.send_gate).take();
        if let Some((entered, gate)) = gate {
            let _ = entered.send(());
            gate.await.expect("release fake send");
        }
        lock(&self.sent).push(pcm.first().copied());
        Ok(())
    }

    async fn end_stream(&mut self) -> Result<(), ProviderError> {
        lock(&self.sent).push(None);
        Ok(())
    }

    async fn close(&mut self) {
        self.maybe_hang(&self.faults.hang_close).await;
        self.closed.store(true, Ordering::SeqCst);
    }
}

struct FakeEvents {
    rx: mpsc::UnboundedReceiver<Result<SessionEvent, ProviderError>>,
    next_event_gate: Arc<Mutex<Option<EventGate>>>,
}

#[async_trait]
impl SessionEvents for FakeEvents {
    async fn next(&mut self) -> Option<Result<SessionEvent, ProviderError>> {
        let event = self.rx.recv().await;
        let gate = lock(&self.next_event_gate).take();
        if let Some((read, gate)) = gate {
            let _ = read.send(());
            let _ = gate.recv();
        }
        event
    }
}

#[async_trait]
impl ProviderKind for FakeKind {
    fn id(&self) -> &'static str {
        self.id
    }

    fn capabilities(&self) -> Capabilities {
        self.capabilities.clone()
    }

    fn validate_instance(&self, _: &Provider) -> Vec<String> {
        Vec::new()
    }

    fn endpoints(&self, provider: &Provider) -> Endpoints {
        Endpoints {
            session: provider
                .session_endpoint
                .clone()
                .unwrap_or_else(|| "wss://fake.example/ws".into()),
            rest: provider.rest_endpoint.clone().or_else(|| {
                provider
                    .session_endpoint
                    .is_none()
                    .then(|| "https://fake.example".into())
            }),
        }
    }

    fn model(&self, provider: &Provider) -> String {
        provider
            .model
            .clone()
            .unwrap_or_else(|| "fake-model".into())
    }

    async fn connect(
        &self,
        provider: &Provider,
        config: &SessionConfig,
        _: &Credential,
    ) -> Result<Connected, ProviderError> {
        self.connects.fetch_add(1, Ordering::SeqCst);
        let next = lock(&self.script).pop_front().unwrap_or(Connect::Accept);
        let initial = match next {
            Connect::Fail(error) => return Err(error),
            Connect::Hang => std::future::pending().await,
            Connect::Gated(gate) => {
                gate.await.expect("release fake connect");
                None
            }
            Connect::Accept => None,
            Connect::WithInitialEvent(event) => Some(Ok(event)),
            Connect::WithInitialError(error) => Some(Err(error)),
        };
        let (tx, rx) = mpsc::unbounded_channel();
        if let Some(event) = initial {
            tx.send(event).unwrap();
        }
        let sent = Arc::new(Mutex::new(Vec::new()));
        let closed = Arc::new(AtomicBool::new(false));
        let next_event_gate = Arc::new(Mutex::new(None));
        lock(&self.sessions).push(FakeSessionHandle {
            events: tx,
            sent: sent.clone(),
            closed: closed.clone(),
            config: config.clone(),
            model: self.model(provider),
            next_event_gate: next_event_gate.clone(),
        });
        Ok(Connected {
            session: Box::new(FakeSession {
                sent,
                closed,
                faults: self.faults.clone(),
            }),
            events: Box::new(FakeEvents {
                rx,
                next_event_gate,
            }),
        })
    }

    async fn verify(&self, _: &Provider, key: &Credential) -> Result<(), ProviderError> {
        lock(&self.verified).push(key.expose().to_owned());
        if key.expose() == "bad" {
            return Err(ProviderError::new(
                ProviderErrorKind::InvalidKey,
                "API key not valid",
            ));
        }
        Ok(())
    }

    async fn voices(
        &self,
        _: &Provider,
        language: &str,
        key: &Credential,
    ) -> Result<Vec<Voice>, ProviderError> {
        self.voice_calls.fetch_add(1, Ordering::SeqCst);
        lock(&self.voice_keys).push(key.expose().to_owned());
        let gate = lock(&self.voices_gate).take();
        if let Some((entered, gate)) = gate {
            let _ = entered.send(());
            gate.await.expect("release fake voice lookup");
        }
        if let Some(error) = lock(&self.voices_error).clone() {
            return Err(error);
        }
        if self.voices_fail.load(Ordering::SeqCst) {
            return Err(ProviderError::new(ProviderErrorKind::Network, "offline"));
        }
        Ok(vec![Voice {
            name: "Kore".into(),
            language: language.into(),
            gender: None,
            description: None,
        }])
    }
}

pub fn fatal() -> ProviderError {
    ProviderError::new(ProviderErrorKind::InvalidKey, "API key not valid")
}

pub fn retryable() -> ProviderError {
    ProviderError::new(ProviderErrorKind::Network, "connection reset")
}

// ---------------------------------------------------------------- audio

type OpenGate = (oneshot::Sender<()>, oneshot::Receiver<()>);
type OpenHook = Box<dyn FnOnce(&mpsc::UnboundedSender<CaptureEvent>) + Send>;

#[derive(Default)]
pub struct FakeAudio {
    /// Feeds of open captures by endpoint.
    pub feeds: Mutex<HashMap<String, mpsc::UnboundedSender<CaptureEvent>>>,
    pub hang_open: AtomicBool,
    open_gate: Mutex<Option<OpenGate>>,
    open_hook: Mutex<Option<OpenHook>>,
}

impl FakeAudio {
    /// Signals that capture open was entered, then waits for release.
    pub fn gate_open(&self) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (entered, wait) = oneshot::channel();
        let (release, gate) = oneshot::channel();
        *lock(&self.open_gate) = Some((entered, gate));
        (wait, release)
    }

    /// Runs once after creating the feed, before returning the capture stream.
    pub fn on_open(
        &self,
        hook: impl FnOnce(&mpsc::UnboundedSender<CaptureEvent>) + Send + 'static,
    ) {
        *lock(&self.open_hook) = Some(Box::new(hook));
    }

    pub fn feed(&self, endpoint: &str) -> mpsc::UnboundedSender<CaptureEvent> {
        lock(&self.feeds)
            .get(endpoint)
            .unwrap_or_else(|| panic!("no capture of `{endpoint}`"))
            .clone()
    }
}

struct FakeCapture(mpsc::UnboundedReceiver<CaptureEvent>);

#[async_trait]
impl CaptureStream for FakeCapture {
    async fn next(&mut self) -> Option<CaptureEvent> {
        self.0.recv().await
    }
}

#[async_trait]
impl AudioBackend for FakeAudio {
    async fn open_capture(&self, endpoint: &str) -> Result<Box<dyn CaptureStream>, PlatformError> {
        if self.hang_open.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        let gate = lock(&self.open_gate).take();
        if let Some((entered, gate)) = gate {
            let _ = entered.send(());
            gate.await.expect("release fake capture open");
        }
        let (tx, rx) = mpsc::unbounded_channel();
        let hook = lock(&self.open_hook).take();
        if let Some(hook) = hook {
            hook(&tx);
        }
        lock(&self.feeds).insert(endpoint.to_owned(), tx);
        Ok(Box::new(FakeCapture(rx)))
    }

    async fn open_playback(
        &self,
        _: &PlaybackTarget,
        _: u32,
        _: Box<dyn BlockSource>,
        _: PlaybackEvents,
    ) -> Result<Box<dyn PlaybackStream>, PlatformError> {
        Err(PlatformError::Unsupported)
    }
}

/// A chunk captured now whose first sample is `id` and whose level is loud or silent.
pub fn chunk(id: i16, loud: bool) -> CaptureEvent {
    let mut pcm = vec![if loud { 8000 } else { 0 }; CHUNK_SAMPLES];
    pcm[0] = id;
    CaptureEvent::Chunk(Chunk {
        captured_at: tokio::time::Instant::now().into_std(),
        pcm,
    })
}

// ---------------------------------------------------------------- speech output

#[derive(Debug, Clone, PartialEq)]
pub enum Played {
    /// Turn and first sample of pushed audio.
    Push(u64, i16),
    End(u64),
    Cancel(u64),
    Deactivate,
}

pub type PlayLog = Arc<Mutex<Vec<Played>>>;

#[derive(Default)]
pub struct FakeOutputs {
    /// Log of every opened output.
    pub opened: Mutex<Vec<PlayLog>>,
    reports: Mutex<Vec<OutputEvents>>,
    pub default_sink: Mutex<Option<String>>,
    pub routes: Mutex<Vec<Option<String>>>,
}

impl FakeOutputs {
    pub fn log(&self, index: usize) -> Vec<Played> {
        lock(&lock(&self.opened)[index]).clone()
    }

    pub fn emit(&self, index: usize, event: OutputEvent) {
        let report = lock(&self.reports)[index].clone();
        report(event);
    }

    pub fn count(&self) -> usize {
        lock(&self.opened).len()
    }
}

pub struct FakeOutput(pub Arc<Mutex<Vec<Played>>>);

impl SpeechOutput for FakeOutput {
    fn push(&self, turn: u64, pcm: &[i16]) {
        lock(&self.0).push(Played::Push(turn, pcm[0]));
    }
    fn end_turn(&self, turn: u64) {
        lock(&self.0).push(Played::End(turn));
    }
    fn cancel_turn(&self, turn: u64) {
        lock(&self.0).push(Played::Cancel(turn));
    }
    fn backlog(&self) -> Duration {
        Duration::ZERO
    }
    fn deactivate(&mut self) {
        lock(&self.0).push(Played::Deactivate);
    }
}

#[async_trait]
impl SpeechOutputFactory for FakeOutputs {
    async fn open(
        &self,
        target: &PlaybackTarget,
        _: f64,
        report: OutputEvents,
    ) -> Result<Box<dyn SpeechOutput>, PlatformError> {
        let log = Arc::new(Mutex::new(Vec::new()));
        let route = match target {
            PlaybackTarget::Endpoint(name) => Some(name.clone()),
            PlaybackTarget::Default { .. } => lock(&self.default_sink).clone(),
        };
        if let Some(name) = &route {
            report(OutputEvent::Routed(name.clone()));
        }
        lock(&self.routes).push(route);
        lock(&self.reports).push(report);
        lock(&self.opened).push(log.clone());
        Ok(Box::new(FakeOutput(log)))
    }
}

// ---------------------------------------------------------------- devices

#[derive(Default)]
pub struct FakeDevices {
    pub live: Mutex<Vec<Endpoint>>,
    pub persisted: Mutex<Option<Vec<String>>>,
    /// Optional on-disk persistence destination, using the real file writer.
    pub persistence_dir: Mutex<Option<PathBuf>>,
    pub fail_persistence: AtomicBool,
    pub fail_create: AtomicBool,
    pub fail_mic_source: AtomicBool,
}

impl FakeDevices {
    /// A foreign (unmanaged) endpoint.
    pub fn foreign(&self, name: &str, kind: EndpointKind) {
        lock(&self.live).push(Endpoint {
            name: name.into(),
            description: name.into(),
            kind,
            managed: None,
        });
    }

    pub fn names(&self) -> Vec<String> {
        lock(&self.live).iter().map(|e| e.name.clone()).collect()
    }
}

#[async_trait]
impl DeviceBackend for FakeDevices {
    async fn list(&self) -> Result<Vec<Endpoint>, PlatformError> {
        Ok(lock(&self.live).clone())
    }

    async fn create(&self, device: &Device) -> Result<(), PlatformError> {
        if self.fail_create.load(Ordering::SeqCst) {
            return Err(PlatformError::Failed("injected".into()));
        }
        let mut live = lock(&self.live);
        let names = device.endpoint_names();
        if let Some(taken) = names.iter().find(|n| live.iter().any(|e| &e.name == *n)) {
            return Err(PlatformError::Conflict(taken.clone()));
        }
        for name in names {
            let kind = if device.kind == DeviceKind::Mic && name == device.id {
                if self.fail_mic_source.load(Ordering::SeqCst) {
                    // Mirror the adapter cleaning up the backing sink on a source failure.
                    live.retain(|e| e.managed.as_deref() != Some(device.id.as_str()));
                    return Err(PlatformError::Failed(
                        "injected microphone source failure".into(),
                    ));
                }
                EndpointKind::Source
            } else {
                EndpointKind::Sink
            };
            live.push(Endpoint {
                name,
                description: device.description.clone(),
                kind,
                managed: Some(device.id.clone()),
            });
        }
        Ok(())
    }

    async fn remove(&self, id: &str) -> Result<bool, PlatformError> {
        let mut live = lock(&self.live);
        if live.iter().any(|e| e.name == id && e.managed.is_none()) {
            return Err(PlatformError::NotManaged(id.into()));
        }
        let before = live.len();
        live.retain(|e| e.managed.as_deref() != Some(id));
        Ok(live.len() != before)
    }

    async fn check_persistence(&self) -> Result<(), PlatformError> {
        if self.fail_persistence.load(Ordering::SeqCst) {
            return Err(PlatformError::Failed("injected persistence failure".into()));
        }
        #[cfg(target_os = "linux")]
        {
            let dir = lock(&self.persistence_dir).clone();
            if let Some(dir) = dir {
                lt_platform::devices(&dir).check_persistence().await?;
            }
        }
        Ok(())
    }

    async fn write_persistence(&self, devices: &[Device]) -> Result<(), PlatformError> {
        if self.fail_persistence.load(Ordering::SeqCst) {
            return Err(PlatformError::Failed("injected persistence failure".into()));
        }
        #[cfg(target_os = "linux")]
        {
            let dir = lock(&self.persistence_dir).clone();
            if let Some(dir) = dir {
                lt_platform::devices(&dir)
                    .write_persistence(devices)
                    .await?;
            }
        }
        *lock(&self.persisted) = Some(
            devices
                .iter()
                .filter(|d| d.persist)
                .map(|d| d.id.clone())
                .collect(),
        );
        Ok(())
    }

    async fn snapshot_persistence(&self) -> Result<Option<Vec<u8>>, PlatformError> {
        #[cfg(target_os = "linux")]
        {
            let dir = lock(&self.persistence_dir).clone();
            if let Some(dir) = dir {
                return lt_platform::devices(&dir).snapshot_persistence().await;
            }
        }
        Ok(lock(&self.persisted)
            .as_ref()
            .map(|list| list.join("\n").into_bytes()))
    }

    async fn restore_persistence(&self, bytes: Option<&[u8]>) -> Result<(), PlatformError> {
        #[cfg(target_os = "linux")]
        {
            let dir = lock(&self.persistence_dir).clone();
            if let Some(dir) = dir {
                return lt_platform::devices(&dir).restore_persistence(bytes).await;
            }
        }
        *lock(&self.persisted) = bytes.map(|b| {
            let text = String::from_utf8_lossy(b);
            if text.is_empty() {
                Vec::new()
            } else {
                text.split('\n').map(str::to_owned).collect()
            }
        });
        Ok(())
    }
}

// ---------------------------------------------------------------- secrets

#[derive(Default)]
pub struct FakeSecrets {
    pub stored: Mutex<HashMap<String, String>>,
    pub env: Mutex<HashMap<String, String>>,
    pub fail_delete: AtomicBool,
    pub fallback_warning: Mutex<Option<String>>,
}

impl FakeSecrets {
    /// Test key values in the environment variables `PAID` and `FREE`.
    pub fn with_test_keys() -> Arc<Self> {
        let secrets = Arc::new(Self::default());
        lock(&secrets.env).insert("PAID".into(), "paid-value".into());
        lock(&secrets.env).insert("FREE".into(), "free-value".into());
        secrets
    }

    pub fn values(&self) -> Vec<String> {
        let mut values: Vec<_> = lock(&self.stored).values().cloned().collect();
        values.sort();
        values
    }
}

impl SecretStore for FakeSecrets {
    fn get(&self, id: Option<&str>, env: Option<&str>) -> Result<Option<Resolved>, SecretError> {
        if let Some(value) = id.and_then(|id| lock(&self.stored).get(id).cloned()) {
            return Ok(Some(Resolved {
                value: Credential::new(value),
                origin: Origin::SecretStore,
                warning: None,
            }));
        }
        Ok(env.and_then(|var| {
            let value = lock(&self.env).get(var).cloned()?;
            Some(Resolved {
                value: Credential::new(value),
                origin: Origin::Env(var.into()),
                warning: lock(&self.fallback_warning).clone(),
            })
        }))
    }

    fn set(&self, id: &str, value: &Credential) -> Result<(), SecretError> {
        lock(&self.stored).insert(id.into(), value.expose().into());
        Ok(())
    }

    fn delete(&self, id: &str) -> Result<(), SecretError> {
        if self.fail_delete.load(Ordering::SeqCst) {
            return Err(SecretError::Failed("injected".into()));
        }
        lock(&self.stored).remove(id);
        Ok(())
    }
}

// ---------------------------------------------------------------- host

/// Files of a test engine under a root dir.
pub struct Layout {
    pub config: PathBuf,
    pub keys: PathBuf,
    pub runtime_dir: PathBuf,
}

impl Layout {
    pub fn new(root: &Path) -> Self {
        Self {
            config: root.join("config/config.toml"),
            keys: root.join("state/keys.toml"),
            runtime_dir: root.join("run"),
        }
    }

    pub fn write_config(&self, text: &str) {
        std::fs::create_dir_all(self.config.parent().expect("config dir")).expect("config dir");
        std::fs::write(&self.config, text).expect("config written");
    }
}

/// What the next write to a path ending in a given name does instead of succeeding.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// Fails before anything is written.
    NotCommitted,
    /// Interrupts the write without returning to the caller's recovery path.
    Interrupted,
    /// Writes, then reports that the directory sync failed.
    UncertainNew,
    /// Writes nothing, but reports an uncertain outcome.
    UncertainOld,
}

/// The real Linux host on a temp runtime dir, with injectable write faults.
type StateLockGate = (oneshot::Sender<()>, std::sync::mpsc::Receiver<()>);

type ReleaseHook = Box<dyn FnOnce() + Send>;

struct ObservedLease {
    inner: Box<dyn RunLease>,
    on_release: Option<ReleaseHook>,
}

impl RunLease for ObservedLease {
    fn update(&mut self, info: &RunInfo) -> Result<(), HostError> {
        self.inner.update(info)
    }
}

impl Drop for ObservedLease {
    fn drop(&mut self) {
        if let Some(hook) = self.on_release.take() {
            hook();
        }
    }
}

pub struct FaultyHost {
    inner: Arc<dyn HostServices>,
    faults: Mutex<Vec<(String, Fault)>>,
    state_lock_gate: Mutex<Option<StateLockGate>>,
    lease_release: Mutex<Option<ReleaseHook>>,
}

impl FaultyHost {
    pub fn new(runtime_dir: &Path) -> Arc<Self> {
        Arc::new(Self {
            inner: lt_platform::host(Some(runtime_dir.to_owned())),
            faults: Mutex::new(Vec::new()),
            state_lock_gate: Mutex::new(None),
            lease_release: Mutex::new(None),
        })
    }

    /// Pauses one caller before it acquires the state lock.
    pub fn gate_state_lock(&self) -> (oneshot::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (entered, wait) = oneshot::channel();
        let (release, gate) = std::sync::mpsc::channel();
        *lock(&self.state_lock_gate) = Some((entered, gate));
        (wait, release)
    }

    /// Observes teardown immediately before the next acquired lease releases its lock.
    pub fn on_lease_release(&self, hook: impl FnOnce() + Send + 'static) {
        *lock(&self.lease_release) = Some(Box::new(hook));
    }

    pub fn inject(&self, file: &str, fault: Fault) {
        lock(&self.faults).push((file.into(), fault));
    }
}

impl HostServices for FaultyHost {
    fn acquire_run_lease(&self, info: &RunInfo) -> Result<Box<dyn RunLease>, HostError> {
        let lease = self.inner.acquire_run_lease(info)?;
        if let Some(hook) = lock(&self.lease_release).take() {
            return Ok(Box::new(ObservedLease {
                inner: lease,
                on_release: Some(hook),
            }));
        }
        Ok(lease)
    }

    fn active_run(&self) -> Result<Option<RunInfo>, HostError> {
        self.inner.active_run()
    }

    fn state_lock(&self) -> Result<Box<dyn Guard>, HostError> {
        let gate = lock(&self.state_lock_gate).take();
        if let Some((entered, gate)) = gate {
            let _ = entered.send(());
            let _ = gate.recv();
        }
        self.inner.state_lock()
    }

    fn atomic_write(&self, path: &Path, bytes: &[u8]) -> WriteOutcome {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let fault = {
            let mut faults = lock(&self.faults);
            faults
                .iter()
                .position(|(f, _)| *f == name)
                .map(|i| faults.remove(i).1)
        };
        match fault {
            None => self.inner.atomic_write(path, bytes),
            Some(Fault::NotCommitted) => WriteOutcome::NotCommitted("injected".into()),
            Some(Fault::Interrupted) => panic!("injected interruption before writing {name}"),
            Some(Fault::UncertainOld) => WriteOutcome::Uncertain("injected".into()),
            Some(Fault::UncertainNew) => {
                self.inner.atomic_write(path, bytes);
                WriteOutcome::Uncertain("injected".into())
            }
        }
    }
}
