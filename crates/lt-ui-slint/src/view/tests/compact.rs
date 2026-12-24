//! One line per row, option, key and field.

use super::*;
use crate::presenter::{Caption, Cause, RowState};

/// The most a line takes, with its padding.
const LINE: f32 = 48.0;
const PHRASE: &str = "Добрый день, давайте начнём с планов на неделю.";

fn size(ui: &Ui, width: f32, height: f32) {
    ui.w.window()
        .set_size(slint::LogicalSize::new(width, height));
    mock_elapsed_time(Duration::from_millis(300));
}

fn middle(e: &ElementHandle) -> f32 {
    e.absolute_position().y + e.size().height / 2.0
}

fn right(e: &ElementHandle) -> f32 {
    e.absolute_position().x + e.size().width
}

fn cards(ui: &Ui) -> Vec<ElementHandle> {
    ElementQuery::from_root(&ui.w)
        .match_inherits("Card")
        .find_all()
}

/// Whether the controls are lines of one column, in this order.
fn assert_column(ui: &Ui, labels: &[&str]) {
    let controls: Vec<_> = labels.iter().map(|label| ui.get(label)).collect();
    for (pair, labels) in controls.windows(2).zip(labels.windows(2)) {
        let step = middle(&pair[1]) - middle(&pair[0]);
        assert!(step > 0.0 && step <= LINE, "{labels:?}: {step}");
        let [a, b] = [&pair[0], &pair[1]].map(|e| e.absolute_position().x);
        assert!((a - b).abs() < 0.5, "{labels:?}: {a} {b}");
    }
}

fn working() -> View {
    let mut view = samples::running();
    view.rows[2].state = RowState::WaitingForSpeech;
    view
}

#[test]
fn a_working_row_is_one_line() {
    let ui = Ui::new(working());
    for (width, height) in [(900.0, 640.0), (640.0, 480.0)] {
        size(&ui, width, height);
        let cards = cards(&ui);
        assert_eq!(cards.len(), 3);
        for (card, name) in cards.iter().zip(["I hear", "They hear me", "TV"]) {
            assert!(card.size().height <= LINE, "{name}: {}", card.size().height);
            for control in ["on or off", "translate into", "options"] {
                let control = ui.get(&format!("{name}: {control}"));
                assert!((middle(&control) - middle(card)).abs() < 1.0, "{name}");
                assert!(right(&control) <= right(card), "{name}");
            }
        }
        let add = ui.get(ui.t.add_translation).absolute_position().y;
        let last = cards[2].absolute_position().y + cards[2].size().height;
        assert!(last <= add, "{width}: {last} {add}");
    }
}

#[test]
fn a_row_shows_the_phrase_or_the_route() {
    let ui = Ui::new(working());
    let card = &cards(&ui)[0];
    let phrase = ui.get(PHRASE);
    assert!((middle(&phrase) - middle(card)).abs() < 1.0);
    assert!(ui.find("LT · App sound → WH-1000XM5").is_none());
    let route = ui.get("LT · TV → System output");
    assert!((middle(&route) - middle(&cards(&ui)[2])).abs() < 1.0);
}

#[test]
fn the_usual_states_are_icons_that_say_what_they_mean() {
    let mut idle = samples::running();
    let states = [RowState::Off, RowState::Stopped, RowState::Starting];
    for (row, state) in idle.rows.iter_mut().zip(states) {
        row.state = state;
    }
    let ui = Ui::new(samples::running());
    let words = |state: &str| {
        ElementQuery::from_root(&ui.w)
            .match_accessible_role(AccessibleRole::Text)
            .match_accessible_label(state)
            .find_first()
            .is_some()
    };
    let tooltips = || {
        let tooltips = ElementQuery::from_root(&ui.w).match_type_name("StyledText");
        tooltips.find_all().len()
    };
    let t = ui.t;
    let running = [
        t.state_translating,
        t.state_waiting,
        t.state_nothing_connected,
    ];
    let check = |state: &str, card: ElementHandle| {
        let icon = ui.get(state);
        assert_eq!(icon.accessible_role(), Some(AccessibleRole::Image));
        assert!(icon.size().width <= 20.0, "{state}");
        assert!(icon.absolute_position().y < card.absolute_position().y + LINE);
        assert!(icon.absolute_position().y > card.absolute_position().y);
        assert!(!words(state), "{state}");
        let at = icon.absolute_position();
        let position = LogicalPosition::new(at.x + 9.0, at.y + 9.0);
        let window = ui.w.window();
        window.dispatch_event(WindowEvent::PointerMoved { position });
        mock_elapsed_time(Duration::from_secs(2));
        assert_eq!(tooltips(), 1, "{state}");
        window.dispatch_event(WindowEvent::PointerExited);
        mock_elapsed_time(Duration::from_secs(2));
        assert_eq!(tooltips(), 0, "{state}");
    };
    for (state, card) in running.into_iter().zip(cards(&ui)) {
        check(state, card);
    }
    ui.refresh(idle);
    let idle = [t.state_off, t.state_stopped, t.state_starting];
    for (state, card) in idle.into_iter().zip(cards(&ui)) {
        check(state, card);
    }
    let mut view = samples::running();
    view.rows[0].state = RowState::Reconnecting;
    ui.refresh(view);
    assert!(words(t.state_reconnecting));
}

#[test]
fn phrases_and_routes_start_in_one_column() {
    let mut view = working();
    view.rows[1].state = RowState::NoAnswer {
        original_plays: true,
    };
    view.rows[2].state = RowState::Stopped;
    view.rows[2].caption = Caption::Named("The television in the living room".into());
    let ui = Ui::new(view);
    for (width, height) in [(900.0, 640.0), (640.0, 480.0)] {
        size(&ui, width, height);
        let texts = [
            PHRASE,
            "Logitech BRIO Analog Stereo → LT · Translated mic",
            "LT · TV → System output",
        ];
        let texts = texts.map(|text| ui.get(text));
        for text in &texts {
            let [a, b] = [&texts[0], text].map(|e| e.absolute_position().x);
            assert!((a - b).abs() < 0.5, "{width}: {a} {b}");
            assert!(text.size().width >= 60.0, "{width}: {}", text.size().width);
        }
    }
}

#[test]
fn only_a_row_in_trouble_takes_more_lines() {
    let mut view = working();
    view.rows[0].state = RowState::Failed(Cause::KeyRejected);
    let ui = Ui::new(view);
    let cards = cards(&ui);
    let switch = ui.get("I hear: on or off");
    for below in [ui.t.hint_key_rejected, ui.t.open_keys] {
        let below = ui.get(below);
        assert!(below.absolute_position().y >= switch.absolute_position().y + switch.size().height);
        assert!(middle(&below) < cards[0].absolute_position().y + cards[0].size().height);
    }
    assert!(cards[0].size().height <= 2.0 * LINE);
    assert!(cards[1].size().height <= LINE);
}

#[test]
fn every_option_of_a_row_is_one_line() {
    let ui = Ui::new(working());
    ui.click("I hear: options");
    assert_column(&ui, &[ui.t.play_into, ui.t.key, ui.t.original_volume]);
    assert!(
        ui.find("Sound path: LT · App sound → WH-1000XM5").is_some(),
        "read aloud with what it is"
    );
    assert_eq!(ui.value(ui.t.key), "paid (paid key)");
}

#[test]
fn a_long_phrase_is_shown_in_full_in_the_options() {
    let long = [PHRASE; 6].join(" ");
    let mut view = working();
    let phrase = |text: &str| RowState::Translating {
        phrase: Some(text.into()),
    };
    view.rows[0].state = phrase(&long);
    let ui = Ui::new(view.clone());
    size(&ui, 640.0, 480.0);
    assert!(cards(&ui)[0].size().height <= LINE);
    ui.click("I hear: options");
    let shown = ui.get(&format!("Last phrase: {long}"));
    let height = shown.size().height;
    assert!(right(&shown) <= right(&cards(&ui)[0]));
    view.rows[0].state = phrase(PHRASE);
    ui.refresh(view);
    let short = ui.get(&format!("Last phrase: {PHRASE}")).size().height;
    assert!(height >= 3.0 * short, "{height} {short}");
}

#[test]
fn every_key_and_profile_is_one_line() {
    let mut view = samples::settings();
    view.key_results.clear();
    let ui = Ui::new(view);
    ui.click("Settings");
    assert_column(&ui, &["Check key paid", "Check key free"]);
    assert_column(&ui, &["Delete profile main", "Delete profile work"]);
}

#[test]
fn every_field_is_one_line() {
    let ui = Ui::new(samples::without_voice());
    ui.click(ui.t.add_translation);
    assert_column(&ui, &[ui.t.app_name, ui.t.language, ui.t.play_into]);
    ui.refresh(samples::wizard(Step::Languages));
    assert_column(&ui, &[ui.t.their_language, ui.t.microphone]);
}

#[test]
fn a_long_name_does_not_hide_what_is_wrong_with_the_key() {
    let mut view = samples::settings();
    view.key_results.clear();
    let ui = Ui::new(view.clone());
    ui.click("Settings");
    size(&ui, 640.0, 480.0);
    let status = "Free key, needs your permission";
    let whole = ui.get(status).size().width;
    view.keys[2].name = "the-key-of-my-second-google-account".into();
    ui.refresh(view);
    let remove = ui.get("Remove key the-key-of-my-second-google-account");
    assert!((ui.get(status).size().width - whole).abs() < 0.5);
    assert!((middle(&ui.get(status)) - middle(&remove)).abs() < 1.0);
    assert!(right(&remove) <= right(&cards(&ui)[0]));
}

#[test]
fn both_things_to_translate_fit_the_smallest_window() {
    let ui = Ui::new(samples::without_voice());
    size(&ui, 640.0, 480.0);
    ui.click(ui.t.add_translation);
    let voice = ui.get(ui.t.my_voice);
    assert!(right(&voice) <= 640.0 - 16.0, "{}", right(&voice));
}
