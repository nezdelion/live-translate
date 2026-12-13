//! Quit runs in a child process (this test binary again), since it ends the process.

use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use lt_engine::Credential;
use lt_engine::api::StartRequest;
use lt_engine::config::Provider;
use lt_engine::provider::{
    Capabilities, Connected, Endpoints, ProviderError, ProviderKind, SessionConfig, Voice,
};
use lt_testkit::{FakeKind, lock};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::watch;
use tokio::time::timeout;

use super::{UsageLog, exit, shutdown};
use crate::app::tests::{Silent, app};
use crate::presenter::Core;
use crate::presenter::events::Output;
use crate::presenter::reducer::Effect;
use crate::presenter::run_control::Source;
use crate::testing::{CONFIG, Env, speak, until};

const CHILD: &str = "LT_UI_QUIT_CHILD";
const MARK: &str = "quit-now";

/// The `fake` kind with a key check that never answers once it reached the provider.
struct HangingVerify(Arc<FakeKind>);

#[async_trait]
impl ProviderKind for HangingVerify {
    fn id(&self) -> &'static str {
        self.0.id()
    }
    fn capabilities(&self) -> Capabilities {
        self.0.capabilities()
    }
    fn validate_instance(&self, provider: &Provider) -> Vec<String> {
        self.0.validate_instance(provider)
    }
    fn endpoints(&self, provider: &Provider) -> Endpoints {
        self.0.endpoints(provider)
    }
    fn model(&self, provider: &Provider) -> String {
        self.0.model(provider)
    }
    async fn connect(
        &self,
        provider: &Provider,
        config: &SessionConfig,
        key: &Credential,
    ) -> Result<Connected, ProviderError> {
        self.0.connect(provider, config, key).await
    }
    async fn verify(&self, provider: &Provider, key: &Credential) -> Result<(), ProviderError> {
        let _ = self.0.verify(provider, key).await;
        std::future::pending().await
    }
    async fn voices(
        &self,
        provider: &Provider,
        language: &str,
        key: &Credential,
    ) -> Result<Vec<Voice>, ProviderError> {
        self.0.voices(provider, language, key).await
    }
}

/// In the child: runs `scenario` up to the quit, then quits.
#[allow(
    clippy::too_many_lines,
    clippy::await_holding_lock,
    clippy::assert_is_empty
)]
fn child(root: &Path, scenario: &str) -> ! {
    crate::app::log_to(&root.join("app.log")).unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(3)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let env = Env::at(root, CONFIG);
        let engine = if matches!(scenario, "hanging-verify" | "busy-state") {
            env.engine_with(Arc::new(HangingVerify(env.kind.clone())))
        } else {
            env.engine()
        };
        let usage = Arc::new(UsageLog::default());
        let log = usage.clone();
        let (logged, ended) = watch::channel(false);
        let (held_end, mut pending_end) = tokio::sync::mpsc::unbounded_channel();
        let delay_delivery = matches!(scenario, "busy-state" | "stop-before-delivery");
        let core = Core::start(engine, move |output| {
            if let Output::Effect(Effect::Ended(end)) = output {
                if delay_delivery {
                    let _ = held_end.send(end);
                } else {
                    log.log(&end);
                    logged.send_replace(true);
                }
            }
        });
        core.control
            .start(StartRequest::Profile("video".into()), Source::Window);
        speak(&env).await;
        match scenario {
            "slow-general" => {
                use rustix::fs::{CWD, Mode, mkfifoat};

                let dir = root.join("config/autostart");
                std::fs::create_dir_all(&dir).unwrap();
                let entry = dir.join("live-translate.desktop");
                mkfifoat(CWD, &entry, Mode::RUSR | Mode::WUSR).unwrap();
                let app = app(core.clone(), root, None, Box::new(Silent));
                app.reload(Some(crate::presenter::Page::General));
                // Opening the writer waits for General's reader. Keep it open without
                // sending any data, so the read cannot finish before the process exits.
                let _writer = std::fs::OpenOptions::new().write(true).open(entry).unwrap();
                println!("{MARK}");
                app.quit();
                std::future::pending::<()>().await;
            }
            "stop-first" => {
                core.control.stop_and_wait().await;
                until(|| *ended.borrow()).await;
            }
            "stop-before-delivery" => {
                core.control.stop_and_wait().await;
                // The engine has returned the end and the reducer has published it.
                // Keep delivery to the app log suspended until after Quit.
                let end = pending_end.recv().await.unwrap();
                assert_eq!(end.profile.as_deref(), Some("video"));
                assert!(!end.end.usage.is_empty());
            }
            "hanging-close" => {
                env.kind
                    .faults
                    .hang_close
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
            "hanging-verify" => {
                // Quit from the app, which knows what it is busy with.
                let app = app(core.clone(), root, None, Box::new(Silent));
                app.verify();
                until(|| !lock(&env.kind.verified).is_empty()).await;
                println!("{MARK}");
                app.quit();
                std::future::pending::<()>().await;
            }
            "busy-state" => {
                let app = app(core.clone(), root, None, Box::new(Silent));
                app.verify();
                until(|| !lock(&env.kind.verified).is_empty()).await;
                let state = app.state();
                assert!(state.checks.checking());
                println!("{MARK}");
                app.quit();
                // The state remains borrowed for the duration of Quit.
                std::future::pending::<()>().await;
                drop(state);
            }
            "fallback-close" => {
                use rustix::fs::{CWD, Mode, mkfifoat};
                use slint::ComponentHandle;
                use slint::platform::WindowEvent;

                use crate::presenter::window::Shell;
                use crate::slint_view::{self, AppWindow};

                i_slint_backend_testing::init_integration_test_with_mock_time();
                let window = AppWindow::new().unwrap();
                let mut app = app(core.clone(), root, None, Box::new(Silent));
                Arc::get_mut(&mut app).unwrap().window = window.as_weak();
                app.state().shell = Some(Shell { tray: false });
                slint_view::wire(&window, &app);
                window.show().unwrap();
                // No reader opens this FIFO, so storing the window state cannot finish.
                mkfifoat(CWD, root.join("ui-state.toml"), Mode::RUSR | Mode::WUSR).unwrap();
                println!("{MARK}");
                window.window().dispatch_event(WindowEvent::CloseRequested);
                std::future::pending::<()>().await;
            }
            _ => {}
        }
        println!("{MARK}");
        shutdown(&core, &usage, Some("video".into()), &[]).await;
    });
    exit()
}

/// Runs this test in a child for `scenario`; returns the time from the quit to the exit and
/// the app log.
#[tokio::main(flavor = "current_thread")]
async fn quit_in_child(test: &str, scenario: &str, root: &Path) -> (Duration, String) {
    let mut process = Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--nocapture", "--test-threads=1"])
        .env_clear()
        .env("HOME", root)
        .env("TMPDIR", root)
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("XDG_RUNTIME_DIR", root.join("run"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path={}/no-bus", root.display()),
        )
        .env(CHILD, format!("{scenario}:{}", root.display()))
        .kill_on_drop(true)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(process.stdout.take().unwrap()).lines();
    timeout(Duration::from_secs(10), async {
        while let Some(line) = lines.next_line().await.unwrap() {
            if line.ends_with(MARK) {
                return;
            }
        }
        panic!("child exited before Quit");
    })
    .await
    .expect("child reached Quit");

    let quit = Instant::now();
    let status = timeout(Duration::from_secs(3), process.wait()).await;
    let elapsed = quit.elapsed();
    if status.is_err() {
        process.kill().await.unwrap();
    }
    assert!(
        status.is_ok(),
        "process still running 3 s after requesting exit ({scenario})"
    );
    let status = status.unwrap().unwrap();
    assert!(status.success(), "{status}");
    (
        elapsed,
        std::fs::read_to_string(root.join("app.log")).unwrap(),
    )
}

/// In the child, runs the scenario named in the environment and never returns.
fn as_child() {
    if let Ok(value) = std::env::var(CHILD) {
        let (scenario, root) = value.split_once(':').unwrap();
        child(Path::new(root), scenario);
    }
}

fn ends(log: &str) -> usize {
    log.lines().filter(|l| l.contains("final usage")).count()
}

#[test]
fn quit_exits_in_time_while_general_is_reading_the_autostart_entry() {
    as_child();
    let temp = tempfile::tempdir().unwrap();
    let (elapsed, _) = quit_in_child(
        "shutdown::tests::quit_exits_in_time_while_general_is_reading_the_autostart_entry",
        "slow-general",
        temp.path(),
    );
    assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");
}

#[test]
fn quit_while_translating_logs_the_usage_and_frees_the_run_lease() {
    as_child();
    let temp = tempfile::tempdir().unwrap();
    let (elapsed, log) = quit_in_child(
        "shutdown::tests::quit_while_translating_logs_the_usage_and_frees_the_run_lease",
        "translating",
        temp.path(),
    );
    assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");
    assert_eq!(ends(&log), 1, "{log}");
    assert!(
        log.contains("run 1 (profile `video`) ended, stopped; final usage; A (key paid): sent"),
        "{log}"
    );

    // The next start takes the run lease.
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let engine = Env::at(temp.path(), CONFIG).engine();
        engine
            .start(StartRequest::Profile("video".into()))
            .await
            .unwrap();
    });
}

#[test]
fn stop_then_quit_logs_the_usage_once() {
    as_child();
    let temp = tempfile::tempdir().unwrap();
    let (_, log) = quit_in_child(
        "shutdown::tests::stop_then_quit_logs_the_usage_once",
        "stop-first",
        temp.path(),
    );
    assert_eq!(ends(&log), 1, "{log}");
}

#[test]
fn quit_with_a_hanging_session_close_exits_in_time_and_logs_it() {
    as_child();
    let temp = tempfile::tempdir().unwrap();
    let (elapsed, log) = quit_in_child(
        "shutdown::tests::quit_with_a_hanging_session_close_exits_in_time_and_logs_it",
        "hanging-close",
        temp.path(),
    );
    assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");
    assert!(log.contains("shutdown abandoned direction A"), "{log}");
    assert_eq!(ends(&log), 1, "{log}");
}

#[test]
fn quit_with_a_hanging_key_check_exits_in_time_and_logs_it() {
    as_child();
    let temp = tempfile::tempdir().unwrap();
    let (elapsed, log) = quit_in_child(
        "shutdown::tests::quit_with_a_hanging_key_check_exits_in_time_and_logs_it",
        "hanging-verify",
        temp.path(),
    );
    assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");
    assert!(
        log.contains("shutdown abandoned: key verification"),
        "{log}"
    );
}

#[test]
fn red2_h5_closing_the_fallback_window_starts_quit_even_if_persistence_blocks() {
    as_child();
    let temp = tempfile::tempdir().unwrap();
    let (_, log) = quit_in_child(
        "shutdown::tests::red2_h5_closing_the_fallback_window_starts_quit_even_if_persistence_blocks",
        "fallback-close",
        temp.path(),
    );
    assert_eq!(
        ends(&log),
        1,
        "closing the window must end translation: {log}"
    );
}

#[tokio::test(start_paused = true)]
async fn red2_h6_quit_shuts_down_the_engine_even_if_an_active_write_never_returns() {
    let env = Env::new();
    let core = Core::start(env.engine(), |_| {});
    let run_id = core
        .engine
        .start(StartRequest::Profile("video".into()))
        .await
        .unwrap();
    speak(&env).await;
    let (entered, writing) = tokio::sync::oneshot::channel();
    let (finish, hold) = tokio::sync::oneshot::channel::<()>();
    core.writes.push(async move {
        let _ = entered.send(());
        let _ = hold.await;
    });
    writing.await.unwrap();

    shutdown(&core, &UsageLog::default(), Some("video".into()), &[]).await;
    let remaining = core.engine.status().await.run;
    drop(finish);
    assert!(
        remaining.is_none(),
        "Quit spent the budget on the write and left run {run_id} active"
    );
}

#[test]
fn red2_m6_quit_logs_an_abandoned_key_check_even_when_state_is_locked() {
    as_child();
    let temp = tempfile::tempdir().unwrap();
    let (_, log) = quit_in_child(
        "shutdown::tests::red2_m6_quit_logs_an_abandoned_key_check_even_when_state_is_locked",
        "busy-state",
        temp.path(),
    );
    assert!(
        log.contains("shutdown abandoned: key verification"),
        "Quit lost the active Verify from its log: {log}"
    );
}

#[test]
fn red2_m7_quit_after_stop_logs_usage_even_when_the_end_event_is_delayed() {
    as_child();
    let temp = tempfile::tempdir().unwrap();
    let (_, log) = quit_in_child(
        "shutdown::tests::red2_m7_quit_after_stop_logs_usage_even_when_the_end_event_is_delayed",
        "stop-before-delivery",
        temp.path(),
    );
    assert_eq!(ends(&log), 1, "Quit lost the final usage from Stop: {log}");
}

// ---------------------------------------------------------------- review round 3

const RED3_CHILD: &str = "LT_UI_RED3_QUIT_CHILD";

/// In the child: stages `scenario` up to the quit, then quits. Never returns.
#[allow(clippy::too_many_lines)]
fn red3_child(root: &Path, scenario: &str) -> ! {
    use std::sync::atomic::Ordering;

    crate::app::log_to(&root.join("app.log")).unwrap();
    match scenario {
        "stalled-dispatcher" => {
            // The presenter runs on its own runtime whose only thread is parked for a
            // while right after it sent Stop, as when delivery to the app lags.
            let engine_rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap();
            let ui_rt = Arc::new(
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap(),
            );
            let env = Env::at(root, CONFIG);
            let engine = {
                let _entered = engine_rt.enter();
                env.engine()
            };
            let core = {
                let _entered = ui_rt.enter();
                Core::start(engine, |_| {})
            };
            std::thread::spawn({
                let ui_rt = ui_rt.clone();
                move || ui_rt.block_on(std::future::pending::<()>())
            });
            let (go, go_rx) = tokio::sync::oneshot::channel::<()>();
            let (frozen, frozen_rx) = std::sync::mpsc::channel();
            ui_rt.handle().spawn({
                let control = core.control.clone();
                async move {
                    go_rx.await.unwrap();
                    control.stop();
                    // Queued behind the dispatcher, which sends Stop to the engine first.
                    tokio::spawn(async move {
                        let _ = frozen.send(());
                        std::thread::sleep(Duration::from_millis(1500));
                    });
                }
            });
            engine_rt.block_on(async {
                core.control
                    .start(StartRequest::Profile("video".into()), Source::Window);
                speak(&env).await;
                go.send(()).unwrap();
                frozen_rx.recv().unwrap();
                println!("{MARK}");
                let usage = UsageLog::default();
                shutdown(&core, &usage, Some("video".into()), &[]).await;
            });
        }
        "budget" => {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(3)
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                i_slint_backend_testing::init_integration_test_with_mock_time();
                let env = Env::at(root, CONFIG);
                let core = Core::start(env.engine(), |_| {});
                core.control
                    .start(StartRequest::Profile("video".into()), Source::Window);
                speak(&env).await;
                env.kind.faults.hang_close.store(true, Ordering::SeqCst);
                let app = app(core.clone(), root, None, Box::new(Silent));
                // A config write in progress costs the whole write budget.
                let (entered, writing) = tokio::sync::oneshot::channel();
                core.writes.push(async move {
                    let _ = entered.send(());
                    std::future::pending::<()>().await;
                });
                writing.await.unwrap();
                println!("{MARK}");
                // The window never answers the size query: another 100 ms.
                app.quit();
                std::future::pending::<()>().await;
            });
        }
        "stale-page" => {
            use slint::ComponentHandle;

            use crate::presenter::Page;
            use crate::slint_view::{self, AppWindow, Bridge};

            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(3)
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                i_slint_backend_testing::init_integration_test_with_mock_time();
                let env = Env::at(root, CONFIG);
                let core = Core::start(env.engine(), |_| {});
                let window = AppWindow::new().unwrap();
                let mut app = app(core, root, None, Box::new(Silent));
                Arc::get_mut(&mut app).unwrap().window = window.as_weak();
                slint_view::wire(&window, &app);
                let bridge = window.global::<Bridge>();
                let index = |page: Page| i32::try_from(page.index()).unwrap();

                // A background Show chose About and queued it for the Slint thread ...
                app.state().page = Some(Page::About);
                slint_view::show(&app, Page::About, None);
                // ... the user picks General before that callback runs.
                bridge.set_page(index(Page::General));
                bridge.invoke_page_changed(index(Page::General));
                slint::quit_event_loop().unwrap();
                slint::run_event_loop_until_quit().unwrap();
                assert_eq!(
                    bridge.get_page(),
                    index(Page::About),
                    "the queued Show should have put About on screen"
                );
                println!("{MARK}");
                app.quit();
                std::future::pending::<()>().await;
            });
        }
        other => panic!("unknown scenario {other}"),
    }
    exit()
}

/// Runs this test in a child for `scenario`; returns the time from the quit to the exit and
/// the app log.
#[tokio::main(flavor = "current_thread")]
async fn red3_quit_in_child(test: &str, scenario: &str, root: &Path) -> (Duration, String) {
    let mut process = Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--nocapture", "--test-threads=1"])
        .env_clear()
        .env("HOME", root)
        .env("TMPDIR", root)
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("XDG_RUNTIME_DIR", root.join("run"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path={}/no-bus", root.display()),
        )
        .env(RED3_CHILD, format!("{scenario}:{}", root.display()))
        .kill_on_drop(true)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(process.stdout.take().unwrap()).lines();
    timeout(Duration::from_secs(10), async {
        while let Some(line) = lines.next_line().await.unwrap() {
            if line.ends_with(MARK) {
                return;
            }
        }
        panic!("child exited before Quit");
    })
    .await
    .expect("child reached Quit");

    let quit = Instant::now();
    let status = timeout(Duration::from_secs(5), process.wait()).await;
    let elapsed = quit.elapsed();
    if status.is_err() {
        process.kill().await.unwrap();
    }
    assert!(
        status.is_ok(),
        "process still running 5 s after Quit ({scenario})"
    );
    let status = status.unwrap().unwrap();
    assert!(status.success(), "{status}");
    (
        elapsed,
        std::fs::read_to_string(root.join("app.log")).unwrap_or_default(),
    )
}

fn as_red3_child() {
    if let Ok(value) = std::env::var(RED3_CHILD) {
        let (scenario, root) = value.split_once(':').unwrap();
        red3_child(Path::new(root), scenario);
    }
}

#[test]
fn red3_r4_quit_right_after_stop_logs_usage_even_when_the_dispatcher_lags() {
    as_red3_child();
    let temp = tempfile::tempdir().unwrap();
    let (_, log) = red3_quit_in_child(
        "shutdown::tests::red3_r4_quit_right_after_stop_logs_usage_even_when_the_dispatcher_lags",
        "stalled-dispatcher",
        temp.path(),
    );
    assert_eq!(
        ends(&log),
        1,
        "Quit exited before the dispatcher took the answer of an already sent Stop: {log}"
    );
}

#[test]
fn red3_r5_quit_budget_covers_the_whole_engine_teardown_after_slow_steps() {
    as_red3_child();
    let temp = tempfile::tempdir().unwrap();
    let (_, log) = red3_quit_in_child(
        "shutdown::tests::red3_r5_quit_budget_covers_the_whole_engine_teardown_after_slow_steps",
        "budget",
        temp.path(),
    );
    assert!(
        log.contains("shutdown abandoned direction A") && ends(&log) == 1,
        "the window size and write waits ate the budget of the 2 s engine teardown: {log}"
    );
}

#[test]
fn red3_r17_quit_stores_the_page_the_window_shows() {
    as_red3_child();
    let temp = tempfile::tempdir().unwrap();
    red3_quit_in_child(
        "shutdown::tests::red3_r17_quit_stores_the_page_the_window_shows",
        "stale-page",
        temp.path(),
    );
    let stored = crate::ui_state::load(&temp.path().join("ui-state.toml"));
    assert_eq!(
        stored.page,
        Some(crate::presenter::Page::About),
        "Quit stored a page other than the one on screen"
    );
}
