//! 7.2: run lease and cross-process guards, with real child processes on one runtime dir.

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::time::Duration;

use lt_core::api::{ApiError, Draft, StartRequest};
use lt_core::config::Direction;
use lt_core::ports::DeviceBackend;
use lt_testkit::lock;

use super::harness::{CONFIG, Harness};
use super::profile;

const ROOT: &str = "LT_TEST_CHILD_ROOT";
const START: &str = "LT_TEST_CHILD_START";
/// The child starts once this file exists.
const GO: &str = "go";

const SPARE: &str = r#"
[keys.spare]
provider = "p"
tier = "paid"
env_var = "PAID"

[[devices]]
id = "spare_in"
kind = "speaker"
description = "Spare"
"#;

/// In a child process of the lease tests (does nothing otherwise): starts what `START`
/// names and keeps running until killed.
#[tokio::test(flavor = "multi_thread")]
async fn child() {
    let Ok(root) = std::env::var(ROOT) else {
        return;
    };
    let root = Path::new(&root);
    while !root.join(GO).exists() {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let h = Harness::at(root, &[]);
    let request = match std::env::var(START).unwrap().split_once(':') {
        Some(("replace", key)) => {
            let result = h.engine.add_key(super::replace(key, "new-value")).await;
            match result {
                Err(ApiError::RunElsewhere(info)) => println!("CHILD elsewhere {}", info.pid),
                other => println!("CHILD err {other:?}"),
            }
            return;
        }
        Some(("profile", name)) => StartRequest::Profile(name.into()),
        Some(("profile-default", name)) => {
            let mic = h.config().device("translator").unwrap().clone();
            h.devices.create(&mic).await.unwrap();
            *lock(&h.outputs.default_sink) = Some("translator_play".into());
            StartRequest::Profile(name.into())
        }
        Some(("adhoc", key)) => StartRequest::AdHoc(Direction::new("adhoc", "spare_in", "ru", key)),
        other => panic!("bad child request {other:?}"),
    };
    match h.engine.start(request).await {
        Ok(_) => {
            if let Some(default) = lock(&h.outputs.default_sink).as_ref() {
                assert!(
                    lock(&h.outputs.routes)
                        .iter()
                        .any(|route| route.as_ref() == Some(default))
                );
            }
            println!("CHILD ok");
            std::future::pending::<()>().await;
        }
        Err(e) => println!("CHILD err {e}"),
    }
}

/// A child process running an engine; killed when dropped.
struct Peer {
    process: Child,
    out: BufReader<ChildStdout>,
}

impl Peer {
    /// Spawns a child that starts `request` once the go file exists.
    fn spawn(root: &Path, request: &str) -> Self {
        let mut process = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tests::lease::child", "--nocapture"])
            .env(ROOT, root)
            .env(START, request)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let out = BufReader::new(process.stdout.take().unwrap());
        Self { process, out }
    }

    /// The child response, including any error text.
    fn result(&mut self) -> Result<(), String> {
        self.response().map(|_| ())
    }

    fn response(&mut self) -> Result<String, String> {
        let mut line = String::new();
        loop {
            line.clear();
            assert!(self.out.read_line(&mut line).unwrap() > 0, "child exited");
            if let Some(result) = line.trim_end().strip_prefix("CHILD ") {
                return match result.strip_prefix("err ") {
                    Some(error) => Err(error.to_owned()),
                    None => Ok(result.to_owned()),
                };
            }
        }
    }

    fn kill(&mut self) {
        self.process.kill().unwrap();
        self.process.wait().unwrap();
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

fn go(h: &Harness) {
    std::fs::write(h.root.join(GO), "").unwrap();
}

fn elsewhere<T: std::fmt::Debug>(result: Result<T, ApiError>, pid: u32) {
    match result {
        Err(ApiError::RunElsewhere(info)) => assert_eq!(info.pid, pid),
        other => panic!("expected a refusal for the other run, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn another_process_run_blocks_start_and_its_entities_until_killed() {
    let h = Harness::new(Some(&format!("{CONFIG}{SPARE}")));
    go(&h);
    let mut peer = Peer::spawn(&h.root, "profile:video");
    peer.result().unwrap();
    let pid = peer.process.id();

    match h.engine.start(StartRequest::Profile("video".into())).await {
        Err(ApiError::RunElsewhere(info)) => {
            assert_eq!(info.pid, pid);
            assert_eq!(info.profile.as_deref(), Some("video"));
        }
        other => panic!("expected RunElsewhere, got {other:?}"),
    }
    let mut changed = profile("video", "video_in", "free");
    changed.directions[0].target_language = "de".into();
    elsewhere(h.engine.update_profile(changed).await, pid);
    elsewhere(h.engine.set_key_env("paid", None).await, pid);
    let draft = h.engine.export_draft().await.unwrap();
    let text = draft.text.replace(
        "price_input_per_min = 0.0053",
        "price_input_per_min = 0.006",
    );
    elsewhere(h.engine.apply_draft(Draft { text, ..draft }).await, pid);
    // Nothing of the other run: allowed.
    h.engine
        .create_profile(profile("other", "spare_in", "free"))
        .await
        .unwrap();

    peer.kill();
    h.engine
        .start(StartRequest::Profile("video".into()))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn another_process_ad_hoc_run_keeps_its_endpoint_and_key() {
    let h = Harness::new(Some(&format!("{CONFIG}{SPARE}")));
    go(&h);
    let mut peer = Peer::spawn(&h.root, "adhoc:spare");
    peer.result().unwrap();
    let pid = peer.process.id();
    elsewhere(h.engine.remove_device("spare_in").await, pid);
    elsewhere(h.engine.remove_key("spare").await, pid);
    assert!(h.config().keys.contains_key("spare"));
}

#[tokio::test(flavor = "multi_thread")]
async fn start_after_key_removal_in_another_process_finds_no_key() {
    let h = Harness::new(Some(&format!("{CONFIG}{SPARE}")));
    let mut peer = Peer::spawn(&h.root, "adhoc:spare");
    h.engine.remove_key("spare").await.unwrap();
    go(&h);
    let start = peer.result().unwrap_err();
    assert!(start.contains("unknown key `spare`"), "{start}");
}

/// Either order is fine; a start that keeps the removed key, or a removal under a run, is not.
#[tokio::test(flavor = "multi_thread")]
async fn racing_start_and_key_removal_are_serialized() {
    let h = Harness::new(Some(&format!("{CONFIG}{SPARE}")));
    let mut peer = Peer::spawn(&h.root, "adhoc:spare");
    go(&h);
    let removed = h.engine.remove_key("spare").await;
    match (peer.result(), removed) {
        (Ok(()), Err(ApiError::RunElsewhere(_))) => {
            assert!(h.config().keys.contains_key("spare"));
        }
        (Err(start), Ok(_)) => {
            assert!(start.contains("unknown key `spare`"), "{start}");
            assert!(!h.config().keys.contains_key("spare"));
        }
        other => panic!("not serialized: {other:?}"),
    }
}

#[tokio::test]
async fn m09_managed_mic_backing_sink_is_protected_for_saved_and_active_routes() {
    const MIC: &str =
        "\n[[devices]]\nid = \"translator\"\nkind = \"mic\"\ndescription = \"Translator\"\n";
    let explicit = CONFIG.replace(
        "key = \"paid\"\n",
        "key = \"paid\"\noutput = \"translator_play\"\n",
    );
    let stopped = Harness::new(Some(&format!("{explicit}{MIC}")));
    let mic = stopped.config().device("translator").unwrap().clone();
    stopped.devices.create(&mic).await.unwrap();
    let saved_route_protected = stopped.engine.remove_device("translator").await.is_err()
        && stopped
            .devices
            .names()
            .iter()
            .any(|name| name == "translator_play");

    let running = Harness::new(Some(&format!("{CONFIG}{MIC}")));
    running.devices.create(&mic).await.unwrap();
    go(&running);
    let mut child = Peer::spawn(&running.root, "profile-default:video");
    child.result().unwrap();
    let removal = running.engine.remove_device("translator").await;
    let default_route_protected = matches!(removal, Err(ApiError::RunElsewhere(info)) if info.pid == child.process.id())
        && running
            .devices
            .names()
            .iter()
            .any(|name| name == "translator_play");

    assert_eq!(
        (saved_route_protected, default_route_protected),
        (true, true),
        "saved backing-sink output and another process's active default output"
    );
}

#[tokio::test]
async fn new_key_is_protected_as_soon_as_enabled_profile_is_saved() {
    // Make the background last_profile save a no-op so only the edit trips the gate.
    let cfg = format!(
        r#"last_profile = "video"
{CONFIG}
[[profiles.directions]]
id = "extra"
enabled = false
input = "spare_in"
target_language = "en"
key = "spare"
{SPARE}"#
    );
    let h = Harness::new(Some(&cfg));
    h.engine
        .start(StartRequest::Profile("video".into()))
        .await
        .unwrap();
    let (saved, release) = h.host.gate_after_write(&h.paths.config);
    let engine = h.engine.clone();
    let edit =
        tokio::spawn(async move { engine.set_direction_enabled("video", "extra", true).await });
    tokio::time::timeout(Duration::from_secs(5), saved)
        .await
        .unwrap()
        .unwrap();
    assert!(h.config().profiles[0].directions[1].enabled);

    // The blocking writer can now unlock. Keep the single-threaded actor parked
    // until the other process has attempted the edit, before live startup runs.
    drop(release);
    go(&h);
    let mut peer = Peer::spawn(&h.root, "replace:spare");
    let answer = peer.response();
    edit.await.unwrap().unwrap();
    assert_eq!(answer, Ok(format!("elsewhere {}", std::process::id())));
}
