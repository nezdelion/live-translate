//! Conversion between the float format of a device and the 16-bit mono of the engine, for
//! systems that do not convert by themselves. Runs in real-time callbacks: only `new` allocates.
//!
//! Buffers of a callback come as `(channels, interleaved samples)`, one per stream of the
//! device. Only the first two channels carry sound, the others are ignored or silent.

use std::f64::consts::{PI, TAU};

use lt_core::audio::INPUT_RATE;
use lt_core::ports::BlockSource;

/// Filter length in samples of the lower of the two rates.
const TAPS: usize = 48;
/// Middle of the filter's slope as a part of the lower rate.
const CUTOFF: f64 = 0.46;
/// Samples taken from a playback source at once.
const BLOCK: usize = 64;

/// Streaming windowed-sinc resampler with a filter per output phase.
struct Resampler {
    /// Input and output rate without their common divisor.
    down: usize,
    up: usize,
    taps: usize,
    /// `up` filters of `taps` coefficients.
    filters: Vec<f32>,
    /// The last `taps` samples, stored twice so that they are always contiguous.
    history: Vec<f32>,
    newest: usize,
    /// Position of the next output after the newest input, in 1/`up` of an input sample.
    pos: usize,
}

impl Resampler {
    fn new(from: u32, to: u32) -> Self {
        let divisor = gcd(from, to);
        let (down, up) = ((from / divisor) as usize, (to / divisor) as usize);
        // Even, so that the middle of the filter is a sample.
        let taps = (TAPS * down.max(up)).div_ceil(2 * up) * 2;
        let cutoff = CUTOFF * f64::from(from.min(to)) / f64::from(from);
        let mut filters = Vec::with_capacity(up * taps);
        for phase in 0..up {
            let filter: Vec<f64> = (0..taps)
                .map(|k| {
                    let at = (k + 1) as f64 - (taps / 2) as f64 - phase as f64 / up as f64;
                    sinc(2.0 * cutoff * at) * blackman(at / taps as f64)
                })
                .collect();
            let sum: f64 = filter.iter().sum();
            filters.extend(filter.iter().map(|c| (c / sum) as f32));
        }
        Self {
            down,
            up,
            taps,
            filters,
            history: vec![0.0; 2 * taps],
            newest: 0,
            pos: up,
        }
    }

    fn feed(&mut self, sample: f32) {
        self.newest = (self.newest + 1) % self.taps;
        self.history[self.newest] = sample;
        self.history[self.newest + self.taps] = sample;
        self.pos -= self.up;
    }

    /// The next output sample; `None` when it needs more input. Drain before each `feed`.
    fn take(&mut self) -> Option<f32> {
        if self.pos >= self.up {
            return None;
        }
        let filter = &self.filters[self.pos * self.taps..][..self.taps];
        let samples = &self.history[self.newest + 1..][..self.taps];
        self.pos += self.down;
        Some(filter.iter().zip(samples).map(|(c, s)| c * s).sum())
    }
}

fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 { a } else { gcd(b, a % b) }
}

fn sinc(x: f64) -> f64 {
    if x == 0.0 {
        1.0
    } else {
        (PI * x).sin() / (PI * x)
    }
}

/// Window over -0.5..=0.5.
fn blackman(x: f64) -> f64 {
    0.42 + 0.5 * (TAU * x).cos() + 0.08 * (2.0 * TAU * x).cos()
}

/// Device input to 16 kHz mono.
pub struct CaptureConverter(Resampler);

impl CaptureConverter {
    pub fn new(rate: u32) -> Self {
        Self(Resampler::new(rate, INPUT_RATE))
    }

    pub fn convert<'a>(
        &mut self,
        mut buffers: impl Iterator<Item = (usize, &'a [f32])>,
        mut out: impl FnMut(i16),
    ) {
        let Some((channels, first)) = buffers.next() else {
            return;
        };
        let mut push = |sample| {
            self.0.feed(sample);
            while let Some(sample) = self.0.take() {
                out((sample * 32768.0).round() as i16);
            }
        };
        if channels > 1 {
            for frame in first.chunks_exact(channels) {
                push(f32::midpoint(frame[0], frame[1]));
            }
        } else if let Some((channels, second)) = buffers.next() {
            for (left, right) in first.iter().zip(second.iter().step_by(channels)) {
                push(f32::midpoint(*left, *right));
            }
        } else {
            first.iter().copied().for_each(push);
        }
    }
}

/// Mono of a `BlockSource` to device output.
pub struct PlaybackConverter {
    resampler: Resampler,
    block: [i16; BLOCK],
    used: usize,
}

impl PlaybackConverter {
    pub fn new(source_rate: u32, rate: u32) -> Self {
        Self {
            resampler: Resampler::new(source_rate, rate),
            block: [0; BLOCK],
            used: BLOCK,
        }
    }

    fn next(&mut self, source: &mut dyn BlockSource) -> f32 {
        loop {
            if let Some(sample) = self.resampler.take() {
                return sample;
            }
            if self.used == BLOCK {
                source.fill(&mut self.block);
                self.used = 0;
            }
            self.resampler
                .feed(f32::from(self.block[self.used]) / 32768.0);
            self.used += 1;
        }
    }

    pub fn convert<'a>(
        &mut self,
        source: &mut dyn BlockSource,
        mut buffers: impl Iterator<Item = (usize, &'a mut [f32])>,
    ) {
        let Some((channels, first)) = buffers.next() else {
            return;
        };
        for frame in first.chunks_exact_mut(channels) {
            frame.fill(0.0);
            frame[..channels.min(2)].fill(self.next(source));
        }
        if channels == 1
            && let Some((channels, second)) = buffers.next()
        {
            for (frame, sample) in second.chunks_exact_mut(channels).zip(first.iter()) {
                frame.fill(0.0);
                frame[0] = *sample;
            }
        }
        for (_, rest) in buffers {
            rest.fill(0.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATES: [u32; 3] = [44_100, 48_000, 96_000];
    /// Callback sizes that share no pattern with the filters.
    const CALLBACKS: [usize; 4] = [512, 1, 441, 128];

    fn tone(freq: f64, rate: u32, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|i| (0.5 * (TAU * freq * i as f64 / f64::from(rate)).sin()) as f32)
            .collect()
    }

    /// `sound` in the first two channels and full-scale noise in the others.
    fn interleaved(sound: &[f32], channels: usize) -> Vec<f32> {
        sound
            .iter()
            .enumerate()
            .flat_map(|(i, &s)| {
                let noise = if i % 2 == 0 { 1.0 } else { -1.0 };
                (0..channels).map(move |c| if c < 2 { s } else { noise })
            })
            .collect()
    }

    fn capture(rate: u32, sound: &[f32], channels: usize) -> Vec<i16> {
        let mut converter = CaptureConverter::new(rate);
        let mut out = Vec::new();
        let data = interleaved(sound, channels);
        let mut rest = data.as_slice();
        for size in CALLBACKS.iter().cycle() {
            let (now, later) = rest.split_at((size * channels).min(rest.len()));
            converter.convert([(channels, now)].into_iter(), |s| out.push(s));
            rest = later;
            if rest.is_empty() {
                return out;
            }
        }
        unreachable!()
    }

    /// Amplitude of `freq` in `signal` without the filter's start, and of all the rest.
    fn measure(signal: &[f32], freq: f64, rate: u32) -> (f64, f64) {
        let signal = &signal[rate as usize / 50..];
        let step = TAU * freq / f64::from(rate);
        let n = signal.len() as f64;
        let (mut sin, mut cos) = (0.0, 0.0);
        for (i, &s) in signal.iter().enumerate() {
            sin += f64::from(s) * (step * i as f64).sin() * 2.0 / n;
            cos += f64::from(s) * (step * i as f64).cos() * 2.0 / n;
        }
        let rest = signal
            .iter()
            .enumerate()
            .map(|(i, &s)| {
                let at = step * i as f64;
                (f64::from(s) - sin * at.sin() - cos * at.cos()).abs()
            })
            .fold(0.0, f64::max);
        (sin.hypot(cos), rest)
    }

    fn float(pcm: &[i16]) -> Vec<f32> {
        pcm.iter().map(|&s| f32::from(s) / 32768.0).collect()
    }

    /// 24 kHz tone; counts the samples taken from it.
    struct Tone(usize);

    impl BlockSource for Tone {
        fn fill(&mut self, out: &mut [i16]) {
            for sample in out {
                let at = TAU * 1000.0 * self.0 as f64 / 24_000.0;
                *sample = (at.sin() * 16_384.0) as i16;
                self.0 += 1;
            }
        }
    }

    #[test]
    fn capture_keeps_duration_and_level_without_clicks() {
        for rate in RATES {
            for channels in [1, 2, 16] {
                let out = capture(rate, &tone(1000.0, rate, rate as usize), channels);
                assert!(out.len().abs_diff(16_000) <= 1, "{rate}: {}", out.len());
                let (level, rest) = measure(&float(&out), 1000.0, INPUT_RATE);
                assert!((level - 0.5).abs() < 0.005, "{rate}/{channels}: {level}");
                assert!(rest < 0.001, "{rate}/{channels}: {rest}");
            }
        }
    }

    #[test]
    fn capture_reads_a_buffer_per_channel() {
        let left = tone(1000.0, 48_000, 4800);
        let silent = vec![0.0; 4800];
        let mut out = Vec::new();
        CaptureConverter::new(48_000).convert(
            [(1, left.as_slice()), (1, &silent), (1, &left)].into_iter(),
            |s| out.push(s),
        );
        let (level, _) = measure(&float(&out), 1000.0, INPUT_RATE);
        assert!((level - 0.25).abs() < 0.005, "{level}");
    }

    #[test]
    fn capture_removes_what_16_khz_cannot_hold() {
        for rate in RATES {
            let out = capture(rate, &tone(10_000.0, rate, rate as usize), 2);
            let peak = out[400..].iter().map(|s| s.abs()).max().unwrap();
            assert!(peak < 33, "{rate}: {peak}");
        }
    }

    #[test]
    fn capture_clips_instead_of_wrapping() {
        let out = capture(48_000, &vec![1.5; 4800], 1);
        assert_eq!(out.last(), Some(&i16::MAX));
    }

    #[test]
    fn playback_keeps_duration_and_level_without_clicks() {
        for rate in RATES {
            for channels in [1, 2, 16] {
                let mut converter = PlaybackConverter::new(24_000, rate);
                let mut source = Tone(0);
                let mut out = Vec::new();
                for &size in CALLBACKS.iter().cycle().take(200) {
                    let mut buffer = vec![1.0; size * channels];
                    converter.convert(&mut source, [(channels, buffer.as_mut_slice())].into_iter());
                    out.extend(buffer);
                }
                let frames = out.len() / channels;
                let taken = frames * 24_000 / rate as usize;
                assert!(source.0.abs_diff(taken) <= BLOCK, "{rate}: {}", source.0);
                for channel in 0..channels {
                    let sound: Vec<f32> = out
                        .iter()
                        .skip(channel)
                        .step_by(channels)
                        .copied()
                        .collect();
                    if channel < 2 {
                        let (level, rest) = measure(&sound, 1000.0, rate);
                        assert!((level - 0.5).abs() < 0.005, "{rate}/{channels}: {level}");
                        assert!(rest < 0.001, "{rate}/{channels}: {rest}");
                    } else {
                        assert!(sound.iter().all(|&s| s == 0.0));
                    }
                }
            }
        }
    }

    #[test]
    fn playback_fills_a_buffer_per_channel() {
        let mut buffers = vec![vec![1.0; 480]; 3];
        PlaybackConverter::new(24_000, 48_000).convert(
            &mut Tone(0),
            buffers.iter_mut().map(|b| (1, b.as_mut_slice())),
        );
        assert!(buffers[0].iter().any(|&s| s > 0.4));
        assert_eq!(buffers[0], buffers[1]);
        assert!(buffers[2].iter().all(|&s| s == 0.0));
    }
}
