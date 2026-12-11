//! Audio contract shared by capture, providers and playback.

use std::time::{Duration, Instant};

/// Capture and provider input rate: 16 kHz signed 16-bit little-endian mono.
pub const INPUT_RATE: u32 = 16_000;
/// Provider output and playback rate: 24 kHz signed 16-bit little-endian mono.
pub const OUTPUT_RATE: u32 = 24_000;
/// Duration of one capture chunk.
pub const CHUNK_DURATION: Duration = Duration::from_millis(100);
/// Samples in one capture chunk.
pub const CHUNK_SAMPLES: usize = (INPUT_RATE / 10) as usize;
/// Captured audio kept waiting for a consumer, at capture and before a session takes it.
pub const INPUT_BACKLOG: Duration = Duration::from_secs(5);
/// Chunks in [`INPUT_BACKLOG`].
pub const INPUT_BACKLOG_CHUNKS: usize =
    (INPUT_BACKLOG.as_millis() / CHUNK_DURATION.as_millis()) as usize;
/// Unplayed translated audio kept per direction, as received; playback at another speed
/// takes a different time.
pub const OUTPUT_BACKLOG: Duration = Duration::from_secs(30);
/// Samples in [`OUTPUT_BACKLOG`].
pub const OUTPUT_BACKLOG_SAMPLES: usize = OUTPUT_BACKLOG.as_secs() as usize * OUTPUT_RATE as usize;

/// One captured chunk of input audio stamped with its capture time.
#[derive(Debug, Clone, PartialEq)]
pub struct Chunk {
    pub captured_at: Instant,
    pub pcm: Vec<i16>,
}

/// RMS level of `pcm` in dBFS; negative infinity for digital silence or no samples.
pub fn level_dbfs(pcm: &[i16]) -> f64 {
    if pcm.is_empty() {
        return f64::NEG_INFINITY;
    }
    let sum: f64 = pcm.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
    let rms = (sum / pcm.len() as f64).sqrt() / 32768.0;
    20.0 * rms.log10()
}

/// Seconds of audio in `samples` samples at `rate`.
pub fn seconds(samples: usize, rate: u32) -> f64 {
    samples as f64 / f64::from(rate)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_of_known_signals() {
        let full_square = [i16::MAX, i16::MIN].repeat(800);
        let half_square = [16384, -16384].repeat(800);
        for (pcm, expected) in [(&full_square, 0.0), (&half_square, -6.02)] {
            assert!(
                (level_dbfs(pcm) - expected).abs() < 0.01,
                "{}",
                level_dbfs(pcm)
            );
        }
        assert_eq!(level_dbfs(&[0; 1600]), f64::NEG_INFINITY);
        assert_eq!(level_dbfs(&[]), f64::NEG_INFINITY);
    }
}
