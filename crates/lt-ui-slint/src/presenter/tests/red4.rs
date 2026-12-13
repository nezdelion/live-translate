//! Red tests for review round 4 findings.

use std::fs;
use std::sync::mpsc as thread_channel;
use std::time::Duration;

use lt_engine::Subscription;
use lt_engine::api::{ApiError, Delivery, Event, EventKind, StartRequest};
use lt_engine::config::Profile;
use lt_engine::ports::EndpointKind;
use tokio::sync::oneshot;
use tokio::time::timeout;

use crate::presenter::SaveError;
use crate::presenter::profile_form::{ProfileForm, ProfilePage};
use crate::presenter::provider_draft::last_profile;
use crate::presenter::run_control::Source;
use crate::testing::{Env, Ui, speak, until};

async fn received<T>(rx: oneshot::Receiver<T>, what: &str) -> T {
    timeout(Duration::from_secs(10), rx)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
        .unwrap_or_else(|_| panic!("sender dropped before {what}"))
}

async fn save_for_held_restart(env: &Env, ui: &Ui) -> (Profile, thread_channel::Sender<()>) {
    let (closing, teardown) = oneshot::channel();
    let (release, hold) = thread_channel::channel();
    env.host.on_lease_release(move || {
        let _ = closing.send(());
        let _ = hold.recv();
    });
    ui.core
        .control
        .start(StartRequest::Profile("video".into()), Source::Window);
    speak(env).await;
    let running = ui.until_view(|view| view.running() == Some("video")).await;
    let id = running.run.unwrap().run_id;
    // Let the initial start's background write finish before arming the next state-lock gate.
    until(|| {
        let config = fs::read_to_string(&env.paths.config).unwrap();
        last_profile(&config).as_deref() == Some("video")
    })
    .await;

    let loaded = ui.core.engine.profiles().await.unwrap().remove(0);
    let mut faster = loaded.clone();
    faster.directions[0].speed = 1.25;
    let (done, saved) = oneshot::channel();
    ui.core
        .save_profile(Some(loaded), faster.clone(), false, move |result| {
            let _ = done.send(result);
        });
    received(saved, "first Save").await.unwrap();
    received(teardown, "old run teardown at lease release").await;
    let waiting = ui
        .until_view(|view| {
            view.run.is_none()
                && view
                    .last_end
                    .as_ref()
                    .is_some_and(|end| end.end.run_id == id)
        })
        .await;
    assert!(waiting.stoppable(), "the first restart should offer Stop");
    (faster, release)
}

async fn hold_rename(
    env: &Env,
    ui: &Ui,
    loaded: Profile,
) -> (
    thread_channel::Sender<()>,
    oneshot::Receiver<Result<(), SaveError>>,
) {
    let (renaming, release) = env.host.gate_state_lock();
    let mut renamed = loaded.clone();
    renamed.name = "movies".into();
    let (done, saved) = oneshot::channel();
    ui.core
        .save_profile(Some(loaded), renamed, false, move |result| {
            let _ = done.send(result);
        });
    // Rename is the only config write in this Save. Its gate is before commit and
    // after the engine has answered the Save's Stop of the first queued restart.
    received(renaming, "second Save at the rename lock").await;
    (release, saved)
}

async fn next_start(events: &mut Subscription) -> Option<Event> {
    // Bound the observation of an unexpected start so the fixed path can finish.
    timeout(Duration::from_secs(3), async {
        loop {
            match events.recv().await {
                Some(Delivery::Event(event))
                    if matches!(event.kind, EventKind::RunStarted { .. }) =>
                {
                    return event;
                }
                Some(Delivery::Event(_)) => {}
                other => panic!("lost engine events while watching for a start: {other:?}"),
            }
        }
    })
    .await
    .ok()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn red4_second_save_rename_does_not_restart_after_user_stop() {
    let env = Env::new();
    let ui = Ui::new(env.engine());
    let (loaded, release_teardown) = save_for_held_restart(&env, &ui).await;
    let (release_rename, saved) = hold_rename(&env, &ui, loaded).await;
    let mut events = ui.core.engine.subscribe();

    assert!(ui.core.control.stop_and_wait().await);
    ui.until_view(|view| !view.stoppable()).await;
    release_rename.send(()).unwrap();
    received(saved, "second Save").await.unwrap();
    release_teardown.send(()).unwrap();

    assert_eq!(
        next_start(&mut events).await,
        None,
        "the second Save started capture after the user's Stop"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn red4_second_save_rename_does_not_replace_user_selected_profile() {
    let env = Env::new();
    env.devices.foreign("mic", EndpointKind::Source);
    let ui = Ui::new(env.engine());
    let (loaded, release_teardown) = save_for_held_restart(&env, &ui).await;
    let (release_rename, saved) = hold_rename(&env, &ui, loaded).await;

    ui.core
        .control
        .start(StartRequest::Profile("call".into()), Source::Tray);
    // Let the user's choice start while Save is still waiting to write the rename.
    release_teardown.send(()).unwrap();
    let call = ui
        .until_view(|view| view.running() == Some("call"))
        .await
        .run
        .unwrap();
    let mut events = ui.core.engine.subscribe();
    release_rename.send(()).unwrap();
    received(saved, "second Save").await.unwrap();

    let later_start = next_start(&mut events).await;
    let run = ui.core.engine.status().await.run;
    assert_eq!(
        run.as_ref().map(|run| (run.profile.as_deref(), run.run_id)),
        Some((Some("call"), call.run_id)),
        "the second Save replaced the user's profile choice; later start: {later_start:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn red4_refused_second_save_keeps_stop_for_first_restart() {
    let env = Env::new();
    let ui = Ui::new(env.engine());
    let (loaded, release_teardown) = save_for_held_restart(&env, &ui).await;

    let mut page = ProfilePage::default();
    page.open(Some(ProfileForm::edit(loaded)));
    page.form
        .as_mut()
        .unwrap()
        .set_text(Some(0), "speed", "4.0");
    let (loaded, invalid) = page.begin_save().expect("4.0 parses in the form");
    let (done, saved) = oneshot::channel();
    ui.core.save_profile(loaded, invalid, false, move |result| {
        let _ = done.send(result);
    });
    let result = received(saved, "second Save rejection").await;
    assert!(
        matches!(&result, Err(SaveError::Api(ApiError::Invalid(errors)))
            if errors.iter().any(|e| e.path == "profiles.video.A.speed")),
        "expected the engine to reject the speed: {result:?}"
    );

    // The acknowledgement is queued after the refusal, so the captured view reflects both.
    ui.core.settings_opened();
    let waiting = ui.until_view(|view| view.error_acked).await;
    assert!(waiting.run.is_none(), "the first restart is still held");
    release_teardown.send(()).unwrap();
    // The first restart really was still queued when that view was published.
    ui.until_view(|view| view.running() == Some("video")).await;
    assert!(
        waiting.stoppable(),
        "the refused second Save hid Stop while the first restart was still queued: {waiting:?}"
    );
}
