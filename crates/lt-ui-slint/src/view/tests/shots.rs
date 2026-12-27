//! Pictures of every screen, for a person to look at.

use std::path::Path;
use std::rc::Rc;

use slint::language::ColorScheme;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, PlatformError, WindowAdapter};

use super::samples;
use super::*;
use crate::presenter::{Addition, KeyChoice, KeyVerdict, LtDevice, Step};
use crate::view::ui::Palette;

struct Offscreen;

impl Platform for Offscreen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

/// Name, height or 0 for the one the main page needs, view, and what is done in the window
/// before the picture.
type Shot = (&'static str, u32, View, fn(&Screen));

fn long_languages() -> View {
    let mut view = samples::running();
    view.rows[1].languages = samples::many_languages();
    view.rows[1].language = "l30".into();
    view.rows[0].language = "zh-Hans".into();
    view
}

fn open_language(s: &Screen, typed: &str) {
    let w = s.window.unwrap();
    let label = fill(s.texts.row_language, s.texts.they_hear_me);
    for list in ElementHandle::find_by_accessible_label(&w, &label) {
        list.invoke_accessible_expand_action();
    }
    slint::platform::update_timers_and_animations();
    if typed.is_empty() {
        return;
    }
    for field in ElementHandle::find_by_accessible_label(&w, s.texts.find_language) {
        field.set_accessible_value(typed);
    }
}

#[allow(clippy::too_many_lines)]
fn main_window() -> Vec<Shot> {
    let added = LtDevice {
        description: "LT · TV".into(),
        kind: lt_engine::config::DeviceKind::Speaker,
    };
    let stay = |_: &Screen| {};
    let add = |s: &Screen| s.open(Page::Add);
    let expand = |s: &Screen| s.change(|l| l.open_row = Some("listen_2".into()));
    let loaded = View {
        loaded: true,
        ..View::default()
    };
    let refused = View {
        problem: Some(Problem::Start(samples::refused())),
        ..samples::stopped()
    };
    let by_hand = View {
        manual_setup: true,
        commands: lt_engine::MANUAL_SETUP.map(Into::into).into(),
        ..loaded.clone()
    };
    vec![
        ("mockup-list", 0, samples::mockup(false), stay),
        ("mockup-running", 0, samples::mockup(true), expand),
        ("main-running", 0, samples::running(), stay),
        ("main-stopped", 0, samples::stopped(), stay),
        ("main-row-error", 0, samples::failed(), stay),
        ("main-voice-warning", 0, samples::voice(), stay),
        ("main-long-names", 0, samples::long_names(), stay),
        ("main-smallest", 240, samples::voice(), stay),
        ("main-problem", 0, refused, stay),
        ("main-nothing-set-up", 0, loaded, stay),
        ("main-by-hand", 0, by_hand, stay),
        ("row-menu", 0, samples::running(), |s| {
            s.change(|l| l.open_row = Some("listen".into()));
        }),
        ("row-menu-off", 0, samples::running(), |s| {
            s.change(|l| l.view.rows[0].original = Original::Off);
            s.change(|l| l.open_row = Some("listen".into()));
        }),
        ("row-tooltip", 0, samples::running(), |s| {
            let window = s.window.unwrap();
            slint::platform::update_timers_and_animations();
            let position = LogicalPosition::new(44.0, 80.0);
            for _ in 0..2 {
                let window = window.window();
                window.dispatch_event(WindowEvent::PointerMoved { position });
                std::thread::sleep(Duration::from_millis(1200));
                slint::platform::update_timers_and_animations();
            }
        }),
        ("row-language", 0, long_languages(), |s| {
            open_language(s, "");
        }),
        ("row-language-found", 0, long_languages(), |s| {
            open_language(s, "1");
        }),
        ("row-device", 0, samples::running(), |s| {
            s.change(|l| l.open_row = Some("listen".into()));
            let w = s.window.unwrap();
            fit(&w);
            slint::platform::update_timers_and_animations();
            for list in ElementHandle::find_by_accessible_label(&w, s.texts.output_device) {
                list.invoke_accessible_expand_action();
            }
        }),
        ("row-saving", 0, samples::running(), |s| {
            s.change(|l| l.view.rows[1].saving = true);
        }),
        ("row-menu-voice", 0, samples::running(), |s| {
            s.change(|l| l.open_row = Some("speak".into()));
        }),
        ("row-remove", 0, samples::running(), |s| {
            s.window
                .unwrap()
                .global::<super::super::ui::MainState>()
                .invoke_remove("listen_2".into());
        }),
        ("connect", 640, samples::running(), |s| {
            s.open(Page::Connect);
        }),
        ("add", 640, samples::without_voice(), add),
        ("add-voice", 640, samples::without_voice(), |s| {
            s.open(Page::Add);
            s.window
                .unwrap()
                .global::<super::super::ui::AddState>()
                .invoke_pick_voice(true);
        }),
        (
            "add-refused",
            640,
            View {
                addition: Addition::Refused(samples::refused()),
                ..samples::without_voice()
            },
            stay,
        ),
        (
            "add-done",
            640,
            View {
                addition: Addition::Added(added),
                ..samples::running()
            },
            stay,
        ),
    ]
}

fn wizard_and_settings() -> Vec<Shot> {
    let stay = |_: &Screen| {};
    let settings = |s: &Screen| s.open(Page::Settings);
    let key = |key| {
        samples::with_wizard(samples::wizard(Step::Key), |w| {
            w.can_continue =
                matches!(&key, KeyChoice::Key { check, .. } if check.verdict == KeyVerdict::Works);
            w.tier = w.tier.filter(|_| key != KeyChoice::None);
            w.key = key;
        })
    };
    vec![
        ("wizard-1-name", 640, samples::wizard(Step::Name), stay),
        ("wizard-2-key", 640, samples::wizard(Step::Key), stay),
        ("wizard-2-key-none", 640, key(KeyChoice::None), |s| {
            let w = s.window.unwrap();
            for field in ElementHandle::find_by_accessible_label(&w, s.texts.paste_key) {
                field.set_accessible_value("a key");
            }
        }),
        (
            "wizard-2-key-address",
            640,
            key(samples::chosen(samples::not_approved())),
            stay,
        ),
        (
            "wizard-3-languages",
            640,
            samples::wizard(Step::Languages),
            stay,
        ),
        ("wizard-4-output", 640, samples::wizard(Step::Output), stay),
        (
            "wizard-4-output-failed",
            640,
            samples::with_wizard(samples::wizard(Step::Output), |w| {
                w.error = Some(samples::refused());
            }),
            stay,
        ),
        ("wizard-5-finish", 640, samples::wizard(Step::Finish), stay),
        (
            "wizard-2-key-goes-to",
            640,
            samples::with_changed_address(key(KeyChoice::None)),
            stay,
        ),
        (
            "wizard-4-output-during-run",
            640,
            samples::setup_during_run(),
            stay,
        ),
        ("settings", 1100, samples::settings(), settings),
        (
            "settings-goes-to",
            1100,
            samples::with_changed_address(samples::settings()),
            |s| {
                s.open(Page::Settings);
                s.change(|l| l.replacing = Some("free".into()));
            },
        ),
        ("settings-voice-warning", 640, samples::voice(), settings),
        ("settings-smallest", 480, samples::settings(), settings),
    ]
}

/// Binary PPM.
fn write(path: &Path, picture: &slint::SharedPixelBuffer<slint::Rgba8Pixel>) {
    let mut out = format!("P6\n{} {}\n255\n", picture.width(), picture.height()).into_bytes();
    for pixel in picture.as_slice() {
        out.extend([pixel.r, pixel.g, pixel.b]);
    }
    std::fs::write(path, out).unwrap();
}

/// The size the app gives the main page.
fn fit(w: &AppWindow) {
    if w.window().size().height == 0 {
        w.window().set_size(slint::LogicalSize::new(336.0, 330.0));
    }
    // The page tells its height when it changes.
    for _ in 0..3 {
        // What has just opened is made only when it is drawn.
        w.window().take_snapshot().unwrap();
        slint::platform::update_timers_and_animations();
        let height = w.get_whole_height();
        w.window()
            .set_size(slint::LogicalSize::new(336.0, height.ceil()));
    }
}

/// `LT_UI_SHOTS=<dir> cargo test -p lt-ui-slint --lib shots -- --ignored`, only the names that
/// contain `$LT_UI_SHOT` if it is set, at the scale of `$LT_UI_SCALE`.
#[test]
#[ignore = "writes pictures into $LT_UI_SHOTS"]
fn every_screen() {
    let dir = std::env::var_os("LT_UI_SHOTS").expect("LT_UI_SHOTS");
    let only = std::env::var("LT_UI_SHOT").unwrap_or_default();
    let scale = std::env::var("LT_UI_SCALE").map_or(1.0, |scale| scale.parse().unwrap());
    std::fs::create_dir_all(&dir).unwrap();
    slint::platform::set_platform(Box::new(Offscreen)).unwrap();
    for language in ["en", "ru"] {
        for (scheme, theme) in [(ColorScheme::Light, "light"), (ColorScheme::Dark, "dark")] {
            let shots = [main_window(), wizard_and_settings()].concat();
            for (name, height, view, prepare) in shots {
                if !name.contains(&only) {
                    continue;
                }
                let w = AppWindow::new().unwrap();
                w.window().dispatch_event(WindowEvent::ScaleFactorChanged {
                    scale_factor: scale,
                });
                w.global::<Palette>().set_color_scheme(scheme);
                let screen = Screen::new(&w, Texts::of(Some(language)), |_| {});
                screen.show(view);
                match height {
                    0 => fit(&w),
                    240 => w.window().set_size(slint::LogicalSize::new(336.0, 240.0)),
                    _ => w
                        .window()
                        .set_size(slint::LogicalSize::new(640.0, height as f32)),
                }
                w.show().unwrap();
                prepare(&screen);
                if height == 0 {
                    fit(&w);
                }
                // Handlers of changes, then the picture.
                slint::platform::update_timers_and_animations();
                let picture = w.window().take_snapshot().unwrap();
                let file = format!("{name}-{language}-{theme}.ppm");
                write(&Path::new(&dir).join(file), &picture);
            }
        }
    }
}
