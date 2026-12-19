//! PipeWire capture and playback streams with strict routing.
//!
//! One thread owns the PipeWire connection, every stream and a registry watch. A stream
//! carries audio only while the registry shows it linked to its target node and nothing
//! else; any other link destroys it (fail closed) and it is recreated once the target is
//! back. Real-time callbacks only copy between buffers and lock-free rings.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use lt_core::audio::{CHUNK_DURATION, CHUNK_SAMPLES, Chunk, INPUT_BACKLOG_CHUNKS, INPUT_RATE};
use lt_core::ports::{
    AudioBackend, BlockSource, CaptureEvent, CaptureStream, PlatformError, PlaybackEvent,
    PlaybackEvents, PlaybackStream, PlaybackTarget,
};
use pipewire as pw;
use pw::properties::properties;
use pw::spa;
use pw::spa::param::audio::{AudioFormat, AudioInfoRaw};
use pw::spa::pod::Pod;
use pw::stream::{StreamFlags, StreamListener, StreamRc, StreamState};
use pw::types::ObjectType;
use tokio::sync::Notify;

/// Capture ring between the real-time callback and the pump (1 s).
const CAPTURE_RING: usize = INPUT_RATE as usize;
/// Largest quantum the playback callback fills at once.
const MAX_FRAMES: usize = 16_384;
/// How often the PipeWire thread polls commands.
const POLL: Duration = Duration::from_millis(20);
/// Retry and stall check interval.
const RETRY: Duration = Duration::from_secs(1);
/// A stream without links for this long is reported unavailable and rebuilt.
const UNLINKED_DEADLINE: Duration = Duration::from_secs(1);
/// A linked stream without process callbacks for this long means a stalled graph.
const STALL: Duration = Duration::from_secs(2);

/// Audio backend on PipeWire; the connection thread starts on first use.
pub struct PipeWireAudio {
    commands: OnceLock<Mutex<mpsc::Sender<Command>>>,
}

impl PipeWireAudio {
    pub fn new() -> Self {
        Self {
            commands: OnceLock::new(),
        }
    }

    fn send(&self, command: Command) -> Result<Commands, PlatformError> {
        let commands = self.commands.get_or_init(|| {
            let (tx, rx) = mpsc::channel();
            thread::Builder::new()
                .name("lt-pipewire".into())
                .spawn(move || pipewire_thread(rx))
                .expect("PipeWire thread starts");
            Mutex::new(tx)
        });
        let tx = commands.lock().expect("command sender").clone();
        tx.send(command)
            .map_err(|_| PlatformError::Failed("PipeWire thread ended".into()))?;
        Ok(tx)
    }
}

type Commands = mpsc::Sender<Command>;

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

#[async_trait]
impl AudioBackend for PipeWireAudio {
    async fn open_capture(&self, endpoint: &str) -> Result<Box<dyn CaptureStream>, PlatformError> {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let (producer, consumer) = rtrb::RingBuffer::new(CAPTURE_RING);
        let queue = Arc::new(CaptureQueue::default());
        let dropped = Arc::new(AtomicU64::new(0));
        let discontinuity = Arc::new(AtomicU64::new(0));
        let notify_queue = queue.clone();
        let notify_disc = discontinuity.clone();
        let spec = Spec {
            kind: Kind::Capture {
                endpoint: endpoint.to_owned(),
                ring: Arc::new(Mutex::new(producer)),
                dropped: dropped.clone(),
            },
            notify: Arc::new(move |event| match event {
                PlaybackEvent::Available => notify_queue.push_event(CaptureEvent::Available),
                PlaybackEvent::Unavailable(reason) => {
                    notify_disc.fetch_add(1, Ordering::Release);
                    notify_queue.push_event(CaptureEvent::Unavailable(reason));
                }
                PlaybackEvent::Routed(_) => {}
            }),
        };
        let commands = self.send(Command::Open(id, spec))?;
        let stop = Arc::new(AtomicBool::new(false));
        let pump = {
            let (queue, stop) = (queue.clone(), stop.clone());
            thread::Builder::new()
                .name("lt-capture".into())
                .spawn(move || pump(consumer, &dropped, &discontinuity, &queue, &stop))
                .expect("capture pump starts")
        };
        Ok(Box::new(Capture {
            id,
            queue,
            commands,
            stop,
            pump: Some(pump),
        }))
    }

    async fn open_playback(
        &self,
        target: &PlaybackTarget,
        rate: u32,
        source: Box<dyn BlockSource>,
        events: PlaybackEvents,
    ) -> Result<Box<dyn PlaybackStream>, PlatformError> {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let active = Arc::new(AtomicBool::new(true));
        let spec = Spec {
            kind: Kind::Playback {
                target: target.clone(),
                rate,
                source: Arc::new(Mutex::new(source)),
                active: active.clone(),
            },
            notify: events,
        };
        let commands = self.send(Command::Open(id, spec))?;
        Ok(Box::new(Playback {
            id,
            active,
            commands,
        }))
    }
}

// ---------------------------------------------------------------- consumer side

/// Captured events waiting for the consumer; chunks beyond 5 s drop the oldest.
#[derive(Default)]
struct CaptureQueue {
    inner: Mutex<QueueInner>,
    notify: Notify,
}

#[derive(Default)]
struct QueueInner {
    events: VecDeque<CaptureEvent>,
    chunks: usize,
    /// Audio lost since the consumer last heard about it.
    lost: Duration,
}

impl CaptureQueue {
    fn push_event(&self, event: CaptureEvent) {
        self.inner
            .lock()
            .expect("capture queue")
            .events
            .push_back(event);
        self.notify.notify_one();
    }

    fn push_chunk(&self, chunk: Chunk) {
        let mut inner = self.inner.lock().expect("capture queue");
        if inner.chunks == INPUT_BACKLOG_CHUNKS {
            let oldest = inner
                .events
                .iter()
                .position(|e| matches!(e, CaptureEvent::Chunk(_)))
                .expect("queue holds chunks");
            inner.events.remove(oldest);
            inner.chunks -= 1;
            inner.lost += CHUNK_DURATION;
        }
        inner.events.push_back(CaptureEvent::Chunk(chunk));
        inner.chunks += 1;
        drop(inner);
        self.notify.notify_one();
    }

    fn lose(&self, lost: Duration) {
        self.inner.lock().expect("capture queue").lost += lost;
        self.notify.notify_one();
    }

    fn pop(&self) -> Option<CaptureEvent> {
        let mut inner = self.inner.lock().expect("capture queue");
        if !inner.lost.is_zero() {
            return Some(CaptureEvent::Dropped(std::mem::take(&mut inner.lost)));
        }
        let event = inner.events.pop_front()?;
        if matches!(event, CaptureEvent::Chunk(_)) {
            inner.chunks -= 1;
        }
        Some(event)
    }
}

/// Cuts the captured sample stream into timestamped 100 ms chunks.
fn pump(
    mut ring: rtrb::Consumer<i16>,
    dropped: &AtomicU64,
    discontinuity: &AtomicU64,
    queue: &CaptureQueue,
    stop: &AtomicBool,
) {
    let mut pcm = Vec::with_capacity(CHUNK_SAMPLES);
    let mut seen_disc = discontinuity.load(Ordering::Acquire);
    let mut next_at: Option<Instant> = None;
    while !stop.load(Ordering::Relaxed) {
        thread::sleep(Duration::from_millis(10));
        let disc = discontinuity.load(Ordering::Acquire);
        if disc != seen_disc {
            seen_disc = disc;
            pcm.clear();
            next_at = None;
        }
        let lost = dropped.swap(0, Ordering::Relaxed);
        if lost > 0 {
            pcm.clear();
            next_at = None;
            queue.lose(Duration::from_secs_f64(lost as f64 / f64::from(INPUT_RATE)));
        }
        while let Ok(sample) = ring.pop() {
            pcm.push(sample);
            if pcm.len() == CHUNK_SAMPLES {
                // The chunk started this long ago: its own length plus what is still queued.
                let behind = (CHUNK_SAMPLES + ring.slots()) as f64 / f64::from(INPUT_RATE);
                let estimated = Instant::now()
                    .checked_sub(Duration::from_secs_f64(behind))
                    .expect("monotonic clock is past the chunk start");
                // Keep continuous chunks spaced by exact CHUNK_DURATION so pump sleep jitter
                // does not push the 10th hangover chunk past the 1.0 s boundary.
                let captured_at = match next_at {
                    Some(expected)
                        if expected
                            .max(estimated)
                            .duration_since(expected.min(estimated))
                            < CHUNK_DURATION =>
                    {
                        expected
                    }
                    _ => estimated,
                };
                next_at = Some(captured_at + CHUNK_DURATION);
                queue.push_chunk(Chunk {
                    captured_at,
                    pcm: std::mem::replace(&mut pcm, Vec::with_capacity(CHUNK_SAMPLES)),
                });
            }
        }
    }
}

struct Capture {
    id: u64,
    queue: Arc<CaptureQueue>,
    commands: Commands,
    stop: Arc<AtomicBool>,
    pump: Option<thread::JoinHandle<()>>,
}

#[async_trait]
impl CaptureStream for Capture {
    async fn next(&mut self) -> Option<CaptureEvent> {
        loop {
            if let Some(event) = self.queue.pop() {
                return Some(event);
            }
            self.queue.notify.notified().await;
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        // The PipeWire thread may have ended; then there is nothing to close.
        let _ = self.commands.send(Command::Close(self.id));
        self.stop.store(true, Ordering::Relaxed);
        if let Some(pump) = self.pump.take() {
            let _ = pump.join();
        }
    }
}

struct Playback {
    id: u64,
    active: Arc<AtomicBool>,
    commands: Commands,
}

impl PlaybackStream for Playback {
    fn set_avoid(&mut self, avoid: Vec<String>) {
        let _ = self.commands.send(Command::SetAvoid(self.id, avoid));
    }

    fn deactivate(&mut self) {
        // Silence from the next callback on; the stream is flushed and disconnected next.
        if self.active.swap(false, Ordering::Relaxed) {
            let _ = self.commands.send(Command::Close(self.id));
        }
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        self.deactivate();
    }
}

// ---------------------------------------------------------------- PipeWire thread

enum Command {
    Open(u64, Spec),
    SetAvoid(u64, Vec<String>),
    Close(u64),
}

/// What a stream should be; survives stream rebuilds and reconnects.
struct Spec {
    kind: Kind,
    notify: PlaybackEvents,
}

enum Kind {
    Capture {
        endpoint: String,
        ring: Arc<Mutex<rtrb::Producer<i16>>>,
        dropped: Arc<AtomicU64>,
    },
    Playback {
        target: PlaybackTarget,
        rate: u32,
        source: Arc<Mutex<Box<dyn BlockSource>>>,
        active: Arc<AtomicBool>,
    },
}

/// A spec's current stream on the current connection.
struct Live {
    stream: StreamRc,
    _listener: Box<dyn std::any::Any>,
    target: u32,
    flags: Arc<Flags>,
    /// Process callbacks seen at the last stall check, and checks since it changed.
    seen: u64,
    still: u64,
    /// When the stream was last observed without links.
    unlinked_since: Option<Instant>,
}

/// Shared between the PipeWire thread and a stream's real-time callback.
#[derive(Default)]
struct Flags {
    /// Linked to the target only: audio may pass.
    linked: AtomicBool,
    /// Negotiated format is the requested one.
    format_ok: AtomicBool,
    failed: AtomicBool,
    processed: AtomicU64,
}

struct Entry {
    spec: Spec,
    live: Option<Live>,
    /// Last availability reported.
    available: Option<bool>,
    /// Last playback route reported.
    route: Option<String>,
    retry_at: Option<Instant>,
}

impl Entry {
    fn report_route(&mut self, name: &str) {
        if matches!(self.spec.kind, Kind::Playback { .. }) && self.route.as_deref() != Some(name) {
            self.route = Some(name.to_owned());
            (self.spec.notify)(PlaybackEvent::Routed(name.to_owned()));
        }
    }
    fn report(&mut self, available: bool, reason: impl FnOnce() -> String) {
        if self.available != Some(available) {
            self.available = Some(available);
            (self.spec.notify)(if available {
                PlaybackEvent::Available
            } else {
                PlaybackEvent::Unavailable(reason())
            });
        }
    }

    /// Destroys the stream (audio stops at once) and reports why.
    fn destroy(&mut self, reason: &str) {
        if let Some(live) = self.live.take() {
            live.flags.linked.store(false, Ordering::Relaxed);
            // Errors here mean the stream is gone already.
            let _ = live.stream.flush(false);
            let _ = live.stream.disconnect();
        }
        self.report(false, || reason.to_owned());
    }
}

#[derive(Default)]
struct Graph {
    /// Node id -> (name, media class).
    nodes: HashMap<u32, (String, String)>,
    /// Link id -> (output node, input node).
    links: HashMap<u32, (u32, u32)>,
    default_sink: Option<String>,
}

impl Graph {
    fn node(&self, name: &str) -> Option<(u32, &str)> {
        self.nodes
            .iter()
            .find(|(_, (n, class))| n == name && class.starts_with("Audio/"))
            .map(|(&id, (_, class))| (id, class.as_str()))
    }
}

fn pipewire_thread(commands: mpsc::Receiver<Command>) {
    pw::init();
    let commands = Rc::new(commands);
    let entries = Rc::new(RefCell::new(HashMap::<u64, Entry>::new()));
    loop {
        if let Err(e) = connection(&commands, &entries) {
            tracing::debug!("PipeWire connection: {e}");
        }
        let mut all = entries.borrow_mut();
        for entry in all.values_mut() {
            entry.live = None;
            entry.report(false, || "audio server unavailable".into());
        }
        drop(all);
        let deadline = Instant::now() + RETRY;
        while Instant::now() < deadline {
            if !apply(&commands, &mut entries.borrow_mut()) {
                return;
            }
            thread::sleep(POLL);
        }
    }
}

/// Applies pending commands; `false` once the backend is gone.
fn apply(commands: &mpsc::Receiver<Command>, entries: &mut HashMap<u64, Entry>) -> bool {
    loop {
        match commands.try_recv() {
            Ok(Command::Open(id, spec)) => {
                entries.insert(
                    id,
                    Entry {
                        spec,
                        live: None,
                        available: None,
                        route: None,
                        retry_at: None,
                    },
                );
            }
            Ok(Command::SetAvoid(id, new_avoid)) => {
                if let Some(entry) = entries.get_mut(&id)
                    && let Kind::Playback {
                        target: PlaybackTarget::Default { avoid },
                        ..
                    } = &mut entry.spec.kind
                {
                    *avoid = new_avoid;
                }
            }
            Ok(Command::Close(id)) => {
                if let Some(mut entry) = entries.remove(&id) {
                    entry.available = Some(false);
                    entry.destroy("closed");
                }
            }
            Err(mpsc::TryRecvError::Empty) => return true,
            Err(mpsc::TryRecvError::Disconnected) => return false,
        }
    }
}

/// Runs one connection until the server goes away or a stream stalls.
fn connection(
    commands: &Rc<mpsc::Receiver<Command>>,
    entries: &Rc<RefCell<HashMap<u64, Entry>>>,
) -> Result<(), pw::Error> {
    let main_loop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&main_loop, None)?;
    let core = context.connect_rc(None)?;
    let registry = core.get_registry_rc()?;
    let graph = Rc::new(RefCell::new(Graph::default()));
    let metadata = Rc::new(RefCell::new(Vec::<Box<dyn std::any::Any>>::new()));

    let quit = main_loop.downgrade();
    let _core_listener = core
        .add_listener_local()
        .error(move |id, _, res, message| {
            if id == pw::core::PW_ID_CORE {
                tracing::debug!("PipeWire core error {res}: {message}");
                if let Some(main_loop) = quit.upgrade() {
                    main_loop.quit();
                }
            }
        })
        .register();

    let reconcile = {
        let (core, graph, entries) = (core.clone(), graph.clone(), entries.clone());
        let reconcile: Rc<dyn Fn()> =
            Rc::new(move || reconcile(&core, &graph.borrow(), &mut entries.borrow_mut()));
        reconcile
    };

    let _registry_listener = watch(&registry, &graph, &reconcile, &metadata);

    let ticks = std::cell::Cell::new(0u32);
    let timer = main_loop.loop_().add_timer({
        let (commands, entries, reconcile, quit) = (
            commands.clone(),
            entries.clone(),
            reconcile.clone(),
            main_loop.downgrade(),
        );
        move |_| {
            if !apply(&commands, &mut entries.borrow_mut()) {
                if let Some(main_loop) = quit.upgrade() {
                    main_loop.quit();
                }
                return;
            }
            ticks.set(ticks.get() + 1);
            if ticks
                .get()
                .is_multiple_of((RETRY.as_millis() / POLL.as_millis()) as u32)
                && stalled(&mut entries.borrow_mut())
            {
                tracing::warn!("PipeWire streams stalled; reconnecting");
                if let Some(main_loop) = quit.upgrade() {
                    main_loop.quit();
                }
                return;
            }
            reconcile();
        }
    });
    timer.update_timer(Some(POLL), Some(POLL)).into_result()?;
    main_loop.run();
    for entry in entries.borrow_mut().values_mut() {
        entry.destroy("audio server disconnected");
    }
    Ok(())
}

/// Keeps `graph` in sync with the registry and reconciles streams on every change.
fn watch(
    registry: &pw::registry::RegistryRc,
    graph: &Rc<RefCell<Graph>>,
    reconcile: &Rc<dyn Fn()>,
    metadata: &Rc<RefCell<Vec<Box<dyn std::any::Any>>>>,
) -> pw::registry::Listener {
    registry
        .add_listener_local()
        .global({
            let (graph, registry, reconcile, metadata) = (
                graph.clone(),
                registry.downgrade(),
                reconcile.clone(),
                metadata.clone(),
            );
            move |global| {
                let Some(props) = global.props else { return };
                match global.type_ {
                    ObjectType::Node => {
                        let name = props.get("node.name").unwrap_or_default().to_owned();
                        let class = props.get("media.class").unwrap_or_default().to_owned();
                        graph.borrow_mut().nodes.insert(global.id, (name, class));
                    }
                    ObjectType::Link => {
                        let node = |key| props.get(key).and_then(|v| v.parse().ok());
                        if let (Some(out), Some(input)) =
                            (node("link.output.node"), node("link.input.node"))
                        {
                            graph.borrow_mut().links.insert(global.id, (out, input));
                        }
                    }
                    ObjectType::Metadata if props.get("metadata.name") == Some("default") => {
                        let Some(registry) = registry.upgrade() else {
                            return;
                        };
                        let Ok(proxy) = registry.bind::<pw::metadata::Metadata, _>(global) else {
                            return;
                        };
                        let (graph, reconcile) = (graph.clone(), reconcile.clone());
                        let listener = proxy
                            .add_listener_local()
                            .property(move |_, key, _, value| {
                                if key == Some("default.audio.sink") {
                                    graph.borrow_mut().default_sink = value.and_then(sink_name);
                                    reconcile();
                                }
                                0
                            })
                            .register();
                        metadata.borrow_mut().push(Box::new((proxy, listener)));
                    }
                    _ => return,
                }
                reconcile();
            }
        })
        .global_remove({
            let (graph, reconcile) = (graph.clone(), reconcile.clone());
            move |id| {
                let mut g = graph.borrow_mut();
                let known = g.nodes.remove(&id).is_some() || g.links.remove(&id).is_some();
                drop(g);
                if known {
                    reconcile();
                }
            }
        })
        .register()
}

/// `{"name": "<sink>"}` from the default sink metadata value.
fn sink_name(value: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(value)
        .ok()?
        .get("name")?
        .as_str()
        .map(str::to_owned)
}

/// Whether a linked stream has had no process callback for the stall time.
fn stalled(entries: &mut HashMap<u64, Entry>) -> bool {
    let checks = (STALL.as_millis() / RETRY.as_millis()) as u64;
    let mut stalled = false;
    for live in entries.values_mut().filter_map(|e| e.live.as_mut()) {
        let processed = live.flags.processed.load(Ordering::Relaxed);
        if !live.flags.linked.load(Ordering::Relaxed) || processed != live.seen {
            live.seen = processed;
            live.still = 0;
        } else {
            live.still += 1;
            stalled |= live.still >= checks;
        }
    }
    stalled
}

/// Brings every stream in line with the graph: create, verify links, destroy.
fn reconcile(core: &pw::core::CoreRc, graph: &Graph, entries: &mut HashMap<u64, Entry>) {
    let now = Instant::now();
    for entry in entries.values_mut() {
        let target = match target(graph, &entry.spec.kind) {
            Ok(target) => target,
            Err(reason) => {
                entry.destroy(&reason);
                continue;
            }
        };
        if let Some(live) = &mut entry.live {
            if live.flags.failed.load(Ordering::Relaxed) {
                entry.destroy("stream failed");
                entry.retry_at = Some(now + RETRY);
                continue;
            }
            if live.target != target.0 {
                entry.destroy("endpoint changed");
                continue;
            }
            let node = live.stream.node_id();
            let peers: Vec<u32> = graph
                .links
                .values()
                .filter_map(|&(out, input)| match &entry.spec.kind {
                    Kind::Capture { .. } => (input == node).then_some(out),
                    Kind::Playback { .. } => (out == node).then_some(input),
                })
                .collect();
            if peers.iter().any(|&p| p != live.target) {
                entry.destroy("stream was linked to another endpoint");
                entry.retry_at = Some(now + RETRY);
                continue;
            }
            let linked = !peers.is_empty();
            live.flags.linked.store(linked, Ordering::Relaxed);
            if linked {
                live.unlinked_since = None;
                if live.flags.format_ok.load(Ordering::Relaxed) {
                    entry.report_route(&target.1);
                    entry.report(true, String::new);
                }
            } else {
                let since = *live.unlinked_since.get_or_insert(now);
                if now.saturating_duration_since(since) >= UNLINKED_DEADLINE {
                    entry.destroy("stream unlinked");
                    entry.retry_at = Some(now + RETRY);
                }
            }
        } else if entry.retry_at.is_none_or(|at| now >= at) {
            entry.retry_at = None;
            match connect(core, &entry.spec.kind, target) {
                Ok(live) => entry.live = Some(live),
                Err(e) => {
                    entry.report(false, || format!("cannot open stream: {e}"));
                    entry.retry_at = Some(now + RETRY);
                }
            }
        }
    }
}

/// The node a stream must be linked to: id, name, whether it is a sink.
fn target(graph: &Graph, kind: &Kind) -> Result<(u32, String, bool), String> {
    let name = match kind {
        Kind::Capture { endpoint, .. }
        | Kind::Playback {
            target: PlaybackTarget::Endpoint(endpoint),
            ..
        } => endpoint.clone(),
        Kind::Playback {
            target: PlaybackTarget::Default { avoid },
            ..
        } => {
            let name = graph
                .default_sink
                .clone()
                .ok_or_else(|| "no default output".to_owned())?;
            if avoid.contains(&name) {
                return Err(format!(
                    "default output `{name}` is a source of this run; playing there would \
                     translate the translation"
                ));
            }
            name
        }
    };
    let (id, class) = graph
        .node(&name)
        .ok_or_else(|| format!("endpoint `{name}` not found"))?;
    let sink = class == "Audio/Sink";
    if matches!(kind, Kind::Playback { .. }) && !sink {
        return Err(format!("`{name}` is not an output"));
    }
    Ok((id, name, sink))
}

fn format_pod(rate: u32) -> Vec<u8> {
    let mut info = AudioInfoRaw::new();
    info.set_format(AudioFormat::S16LE);
    info.set_rate(rate);
    info.set_channels(1);
    let mut position = [0; spa::param::audio::MAX_CHANNELS];
    position[0] = spa::sys::SPA_AUDIO_CHANNEL_MONO;
    info.set_position(position);
    spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(spa::pod::Object {
            type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
            id: spa::param::ParamType::EnumFormat.as_raw(),
            properties: info.into(),
        }),
    )
    .expect("format pod serializes")
    .0
    .into_inner()
}

fn connect(
    core: &pw::core::CoreRc,
    kind: &Kind,
    (target, name, sink): (u32, String, bool),
) -> Result<Live, pw::Error> {
    let capture = matches!(kind, Kind::Capture { .. });
    let mut props = properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => if capture { "Capture" } else { "Playback" },
        *pw::keys::MEDIA_ROLE => "Communication",
        *pw::keys::NODE_NAME => if capture { "live-translate-capture" } else { "live-translate-playback" },
        *pw::keys::TARGET_OBJECT => name,
        "live-translate.stream" => "true",
        "node.dont-reconnect" => "true",
        "node.dont-move" => "true",
    };
    if !matches!(
        kind,
        Kind::Playback {
            target: PlaybackTarget::Default { .. },
            ..
        }
    ) {
        props.insert("node.dont-fallback", "true");
    }
    if capture && sink {
        props.insert(*pw::keys::STREAM_CAPTURE_SINK, "true");
    }
    let stream = StreamRc::new(core.clone(), "live-translate", props)?;
    let flags = Arc::new(Flags::default());
    let (rate, listener): (u32, Box<dyn std::any::Any>) = match kind {
        Kind::Capture { ring, dropped, .. } => {
            let rt = CaptureRt {
                ring: ring.clone(),
                dropped: dropped.clone(),
                flags: flags.clone(),
            };
            (
                INPUT_RATE,
                Box::new(listen(&stream, rt, INPUT_RATE, &flags)?),
            )
        }
        Kind::Playback {
            rate,
            source,
            active,
            ..
        } => {
            let rt = PlaybackRt {
                source: source.clone(),
                active: active.clone(),
                flags: flags.clone(),
                scratch: vec![0; MAX_FRAMES],
            };
            (*rate, Box::new(listen(&stream, rt, *rate, &flags)?))
        }
    };
    let pod = format_pod(rate);
    let mut params = [Pod::from_bytes(&pod).expect("valid pod")];
    stream.connect(
        if capture {
            spa::utils::Direction::Input
        } else {
            spa::utils::Direction::Output
        },
        None,
        StreamFlags::AUTOCONNECT | StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS,
        &mut params,
    )?;
    Ok(Live {
        stream,
        _listener: listener,
        target,
        flags,
        seen: 0,
        still: 0,
        unlinked_since: Some(Instant::now()),
    })
}

trait Process: 'static {
    fn process(&mut self, stream: &pw::stream::Stream);
}

fn listen<D: Process>(
    stream: &StreamRc,
    data: D,
    rate: u32,
    flags: &Arc<Flags>,
) -> Result<StreamListener<D>, pw::Error> {
    let (format_flags, failed) = (flags.clone(), flags.clone());
    stream
        .add_local_listener_with_user_data(data)
        .param_changed(move |_, _, id, param| {
            let Some(param) = param else { return };
            if id != spa::param::ParamType::Format.as_raw() {
                return;
            }
            let mut info = AudioInfoRaw::new();
            let ok = info.parse(param).is_ok()
                && info.format() == AudioFormat::S16LE
                && info.rate() == rate
                && info.channels() == 1;
            if !ok {
                tracing::warn!(
                    "unexpected stream format {:?} {} Hz",
                    info.format(),
                    info.rate()
                );
            }
            format_flags.format_ok.store(ok, Ordering::Relaxed);
        })
        .state_changed(move |_, _, _, state| {
            if let StreamState::Error(e) = state {
                tracing::warn!("PipeWire stream error: {e}");
                failed.failed.store(true, Ordering::Relaxed);
            }
        })
        .process(|stream, data| data.process(stream))
        .register()
}

struct CaptureRt {
    ring: Arc<Mutex<rtrb::Producer<i16>>>,
    dropped: Arc<AtomicU64>,
    flags: Arc<Flags>,
}

impl Process for CaptureRt {
    fn process(&mut self, stream: &pw::stream::Stream) {
        self.flags.processed.fetch_add(1, Ordering::Relaxed);
        let Some(mut buffer) = stream.dequeue_buffer() else {
            return;
        };
        let Some(data) = buffer.datas_mut().first_mut() else {
            return;
        };
        if !self.flags.linked.load(Ordering::Relaxed)
            || !self.flags.format_ok.load(Ordering::Relaxed)
        {
            return;
        }
        let (offset, size) = (data.chunk().offset() as usize, data.chunk().size() as usize);
        let Some(bytes) = data.data() else { return };
        let end = (offset + size).min(bytes.len());
        let valid = &bytes[offset.min(end)..end];
        let samples = (valid.len() / 2) as u64;
        // Never wait in the real-time thread: a busy ring counts as lost audio.
        let Ok(mut ring) = self.ring.try_lock() else {
            self.dropped.fetch_add(samples, Ordering::Relaxed);
            return;
        };
        for pair in valid.as_chunks::<2>().0 {
            if ring.push(i16::from_le_bytes(*pair)).is_err() {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

struct PlaybackRt {
    source: Arc<Mutex<Box<dyn BlockSource>>>,
    active: Arc<AtomicBool>,
    flags: Arc<Flags>,
    scratch: Vec<i16>,
}

impl Process for PlaybackRt {
    fn process(&mut self, stream: &pw::stream::Stream) {
        self.flags.processed.fetch_add(1, Ordering::Relaxed);
        let Some(mut buffer) = stream.dequeue_buffer() else {
            return;
        };
        let requested = buffer.requested() as usize;
        let Some(data) = buffer.datas_mut().first_mut() else {
            return;
        };
        let frames = {
            let Some(bytes) = data.data() else { return };
            let max = (bytes.len() / 2).min(self.scratch.len());
            let frames = if requested > 0 {
                requested.min(max)
            } else {
                max
            };
            let out = &mut self.scratch[..frames];
            let playing = self.active.load(Ordering::Relaxed)
                && self.flags.linked.load(Ordering::Relaxed)
                && self.flags.format_ok.load(Ordering::Relaxed);
            match self.source.try_lock() {
                Ok(mut source) if playing => source.fill(out),
                _ => out.fill(0),
            }
            for (pair, sample) in bytes.as_chunks_mut::<2>().0.iter_mut().zip(out.iter()) {
                pair.copy_from_slice(&sample.to_le_bytes());
            }
            frames
        };
        let chunk = data.chunk_mut();
        *chunk.offset_mut() = 0;
        *chunk.stride_mut() = 2;
        *chunk.size_mut() = (frames * 2) as u32;
    }
}

// These tests need a running PipeWire with pipewire-pulse. They create and remove only
// `lt_test_*` sinks: `cargo test -p lt-platform -- --ignored`.
#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    /// The tests watch whole-graph state (links of our stream names), so they run one by one.
    static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    struct Sink(String);

    impl Sink {
        fn new(name: &str, properties: &str) -> Self {
            let out = Command::new("pactl")
                .args([
                    "load-module",
                    "module-null-sink",
                    &format!("sink_name={name} sink_properties={properties}"),
                ])
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            Self(String::from_utf8(out.stdout).unwrap().trim().to_owned())
        }
    }

    impl Drop for Sink {
        fn drop(&mut self) {
            // Already unloaded by the test is fine.
            let _ = Command::new("pactl")
                .args(["unload-module", &self.0])
                .output();
        }
    }

    /// 440 Hz at half scale; `samples` long, or endless.
    struct Tone {
        phase: f64,
        left: Option<usize>,
    }

    impl Tone {
        fn boxed(seconds: Option<f64>) -> Box<dyn BlockSource> {
            Box::new(Self {
                phase: 0.0,
                left: seconds.map(|s| (s * 24_000.0) as usize),
            })
        }
    }

    impl BlockSource for Tone {
        fn fill(&mut self, out: &mut [i16]) {
            for sample in out {
                if self.left == Some(0) {
                    *sample = 0;
                    continue;
                }
                *sample = (self.phase.sin() * 16_000.0) as i16;
                self.phase += std::f64::consts::TAU * 440.0 / 24_000.0;
                self.left = self.left.map(|l| l - 1);
            }
        }
    }

    fn events() -> (PlaybackEvents, Arc<Mutex<Vec<PlaybackEvent>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        (Arc::new(move |e| sink.lock().unwrap().push(e)), seen)
    }

    async fn playback(
        audio: &PipeWireAudio,
        sink: &str,
        tone: Box<dyn BlockSource>,
    ) -> Box<dyn PlaybackStream> {
        let (events, _) = events();
        let target = PlaybackTarget::Endpoint(sink.into());
        audio
            .open_playback(&target, 24_000, tone, events)
            .await
            .unwrap()
    }

    /// Chunks (and other events) captured during `time`.
    async fn collect(capture: &mut dyn CaptureStream, time: Duration) -> Vec<CaptureEvent> {
        let mut events = Vec::new();
        let deadline = tokio::time::Instant::now() + time;
        while let Ok(Some(event)) = tokio::time::timeout_at(deadline, capture.next()).await {
            events.push(event);
        }
        events
    }

    fn chunks(events: &[CaptureEvent]) -> Vec<&Chunk> {
        events
            .iter()
            .filter_map(|e| match e {
                CaptureEvent::Chunk(c) => Some(c),
                _ => None,
            })
            .collect()
    }

    fn peak(pcm: &[i16]) -> i16 {
        pcm.iter().map(|s| s.saturating_abs()).max().unwrap_or(0)
    }

    /// Waits until the capture delivers a loud chunk.
    async fn until_loud(capture: &mut dyn CaptureStream) {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(CaptureEvent::Chunk(c)) = capture.next().await
                    && peak(&c.pcm) > 5000
                {
                    return;
                }
            }
        })
        .await
        .expect("tone arrives");
    }

    /// Ids of links that start or end at a node named `node_name`.
    fn links_of(node_name: &str) -> Vec<u64> {
        let out = Command::new("pw-dump").output().unwrap();
        let objects: Vec<serde_json::Value> = serde_json::from_slice(&out.stdout).unwrap();
        let nodes: Vec<u64> = objects
            .iter()
            .filter(|o| o["info"]["props"]["node.name"] == node_name)
            .filter_map(|o| o["id"].as_u64())
            .collect();
        objects
            .iter()
            .filter(|o| o["type"] == "PipeWire:Interface:Link")
            .filter(|o| {
                ["output-node-id", "input-node-id"]
                    .iter()
                    .any(|k| o["info"][k].as_u64().is_some_and(|n| nodes.contains(&n)))
            })
            .filter_map(|o| o["id"].as_u64())
            .collect()
    }

    #[test]
    fn default_output_feeding_a_source_is_refused() {
        let mut graph = Graph::default();
        graph
            .nodes
            .insert(1, ("video_in".into(), "Audio/Sink".into()));
        graph
            .nodes
            .insert(2, ("speakers".into(), "Audio/Sink".into()));
        let playback = |target| Kind::Playback {
            target,
            rate: 24_000,
            source: Arc::new(Mutex::new(Tone::boxed(None))),
            active: Arc::new(AtomicBool::new(true)),
        };
        let default = playback(PlaybackTarget::Default {
            avoid: vec!["video_in".into()],
        });
        assert_eq!(target(&graph, &default), Err("no default output".into()));
        graph.default_sink = Some("speakers".into());
        assert_eq!(target(&graph, &default), Ok((2, "speakers".into(), true)));
        graph.default_sink = Some("video_in".into());
        assert!(
            target(&graph, &default)
                .unwrap_err()
                .contains("source of this run")
        );
        let missing = playback(PlaybackTarget::Endpoint("translated_play".into()));
        assert_eq!(
            target(&graph, &missing),
            Err("endpoint `translated_play` not found".into())
        );
    }

    #[tokio::test]
    async fn m24_capture_reconnect_cannot_complete_a_new_chunk_with_old_speech() {
        use lt_core::audio::level_dbfs;
        use lt_core::gate::{Gate, GateAction};

        // Receive the real capture spec and drive its ring and availability callback
        // without a PipeWire connection.
        let (commands, opened) = mpsc::channel();
        let audio = PipeWireAudio {
            commands: OnceLock::from(Mutex::new(commands)),
        };
        let mut capture = audio.open_capture("test_source").await.unwrap();
        let super::Command::Open(_, spec) = opened.try_recv().unwrap() else {
            panic!("expected capture open");
        };
        let Kind::Capture { ring, .. } = spec.kind else {
            panic!("expected a capture ring");
        };
        let push = |count, sample| {
            let mut ring = ring.lock().unwrap();
            for _ in 0..count {
                ring.push(sample).unwrap();
            }
        };
        push(CHUNK_SAMPLES, 8000);
        let next_chunk = |event| match event {
            Some(CaptureEvent::Chunk(chunk)) => chunk,
            other => panic!("expected capture chunk, got {other:?}"),
        };
        let deadline = Duration::from_secs(2);
        let first = next_chunk(
            tokio::time::timeout(deadline, capture.next())
                .await
                .unwrap(),
        );
        let mut gate = Gate::new(Duration::from_secs(10));
        let idle_at = first.captured_at + Duration::from_secs(11);
        assert!(gate.on_chunk(first, true).contains(&GateAction::Open));

        push(CHUNK_SAMPLES * 4 / 5, 8000);
        tokio::time::timeout(deadline, async {
            while ring.lock().unwrap().slots() != CAPTURE_RING {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("capture pump consumed the partial chunk");
        (spec.notify)(PlaybackEvent::Unavailable("source disconnected".into()));
        assert!(matches!(
            capture.next().await,
            Some(CaptureEvent::Unavailable(_))
        ));
        assert!(gate.on_tick(idle_at).contains(&GateAction::IdleClose));

        (spec.notify)(PlaybackEvent::Available);
        assert_eq!(capture.next().await, Some(CaptureEvent::Available));
        push(CHUNK_SAMPLES, 0);
        let recovered = next_chunk(
            tokio::time::timeout(deadline, capture.next())
                .await
                .unwrap(),
        );
        let loud = level_dbfs(&recovered.pcm) > -50.0;
        assert!(
            !gate.on_chunk(recovered, loud).contains(&GateAction::Open),
            "silent capture reopened the gate with samples from before the disconnect"
        );
    }

    #[tokio::test]
    #[ignore = "needs an isolated PipeWire graph and pw-link"]
    async fn m07_capture_without_links_reports_unavailable_and_rebuilds() {
        let _serial = SERIAL.lock().await;
        let name = "lt_test_unlinked";
        let _sink = Sink::new(name, "device.description=lt_test");
        let audio = PipeWireAudio::new();
        let mut capture = audio.open_capture(name).await.unwrap();
        let _play = playback(&audio, name, Tone::boxed(None)).await;
        until_loud(capture.as_mut()).await;

        let capture_serial = || {
            let out = Command::new("pw-dump").output().unwrap();
            let objects: Vec<serde_json::Value> = serde_json::from_slice(&out.stdout).unwrap();
            objects.iter().find_map(|node| {
                let props = &node["info"]["props"];
                (props["node.name"] == "live-translate-capture" && props["target.object"] == name)
                    .then(|| props["object.serial"].as_u64().unwrap())
            })
        };
        let old_serial = capture_serial().expect("capture node exists");
        let capture_links = links_of("live-translate-capture");
        let links: Vec<_> = links_of(name)
            .into_iter()
            .filter(|id| capture_links.contains(id))
            .collect();
        assert!(!links.is_empty(), "fixture capture must be linked");
        for link in links {
            let out = Command::new("pw-link")
                .args(["-d", &link.to_string()])
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "could not remove fixture link: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }

        tokio::time::timeout(Duration::from_secs(4), async {
            while !matches!(capture.next().await, Some(CaptureEvent::Unavailable(_))) {}
        })
        .await
        .expect("unlinked capture reported unavailable");
        until_loud(capture.as_mut()).await;
        assert_ne!(
            capture_serial().expect("rebuilt capture node exists"),
            old_serial,
            "the capture stream was not rebuilt"
        );
    }

    #[tokio::test]
    #[ignore = "needs PipeWire"]
    async fn tone_into_a_sink_is_captured_at_16_khz() {
        let _serial = SERIAL.lock().await;
        let _sink = Sink::new("lt_test_rate", "device.description=lt_test");
        let audio = PipeWireAudio::new();
        let mut capture = audio.open_capture("lt_test_rate").await.unwrap();
        let _play = playback(&audio, "lt_test_rate", Tone::boxed(None)).await;
        until_loud(capture.as_mut()).await;

        let events = collect(capture.as_mut(), Duration::from_secs(3)).await;
        let samples: usize = chunks(&events).iter().map(|c| c.pcm.len()).sum();
        assert!(
            (45_000..=51_000).contains(&samples),
            "{samples} samples in 3 s"
        );
        assert!(chunks(&events).iter().all(|c| peak(&c.pcm) > 5000));
        assert!(
            chunks(&events)
                .windows(2)
                .all(|w| w[0].captured_at < w[1].captured_at)
        );
    }

    #[tokio::test]
    #[ignore = "needs PipeWire"]
    async fn tone_through_a_virtual_mic_keeps_level_and_duration() {
        let _serial = SERIAL.lock().await;
        let _cleanup = Sink::new("lt_test_vm_play", "device.description=lt_test");
        let remap = Command::new("pactl")
            .args([
                "load-module",
                "module-remap-source",
                "master=lt_test_vm_play.monitor source_name=lt_test_vm",
            ])
            .output()
            .unwrap();
        let _remap = Sink(String::from_utf8(remap.stdout).unwrap().trim().to_owned());
        let audio = PipeWireAudio::new();
        let mut capture = audio.open_capture("lt_test_vm").await.unwrap();
        // Let the capture link before the tone starts.
        tokio::time::timeout(Duration::from_secs(5), async {
            while capture.next().await != Some(CaptureEvent::Available) {}
        })
        .await
        .unwrap();
        let _play = playback(&audio, "lt_test_vm_play", Tone::boxed(Some(1.0))).await;

        let events = collect(capture.as_mut(), Duration::from_secs(3)).await;
        let loud: Vec<_> = chunks(&events)
            .into_iter()
            .filter(|c| peak(&c.pcm) > 5000)
            .collect();
        assert!((9..=12).contains(&loud.len()), "{} loud chunks", loud.len());
    }

    #[tokio::test]
    #[ignore = "needs PipeWire"]
    async fn removed_source_is_never_replaced_and_resumes_when_back() {
        let _serial = SERIAL.lock().await;
        let sink = Sink::new("lt_test_gone", "device.description=lt_test");
        let audio = PipeWireAudio::new();
        let mut capture = audio.open_capture("lt_test_gone").await.unwrap();
        let _play = playback(&audio, "lt_test_gone", Tone::boxed(None)).await;
        until_loud(capture.as_mut()).await;

        drop(sink);
        let events = collect(capture.as_mut(), Duration::from_secs(2)).await;
        assert!(
            events
                .iter()
                .any(|e| matches!(e, CaptureEvent::Unavailable(_))),
            "{events:?}"
        );
        assert_eq!(links_of("live-translate-capture"), Vec::<u64>::new());
        let after: Vec<_> = events
            .iter()
            .skip_while(|e| !matches!(e, CaptureEvent::Unavailable(_)))
            .collect();
        assert!(
            after.iter().all(|e| !matches!(e, CaptureEvent::Chunk(_))),
            "{after:?}"
        );

        let back = Instant::now();
        let _sink = Sink::new("lt_test_gone", "device.description=lt_test");
        until_loud(capture.as_mut()).await;
        assert!(
            back.elapsed() < Duration::from_millis(1500),
            "{:?}",
            back.elapsed()
        );
    }

    #[tokio::test]
    #[ignore = "needs PipeWire"]
    async fn link_to_another_node_mutes_at_once() {
        let _serial = SERIAL.lock().await;
        let _target = Sink::new("lt_test_mv_a", "device.description=lt_test");
        let _other = Sink::new("lt_test_mv_b", "device.description=lt_test");
        let audio = PipeWireAudio::new();
        let mut target = audio.open_capture("lt_test_mv_a").await.unwrap();
        let mut other = audio.open_capture("lt_test_mv_b").await.unwrap();
        let (events, seen) = events();
        let mut play = audio
            .open_playback(
                &PlaybackTarget::Endpoint("lt_test_mv_a".into()),
                24_000,
                Tone::boxed(None),
                events,
            )
            .await
            .unwrap();
        until_loud(target.as_mut()).await;

        let linked = Command::new("pw-link")
            .args([
                "live-translate-playback:output_FL",
                "lt_test_mv_b:playback_FL",
            ])
            .output()
            .unwrap();
        assert!(
            linked.status.success(),
            "{}",
            String::from_utf8_lossy(&linked.stderr)
        );
        let events = collect(other.as_mut(), Duration::from_secs(1)).await;
        let loud: usize = chunks(&events)
            .iter()
            .map(|c| c.pcm.iter().filter(|s| s.abs() > 1000).count())
            .sum();
        // Under 100 ms of tone leaked (a sine is above 1000 most of the time).
        assert!(loud < 1600, "{loud} loud samples reached the other sink");
        assert!(
            seen.lock()
                .unwrap()
                .iter()
                .any(|e| matches!(e, PlaybackEvent::Unavailable(_)))
        );
        play.deactivate();
    }

    #[tokio::test]
    #[ignore = "needs PipeWire"]
    async fn missing_explicit_output_is_not_replaced() {
        let _serial = SERIAL.lock().await;
        let sink = Sink::new("lt_test_out", "device.description=lt_test");
        let audio = PipeWireAudio::new();
        let mut capture = audio.open_capture("lt_test_out").await.unwrap();
        let (events, seen) = events();
        let _play = audio
            .open_playback(
                &PlaybackTarget::Endpoint("lt_test_out".into()),
                24_000,
                Tone::boxed(None),
                events,
            )
            .await
            .unwrap();
        until_loud(capture.as_mut()).await;
        drop(sink);
        for _ in 0..10 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!(links_of("live-translate-playback"), Vec::<u64>::new());
        }
        assert!(matches!(
            seen.lock().unwrap().last(),
            Some(PlaybackEvent::Unavailable(r)) if r.contains("not found")
        ));
    }

    #[tokio::test]
    #[ignore = "needs PipeWire"]
    async fn deactivate_silences_within_200_ms_at_quantum_2048() {
        let _serial = SERIAL.lock().await;
        // The test sink drives its own graph, so forcing its quantum affects nothing else.
        let _sink = Sink::new(
            "lt_test_stop",
            "\"device.description=lt_test node.force-quantum=2048\"",
        );
        let audio = PipeWireAudio::new();
        let mut capture = audio.open_capture("lt_test_stop").await.unwrap();
        let mut play = playback(&audio, "lt_test_stop", Tone::boxed(None)).await;
        until_loud(capture.as_mut()).await;

        let stop = Instant::now();
        play.deactivate();
        let events = collect(capture.as_mut(), Duration::from_secs(1)).await;
        let late: Vec<_> = chunks(&events)
            .into_iter()
            .filter(|c| c.captured_at >= stop + Duration::from_millis(200))
            .map(|c| peak(&c.pcm))
            .collect();
        assert!(late.len() >= 5, "{late:?}");
        assert!(late.iter().all(|&p| p < 100), "{late:?}");
    }
}
