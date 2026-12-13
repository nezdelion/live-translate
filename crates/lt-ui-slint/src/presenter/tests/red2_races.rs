//! Races at the engine, presenter and run-dispatcher boundaries.

use std::cell::RefCell;
use std::fs::{self, File};
use std::io::Write;
use std::sync::mpsc as thread_channel;

use lt_engine::api::{Delivery, EventKind, StartRequest};
use rustix::fs::{CWD, Mode, OFlags, mkfifoat, open};
use tokio::sync::{mpsc, oneshot, watch};

use crate::presenter::Core;
use crate::presenter::reducer::{Effect, Input, SaveOutcome};
use crate::presenter::run_control::{RunControl, RunReply, Source};
use crate::testing::{CONFIG, Env, Ui, speak, until};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn red2_h3_renaming_and_editing_a_running_profile_restarts_it_under_the_new_name() {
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

    let loaded = ui.core.engine.profiles().await.unwrap().remove(0);
    let mut edited = loaded.clone();
    edited.name = "movies".into();
    edited.directions[0].speed = 1.25;
    let (done, saved) = oneshot::channel();
    ui.core
        .save_profile(Some(loaded), edited.clone(), false, move |result| {
            let _ = done.send(result);
        });
    teardown.await.unwrap();
    saved.await.unwrap().unwrap();
    assert_eq!(ui.core.engine.profiles().await.unwrap()[0], edited);
    // The rename is now committed and the engine has seen it. Only now let the
    // queued restart acquire the lease.
    assert!(ui.core.engine.status().await.run.is_none());
    release.send(()).unwrap();

    let outcome = || {
        ui.effects().into_iter().find_map(|effect| match effect {
            Effect::Saved(outcome) => Some(outcome),
            _ => None,
        })
    };
    until(|| outcome().is_some()).await;
    assert_eq!(
        outcome(),
        Some(SaveOutcome::Restarted),
        "the saved profile should restart as movies"
    );
    ui.until_view(|view| view.running() == Some("movies")).await;
}

fn count_starts(replies: &mut mpsc::UnboundedReceiver<Input>) -> usize {
    std::iter::from_fn(|| replies.try_recv().ok())
        .filter(|input| matches!(input, Input::Run(RunReply::Issued { start: true })))
        .count()
}

#[tokio::test]
async fn red2_m5_late_autostart_does_not_override_a_manual_start_then_stop() {
    let config = format!("auto_start = true\nlast_profile = \"video\"\n{CONFIG}");
    let env = Env::with(&config);
    let (send, mut replies) = mpsc::unbounded_channel();
    let (_shown, running) = watch::channel(None);
    let core = Core::start(env.engine(), |_| {});
    let core = Core {
        control: RunControl::spawn(core.engine.clone(), running, send),
        ..core
    };

    // Hold the already-issued settings read on a FIFO. Restore the regular file
    // before issuing the manual commands, so only the startup read is delayed.
    let config_path = &env.paths.config;
    let saved_path = config_path.with_extension("saved");
    fs::rename(config_path, &saved_path).unwrap();
    mkfifoat(CWD, config_path, Mode::RUSR | Mode::WUSR).unwrap();
    let startup = tokio::spawn({
        let core = core.clone();
        async move { core.auto_start().await }
    });
    let writer = RefCell::new(None);
    until(|| {
        match open(
            config_path,
            OFlags::WRONLY | OFlags::NONBLOCK,
            Mode::empty(),
        ) {
            Ok(fd) => *writer.borrow_mut() = Some(File::from(fd)),
            Err(rustix::io::Errno::NXIO) => {}
            Err(error) => panic!("opening delayed settings writer: {error}"),
        }
        writer.borrow().is_some()
    })
    .await;
    fs::rename(saved_path, config_path).unwrap();

    let (preparing, release_open) = env.audio.gate_open();
    core.control
        .start(StartRequest::Profile("video".into()), Source::Tray);
    preparing.await.unwrap();
    core.control.stop_and_wait().await;
    drop(release_open);
    assert_eq!(count_starts(&mut replies), 1, "the user issued one Start");

    writer.take().unwrap().write_all(config.as_bytes()).unwrap();
    startup.await.unwrap();
    // The acknowledged Stop fences the dispatcher's processing of any Start
    // just submitted by auto-start. Issued replies survive this cleanup Stop.
    core.control.stop_and_wait().await;
    assert_eq!(
        count_starts(&mut replies),
        0,
        "late startup settings submitted a new Start after the user's Stop"
    );
}

#[tokio::test]
async fn red2_m5_picking_a_confirmed_start_again_while_the_view_lags_is_a_noop() {
    let env = Env::new();
    let engine = env.engine();
    // Keep the reducer's watch at the pre-start value until both clicks have
    // reached the dispatcher, as if the RunStarted event were still in transit.
    let (_shown, running) = watch::channel(None);
    let (send, mut replies) = mpsc::unbounded_channel();
    let control = RunControl::spawn(engine.clone(), running, send);
    let pick = || control.start(StartRequest::Profile("video".into()), Source::Tray);

    let mut events = engine.subscribe();
    pick();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while let Some(delivery) = events.recv().await {
            if matches!(delivery, Delivery::Event(event) if matches!(event.kind, EventKind::RunStarted { .. })) {
                return;
            }
        }
        panic!("engine ended before its first run started");
    }).await.expect("engine confirmed the first Start");
    // Status is served after the actor sends the successful Start reply.
    assert_eq!(
        engine.status().await.run.unwrap().profile.as_deref(),
        Some("video")
    );
    assert_eq!(count_starts(&mut replies), 1);
    pick();
    control.stop_and_wait().await;
    assert_eq!(
        count_starts(&mut replies),
        0,
        "the same profile was dispatched again after the engine confirmed its start"
    );
}
