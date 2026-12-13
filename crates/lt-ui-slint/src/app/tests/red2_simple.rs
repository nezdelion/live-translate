//! Red tests for review round 2 findings.

use super::{CONFIG, Core, Env, NoTray, Page, Silent, TrayEvent, VALUE, app, until};
use crate::slint_view::{self, AppWindow, Bridge};
use slint::ComponentHandle;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

fn headless(check: impl AsyncFnOnce(&Arc<super::App>, &AppWindow)) {
    const CHILD: &str = "LT_RED2_TERRA_WINDOW_CHILD";
    if let Some(root) = std::env::var_os(CHILD) {
        i_slint_backend_testing::init_integration_test_with_mock_time();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(3)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let root = Path::new(&root);
            let env = Env::at(root, CONFIG);
            let w = AppWindow::new().unwrap();
            let mut app = app(
                Core::start(env.engine(), |_| {}),
                root,
                Some(Box::new(NoTray)),
                Box::new(Silent),
            );
            Arc::get_mut(&mut app).unwrap().window = w.as_weak();
            slint_view::wire(&w, &app);
            app.show(Some(Page::Keys), None);
            until(|| app.state().settings.is_some()).await;
            render();
            check(&app, &w).await;
        });
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            std::thread::current().name().unwrap(),
            "--exact",
            "--nocapture",
        ])
        .env_clear()
        .env(CHILD, temp.path())
        .env("HOME", temp.path())
        .env("XDG_CONFIG_HOME", temp.path().join("config"))
        .env("XDG_DATA_HOME", temp.path().join("data"))
        .env("XDG_CACHE_HOME", temp.path().join("cache"))
        .env("XDG_STATE_HOME", temp.path().join("state"))
        .env("XDG_RUNTIME_DIR", temp.path())
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path={}/no-bus", temp.path().display()),
        )
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn render() {
    slint::quit_event_loop().unwrap();
    slint::run_event_loop_until_quit().unwrap();
}

#[test]
fn m1_tray_about_clears_key_value_before_returning_to_keys() {
    headless(async |app, w| {
        let b = w.global::<Bridge>();
        b.set_key_value(VALUE.into());
        app.tray_event(TrayEvent::About);
        until(|| app.state().page == Some(Page::About)).await;
        render();
        app.show(Some(Page::Keys), None);
        until(|| app.state().page == Some(Page::Keys)).await;
        render();
        assert!(
            b.get_key_value().is_empty(),
            "key value survived the tray About transition"
        );
    });
}

#[test]
#[allow(clippy::cast_possible_wrap)]
fn m21_reactivating_visible_window_keeps_current_page() {
    headless(async |app, w| {
        let b = w.global::<Bridge>();
        b.set_page(Page::General.index() as i32);
        b.invoke_page_changed(Page::General.index() as i32);
        let (shown, received) = tokio::sync::oneshot::channel();
        let received = std::cell::RefCell::new(received);
        app.show(None, Some(shown));
        until(|| {
            render();
            received.borrow_mut().try_recv().is_ok()
        })
        .await;
        assert_eq!(
            app.state().page,
            Some(Page::General),
            "reactivation must keep the current visible page"
        );
    });
}
