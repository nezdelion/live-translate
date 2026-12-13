//! Saving the running profile: the outcome is reported from the events it causes.

use lt_engine::api::StartRequest;
use lt_engine::config::Profile;
use tokio::sync::oneshot;

use crate::presenter::profile_form::{ProfileForm, ProfilePage};
use crate::presenter::reducer::{Effect, SaveOutcome};
use crate::presenter::run_control::Source;
use crate::presenter::{Core, SaveError};
use crate::testing::{Env, Ui, until};

async fn running_video(ui: &Ui) -> (Profile, u64) {
    ui.core
        .control
        .start(StartRequest::Profile("video".into()), Source::Window);
    let view = ui.until_view(|v| v.running() == Some("video")).await;
    let profile = ui.core.engine.profiles().await.unwrap().remove(0);
    (profile, view.run.unwrap().run_id)
}

async fn save(core: &Core, loaded: &Profile, profile: Profile) -> Result<(), SaveError> {
    save_over(core, Some(loaded.clone()), profile, false).await
}

async fn save_over(
    core: &Core,
    loaded: Option<Profile>,
    profile: Profile,
    overwrite: bool,
) -> Result<(), SaveError> {
    let (tx, rx) = oneshot::channel();
    core.save_profile(loaded, profile, overwrite, move |r| {
        let _ = tx.send(r);
    });
    rx.await.unwrap()
}

async fn outcome(ui: &Ui) -> SaveOutcome {
    until(|| ui.effects().iter().any(|e| matches!(e, Effect::Saved(_)))).await;
    ui.effects()
        .into_iter()
        .find_map(|e| match e {
            Effect::Saved(outcome) => Some(outcome),
            _ => None,
        })
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_speed_change_restarts_the_profile() {
    let env = Env::new();
    let ui = Ui::new(env.engine());
    let (loaded, id) = running_video(&ui).await;
    let mut faster = loaded.clone();
    faster.directions[0].speed = 1.5;
    save(&ui.core, &loaded, faster).await.unwrap();
    assert_eq!(outcome(&ui).await, SaveOutcome::Restarted);
    let view = ui
        .until_view(|v| v.run.as_ref().is_some_and(|r| r.run_id > id && r.started))
        .await;
    assert_eq!(view.running(), Some("video"));
    // The old run ended normally first; that is no failure.
    assert!(view.error.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_restart_reports_saved_but_stopped() {
    let env = Env::new();
    let ui = Ui::new(env.engine());
    let (loaded, _) = running_video(&ui).await;
    let mut moved = loaded.clone();
    moved.directions[0].source = "nowhere".into();
    save(&ui.core, &loaded, moved).await.unwrap();
    let outcome = outcome(&ui).await;
    assert!(
        matches!(outcome, SaveOutcome::SavedButStopped(_)),
        "{outcome:?}"
    );
    let message = outcome.message();
    assert!(
        message.starts_with("Settings saved, profile stopped: ")
            && message.contains("`nowhere` not found"),
        "{message}"
    );
    ui.until_view(|v| v.running().is_none()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rename_is_saved_without_restart() {
    let env = Env::new();
    let ui = Ui::new(env.engine());
    let (loaded, id) = running_video(&ui).await;
    let mut renamed = loaded.clone();
    renamed.name = "movies".into();
    save(&ui.core, &loaded, renamed).await.unwrap();
    assert_eq!(outcome(&ui).await, SaveOutcome::SavedWithoutRestart);
    let view = ui.until_view(|v| v.running() == Some("movies")).await;
    assert_eq!(view.run.unwrap().run_id, id);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_user_stop_during_the_save_cancels_the_wait() {
    let env = Env::new();
    let ui = Ui::new(env.engine());
    let (loaded, _) = running_video(&ui).await;
    let (entered, release) = env.host.gate_state_lock();
    let mut faster = loaded.clone();
    faster.directions[0].speed = 2.0;
    let (tx, rx) = oneshot::channel();
    ui.core.save_profile(Some(loaded), faster, false, move |r| {
        let _ = tx.send(r);
    });
    // The guard re-reads the profiles, then the update waits for the state lock.
    entered.await.unwrap();
    ui.core.control.stop_and_wait().await;
    release.send(()).unwrap();
    rx.await.unwrap().unwrap();
    ui.until_view(|v| v.run.is_none()).await;
    assert!(!ui.effects().iter().any(|e| matches!(e, Effect::Saved(_))));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_profile_changed_elsewhere_is_refused_until_overwritten() {
    let env = Env::new();
    let ui = Ui::new(env.engine());
    let loaded = ui.core.engine.profiles().await.unwrap().remove(0);
    // Another process (`lt`) changes it.
    let mut theirs = loaded.clone();
    theirs.directions[0].target = "de".into();
    env.engine().update_profile(theirs.clone()).await.unwrap();

    let mut page = ProfilePage::default();
    page.open(Some(ProfileForm::edit(loaded)));
    page.form
        .as_mut()
        .unwrap()
        .set_text(Some(0), "speed", "1.25");
    let (loaded, mine) = page.begin_save().unwrap();
    let result = save_over(&ui.core, loaded.clone(), mine.clone(), false).await;
    assert_eq!(result, Err(SaveError::ChangedElsewhere));
    page.saved(mine.clone(), result);
    // Refused: their version stays, the input stays, Reload and Overwrite are offered.
    assert_eq!(ui.core.engine.profiles().await.unwrap()[0], theirs);
    assert_eq!(page.form.as_ref().unwrap().profile(), mine);
    assert!(page.conflict && page.message.contains("changed elsewhere"));

    save_over(&ui.core, loaded, mine.clone(), true)
        .await
        .unwrap();
    assert_eq!(ui.core.engine.profiles().await.unwrap()[0], mine);
    assert_eq!(outcome(&ui).await, SaveOutcome::Saved);
}
