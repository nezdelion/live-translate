//! The list of languages: search, keys and the mouse.

use slint::Model;

use super::*;

const LABEL: &str = "TV: translate into";
const NONE: [String; 0] = [];

fn shown(ui: &Ui) -> Vec<String> {
    ElementQuery::from_root(&ui.w)
        .match_accessible_role(AccessibleRole::ListItem)
        .find_all()
        .iter()
        .map(|item| item.accessible_label().unwrap_or_default().into())
        .collect()
}

fn language(code: &str) -> [String; 1] {
    [edit("listen_2", &format!("Language({code:?})"))]
}

fn open() -> Ui {
    let ui = Ui::new(samples::running());
    ui.click(LABEL);
    ui
}

#[test]
fn typing_leaves_the_languages_that_match() {
    let ui = open();
    let all = shown(&ui);
    assert!(all.len() > 3, "{all:?}");
    ui.type_in("GER");
    assert_eq!(shown(&ui), ["German"]);
    ui.press(Key::Return);
    assert_eq!(ui.sent(), language("de"));
    assert_eq!(shown(&ui), NONE, "the list is closed");
    ui.click(LABEL);
    assert_eq!(shown(&ui), all, "the search starts anew");
}

#[test]
fn nothing_is_picked_when_nothing_matches() {
    let ui = open();
    ui.type_in("zzz");
    assert_eq!(shown(&ui), NONE);
    assert!(ui.find(ui.t.nothing_found).is_some());
    ui.press(Key::Return);
    ui.press(Key::Escape);
    assert!(ui.find(ui.t.nothing_found).is_none());
    assert_eq!(ui.sent(), NONE);
}

#[test]
fn a_language_is_picked_with_the_mouse() {
    let ui = open();
    ui.click("English");
    assert_eq!(ui.sent(), language("en"));
    assert_eq!(shown(&ui), NONE);
}

#[test]
fn the_arrows_only_move_the_mark() {
    let ui = open();
    let marked = || {
        let items = ElementQuery::from_root(&ui.w)
            .match_accessible_role(AccessibleRole::ListItem)
            .find_all();
        let item = items
            .iter()
            .find(|i| i.accessible_item_selected() == Some(true));
        item.unwrap().accessible_label().unwrap()
    };
    assert_eq!(marked(), "Russian");
    ui.press(Key::UpArrow);
    assert_eq!(marked(), "German");
    ui.press(Key::Escape);
    assert_eq!(ui.sent(), NONE);
    assert_eq!(shown(&ui), NONE, "the list is closed");
    ui.click(LABEL);
    assert_eq!(marked(), "Russian");
}

#[test]
fn the_search_ignores_case_and_yo_and_puts_the_beginnings_first() {
    let names = ["Белорусский", "Ёлочный", "Русский"].map(SharedString::from);
    let names = slint::ModelRc::from(names);
    let find = |typed| -> Vec<i32> { choices::find(&names, typed).iter().collect() };
    assert_eq!(find("рус"), [2, 0]);
    assert_eq!(find(" елоч"), [1]);
    assert_eq!(find(""), [0, 1, 2]);
}

#[test]
fn the_list_fits_the_smallest_window() {
    let ui = Ui::new(samples::running());
    ui.w.window()
        .set_size(slint::LogicalSize::new(640.0, 480.0));
    mock_elapsed_time(Duration::from_millis(300));
    ui.click(LABEL);
    let field = ui.get(ui.t.find_language);
    assert!(field.absolute_position().y >= 0.0);
    assert!(field.absolute_position().x + field.size().width <= 640.0);
    let last = ui.get("Russian");
    assert!(last.absolute_position().y + last.size().height <= 480.0);
}

#[test]
fn a_long_list_opens_at_the_language_and_follows_the_arrows() {
    let mut view = samples::running();
    view.rows[2].languages = samples::many_languages();
    view.rows[2].language = "l30".into();
    let ui = Ui::new(view);
    ui.click(LABEL);
    let field = ui.get(ui.t.find_language);
    let top = field.absolute_position().y + field.size().height;
    let assert_visible = |name: &str| {
        let y = ui.get(name).absolute_position().y;
        assert!(y >= top && y <= top + 220.0, "{name}: {y} {top}");
    };
    assert_visible("Language 30");
    for _ in 0..9 {
        ui.press(Key::DownArrow);
    }
    assert_visible("Language 39");
    for _ in 0..20 {
        ui.press(Key::UpArrow);
    }
    assert_visible("Language 19");
}
