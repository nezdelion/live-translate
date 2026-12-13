//! Energy gate of one direction: decides when sessions open, what is sent, when an utterance
//! ends and when the session closes for silence. All deadlines use capture time.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::audio::{CHUNK_DURATION, Chunk};

/// Chunks kept from before sound starts (300 ms).
pub const PREROLL_CHUNKS: usize = 3;
/// How long after the last loud chunk audio is still sent.
pub const HANGOVER: Duration = Duration::from_secs(1);
/// Wall-clock margin for [`Gate::on_tick`] while chunks are still arriving: a chunk captured
/// at `last_loud + HANGOVER` finishes recording one chunk later and crosses the capture buffer,
/// so the previous chunk's start timestamp can trail wall-clock time by a few chunk periods.
const TICK_MARGIN: Duration = CHUNK_DURATION.saturating_mul(4);

#[derive(Debug, Clone, PartialEq)]
pub enum GateAction {
    /// Open a session; the `Send`s that follow belong to it.
    Open,
    Send(Chunk),
    /// Signal the end of the utterance (once per pause).
    EndStream,
    /// Close the session and wait for sound.
    IdleClose,
}

/// What to do after the service ended a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reconnect {
    Now,
    WaitForSound,
}

#[derive(Debug)]
pub struct Gate {
    idle_close: Duration,
    preroll: VecDeque<Chunk>,
    state: State,
}

#[derive(Debug, Clone, Copy)]
enum State {
    /// No session; the first loud chunk opens one.
    Idle,
    /// A session is wanted. `ended` once end-of-stream was signalled for the current pause.
    /// `last_chunk` tracks the latest received chunk's capture time so [`Gate::on_tick`]
    /// grants the delivery margin only while chunks are still arriving.
    Open {
        last_loud: Instant,
        last_chunk: Instant,
        ended: bool,
    },
}

impl Gate {
    pub fn new(idle_close: Duration) -> Self {
        Self {
            idle_close,
            preroll: VecDeque::with_capacity(PREROLL_CHUNKS + 1),
            state: State::Idle,
        }
    }

    pub fn on_chunk(&mut self, chunk: Chunk, loud: bool) -> Vec<GateAction> {
        let mut actions = Vec::new();
        let at = chunk.captured_at;
        let last_loud = match self.state {
            State::Idle if !loud => {
                self.remember(chunk);
                return actions;
            }
            State::Idle => {
                actions.push(GateAction::Open);
                self.state = State::Open {
                    last_loud: at,
                    last_chunk: at,
                    ended: true,
                };
                at
            }
            State::Open {
                last_loud,
                last_chunk,
                mut ended,
            } => {
                if !ended && at.saturating_duration_since(last_loud) > HANGOVER {
                    ended = true;
                    actions.push(GateAction::EndStream);
                }
                let last_loud = if loud { last_loud.max(at) } else { last_loud };
                self.state = State::Open {
                    last_loud,
                    last_chunk: last_chunk.max(at),
                    ended,
                };
                last_loud
            }
        };
        let ended = matches!(self.state, State::Open { ended: true, .. });
        if at.saturating_duration_since(last_loud) <= HANGOVER && (loud || !ended) {
            if let State::Open {
                ended: ended @ true,
                ..
            } = &mut self.state
            {
                *ended = false;
                actions.extend(self.preroll.drain(..).map(GateAction::Send));
            }
            actions.push(GateAction::Send(chunk));
        } else {
            self.remember(chunk);
            self.silence(at, HANGOVER, &mut actions);
        }
        actions
    }

    /// Advances the silence clock when no chunks arrive (capture stalled or unavailable).
    pub fn on_tick(&mut self, now: Instant) -> Vec<GateAction> {
        let mut actions = Vec::new();
        let margin = match self.state {
            State::Open {
                last_loud,
                last_chunk,
                ..
            } if last_chunk.saturating_duration_since(last_loud) < HANGOVER
                && now.saturating_duration_since(last_chunk) <= TICK_MARGIN =>
            {
                TICK_MARGIN
            }
            _ => Duration::ZERO,
        };
        self.silence(now, HANGOVER + margin, &mut actions);
        actions
    }

    /// The service ended the session: reconnect at once while speech is recent,
    /// otherwise wait for sound. The silence clock keeps running either way.
    pub fn on_session_ended(&mut self, now: Instant) -> Reconnect {
        match self.state {
            State::Open { last_loud, .. }
                if now.saturating_duration_since(last_loud) < self.idle_close =>
            {
                Reconnect::Now
            }
            _ => {
                self.state = State::Idle;
                Reconnect::WaitForSound
            }
        }
    }

    fn silence(&mut self, now: Instant, hangover: Duration, actions: &mut Vec<GateAction>) {
        let State::Open {
            last_loud, ended, ..
        } = &mut self.state
        else {
            return;
        };
        let quiet = now.saturating_duration_since(*last_loud);
        if quiet > hangover && !*ended {
            *ended = true;
            actions.push(GateAction::EndStream);
        }
        if quiet >= self.idle_close {
            self.state = State::Idle;
            actions.push(GateAction::IdleClose);
        }
    }

    fn remember(&mut self, chunk: Chunk) {
        if self.preroll.len() == PREROLL_CHUNKS {
            self.preroll.pop_front();
        }
        self.preroll.push_back(chunk);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::LazyLock;

    static T0: LazyLock<Instant> = LazyLock::new(Instant::now);
    const IDLE: Duration = Duration::from_secs(90);
    const NONE: [&str; 0] = [];

    fn at(ms: u64) -> Instant {
        *T0 + Duration::from_millis(ms)
    }

    fn chunk(ms: u64) -> Chunk {
        Chunk {
            captured_at: at(ms),
            pcm: Vec::new(),
        }
    }

    /// Compact form of actions: `open`, send times in ms, `end`, `idle`.
    fn log(actions: &[GateAction]) -> Vec<String> {
        actions
            .iter()
            .map(|a| match a {
                GateAction::Open => "open".to_owned(),
                GateAction::Send(c) => c.captured_at.duration_since(*T0).as_millis().to_string(),
                GateAction::EndStream => "end".to_owned(),
                GateAction::IdleClose => "idle".to_owned(),
            })
            .collect()
    }

    /// Feeds chunks every 100 ms in `[from, to)`, loud while `loud(ms)`.
    fn feed(gate: &mut Gate, from: u64, to: u64, loud: impl Fn(u64) -> bool) -> Vec<String> {
        (from..to)
            .step_by(100)
            .flat_map(|ms| log(&gate.on_chunk(chunk(ms), loud(ms))))
            .collect()
    }

    fn ticks(gate: &mut Gate, from: u64, to: u64) -> Vec<(u64, Vec<String>)> {
        (from..to)
            .step_by(100)
            .map(|ms| (ms, log(&gate.on_tick(at(ms)))))
            .filter(|(_, l)| !l.is_empty())
            .collect()
    }

    #[test]
    fn m04_delayed_quiet_chunk_does_not_resume_an_ended_utterance() {
        let mut gate = Gate::new(IDLE);
        gate.on_chunk(chunk(0), true);
        assert_eq!(gate.on_tick(at(1250)), [GateAction::EndStream]);

        let late_quiet = gate.on_chunk(chunk(1000), false);
        let next_tick = gate.on_tick(at(1350));
        assert_eq!((log(&late_quiet), log(&next_tick)), (vec![], vec![]));
    }

    #[test]
    fn silence_opens_no_session() {
        let mut gate = Gate::new(IDLE);
        assert_eq!(feed(&mut gate, 0, 200_000, |_| false), NONE);
        assert_eq!(ticks(&mut gate, 0, 200_000), []);
    }

    #[test]
    fn sound_opens_a_session_with_preroll_first() {
        let mut gate = Gate::new(IDLE);
        assert_eq!(feed(&mut gate, 0, 500, |_| false), NONE);
        assert_eq!(
            feed(&mut gate, 500, 700, |_| true),
            ["open", "200", "300", "400", "500", "600"]
        );
    }

    #[test]
    fn pause_between_sentences_ends_stream_once_and_resumes_with_preroll() {
        let mut gate = Gate::new(IDLE);
        let speech = |ms| ms <= 1000 || ms >= 4000;
        let log = feed(&mut gate, 0, 4200, speech);
        let expected: Vec<String> = ["open"]
            .into_iter()
            .map(str::to_owned)
            // Speech and the first second of the pause are sent.
            .chain((0..=2000).step_by(100).map(|ms: u64| ms.to_string()))
            .chain(["end".to_owned()])
            // On resume the 300 ms before the sound go first.
            .chain((3700..4200).step_by(100).map(|ms: u64| ms.to_string()))
            .collect();
        assert_eq!(log, expected);
    }

    #[test]
    fn hangover_boundary() {
        // (offset of the second chunk after a loud one, loud, expected)
        let cases: [(u64, bool, &[&str]); 4] = [
            (1000, false, &["1000"]),
            (1000, true, &["1000"]),
            (1001, false, &["end"]),
            (1001, true, &["end", "1001"]),
        ];
        for (offset, loud, expected) in cases {
            let mut gate = Gate::new(IDLE);
            gate.on_chunk(chunk(0), true);
            assert_eq!(
                log(&gate.on_chunk(chunk(offset), loud)),
                expected,
                "{offset} {loud}"
            );
        }
    }

    #[test]
    fn idle_close_boundary_and_reopen() {
        // (offset after the last loud chunk, loud, expected)
        let cases: [(u64, bool, &[&str]); 3] = [
            (89_900, false, &[]),
            (90_000, false, &["idle"]),
            (90_000, true, &["89700", "89800", "89900", "90000"]),
        ];
        for (offset, loud, expected) in cases {
            let mut gate = Gate::new(IDLE);
            feed(&mut gate, 0, offset, |ms| ms == 0);
            assert_eq!(
                log(&gate.on_chunk(chunk(offset), loud)),
                expected,
                "{offset} {loud}"
            );
        }

        // After idle close the next sound opens a new session.
        let mut gate = Gate::new(IDLE);
        let log = feed(&mut gate, 0, 100_000, |ms| ms == 0 || ms == 95_000);
        let opens: Vec<_> = log
            .iter()
            .filter(|l| ["open", "end", "idle"].contains(&l.as_str()))
            .collect();
        assert_eq!(opens, ["open", "end", "idle", "open", "end"]);
    }

    #[test]
    fn stalled_capture_counts_as_silence() {
        let mut gate = Gate::new(Duration::from_secs(10));
        gate.on_chunk(chunk(0), true);
        assert_eq!(
            ticks(&mut gate, 100, 20_000),
            [
                (1100, vec!["end".to_owned()]),
                (10_000, vec!["idle".to_owned()])
            ]
        );
    }

    #[test]
    fn stale_backlog_does_not_extend_deadlines() {
        let mut gate = Gate::new(Duration::from_secs(10));
        gate.on_chunk(chunk(0), true);
        // Loud chunks captured up to 500 ms arrive late; time is measured from capture.
        feed(&mut gate, 100, 600, |_| true);
        assert_eq!(log(&gate.on_tick(at(1500))), [] as [&str; 0]);
        assert_eq!(log(&gate.on_tick(at(1600))), ["end"]);
        assert_eq!(log(&gate.on_tick(at(10_500))), ["idle"]);
    }

    #[test]
    fn reconnect_decision() {
        // (seconds since the last loud chunk, idle close, decision)
        let cases = [
            (5, 90, Reconnect::Now),
            (89, 90, Reconnect::Now),
            (90, 90, Reconnect::WaitForSound),
            (100, 90, Reconnect::WaitForSound),
            (30, 20, Reconnect::WaitForSound),
        ];
        for (since, idle, expected) in cases {
            let mut gate = Gate::new(Duration::from_secs(idle));
            gate.on_chunk(chunk(0), true);
            assert_eq!(
                gate.on_session_ended(at(since * 1000)),
                expected,
                "{since} {idle}"
            );
        }
        let mut idle_gate = Gate::new(IDLE);
        assert_eq!(idle_gate.on_session_ended(at(0)), Reconnect::WaitForSound);
    }

    #[test]
    fn waiting_for_sound_after_session_end_needs_a_loud_chunk() {
        let mut gate = Gate::new(IDLE);
        gate.on_chunk(chunk(0), true);
        assert_eq!(gate.on_session_ended(at(100_000)), Reconnect::WaitForSound);
        assert_eq!(feed(&mut gate, 100_000, 101_000, |_| false), NONE);
        assert_eq!(
            feed(&mut gate, 101_000, 101_100, |_| true),
            ["open", "100700", "100800", "100900", "101000"]
        );
    }

    #[test]
    fn reconnect_keeps_the_silence_clock() {
        let mut gate = Gate::new(IDLE);
        gate.on_chunk(chunk(0), true);
        assert_eq!(gate.on_session_ended(at(30_000)), Reconnect::Now);
        assert_eq!(log(&gate.on_tick(at(30_100))), ["end"]);
        assert_eq!(log(&gate.on_tick(at(90_000))), ["idle"]);
    }

    /// Replays wall-clock events in time order (a tick goes before a chunk delivered at the
    /// same moment, the worst case): ticks every 100 ms up to `until`, and chunks as
    /// `(delivered ms, captured ms, loud)`. Returns the log with delivery or tick times.
    fn replay(chunks: &[(u64, u64, bool)], until: u64) -> Vec<(u64, String)> {
        let mut gate = Gate::new(IDLE);
        // (time, 0 for a tick and 1 for a delivery, captured at, loud)
        let ticks = (100..=until).step_by(100).map(|ms| (ms, 0, 0, false));
        let deliveries = chunks.iter().map(|&(d, c, loud)| (d, 1, c, loud));
        let mut events: Vec<_> = ticks.chain(deliveries).collect();
        events.sort_by_key(|&(ms, order, ..)| (ms, order));
        events
            .into_iter()
            .flat_map(|(ms, order, captured, loud)| {
                let actions = if order == 0 {
                    gate.on_tick(at(ms))
                } else {
                    gate.on_chunk(chunk(captured), loud)
                };
                log(&actions).into_iter().map(move |l| (ms, l))
            })
            .collect()
    }

    #[test]
    fn stopped_capture_ends_the_utterance_at_the_first_tick_after_the_hangover() {
        // One loud chunk, then nothing arrives any more.
        let log = replay(&[(0, 0, true)], 2000);
        assert_eq!(
            log,
            [
                (0, "open".to_owned()),
                (0, "0".to_owned()),
                (1100, "end".to_owned())
            ]
        );
    }

    #[test]
    fn sound_after_stopped_capture_starts_a_new_utterance_after_the_end() {
        // Capture stops after the first chunk; a loud chunk labelled 1150 ms arrives at 1150
        // ms, before the tick at 1300 ms.
        let log = replay(&[(0, 0, true), (1150, 1150, true)], 1300);
        let (times, kinds): (Vec<_>, Vec<_>) = log.into_iter().unzip();
        assert_eq!(kinds, ["open", "0", "end", "1150"]);
        // The end of the first phrase is not later than the new chunk.
        assert!(times[2] <= times[3], "{times:?}");
    }

    #[test]
    fn ticks_during_live_capture_do_not_cut_hangover_short() {
        // Real capture stamps `captured_at` at the start of each 100 ms chunk and delivers it
        // 50..150 ms later (the delay changes from chunk to chunk, in order). Ticks arrive
        // every 100 ms in parallel and must neither end the utterance before the 10th
        // hangover chunk (captured at +1000 ms) arrives nor lose or double any chunk.
        let chunks: Vec<_> = (0..=14u64)
            .map(|step| (step * 100 + 50 + (step * 37) % 100, step * 100, step == 0))
            .collect();
        let log = replay(&chunks, 1600);
        let kinds: Vec<_> = log.iter().map(|(_, l)| l.as_str()).collect();
        let expected: Vec<String> = ["open"]
            .into_iter()
            .map(str::to_owned)
            .chain((0..=1000).step_by(100).map(|ms: u64| ms.to_string()))
            .chain(["end".to_owned()])
            .collect();
        assert_eq!(kinds, expected);
        let delivered_last_hangover = log.iter().find(|(_, l)| l == "1000").unwrap().0;
        assert!(log.last().unwrap().0 >= delivered_last_hangover, "{log:?}");
    }
}
