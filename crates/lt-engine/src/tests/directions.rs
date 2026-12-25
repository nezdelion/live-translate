//! Independent directions: partial start, live per-direction apply, generation filtering,
//! fatal scoping, run end, usage segments, `set_direction_enabled`, multi-provider edits,
//! and passthrough control set.

use std::sync::atomic::Ordering;
use std::time::Duration;

use lt_core::api::{ApiError, DirectionState, Draft, EventKind, Outcome, StartRequest};
use lt_core::config::{FREE_TIER_NOTE, mic_play_sink};
use lt_core::ports::{EndpointKind, HostServices};
use lt_core::provider::SessionEvent;
use tokio::time::timeout;

use super::harness::{CONFIG, Harness};
use super::{audio, drain, replace, settle, until, wait_for};
use lt_testkit::{Played, chunk, fatal, lock};

const MULTI: &str = r#"
[providers.p2]
kind = "fake"
price_input_per_min = 0.02
price_output_per_min = 0.04

[keys.paid2]
provider = "p2"
tier = "paid"
env_var = "PAID2"

[[devices]]
id = "call_in"
kind = "speaker"
description = "Call In"

[[devices]]
id = "call_out_mic"
kind = "mic"
description = "Call Out Mic"

[[profiles]]
name = "home"
[[profiles.directions]]
id = "tv"
input = "video_in"
target_language = "ru"
key = "paid"
[[profiles.directions]]
id = "call_in"
input = "call_in"
target_language = "en"
key = "free"
[[profiles.directions]]
id = "call_out"
input = "mic_hw"
target_language = "en"
key = "paid2"
output = "call_out_mic"
"#;

fn multi_harness() -> Harness {
    let h = Harness::new(Some(&format!("{CONFIG}{MULTI}")));
    lock(&h.secrets.env).insert("PAID2".into(), "paid2-value".into());
    h.devices.foreign("mic_hw", EndpointKind::Source);
    h.devices.foreign("hdmi", EndpointKind::Sink);
    h
}

async fn wait_dir_state(h: &Harness, id: &str, want: DirectionState) {
    timeout(Duration::from_secs(5), async {
        loop {
            if let Some(run) = h.engine.status().await.run
                && run
                    .directions
                    .iter()
                    .any(|d| d.direction == id && d.state == want)
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("direction `{id}` never reached {want:?}"));
}

#[tokio::test(flavor = "multi_thread")]
async fn partial_start_mixed_devices_and_empty_enabled() {
    // Profile with no enabled direction fails to start.
    let cfg = format!(
        "{CONFIG}\n[[profiles]]\nname = \"off_only\"\n[[profiles.directions]]\nid = \"d\"\nenabled = false\ninput = \"video_in\"\ntarget_language = \"ru\"\nkey = \"paid\"\n"
    );
    let h = Harness::new(Some(&cfg));
    let err = h
        .engine
        .start(StartRequest::Profile("off_only".into()))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("no enabled"), "{err}");
    assert!(h.engine.status().await.run.is_none());

    // Mixed start: `broken` references a missing non-managed output; `healthy` references
    // missing managed speaker `call_in`. `call_in` IS created and `healthy` runs while `broken`
    // reports Error.
    let mixed = format!(
        "{CONFIG}\n\
        [[devices]]\nid = \"call_in\"\nkind = \"speaker\"\ndescription = \"Call\"\n\
        [[profiles]]\nname = \"mixed\"\n\
        [[profiles.directions]]\nid = \"broken\"\ninput = \"video_in\"\ntarget_language = \"ru\"\nkey = \"paid\"\noutput = \"missing_sink\"\n\
        [[profiles.directions]]\nid = \"healthy\"\ninput = \"call_in\"\ntarget_language = \"en\"\nkey = \"free\"\n"
    );
    let h = Harness::new(Some(&mixed));
    let mut events = h.engine.subscribe();
    h.engine
        .start(StartRequest::Profile("mixed".into()))
        .await
        .unwrap();
    assert!(h.devices.names().contains(&"call_in".to_owned()));
    let run = h.engine.status().await.run.unwrap();
    assert_eq!(run.directions[0].direction, "broken");
    assert_eq!(run.directions[0].state, DirectionState::Error);
    let error = run.directions[0].error.as_ref().unwrap();
    assert!(error.message.contains("missing_sink"), "{error:?}");
    assert_eq!(run.directions[1].direction, "healthy");
    assert_ne!(run.directions[1].state, DirectionState::Error);
    assert_eq!(run.directions[1].error, None);
    let evs = drain(&mut events);
    assert!(evs.iter().any(|e| matches!(
        &e.kind,
        EventKind::Error { direction: Some(id), message }
            if id == "broken" && message.contains("missing_sink")
    )));
}

#[tokio::test(flavor = "multi_thread")]
async fn enabling_direction_that_closes_default_output_or_passthrough_loop_fails_only_newcomer() {
    // 1. Default output loop: `call_in` plays into default output `hdmi`; enabling `tv` with
    // input `hdmi` fails only `tv`.
    let cfg = format!(
        "{CONFIG}\n\
        [[devices]]\nid = \"call_in\"\nkind = \"speaker\"\ndescription = \"Call\"\n\
        [[profiles]]\nname = \"p\"\n\
        [[profiles.directions]]\nid = \"call_in\"\ninput = \"call_in\"\ntarget_language = \"ru\"\nkey = \"paid\"\n\
        [[profiles.directions]]\nid = \"tv\"\nenabled = false\ninput = \"hdmi\"\ntarget_language = \"en\"\nkey = \"free\"\n"
    );
    let h = Harness::new(Some(&cfg));
    h.devices.foreign("hdmi", EndpointKind::Sink);
    *lock(&h.outputs.default_sink) = Some("hdmi".into());
    h.engine
        .start(StartRequest::Profile("p".into()))
        .await
        .unwrap();
    wait_dir_state(&h, "call_in", DirectionState::Idle).await;

    h.engine
        .set_direction_enabled("p", "tv", true)
        .await
        .unwrap();
    wait_dir_state(&h, "tv", DirectionState::Error).await;
    let run = h.engine.status().await.run.unwrap();
    assert_eq!(run.directions[0].state, DirectionState::Idle);
    assert_eq!(run.directions[1].state, DirectionState::Error);

    // 2. Passthrough loop: speaker `lt_listen` passes through to `H`; `d_out` plays into
    // `lt_listen`; enabling `d_in` (input `H`) is refused at save time.
    let pt_cfg = format!(
        "{CONFIG}\n\
        [[devices]]\nid = \"lt_listen\"\nkind = \"speaker\"\ndescription = \"Listen\"\npassthrough = \"H\"\n\
        [[profiles]]\nname = \"pt\"\n\
        [[profiles.directions]]\nid = \"d_out\"\ninput = \"video_in\"\ntarget_language = \"ru\"\nkey = \"paid\"\noutput = \"lt_listen\"\n\
        [[profiles.directions]]\nid = \"d_in\"\nenabled = false\ninput = \"H\"\ntarget_language = \"en\"\nkey = \"free\"\n"
    );
    let h2 = Harness::new(Some(&pt_cfg));
    let err = h2
        .engine
        .set_direction_enabled("pt", "d_in", true)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("`lt_listen` to `H`"), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn language_change_disable_enable_and_failed_restart_leave_others_untouched() {
    let h = multi_harness();
    h.engine
        .start(StartRequest::Profile("home".into()))
        .await
        .unwrap();
    wait_dir_state(&h, "tv", DirectionState::Idle).await;
    wait_dir_state(&h, "call_in", DirectionState::Idle).await;

    // Open sessions on `tv` and `call_in`.
    h.audio.feed("video_in").send(chunk(1, true)).unwrap();
    until(|| h.kind.session_count() == 1).await;
    h.audio.feed("call_in").send(chunk(2, true)).unwrap();
    until(|| h.kind.session_count() == 2).await;

    // Change target language of `tv` only -> `tv` restarts, `call_in` keeps its session & output.
    let mut prof = h
        .engine
        .profiles()
        .await
        .unwrap()
        .into_iter()
        .find(|p| p.name == "home")
        .unwrap();
    prof.directions[0].target_language = "en".into();
    h.engine.update_profile(prof.clone()).await.unwrap();
    until(|| h.kind.with_session(0, |s| s.closed.load(Ordering::SeqCst))).await;
    assert!(!h.kind.with_session(1, |s| s.closed.load(Ordering::SeqCst)));
    assert!(!h.outputs.log(1).contains(&Played::Deactivate));

    // Disable `tv` -> `tv` becomes Off, `call_in` keeps running; enable `tv` -> starts again.
    h.engine
        .set_direction_enabled("home", "tv", false)
        .await
        .unwrap();
    wait_dir_state(&h, "tv", DirectionState::Off).await;
    assert!(!h.kind.with_session(1, |s| s.closed.load(Ordering::SeqCst)));
    h.engine
        .set_direction_enabled("home", "tv", true)
        .await
        .unwrap();
    wait_dir_state(&h, "tv", DirectionState::Idle).await;

    // Failed restart: point `tv` to a missing non-managed input -> saved, `tv` in Error, `call_in` still running.
    prof.directions[0].input = "no_such_source".into();
    h.engine.update_profile(prof).await.unwrap();
    wait_dir_state(&h, "tv", DirectionState::Error).await;
    assert_eq!(h.config().profiles[1].directions[0].input, "no_such_source");
    assert!(!h.kind.with_session(1, |s| s.closed.load(Ordering::SeqCst)));
}

#[tokio::test(flavor = "multi_thread")]
async fn key_value_replaced_and_approval_restart_only_users() {
    let h = multi_harness();
    h.engine
        .start(StartRequest::Profile("home".into()))
        .await
        .unwrap();
    wait_dir_state(&h, "tv", DirectionState::Idle).await;
    wait_dir_state(&h, "call_in", DirectionState::Idle).await;

    h.audio.feed("video_in").send(chunk(1, true)).unwrap();
    until(|| h.kind.session_count() == 1).await;
    h.audio.feed("call_in").send(chunk(2, true)).unwrap();
    until(|| h.kind.session_count() == 2).await;

    // Replace value of `paid` (used only by `tv`): `tv` restarts, `call_in` (`free`) untouched.
    h.engine
        .add_key(replace("paid", "new-paid-val"))
        .await
        .unwrap();
    until(|| h.kind.with_session(0, |s| s.closed.load(Ordering::SeqCst))).await;
    assert!(!h.kind.with_session(1, |s| s.closed.load(Ordering::SeqCst)));

    // Change endpoint of provider `p2` (used only by `call_out`) -> `call_out` enters Error
    // needing approval; `call_in` keeps running. Approving `paid2` starts `call_out` again.
    let draft = h.engine.export_draft().await.unwrap();
    let text = draft.text.replace(
        "[providers.p2]\nkind = \"fake\"",
        "[providers.p2]\nkind = \"fake\"\nsession_endpoint = \"wss://eu.example/ws\"",
    );
    h.engine.apply_draft(Draft { text, ..draft }).await.unwrap();
    wait_dir_state(&h, "call_out", DirectionState::Error).await;
    assert!(!h.kind.with_session(1, |s| s.closed.load(Ordering::SeqCst)));

    h.engine.approve_key("paid2").await.unwrap();
    wait_dir_state(&h, "call_out", DirectionState::Idle).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn lease_updates_when_direction_enabled_during_run() {
    let cfg = format!(
        "{CONFIG}\n\
        [[devices]]\nid = \"call_in\"\nkind = \"speaker\"\ndescription = \"Call\"\n\
        [[profiles]]\nname = \"p\"\n\
        [[profiles.directions]]\nid = \"tv\"\ninput = \"video_in\"\ntarget_language = \"ru\"\nkey = \"paid\"\n\
        [[profiles.directions]]\nid = \"call_in\"\nenabled = false\ninput = \"call_in\"\ntarget_language = \"en\"\nkey = \"free\"\n"
    );
    let h = Harness::new(Some(&cfg));
    h.engine
        .start(StartRequest::Profile("p".into()))
        .await
        .unwrap();
    wait_dir_state(&h, "tv", DirectionState::Idle).await;
    // Before enabling `call_in`, `free` is not in the lease's keys.
    assert!(
        !h.host
            .active_run()
            .unwrap()
            .unwrap()
            .keys
            .contains(&"free".to_owned())
    );

    h.engine
        .set_direction_enabled("p", "call_in", true)
        .await
        .unwrap();
    wait_dir_state(&h, "call_in", DirectionState::Idle).await;
    until(|| {
        h.host
            .active_run()
            .unwrap()
            .is_some_and(|r| r.keys.contains(&"free".to_owned()))
    })
    .await;

    // The updated lease on disk lists `free`, so another process's guard refuses removing it
    // (and this process also refuses removing it while running).
    let active = h.host.active_run().unwrap().unwrap();
    assert!(active.keys.contains(&"free".to_owned()));
    let mut foreign = active;
    foreign.pid = std::process::id().wrapping_add(1);
    let mut without_free = h.config();
    without_free.keys.shift_remove("free");
    assert!(matches!(
        crate::store::guard_run(&foreign, &h.config(), &without_free),
        Err(ApiError::RunElsewhere(_))
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn late_fatal_of_older_generation_does_not_stop_restarted_direction() {
    let h = Harness::new(Some(CONFIG));
    h.kind.faults.hang_close.store(true, Ordering::SeqCst);
    h.engine
        .start(StartRequest::Profile("video".into()))
        .await
        .unwrap();
    wait_dir_state(&h, "tv", DirectionState::Idle).await;
    h.audio.feed("video_in").send(chunk(1, true)).unwrap();
    until(|| h.kind.session_count() == 1).await;

    // Restart `tv` by changing its language; old session 0 hangs in close.
    let mut prof = h.engine.profiles().await.unwrap().pop().unwrap();
    prof.directions[0].target_language = "en".into();
    h.engine.update_profile(prof).await.unwrap();
    wait_dir_state(&h, "tv", DirectionState::Idle).await;

    // Emit a late fatal from the old session 0 — generation mismatch must drop it.
    h.kind.with_session(0, |s| s.fail(fatal()));
    tokio::time::sleep(Duration::from_millis(50)).await;

    let run = h.engine.status().await.run.unwrap();
    assert_eq!(run.directions[0].state, DirectionState::Idle);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_direction_waiting_for_its_capture_can_be_turned_off_and_stopped() {
    // On macOS opening a capture waits for the user to answer about the microphone.
    let quick = Duration::from_secs(1);
    let h = multi_harness();
    h.engine
        .start(StartRequest::Profile("home".into()))
        .await
        .unwrap();
    let set = |on| h.engine.set_direction_enabled("home", "tv", on);
    set(false).await.unwrap();
    h.audio.hang_open.store(true, Ordering::SeqCst);
    set(true).await.unwrap();
    wait_dir_state(&h, "tv", DirectionState::Starting).await;
    timeout(quick, set(false)).await.unwrap().unwrap();
    timeout(quick, wait_dir_state(&h, "tv", DirectionState::Off))
        .await
        .unwrap();
    set(true).await.unwrap();
    wait_dir_state(&h, "tv", DirectionState::Starting).await;
    assert!(timeout(quick, h.engine.stop()).await.unwrap().is_some());

    // The same while the whole run is starting.
    let engine = h.engine.clone();
    let starting =
        tokio::spawn(async move { engine.start(StartRequest::Profile("home".into())).await });
    wait_dir_state(&h, "tv", DirectionState::Starting).await;
    timeout(quick, set(false)).await.unwrap().unwrap();
    assert!(timeout(quick, h.engine.stop()).await.unwrap().is_none());
    assert!(timeout(quick, starting).await.unwrap().unwrap().is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn run_end_rules_all_off_stays_active_and_error_restarts_on_off_on() {
    let h = multi_harness();
    h.engine
        .start(StartRequest::Profile("home".into()))
        .await
        .unwrap();
    wait_dir_state(&h, "tv", DirectionState::Idle).await;
    wait_dir_state(&h, "call_in", DirectionState::Idle).await;
    wait_dir_state(&h, "call_out", DirectionState::Idle).await;

    // 1. Disable all three -> run stays active with all Off; enabling `tv` starts it.
    for id in ["tv", "call_in", "call_out"] {
        h.engine
            .set_direction_enabled("home", id, false)
            .await
            .unwrap();
        wait_dir_state(&h, id, DirectionState::Off).await;
    }
    assert!(h.engine.status().await.run.is_some());

    // 2. Enable `tv` and `call_in`; fail `tv` -> `tv` is Error, `call_in` keeps running.
    h.engine
        .set_direction_enabled("home", "tv", true)
        .await
        .unwrap();
    h.engine
        .set_direction_enabled("home", "call_in", true)
        .await
        .unwrap();
    wait_dir_state(&h, "tv", DirectionState::Idle).await;
    wait_dir_state(&h, "call_in", DirectionState::Idle).await;

    h.audio.feed("video_in").send(chunk(1, true)).unwrap();
    until(|| h.kind.session_count() == 1).await;
    h.kind.with_session(0, |s| s.fail(fatal()));
    wait_dir_state(&h, "tv", DirectionState::Error).await;
    assert!(h.engine.status().await.run.is_some());

    // 3. Restart `tv` via off/on -> recovers to Idle, fatal flag stays true!
    h.engine
        .set_direction_enabled("home", "tv", false)
        .await
        .unwrap();
    wait_dir_state(&h, "tv", DirectionState::Off).await;
    h.engine
        .set_direction_enabled("home", "tv", true)
        .await
        .unwrap();
    wait_dir_state(&h, "tv", DirectionState::Idle).await;
    assert!(
        h.engine.status().await.run.unwrap().directions[0]
            .usage
            .fatal
    );

    // 4. Fail `tv` again, then disable the last healthy direction `call_in` -> run ends Fatal!
    h.audio.feed("video_in").send(chunk(2, true)).unwrap();
    until(|| h.kind.session_count() == 2).await;
    h.kind.with_session(1, |s| s.fail(fatal()));
    wait_dir_state(&h, "tv", DirectionState::Error).await;
    h.engine
        .set_direction_enabled("home", "call_in", false)
        .await
        .unwrap();

    timeout(Duration::from_secs(5), async {
        loop {
            if h.engine.status().await.run.is_none() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let end = h.engine.status().await.last_outcome.unwrap();
    assert!(matches!(end.outcome, Outcome::Fatal(ref e) if e.direction.as_deref() == Some("tv")));
}

#[tokio::test(flavor = "multi_thread")]
async fn usage_segments_paid_then_free_removed_direction_and_frozen_provider_cost() {
    let h = multi_harness();
    h.engine
        .start(StartRequest::Profile("home".into()))
        .await
        .unwrap();
    wait_dir_state(&h, "tv", DirectionState::Idle).await;
    wait_dir_state(&h, "call_out", DirectionState::Idle).await;

    // `call_out` sends 1 chunk (0.1 s) and receives 1 s on `paid2` (provider `p2`).
    h.audio.feed("mic_hw").send(chunk(1, true)).unwrap();
    until(|| h.kind.session_count() == 1).await;
    h.kind.with_session(0, |s| s.emit(audio(1, 1.0)));
    timeout(Duration::from_secs(5), async {
        loop {
            let run = h.engine.status().await.run.unwrap();
            if run.directions[2].usage.usage.received >= 0.9 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let paid2_cost = h.engine.status().await.run.unwrap().directions[2]
        .usage
        .cost
        .estimate_usd;
    assert!(paid2_cost > 0.0);

    // Switch `call_out` from `paid2` (paid) to `free` (free): old segment freezes.
    // Remove `tv` from profile (keep `call_in` and `call_out`).
    let mut prof = h
        .engine
        .profiles()
        .await
        .unwrap()
        .into_iter()
        .find(|p| p.name == "home")
        .unwrap();
    prof.directions[2].key = "free".into();
    prof.directions.retain(|d| d.id != "tv");
    h.engine.update_profile(prof).await.unwrap();
    wait_dir_state(&h, "call_out", DirectionState::Idle).await;

    // Now remove key `paid2` and provider `p2` from config (nothing uses them anymore!).
    h.engine.remove_key("paid2").await.unwrap();
    let draft = h.engine.export_draft().await.unwrap();
    let mut cfg: lt_core::config::Config = toml::from_str(&draft.text).unwrap();
    cfg.providers.shift_remove("p2");
    h.engine
        .apply_draft(Draft {
            text: toml::to_string(&cfg).unwrap(),
            ..draft
        })
        .await
        .unwrap();

    // Send more audio on `call_out` (now on `free`): usage grows, frozen paid2 cost is preserved!
    h.audio.feed("mic_hw").send(chunk(2, true)).unwrap();
    until(|| h.kind.session_count() == 2).await;
    h.kind.with_session(1, |s| s.emit(audio(2, 1.0)));
    timeout(Duration::from_secs(5), async {
        loop {
            let run = h.engine.status().await.run.unwrap();
            let co = run
                .directions
                .iter()
                .find(|d| d.direction == "call_out")
                .unwrap();
            if co.usage.usage.received >= 1.9 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();

    let status = h.engine.status().await.run.unwrap();
    assert!(status.removed_usage.iter().any(|u| u.direction == "tv"));
    let co = status
        .directions
        .iter()
        .find(|d| d.direction == "call_out")
        .unwrap();
    assert!((co.usage.usage.received - 2.0).abs() < 1e-6);
    assert!(
        (co.usage.cost.estimate_usd - paid2_cost).abs() < 1e-9,
        "frozen cost must survive provider removal and free-tier addition: {} vs {}",
        co.usage.cost.estimate_usd,
        paid2_cost
    );

    let end = h.engine.stop().await.unwrap();
    assert!(end.usage.iter().any(|u| u.direction == "tv"));
    let co_end = end
        .usage
        .iter()
        .find(|u| u.direction == "call_out")
        .unwrap();
    assert!((co_end.cost.estimate_usd - paid2_cost).abs() < 1e-9);
}

#[tokio::test(flavor = "multi_thread")]
async fn set_direction_enabled_errors_noop_and_other_process() {
    let h = multi_harness();
    // Unknown profile -> NotFound.
    assert!(matches!(
        h.engine.set_direction_enabled("nope", "tv", false).await,
        Err(ApiError::NotFound(_))
    ));
    // Unknown direction -> NotFound.
    assert!(matches!(
        h.engine.set_direction_enabled("home", "radio", false).await,
        Err(ApiError::NotFound(_))
    ));

    h.engine
        .start(StartRequest::Profile("home".into()))
        .await
        .unwrap();
    wait_dir_state(&h, "tv", DirectionState::Idle).await;
    h.audio.feed("video_in").send(chunk(1, true)).unwrap();
    until(|| h.kind.session_count() == 1).await;

    // Same value is a no-op (does not restart `tv`).
    h.engine
        .set_direction_enabled("home", "tv", true)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(!h.kind.with_session(0, |s| s.closed.load(Ordering::SeqCst)));

    // Another process running `video` refuses `set_direction_enabled` with `RunElsewhere`.
    h.engine.stop().await;
    let h2 = Harness::new(Some(CONFIG));
    std::fs::write(h2.root.join("go"), "").unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "tests::lease::child", "--nocapture"])
        .env("LT_TEST_CHILD_ROOT", &h2.root)
        .env("LT_TEST_CHILD_START", "profile:video")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut out = std::io::BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    loop {
        line.clear();
        assert!(
            std::io::BufRead::read_line(&mut out, &mut line).unwrap() > 0,
            "child exited"
        );
        if line.trim_end() == "CHILD ok" {
            break;
        }
    }
    let pid = child.id();
    let res = h2.engine.set_direction_enabled("video", "tv", false).await;
    let _ = child.kill();
    let _ = child.wait();
    assert!(matches!(res, Err(ApiError::RunElsewhere(info)) if info.pid == pid));
}

#[tokio::test(flavor = "multi_thread")]
async fn two_providers_edit_restarts_only_users_of_changed_provider() {
    let h = multi_harness();
    h.engine
        .start(StartRequest::Profile("home".into()))
        .await
        .unwrap();
    wait_dir_state(&h, "tv", DirectionState::Idle).await;
    wait_dir_state(&h, "call_out", DirectionState::Idle).await;

    h.audio.feed("video_in").send(chunk(1, true)).unwrap();
    until(|| h.kind.session_count() == 1).await;
    h.audio.feed("mic_hw").send(chunk(2, true)).unwrap();
    until(|| h.kind.session_count() == 2).await;

    // Change model of `p2` (used only by `call_out`): `call_out` restarts, `tv` (`p`) untouched.
    until(|| h.config().last_profile.as_deref() == Some("home")).await;
    let draft = h.engine.export_draft().await.unwrap();
    let text = draft.text.replace(
        "[providers.p2]\nkind = \"fake\"",
        "[providers.p2]\nkind = \"fake\"\nmodel = \"m2\"",
    );
    h.engine.apply_draft(Draft { text, ..draft }).await.unwrap();
    until(|| h.kind.with_session(1, |s| s.closed.load(Ordering::SeqCst))).await;
    assert!(!h.kind.with_session(0, |s| s.closed.load(Ordering::SeqCst)));
}

#[tokio::test(start_paused = true)]
async fn passthrough_follows_disabling_and_keeps_volume_through_restart() {
    let cfg = r#"
[providers.p]
kind = "fake"

[keys.paid]
provider = "p"
tier = "paid"
env_var = "PAID"

[keys.free]
provider = "p"
tier = "free"
env_var = "FREE"

[[devices]]
id = "lt_listen"
kind = "speaker"
description = "Listen"
passthrough = "H"
original_volume = 0.15

[[devices]]
id = "lt_speak"
kind = "mic"
description = "Speak"
passthrough = "mic_hw"
original_volume = 0.0

[[profiles]]
name = "home"
[[profiles.directions]]
id = "call_in"
input = "lt_listen"
target_language = "ru"
key = "paid"
output = "H"
[[profiles.directions]]
id = "call_out"
input = "mic_hw"
target_language = "en"
key = "free"
output = "lt_speak"
"#;
    let h = Harness::new(Some(cfg));
    h.devices.foreign("H", EndpointKind::Sink);
    h.devices.foreign("mic_hw", EndpointKind::Source);

    h.engine
        .start(StartRequest::Profile("home".into()))
        .await
        .unwrap();
    settle().await;
    assert_eq!(h.devices.passthrough_volume("lt_listen"), Some(0.15));
    assert_eq!(h.devices.passthrough_volume("lt_speak"), Some(0.0));

    // Disabling `call_out` returns `lt_speak` to 100% while `lt_listen` stays at 15%.
    h.engine
        .set_direction_enabled("home", "call_out", false)
        .await
        .unwrap();
    settle().await;
    assert_eq!(h.devices.passthrough_volume("lt_speak"), Some(1.0));
    assert_eq!(h.devices.passthrough_volume("lt_listen"), Some(0.15));

    // Restarting `call_in` (language change) keeps `lt_listen` at 15% without jumping to 100%.
    let before_calls = lock(&h.devices.set_volume_calls).len();
    let mut prof = h.engine.profiles().await.unwrap().pop().unwrap();
    prof.directions[0].target_language = "en".into();
    h.engine.update_profile(prof).await.unwrap();
    settle().await;
    let calls = lock(&h.devices.set_volume_calls);
    assert!(
        !calls[before_calls..]
            .iter()
            .any(|(dev, vol)| dev == "lt_listen" && (*vol - 1.0).abs() < 1e-6),
        "lt_listen must not jump to 100% during restart: {:?}",
        &calls[before_calls..]
    );
    assert_eq!(h.devices.passthrough_volume("lt_listen"), Some(0.15));
}

#[tokio::test]
async fn explicit_output_newcomer_is_rejected_if_it_captures_the_existing_default_route() {
    let cfg = format!(
        "{CONFIG}
[[profiles]]
name = \"p\"
[[profiles.directions]]
id = \"call_in\"
input = \"video_in\"
target_language = \"ru\"
key = \"paid\"
[[profiles.directions]]
id = \"tv\"
enabled = false
input = \"hdmi\"
output = \"K\"
target_language = \"en\"
key = \"free\"
"
    );
    let h = Harness::new(Some(&cfg));
    h.devices.foreign("hdmi", EndpointKind::Sink);
    h.devices.foreign("K", EndpointKind::Sink);
    *lock(&h.outputs.default_sink) = Some("hdmi".into());
    h.engine
        .start(StartRequest::Profile("p".into()))
        .await
        .unwrap();

    let mut events = h.engine.subscribe();
    h.engine
        .set_direction_enabled("p", "tv", true)
        .await
        .unwrap();
    let states = live_start_states(&h).await;
    assert_eq!(states, [DirectionState::Idle, DirectionState::Error]);
    assert!(drain(&mut events).iter().any(|e| matches!(
        &e.kind, EventKind::Error { direction: Some(id), message }
            if id == "tv" && message.contains("hdmi")
    )));
}

const GATE_TIMEOUT: Duration = Duration::from_secs(5);
const RESPONSE_BUDGET: Duration = Duration::from_millis(100);

/// Waits for a live edit to settle, accepting both success and failure of the new runner.
async fn live_start_states(h: &Harness) -> Vec<DirectionState> {
    timeout(Duration::from_secs(5), async {
        loop {
            let states: Vec<_> = h
                .engine
                .status()
                .await
                .run
                .unwrap()
                .directions
                .into_iter()
                .map(|d| d.state)
                .collect();
            if !states.contains(&DirectionState::Starting) {
                return states;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("live start finishes")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_start_reserves_new_provider_before_opening_capture() {
    let cfg = format!("{CONFIG}{MULTI}").replace(
        "id = \"call_out\"\ninput",
        "id = \"call_out\"\nenabled = false\ninput",
    );
    let h = Harness::new(Some(&cfg));
    lock(&h.secrets.env).insert("PAID2".into(), "paid2-value".into());
    h.devices.foreign("mic_hw", EndpointKind::Source);
    h.engine
        .start(StartRequest::Profile("home".into()))
        .await
        .unwrap();
    let (writing, release_write) = h.host.gate_lease_update();
    let (mut opening, release_open) = h.audio.gate_open();
    let engine = h.engine.clone();
    let edit =
        tokio::spawn(async move { engine.set_direction_enabled("home", "call_out", true).await });

    // Hold publication itself. No dependence on which transaction takes state.lock next.
    timeout(GATE_TIMEOUT, writing).await.unwrap().unwrap();
    let mut write = Some(release_write);
    if let Ok(opened) = timeout(Duration::from_secs(2), &mut opening).await {
        opened.unwrap();
    } else {
        drop(write.take());
        timeout(GATE_TIMEOUT, opening).await.unwrap().unwrap();
    }
    let lease = h.host.active_run().unwrap().unwrap();
    drop(write);
    release_open.send(()).unwrap();
    timeout(GATE_TIMEOUT, edit).await.unwrap().unwrap().unwrap();
    assert!(lease.providers.iter().any(|p| p == "p2"), "{lease:?}");
    assert!(lease.keys.iter().any(|k| k == "paid2"), "{lease:?}");
}

const SHARED_OUTPUT: &str = r#"
[[devices]]
id = "shared_mic"
kind = "mic"
description = "Shared"

[[profiles]]
name = "shared"
[[profiles.directions]]
id = "tv"
input = "video_in"
target_language = "ru"
key = "paid"
[[profiles.directions]]
id = "a"
enabled = false
input = "source_a"
target_language = "en"
key = "paid"
output = "shared_mic"
[[profiles.directions]]
id = "b"
enabled = false
input = "source_b"
target_language = "en"
key = "paid"
output = "shared_mic"
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_live_starts_share_a_missing_managed_output() {
    let h = Harness::new(Some(&format!("{CONFIG}{SHARED_OUTPUT}")));
    h.devices.foreign("source_a", EndpointKind::Source);
    h.devices.foreign("source_b", EndpointKind::Source);
    h.engine
        .start(StartRequest::Profile("shared".into()))
        .await
        .unwrap();

    let mut profile = h.config().profiles.pop().unwrap();
    profile.directions[1].enabled = true;
    profile.directions[2].enabled = true;
    let (creating, release_create) = h.devices.gate_create();
    let (created, overtaken) = tokio::sync::oneshot::channel();
    h.audio.on_open(move |_| {
        let _ = created.send(());
    });
    h.engine.update_profile(profile).await.unwrap();
    timeout(GATE_TIMEOUT, creating).await.unwrap().unwrap();

    // The other preparation either waits for the lock or reaches capture
    // with the shared microphone already created. If preparations are
    // queued elsewhere, release the gate and judge only the final states.
    let _ = timeout(GATE_TIMEOUT, async {
        tokio::select! {
            () = h.host.state_lock_contended() => {},
            opened = overtaken => opened.unwrap(),
        }
    })
    .await;
    release_create.send(()).unwrap();
    assert_eq!(live_start_states(&h).await, [DirectionState::Idle; 3]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_device_preparation_preserves_a_newer_passthrough_target() {
    let cfg = format!("{CONFIG}{SHARED_OUTPUT}").replace(
        "description = \"Video\"",
        "description = \"Video\"\npassthrough = \"old_sink\"",
    );
    let h = Harness::new(Some(&cfg));
    h.devices.foreign("old_sink", EndpointKind::Sink);
    h.devices.foreign("new_sink", EndpointKind::Sink);
    h.devices.foreign("source_a", EndpointKind::Source);
    h.engine
        .start(StartRequest::Profile("shared".into()))
        .await
        .unwrap();

    let (creating, release) = h.devices.gate_create();
    h.engine
        .set_direction_enabled("shared", "a", true)
        .await
        .unwrap();
    timeout(GATE_TIMEOUT, creating).await.unwrap().unwrap();

    let mut edit = std::pin::pin!(h.engine.set_passthrough(
        "video_in",
        Some("new_sink".into()),
        None
    ));
    let edited = timeout(GATE_TIMEOUT, async {
        tokio::select! {
            () = h.host.state_lock_contended() => None,
            result = &mut edit => Some(result),
        }
    })
    .await
    .unwrap_or(None);
    release.send(()).unwrap();
    match edited {
        Some(result) => result.unwrap(),
        None => timeout(GATE_TIMEOUT, edit).await.unwrap().unwrap(),
    };

    assert_eq!(
        live_start_states(&h).await,
        [
            DirectionState::Idle,
            DirectionState::Idle,
            DirectionState::Off
        ]
    );
    assert_eq!(lock(&h.devices.loopbacks)["video_in"][0].target, "new_sink");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_and_status_answer_while_output_teardown_is_held() {
    let h = Harness::new(Some(CONFIG));
    h.engine
        .start(StartRequest::Profile("video".into()))
        .await
        .unwrap();

    let (deactivating, release) = h.outputs.gate_deactivate();
    let engine = h.engine.clone();
    let stop = tokio::spawn(async move { timeout(RESPONSE_BUDGET, engine.stop()).await });
    timeout(GATE_TIMEOUT, deactivating).await.unwrap().unwrap();
    let status = timeout(RESPONSE_BUDGET, h.engine.status()).await;
    let end = timeout(GATE_TIMEOUT, stop).await;
    drop(release);
    assert!(end.unwrap().unwrap().expect("stop within 100 ms").is_some());
    assert!(status.expect("status within 100 ms").run.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_and_status_answer_during_lease_write_and_live_start_completion() {
    let h = Harness::new(Some(&format!("{CONFIG}{SHARED_OUTPUT}")));
    h.devices.foreign("source_a", EndpointKind::Source);
    h.engine
        .start(StartRequest::Profile("shared".into()))
        .await
        .unwrap();

    let (opening, release_open) = h.audio.gate_open();
    h.engine
        .set_direction_enabled("shared", "a", true)
        .await
        .unwrap();
    timeout(GATE_TIMEOUT, opening).await.unwrap().unwrap();

    // A change to the existing output needs its own lease write, even if
    // the new direction already reserved its resources before capture.
    let (writing, release_write) = h.host.gate_lease_update();
    h.devices.foreign("hdmi", EndpointKind::Sink);
    h.outputs
        .emit(0, lt_core::ports::OutputEvent::Routed("hdmi".into()));
    timeout(GATE_TIMEOUT, writing).await.unwrap().unwrap();
    release_open.send(()).unwrap();
    // A blocked actor can also prevent the new runner from publishing Idle.
    // Time each status call, not the time it takes to start the runner.
    let status = timeout(GATE_TIMEOUT, async {
        loop {
            let snapshot = timeout(RESPONSE_BUDGET, h.engine.status()).await?;
            if snapshot.run.unwrap().directions[1].state != DirectionState::Starting {
                break Ok::<(), tokio::time::error::Elapsed>(());
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    let end = timeout(RESPONSE_BUDGET, h.engine.stop()).await;
    drop(release_write);
    // Completion itself may wait for persistence. Only the commands have a deadline.
    if let Ok(answer) = status {
        answer.expect("status within 100 ms");
    }
    assert!(end.expect("stop within 100 ms").is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transcript_read_before_disable_is_discarded_after_off() {
    let events =
        events_after_disabling_with_pending_read(SessionEvent::Said("old transcript".into())).await;
    assert!(!events.iter().any(|e| matches!(
        &e.kind, EventKind::Transcript { direction, text, .. }
            if direction == "tv" && text == "old transcript"
    )));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provider_warning_read_before_disable_is_discarded_after_off() {
    let events =
        events_after_disabling_with_pending_read(SessionEvent::Warning("old warning".into())).await;
    assert!(!events.iter().any(|e| matches!(
        &e.kind, EventKind::Warning { direction: Some(id), message }
            if id == "tv" && message == "old warning"
    )));
}

async fn events_after_disabling_with_pending_read(
    pending: SessionEvent,
) -> Vec<lt_core::api::Event> {
    let h = Harness::new(Some(CONFIG));
    h.engine
        .start(StartRequest::Profile("video".into()))
        .await
        .unwrap();
    h.audio.feed("video_in").send(chunk(1, true)).unwrap();
    timeout(GATE_TIMEOUT, async {
        while h.kind.session_count() == 0 || h.kind.with_session(0, |s| s.sent().is_empty()) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("first audio sent before the gated read");

    let mut events = h.engine.subscribe();
    let (read, release) = h.kind.with_session(0, |s| {
        let gate = s.gate_next_event();
        s.emit(pending);
        gate
    });
    timeout(GATE_TIMEOUT, read).await.unwrap().unwrap();
    timeout(
        GATE_TIMEOUT,
        h.engine.set_direction_enabled("video", "tv", false),
    )
    .await
    .unwrap()
    .unwrap();
    wait_for(&mut events, |kind| matches!(
        kind, EventKind::State { direction, state: DirectionState::Off, .. } if direction == "tv"
    )).await;

    release.send(()).unwrap();
    timeout(GATE_TIMEOUT, async {
        while !h.kind.with_session(0, |s| s.closed.load(Ordering::SeqCst)) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("retired session closed");
    drain(&mut events)
}

async fn started_with_default_mic() -> Harness {
    let cfg = format!(
        "[[devices]]\nid = \"lt_speak\"\nkind = \"mic\"\ndescription = \"Speak\"\n\
         passthrough = \"mic_hw\"\noriginal_volume = 0.15\n{CONFIG}"
    );
    let h = Harness::new(Some(&cfg));
    // A default output is resolved by the adapter, so ensure it exists before routing to it.
    let device = h.config().device("lt_speak").unwrap().clone();
    lt_core::ports::DeviceBackend::create(h.devices.as_ref(), &device)
        .await
        .unwrap();
    h.devices.foreign("mic_hw", EndpointKind::Source);
    *lock(&h.outputs.default_sink) = Some(mic_play_sink("lt_speak"));

    let mut events = h.engine.subscribe();
    h.engine
        .start(StartRequest::Profile("video".into()))
        .await
        .unwrap();
    wait_for(&mut events, |kind| {
        matches!(
            kind, EventKind::Passthrough { device, target_volume, applied: true, .. }
                if device == "lt_speak" && (*target_volume - 0.15).abs() < 1e-6
        )
    })
    .await;
    assert_eq!(h.devices.passthrough_volume("lt_speak"), Some(0.15));

    h
}

#[tokio::test]
async fn restart_keeps_mic_passthrough_at_translation_volume_on_a_resolved_default_output() {
    let h = started_with_default_mic().await;
    let before = lock(&h.devices.set_volume_calls).len();
    let (opening, release) = h.audio.gate_open();
    let mut profile = h.config().profiles.pop().unwrap();
    profile.directions[0].target_language = "en".into();
    h.engine.update_profile(profile).await.unwrap();
    timeout(GATE_TIMEOUT, opening).await.unwrap().unwrap();
    let volume = h.devices.passthrough_volume("lt_speak");
    release.send(()).unwrap();
    assert_eq!(live_start_states(&h).await, [DirectionState::Idle]);
    assert_eq!(volume, Some(0.15));
    assert_eq!(h.devices.passthrough_volume("lt_speak"), Some(0.15));
    let calls = lock(&h.devices.set_volume_calls);
    assert!(
        calls[before..]
            .iter()
            .all(|(device, v)| device != "lt_speak" || (*v - 0.15).abs() < 1e-6),
        "volume writes during restart: {:?}",
        &calls[before..]
    );
}

#[tokio::test]
async fn free_tier_use_remains_in_final_usage_after_switching_to_paid() {
    let cfg = CONFIG.replace("key = \"paid\"", "key = \"free\"");
    let h = Harness::new(Some(&cfg));
    h.engine
        .start(StartRequest::Profile("video".into()))
        .await
        .unwrap();
    h.audio.feed("video_in").send(chunk(1, true)).unwrap();
    timeout(Duration::from_secs(5), async {
        while h.engine.status().await.run.unwrap().directions[0]
            .usage
            .usage
            .sent
            == 0.0
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();

    let mut profile = h.config().profiles.pop().unwrap();
    profile.directions[0].key = "paid".into();
    h.engine.update_profile(profile).await.unwrap();
    assert_eq!(live_start_states(&h).await, [DirectionState::Idle]);

    h.audio.feed("video_in").send(chunk(2, true)).unwrap();
    timeout(GATE_TIMEOUT, async {
        while h.engine.status().await.run.unwrap().directions[0]
            .usage
            .cost
            .estimate_usd
            == 0.0
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("paid audio counted");
    let end = h.engine.stop().await.unwrap();
    assert_eq!(end.usage[0].key, "paid");
    assert_eq!(end.usage[0].cost.note(), Some(FREE_TIER_NOTE));
}

#[tokio::test]
async fn accrued_paid_cost_keeps_its_tier_when_the_direction_switches_to_free() {
    let h = Harness::new(Some(CONFIG));
    h.engine
        .start(StartRequest::Profile("video".into()))
        .await
        .unwrap();
    h.audio.feed("video_in").send(chunk(1, true)).unwrap();
    let paid_cost = timeout(Duration::from_secs(5), async {
        loop {
            let cost = h.engine.status().await.run.unwrap().directions[0]
                .usage
                .cost
                .estimate_usd;
            if cost > 0.0 {
                break cost;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();

    let mut profile = h.config().profiles.pop().unwrap();
    profile.directions[0].key = "free".into();
    h.engine.update_profile(profile).await.unwrap();
    assert_eq!(live_start_states(&h).await, [DirectionState::Idle]);

    let end = h.engine.stop().await.unwrap();
    assert_eq!(end.usage[0].key, "free");
    let cost = end.usage[0].cost;
    assert!((cost.estimate_usd - paid_cost).abs() < 1e-9);
    assert_eq!(cost.tier, lt_core::config::Tier::Paid);
}

#[tokio::test]
async fn restart_keeps_mic_volume_until_first_new_route() {
    let h = started_with_default_mic().await;
    let before = lock(&h.devices.set_volume_calls).len();
    // Playback opens successfully, but the adapter has not reported Routed yet.
    *lock(&h.outputs.default_sink) = None;
    let mut profile = h.config().profiles.pop().unwrap();
    profile.directions[0].target_language = "en".into();
    h.engine.update_profile(profile).await.unwrap();
    assert_eq!(live_start_states(&h).await, [DirectionState::Idle]);
    settle().await;
    assert_eq!(h.devices.passthrough_volume("lt_speak"), Some(0.15));
    assert!(
        lock(&h.devices.set_volume_calls)[before..]
            .iter()
            .all(|(id, v)| { id != "lt_speak" || (*v - 0.15).abs() < 1e-6 })
    );

    h.devices.foreign("hdmi", EndpointKind::Sink);
    h.outputs
        .emit(1, lt_core::ports::OutputEvent::Routed("hdmi".into()));
    settle().await;
    assert_eq!(h.devices.passthrough_volume("lt_speak"), Some(1.0));
}

#[tokio::test]
async fn stopped_runner_does_not_connect_while_replacement_opens() {
    let h = Harness::new(Some(CONFIG));
    h.engine
        .start(StartRequest::Profile("video".into()))
        .await
        .unwrap();
    let old = h.audio.feed("video_in");
    let (opening, release) = h.audio.gate_open();
    h.engine
        .add_key(replace("paid", "replacement"))
        .await
        .unwrap();
    timeout(GATE_TIMEOUT, opening).await.unwrap().unwrap();
    // The old capture may still be held for handoff, or already closed.
    let _ = old.send(chunk(1, true));
    settle().await;
    let connects = h.kind.connects.load(Ordering::SeqCst);
    release.send(()).unwrap();
    assert_eq!(connects, 0, "old credential used during handoff");
    assert_eq!(live_start_states(&h).await, [DirectionState::Idle]);
    h.audio.feed("video_in").send(chunk(2, true)).unwrap();
    settle().await;
    assert_eq!(h.kind.connects.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn status_answers_while_discarding_start_after_stop() {
    use super::NowOrNever;

    let h = Harness::new(Some(CONFIG));
    let engine = h.engine.clone();
    h.audio.on_open(move |_| {
        assert!(engine.stop().now_or_never().is_none());
    });
    let (deactivating, release) = h.outputs.gate_deactivate();
    let engine = h.engine.clone();
    let host = h.host.clone();
    // The actor may block its entire runtime. Keep the timeout and gate release independent.
    let probe = tokio::task::spawn_blocking(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(async move {
                timeout(GATE_TIMEOUT, deactivating).await.unwrap().unwrap();
                let status = timeout(RESPONSE_BUDGET, engine.status()).await;
                let leased = host.active_run().unwrap().is_some();
                drop(release);
                (status, leased)
            })
    });
    let started = h.engine.start(StartRequest::Profile("video".into())).await;
    let (status, leased) = probe.await.unwrap();
    assert!(started.is_err());
    assert!(leased, "lease released before teardown finished");
    assert!(status.expect("status within 100 ms").run.is_none());
}

#[tokio::test]
async fn stop_and_status_stay_responsive_with_six_stuck_outputs() {
    use std::fmt::Write as _;

    let mut cfg = CONFIG.to_owned();
    for i in 1..6 {
        let _ = write!(
            cfg,
            r#"
[[profiles.directions]]
id = "extra{i}"
input = "source{i}"
target_language = "en"
key = "paid"
"#
        );
    }
    let h = Harness::new(Some(&cfg));
    for i in 1..6 {
        h.devices
            .foreign(&format!("source{i}"), EndpointKind::Source);
    }
    let (released, mut done) = tokio::sync::oneshot::channel();
    h.host.on_lease_release(move || {
        let _ = released.send(());
    });
    h.engine
        .start(StartRequest::Profile("video".into()))
        .await
        .unwrap();
    assert_eq!(h.outputs.count(), 6);
    let (entered, gate_releases): (Vec<_>, Vec<_>) =
        (0..6).map(|_| h.outputs.gate_deactivate()).unzip();
    let start = std::time::Instant::now();
    let end = h.engine.stop().await;
    let stop_time = start.elapsed();
    for gate in entered {
        timeout(GATE_TIMEOUT, gate).await.unwrap().unwrap();
    }

    // Keep a status request in flight across the shared teardown deadline.
    // Wall time includes any synchronous work on the only runtime thread.
    tokio::time::pause();
    let monitor = async {
        let monitoring = std::time::Instant::now();
        let mut worst = Duration::ZERO;
        loop {
            let start = std::time::Instant::now();
            let status = h.engine.status().await;
            worst = worst.max(start.elapsed());
            assert!(status.run.is_none());
            if done.try_recv().is_ok() {
                break worst;
            }
            assert!(monitoring.elapsed() < GATE_TIMEOUT, "lease still held");
        }
    };
    let (status_time, ()) = tokio::join!(monitor, tokio::time::advance(Duration::from_secs(3)));
    drop(gate_releases);
    assert!(end.is_some());
    assert!(stop_time <= RESPONSE_BUDGET, "stop took {stop_time:?}");
    assert!(
        status_time <= RESPONSE_BUDGET,
        "status took {status_time:?}"
    );
}

// Prepare without the actor so the test controls when snapshots are published
// and when a stopped runner finally gives up capture.
async fn prepare_video(h: &Harness) -> crate::run::PreparedRun {
    let (notes, _rx) = tokio::sync::mpsc::unbounded_channel();
    crate::run::start(
        h.engine.ctx.clone(),
        1,
        StartRequest::Profile("video".into()),
        notes,
        |_| {
            let (ack, ready) = tokio::sync::oneshot::channel();
            ack.send(()).unwrap();
            ready
        },
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn remembering_partial_start_keeps_only_running_resources() {
    let h = Harness::new(Some(&format!("{CONFIG}{MULTI}")));
    lock(&h.secrets.env).insert("PAID2".into(), "paid2-value".into());
    // mic_hw is missing, so only call_out fails.
    let (saved, release) = h.host.gate_after_write(&h.paths.config);
    h.engine
        .start(StartRequest::Profile("home".into()))
        .await
        .unwrap();
    timeout(GATE_TIMEOUT, saved).await.unwrap().unwrap();
    drop(release);
    assert_eq!(h.config().last_profile.as_deref(), Some("home"));
    let run = h.engine.status().await.run.unwrap();
    assert_eq!(run.directions[2].state, DirectionState::Error);
    let mut lease = h.host.active_run().unwrap().unwrap();
    lease.keys.sort_unstable();
    lease.endpoints.sort_unstable();
    assert_eq!(lease.keys, ["free", "paid"]);
    assert_eq!(lease.providers, ["p"]);
    assert_eq!(lease.endpoints, ["call_in", "video_in"]);
}

#[tokio::test]
async fn price_edit_after_partial_start_does_not_reserve_the_failed_direction() {
    let h = Harness::new(Some(&format!("{CONFIG}{MULTI}")));
    lock(&h.secrets.env).insert("PAID2".into(), "paid2-value".into());
    // mic_hw is missing, so only call_out (key paid2, provider p2) fails.
    h.engine
        .start(StartRequest::Profile("home".into()))
        .await
        .unwrap();
    let run = h.engine.status().await.run.unwrap();
    assert_eq!(run.directions[2].state, DirectionState::Error);
    until(|| h.config().last_profile.as_deref() == Some("home")).await;

    // A price edit restarts nothing, so it must not reserve what is not running.
    let draft = h.engine.export_draft().await.unwrap();
    let text = draft.text.replacen(
        "price_input_per_min = 0.02",
        "price_input_per_min = 0.03",
        1,
    );
    h.engine.apply_draft(Draft { text, ..draft }).await.unwrap();

    let mut lease = h.host.active_run().unwrap().unwrap();
    lease.keys.sort_unstable();
    assert_eq!(lease.keys, ["free", "paid"]);
    assert_eq!(lease.providers, ["p"]);
}

#[tokio::test(start_paused = true)]
async fn stopped_runner_quiesces_after_backoff() {
    use crate::run::StartOutcome;
    use std::sync::{Arc, atomic::AtomicUsize};

    let h = Harness::new(Some(CONFIG));
    h.kind
        .script(lt_testkit::Connect::Fail(lt_testkit::retryable()));
    let mut prepared = prepare_video(&h).await;
    let Some(StartOutcome::Ready(tv)) = prepared.outcomes.remove("tv") else {
        panic!("tv failed to prepare");
    };
    let runner = tv.runner;
    let shared = runner.shared.clone();
    let cancel = tv.cancel;
    let polls = Arc::new(AtomicUsize::new(0));
    let count = polls.clone();
    let task = tokio::spawn(async move {
        let mut runner = std::pin::pin!(runner.run());
        std::future::poll_fn(|cx| {
            count.fetch_add(1, Ordering::Relaxed);
            runner.as_mut().poll(cx)
        })
        .await;
    });
    h.audio.feed("video_in").send(chunk(1, true)).unwrap();
    settle().await;
    assert_eq!(h.kind.connects.load(Ordering::SeqCst), 1);
    shared.stop();
    // Past the maximum first retry delay (1.2 s), well before idle close.
    tokio::time::advance(Duration::from_secs(2)).await;
    settle().await;
    polls.store(0, Ordering::Relaxed);
    // At fixed time neither a fresh retry timer nor the audio tick is due.
    settle().await;
    let wakes = polls.load(Ordering::Relaxed);
    let _ = cancel.send(true);
    task.await.unwrap();
    assert!(wakes <= 2, "{wakes} runner polls without advancing time");
    assert_eq!(h.kind.connects.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn stop_cancels_pending_connect_before_capture_release() {
    use crate::run::StartOutcome;

    let h = Harness::new(Some(CONFIG));
    let mut prepared = prepare_video(&h).await;
    let Some(StartOutcome::Ready(tv)) = prepared.outcomes.remove("tv") else {
        panic!("tv failed to prepare");
    };
    let release = h.kind.gate_connect();
    let running = tv.spawn(None);
    h.audio.feed("video_in").send(chunk(1, true)).unwrap();
    settle().await;
    assert_eq!(h.kind.connects.load(Ordering::SeqCst), 1);
    running.shared.stop();
    settle().await;
    // A cancelled connect has dropped the receiver. Always release a surviving one.
    let cancelled = release.send(()).is_err();
    settle().await;
    let sessions = h.kind.session_count();
    let _ = running.cancel.send(true);
    running.task.await.unwrap();
    assert!(
        cancelled,
        "connect still pending after stop, opened {sessions} sessions"
    );
    assert_eq!(sessions, 0);
}

#[test]
fn queued_restart_waits_for_discarded_start_lease() {
    use crate::actor::Command;
    use tokio::sync::oneshot;

    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .max_blocking_threads(2)
        .build()
        .unwrap()
        .block_on(async {
            let h = Harness::new(Some(CONFIG));
            let (deactivating, release) = h.outputs.gate_deactivate();
            let (reply, restarted) = oneshot::channel();
            let commands = h.engine.commands.clone();
            // Both commands precede the first start's completion on this runtime.
            h.audio.on_open(move |_| {
                assert!(commands.send(Command::Stop(oneshot::channel().0)).is_ok());
                assert!(
                    commands
                        .send(Command::Start(StartRequest::Profile("video".into()), reply))
                        .is_ok()
                );
            });
            let first = h.engine.start(StartRequest::Profile("video".into())).await;
            timeout(GATE_TIMEOUT, deactivating).await.unwrap().unwrap();

            // One blocking worker holds the old output and lease. Let ready
            // tasks submit any new preparation, then drain earlier work on
            // the only remaining worker before inspecting lease attempts.
            settle().await;
            timeout(GATE_TIMEOUT, tokio::task::spawn_blocking(|| ()))
                .await
                .unwrap()
                .unwrap();
            let attempts = h.host.lease_attempts.load(Ordering::SeqCst);
            let held = h.host.active_run().unwrap().is_some();
            drop(release);
            let second = timeout(GATE_TIMEOUT, restarted).await.unwrap().unwrap();
            assert!(first.is_err());
            assert!(held);
            assert_eq!(attempts, 1, "restart attempted before old lease release");
            second.expect("queued restart succeeds after lease release");
            h.engine.shutdown().await;
        });
}
