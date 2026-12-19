//! Stopping `lt` at awkward moments.
//!
//! Example of a failure test with a synchronized SIGINT: the signal is sent only after the
//! harness has observed the state it is about (here: a long marked answer audible on the
//! output with more than 1 s left), and the effect is measured on the shared timeline from
//! the time the signal was sent.

use std::time::Duration;

use lt_e2e::fake::{Behavior, Script};
use lt_e2e::{Signal, mono};

use crate::{MARKER, sandbox, video};

const SECOND: Duration = Duration::from_secs(1);
/// Pitch of the 5 s burst the fake answers with.

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn sigint_during_a_long_answer_silences_the_output_at_once() {
    let mut sb = sandbox();
    let script = Script::default().session(|_| Behavior::Burst {
        secs: 5.0,
        marker: Some(MARKER),
    });
    let (audio, fake) = video(&mut sb, script);
    let mut output = audio.record("e2e_out");
    output.wait_linked(5 * SECOND);
    let mut lt = sb.lt(&["run", "video"]).spawn();
    lt.wait_for_line("waiting for sound", 10 * SECOND);

    let wav = sb.path("tmp/stimulus.wav");
    Signal::new()
        .silence(0.5)
        .tone(300.0, 1.0)
        .silence(1.0)
        .write_wav(&wav);
    let mut player = audio.play("e2e_in", &wav);
    player.wait_linked(5 * SECOND);
    player.wait(10 * SECOND).expect_code(0);
    fake.wait("the burst to be sent", 10 * SECOND, |r| {
        r.sessions
            .first()
            .filter(|s| !s.answers.is_empty())
            .map(|_| ())
    });
    // Observed state: the marker has been audible for 0.5 s, so over 4 s of it remain.
    let audible = crate::wait_marker_audible(&output, 10 * SECOND);
    let sent = lt.interrupt();
    assert!(
        sent - audible < 2 * SECOND,
        "over 1 s of the burst was left"
    );
    let done = lt.wait(10 * SECOND);
    done.expect_code(0);
    let usage = crate::usage_lines(&done);
    assert_eq!(usage.len(), 1, "summary printed:\n{done}");
    assert!(
        usage[0].0 == "tv (key paid)" && usage[0].1 > 0.5 && usage[0].2 > 1.0,
        "{usage:?}"
    );
    let ms = Duration::from_millis;
    output.wait_recorded(sent - ms(300), sent + SECOND, 5 * SECOND);
    let recording = output.stop();
    recording
        .check_bands(sent - ms(300), sent - ms(50), &[MARKER], &[])
        .unwrap();
    recording
        .check_silent(sent + ms(200), sent + SECOND)
        .unwrap();

    // The next run does not replay the rest of the marker.
    let mut output = audio.record("e2e_out");
    output.wait_linked(5 * SECOND);
    let mut lt = sb.lt(&["run", "video"]).spawn();
    let started = lt.wait_for_line("waiting for sound", 10 * SECOND).t;
    output.wait_recorded(started, started + 2 * SECOND, 5 * SECOND);
    lt.interrupt();
    lt.wait(10 * SECOND).expect_code(0);
    output
        .stop()
        .check_silent(started, started + 2 * SECOND)
        .unwrap();
    assert_eq!(fake.sessions().len(), 1, "no session without sound");
}

/// Where `lt` is stopped in [`stop_or_not`].
#[derive(Clone, Copy, Debug)]
enum Moment {
    /// The setup is recorded and its acknowledgement withheld; the retry would follow the
    /// 10 s setup timeout and a delay of up to 1.2 s (1 s +/- 20 %).
    Setup,
    /// Upgrades fail and the backoff warning is printed; the next attempt is due within the
    /// delay of 1 s +/- 20 %.
    Backoff,
}

/// Longest first backoff delay: 1 s plus 20 % jitter.
const FIRST_DELAY: Duration = Duration::from_millis(1200);

/// Runs `lt` into `moment` with the source playing on. With `sigint` it is stopped there:
/// exit 0, summary, silent output, no connection until the later bound of the retry. Without
/// it (the control) the retry must come, so that its absence above means something. Returns
/// the connections the fake saw.
fn stop_or_not(moment: Moment, sigint: bool) -> Vec<Duration> {
    let mut sb = sandbox();
    let script = match moment {
        Moment::Setup => Script::default().session(|_| Behavior::NoSetupAck),
        Moment::Backoff => Script::default().upgrade(|_| Some(503)),
    };
    let (audio, fake) = video(&mut sb, script);
    let mut output = audio.record("e2e_out");
    output.wait_linked(5 * SECOND);
    let mut lt = sb.lt(&["run", "video"]).spawn();
    lt.wait_for_line("waiting for sound", 10 * SECOND);
    let wav = sb.path("tmp/stimulus.wav");
    Signal::new()
        .silence(0.5)
        .tone(300.0, 20.0)
        .silence(0.5)
        .write_wav(&wav);
    let player = audio.play("e2e_in", &wav);
    player.wait_linked(5 * SECOND);
    // The state to stop in, as `lt` and the fake show it, with the source still playing.
    let (state_at, retry_bound) = match moment {
        Moment::Setup => {
            let opened = fake.wait("the setup to be recorded", 10 * SECOND, |r| {
                let s = r.sessions.first()?;
                s.acked().is_none().then_some(s.opened)
            });
            (opened, opened + 10 * SECOND + FIRST_DELAY)
        }
        Moment::Backoff => {
            let warning = lt.wait_for_line("connecting failed", 10 * SECOND).t;
            (warning, warning + FIRST_DELAY)
        }
    };
    let attempts = fake.records().connections.len();
    assert_eq!(attempts, 1, "{moment:?}: only the first attempt so far");
    if sigint {
        let sent = lt.interrupt();
        let done = lt.wait(10 * SECOND);
        done.expect_code(0);
        let usage = crate::usage_lines(&done);
        // No session was ready before the signal, so nothing was sent or received.
        assert_eq!(
            usage,
            [("tv (key paid)".to_owned(), 0.0, 0.0)],
            "{moment:?}: summary:\n{done}"
        );
        // The signal came while the setup was still unanswered or the backoff running.
        assert!(
            sent < retry_bound,
            "{moment:?}: signalled after the retry was due"
        );
        assert!(mono() - sent < 10 * SECOND, "{moment:?}: stopped late");
        let ms = Duration::from_millis;
        output.wait_recorded(sent, sent + SECOND, 5 * SECOND);
        output
            .stop()
            .check_silent(sent + ms(200), sent + SECOND)
            .unwrap_or_else(|e| panic!("{moment:?}: {e}"));
        // Nothing connects up to the later bound of the retry (and a margin).
        let until = retry_bound + SECOND;
        std::thread::sleep(until.saturating_sub(mono()));
    } else {
        let second = fake.wait("the retry", 20 * SECOND, |r| {
            r.connections.get(1).map(|c| c.t)
        });
        assert!(
            second > state_at && second <= retry_bound + SECOND,
            "{moment:?}: the control retried {:?} after its state, due by {:?}",
            second - state_at,
            retry_bound + SECOND - state_at
        );
        lt.interrupt();
        lt.wait(10 * SECOND).expect_code(0);
    }
    fake.records().connections.iter().map(|c| c.t).collect()
}

/// SIGINT with the setup recorded and its acknowledgement withheld, and during backoff with
/// the source playing on: exit 0 with the summary, the output silent, and no connection up
/// to the later bound of the retry, which a control run without SIGINT does make.
#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn sigint_before_the_retry_leaves_no_retry() {
    for moment in [Moment::Setup, Moment::Backoff] {
        let control = stop_or_not(moment, false);
        assert!(control.len() >= 2, "{moment:?}: the control did not retry");
        let stopped = stop_or_not(moment, true);
        assert_eq!(stopped.len(), 1, "{moment:?}: connected after SIGINT");
    }
}
