//! Reconnects after drops, failed connects, a withheld setup acknowledgement and idle close,
//! and the GoAway handover.
//!
//! The source keeps playing wherever a retry is expected, so idle close never explains a
//! missing connection. Times come from the fake's records (one clock with the player).

use std::time::Duration;

use lt_e2e::fake::{After, Behavior, End, GoAwayEnd, Pitch, Script, Session, session_hz};
use lt_e2e::{AudioServer, Player, Proc, Sandbox, Signal, analysis, slot_sequence};

use crate::{VIDEO_PROFILE, sandbox, video, video_with};

const SECOND: Duration = Duration::from_secs(1);

fn secs(t: f64) -> Duration {
    Duration::from_secs_f64(t)
}

/// Starts `lt run video`, plays 0.5 s of silence, `tone_secs` of 300 Hz and `after` seconds
/// of silence into the source. Returns the run, the player and the time the player linked
/// (the stimulus starts then).
fn start(
    sb: &Sandbox,
    audio: &AudioServer,
    tone_secs: f64,
    after: f64,
) -> (Proc, Player, Duration) {
    let mut lt = sb.lt(&["run", "video"]).spawn();
    lt.wait_for_line("waiting for sound", 10 * SECOND);
    let wav = sb.path("tmp/stimulus.wav");
    Signal::new()
        .silence(0.5)
        .tone(300.0, tone_secs)
        .silence(after)
        .write_wav(&wav);
    let player = audio.play("e2e_in", &wav);
    let t0 = player.wait_linked(5 * SECOND);
    (lt, player, t0)
}

/// Warnings `lt` printed (stderr lines containing `text`).
fn warnings(done: &lt_e2e::Done, text: &str) -> usize {
    done.stderr
        .lines()
        .filter(|l| l.contains("warning:") && l.contains(text))
        .count()
}

/// The delays between `times` grow: the first is not a tight loop, each is longer than the
/// one before (the 30 s cap is far away) and none is out of proportion.
#[track_caller]
fn assert_growing(what: &str, times: &[Duration]) {
    let gaps: Vec<f64> = times
        .windows(2)
        .map(|w| (w[1] - w[0]).as_secs_f64())
        .collect();
    assert!(
        gaps[0] >= 0.5 && gaps[0] <= 2.0,
        "{what}: first delay {:.2} s (all {gaps:.2?})",
        gaps[0]
    );
    for pair in gaps.windows(2) {
        assert!(pair[1] > pair[0], "{what}: delays do not grow: {gaps:.2?}");
    }
    assert!(
        gaps.iter().all(|g| *g <= 10.0),
        "{what}: delays out of proportion: {gaps:.2?}"
    );
}

/// An abnormal drop of a session older than 10 s reconnects at once, during sound and
/// during a short pause (the fake drops 3 s after the last loud frame).
#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn a_drop_of_an_old_session_reconnects_at_once() {
    // (name, how the first session drops, seconds of tone, whether sound is playing)
    let rows = [
        (
            "during sound",
            Behavior::Drop {
                after: After::Frames(130),
                abnormal: true,
            },
            16.0,
            true,
        ),
        (
            "during a 3 s pause",
            Behavior::Drop {
                after: After::Pause(3 * SECOND),
                abnormal: true,
            },
            14.0,
            false,
        ),
    ];
    for (what, drop, tone, sound) in rows {
        let mut sb = sandbox();
        let script = Script::default().session(move |s| {
            if s.n == 1 {
                drop.clone()
            } else {
                Behavior::Normal
            }
        });
        let (audio, fake) = video_with(&mut sb, script, VIDEO_PROFILE);
        let (mut lt, mut player, _) = start(&sb, &audio, tone, 8.0);
        let sessions = fake.wait("a second session", 40 * SECOND, |r| {
            (r.sessions.len() >= 2).then(|| r.sessions.clone())
        });
        player.wait(40 * SECOND).expect_code(0);
        lt.interrupt();
        lt.wait(10 * SECOND).expect_code(0);
        let (first, second) = (&sessions[0], &sessions[1]);
        let (dropped, how) = first.ended.clone().expect("the first session ended");
        assert_eq!(how, End::ServerDropped, "{what}");
        let lived = (dropped - first.acked().unwrap()).as_secs_f64();
        assert!(lived >= 10.0, "{what}: the session was {lived:.1} s old");
        let wait = (second.opened - dropped).as_secs_f64();
        assert!(wait < 0.5, "{what}: reconnected after {wait:.2} s");
        let last_loud = first.loud_frames().last().unwrap().t;
        if sound {
            assert!(dropped - last_loud < SECOND, "{what}: dropped in a pause");
        } else {
            // The drop came 3 s into the pause and the new session opened with no sound.
            assert!(dropped - last_loud >= 3 * SECOND, "{what}");
            assert_eq!(second.loud_frames().count(), 0, "{what}: sound returned");
        }
    }
}

/// Sessions lost within 10 s of setup, by a drop or by a clean close from the service, count
/// as failed connects: growing delays and a warning each.
#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn sessions_dropped_right_after_setup_retry_with_backoff_and_warnings() {
    for abnormal in [true, false] {
        let mut sb = sandbox();
        let script = Script::default().session(move |_| Behavior::Drop {
            after: After::Frames(4),
            abnormal,
        });
        let (audio, fake) = video_with(&mut sb, script, VIDEO_PROFILE);
        let (mut lt, player, _) = start(&sb, &audio, 14.0, 1.0);
        let sessions = fake.wait("four sessions", 30 * SECOND, |r| {
            (r.sessions.len() >= 4).then(|| r.sessions.clone())
        });
        lt.interrupt();
        let done = lt.wait(10 * SECOND);
        done.expect_code(0);
        drop(player);
        let what = if abnormal {
            "abnormal drop"
        } else {
            "clean close"
        };
        let opened: Vec<_> = sessions.iter().map(|s| s.opened).collect();
        assert_growing(what, &opened);
        assert!(
            warnings(&done, "session ended") >= 3,
            "{what}: a warning per lost session:\n{done}"
        );
    }
}

/// Failed upgrades retry with growing delays and a warning each.
#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn failed_upgrades_retry_with_growing_delays_and_a_warning_each() {
    let mut sb = sandbox();
    let (audio, fake) = video_with(
        &mut sb,
        Script::default().upgrade(|_| Some(503)),
        VIDEO_PROFILE,
    );
    let (mut lt, player, _) = start(&sb, &audio, 14.0, 1.0);
    let connections = fake.wait("four attempts", 30 * SECOND, |r| {
        (r.connections.len() >= 4).then(|| r.connections.clone())
    });
    lt.interrupt();
    let done = lt.wait(10 * SECOND);
    done.expect_code(0);
    drop(player);
    assert!(
        // The last attempt may be recorded before its upgrade was answered.
        connections[..3].iter().all(|c| c.failed == Some(503)),
        "{connections:?}"
    );
    let times: Vec<_> = connections.iter().map(|c| c.t).collect();
    assert_growing("failed upgrades", &times);
    assert!(
        warnings(&done, "connecting failed") >= 3,
        "a warning per failed attempt:\n{done}"
    );
    assert!(fake.sessions().is_empty());
}

/// A setup never acknowledged fails after 10 s and is retried.
#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn a_withheld_setup_ack_fails_after_10_seconds_and_retries() {
    let mut sb = sandbox();
    let script = Script::default().session(|s| {
        if s.n == 1 {
            Behavior::NoSetupAck
        } else {
            Behavior::Normal
        }
    });
    let (audio, fake) = video_with(&mut sb, script, VIDEO_PROFILE);
    let (mut lt, mut player, _) = start(&sb, &audio, 16.0, 1.5);
    let sessions = fake.wait("the retry to answer", 40 * SECOND, |r| {
        let second = r.sessions.get(1)?;
        (!second.answers.is_empty()).then(|| r.sessions.clone())
    });
    player.wait(40 * SECOND).expect_code(0);
    lt.interrupt();
    let done = lt.wait(10 * SECOND);
    done.expect_code(0);
    let waited = (sessions[1].opened - sessions[0].opened).as_secs_f64();
    assert!(
        (10.0..=13.5).contains(&waited),
        "the retry came {waited:.1} s after the first setup"
    );
    assert!(sessions[0].acked().is_none());
    assert!(warnings(&done, "") >= 1, "no warning:\n{done}");
}

/// After idle close nothing connects until sound returns.
#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn after_idle_close_nothing_connects_until_sound() {
    let mut sb = sandbox();
    let (audio, fake) = video(&mut sb, Script::default());
    let mut lt = sb.lt(&["run", "video"]).spawn();
    lt.wait_for_line("waiting for sound", 10 * SECOND);
    // 2 s of tone at 0.5 s, 22 s of silence, 2 s of tone at 24.5 s.
    let wav = sb.path("tmp/stimulus.wav");
    Signal::new()
        .silence(0.5)
        .tone(300.0, 2.0)
        .silence(22.0)
        .tone(300.0, 2.0)
        .silence(1.5)
        .write_wav(&wav);
    let mut player = audio.play("e2e_in", &wav);
    let t0 = player.wait_linked(5 * SECOND);
    let sessions = fake.wait("the second session to answer", 60 * SECOND, |r| {
        let second = r.sessions.get(1)?;
        (!second.answers.is_empty()).then(|| r.sessions.clone())
    });
    player.wait(30 * SECOND).expect_code(0);
    lt.interrupt();
    lt.wait(10 * SECOND).expect_code(0);
    let connections = fake.records().connections;
    assert_eq!(connections.len(), 2, "{connections:?}");
    let (closed, _) = sessions[0].ended.clone().expect("closed by idle");
    assert!(
        closed < t0 + secs(24.0),
        "idle close came before the second tone"
    );
    // Between the close and the second tone there was no attempt.
    assert!(
        connections[1].t > t0 + secs(24.0),
        "connected {:.1} s before the sound",
        (t0 + secs(24.5) - connections[1].t).as_secs_f64()
    );
}

/// Decoded slot sequence of a session's input.
fn slots_of(session: &Session) -> Vec<Option<usize>> {
    analysis::decode_slots(&session.pcm, 16_000)
}

/// Band levels (50 ms windows) of `recording` from `from`: `(first, last + 1, count)` of the
/// windows carrying `hz`, as seconds.
fn presence(pcm: &[i16], hz: f64) -> Option<(f64, f64, f64)> {
    let levels = analysis::band_levels(pcm, lt_e2e::RATE, hz);
    let window = analysis::BAND_WINDOW_SECS;
    let present: Vec<usize> = levels
        .iter()
        .enumerate()
        .filter(|(_, l)| **l >= analysis::PRESENT_MIN)
        .map(|(i, _)| i)
        .collect();
    Some((
        *present.first()? as f64 * window,
        (*present.last()? + 1) as f64 * window,
        present.len() as f64 * window,
    ))
}

/// Marker of the old session's tail.
const TAIL: f64 = 1200.0;

/// Runs a GoAway scenario: input of 400 slots (8 s) in a non-repeating frequency sequence,
/// the first session sends GoAway after 30 frames with `time_left` and a marked 1 s tail
/// and ends as `end` says; answers are pitched by session. Returns what the fake saw, what
/// the output carried from the first answer on (48 kHz) and `lt`'s output.
fn go_away(end: GoAwayEnd, time_left: f64) -> (Vec<Session>, Vec<f64>, Vec<i16>, lt_e2e::Done) {
    let mut sb = sandbox();
    let script = Script::default().pitch(Pitch::Session).session(move |s| {
        if s.n == 1 {
            Behavior::GoAway {
                after_frames: 30,
                time_left,
                tail_secs: 1.0,
                marker: TAIL,
                end,
            }
        } else {
            Behavior::Normal
        }
    });
    let (audio, fake) = video_with(&mut sb, script, VIDEO_PROFILE);
    let output = audio.record("e2e_out");
    output.wait_linked(5 * SECOND);
    let mut lt = sb.lt(&["run", "video"]).spawn();
    lt.wait_for_line("waiting for sound", 10 * SECOND);
    let input = slot_sequence(400);
    let wav = sb.path("tmp/slots.wav");
    Signal::new()
        .silence(0.5)
        .slots(&input)
        .silence(1.5)
        .write_wav(&wav);
    let mut player = audio.play("e2e_in", &wav);
    player.wait_linked(5 * SECOND);
    player.wait(30 * SECOND).expect_code(0);
    let sessions = fake.wait("the second session to answer", 30 * SECOND, |r| {
        let second = r.sessions.get(1)?;
        (!second.answers.is_empty() && second.turns_completed().len() == 1)
            .then(|| r.sessions.clone())
    });
    // Everything the output was given to play, as the fake sent it (what came after the old
    // session was cut off never reached `lt`'s speaker).
    let cut = sessions[0].ended.as_ref().map(|e| e.0);
    let to_play: f64 = sessions
        .iter()
        .flat_map(|s| {
            s.answers
                .iter()
                .filter(move |a| s.n != 1 || cut.is_none_or(|c| a.t <= c))
        })
        .map(|a| a.samples as f64 / 24_000.0)
        .sum();
    let first = sessions[0].answers[0].t;
    let recording = output.wait_recorded(first, first + secs(to_play + 2.0), 60 * SECOND);
    lt.interrupt();
    let done = lt.wait(10 * SECOND);
    done.expect_code(0);
    let pcm = recording
        .span(first, first + secs(to_play + 2.0))
        .unwrap_or_else(|e| panic!("{e}"))
        .to_vec();
    (sessions, input, pcm, done)
}

/// GoAway during sound: the slot sequence is split between the sessions without loss or
/// repeat, the old session's tail plays fully before the new session's audio, with a short
/// gap and no tail after it, and the old session closes after the new one's first answer.
#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn go_away_hands_over_without_loss_and_plays_the_tail_first() {
    let (sessions, played, pcm, done) = go_away(GoAwayEnd::AfterNextAnswer, 3.0);
    assert_eq!(sessions.len(), 2, "one replacement session");
    let (old, new) = (&sessions[0], &sessions[1]);
    analysis::match_slots(&played, &[slots_of(old), slots_of(new)])
        .unwrap_or_else(|e| panic!("{e}\n{done}"));
    let closed = old.ended.clone().expect("the old session ended");
    assert_eq!(closed.1, End::ServerClosed(1000));
    assert!(
        closed.0 >= new.answers[0].t,
        "the old session closed before the new one answered"
    );

    let old_hz = presence(&pcm, session_hz(1)).expect("the old session's answers play");
    let tail = presence(&pcm, TAIL).expect("the tail plays");
    let new_hz = presence(&pcm, session_hz(2)).expect("the new session's answers play");
    assert!(tail.2 >= 0.9, "the tail played {:.2} s of 1 s", tail.2);
    assert!(
        old_hz.1 <= tail.0 + 0.1,
        "old answers after the tail: {old_hz:?} {tail:?}"
    );
    assert!(
        tail.1 <= new_hz.0 + 0.05,
        "the tail plays into the new session's audio: {tail:?} {new_hz:?}"
    );
    let gap = new_hz.0 - tail.1;
    assert!(gap < 0.3, "{gap:.2} s between the tail and the new audio");
}

/// With over 5 s left the old session, still open and sending, is closed by the client
/// about 5 s after GoAway, and what it sends later is not played.
#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn go_away_with_time_left_cuts_the_old_session_off_after_5_seconds() {
    let (sessions, played, pcm, done) = go_away(GoAwayEnd::Stay, 20.0);
    let (old, new) = (&sessions[0], &sessions[1]);
    let go_away = old.go_away().expect("GoAway sent");
    let (closed, how) = old.ended.clone().expect("the old session ended");
    // With a close frame or by dropping the connection: either way the client ended it.
    assert!(
        matches!(how, End::ClientClosed(_) | End::ConnectionLost),
        "ended by the client: {how:?}"
    );
    let after = (closed - go_away).as_secs_f64();
    assert!(
        (4.5..=6.5).contains(&after),
        "closed {after:.2} s after GoAway"
    );
    analysis::match_slots(&played, &[slots_of(old), slots_of(new)])
        .unwrap_or_else(|e| panic!("{e}\n{done}"));
    // The marker played is at most what the old session sent before it was cut off.
    let sent: f64 = old
        .answers
        .iter()
        .filter(|a| (a.hz - TAIL).abs() < 1.0 && a.t <= closed)
        .map(|a| a.samples as f64 / 24_000.0)
        .sum();
    let heard = presence(&pcm, TAIL).expect("the tail plays").2;
    assert!(
        heard <= sent + 0.3,
        "the output played {heard:.2} s of marker, the old session sent {sent:.2} s before the cut"
    );
    // The new session's audio plays after the old one's.
    let marker_end = presence(&pcm, TAIL).unwrap().1;
    let new_start = presence(&pcm, session_hz(2)).expect("new audio plays").0;
    assert!(marker_end <= new_start + 0.05);
}
