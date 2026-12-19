//! Audio measurements: loudness per 5 ms, band level per 50 ms (Hann-windowed Goertzel),
//! loud spans, silence, slot-sequence decoding.
//!
//! Levels are amplitudes relative to full scale (a full-scale sine is 1.0).

use std::f64::consts::TAU;
use std::ops::Range;

use crate::signal::{SLOT_FREQS, SLOT_SECS};

/// A band counts as present at this level or above (a generated tone is 0.3).
pub const PRESENT_MIN: f64 = 0.05;
/// A band counts as absent below this level (about -46 dBFS).
pub const ABSENT_MAX: f64 = 0.005;
/// Amplitude-ratio tolerance relative to the 100% reference level.
pub const RATIO_TOLERANCE: f64 = 0.02;
/// Every 5 ms block of silence stays below this RMS.
pub const SILENCE_RMS_MAX: f64 = 0.003;
/// A 5 ms block is loud at this RMS or above.
pub const LOUD_RMS: f64 = 0.05;
/// Window of band measurements.
pub const BAND_WINDOW_SECS: f64 = 0.05;
/// Block of loudness measurements.
pub const BLOCK_SECS: f64 = 0.005;

/// RMS of `pcm` relative to full scale.
pub fn rms(pcm: &[i16]) -> f64 {
    if pcm.is_empty() {
        return 0.0;
    }
    let sum: f64 = pcm.iter().map(|&s| (f64::from(s) / 32768.0).powi(2)).sum();
    (sum / pcm.len() as f64).sqrt()
}

/// RMS per 5 ms block.
pub fn rms_blocks(pcm: &[i16], rate: u32) -> Vec<f64> {
    pcm.chunks(block(rate, BLOCK_SECS)).map(rms).collect()
}

/// Amplitude of the `hz` component of `pcm` (Hann-windowed Goertzel).
pub fn level(pcm: &[i16], rate: u32, hz: f64) -> f64 {
    let n = pcm.len();
    if n < 2 {
        return 0.0;
    }
    let w = TAU * hz / f64::from(rate);
    let coeff = 2.0 * w.cos();
    let (mut s1, mut s2) = (0.0, 0.0);
    for (i, &sample) in pcm.iter().enumerate() {
        let hann = 0.5 - 0.5 * (TAU * i as f64 / (n - 1) as f64).cos();
        let s0 = hann * f64::from(sample) / 32768.0 + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    let power = s1 * s1 + s2 * s2 - coeff * s1 * s2;
    // Hann's coherent gain is 0.5.
    4.0 * power.max(0.0).sqrt() / n as f64
}

/// Level of `hz` per 50 ms window (a shorter last window is left out).
pub fn band_levels(pcm: &[i16], rate: u32, hz: f64) -> Vec<f64> {
    pcm.chunks_exact(block(rate, BAND_WINDOW_SECS))
        .map(|w| level(w, rate, hz))
        .collect()
}

/// Every 50 ms window has each `expected` band at [`PRESENT_MIN`] or above and every
/// `forbidden` band below [`ABSENT_MAX`]. The error names the band, level and time offset.
pub fn check_bands(
    pcm: &[i16],
    rate: u32,
    expected: &[f64],
    forbidden: &[f64],
) -> Result<(), String> {
    if pcm.len() < block(rate, BAND_WINDOW_SECS) {
        return Err(format!("too short for a band check: {} samples", pcm.len()));
    }
    let at = |i: usize| i as f64 * BAND_WINDOW_SECS;
    for &hz in expected {
        if let Some((i, l)) = band_levels(pcm, rate, hz)
            .into_iter()
            .enumerate()
            .find(|&(_, l)| l < PRESENT_MIN)
        {
            return Err(format!("{hz} Hz missing at {:.2} s (level {l:.4})", at(i)));
        }
    }
    for &hz in forbidden {
        if let Some((i, l)) = band_levels(pcm, rate, hz)
            .into_iter()
            .enumerate()
            .find(|&(_, l)| l >= ABSENT_MAX)
        {
            return Err(format!("{hz} Hz present at {:.2} s (level {l:.4})", at(i)));
        }
    }
    Ok(())
}

/// Mean amplitude of `hz` across 50 ms windows of a 100% reference recording. Fails when
/// the reference is shorter than 50 ms or any window is weaker than [`PRESENT_MIN`].
pub fn reference_level(pcm: &[i16], rate: u32, hz: f64) -> Result<f64, String> {
    let levels = band_levels(pcm, rate, hz);
    if levels.is_empty() {
        return Err(format!(
            "missing reference for {hz} Hz: {} samples (< 50 ms)",
            pcm.len()
        ));
    }
    if let Some((i, l)) = levels
        .iter()
        .copied()
        .enumerate()
        .find(|&(_, l)| l < PRESENT_MIN)
    {
        return Err(format!(
            "weak reference for {hz} Hz at {:.2} s (level {l:.4} < {PRESENT_MIN})",
            i as f64 * BAND_WINDOW_SECS
        ));
    }
    Ok(levels.iter().sum::<f64>() / levels.len() as f64)
}

/// Checks that every 50 ms window's amplitude of `hz` matches `expected_ratio` of
/// `reference` within ±[`RATIO_TOLERANCE`], or stays at or below [`ABSENT_MAX`] full scale
/// when `expected_ratio` is 0. Fails on a weak or missing `reference`.
pub fn check_amplitude_ratio(
    pcm: &[i16],
    rate: u32,
    hz: f64,
    reference: f64,
    expected_ratio: f64,
) -> Result<(), String> {
    if !reference.is_finite() || reference < PRESENT_MIN {
        return Err(format!(
            "weak or missing reference for {hz} Hz ({reference:.4} < {PRESENT_MIN})"
        ));
    }
    if !expected_ratio.is_finite() || !(0.0..=1.0).contains(&expected_ratio) {
        return Err(format!("invalid expected ratio {expected_ratio}"));
    }
    let levels = band_levels(pcm, rate, hz);
    if levels.is_empty() {
        return Err(format!(
            "too short for an amplitude-ratio check: {} samples",
            pcm.len()
        ));
    }
    for (i, l) in levels.into_iter().enumerate() {
        let t = i as f64 * BAND_WINDOW_SECS;
        if expected_ratio == 0.0 {
            if l > ABSENT_MAX {
                return Err(format!(
                    "{hz} Hz at {t:.2} s exceeded 0% ceiling: level {l:.4} > {ABSENT_MAX}"
                ));
            }
        } else {
            let ratio = l / reference;
            if (ratio - expected_ratio).abs() > RATIO_TOLERANCE {
                return Err(format!(
                    "{hz} Hz at {t:.2} s had ratio {ratio:.4} (expected {expected_ratio:.4} ± {RATIO_TOLERANCE}, level {l:.4}, ref {reference:.4})"
                ));
            }
        }
    }
    Ok(())
}

/// Every 5 ms block stays below [`SILENCE_RMS_MAX`].
pub fn check_silent(pcm: &[i16], rate: u32) -> Result<(), String> {
    match rms_blocks(pcm, rate)
        .into_iter()
        .enumerate()
        .find(|&(_, r)| r >= SILENCE_RMS_MAX)
    {
        Some((i, r)) => Err(format!(
            "sound at {:.3} s (RMS {r:.4})",
            i as f64 * BLOCK_SECS
        )),
        None => Ok(()),
    }
}

/// Sample ranges of loud sound: runs of 5 ms blocks at [`LOUD_RMS`] or above, joined over
/// quiet gaps shorter than `min_gap_secs`.
pub fn loud_spans(pcm: &[i16], rate: u32, min_gap_secs: f64) -> Vec<Range<usize>> {
    let size = block(rate, BLOCK_SECS);
    let max_gap = (min_gap_secs / BLOCK_SECS).ceil() as usize;
    let mut spans: Vec<Range<usize>> = Vec::new();
    for (i, r) in rms_blocks(pcm, rate).into_iter().enumerate() {
        if r < LOUD_RMS {
            continue;
        }
        let start = i * size;
        let end = (start + size).min(pcm.len());
        match spans.last_mut() {
            Some(last) if start - last.end < max_gap * size => last.end = end,
            _ => spans.push(start..end),
        }
    }
    spans
}

/// Decodes 20 ms slots ([`crate::Signal::slots`]) as indices into [`SLOT_FREQS`]. The slot
/// grid is the offset (in 1/20 slot steps) where the slots decode most clearly; partial
/// slots at both ends (short by a step or more) and quiet or ambiguous slots are `None`.
pub fn decode_slots(pcm: &[i16], rate: u32) -> Vec<Option<usize>> {
    let len = block(rate, SLOT_SECS);
    // The best slot and how clearly it stands out (its share of all levels).
    let decode = |slot: &[i16]| -> (Option<usize>, f64) {
        let levels: Vec<f64> = SLOT_FREQS.iter().map(|&hz| level(slot, rate, hz)).collect();
        let (best, &top) = levels
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .expect("frequencies");
        let rest = levels.iter().sum::<f64>() - top;
        let clear = top >= PRESENT_MIN && top >= 4.0 * rest;
        (clear.then_some(best), top / (top + rest).max(f64::EPSILON))
    };
    let clarity = |offset: usize| -> f64 {
        pcm[offset.min(pcm.len())..]
            .chunks_exact(len)
            .map(|s| decode(s).1)
            .sum()
    };
    let step = (len / 20).max(1);
    let phase = (0..len)
        .step_by(step)
        .max_by(|&a, &b| clarity(a).total_cmp(&clarity(b)))
        .unwrap_or(0);
    // A piece shorter than a slot by less than one phase step counts as a full slot.
    let full = |piece: &[i16]| {
        if piece.len() + step > len {
            decode(piece).0
        } else {
            None
        }
    };
    let (head, body) = pcm.split_at(phase.min(pcm.len()));
    let mut slots = Vec::new();
    if !head.is_empty() {
        slots.push(full(head));
    }
    slots.extend(body.chunks(len).map(full));
    slots
}

/// Checks that `parts` (decoded slots of consecutive sessions) hold every `played` slot in
/// order, except at most one partial slot at each boundary between parts: one that ends
/// the earlier part and starts the later one as an unreadable (`None`) slot.
pub fn match_slots(played: &[f64], parts: &[Vec<Option<usize>>]) -> Result<(), String> {
    let played: Vec<usize> = played
        .iter()
        .map(|hz| {
            SLOT_FREQS
                .iter()
                .position(|f| (f - hz).abs() < 0.5)
                .expect("slot frequency")
        })
        .collect();
    // Next played slot expected, and whether the previous part ended with a partial slot.
    let (mut next, mut partial) = (0, false);
    for (n, part) in parts.iter().enumerate() {
        let first = part.iter().position(Option::is_some);
        let last = part.iter().rposition(Option::is_some);
        let (Some(first), Some(last)) = (first, last) else {
            return Err(format!("part {n} has no readable slots"));
        };
        let slots: Vec<usize> = part[first..=last]
            .iter()
            .map(|s| s.ok_or_else(|| format!("part {n} has an unreadable slot")))
            .collect::<Result<_, _>>()?;
        if n > 0 && partial && first > 0 && played.get(next..next + slots.len()) != Some(&slots) {
            next += 1;
        }
        if played.get(next..next + slots.len()) != Some(&slots[..]) {
            return Err(format!(
                "part {n} does not continue the played sequence at slot {next} (lost or repeated audio)"
            ));
        }
        next += slots.len();
        partial = last + 1 < part.len();
    }
    if next < played.len() {
        return Err(format!(
            "the parts end at slot {next} of {} (lost tail)",
            played.len()
        ));
    }
    Ok(())
}

fn block(rate: u32, secs: f64) -> usize {
    (f64::from(rate) * secs).round() as usize
}

/// Seconds of `samples` at `rate`.
pub fn secs(samples: usize, rate: u32) -> f64 {
    samples as f64 / f64::from(rate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::signal::{RATE, Signal, slot_sequence};

    #[test]
    fn pure_tone() {
        let s = Signal::new().tone(880.0, 1.0);
        let steady = &s.samples()[2400..45600];
        assert!((level(steady, RATE, 880.0) - 0.3).abs() < 0.01);
        check_bands(steady, RATE, &[880.0], &[440.0, 660.0, 300.0]).unwrap();
        assert!(
            check_bands(steady, RATE, &[440.0], &[])
                .unwrap_err()
                .contains("440 Hz missing")
        );
    }

    #[test]
    fn quieter_forbidden_tone_under_a_louder_one_is_caught() {
        let s = Signal::new().mix(&[(880.0, 0.3), (440.0, 0.01)], 1.0);
        let error = check_bands(&s.samples()[2400..45600], RATE, &[880.0], &[440.0]).unwrap_err();
        assert!(error.starts_with("440 Hz present"), "{error}");
    }

    #[test]
    fn noise_is_neither_tone_nor_silence() {
        let mut state: u32 = 1;
        let noise: Vec<i16> = (0..RATE)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                ((state >> 16) as i16) / 4
            })
            .collect();
        assert!(check_bands(&noise, RATE, &[440.0], &[]).is_err());
        assert!(check_silent(&noise, RATE).is_err());
    }

    #[test]
    fn silence_and_gaps() {
        let s = Signal::new()
            .silence(0.5)
            .tone(440.0, 1.0)
            .silence(0.3)
            .tone(440.0, 0.5)
            .silence(0.5);
        check_silent(&s.samples()[..24000], RATE).unwrap();
        assert!(check_silent(&s.samples()[..30000], RATE).is_err());
        let spans: Vec<(f64, f64)> = loud_spans(s.samples(), RATE, 0.05)
            .into_iter()
            .map(|r| (secs(r.start, RATE), secs(r.end, RATE)))
            .collect();
        assert_eq!(spans.len(), 2, "{spans:?}");
        assert!((spans[0].0 - 0.5).abs() < 0.01 && (spans[0].1 - 1.5).abs() < 0.01);
        assert!((spans[1].0 - 1.8).abs() < 0.01 && (spans[1].1 - 2.3).abs() < 0.01);
        assert_eq!(loud_spans(s.samples(), RATE, 0.5).len(), 1);
    }

    /// 200 played slots and the same audio at a session's input rate (16 kHz, 320 samples
    /// per slot).
    fn played_and_input() -> (Vec<f64>, Vec<i16>) {
        let played = slot_sequence(200);
        let pcm = Signal::new().slots(&played);
        let input = pcm.samples().iter().step_by(3).copied().collect();
        (played, input)
    }

    fn decoded(input: &[i16], cuts: &[std::ops::Range<usize>]) -> Vec<Vec<Option<usize>>> {
        cuts.iter()
            .map(|r| decode_slots(&input[r.clone()], 16_000))
            .collect()
    }

    const SLOT: usize = 320;

    #[test]
    fn a_lossless_split_matches_on_and_off_the_slot_grid() {
        let (played, input) = played_and_input();
        for cut in [50 * SLOT, 16_001, 16_005, 16_123] {
            let parts = decoded(&input, &[0..cut, cut..input.len()]);
            match_slots(&played, &parts).unwrap_or_else(|e| panic!("cut at {cut}: {e}"));
        }
    }

    #[test]
    fn lost_or_repeated_audio_at_the_seam_fails() {
        let (played, input) = played_and_input();
        let cut = 16_123;
        let n = input.len();
        for (what, parts) in [
            (
                "a whole slot lost",
                decoded(&input, &[0..50 * SLOT, 51 * SLOT..n]),
            ),
            (
                "a 100 ms frame lost",
                decoded(&input, &[0..cut, cut + 1600..n]),
            ),
            (
                "a 100 ms frame repeated",
                decoded(&input, &[0..cut, cut - 1600..n]),
            ),
        ] {
            let error = match_slots(&played, &parts).expect_err(what);
            assert!(error.contains("does not continue"), "{what}: {error}");
        }
    }

    #[test]
    fn lost_start_end_or_nothing_readable_fails() {
        let (played, input) = played_and_input();
        let n = input.len();
        for (what, parts) in [
            ("start lost", vec![decode_slots(&input[SLOT..], 16_000)]),
            ("end lost", vec![decode_slots(&input[..n - SLOT], 16_000)]),
            ("nothing readable", vec![vec![None; 3], vec![None, None]]),
        ] {
            assert!(match_slots(&played, &parts).is_err(), "{what}");
        }
    }

    #[test]
    fn amplitude_ratio_checks_levels_and_rejects_bad_reference() {
        let full = Signal::new().mix(&[(440.0, 0.3)], 0.5);
        let steady = &full.samples()[2400..21600];
        let ref_amp = reference_level(steady, RATE, 440.0).unwrap();
        assert!((ref_amp - 0.3).abs() < 0.01);

        for ratio in [1.0, 0.30, 0.15, 0.0] {
            let scaled = Signal::new().mix(&[(440.0, 0.3 * ratio)], 0.5);
            check_amplitude_ratio(&scaled.samples()[2400..21600], RATE, 440.0, ref_amp, ratio)
                .unwrap_or_else(|e| panic!("ratio {ratio}: {e}"));
        }

        let off = Signal::new().mix(&[(440.0, 0.3 * 0.20)], 0.5);
        assert!(
            check_amplitude_ratio(&off.samples()[2400..21600], RATE, 440.0, ref_amp, 0.15).is_err()
        );

        let leaked = Signal::new().mix(&[(440.0, 0.01)], 0.5);
        assert!(
            check_amplitude_ratio(&leaked.samples()[2400..21600], RATE, 440.0, ref_amp, 0.0)
                .is_err()
        );

        let weak = Signal::new().mix(&[(440.0, 0.01)], 0.5);
        assert!(reference_level(&weak.samples()[2400..21600], RATE, 440.0).is_err());
        assert!(reference_level(&[], RATE, 440.0).is_err());
        assert!(check_amplitude_ratio(steady, RATE, 440.0, 0.01, 0.0).is_err());
        assert!(check_amplitude_ratio(steady, RATE, 440.0, 0.0, 1.0).is_err());
    }
}
