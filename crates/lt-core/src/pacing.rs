//! Playback speed policy: base speed plus catch-up on backlog.

/// Backlog above which playback speeds up.
const CATCH_UP_AFTER: f64 = 1.0;
/// Absolute speed limit.
const MAX_SPEED: f64 = 3.0;

/// Playback speed for `backlog` seconds of pending audio, measured at `base` speed.
pub fn playback_speed(base: f64, backlog: f64) -> f64 {
    if backlog <= CATCH_UP_AFTER {
        return base;
    }
    let speed = base * (1.0 + 0.5 * (backlog - CATCH_UP_AFTER));
    speed.min((2.0 * base).min(MAX_SPEED))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_by_base_and_backlog() {
        let cases = [
            // (base, backlog, speed)
            (1.0, 0.5, 1.0),
            (1.0, 1.0, 1.0),
            (1.0, 2.0, 1.5),
            (1.0, 3.0, 2.0),
            (1.0, 10.0, 2.0),
            (1.5, 0.2, 1.5),
            (1.5, 2.0, 2.25),
            (1.5, 10.0, 3.0),
            (2.0, 10.0, 3.0),
            (3.0, 10.0, 3.0),
            (0.5, 10.0, 1.0),
        ];
        for (base, backlog, expected) in cases {
            let speed = playback_speed(base, backlog);
            assert!(
                (speed - expected).abs() < 1e-9,
                "base {base} backlog {backlog}: {speed}"
            );
        }
    }
}
