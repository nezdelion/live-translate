//! The window on the testing backend: what the user sees and presses.

mod compact;
mod language;
mod samples;
mod shots;

use std::time::Duration;

use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery, mock_elapsed_time};
use lt_engine::config::Tier;
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{LogicalPosition, SharedString};

use super::*;
use crate::presenter::{
    Answer, KeyChoice, KeyCommand, KeyVerdict, LtDevice, Original, Problem, Step,
};
use crate::texts::fill;

struct Ui {
    w: AppWindow,
    screen: Rc<Screen>,
    sent: Rc<RefCell<Vec<Command>>>,
    t: &'static Texts,
}

impl Ui {
    fn new(view: View) -> Self {
        i_slint_backend_testing::init_no_event_loop();
        let w = AppWindow::new().unwrap();
        let sent = Rc::new(RefCell::new(Vec::new()));
        let commands = sent.clone();
        let t = Texts::of(None);
        let screen = Screen::new(&w, t, move |command| commands.borrow_mut().push(command));
        w.window().set_size(slint::LogicalSize::new(900.0, 1400.0));
        w.show().unwrap();
        let ui = Self { w, screen, sent, t };
        ui.refresh(view);
        ui
    }

    fn refresh(&self, view: View) {
        self.screen.show(view);
        mock_elapsed_time(Duration::from_millis(300));
    }

    fn find(&self, label: &str) -> Option<ElementHandle> {
        ElementHandle::find_by_accessible_label(&self.w, label).next()
    }

    fn get(&self, label: &str) -> ElementHandle {
        self.find(label).unwrap_or_else(|| panic!("{label}"))
    }

    fn click(&self, label: &str) {
        self.get(label).mock_single_click(PointerEventButton::Left);
        mock_elapsed_time(Duration::from_millis(300));
    }

    fn press(&self, key: impl Into<SharedString>) {
        let text = key.into();
        let window = self.w.window();
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
        mock_elapsed_time(Duration::from_millis(300));
    }

    fn type_in(&self, text: &str) {
        for c in text.chars() {
            self.press(c);
        }
    }

    fn value(&self, label: &str) -> String {
        self.get(label)
            .accessible_value()
            .unwrap_or_default()
            .into()
    }

    /// The commands sent since the last call; no key value is in them.
    fn sent(&self) -> Vec<String> {
        let sent = self.sent.take();
        sent.iter().map(|command| format!("{command:?}")).collect()
    }
}

/// `Command::Edit` of row `row`.
fn edit(row: &str, edit: &str) -> String {
    format!("Edit {{ row: {row:?}, edit: {edit} }}")
}

/// Every control a user can reach says what it is.
fn assert_labelled(ui: &Ui, screen: &str) {
    let controls = [
        AccessibleRole::Button,
        AccessibleRole::Checkbox,
        AccessibleRole::Combobox,
        AccessibleRole::RadioButton,
        AccessibleRole::Slider,
        AccessibleRole::Switch,
        AccessibleRole::TextInput,
    ];
    let mut found = 0;
    for role in controls {
        for control in ElementQuery::from_root(&ui.w)
            .match_accessible_role(role)
            .find_all()
        {
            found += 1;
            let label = control.accessible_label().unwrap_or_default();
            assert!(!label.is_empty(), "{screen}: {role:?} {:?}", control.id());
        }
    }
    assert!(found > 0, "{screen}");
}

#[test]
fn every_screen_opens_and_names_its_controls() {
    let ui = Ui::new(samples::running());
    let t = ui.t;
    assert!(ui.find(t.is_on).is_some());
    ui.click(&fill(t.row_more, "TV"));
    assert_labelled(&ui, "main");
    for (button, seen, back) in [
        (t.connect_apps, t.normal_sound, t.back),
        (t.settings, t.launch_at_login, t.back),
        (t.add_translation, t.app_name, t.cancel),
    ] {
        ui.click(button);
        assert!(ui.find(seen).is_some(), "{button}");
        assert!(ui.find(t.is_on).is_none(), "{button}");
        assert_labelled(&ui, button);
        ui.click(back);
        assert!(ui.find(t.is_on).is_some(), "{button}");
    }
    for (step, seen) in [
        (Step::Name, t.step_name),
        (Step::Key, t.get_key),
        (Step::Languages, t.my_language),
        (Step::Output, t.output),
        (Step::Finish, t.headphones),
    ] {
        ui.refresh(samples::wizard(step));
        assert!(ui.find(seen).is_some(), "{step:?}");
        assert_labelled(&ui, seen);
    }
    ui.refresh(samples::running());
    assert!(ui.find(t.is_on).is_some(), "the wizard is over");
}

#[test]
fn the_big_button_does_what_it_says() {
    let ui = Ui::new(samples::running());
    ui.click("Stop");
    ui.refresh(samples::stopped());
    ui.click("Start");
    ui.refresh(View {
        loaded: true,
        ..View::default()
    });
    ui.click("Set up");
    assert_eq!(ui.sent(), ["Stop", "Start", "SetUp"]);
    ui.refresh(View::default());
    assert!(ui.find("Set up").is_none(), "the config is not read yet");
}

#[test]
fn a_row_is_changed_in_place() {
    let ui = Ui::new(samples::running());
    ui.click("TV: on or off");
    ui.click("TV: translate into");
    ui.press(Key::UpArrow);
    ui.press(Key::Return);
    ui.click("They hear me: options");
    ui.click("Let others hear your own voice too");
    ui.click("Microphone");
    ui.press(Key::DownArrow);
    ui.press(Key::Return);
    ui.click("API key");
    ui.press(Key::UpArrow);
    ui.press(Key::Return);
    assert_eq!(
        ui.sent(),
        [
            edit("listen_2", "Enabled(false)"),
            edit("listen_2", "Language(\"de\")"),
            edit("speak", "PlayOriginal(true)"),
            edit("speak", "Microphone(\"headset\")"),
            edit("speak", "Key(\"paid\")"),
        ]
    );
    // Nothing was saved, so the row shows what is.
    assert_eq!(ui.value("TV: translate into"), "Russian");
    assert_eq!(ui.value("Microphone"), samples::MICROPHONE);
    assert_eq!(ui.get("TV: on or off").accessible_checked(), Some(true));
}

#[test]
fn a_row_in_trouble_offers_what_helps() {
    let ui = Ui::new(samples::failed());
    ui.click("Choose a device");
    assert!(ui.find("Output device").is_some());
    ui.click("Open keys");
    assert!(ui.find("Add key").is_some());

    ui.click("Back");
    let mut view = samples::failed();
    view.rows[0].state = crate::presenter::RowState::Failed(crate::presenter::Cause::Unknown);
    ui.refresh(view.clone());
    ui.click("Try again");
    view.control = crate::presenter::Control::Start;
    ui.refresh(view);
    ui.click("Try again");
    let again = [
        edit("listen", "Enabled(false)"),
        edit("listen", "Enabled(true)"),
    ];
    assert_eq!(ui.sent(), [again[0].as_str(), &again[1], "Start"]);
}

#[test]
fn a_problem_can_be_answered_and_hidden() {
    let ui = Ui::new(View {
        problem: Some(Problem::Start(samples::refused())),
        ..samples::stopped()
    });
    ui.click("Try again");
    ui.click("Hide");
    assert_eq!(ui.sent(), ["Start", "ProblemSeen"]);
}

#[test]
fn removing_asks_first() {
    let ui = Ui::new(samples::settings());
    ui.click("TV: options");
    ui.click("Remove translation");
    assert!(ui.find("Remove “TV”?").is_some());
    ui.press(Key::Escape);
    assert!(ui.find("Remove “TV”?").is_none());
    ui.click("Remove translation");
    ui.click("Cancel");
    assert_eq!(ui.sent(), [""; 0]);
    ui.click("Remove translation");
    ui.click("Remove");
    assert_eq!(ui.sent(), ["Remove { row: \"listen_2\" }"]);

    ui.click("Settings");
    for (button, answer, sent) in [
        ("Delete profile work", "Delete", "DeleteProfile(\"work\")"),
        ("Remove key free", "Remove", "Key(Remove(\"free\"))"),
    ] {
        ui.click(button);
        ui.click("Cancel");
        assert_eq!(ui.sent(), [""; 0]);
        ui.click(button);
        ui.click(answer);
        assert_eq!(ui.sent(), [sent]);
    }
}

#[test]
fn a_translation_is_added() {
    let ui = Ui::new(samples::without_voice());
    ui.click("Add translation");
    ui.click("Name");
    ui.type_in("Radio");
    ui.click("Play translation into");
    ui.press(Key::DownArrow);
    ui.press(Key::Return);
    ui.click("Add");
    let radio = "Add { new: Application { name: \"Radio\", output: Some(\"speakers\") }, language: \"ru\" }";
    assert_eq!(ui.sent(), [radio]);

    let device = LtDevice {
        description: "LT · Radio".into(),
        kind: lt_engine::config::DeviceKind::Speaker,
    };
    ui.refresh(View {
        addition: Addition::Added(device),
        ..samples::without_voice()
    });
    ui.click("Done");
    assert_eq!(ui.sent(), ["AdditionSeen"]);

    ui.click("Add translation");
    ui.click("My voice, for others");
    ui.click("Sound of an app");
    assert!(ui.find("Name").is_some());
    ui.click("My voice, for others");
    ui.click("Microphone");
    ui.press(Key::DownArrow);
    ui.press(Key::Return);
    ui.click("Add");
    let voice = "Add { new: MyVoice { microphone: \"brio\" }, language: \"en\" }";
    assert_eq!(ui.sent(), [voice]);
}

#[test]
fn a_result_of_adding_is_seen_from_the_main_window() {
    let ui = Ui::new(View {
        addition: Addition::Refused(samples::refused()),
        ..samples::running()
    });
    assert!(ui.find(ui.t.not_added).is_some());
}

#[test]
fn the_wizard_sends_the_answers() {
    let ui = Ui::new(samples::wizard(Step::Languages));
    ui.click("My language");
    ui.press(Key::UpArrow);
    ui.press(Key::Return);
    ui.click("Translate my speech for others");
    ui.click("Back");
    ui.click("Next");
    ui.refresh(samples::wizard(Step::Output));
    ui.click("Speakers or headphones");
    ui.press(Key::UpArrow);
    ui.press(Key::Return);
    ui.click("Finish setup");
    ui.refresh(samples::wizard(Step::Finish));
    ui.click("Start translation");
    ui.click("Close");
    assert_eq!(
        ui.sent(),
        [
            "Wizard(MyLanguage(\"de\"))",
            "Wizard(Speech(false))",
            "Wizard(Back)",
            "Wizard(Next)",
            "Wizard(Output(\"speakers\"))",
            "Wizard(Next)",
            "Wizard(Start)",
            "CloseWizard",
        ]
    );
}

#[test]
fn a_changed_address_is_shown_before_it_is_allowed() {
    let key = samples::chosen(samples::not_approved());
    let view = samples::with_wizard(samples::wizard(Step::Key), |w| w.key = key);
    let ui = Ui::new(view);
    let addresses = "wss://proxy.example/ws\nhttps://proxy.example";
    assert!(ui.find(addresses).is_some());
    ui.click("Allow");
    ui.refresh(samples::settings());
    ui.click("Settings");
    assert!(ui.find(addresses).is_some());
    ui.click("Allow");
    assert_eq!(ui.sent(), ["Wizard(ApproveKey)", "Key(Approve(\"old\"))"]);
}

#[test]
fn a_pasted_key_is_hidden_and_leaves_the_field() {
    let none = |w: &mut crate::presenter::Wizard| w.key = KeyChoice::None;
    let ui = Ui::new(samples::with_wizard(samples::wizard(Step::Key), none));
    ui.click("Paid");
    ui.click("Paste the key here");
    ui.type_in("AIza");
    assert!(!ui.value("Paste the key here").contains("AIza"));
    ui.click("Save and check");
    match ui.sent.take().as_slice() {
        [Command::Wizard(Answer::PastedKey { tier, value })] => {
            assert_eq!((*tier, value.expose()), (Tier::Paid, "AIza"));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(ui.get("Save and check").accessible_enabled(), Some(false));

    ui.refresh(samples::settings());
    ui.click("Settings");
    ui.click("Replace key free");
    ui.click("Paste the key here");
    ui.type_in("new");
    ui.press(Key::Return);
    match ui.sent.take().as_slice() {
        [Command::Key(KeyCommand::Replace { name, value })] => {
            assert_eq!((name.as_str(), value.expose()), ("free", "new"));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_key_is_added_under_a_free_name() {
    let ui = Ui::new(samples::settings());
    ui.click("Settings");
    ui.click("Name of the key");
    ui.type_in("paid");
    assert!(ui.find(ui.t.name_taken).is_some());
    ui.type_in("2");
    ui.click("Paste the key here");
    ui.type_in("value");
    ui.click("Add key");
    match ui.sent.take().as_slice() {
        [Command::Key(KeyCommand::Add { name, tier, value })] => {
            let added = (name.as_str(), *tier, value.expose());
            assert_eq!(added, ("paid2", Tier::Free, "value"));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(ui.value("Name of the key"), "");
}

#[test]
fn start_behavior_is_switched() {
    let ui = Ui::new(samples::settings());
    ui.click("Settings");
    ui.click(ui.t.launch_at_login);
    ui.click(ui.t.start_last);
    ui.click("Set up another profile");
    let sent = [
        "LaunchAtLogin(false)",
        "StartLastProfile(true)",
        "SetUpAnother",
    ];
    assert_eq!(ui.sent(), sent);
}

#[test]
fn without_virtual_devices_the_window_offers_only_what_works() {
    let ui = Ui::new(View {
        loaded: true,
        manual_setup: true,
        commands: lt_engine::MANUAL_SETUP.map(Into::into).into(),
        ..View::default()
    });
    let t = ui.t;
    let commands = || {
        ElementHandle::find_by_accessible_label(&ui.w, t.command)
            .map(|e| e.accessible_value().unwrap_or_default().to_string())
            .collect::<Vec<_>>()
    };
    assert!(ui.find(t.nothing_set_up).is_some());
    assert_eq!(commands(), lt_engine::MANUAL_SETUP);
    assert!(ui.find(t.set_up).is_none());

    ui.refresh(View {
        manual_setup: true,
        ..samples::stopped()
    });
    assert_eq!(commands(), [""; 0]);
    assert!(ui.find(t.start).is_some());
    for button in [t.add_translation, t.connect_apps] {
        assert!(ui.find(button).is_none(), "{button}");
    }
    ui.click(t.settings);
    assert!(ui.find(t.launch_at_login).is_some());
    assert!(ui.find(t.another_profile).is_none());
}

#[test]
fn only_an_input_that_is_gone_is_called_missing() {
    let mut view = samples::running();
    view.rows[2].lt_device = None;
    view.rows[2].from = Some("CABLE Output".into());
    let ui = Ui::new(view.clone());
    ui.click("TV: options");
    assert!(
        ui.find("Sound path: CABLE Output → System output")
            .is_some()
    );
    view.rows[2].from = None;
    ui.refresh(view);
    let missing = format!("Sound path: {} → System output", ui.t.missing_device);
    assert!(ui.find(&missing).is_some());
}

// ---------------------------------------------------------------- a new view every 2 s

/// Differs from `running` in every row.
fn later() -> View {
    let mut view = samples::running();
    for row in &mut view.rows {
        row.state = crate::presenter::RowState::WaitingForSpeech;
    }
    view.cost_usd = Some(0.5);
    view
}

#[test]
fn a_new_view_keeps_an_open_list_and_open_options() {
    let ui = Ui::new(samples::running());
    ui.click("They hear me: options");
    ui.click("API key");
    ui.refresh(later());
    assert!(ui.find("About $0.50 for this run (estimate)").is_some());
    assert_eq!(ui.get("API key").accessible_expanded(), Some(true));
    ui.press(Key::UpArrow);
    ui.press(Key::Return);
    assert_eq!(ui.sent(), [edit("speak", "Key(\"paid\")")]);
}

#[test]
fn a_new_view_keeps_what_is_being_typed() {
    let ui = Ui::new(samples::without_voice());
    ui.click("Add translation");
    ui.click("Name");
    ui.type_in("Ra");
    let mut view = later();
    view.new_row.my_voice = true;
    ui.refresh(view);
    ui.type_in("dio");
    assert_eq!(ui.value("Name"), "Radio");

    let name = |text: &str| {
        let text = text.to_owned();
        samples::with_wizard(samples::wizard(Step::Name), |w| w.profile = text)
    };
    ui.refresh(name(""));
    let field = || {
        let fields =
            ElementQuery::from_root(&ui.w).match_accessible_role(AccessibleRole::TextInput);
        fields.find_first().unwrap()
    };
    field().mock_single_click(PointerEventButton::Left);
    ui.type_in("my ");
    // Without the space, which the presenter trims.
    ui.refresh(name("my"));
    ui.type_in("tv");
    assert_eq!(field().accessible_value().unwrap(), "my tv");
}

#[test]
fn a_new_view_keeps_the_slider_under_the_finger() {
    let ui = Ui::new(samples::running());
    ui.click("I hear: options");
    let slider = ui.get("Original under the translation");
    let (at, size) = (slider.absolute_position(), slider.size());
    let position =
        |part: f32| LogicalPosition::new(at.x + size.width * part, at.y + size.height / 2.0);
    let (window, button) = (ui.w.window(), PointerEventButton::Left);
    let event = |event| window.dispatch_event(event);
    event(WindowEvent::PointerMoved {
        position: position(0.5),
    });
    event(WindowEvent::PointerPressed {
        position: position(0.5),
        button,
    });
    let mut view = later();
    view.rows[0].original = Original::On { volume: 0.2 };
    ui.refresh(view.clone());
    assert_eq!(ui.sent(), [""; 0], "still moving");
    let shown: f32 = ui.value("Original under the translation").parse().unwrap();
    assert!((shown - 50.0).abs() < 2.0, "{shown}");
    event(WindowEvent::PointerReleased {
        position: position(0.5),
        button,
    });
    assert_eq!(ui.sent(), [edit("listen", "OriginalVolume(0.5)")]);

    // Changed elsewhere, it follows again.
    view.rows[0].original = Original::On { volume: 0.3 };
    ui.refresh(view);
    assert_eq!(ui.value("Original under the translation"), "30");
}

#[test]
fn a_new_view_keeps_the_scroll_position() {
    let ui = Ui::new(samples::running());
    ui.w.window()
        .set_size(slint::LogicalSize::new(640.0, 480.0));
    ui.click("I hear: options");
    let row = ui.get("They hear me");
    let before = row.absolute_position().y;
    ui.get("I hear").scroll(0.0, -100.0);
    mock_elapsed_time(Duration::from_millis(300));
    let scrolled = row.absolute_position().y;
    assert!(scrolled < before, "{scrolled} {before}");
    ui.refresh(later());
    let now = ui.get("They hear me").absolute_position().y;
    assert!((now - scrolled).abs() < 25.0, "{now} {scrolled}");
}

#[test]
fn a_rejected_key_is_told_with_the_cause_below() {
    let error = lt_engine::provider::ProviderError::new(
        lt_engine::provider::ProviderErrorKind::InvalidKey,
        "API key not valid",
    );
    let key = samples::chosen(KeyVerdict::Rejected(error));
    let view = samples::with_wizard(samples::wizard(Step::Key), |w| w.key = key);
    let ui = Ui::new(view);
    assert!(
        ui.find("Key “paid” was rejected. Paste another one.")
            .is_some()
    );
    assert!(ui.find("Details: invalid key: API key not valid").is_some());
}

#[test]
fn the_only_stored_key_can_be_chosen_when_it_was_not_found_usable() {
    let mut view = samples::with_wizard(samples::wizard(Step::Key), |w| w.key = KeyChoice::None);
    view.keys.truncate(1);
    let ui = Ui::new(view);
    ui.click(ui.t.saved_key);
    ui.press(Key::DownArrow);
    ui.press(Key::Return);
    assert_eq!(ui.sent(), ["Wizard(StoredKey(\"paid\"))"]);
}

#[test]
fn a_new_value_is_not_taken_while_the_key_is_busy() {
    let ui = Ui::new(samples::settings());
    ui.click("Settings");
    ui.click("Replace key free");
    ui.click("Paste the key here");
    ui.type_in("new");
    let mut view = samples::settings();
    let working = crate::presenter::KeyResult::Working;
    view.key_results.insert("free".into(), working);
    ui.refresh(view);
    ui.press(Key::Return);
    assert_eq!(ui.sent(), [""; 0]);
    ui.refresh(samples::settings());
    ui.press(Key::Return);
    match ui.sent.take().as_slice() {
        [Command::Key(KeyCommand::Replace { value, .. })] => assert_eq!(value.expose(), "new"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_refused_volume_goes_back_every_time() {
    let ui = Ui::new(samples::running());
    ui.click("I hear: options");
    let label = "Original under the translation";
    let shown = || ui.value(label).parse::<f32>().unwrap().round();
    for attempt in 0..2 {
        ui.click(label);
        assert_eq!(ui.sent().len(), 1, "{attempt}");
        assert!((shown() - 15.0).abs() > 1.0, "{attempt}");
        let mut view = samples::running();
        view.rows[0].saving = true;
        // The last refusal is shown until the next answer.
        view.rows[0].refused = (attempt > 0).then(samples::refused);
        ui.refresh(view.clone());
        view.rows[0].saving = false;
        view.rows[0].refused = Some(samples::refused());
        ui.refresh(view);
        assert!((shown() - 15.0).abs() < 0.5, "{attempt}: {}", shown());
    }
}

#[test]
fn warnings_about_the_voice_stay_on_every_screen() {
    let mut view = samples::voice();
    view.microphone_in_use = true;
    let ui = Ui::new(view.clone());
    let warning = "Zoom gets your voice without translation.";
    for button in [ui.t.connect_apps, ui.t.settings, ui.t.add_translation] {
        ui.click(button);
        assert!(ui.find(warning).is_some(), "{button}");
        assert!(ui.find(ui.t.microphone_on).is_some(), "{button}");
        let back = if button == ui.t.add_translation {
            ui.t.cancel
        } else {
            ui.t.back
        };
        ui.click(back);
    }
    view.wizard = samples::wizard(Step::Languages).wizard;
    ui.refresh(view);
    assert!(ui.find(warning).is_some());
    assert!(ui.find(ui.t.microphone_on).is_some());
}

#[test]
fn a_name_that_is_not_shown_is_not_used() {
    let ui = Ui::new(samples::without_voice());
    ui.click("Add translation");
    ui.click("Name");
    ui.type_in("Radio");
    ui.click("My voice, for others");
    ui.click("Sound of an app");
    let shown = ui.value("Name");
    ui.click("Add");
    let sent = ui.sent();
    assert_eq!(sent.is_empty(), shown.is_empty(), "{shown:?} {sent:?}");

    ui.refresh(samples::settings());
    ui.click("Cancel");
    ui.click("Settings");
    ui.click("Name of the key");
    ui.type_in("mine");
    ui.click("Back");
    ui.click("Settings");
    let shown = ui.value("Name of the key");
    ui.click("Paste the key here");
    ui.type_in("value");
    ui.click("Add key");
    assert_eq!(ui.sent().is_empty(), shown.is_empty(), "{shown:?}");
}

#[test]
fn the_way_back_from_the_hints_is_always_in_sight() {
    let mut view = samples::running();
    for n in 0..12 {
        let mut row = view.rows[2].clone();
        row.id = format!("more_{n}");
        row.lt_device.as_mut().unwrap().description = format!("LT · {n}");
        view.rows.push(row);
    }
    let ui = Ui::new(view);
    ui.w.window()
        .set_size(slint::LogicalSize::new(640.0, 480.0));
    ui.click(ui.t.connect_apps);
    let back = ui.get(ui.t.back);
    assert!(back.absolute_position().y + back.size().height <= 480.0);
}

#[test]
fn a_row_says_that_it_is_being_saved() {
    let mut view = samples::running();
    view.rows[2].saving = true;
    let ui = Ui::new(view);
    assert!(ui.find("Saving…").is_some());
    ui.refresh(samples::running());
    assert!(ui.find("Saving…").is_none());
}

#[test]
fn a_changed_address_is_shown_at_every_field_for_a_key() {
    let shown = "The key will be sent to:\nwss://proxy.example/ws";
    let count = |ui: &Ui| ElementHandle::find_by_accessible_label(&ui.w, shown).count();
    let key_step = samples::wizard(Step::Key);
    let ui = Ui::new(key_step.clone());
    assert_eq!(count(&ui), 0);
    ui.refresh(samples::with_changed_address(key_step));
    assert_eq!(count(&ui), 1);
    ui.refresh(samples::with_changed_address(samples::settings()));
    ui.click("Settings");
    assert_eq!(count(&ui), 1, "of a new key");
    ui.click("Replace key free");
    assert_eq!(count(&ui), 2);
    ui.refresh(samples::settings());
    assert_eq!(count(&ui), 0);
}

#[test]
fn the_last_question_says_that_the_run_will_be_stopped() {
    let ui = Ui::new(samples::setup_during_run());
    assert!(ui.find(ui.t.setup_stops_run).is_some());
    ui.refresh(samples::wizard(Step::Output));
    assert!(ui.find(ui.t.setup_stops_run).is_none());
}

#[test]
fn a_row_offers_no_device_until_the_devices_are_known() {
    let mut view = samples::stopped();
    view.rows[1].device = crate::presenter::RowDevice::Unknown;
    view.rows[1].lt_device = None;
    view.rows[1].original = Original::Unavailable;
    let ui = Ui::new(view);
    ui.click("They hear me: options");
    assert!(ui.find("API key").is_some());
    for absent in [
        ui.t.output_device,
        ui.t.microphone,
        ui.t.original_on,
        ui.t.voice_on,
    ] {
        assert!(ui.find(absent).is_none(), "{absent}");
    }
    ui.refresh(samples::stopped());
    assert!(ui.find(ui.t.microphone).is_some());
}

#[test]
fn the_same_key_is_not_added_twice_at_once() {
    let mut view = samples::settings();
    let working = crate::presenter::KeyResult::Working;
    view.key_results.insert("mine".into(), working);
    let ui = Ui::new(view);
    ui.click("Settings");
    ui.click("Name of the key");
    ui.type_in("mine");
    ui.click("Paste the key here");
    ui.type_in("value");
    ui.press(Key::Return);
    assert_eq!(ui.sent(), [""; 0]);
}

#[test]
fn the_original_is_switched_on_and_off() {
    let ui = Ui::new(samples::running());
    ui.click("I hear: options");
    assert!(ui.find(ui.t.original_volume).is_some());
    ui.click(ui.t.original_on);
    assert_eq!(ui.sent(), [edit("listen", "PlayOriginal(false)")]);
    let switch = ui.get(ui.t.original_on);
    assert_eq!(switch.accessible_checked(), Some(true), "not done yet");
    let mut view = samples::running();
    view.rows[0].original = Original::Off;
    ui.refresh(view);
    assert!(ui.find(ui.t.original_volume).is_none());
    ui.click(ui.t.original_on);
    assert_eq!(ui.sent(), [edit("listen", "PlayOriginal(true)")]);
}

#[test]
fn the_main_page_works_with_the_keyboard_alone() {
    let ui = Ui::new(samples::stopped());
    let mut seen = Vec::new();
    // The button, the profile, the settings, then the first row.
    for key in [" ", "", "", "\n", "", " "] {
        ui.press(Key::Tab);
        if !key.is_empty() {
            ui.press(key);
        }
        seen.extend(ui.sent());
    }
    assert_eq!(seen, ["Start".to_owned(), edit("listen", "Enabled(false)")]);
    assert!(ui.find("API key").is_some(), "the options are open");
}
