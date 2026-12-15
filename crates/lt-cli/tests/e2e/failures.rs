//! Fatal provider errors in a duplex run.
//!
//! A fatal error on one direction stops the whole profile: the other direction's queued
//! audio is dropped at once, `lt` exits 1 naming the direction and the key, and nothing
//! connects again.

use std::time::Duration;

use lt_e2e::fake::{Behavior, Script};
use lt_e2e::{AudioServer, Fake, Sandbox, Signal};

use crate::{MARKER, sandbox};

const SECOND: Duration = Duration::from_secs(1);

/// A from sink `e2e_a` to `en` with key `paid` into `out_a`, B from `e2e_b` to `ru` with key
/// `free` into `out_b`.
const DUPLEX_PROFILE: &str = r#"
[[profiles]]
name = "duplex"
[[profiles.directions]]
input = "e2e_a"
target_language = "en"
key = "paid"
output = "out_a"
close_after_silence_s = 10
[[profiles.directions]]
input = "e2e_b"
target_language = "ru"
key = "free"
output = "out_b"
close_after_silence_s = 10
"#;

/// Audio server with managed sinks `e2e_a` and `e2e_b`, test sinks `out_a` and `out_b`, keys
/// `paid` and `free` (default env variables, distinct dummies) approved for a fake running
/// `script`, and profile `duplex`.
fn duplex(sb: &mut Sandbox, script: Script) -> (AudioServer, Fake) {
    let audio = AudioServer::start(sb);
    let (paid, free) = (sb.dummy_key("paid"), sb.dummy_key("free"));
    sb.set_env("GEMINI_API_KEY", &paid);
    sb.set_env("GEMINI_API_KEY_FREE", &free);
    let fake = Fake::start(script.key("paid", &paid).key("free", &free));
    for sink in ["e2e_a", "e2e_b"] {
        sb.lt(&["devices", "add-speaker", sink])
            .run()
            .expect_code(0);
    }
    for sink in ["out_a", "out_b"] {
        audio.load_null_sink(sink);
    }
    sb.set_endpoint(&fake.endpoint());
    for key in ["paid", "free"] {
        sb.lt(&["keys", "approve", key]).run().expect_code(0);
    }
    sb.edit_config(&format!("cat >> \"$1\" <<'EOF'\n{DUPLEX_PROFILE}EOF"))
        .expect_code(0);
    (audio, fake)
}

/// A rejected key, denied permission or a configuration error of B while A plays a marked 5 s
/// answer with over 1 s left: both directions stop, A is silent within 200 ms of the error,
/// `lt` exits 1 naming B and its key, nothing connects again and the summary is printed.
#[test]
#[ignore = "end-to-end: run with scripts/e2e"]
fn fatal_error_of_one_direction_stops_both_at_once() {
    // (what the fake does to B, the error's kind, what the service said)
    let rows = [
        (Behavior::RejectKey, "invalid key", "API key not valid"),
        (
            Behavior::DenyPermission,
            "permission denied",
            "does not have permission",
        ),
        (
            Behavior::BadConfig,
            "model or configuration error",
            "invalid argument",
        ),
    ];
    for (fault, kind, text) in rows {
        let mut sb = sandbox();
        let script = Script::default().session(move |s| match s.target.as_str() {
            "en" => Behavior::Burst {
                secs: 5.0,
                marker: Some(MARKER),
            },
            _ => fault.clone(),
        });
        let (audio, fake) = duplex(&mut sb, script);
        let mut out_a = audio.record("out_a");
        out_a.wait_linked(5 * SECOND);
        let mut lt = sb.lt(&["run", "duplex"]).spawn();
        lt.wait_for_line("B waiting for sound", 10 * SECOND);

        // A speaks; its 5 s answer starts playing.
        let wav = |name: &str, signal: &Signal| {
            let path = sb.path(&format!("tmp/{name}.wav"));
            signal.write_wav(&path);
            path
        };
        let a = wav(
            "a",
            &Signal::new().silence(0.5).tone(300.0, 1.0).silence(1.5),
        );
        let mut player_a = audio.play("e2e_a", &a);
        player_a.wait_linked(5 * SECOND);
        player_a.wait(10 * SECOND).expect_code(0);
        let marker_from = crate::wait_marker_audible(&out_a, 10 * SECOND);
        // Sound for B makes its session fail.
        let b = wav("b", &Signal::new().silence(0.3).tone(600.0, 1.0));
        let player_b = audio.play("e2e_b", &b);
        player_b.wait_linked(5 * SECOND);
        let failed = fake.wait("the failure of B's session", 10 * SECOND, |r| {
            let s = r.sessions.iter().find(|s| s.target == "ru")?;
            s.errors()
                .first()
                .map(|e| e.0)
                .or_else(|| s.ended.as_ref().map(|e| e.0))
        });
        assert!(
            marker_from + 5 * SECOND > failed + SECOND,
            "less than 1 s of A's answer was left at the error"
        );
        let done = lt.wait(10 * SECOND);
        done.expect_code(1);
        let ms = Duration::from_millis;
        out_a.wait_recorded(failed, failed + SECOND + ms(200), 5 * SECOND);
        let recording = out_a.stop();
        recording
            .check_bands(failed - ms(300), failed - ms(50), &[MARKER], &[])
            .unwrap_or_else(|e| panic!("{text}: A was not playing at the error: {e}"));
        recording
            .check_silent(failed + ms(200), failed + SECOND)
            .unwrap_or_else(|e| panic!("{text}: A still plays 200 ms after the error: {e}"));

        let error = done
            .stderr
            .lines()
            .find(|l| l.contains("error:"))
            .unwrap_or_else(|| panic!("{text}: no error line:\n{done}"));
        assert!(
            error.contains("direction B (key `free`)")
                && error.contains(kind)
                && error.contains(text),
            "{text}: the error names direction B, its key, the kind `{kind}` and what happened:\n{done}"
        );
        let usage = crate::usage_lines(&done);
        let who: Vec<_> = usage.iter().map(|u| u.0.as_str()).collect();
        assert_eq!(
            who,
            ["A (key paid)", "B (key free)"],
            "{text}: summary:\n{done}"
        );
        // A heard 1 s and answered for 5 s.
        assert!(usage[0].1 > 0.5 && usage[0].2 > 1.0, "{text}: {usage:?}");
        // One session per direction, nothing connected again.
        assert_eq!(fake.records().connections.len(), 2, "{text}");
        assert_eq!(fake.sessions().len(), 2, "{text}");
        drop(player_b);
    }
}
