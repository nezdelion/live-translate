//! The real Slint callbacks and rendered page models, with no desktop session.

use std::path::Path;
use std::process::{Command, ExitCode};
use std::sync::Arc;

use slint::platform::WindowEvent;
use slint::{ComponentHandle, Model};
use tokio::runtime::Runtime;

use super::{App, CONFIG, Core, Env, NoTray, Page, Silent, VALUE, app, until, writes_finished};
use crate::slint_view::{self, AppWindow, Bridge};

/// Slint permits just one testing event loop per process.
fn headless(test: impl FnOnce(&Path, &Runtime)) {
    const CHILD: &str = "LT_UI_WINDOW_CHILD";
    if let Some(root) = std::env::var_os(CHILD) {
        i_slint_backend_testing::init_integration_test_with_mock_time();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(3)
            .enable_all()
            .build()
            .unwrap();
        test(Path::new(&root), &rt);
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            std::thread::current().name().unwrap(),
            "--exact",
            "--nocapture",
        ])
        .env_clear()
        .env(CHILD, root)
        .env("HOME", root)
        .env("TMPDIR", root)
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path={}/no-bus", root.display()),
        )
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("running 1 test"),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Run through all renders already posted to the Slint thread.
fn render_pending() {
    slint::quit_event_loop().unwrap();
    slint::run_event_loop_until_quit().unwrap();
}

fn with_window(page: Page, check: impl AsyncFnOnce(&Env, &Arc<App>, &AppWindow)) {
    headless(|root, rt| {
        rt.block_on(async {
            let env = Env::at(root, CONFIG);
            let w = AppWindow::new().unwrap();
            let core = Core::start(env.engine(), |_| {});
            let mut app = app(core, root, Some(Box::new(NoTray)), Box::new(Silent));
            Arc::get_mut(&mut app).unwrap().window = w.as_weak();
            slint_view::wire(&w, &app);
            app.show(Some(page), None);
            until(|| app.state().settings.is_some()).await;
            render_pending();
            assert!(w.window().is_visible());
            check(&env, &app, &w).await;
        });
    });
}

#[test]
fn leaving_keys_and_hiding_the_window_each_clear_the_pending_value() {
    with_window(Page::Keys, async |_, _, w| {
        let b = w.global::<Bridge>();
        let switch = |page: Page| {
            let index = i32::try_from(page.index()).unwrap();
            b.set_page(index);
            b.invoke_page_changed(index);
            render_pending();
        };
        b.set_key_value(VALUE.into());
        switch(Page::Providers);
        let cleared_on_leave = b.get_key_value().is_empty();
        switch(Page::Keys);
        let empty_on_return = b.get_key_value().is_empty();

        b.set_key_value(VALUE.into());
        w.window().dispatch_event(WindowEvent::CloseRequested);
        render_pending();
        assert!(!w.window().is_visible());
        let cleared_on_hide = b.get_key_value().is_empty();
        assert!(
            cleared_on_leave && empty_on_return && cleared_on_hide,
            "empty on leaving Keys: {cleared_on_leave}, on return: {empty_on_return}, on hide: {cleared_on_hide}"
        );
    });
}

#[test]
fn approving_a_key_cannot_authorize_a_rest_endpoint_not_yet_shown() {
    with_window(Page::Keys, async |env, app, w| {
        let other = env.engine();
        let mut draft = other.export_draft().await.unwrap();
        draft.text = draft.text.replace(
            "[providers.gemini]",
            "[providers.gemini]\nrest_endpoint = \"https://one.example\"",
        );
        other.apply_draft(draft).await.unwrap();
        app.load_catalog().await;
        render_pending();
        let b = w.global::<Bridge>();
        let row = b.get_keys().row_data(0).unwrap();
        assert!(!row.approved && row.can_approve);

        // The background read has finished but Slint has not painted it yet.
        let mut draft = other.export_draft().await.unwrap();
        draft.text = draft.text.replace("one.example", "two.example");
        other.apply_draft(draft).await.unwrap();
        app.load_catalog().await;
        b.invoke_key_approve(row.name.clone());
        writes_finished(app).await;
        render_pending();

        let key = other
            .keys()
            .await
            .unwrap()
            .into_iter()
            .find(|k| row.name == k.name)
            .unwrap();
        assert!(
            !key.approved,
            "key {} approved for the unseen https://two.example",
            key.name
        );
    });
}

#[test]
fn clicking_the_same_approval_twice_cannot_approve_the_next_key() {
    with_window(Page::Providers, async |_, app, w| {
        let b = w.global::<Bridge>();
        b.invoke_provider_select(0);
        render_pending();
        b.invoke_provider_text("endpoint".into(), "wss://proxy.example/ws".into());
        b.invoke_provider_save();
        until(|| {
            render_pending();
            b.get_approvals().row_count() == 2
        })
        .await;
        let first = b.get_approvals().row_data(0).unwrap();
        let second = b.get_approvals().row_data(1).unwrap();

        // Two clicks on the same visible row, with the first write already completed.
        b.invoke_approve(0);
        writes_finished(app).await;
        assert_eq!(b.get_approvals().row_data(0).unwrap().key, first.key);
        b.invoke_approve(0);
        writes_finished(app).await;

        let keys = app.engine().keys().await.unwrap();
        let approved = |name: &str| keys.iter().find(|k| k.name == name).unwrap().approved;
        assert!(approved(&first.key));
        assert!(
            !approved(&second.key),
            "clicked {}, also approved {}",
            first.key,
            second.key
        );
    });
}

async fn select_call_after_refresh(app: &Arc<App>, w: &AppWindow) {
    let b = w.global::<Bridge>();
    b.invoke_profile_select(0);
    app.load_profiles().await;
    render_pending();
    b.invoke_profile_select(1);
    render_pending();
    assert_eq!(b.get_form_name(), "call");
}

#[test]
fn delete_removes_the_profile_open_in_the_editor_after_a_list_refresh() {
    with_window(Page::Profiles, async |_, app, w| {
        select_call_after_refresh(app, w).await;
        let b = w.global::<Bridge>();
        b.invoke_profile_delete(b.get_profile_selected());
        writes_finished(app).await;
        let left = app.engine().profiles().await.unwrap();
        assert_eq!(
            left.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
            ["video"]
        );
    });
}

#[test]
fn duplicate_copies_the_profile_open_in_the_editor_after_a_list_refresh() {
    with_window(Page::Profiles, async |_, app, w| {
        select_call_after_refresh(app, w).await;
        let b = w.global::<Bridge>();
        b.invoke_profile_duplicate(b.get_profile_selected(), "copy".into());
        writes_finished(app).await;
        let profiles = app.engine().profiles().await.unwrap();
        let copy = profiles.iter().find(|p| p.name == "copy").unwrap();
        assert_eq!(copy.directions[0].source, "mic", "expected a copy of call");
    });
}

#[test]
fn a_broken_activation_socket_cannot_leave_two_instances_running() {
    use crate::instance;

    headless(|root, rt| {
        let dir = root.join("ui");
        let owner = instance::acquire(&dir).unwrap().unwrap();
        std::fs::create_dir(dir.join("ui.sock")).unwrap();
        let env = Env::at(root, CONFIG);
        let engine = {
            let _guard = rt.enter();
            env.engine()
        };

        // If startup proceeds to the event loop, a second launch must still lose.
        slint::invoke_from_event_loop(move || {
            assert!(
                instance::acquire(&dir).unwrap().is_none(),
                "a second launch became owner while the first event loop was running"
            );
            slint::quit_event_loop().unwrap();
        })
        .unwrap();
        let code = crate::run(
            rt,
            engine,
            owner,
            &lt_bootstrap::Locations::from_env().unwrap(),
        );
        // Refusing to start without IPC is also safe.
        assert_eq!(code, ExitCode::FAILURE);
    });
}

#[test]
fn stop_is_available_in_the_window_and_tray_during_prepare() {
    use super::{MenuItem, TrayEvent};
    use std::time::Duration;

    headless(|root, rt| {
        rt.block_on(async {
            let env = Env::at(root, CONFIG);
            let (mut app, menu, mut outputs) = super::run::recording_app(root, &env);
            let w = AppWindow::new().unwrap();
            Arc::get_mut(&mut app).unwrap().window = w.as_weak();
            slint_view::wire(&w, &app);
            app.load_profiles().await;
            slint_view::show(&app, Page::Run, None);
            render_pending();

            let (entered, release) = env.host.gate_state_lock();
            app.tray_event(TrayEvent::Start("video".into()));
            entered.await.unwrap();
            let b = w.global::<Bridge>();
            let enabled = || {
                // The Run page binds the Stop button's enabled property to Bridge.running.
                (
                    b.get_running(),
                    menu.borrow().contains(&MenuItem::Stop { enabled: true }),
                )
            };
            let _ = tokio::time::timeout(Duration::from_secs(1), async {
                while enabled() != (true, true) {
                    let Some(output) = outputs.recv().await else {
                        break;
                    };
                    app.on_output(output);
                    render_pending();
                }
            })
            .await;
            render_pending();
            let buttons = enabled();
            tokio::time::timeout(Duration::from_secs(5), app.core.control.stop_and_wait())
                .await
                .expect("Stop does not wait for prepare");
            release.send(()).unwrap();
            assert_eq!(buttons, (true, true), "Stop enabled (Run, tray)");
        });
    });
}
