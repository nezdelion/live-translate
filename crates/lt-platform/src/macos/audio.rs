//! Core Audio capture and playback streams with strict routing.
//!
//! One thread owns every stream and compares it with the devices of the system when Core
//! Audio reports a change, and every second. A stream is an `IOProc` on the device itself, so
//! it cannot move to another one. Real-time callbacks only convert between the buffers of the
//! device and a lock-free ring or a `BlockSource`.

use std::any::Any;
use std::ffi::c_void;
use std::iter;
use std::mem::{offset_of, size_of};
use std::ptr::{self, NonNull};
use std::slice;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread;
use std::time::Instant;

use async_trait::async_trait;
use lt_core::ports::{
    AudioBackend, BlockSource, CaptureStream, PlatformError, PlaybackEvent, PlaybackEvents,
    PlaybackStream, PlaybackTarget,
};
use objc2_core_audio::{
    AudioDeviceCreateIOProcID, AudioDeviceDestroyIOProcID, AudioDeviceIOProcID, AudioDeviceStart,
    AudioDeviceStop, AudioHardwareIOProcStreamUsage, AudioObjectAddPropertyListener, AudioObjectID,
    AudioObjectPropertyAddress, AudioObjectPropertyScope, AudioObjectPropertySelector,
    AudioObjectRemovePropertyListener, AudioObjectSetPropertyData,
    kAudioDevicePropertyIOProcStreamUsage, kAudioDevicePropertyNominalSampleRate,
    kAudioHardwarePropertyDefaultOutputDevice, kAudioHardwarePropertyDevices,
    kAudioObjectPropertyScopeGlobal, kAudioObjectPropertyScopeInput,
    kAudioObjectPropertyScopeOutput, kAudioStreamPropertyVirtualFormat,
};
use objc2_core_audio_types::{
    AudioBuffer, AudioBufferList, AudioStreamBasicDescription, AudioTimeStamp,
    kAudioFormatFlagIsBigEndian, kAudioFormatFlagIsFloat, kAudioFormatLinearPCM,
};

use super::devices::{SYSTEM, address, snapshot, status_text, streams, value};
use super::permission;
use super::routing::{RETRY, Spec, Streams, Want, resolve};
use crate::capture::{Samples, capture};
use crate::convert::{CaptureConverter, PlaybackConverter};

/// Audio backend on Core Audio; its thread starts on first use and stays.
pub struct CoreAudio {
    commands: OnceLock<Commands>,
}

/// Never freed, because Core Audio may still be calling a listener that was removed.
type Commands = &'static mpsc::Sender<Command>;

enum Command {
    Open(u64, Spec),
    SetAvoid(u64, Vec<String>),
    Close(u64),
    DevicesChanged,
}

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

impl CoreAudio {
    pub fn new() -> Self {
        Self {
            commands: OnceLock::new(),
        }
    }

    fn commands(&self) -> Commands {
        self.commands.get_or_init(|| {
            let (tx, rx) = mpsc::channel();
            let commands: Commands = Box::leak(Box::new(tx));
            thread::Builder::new()
                .name("lt-coreaudio".into())
                .spawn(move || audio_thread(&rx, commands))
                .expect("Core Audio thread starts");
            commands
        })
    }

    fn open(&self, spec: Spec) -> OpenStream {
        let (id, commands) = (NEXT_ID.fetch_add(1, Ordering::Relaxed), self.commands());
        let _ = commands.send(Command::Open(id, spec));
        OpenStream { id, commands }
    }
}

#[async_trait]
impl AudioBackend for CoreAudio {
    async fn open_capture(&self, endpoint: &str) -> Result<Box<dyn CaptureStream>, PlatformError> {
        let want = Want::Capture(endpoint.to_owned());
        let found = tokio::task::spawn_blocking(move || resolve(&snapshot()?, &want))
            .await
            .map_err(|e| PlatformError::Failed(e.to_string()))?;
        // A missing device may come back; one that cannot be captured never will.
        if let Err(e @ PlatformError::Failed(_)) = found {
            return Err(e);
        }
        permission::microphone().await?;
        let commands = self.commands();
        capture(|samples, link| {
            Ok(self.open(Spec {
                want: Want::Capture(endpoint.to_owned()),
                notify: Arc::new(move |event| match event {
                    PlaybackEvent::Available => link.available(),
                    PlaybackEvent::Unavailable(reason) => link.unavailable(reason),
                    PlaybackEvent::Routed(_) => {}
                }),
                open: Box::new(move |route, callbacks| {
                    // The first lock of a mutex may allocate, so it is not left to the callback.
                    samples.push(iter::empty());
                    let rt = CaptureRt {
                        samples: samples.clone(),
                        converter: CaptureConverter::new(route.rate),
                    };
                    Io::start(route.device, callbacks, rt, commands)
                }),
            }))
        })
    }

    async fn open_playback(
        &self,
        target: &PlaybackTarget,
        rate: u32,
        source: Box<dyn BlockSource>,
        events: PlaybackEvents,
    ) -> Result<Box<dyn PlaybackStream>, PlatformError> {
        let commands = self.commands();
        let source = Arc::new(Mutex::new(source));
        let active = Arc::new(AtomicBool::new(true));
        let playing = active.clone();
        let stream = self.open(Spec {
            want: Want::Playback(target.clone()),
            notify: events,
            open: Box::new(move |route, callbacks| {
                // The first lock of a mutex may allocate, so it is not left to the callback.
                drop(source.lock());
                let rt = PlaybackRt {
                    source: source.clone(),
                    active: playing.clone(),
                    converter: PlaybackConverter::new(rate, route.rate),
                };
                Io::start(route.device, callbacks, rt, commands)
            }),
        });
        Ok(Box::new(Playback { stream, active }))
    }
}

/// Closes its stream when dropped.
struct OpenStream {
    id: u64,
    commands: Commands,
}

impl Drop for OpenStream {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Close(self.id));
    }
}

struct Playback {
    stream: OpenStream,
    active: Arc<AtomicBool>,
}

impl PlaybackStream for Playback {
    fn set_avoid(&mut self, avoid: Vec<String>) {
        let _ = self
            .stream
            .commands
            .send(Command::SetAvoid(self.stream.id, avoid));
    }

    fn deactivate(&mut self) {
        // Silence from the next callback on; the stream is closed next.
        if self.active.swap(false, Ordering::Relaxed) {
            let _ = self.stream.commands.send(Command::Close(self.stream.id));
        }
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        self.deactivate();
    }
}

// ---------------------------------------------------------------- Core Audio thread

fn audio_thread(commands: &mpsc::Receiver<Command>, wake: Commands) {
    // The first snapshot also makes the notifications work.
    let _ = snapshot();
    for selector in [
        kAudioHardwarePropertyDevices,
        kAudioHardwarePropertyDefaultOutputDevice,
    ] {
        if let Err(e) = listen(SYSTEM, selector, wake) {
            tracing::warn!("changes of devices are noticed late: {e}");
        }
    }
    let mut streams = Streams::default();
    let mut check_at = Instant::now() + RETRY;
    loop {
        let first = if streams.is_empty() {
            commands.recv().ok()
        } else {
            let wait = check_at.saturating_duration_since(Instant::now());
            commands.recv_timeout(wait).ok()
        };
        for command in first.into_iter().chain(commands.try_iter()) {
            match command {
                Command::Open(id, spec) => streams.open(id, spec),
                Command::SetAvoid(id, avoid) => streams.set_avoid(id, avoid),
                Command::Close(id) => streams.close(id),
                Command::DevicesChanged => {}
            }
        }
        if streams.is_empty() {
            continue;
        }
        let now = Instant::now();
        if now >= check_at {
            streams.check_stalls(now);
            check_at = now + RETRY;
        }
        streams.reconcile(&snapshot().unwrap_or_default(), now);
    }
}

unsafe extern "C-unwind" fn devices_changed(
    _: AudioObjectID,
    _: u32,
    _: NonNull<AudioObjectPropertyAddress>,
    wake: *mut c_void,
) -> i32 {
    // SAFETY: `listen` passes a sender that is never freed.
    let wake: Commands = unsafe { &*wake.cast_const().cast() };
    let _ = wake.send(Command::DevicesChanged);
    0
}

fn listen(
    object: AudioObjectID,
    selector: AudioObjectPropertySelector,
    wake: Commands,
) -> Result<(), String> {
    let mut address = address(selector, kAudioObjectPropertyScopeGlobal);
    // SAFETY: `devices_changed` expects a `Commands`.
    check(unsafe {
        AudioObjectAddPropertyListener(
            object,
            NonNull::from(&mut address),
            Some(devices_changed),
            ptr::from_ref(wake).cast_mut().cast(),
        )
    })
}

fn check(status: i32) -> Result<(), String> {
    if status == 0 {
        Ok(())
    } else {
        Err(status_text(status))
    }
}

// ---------------------------------------------------------------- streams

/// The real-time side of a stream. Must not block or allocate.
trait Process: Send + 'static {
    /// The direction of the device that is used.
    const SCOPE: AudioObjectPropertyScope;
    const UNUSED: AudioObjectPropertyScope;

    /// # Safety
    /// The lists must be those of the current callback.
    unsafe fn process(&mut self, input: NonNull<AudioBufferList>, output: NonNull<AudioBufferList>);
}

struct Rt<P> {
    callbacks: Arc<AtomicU64>,
    process: P,
}

unsafe extern "C-unwind" fn io_proc<P: Process>(
    _: AudioObjectID,
    _: NonNull<AudioTimeStamp>,
    input: NonNull<AudioBufferList>,
    _: NonNull<AudioTimeStamp>,
    output: NonNull<AudioBufferList>,
    _: NonNull<AudioTimeStamp>,
    rt: *mut c_void,
) -> i32 {
    // SAFETY: `Io` passes its `Rt<P>` and frees it after the last callback; callbacks of one
    // `IOProc` do not overlap.
    unsafe {
        let rt = &mut *rt.cast::<Rt<P>>();
        rt.callbacks.fetch_add(1, Ordering::Relaxed);
        rt.process.process(input, output);
    }
    0
}

/// A running `IOProc`; stops when dropped.
struct Io<P> {
    device: AudioObjectID,
    proc_id: AudioDeviceIOProcID,
    rt: *mut Rt<P>,
    wake: Commands,
}

impl<P: Process> Io<P> {
    fn start(
        device: AudioObjectID,
        callbacks: Arc<AtomicU64>,
        process: P,
        wake: Commands,
    ) -> Result<Box<dyn Any>, String> {
        for stream in streams(device, P::SCOPE) {
            let format: Option<AudioStreamBasicDescription> =
                value(stream, kAudioStreamPropertyVirtualFormat);
            if !format.is_some_and(|f| is_float(&f)) {
                return Err("the device does not use the float format".into());
            }
        }
        let mut io = Self {
            device,
            proc_id: None,
            rt: Box::into_raw(Box::new(Rt { callbacks, process })),
            wake,
        };
        // SAFETY: `io_proc::<P>` expects the `Rt<P>` that `io` owns.
        check(unsafe {
            AudioDeviceCreateIOProcID(
                device,
                Some(io_proc::<P>),
                io.rt.cast(),
                NonNull::from(&mut io.proc_id),
            )
        })?;
        io.disable_unused_streams();
        listen(device, kAudioDevicePropertyNominalSampleRate, wake)?;
        // SAFETY: the id belongs to this device.
        check(unsafe { AudioDeviceStart(device, io.proc_id) })?;
        Ok(Box::new(io))
    }

    /// Without this, playing into a headset also turns its microphone on: macOS would ask for
    /// the permission, and a Bluetooth headset would drop to telephone quality.
    fn disable_unused_streams(&self) {
        let count = streams(self.device, P::UNUSED).len();
        if count == 0 {
            return;
        }
        let size =
            offset_of!(AudioHardwareIOProcStreamUsage, mStreamIsOn) + count * size_of::<u32>();
        // Zeros in `mStreamIsOn` turn the streams off; `u64` for the alignment.
        let mut usage = vec![0_u64; size.div_ceil(size_of::<u64>())];
        let mut address = address(kAudioDevicePropertyIOProcStreamUsage, P::UNUSED);
        // SAFETY: `usage` has room for the header and `count` flags.
        let status = unsafe {
            let header = usage.as_mut_ptr().cast::<AudioHardwareIOProcStreamUsage>();
            (&raw mut (*header).mIOProc)
                .cast::<AudioDeviceIOProcID>()
                .write(self.proc_id);
            (&raw mut (*header).mNumberStreams).write(count as u32);
            AudioObjectSetPropertyData(
                self.device,
                NonNull::from(&mut address),
                0,
                ptr::null(),
                size as u32,
                NonNull::from(usage.as_mut_slice()).cast(),
            )
        };
        if status != 0 {
            tracing::warn!("cannot turn off unused streams: {}", status_text(status));
        }
    }
}

impl<P> Drop for Io<P> {
    fn drop(&mut self) {
        let mut address = address(
            kAudioDevicePropertyNominalSampleRate,
            kAudioObjectPropertyScopeGlobal,
        );
        // SAFETY: called outside of the callback, `AudioDeviceStop` returns after the last one,
        // so nothing uses `rt` any more. Errors mean the device is gone already.
        unsafe {
            AudioObjectRemovePropertyListener(
                self.device,
                NonNull::from(&mut address),
                Some(devices_changed),
                ptr::from_ref(self.wake).cast_mut().cast(),
            );
            if self.proc_id.is_some() {
                AudioDeviceStop(self.device, self.proc_id);
                AudioDeviceDestroyIOProcID(self.device, self.proc_id);
            }
            drop(Box::from_raw(self.rt));
        }
    }
}

fn is_float(format: &AudioStreamBasicDescription) -> bool {
    format.mFormatID == kAudioFormatLinearPCM
        && format.mFormatFlags & kAudioFormatFlagIsFloat != 0
        && format.mFormatFlags & kAudioFormatFlagIsBigEndian == 0
        && format.mBitsPerChannel == 32
}

/// Channels and samples of every buffer in use; unused streams have no data.
///
/// # Safety
/// `list` must be a valid list of float buffers for `'a`.
unsafe fn buffers<'a>(
    list: NonNull<AudioBufferList>,
) -> impl Iterator<Item = (usize, NonNull<[f32]>)> + use<'a> {
    // SAFETY: the list really has `mNumberBuffers` buffers.
    let buffers: &'a [AudioBuffer] = unsafe {
        let list = list.as_ptr();
        slice::from_raw_parts(
            (&raw const (*list).mBuffers).cast(),
            (*list).mNumberBuffers as usize,
        )
    };
    buffers.iter().filter_map(|buffer| {
        let data = NonNull::new(buffer.mData.cast::<f32>())?;
        let samples = buffer.mDataByteSize as usize / size_of::<f32>();
        (buffer.mNumberChannels > 0).then(|| {
            (
                buffer.mNumberChannels as usize,
                NonNull::slice_from_raw_parts(data, samples),
            )
        })
    })
}

struct CaptureRt {
    samples: Samples,
    converter: CaptureConverter,
}

impl Process for CaptureRt {
    const SCOPE: AudioObjectPropertyScope = kAudioObjectPropertyScopeInput;
    const UNUSED: AudioObjectPropertyScope = kAudioObjectPropertyScopeOutput;

    unsafe fn process(&mut self, input: NonNull<AudioBufferList>, _: NonNull<AudioBufferList>) {
        // SAFETY: nothing writes to the input during the callback.
        let buffers = unsafe { buffers(input).map(|(n, data)| (n, data.as_ref())) };
        self.converter
            .convert(buffers, |s| self.samples.push(iter::once(s)));
    }
}

struct PlaybackRt {
    source: Arc<Mutex<Box<dyn BlockSource>>>,
    active: Arc<AtomicBool>,
    converter: PlaybackConverter,
}

impl Process for PlaybackRt {
    const SCOPE: AudioObjectPropertyScope = kAudioObjectPropertyScopeOutput;
    const UNUSED: AudioObjectPropertyScope = kAudioObjectPropertyScopeInput;

    unsafe fn process(&mut self, _: NonNull<AudioBufferList>, output: NonNull<AudioBufferList>) {
        // The buffers come zeroed, so there is nothing to do for silence.
        if !self.active.load(Ordering::Relaxed) {
            return;
        }
        if let Ok(mut source) = self.source.try_lock() {
            // SAFETY: the buffers of a list do not overlap.
            let buffers = unsafe { buffers(output).map(|(n, mut data)| (n, data.as_mut())) };
            self.converter.convert(&mut **source, buffers);
        }
    }
}
