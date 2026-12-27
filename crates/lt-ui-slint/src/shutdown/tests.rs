//! Quit runs in a child process, since it ends the process.

use std::sync::atomic::Ordering;

use lt_engine::api::StartRequest;
use tokio::runtime::Runtime;

use crate::app::tests::{Fixture, run_until_exit, state_file};
use crate::testing::{Env, in_child, mark_quit};
use crate::tray::TrayEvent;
use crate::ui_state::{self, UiState};

fn ends(log: &str) -> usize {
    log.matches("final usage").count()
}

#[test]
fn quit_while_translating_logs_the_usage_and_frees_the_run_lease() {
    let exited = in_child(|root| {
        let f = Fixture::new(root, true);
        let events = f.begin();
        events.send(TrayEvent::Start).unwrap();
        f.env.speak();
        mark_quit();
        events.send(TrayEvent::Quit).unwrap();
        run_until_exit();
    });
    exited.assert_quit();
    let log = exited.log();
    assert_eq!(ends(&log), 1, "{log}");
    assert!(
        log.contains("run 1 (profile `video`) ended, stopped; final usage; tv (key paid): sent"),
        "{log}"
    );

    // The next start takes the run lease.
    let runtime = Runtime::new().unwrap();
    runtime.block_on(async {
        let engine = Env::at(exited.root.path()).engine();
        engine.start(StartRequest::Last).await.unwrap();
    });
}

#[test]
fn stop_then_quit_logs_the_usage_once() {
    let exited = in_child(|root| {
        let f = Fixture::new(root, true);
        let events = f.begin();
        events.send(TrayEvent::Start).unwrap();
        f.env.speak();
        events.send(TrayEvent::Stop).unwrap();
        events.send(TrayEvent::Quit).unwrap();
        mark_quit();
        run_until_exit();
    });
    exited.assert_quit();
    let log = exited.log();
    assert_eq!(ends(&log), 1, "{log}");
}

#[test]
fn quit_after_stop_logs_the_usage_even_when_the_end_event_is_not_delivered() {
    let exited = in_child(|root| {
        // Not begun, so nothing follows the runs.
        let f = Fixture::new(root, true);
        f.app.tray_event(TrayEvent::Start);
        f.env.speak();
        f.app.tray_event(TrayEvent::Stop);
        f.until(|f| f.running().is_none());
        mark_quit();
        f.app.tray_event(TrayEvent::Quit);
        run_until_exit();
    });
    exited.assert_quit();
    let log = exited.log();
    assert_eq!(ends(&log), 1, "{log}");
}

#[test]
fn quit_with_a_hanging_session_close_exits_in_time_and_logs_it() {
    let exited = in_child(|root| {
        let f = Fixture::new(root, true);
        let events = f.begin();
        events.send(TrayEvent::Start).unwrap();
        f.env.speak();
        f.env.kind.faults.hang_close.store(true, Ordering::SeqCst);
        mark_quit();
        events.send(TrayEvent::Quit).unwrap();
        // The window thread is stuck too: it never tells the window size.
        loop {
            std::thread::park();
        }
    });
    exited.assert_quit();
    let log = exited.log();
    assert!(log.contains("shutdown abandoned direction tv"), "{log}");
    assert!(
        log.contains("shutdown abandoned: saving the window size"),
        "{log}"
    );
    assert_eq!(ends(&log), 1, "{log}");
}

#[test]
fn quit_with_every_worker_blocked_exits_in_time() {
    let exited = in_child(|root| {
        let f = Fixture::new(root, true);
        let workers = f.rt.metrics().num_workers();
        let blocked = std::sync::Arc::new(std::sync::Barrier::new(workers + 1));
        for _ in 0..workers {
            let blocked = blocked.clone();
            f.rt.spawn(async move {
                blocked.wait();
                loop {
                    std::thread::park();
                }
            });
        }
        blocked.wait();
        mark_quit();
        f.app.tray_event(TrayEvent::Quit);
        run_until_exit();
    });
    exited.assert_quit();
}

#[test]
fn quit_with_the_window_hidden_keeps_the_stored_size() {
    let stored = UiState {
        main_width: 400,
        width: 1000,
        height: 700,
    };
    let exited = in_child(|root| {
        ui_state::save(&state_file(root), stored).unwrap();
        let f = Fixture::new(root, true);
        let events = f.begin();
        mark_quit();
        events.send(TrayEvent::Quit).unwrap();
        run_until_exit();
    });
    exited.assert_quit();
    assert_eq!(ui_state::load(&state_file(exited.root.path())), stored);
}
