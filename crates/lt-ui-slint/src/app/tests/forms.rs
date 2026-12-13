//! Edits that overlap page refreshes, other writers or another selection.

use std::path::Path;
use std::sync::Arc;

use super::{App, CONFIG, Core, Env, Page, Silent, app, until, writes_finished};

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

#[tokio::test(flavor = "multi_thread")]
async fn revisiting_providers_keeps_the_open_edits_conflict_check() {
    let temp = tempfile::tempdir().unwrap();
    let (env, app) = editor(temp.path(), CONFIG).await;
    app.provider_select(0);
    app.provider_text("price_out", "0.05");

    let other = env.engine();
    let mut draft = other.export_draft().await.unwrap();
    draft.text = draft.text.replace(
        "[providers.gemini]",
        "[providers.gemini]\nmodel = \"theirs\"",
    );
    other.apply_draft(draft).await.unwrap();
    let theirs = other.providers().await.unwrap();

    // Returning refreshes the list, without an explicit Reload of the form.
    app.page_changed(Page::Run, None);
    app.page_changed(Page::Providers, None);
    until(|| app.state().providers.ready() == Some(&theirs)).await;
    app.provider_save();
    writes_finished(&app).await;

    let stored = other.providers().await.unwrap().remove(0).provider;
    let s = app.state();
    assert_eq!(
        stored.model.as_deref(),
        Some("theirs"),
        "{}",
        s.provider.message
    );
    assert_eq!(stored, theirs[0].provider);
    assert!(s.provider.stale, "Reload should be offered");
    assert_eq!(s.provider.form.as_ref().unwrap().price_out, 0.05);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_late_profile_save_cannot_redirect_the_next_rename() {
    let temp = tempfile::tempdir().unwrap();
    let (env, app) = editor(temp.path(), CONFIG).await;
    app.profile_select(0); // video
    app.profile_text(Some(0), "speed", "1.25");
    let (entered, release) = env.host.gate_state_lock();
    app.profile_save(false);
    entered.await.unwrap();
    app.profile_select(1); // call
    release.send(()).unwrap();
    writes_finished(&app).await;

    app.profile_text(None, "name", "meeting");
    app.profile_save(false);
    writes_finished(&app).await;
    let stored = app.engine().profiles().await.unwrap();
    let names: Vec<_> = stored.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["video", "meeting"]);
    assert_eq!(stored[0].directions[0].speed, 1.25);
    assert_eq!(stored[1].directions[0].source, "mic");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_late_provider_save_cannot_redirect_delete() {
    let temp = tempfile::tempdir().unwrap();
    let config =
        format!("{CONFIG}\n[providers.one]\nkind = \"fake\"\n[providers.two]\nkind = \"fake\"\n");
    let (env, app) = editor(temp.path(), &config).await;
    app.provider_select(1); // one
    app.provider_text("model", "edited");
    let (entered, release) = env.host.gate_state_lock();
    app.provider_save();
    entered.await.unwrap();
    app.provider_select(2); // two
    release.send(()).unwrap();
    until(|| {
        app.state()
            .providers
            .ready()
            .is_some_and(|list| list[1].provider.model.as_deref() == Some("edited"))
    })
    .await;

    app.provider_delete();
    writes_finished(&app).await;
    let stored = app.engine().providers().await.unwrap();
    let ids: Vec<_> = stored.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(ids, ["gemini", "one"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_speed_edit_does_not_rename_the_profile_or_the_last_pick() {
    use crate::presenter::provider_draft::last_profile;

    let temp = tempfile::tempdir().unwrap();
    let (_env, app) = editor(temp.path(), &format!("last_profile = \"video\"\n{CONFIG}")).await;
    app.profile_select(0);
    app.profile_text(None, "name", "movies");
    app.profile_text(Some(0), "speed", "4.0");
    app.profile_save(false);
    writes_finished(&app).await;

    let speed_error = app
        .state()
        .profile
        .form
        .as_ref()
        .unwrap()
        .errors
        .field("A.speed");
    assert!(speed_error.is_some(), "the form should reject speed 4.0");
    let profiles = app.engine().profiles().await.unwrap();
    let last = last_profile(&app.engine().export_draft().await.unwrap().text);
    assert_eq!(
        (profiles[0].name.as_str(), last.as_deref()),
        ("video", Some("video"))
    );
}
