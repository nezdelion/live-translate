//! Red tests for review round 5 findings.

use std::fs;
use std::task::Poll;
use std::time::Duration;

use futures_util::poll;
use lt_engine::Subscription;
use lt_engine::api::{ApiError, Delivery, Event, EventKind, Outcome, StartRequest};
use lt_engine::config::Profile;
use lt_testkit::{fatal, lock};
use tokio::sync::oneshot;
use tokio::time::{advance, pause, timeout};

use crate::presenter::SaveError;
use crate::presenter::profile_form::{ProfileForm, ProfilePage};
use crate::presenter::provider_draft::last_profile;
use crate::presenter::reducer::SAVE_WAIT;
use crate::presenter::run_control::Source;
use crate::testing::{Env, Ui, speak, until};

async fn received<T>(rx: oneshot::Receiver<T>, what: &str) -> T {
    timeout(Duration::from_secs(10), rx)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
        .unwrap_or_else(|_| panic!("sender dropped before {what}"))
}

async fn start_video(env: &Env, ui: &Ui) -> Profile {
    ui.core
        .control
        .start(StartRequest::Profile("video".into()), Source::Window);
    speak(env).await;
    ui.until_view(|view| view.running() == Some("video")).await;
    // The initial Start also writes the config. Let that write finish before gating a Save.
    until(|| {
        let config = fs::read_to_string(&env.paths.config).unwrap();
        last_profile(&config).as_deref() == Some("video")
    })
    .await;
    ui.core.engine.profiles().await.unwrap().remove(0)
}

fn save(ui: &Ui, loaded: Profile, edited: Profile) -> oneshot::Receiver<Result<(), SaveError>> {
    let (done, saved) = oneshot::channel();
    ui.core
        .save_profile(Some(loaded), edited, false, move |result| {
            let _ = done.send(result);
        });
    saved
}

async fn next_start(events: &mut Subscription) -> Option<Event> {
    timeout(Duration::from_secs(3), async {
        loop {
            match events.recv().await {
                Some(Delivery::Event(event))
                    if matches!(event.kind, EventKind::RunStarted { .. }) =>
                {
                    return event;
                }
                Some(Delivery::Event(_)) => {}
                other => panic!("lost engine events while watching for a Start: {other:?}"),
            }
        }
    })
    .await
    .ok()
}

#[tokio::test]
async fn red5_stop_during_first_rename_prevents_restart_on_second_save() {
    let env = Env::new();
    let ui = Ui::new(env.engine());
    let loaded = start_video(&env, &ui).await;
    let (renaming, release_rename) = env.host.gate_state_lock();
    let mut movies = loaded.clone();
    movies.name = "movies".into();
    movies.directions[0].speed = 1.25;
    let first_save = save(&ui, loaded, movies.clone());
    received(renaming, "first Save at the rename lock").await;

    // The tray's Stop has reached the engine before the rename can commit.
    assert!(ui.core.control.stop_and_wait().await);
    ui.until_view(|view| !view.stoppable()).await;
    let mut events = ui.core.engine.subscribe();
    release_rename.send(()).unwrap();
    received(first_save, "first Save").await.unwrap();
    assert!(ui.core.engine.status().await.run.is_none());

    let mut cinema = movies.clone();
    cinema.name = "cinema".into();
    received(save(&ui, movies, cinema.clone()), "second Save")
        .await
        .unwrap();
    assert!(ui.core.engine.profiles().await.unwrap().contains(&cinema));
    assert_eq!(
        next_start(&mut events).await,
        None,
        "a second rename started capture after the user's Stop"
    );
}

#[tokio::test]
async fn red5_quit_blocks_a_replacement_restart_already_in_the_dispatch_queue() {
    let env = Env::new();
    let ui = Ui::new(env.engine());
    let loaded = start_video(&env, &ui).await;
    let control = &ui.core.control;
    let generation = control.generation().await.unwrap();

    let (opening_first_restart, release_first_restart) = env.audio.gate_open();
    let mut faster = loaded.clone();
    faster.directions[0].speed = 1.25;
    received(save(&ui, loaded, faster), "first Save")
        .await
        .unwrap();
    received(opening_first_restart, "first restart opening capture").await;

    // Drive the same dispatcher boundary as the rename-only second Save.
    let generation = control.cancel_restart(generation).await.unwrap();
    let _ = release_first_restart.send(());
    ui.core
        .engine
        .rename_profile("video", "movies")
        .await
        .unwrap();
    let (opening_replacement, release_replacement) = env.audio.gate_open();
    let mut replacement = std::pin::pin!(control.restart_if(generation, "movies".into()));

    // On the current-thread runtime this poll enqueues RestartIf and waits for its ack.
    // Quit closes run control before the dispatcher can poll again.
    assert_eq!(poll!(&mut replacement), Poll::Pending);
    control.close();
    control.close_and_drain().await;
    let _ = timeout(Duration::from_secs(10), replacement).await.unwrap();

    let opened = timeout(Duration::from_secs(3), opening_replacement).await;
    let _ = release_replacement.send(());
    assert!(
        opened.is_err(),
        "the replacement opened audio after Quit: {opened:?}"
    );
}

#[tokio::test]
async fn red5_refused_second_save_does_not_leave_stop_enabled_without_a_restart() {
    let env = Env::new();
    let ui = Ui::new(env.engine());
    let loaded = start_video(&env, &ui).await;
    let run_id = ui.view().run.unwrap().run_id;

    let (updating, release_update) = env.host.gate_state_lock();
    let mut faster = loaded.clone();
    faster.directions[0].speed = 1.25;
    let first_save = save(&ui, loaded, faster.clone());
    received(updating, "first Save at the update lock").await;

    // The provider fails while the old run is still active and the Save cannot commit.
    lock(&env.kind.sessions)[0].fail(fatal());
    ui.until_view(|view| {
        view.last_end.as_ref().is_some_and(|end| {
            end.end.run_id == run_id && matches!(end.end.outcome, Outcome::Fatal(_))
        })
    })
    .await;
    release_update.send(()).unwrap();
    received(first_save, "first Save after fatal outcome")
        .await
        .unwrap();

    let mut page = ProfilePage::default();
    page.open(Some(ProfileForm::edit(faster)));
    page.form
        .as_mut()
        .unwrap()
        .set_text(Some(0), "speed", "4.0");
    let (loaded, invalid) = page.begin_save().expect("4.0 parses in the form");
    let refused = received(save(&ui, loaded.unwrap(), invalid), "second Save refusal").await;
    assert!(
        matches!(&refused, Err(SaveError::Api(ApiError::Invalid(errors)))
            if errors.iter().any(|error| error.path == "profiles.video.A.speed")),
        "expected the engine to refuse the speed: {refused:?}"
    );

    pause();
    advance(SAVE_WAIT + Duration::from_secs(1)).await;
    // Settings opens after the refusal and deadline, publishing the current Run view.
    ui.core.settings_opened();
    let view = ui.until_view(|view| view.error_acked).await;
    let status = ui.core.engine.status().await;
    assert!(status.run.is_none());
    assert_eq!(status.last_outcome.unwrap().run_id, run_id);
    assert!(
        !view.stoppable(),
        "the Run page still offers Stop after a fatal outcome and an expired Save: {view:?}"
    );
}
