//! The setup wizard.

use std::rc::Rc;

use lt_engine::Credential;
use lt_engine::config::{DeviceKind, Tier};
use slint::ComponentHandle;

use super::choices::{self, Choice};
use super::ui::{AppWindow, Tone, WizardState, WizardStep};
use super::words::{details, goes_to, key_kind, pick};
use super::{Local, Screen};
use crate::presenter::{
    Answer, Command, KeyChoice, KeyVerdict, LtDevice, NEW_KEY_PROVIDER, Step, View, Wizard,
};
use crate::texts::{Texts, fill};

fn my_languages(t: &Texts, wizard: &Wizard) -> Choice<String> {
    choices::languages(t, &wizard.languages, wizard.my_language.as_deref())
}

fn their_languages(t: &Texts, wizard: &Wizard) -> Choice<String> {
    choices::languages(t, &wizard.languages, Some(&wizard.their_language))
}

fn microphones(t: &Texts, view: &View, wizard: &Wizard) -> Choice<String> {
    let current = wizard.microphone.as_ref();
    choices::devices(t, &view.microphones, current, t.missing_device.into())
}

fn outputs(t: &Texts, view: &View, wizard: &Wizard) -> Choice<String> {
    let current = wizard.output.as_ref();
    choices::devices(t, &view.outputs, current, t.missing_device.into())
}

fn keys(t: &Texts, view: &View, wizard: &Wizard) -> Choice<String> {
    let current = match &wizard.key {
        KeyChoice::Key { name, .. } if view.keys.iter().any(|k| k.name == *name) => Some(name),
        _ => None,
    };
    choices::keys(t, &view.keys, current.map(String::as_str))
}

/// How the chosen key is, in words, with what else there is to know.
fn key(t: &Texts, choice: &KeyChoice) -> (Tone, String, Vec<String>) {
    let (name, check) = match choice {
        KeyChoice::Checking => return (Tone::Busy, t.key_checking.into(), Vec::new()),
        KeyChoice::None => return (Tone::Quiet, t.key_none.into(), Vec::new()),
        KeyChoice::Key { name, check } => (name, check),
    };
    let (tone, text, mut detail) = match &check.verdict {
        KeyVerdict::Works => (Tone::Good, t.key_works, Vec::new()),
        KeyVerdict::Rejected(e) => (Tone::Bad, t.key_rejected, vec![details(t, e)]),
        KeyVerdict::NotChecked(e) => (Tone::Busy, t.key_not_checked, vec![details(t, e)]),
        KeyVerdict::NotApproved(addresses) => (Tone::Bad, t.key_address, addresses.clone()),
        KeyVerdict::Unusable(why) => (Tone::Bad, t.key_unusable, vec![details(t, why)]),
    };
    detail.extend(check.warnings.iter().map(|warning| details(t, warning)));
    (tone, fill(text, name), detail)
}

pub fn show(w: &AppWindow, t: &Texts, local: &Local) {
    let state = w.global::<WizardState>();
    let view = &local.view;
    let Some(wizard) = &view.wizard else {
        return;
    };
    state.set_step(match wizard.step {
        Step::Name => WizardStep::Name,
        Step::Key => WizardStep::Key,
        Step::Languages => WizardStep::Languages,
        Step::Output => WizardStep::Output,
        Step::Finish => WizardStep::Finish,
    });
    state.set_can_continue(wizard.can_continue);
    state.set_can_go_back(wizard.can_go_back);
    state.set_saving(wizard.saving);
    state.set_stops_run(wizard.stops_run);
    let next = match wizard.step {
        Step::Output if wizard.saving => t.saving,
        Step::Output if wizard.error.is_some() => t.try_again,
        Step::Output => t.finish_setup,
        _ => t.next,
    };
    state.set_next(next.into());
    let error = wizard.error.as_ref();
    state.set_error(error.map_or("", |_| t.setup_failed).into());
    state.set_error_detail(error.map_or_default(|e| details(t, e)).into());

    state.set_profile(wizard.profile.as_str().into());
    state.set_name_taken(wizard.name_taken);

    let (tone, text, detail) = key(t, &wizard.key);
    state.set_key_tone(tone);
    state.set_key_text(text.into());
    state.set_key_detail(detail.join("\n").into());
    state.set_key_kind(wizard.tier.map_or("", |tier| key_kind(t, tier)).into());
    state.set_key_busy(wizard.key == KeyChoice::Checking);
    state.set_can_allow(matches!(
        &wizard.key,
        KeyChoice::Key { check, .. } if matches!(check.verdict, KeyVerdict::NotApproved(_))
    ));
    state.set_offers_keys(match &wizard.key {
        KeyChoice::None => !view.keys.is_empty(),
        KeyChoice::Checking => view.keys.len() > 1,
        KeyChoice::Key { name, .. } => view.keys.iter().any(|k| k.name != *name),
    });
    state.set_goes_to(goes_to(t, view, NEW_KEY_PROVIDER).into());
    state.set_keys(keys(t, view, wizard).options(Some(&state.get_keys())));

    let mine = my_languages(t, wizard);
    state.set_my_language(mine.options(Some(&state.get_my_language())));
    state.set_speech(wizard.speech);
    let theirs = their_languages(t, wizard);
    state.set_their_language(theirs.options(Some(&state.get_their_language())));
    state.set_has_microphones(!view.microphones.is_empty());
    let microphones = microphones(t, view, wizard);
    state.set_microphone(microphones.options(Some(&state.get_microphone())));
    state.set_searching(wizard.searching);

    let (problem, detail) = match &wizard.audio_error {
        Some(e) => (t.problem_audio, details(t, e)),
        None if view.outputs.is_empty() => (t.no_output, String::new()),
        None => ("", String::new()),
    };
    state.set_output_problem(problem.into());
    state.set_output_detail(detail.into());
    let outputs = outputs(t, view, wizard);
    state.set_output(outputs.options(Some(&state.get_output())));
    state.set_asks_fallback(wizard.untranslated_voice.is_some());
    state.set_fallback(wizard.untranslated_voice.unwrap_or_default());

    let finish = wizard.finish.as_ref();
    let speaker = finish.map(|f| (&f.speaker, DeviceKind::Speaker));
    let microphone = finish.and_then(|f| Some((f.microphone.as_ref()?, DeviceKind::Mic)));
    let steps = speaker.into_iter().chain(microphone).map(|(name, kind)| {
        let description = name.clone();
        pick(t, &LtDevice { description, kind }).into()
    });
    state.set_finish(choices::strings(Some(&state.get_finish()), steps.collect()));
    let warnings = finish.map(|f| f.warnings.iter().map(|warning| details(t, warning)));
    let warnings: Vec<String> = warnings.into_iter().flatten().collect();
    state.set_warnings(warnings.join("\n").into());
}

pub fn connect(w: &AppWindow, screen: &Rc<Screen>) {
    let state = w.global::<WizardState>();
    let answer = {
        let s = screen.clone();
        move |answer| s.send(Command::Wizard(answer))
    };
    // What the user picked in the list that `choice` made.
    let picked = {
        let s = screen.clone();
        move |i, choice: fn(&Texts, &View, &Wizard) -> Choice<String>, to: fn(String) -> Answer| {
            let value = {
                let view = &s.local.borrow().view;
                let wizard = view.wizard.as_ref();
                wizard.and_then(|wizard| choice(s.texts, view, wizard).value(i))
            };
            if let Some(value) = value {
                s.send(Command::Wizard(to(value)));
            }
        }
    };
    let a = answer.clone();
    state.on_edit_name(move |name| a(Answer::Name(name.into())));
    let p = picked.clone();
    state.on_pick_key(move |i| p(i, keys, Answer::StoredKey));
    let a = answer.clone();
    state.on_paste_key(move |paid, value| {
        a(Answer::PastedKey {
            tier: if paid { Tier::Paid } else { Tier::Free },
            value: Credential::new(value.as_str()),
        });
    });
    let a = answer.clone();
    state.on_allow_key(move || a(Answer::ApproveKey));
    let p = picked.clone();
    state.on_pick_my_language(move |i| p(i, |t, _, w| my_languages(t, w), Answer::MyLanguage));
    let a = answer.clone();
    state.on_set_speech(move |on| a(Answer::Speech(on)));
    let p = picked.clone();
    state.on_pick_their_language(move |i| {
        p(i, |t, _, w| their_languages(t, w), Answer::TheirLanguage);
    });
    let p = picked.clone();
    state.on_pick_microphone(move |i| p(i, microphones, Answer::Microphone));
    state.on_pick_output(move |i| picked(i, outputs, Answer::Output));
    let a = answer.clone();
    state.on_set_fallback(move |on| a(Answer::UntranslatedVoice(on)));
    let a = answer.clone();
    state.on_search(move || a(Answer::SearchDevices));
    let a = answer.clone();
    state.on_next_step(move || a(Answer::Next));
    let a = answer.clone();
    state.on_back(move || a(Answer::Back));
    state.on_start(move || answer(Answer::Start));
    let s = screen.clone();
    state.on_close(move || s.send(Command::CloseWizard));
}
