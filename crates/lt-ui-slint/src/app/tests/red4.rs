//! Red tests for review round 4 findings.

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use lt_engine::api::StartRequest;
use slint::ComponentHandle;
use tokio::sync::oneshot;

use super::{CONFIG, Core, Env, NoTray, Page, Silent, app, until};
use crate::presenter::events::Output;
use crate::presenter::run_control::Source;
use crate::slint_view::AppWindow;
use crate::ui_state::{self, UiState};

#[test]
fn red4_quit_before_first_show_preserves_saved_page() {
    const CHILD: &str = "LT_UI_RED4_HIDDEN_QUIT";
    if let Some(root) = std::env::var_os(CHILD) {
        let root = Path::new(&root);
        i_slint_backend_testing::init_integration_test_with_mock_time();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let _guard = rt.enter();
        let env = Env::at(root, CONFIG);
        let window = AppWindow::new().unwrap();
        let mut app = app(
            Core::start(env.engine(), |_| {}),
            root,
            Some(Box::new(NoTray)),
            Box::new(Silent),
        );
        Arc::get_mut(&mut app).unwrap().window = window.as_weak();
        let saved = ui_state::load(&root.join("ui-state.toml"));
        app.state().ui = saved;
        *app.last_ui.lock().unwrap() = saved;
        assert!(!window.window().is_visible());
        app.quit();
        slint::run_event_loop_until_quit().unwrap();
        panic!("Quit should exit the child process");
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let expected = UiState {
        width: 900,
        height: 640,
        page: Some(Page::Keys),
    };
    ui_state::save(&root.join("ui-state.toml"), &expected).unwrap();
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
    assert!(
        output.status.success(),
        "child: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        ui_state::load(&root.join("ui-state.toml")),
        expected,
        "Quit before the window was shown must retain the previously saved page"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn red4_stop_during_starting_releases_snapshot_run_name() {
    let env = Env::new();
    let (send, mut outputs) = tokio::sync::mpsc::unbounded_channel();
    let core = Core::start(env.engine(), move |output| {
        let _ = send.send(output);
    });
    let (entered, release) = env.audio.gate_open();
    core.control
        .start(StartRequest::Profile("video".into()), Source::Window);
    entered.await.unwrap();
    let run = core.engine.status().await.run.expect("preparing run");
    let (done, written) = oneshot::channel();
    core.write(async { Ok::<_, ()>(()) }, move |_| {
        let _ = done.send(());
    });
    written.await.unwrap();
    until(|| core.run_name_or(run.run_id, None).as_deref() == Some("video")).await;
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !matches!(
            outputs.recv().await,
            Some(Output::Running { can_stop: true, .. })
        ) {}
    })
    .await
    .unwrap();
    core.control.stop_and_wait().await;
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !matches!(
            outputs.recv().await,
            Some(Output::Running {
                can_stop: false,
                ..
            })
        ) {}
    })
    .await
    .unwrap();
    assert!(core.engine.status().await.run.is_none());
    drop(release);
    assert_eq!(
        core.run_name_or(run.run_id, None),
        None,
        "a cancelled preparation must not retain its snapshot's profile name"
    );
}

#[test]
fn red5_partial_rename_save_offers_a_way_to_reopen_the_renamed_profile() {
    const CHILD: &str = "LT_UI_RED5_PARTIAL_RENAME";
    if let Some(root) = std::env::var_os(CHILD) {
        i_slint_backend_testing::init_integration_test_with_mock_time();
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap()
            .block_on(partial_rename_in_window(Path::new(&root)));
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
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[allow(clippy::too_many_lines)]
async fn partial_rename_in_window(root: &Path) {
    use std::fs;
    use std::time::Duration;

    use i_slint_backend_testing::{AccessibleRole, ElementQuery};
    use slint::Model;
    use tokio::time::timeout;

    use crate::presenter::Load;
    use crate::presenter::provider_draft::last_profile;
    use crate::slint_view::{self, Bridge};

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
    app.load_profiles().await;
    slint_view::show(&app, Page::Profiles, None);
    let render = || {
        slint::quit_event_loop().unwrap();
        slint::run_event_loop_until_quit().unwrap();
    };
    render();
    let bridge = window.global::<Bridge>();
    bridge.invoke_profile_select(0);
    render();
    assert_eq!(bridge.get_form_name(), "video");

    app.engine()
        .start(StartRequest::Profile("video".into()))
        .await
        .unwrap();
    until(|| {
        let config = fs::read_to_string(&env.paths.config).unwrap();
        last_profile(&config).as_deref() == Some("video")
    })
    .await;

    bridge.invoke_profile_text(-1, "name".into(), "movies".into());
    bridge.invoke_profile_text(0, "speed".into(), "4.0".into());
    let (renaming, release_rename) = env.host.gate_state_lock();
    bridge.invoke_profile_save();
    let wait_for_write = |entered: oneshot::Receiver<()>, step| async move {
        timeout(Duration::from_secs(10), entered)
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {step}"))
            .unwrap_or_else(|_| panic!("write gate dropped before {step}"));
    };
    wait_for_write(renaming, "rename").await;
    let (updating, release_update) = env.host.gate_state_lock();
    release_rename.send(()).unwrap();
    wait_for_write(updating, "speed update").await;

    // The rename committed, but the invalid speed has yet to be rejected.
    let committed = fs::read(&env.paths.config).unwrap();
    let stored = app.engine().profiles().await.unwrap();
    assert_eq!(stored[0].name, "movies");
    let (rolling_back, release_rollback) = env.host.gate_state_lock();
    release_update.send(()).unwrap();
    wait_for_write(rolling_back, "rollback").await;

    // Simulate a damaged config during rollback and the fallback read only.
    fs::write(&env.paths.config, "[broken").unwrap();
    release_rollback.send(()).unwrap();
    super::writes_finished(&app).await;
    until(|| matches!(&app.state().profiles, Load::Failed(_))).await;
    fs::write(&env.paths.config, committed).unwrap();
    app.load_profiles().await;
    // Leave room for the bottom of the scrollable editor, including the recovery row.
    window
        .window()
        .set_size(slint::LogicalSize::new(900.0, 1200.0));
    render();

    let button = |label| {
        ElementQuery::from_root(&window)
            .match_descendants()
            .match_accessible_role(AccessibleRole::Button)
            .match_accessible_label(label)
            .match_predicate(|element| element.accessible_enabled() != Some(false))
            .find_first()
    };
    assert!(
        button("Save").is_some(),
        "the Profiles editor's action row is visible"
    );
    assert!(
        bridge
            .get_profile_names()
            .iter()
            .any(|name| name == "movies")
    );
    let message = bridge.get_form_message();
    let guidance = message.to_lowercase();
    let points_to_movies = guidance.contains("movies")
        && ["select", "choose", "open"]
            .iter()
            .any(|action| guidance.contains(action));

    if let Some(reload) = button("Reload") {
        let generation = app.state().profile.generation();
        reload.invoke_accessible_default_action();
        until(|| app.state().profile.generation() != generation).await;
        render();
        assert_eq!(
            bridge.get_form_name(),
            "movies",
            "Reload must reopen the renamed profile"
        );
    } else {
        assert!(
            points_to_movies,
            "no Reload action or instruction to select the renamed profile: {message}"
        );
    }
}

// Produce the real partial-save state: rename commits, update is refused, and both
// rollback and the subsequent read encounter a damaged config.
async fn red6_partial_rename_app() -> (Env, Arc<super::App>, Vec<u8>) {
    use crate::presenter::profile_form::ProfileForm;
    use crate::presenter::provider_draft::last_profile;
    use std::fs;
    use std::time::Duration;
    use tokio::time::timeout;

    let env = Env::new();
    let root = env.paths.config.parent().unwrap();
    let app = app(
        Core::start(env.engine(), |_| {}),
        root,
        Some(Box::new(NoTray)),
        Box::new(Silent),
    );
    let loaded = app.engine().profiles().await.unwrap().remove(0);
    app.state().profile.open(Some(ProfileForm::edit(loaded)));
    app.engine()
        .start(StartRequest::Profile("video".into()))
        .await
        .unwrap();
    until(|| {
        last_profile(&fs::read_to_string(&env.paths.config).unwrap()).as_deref() == Some("video")
    })
    .await;
    app.profile_text(None, "name", "movies");
    app.profile_text(Some(0), "speed", "4.0");
    let (rename, release_rename) = env.host.gate_state_lock();
    app.profile_save(false);
    timeout(Duration::from_secs(10), rename)
        .await
        .unwrap()
        .unwrap();
    let (update, release_update) = env.host.gate_state_lock();
    release_rename.send(()).unwrap();
    timeout(Duration::from_secs(10), update)
        .await
        .unwrap()
        .unwrap();
    let committed = fs::read(&env.paths.config).unwrap();
    assert_eq!(app.engine().profiles().await.unwrap()[0].name, "movies");
    let (rollback, release_rollback) = env.host.gate_state_lock();
    release_update.send(()).unwrap();
    timeout(Duration::from_secs(10), rollback)
        .await
        .unwrap()
        .unwrap();
    fs::write(&env.paths.config, "[broken").unwrap();
    release_rollback.send(()).unwrap();
    super::writes_finished(&app).await;
    until(|| app.state().profile.can_reload()).await;
    assert_eq!(app.state().profile.reload_name().as_deref(), Some("movies"));
    (env, app, committed)
}

#[tokio::test]
async fn red6_reload_read_failure_preserves_form_and_retry_target() {
    use crate::presenter::Load;
    use std::fs;

    let (env, app, committed) = red6_partial_rename_app().await;
    fs::write(&env.paths.config, &committed).unwrap();
    app.load_profiles().await;
    fs::write(&env.paths.config, "[broken").unwrap();
    app.profile_reload();
    until(|| matches!(app.state().profiles, Load::Failed(_))).await;
    {
        let state = app.state();
        let form = state
            .profile
            .form
            .as_ref()
            .expect("failed Reload must keep the editor open");
        assert_eq!(form.name, "movies");
        assert_eq!(form.profile().directions[0].speed, 4.0);
        assert!(state.profile.can_reload());
        assert_eq!(state.profile.reload_name().as_deref(), Some("movies"));
    }
    fs::write(&env.paths.config, committed).unwrap();
    let generation = app.state().profile.generation();
    app.profile_reload();
    until(|| app.state().profile.generation() != generation).await;
    assert_eq!(app.state().profile.form.as_ref().unwrap().name, "movies");
}

#[tokio::test]
async fn red6_invalid_save_before_reload_preserves_renamed_target() {
    use std::fs;

    let (env, app, committed) = red6_partial_rename_app().await;
    app.profile_text(Some(0), "speed", "not-a-number");
    app.profile_save(false);
    // Local validation refused the input; no write or reload has occurred.
    assert!(app.state().profile.form.is_some());
    assert!(
        app.state().profile.can_reload(),
        "a locally refused Save must retain Reload for the renamed profile"
    );
    assert_eq!(app.state().profile.reload_name().as_deref(), Some("movies"));
    fs::write(&env.paths.config, committed).unwrap();
    let generation = app.state().profile.generation();
    app.profile_reload();
    until(|| app.state().profile.generation() != generation).await;
    assert_eq!(app.state().profile.form.as_ref().unwrap().name, "movies");
}

#[tokio::test]
async fn red6_save_before_reload_must_not_lose_renamed_profile_on_conflict() {
    use std::fs;

    let (env, app, committed) = red6_partial_rename_app().await;
    // A first Save is refused locally. A second, parseable Save must still not
    // replace the recovery target with the stale loaded name "video".
    app.profile_text(Some(0), "speed", "not-a-number");
    app.profile_save(false);
    fs::write(&env.paths.config, committed).unwrap();
    app.profile_text(Some(0), "speed", "1.25");
    app.profile_save(false);
    super::writes_finished(&app).await;
    {
        let state = app.state();
        assert!(
            state.profile.can_reload(),
            "the unresolved partial Save must still offer Reload"
        );
        assert_eq!(
            state.profile.reload_name().as_deref(),
            Some("movies"),
            "Save before Reload must not restore the stale profile name"
        );
    }
    let generation = app.state().profile.generation();
    app.profile_reload();
    until(|| app.state().profile.generation() != generation).await;
    assert_eq!(app.state().profile.form.as_ref().unwrap().name, "movies");
}

#[tokio::test]
async fn red7_reload_missing_renamed_profile_preserves_form_and_retry() {
    use crate::presenter::Load;
    use std::fs;

    let (env, app, _) = red6_partial_rename_app().await;
    until(|| matches!(&app.state().profiles, Load::Failed(_))).await;
    let entered = app.state().profile.form.clone().unwrap();
    assert_eq!(entered.name, "movies");
    assert_eq!(entered.profile().directions[0].speed, 4.0);

    // Restore a readable backup from before video was renamed to movies.
    fs::write(&env.paths.config, CONFIG).unwrap();
    app.profile_reload();
    until(|| matches!(&app.state().profiles, Load::Ready(_))).await;

    let state = app.state();
    let profiles = state.profiles.ready().unwrap();
    assert!(profiles.iter().any(|profile| profile.name == "video"));
    assert!(!profiles.iter().any(|profile| profile.name == "movies"));
    assert_eq!(
        state.profile.form.as_ref(),
        Some(&entered),
        "Reload of a missing renamed profile must keep the editor and entered fields"
    );
    assert!(state.profile.can_reload(), "Reload must remain available");
    assert_eq!(state.profile.reload_name().as_deref(), Some("movies"));
    assert!(
        state.profile.message.contains("movies"),
        "the error must name the missing profile: {}",
        state.profile.message
    );
}
