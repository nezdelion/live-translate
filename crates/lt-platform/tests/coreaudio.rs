//! Core Audio on a real Mac: a tone played into a loopback driver comes back through the
//! capture, and nothing is heard. Needs a driver such as `BlackHole` and the microphone
//! permission of the terminal:
//!
//! ```sh
//! LT_LOOPBACK=out:BlackHole2ch_UID cargo test -p lt-platform --test coreaudio -- --ignored --nocapture
//! ```
#![cfg(target_os = "macos")]

use std::f64::consts::TAU;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lt_core::ports::{BlockSource, CaptureEvent, PlaybackEvent, PlaybackTarget};

const PLAY_RATE: u32 = 24_000;
const HZ: f64 = 440.0;
const LEVEL: f64 = 0.5;

struct Tone(u32);

impl BlockSource for Tone {
    fn fill(&mut self, out: &mut [i16]) {
        for sample in out {
            let t = f64::from(self.0) / f64::from(PLAY_RATE);
            *sample = ((TAU * HZ * t).sin() * LEVEL * f64::from(i16::MAX)) as i16;
            self.0 = (self.0 + 1) % PLAY_RATE;
        }
    }
}

/// Amplitude of `HZ` in 16 kHz samples, 1.0 at full scale.
fn level(pcm: &[i16]) -> f64 {
    let (mut re, mut im) = (0.0, 0.0);
    for (i, &s) in pcm.iter().enumerate() {
        let (sin, cos) = (TAU * HZ * i as f64 / 16_000.0).sin_cos();
        re += f64::from(s) * cos;
        im += f64::from(s) * sin;
    }
    2.0 * re.hypot(im) / pcm.len() as f64 / f64::from(i16::MAX)
}

#[tokio::test]
#[ignore = "needs a loopback driver and the microphone permission"]
async fn a_tone_comes_back_through_a_loopback_driver() {
    let device = std::env::var("LT_LOOPBACK").expect("LT_LOOPBACK names a loopback driver");
    let audio = lt_platform::audio();
    let mut capture = audio.open_capture(&device).await.expect("capture opens");
    let events = Arc::new(|event: PlaybackEvent| println!("playback: {event:?}"));
    let mut playback = audio
        .open_playback(
            &PlaybackTarget::Endpoint(device),
            PLAY_RATE,
            Box::new(Tone(0)),
            events,
        )
        .await
        .expect("playback opens");

    let start = Instant::now();
    let mut levels = Vec::new();
    while start.elapsed() < Duration::from_secs(5) {
        let event = tokio::time::timeout(Duration::from_secs(5), capture.next()).await;
        match event.expect("the capture gives something").expect("open") {
            CaptureEvent::Chunk(chunk) => levels.push(level(&chunk.pcm)),
            other => println!("capture: {other:?}"),
        }
    }
    println!("levels: {levels:.3?}");
    // Real time: 5 s are 50 chunks, less the start.
    assert!((40..=52).contains(&levels.len()), "{} chunks", levels.len());
    let first = levels.iter().position(|l| *l > LEVEL / 2.0);
    let first = first.expect("the tone is heard");
    assert!(first < 15, "the tone came after {first} chunks");
    // The first chunk with the tone may hold its start.
    for (i, l) in levels.iter().enumerate().skip(first + 1) {
        assert!((l - LEVEL).abs() < 0.03, "level {l:.3} in chunk {i}");
    }

    playback.deactivate();
    let quiet = Instant::now() + Duration::from_secs(1);
    let mut last = f64::MAX;
    while Instant::now() < quiet {
        if let Ok(Some(CaptureEvent::Chunk(chunk))) =
            tokio::time::timeout(Duration::from_millis(300), capture.next()).await
        {
            last = level(&chunk.pcm);
        }
    }
    assert!(last < 0.01, "still {last:.3} after the stop");
}
