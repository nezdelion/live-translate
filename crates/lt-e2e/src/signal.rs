//! Test stimuli: 16-bit mono WAV files of tones, silence and 20 ms slot sequences.

use std::f64::consts::TAU;
use std::fs;
use std::path::Path;

/// Sample rate of generated stimuli and of recordings.
pub const RATE: u32 = 48_000;
/// Peak amplitude of generated tones (full scale = 1.0).
pub const TONE_AMPLITUDE: f64 = 0.3;
/// Length of one slot of a slot sequence.
pub const SLOT_SECS: f64 = 0.02;
/// Frequencies a slot sequence uses, 200 Hz apart for band separation.
pub const SLOT_FREQS: [f64; 8] = [500.0, 700.0, 900.0, 1100.0, 1300.0, 1500.0, 1700.0, 1900.0];
/// Fade in and out of a tone, against clicks that would leak into other bands.
const FADE_SECS: f64 = 0.005;

/// A mono signal at [`RATE`], built by appending parts.
///
/// ```
/// use lt_e2e::Signal;
/// let stimulus = Signal::new().silence(1.0).tone(300.0, 2.0).silence(1.0);
/// assert_eq!(stimulus.secs(), 4.0);
/// ```
#[derive(Clone, Debug, Default)]
pub struct Signal {
    samples: Vec<i16>,
}

impl Signal {
    pub fn new() -> Signal {
        Signal::default()
    }

    /// Appends `secs` of digital silence.
    #[must_use]
    pub fn silence(mut self, secs: f64) -> Signal {
        self.samples.extend(std::iter::repeat_n(0, frames(secs)));
        self
    }

    /// Appends a tone of `hz` at [`TONE_AMPLITUDE`] with 5 ms fades.
    #[must_use]
    pub fn tone(self, hz: f64, secs: f64) -> Signal {
        self.mix(&[(hz, TONE_AMPLITUDE)], secs)
    }

    /// Appends a sum of tones `(hz, amplitude)` with 5 ms fades.
    #[must_use]
    pub fn mix(mut self, tones: &[(f64, f64)], secs: f64) -> Signal {
        let n = frames(secs);
        let fade = frames(FADE_SECS).min(n / 2).max(1);
        self.samples.extend((0..n).map(|i| {
            let t = i as f64 / f64::from(RATE);
            let edge = i.min(n - 1 - i);
            let gain = if edge < fade {
                0.5 - 0.5 * (std::f64::consts::PI * edge as f64 / fade as f64).cos()
            } else {
                1.0
            };
            let value: f64 = tones.iter().map(|(hz, a)| a * (TAU * hz * t).sin()).sum();
            to_i16(value * gain)
        }));
        self
    }

    /// Appends one 20 ms slot per frequency, phase-continuous, without fades.
    #[must_use]
    pub fn slots(mut self, freqs: &[f64]) -> Signal {
        let per_slot = frames(SLOT_SECS);
        let mut phase = 0.0_f64;
        for hz in freqs {
            for _ in 0..per_slot {
                self.samples.push(to_i16(TONE_AMPLITUDE * phase.sin()));
                phase = (phase + TAU * hz / f64::from(RATE)) % TAU;
            }
        }
        self
    }

    pub fn secs(&self) -> f64 {
        self.samples.len() as f64 / f64::from(RATE)
    }

    pub fn samples(&self) -> &[i16] {
        &self.samples
    }

    /// Writes a 16-bit mono WAV file.
    pub fn write_wav(&self, path: &Path) {
        let data = (self.samples.len() * 2) as u32;
        let mut bytes = Vec::with_capacity(44 + data as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
        bytes.extend_from_slice(&1u16.to_le_bytes()); // mono
        bytes.extend_from_slice(&RATE.to_le_bytes());
        bytes.extend_from_slice(&(RATE * 2).to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data.to_le_bytes());
        for s in &self.samples {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        fs::write(path, bytes).expect("write WAV");
    }
}

/// A deterministic sequence of `len` frequencies from [`SLOT_FREQS`] where neighbours
/// differ, so a repeated or skipped 100 ms frame (5 slots) breaks the sequence.
pub fn slot_sequence(len: usize) -> Vec<f64> {
    let mut state: u32 = 0x9e37_79b9;
    let mut previous = usize::MAX;
    (0..len)
        .map(|_| {
            loop {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                let i = state as usize % SLOT_FREQS.len();
                if i != previous {
                    previous = i;
                    return SLOT_FREQS[i];
                }
            }
        })
        .collect()
}

fn frames(secs: f64) -> usize {
    (secs * f64::from(RATE)).round() as usize
}

fn to_i16(value: f64) -> i16 {
    (value.clamp(-1.0, 1.0) * f64::from(i16::MAX)).round() as i16
}
