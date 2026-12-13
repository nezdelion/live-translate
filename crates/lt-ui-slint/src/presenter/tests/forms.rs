//! Form models against engine validation, and the provider draft adapter on a real engine.

use lt_engine::api::{ApiError, Draft};
use lt_engine::config::{Direction, Profile, Provider};
use tokio::sync::oneshot;

use crate::presenter::Core;
use crate::presenter::profile_form::{Catalog, ProfileForm, ProfilePage};
use crate::presenter::provider_draft;
use crate::presenter::providers::{ProviderForm, ProviderPage};
use crate::testing::{CONFIG, Env, Ui};

const TEXT_PROVIDER: &str = r#"
[providers.texter]
kind = "text"

[keys.words]
provider = "texter"
tier = "paid"
env = "PAID"
"#;

/// Saves `profile` as new through the Profiles page; returns the refused form.
async fn refused(ui: &Ui, profile: Profile) -> ProfileForm {
    let mut form = ProfileForm::new_profile("paid");
    form.name = profile.name.clone();
    form.directions[0].direction = profile.directions[0].clone();
    let mut page = ProfilePage::default();
    page.open(Some(form));
    let (loaded, profile) = page.begin_save().unwrap();
    let (tx, rx) = oneshot::channel();
    ui.core
        .save_profile(loaded, profile.clone(), false, move |r| {
            let _ = tx.send(r);
        });
    let result = rx.await.unwrap();
    assert!(
        matches!(result, Err(crate::presenter::SaveError::Api(_))),
        "{result:?}"
    );
    page.saved(profile.clone(), result);
    let form = page.form.unwrap();
    assert_eq!(form.profile(), profile, "the input stays");
    form
}

fn profile(name: &str, edit: impl FnOnce(&mut Direction)) -> Profile {
    let mut d = Direction::new("video_in", "ru", "paid");
    edit(&mut d);
    Profile {
        name: name.into(),
        directions: vec![d],
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn engine_validation_errors_land_on_their_fields() {
    let env = Env::new();
    let ui = Ui::new(env.engine());

    // Both errors show on their fields; a name with a dot still matches.
    let form = refused(
        &ui,
        profile("my.video", |d| {
            d.speed = 4.0;
            d.gate_db = 5.0;
        }),
    )
    .await;
    assert!(form.errors.field("A.speed").unwrap().contains("speed"));
    assert!(form.errors.field("A.gate_db").is_some());
    assert_eq!(form.errors.form, Vec::<String>::new());

    let form = refused(&ui, profile("x", |d| d.key = "nope".into())).await;
    assert!(form.errors.field("A.key").unwrap().contains("unknown key"));

    // A duplicate name goes to the name field.
    let form = refused(&ui, profile("video", |_| {})).await;
    assert!(
        form.errors
            .field("name")
            .unwrap()
            .contains("already exists")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn switching_to_a_transcript_only_key_hides_and_resets_output_and_speed() {
    let env = Env::with(&format!("{CONFIG}{TEXT_PROVIDER}"));
    let ui = Ui::new(env.engine());
    let engine = &ui.core.engine;
    let catalog = Catalog {
        keys: engine.keys().await.unwrap(),
        providers: engine.providers().await.unwrap(),
    };
    let devices = engine.devices().await.unwrap();
    let mut form = ProfileForm::new_profile("paid");
    form.name = "notes".into();
    let d = &mut form.directions[0].direction;
    (d.source, d.target, d.output) = ("video_in".into(), "en".into(), Some("speakers".into()));
    d.speed = 1.5;
    d.voice = Some("Kore".into());
    d.source_language = Some("ru".into());

    let keys = form.choices(0, &catalog, &devices).keys;
    let words = keys.iter().position(|k| k.value == "words").unwrap();
    assert!(form.pick(0, "key", words, &catalog, &devices));
    let shown = form.choices(0, &catalog, &devices).shown;
    assert!(!shown.output && !shown.speed && !shown.voice && !shown.echo);
    assert!(shown.source_language && shown.source_language_required);
    let d = &form.directions[0].direction;
    assert_eq!(
        (d.output.as_deref(), d.speed, d.voice.as_deref()),
        (None, 1.0, None)
    );
    assert_eq!(d.source_language.as_deref(), Some("ru"));
    assert_eq!(
        form.directions[0].notes.len(),
        3,
        "{:?}",
        form.directions[0].notes
    );

    let (tx, rx) = oneshot::channel();
    ui.core.save_profile(None, form.profile(), false, move |r| {
        let _ = tx.send(r);
    });
    rx.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_target_is_cleared_for_a_fixed_language_list() {
    let env = Env::with(&format!("{CONFIG}{TEXT_PROVIDER}"));
    let engine = env.engine();
    let catalog = Catalog {
        keys: engine.keys().await.unwrap(),
        providers: engine.providers().await.unwrap(),
    };
    let devices = engine.devices().await.unwrap();
    let mut form = ProfileForm::edit(engine.profiles().await.unwrap().remove(0));
    form.set_key(0, "words", &catalog);
    let languages = form.choices(0, &catalog, &devices).shown.languages.unwrap();
    assert_eq!(
        languages
            .iter()
            .map(|l| l.code.as_str())
            .collect::<Vec<_>>(),
        ["en", "de"]
    );
    assert_eq!(form.directions[0].direction.target, "");
    assert!(form.directions[0].notes.iter().any(|n| n.contains("`ru`")));
    // The picker sets the code of the chosen language.
    assert!(form.pick(0, "target", 1, &catalog, &devices));
    assert_eq!(form.directions[0].direction.target, "de");
}

async fn draft_save(
    core: &Core,
    draft: Draft,
    old: Option<&str>,
    id: &str,
    provider: Provider,
) -> Result<bool, ApiError> {
    let (tx, rx) = oneshot::channel();
    core.save_provider(
        draft,
        old.map(str::to_owned),
        id.into(),
        provider,
        move |r| {
            let _ = tx.send(r);
        },
    );
    rx.await.unwrap()
}

fn proxy(endpoint: &str) -> Provider {
    Provider {
        kind: "fake".into(),
        endpoint: Some(endpoint.into()),
        rest_endpoint: None,
        model: None,
        price_in: 0.01,
        price_out: 0.02,
    }
}

async fn occupied_provider_id(old: Option<&str>) {
    let env = Env::with(&format!("{CONFIG}\n[providers.spare]\nkind = \"fake\"\n"));
    let ui = Ui::new(env.engine());
    let engine = &ui.core.engine;
    let before = engine.providers().await.unwrap();
    let mut edited = before[0].provider.clone();
    edited.model = Some("another-model".into());
    let draft = engine.export_draft().await.unwrap();
    let result = draft_save(&ui.core, draft, old, "gemini", edited).await;

    assert!(result.is_err(), "occupied provider id accepted: {result:?}");
    assert_eq!(engine.providers().await.unwrap(), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn adding_a_provider_cannot_replace_an_existing_instance() {
    occupied_provider_id(None).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn renaming_a_provider_cannot_replace_an_existing_instance() {
    occupied_provider_id(Some("spare")).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn provider_saves_go_through_the_draft_and_keep_everything_else() {
    let env = Env::new();
    let ui = Ui::new(env.engine());
    let engine = &ui.core.engine;
    let before = engine.export_draft().await.unwrap();
    let values = || async {
        (
            engine.profiles().await.unwrap(),
            engine.keys().await.unwrap(),
            engine.providers().await.unwrap(),
            engine.settings().await.unwrap(),
        )
    };
    let old = values().await;

    assert!(
        draft_save(
            &ui.core,
            before.clone(),
            None,
            "gemini-proxy",
            proxy("wss://proxy.example/ws")
        )
        .await
        .unwrap()
    );
    let after = engine.export_draft().await.unwrap();
    let (profiles, keys, mut providers, settings) = values().await;
    let added = providers.pop().unwrap();
    assert_eq!(
        (added.id.as_str(), &added.provider),
        ("gemini-proxy", &proxy("wss://proxy.example/ws"))
    );
    // Every other entry keeps its values; collections keep their order.
    assert_eq!((profiles, keys, providers, settings), old);

    // The page's draft is stale now: refused; the input stays and Reload is offered.
    let mut page = ProviderPage::default();
    page.open(Some(ProviderForm::new_provider()));
    let form = page.form.as_mut().unwrap();
    form.set_text("id", " other ");
    form.set_text("endpoint", "wss://other.example/ws");
    let (draft, old, id, provider) = page.begin_save(Some(&before)).unwrap();
    let result = draft_save(&ui.core, draft, old.as_deref(), &id, provider).await;
    assert_eq!(result, Err(ApiError::StaleDraft));
    page.saved(&id, &result);
    assert!(page.stale, "Reload offered");
    let form = page.form.unwrap();
    assert_eq!(
        (form.loaded, form.id.as_str(), form.endpoint.as_str()),
        (None, "other", "wss://other.example/ws")
    );

    // A remote `ws://` endpoint is refused on the endpoint field.
    let mut form = ProviderForm::edit("gemini-proxy", &proxy("ws://proxy.example/ws"));
    let error = draft_save(
        &ui.core,
        after.clone(),
        Some("gemini-proxy"),
        "gemini-proxy",
        form.provider(),
    )
    .await
    .unwrap_err();
    form.refused(&error);
    assert!(
        form.errors
            .field("endpoint")
            .unwrap()
            .contains("only for localhost")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_a_provider_with_keys_is_refused_with_the_keys() {
    let env = Env::new();
    let ui = Ui::new(env.engine());
    let draft = ui.core.engine.export_draft().await.unwrap();
    let (tx, rx) = oneshot::channel();
    ui.core.delete_provider(draft, "gemini".into(), move |r| {
        let _ = tx.send(r);
    });
    assert_eq!(
        rx.await.unwrap(),
        Err(ApiError::Failed(
            "cannot delete provider `gemini`: keys `paid`, `free` use it".into()
        ))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_endpoint_change_of_the_running_provider_stops_the_run_first() {
    use lt_engine::api::StartRequest;

    use crate::presenter::run_control::Source;

    let env = Env::new();
    let ui = Ui::new(env.engine());
    ui.core
        .control
        .start(StartRequest::Profile("video".into()), Source::Window);
    ui.until_view(|v| v.running() == Some("video")).await;
    let draft = ui.core.engine.export_draft().await.unwrap();
    let mut gemini = ui.core.engine.providers().await.unwrap().remove(0).provider;

    // Prices only: no stop, no approval needed.
    gemini.price_out = 0.05;
    assert!(
        !draft_save(&ui.core, draft, Some("gemini"), "gemini", gemini.clone())
            .await
            .unwrap()
    );
    assert!(ui.core.engine.status().await.run.is_some());

    gemini.endpoint = Some("wss://proxy.example/ws".into());
    let draft = ui.core.engine.export_draft().await.unwrap();
    assert!(
        draft_save(&ui.core, draft, Some("gemini"), "gemini", gemini)
            .await
            .unwrap()
    );
    // Stopped by the user's save, not restarted by the engine.
    assert_eq!(ui.core.engine.status().await.run, None);
    let keys = ui.core.engine.keys().await.unwrap();
    assert!(keys.iter().all(|k| !k.approved));
}

#[test]
fn draft_edits_change_only_the_target_table() {
    let text = r#"# my config
auto_start = true
last_profile = "video"

[providers.gemini] # the default
kind = "gemini-live"
price_in = 0.0053
price_out = 0.0315

[providers.proxy]
kind = "gemini-live"
endpoint = "wss://proxy.example/ws"
price_in = 0.0
price_out = 0.0

[keys.paid]
provider = "gemini"
tier = "paid"

[[profiles]]
name = "video"
"#;
    let proxy = Provider {
        kind: "gemini-live".into(),
        endpoint: Some("wss://proxy.example/ws".into()),
        rest_endpoint: None,
        model: None,
        price_in: 0.0,
        price_out: 0.01,
    };
    let edited = provider_draft::put(text, Some("proxy"), "proxy", &proxy).unwrap();
    assert_eq!(
        edited,
        text.replace("price_out = 0.0\n\n[keys", "price_out = 0.01\n\n[keys")
    );
    let removed = provider_draft::remove(text, "proxy").unwrap();
    assert!(!removed.contains("proxy.example") && removed.contains("# the default"));
    assert_eq!(provider_draft::last_profile(text).as_deref(), Some("video"));
}

#[tokio::test(flavor = "multi_thread")]
async fn approve_rechecks_the_endpoints_it_showed() {
    use crate::presenter::ApproveError;
    use crate::presenter::keys::approval;

    let env = Env::new();
    let ui = Ui::new(env.engine());
    let engine = &ui.core.engine;
    let mut gemini = engine.providers().await.unwrap().remove(0).provider;
    gemini.endpoint = Some("wss://one.example/ws".into());
    let draft = engine.export_draft().await.unwrap();
    draft_save(&ui.core, draft, Some("gemini"), "gemini", gemini.clone())
        .await
        .unwrap();

    let approve = |shown| {
        let (tx, rx) = oneshot::channel();
        ui.core.approve(shown, move |r| {
            let _ = tx.send(r);
        });
        rx
    };
    let (keys, providers) = (
        engine.keys().await.unwrap(),
        engine.providers().await.unwrap(),
    );
    let shown_paid = approval(&keys[0], &providers).unwrap();
    let shown_free = approval(&keys[1], &providers).unwrap();
    approve(shown_paid).await.unwrap().unwrap();

    // The endpoint changes again before `free` is approved: asked again, not approved.
    gemini.endpoint = Some("wss://two.example/ws".into());
    let draft = engine.export_draft().await.unwrap();
    draft_save(&ui.core, draft, Some("gemini"), "gemini", gemini)
        .await
        .unwrap();
    match approve(shown_free).await.unwrap() {
        Err(ApproveError::Changed(now)) => {
            assert_eq!(now.endpoints.session, "wss://two.example/ws");
        }
        other => panic!("{other:?}"),
    }
    let approved: Vec<_> = engine
        .keys()
        .await
        .unwrap()
        .into_iter()
        .map(|k| k.approved)
        .collect();
    assert_eq!(approved, [false, false]);
}
