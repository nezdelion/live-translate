//! Paced speech output: a turn queue filled by the async side, a render thread that
//! time-stretches it into 10 ms blocks, and an SPSC ring the real-time callback copies from.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use async_trait::async_trait;
use lt_core::audio::{OUTPUT_BACKLOG_SAMPLES, OUTPUT_RATE, seconds};
use lt_core::pacing::playback_speed;
use lt_core::ports::{
    AudioBackend, BlockSource, OutputEvent, OutputEvents, PlatformError, PlaybackEvent,
    PlaybackEvents, PlaybackStream, PlaybackTarget, SpeechOutput, SpeechOutputFactory,
};
use signalsmith_stretch::Stretch;

/// Samples per rendered block (10 ms).
const BLOCK: usize = OUTPUT_RATE as usize / 100;
/// Blocks rendered ahead of the real-time callback (60 ms).
const RING_BLOCKS: usize = 6;
/// A new turn starts once this much of it is buffered (150 ms)...
const START_BUFFER: usize = OUTPUT_RATE as usize * 15 / 100;
/// ...or this many samples of output time after its first audio arrived (300 ms).
const START_TIMEOUT: u64 = OUTPUT_RATE as u64 * 3 / 10;
/// Highest playback speed; bounds how much silence drains the stretcher.
const MAX_SPEED: usize = 3;
const RENDER_INTERVAL: Duration = Duration::from_millis(2);
/// Sentinel turn ID meaning "no turn" (silence or unused slot).
const NO_TURN: u64 = u64::MAX;
/// Recent cancelled/evicted turn IDs tracked lock-free for the RT callback.
const CANCELLED_SLOTS: usize = 8;

/// Opens [`PacedSpeechOutput`]s on playback streams of an audio backend.
pub struct PacedOutputFactory {
    audio: Arc<dyn AudioBackend>,
}

impl PacedOutputFactory {
    pub fn new(audio: Arc<dyn AudioBackend>) -> Self {
        Self { audio }
    }
}

#[async_trait]
impl SpeechOutputFactory for PacedOutputFactory {
    async fn open(
        &self,
        target: &PlaybackTarget,
        base_speed: f64,
        events: OutputEvents,
    ) -> Result<Box<dyn SpeechOutput>, PlatformError> {
        let (shared, renderer, source) = parts(base_speed, events.clone());
        let stream_events: PlaybackEvents = Arc::new(move |event| {
            events(match event {
                PlaybackEvent::Available => OutputEvent::Available,
                PlaybackEvent::Unavailable(reason) => OutputEvent::Unavailable(reason),
                PlaybackEvent::Routed(name) => OutputEvent::Routed(name),
            });
        });
        let stream = self
            .audio
            .open_playback(target, OUTPUT_RATE, Box::new(source), stream_events)
            .await?;
        Ok(Box::new(PacedSpeechOutput::spawn(shared, renderer, stream)))
    }
}

/// Translated speech of one direction played at base speed with catch-up.
pub struct PacedSpeechOutput {
    shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    stream: Box<dyn PlaybackStream>,
}

impl PacedSpeechOutput {
    fn spawn(shared: Arc<Shared>, mut renderer: Renderer, stream: Box<dyn PlaybackStream>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let thread = thread::Builder::new()
            .name("lt-render".into())
            .spawn(move || {
                while !stopped.load(Ordering::Relaxed) {
                    renderer.fill_ring();
                    thread::sleep(RENDER_INTERVAL);
                }
            })
            .expect("render thread starts");
        Self {
            shared,
            stop,
            thread: Some(thread),
            stream,
        }
    }

    /// Drops all unplayed audio; the output turns silent.
    fn flush(&self) {
        let mut queue = self.shared.lock();
        queue.turns.clear();
        self.shared.generation.fetch_add(1, Ordering::Release);
    }

    fn stop_thread(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            // A panicked render thread has nothing left to clean up.
            let _ = thread.join();
        }
    }
}

impl SpeechOutput for PacedSpeechOutput {
    fn push(&self, turn: u64, pcm: &[i16]) {
        let dropped = {
            let mut queue = self.shared.lock();
            let clock = queue.clock;
            if queue.turns.back().is_none_or(|t| t.id != turn) {
                queue.turns.push_back(Turn::new(turn));
            }
            let entry = queue.turns.back_mut().expect("turn exists");
            if entry.samples.is_empty() {
                entry.waiting_since = clock;
            }
            entry.samples.extend(pcm);
            let (dropped, evicted) = queue.trim();
            for id in evicted {
                self.shared.cancel_turn_id(id);
            }
            dropped
        };
        if dropped > 0 {
            (self.shared.events)(OutputEvent::Overflow(Duration::from_secs_f64(seconds(
                dropped,
                OUTPUT_RATE,
            ))));
        }
    }

    fn end_turn(&self, turn: u64) {
        if let Some(entry) = self.shared.lock().turns.iter_mut().find(|t| t.id == turn) {
            entry.complete = true;
        }
    }

    fn cancel_turn(&self, turn: u64) {
        let mut queue = self.shared.lock();
        if let Some(index) = queue.turns.iter().position(|t| t.id == turn) {
            let removed = queue.turns.remove(index).expect("index is valid");
            if removed.started {
                queue.restart = true;
                self.shared.cancel_turn_id(turn);
            }
        }
    }

    fn backlog(&self) -> Duration {
        let pending = self.shared.lock().pending();
        Duration::from_secs_f64(seconds(pending, OUTPUT_RATE) / self.shared.base_speed)
    }

    fn set_avoid(&mut self, avoid: Vec<String>) {
        self.stream.set_avoid(avoid);
    }

    fn deactivate(&mut self) {
        self.flush();
        self.stream.deactivate();
        self.stop_thread();
    }
}

impl Drop for PacedSpeechOutput {
    fn drop(&mut self) {
        self.stop_thread();
    }
}

/// Creates the connected parts of an output: shared queue, renderer and ring reader.
fn parts(base_speed: f64, events: OutputEvents) -> (Arc<Shared>, Renderer, RingSource) {
    let cancelled = Arc::new(CancelledTurns::new());
    let shared = Arc::new(Shared {
        queue: Mutex::new(Queue::default()),
        generation: Arc::new(AtomicU64::new(0)),
        cancelled: cancelled.clone(),
        base_speed,
        events,
    });
    let (producer, consumer) = rtrb::RingBuffer::new(RING_BLOCKS);
    let renderer = Renderer {
        shared: shared.clone(),
        stretcher: Stretch::preset_default(1, OUTPUT_RATE),
        producer,
        active: false,
        silence_fed: 0,
        carry: 0.0,
        generation: 0,
        turn: NO_TURN,
        input: Vec::with_capacity(BLOCK * MAX_SPEED + 1),
        output: [0.0; BLOCK],
    };
    let source = RingSource {
        consumer,
        generation: shared.generation.clone(),
        cancelled,
        block: Block::default(),
        pos: BLOCK,
    };
    (shared, renderer, source)
}

struct CancelledTurns {
    slots: [AtomicU64; CANCELLED_SLOTS],
    next: AtomicUsize,
}

impl CancelledTurns {
    fn new() -> Self {
        Self {
            slots: std::array::from_fn(|_| AtomicU64::new(NO_TURN)),
            next: AtomicUsize::new(0),
        }
    }

    fn record(&self, turn: u64) {
        let idx = self.next.fetch_add(1, Ordering::Relaxed) % CANCELLED_SLOTS;
        self.slots[idx].store(turn, Ordering::Release);
    }

    fn contains(&self, turn: u64) -> bool {
        turn != NO_TURN
            && self
                .slots
                .iter()
                .any(|slot| slot.load(Ordering::Acquire) == turn)
    }
}

struct Shared {
    queue: Mutex<Queue>,
    /// Bumped by flush; blocks rendered for an older generation are never played.
    generation: Arc<AtomicU64>,
    cancelled: Arc<CancelledTurns>,
    base_speed: f64,
    events: OutputEvents,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().expect("speech queue lock")
    }

    fn cancel_turn_id(&self, turn: u64) {
        self.cancelled.record(turn);
    }
}

#[derive(Default)]
struct Queue {
    turns: VecDeque<Turn>,
    /// Output samples rendered so far: the clock of start-buffer timeouts.
    clock: u64,
    /// The audio inside the stretcher belongs to a dropped turn.
    restart: bool,
}

impl Queue {
    fn pending(&self) -> usize {
        self.turns.iter().map(|t| t.samples.len()).sum()
    }

    /// Drops the oldest whole turns, then the oldest audio of the last turn, down to the
    /// capacity. Returns the number of dropped samples and any started turns evicted.
    fn trim(&mut self) -> (usize, Vec<u64>) {
        let mut excess = self.pending().saturating_sub(OUTPUT_BACKLOG_SAMPLES);
        let mut dropped = 0;
        let mut evicted = Vec::new();
        while excess > 0 {
            if self.turns.len() > 1 {
                let turn = self.turns.pop_front().expect("several turns");
                if turn.started {
                    self.restart = true;
                    evicted.push(turn.id);
                }
                excess = excess.saturating_sub(turn.samples.len());
                dropped += turn.samples.len();
            } else {
                self.turns[0].samples.drain(..excess);
                dropped += excess;
                excess = 0;
            }
        }
        (dropped, evicted)
    }

    /// Moves up to `n` samples of started or ready turns into `out`.
    /// Returns the turn id of the last turn drawn from, if any.
    fn take(&mut self, n: usize, out: &mut Vec<f32>) -> Option<u64> {
        let clock = self.clock;
        let mut drawn = None;
        while out.len() < n {
            let Some(turn) = self.turns.front_mut() else {
                break;
            };
            if !turn.started {
                if !turn.ready(clock) {
                    break;
                }
                turn.started = true;
            }
            let k = (n - out.len()).min(turn.samples.len());
            if k > 0 {
                drawn = Some(turn.id);
            }
            out.extend(turn.samples.drain(..k).map(|s| f32::from(s) / 32768.0));
            if !turn.samples.is_empty() || !turn.complete {
                break;
            }
            self.turns.pop_front();
        }
        drawn
    }
}

struct Turn {
    id: u64,
    samples: VecDeque<i16>,
    complete: bool,
    /// Started playing; it then plays on without start-buffer checks.
    started: bool,
    /// Output clock when audio last arrived into an empty turn.
    waiting_since: u64,
}

impl Turn {
    fn new(id: u64) -> Self {
        Self {
            id,
            samples: VecDeque::new(),
            complete: false,
            started: false,
            waiting_since: 0,
        }
    }

    fn ready(&self, clock: u64) -> bool {
        self.complete
            || self.samples.len() >= START_BUFFER
            || (!self.samples.is_empty() && clock - self.waiting_since >= START_TIMEOUT)
    }
}

#[derive(Clone, Copy)]
struct Block {
    generation: u64,
    turn: u64,
    samples: [i16; BLOCK],
}

impl Default for Block {
    fn default() -> Self {
        Self {
            generation: 0,
            turn: NO_TURN,
            samples: [0; BLOCK],
        }
    }
}

/// Owned by the render thread.
struct Renderer {
    shared: Arc<Shared>,
    stretcher: Stretch,
    producer: rtrb::Producer<Block>,
    /// The stretcher holds audio that is still to be played.
    active: bool,
    /// Silent input frames fed since the last audio; drains the stretcher's latency.
    silence_fed: usize,
    /// Fractional input frames carried between blocks, so output length stays exact.
    carry: f64,
    generation: u64,
    turn: u64,
    input: Vec<f32>,
    output: [f32; BLOCK],
}

impl Renderer {
    fn fill_ring(&mut self) {
        while !self.producer.is_full() {
            let block = self.render_block();
            self.producer.push(block).expect("ring has room");
        }
    }

    fn render_block(&mut self) -> Block {
        let shared = self.shared.clone();
        let mut queue = shared.lock();
        let generation = shared.generation.load(Ordering::Acquire);
        if generation != self.generation || queue.restart {
            self.generation = generation;
            queue.restart = false;
            self.reset();
        }
        let mut block = Block {
            generation,
            turn: NO_TURN,
            samples: [0; BLOCK],
        };
        let clock = queue.clock;
        queue.clock += BLOCK as u64;
        if !self.active {
            if !queue
                .turns
                .front()
                .is_some_and(|t| t.started || t.ready(clock))
            {
                return block;
            }
            self.active = true;
        }

        let base = shared.base_speed;
        let speed = playback_speed(base, seconds(queue.pending(), OUTPUT_RATE) / base);
        let want = BLOCK as f64 * speed + self.carry;
        let n = want as usize;
        self.carry = want - n as f64;
        self.input.clear();
        if let Some(turn) = queue.take(n, &mut self.input) {
            self.turn = turn;
        }
        block.turn = self.turn;
        if self.input.is_empty() {
            self.silence_fed += n;
        } else {
            self.silence_fed = 0;
        }
        self.input.resize(n, 0.0);
        self.stretcher.process(&self.input, &mut self.output);
        let drained = self.stretcher.input_latency() + self.stretcher.output_latency() * MAX_SPEED;
        if self.silence_fed >= drained {
            self.reset();
        }
        for (out, sample) in block.samples.iter_mut().zip(self.output) {
            *out = (sample.clamp(-1.0, 1.0) * 32767.0) as i16;
        }
        block
    }

    fn reset(&mut self) {
        self.stretcher.reset();
        self.active = false;
        self.silence_fed = 0;
        self.carry = 0.0;
        self.turn = NO_TURN;
    }
}

/// Read by the real-time callback: copies ring blocks of the current generation, silence
/// otherwise. No allocation, locking or DSP.
struct RingSource {
    consumer: rtrb::Consumer<Block>,
    generation: Arc<AtomicU64>,
    cancelled: Arc<CancelledTurns>,
    block: Block,
    pos: usize,
}

impl BlockSource for RingSource {
    fn fill(&mut self, out: &mut [i16]) {
        let generation = self.generation.load(Ordering::Acquire);
        let mut i = 0;
        while i < out.len() {
            if self.pos == BLOCK {
                let Ok(block) = self.consumer.pop() else {
                    out[i..].fill(0);
                    return;
                };
                self.block = block;
                self.pos = 0;
            }
            if self.block.generation != generation || self.cancelled.contains(self.block.turn) {
                self.pos = BLOCK;
                continue;
            }
            let k = (BLOCK - self.pos).min(out.len() - i);
            out[i..i + k].copy_from_slice(&self.block.samples[self.pos..self.pos + k]);
            i += k;
            self.pos += k;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lt_core::pacing::playback_speed;

    fn tone(freq: f64, samples: usize) -> Vec<f32> {
        (0..samples)
            .map(|i| {
                (0.3 * (i as f64 * freq * std::f64::consts::TAU / f64::from(OUTPUT_RATE)).sin())
                    as f32
            })
            .collect()
    }

    /// First and last sample louder than a tenth of the test tone's amplitude.
    fn audible_span(signal: &[f32]) -> Option<(usize, usize)> {
        let loud = |x: &f32| x.abs() > 0.03;
        Some((
            signal.iter().position(loud)?,
            signal.iter().rposition(loud)?,
        ))
    }

    /// Frequency from the number of upward zero crossings in the audible span.
    fn frequency(signal: &[f32]) -> f64 {
        let (first, last) = audible_span(signal).unwrap();
        let span = &signal[first..=last];
        let crossings = span
            .windows(2)
            .filter(|w| w[0] < 0.0 && w[1] >= 0.0)
            .count();
        crossings as f64 * f64::from(OUTPUT_RATE) / span.len() as f64
    }

    struct NoStream;
    impl PlaybackStream for NoStream {
        fn set_avoid(&mut self, _: Vec<String>) {}
        fn deactivate(&mut self) {}
    }

    /// Test playback sink: pulls the output block by block in simulated time, with the
    /// renderer always as far ahead as the ring allows, as the render thread keeps it.
    struct Sink {
        output: PacedSpeechOutput,
        renderer: Renderer,
        source: RingSource,
        played: Vec<f32>,
        events: Arc<Mutex<Vec<OutputEvent>>>,
    }

    impl Sink {
        fn new(base_speed: f64) -> Self {
            let events = Arc::new(Mutex::new(Vec::new()));
            let log = events.clone();
            let (shared, renderer, source) =
                parts(base_speed, Arc::new(move |e| log.lock().unwrap().push(e)));
            let output = PacedSpeechOutput {
                shared,
                stop: Arc::new(AtomicBool::new(false)),
                thread: None,
                stream: Box::new(NoStream),
            };
            Self {
                output,
                renderer,
                source,
                played: Vec::new(),
                events,
            }
        }

        /// Plays `ms` milliseconds of output time.
        fn play(&mut self, ms: usize) {
            for _ in 0..ms / 10 {
                self.renderer.fill_ring();
                let mut block = [0; BLOCK];
                self.source.fill(&mut block);
                self.played
                    .extend(block.iter().map(|&s| f32::from(s) / 32768.0));
            }
        }

        fn push_tone(&self, turn: u64, freq: f64, samples: usize) {
            let pcm: Vec<i16> = tone(freq, samples)
                .iter()
                .map(|&x| (x * 32767.0) as i16)
                .collect();
            self.output.push(turn, &pcm);
        }

        fn overflow(&self) -> Duration {
            self.events
                .lock()
                .unwrap()
                .iter()
                .map(|e| match e {
                    OutputEvent::Overflow(d) => *d,
                    _ => Duration::ZERO,
                })
                .sum()
        }
    }

    /// Longest run of near-silent samples inside the audible span, in samples.
    fn longest_gap(signal: &[f32]) -> usize {
        let (first, last) = audible_span(signal).unwrap();
        let mut longest = 0;
        let mut run = 0;
        for x in &signal[first..=last] {
            run = if x.abs() < 0.01 { run + 1 } else { 0 };
            longest = longest.max(run);
        }
        longest
    }

    fn secs(samples: usize) -> f64 {
        seconds(samples, OUTPUT_RATE)
    }

    #[test]
    fn one_second_tone_at_one_and_a_half() {
        let mut sink = Sink::new(1.5);
        sink.push_tone(0, 440.0, 24_000);
        sink.output.end_turn(0);
        sink.play(2000);
        let (first, last) = audible_span(&sink.played).unwrap();
        let duration = secs(last - first);
        assert!((duration - 0.667).abs() < 0.067, "duration {duration}");
        let freq = frequency(&sink.played);
        assert!((freq - 440.0).abs() < 8.8, "frequency {freq}");
    }

    #[test]
    fn catch_up_keeps_the_paced_length() {
        // 10 s at once at base speed: 2x down to a 3 s backlog (3.5 s), then
        // 0.5 * (backlog + 1) down to 1 s (2 ln 2 s), then 1x for the last second.
        let expected = 3.5 + 2.0 * 2f64.ln() + 1.0;
        assert_eq!(playback_speed(1.0, 3.0), 2.0);
        let mut sink = Sink::new(1.0);
        sink.push_tone(0, 440.0, 10 * 24_000);
        sink.output.end_turn(0);
        sink.play(8000);
        let (first, last) = audible_span(&sink.played).unwrap();
        let length = secs(last - first);
        assert!(
            (length / expected - 1.0).abs() < 0.01,
            "played for {length} s, expected {expected} s"
        );
    }

    #[test]
    fn fractional_speed_consumes_exact_input() {
        // 120.9 input frames per 10 ms block; below the catch-up backlog the speed stays put.
        let base = 0.50375;
        let mut sink = Sink::new(base);
        sink.push_tone(0, 440.0, 10_000);
        sink.output.end_turn(0);
        sink.play(100);
        let before = sink.output.backlog();
        sink.play(500);
        let consumed =
            (before.as_secs_f64() - sink.output.backlog().as_secs_f64()) * base * 24_000.0;
        assert!(
            (consumed - 0.5 * base * 24_000.0).abs() < 1.5,
            "consumed {consumed} frames"
        );
    }

    #[test]
    fn burst_catches_up_without_gaps() {
        let mut sink = Sink::new(1.0);
        for turn in 0..3 {
            sink.push_tone(turn, 440.0, 2 * 24_000);
            sink.output.end_turn(turn);
        }
        sink.play(8000);
        let (first, last) = audible_span(&sink.played).unwrap();
        assert!(
            secs(last - first) < 5.0,
            "played for {} s",
            secs(last - first)
        );
        assert!(
            longest_gap(&sink.played) < BLOCK,
            "gap of {} samples",
            longest_gap(&sink.played)
        );
    }

    #[test]
    fn jittered_packets_never_underrun_mid_turn() {
        // 3 s as 40 ms packets at real-time rate; the first four on time, then late by up to 100 ms.
        let delay = |k: usize| if k < 4 { 0 } else { (k * 37 % 11) * 10 };
        let arrivals: Vec<usize> = (0..75).map(|k| 40 * k + delay(k)).collect();
        let mut sink = Sink::new(1.0);
        let mut next = 0;
        for now in (0..4000).step_by(10) {
            while next < arrivals.len() && arrivals[next] <= now {
                sink.push_tone(0, 440.0, 960);
                next += 1;
                if next == arrivals.len() {
                    sink.output.end_turn(0);
                }
            }
            sink.play(10);
        }
        sink.play(500);
        assert!(
            longest_gap(&sink.played) < BLOCK,
            "gap of {} samples",
            longest_gap(&sink.played)
        );
        let (first, last) = audible_span(&sink.played).unwrap();
        assert!(
            (secs(last - first) - 3.0).abs() < 0.05,
            "played for {} s",
            secs(last - first)
        );
    }

    #[test]
    fn short_completed_turn_starts_at_once() {
        let mut sink = Sink::new(1.0);
        sink.push_tone(0, 440.0, 1920);
        sink.output.end_turn(0);
        sink.play(500);
        let (first, last) = audible_span(&sink.played).unwrap();
        // Only the stretcher latency (120 ms) delays it; waiting for the 300 ms timeout would not.
        assert!(secs(first) < 0.15, "started after {} s", secs(first));
        assert!(
            (secs(last - first) - 0.08).abs() < 0.01,
            "played for {} s",
            secs(last - first)
        );
    }

    #[test]
    fn overflow_keeps_thirty_seconds() {
        // (turns, each turn completed)
        for (turns, complete) in [(8, true), (1, false)] {
            let sink = Sink::new(1.0);
            let pushes_per_turn = 40 / turns;
            for turn in 0..turns as u64 {
                for _ in 0..pushes_per_turn {
                    sink.push_tone(turn, 440.0, 24_000);
                }
                if complete {
                    sink.output.end_turn(turn);
                }
            }
            assert_eq!(
                sink.output.backlog(),
                Duration::from_secs(30),
                "{turns} turns"
            );
            assert_eq!(sink.overflow(), Duration::from_secs(10), "{turns} turns");
        }
    }

    #[test]
    fn flush_silences_at_once_and_old_audio_never_returns() {
        let mut sink = Sink::new(1.0);
        sink.push_tone(0, 440.0, 10 * 24_000);
        sink.output.end_turn(0);
        sink.play(1000);
        sink.output.flush();
        let before = sink.played.len();
        sink.play(1000);
        assert!(
            sink.played[before..].iter().all(|&x| x == 0.0),
            "audio after flush"
        );

        sink.push_tone(1, 880.0, 24_000);
        sink.output.end_turn(1);
        let before = sink.played.len();
        sink.play(2000);
        let freq = frequency(&sink.played[before..]);
        assert!((freq - 880.0).abs() < 17.6, "frequency {freq}");
    }

    #[test]
    fn m06_interrupt_silences_prerendered_audio_even_mid_block() {
        let mut audible_after_interrupt = Vec::new();
        for offset in [0, BLOCK / 2] {
            let mut sink = Sink::new(1.0);
            sink.push_tone(0, 440.0, 5 * 24_000);
            sink.play(500);
            assert!(audible_span(&sink.played).is_some());
            sink.renderer.fill_ring();
            sink.source.fill(&mut vec![0; offset]);

            sink.output.cancel_turn(0);
            let mut samples = [0; BLOCK];
            sink.source.fill(&mut samples);
            audible_after_interrupt.push(samples.iter().filter(|&&x| x != 0).count());
        }
        assert_eq!(
            audible_after_interrupt,
            [0, 0],
            "interrupted PCM reached playback"
        );
    }

    #[test]
    fn interrupted_turn_is_dropped() {
        let mut sink = Sink::new(1.0);
        sink.push_tone(0, 440.0, 5 * 24_000);
        sink.play(500);
        sink.output.cancel_turn(0);
        assert_eq!(sink.output.backlog(), Duration::ZERO);
        let before = sink.played.len();
        sink.play(1000);
        // At most what was already rendered ahead plays out.
        let tail = audible_span(&sink.played[before..]).map_or(0, |(_, last)| last);
        assert!(
            secs(tail) <= 0.07,
            "played {} s after interruption",
            secs(tail)
        );
    }
}
