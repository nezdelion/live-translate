//! Engine tests for audio passthrough (4.1-4.4) and single-key check (4.5).

use std::sync::atomic::Ordering;
use std::time::Duration;

use lt_core::Credential;
use lt_core::api::{
    AddKey, ApiError, DirectionState, EventKind, KeyProblem, PassthroughReason, StartRequest,
};
use lt_core::config::Tier;
use lt_core::ports::{DeviceBackend, EndpointKind, OutputEvent, PassthroughControl};
use lt_core::provider::{
    Capabilities, ProviderError, ProviderErrorKind, SessionEvent, TargetLanguages,
};
use lt_testkit::{Connect, FakeKind, FakeLoopback, chunk, lock};

use super::harness::Harness;
use super::{audio, drain, settle, until};

const PT_CONFIG: &str = r#"
[providers.p]
kind = "fake"
price_input_per_min = 0.0053
price_output_per_min = 0.0315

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
name = "video"
[[profiles.directions]]
id = "tv"
input = "lt_listen"
target_language = "ru"
key = "paid"
output = "H"

[[profiles]]
name = "call"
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

fn setup_endpoints(h: &Harness) {
    h.devices.foreign("H", EndpointKind::Sink);
    h.devices.foreign("K", EndpointKind::Sink);
    h.devices.foreign("mic_hw", EndpointKind::Source);
}

/// Feeds `count` 100 ms chunks (advancing paused time by 100 ms between each).
async fn feed_chunks(h: &Harness, endpoint: &str, count: usize, loud: bool) {
    let feed = h.audio.feed(endpoint);
    for i in 0..count {
        feed.send(chunk(i16::try_from(i).unwrap_or(i16::MAX), loud))
            .unwrap();
        tokio::time::advance(Duration::from_millis(100)).await;
        settle().await;
    }
}

#[tokio::test(start_paused = true)]
async fn speech_captured_during_blocked_send_counts_toward_fallback() {
    let h = Harness::new(Some(PT_CONFIG));
    setup_endpoints(&h);
    h.engine
        .start(StartRequest::Profile("video".into()))
        .await
        .unwrap();
    settle().await;
    feed_chunks(&h, "lt_listen", 15, true).await;
    tokio::time::advance(Duration::from_millis(1500)).await;
    settle().await;
    let (entered, release) = h.kind.gate_send();
    h.audio.feed("lt_listen").send(chunk(99, true)).unwrap();
    entered.await.unwrap();
    feed_chunks(&h, "lt_listen", 6, true).await;
    tokio::time::advance(Duration::from_millis(500)).await;
    settle().await;
    assert_eq!(h.devices.passthrough_volume("lt_listen"), Some(1.0));
    let _ = release.send(());
}

#[tokio::test(start_paused = true)]
async fn unrelated_target_change_does_not_clear_output_unavailable() {
    let cfg = format!(
        "{PT_CONFIG}\n[[profiles]]\nname = \"def\"\n[[profiles.directions]]\nid = \"d\"\ninput = \"H\"\ntarget_language = \"ru\"\nkey = \"paid\"\n"
    );
    let h = Harness::new(Some(&cfg));
    setup_endpoints(&h);
    *lock(&h.outputs.default_sink) = Some("K".into());
    h.engine
        .start(StartRequest::Profile("def".into()))
        .await
        .unwrap();
    settle().await;
    h.outputs.emit(0, OutputEvent::Unavailable("gone".into()));
    settle().await;
    assert_eq!(
        h.engine.status().await.run.unwrap().directions[0].state,
        DirectionState::OutputUnavailable
    );
    h.engine
        .set_passthrough("lt_listen", Some("K".into()), None)
        .await
        .unwrap();
    settle().await;
    assert_eq!(
        h.engine.status().await.run.unwrap().directions[0].state,
        DirectionState::OutputUnavailable
    );
}

#[tokio::test(start_paused = true)]
async fn failed_target_change_restores_previous_loopback_volume() {
    let h = Harness::new(Some(PT_CONFIG));
    setup_endpoints(&h);
    h.engine
        .start(StartRequest::Profile("video".into()))
        .await
        .unwrap();
    settle().await;
    assert_eq!(h.devices.passthrough_volume("lt_listen"), Some(0.15));
    until(|| h.config().last_profile.as_deref() == Some("video")).await;
    h.host
        .inject("config.toml", lt_testkit::Fault::NotCommitted);
    assert!(
        h.engine
            .set_passthrough("lt_listen", Some("K".into()), None)
            .await
            .is_err()
    );
    settle().await;
    assert_eq!(lock(&h.devices.loopbacks)["lt_listen"][0].target, "H");
    assert_eq!(h.devices.passthrough_volume("lt_listen"), Some(0.15));
}

#[tokio::test]
async fn passthrough_targets_with_whitespace_are_invalid() {
    let h = Harness::new(Some(PT_CONFIG));
    let mut config = h.config();
    for target in ["H ", "H K", "H\tK"] {
        config.devices[0].passthrough = Some(target.into());
        assert!(
            lt_core::validate::validate(&config, &h.kinds).is_err(),
            "accepted {target:?}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn newer_volume_notification_applies_earlier_route_change() {
    let cfg = format!(
        "{}\n[[profiles]]\nname = \"def\"\n[[profiles.directions]]\nid = \"d\"\ninput = \"H\"\ntarget_language = \"ru\"\nkey = \"paid\"\n",
        PT_CONFIG.replace("passthrough = \"H\"", "passthrough = \"K\"")
    );
    let h = Harness::new(Some(&cfg));
    setup_endpoints(&h);
    *lock(&h.outputs.default_sink) = Some("K".into());
    h.engine
        .start(StartRequest::Profile("def".into()))
        .await
        .unwrap();
    settle().await;
    assert!(!h.outputs.avoid(0).contains(&"lt_listen".to_owned()));
    let mut first = h.config();
    first.devices[0].passthrough = Some("H".into());
    let mut second = first.clone();
    second.devices[0].original_volume = Some(0.3);
    h.engine
        .commands
        .send(crate::actor::Command::Changed {
            after: Box::new(second),
            renamed: None,
            recreated: Vec::new(),
            keys_changed: Vec::new(),
        })
        .unwrap();
    h.engine
        .commands
        .send(crate::actor::Command::Changed {
            after: Box::new(first),
            renamed: None,
            recreated: Vec::new(),
            keys_changed: Vec::new(),
        })
        .unwrap();
    h.engine.status().await;
    assert!(h.outputs.avoid(0).contains(&"lt_listen".to_owned()));
}

#[tokio::test(start_paused = true)]
async fn shutdown_uses_one_deadline_for_close_and_volume_restore() {
    let h = Harness::new(Some(PT_CONFIG));
    setup_endpoints(&h);
    h.engine
        .start(StartRequest::Profile("video".into()))
        .await
        .unwrap();
    settle().await;
    h.audio.feed("lt_listen").send(chunk(1, true)).unwrap();
    settle().await;
    assert_eq!(h.kind.session_count(), 1);
    assert_eq!(h.devices.passthrough_volume("lt_listen"), Some(0.15));
    h.kind.faults.hang_close.store(true, Ordering::SeqCst);
    h.devices.hang_set_volume.store(true, Ordering::SeqCst);
    let engine = h.engine.clone();
    let shutdown = tokio::spawn(async move { engine.shutdown().await });
    settle().await;
    assert!(h.kind.faults.close_entered.load(Ordering::SeqCst));
    tokio::time::advance(Duration::from_millis(2100)).await;
    settle().await;
    assert!(
        shutdown.is_finished(),
        "shutdown exceeded the shared two-second deadline"
    );
}

// ---------------------------------------------------------------- 4.1

#[tokio::test(start_paused = true)]
async fn unanswered_speech_boundary_and_slow_send() {
    let h = Harness::new(Some(PT_CONFIG));
    setup_endpoints(&h);
    let mut events = h.engine.subscribe();
    h.engine
        .start(StartRequest::Profile("video".into()))
        .await
        .unwrap();
    settle().await;
    assert_eq!(h.devices.passthrough_volume("lt_listen"), Some(0.15));

    // Speak continuously for 3.9 s (39 chunks * 100 ms): still translating at 0.15.
    feed_chunks(&h, "lt_listen", 39, true).await;
    assert_eq!(h.devices.passthrough_volume("lt_listen"), Some(0.15));

    // Advance 0.2 s past 4.0 s: switches to 1.0 (translation lost).
    tokio::time::advance(Duration::from_millis(200)).await;
    settle().await;
    assert_eq!(h.devices.passthrough_volume("lt_listen"), Some(1.0));
    let seen = drain(&mut events);
    assert!(
        seen.iter().any(|e| matches!(
            e.kind,
            EventKind::Passthrough {
                ref device,
                target_volume,
                applied: true,
                reason: PassthroughReason::TranslationLost
            } if device == "lt_listen" && (target_volume - 1.0).abs() < 1e-6
        )),
        "{seen:?}"
    );

    // Non-empty translated audio brings volume back to 0.15.
    h.kind.with_session(0, |s| s.emit(audio(1, 0.2)));
    settle().await;
    assert_eq!(h.devices.passthrough_volume("lt_listen"), Some(0.15));

    // Slow send: speak for 3.0 s (30 chunks), then gate the next send for 2.0 s across 4.0 s.
    feed_chunks(&h, "lt_listen", 30, true).await;
    assert_eq!(h.devices.passthrough_volume("lt_listen"), Some(0.15));
    let (entered, release) = h.kind.gate_send();
    h.audio.feed("lt_listen").send(chunk(99, true)).unwrap();
    entered.await.unwrap();
    // Advance 1.1 s while send is still held -> deadline fires at 4.0 s!
    tokio::time::advance(Duration::from_millis(1100)).await;
    settle().await;
    assert_eq!(h.devices.passthrough_volume("lt_listen"), Some(1.0));
    let _ = release.send(());
    settle().await;
}

#[tokio::test(start_paused = true)]
async fn non_answers_short_sounds_goaway_replay_and_pause_stickiness() {
    let h = Harness::new(Some(PT_CONFIG));
    setup_endpoints(&h);
    h.engine
        .start(StartRequest::Profile("video".into()))
        .await
        .unwrap();
    settle().await;

    // Clap of 2 loud chunks (200 ms) then 5 s of silence stays translating.
    feed_chunks(&h, "lt_listen", 2, true).await;
    tokio::time::advance(Duration::from_secs(5)).await;
    settle().await;
    assert_eq!(h.devices.passthrough_volume("lt_listen"), Some(0.15));

    // Reset with an answer, then 1.5 s (15 chunks) of loud input + 3 s of silence -> translating.
    h.kind.with_session(0, |s| s.emit(audio(1, 0.1)));
    settle().await;
    feed_chunks(&h, "lt_listen", 15, true).await;
    tokio::time::advance(Duration::from_secs(3)).await;
    settle().await;
    assert_eq!(h.devices.passthrough_volume("lt_listen"), Some(0.15));

    // Reset, then 2.0 s (20 chunks) of loud input while provider only sends empty PCM, text, TurnComplete.
    h.kind.with_session(0, |s| s.emit(audio(2, 0.1)));
    settle().await;
    feed_chunks(&h, "lt_listen", 20, true).await;
    h.kind.with_session(0, |s| {
        s.emit(SessionEvent::Audio(Vec::new()));
        s.emit(SessionEvent::Heard("hello".into()));
        s.emit(SessionEvent::Said("привет".into()));
        s.emit(SessionEvent::TurnComplete);
    });
    tokio::time::advance(Duration::from_millis(2100)).await;
    settle().await;
    assert_eq!(h.devices.passthrough_volume("lt_listen"), Some(1.0));

    // Pause in speech while lost stays lost (no flapping).
    feed_chunks(&h, "lt_listen", 10, false).await;
    assert_eq!(h.devices.passthrough_volume("lt_listen"), Some(1.0));

    // GoAway: draining session emits audio -> does NOT count as an answer for new speech.
    h.kind.with_session(0, |s| s.emit(SessionEvent::GoAway));
    settle().await;
    h.kind.with_session(0, |s| s.emit(audio(3, 0.2)));
    settle().await;
    assert_eq!(
        h.devices.passthrough_volume("lt_listen"),
        Some(1.0),
        "draining session audio after GoAway must not recover translation"
    );

    // Replacement session (session 1) answers -> recovers to 0.15.
    h.kind.with_session(1, |s| s.emit(audio(4, 0.2)));
    settle().await;
    assert_eq!(h.devices.passthrough_volume("lt_listen"), Some(0.15));
}

#[tokio::test(start_paused = true)]
async fn silence_idle_close_and_hung_setup_after_idle() {
    let h = Harness::new(Some(PT_CONFIG));
    setup_endpoints(&h);
    h.engine
        .start(StartRequest::Profile("video".into()))
        .await
        .unwrap();
    settle().await;
    assert_eq!(h.devices.passthrough_volume("lt_listen"), Some(0.15));

    // 60 s of silence keeps translating.
    tokio::time::advance(Duration::from_secs(60)).await;
    settle().await;
    assert_eq!(h.devices.passthrough_volume("lt_listen"), Some(0.15));

    // Speak and get an answer, then 95 s of silence triggers idle close; still 0.15.
    feed_chunks(&h, "lt_listen", 10, true).await;
    h.kind.with_session(0, |s| s.emit(audio(1, 0.2)));
    settle().await;
    tokio::time::advance(Duration::from_secs(95)).await;
    settle().await;
    assert_eq!(h.devices.passthrough_volume("lt_listen"), Some(0.15));

    // Reopen with hung setup while user speaks -> loses at 4 s.
    h.kind.script(Connect::Hang);
    feed_chunks(&h, "lt_listen", 105, true).await;
    tokio::time::advance(Duration::from_millis(2000)).await;
    settle().await;
    assert_eq!(h.devices.passthrough_volume("lt_listen"), Some(1.0));
}

#[tokio::test(start_paused = true)]
async fn duplex_429_on_one_side_and_fatal_invalid_key() {
    let h = Harness::new(Some(PT_CONFIG));
    setup_endpoints(&h);
    h.engine
        .start(StartRequest::Profile("call".into()))
        .await
        .unwrap();
    settle().await;
    assert_eq!(h.devices.passthrough_volume("lt_listen"), Some(0.15));
    assert_eq!(h.devices.passthrough_volume("lt_speak"), Some(0.0));

    // Open both sessions with a short utterance + answer.
    feed_chunks(&h, "lt_listen", 5, true).await;
    feed_chunks(&h, "mic_hw", 5, true).await;
    h.kind.with_session(0, |s| s.emit(audio(1, 0.1)));
    h.kind.with_session(1, |s| s.emit(audio(2, 0.1)));
    settle().await;

    // Direction A gets GoAway and replacement fails with 429 (Quota) while A keeps speaking.
    h.kind.script(Connect::Fail(ProviderError::new(
        ProviderErrorKind::Quota,
        "429",
    )));
    h.kind.with_session(0, |s| s.emit(SessionEvent::GoAway));
    settle().await;
    feed_chunks(&h, "lt_listen", 110, true).await;
    tokio::time::advance(Duration::from_millis(2000)).await;
    settle().await;
    assert_eq!(h.devices.passthrough_volume("lt_listen"), Some(1.0));
    assert_eq!(
        h.devices.passthrough_volume("lt_speak"),
        Some(0.0),
        "B stays translating"
    );

    // Fatal invalid key ends the run and restores both devices to 1.0.
    h.kind.with_session(1, |s| s.fail(lt_testkit::fatal()));
    settle().await;
    assert_eq!(h.devices.passthrough_volume("lt_listen"), Some(1.0));
    assert_eq!(h.devices.passthrough_volume("lt_speak"), Some(1.0));
}

#[tokio::test(start_paused = true)]
async fn aggregation_output_unavailable_transcript_only_and_default_loop() {
    // Two directions outputting to `lt_speak`: stays 0.0 while at least one translates.
    let shared_cfg = format!(
        "{PT_CONFIG}\n[[profiles]]\nname = \"shared\"\n\
        [[profiles.directions]]\nid = \"d1\"\ninput = \"lt_listen\"\ntarget_language = \"ru\"\nkey = \"paid\"\noutput = \"lt_speak\"\n\
        [[profiles.directions]]\nid = \"d2\"\ninput = \"mic_hw\"\ntarget_language = \"en\"\nkey = \"free\"\noutput = \"lt_speak\"\n"
    );
    let h = Harness::new(Some(&shared_cfg));
    setup_endpoints(&h);
    h.engine
        .start(StartRequest::Profile("shared".into()))
        .await
        .unwrap();
    settle().await;
    assert_eq!(h.devices.passthrough_volume("lt_speak"), Some(0.0));

    // OutputUnavailable on direction 0 only -> direction 1 still translates -> stays 0.0.
    h.outputs.emit(0, OutputEvent::Unavailable("gone".into()));
    settle().await;
    assert_eq!(h.devices.passthrough_volume("lt_speak"), Some(0.0));

    // OutputUnavailable on direction 1 too -> goes to 1.0, and translated audio does NOT override.
    h.outputs.emit(1, OutputEvent::Unavailable("gone".into()));
    settle().await;
    assert_eq!(h.devices.passthrough_volume("lt_speak"), Some(1.0));
    feed_chunks(&h, "mic_hw", 5, true).await;
    h.kind.with_session(0, |s| s.emit(audio(1, 0.1)));
    settle().await;
    assert_eq!(h.devices.passthrough_volume("lt_speak"), Some(1.0));

    // Stop restores everything.
    h.engine.stop().await;
    settle().await;
    assert_eq!(h.devices.passthrough_volume("lt_listen"), Some(1.0));
    assert_eq!(h.devices.passthrough_volume("lt_speak"), Some(1.0));

    // Transcript-only direction controls nothing.
    let subs = FakeKind::new(
        "subs",
        Capabilities {
            speech_output: false,
            voice_selection: false,
            voice_replication: false,
            echo: false,
            source_auto_detect: true,
            source_selection: false,
            target_languages: TargetLanguages::Any,
        },
    );
    let subs_cfg = format!(
        "{PT_CONFIG}\n[providers.sub]\nkind = \"subs\"\n[keys.sub]\nprovider = \"sub\"\ntier = \"paid\"\nenv_var = \"PAID\"\n\
        [[profiles]]\nname = \"sub\"\n[[profiles.directions]]\nid = \"s\"\ninput = \"lt_listen\"\ntarget_language = \"ru\"\nkey = \"sub\"\n"
    );
    let hs = Harness::with_kinds(Some(&subs_cfg), &[subs]);
    setup_endpoints(&hs);
    hs.engine
        .start(StartRequest::Profile("sub".into()))
        .await
        .unwrap();
    settle().await;
    assert_eq!(hs.devices.passthrough_volume("lt_listen"), Some(1.0));

    // Default output K -> lt_listen (passes to H) -> K with input H.
    let def_cfg = format!(
        "{PT_CONFIG}\n[[profiles]]\nname = \"def\"\n[[profiles.directions]]\nid = \"d\"\ninput = \"H\"\ntarget_language = \"ru\"\nkey = \"paid\"\n"
    );
    let hd = Harness::new(Some(&def_cfg));
    setup_endpoints(&hd);
    *lock(&hd.outputs.default_sink) = Some("K".into());
    hd.engine
        .start(StartRequest::Profile("def".into()))
        .await
        .unwrap();
    settle().await;
    assert_eq!(
        hd.engine.status().await.run.unwrap().directions[0].state,
        DirectionState::Idle
    );
    // Switch default output to `lt_listen` (which passes through to `H`) -> loop detected!
    hd.outputs.emit(0, OutputEvent::Routed("lt_listen".into()));
    settle().await;
    assert_eq!(
        hd.engine.status().await.run.unwrap().directions[0].state,
        DirectionState::OutputUnavailable
    );
    // Switch default output back to `K` -> resumes!
    hd.outputs.emit(0, OutputEvent::Routed("K".into()));
    settle().await;
    assert_eq!(
        hd.engine.status().await.run.unwrap().directions[0].state,
        DirectionState::Idle
    );
}

// ---------------------------------------------------------------- 4.2

#[tokio::test(start_paused = true)]
async fn applier_latest_wins_retry_reconcile_switch_and_default_change() {
    let h = Harness::new(Some(PT_CONFIG));
    setup_endpoints(&h);
    let mut events = h.engine.subscribe();

    // Gate the initial volume write so a newer target overtakes it.
    let (entered, release) = h.devices.gate_set_volume();
    h.engine
        .start(StartRequest::Profile("video".into()))
        .await
        .unwrap();
    entered.await.unwrap();
    // While 0.15 write is in flight, update original_volume to 0.30, then 0.45.
    h.engine
        .set_passthrough("lt_listen", None, Some(0.30))
        .await
        .unwrap();
    h.engine
        .set_passthrough("lt_listen", None, Some(0.45))
        .await
        .unwrap();
    let _ = release.send(());
    settle().await;
    assert_eq!(h.devices.passthrough_volume("lt_listen"), Some(0.45));

    // Stream recreated at 1.0 with same index -> corrected within 5 s reconcile.
    lock(&h.devices.loopbacks).get_mut("lt_listen").unwrap()[0].volume = 1.0;
    tokio::time::advance(Duration::from_secs(5)).await;
    settle().await;
    assert_eq!(h.devices.passthrough_volume("lt_listen"), Some(0.45));

    // Failed write then successful retry publishes applied=false then applied=true.
    let _ = drain(&mut events);
    h.devices.fail_set_volume.store(true, Ordering::SeqCst);
    h.engine
        .set_passthrough("lt_listen", None, Some(0.25))
        .await
        .unwrap();
    settle().await;
    let first = drain(&mut events);
    assert!(
        first.iter().any(|e| matches!(
            e.kind,
            EventKind::Passthrough {
                ref device,
                applied: false,
                ..
            } if device == "lt_listen"
        )),
        "{first:?}"
    );
    h.devices.fail_set_volume.store(false, Ordering::SeqCst);
    tokio::time::advance(Duration::from_secs(5)).await;
    settle().await;
    let retry = drain(&mut events);
    assert!(
        retry.iter().any(|e| matches!(
            e.kind,
            EventKind::Passthrough {
                ref device,
                applied: true,
                ..
            } if device == "lt_listen"
        )),
        "{retry:?}"
    );
    assert_eq!(h.devices.passthrough_volume("lt_listen"), Some(0.25));

    // Switch call -> video (without lt_speak) with one failed restore: restored at next reconcile.
    h.engine
        .start(StartRequest::Profile("call".into()))
        .await
        .unwrap();
    settle().await;
    assert_eq!(h.devices.passthrough_volume("lt_speak"), Some(0.0));
    h.devices.fail_set_volume_once.store(true, Ordering::SeqCst);
    h.engine
        .start(StartRequest::Profile("video".into()))
        .await
        .unwrap();
    tokio::time::advance(Duration::from_secs(5)).await;
    settle().await;
    assert_eq!(h.devices.passthrough_volume("lt_speak"), Some(1.0));

    // `devices()` reflects target_volume, reason, applied (lagged subscriber recovery).
    let list = h.engine.devices().await.unwrap();
    let listen = list
        .devices
        .iter()
        .find(|d| d.device.id == "lt_listen")
        .unwrap()
        .passthrough
        .as_ref()
        .unwrap();
    assert_eq!(listen.target_volume, Some(0.25));
    assert_eq!(listen.reason, Some(PassthroughReason::Translating));
    assert_eq!(listen.applied, Some(true));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hung_pactl_does_not_block_stop_status_and_shutdown_reports_unrestored_ids() {
    let h = Harness::new(Some(PT_CONFIG));
    setup_endpoints(&h);
    let mut events = h.engine.subscribe();
    h.engine
        .start(StartRequest::Profile("call".into()))
        .await
        .unwrap();
    until(|| h.devices.passthrough_volume("lt_listen") == Some(0.15)).await;
    until(|| h.devices.passthrough_volume("lt_speak") == Some(0.0)).await;

    // Make volume commands hang, then stop and status must finish under 100 ms.
    h.devices.hang_set_volume.store(true, Ordering::SeqCst);
    let started = std::time::Instant::now();
    let end = h.engine.stop().await;
    let status = h.engine.status().await;
    assert!(
        started.elapsed() < Duration::from_millis(100),
        "stop+status took {:?}",
        started.elapsed()
    );
    assert!(end.is_some());
    assert!(status.run.is_none());

    // Shutdown finishes within ~2 s and names both exact device ids.
    let shut_start = std::time::Instant::now();
    let report = h.engine.shutdown().await;
    let shut_took = shut_start.elapsed();
    assert!(
        shut_took < Duration::from_secs(4),
        "shutdown took {shut_took:?}"
    );
    assert!(
        report.abandoned.iter().any(|s| s.contains("lt_listen")),
        "{:?}",
        report.abandoned
    );
    assert!(
        report.abandoned.iter().any(|s| s.contains("lt_speak")),
        "{:?}",
        report.abandoned
    );
    // Exactly one RunEnded published.
    let ended_count = drain(&mut events)
        .iter()
        .filter(|e| matches!(e.kind, EventKind::RunEnded(_)))
        .count();
    assert_eq!(ended_count, 1);
}

// ---------------------------------------------------------------- 4.3

#[tokio::test(start_paused = true)]
async fn live_passthrough_changes_keep_run_guard_loops_and_order_sliders() {
    let h = Harness::new(Some(PT_CONFIG));
    setup_endpoints(&h);
    let mut events = h.engine.subscribe();
    let run_id = h
        .engine
        .start(StartRequest::Profile("video".into()))
        .await
        .unwrap();
    settle().await;
    let _ = drain(&mut events);

    // Live volume change keeps run_id, no RunEnded, reason UserChange.
    h.engine
        .set_passthrough("lt_listen", None, Some(0.30))
        .await
        .unwrap();
    settle().await;
    assert_eq!(h.engine.status().await.run.unwrap().run_id, run_id);
    assert_eq!(h.devices.passthrough_volume("lt_listen"), Some(0.30));
    let seen = drain(&mut events);
    assert!(
        !seen
            .iter()
            .any(|e| matches!(e.kind, EventKind::RunEnded(_)))
    );
    assert!(seen.iter().any(|e| matches!(
        e.kind,
        EventKind::Passthrough {
            ref device,
            reason: PassthroughReason::UserChange,
            ..
        } if device == "lt_listen"
    )));

    // Live target change to K keeps run_id and applies current 0.30 volume even without --volume.
    h.engine
        .set_passthrough("lt_listen", Some("K".into()), None)
        .await
        .unwrap();
    settle().await;
    assert_eq!(h.engine.status().await.run.unwrap().run_id, run_id);
    assert_eq!(lock(&h.devices.loopbacks)["lt_listen"][0].target, "K");
    assert_eq!(h.devices.passthrough_volume("lt_listen"), Some(0.30));

    // Repeated same target when graph matches is a no-op; leftover wrong target is repaired.
    let before_cfg = h.config_text();
    h.engine
        .set_passthrough("lt_listen", Some("K".into()), None)
        .await
        .unwrap();
    assert_eq!(h.config_text(), before_cfg);
    lock(&h.devices.loopbacks).insert(
        "lt_listen".into(),
        vec![FakeLoopback {
            target: "H".into(),
            volume: 1.0,
            link: lt_core::api::PassthroughLink::Linked,
        }],
    );
    h.engine
        .set_passthrough("lt_listen", Some("K".into()), None)
        .await
        .unwrap();
    assert_eq!(lock(&h.devices.loopbacks)["lt_listen"][0].target, "K");

    // Live volume change during fallback stays at 1.0, applies when translation resumes.
    feed_chunks(&h, "lt_listen", 105, true).await;
    tokio::time::advance(Duration::from_secs(2)).await;
    settle().await;
    assert_eq!(h.devices.passthrough_volume("lt_listen"), Some(1.0));
    h.engine
        .set_passthrough("lt_listen", None, Some(0.10))
        .await
        .unwrap();
    settle().await;
    assert_eq!(h.devices.passthrough_volume("lt_listen"), Some(1.0));
    h.kind.with_session(0, |s| s.emit(audio(1, 0.2)));
    settle().await;
    assert_eq!(h.devices.passthrough_volume("lt_listen"), Some(0.10));

    // Live target change creating a loop is refused.
    h.engine.stop().await;
    settle().await;
    let loop_cfg = format!(
        "{}\n[[profiles]]\nname = \"loop_test\"\n[[profiles.directions]]\nid = \"d\"\ninput = \"H\"\ntarget_language = \"ru\"\nkey = \"paid\"\noutput = \"lt_listen\"\n",
        PT_CONFIG.replace("passthrough = \"H\"", "passthrough = \"K\"")
    );
    let hl = Harness::new(Some(&loop_cfg));
    setup_endpoints(&hl);
    hl.engine
        .start(StartRequest::Profile("loop_test".into()))
        .await
        .unwrap();
    settle().await;
    let err = hl
        .engine
        .set_passthrough("lt_listen", Some("H".into()), None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("feedback loop"), "{err}");
    assert_eq!(lock(&hl.devices.loopbacks)["lt_listen"][0].target, "K");
}

// ---------------------------------------------------------------- 4.4

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restore_passthrough_fresh_install_unreadable_lease_and_lock_race() {
    // Fresh install: restore_passthrough creates no config or persistence files.
    let fresh = Harness::new(None);
    fresh.engine.restore_passthrough().await.unwrap();
    assert!(!fresh.paths.config.exists());

    // Unreadable lease counts as active -> volume is NOT changed.
    let h = Harness::new(Some(PT_CONFIG));
    setup_endpoints(&h);
    let dev = h.config().device("lt_listen").unwrap().clone();
    h.devices.create(&dev).await.unwrap();
    h.devices.set_volume("lt_listen", 0.15).await.unwrap();
    let lease_dir = h.runtime_dir().join("live-translate");
    std::fs::create_dir_all(&lease_dir).unwrap();
    std::fs::write(lease_dir.join("run.json"), "not valid json {{{").unwrap();
    // Hold run.lock so active_run() tries to read the corrupt run.json.
    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(lease_dir.join("run.lock"))
        .unwrap();
    lock_file.lock().unwrap();
    h.engine.restore_passthrough().await.unwrap();
    assert_eq!(
        h.devices.passthrough_volume("lt_listen"),
        Some(0.15),
        "unreadable lease must not change volume"
    );
    drop(lock_file);

    // A failure is told.
    h.devices.fail_set_volume_once.store(true, Ordering::SeqCst);
    assert!(h.engine.restore_passthrough().await.is_err());

    // Race: restore paused after lease check while another engine starts a run; start waits.
    let (entered, release) = h.devices.gate_set_volume();
    let restore_engine = h.engine.clone();
    let restore_task = tokio::spawn(async move { restore_engine.restore_passthrough().await });
    entered.await.unwrap();

    let other = h.sibling();
    let start_task =
        tokio::spawn(async move { other.start(StartRequest::Profile("video".into())).await });
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(
        !start_task.is_finished(),
        "start must wait for state_lock while restore writes volumes"
    );
    let _ = release.send(());
    restore_task.await.unwrap().unwrap();
    let run_id = start_task.await.unwrap().unwrap();
    assert!(run_id > 0);
}

// ---------------------------------------------------------------- 4.5

#[tokio::test]
async fn check_key_verifies_only_one_key_with_warnings_and_errors() {
    let h = Harness::new(Some(PT_CONFIG));

    // Shared value between paid and free: only `paid` reaches provider, warning mentions both.
    lock(&h.secrets.env).insert("PAID".into(), "same-secret".into());
    lock(&h.secrets.env).insert("FREE".into(), "same-secret".into());
    *lock(&h.secrets.fallback_warning) = Some("secret store unavailable".into());
    let report = h.engine.check_key("paid").await.unwrap();
    assert_eq!(report.checks.len(), 1);
    assert_eq!(report.checks[0].name, "paid");
    assert_eq!(report.checks[0].result, Ok(()));
    assert_eq!(lock(&h.kind.verified).len(), 1);
    assert!(
        report.warnings.iter().any(|w| w.contains("same key value")),
        "{:?}",
        report.warnings
    );
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.contains("secret store unavailable")),
        "{:?}",
        report.warnings
    );

    // Free key is marked free.
    let free_report = h.engine.check_key("free").await.unwrap();
    assert_eq!(free_report.checks[0].tier, Tier::Free);
    assert!(free_report.checks[0].note().is_some());

    // Unknown key -> NotFound without connection.
    let before = lock(&h.kind.verified).len();
    assert!(matches!(
        h.engine.check_key("nope").await,
        Err(ApiError::NotFound(_))
    ));
    assert_eq!(lock(&h.kind.verified).len(), before);

    // Key without a value -> Unusable without connection.
    h.engine
        .add_key(AddKey {
            name: "empty".into(),
            provider: "p".into(),
            tier: Tier::Paid,
            env_var: None,
            value: None,
            replace: false,
        })
        .await
        .unwrap();
    let empty_report = h.engine.check_key("empty").await.unwrap();
    assert!(matches!(
        empty_report.checks[0].result,
        Err(KeyProblem::Unusable(_))
    ));
    assert_eq!(lock(&h.kind.verified).len(), before);

    // Failing check (`"bad"`): Provider error with cleaned reason.
    h.engine
        .add_key(AddKey {
            name: "broken".into(),
            provider: "p".into(),
            tier: Tier::Paid,
            env_var: None,
            value: Some(Credential::new("bad")),
            replace: false,
        })
        .await
        .unwrap();
    let bad_report = h.engine.check_key("broken").await.unwrap();
    assert!(matches!(
        &bad_report.checks[0].result,
        Err(KeyProblem::Provider(e)) if e.kind == ProviderErrorKind::InvalidKey
    ));

    // Unapproved key -> Unusable without connection.
    let draft = h.engine.export_draft().await.unwrap();
    let edited = draft.text.replace(
        "[providers.p]\n",
        "[providers.p]\nsession_endpoint = \"wss://other.example/ws\"\n",
    );
    h.engine
        .apply_draft(lt_core::api::Draft {
            text: edited,
            ..draft
        })
        .await
        .unwrap();
    let before_unapproved = lock(&h.kind.verified).len();
    let unapproved_report = h.engine.check_key("paid").await.unwrap();
    assert!(matches!(
        &unapproved_report.checks[0].result,
        Err(KeyProblem::Unusable(msg)) if msg.contains("not approved")
    ));
    assert_eq!(lock(&h.kind.verified).len(), before_unapproved);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn foreign_process_run_status_refusal_and_retry_guard() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};

    // Reuse `tests::lease::child` to hold a real cross-process run lease on `video`.
    let cfg = PT_CONFIG.replace("output = \"H\"", "");
    let h = Harness::new(Some(&cfg));
    setup_endpoints(&h);
    let dev = h.config().device("lt_listen").unwrap().clone();
    h.devices.create(&dev).await.unwrap();

    std::fs::write(h.root.join("go"), "").unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "tests::lease::child", "--nocapture"])
        .env("LT_TEST_CHILD_ROOT", &h.root)
        .env("LT_TEST_CHILD_START", "profile:video")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    loop {
        line.clear();
        assert!(out.read_line(&mut line).unwrap() > 0, "child exited");
        if line.trim_end() == "CHILD ok" {
            break;
        }
    }
    let pid = child.id();

    // `devices()` from this process shows target/reason/applied as unknown with the child's owner.
    let list = h.engine.devices().await.unwrap();
    let pt = list
        .devices
        .iter()
        .find(|d| d.device.id == "lt_listen")
        .unwrap()
        .passthrough
        .as_ref()
        .unwrap();
    assert_eq!(pt.target_volume, None);
    assert_eq!(pt.reason, None);
    assert_eq!(pt.applied, None);
    let owner = pt.owner.as_ref().expect("foreign owner");
    assert_eq!(owner.pid, pid);
    assert_eq!(owner.profile.as_deref(), Some("video"));

    // Wait for the child's background `remember(last_profile)` save before snapshotting config.
    until(|| h.config().last_profile.as_deref() == Some("video")).await;
    // `set_passthrough` and `remove_passthrough` return `RunElsewhere` and change nothing.
    let cfg_before = h.config_text();
    assert!(matches!(
        h.engine.set_passthrough("lt_listen", Some("K".into()), None).await,
        Err(ApiError::RunElsewhere(info)) if info.pid == pid
    ));
    assert!(matches!(
        h.engine.remove_passthrough("lt_listen").await,
        Err(ApiError::RunElsewhere(info)) if info.pid == pid
    ));
    assert_eq!(h.config_text(), cfg_before);
    assert_eq!(lock(&h.devices.loopbacks)["lt_listen"][0].target, "H");

    // Stale restore retry in this process does NOT overwrite volume while child holds the lease.
    h.devices.set_volume("lt_listen", 0.15).await.unwrap();
    h.engine.restore_passthrough().await.unwrap();
    assert_eq!(h.devices.passthrough_volume("lt_listen"), Some(0.15));

    let _ = child.kill();
    let _ = child.wait();
}

#[tokio::test(start_paused = true)]
async fn live_target_change_updates_routing_guard_and_concurrent_sliders_end_at_last_saved() {
    let cfg = format!(
        "{}\n[[profiles]]\nname = \"def\"\n[[profiles.directions]]\nid = \"d\"\ninput = \"H\"\ntarget_language = \"ru\"\nkey = \"paid\"\n",
        PT_CONFIG.replace("passthrough = \"H\"", "passthrough = \"K\"")
    );
    let h = Harness::new(Some(&cfg));
    setup_endpoints(&h);
    *lock(&h.outputs.default_sink) = Some("K".into());
    h.engine
        .start(StartRequest::Profile("def".into()))
        .await
        .unwrap();
    settle().await;
    assert!(!h.outputs.avoid(0).contains(&"lt_listen".to_owned()));

    // Change lt_listen passthrough from K to H -> running direction's `avoid` now includes `lt_listen`.
    h.engine
        .set_passthrough("lt_listen", Some("H".into()), None)
        .await
        .unwrap();
    settle().await;
    assert!(h.outputs.avoid(0).contains(&"lt_listen".to_owned()));

    // Concurrent slider changes end at the last saved value in config.
    let h2 = Harness::new(Some(PT_CONFIG));
    setup_endpoints(&h2);
    h2.engine
        .start(StartRequest::Profile("video".into()))
        .await
        .unwrap();
    settle().await;
    let e1 = h2.engine.clone();
    let e2 = h2.engine.clone();
    let (r1, r2) = tokio::join!(
        e1.set_passthrough("lt_listen", None, Some(0.20)),
        e2.set_passthrough("lt_listen", None, Some(0.40)),
    );
    r1.unwrap();
    r2.unwrap();
    settle().await;
    let saved = h2
        .config()
        .device("lt_listen")
        .unwrap()
        .effective_original_volume();
    assert_eq!(h2.devices.passthrough_volume("lt_listen"), Some(saved));
}
