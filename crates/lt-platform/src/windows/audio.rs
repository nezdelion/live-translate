//! WASAPI capture and playback streams with strict routing.
//!
//! One thread watches the devices and decides which stream belongs to which device. Every
//! open stream has its own thread, bound to that device by id: Windows never moves it. It
//! shares only atomics with the first thread while audio runs.

use std::collections::HashMap;
use std::iter;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use lt_core::audio::INPUT_RATE;
use lt_core::ports::{
    AudioBackend, BlockSource, CaptureStream, Endpoint, EndpointKind, ObservedDevices,
    PlatformError, PlaybackEvent, PlaybackEvents, PlaybackStream, PlaybackTarget,
};
use wasapi::{
    AudioCaptureClient, AudioClient, AudioRenderClient, DeviceEnumerator, DeviceEventCallbacks,
    DeviceEventRegistration, Direction, Handle, SampleType, StreamMode, WasapiError, WaveFormat,
};
use windows::Win32::System::Threading::AvSetMmThreadCharacteristicsW;
use windows::core::w;

use super::devices;
use super::route::{RETRY, Route, State, Stream, Wanted};
use super::silence::Silence;
use crate::capture::{Samples, capture};

/// How often the thread of the devices looks at the streams, and a stream at its stop flag.
const POLL: Duration = Duration::from_millis(20);
/// A stream without events for this long is stalled and opened again.
const STALL: Duration = Duration::from_secs(2);
/// The same before the first event: a Bluetooth microphone needs seconds to switch on.
const FIRST_EVENT: Duration = Duration::from_secs(10);
/// Captured audio that Windows keeps while the thread of the stream is late.
const CAPTURE_BUFFER: Duration = Duration::from_millis(100);
/// `E_ACCESSDENIED`: the privacy settings of Windows refuse the microphone.
const ACCESS_DENIED: i32 = 0x8007_0005_u32.cast_signed();

/// Audio backend on WASAPI; the thread of the devices starts on first use.
pub struct WasapiAudio {
    commands: OnceLock<Mutex<Commands>>,
}

impl WasapiAudio {
    pub fn new() -> Self {
        Self {
            commands: OnceLock::new(),
        }
    }

    fn send(&self, command: Command) -> Result<Commands, PlatformError> {
        let commands = self.commands.get_or_init(|| {
            let (tx, rx) = mpsc::channel();
            thread::Builder::new()
                .name("lt-wasapi".into())
                .spawn(move || device_thread(&rx))
                .expect("WASAPI thread starts");
            Mutex::new(tx)
        });
        let tx = commands.lock().expect("command sender").clone();
        tx.send(command)
            .map_err(|_| PlatformError::Failed("WASAPI thread ended".into()))?;
        Ok(tx)
    }
}

type Commands = mpsc::Sender<Command>;

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

#[async_trait]
impl AudioBackend for WasapiAudio {
    async fn open_capture(&self, endpoint: &str) -> Result<Box<dyn CaptureStream>, PlatformError> {
        capture(|samples, link| {
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let notify = Arc::new(move |event| match event {
                PlaybackEvent::Available => link.available(),
                PlaybackEvent::Unavailable(reason) => link.unavailable(reason),
                PlaybackEvent::Routed(_) => {}
            });
            let entry = Entry {
                route: Route::new(Wanted::Capture(endpoint.to_owned()), notify),
                job: Job::Capture { samples },
            };
            let commands = self.send(Command::Open(id, entry))?;
            Ok(OpenCapture { id, commands })
        })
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
        let entry = Entry {
            route: Route::new(Wanted::Playback(target.clone()), events),
            job: Job::Playback {
                rate,
                source: Arc::new(Mutex::new(source)),
                active: active.clone(),
            },
        };
        let commands = self.send(Command::Open(id, entry))?;
        Ok(Box::new(Playback {
            id,
            active,
            commands,
        }))
    }
}

/// Closes its stream when dropped.
struct OpenCapture {
    id: u64,
    commands: Commands,
}

impl Drop for OpenCapture {
    fn drop(&mut self) {
        // The WASAPI thread may have ended; then there is nothing to close.
        let _ = self.commands.send(Command::Close(self.id));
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
        // Silence from the next block on; the stream is closed next.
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

// ---------------------------------------------------------------- thread of the devices

enum Command {
    Open(u64, Entry),
    SetAvoid(u64, Vec<String>),
    Close(u64),
}

struct Entry {
    route: Route<Worker>,
    job: Job,
}

/// What a stream does with its device; survives stream rebuilds.
#[derive(Clone)]
enum Job {
    Capture {
        samples: Samples,
    },
    Playback {
        rate: u32,
        source: Arc<Mutex<Box<dyn BlockSource>>>,
        active: Arc<AtomicBool>,
    },
}

fn device_thread(commands: &mpsc::Receiver<Command>) {
    let changed = Arc::new(AtomicBool::new(true));
    let mut watch = None;
    let mut devices = Err(String::new());
    let mut refresh_at = Instant::now();
    let mut entries = HashMap::<u64, Entry>::new();
    loop {
        match commands.recv_timeout(POLL) {
            Ok(Command::Open(id, entry)) => {
                entries.insert(id, entry);
            }
            Ok(Command::SetAvoid(id, new_avoid)) => {
                if let Some(entry) = entries.get_mut(&id)
                    && let Wanted::Playback(PlaybackTarget::Default { avoid }) =
                        &mut entry.route.wanted
                {
                    *avoid = new_avoid;
                }
            }
            Ok(Command::Close(id)) => {
                entries.remove(&id);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
        if entries.is_empty() {
            continue;
        }
        let now = Instant::now();
        // Notifications stop when the audio service restarts, so look regularly as well.
        if changed.swap(false, Ordering::Relaxed) || now >= refresh_at {
            refresh_at = now + RETRY;
            devices = refresh(&mut watch, &changed).map_err(|e| {
                watch = None;
                format!("audio server unavailable: {e}")
            });
        }
        for Entry { route, job } in entries.values_mut() {
            route.reconcile(devices.as_ref(), now, |endpoint| {
                Worker::start(endpoint.clone(), job.clone())
            });
        }
    }
}

type Watch = (DeviceEventRegistration, DeviceEnumerator);

/// The current devices; registers for their changes the first time.
fn refresh(
    watch: &mut Option<Watch>,
    changed: &Arc<AtomicBool>,
) -> Result<ObservedDevices, WasapiError> {
    if watch.is_none() {
        wasapi::initialize_mta().ok()?;
        let enumerator = DeviceEnumerator::new()?;
        let notify = || {
            let changed = changed.clone();
            move || changed.store(true, Ordering::Relaxed)
        };
        let (state, default) = (notify(), notify());
        let mut callbacks = DeviceEventCallbacks::new();
        callbacks.set_device_state_callback(move |_, _| state());
        callbacks.set_default_device_callback(move |_, _, _| default());
        let registration = enumerator.register_notification_callback(callbacks)?;
        *watch = Some((registration, enumerator));
    }
    let (_, enumerator) = watch.as_ref().expect("just registered");
    devices::observe(enumerator)
}

// ---------------------------------------------------------------- thread of a stream

/// The thread of one open stream; dropping it stops the audio and waits for the thread.
struct Worker {
    stop: Arc<AtomicBool>,
    state: Arc<Mutex<State>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Worker {
    fn start(device: Endpoint, job: Job) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let state = Arc::new(Mutex::new(State::Opening));
        let thread = {
            let (stop, state) = (stop.clone(), state.clone());
            let set = move |new| *state.lock().expect("stream state") = new;
            thread::Builder::new()
                .name("lt-stream".into())
                .spawn(move || {
                    if let Err(e) = run(&device, &job, &stop, &set) {
                        set(State::Failed(e));
                    }
                })
                .expect("stream thread starts")
        };
        Self {
            stop,
            state,
            thread: Some(thread),
        }
    }
}

impl Stream for Worker {
    fn state(&self) -> State {
        self.state.lock().expect("stream state").clone()
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Opens the device and moves audio until `stop`; the error is what the user reads.
fn run(device: &Endpoint, job: &Job, stop: &AtomicBool, set: &dyn Fn(State)) -> Result<(), String> {
    let cannot_open = |e: WasapiError| format!("cannot open stream: {e}");
    let failed = |e: WasapiError| format!("stream failed: {e}");
    match job {
        Job::Capture { samples } => {
            let mut record = Record::open(&device.name).map_err(|e| match e {
                WasapiError::Windows(e)
                    if e.code().0 == ACCESS_DENIED && device.kind == EndpointKind::Source =>
                {
                    "Windows does not allow the microphone to desktop apps; allow it in \
                     Settings > Privacy & security > Microphone"
                        .to_owned()
                }
                e => cannot_open(e),
            })?;
            record.stream.start().map_err(cannot_open)?;
            set(State::Running);
            let mut silence = Silence::new(Instant::now());
            let mut deadline = Instant::now() + FIRST_EVENT;
            while !stop.load(Ordering::Relaxed) {
                let woken = record.stream.wait();
                let heard = record.read(samples).map_err(failed)?;
                let now = Instant::now();
                if heard {
                    silence.audio(now);
                }
                if device.kind == EndpointKind::Sink {
                    samples.push(iter::repeat_n(0, silence.missing(now)));
                } else if woken {
                    deadline = now + STALL;
                } else if now >= deadline {
                    return Err("stream stalled".into());
                }
            }
        }
        Job::Playback {
            rate,
            source,
            active,
        } => {
            // The previous thread of this stream has ended, so nobody else holds the source.
            let mut source = source.lock().expect("block source");
            let mut render = Render::open(&device.name, *rate).map_err(cannot_open)?;
            // Windows wants the first block before the start.
            render.write(source.as_mut(), active).map_err(failed)?;
            render.stream.start().map_err(cannot_open)?;
            set(State::Running);
            let mut deadline = Instant::now() + FIRST_EVENT;
            while !stop.load(Ordering::Relaxed) {
                if render.stream.wait() {
                    deadline = Instant::now() + STALL;
                } else if Instant::now() >= deadline {
                    return Err("stream stalled".into());
                }
                render.write(source.as_mut(), active).map_err(failed)?;
            }
        }
    }
    Ok(())
}

/// `SPEAKER_FRONT_CENTER`; the crate would take the front left one, and only that would play.
const MONO: u32 = 0x4;

/// An initialized shared stream of mono `i16`; WASAPI converts to the format of the device.
struct Client {
    client: AudioClient,
    event: Handle,
}

impl Client {
    fn open(
        device: &str,
        direction: Direction,
        rate: u32,
        buffer: Duration,
    ) -> Result<Self, WasapiError> {
        wasapi::initialize_mta().ok()?;
        let mut client = DeviceEnumerator::new()?
            .get_device(device)?
            .get_iaudioclient()?;
        client.initialize_client(
            &WaveFormat::new(16, 16, SampleType::Int, rate as usize, 1, Some(MONO)),
            direction,
            StreamMode::EventsShared {
                autoconvert: true,
                buffer_duration_hns: (buffer.as_nanos() / 100) as i64,
            },
            None,
        )?;
        let event = client.set_get_eventhandle()?;
        Ok(Self { client, event })
    }

    fn start(&self) -> Result<(), WasapiError> {
        let mut task = 0;
        // SAFETY: a static string and a valid pointer; Windows ends the class with the thread.
        if let Err(e) = unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &raw mut task) } {
            tracing::debug!("no `Pro Audio` class for a stream: {e}");
        }
        self.client.start_stream()
    }

    /// Whether the device asked for audio or delivered it within the poll interval.
    fn wait(&self) -> bool {
        self.event.wait_for_event(POLL.as_millis() as u32).is_ok()
    }
}

/// Fields drop in order: the stream ends before its event is closed.
struct Record {
    client: AudioCaptureClient,
    stream: Client,
    bytes: Vec<u8>,
}

impl Record {
    /// An input, or what plays on an output.
    fn open(device: &str) -> Result<Self, WasapiError> {
        let stream = Client::open(device, Direction::Capture, INPUT_RATE, CAPTURE_BUFFER)?;
        let client = stream.client.get_audiocaptureclient()?;
        let frames = stream.client.get_buffer_size()? as usize;
        Ok(Self {
            client,
            stream,
            bytes: vec![0; frames * 2],
        })
    }

    /// Hands over all packets that are ready; whether there were any.
    fn read(&mut self, samples: &Samples) -> Result<bool, WasapiError> {
        let mut any = false;
        while self.client.get_next_packet_size()?.is_some_and(|n| n > 0) {
            let (frames, _) = self.client.read_from_device(&mut self.bytes)?;
            let pairs = self.bytes[..frames as usize * 2].as_chunks::<2>().0;
            samples.push(pairs.iter().map(|&pair| i16::from_le_bytes(pair)));
            any = true;
        }
        Ok(any)
    }
}

/// Fields drop in order: the stream ends before its event is closed.
struct Render {
    client: AudioRenderClient,
    stream: Client,
    pcm: Vec<i16>,
    bytes: Vec<u8>,
}

impl Render {
    fn open(device: &str, rate: u32) -> Result<Self, WasapiError> {
        // Zero: the smallest buffer that lasts from one event to the next.
        let stream = Client::open(device, Direction::Render, rate, Duration::ZERO)?;
        let client = stream.client.get_audiorenderclient()?;
        let frames = stream.client.get_buffer_size()? as usize;
        Ok(Self {
            client,
            stream,
            pcm: vec![0; frames],
            bytes: vec![0; frames * 2],
        })
    }

    /// Fills the free part of the buffer.
    fn write(
        &mut self,
        source: &mut dyn BlockSource,
        active: &AtomicBool,
    ) -> Result<(), WasapiError> {
        let frames = self.stream.client.get_available_space_in_frames()? as usize;
        let pcm = &mut self.pcm[..frames];
        if active.load(Ordering::Relaxed) {
            source.fill(pcm);
        } else {
            pcm.fill(0);
        }
        let bytes = &mut self.bytes[..frames * 2];
        for (pair, sample) in bytes.as_chunks_mut::<2>().0.iter_mut().zip(pcm.iter()) {
            pair.copy_from_slice(&sample.to_le_bytes());
        }
        self.client.write_to_device(bytes, None)
    }
}
