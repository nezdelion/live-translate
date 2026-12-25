//! The wizard over the setup operation of the engine.

use lt_engine::Credential;
use lt_engine::provider::{ProviderError, ProviderErrorKind};

use super::*;

/// As after deleting everything: only the provider is left.
const NOTHING: &str = "[providers.gemini]\nkind = \"fake\"\n";

/// [`NOTHING`] with a stored paid key.
const PAID: &str = "[providers.gemini]\nkind = \"fake\"\n[keys.paid]\nprovider = \"gemini\"\ntier = \"paid\"\nenv_var = \"PAID\"\n";

fn answer(rig: &Rig, answer: Answer) {
    rig.send(Command::Wizard(answer));
}

fn paste(rig: &Rig, tier: Tier, value: &str) {
    let value = Credential::new(value);
    answer(rig, Answer::PastedKey { tier, value });
}

async fn shown(rig: &mut Rig, condition: impl Fn(&Wizard) -> bool) -> Wizard {
    let view = rig
        .until(|v| v.wizard.as_ref().is_some_and(&condition))
        .await;
    view.wizard.unwrap()
}

/// Presses Next as soon as that is possible.
async fn next(rig: &mut Rig) -> Wizard {
    let step = shown(rig, |w| w.can_continue).await.step;
    answer(rig, Answer::Next);
    shown(rig, |w| w.step != step || w.error.is_some()).await
}

fn verdict(wizard: &Wizard) -> Option<&KeyVerdict> {
    match &wizard.key {
        KeyChoice::Key { check, .. } => Some(&check.verdict),
        _ => None,
    }
}

/// The first start with a stored key, once the keys and the devices are read.
async fn paid() -> Rig {
    let mut rig = Rig::open(PAID, |_, _| {});
    rig.until(|v| !v.keys.is_empty() && !v.outputs.is_empty())
        .await;
    rig
}

/// The wizard of the first start at the output step, with speech from `mic` translated.
async fn at_output() -> Rig {
    let mut rig = paid().await;
    next(&mut rig).await;
    answer(&rig, Answer::Speech(true));
    answer(&rig, Answer::Microphone("mic".into()));
    assert_eq!(next(&mut rig).await.step, Step::Output);
    rig
}

#[tokio::test(start_paused = true)]
async fn the_first_start_opens_the_wizard_for_main() {
    let mut rig = Rig::open("", |_, layout| {
        std::fs::remove_file(&layout.config).unwrap();
    });
    let wizard = shown(&mut rig, |w| w.key == KeyChoice::None).await;
    assert_eq!((wizard.step, wizard.profile.as_str()), (Step::Key, "main"));
    assert!(!wizard.can_continue && !wizard.can_go_back);
}

#[tokio::test(start_paused = true)]
async fn a_finished_setup_opens_the_main_window() {
    let mut rig = Rig::open(CONFIG, |_, _| {});
    assert!(!rig.view.borrow().loaded);
    let view = rig.settled().await;
    assert!(view.loaded);
    assert_eq!(view.wizard, None);
    assert_eq!(view.rows.len(), 3);
}

#[tokio::test(start_paused = true)]
async fn a_locked_secret_store_is_told_in_the_main_window() {
    let mut rig = Rig::open(CONFIG, |env, _| {
        env.secrets.fail_get.store(true, Ordering::SeqCst);
    });
    let view = rig
        .until(|v| v.rows.len() == 3 && matches!(v.problem, Some(Problem::Keys(_))))
        .await;
    assert!(matches!(view.problem, Some(Problem::Keys(e)) if e.contains("keyring is locked")));
    assert_eq!(rig.settled().await.wizard, None);
}

#[tokio::test(start_paused = true)]
async fn a_name_that_is_taken_cannot_be_used() {
    let mut rig = Rig::new(CONFIG).await;
    rig.send(Command::SetUpAnother);
    let wizard = shown(&mut rig, |_| true).await;
    assert_eq!((wizard.step, wizard.can_continue), (Step::Name, false));
    answer(&rig, Answer::Name(" main ".into()));
    let wizard = shown(&mut rig, |w| w.name_taken).await;
    assert!(!wizard.can_continue);
    answer(&rig, Answer::Next);
    answer(&rig, Answer::Name("work".into()));
    let wizard = shown(&mut rig, |w| w.can_continue).await;
    assert_eq!((wizard.step, wizard.name_taken), (Step::Name, false));
    answer(&rig, Answer::Next);
    assert!(shown(&mut rig, |w| w.step == Step::Key).await.can_go_back);
}

#[tokio::test(start_paused = true)]
async fn closing_halfway_creates_nothing() {
    let mut rig = Rig::open(PAID, |_, _| {});
    assert_eq!(next(&mut rig).await.step, Step::Languages);
    rig.send(Command::CloseWizard);
    let view = rig.until(|v| v.wizard.is_none()).await;
    assert_eq!(view.control, Control::NoProfile);
    assert_eq!(rig.profiles().await, []);
    assert_eq!(rig.devices().await, [""; 0]);
}

#[tokio::test(start_paused = true)]
async fn another_profile_shares_the_devices_and_becomes_active() {
    let config = CONFIG.replace(
        "[providers.p]",
        "[providers.gemini]\nkind = \"fake\"\n[providers.p]",
    );
    let mut rig = Rig::new(&config).await;
    let main = rig.profiles().await.pop().unwrap();
    rig.send(Command::SetUpAnother);
    answer(&rig, Answer::Name("work".into()));
    next(&mut rig).await;
    // What `lt setup` would use: the key of `listen` in `main`.
    let wizard = shown(&mut rig, |w| verdict(w).is_some()).await;
    assert!(matches!(&wizard.key, KeyChoice::Key { name, .. } if name == "paid"));
    next(&mut rig).await;
    next(&mut rig).await;
    answer(&rig, Answer::Output("headphones".into()));
    next(&mut rig).await;
    let view = rig
        .until(|v| v.profile.as_deref() == Some("work") && v.rows.len() == 1)
        .await;
    assert_eq!(view.rows[0].to.as_deref(), Some("headphones"));
    let profiles = rig.profiles().await;
    assert_eq!(profiles.iter().find(|p| p.name == "main"), Some(&main));
    assert_eq!(rig.devices().await.len(), 3);
}

#[tokio::test(start_paused = true)]
async fn a_paid_key_is_named_so_before_the_user_goes_on() {
    let mut rig = paid().await;
    let wizard = shown(&mut rig, |w| w.can_continue).await;
    assert_eq!(wizard.step, Step::Key);
    assert_eq!(wizard.tier, Some(Tier::Paid));
    assert_eq!(verdict(&wizard), Some(&KeyVerdict::Works));
}

#[tokio::test(start_paused = true)]
async fn a_pasted_key_is_checked_and_a_rejected_one_stops_here() {
    let mut rig = Rig::open(NOTHING, |_, _| {});
    shown(&mut rig, |w| w.key == KeyChoice::None).await;
    paste(&rig, Tier::Free, "bad");
    let wizard = shown(&mut rig, |w| verdict(w).is_some()).await;
    assert!(matches!(verdict(&wizard), Some(KeyVerdict::Rejected(_))));
    assert!(!wizard.can_continue);

    let (entered, release) = rig.env.kind.gate_verify();
    paste(&rig, Tier::Free, " good-value\n");
    entered.await.unwrap();
    assert_eq!(
        shown(&mut rig, |w| !w.can_continue).await.key,
        KeyChoice::Checking
    );
    release.send(()).unwrap();
    let wizard = shown(&mut rig, |w| w.can_continue && w.tier.is_some()).await;
    assert_eq!(wizard.tier, Some(Tier::Free));
    assert_eq!(rig.env.secrets.values(), ["good-value"]);
}

#[tokio::test(start_paused = true)]
async fn a_key_that_could_not_be_checked_lets_the_user_go_on() {
    let mut rig = Rig::open(NOTHING, |env, _| {
        let offline = ProviderError::new(ProviderErrorKind::Network, "offline");
        *lock(&env.kind.verify_error) = Some(offline);
    });
    shown(&mut rig, |w| w.key == KeyChoice::None).await;
    paste(&rig, Tier::Paid, "value");
    let wizard = shown(&mut rig, |w| w.can_continue).await;
    assert!(matches!(verdict(&wizard), Some(KeyVerdict::NotChecked(_))));
}

#[tokio::test(start_paused = true)]
async fn a_key_for_a_changed_endpoint_can_be_approved() {
    let changed = PAID.replace(
        "kind = \"fake\"\n",
        "kind = \"fake\"\nsession_endpoint = \"wss://proxy.example/ws\"\n",
    );
    let mut rig = Rig::open(&changed, |_, _| {});
    shown(&mut rig, |w| w.key == KeyChoice::None).await;
    answer(&rig, Answer::StoredKey("paid".into()));
    let wizard = shown(&mut rig, |w| verdict(w).is_some()).await;
    assert_eq!(
        verdict(&wizard),
        Some(&KeyVerdict::NotApproved(vec![
            "wss://proxy.example/ws".into()
        ]))
    );
    assert!(!wizard.can_continue);
    answer(&rig, Answer::ApproveKey);
    let wizard = shown(&mut rig, |w| w.can_continue).await;
    assert_eq!(verdict(&wizard), Some(&KeyVerdict::Works));
}

fn key_name(wizard: &Wizard) -> Option<&str> {
    match &wizard.key {
        KeyChoice::Key { name, .. } => Some(name),
        _ => None,
    }
}

#[tokio::test(start_paused = true)]
async fn a_pasted_key_does_not_replace_a_working_one() {
    let mut rig = Rig::open(PAID, |_, _| {});
    shown(&mut rig, |w| w.can_continue).await;
    let before = rig.engine.keys().await.unwrap();
    for (value, name) in [("second", "paid_2"), ("third", "paid_3")] {
        paste(&rig, Tier::Paid, value);
        shown(&mut rig, |w| w.can_continue && key_name(w) == Some(name)).await;
    }
    let keys = rig.engine.keys().await.unwrap();
    assert_eq!(keys.len(), 3);
    assert_eq!(keys[0], before[0]);
    let mut stored = rig.env.secrets.values();
    stored.sort();
    assert_eq!(stored, ["second", "third"]);
}

/// The key that waits for approval is another one: what was pasted is not lost.
#[tokio::test(start_paused = true)]
async fn a_key_pasted_after_the_endpoint_changed_is_the_one_used() {
    let changed = PAID.replace(
        "kind = \"fake\"\n",
        "kind = \"fake\"\nsession_endpoint = \"wss://proxy.example/ws\"\n",
    );
    let mut rig = Rig::open(&changed, |_, _| {});
    shown(&mut rig, |w| w.key == KeyChoice::None).await;
    paste(&rig, Tier::Paid, "pasted");
    let wizard = shown(&mut rig, |w| verdict(w).is_some()).await;
    assert_eq!(verdict(&wizard), Some(&KeyVerdict::Works));
    assert_eq!(key_name(&wizard), Some("paid_2"));
    assert_eq!(rig.env.secrets.values(), ["pasted"]);
    assert!(!rig.engine.keys().await.unwrap()[0].approved);
}

#[tokio::test(start_paused = true)]
async fn listening_only_asks_for_no_microphone() {
    let mut rig = paid().await;
    let wizard = next(&mut rig).await;
    assert_eq!(wizard.my_language.as_deref(), Some("ru"), "the locale");
    assert!(!wizard.speech);
    assert_eq!(wizard.microphone, None);
    let wizard = next(&mut rig).await;
    assert_eq!(wizard.untranslated_voice, None);
    assert_eq!(wizard.output.as_deref(), Some("speakers"), "the default");
    let finish = next(&mut rig).await.finish.unwrap();
    assert_eq!(finish.speaker, "LT · App sound");
    assert_eq!(finish.microphone, None);
    let main = rig.profiles().await.pop().unwrap();
    assert_eq!(main.directions.len(), 1);
    assert_eq!(rig.devices().await, ["lt_listen"]);
}

#[tokio::test(start_paused = true)]
async fn one_microphone_is_preselected_and_several_are_not() {
    let mut rig = Rig::open(PAID, |_, _| {});
    next(&mut rig).await;
    answer(&rig, Answer::Speech(true));
    let wizard = shown(&mut rig, |w| w.speech).await;
    assert_eq!(wizard.their_language, "en");
    assert_eq!((wizard.microphone, wizard.can_continue), (None, false));
    lock(&rig.env.devices.live).retain(|e| e.name != "mic2");
    answer(&rig, Answer::SearchDevices);
    let wizard = shown(&mut rig, |w| w.can_continue).await;
    assert_eq!(wizard.microphone.as_deref(), Some("mic"));
}

#[tokio::test(start_paused = true)]
async fn without_a_microphone_the_setup_goes_on_without_speech() {
    let mut rig = Rig::open(PAID, |env, _| {
        lock(&env.devices.live).retain(|e| e.kind == EndpointKind::Sink);
    });
    next(&mut rig).await;
    answer(&rig, Answer::Speech(true));
    let wizard = shown(&mut rig, |w| w.speech && w.can_continue).await;
    assert_eq!(wizard.microphone, None);
    assert_eq!(rig.view.borrow().microphones, []);
    next(&mut rig).await;
    next(&mut rig).await;
    assert_eq!(rig.profiles().await[0].directions.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn an_lt_device_is_not_a_preselected_output() {
    let mut rig = Rig::new(CONFIG).await;
    *lock(&rig.env.devices.default_sink) = Some("lt_listen".into());
    rig.send(Command::SetUp);
    next(&mut rig).await;
    // `main` translates the speech, so its microphone is asked for again.
    answer(&rig, Answer::Microphone("mic".into()));
    let wizard = next(&mut rig).await;
    assert_eq!(wizard.step, Step::Output);
    answer(&rig, Answer::SearchDevices);
    let wizard = shown(&mut rig, |w| w.output.is_none()).await;
    assert!(!wizard.can_continue);
    answer(&rig, Answer::Output("headphones".into()));
    shown(&mut rig, |w| w.can_continue).await;
}

#[tokio::test(start_paused = true)]
async fn without_an_audio_server_the_output_step_waits_for_a_new_search() {
    let mut rig = at_output().await;
    rig.env.devices.fail_observe.store(true, Ordering::SeqCst);
    answer(&rig, Answer::SearchDevices);
    let wizard = shown(&mut rig, |w| w.audio_error.is_some()).await;
    assert!(!wizard.can_continue);
    rig.env.devices.fail_observe.store(false, Ordering::SeqCst);
    answer(&rig, Answer::SearchDevices);
    let wizard = shown(&mut rig, |w| w.can_continue).await;
    assert!(!wizard.searching);
}

#[tokio::test(start_paused = true)]
async fn the_untranslated_voice_can_be_declined() {
    let mut rig = at_output().await;
    let wizard = shown(&mut rig, |_| true).await;
    assert_eq!(wizard.untranslated_voice, Some(true), "the default");
    answer(&rig, Answer::UntranslatedVoice(false));
    let finish = next(&mut rig).await.finish.unwrap();
    assert_eq!(finish.microphone.as_deref(), Some("LT · Translated mic"));
    assert_eq!(rig.devices().await, ["lt_listen", "lt_speak"]);
    assert!(!lock(&rig.env.devices.loopbacks).contains_key("lt_speak"));

    // The next time the device tells what was chosen.
    rig.send(Command::CloseWizard);
    let declined = |r: &Row| r.id == "speak" && r.original == Original::Off;
    rig.until(|v| v.rows.iter().any(declined)).await;
    rig.send(Command::SetUp);
    next(&mut rig).await;
    answer(&rig, Answer::Microphone("mic".into()));
    let wizard = next(&mut rig).await;
    assert_eq!(wizard.untranslated_voice, Some(false));
}

#[tokio::test(start_paused = true)]
async fn a_failed_setup_keeps_the_answers_and_can_be_repeated() {
    let mut rig = at_output().await;
    answer(&rig, Answer::Output("headphones".into()));
    let fail = &rig.env.devices.fail_create;
    fail.store(true, Ordering::SeqCst);
    let wizard = next(&mut rig).await;
    assert_eq!((wizard.step, wizard.saving), (Step::Output, false));
    assert_eq!(wizard.output.as_deref(), Some("headphones"));
    assert_eq!(wizard.microphone.as_deref(), Some("mic"));
    assert_eq!(rig.profiles().await, []);

    rig.env.devices.fail_create.store(false, Ordering::SeqCst);
    answer(&rig, Answer::Next);
    let wizard = shown(&mut rig, |w| w.step == Step::Finish).await;
    assert_eq!(wizard.error, None);
}

#[tokio::test(start_paused = true)]
async fn start_leaves_the_wizard_for_the_running_profile() {
    let mut rig = at_output().await;
    next(&mut rig).await;
    rig.connect("lt_listen", &["Zoom"]);
    rig.connect("lt_speak", &["Zoom"]);
    answer(&rig, Answer::Start);
    let view = rig
        .until(|v| {
            v.wizard.is_none()
                && v.rows.len() == 2
                && v.rows.iter().all(|r| r.state == RowState::WaitingForSpeech)
        })
        .await;
    assert_eq!(view.profile.as_deref(), Some("main"));
}

#[tokio::test(start_paused = true)]
async fn a_start_that_fails_shows_the_cause_in_the_main_window() {
    let mut rig = at_output().await;
    next(&mut rig).await;
    let _lease = run_elsewhere(&rig);
    answer(&rig, Answer::Start);
    let view = rig.until(|v| v.problem.is_some()).await;
    assert_eq!(view.wizard, None);
    assert!(matches!(view.problem, Some(Problem::Start(_))));
}

#[tokio::test(start_paused = true)]
async fn the_value_of_a_key_is_nowhere_to_be_seen() {
    let secret = "AIzaSECRET";
    let pasted = Command::Wizard(Answer::PastedKey {
        tier: Tier::Free,
        value: Credential::new(secret),
    });
    assert!(!format!("{pasted:?}").contains(secret));
    let mut rig = Rig::open(NOTHING, |env, _| {
        let error = ProviderError::new(ProviderErrorKind::InvalidKey, "not valid");
        *lock(&env.kind.verify_error) = Some(error);
    });
    shown(&mut rig, |w| w.key == KeyChoice::None).await;
    rig.send(pasted);
    shown(&mut rig, |w| verdict(w).is_some()).await;
    let view = rig.settled().await;
    assert_eq!(rig.env.secrets.values(), [secret]);
    assert!(!format!("{view:?}").contains(secret));
}

/// All profiles share the LT devices.
#[tokio::test(start_paused = true)]
async fn setting_up_another_profile_stops_the_run_before_the_devices_change() {
    let config = CONFIG.replace(
        "[providers.p]",
        "[providers.gemini]\nkind = \"fake\"\n[providers.p]",
    );
    let mut rig = Rig::new(&config).await;
    rig.connect("lt_listen", &["Player"]);
    rig.send(Command::Start);
    rig.until_state("listen", RowState::WaitingForSpeech).await;
    rig.send(Command::SetUpAnother);
    answer(&rig, Answer::Name("work".into()));
    for _ in 0..3 {
        next(&mut rig).await;
    }
    answer(&rig, Answer::Output("headphones".into()));
    assert!(
        rig.engine.status().await.run.is_some(),
        "not before the end"
    );
    // The setup fails at its first change, so a run could still be there.
    rig.env.devices.fail_loopback.store(true, Ordering::SeqCst);
    let failed = next(&mut rig).await;
    assert!(failed.error.is_some());
    assert!(rig.engine.status().await.run.is_none());

    rig.env.devices.fail_loopback.store(false, Ordering::SeqCst);
    answer(&rig, Answer::Next);
    shown(&mut rig, |w| w.step == Step::Finish).await;
    rig.send(Command::CloseWizard);
    let view = rig.until(|v| v.wizard.is_none()).await;
    assert_eq!(view.profile.as_deref(), Some("work"));
    assert_eq!(view.control, Control::Start);
}

#[tokio::test(start_paused = true)]
async fn a_pasted_key_replaces_none_of_another_provider() {
    let other = "[providers.p]\nkind = \"fake\"\n[keys.other]\nprovider = \"p\"\ntier = \"paid\"\n";
    let mut rig = Rig::open(&format!("{PAID}{other}"), |_, _| {});
    shown(&mut rig, |w| w.can_continue).await;
    paste(&rig, Tier::Paid, "pasted");
    shown(&mut rig, |w| key_name(w) == Some("paid_2")).await;
}

#[tokio::test(start_paused = true)]
async fn only_the_last_question_tells_that_the_run_will_be_stopped() {
    let config = CONFIG.replace("providers.p]", "providers.gemini]");
    let config = config.replace("provider = \"p\"", "provider = \"gemini\"");
    let mut rig = Rig::new(&config).await;
    rig.send(Command::Start);
    rig.until(|v| v.control == Control::Stop).await;
    rig.send(Command::SetUpAnother);
    answer(&rig, Answer::Name("work".into()));
    for _ in 0..2 {
        assert!(!next(&mut rig).await.stops_run);
    }
    assert!(next(&mut rig).await.stops_run);
    rig.send(Command::Stop);
    shown(&mut rig, |w| !w.stops_run).await;
}
