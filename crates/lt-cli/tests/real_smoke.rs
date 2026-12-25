//! Opt-in smoke against the real provider: protocol compatibility only, behavior is covered
//! by the local suite. Never part of `scripts/e2e`; it needs the network and a real key.
//!
//! ```sh
//! cargo build -p lt-e2e --bin lt-e2e-probe
//! LT_E2E_REAL_SMOKE=yes LT_E2E_REAL_KEY_VAR=<variable holding the key> \
//!   LT_E2E_PROBE=$PWD/target/debug/lt-e2e-probe \
//!   cargo test -p lt-cli --test real_smoke -- --ignored --exact smoke --nocapture
//! ```
//!
//! The key is read from the named variable and passed only to `lt`. Audio runs on a private
//! PipeWire under a temp dir, as in the suite; the speech sample is synthesized by
//! `espeak-ng` from a public-domain text, so no recording is kept in the repository.

#![cfg(target_os = "linux")]

use std::path::PathBuf;
use std::time::Duration;

use lt_e2e::{AudioServer, FirstSignal, Input, Sandbox, wait_until};

const SECOND: Duration = Duration::from_secs(1);

/// The opening of the Gettysburg Address (public domain).
const SPEECH: &str = "Four score and seven years ago our fathers brought forth on this \
continent a new nation, conceived in liberty, and dedicated to the proposition that all \
men are created equal.";

const PROFILE: &str = r#"
[[profiles]]
name = "smoke"
[[profiles.directions]]
id = "smoke"
input = "e2e_in"
target_language = "ru"
key = "paid"
output = "e2e_out"
"#;

/// Removes the smoke's temp dir when the test ends, after the sandbox.
struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
#[ignore = "real-key smoke: needs LT_E2E_REAL_SMOKE=yes and a real key, see the file header"]
fn smoke() {
    if std::env::var("LT_E2E_REAL_SMOKE").as_deref() != Ok("yes") {
        eprintln!("real-key smoke not run: LT_E2E_REAL_SMOKE is not `yes`");
        return;
    }
    let var = std::env::var("LT_E2E_REAL_KEY_VAR")
        .expect("LT_E2E_REAL_KEY_VAR names the variable holding the key");
    let key = std::env::var(&var).unwrap_or_default();
    assert!(!key.trim().is_empty(), "`{var}` holds no key");

    let base = TempDir(std::env::temp_dir().join(format!("lt-real-smoke-{}", std::process::id())));
    let mut sb = Sandbox::outside_namespaces(env!("CARGO_BIN_EXE_lt"), &base.0);
    sb.mask_secret(key.trim(), "real key");

    let wav = sb.path("tmp/speech.wav");
    let mut espeak = sb.command("espeak-ng");
    espeak.arg("-w").arg(&wav).arg(SPEECH);
    sb.spawn("espeak-ng", espeak, FirstSignal::Terminate, Input::Null)
        .wait(30 * SECOND)
        .expect_code(0);

    let audio = AudioServer::start(&sb);
    sb.lt(&["devices", "add-speaker", "e2e_in"])
        .run()
        .expect_code(0);
    audio.load_null_sink("e2e_out");
    sb.edit_config(&format!("cat >> \"$1\" <<'EOF'\n{PROFILE}EOF"))
        .expect_code(0);
    // Set after the audio server started, so only `lt` gets the key.
    sb.set_env("GEMINI_API_KEY", key.trim());

    let mut output = audio.record("e2e_out");
    output.wait_linked(5 * SECOND);
    let mut lt = sb.lt(&["run", "smoke"]).spawn();
    lt.wait_for_line("waiting for sound", 10 * SECOND);
    let mut player = audio.play("e2e_in", &wav);
    player.wait_linked(5 * SECOND);
    player.wait(60 * SECOND).expect_code(0);
    lt.wait_for_line("said:", 60 * SECOND);
    let answer = wait_until("translated speech on the output", 60 * SECOND, || {
        output.recording().loud_spans(0.5).first().cloned()
    });
    // Let the answer finish before stopping.
    wait_until("the answer to end", 60 * SECOND, || {
        let rec = output.recording();
        let last = rec.loud_spans(0.5).last()?.end;
        (lt_e2e::mono() > last + 3 * SECOND).then_some(())
    });
    lt.interrupt();
    let done = lt.wait(10 * SECOND);
    done.expect_code(0);
    output.stop();
    assert!(answer.end > answer.start, "no translated audio");
    for text in ["heard:", "said:", "usage:"] {
        assert!(done.stdout.contains(text), "`{text}` missing:\n{done}");
    }
}
