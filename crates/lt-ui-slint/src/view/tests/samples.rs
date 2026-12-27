//! Views of the presenter to show.

use lt_engine::api::{ApiError, KeyInfo};
use lt_engine::config::{DeviceKind, Tier};
use lt_engine::ports::{Endpoint, EndpointKind};
use lt_engine::provider::{Language, ProviderError, ProviderErrorKind};

use crate::presenter::{
    Caption, Cause, Control, Finish, KeyCheck, KeyChoice, KeyResult, KeyUser, KeyVerdict, LtDevice,
    NewRowOptions, Original, Row, RowDevice, RowState, Settings, Step, View, Wizard,
};
use crate::tray::Icon;

pub const MICROPHONE: &str = "Logitech BRIO Analog Stereo";
pub const HEADPHONES: &str = "WH-1000XM5";

/// Codes `l10` to `l59`.
pub fn many_languages() -> Vec<Language> {
    let language = |i| Language {
        code: format!("l{i}"),
        name: format!("Language {i}"),
    };
    (10..60).map(language).collect()
}

fn languages() -> Vec<Language> {
    [
        ("en", "English"),
        ("de", "German"),
        ("ru", "Russian"),
        ("es", "Spanish"),
    ]
    .map(|(code, name)| Language {
        code: code.into(),
        name: name.into(),
    })
    .into()
}

fn endpoint(name: &str, description: &str, kind: EndpointKind) -> Endpoint {
    Endpoint {
        name: name.into(),
        description: description.into(),
        kind,
        managed: None,
    }
}

pub fn key(name: &str, tier: Tier) -> KeyInfo {
    KeyInfo {
        name: name.into(),
        provider: "gemini".into(),
        tier,
        env_var: None,
        value: Ok(Some((lt_engine::ports::Origin::SecretStore, 39))),
        approved: true,
        warning: None,
    }
}

fn row(id: &str, caption: Caption, language: &str, lt: &str, state: RowState) -> Row {
    Row {
        id: id.into(),
        caption,
        from: Some(lt.into()),
        to: None,
        language: language.into(),
        languages: languages(),
        key: "paid".into(),
        key_empty: false,
        enabled: true,
        state,
        device: RowDevice::Output(None),
        lt_device: Some(LtDevice {
            description: lt.into(),
            kind: DeviceKind::Speaker,
        }),
        original: Original::On { volume: 0.15 },
        saving: false,
        refused: None,
        original_problem: None,
    }
}

/// A call and a TV, translated now.
pub fn running() -> View {
    let phrase = Some("Добрый день, давайте начнём с планов на неделю.".into());
    let hear = Row {
        to: Some(HEADPHONES.into()),
        device: RowDevice::Output(Some("bluez".into())),
        ..row(
            "listen",
            Caption::IHear,
            "ru",
            "LT · App sound",
            RowState::Translating { phrase },
        )
    };
    let mic = "LT · Translated mic";
    let speak = Row {
        from: Some(MICROPHONE.into()),
        to: Some(mic.into()),
        device: RowDevice::Microphone("brio".into()),
        key: "free".into(),
        lt_device: Some(LtDevice {
            description: mic.into(),
            kind: DeviceKind::Mic,
        }),
        original: Original::Off,
        ..row(
            "speak",
            Caption::TheyHearMe,
            "en",
            mic,
            RowState::WaitingForSpeech,
        )
    };
    let tv = Caption::Named("TV".into());
    let tv = row("listen_2", tv, "ru", "LT · TV", RowState::NothingConnected);
    View {
        loaded: true,
        profiles: vec!["main".into(), "work".into()],
        profile: Some("main".into()),
        rows: vec![hear, speak, tv],
        control: Control::Stop,
        microphone_in_use: true,
        cost_usd: Some(0.423),
        icon: Icon::Working,
        keys: vec![key("paid", Tier::Paid), key("free", Tier::Free)],
        outputs: vec![
            endpoint(
                "speakers",
                "Built-in Audio Analog Stereo",
                EndpointKind::Sink,
            ),
            endpoint("bluez", HEADPHONES, EndpointKind::Sink),
        ],
        microphones: vec![
            endpoint("brio", MICROPHONE, EndpointKind::Source),
            endpoint("headset", "WH-1000XM5 microphone", EndpointKind::Source),
        ],
        new_row: NewRowOptions {
            my_voice: false,
            tier: Some(Tier::Paid),
            languages: languages(),
        },
        ..View::default()
    }
}

pub fn stopped() -> View {
    let mut view = running();
    for row in &mut view.rows {
        row.state = RowState::Stopped;
    }
    view.rows[2].enabled = false;
    view.rows[2].state = RowState::Off;
    View {
        control: Control::Start,
        icon: Icon::Stopped,
        microphone_in_use: false,
        ..view
    }
}

pub fn failed() -> View {
    let mut view = running();
    view.rows[0].state = RowState::Failed(Cause::KeyRejected);
    view.rows[2].state = RowState::NoOutput(None);
    view.rows[2].device = RowDevice::Output(Some("hdmi".into()));
    view.rows[2].to = Some("hdmi".into());
    View {
        icon: Icon::Attention,
        ..view
    }
}

pub fn voice() -> View {
    let mut view = running();
    view.rows[1].state = RowState::NoAnswer {
        original_plays: true,
    };
    View {
        untranslated_voice: vec!["Zoom".into()],
        icon: Icon::Attention,
        ..view
    }
}

/// What the drawing of the main window shows.
pub fn mockup(on: bool) -> View {
    let mut view = if on { running() } else { stopped() };
    for row in &mut view.rows {
        row.enabled = true;
        row.key = "free".into();
        row.state = if on {
            RowState::Translating { phrase: None }
        } else {
            RowState::Stopped
        };
        if matches!(row.device, RowDevice::Output(_)) {
            row.device = RowDevice::Output(None);
        }
    }
    view.rows[1].from = Some("Speedio Analog Stereo".into());
    view.rows[2].caption = Caption::Named("video-in".into());
    view.rows[2].from = Some("video-in".into());
    view.rows.rotate_right(1);
    view.cost_usd = None;
    view
}

/// Names that do not fit in a line.
pub fn long_names() -> View {
    let mut view = running();
    view.rows[0].to = Some("Built-in Audio Digital Stereo (HDMI 2) of the monitor".into());
    view.rows[1].from = Some("Logitech_BRIO_Ultra_HD_Webcam_With_A_Very_Long_Name".into());
    view.rows[2].caption = Caption::Named("The television in the living room".into());
    view.rows[2].language = "zh-Hant".into();
    view
}

/// Without "They hear me", so that it can be added.
pub fn without_voice() -> View {
    let mut view = stopped();
    view.rows.remove(1);
    view.new_row.my_voice = true;
    view
}

pub fn checked(verdict: KeyVerdict) -> KeyCheck {
    KeyCheck {
        verdict,
        warnings: Vec::new(),
    }
}

pub fn chosen(verdict: KeyVerdict) -> KeyChoice {
    KeyChoice::Key {
        name: "paid".into(),
        check: checked(verdict),
    }
}

pub fn not_approved() -> KeyVerdict {
    KeyVerdict::NotApproved(vec![
        "wss://proxy.example/ws".into(),
        "https://proxy.example".into(),
    ])
}

pub fn wizard(step: Step) -> View {
    let wizard = Wizard {
        step,
        can_continue: true,
        can_go_back: !matches!(step, Step::Name | Step::Finish),
        profile: if step == Step::Name { "" } else { "main" }.into(),
        name_taken: false,
        key: chosen(KeyVerdict::Works),
        tier: Some(Tier::Paid),
        languages: languages(),
        my_language: Some("ru".into()),
        speech: true,
        their_language: "en".into(),
        microphone: Some("brio".into()),
        output: Some("bluez".into()),
        untranslated_voice: Some(true),
        audio_error: None,
        searching: false,
        saving: false,
        stops_run: false,
        error: None,
        finish: (step == Step::Finish).then(|| Finish {
            speaker: "LT · App sound".into(),
            microphone: Some("LT · Translated mic".into()),
            warnings: Vec::new(),
        }),
    };
    View {
        wizard: Some(wizard),
        profiles: Vec::new(),
        profile: None,
        rows: Vec::new(),
        ..stopped()
    }
}

/// `view`, whose wizard `change` has changed.
pub fn with_wizard(mut view: View, change: impl FnOnce(&mut Wizard)) -> View {
    change(view.wizard.as_mut().unwrap());
    view
}

pub fn settings() -> View {
    let mut view = stopped();
    let rejected = ProviderError::new(ProviderErrorKind::InvalidKey, "API key not valid");
    let mut old = key("old", Tier::Free);
    old.approved = false;
    let mut empty = key("spare", Tier::Paid);
    empty.value = Ok(None);
    view.keys.extend([old, empty]);
    let used = KeyUser {
        profile: "main".into(),
        row: Caption::Named("TV".into()),
    };
    view.key_results = [
        ("paid", KeyResult::InUse(vec![used])),
        (
            "free",
            KeyResult::Checked(checked(KeyVerdict::Rejected(rejected))),
        ),
        ("old", KeyResult::Checked(checked(not_approved()))),
    ]
    .map(|(name, result)| (name.to_owned(), result))
    .into();
    view.settings = Settings {
        launch_at_login: true,
        ..Settings::default()
    };
    view
}

/// `view` with a config that sends keys elsewhere.
pub fn with_changed_address(mut view: View) -> View {
    let addresses = vec!["wss://proxy.example/ws".into()];
    view.changed_addresses.insert("gemini".into(), addresses);
    view
}

/// The last question of the wizard while `main` runs.
pub fn setup_during_run() -> View {
    View {
        wizard: with_wizard(wizard(Step::Output), |w| w.stops_run = true).wizard,
        ..running()
    }
}

pub fn refused() -> ApiError {
    ApiError::Failed("device `lt_listen_2` is used by the running translation".into())
}
