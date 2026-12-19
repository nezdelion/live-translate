//! `pactl` and `pw-dump` shims at the front of `PATH` for fault injection.
//!
//! Each shim is a script running `lt-e2e-probe shim <dir> <tool> <args>`. It forwards to the
//! real tool only when the environment points at the test's own servers and the arguments
//! match the allowlist of calls `lt` and the harness make, logs every call
//! with its [`crate::mono`] time and the module index it produced or removed, and can fail
//! or hold the n-th call of an operation. Operations are the `pactl` subcommand
//! (`load-module`, `unload-module`, `info`, ...) or `pw-dump`.
//!
//! Every control is a marker file named after the operation and call number in the shim
//! directory: `fail-<op>-<n>`, `hold-<op>-<n>`, then `held-<op>-<n>` written by the call
//! and `release-<op>-<n>` written by the test.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{mono, wait_until};

/// Exit code of a refused call.
const REFUSED: i32 = 97;

#[derive(Serialize, Deserialize)]
struct Config {
    pulse_server: String,
    pipewire_runtime_dir: String,
    pipewire_remote: String,
    tools: BTreeMap<String, String>,
}

/// One logged shim call.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Call {
    /// Start time ([`crate::mono`]), nanoseconds.
    pub t: u64,
    /// End time, nanoseconds; `None` while running.
    pub end: Option<u64>,
    pub op: String,
    /// 1 for the first call of `op`.
    pub nth: u32,
    pub args: Vec<String>,
    /// Exit code; `None` while running.
    pub code: Option<i32>,
    /// The failure was injected by a rule.
    pub injected: bool,
    /// Module index loaded (`load-module`) or unloaded (`unload-module`).
    pub module: Option<u64>,
}

/// Control of a test's shim directory.
pub struct Shim {
    dir: PathBuf,
}

impl Shim {
    pub(crate) fn install(dir: &Path, probe: &Path, env: &BTreeMap<String, String>) {
        let config = Config {
            pulse_server: env["PULSE_SERVER"].clone(),
            pipewire_runtime_dir: env["PIPEWIRE_RUNTIME_DIR"].clone(),
            pipewire_remote: env["PIPEWIRE_REMOTE"].clone(),
            tools: ["pactl", "pw-dump"]
                .iter()
                .map(|t| {
                    (
                        (*t).to_owned(),
                        crate::sandbox::tool(t).display().to_string(),
                    )
                })
                .collect(),
        };
        fs::write(
            dir.join("shim.json"),
            serde_json::to_vec(&config).expect("json"),
        )
        .expect("shim config");
        for tool in ["pactl", "pw-dump"] {
            let path = dir.join(tool);
            fs::write(
                &path,
                format!(
                    "#!/bin/sh\nexec '{}' shim '{}' {tool} \"$@\"\n",
                    probe.display(),
                    dir.display()
                ),
            )
            .expect("shim script");
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("shim mode");
        }
    }

    pub(crate) fn new(dir: &Path) -> Shim {
        Shim {
            dir: dir.to_owned(),
        }
    }

    /// Makes the `nth` call of `op` fail without reaching the server.
    pub fn fail(&self, op: &str, nth: u32) {
        File::create(marker(&self.dir, "fail", op, nth)).expect("fail marker");
    }

    /// Makes the `nth` call of `op` wait before it runs until [`Shim::release`].
    pub fn hold(&self, op: &str, nth: u32) {
        File::create(marker(&self.dir, "hold", op, nth)).expect("hold marker");
    }

    /// Waits until the held `nth` call of `op` has started waiting.
    pub fn wait_held(&self, op: &str, nth: u32, timeout: Duration) {
        let held = marker(&self.dir, "held", op, nth);
        wait_until(&format!("shim call {op} #{nth} held"), timeout, || {
            held.exists().then_some(())
        });
    }

    /// Lets the held `nth` call of `op` continue.
    pub fn release(&self, op: &str, nth: u32) {
        File::create(marker(&self.dir, "release", op, nth)).expect("release marker");
    }

    /// How many calls of `op` started so far (the next one is `count + 1`).
    pub fn count(&self, op: &str) -> u32 {
        self.calls().iter().filter(|c| c.op == op).count() as u32
    }

    /// Every call so far, in start order.
    pub fn calls(&self) -> Vec<Call> {
        let mut calls: Vec<Call> = Vec::new();
        for line in fs::read_to_string(self.dir.join("calls.jsonl"))
            .unwrap_or_default()
            .lines()
        {
            let call: Call = serde_json::from_str(line).expect("shim log line");
            // An end record follows its start record with the same op and nth.
            match calls
                .iter_mut()
                .find(|c| c.op == call.op && c.nth == call.nth)
            {
                Some(started) => *started = call,
                None => calls.push(call),
            }
        }
        calls
    }
}

/// The control marker `<kind>-<op>-<nth>` in the shim directory.
fn marker(dir: &Path, kind: &str, op: &str, nth: u32) -> PathBuf {
    dir.join(format!("{kind}-{op}-{nth}"))
}

/// The shim itself (`lt-e2e-probe shim <dir> <tool> <args>`); returns the exit code.
pub fn main(dir: &Path, tool: &str, args: &[String]) -> i32 {
    let config: Config = serde_json::from_slice(&fs::read(dir.join("shim.json")).expect("config"))
        .expect("shim config");
    let env = |name| std::env::var(name).unwrap_or_default();
    let ours = match tool {
        "pactl" => env("PULSE_SERVER") == config.pulse_server,
        "pw-dump" => {
            env("PIPEWIRE_RUNTIME_DIR") == config.pipewire_runtime_dir
                && env("PIPEWIRE_REMOTE") == config.pipewire_remote
        }
        _ => false,
    };
    if !ours {
        eprintln!("e2e shim: refusing {tool}: the environment points at another server");
        return REFUSED;
    }
    if !allowed_args(tool, args) {
        eprintln!("e2e shim: refusing {tool}: arguments are not allowed: {args:?}");
        return REFUSED;
    }
    let op = if tool == "pactl" {
        pactl_op(args)
    } else {
        tool.to_owned()
    };
    let mut call = Call {
        t: nanos(),
        end: None,
        op: op.clone(),
        nth: 0,
        args: args.to_vec(),
        code: None,
        injected: false,
        module: None,
    };
    {
        let lock = File::create(dir.join("calls.lock")).expect("lock file");
        lock.lock().expect("lock");
        let log = fs::read_to_string(dir.join("calls.jsonl")).unwrap_or_default();
        call.nth = 1 + log
            .lines()
            .filter_map(|l| serde_json::from_str::<Call>(l).ok())
            .filter(|c| c.op == op && c.end.is_none())
            .count() as u32;
        append(dir, &call);
    }
    let marked = |kind| marker(dir, kind, &op, call.nth).exists();
    if marked("hold") {
        File::create(marker(dir, "held", &op, call.nth)).expect("held marker");
        while !marked("release") {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    if marked("fail") {
        eprintln!("Failure: injected by the e2e shim");
        call.injected = true;
        call.code = Some(1);
    } else {
        let output = Command::new(&config.tools[tool])
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::inherit())
            .output()
            .expect("real tool runs");
        let _ = std::io::stdout().write_all(&output.stdout);
        call.code = Some(output.status.code().unwrap_or(1));
        call.module = match op.as_str() {
            "load-module" => String::from_utf8_lossy(&output.stdout).trim().parse().ok(),
            "unload-module" => args.last().and_then(|a| a.parse().ok()),
            _ => None,
        };
    }
    call.end = Some(nanos());
    append(dir, &call);
    call.code.expect("set")
}

/// Extracts the `pactl` subcommand, skipping a leading `-f json` format option.
fn pactl_op(args: &[String]) -> String {
    let rest = match args {
        [f, fmt, tail @ ..] if f == "-f" && fmt == "json" => tail,
        _ => args,
    };
    rest.iter()
        .find(|a| !a.starts_with('-'))
        .cloned()
        .unwrap_or_default()
}

/// Allowlist of `pactl` and `pw-dump` invocations that `lt` and the harness make.
/// Rejecting all other forms (including any option flags or abbreviated options) ensures
/// arguments can never override the server from the environment.
fn allowed_args(tool: &str, args: &[String]) -> bool {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match (tool, args.as_slice()) {
        ("pw-dump", []) | ("pactl", ["info"]) => true,
        ("pactl", ["-f", "json", "list", kind]) => {
            matches!(*kind, "sink-inputs" | "source-outputs" | "modules")
        }
        ("pactl", ["load-module", module, rest @ ..]) => {
            !module.is_empty()
                && !module.starts_with('-')
                && !rest.is_empty()
                && rest.iter().all(|a| !a.starts_with('-'))
        }
        ("pactl", ["unload-module", index]) => index.parse::<u64>().is_ok(),
        ("pactl", ["set-sink-input-volume", index, factor]) => {
            index.parse::<u64>().is_ok()
                && !factor.starts_with('-')
                && factor
                    .parse::<f64>()
                    .is_ok_and(|v| v.is_finite() && v >= 0.0)
        }
        _ => false,
    }
}

fn nanos() -> u64 {
    mono().as_nanos() as u64
}

fn append(dir: &Path, call: &Call) {
    let mut line = serde_json::to_vec(call).expect("json");
    line.push(b'\n');
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("calls.jsonl"))
        .and_then(|mut f| f.write_all(&line))
        .expect("shim log");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|i| (*i).to_owned()).collect()
    }

    #[test]
    fn allowlist_and_op_for_passthrough_commands() {
        assert!(allowed_args(
            "pactl",
            &s(&[
                "load-module",
                "module-loopback",
                "source=a.monitor",
                "sink=b",
                "latency_msec=30",
            ])
        ));
        assert!(allowed_args(
            "pactl",
            &s(&["set-sink-input-volume", "42", "0.150000"])
        ));
        for kind in ["sink-inputs", "source-outputs", "modules"] {
            let args = s(&["-f", "json", "list", kind]);
            assert!(allowed_args("pactl", &args), "{kind}");
            assert_eq!(pactl_op(&args), "list");
        }
        assert_eq!(
            pactl_op(&s(&["set-sink-input-volume", "42", "1.0"])),
            "set-sink-input-volume"
        );
    }

    #[test]
    fn allowlist_rejects_foreign_server_and_bad_args() {
        for bad in [
            s(&["-s", "unix:/tmp/x", "info"]),
            s(&["-f", "json", "-s", "unix:/tmp/x", "list", "sink-inputs"]),
            s(&["-f", "text", "list", "sink-inputs"]),
            s(&["-f", "json", "list", "sinks"]),
            s(&["set-sink-input-volume", "42", "15%"]),
            s(&["set-sink-input-volume", "42", "-0.1"]),
            s(&["set-sink-input-volume", "42", "NaN"]),
            s(&["set-sink-input-volume", "abc", "1.0"]),
        ] {
            assert!(!allowed_args("pactl", &bad), "{bad:?}");
        }
    }
}
