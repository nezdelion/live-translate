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
use lt_core::api::PassthroughLink;
use lt_core::audio::{CHUNK_SAMPLES, Chunk};
use lt_core::config::{Device, DeviceKind, Provider};
use lt_core::ports::{
    AudioBackend, BlockSource, CaptureEvent, CaptureStream, DeviceBackend, Endpoint, EndpointKind,
    Features, Guard, HostError, HostServices, ObservedDevices, Origin, OutputEvent, OutputEvents,
    PassthroughControl, PassthroughStreamInfo, PlatformError, PlaybackEvents, PlaybackStream,
    PlaybackTarget, Resolved, RunInfo, RunLease, SecretError, SecretStore, SpeechOutput,
    SpeechOutputFactory, WriteOutcome,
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
    pub close_entered: AtomicBool,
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
    pub verify_error: Mutex<Option<ProviderError>>,
    verify_gate: Mutex<Option<OpenGate>>,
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
            verify_error: Mutex::new(None),
            verify_gate: Mutex::new(None),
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

    /// Holds the next key check once it has reached the provider.
    pub fn gate_verify(&self) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (entered, wait) = oneshot::channel();
        let (release, gate) = oneshot::channel();
        *lock(&self.verify_gate) = Some((entered, gate));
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
        self.faults.close_entered.store(true, Ordering::SeqCst);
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
        let gate = lock(&self.verify_gate).take();
        if let Some((entered, gate)) = gate {
            let _ = entered.send(());
            let _ = gate.await;
        }
        if let Some(error) = lock(&self.verify_error).clone() {
            return Err(error);
        }
        if key.expose() == "exhausted" {
            return Err(ProviderError::new(ProviderErrorKind::Quota, "quota"));
        }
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
type DropGate = (oneshot::Sender<()>, std::sync::mpsc::Receiver<()>);
type OpenHook = Box<dyn FnOnce(&mpsc::UnboundedSender<CaptureEvent>) + Send>;

#[derive(Default)]
pub struct FakeAudio {
    /// Feeds of open captures by endpoint.
    pub feeds: Mutex<HashMap<String, mpsc::UnboundedSender<CaptureEvent>>>,
    pub hang_open: AtomicBool,
    open_gate: Mutex<Option<OpenGate>>,
    drop_gate: Mutex<Option<DropGate>>,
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

    /// Signals that the next capture's `Drop` was entered, then blocks until released.
    /// Drive this from a multi-thread runtime so teardown can continue on other workers.
    pub fn gate_capture_drop(&self) -> (oneshot::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (entered, wait) = oneshot::channel();
        let (release, gate) = std::sync::mpsc::channel();
        *lock(&self.drop_gate) = Some((entered, gate));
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

struct FakeCapture {
    rx: mpsc::UnboundedReceiver<CaptureEvent>,
    drop_gate: Option<DropGate>,
}

impl Drop for FakeCapture {
    fn drop(&mut self) {
        if let Some((entered, gate)) = self.drop_gate.take() {
            let _ = entered.send(());
            let _ = gate.recv();
        }
    }
}

#[async_trait]
impl CaptureStream for FakeCapture {
    async fn next(&mut self) -> Option<CaptureEvent> {
        self.rx.recv().await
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
        let drop_gate = lock(&self.drop_gate).take();
        Ok(Box::new(FakeCapture { rx, drop_gate }))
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
    pub avoids: Mutex<Vec<Arc<Mutex<Vec<String>>>>>,
    deactivate_gates: Arc<Mutex<VecDeque<EventGate>>>,
}

impl FakeOutputs {
    /// Holds one deactivation after the output has been marked silent.
    pub fn gate_deactivate(&self) -> (oneshot::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (entered, wait) = oneshot::channel();
        let (release, gate) = std::sync::mpsc::channel();
        lock(&self.deactivate_gates).push_back((entered, gate));
        (wait, release)
    }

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

    pub fn avoid(&self, index: usize) -> Vec<String> {
        lock(&lock(&self.avoids)[index]).clone()
    }
}

pub struct FakeOutput {
    pub log: Arc<Mutex<Vec<Played>>>,
    pub avoid: Arc<Mutex<Vec<String>>>,
    deactivate_gates: Arc<Mutex<VecDeque<EventGate>>>,
}

impl SpeechOutput for FakeOutput {
    fn push(&self, turn: u64, pcm: &[i16]) {
        if let Some(&first) = pcm.first() {
            lock(&self.log).push(Played::Push(turn, first));
        }
    }
    fn end_turn(&self, turn: u64) {
        lock(&self.log).push(Played::End(turn));
    }
    fn cancel_turn(&self, turn: u64) {
        lock(&self.log).push(Played::Cancel(turn));
    }
    fn backlog(&self) -> Duration {
        Duration::ZERO
    }
    fn set_avoid(&mut self, avoid: Vec<String>) {
        *lock(&self.avoid) = avoid;
    }
    fn deactivate(&mut self) {
        lock(&self.log).push(Played::Deactivate);
        let gate = lock(&self.deactivate_gates).pop_front();
        if let Some((entered, gate)) = gate {
            let _ = entered.send(());
            let _ = gate.recv();
        }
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
        let (route, initial_avoid) = match target {
            PlaybackTarget::Endpoint(name) => (Some(name.clone()), Vec::new()),
            PlaybackTarget::Default { avoid } => (lock(&self.default_sink).clone(), avoid.clone()),
        };
        let avoid = Arc::new(Mutex::new(initial_avoid));
        if let Some(name) = &route {
            report(OutputEvent::Routed(name.clone()));
        }
        lock(&self.routes).push(route);
        lock(&self.reports).push(report);
        lock(&self.opened).push(log.clone());
        lock(&self.avoids).push(avoid.clone());
        Ok(Box::new(FakeOutput {
            log,
            avoid,
            deactivate_gates: self.deactivate_gates.clone(),
        }))
    }
}

// ---------------------------------------------------------------- devices

#[derive(Clone, Debug)]
pub struct FakeLoopback {
    pub target: String,
    pub volume: f64,
    pub link: PassthroughLink,
}

#[derive(Default)]
pub struct FakeDevices {
    /// The platform cannot create virtual devices.
    pub no_virtual_devices: AtomicBool,
    pub live: Mutex<Vec<Endpoint>>,
    pub loopbacks: Mutex<HashMap<String, Vec<FakeLoopback>>>,
    /// Device ids of every loopback ever made, including removed ones.
    pub loopbacks_made: Mutex<Vec<String>>,
    pub clients: Mutex<HashMap<String, Vec<String>>>,
    pub default_sink: Mutex<Option<String>>,
    pub fail_default_sink: AtomicBool,
    pub persisted: Mutex<Option<Vec<String>>>,
    /// Optional on-disk persistence destination, using the real file writer.
    pub persistence_dir: Mutex<Option<PathBuf>>,
    pub fail_persistence: AtomicBool,
    pub fail_create: AtomicBool,
    /// Id of the device that cannot be removed.
    pub fail_remove: Mutex<Option<String>>,
    /// Observing fails, as without an audio server.
    pub fail_observe: AtomicBool,
    pub fail_mic_source: AtomicBool,
    pub fail_loopback: AtomicBool,
    pub fail_set_volume: AtomicBool,
    pub fail_set_volume_once: AtomicBool,
    pub hang_set_volume: AtomicBool,
    pub set_volume_calls: Mutex<Vec<(String, f64)>>,
    set_volume_gate: Mutex<Option<OpenGate>>,
    create_gate: Mutex<Option<OpenGate>>,
    /// How many times the devices were observed.
    pub observed: AtomicUsize,
    observe_gate: Mutex<Option<OpenGate>>,
}

impl FakeDevices {
    fn supported(&self) -> Result<(), PlatformError> {
        if self.no_virtual_devices.load(Ordering::SeqCst) {
            return Err(PlatformError::Unsupported);
        }
        Ok(())
    }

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

    /// Holds the next create before it changes the device inventory.
    pub fn gate_create(&self) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (entered, wait) = oneshot::channel();
        let (release, gate) = oneshot::channel();
        *lock(&self.create_gate) = Some((entered, gate));
        (wait, release)
    }

    /// Holds the next `set_volume` call once it starts until the returned sender fires.
    pub fn gate_set_volume(&self) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (entered, wait) = oneshot::channel();
        let (release, gate) = oneshot::channel();
        *lock(&self.set_volume_gate) = Some((entered, gate));
        (wait, release)
    }

    /// Holds the next `observe` call once it starts until the returned sender fires.
    pub fn gate_observe(&self) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (entered, wait) = oneshot::channel();
        let (release, gate) = oneshot::channel();
        *lock(&self.observe_gate) = Some((entered, gate));
        (wait, release)
    }

    /// Current linear volume of `device_id`'s passthrough, if present.
    pub fn passthrough_volume(&self, device_id: &str) -> Option<f64> {
        lock(&self.loopbacks)
            .get(device_id)
            .and_then(|v| v.first())
            .map(|l| l.volume)
    }

    fn link_for(&self, target: &str) -> PassthroughLink {
        if lock(&self.live).iter().any(|e| e.name == target) {
            PassthroughLink::Linked
        } else {
            PassthroughLink::Waiting
        }
    }
}

#[async_trait]
impl DeviceBackend for FakeDevices {
    fn features(&self) -> Features {
        Features {
            virtual_devices: self.supported().is_ok(),
            apps: false,
        }
    }

    async fn list(&self) -> Result<Vec<Endpoint>, PlatformError> {
        Ok(lock(&self.live).clone())
    }

    async fn observe(&self) -> Result<ObservedDevices, PlatformError> {
        self.observed.fetch_add(1, Ordering::SeqCst);
        let gate = lock(&self.observe_gate).take();
        if let Some((entered, gate)) = gate {
            let _ = entered.send(());
            let _ = gate.await;
        }
        if self.fail_observe.load(Ordering::SeqCst) {
            return Err(PlatformError::Failed("injected: no audio server".into()));
        }
        let endpoints = lock(&self.live).clone();
        let mut passthroughs = Vec::new();
        for (device_id, list) in lock(&self.loopbacks).iter() {
            for lb in list {
                passthroughs.push(PassthroughStreamInfo {
                    device_id: device_id.clone(),
                    target: Some(lb.target.clone()),
                    volume: Some(lb.volume),
                    link: lb.link,
                });
            }
        }
        let clients = lock(&self.clients).clone();
        let default_sink = self.default_sink().await.ok().flatten();
        Ok(ObservedDevices {
            endpoints,
            passthroughs,
            clients,
            default_sink,
        })
    }

    async fn default_sink(&self) -> Result<Option<String>, PlatformError> {
        if self.fail_default_sink.load(Ordering::SeqCst) {
            return Err(PlatformError::Failed(
                "injected default_sink failure".into(),
            ));
        }
        Ok(lock(&self.default_sink).clone())
    }

    async fn create(&self, device: &Device) -> Result<(), PlatformError> {
        self.supported()?;
        let gate = lock(&self.create_gate).take();
        if let Some((entered, gate)) = gate {
            let _ = entered.send(());
            let _ = gate.await;
        }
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
        drop(live);
        if let Some(target) = &device.passthrough {
            if self.fail_loopback.load(Ordering::SeqCst) {
                lock(&self.live).retain(|e| e.managed.as_deref() != Some(device.id.as_str()));
                return Err(PlatformError::Failed(
                    "injected passthrough loopback failure".into(),
                ));
            }
            let link = self.link_for(target);
            lock(&self.loopbacks).insert(
                device.id.clone(),
                vec![FakeLoopback {
                    target: target.clone(),
                    volume: 1.0,
                    link,
                }],
            );
            lock(&self.loopbacks_made).push(device.id.clone());
        }
        Ok(())
    }

    async fn remove(&self, id: &str) -> Result<bool, PlatformError> {
        if lock(&self.fail_remove).as_deref() == Some(id) {
            return Err(PlatformError::Failed("injected removal failure".into()));
        }
        let removed_lb = lock(&self.loopbacks).remove(id).is_some();
        let mut live = lock(&self.live);
        if live.iter().any(|e| e.name == id && e.managed.is_none()) {
            return Err(PlatformError::NotManaged(id.into()));
        }
        let before = live.len();
        live.retain(|e| e.managed.as_deref() != Some(id));
        Ok(live.len() != before || removed_lb)
    }

    async fn check_persistence(&self) -> Result<(), PlatformError> {
        self.supported()?;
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
        self.supported()?;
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
        self.supported()?;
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
        self.supported()?;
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

#[async_trait]
impl PassthroughControl for FakeDevices {
    async fn sync_passthroughs(&self, devices: &[Device]) -> Result<Vec<String>, PlatformError> {
        self.supported()?;
        let mut changed = Vec::new();
        for device in devices {
            let Some(target) = &device.passthrough else {
                if lock(&self.loopbacks).remove(&device.id).is_some() {
                    changed.push(device.id.clone());
                }
                continue;
            };
            let link = self.link_for(target);
            let mut loopbacks = lock(&self.loopbacks);
            if let Some(existing) = loopbacks.get(&device.id)
                && existing.len() == 1
                && existing[0].target == *target
            {
                continue;
            }
            // Like the real one, only a loopback that has to be made can fail.
            if self.fail_loopback.load(Ordering::SeqCst) {
                return Err(PlatformError::Failed(
                    "injected passthrough loopback failure".into(),
                ));
            }
            loopbacks.insert(
                device.id.clone(),
                vec![FakeLoopback {
                    target: target.clone(),
                    volume: 1.0,
                    link,
                }],
            );
            lock(&self.loopbacks_made).push(device.id.clone());
            changed.push(device.id.clone());
        }
        Ok(changed)
    }

    async fn set_volume(&self, device_id: &str, volume: f64) -> Result<(), PlatformError> {
        self.supported()?;
        if self.hang_set_volume.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        let gate = lock(&self.set_volume_gate).take();
        if let Some((entered, gate)) = gate {
            let _ = entered.send(());
            let _ = gate.await;
        }
        lock(&self.set_volume_calls).push((device_id.to_owned(), volume));
        if self.fail_set_volume.load(Ordering::SeqCst)
            || self.fail_set_volume_once.swap(false, Ordering::SeqCst)
        {
            return Err(PlatformError::Failed("injected set_volume failure".into()));
        }
        let mut loopbacks = lock(&self.loopbacks);
        let Some(list) = loopbacks.get_mut(device_id) else {
            return Err(PlatformError::NotFound(device_id.to_owned()));
        };
        for lb in list.iter_mut() {
            lb.volume = volume;
        }
        Ok(())
    }

    async fn get_volumes(&self) -> Result<Vec<(String, f64)>, PlatformError> {
        self.supported()?;
        let loopbacks = lock(&self.loopbacks);
        Ok(loopbacks
            .iter()
            .filter_map(|(id, list)| list.first().map(|lb| (id.clone(), lb.volume)))
            .collect())
    }
}

// ---------------------------------------------------------------- secrets

#[derive(Default)]
pub struct FakeSecrets {
    pub stored: Mutex<HashMap<String, String>>,
    pub env: Mutex<HashMap<String, String>>,
    pub fail_delete: AtomicBool,
    /// Reads fail, as with a locked keyring.
    pub fail_get: AtomicBool,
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
        if self.fail_get.load(Ordering::SeqCst) {
            return Err(SecretError::Failed("keyring is locked".into()));
        }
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

/// The real host on a temp runtime dir, with injectable write faults.
type StateLockGate = (oneshot::Sender<()>, std::sync::mpsc::Receiver<()>);

type ReleaseHook = Box<dyn FnOnce() + Send>;

struct ObservedLease {
    inner: Box<dyn RunLease>,
    on_release: Option<ReleaseHook>,
    update_gate: Arc<Mutex<Option<StateLockGate>>>,
}

impl RunLease for ObservedLease {
    fn update(&mut self, info: &RunInfo) -> Result<(), HostError> {
        let gate = lock(&self.update_gate).take();
        if let Some((entered, gate)) = gate {
            let _ = entered.send(());
            let _ = gate.recv();
        }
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

// Count both the current owner and callers waiting to acquire the real lock.
// Tests can let a blocked operation proceed without intercepting any lock call.
struct StateRequest(tokio::sync::watch::Sender<usize>);

impl Drop for StateRequest {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n -= 1);
    }
}

struct ObservedGuard {
    _request: StateRequest,
    _guard: Box<dyn Guard>,
}

impl Guard for ObservedGuard {}

pub struct FaultyHost {
    /// Includes attempts rejected because another run still holds the lease.
    pub lease_attempts: AtomicUsize,
    state_requests: tokio::sync::watch::Sender<usize>,
    inner: Arc<dyn HostServices>,
    faults: Mutex<Vec<(String, Fault)>>,
    state_lock_gate: Mutex<Option<StateLockGate>>,
    write_gate: Mutex<Option<(PathBuf, StateLockGate)>>,
    lease_release: Mutex<Option<ReleaseHook>>,
    lease_update_gate: Arc<Mutex<Option<StateLockGate>>>,
}

impl FaultyHost {
    pub fn new(runtime_dir: &Path) -> Arc<Self> {
        Arc::new(Self {
            lease_attempts: AtomicUsize::new(0),
            inner: lt_platform::host(Some(runtime_dir.to_owned())),
            faults: Mutex::new(Vec::new()),
            state_requests: tokio::sync::watch::channel(0).0,
            state_lock_gate: Mutex::new(None),
            write_gate: Mutex::new(None),
            lease_release: Mutex::new(None),
            lease_update_gate: Arc::default(),
        })
    }

    /// Resolves when another transaction is competing for the state lock.
    pub async fn state_lock_contended(&self) {
        let mut requests = self.state_requests.subscribe();
        requests.wait_for(|n| *n > 1).await.expect("host is live");
    }

    /// Pauses one caller before it acquires the state lock.
    pub fn gate_state_lock(&self) -> (oneshot::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (entered, wait) = oneshot::channel();
        let (release, gate) = std::sync::mpsc::channel();
        *lock(&self.state_lock_gate) = Some((entered, gate));
        (wait, release)
    }

    /// Pauses the writer after the specified file is visible, before returning to its caller.
    pub fn gate_after_write(
        &self,
        path: &Path,
    ) -> (oneshot::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (entered, wait) = oneshot::channel();
        let (release, gate) = std::sync::mpsc::channel();
        *lock(&self.write_gate) = Some((path.to_owned(), (entered, gate)));
        (wait, release)
    }

    /// Holds the next lease write before the underlying host writes it to disk.
    pub fn gate_lease_update(&self) -> (oneshot::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (entered, wait) = oneshot::channel();
        let (release, gate) = std::sync::mpsc::channel();
        *lock(&self.lease_update_gate) = Some((entered, gate));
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
        self.lease_attempts.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(ObservedLease {
            inner: self.inner.acquire_run_lease(info)?,
            on_release: lock(&self.lease_release).take(),
            update_gate: self.lease_update_gate.clone(),
        }))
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
        self.state_requests.send_modify(|n| *n += 1);
        let request = StateRequest(self.state_requests.clone());
        let guard = self.inner.state_lock()?;
        Ok(Box::new(ObservedGuard {
            _request: request,
            _guard: guard,
        }))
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
            None => {
                let outcome = self.inner.atomic_write(path, bytes);
                let gate = lock(&self.write_gate).take_if(|(target, _)| target.as_path() == path);
                if let Some((_, (entered, gate))) = gate {
                    let _ = entered.send(());
                    let _ = gate.recv();
                }
                outcome
            }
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
