//! 7.5: the engine actor through the public handle. Hanging adapters run in real time with
//! short timeouts.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use lt_core::api::{ApiError, Delivery, Draft, EventKind, Outcome, RunId, Settings, StartRequest};
use lt_core::config::{Device, DeviceKind, Direction};
use lt_core::ports::{Endpoint, EndpointKind, HostServices};
use lt_core::provider::{ProviderErrorKind, SessionEvent};
use tokio::time::timeout;

use super::harness::{CONFIG, Harness};
use super::{audio, drain, until, wait_for};
use lt_testkit::{Connect, Played, chunk, fatal, lock};

const TWO_WAY: &str = r#"
[[devices]]
id = "call_in"
kind = "speaker"
description = "Call"

[[devices]]
id = "call_mic"
kind = "mic"
description = "Call mic"

[[profiles]]
name = "both"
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

[[profiles]]
name = "call"
[[profiles.directions]]
id = "call_out"
input = "video_in"
target_language = "ru"
key = "paid"
output = "call_mic"
"#;

fn harness() -> Harness {
    Harness::new(Some(&format!("{CONFIG}{TWO_WAY}")))
}

async fn start(h: &Harness, name: &str) -> RunId {
    h.engine
        .start(StartRequest::Profile(name.into()))
        .await
        .unwrap()
}

/// Starts `video` and opens its session with one loud chunk.
async fn speaking(h: &Harness) -> RunId {
    let id = start(h, "video").await;
    h.audio.feed("video_in").send(chunk(1, true)).unwrap();
    until(|| h.kind.session_count() == 1).await;
    id
}

/// Fails if `future` takes longer than `limit`.
async fn quick<F: Future>(limit: u64, future: F) -> F::Output {
    timeout(Duration::from_millis(limit), future)
        .await
        .expect("answered at once")
}

#[tokio::test(flavor = "multi_thread")]
async fn last_without_history_starts_the_only_profile() {
    let h = harness();
    h.engine.delete_profile("both").await.unwrap();
    assert!(matches!(
        h.engine.start(StartRequest::Last).await,
        Err(ApiError::NoDefaultProfile { .. })
    ));
    h.engine.delete_profile("call").await.unwrap();
    h.engine.start(StartRequest::Last).await.unwrap();
    let run = h.engine.status().await.run.unwrap();
    assert_eq!(run.profile.as_deref(), Some("video"));
}

#[tokio::test(flavor = "multi_thread")]
async fn starts_named_last_and_ad_hoc_and_switches() {
    let h = harness();
    let mut events = h.engine.subscribe();
    match h.engine.start(StartRequest::Last).await {
        Err(ApiError::NoDefaultProfile { profiles }) => {
            assert_eq!(profiles, ["video", "both", "call"]);
        }
        other => panic!("expected NoDefaultProfile, got {other:?}"),
    }
    let first = start(&h, "video").await;
    until(|| h.config().last_profile.as_deref() == Some("video")).await;
    let second = h.engine.start(StartRequest::Last).await.unwrap();
    let third = h
        .engine
        .start(StartRequest::AdHoc(Direction::new(
            "adhoc", "call_in", "en", "free",
        )))
        .await
        .unwrap();
    let status = h.engine.status().await;
    let run = status.run.unwrap();
    assert_eq!((run.run_id, run.profile), (third, None));
    assert_eq!(h.config().last_profile.as_deref(), Some("video"));

    let events = drain(&mut events);
    let lifecycle: Vec<_> = events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::RunStarted { .. } => Some(("started", e.run_id.unwrap())),
            EventKind::RunEnded(_) => Some(("ended", e.run_id.unwrap())),
            _ => None,
        })
        .collect();
    assert_eq!(
        lifecycle,
        [
            ("started", first),
            ("ended", first),
            ("started", second),
            ("ended", second),
            ("started", third)
        ]
    );
    assert!(events.windows(2).all(|w| w[0].seq < w[1].seq));
    // Direction tasks of the running profile may publish after the status snapshot.
    assert!(events.iter().any(|e| e.seq == status.seq));
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_is_immediate_and_teardown_holds_the_lease_until_done() {
    let h = harness();
    let mut events = h.engine.subscribe();
    h.kind.faults.hang_close.store(true, Ordering::SeqCst);
    let id = speaking(&h).await;
    h.kind.with_session(0, |s| s.emit(audio(5, 0.5)));
    until(|| h.outputs.log(0).contains(&Played::Push(0, 5))).await;

    let end = quick(100, h.engine.stop()).await.unwrap();
    assert_eq!(end.run_id, id);
    assert!((end.usage[0].usage.received - 0.5).abs() < 1e-9);
    assert_eq!(h.outputs.log(0).last(), Some(&Played::Deactivate));
    // Output of the stopped run neither plays nor counts.
    h.kind.with_session(0, |s| s.emit(audio(6, 0.5)));
    let status = quick(100, h.engine.status()).await;
    assert!(status.run.is_none());
    assert_eq!(status.last_outcome.unwrap().usage, end.usage);
    assert!(!h.outputs.log(0).contains(&Played::Push(0, 6)));

    // The stuck close keeps the lease: another engine cannot start yet.
    let other = h.sibling();
    assert!(matches!(
        other.start(StartRequest::Profile("both".into())).await,
        Err(ApiError::RunElsewhere(_))
    ));
    // A start here waits for the teardown, which gives up after its budget.
    let since = Instant::now();
    start(&h, "video").await;
    assert!(since.elapsed() < Duration::from_secs(3));
    let warning = wait_for(&mut events, |k| matches!(k, EventKind::Warning { .. })).await;
    let EventKind::Warning { message, .. } = warning.kind else {
        unreachable!()
    };
    assert_eq!(message, "teardown abandoned: direction tv: session close");
}

#[tokio::test(flavor = "multi_thread")]
async fn status_and_stop_answer_while_adapters_hang() {
    // Capture open hangs: the start is cancelled by stop.
    let h = harness();
    h.audio.hang_open.store(true, Ordering::SeqCst);
    let engine = h.engine.clone();
    let starting =
        tokio::spawn(async move { engine.start(StartRequest::Profile("video".into())).await });
    until(|| h.devices.names().contains(&"video_in".to_owned())).await;
    assert!(
        quick(100, h.engine.status())
            .await
            .run
            .is_some_and(|r| r.directions[0].state == lt_core::api::DirectionState::Starting)
    );
    assert!(quick(100, h.engine.stop()).await.is_none());
    assert!(quick(100, starting).await.unwrap().is_err());
    h.audio.hang_open.store(false, Ordering::SeqCst);

    // Connect hangs.
    h.kind.script(Connect::Hang);
    start(&h, "video").await;
    h.audio.feed("video_in").send(chunk(1, true)).unwrap();
    until(|| h.kind.connects.load(Ordering::SeqCst) == 1).await;
    quick(100, h.engine.status()).await;
    quick(100, h.engine.stop()).await.unwrap();

    // Sending hangs.
    h.kind.faults.hang_send.store(true, Ordering::SeqCst);
    speaking(&h).await;
    quick(100, h.engine.status()).await;
    quick(100, h.engine.stop()).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn fatal_error_stops_only_its_direction_and_survives_an_event_flood() {
    let h = harness();
    let mut events = h.engine.subscribe();
    start(&h, "both").await;
    h.audio.feed("video_in").send(chunk(1, true)).unwrap();
    until(|| h.kind.session_count() == 1).await;
    h.audio.feed("call_in").send(chunk(1, true)).unwrap();
    until(|| h.kind.session_count() == 2).await;
    h.kind.with_session(0, |s| {
        for i in 0..2000 {
            s.emit(SessionEvent::Said(format!("line {i}")));
        }
        s.fail(fatal());
    });
    // Direction `tv` goes to Error while `call_in` keeps running.
    timeout(Duration::from_secs(5), async {
        loop {
            if let Some(run) = h.engine.status().await.run
                && run.directions[0].state == lt_core::api::DirectionState::Error
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert!(!h.kind.with_session(1, |s| s.closed.load(Ordering::SeqCst)));

    // Failing the last remaining direction ends the run with a fatal outcome.
    h.kind.with_session(1, |s| s.fail(fatal()));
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

    let outcome = h.engine.status().await.last_outcome.unwrap().outcome;
    let Outcome::Fatal(error) = outcome else {
        panic!("expected a fatal outcome, got {outcome:?}")
    };
    assert_eq!(error.direction.as_deref(), Some("call_in"));
    assert_eq!(error.key.as_deref(), Some("free"));
    assert_eq!(error.kind, Some(ProviderErrorKind::InvalidKey));
    assert!(matches!(events.recv().await, Some(Delivery::Lagged(_))));
}

#[tokio::test(flavor = "multi_thread")]
async fn shutdown_reports_work_abandoned_at_the_deadline() {
    let h = harness();
    h.kind.faults.hang_close.store(true, Ordering::SeqCst);
    speaking(&h).await;
    let report = quick(3000, h.engine.shutdown()).await;
    assert!(matches!(report.end.unwrap().outcome, Outcome::Stopped));
    assert_eq!(report.abandoned, ["direction tv: session close"]);
    assert!(h.host.active_run().unwrap().is_none());
    assert!(h.engine.start(StartRequest::Last).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_start_leaves_nothing_running() {
    let h = harness();
    h.devices.fail_create.store(true, Ordering::SeqCst);
    assert!(
        h.engine
            .start(StartRequest::Profile("video".into()))
            .await
            .is_err()
    );
    assert!(h.engine.status().await.run.is_none());
    assert!(h.host.active_run().unwrap().is_none());
    h.devices.fail_create.store(false, Ordering::SeqCst);
    start(&h, "video").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn start_creates_missing_devices_and_refuses_taken_names() {
    let h = harness();
    h.devices.foreign("call_mic_play", EndpointKind::Sink);
    let message = h
        .engine
        .start(StartRequest::Profile("call".into()))
        .await
        .unwrap_err()
        .to_string();
    assert!(
        message.contains("`call_mic_play` of device `call_mic` is taken"),
        "{message}"
    );
    assert_eq!(h.devices.names(), ["call_mic_play"]);

    start(&h, "video").await;
    assert_eq!(h.devices.names(), ["call_mic_play", "video_in"]);

    // A device left partly present is rebuilt.
    lock(&h.devices.live).retain(|e| e.name == "video_in");
    let source = Endpoint {
        name: "call_mic".into(),
        description: "Call mic".into(),
        kind: EndpointKind::Source,
        managed: Some("call_mic".into()),
    };
    lock(&h.devices.live).push(source);
    start(&h, "call").await;
    assert_eq!(h.devices.names(), ["video_in", "call_mic_play", "call_mic"]);
}

/// A microphone left on the server after its config entry is gone: its backing sink is not
/// known from the config, so a run could hear its own translation. Runs refuse orphans.
#[tokio::test(flavor = "multi_thread")]
async fn start_refuses_an_orphan_device() {
    let h = harness();
    for (name, kind) in [
        ("vm_play", EndpointKind::Sink),
        ("vm", EndpointKind::Source),
    ] {
        lock(&h.devices.live).push(Endpoint {
            name: name.into(),
            description: "Old mic".into(),
            kind,
            managed: Some("vm".into()),
        });
    }
    let message = h
        .engine
        .start(StartRequest::AdHoc(Direction {
            output: Some("vm_play".into()),
            ..Direction::new("adhoc", "vm", "en", "free")
        }))
        .await
        .unwrap_err()
        .to_string();
    assert!(
        message.contains(
            "`vm` is left over from removed device `vm`; remove it: lt devices remove vm"
        ),
        "{message}"
    );
    assert!(h.engine.status().await.run.is_none());
    assert_eq!(h.devices.names(), ["vm_play", "vm"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn profile_changes_follow_the_running_profile() {
    let h = harness();
    let id = speaking(&h).await;
    until(|| h.config().last_profile.as_deref() == Some("video")).await;

    h.engine.rename_profile("video", "film").await.unwrap();
    assert_eq!(h.config().last_profile.as_deref(), Some("film"));
    until(|| {
        h.host
            .active_run()
            .unwrap()
            .is_some_and(|r| r.profile.as_deref() == Some("film"))
    })
    .await;
    let cost = || async {
        let run = h.engine.status().await.run.unwrap();
        (run.run_id, run.directions[0].usage.cost.estimate_usd)
    };
    let (_, before) = cost().await;

    let draft = h.engine.export_draft().await.unwrap();
    let text = draft
        .text
        .replace("price_input_per_min = 0.0053", "price_input_per_min = 1.0");
    h.engine.apply_draft(Draft { text, ..draft }).await.unwrap();
    let (same, after) = cost().await;
    assert_eq!(same, id);
    assert!(after > before);

    let draft = h.engine.export_draft().await.unwrap();
    let text = draft
        .text
        .replacen("kind = \"fake\"", "kind = \"fake\"\nmodel = \"other\"", 1);
    h.engine.apply_draft(Draft { text, ..draft }).await.unwrap();
    // The provider change restarts the direction inside the same run.
    until(|| h.kind.with_session(0, |s| s.closed.load(Ordering::SeqCst))).await;
    assert_eq!(h.engine.status().await.run.unwrap().run_id, id);
    h.audio.feed("video_in").send(chunk(1, true)).unwrap();
    until(|| h.kind.session_count() == 2).await;

    h.engine.delete_profile("film").await.unwrap();
    assert!(h.engine.status().await.run.is_none());
    assert_eq!(h.config().last_profile, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn device_key_and_settings_commands() {
    let h = harness();
    h.engine.persist_device("video_in", true).await.unwrap();
    assert!(h.config().device("video_in").unwrap().persist);
    assert_eq!(
        lock(&h.devices.persisted).clone(),
        Some(vec!["video_in".to_owned()])
    );

    h.engine
        .set_settings(Settings {
            auto_start: true,
            language: Some("ru".into()),
        })
        .await
        .unwrap();
    assert_eq!(
        h.engine.settings().await.unwrap(),
        Settings {
            auto_start: true,
            language: Some("ru".into()),
        }
    );
    let err = h
        .engine
        .set_settings(Settings {
            auto_start: true,
            language: Some(String::new()),
        })
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("language"), "{err}");
    assert_eq!(
        h.engine.settings().await.unwrap().language.as_deref(),
        Some("ru")
    );

    let message = h
        .engine
        .remove_device("video_in")
        .await
        .unwrap_err()
        .to_string();
    assert!(
        message.contains("used by profile `video`, `both`, `call`"),
        "{message}"
    );
    let message = h.engine.remove_key("free").await.unwrap_err().to_string();
    assert!(message.contains("used by profile `both`"), "{message}");

    // A failed persistence write leaves the config as it was.
    let before = h.config_text();
    h.devices.fail_persistence.store(true, Ordering::SeqCst);
    let device = Device {
        id: "extra".into(),
        kind: DeviceKind::Speaker,
        description: "Extra".into(),
        persist: true,
        passthrough: None,
        original_volume: None,
    };
    assert!(h.engine.add_device(device).await.is_err());
    assert_eq!(h.config_text(), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn h01_fatal_setup_during_start_is_reported() {
    let h = harness();
    let mut missing_fatal = None;
    let mut early_event = None;
    for attempt in 0..128 {
        let mut events = h.engine.subscribe();
        let mut terminal = h.engine.subscribe();
        h.audio.on_open(|feed| feed.send(chunk(1, true)).unwrap());
        h.kind.script(Connect::Fail(fatal()));
        let started = h.engine.start(StartRequest::Profile("video".into())).await;
        if let Ok(id) = started {
            let end = timeout(Duration::from_millis(100), async {
                loop {
                    if let Some(Delivery::Event(event)) = terminal.recv().await
                        && let EventKind::RunEnded(end) = event.kind
                        && end.run_id == id
                    {
                        return end;
                    }
                }
            })
            .await;
            if !matches!(end, Ok(end) if matches!(&end.outcome, Outcome::Fatal(error) if error.kind == Some(ProviderErrorKind::InvalidKey)))
            {
                missing_fatal = Some(attempt);
            }
            let events = drain(&mut events);
            let first = events
                .iter()
                .find(|e| matches!(e.kind, EventKind::RunStarted { .. }))
                .expect("successful start publishes RunStarted");
            if events.iter().any(|e| {
                e.run_id == Some(id)
                    && e.seq < first.seq
                    && matches!(
                        e.kind,
                        EventKind::State {
                            state: lt_core::api::DirectionState::Idle
                                | lt_core::api::DirectionState::Translating,
                            ..
                        } | EventKind::Error { .. }
                    )
            }) {
                early_event = Some(attempt);
            }
            if missing_fatal.is_some() {
                break;
            }
        } else {
            assert!(drain(&mut events).iter().any(|e| matches!(&e.kind, EventKind::Error { message, .. } if message.contains("API key not valid"))));
        }
    }
    assert_eq!(
        (missing_fatal, early_event),
        (None, None),
        "attempt numbers with missing fatal outcome and direction events preceding RunStarted"
    );
}

#[tokio::test]
async fn h02_stop_racing_completed_start_tears_down_before_releasing_lease() {
    use super::NowOrNever;

    let h = harness();
    for attempt in 0..32 {
        let (at_release, observed) = tokio::sync::oneshot::channel();
        let (audio, outputs) = (h.audio.clone(), h.outputs.clone());
        h.host.on_lease_release(move || {
            let capture_closed = audio.feed("video_in").is_closed();
            let deactivated = outputs.log(attempt).contains(&Played::Deactivate);
            let _ = at_release.send((capture_closed, deactivated));
        });
        let engine = h.engine.clone();
        h.audio.on_open(move |_| {
            // Queue stop in the same task poll that finishes preparing the run.
            assert!(engine.stop().now_or_never().is_none());
        });
        let _started = h.engine.start(StartRequest::Profile("video".into())).await;
        let teardown = timeout(Duration::from_secs(3), observed)
            .await
            .expect("run lease released")
            .unwrap();
        assert_eq!(
            teardown,
            (true, true),
            "attempt {attempt}: capture closure and output deactivation at lease release"
        );
    }
}

#[tokio::test]
async fn h04_provider_edit_during_capture_open_is_used_by_the_started_run() {
    use super::settle;

    let h = harness();
    let (opened, release) = h.audio.gate_open();
    let engine = h.engine.clone();
    let starting =
        tokio::spawn(async move { engine.start(StartRequest::Profile("video".into())).await });
    opened.await.unwrap();

    let draft = h.engine.export_draft().await.unwrap();
    let text = draft.text.replace(
        "kind = \"fake\"",
        "kind = \"fake\"\nmodel = \"edited-during-start\"",
    );
    h.engine.apply_draft(Draft { text, ..draft }).await.unwrap();
    h.engine.status().await;
    release.send(()).unwrap();
    starting.await.unwrap().unwrap();
    settle().await;

    // A fix may reconcile the prepared run or restart it with the committed revision.
    timeout(Duration::from_secs(3), async {
        loop {
            if h.engine.status().await.run.is_some() {
                let feed = h.audio.feed("video_in");
                if feed.send(chunk(1, true)).is_ok() {
                    settle().await;
                    if h.kind.session_count() != 0 {
                        break;
                    }
                }
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("started run opens a session");
    let model = h
        .kind
        .with_session(h.kind.session_count() - 1, |s| s.model.clone());
    assert_eq!(model, "edited-during-start");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn m10_backing_sink_name_conflict_leaves_both_files_untouched() {
    let mut unchanged = Vec::new();
    for has_files in [false, true] {
        let h =
            Harness::new(has_files.then_some("# Preserve this formatting\nauto_start = false\n"));
        let dir = h.root.join("audio-config");
        let persistence = dir.join("pipewire/pipewire-pulse.conf.d/live-translate-devices.conf");
        *lock(&h.devices.persistence_dir) = Some(dir);
        if has_files {
            std::fs::create_dir_all(persistence.parent().unwrap()).unwrap();
            std::fs::write(&persistence, "# Generated by live-translate from its config; changes here are overwritten.\npulse.cmd = [ ]\n").unwrap();
        }
        let config_before = h.config_text();
        let persistence_before = std::fs::read(&persistence).ok();
        h.devices.foreign("translator_play", EndpointKind::Sink);
        let error = h
            .engine
            .add_device(Device {
                id: "translator".into(),
                kind: DeviceKind::Mic,
                description: "Translator".into(),
                persist: true,
                passthrough: None,
                original_volume: None,
            })
            .await
            .unwrap_err();
        assert!(error.to_string().contains("translator_play"), "{error}");
        unchanged.push((
            h.config_text() == config_before,
            std::fs::read(&persistence).ok() == persistence_before,
        ));
    }
    assert_eq!(
        unchanged,
        [(true, true), (true, true)],
        "config and persistence bytes for absent and existing files"
    );
}

#[test]
fn m12_last_profile_follows_the_newest_successful_start_and_rename() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let h = runtime.block_on(async {
        let h = harness();
        let (opened, release_open) = h.audio.gate_open();
        let engine = h.engine.clone();
        let mut first =
            tokio::spawn(async move { engine.start(StartRequest::Profile("video".into())).await });
        opened.await.unwrap();
        let (old_remember, release_remember) = h.host.gate_state_lock();
        release_open.send(()).unwrap();
        old_remember.await.unwrap();

        // If remembering is part of start, let it finish before switching.
        let deferred = if let Ok(result) = timeout(Duration::from_millis(100), &mut first).await {
            result.unwrap().unwrap();
            Some(release_remember)
        } else {
            release_remember.send(()).unwrap();
            first.await.unwrap().unwrap();
            None
        };
        start(&h, "both").await;
        timeout(Duration::from_secs(2), async {
            while h.config().last_profile.as_deref() != Some("both") {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        h.engine.rename_profile("both", "movies").await.unwrap();
        if let Some(release) = deferred {
            release.send(()).unwrap();
        }
        h.engine.shutdown().await;
        h
    });
    // Joining the runtime also joins the unblocked old save.
    drop(runtime);
    assert_eq!(h.config().last_profile.as_deref(), Some("movies"));
}

#[tokio::test(start_paused = true)]
async fn m22_concurrent_shutdowns_receive_the_same_outcome_and_abandoned_work() {
    use super::settle;

    let h = harness();
    h.kind.faults.hang_close.store(true, Ordering::SeqCst);
    let id = start(&h, "video").await;
    h.audio.feed("video_in").send(chunk(1, true)).unwrap();
    settle().await;
    assert_eq!(h.kind.session_count(), 1);

    let other = h.engine.clone();
    let (first, second) = tokio::join!(h.engine.shutdown(), other.shutdown());
    assert_eq!(first, second);
    assert_eq!(first.end.as_ref().map(|end| end.run_id), Some(id));
    assert_eq!(first.abandoned, ["direction tv: session close"]);
}

#[tokio::test(start_paused = true)]
async fn l04_direction_lifecycle_is_visible_in_status_and_events() {
    use super::settle;
    use lt_core::api::DirectionState;

    let mut observed = Vec::new();
    for fatal_end in [false, true] {
        let h = harness();
        let mut events = h.engine.subscribe();
        let mut terminal = h.engine.subscribe();
        let (opened, release) = h.audio.gate_open();
        let engine = h.engine.clone();
        let starting =
            tokio::spawn(async move { engine.start(StartRequest::Profile("video".into())).await });
        opened.await.unwrap();
        let preparing = h.engine.status().await.run;
        release.send(()).unwrap();
        let id = starting.await.unwrap().unwrap();
        if fatal_end {
            h.audio.feed("video_in").send(chunk(1, true)).unwrap();
            settle().await;
            h.kind.with_session(0, |s| s.fail(fatal()));
            wait_for(&mut terminal, |e| matches!(e, EventKind::RunEnded(_))).await;
        } else {
            h.engine.stop().await.unwrap();
        }

        // Take lifecycle events from a separate subscription, preserving those before RunEnded.
        let states = drain(&mut events);
        let shows = |state| {
            states.iter().any(|e| {
                e.run_id == Some(id)
                    && matches!(&e.kind, EventKind::State { direction, state: seen, .. } if direction == "tv" && *seen == state)
            })
        };
        observed.push((
            preparing.is_some_and(|run| {
                run.run_id == id && run.directions[0].state == DirectionState::Starting
            }),
            shows(DirectionState::Starting),
            shows(if fatal_end {
                DirectionState::Error
            } else {
                DirectionState::Stopped
            }),
        ));
    }
    assert_eq!(
        observed,
        [(true, true, true), (true, true, true)],
        "preparing status, starting event, and terminal direction event"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m14_status_sequence_matches_events_and_run_ended_is_terminal() {
    use lt_core::api::DirectionState;
    use lt_core::ports::OutputEvent;
    use std::sync::atomic::AtomicBool;

    let h = harness();
    start(&h, "both").await;
    let baseline = loop {
        let snapshot = h.engine.status().await;
        if snapshot
            .run
            .as_ref()
            .unwrap()
            .directions
            .iter()
            .all(|d| d.state == DirectionState::Idle)
        {
            break snapshot.seq;
        }
        tokio::task::yield_now().await;
    };
    let mut events = h.engine.subscribe();
    let stop = std::sync::Arc::new(AtomicBool::new(false));
    let reporter = {
        let outputs = h.outputs.clone();
        let stop = stop.clone();
        tokio::task::spawn_blocking(move || {
            while !stop.load(Ordering::Relaxed) {
                outputs.emit(0, OutputEvent::Unavailable("unplugged".into()));
                outputs.emit(0, OutputEvent::Available);
            }
        })
    };
    let mut mismatch = None;
    for _ in 0..20_000 {
        let snapshot = h.engine.status().await;
        let state = snapshot.run.unwrap().directions[0].state;
        // Only these alternating callbacks publish while the directions are idle.
        let expected = if (snapshot.seq - baseline) % 2 == 1 {
            DirectionState::OutputUnavailable
        } else {
            DirectionState::Idle
        };
        if state != expected {
            mismatch = Some((snapshot.seq, state, expected));
            break;
        }
    }
    stop.store(true, Ordering::Relaxed);
    reporter.await.unwrap();

    let final_snapshot = h.engine.status().await;
    assert!(final_snapshot.seq > baseline);
    assert!(matches!(
        events.recv().await,
        Some(Delivery::Lagged(_) | Delivery::Event(_))
    ));
    h.audio.feed("video_in").send(chunk(1, true)).unwrap();
    timeout(Duration::from_secs(2), async {
        while h.kind.session_count() == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("session opens");
    let mut terminal = h.engine.subscribe();
    let (read, release) = h.kind.with_session(0, |session| {
        let gate = session.gate_next_event();
        session.emit(SessionEvent::Said("buffered before stop".into()));
        gate
    });
    read.await.unwrap();
    let end = h.engine.stop().await.unwrap();
    release.send(()).unwrap();
    h.engine.shutdown().await;
    let events = drain(&mut terminal);
    let ended = events
        .iter()
        .find(|event| matches!(&event.kind, EventKind::RunEnded(e) if e.run_id == end.run_id))
        .unwrap();
    let late = events.iter().any(|event| {
        event.run_id == Some(end.run_id)
            && event.seq > ended.seq
            && matches!(event.kind, EventKind::Transcript { .. })
    });

    assert_eq!(
        (mismatch, late),
        (None, false),
        "availability must agree with the snapshot sequence and retired directions must stop publishing"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r02_start_uses_the_committed_model_and_returns_the_surviving_run_id() {
    let h = harness();
    let (opening, release) = h.audio.gate_open();
    let next_audio = h.audio.clone();
    h.audio.on_open(move |feed| {
        feed.send(chunk(1, true)).unwrap();
        next_audio.on_open(|feed| feed.send(chunk(2, true)).unwrap());
    });
    let engine = h.engine.clone();
    let starting =
        tokio::spawn(async move { engine.start(StartRequest::Profile("video".into())).await });
    opening.await.unwrap();

    let draft = h.engine.export_draft().await.unwrap();
    let text = draft.text.replace(
        "kind = \"fake\"",
        "kind = \"fake\"\nmodel = \"committed-before-start\"",
    );
    h.engine.apply_draft(Draft { text, ..draft }).await.unwrap();
    release.send(()).unwrap();
    let returned = starting.await.unwrap().unwrap();

    until(|| {
        lock(&h.kind.sessions)
            .iter()
            .any(|session| session.model == "committed-before-start")
    })
    .await;
    let surviving = h.engine.status().await.run.unwrap().run_id;
    let first_model = h.kind.with_session(0, |session| session.model.clone());
    assert_eq!(
        (first_model.as_str(), returned),
        ("committed-before-start", surviving),
        "first connection model and start reply must belong to the surviving run"
    );
}

#[tokio::test(start_paused = true)]
async fn r15_shutdown_queued_at_teardown_completion_receives_the_final_report() {
    for _ in 0..32 {
        let h = harness();
        let (queued, receive) = tokio::sync::oneshot::channel();
        let other = h.engine.clone();
        h.host.on_lease_release(move || {
            let mut shutdown = Box::pin(async move { other.shutdown().await });
            // Queue the request just before the teardown task posts its completion.
            let ready = shutdown
                .as_mut()
                .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()));
            assert!(queued.send((ready, shutdown)).is_ok());
        });
        h.kind.faults.hang_close.store(true, Ordering::SeqCst);
        let id = start(&h, "video").await;
        h.audio.feed("video_in").send(chunk(1, true)).unwrap();
        super::settle().await;
        assert_eq!(h.kind.session_count(), 1);

        let first = h.engine.shutdown().await;
        let (ready, second) = receive.await.unwrap();
        let second = match ready {
            std::task::Poll::Ready(report) => report,
            std::task::Poll::Pending => second.await,
        };
        assert_eq!(first.end.as_ref().map(|end| end.run_id), Some(id));
        assert_eq!(first.abandoned, ["direction tv: session close"]);
        assert_eq!(
            second, first,
            "shutdown queued at teardown completion lost the report"
        );
    }
}

#[test]
fn r16_rename_before_the_latest_run_is_remembered_keeps_the_new_name() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let h = runtime.block_on(async {
        let h = Harness::new(Some(&format!(
            "last_profile = \"video\"\n{CONFIG}{TWO_WAY}"
        )));
        let (opening, release_open) = h.audio.gate_open();
        let engine = h.engine.clone();
        let starting =
            tokio::spawn(async move { engine.start(StartRequest::Profile("both".into())).await });
        opening.await.unwrap();
        let (remembering, release_remember) = h.host.gate_state_lock();
        release_open.send(()).unwrap();
        remembering.await.unwrap();

        {
            let mut rename = std::pin::pin!(h.engine.rename_profile("both", "movies"));
            // A coordinated rename may wait for the initial save.
            let early_rename = timeout(Duration::from_secs(1), &mut rename).await;
            release_remember.send(()).unwrap();
            match early_rename {
                Ok(result) => result.unwrap(),
                Err(_) => rename.await.unwrap(),
            }
        }
        starting.await.unwrap().unwrap();
        h.engine.shutdown().await;
        h
    });
    drop(runtime);

    assert_eq!(h.config().last_profile.as_deref(), Some("movies"));
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn r19_microphone_source_creation_failure_restores_persistence_bytes() {
    let mut unchanged = Vec::new();
    for existing in [None, Some(b"# Generated by live-translate from its config; changes here are overwritten.\n# Old content to preserve\npulse.cmd = [ ]\n".as_slice())] {
        let h = Harness::new(Some("# Preserve config bytes\nauto_start = false\n"));
        let dir = h.root.join("audio-config");
        let persistence = dir.join("pipewire/pipewire-pulse.conf.d/live-translate-devices.conf");
        *lock(&h.devices.persistence_dir) = Some(dir);
        if let Some(bytes) = existing {
            std::fs::create_dir_all(persistence.parent().unwrap()).unwrap();
            std::fs::write(&persistence, bytes).unwrap();
        }
        let config_before = h.config_text();
        h.devices.fail_mic_source.store(true, Ordering::SeqCst);

        let error = h.engine.add_device(Device {
            id: "translator".into(),
            kind: DeviceKind::Mic,
            description: "Translator".into(),
            persist: true,
            passthrough: None,
            original_volume: None,
        }).await.unwrap_err();
        assert!(error.to_string().contains("injected microphone source failure"), "{error}");
        assert_eq!(h.devices.names(), Vec::<String>::new());
        assert_eq!(h.config_text(), config_before);
        let after = match std::fs::read(&persistence) {
            Ok(bytes) => Some(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => panic!("reading persistence after rollback: {error}"),
        };
        unchanged.push(after.as_deref() == existing);
    }
    assert_eq!(
        unchanged,
        [true, true],
        "persistence absence and existing bytes after rollback"
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn r19_refused_persistence_write_leaves_a_user_file_in_place() {
    let h = Harness::new(Some("auto_start = false\n"));
    let dir = h.root.join("audio-config");
    let persistence = dir.join("pipewire/pipewire-pulse.conf.d/live-translate-devices.conf");
    *lock(&h.devices.persistence_dir) = Some(dir);
    std::fs::create_dir_all(persistence.parent().unwrap()).unwrap();
    let user_file = h.root.join("my-pulse.conf");
    std::fs::write(&user_file, "pulse.cmd = [ ]\n").unwrap();
    std::os::unix::fs::symlink(&user_file, &persistence).unwrap();
    let config_before = h.config_text();

    h.engine
        .add_device(Device {
            id: "translator".into(),
            kind: DeviceKind::Mic,
            description: "Translator".into(),
            persist: true,
            passthrough: None,
            original_volume: None,
        })
        .await
        .unwrap_err();

    assert_eq!(h.config_text(), config_before);
    assert!(
        std::fs::symlink_metadata(&persistence)
            .unwrap()
            .file_type()
            .is_symlink(),
        "the user's symlink was replaced"
    );
    assert_eq!(
        std::fs::read_to_string(&user_file).unwrap(),
        "pulse.cmd = [ ]\n"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_every_handle_ends_the_actor() {
    let h = Harness::new(Some(CONFIG));
    let devices = h.devices.clone();
    drop(h);
    let ended = timeout(Duration::from_secs(5), async {
        while std::sync::Arc::strong_count(&devices) > 1 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    assert!(ended.is_ok(), "engine tasks still hold the device backend");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn teardown_waits_for_capture_drop_before_releasing_lease() {
    let h = harness();
    let (dropping, release_drop) = h.audio.gate_capture_drop();
    let (at_release, mut observed) = tokio::sync::oneshot::channel();
    let audio = h.audio.clone();
    h.host.on_lease_release(move || {
        let _ = at_release.send(audio.feed("video_in").is_closed());
    });

    h.engine
        .start(StartRequest::Profile("video".into()))
        .await
        .unwrap();
    h.engine.stop().await;

    timeout(Duration::from_secs(2), dropping)
        .await
        .expect("capture drop entered")
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        observed.try_recv().is_err(),
        "run lease was released before capture finished closing"
    );

    release_drop.send(()).unwrap();
    let capture_closed = timeout(Duration::from_secs(2), observed)
        .await
        .expect("run lease released after capture drop")
        .unwrap();
    assert!(capture_closed, "capture must be closed at lease release");
}

#[tokio::test(flavor = "multi_thread")]
async fn device_list_carries_clients_and_default_sink() {
    let h = harness();
    h.devices
        .foreign("alsa_output.usb-headset", EndpointKind::Sink);
    lock(&h.devices.live).push(Endpoint {
        name: "video_in".into(),
        description: "Video".into(),
        kind: EndpointKind::Sink,
        managed: Some("video_in".into()),
    });
    lock(&h.devices.clients).insert("video_in".into(), vec!["Firefox".into(), "Zoom".into()]);
    // Clients for a missing device (`call_in`) are cleared.
    lock(&h.devices.clients).insert("call_in".into(), vec!["Ghost".into()]);
    *lock(&h.devices.default_sink) = Some("alsa_output.usb-headset".into());

    let list = h.engine.devices().await.unwrap();
    assert_eq!(
        list.default_sink.as_deref(),
        Some("alsa_output.usb-headset")
    );
    let video = list
        .devices
        .iter()
        .find(|d| d.device.id == "video_in")
        .unwrap();
    assert_eq!(video.clients, ["Firefox", "Zoom"]);
    let call_in = list
        .devices
        .iter()
        .find(|d| d.device.id == "call_in")
        .unwrap();
    assert_eq!(call_in.clients, Vec::<String>::new());

    // Unknown default sink -> None.
    *lock(&h.devices.default_sink) = None;
    let list = h.engine.devices().await.unwrap();
    assert_eq!(list.default_sink, None);

    // Error reading default sink -> None without failing the list.
    *lock(&h.devices.default_sink) = Some("alsa_output.usb-headset".into());
    h.devices.fail_default_sink.store(true, Ordering::SeqCst);
    let list = h.engine.devices().await.unwrap();
    assert_eq!(list.default_sink, None);
    assert_eq!(
        list.devices
            .iter()
            .find(|d| d.device.id == "video_in")
            .unwrap()
            .clients,
        ["Firefox", "Zoom"]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn set_up_creates_call_and_listening_only_and_sets_last_profile() {
    use lt_core::api::{Setup, Speech};
    use lt_core::config::{DEFAULT_MIC_ORIGINAL_VOLUME, DEFAULT_SPEAKER_ORIGINAL_VOLUME};

    // Call setup on a fresh config with key `free`.
    let empty_cfg = r#"
[providers.p]
kind = "fake"

[keys.free]
provider = "p"
tier = "free"
env_var = "FREE"
"#;
    let h = Harness::new(Some(empty_cfg));
    h.devices.foreign("headset", EndpointKind::Sink);
    h.devices.foreign("mic", EndpointKind::Source);

    let warnings = h
        .engine
        .set_up(Setup {
            profile: "main".into(),
            key: "free".into(),
            language: "ru".into(),
            output: "headset".into(),
            speech: Some(Speech {
                language: "en".into(),
                microphone: "mic".into(),
                passthrough: None,
            }),
        })
        .await
        .unwrap();
    assert!(warnings.is_empty(), "{warnings:?}");

    let cfg = h.config();
    assert_eq!(cfg.language.as_deref(), Some("ru"));
    assert_eq!(cfg.last_profile.as_deref(), Some("main"));
    let listen_dev = cfg.device("lt_listen").expect("lt_listen");
    assert_eq!(listen_dev.kind, DeviceKind::Speaker);
    assert_eq!(listen_dev.description, "LT · App sound");
    assert!(listen_dev.persist);
    assert_eq!(listen_dev.passthrough.as_deref(), Some("headset"));
    assert_eq!(
        listen_dev.effective_original_volume(),
        DEFAULT_SPEAKER_ORIGINAL_VOLUME
    );
    let speak_dev = cfg.device("lt_speak").expect("lt_speak");
    assert_eq!(speak_dev.kind, DeviceKind::Mic);
    assert_eq!(speak_dev.description, "LT · Translated mic");
    assert!(speak_dev.persist);
    assert_eq!(speak_dev.passthrough.as_deref(), Some("mic"));
    assert_eq!(
        speak_dev.effective_original_volume(),
        DEFAULT_MIC_ORIGINAL_VOLUME
    );

    let main = cfg.profiles.iter().find(|p| p.name == "main").unwrap();
    assert_eq!(main.directions.len(), 2);
    let listen = &main.directions[0];
    assert_eq!(
        (
            listen.id.as_str(),
            listen.enabled,
            listen.input.as_str(),
            listen.target_language.as_str(),
            listen.key.as_str(),
            listen.output.as_deref(),
        ),
        ("listen", true, "lt_listen", "ru", "free", Some("headset"))
    );
    let speak = &main.directions[1];
    assert_eq!(
        (
            speak.id.as_str(),
            speak.enabled,
            speak.input.as_str(),
            speak.target_language.as_str(),
            speak.key.as_str(),
            speak.output.as_deref(),
        ),
        ("speak", true, "mic", "en", "free", Some("lt_speak"))
    );

    // Starting the last profile starts `main`.
    h.engine.start(StartRequest::Last).await.unwrap();
    assert_eq!(
        h.engine.status().await.run.unwrap().profile.as_deref(),
        Some("main")
    );
    h.engine.stop().await;

    // Listening only on a fresh config creates no `lt_speak` and no `speak`.
    let h2 = Harness::new(Some(empty_cfg));
    h2.devices.foreign("headset", EndpointKind::Sink);
    h2.engine
        .set_up(Setup {
            profile: "main".into(),
            key: "free".into(),
            language: "ru".into(),
            output: "headset".into(),
            speech: None,
        })
        .await
        .unwrap();
    let cfg2 = h2.config();
    assert!(cfg2.device("lt_listen").is_some());
    assert!(cfg2.device("lt_speak").is_none());
    let main2 = cfg2.profiles.iter().find(|p| p.name == "main").unwrap();
    assert_eq!(main2.directions.len(), 1);
    assert_eq!(main2.directions[0].id, "listen");
}

#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn set_up_replaces_last_profile_keeps_other_options_and_respects_passthrough_and_foreign_run()
{
    use lt_core::api::{Setup, Speech};
    use lt_core::ports::{HostServices, RunInfo};

    // Start with profile `video` as last_profile.
    let h = Harness::new(Some(CONFIG));
    h.devices.foreign("headset", EndpointKind::Sink);
    h.devices.foreign("speakers", EndpointKind::Sink);
    h.devices.foreign("mic", EndpointKind::Source);
    h.devices.foreign("mic2", EndpointKind::Source);
    h.engine
        .start(StartRequest::Profile("video".into()))
        .await
        .unwrap();
    h.engine.stop().await;
    // The last profile is saved in the background.
    until(|| h.config().last_profile.as_deref() == Some("video")).await;
    let video = h.config().profiles[0].clone();
    assert_eq!(video.name, "video");

    // Run setup with speech -> last_profile becomes `main`, `video` untouched.
    h.engine
        .set_up(Setup {
            profile: "main".into(),
            key: "paid".into(),
            language: "ru".into(),
            output: "headset".into(),
            speech: Some(Speech {
                language: "en".into(),
                microphone: "mic".into(),
                passthrough: None,
            }),
        })
        .await
        .unwrap();
    assert_eq!(h.config().last_profile.as_deref(), Some("main"));
    h.engine.start(StartRequest::Last).await.unwrap();
    assert_eq!(
        h.engine.status().await.run.unwrap().profile.as_deref(),
        Some("main")
    );
    h.engine.stop().await;

    // Customize `listen` speed, add user direction `tv`, and turn off `lt_speak` passthrough.
    let mut main = h
        .engine
        .profiles()
        .await
        .unwrap()
        .into_iter()
        .find(|p| p.name == "main")
        .unwrap();
    main.directions[0].playback_speed = 1.2;
    main.directions
        .push(Direction::new("tv", "video_in", "fr", "free"));
    h.engine.update_profile(main).await.unwrap();
    h.engine.remove_passthrough("lt_speak").await.unwrap();

    // Repeat setup with new language, new output, new mic:
    // - `listen` gets `de` and `speakers`, keeps speed 1.2
    // - `tv` and profile `video` stay unchanged
    // - `lt_listen` passthrough updates to `speakers` (it was on)
    // - `lt_speak` passthrough stays off
    h.engine
        .set_up(Setup {
            profile: "main".into(),
            key: "paid".into(),
            language: "de".into(),
            output: "speakers".into(),
            speech: Some(Speech {
                language: "es".into(),
                microphone: "mic2".into(),
                passthrough: None,
            }),
        })
        .await
        .unwrap();
    let cfg = h.config();
    assert_eq!(cfg.language.as_deref(), Some("de"));
    assert_eq!(
        cfg.device("lt_listen").unwrap().passthrough.as_deref(),
        Some("speakers")
    );
    assert_eq!(cfg.device("lt_speak").unwrap().passthrough, None);
    let main = cfg.profiles.iter().find(|p| p.name == "main").unwrap();
    let listen = main.directions.iter().find(|d| d.id == "listen").unwrap();
    assert_eq!(listen.target_language, "de");
    assert_eq!(listen.output.as_deref(), Some("speakers"));
    assert!((listen.playback_speed - 1.2).abs() < f64::EPSILON);
    let speak = main.directions.iter().find(|d| d.id == "speak").unwrap();
    assert_eq!(speak.input, "mic2");
    assert_eq!(speak.target_language, "es");
    assert!(speak.enabled);
    let tv = main.directions.iter().find(|d| d.id == "tv").unwrap();
    assert_eq!(tv, &Direction::new("tv", "video_in", "fr", "free"));
    assert!(cfg.profiles.contains(&video));

    // Repeat without speech -> `speak` is disabled, not removed, and `lt_speak` still exists.
    h.engine
        .set_up(Setup {
            profile: "main".into(),
            key: "paid".into(),
            language: "de".into(),
            output: "speakers".into(),
            speech: None,
        })
        .await
        .unwrap();
    let cfg = h.config();
    assert!(cfg.device("lt_speak").is_some());
    let main = cfg.profiles.iter().find(|p| p.name == "main").unwrap();
    let speak = main.directions.iter().find(|d| d.id == "speak").unwrap();
    assert!(!speak.enabled);

    // When `main` runs in another process, `set_up` fails with RunElsewhere.
    let _lease = h
        .host
        .acquire_run_lease(&RunInfo {
            pid: std::process::id() + 1,
            run_id: 7,
            profile: Some("main".into()),
            endpoints: vec!["lt_listen".into()],
            keys: vec!["paid".into()],
            providers: vec!["p".into()],
        })
        .unwrap();
    let err = h
        .engine
        .set_up(Setup {
            profile: "main".into(),
            key: "paid".into(),
            language: "de".into(),
            output: "speakers".into(),
            speech: None,
        })
        .await
        .unwrap_err();
    assert!(matches!(err, ApiError::RunElsewhere(_)), "{err:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn set_up_second_profile_shares_devices_and_keeps_main() {
    use lt_core::api::{Setup, Speech};

    let h = Harness::new(Some(CONFIG));
    h.devices.foreign("headset", EndpointKind::Sink);
    h.devices.foreign("speakers", EndpointKind::Sink);
    h.devices.foreign("mic", EndpointKind::Source);

    h.engine
        .set_up(Setup {
            profile: "main".into(),
            key: "paid".into(),
            language: "ru".into(),
            output: "headset".into(),
            speech: Some(Speech {
                language: "en".into(),
                microphone: "mic".into(),
                passthrough: None,
            }),
        })
        .await
        .unwrap();
    let main_before = h
        .config()
        .profiles
        .into_iter()
        .find(|p| p.name == "main")
        .unwrap();
    let devices_before: Vec<String> = h.config().devices.into_iter().map(|d| d.id).collect();

    h.engine
        .set_up(Setup {
            profile: "work".into(),
            key: "free".into(),
            language: "de".into(),
            output: "speakers".into(),
            speech: None,
        })
        .await
        .unwrap();

    let cfg = h.config();
    assert_eq!(cfg.last_profile.as_deref(), Some("work"));
    let main_after = cfg.profiles.iter().find(|p| p.name == "main").unwrap();
    assert_eq!(main_after, &main_before);
    let work = cfg.profiles.iter().find(|p| p.name == "work").unwrap();
    assert_eq!(work.directions.len(), 1);
    assert_eq!(work.directions[0].id, "listen");
    assert_eq!(work.directions[0].input, "lt_listen");
    assert_eq!(work.directions[0].output.as_deref(), Some("speakers"));
    assert_eq!(work.directions[0].target_language, "de");
    assert_eq!(work.directions[0].key, "free");
    let devices_after: Vec<String> = cfg.devices.iter().map(|d| d.id.clone()).collect();
    assert_eq!(devices_after, devices_before);
}

#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn set_up_keeps_speak_key_unless_shared_with_listen_or_empty() {
    use lt_core::api::{Setup, Speech};

    let h = Harness::new(Some(CONFIG));
    h.devices.foreign("headset", EndpointKind::Sink);
    h.devices.foreign("mic", EndpointKind::Source);

    // Initial setup gives `paid` to both `listen` and `speak`.
    h.engine
        .set_up(Setup {
            profile: "main".into(),
            key: "paid".into(),
            language: "ru".into(),
            output: "headset".into(),
            speech: Some(Speech {
                language: "en".into(),
                microphone: "mic".into(),
                passthrough: None,
            }),
        })
        .await
        .unwrap();

    // When `speak` used the same key as `listen`, it follows the new key.
    h.engine
        .set_up(Setup {
            profile: "main".into(),
            key: "free".into(),
            language: "ru".into(),
            output: "headset".into(),
            speech: Some(Speech {
                language: "en".into(),
                microphone: "mic".into(),
                passthrough: None,
            }),
        })
        .await
        .unwrap();
    let main = h
        .config()
        .profiles
        .into_iter()
        .find(|p| p.name == "main")
        .unwrap();
    assert_eq!(main.directions[0].key, "free");
    assert_eq!(main.directions[1].key, "free");

    // Different tiers: `listen` uses `paid` and `speak` uses `free`, both with values.
    let mut edited = main;
    edited.directions[0].key = "paid".into();
    h.engine.update_profile(edited).await.unwrap();

    h.engine
        .set_up(Setup {
            profile: "main".into(),
            key: "paid".into(),
            language: "ru".into(),
            output: "headset".into(),
            speech: Some(Speech {
                language: "en".into(),
                microphone: "mic".into(),
                passthrough: None,
            }),
        })
        .await
        .unwrap();
    let main = h
        .config()
        .profiles
        .into_iter()
        .find(|p| p.name == "main")
        .unwrap();
    assert_eq!(main.directions[0].key, "paid");
    assert_eq!(main.directions[1].key, "free");

    // When `speak`'s key cannot be read now, it is not treated as empty and stays `free`.
    h.secrets.fail_get.store(true, Ordering::SeqCst);
    h.engine
        .set_up(Setup {
            profile: "main".into(),
            key: "paid".into(),
            language: "ru".into(),
            output: "headset".into(),
            speech: Some(Speech {
                language: "en".into(),
                microphone: "mic".into(),
                passthrough: None,
            }),
        })
        .await
        .unwrap();
    h.secrets.fail_get.store(false, Ordering::SeqCst);
    let main = h
        .config()
        .profiles
        .into_iter()
        .find(|p| p.name == "main")
        .unwrap();
    assert_eq!(main.directions[1].key, "free");

    // When `speak`'s key has no value, `speak` follows the chosen key.
    lock(&h.secrets.env).remove("FREE");
    h.engine
        .set_up(Setup {
            profile: "main".into(),
            key: "paid".into(),
            language: "ru".into(),
            output: "headset".into(),
            speech: Some(Speech {
                language: "en".into(),
                microphone: "mic".into(),
                passthrough: None,
            }),
        })
        .await
        .unwrap();
    let main = h
        .config()
        .profiles
        .into_iter()
        .find(|p| p.name == "main")
        .unwrap();
    assert_eq!(main.directions[1].key, "paid");
}

#[tokio::test(flavor = "multi_thread")]
async fn set_up_speech_passthrough_choice_on_creation_and_update() {
    use lt_core::api::{Setup, Speech};

    let h = Harness::new(Some(CONFIG));
    h.devices.foreign("headset", EndpointKind::Sink);
    h.devices.foreign("mic", EndpointKind::Source);

    // Declined on creation: `lt_speak` is created without passthrough and no loopback is made.
    h.engine
        .set_up(Setup {
            profile: "main".into(),
            key: "paid".into(),
            language: "ru".into(),
            output: "headset".into(),
            speech: Some(Speech {
                language: "en".into(),
                microphone: "mic".into(),
                passthrough: Some(false),
            }),
        })
        .await
        .unwrap();
    assert_eq!(h.config().device("lt_speak").unwrap().passthrough, None);
    let made = lock(&h.devices.loopbacks_made).clone();
    assert_eq!(
        made,
        ["lt_listen"],
        "the voice never passes, not even briefly"
    );

    // Explicit `Some(true)` enables passthrough on an existing `lt_speak`.
    h.engine
        .set_up(Setup {
            profile: "main".into(),
            key: "paid".into(),
            language: "ru".into(),
            output: "headset".into(),
            speech: Some(Speech {
                language: "en".into(),
                microphone: "mic".into(),
                passthrough: Some(true),
            }),
        })
        .await
        .unwrap();
    assert_eq!(
        h.config()
            .device("lt_speak")
            .unwrap()
            .passthrough
            .as_deref(),
        Some("mic")
    );
    assert!(lock(&h.devices.loopbacks).contains_key("lt_speak"));

    // Explicit `Some(false)` turns passthrough off on an existing `lt_speak`.
    h.engine
        .set_up(Setup {
            profile: "main".into(),
            key: "paid".into(),
            language: "ru".into(),
            output: "headset".into(),
            speech: Some(Speech {
                language: "en".into(),
                microphone: "mic".into(),
                passthrough: Some(false),
            }),
        })
        .await
        .unwrap();
    assert_eq!(h.config().device("lt_speak").unwrap().passthrough, None);
    assert!(!lock(&h.devices.loopbacks).contains_key("lt_speak"));
}

#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn setup_rules_needs_setup_find_working_key_and_key_for_paste() {
    use lt_core::api::{KeyInfo, KeyTarget, KeyTargetError};
    use lt_core::config::Tier;
    use lt_core::ports::Origin;
    use lt_core::provider::{ProviderError, ProviderErrorKind};

    // needs_setup: empty config -> true; disabled direction with valued key -> false;
    // unreadable secret store -> false; direction with empty key -> true.
    let empty = Harness::new(None);
    assert!(empty.engine.needs_setup().await.unwrap());

    let h = Harness::new(Some(CONFIG));
    assert!(!h.engine.needs_setup().await.unwrap());
    h.engine
        .set_direction_enabled("video", "tv", false)
        .await
        .unwrap();
    assert!(!h.engine.needs_setup().await.unwrap());
    h.secrets.fail_get.store(true, Ordering::SeqCst);
    assert!(!h.engine.needs_setup().await.unwrap());
    h.secrets.fail_get.store(false, Ordering::SeqCst);
    lock(&h.secrets.env).remove("PAID");
    assert!(h.engine.needs_setup().await.unwrap());

    // find_working_key: prefers `preferred`, skips rejected, returns unchecked on non-rejection.
    lock(&h.secrets.env).insert("PAID".into(), "paid-val".into());
    lock(&h.secrets.env).insert("FREE".into(), "free-val".into());
    let keys = h.engine.keys().await.unwrap();
    let found = h
        .engine
        .find_working_key(&keys, Some("free"))
        .await
        .unwrap();
    assert_eq!(found.name, "free");
    assert_eq!(found.provider, "p");
    assert_eq!(found.tier, Tier::Free);
    assert_eq!(found.unchecked, None);

    // Rejected preferred key falls through to the next stored key.
    lock(&h.secrets.env).insert("FREE".into(), "bad".into());
    let found = h
        .engine
        .find_working_key(&keys, Some("free"))
        .await
        .unwrap();
    assert_eq!(found.name, "paid");
    assert_eq!(found.unchecked, None);

    // Non-rejection failure (e.g. network) returns unchecked with reason.
    let net_err = ProviderError::new(ProviderErrorKind::Network, "offline");
    *lock(&h.kind.verify_error) = Some(net_err.clone());
    let found = h
        .engine
        .find_working_key(&keys, Some("paid"))
        .await
        .unwrap();
    assert_eq!(found.name, "paid");
    assert_eq!(found.unchecked, Some(net_err));
    *lock(&h.kind.verify_error) = None;

    // All rejected -> None.
    lock(&h.secrets.env).insert("PAID".into(), "bad".into());
    assert!(h.engine.find_working_key(&keys, None).await.is_none());

    // key_for_paste: existing approved, missing tier, unapproved, unreadable.
    let key =
        |name: &str, tier: Tier, value: Result<Option<(Origin, usize)>, String>, approved: bool| {
            KeyInfo {
                name: name.into(),
                provider: "p".into(),
                tier,
                env_var: Some("ENV".into()),
                value,
                approved,
                warning: None,
            }
        };
    let ok_existing =
        crate::key_for_paste(&[key("my_free", Tier::Free, Ok(None), true)], Tier::Free);
    assert_eq!(
        ok_existing,
        Ok(KeyTarget {
            name: "my_free".into(),
            provider: "p".into(),
            tier: Tier::Free,
            env_var: Some("ENV".into()),
            replace: true,
        })
    );
    assert_eq!(
        crate::key_for_paste(&[], Tier::Paid),
        Ok(KeyTarget {
            name: "paid".into(),
            provider: "gemini".into(),
            tier: Tier::Paid,
            env_var: None,
            replace: false,
        })
    );
    assert_eq!(
        crate::key_for_paste(
            &[key(
                "paid",
                Tier::Paid,
                Ok(Some((Origin::SecretStore, 8))),
                false
            )],
            Tier::Paid,
        ),
        Err(KeyTargetError::NotApproved {
            name: "paid".into(),
            provider: "p".into(),
        })
    );
    assert_eq!(
        crate::key_for_paste(
            &[key("paid", Tier::Paid, Err("locked".into()), true)],
            Tier::Paid,
        ),
        Err(KeyTargetError::Unreadable {
            name: "paid".into(),
            error: "locked".into(),
        })
    );
}

/// A setup of `profile` with speech into `en` and the passthrough choice `passthrough`.
fn speech_setup(profile: &str, passthrough: Option<bool>) -> lt_core::api::Setup {
    lt_core::api::Setup {
        profile: profile.into(),
        key: "paid".into(),
        language: "ru".into(),
        output: "headset".into(),
        speech: Some(lt_core::api::Speech {
            language: "en".into(),
            microphone: "mic".into(),
            passthrough,
        }),
    }
}

fn setup_harness() -> Harness {
    let h = Harness::new(Some(CONFIG));
    h.devices.foreign("headset", EndpointKind::Sink);
    h.devices.foreign("speakers", EndpointKind::Sink);
    h.devices.foreign("mic", EndpointKind::Source);
    h
}

#[tokio::test(flavor = "multi_thread")]
async fn set_up_declined_voice_removes_a_leftover_loopback() {
    let h = setup_harness();
    h.engine
        .set_up(speech_setup("main", Some(true)))
        .await
        .unwrap();
    let leftover = lock(&h.devices.loopbacks).remove("lt_speak").unwrap();
    h.engine.remove_passthrough("lt_speak").await.unwrap();
    lock(&h.devices.loopbacks).insert("lt_speak".into(), leftover);

    h.engine
        .set_up(speech_setup("main", Some(false)))
        .await
        .unwrap();
    assert!(!lock(&h.devices.loopbacks).contains_key("lt_speak"));
}

#[tokio::test(flavor = "multi_thread")]
async fn refused_set_up_changes_neither_config_nor_devices() {
    let h = setup_harness();
    h.engine
        .set_up(speech_setup("main", Some(false)))
        .await
        .unwrap();
    let config = h.config();
    let made = lock(&h.devices.loopbacks_made).clone();

    for (profile, language) in [("", "de"), ("work", "")] {
        let mut refused = speech_setup(profile, Some(true));
        refused.output = "speakers".into();
        refused.language = language.into();
        let err = h.engine.set_up(refused).await.unwrap_err();
        assert!(matches!(err, ApiError::Invalid(_)), "{err:?}");
        assert_eq!(h.config(), config, "`{profile}` `{language}`");
        assert_eq!(*lock(&h.devices.loopbacks_made), made);
    }

    // The same on an empty config: no device is left behind.
    let h = Harness::new(None);
    h.devices.foreign("headset", EndpointKind::Sink);
    h.devices.foreign("mic", EndpointKind::Source);
    let live = h.devices.names();
    h.engine.set_up(speech_setup("", None)).await.unwrap_err();
    assert_eq!(h.devices.names(), live);
}

#[tokio::test(flavor = "multi_thread")]
async fn set_up_second_profile_speaks_through_the_same_microphone() {
    let h = setup_harness();
    h.engine.set_up(speech_setup("main", None)).await.unwrap();
    let before = h.config();
    h.engine.set_up(speech_setup("work", None)).await.unwrap();
    let after = h.config();
    assert_eq!(after.devices, before.devices);
    let profile = |name: &str| after.profiles.iter().find(|p| p.name == name).unwrap();
    assert_eq!(profile("work").directions, profile("main").directions);
    assert_eq!(
        before.profiles.iter().find(|p| p.name == "main"),
        Some(profile("main"))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn without_virtual_devices_nothing_creates_or_needs_them() {
    let text = CONFIG.replace("input = \"video_in\"", "input = \"cable\"");
    let h = Harness::new(Some(&text));
    h.devices.no_virtual_devices.store(true, Ordering::SeqCst);
    h.devices.foreign("cable", EndpointKind::Sink);
    assert!(!h.engine.features().virtual_devices);

    let device = Device {
        id: "tv".into(),
        kind: DeviceKind::Speaker,
        description: "TV".into(),
        persist: false,
        passthrough: None,
        original_volume: None,
    };
    let setup = lt_core::api::Setup {
        profile: "main".into(),
        key: "paid".into(),
        language: "ru".into(),
        output: "cable".into(),
        speech: None,
    };
    for result in [
        h.engine.add_device(device).await,
        h.engine.persist_device("video_in", true).await,
        h.engine.reconcile_devices().await.map(drop),
        h.engine
            .set_passthrough("video_in", Some("cable".into()), None)
            .await
            .map(drop),
        h.engine.remove_passthrough("video_in").await,
        h.engine.set_up(setup).await.map(drop),
    ] {
        assert_eq!(
            result,
            Err(ApiError::Failed(
                "virtual devices are not supported on this system".into()
            ))
        );
    }
    assert_eq!(h.config_text().as_deref(), Some(text.as_str()));

    assert_eq!(h.engine.restore_passthrough().await, Ok(()));
    lock(&h.secrets.env).remove("PAID");
    assert_eq!(h.engine.needs_setup().await, Ok(false));
}

#[tokio::test(flavor = "multi_thread")]
async fn without_virtual_devices_existing_endpoints_are_listed_and_translated() {
    let h = Harness::new(Some(
        &CONFIG.replace("input = \"video_in\"", "input = \"cable\""),
    ));
    h.devices.no_virtual_devices.store(true, Ordering::SeqCst);
    h.devices.foreign("cable", EndpointKind::Sink);
    assert_eq!(h.engine.devices().await.unwrap().endpoints[0].name, "cable");
    h.engine
        .start(StartRequest::Profile("video".into()))
        .await
        .unwrap();
    assert!(lock(&h.audio.feeds).contains_key("cable"));

    // A direction on a device of the config, which cannot be created here.
    h.engine
        .create_profile(super::profile("virtual", "video_in", "paid"))
        .await
        .unwrap();
    let error = h
        .engine
        .start(StartRequest::Profile("virtual".into()))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("not supported"), "{error}");
}
