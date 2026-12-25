//! Capture side shared by the systems: 16 kHz mono samples pushed by a real-time callback come
//! out as timestamped chunks, with lost audio and interruptions reported.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use lt_core::audio::{CHUNK_DURATION, CHUNK_SAMPLES, Chunk, INPUT_BACKLOG_CHUNKS, INPUT_RATE};
use lt_core::ports::{CaptureEvent, CaptureStream, PlatformError};
use tokio::sync::Notify;

/// Capture ring between the real-time callback and the pump (1 s).
const CAPTURE_RING: usize = INPUT_RATE as usize;

/// Opens a source with `open`, which gets the ends to push samples and availability into and
/// returns a guard that closes the source when dropped.
pub fn capture<G: Send + 'static>(
    open: impl FnOnce(Samples, Link) -> Result<G, PlatformError>,
) -> Result<Box<dyn CaptureStream>, PlatformError> {
    let (producer, consumer) = rtrb::RingBuffer::new(CAPTURE_RING);
    let queue = Arc::new(CaptureQueue::default());
    let dropped = Arc::new(AtomicU64::new(0));
    let discontinuity = Arc::new(AtomicU64::new(0));
    let samples = Samples {
        ring: Arc::new(Mutex::new(producer)),
        dropped: dropped.clone(),
    };
    let link = Link {
        queue: queue.clone(),
        discontinuity: discontinuity.clone(),
    };
    let source = open(samples, link)?;
    let stop = Arc::new(AtomicBool::new(false));
    let pump = {
        let (queue, stop) = (queue.clone(), stop.clone());
        thread::Builder::new()
            .name("lt-capture".into())
            .spawn(move || pump(consumer, &dropped, &discontinuity, &queue, &stop))
            .expect("capture pump starts")
    };
    Ok(Box::new(Capture {
        _source: source,
        queue,
        _pump: Pump {
            stop,
            thread: Some(pump),
        },
    }))
}

/// Where the real-time callback puts captured samples; clones feed the same capture.
#[derive(Clone)]
pub struct Samples {
    ring: Arc<Mutex<rtrb::Producer<i16>>>,
    dropped: Arc<AtomicU64>,
}

impl Samples {
    /// Never waits or allocates: what does not fit, or meets a busy ring, counts as lost audio.
    pub fn push(&self, samples: impl ExactSizeIterator<Item = i16>) {
        let Ok(mut ring) = self.ring.try_lock() else {
            self.dropped
                .fetch_add(samples.len() as u64, Ordering::Relaxed);
            return;
        };
        for sample in samples {
            if ring.push(sample).is_err() {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

/// Reports whether the source is there.
pub struct Link {
    queue: Arc<CaptureQueue>,
    discontinuity: Arc<AtomicU64>,
}

impl Link {
    pub fn available(&self) {
        self.queue.push_event(CaptureEvent::Available);
    }

    /// Also separates the audio before from the audio after.
    pub fn unavailable(&self, reason: String) {
        self.discontinuity.fetch_add(1, Ordering::Release);
        self.queue.push_event(CaptureEvent::Unavailable(reason));
    }
}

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

/// Dropped in this order: the source closes before the pump stops.
struct Capture<G> {
    _source: G,
    queue: Arc<CaptureQueue>,
    _pump: Pump,
}

#[async_trait]
impl<G: Send> CaptureStream for Capture<G> {
    async fn next(&mut self) -> Option<CaptureEvent> {
        loop {
            if let Some(event) = self.queue.pop() {
                return Some(event);
            }
            self.queue.notify.notified().await;
        }
    }
}

/// Stops the pump thread when dropped.
struct Pump {
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Drop for Pump {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A capture of a source that the test plays.
    fn opened() -> (Box<dyn CaptureStream>, Samples, Link) {
        let mut ends = None;
        let stream = capture(|samples, link| {
            ends = Some((samples, link));
            Ok(())
        })
        .unwrap();
        let (samples, link) = ends.unwrap();
        (stream, samples, link)
    }

    #[test]
    fn dropping_the_stream_closes_the_source() {
        let source = Arc::new(());
        let guard = source.clone();
        let stream = capture(|_, _| Ok(guard)).unwrap();
        assert_eq!(Arc::strong_count(&source), 2);
        drop(stream);
        assert_eq!(Arc::strong_count(&source), 1);
    }

    #[tokio::test]
    async fn audio_that_does_not_fit_is_reported_as_lost() {
        let (mut capture, samples, _link) = opened();
        // Holds the ring, as another callback would.
        let busy = samples.ring.lock().unwrap();
        samples.push(vec![0; CHUNK_SAMPLES].into_iter());
        drop(busy);
        let event = tokio::time::timeout(Duration::from_secs(2), capture.next()).await;
        assert_eq!(event, Ok(Some(CaptureEvent::Dropped(CHUNK_DURATION))));
    }

    #[tokio::test]
    async fn m24_capture_reconnect_cannot_complete_a_new_chunk_with_old_speech() {
        use lt_core::audio::level_dbfs;
        use lt_core::gate::{Gate, GateAction};

        let (mut capture, samples, link) = opened();
        let push = |count, sample| samples.push(vec![sample; count].into_iter());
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
            while samples.ring.lock().unwrap().slots() != CAPTURE_RING {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("capture pump consumed the partial chunk");
        link.unavailable("source disconnected".into());
        assert!(matches!(
            capture.next().await,
            Some(CaptureEvent::Unavailable(_))
        ));
        assert!(gate.on_tick(idle_at).contains(&GateAction::IdleClose));

        link.available();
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
}
