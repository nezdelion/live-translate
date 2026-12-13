//! Red tests for review round 3 findings.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use crate::presenter::Core;
use crate::presenter::events::Output;
use crate::presenter::profile_form::{Catalog, ProfileForm, ProfilePage};
use crate::presenter::reducer::Effect;
use crate::presenter::run_control::Source;
use crate::testing::{CONFIG, Env, Ui, until};
use lt_engine::api::StartRequest;

#[tokio::test(flavor = "multi_thread")]
async fn red3_r14_hidden_invalid_speed_does_not_block_save() {
    let env = Env::with(&format!(
        "{CONFIG}\n[providers.texter]\nkind = \"text\"\n\n[keys.words]\nprovider = \"texter\"\ntier = \"paid\"\nenv = \"PAID\"\n"
    ));
    let engine = env.engine();
    let catalog = Catalog {
        keys: engine.keys().await.unwrap(),
        providers: engine.providers().await.unwrap(),
    };
    let devices = engine.devices().await.unwrap();
    let mut page = ProfilePage::default();
    page.open(Some(ProfileForm::edit(
        engine.profiles().await.unwrap().remove(0),
    )));
    let form = page.form.as_mut().unwrap();
    form.set_text(Some(0), "speed", "1,5");
    let words = form
        .choices(0, &catalog, &devices)
        .keys
        .iter()
        .position(|k| k.value == "words")
        .unwrap();
    form.pick(0, "key", words, &catalog, &devices);
    assert!(!form.choices(0, &catalog, &devices).shown.speed);
    assert_eq!(form.directions[0].direction.speed, 1.0);
    assert!(
        page.begin_save().is_some(),
        "hidden normalized speed must not block Save"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn red3_r19_save_price_for_inline_provider() {
    let config = CONFIG.replacen(
        "[providers.gemini]\nkind = \"fake\"\nprice_in = 0.0053\nprice_out = 0.0315",
        "[providers]\ngemini = { kind = \"fake\", price_in = 0.0053, price_out = 0.0315 }",
        1,
    );
    let env = Env::with(&config);
    let ui = Ui::new(env.engine());
    let engine = &ui.core.engine;
    let draft = engine.export_draft().await.unwrap();
    assert!(draft.text.contains("gemini = {"));
    let mut provider = engine.providers().await.unwrap().remove(0).provider;
    provider.price_in = 0.01;
    let (tx, rx) = tokio::sync::oneshot::channel();
    ui.core.save_provider(
        draft,
        Some("gemini".into()),
        "gemini".into(),
        provider,
        move |r| {
            let _ = tx.send(r);
        },
    );
    let result = rx.await.unwrap();
    assert!(
        result.is_ok(),
        "saving a valid inline provider must succeed: {result:?}"
    );
    assert_eq!(engine.providers().await.unwrap()[0].provider.price_in, 0.01);
}

async fn red3_completed_runs() -> Core {
    let env = Env::new();
    let ended = Arc::new(AtomicUsize::new(0));
    let seen = ended.clone();
    let started = Arc::new(std::sync::Mutex::new(std::collections::BTreeSet::new()));
    let observed = started.clone();
    let usage = crate::shutdown::UsageLog::default();
    let core = Core::start(env.engine(), move |output| match output {
        Output::Effect(Effect::Ended(end)) => {
            usage.log(&end);
            seen.fetch_add(1, Ordering::SeqCst);
        }
        Output::View(view) if view.running().is_some() => {
            observed.lock().unwrap().insert(view.run.unwrap().run_id);
        }
        _ => {}
    });
    for count in 1..=4 {
        core.control
            .start(StartRequest::Profile("video".into()), Source::Window);
        until(|| started.lock().unwrap().len() >= count).await;
        core.control.stop_and_wait().await;
        until(|| ended.load(Ordering::SeqCst) >= count).await;
    }
    core
}

#[tokio::test(flavor = "multi_thread")]
async fn red3_r20_logged_stops_do_not_accumulate() {
    let core = red3_completed_runs().await;
    let count = core.stopped_ends.lock().unwrap().len();
    assert!(
        count <= 1,
        "completed and logged Stop results accumulated: {count}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn red3_r20_completed_run_names_do_not_accumulate() {
    let core = red3_completed_runs().await;
    let count = core.run_names.lock().unwrap().len();
    assert!(
        count <= 1,
        "completed and logged run names accumulated: {count}"
    );
}
