//! Recordings of `lt-e2e-probe record`: PCM plus PipeWire's timing of every buffer, so audio
//! can be cut by time on the shared timeline and missing buffers are reported as "no
//! recording", never read as silence.
//!
//! Buffer times come from the graph: a run of contiguous buffers starts at the graph time of
//! its first buffer, and every later sample is placed by its frame count from there. A new
//! run (a gap) starts where the graph position does not advance by the previous buffer's
//! frames or the graph time jumps by more than one buffer.

use std::fs;
use std::ops::Range;
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;

use crate::analysis;
use crate::signal::RATE;

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "lowercase")]
enum Entry {
    Buffer {
        t: u64,
        frames: usize,
        #[serde(default)]
        graph_t: Option<u64>,
        #[serde(default)]
        pos: Option<u64>,
    },
    Linked {
        t: u64,
        #[serde(default)]
        peer: Option<String>,
    },
}

/// Samples `start..start + len` recorded without a gap from time `t` on.
#[derive(Clone, Copy, Debug)]
struct Run {
    t: Duration,
    start: usize,
    len: usize,
}

impl Run {
    fn time_of(self, index: usize) -> Duration {
        self.t + secs(index - self.start)
    }

    fn end(self) -> Duration {
        self.time_of(self.start + self.len)
    }
}

fn secs(samples: usize) -> Duration {
    Duration::from_secs_f64(analysis::secs(samples, RATE))
}

/// What the index says about one buffer, for diagnostics.
#[derive(Clone, Copy, Debug)]
struct Buf {
    /// When the probe received it (`CLOCK_MONOTONIC`).
    t: Duration,
    /// The graph time of its end (`stream.time`).
    graph_t: Option<Duration>,
    pos: Option<u64>,
    frames: usize,
}

impl Buf {
    fn describe(&self) -> String {
        format!(
            "{{ received {:?}, stream.time {:?}, pos {:?}, {} frames }}",
            self.t, self.graph_t, self.pos, self.frames
        )
    }
}

/// Where a run starts: the buffer before the gap (none at the very start) and the first
/// buffer after it.
#[derive(Clone, Copy, Debug)]
struct Break {
    before: Option<Buf>,
    after: Buf,
}

/// A recording read from disk (mono, [`RATE`]).
#[derive(Clone, Debug, Default)]
pub struct Recording {
    pcm: Vec<i16>,
    runs: Vec<Run>,
    breaks: Vec<Break>,
    /// When the recorder's stream was linked, and the peer's `node.name`.
    pub(crate) linked: Vec<(Duration, Option<String>)>,
}

impl Recording {
    /// The index only (buffers, links), without PCM.
    pub(crate) fn index(dir: &Path) -> Recording {
        Recording::parse(&fs::read_to_string(dir.join("index.jsonl")).unwrap_or_default())
    }

    fn parse(index: &str) -> Recording {
        let mut rec = Recording::default();
        // Graph time and position at the end of the previous buffer.
        let mut prev: Option<(Duration, u64)> = None;
        let mut last: Option<Buf> = None;
        let mut start = 0;
        for entry in index
            .lines()
            .filter_map(|l| serde_json::from_str::<Entry>(l).ok())
        {
            match entry {
                Entry::Buffer {
                    t,
                    frames,
                    graph_t,
                    pos,
                } => {
                    let len = secs(frames);
                    let end = Duration::from_nanos(graph_t.unwrap_or(t));
                    let begin = end.saturating_sub(len);
                    let contiguous = match (prev, pos) {
                        (Some((prev_end, prev_pos)), Some(pos)) => {
                            pos == prev_pos && begin.abs_diff(prev_end) <= len
                        }
                        _ => false,
                    };
                    let buf = Buf {
                        t: Duration::from_nanos(t),
                        graph_t: graph_t.map(Duration::from_nanos),
                        pos,
                        frames,
                    };
                    match rec.runs.last_mut() {
                        Some(run) if contiguous => run.len += frames,
                        _ => {
                            rec.breaks.push(Break {
                                before: last,
                                after: buf,
                            });
                            rec.runs.push(Run {
                                t: begin,
                                start,
                                len: frames,
                            });
                        }
                    }
                    last = Some(buf);
                    prev = pos
                        .filter(|_| graph_t.is_some())
                        .map(|pos| (end, pos + frames as u64));
                    start += frames;
                }
                Entry::Linked { t, peer } => rec.linked.push((Duration::from_nanos(t), peer)),
            }
        }
        rec
    }

    /// Index and PCM.
    pub(crate) fn load(dir: &Path) -> Recording {
        let mut rec = Recording::index(dir);
        let samples = rec.runs.last().map_or(0, |r| r.start + r.len);
        // PCM is written before its index line, so the file holds at least `samples`.
        rec.pcm = fs::read(dir.join("pcm"))
            .unwrap_or_default()
            .as_chunks::<2>()
            .0
            .iter()
            .take(samples)
            .map(|b| i16::from_le_bytes(*b))
            .collect();
        rec
    }

    /// Whether the recording reaches `t`.
    pub(crate) fn reaches(&self, t: Duration) -> bool {
        self.runs.last().is_some_and(|r| r.end() >= t)
    }

    /// Time of sample `index`.
    pub fn time_of(&self, index: usize) -> Option<Duration> {
        let run = self
            .runs
            .iter()
            .find(|r| (r.start..r.start + r.len).contains(&index))?;
        Some(run.time_of(index))
    }

    /// The samples recorded between `from` and `to`; an error when any part of that time
    /// has no recording (no buffers, or a gap between buffers).
    pub fn span(&self, from: Duration, to: Duration) -> Result<&[i16], String> {
        let run = self
            .runs
            .iter()
            .find(|r| r.t <= from && to <= r.end())
            .ok_or_else(|| {
                format!(
                    "no recording between {from:?} and {to:?}{}",
                    self.diagnosis(from, to)
                )
            })?;
        let index = |t: Duration| {
            run.start + (t.saturating_sub(run.t).as_secs_f64() * f64::from(RATE)).round() as usize
        };
        let end = index(to).min(run.start + run.len);
        Ok(&self.pcm[index(from).min(end)..end])
    }

    /// Where the recording breaks near `from..to`: the runs, the breaks within a second of
    /// the window (the last buffer before each gap and the first after it, with the probe's
    /// receive time, the graph time and position) and when the probe's stream was linked.
    fn diagnosis(&self, from: Duration, to: Duration) -> String {
        let near =
            |t: Duration| t + Duration::from_secs(1) >= from && t <= to + Duration::from_secs(1);
        let runs: Vec<_> = self
            .runs
            .iter()
            .map(|r| format!("{:?}..{:?}", r.t, r.end()))
            .collect();
        let breaks: Vec<_> = self
            .breaks
            .iter()
            .filter(|b| b.after.graph_t.is_some_and(near))
            .map(|b| {
                let before = b.before.map_or_else(|| "none".to_owned(), |b| b.describe());
                format!("before {before}, after {}", b.after.describe())
            })
            .collect();
        format!(
            "\nruns: {runs:?}\nbreaks near the window: {breaks:#?}\nlinked at: {:?}",
            self.linked
        )
    }

    /// [`analysis::check_bands`] over a time span that must be fully recorded.
    pub fn check_bands(
        &self,
        from: Duration,
        to: Duration,
        expected: &[f64],
        forbidden: &[f64],
    ) -> Result<(), String> {
        analysis::check_bands(self.span(from, to)?, RATE, expected, forbidden)
    }

    /// [`analysis::check_silent`] over a time span that must be fully recorded.
    pub fn check_silent(&self, from: Duration, to: Duration) -> Result<(), String> {
        analysis::check_silent(self.span(from, to)?, RATE)
    }

    /// [`analysis::reference_level`] over a time span that must be fully recorded.
    pub fn reference_level(&self, from: Duration, to: Duration, hz: f64) -> Result<f64, String> {
        analysis::reference_level(self.span(from, to)?, RATE, hz)
    }

    /// [`analysis::check_amplitude_ratio`] over a time span that must be fully recorded.
    pub fn check_ratio(
        &self,
        from: Duration,
        to: Duration,
        hz: f64,
        reference: f64,
        expected_ratio: f64,
    ) -> Result<(), String> {
        analysis::check_amplitude_ratio(self.span(from, to)?, RATE, hz, reference, expected_ratio)
    }

    /// Loud spans ([`analysis::loud_spans`]) as times.
    pub fn loud_spans(&self, min_gap_secs: f64) -> Vec<Range<Duration>> {
        analysis::loud_spans(&self.pcm, RATE, min_gap_secs)
            .into_iter()
            .filter_map(|r| Some(self.time_of(r.start)?..self.time_of(r.end - 1)?))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAMES: usize = 960; // 20 ms

    /// A recording of 20 ms buffers given as `(graph end time in ms, graph position)`.
    fn recording(buffers: &[(u64, u64)]) -> Recording {
        let mut index = String::new();
        for &(ms, pos) in buffers {
            let graph_t = ms * 1_000_000;
            let entry = serde_json::json!({
                "event": "buffer", "t": 0, "frames": FRAMES, "graph_t": graph_t, "pos": pos,
            });
            index += &entry.to_string();
            index.push('\n');
        }
        let mut rec = Recording::parse(&index);
        rec.pcm = vec![0; buffers.len() * FRAMES];
        rec
    }

    /// Five contiguous buffers ending at 1.020-1.100 s, then `next` as the sixth.
    fn with_sixth(next: (u64, u64)) -> Recording {
        let mut buffers: Vec<(u64, u64)> = (0..5).map(|i| (1020 + 20 * i, 960 * i)).collect();
        buffers.push(next);
        recording(&buffers)
    }

    const fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    #[test]
    fn contiguous_buffers_are_one_span_and_jitter_is_not_a_gap() {
        // The sixth buffer reached the graph clock 15 ms late, its position is contiguous.
        let rec = with_sixth((1135, 5 * 960));
        assert_eq!(rec.span(ms(1010), ms(1110)).unwrap().len(), 5 * FRAMES);
        rec.check_silent(ms(1000), ms(1120)).unwrap();
        assert!(rec.reaches(ms(1120)));
        assert!(
            rec.span(ms(990), ms(1050)).is_err(),
            "before the first buffer"
        );
        assert!(
            rec.span(ms(1050), ms(1130)).is_err(),
            "after the last buffer"
        );
    }

    #[test]
    fn a_jump_of_the_graph_time_is_no_recording() {
        // Graph paused for 500 ms, position contiguous.
        let rec = with_sixth((1620, 5 * 960));
        assert_eq!(rec.time_of(5 * FRAMES), Some(ms(1600)));
        let error = rec.check_silent(ms(1050), ms(1610)).unwrap_err();
        assert!(error.starts_with("no recording between"), "{error}");
        rec.check_silent(ms(1600), ms(1620)).unwrap();
    }

    #[test]
    fn a_jump_of_the_position_is_no_recording() {
        // Five buffers lost from the position, graph time contiguous.
        let rec = with_sixth((1120, 10 * 960));
        let error = rec.check_silent(ms(1050), ms(1110)).unwrap_err();
        assert!(error.starts_with("no recording between"), "{error}");
        // The message tells where the break is: the buffers on both sides of it.
        assert!(
            error.contains("breaks near the window") && error.contains("pos Some(9600)"),
            "{error}"
        );
    }
}
