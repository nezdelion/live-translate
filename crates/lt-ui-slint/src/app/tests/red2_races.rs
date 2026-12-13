//! Overlapping app actions and changes made while a Slint form is on screen.

use std::cell::RefCell;
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex, mpsc as thread_channel};
use std::time::Duration;

use i_slint_backend_testing::{AccessibleRole, ElementQuery};
use lt_engine::api::Settings;
use lt_engine::ports::EndpointKind;
use rustix::fs::{CWD, Mode, OFlags, mkfifoat, open};
use slint::{ComponentHandle, Model};
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

use super::{
    App, CONFIG, Core, Env, MenuItem, NoTray, Output, Page, Silent, Source, Tray, TrayState, VALUE,
    app, until, writes_finished,
};
use crate::presenter::reducer::{Effect, SaveOutcome};
use crate::slint_view::{self, AppWindow, Bridge};
use crate::testing::speak;

fn headless(check: impl AsyncFnOnce(&Path)) {
    const CHILD: &str = "LT_UI_RED2_WINDOW";
    if let Some(root) = std::env::var_os(CHILD) {
        i_slint_backend_testing::init_integration_test_with_mock_time();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(3)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(check(Path::new(&root)));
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
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("XDG_RUNTIME_DIR", root.join("run"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path={}/no-bus", root.display()),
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

fn render_pending() {
    slint::quit_event_loop().unwrap();
    slint::run_event_loop_until_quit().unwrap();
}

async fn window(root: &Path, page: Page) -> (Env, Arc<App>, AppWindow) {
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
    app.show(Some(page), None);
    until(|| {
        render_pending();
        w.window().is_visible() && app.state().settings.is_some()
    })
    .await;
    render_pending();
    (env, app, w)
}

async fn editor(root: &Path, config: &str) -> (Env, Arc<App>) {
    let env = Env::at(root, config);
    let app = app(
        Core::start(env.engine(), |_| {}),
        root,
        None,
        Box::new(Silent),
    );
    app.load_profiles().await;
    app.load_catalog().await;
    (env, app)
}

async fn replace_config(env: &Env, edit: impl FnOnce(String) -> String) {
    let other = env.engine();
    let mut draft = other.export_draft().await.unwrap();
    draft.text = edit(draft.text);
    other.apply_draft(draft).await.unwrap();
}

#[test]
fn red2_h1_add_binds_the_secret_to_the_provider_shown_at_click_time() {
    headless(async |root| {
        let (env, app, w) = window(root, Page::Keys).await;
        let bridge = w.global::<Bridge>();
        let shown = bridge.get_key_providers();
        assert_eq!(shown.row_data(0).as_deref(), Some("gemini"));

        replace_config(&env, |text| format!("[providers.alpha-proxy]\nkind = \"fake\"\nendpoint = \"wss://proxy.example/ws\"\n{text}"))
            .await;
        app.load_catalog().await;
        assert_eq!(app.state().providers.ready().unwrap()[0].id, "alpha-proxy");
        // The new catalog is in Rust. Slint's render is queued behind this click.
        assert_eq!(bridge.get_key_providers().row_data(0), shown.row_data(0));
        bridge.set_key_value(VALUE.into());
        bridge.invoke_key_add("typed".into(), 0, 0, "".into(), false);
        writes_finished(&app).await;

        let key = app
            .engine()
            .keys()
            .await
            .unwrap()
            .into_iter()
            .find(|key| key.name == "typed");
        match key {
            Some(key) => assert_eq!(
                key.provider, "gemini",
                "Add used the unseen provider (approved={})",
                key.approved
            ),
            None => assert!(
                !app.state().keys_message.is_empty(),
                "Add should report why a new selection is needed"
            ),
        }
    });
}

#[tokio::test]
async fn red2_h2_refreshing_profiles_does_not_certify_an_old_provider_row() {
    let temp = tempfile::tempdir().unwrap();
    let (env, app) = editor(temp.path(), CONFIG).await;
    replace_config(&env, |text| {
        text.replace(
            "[providers.gemini]",
            "[providers.gemini]\nmodel = \"external\"",
        )
    })
    .await;
    app.load_profiles().await;
    app.provider_select(0);
    app.provider_text("price_out", "0.05");
    app.provider_save();
    writes_finished(&app).await;

    let stored = app.engine().providers().await.unwrap().remove(0).provider;
    assert_eq!(
        stored.model.as_deref(),
        Some("external"),
        "a price edit from the old catalog overwrote the external model"
    );
}

async fn late_provider_write(delete: bool) {
    let temp = tempfile::tempdir().unwrap();
    let config =
        format!("{CONFIG}\n[providers.one]\nkind = \"fake\"\n[providers.two]\nkind = \"fake\"\n");
    let (env, app) = editor(temp.path(), &config).await;
    app.provider_select(1);
    let (entered, release_write) = env.host.gate_state_lock();
    if delete {
        app.provider_delete();
    } else {
        app.provider_text("model", "one-saved");
        app.provider_save();
    }
    entered.await.unwrap();
    app.provider_select(2);
    app.provider_text("price_out", "0.05");

    // Hold the completion callback while A commits and another process changes B.
    let (locked, wait_locked) = oneshot::channel();
    let (release_callback, wait_callback) = thread_channel::channel();
    let locked_app = app.clone();
    let holder = std::thread::spawn(move || {
        let _guard = locked_app.state();
        let _ = locked.send(());
        let _ = wait_callback.recv();
    });
    wait_locked.await.unwrap();
    release_write.send(()).unwrap();
    until(|| {
        let text = fs::read_to_string(&env.paths.config).unwrap();
        if delete {
            !text.contains("[providers.one]")
        } else {
            text.contains("one-saved")
        }
    })
    .await;
    replace_config(&env, |text| {
        text.replace("[providers.two]", "[providers.two]\nmodel = \"external\"")
    })
    .await;
    release_callback.send(()).unwrap();
    holder.join().unwrap();
    writes_finished(&app).await;
    until(|| {
        app.state().providers.ready().is_some_and(|providers| {
            providers
                .iter()
                .any(|p| p.id == "two" && p.provider.model.as_deref() == Some("external"))
        })
    })
    .await;

    app.provider_save();
    writes_finished(&app).await;
    let stored = app
        .engine()
        .providers()
        .await
        .unwrap()
        .into_iter()
        .find(|p| p.id == "two")
        .unwrap()
        .provider;
    assert_eq!(
        stored.model.as_deref(),
        Some("external"),
        "completion of a write for provider one allowed the open draft for provider two to overwrite its external model"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn red2_h2_late_provider_save_does_not_rebase_another_open_form() {
    late_provider_write(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn red2_h2_late_provider_delete_does_not_rebase_another_open_form() {
    late_provider_write(true).await;
}

async fn publish_until(
    app: &Arc<App>,
    outputs: &mut mpsc::UnboundedReceiver<Output>,
    done: impl Fn(&Output) -> bool,
) {
    timeout(Duration::from_secs(10), async {
        loop {
            let output = outputs.recv().await.unwrap();
            let done = done(&output);
            app.on_output(output);
            if done {
                break;
            }
        }
    })
    .await
    .expect("presenter emitted the expected setup output");
}

#[test]
fn red2_h4_run_header_shows_preparation_as_soon_as_start_is_issued() {
    headless(async |root| {
        let env = Env::at(root, CONFIG);
        let (mut app, _, mut outputs) = super::run::recording_app(root, &env);
        let w = AppWindow::new().unwrap();
        Arc::get_mut(&mut app).unwrap().window = w.as_weak();
        slint_view::wire(&w, &app);
        app.load_profiles().await;
        slint_view::show(&app, Page::Run, None);

        let (entered, release) = env.host.gate_state_lock();
        app.start(0);
        entered.await.unwrap();
        publish_until(
            &app,
            &mut outputs,
            |output| matches!(output, Output::View(v) if v.stoppable()),
        )
        .await;
        render_pending();
        let bridge = w.global::<Bridge>();
        let header = bridge.get_run_head();
        assert!(bridge.get_running(), "Stop is already available");
        app.core.control.stop_and_wait().await;
        release.send(()).unwrap();
        assert_ne!(
            header, "Stopped",
            "Run says Stopped while the requested profile is preparing"
        );
    });
}

#[test]
fn red2_h4_stop_remains_available_during_teardown_before_the_next_profile_starts() {
    headless(async |root| {
        let env = Env::at(root, CONFIG);
        env.devices.foreign("mic", EndpointKind::Source);
        let (mut app, menu, mut outputs) = super::run::recording_app(root, &env);
        let w = AppWindow::new().unwrap();
        Arc::get_mut(&mut app).unwrap().window = w.as_weak();
        slint_view::wire(&w, &app);
        app.load_profiles().await;
        slint_view::show(&app, Page::Run, None);

        let (at_release, teardown) = oneshot::channel();
        let (release, hold) = thread_channel::channel();
        env.host.on_lease_release(move || {
            let _ = at_release.send(());
            let _ = hold.recv();
        });
        app.start(0);
        speak(&env).await;
        publish_until(
            &app,
            &mut outputs,
            |output| matches!(output, Output::View(v) if v.running() == Some("video")),
        )
        .await;
        render_pending();
        let old_run = app.state().run.run.as_ref().unwrap().run_id;
        let bridge = w.global::<Bridge>();
        assert!(bridge.get_running());

        app.start(1);
        teardown.await.unwrap();
        publish_until(&app, &mut outputs, |output| {
            matches!(output, Output::View(v) if v.last_end.as_ref().is_some_and(|e| e.end.run_id == old_run))
        }).await;
        render_pending();
        let buttons = (
            bridge.get_running(),
            menu.borrow().contains(&MenuItem::Stop { enabled: true }),
        );
        app.core.control.stop_and_wait().await;
        release.send(()).unwrap();
        assert_eq!(
            buttons,
            (true, true),
            "Stop must stay enabled in Run and the tray while call waits for video to release the lease"
        );
    });
}

#[tokio::test]
async fn red2_m3_a_delayed_restart_result_cannot_update_the_next_pending_save() {
    let temp = tempfile::tempdir().unwrap();
    let env = Env::new();
    let (app, _, mut outputs) = super::run::recording_app(temp.path(), &env);
    app.load_profiles().await;
    app.start(0);
    publish_until(
        &app,
        &mut outputs,
        |output| matches!(output, Output::View(v) if v.running() == Some("video")),
    )
    .await;

    app.profile_select(0);
    app.profile_text(Some(0), "speed", "1.25");
    app.profile_save(false);
    writes_finished(&app).await;
    let late = timeout(Duration::from_secs(10), async {
        loop {
            let output = outputs.recv().await.unwrap();
            if output == Output::Effect(Effect::Saved(SaveOutcome::Restarted)) {
                break output;
            }
        }
    })
    .await
    .expect("video restarted after its save");

    app.profile_select(1);
    app.profile_text(Some(0), "speed", "1.5");
    let (entered, release) = env.host.gate_state_lock();
    app.profile_save(false);
    entered.await.unwrap();
    app.on_output(late);
    let message = app.state().profile.message.clone();
    release.send(()).unwrap();
    assert!(
        message.is_empty(),
        "the still-pending save of call displayed the result of saving video: {message}"
    );
}

async fn fifo_writer(path: &Path) -> File {
    let writer = RefCell::new(None);
    until(|| {
        match open(path, OFlags::WRONLY | OFlags::NONBLOCK, Mode::empty()) {
            Ok(fd) => *writer.borrow_mut() = Some(File::from(fd)),
            Err(rustix::io::Errno::NXIO) => {}
            Err(error) => panic!("opening delayed read's writer: {error}"),
        }
        writer.borrow().is_some()
    })
    .await;
    writer.into_inner().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn red2_m3_a_delayed_reload_keeps_text_typed_into_the_next_profile() {
    type MenuGate = (oneshot::Sender<()>, thread_channel::Receiver<()>);
    struct DelayedMenu(Mutex<Option<MenuGate>>);

    impl Tray for DelayedMenu {
        fn set_state(&self, _: &TrayState) {}

        fn set_menu(&self, _: Vec<MenuItem>) {
            if let Some((loaded, release)) = self.0.lock().unwrap().take() {
                let _ = loaded.send(());
                let _ = release.recv();
            }
        }
    }

    let temp = tempfile::tempdir().unwrap();
    let (_env, app) = editor(temp.path(), CONFIG).await;
    app.profile_select(0);
    let (loaded, wait) = oneshot::channel();
    let (release, hold) = thread_channel::channel();
    *app.tray.lock().unwrap() = Some(Box::new(DelayedMenu(Mutex::new(Some((loaded, hold))))));
    app.profile_reload();
    wait.await.unwrap();

    app.profile_select(1);
    app.profile_text(None, "name", "my call draft");
    release.send(()).unwrap();
    // No window owns the app in this fixture. Wait for Reload and any voice
    // lookups it launched to release their references before checking the form.
    until(|| Arc::strong_count(&app) == 1).await;
    let name = app
        .state()
        .profile
        .form
        .as_ref()
        .map(|form| form.name.clone());
    assert_eq!(
        name.as_deref(),
        Some("my call draft"),
        "the Reload requested for video discarded the edits to call"
    );
}

#[tokio::test]
async fn red2_m8_a_stale_endpoint_save_cannot_stop_the_running_profile() {
    refused_endpoint_save(true).await;
}

#[tokio::test]
async fn red2_m8_an_invalid_endpoint_save_cannot_stop_the_running_profile() {
    refused_endpoint_save(false).await;
}

#[allow(clippy::similar_names)]
async fn refused_endpoint_save(stale: bool) {
    let temp = tempfile::tempdir().unwrap();
    let (env, app) = editor(temp.path(), CONFIG).await;
    app.core.control.start(
        lt_engine::api::StartRequest::Profile("video".into()),
        Source::Window,
    );
    speak(&env).await;
    // Starting a run also writes last_profile. Load the editor's base revision
    // after that write, so only the change below can make it stale.
    until(|| {
        fs::read_to_string(&env.paths.config)
            .unwrap()
            .contains("last_profile = \"video\"")
    })
    .await;
    app.load_profiles().await;
    app.provider_select(0);
    if stale {
        env.engine()
            .set_settings(Settings { auto_start: true })
            .await
            .unwrap();
        app.provider_text("endpoint", "wss://proxy.example/ws");
    } else {
        app.provider_text("endpoint", "ws://insecure.example/ws");
    }
    app.provider_save();
    writes_finished(&app).await;

    if stale {
        assert!(
            app.state().provider.stale,
            "a stale revision should be reported"
        );
    } else {
        let state = app.state();
        let errors = &state.provider.form.as_ref().unwrap().errors;
        assert!(
            errors.field("endpoint").is_some(),
            "an insecure endpoint should be reported"
        );
    }
    assert_eq!(
        app.engine().providers().await.unwrap()[0].provider.endpoint,
        None
    );
    let running = app.engine().status().await.run.and_then(|run| run.profile);
    assert_eq!(
        running.as_deref(),
        Some("video"),
        "rejecting the endpoint save stopped the current translation"
    );
}

#[test]
fn red2_m16_selecting_another_profile_replaces_the_text_in_the_name_editor() {
    headless(async |root| {
        let (_env, _app, w) = window(root, Page::Profiles).await;
        let bridge = w.global::<Bridge>();
        bridge.invoke_profile_select(0);
        render_pending();
        let name = ElementQuery::from_root(&w)
            .match_descendants()
            .match_accessible_role(AccessibleRole::TextInput)
            .match_predicate(|item| item.accessible_value().as_deref() == Some("video"))
            .find_first()
            .expect("the rendered profile name editor");
        name.set_accessible_value("video draft");
        assert_eq!(name.accessible_value().as_deref(), Some("video draft"));

        bridge.invoke_profile_select(1);
        render_pending();
        assert_eq!(bridge.get_form_name(), "call");
        let visible_names: Vec<_> = ElementQuery::from_root(&w)
            .match_descendants()
            .match_accessible_role(AccessibleRole::TextInput)
            .find_all()
            .into_iter()
            .filter_map(|item| item.accessible_value())
            .collect();
        assert!(
            visible_names.iter().any(|name| name == "call")
                && !visible_names.iter().any(|name| name == "video draft"),
            "after selecting call, the visible fields still include the old draft: {visible_names:?}"
        );
    });
}

#[test]
fn red2_m16_selecting_another_provider_replaces_the_text_in_its_editor() {
    headless(async |root| {
        let (env, app, w) = window(root, Page::Providers).await;
        replace_config(&env, |text| {
            format!("{text}\n[providers.proxy]\nkind = \"fake\"\n")
        })
        .await;
        app.load_catalog().await;
        render_pending();
        let bridge = w.global::<Bridge>();
        bridge.invoke_provider_select(0);
        render_pending();
        let id_field = || {
            ElementQuery::from_root(&w)
                .match_descendants()
                .match_accessible_role(AccessibleRole::TextInput)
                .match_predicate(|item| item.accessible_placeholder_text().as_deref() == Some("id"))
                .find_first()
                .expect("the rendered provider id field")
        };
        assert_eq!(id_field().accessible_value().as_deref(), Some("gemini"));
        id_field().set_accessible_value("gemini-draft");
        assert_eq!(
            id_field().accessible_value().as_deref(),
            Some("gemini-draft")
        );

        bridge.invoke_provider_select(1);
        render_pending();
        assert_eq!(bridge.get_provider_id(), "proxy");
        assert_eq!(
            id_field().accessible_value().as_deref(),
            Some("proxy"),
            "the provider editor kept the typed id from the previous provider"
        );
    });
}

#[test]
fn red2_m18_a_rejected_autostart_write_rolls_back_the_checkbox() {
    headless(async |root| {
        let (_env, app, w) = window(root, Page::General).await;
        // The desktop entry can't be created: its parent is a regular file.
        fs::create_dir_all(&app.config_home).unwrap();
        fs::write(app.config_home.join("autostart"), "").unwrap();
        let checkbox = ElementQuery::from_root(&w)
            .match_descendants()
            .match_accessible_label("Launch at login")
            .find_first()
            .expect("the Launch at login checkbox");
        assert_eq!(checkbox.accessible_checked(), Some(false));
        checkbox.invoke_accessible_default_action();
        until(|| !app.state().general_error.is_empty()).await;
        render_pending();

        assert!(!w.global::<Bridge>().get_launch_at_login());
        assert_eq!(
            checkbox.accessible_checked(),
            Some(false),
            "Launch at login stayed checked after creating the entry failed"
        );
    });
}

#[tokio::test]
async fn red2_m18_a_delayed_general_read_cannot_undo_a_completed_toggle_off() {
    let temp = tempfile::tempdir().unwrap();
    let (_env, app) = editor(temp.path(), CONFIG).await;
    crate::desktop::set_autostart(&app.config_home, Path::new("live-translate"), true).unwrap();
    app.load_general().await;
    assert!(app.state().launch_at_login);

    let entry = app.config_home.join("autostart/live-translate.desktop");
    fs::remove_file(&entry).unwrap();
    mkfifoat(CWD, &entry, Mode::RUSR | Mode::WUSR).unwrap();
    let read = tokio::spawn({
        let app = app.clone();
        async move { app.load_general().await }
    });
    let mut writer = fifo_writer(&entry).await;
    app.set_launch_at_login(false);
    until(|| !app.state().launch_at_login).await;
    assert!(
        !entry.exists(),
        "the disable has removed the autostart entry"
    );

    writer
        .write_all(b"[Desktop Entry]\nX-GNOME-Autostart-enabled=true\n")
        .unwrap();
    drop(writer);
    read.await.unwrap();
    assert!(
        !app.state().launch_at_login,
        "an older General read showed Launch at login as enabled after disabling it"
    );
}
