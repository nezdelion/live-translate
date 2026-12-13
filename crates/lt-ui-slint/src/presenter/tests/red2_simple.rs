//! Red tests for review round 2 findings.

use crate::presenter::profile_form::{Catalog, ProfileForm, ProfilePage};
use crate::presenter::providers::{ProviderForm, ProviderPage};
use crate::presenter::reducer::tests::{event, started, state, status, usage};
use crate::presenter::reducer::{Effect, Input, Reducer};
use crate::presenter::run_control::Source;
use crate::presenter::transcripts::Line;
use crate::testing::{Env, Ui};
use lt_engine::api::{Delivery, DirectionState, EventKind, Outcome, RunEnd, StartRequest};
use lt_engine::config::Tier;
use tokio::time::Instant;

#[tokio::test(flavor = "multi_thread")]
async fn m2_partial_save_does_not_claim_full_success() {
    let env = Env::new();
    let ui = Ui::new(env.engine());
    let mut page = ProfilePage::default();
    page.open(Some(ProfileForm::edit(
        ui.core.engine.profiles().await.unwrap().remove(0),
    )));
    let form = page.form.as_mut().unwrap();
    form.set_text(None, "name", "call");
    form.set_text(Some(0), "speed", "1.25");
    let (loaded, edited) = page.begin_save().unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel();
    ui.core
        .save_profile(loaded, edited.clone(), false, move |r| {
            let _ = tx.send(r);
        });
    let result = rx.await.unwrap();
    assert!(matches!(
        result,
        Err(crate::presenter::SaveError::Partial { .. })
    ));
    page.saved(edited, result);
    crate::testing::until(|| ui.effects().iter().any(|e| matches!(e, Effect::Saved(_)))).await;
    for effect in ui.effects() {
        if let Effect::Saved(outcome) = effect {
            page.restarted(&outcome);
        }
    }
    assert!(
        page.message != "Saved.",
        "partial rename failure must not be presented as Saved."
    );
}

#[test]
fn m9_opening_settings_keeps_run_failure_reason() {
    let mut r = Reducer::default();
    r.apply(
        Input::Run(crate::presenter::run_control::RunReply::Failed {
            profile: Some("call".into()),
            source: Source::Window,
            error: lt_engine::api::ApiError::Failed("microphone missing".into()),
        }),
        Instant::now(),
    );
    r.apply(Input::SettingsOpened, Instant::now());
    assert_eq!(
        r.view().error.as_ref().map(|e| e.message.as_str()),
        Some("microphone missing")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn m10_idle_free_run_shows_its_tier_and_key() {
    let env = Env::with(&crate::testing::CONFIG.replacen("key = \"paid\"", "key = \"free\"", 1));
    let ui = Ui::new(env.engine());
    ui.core
        .control
        .start(StartRequest::Profile("video".into()), Source::Window);
    let view = ui.until_view(|v| v.running() == Some("video")).await;
    let usage = view
        .run
        .as_ref()
        .unwrap()
        .directions
        .iter()
        .find_map(|d| d.usage.as_ref());
    assert_eq!(
        usage.map(|u| (u.key.as_str(), u.cost.tier)),
        Some(("free", Tier::Free)),
        "idle run must expose its active key and tier"
    );
}

#[test]
fn m11_lagged_snapshot_recovers_started_run() {
    let mut r = Reducer::default();
    r.apply(
        event(1, 1, state('A', DirectionState::Starting)),
        Instant::now(),
    );
    r.apply(Input::Delivery(Delivery::Lagged(2)), Instant::now());
    r.apply(
        Input::Snapshot {
            generation: 1,
            status: status(3, Some((1, "video", DirectionState::Translating))),
        },
        Instant::now(),
    );
    assert_eq!(
        r.view().running(),
        Some("video"),
        "snapshot must recover the missed RunStarted"
    );
}

#[test]
fn m11_lagged_marks_empty_known_direction() {
    let mut r = Reducer::default();
    r.apply(
        event(1, 1, state('A', DirectionState::Starting)),
        Instant::now(),
    );
    r.apply(Input::Delivery(Delivery::Lagged(2)), Instant::now());
    r.apply(
        Input::Snapshot {
            generation: 1,
            status: status(3, Some((1, "video", DirectionState::Translating))),
        },
        Instant::now(),
    );
    assert!(
        r.view()
            .transcripts
            .0
            .get(&'A')
            .is_some_and(|d| d.heard.lines.contains(&Line::Skipped)),
        "missed fragments must be marked even when no text was received"
    );
}

#[test]
fn m12_older_snapshot_does_not_revert_usage() {
    let mut r = Reducer::default();
    r.apply(
        event(1, 1, state('A', DirectionState::Idle)),
        Instant::now(),
    );
    r.apply(event(1, 2, started("video")), Instant::now());
    r.apply(
        event(
            1,
            3,
            EventKind::Usage {
                usage: vec![usage('A', 2.0, Tier::Paid)],
            },
        ),
        Instant::now(),
    );
    r.apply(
        Input::Snapshot {
            generation: 1,
            status: status(2, Some((1, "video", DirectionState::Idle))),
        },
        Instant::now(),
    );
    assert_eq!(
        r.view().run.as_ref().unwrap().directions[0]
            .usage
            .as_ref()
            .unwrap()
            .cost
            .estimate_usd,
        2.0
    );
}

#[test]
fn m12_rename_snapshot_does_not_change_ended_run_name() {
    let mut r = Reducer::default();
    r.apply(event(1, 1, started("video")), Instant::now());
    r.apply(
        Input::Snapshot {
            generation: 1,
            status: status(1, Some((1, "movies", DirectionState::Idle))),
        },
        Instant::now(),
    );
    let effects = r.apply(
        event(
            1,
            2,
            EventKind::RunEnded(RunEnd {
                run_id: 1,
                outcome: Outcome::Stopped,
                usage: vec![],
            }),
        ),
        Instant::now(),
    );
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Ended(end) if end.profile.as_deref() == Some("video"))),
        "end must retain the name at RunStarted: {effects:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn m15_overwrite_unchanged_form_replaces_external_direction() {
    let env = Env::new();
    let ui = Ui::new(env.engine());
    let loaded = ui.core.engine.profiles().await.unwrap().remove(0);
    let mut theirs = loaded.clone();
    theirs.directions[0].target = "de".into();
    env.engine().update_profile(theirs).await.unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel();
    ui.core
        .save_profile(Some(loaded.clone()), loaded.clone(), true, move |r| {
            let _ = tx.send(r);
        });
    rx.await.unwrap().unwrap();
    assert_eq!(
        ui.core.engine.profiles().await.unwrap()[0],
        loaded,
        "Overwrite must save the displayed directions"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn m17_invalid_profile_number_blocks_save() {
    let env = Env::new();
    let mut page = ProfilePage::default();
    page.open(Some(ProfileForm::edit(
        env.engine().profiles().await.unwrap().remove(0),
    )));
    page.form
        .as_mut()
        .unwrap()
        .set_text(Some(0), "speed", "1,5");
    assert!(page.begin_save().is_none(), "invalid speed must block Save");
}

#[tokio::test(flavor = "multi_thread")]
async fn m17_invalid_provider_price_blocks_save() {
    let env = Env::new();
    let engine = env.engine();
    let provider = engine.providers().await.unwrap().remove(0);
    let draft = engine.export_draft().await.unwrap();
    let mut page = ProviderPage::default();
    page.open(Some(ProviderForm::edit(&provider.id, &provider.provider)));
    page.form.as_mut().unwrap().set_text("price_in", "1,50");
    assert!(
        page.begin_save(Some(&draft)).is_none(),
        "invalid price must block Save"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn m19_late_voice_reply_for_previously_typed_language_is_discarded() {
    use lt_engine::provider::Voice;
    let env = Env::new();
    let engine = env.engine();
    let catalog = Catalog {
        keys: engine.keys().await.unwrap(),
        providers: engine.providers().await.unwrap(),
    };
    let mut form = ProfileForm::edit(engine.profiles().await.unwrap().remove(0));
    let request = form.voice_request(0, &catalog).unwrap();
    form.set_text(Some(0), "target", "en");
    form.voices_loaded(
        &request,
        &Ok(vec![Voice {
            name: "Russian voice".into(),
            language: "ru".into(),
            gender: None,
            description: None,
        }]),
    );
    assert!(
        !form.voice_choices(0).contains(&"Russian voice".into()),
        "old language voices must not appear for en"
    );
}
