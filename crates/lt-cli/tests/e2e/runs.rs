//! Translation runs.
//!
//! Example of a run test: record the output before `lt` starts, play a stimulus into the
//! source, wait for the fake to have answered, stop `lt` like a user, then check the fake's
//! record (what reached the provider) and the recording (what reached the output) on the
//! shared timeline.

use std::collections::BTreeSet;
use std::time::Duration;

use lt_e2e::fake::{Behavior, Script};
use lt_e2e::{Signal, analysis};

use crate::{VIDEO_PROFILE, sandbox, video, video_with};

const SECOND: Duration = Duration::from_secs(1);

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn video_run_translates_a_tone_into_the_output() {
    let mut sb = sandbox();
    let (audio, fake) = video(&mut sb, Script::default().bands(&[300.0]));
    let mut output = audio.record("e2e_out");
    output.wait_linked(5 * SECOND);
    let mut lt = sb.lt(&["run", "video"]).spawn();
    lt.wait_for_line("waiting for sound", 10 * SECOND);

    let wav = sb.path("tmp/stimulus.wav");
    Signal::new()
        .silence(1.0)
        .tone(300.0, 2.0)
        .silence(1.0)
        .write_wav(&wav);
    let mut player = audio.play("e2e_in", &wav);
    let stimulus = player.wait_linked(5 * SECOND);
    player.wait(10 * SECOND).expect_code(0);
    let session = fake.wait("the utterance to be answered", 10 * SECOND, |r| {
        let s = r.sessions.first()?;
        (!s.turns_completed().is_empty()).then(|| s.clone())
    });
    let last_answer = session.answers.last().unwrap().t;
    output.wait_recorded(last_answer, last_answer + 2 * SECOND, 10 * SECOND);
    // Routing, from the registry history: `lt`'s streams (found through its client's pid)
    // were linked from `e2e_in` and into `e2e_out`, and to nothing else.
    audio.sync();
    let graph = audio.graph();
    let links: BTreeSet<_> = graph
        .links_of_pid(lt.pid())
        .iter()
        .map(|l| (l.outgoing, l.peer_name().unwrap_or("?").to_owned()))
        .collect();
    assert_eq!(
        links,
        BTreeSet::from([(false, "e2e_in".to_owned()), (true, "e2e_out".to_owned())])
    );

    lt.interrupt();
    let done = lt.wait(10 * SECOND);
    done.expect_code(0);
    let recording = output.stop();

    // What reached the provider: one session, 2 s of loud 300 Hz input, one stream end.
    assert_eq!(
        (session.target.as_str(), session.key.as_deref()),
        ("ru", Some("paid"))
    );
    let loud = session.loud_frames().count();
    assert!(
        (19..=21).contains(&loud),
        "{loud} loud frames for 2 s of tone"
    );
    assert!(
        session
            .loud_frames()
            .all(|f| f.levels[0] >= analysis::PRESENT_MIN)
    );
    assert_eq!(session.stream_ends.len(), 1);
    assert_eq!(fake.sessions().len(), 1);

    // What reached the output: silence, then 440 Hz for as long as the input tone, only.
    let spans = recording.loud_spans(0.2);
    assert_eq!(spans.len(), 1, "one answer: {spans:?}");
    let answer = spans[0].clone();
    let length = (answer.end - answer.start).as_secs_f64();
    assert!((1.8..=2.3).contains(&length), "answer plays {length:.2} s");
    assert!(
        answer.start > session.answers[0].t,
        "plays after the fake answered"
    );
    let margin = Duration::from_millis(200);
    let before = stimulus..answer.start - margin;
    recording.check_silent(before.start, before.end).unwrap();
    recording
        .check_bands(
            answer.start + margin,
            answer.end - margin,
            &[440.0],
            &[880.0, 660.0, 300.0],
        )
        .unwrap();

    // What the user saw: transcripts and the usage summary.
    for text in [
        "heard: utterance 1",
        "said: ru utterance 1",
        "usage:",
        "(key paid): sent",
    ] {
        assert!(done.stdout.contains(text), "`{text}` missing:\n{done}");
    }
}

/// The default idle close is 90 s: the session closes 90 s +/- 2 s after the last loud
/// frame and a new one opens when sound returns.
#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn default_idle_close_is_90_seconds() {
    let mut sb = sandbox();
    let profile = VIDEO_PROFILE.replace("close_after_silence_s = 10\n", "");
    let (audio, fake) = video_with(&mut sb, Script::default(), &profile);
    let mut lt = sb.lt(&["run", "video"]).spawn();
    lt.wait_for_line("waiting for sound", 10 * SECOND);
    let wav = sb.path("tmp/stimulus.wav");
    Signal::new()
        .silence(1.0)
        .tone(300.0, 2.0)
        .silence(95.0)
        .tone(300.0, 2.0)
        .silence(1.0)
        .write_wav(&wav);
    let mut player = audio.play("e2e_in", &wav);
    player.wait_linked(5 * SECOND);
    let sessions = fake.wait("the second session to answer", 150 * SECOND, |r| {
        let s = r.sessions.get(1)?;
        (!s.answers.is_empty()).then(|| r.sessions.clone())
    });
    player.wait(30 * SECOND).expect_code(0);
    lt.interrupt();
    let done = lt.wait(10 * SECOND);
    done.expect_code(0);
    let first = &sessions[0];
    let last_loud = first.loud_frames().last().expect("loud frames").t;
    let (closed, _) = first.ended.clone().expect("the first session closed");
    let idle = (closed - last_loud).as_secs_f64();
    assert!(
        (88.0..=92.0).contains(&idle),
        "closed {idle:.1} s after the last loud frame"
    );
    assert!(
        sessions[1].opened > closed,
        "reopened on sound, after the close"
    );
    assert_eq!(fake.sessions().len(), 2);
    // The user saw the idle state again after the close.
    let waiting = done.stdout.matches("waiting for sound").count();
    assert!(waiting >= 2, "{waiting} idle states:\n{done}");
}

/// Playback length scales with the base speed while the pitch is kept: a 0.9 s answer
/// plays in 0.6 s +/- 10 % at speed 1.5 and 0.9 s +/- 10 % at 1.0, at 440 Hz +/- 2 %.
#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn base_speed_scales_the_length_and_keeps_the_pitch() {
    // (base speed, expected playing time in seconds)
    for (speed, expected) in [(1.5, 0.6), (1.0, 0.9)] {
        let mut sb = sandbox();
        let script = Script::default().session(|_| Behavior::Burst {
            secs: 0.9,
            marker: None,
        });
        let profile = format!("{VIDEO_PROFILE}playback_speed = {speed}\n");
        let (audio, fake) = video_with(&mut sb, script, &profile);
        let mut output = audio.record("e2e_out");
        output.wait_linked(5 * SECOND);
        let mut lt = sb.lt(&["run", "video"]).spawn();
        lt.wait_for_line("waiting for sound", 10 * SECOND);
        let wav = sb.path("tmp/stimulus.wav");
        Signal::new()
            .silence(0.5)
            .tone(300.0, 1.0)
            .silence(1.5)
            .write_wav(&wav);
        let mut player = audio.play("e2e_in", &wav);
        player.wait_linked(5 * SECOND);
        player.wait(10 * SECOND).expect_code(0);
        let answered = fake.wait("the burst", 10 * SECOND, |r| {
            r.sessions.first()?.answers.last().map(|a| a.t)
        });
        output.wait_recorded(answered, answered + 3 * SECOND, 10 * SECOND);
        lt.interrupt();
        lt.wait(10 * SECOND).expect_code(0);
        let recording = output.stop();
        let spans = recording.loud_spans(0.2);
        assert_eq!(spans.len(), 1, "speed {speed}: one answer: {spans:?}");
        let span = spans[0].clone();
        let length = (span.end - span.start).as_secs_f64();
        assert!(
            (expected * 0.9..=expected * 1.1).contains(&length),
            "speed {speed}: plays {length:.3} s, expected {expected} s +/- 10 %"
        );
        // Pitch from zero crossings of the middle of the answer.
        let margin = Duration::from_millis(100);
        let middle = recording
            .span(span.start + margin, span.end - margin)
            .unwrap();
        let rises = middle.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count();
        let hz = rises as f64 / (middle.len() as f64 / f64::from(lt_e2e::RATE));
        assert!(
            (440.0 * 0.98..=440.0 * 1.02).contains(&hz),
            "speed {speed}: pitch {hz:.1} Hz"
        );
    }
}

/// `lt run video` again after it was interrupted: the same input is translated the same way,
/// in a new session.
#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn running_the_same_profile_again_translates_the_same() {
    let mut sb = sandbox();
    let (audio, fake) = video(&mut sb, Script::default().bands(&[300.0]));
    let wav = sb.path("tmp/stimulus.wav");
    Signal::new()
        .silence(1.0)
        .tone(300.0, 2.0)
        .silence(1.0)
        .write_wav(&wav);
    // What one run showed: its transcript lines, the length of the answer on the output and
    // the loud frames its session received.
    let mut runs = Vec::new();
    for n in 1..=2 {
        let mut output = audio.record("e2e_out");
        output.wait_linked(5 * SECOND);
        let mut lt = sb.lt(&["run", "video"]).spawn();
        lt.wait_for_line("waiting for sound", 10 * SECOND);
        let mut player = audio.play("e2e_in", &wav);
        player.wait_linked(5 * SECOND);
        player.wait(10 * SECOND).expect_code(0);
        let session = fake.wait("the utterance to be answered", 10 * SECOND, |r| {
            let s = r.sessions.get(n - 1)?;
            (!s.turns_completed().is_empty()).then(|| s.clone())
        });
        let answered = session.answers.last().unwrap().t;
        output.wait_recorded(answered, answered + 2 * SECOND, 10 * SECOND);
        lt.interrupt();
        let done = lt.wait(10 * SECOND);
        done.expect_code(0);
        let spans = output.stop().loud_spans(0.2);
        assert_eq!(spans.len(), 1, "run {n}: one answer: {spans:?}");
        let transcripts: Vec<_> = done
            .stdout
            .lines()
            .filter(|l| l.contains(" heard: ") || l.contains(" said: "))
            .map(|l| l.split_once("] ").map_or(l, |(_, text)| text).to_owned())
            .collect();
        let answer = (spans[0].end - spans[0].start).as_secs_f64();
        runs.push((transcripts, answer, session.loud_frames().count()));
    }
    assert_eq!(fake.sessions().len(), 2, "one session per run");
    let (first, second) = (&runs[0], &runs[1]);
    assert!(!first.0.is_empty(), "no transcripts in the first run");
    assert_eq!(first.0, second.0, "transcripts differ");
    assert!(
        (first.1 - second.1).abs() <= 0.2,
        "answers of {:.2} s and {:.2} s",
        first.1,
        second.1
    );
    assert!(
        first.2.abs_diff(second.2) <= 1,
        "{} and {} loud frames",
        first.2,
        second.2
    );
}
