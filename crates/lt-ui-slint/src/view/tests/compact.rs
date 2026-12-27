//! One line per row, option, key and field.

use super::*;
use crate::presenter::{Cause, RowState};

/// The most a line of a form takes, with its padding.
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

/// The main page as narrow as it can be, and wide.
const SIZES: [(f32, f32); 2] = [(336.0, 600.0), (900.0, 640.0)];

fn rows(ui: &Ui) -> Vec<ElementHandle> {
    ElementQuery::from_root(&ui.w)
        .match_inherits("RowCard")
        .find_all()
}

fn bottom(e: &ElementHandle) -> f32 {
    e.absolute_position().y + e.size().height
}

fn route(ui: &Ui, route: &str) -> ElementHandle {
    ui.get(&format!("{}: {route}", ui.t.route))
}

#[test]
fn a_working_row_is_a_line_of_controls_and_its_route() {
    let ui = Ui::new(samples::mockup(true));
    for (width, height) in SIZES {
        size(&ui, width, height);
        let rows = rows(&ui);
        assert_eq!(rows.len(), 3);
        for (row, name) in rows.iter().zip(["video-in", "I hear", "They hear me"]) {
            // One more line where Roboto is missing and the route does not fit.
            let most = if width < 400.0 { 82.0 } else { 66.0 };
            assert!(row.size().height <= most, "{name}: {}", row.size().height);
            let caption = ui.get(name);
            let mut end = right(&caption);
            for control in ["translate into", "on or off"] {
                let control = ui.get(&format!("{name}: {control}"));
                assert!((middle(&control) - middle(&caption)).abs() < 1.0, "{name}");
                assert!(control.absolute_position().x >= end, "{name}");
                end = right(&control);
            }
            assert!(end <= right(row), "{name}");
        }
        let add = ui.get(ui.t.add_translation).absolute_position().y;
        assert!(bottom(&rows[2]) <= add, "{width}: {add}");
    }
}

#[test]
fn the_route_stays_while_translating_and_the_phrase_is_in_the_options() {
    let ui = Ui::new(working());
    size(&ui, 336.0, 600.0);
    for (name, text) in [
        ("I hear", "LT · App sound → WH-1000XM5"),
        ("TV", "LT · TV → System output"),
    ] {
        let (caption, route) = (ui.get(name), route(&ui, text));
        assert!(route.absolute_position().y >= bottom(&caption), "{name}");
        let [a, b] = [&caption, &route].map(|e| e.absolute_position().x);
        assert!((a - b).abs() < 0.5, "{name}: {a} {b}");
    }
    let phrase = format!("Last phrase: {PHRASE}");
    assert!(ui.find(&phrase).is_none());
    ui.click("I hear: options");
    assert!(ui.find(&phrase).is_some());
}

#[test]
fn the_caption_the_route_and_done_open_and_close_the_options() {
    let ui = Ui::new(working());
    size(&ui, 336.0, 600.0);
    let open = |ui: &Ui| ui.find(ui.t.key).is_some();
    let click = |e: ElementHandle| {
        e.mock_single_click(PointerEventButton::Left);
        mock_elapsed_time(Duration::from_millis(300));
    };
    click(ui.get("I hear"));
    assert!(open(&ui));
    click(route(&ui, "LT · App sound → WH-1000XM5"));
    assert!(!open(&ui));
    ui.click("TV: options");
    assert!(open(&ui));
    assert_eq!(
        ui.get("TV: options").accessible_expanded(),
        Some(true),
        "read aloud"
    );
    ui.click(ui.t.done);
    assert!(!open(&ui));
    assert_eq!(ui.sent(), [""; 0]);
}

#[test]
fn the_usual_states_are_icons_that_say_what_they_mean() {
    let mut idle = samples::running();
    let states = [RowState::Off, RowState::Stopped, RowState::Starting];
    for (row, state) in idle.rows.iter_mut().zip(states) {
        row.state = state;
    }
    let ui = Ui::new(samples::running());
    let words = |row: &ElementHandle, state: &str| {
        ElementQuery::from_root(&ui.w)
            .match_accessible_role(AccessibleRole::Text)
            .match_accessible_label(state)
            .find_all()
            .iter()
            .any(|text| {
                let y = text.absolute_position().y;
                y >= row.absolute_position().y && y < bottom(row)
            })
    };
    let tooltips = || {
        let tooltips = ElementQuery::from_root(&ui.w).match_type_name("StyledText");
        tooltips.find_all().len()
    };
    let t = ui.t;
    let check = |state: &str, row: ElementHandle| {
        let icon = ElementQuery::from_root(&ui.w)
            .match_accessible_role(AccessibleRole::Image)
            .match_accessible_label(state)
            .find_first()
            .unwrap_or_else(|| panic!("{state}"));
        assert!(icon.size().width <= 20.0, "{state}");
        let at = icon.absolute_position();
        assert!(at.y > row.absolute_position().y && at.y < bottom(&row));
        assert!(!words(&row, state), "{state}");
        let position = LogicalPosition::new(at.x + 9.0, at.y + 9.0);
        let window = ui.w.window();
        window.dispatch_event(WindowEvent::PointerMoved { position });
        mock_elapsed_time(Duration::from_secs(2));
        assert_eq!(tooltips(), 1, "{state}");
        window.dispatch_event(WindowEvent::PointerExited);
        mock_elapsed_time(Duration::from_secs(2));
        assert_eq!(tooltips(), 0, "{state}");
    };
    let running = [
        t.state_translating,
        t.state_waiting,
        t.state_nothing_connected,
    ];
    for (state, row) in running.into_iter().zip(rows(&ui)) {
        check(state, row);
    }
    ui.refresh(idle);
    let idle = [t.state_off, t.state_stopped, t.state_starting];
    for (state, row) in idle.into_iter().zip(rows(&ui)) {
        check(state, row);
    }
    let mut view = samples::running();
    view.rows[0].state = RowState::Reconnecting;
    ui.refresh(view);
    assert!(words(&rows(&ui)[0], t.state_reconnecting));
}

#[test]
fn long_names_take_more_lines_and_cover_nothing() {
    let view = samples::long_names();
    let name = "The television in the living room";
    let ui = Ui::new(view);
    size(&ui, 336.0, 700.0);
    let caption = ui.get(name);
    let language = ui.get(&format!("{name}: translate into"));
    assert!(right(&caption) <= language.absolute_position().x);
    let routes = [
        "LT · App sound → Built-in Audio Digital Stereo (HDMI 2) of the monitor",
        "Logitech_BRIO_Ultra_HD_Webcam_With_A_Very_Long_Name → LT · Translated mic",
        "LT · TV → System output",
    ];
    let rows = rows(&ui);
    for (row, text) in rows.iter().zip(routes) {
        let route = route(&ui, text);
        assert!(right(row) <= 336.0, "{text}: {}", right(row));
        assert!(right(&route) <= right(row), "{text}");
        assert!(bottom(&route) <= bottom(row), "{text}");
    }
    assert!(route(&ui, routes[2]).absolute_position().y >= bottom(&caption));
    for pair in rows.windows(2) {
        assert!(bottom(&pair[0]) <= pair[1].absolute_position().y + 0.5);
    }
}

#[test]
fn only_a_row_in_trouble_takes_more_lines() {
    let mut view = working();
    view.rows[2].state = RowState::WaitingForSpeech;
    let ui = Ui::new(view.clone());
    size(&ui, 336.0, 600.0);
    let usual = rows(&ui)[1].size().height;
    view.rows[0].state = RowState::Failed(Cause::KeyRejected);
    ui.refresh(view);
    let rows = rows(&ui);
    let above = bottom(&route(&ui, "LT · App sound → WH-1000XM5"));
    for below in [
        ui.t.state_key_rejected,
        ui.t.hint_key_rejected,
        ui.t.open_keys,
    ] {
        let below = ui.get(below);
        assert!(below.absolute_position().y >= above);
        assert!(bottom(&below) <= bottom(&rows[0]));
        assert!(right(&below) <= right(&rows[0]));
    }
    assert!((rows[1].size().height - usual).abs() < 0.5);
}

#[test]
fn every_option_of_a_row_is_one_line() {
    let ui = Ui::new(working());
    size(&ui, 336.0, 700.0);
    ui.click("I hear: options");
    assert_column(&ui, &[ui.t.output_device, ui.t.key]);
    let slider = ui.get(ui.t.original_volume);
    let switch = ui.get(ui.t.original_on);
    assert!((middle(&slider) - middle(&switch)).abs() < 1.0);
    let step = middle(&slider) - middle(&ui.get(ui.t.key));
    assert!(step > 0.0 && step <= LINE, "{step}");
    assert!(right(&slider) <= switch.absolute_position().x);
    assert_eq!(ui.value(ui.t.key), "paid (paid key)");
}

#[test]
fn a_long_phrase_scrolls_and_moves_nothing() {
    let long = [PHRASE; 6].join(" ");
    let mut view = working();
    let phrase = |text: &str| RowState::Translating {
        phrase: Some(text.into()),
    };
    view.rows[0].state = phrase(PHRASE);
    let ui = Ui::new(view.clone());
    size(&ui, 336.0, 700.0);
    ui.click("I hear: options");
    let key = || ui.get(ui.t.key).absolute_position().y;
    let (before, short) = (key(), ui.get(&format!("Last phrase: {PHRASE}")));
    let short = short.size().height;
    view.rows[0].state = phrase(&long);
    ui.refresh(view);
    let shown = ui.get(&format!("Last phrase: {long}"));
    assert!((key() - before).abs() < 0.5);
    assert!(right(&shown) <= right(&rows(&ui)[0]));
    assert!(shown.size().height >= 2.0 * short, "all of it is there");
    let top = shown.absolute_position().y;
    let at = shown.absolute_position();
    ui.w.window().dispatch_event(WindowEvent::PointerScrolled {
        position: LogicalPosition::new(at.x + 20.0, at.y + 10.0),
        delta_x: 0.0,
        delta_y: -30.0,
    });
    mock_elapsed_time(Duration::from_millis(300));
    assert!(shown.absolute_position().y < top);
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
