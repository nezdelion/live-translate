//! Red tests for review round 3 findings (presenter level).

use std::cell::RefCell;
use std::fs::{self, File};
use std::io::Write;
use std::sync::mpsc as thread_channel;

use lt_engine::api::StartRequest;
use lt_engine::ports::EndpointKind;
use rustix::fs::{CWD, Mode, OFlags, mkfifoat, open};
use tokio::sync::oneshot;

use crate::presenter::events::Output;
use crate::presenter::reducer::Effect;
use crate::presenter::run_control::Source;
use crate::testing::{CONFIG, Env, Ui, speak, until};

/// R2: a second Save of a profile whose first restart is still tearing down the old
/// session renames it after an Update that the engine already queued under the old name.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn red3_r2_second_save_with_rename_during_restart_teardown_restarts_under_new_name() {
    let env = Env::new();
    let ui = Ui::new(env.engine());
    let (closing, teardown) = oneshot::channel();
    let (release, hold) = thread_channel::channel();
    env.host.on_lease_release(move || {
        let _ = closing.send(());
        let _ = hold.recv();
    });
    ui.core
        .control
        .start(StartRequest::Profile("video".into()), Source::Window);
    speak(&env).await;
    ui.until_view(|view| view.running() == Some("video")).await;

    // First Save: speed 1.25 restarts `video`; its teardown is held.
    let loaded = ui.core.engine.profiles().await.unwrap().remove(0);
    let mut first = loaded.clone();
    first.directions[0].speed = 1.25;
    let (done, saved) = oneshot::channel();
    ui.core
        .save_profile(Some(loaded), first.clone(), false, move |result| {
            let _ = done.send(result);
        });
    teardown.await.unwrap();
    saved.await.unwrap().unwrap();
    assert!(ui.core.engine.status().await.run.is_none());

    // Second Save while that restart still waits for the lease: speed 1.5 and a new name.
    let mut second = first.clone();
    second.name = "movies".into();
    second.directions[0].speed = 1.5;
    let (done, saved) = oneshot::channel();
    ui.core
        .save_profile(Some(first), second.clone(), false, move |result| {
            let _ = done.send(result);
        });
    saved.await.unwrap().unwrap();
    assert_eq!(ui.core.engine.profiles().await.unwrap()[0], second);
    release.send(()).unwrap();

    // The restart queued for `video` must follow the rename, not fail on the old name.
    let view = ui
        .until_view(|view| view.running() == Some("movies") || view.error.is_some())
        .await;
    assert_eq!(
        view.running(),
        Some("movies"),
        "translation stays stopped after the second Save: {:?}",
        view.error
    );
}

/// R3: the late `RunStarted` of start A must not clear Stop of the already issued start B.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn red3_r3_started_event_of_the_previous_start_keeps_stop_of_the_new_request() {
    let env = Env::new();
    env.devices.foreign("mic", EndpointKind::Source);
    let ui = Ui::new(env.engine());
    let (closing, teardown) = oneshot::channel();
    let (release_teardown, hold) = thread_channel::channel();
    env.host.on_lease_release(move || {
        let _ = closing.send(());
        let _ = hold.recv();
    });
    // A is held before it publishes anything, so the reducer has not seen its run id.
    let (preparing, release_open) = env.host.gate_state_lock();
    ui.core
        .control
        .start(StartRequest::Profile("video".into()), Source::Window);
    preparing.await.unwrap();
    ui.core
        .control
        .start(StartRequest::Profile("call".into()), Source::Window);
    // B has reached the engine queue, so the dispatcher has already issued it.
    let _ = ui.core.engine.status().await;
    release_open.send(()).unwrap();

    // A starts, the engine switches away from it and waits in its held teardown.
    teardown.await.unwrap();
    let ended = || {
        let out = ui.out.lock().unwrap();
        out.iter()
            .position(|(_, o)| matches!(o, Output::Effect(Effect::Ended(_))))
    };
    until(|| ended().is_some()).await;
    until(|| {
        let out = ui.out.lock().unwrap();
        let at = out
            .iter()
            .position(|(_, o)| matches!(o, Output::Effect(Effect::Ended(_))))
            .unwrap();
        out[at..].iter().any(|(_, o)| matches!(o, Output::View(_)))
    })
    .await;
    let view = ui.view();
    release_teardown.send(()).unwrap();
    assert!(
        view.stoppable(),
        "Stop is gone while `call` still waits for the old session to close: {view:?}"
    );
}

/// R6: Quit closed the dispatcher while a provider Save was still reading. Its
/// `stop_and_wait` is acknowledged without a Stop, and the endpoint change is applied
/// under the running session.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn red3_r6_endpoint_save_after_close_is_not_applied_without_stopping_the_run() {
    const ENDPOINT: &str = "wss://proxy.example/ws";

    let env = Env::new();
    let ui = Ui::new(env.engine());
    ui.core
        .control
        .start(StartRequest::Profile("video".into()), Source::Window);
    speak(&env).await;
    ui.until_view(|view| view.running() == Some("video")).await;

    let draft = ui.core.engine.export_draft().await.unwrap();
    let mut provider = ui.core.engine.providers().await.unwrap().remove(0).provider;
    provider.endpoint = Some(ENDPOINT.into());

    // Hold the Save's first config read on a FIFO.
    let config = &env.paths.config;
    let saved = config.with_extension("saved");
    fs::rename(config, &saved).unwrap();
    mkfifoat(CWD, config, Mode::RUSR | Mode::WUSR).unwrap();
    let (done, result) = oneshot::channel();
    ui.core.save_provider(
        draft,
        Some("gemini".into()),
        "gemini".into(),
        provider,
        move |r| {
            let _ = done.send(r);
        },
    );
    let writer = RefCell::new(None);
    until(|| {
        match open(config, OFlags::WRONLY | OFlags::NONBLOCK, Mode::empty()) {
            Ok(fd) => *writer.borrow_mut() = Some(File::from(fd)),
            Err(rustix::io::Errno::NXIO) => {}
            Err(error) => panic!("opening the delayed config: {error}"),
        }
        writer.borrow().is_some()
    })
    .await;
    fs::rename(&saved, config).unwrap();

    // Quit reaches the dispatcher while the Save is still before its Stop.
    ui.core.control.close();
    writer.take().unwrap().write_all(CONFIG.as_bytes()).unwrap();
    let result = result.await.unwrap();
    assert!(
        result.is_err(),
        "the endpoint Save went through after Quit began; effects {:?}",
        ui.effects()
    );
}
