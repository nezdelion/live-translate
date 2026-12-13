//! Red tests for review round 3 findings.

use std::cell::RefCell;
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use rustix::fs::{CWD, Mode, OFlags, mkfifoat, open};
use slint::{ComponentHandle, Model};
use tokio::runtime::Builder;
use tokio::sync::oneshot;

use super::{CONFIG, Core, Env, NoTray, Page, Silent, VALUE, app, until, writes_finished};
use crate::slint_view::{self, AppWindow, Bridge};

const WINDOW_CHILD: &str = "LT_UI_RED3_WINDOW";

#[test]
fn red3_r1_add_does_not_approve_an_endpoint_changed_by_an_earlier_save() {
    const ENDPOINT: &str = "wss://proxy.example/ws";

    if let Some(root) = std::env::var_os(WINDOW_CHILD) {
        let root = Path::new(&root);
        i_slint_backend_testing::init_integration_test_with_mock_time();
        Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let env = Env::at(root, CONFIG);
                let window = AppWindow::new().unwrap();
                let mut app = app(
                    Core::start(env.engine(), |_| {}),
                    root,
                    Some(Box::new(NoTray)),
                    Box::new(Silent),
                );
                Arc::get_mut(&mut app).unwrap().window = window.as_weak();
                slint_view::wire(&window, &app);
                app.load_catalog().await;
                slint_view::show(&app, Page::Keys, None);
                slint::quit_event_loop().unwrap();
                slint::run_event_loop_until_quit().unwrap();

                let bridge = window.global::<Bridge>();
                assert!(window.window().is_visible());
                assert_eq!(
                    bridge.get_key_providers().row_data(0).as_deref(),
                    Some("gemini")
                );
                app.provider_select(0);
                app.provider_text("endpoint", ENDPOINT);

                let (entered, writing) = oneshot::channel();
                let (release, hold) = oneshot::channel();
                app.core.writes.push(async move {
                    entered.send(()).unwrap();
                    hold.await.unwrap();
                });
                writing.await.unwrap();

                app.provider_save();
                bridge.set_key_value(VALUE.into());
                bridge.invoke_key_add("typed".into(), 0, 0, "".into(), false);
                release.send(()).unwrap();
                writes_finished(&app).await;

                assert_eq!(
                    app.engine().providers().await.unwrap()[0]
                        .provider
                        .endpoint
                        .as_deref(),
                    Some(ENDPOINT),
                    "the queued provider Save must have changed the endpoint"
                );
                assert!(
                    !app.engine()
                        .keys()
                        .await
                        .unwrap()
                        .iter()
                        .any(|key| { key.name == "typed" && key.approved }),
                    "Add approved the new endpoint even though Keys showed the old one"
                );
            });
        return;
    }

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let status = Command::new(std::env::current_exe().unwrap())
        .args([
            std::thread::current().name().unwrap(),
            "--exact",
            "--nocapture",
        ])
        .env_clear()
        .env(WINDOW_CHILD, root)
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
        .status()
        .unwrap();
    assert!(status.success(), "Keys scenario failed in the Slint child");
}

#[tokio::test]
async fn red3_r15_general_read_started_after_off_does_not_restore_on() {
    let temp = tempfile::tempdir().unwrap();
    let env = Env::at(temp.path(), CONFIG);
    let core = Core::start(env.engine(), |_| {});
    let worker = Builder::new_current_thread().enable_all().build().unwrap();
    let app = {
        let _entered = worker.enter();
        app(core, temp.path(), None, Box::new(Silent))
    };
    crate::desktop::set_autostart(&app.config_home, Path::new("live-translate"), true).unwrap();
    app.load_general().await;
    assert!(app.state().launch_at_login);

    let path = app.config_home.join("autostart/live-translate.desktop");
    let original = fs::read(&path).unwrap();
    fs::remove_file(&path).unwrap();
    mkfifoat(CWD, &path, Mode::RUSR | Mode::WUSR).unwrap();

    // Queue Off first, but don't drive the write worker until General has
    // opened the existing entry. The FIFO keeps that read open across unlink.
    app.set_launch_at_login(false);
    let read = tokio::spawn({
        let app = app.clone();
        async move { app.load_general().await }
    });
    let writer = RefCell::new(None);
    until(|| {
        match open(&path, OFlags::WRONLY | OFlags::NONBLOCK, Mode::empty()) {
            Ok(fd) => *writer.borrow_mut() = Some(File::from(fd)),
            Err(rustix::io::Errno::NXIO) => {}
            Err(error) => panic!("opening the delayed desktop entry: {error}"),
        }
        writer.borrow().is_some()
    })
    .await;
    let mut writer = writer.into_inner().unwrap();

    let off = tokio::task::spawn_blocking({
        let app = app.clone();
        move || worker.block_on(async { until(|| !app.state().launch_at_login).await })
    });
    off.await.unwrap();
    assert!(!path.exists(), "Off removed the entry and updated General");
    writer.write_all(&original).unwrap();
    drop(writer);
    read.await.unwrap();

    assert!(
        !app.state().launch_at_login,
        "the older General read restored On after the Off click completed"
    );
}
