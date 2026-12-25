//! End-to-end harness for the `lt` binary (dev-dependency only).
//!
//! Every test builds a [`Sandbox`]: a temp root with its own `HOME`, XDG directories, `TMPDIR`
//! and a cleared environment, checked to run inside the namespaces of `scripts/e2e` (loopback
//! only, own PID namespace). On top of it a test starts what it needs:
//!
//! - [`AudioServer`]: a private PipeWire + WirePlumber + pipewire-pulse with a registry
//!   observer ([`graph`]), test sinks, players ([`AudioServer::play`]) and recorders
//!   ([`AudioServer::record`]);
//! - [`Keyring`]: a private session bus with an unlocked GNOME Keyring;
//! - [`Fake`]: a scriptable Gemini Live server on loopback ([`fake`]);
//! - `lt` itself through [`Sandbox::lt`].
//!
//! Audio stimuli are built with [`Signal`] and checked with [`analysis`]; every timestamp
//! (process output, fake records, recordings, graph events, `pactl` shim calls) is on one
//! clock, [`mono`].
//!
//! Declare the sandbox first so it is dropped last: dropping stops every process in reverse
//! start order and fails the test when one had to be killed.
//!
//! A test reads as the user's steps: configuration goes through `lt` itself
//! ([`Sandbox::edit_config`], [`Sandbox::set_endpoint`]) and approvals stay explicit
//! `lt keys approve` calls. Waits are for observed states, never fixed sleeps: output lines
//! ([`Proc::wait_for_line`]), fake records ([`Fake::wait`]), links ([`Player::wait_linked`],
//! [`Recorder::wait_linked`]) and recorded time ([`Recorder::wait_recorded`]).
//!
//! ```no_run
//! # #[cfg(target_os = "linux")] {
//! use std::time::Duration;
//! use lt_e2e::{AudioServer, Fake, Sandbox, Script, Signal};
//!
//! const SECOND: Duration = Duration::from_secs(1);
//! # let lt_binary = "lt";
//! // In `crates/lt-cli/tests/e2e`: `crate::sandbox()`, which passes `env!("CARGO_BIN_EXE_lt")`.
//! let mut sb = Sandbox::new(lt_binary);
//! let audio = AudioServer::start(&sb);
//! let key = sb.dummy_key("paid");
//! sb.set_env("GEMINI_API_KEY", &key);
//! let fake = Fake::start(Script::default().key("paid", &key));
//! sb.lt(&["devices", "add-speaker", "e2e_in"]).run().expect_code(0);
//! audio.load_null_sink("e2e_out");
//! sb.set_endpoint(&fake.endpoint());
//! sb.lt(&["keys", "approve", "paid"]).run().expect_code(0);
//!
//! let mut output = audio.record("e2e_out");
//! output.wait_linked(5 * SECOND);
//! let mut lt = sb
//!     .lt(&["run", "--input", "e2e_in", "--language", "ru", "--key", "paid", "--output", "e2e_out"])
//!     .spawn();
//! lt.wait_for_line("waiting for sound", 10 * SECOND);
//! let wav = sb.path("tmp/tone.wav");
//! Signal::new().silence(1.0).tone(300.0, 2.0).silence(1.0).write_wav(&wav);
//! let mut player = audio.play("e2e_in", &wav);
//! player.wait_linked(5 * SECOND);
//! player.wait(10 * SECOND).expect_code(0);
//! let session = fake.wait("the answer", 10 * SECOND, |r| {
//!     let s = r.sessions.first()?;
//!     (!s.turns_completed().is_empty()).then(|| s.clone())
//! });
//! let sent = lt.interrupt();
//! lt.wait(10 * SECOND).expect_code(0);
//! output.wait_recorded(sent, sent + SECOND, 5 * SECOND);
//! output.stop().check_silent(sent + SECOND / 5, sent + SECOND).unwrap();
//! # let _ = session;
//! # }
//! ```

#![cfg(target_os = "linux")]

pub mod analysis;
mod audio;
pub mod fake;
pub mod graph;
mod keyring;
mod proc;
mod recording;
mod sandbox;
pub mod shim;
mod signal;

use std::time::{Duration, Instant};

pub use audio::{AudioServer, PassthroughStream, Player, Recorder, StreamKind};
pub use fake::{Behavior, Fake, Script};
pub use keyring::Keyring;
pub use proc::{Done, FirstSignal, Input, Line, Proc};
pub use recording::Recording;
pub use sandbox::{BINDINGS, CONFIG, LEASE_DIR, LtCmd, PERSISTENCE, Sandbox, Snapshot};
pub use signal::{RATE, Signal, slot_sequence};

/// `CLOCK_MONOTONIC` now: the one timeline of the harness, the fake provider, the `pactl`
/// shim and `lt-e2e-probe`.
pub fn mono() -> Duration {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}

/// Polls `check` every 20 ms until it returns `Some`; fails the test after `timeout`
/// naming `what`.
#[track_caller]
pub fn wait_until<T>(what: &str, timeout: Duration, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = check() {
            return value;
        }
        assert!(
            Instant::now() < deadline,
            "timed out after {timeout:?} waiting for {what}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}
