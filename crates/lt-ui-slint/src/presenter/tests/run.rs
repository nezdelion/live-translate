//! Run control, write queue and event reducer against the engine.

use lt_engine::api::StartRequest;
use lt_engine::config::Profile;
use lt_engine::ports::EndpointKind;
use lt_testkit::lock;

use crate::presenter::reducer::Effect;
use crate::presenter::run_control::Source;
use crate::presenter::tray_state::{Icon, tray_state};
use crate::testing::{Env, Ui, until};

fn video() -> StartRequest {
    StartRequest::Profile("video".into())
}

fn call() -> StartRequest {
    StartRequest::Profile("call".into())
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_during_a_blocked_prepare_ends_stopped_for_good() {
    let env = Env::new();
    let engine = env.engine();
    let ui = Ui::new(engine.clone());
    let (entered, release) = env.host.gate_state_lock();

    ui.core.control.start(video(), Source::Tray);
    entered.await.unwrap();
    ui.core.control.stop_and_wait().await;
    release.send(()).unwrap();
    // A write takes the state lock: the abandoned prepare has finished by then.
    engine
        .set_settings(lt_engine::api::Settings { auto_start: false })
        .await
        .unwrap();

    assert_eq!(engine.status().await.run, None);
    assert_eq!(
        env.kind.connects.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    assert!(lock(&env.audio.feeds).is_empty());
    assert_eq!(ui.view().running(), None);
    // The cancelled start is not reported as a failure.
    assert!(
        !ui.effects()
            .iter()
            .any(|e| matches!(e, Effect::StartFailed { .. }))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn commands_from_window_and_tray_apply_in_issue_order() {
    let env = Env::new();
    let engine = env.engine();
    let ui = Ui::new(engine.clone());

    // Window Start, then tray Stop: stopped.
    ui.core.control.start(video(), Source::Window);
    ui.core.control.stop_and_wait().await;
    assert_eq!(engine.status().await.run, None);

    // Tray Stop, then window Start: running.
    ui.core.control.stop();
    ui.core.control.start(video(), Source::Window);
    let view = ui.until_view(|v| v.running() == Some("video")).await;
    assert_eq!(
        engine.status().await.run.map(|r| r.run_id),
        view.run.map(|r| r.run_id)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn picking_the_running_profile_again_keeps_its_run() {
    let env = Env::new();
    env.devices.foreign("mic", EndpointKind::Source);
    let ui = Ui::new(env.engine());
    ui.core.control.start(video(), Source::Tray);
    let first = ui.until_view(|v| v.running() == Some("video")).await;
    let id = first.run.unwrap().run_id;

    ui.core.control.start(video(), Source::Tray);
    ui.core.control.start(call(), Source::Tray);
    ui.until_view(|v| v.running() == Some("call")).await;
    // Had the re-pick restarted `video`, two runs would have ended.
    let ended: Vec<_> = ui
        .effects()
        .into_iter()
        .filter_map(|e| match e {
            Effect::Ended(ended) => Some(ended.end.run_id),
            _ => None,
        })
        .collect();
    assert_eq!(ended, [id]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_switch_marks_nothing_running_and_shows_why() {
    let env = Env::new(); // `call` captures `mic`, which does not exist
    let ui = Ui::new(env.engine());
    ui.core.control.start(video(), Source::Tray);
    ui.until_view(|v| v.running() == Some("video")).await;

    ui.core.control.start(call(), Source::Tray);
    until(|| {
        ui.effects()
            .iter()
            .any(|e| matches!(e, Effect::StartFailed { .. }))
    })
    .await;
    let view = ui
        .until_view(|v| v.run.is_none() && v.error.is_some())
        .await;
    let error = view.error.clone().unwrap();
    assert_eq!(error.profile.as_deref(), Some("call"));
    assert!(
        error.message.contains("`mic` not found"),
        "{}",
        error.message
    );
    // The switch ended `video` normally; its end was raised once.
    let ended: Vec<_> = ui
        .effects()
        .into_iter()
        .filter_map(|e| match e {
            Effect::Ended(end) => Some(end.profile),
            _ => None,
        })
        .collect();
    assert_eq!(ended, [Some("video".to_owned())]);
    // The start reply is the single source of the failure, not its `Error` event as well.
    let failures = ui
        .effects()
        .iter()
        .filter(|e| matches!(e, Effect::StartFailed { .. }))
        .count();
    assert_eq!(failures, 1);
    assert_eq!(tray_state(&view).icon, Icon::Error);

    // The next start clears the error.
    ui.core.control.start(video(), Source::Tray);
    let view = ui.until_view(|v| v.running() == Some("video")).await;
    assert_eq!(view.error, None);
    assert_ne!(tray_state(&view).icon, Icon::Error);
}

#[tokio::test(flavor = "multi_thread")]
async fn delayed_rename_and_parallel_save_keep_the_run_and_show_the_new_name() {
    let env = Env::new();
    let engine = env.engine();
    let ui = Ui::new(engine.clone());
    ui.core.control.start(video(), Source::Tray);
    let id = ui
        .until_view(|v| v.running() == Some("video"))
        .await
        .run
        .unwrap()
        .run_id;

    let (entered, release) = env.host.gate_state_lock();
    let e = engine.clone();
    ui.core.write(
        async move { e.rename_profile("video", "movies").await },
        |r| {
            r.unwrap();
        },
    );
    entered.await.unwrap();
    // Status and Stop are not blocked by the write in progress.
    assert_eq!(engine.status().await.run.map(|r| r.run_id), Some(id));
    let e = engine.clone();
    let mut other: Profile = e.profiles().await.unwrap().remove(1);
    other.directions[0].target = "de".into();
    ui.core
        .write(async move { e.update_profile(other).await }, |r| {
            r.unwrap();
        });
    release.send(()).unwrap();

    let view = ui.until_view(|v| v.running() == Some("movies")).await;
    assert_eq!(view.run.unwrap().run_id, id);
    let names: Vec<_> = engine
        .profiles()
        .await
        .unwrap()
        .into_iter()
        .map(|p| (p.name, p.directions[0].target.clone()))
        .collect();
    assert_eq!(
        names,
        [("movies".into(), "ru".into()), ("call".into(), "de".into())]
    );
}

#[tokio::test(start_paused = true)]
async fn transcripts_reach_the_view_within_500_ms_of_the_event() {
    use lt_engine::provider::SessionEvent;
    use tokio::time::{Duration, Instant};

    use crate::presenter::events::Output;
    use crate::presenter::transcripts::Line;
    use crate::testing::speak;

    let env = Env::new();
    let ui = Ui::new(env.engine());
    ui.core.control.start(video(), Source::Window);
    ui.until_view(|v| v.running() == Some("video")).await;
    speak(&env).await;

    let sent = Instant::now();
    env.kind
        .with_session(0, |s| s.emit(SessionEvent::Heard("hello".into())));
    ui.until_view(|v| v.transcripts.0.contains_key(&'A')).await;
    let shown = lock(&ui.out)
        .iter()
        .find_map(|(at, o)| match o {
            Output::View(v)
                if v.transcripts
                    .0
                    .get(&'A')
                    .is_some_and(|l| l.heard.lines.back() == Some(&Line::Text("hello".into()))) =>
            {
                Some(*at)
            }
            _ => None,
        })
        .unwrap();
    assert!(
        shown - sent <= Duration::from_millis(500),
        "{:?}",
        shown - sent
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_while_capture_opens_clears_starting_on_run() {
    use lt_engine::api::DirectionState;
    use tokio::time::{Duration, timeout};

    let env = Env::new();
    let engine = env.engine();
    let ui = Ui::new(engine.clone());
    let (entered, _release) = env.audio.gate_open();
    ui.core.control.start(video(), Source::Window);
    entered.await.unwrap();
    ui.until_view(|v| {
        v.run.as_ref().is_some_and(|r| {
            r.directions
                .iter()
                .any(|d| d.state == DirectionState::Starting)
        })
    })
    .await;

    ui.core.control.stop_and_wait().await;
    assert_eq!(engine.status().await.run, None);
    let _ = timeout(Duration::from_secs(1), ui.until_view(|v| v.run.is_none())).await;
    assert_eq!(ui.view().run, None, "Run should show Stopped");
}
