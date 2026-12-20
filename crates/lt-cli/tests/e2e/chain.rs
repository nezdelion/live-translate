//! The happy-path chain: one user journey from an empty sandbox to an empty sandbox.
//!
//! Devices, an env key and a stored key, the provider pointed at the fake, approvals,
//! `keys check`, profiles `video` and `call` through `lt config edit`, the video run, `lt run`
//! without a name, the duplex run, an ad-hoc run, the last profile through a rename, and
//! cleanup until no device, key or profile remains. Each step checks what the user sees
//! (exit code, output) and what `lt` keeps (config, bindings, graph).

use std::time::Duration;

use lt_e2e::fake::{Frame, Script, Session};
use lt_e2e::{AudioServer, Done, Fake, Keyring, Recording, Sandbox, Signal, analysis};

use crate::{VIDEO_PROFILE, sandbox};

const SECOND: Duration = Duration::from_secs(1);

/// Profile `call`: A from sink `mic` to `en` with the stored key into virtual microphone
/// `vmic`, B from sink `call_in` to `ru` with the env key into test sink `call_out`.
const CALL_PROFILE: &str = r#"
[[profiles]]
name = "call"
[[profiles.directions]]
id = "call_out"
input = "mic"
target_language = "en"
key = "e2e_stored"
output = "vmic"
close_after_silence_s = 10
[[profiles.directions]]
id = "call_in"
input = "call_in"
target_language = "ru"
key = "e2e_env"
output = "call_out"
close_after_silence_s = 10
"#;

/// Frequencies of the sources: A plays 300 Hz, B plays 600 Hz. The fake measures both in
/// every frame it receives, in this order.
const BANDS: [f64; 2] = [300.0, 600.0];

fn secs(t: f64) -> Duration {
    Duration::from_secs_f64(t)
}

/// A file of the sandbox as text; empty when it does not exist. Unmasked: for checks, never
/// for messages.
fn text(sb: &Sandbox, path: &str) -> String {
    String::from_utf8_lossy(&std::fs::read(sb.path(path)).unwrap_or_default()).into_owned()
}

/// Fails unless `output` has a line starting with `start` and containing all of `parts`.
#[track_caller]
fn expect_line(output: &Done, start: &str, parts: &[&str]) {
    let line = output
        .stdout
        .lines()
        .find(|l| l.starts_with(start))
        .unwrap_or_else(|| panic!("no line starting with `{start}`:\n{output}"));
    for part in parts {
        assert!(
            line.contains(part),
            "`{part}` missing in `{}`:\n{output}",
            output.mask(line)
        );
    }
}

/// Runs `lt run <args>` until its state line `waiting for sound`, checks that the first
/// line names `running`, stops it with SIGINT and returns what it printed.
#[track_caller]
fn start_and_stop(sb: &Sandbox, args: &[&str], running: &str) -> Done {
    let mut lt = sb.lt(args).spawn();
    lt.wait_for_line(running, 10 * SECOND);
    lt.wait_for_line("waiting for sound", 10 * SECOND);
    lt.interrupt();
    let done = lt.wait(10 * SECOND);
    done.expect_code(0);
    done
}

/// Sent and received seconds printed for `direction` in the usage summary.
#[track_caller]
fn printed_usage(done: &Done, direction: &str) -> (f64, f64) {
    let start = format!("  {direction} (key ");
    let line = done
        .stdout
        .lines()
        .find(|l| l.starts_with(&start))
        .unwrap_or_else(|| panic!("no usage line for {direction}:\n{done}"));
    let number = |after: &str| -> f64 {
        let rest = line.split(after).nth(1).unwrap_or_default();
        rest.split(" s")
            .next()
            .and_then(|n| n.trim().parse().ok())
            .unwrap_or_else(|| panic!("no `{after}` in `{}`", done.mask(line)))
    };
    (number("sent "), number("received "))
}

/// Printed usage (rounded to 0.1 s) against the PCM the fake received and sent over all
/// of a direction's sessions.
#[track_caller]
fn assert_usage_matches(done: &Done, direction: &str, sessions: &[&Session]) {
    let sent: f64 = sessions.iter().map(|s| s.received_secs()).sum();
    let received: f64 = sessions.iter().map(|s| s.sent_secs()).sum();
    let (printed_sent, printed_received) = printed_usage(done, direction);
    assert!(
        (printed_sent - sent).abs() <= 0.051 && (printed_received - received).abs() <= 0.051,
        "{direction}: printed sent {printed_sent} s, received {printed_received} s; the fake got \
         {sent:.3} s and sent {received:.3} s:\n{done}"
    );
}

fn is_loud(frame: &Frame) -> bool {
    frame.rms >= analysis::LOUD_RMS
}

/// Frames the fake received `from..to` seconds after `t0`.
fn frames_in(session: &Session, t0: Duration, from: f64, to: f64) -> Vec<&Frame> {
    session
        .frames
        .iter()
        .filter(|f| f.t >= t0 + secs(from) && f.t < t0 + secs(to))
        .collect()
}

/// In the steady window `from..to` the session received only loud frames carrying
/// `BANDS[band]`, about the window's length in samples (within two frames of 100 ms).
#[track_caller]
fn assert_fed(session: &Session, t0: Duration, (from, to): (f64, f64), band: usize) {
    let frames = frames_in(session, t0, from, to);
    let samples: usize = frames.iter().map(|f| f.samples).sum();
    let expected = (to - from) * 16_000.0;
    assert!(
        (samples as f64 - expected).abs() <= 3_200.0,
        "{} Hz window {from}..{to} s: {samples} samples, expected {expected}",
        BANDS[band]
    );
    assert!(
        frames
            .iter()
            .all(|f| is_loud(f) && f.levels[band] >= analysis::PRESENT_MIN),
        "{} Hz window {from}..{to} s: a frame is quiet or lacks the band",
        BANDS[band]
    );
}

/// In `from..to` the session received no loud frame.
#[track_caller]
fn assert_not_fed(session: &Session, t0: Duration, (from, to): (f64, f64)) {
    let loud = frames_in(session, t0, from, to)
        .into_iter()
        .filter(|f| is_loud(f))
        .count();
    assert_eq!(
        loud, 0,
        "session {} got loud frames in {from}..{to} s",
        session.n
    );
}

/// The band the session was not fed stayed below the ceiling in every frame.
#[track_caller]
fn assert_band_absent(session: &Session, band: usize) {
    assert!(
        session
            .frames
            .iter()
            .all(|f| f.levels[band] < analysis::ABSENT_MAX),
        "session {} received {} Hz",
        session.n,
        BANDS[band]
    );
}

/// The gate's threshold, -50 dBFS (the default): a chunk is loud for `lt` above it. The
/// fake's own loudness (`analysis::LOUD_RMS`) is higher, so it calls the edge chunks of a
/// tone quiet.
const GATE_RMS: f64 = 0.003_162;

/// What one utterance looked like to `lt`'s gate: quiet frames before the first loud one
/// (pre-roll), loud frames, quiet frames after the last loud one (hangover).
fn utterance(frames: &[&Frame]) -> Option<(usize, usize, usize)> {
    let loud = |f: &&Frame| f.rms > GATE_RMS;
    let first = frames.iter().position(&loud)?;
    let last = frames.iter().rposition(loud)?;
    Some((first, last - first + 1, frames.len() - 1 - last))
}

/// Each stream end of `session` closes one utterance of a tone of `tone_secs`: 300 ms of
/// pre-roll, the tone, then 1 s of hangover (core `translation-session`: "Energy gate",
/// "Hangover and end of utterance"); nothing is sent after the last stream end.
fn tone_utterances(session: &Session, tone_secs: usize) -> Result<(), String> {
    let mut rest: &[Frame] = &session.frames;
    for (i, end) in session.stream_ends.iter().enumerate() {
        let cut = rest.iter().take_while(|f| f.t < *end).count();
        let (frames, after) = rest.split_at(cut);
        let frames: Vec<&Frame> = frames.iter().collect();
        let (pre_roll, loud, hangover) =
            utterance(&frames).ok_or("an utterance without a loud frame")?;
        // A tone not aligned to the 100 ms chunks touches one or two more of them.
        if pre_roll != 3 || !(tone_secs * 10..=tone_secs * 10 + 2).contains(&loud) || hangover != 10
        {
            return Err(format!(
                "session {} utterance {i}: pre-roll {pre_roll} (expected 3), loud {loud}, \
                 hangover {hangover} (expected 10) frames; frames (ms since the first, rms): {:?}",
                session.n,
                frames
                    .iter()
                    .map(|f| ((f.t - frames[0].t).as_millis(), (f.rms * 1000.0).round()))
                    .collect::<Vec<_>>()
            ));
        }
        rest = after;
    }
    if rest.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "session {}: frames after the last stream end",
            session.n
        ))
    }
}

/// An output of the duplex run: one loud span per answer phase (`phases`, seconds after `t`
/// in which the session's answers were sent), each carrying `band` for at least the answer
/// length the fake sent minus a latency tolerance of 300 ms; the other direction's band and
/// both input bands absent in them; silence between them and in the silent phase (from 21 s).
#[track_caller]
fn check_output(
    name: &str,
    recording: &Recording,
    session: &Session,
    t: Duration,
    phases: [(f64, f64); 2],
    (band, other): (f64, f64),
) {
    let tolerance = 0.3;
    let spans = recording.loud_spans(0.2);
    assert_eq!(spans.len(), 2, "{name}: one answer per phase: {spans:?}");
    let margin = Duration::from_millis(200);
    let mut quiet_from = t;
    for (span, (from, to)) in spans.iter().zip(phases) {
        let sent: f64 = session
            .answers
            .iter()
            .filter(|a| a.t >= t + secs(from) && a.t < t + secs(to))
            .map(|a| a.samples as f64 / 24_000.0)
            .sum();
        let played = (span.end - span.start).as_secs_f64();
        assert!(
            played >= sent - tolerance,
            "{name}: played {played:.2} s of {sent:.2} s"
        );
        recording
            .check_bands(
                span.start + margin,
                span.end - margin,
                &[band],
                &[other, 300.0, 600.0],
            )
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        // Outside the answers nothing plays, whatever the other direction does.
        recording
            .check_silent(quiet_from, span.start - margin)
            .unwrap_or_else(|e| panic!("{name}, before the answer at {:?}: {e}", span.start));
        quiet_from = span.end + margin;
    }
    // The silent phase, from 21 s to the end of the stimulus.
    recording
        .check_silent(quiet_from, t + secs(27.0))
        .unwrap_or_else(|e| panic!("{name}, silent phase: {e}"));
}

fn tone_wav(sb: &Sandbox, name: &str, signal: &Signal) -> std::path::PathBuf {
    let path = sb.path(&format!("tmp/{name}.wav"));
    signal.write_wav(&path);
    path
}

/// What the steps share: the sandbox with its services and the dummy key values.
struct Journey {
    // Fields drop in declaration order: the fake and the audio server go before the keyring
    // and the sandbox.
    fake: Fake,
    audio: AudioServer,
    _keyring: Keyring,
    sb: Sandbox,
    /// Values of `paid`, `free`, `e2e_env`, `e2e_stored`.
    values: [String; 4],
    /// Endpoints of the empty server (its own placeholder sink, if any).
    baseline: Vec<String>,
    /// Module indexes of the test sinks `e2e_out` and `call_out`.
    test_sinks: Vec<u64>,
}

/// Part 1: devices.
fn devices(j: &mut Journey) {
    let Journey {
        sb,
        audio,
        test_sinks,
        ..
    } = j;
    for args in [
        &["devices", "add-speaker", "e2e_in"][..],
        &["devices", "add-speaker", "mic", "--description", "Test Mic"],
        &["devices", "add-speaker", "call_in"],
        &["devices", "add-mic", "vmic", "--description", "Virtual Mic"],
    ] {
        let done = sb.lt(args).run();
        done.expect_code(0);
        assert!(done.output().is_empty(), "{done}");
    }
    *test_sinks = vec![
        audio.load_null_sink("e2e_out"),
        audio.load_null_sink("call_out"),
    ];
    let devices = sb.lt(&["devices", "list"]).run();
    devices.expect_code(0);
    for line in [
        "e2e_in  speaker  \"e2e_in\"  present",
        "mic  speaker  \"Test Mic\"  present",
        "vmic  mic  \"Virtual Mic\"  present",
        "vmic_play  sink  ",
        "(managed: vmic)",
    ] {
        assert!(devices.stdout.contains(line), "`{line}`:\n{devices}");
    }
    let config = text(sb, lt_e2e::CONFIG);
    for id in ["e2e_in", "mic", "call_in", "vmic"] {
        assert!(
            config.contains(&format!("id = \"{id}\"")),
            "{id}:\n{}",
            sb.mask(&config)
        );
    }
}

/// Names of the keys in `bindings` that carry an approved loopback endpoint.
fn approved_keys(bindings: &str) -> Vec<&str> {
    bindings
        .split("[[bindings]]")
        .skip(1)
        .filter(|block| block.contains("127.0.0.1"))
        .filter_map(|block| {
            block
                .lines()
                .find_map(|l| l.strip_prefix("key = \""))
                .and_then(|l| l.strip_suffix('"'))
        })
        .collect()
}

/// Part 1: an env key and a stored key, the provider endpoint to the fake, approvals, `keys check`.
fn keys(j: &Journey) {
    let Journey { sb, fake, .. } = j;
    let [paid, free, env, stored] = &j.values;
    sb.lt(&[
        "keys",
        "add",
        "e2e_env",
        "--tier",
        "paid",
        "--env",
        "E2E_ENV_KEY",
    ])
    .stdin("\n")
    .run()
    .expect_code(0);
    sb.lt(&["keys", "add", "e2e_stored", "--tier", "free"])
        .stdin(&format!("{stored}\n"))
        .run()
        .expect_code(0);
    let keys = sb.lt(&["keys", "list"]).run();
    keys.expect_code(0);
    expect_line(&keys, "paid ", &["from $GEMINI_API_KEY", "paid"]);
    expect_line(&keys, "free ", &["from $GEMINI_API_KEY_FREE", "free"]);
    expect_line(
        &keys,
        "e2e_env ",
        &["paid", "from $E2E_ENV_KEY", "env_var E2E_ENV_KEY"],
    );
    expect_line(&keys, "e2e_stored ", &["free", "stored ("]);
    assert!(!keys.stdout.contains("NOT APPROVED"), "{keys}");
    for value in [&paid, &free, &env, &stored] {
        let files = text(sb, lt_e2e::CONFIG) + &text(sb, lt_e2e::BINDINGS);
        assert!(!files.contains(value.as_str()), "a key value is in a file");
    }

    sb.set_endpoint(&fake.endpoint());
    let keys = sb.lt(&["keys", "list"]).run();
    for name in ["paid ", "free ", "e2e_env ", "e2e_stored "] {
        expect_line(&keys, name, &["NOT APPROVED"]);
    }
    let mut approved = Vec::new();
    for name in ["paid", "free", "e2e_env", "e2e_stored"] {
        let done = sb.lt(&["keys", "approve", name]).run();
        done.expect_code(0);
        assert!(done.output().is_empty(), "{done}");
        // Exactly the keys approved so far carry the endpoint; the others stay blocked.
        approved.push(name);
        let bindings = text(sb, lt_e2e::BINDINGS);
        let mut with_approval = approved_keys(&bindings);
        with_approval.sort_unstable();
        let mut expected = approved.clone();
        expected.sort_unstable();
        assert_eq!(
            with_approval,
            expected,
            "after approving {name}:\n{}",
            sb.mask(&bindings)
        );
        let keys = sb.lt(&["keys", "list"]).run();
        for blocked in ["paid", "free", "e2e_env", "e2e_stored"]
            .into_iter()
            .filter(|k| !approved.contains(k))
        {
            expect_line(&keys, &format!("{blocked} "), &["NOT APPROVED"]);
        }
        assert_eq!(
            keys.stdout.matches("NOT APPROVED").count(),
            4 - approved.len(),
            "after approving {name}:\n{keys}"
        );
    }
    let keys = sb.lt(&["keys", "list"]).run();
    assert!(!keys.stdout.contains("NOT APPROVED"), "{keys}");
    let check = sb.lt(&["keys", "check"]).run();
    check.expect_code(0);
    let expected = [
        "paid: valid",
        "free: valid",
        "e2e_env: valid",
        "e2e_stored: valid",
    ];
    assert_eq!(crate::keys::check_lines(&check), expected, "{check}");
    assert!(check.stderr.is_empty(), "no warning expected:\n{check}");
    let labels: Vec<_> = fake
        .sessions()
        .iter()
        .map(|s| s.key.clone().unwrap_or_default())
        .collect();
    assert_eq!(
        labels,
        ["paid", "free", "e2e_env", "e2e_stored"],
        "the check connects in the order of the list"
    );
}

/// Part 1: profiles `video` and `call` through the editor.
fn profiles(j: &Journey) {
    let Journey { sb, .. } = j;
    sb.edit_config(&format!("cat >> \"$1\" <<'EOF'\n{VIDEO_PROFILE}EOF"))
        .expect_code(0);
    sb.edit_config(&format!("cat >> \"$1\" <<'EOF'\n{CALL_PROFILE}EOF"))
        .expect_code(0);
    let profiles = sb.lt(&["profiles", "list"]).run();
    profiles.expect_code(0);
    expect_line(&profiles, "video ", &["e2e_in -> ru"]);
    expect_line(&profiles, "call ", &["mic -> en, call_in -> ru"]);
    let shown = sb.lt(&["profiles", "show", "call"]).run();
    shown.expect_code(0);
    for line in [
        "call_out: mic -> en (key e2e_stored)",
        "output: vmic",
        "call_in: call_in -> ru (key e2e_env)",
        "output: call_out",
        "close_after_silence_s 10",
    ] {
        assert!(shown.stdout.contains(line), "`{line}`:\n{shown}");
    }
    let config = text(sb, lt_e2e::CONFIG);
    assert!(config.contains("name = \"video\"") && config.contains("name = \"call\""));
}

/// Part 2: `lt run` without a name, the video run, `lt run` after it. Returns the verdict on
/// the framing of utterances, which the journey asserts last so that a deviation there does not
/// hide the later steps.
fn video_run(j: &Journey) -> Result<(), String> {
    let Journey {
        sb, audio, fake, ..
    } = j;
    // The four sessions of `keys check` come first.
    let checked = fake.sessions().len();
    let none = sb.lt(&["run"]).run();
    none.expect_code(2);
    assert!(none.stderr.contains("no default profile"), "{none}");
    assert!(
        none.stderr.contains("call") && none.stderr.contains("video"),
        "profiles listed:\n{none}"
    );

    let mut output = audio.record("e2e_out");
    output.wait_linked(5 * SECOND);
    let mut lt = sb.lt(&["run", "video"]).spawn();
    lt.wait_for_line("waiting for sound", 10 * SECOND);
    let wav = tone_wav(
        sb,
        "video",
        &Signal::new()
            .silence(3.0)
            .tone(300.0, 3.0)
            .silence(3.0)
            .tone(300.0, 3.0)
            .silence(15.0)
            .tone(300.0, 3.0)
            .silence(1.0),
    );
    let mut player = audio.play("e2e_in", &wav);
    let t0 = player.wait_linked(5 * SECOND);
    player.wait(60 * SECOND).expect_code(0);
    let sessions = fake.wait("the last tone to be answered", 30 * SECOND, |r| {
        let sessions = r.sessions.get(checked..)?;
        (sessions.len() == 2 && !sessions[1].turns_completed().is_empty())
            .then(|| sessions.to_vec())
    });
    let last_answer = sessions[1].answers.last().unwrap().t;
    output.wait_recorded(last_answer, last_answer + 2 * SECOND, 10 * SECOND);
    let interrupted = lt.interrupt();
    let done = lt.wait(10 * SECOND);
    done.expect_code(0);
    let recording = output.stop();
    let (first, second) = (&sessions[0], &sessions[1]);
    assert_eq!(first.stream_ends.len(), 2, "one stream end per pause");
    assert_eq!(second.stream_ends.len(), 1);
    assert!(
        first.opened > t0 + secs(3.0),
        "a session opened during the first silence"
    );
    let framing = tone_utterances(first, 3).and(tone_utterances(second, 3));
    // One stream end at the short pause: after the hangover, before the second utterance.
    let pause = first.stream_ends[0];
    let loud: Vec<_> = first.loud_frames().collect();
    assert!(loud.iter().any(|f| f.t < pause) && loud.iter().any(|f| f.t > pause));
    // Idle close 10 s after the last loud frame; a second session answers the last tone.
    let last_loud = loud.last().unwrap().t;
    let (closed, how) = first.ended.clone().expect("the first session ended");
    let idle = (closed - last_loud).as_secs_f64();
    assert!(
        (9.0..=11.0).contains(&idle),
        "idle close after {idle:.1} s ({how:?})"
    );
    assert!(
        second.opened > closed,
        "the second session opened after the first closed"
    );
    // The output: 440 Hz only while answers play.
    let spans = recording.loud_spans(0.2);
    assert_eq!(spans.len(), 3, "three answers: {spans:?}");
    let margin = Duration::from_millis(200);
    let mut from = t0;
    for answer in &spans {
        let length = (answer.end - answer.start).as_secs_f64();
        assert!((2.7..=3.5).contains(&length), "answer plays {length:.2} s");
        recording.check_silent(from, answer.start - margin).unwrap();
        recording
            .check_bands(
                answer.start + margin,
                answer.end - margin,
                &[440.0],
                &[880.0, 660.0, 300.0],
            )
            .unwrap();
        from = answer.end + margin;
    }
    recording
        .check_silent(from, interrupted.min(from + SECOND))
        .unwrap();
    for text in ["heard: utterance", "said: ru utterance", "usage:"] {
        assert!(done.stdout.contains(text), "`{text}`:\n{done}");
    }
    assert_usage_matches(&done, "tv", &[first, second]);

    start_and_stop(sb, &["run"], "profile `video`");
    framing
}

/// Part 3: the duplex run.
fn duplex_run(j: &Journey) {
    let Journey {
        sb, audio, fake, ..
    } = j;
    let checked = fake.sessions().len();
    let mut vmic = audio.record("vmic");
    let mut call_out = audio.record("call_out");
    vmic.wait_linked(5 * SECOND);
    call_out.wait_linked(5 * SECOND);
    let mut lt = sb.lt(&["run", "call"]).spawn();
    lt.wait_for_line("call_out waiting for sound", 10 * SECOND);
    lt.wait_for_line("call_in waiting for sound", 10 * SECOND);
    // Phases: A only 1-4 s, B only 7-9 s, both 12-16 s (A) and 12.5-15 s (B), silence from
    // 21 s to the end at 27 s. Different lengths for A and B.
    let a_wav = tone_wav(
        sb,
        "a",
        &Signal::new()
            .silence(1.0)
            .tone(300.0, 3.0)
            .silence(8.0)
            .tone(300.0, 4.0)
            .silence(11.0),
    );
    let b_wav = tone_wav(
        sb,
        "b",
        &Signal::new()
            .silence(7.0)
            .tone(600.0, 2.0)
            .silence(3.5)
            .tone(600.0, 2.5)
            .silence(12.0),
    );
    let mut player_a = audio.play("mic", &a_wav);
    let mut player_b = audio.play("call_in", &b_wav);
    let (ta, tb) = (
        player_a.wait_linked(5 * SECOND),
        player_b.wait_linked(5 * SECOND),
    );
    player_a.wait(60 * SECOND).expect_code(0);
    player_b.wait(60 * SECOND).expect_code(0);
    let end = ta.max(tb) + secs(27.0);
    vmic.wait_recorded(end - SECOND, end, 10 * SECOND);
    call_out.wait_recorded(end - SECOND, end, 10 * SECOND);
    lt.interrupt();
    let done = lt.wait(10 * SECOND);
    done.expect_code(0);
    let (vmic, call_out) = (vmic.stop(), call_out.stop());
    let sessions = fake.sessions().split_off(checked);
    let of = |target: &str| -> &Session {
        let mut found = sessions.iter().filter(|s| s.target == target);
        let one = found
            .next()
            .unwrap_or_else(|| panic!("no session for {target}"));
        assert!(found.next().is_none(), "two sessions for {target}");
        one
    };
    let (a, b) = (of("en"), of("ru"));
    assert_eq!(a.key.as_deref(), Some("e2e_stored"));
    assert_eq!(b.key.as_deref(), Some("e2e_env"));
    // Steady windows: the fed direction got its band, the other none or quiet frames.
    assert_fed(a, ta, (1.5, 3.5), 0);
    assert_not_fed(b, tb, (1.0, 4.0));
    assert_fed(b, tb, (7.5, 8.5), 1);
    assert_not_fed(a, ta, (7.0, 9.0));
    assert_fed(a, ta, (12.5, 15.5), 0);
    assert_fed(b, tb, (13.0, 14.5), 1);
    assert_not_fed(a, ta, (21.0, 27.0));
    assert_not_fed(b, tb, (21.0, 27.0));
    assert_band_absent(a, 1);
    assert_band_absent(b, 0);
    check_output(
        "vmic",
        &vmic,
        a,
        ta,
        [(1.0, 6.0), (11.0, 20.0)],
        (880.0, 440.0),
    );
    check_output(
        "call_out",
        &call_out,
        b,
        tb,
        [(7.0, 11.0), (12.0, 20.0)],
        (440.0, 880.0),
    );
    // Totals per direction against the fake's PCM.
    assert_usage_matches(&done, "call_out", &[a]);
    assert_usage_matches(&done, "call_in", &[b]);
}

/// Part 4: ad-hoc run, last profile, rename, deletion, cleanup.
fn last_profile_and_cleanup(j: &Journey) {
    let Journey { sb, audio, .. } = j;
    let adhoc = start_and_stop(
        sb,
        &[
            "run",
            "--input",
            "e2e_in",
            "--language",
            "ru",
            "--key",
            "paid",
            "--output",
            "e2e_out",
        ],
        "ad-hoc",
    );
    assert!(adhoc.stdout.contains("usage:"), "{adhoc}");
    start_and_stop(sb, &["run"], "profile `call`");
    // Rename follows: `video` ran last, then was renamed.
    start_and_stop(sb, &["run", "video"], "profile `video`");
    sb.lt(&["profiles", "rename", "video", "film"])
        .run()
        .expect_code(0);
    let shown = sb.lt(&["profiles", "list"]).run();
    assert!(
        shown.stdout.contains("film ") && !shown.stdout.contains("video "),
        "{shown}"
    );
    start_and_stop(sb, &["run"], "profile `film`");
    // Delete all profiles: no default profile any more.
    for name in ["film", "call"] {
        sb.lt(&["profiles", "delete", name]).run().expect_code(0);
    }
    let none = sb.lt(&["run"]).run();
    none.expect_code(2);
    assert!(none.stderr.contains("no default profile"), "{none}");
    assert!(none.stderr.contains("no profiles yet"), "{none}");

    for name in ["e2e_env", "e2e_stored", "paid", "free"] {
        sb.lt(&["keys", "remove", name]).run().expect_code(0);
    }
    for id in ["e2e_in", "mic", "call_in", "vmic"] {
        sb.lt(&["devices", "remove", id]).run().expect_code(0);
    }
    for index in &j.test_sinks {
        audio.unload_module(*index);
    }
    let config = text(sb, lt_e2e::CONFIG);
    for gone in ["[[devices]]", "[[profiles]]", "e2e_env", "e2e_stored"] {
        assert!(
            !config.contains(gone),
            "`{gone}` left in the config:\n{}",
            sb.mask(&config)
        );
    }
    let snapshot = sb.snapshot(audio);
    assert_eq!(snapshot.endpoints, j.baseline, "endpoints left");
    let keys = sb.lt(&["keys", "list"]).run();
    assert!(keys.stdout.contains("no keys"), "{keys}");
    let devices = sb.lt(&["devices", "list"]).run();
    assert!(devices.stdout.contains("no devices"), "{devices}");
}

#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn user_journey_from_empty_to_empty() {
    let mut sb = sandbox();
    let keyring = Keyring::start(&mut sb);
    let audio = AudioServer::start(&sb);
    let values = ["paid", "free", "e2e_env", "e2e_stored"].map(|label| sb.dummy_key(label));
    let [paid, free, env, stored] = &values;
    sb.set_env("GEMINI_API_KEY", paid);
    sb.set_env("GEMINI_API_KEY_FREE", free);
    sb.set_env("E2E_ENV_KEY", env);
    let fake = Fake::start(
        Script::default()
            .bands(&BANDS)
            .key("paid", paid)
            .key("free", free)
            .key("e2e_env", env)
            .key("e2e_stored", stored),
    );
    let baseline = sb.snapshot(&audio).endpoints;
    let mut journey = Journey {
        baseline,
        fake,
        audio,
        _keyring: keyring,
        sb,
        values,
        test_sinks: Vec::new(),
    };
    devices(&mut journey);
    keys(&journey);
    profiles(&journey);
    let framing = video_run(&journey);
    duplex_run(&journey);
    last_profile_and_cleanup(&journey);
    framing.unwrap_or_else(|e| panic!("{e}"));
}
