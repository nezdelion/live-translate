//! Silence of an output that plays nothing: loopback then delivers no packets, while the
//! engine counts time by sound.

use std::time::{Duration, Instant};

use lt_core::audio::INPUT_RATE;

/// A shorter pause between packets is jitter of the wakeups, not silence.
const JITTER: Duration = Duration::from_millis(50);
/// More at once means that the system slept, and that time is not worth hearing.
const LONGEST: usize = INPUT_RATE as usize / 2;

/// Tracks up to when captured audio was delivered.
pub struct Silence {
    until: Instant,
}

impl Silence {
    pub fn new(now: Instant) -> Self {
        Self { until: now }
    }

    /// All packets up to `now` were delivered.
    pub fn audio(&mut self, now: Instant) {
        self.until = now;
    }

    /// Samples of silence missing before `now`; they count as delivered.
    pub fn missing(&mut self, now: Instant) -> usize {
        let gap = now.saturating_duration_since(self.until);
        if gap < JITTER {
            return 0;
        }
        let samples = (gap.as_micros() * u128::from(INPUT_RATE) / 1_000_000) as usize;
        self.until += Duration::from_secs_f64(samples as f64 / f64::from(INPUT_RATE));
        samples.min(LONGEST)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WAKE: Duration = Duration::from_millis(20);

    #[test]
    fn an_idle_output_gives_silence_in_real_time() {
        let start = Instant::now();
        let mut silence = Silence::new(start);
        let samples: usize = (1..=500).map(|i| silence.missing(start + WAKE * i)).sum();
        // 10 s, less at most the jitter that is still open.
        assert!((159_200..=160_000).contains(&samples), "{samples}");
    }

    #[test]
    fn packets_with_jitter_get_no_silence_between() {
        let start = Instant::now();
        let mut silence = Silence::new(start);
        for ms in [10, 20, 65, 70, 110] {
            let now = start + Duration::from_millis(ms);
            silence.audio(now);
            assert_eq!(silence.missing(now), 0);
        }
        assert_eq!(silence.missing(start + Duration::from_millis(159)), 0);
    }

    #[test]
    fn sound_after_a_pause_is_not_preceded_by_the_same_silence_twice() {
        let start = Instant::now();
        let mut silence = Silence::new(start);
        let resumed = start + Duration::from_millis(250);
        assert_eq!(silence.missing(resumed), 4000);
        silence.audio(resumed);
        assert_eq!(silence.missing(resumed + WAKE), 0);
        assert_eq!(silence.missing(resumed + Duration::from_millis(100)), 1600);
    }

    #[test]
    fn hours_of_sleep_are_not_filled() {
        let start = Instant::now();
        let mut silence = Silence::new(start);
        let awake = start + Duration::from_hours(8);
        assert_eq!(silence.missing(awake), LONGEST);
        assert_eq!(silence.missing(awake), 0);
    }
}
