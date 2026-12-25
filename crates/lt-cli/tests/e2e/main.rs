//! End-to-end tests of the `lt` binary on a private audio server with a fake provider.
//! Every test is `#[ignore]`: run them with `scripts/e2e`, which provides the namespaces,
//! the temp base and the probe binary (see `lt_e2e`).
//!
//! One module per requirement area. `harness` checks the harness itself; `fresh`,
//! `repeat`, `runs` and `stops` hold one example test per kind for further scenarios.

#![cfg(target_os = "linux")]
// Times are `CLOCK_MONOTONIC` on one timeline; an underflow means a broken test and may
// panic like any failed assertion.
#![allow(clippy::unchecked_time_subtraction)]

mod chain;
mod conflicts;
mod devices;
mod directions;
mod drafts;
mod endpoints;
mod failures;
mod fresh;
mod harness;
mod keys;
mod passthrough;
mod processes;
mod reconnect;
mod repeat;
mod runs;
mod setup;
mod stops;

use std::time::Duration;

use lt_e2e::{AudioServer, Done, Fake, Recorder, Sandbox, Script, analysis, wait_until};

/// A new sandbox for the `lt` binary of this package.
fn sandbox() -> Sandbox {
    Sandbox::new(env!("CARGO_BIN_EXE_lt"))
}

/// Profile `video`: managed sink `e2e_in` to `ru` with key `paid` into test sink `e2e_out`,
/// idle close 10 s. Appended to the draft by an editor script.
const VIDEO_PROFILE: &str = r#"
[[profiles]]
name = "video"
[[profiles.directions]]
id = "tv"
input = "e2e_in"
target_language = "ru"
key = "paid"
output = "e2e_out"
close_after_silence_s = 10
"#;

/// Common start of run tests: audio server, managed sink `e2e_in`, test sink `e2e_out`,
/// key `paid` with a dummy value (in `GEMINI_API_KEY`, known to the fake as `paid`), the
/// provider pointed at a fake running `script` with `paid` approved for it, and profile
/// `video`.
fn video(sb: &mut Sandbox, script: Script) -> (AudioServer, Fake) {
    video_with(sb, script, VIDEO_PROFILE)
}

/// [`video`] with another text for the profile (a variant of [`VIDEO_PROFILE`]).
fn video_with(sb: &mut Sandbox, script: Script, profile: &str) -> (AudioServer, Fake) {
    let audio = AudioServer::start(sb);
    let key = sb.dummy_key("paid");
    sb.set_env("GEMINI_API_KEY", &key);
    let fake = Fake::start(script.key("paid", &key));
    sb.lt(&["devices", "add-speaker", "e2e_in"])
        .run()
        .expect_code(0);
    audio.load_null_sink("e2e_out");
    sb.set_endpoint(&fake.endpoint());
    sb.lt(&["keys", "approve", "paid"]).run().expect_code(0);
    sb.edit_config(&format!("cat >> \"$1\" <<'EOF'\n{profile}EOF"))
        .expect_code(0);
    (audio, fake)
}

/// The frequency of the marker tone that answers carry in tests that need to tell them from
/// the input.
const MARKER: f64 = 1200.0;

/// Waits until the last loud stretch of what `recorder` hears has carried [`MARKER`] for its
/// first 0.5 s, and returns when that stretch began.
fn wait_marker_audible(recorder: &Recorder, timeout: Duration) -> Duration {
    wait_until("the marker to be audible", timeout, || {
        let rec = recorder.recording();
        let start = rec.loud_spans(0.1).last()?.start;
        let heard = rec.span(start, start + Duration::from_millis(500)).ok()?;
        analysis::check_bands(heard, lt_e2e::RATE, &[MARKER], &[])
            .is_ok()
            .then_some(start)
    })
}

/// The usage summary printed at the end of a run: per line `(direction and key as printed,
/// seconds sent, seconds received)`. Empty when there is no summary; a line that does not
/// have the printed form fails the test.
#[track_caller]
fn usage_lines(done: &Done) -> Vec<(String, f64, f64)> {
    let Some((_, summary)) = done.stdout.split_once("usage:\n") else {
        return Vec::new();
    };
    summary
        .lines()
        .take_while(|l| l.starts_with("  "))
        .map(|line| {
            let number = |after: &str| -> f64 {
                line.split_once(after)
                    .and_then(|(_, rest)| rest.split(" s").next())
                    .and_then(|n| n.parse().ok())
                    .unwrap_or_else(|| panic!("no `{after}` in `{}`:\n{done}", done.mask(line)))
            };
            let (who, _) = line.split_once(": sent ").expect("a usage line");
            (who.trim().to_owned(), number("sent "), number("received "))
        })
        .collect()
}
