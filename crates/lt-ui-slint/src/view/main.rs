//! The main window: the profile, its rows, and what to do when something is wrong.

use lt_engine::api::ApiError;
use slint::{ComponentHandle, Model};

use super::choices::{self, Choice};
use super::ui::{AppWindow, MainState, Message, RowView, Sign, Tone};
use super::words::{caption, cause, details, pick};
use super::{Local, Page, Screen};
use crate::presenter::{
    Cause, Command, Control, Edit, Original, OriginalProblem, Problem, Row, RowDevice, RowState,
    View,
};
use crate::texts::{Texts, fill};
use crate::tray::Icon;

/// What the button of a row does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Help {
    OpenKeys,
    ChooseDevice,
    TryAgain,
}

impl Help {
    fn label(self, t: &Texts) -> &'static str {
        match self {
            Self::OpenKeys => t.open_keys,
            Self::ChooseDevice => t.choose_device,
            Self::TryAgain => t.try_again,
        }
    }
}

struct State {
    tone: Tone,
    text: String,
    hint: String,
    detail: Option<String>,
    help: Option<Help>,
}

fn key_help(t: &Texts, why: &Cause) -> Option<&'static str> {
    match why {
        Cause::KeyRejected => Some(t.hint_key_rejected),
        Cause::KeyEmpty => Some(t.hint_key_empty),
        Cause::KeyNotApproved => Some(t.hint_key_address),
        Cause::Other(_) | Cause::Unknown => None,
    }
}

fn failed(t: &Texts, why: &Cause) -> State {
    let (text, detail) = cause(t, why);
    let hint = key_help(t, why);
    State {
        tone: Tone::Bad,
        text: text.into(),
        hint: hint.unwrap_or_default().into(),
        detail,
        help: Some(hint.map_or(Help::TryAgain, |_| Help::OpenKeys)),
    }
}

/// `chosen`: the missing device is the one the user chose, not the one for applications.
fn no_device(t: &Texts, chosen: bool, reason: Option<&String>) -> State {
    let (text, hint, help) = if chosen {
        (t.state_no_device, t.hint_device, Help::ChooseDevice)
    } else {
        (t.state_no_app_device, "", Help::TryAgain)
    };
    State {
        tone: Tone::Bad,
        text: text.into(),
        hint: hint.into(),
        detail: reason.map(|reason| details(t, reason)),
        help: Some(help),
    }
}

fn state(t: &Texts, row: &Row) -> State {
    let plain = |tone, text: &str, hint: String| State {
        tone,
        text: text.into(),
        hint,
        detail: None,
        help: None,
    };
    let microphone = matches!(row.device, RowDevice::Microphone(_));
    match &row.state {
        RowState::Off => plain(Tone::Quiet, t.state_off, String::new()),
        RowState::Stopped if row.key_empty => failed(t, &Cause::KeyEmpty),
        RowState::Stopped => plain(Tone::Quiet, t.state_stopped, String::new()),
        RowState::Failed(why) => failed(t, why),
        RowState::NoSource(reason) => no_device(t, microphone, reason.as_ref()),
        RowState::NoOutput(reason) => {
            let output = matches!(row.device, RowDevice::Output(_));
            no_device(t, output, reason.as_ref())
        }
        RowState::NoAnswer { original_plays } => {
            let hint = match (original_plays, microphone) {
                (false, _) => t.hint_check_internet,
                (true, false) => t.hint_original_heard,
                (true, true) => t.hint_voice_heard,
            };
            plain(Tone::Bad, t.state_no_answer, hint.into())
        }
        RowState::Reconnecting => plain(Tone::Busy, t.state_reconnecting, String::new()),
        RowState::Starting => plain(Tone::Busy, t.state_starting, String::new()),
        RowState::NothingConnected => {
            let hint = row.lt_device.as_ref().map(|device| pick(t, device));
            plain(
                Tone::Busy,
                t.state_nothing_connected,
                hint.unwrap_or_default(),
            )
        }
        RowState::Translating { .. } => plain(Tone::Good, t.state_translating, String::new()),
        RowState::WaitingForSpeech => plain(Tone::Good, t.state_waiting, String::new()),
    }
}

/// Only trouble needs words on the row; the rest has them in a tooltip.
fn sign(row: &Row) -> Sign {
    match &row.state {
        RowState::Translating { .. } => Sign::Translating,
        RowState::WaitingForSpeech => Sign::Waiting,
        RowState::NothingConnected => Sign::NoApp,
        RowState::Off | RowState::Starting => Sign::Dot,
        RowState::Stopped if !row.key_empty => Sign::Dot,
        RowState::Stopped
        | RowState::Failed(_)
        | RowState::NoSource(_)
        | RowState::NoOutput(_)
        | RowState::NoAnswer { .. }
        | RowState::Reconnecting => Sign::Trouble,
    }
}

/// `described`, which is the bare system name of a device that is not connected.
fn device_name(t: &Texts, name: &str, described: &str) -> String {
    if name == described {
        t.missing_device.into()
    } else {
        described.into()
    }
}

fn route(t: &Texts, view: &View, row: &Row) -> String {
    let (from, to) = match &row.device {
        // Only system names are known.
        RowDevice::Unknown => return String::new(),
        RowDevice::Microphone(name) => (
            device_name(t, name, &row.from),
            row.to.clone().unwrap_or_default(),
        ),
        RowDevice::Output(name) => {
            let from_known = row.lt_device.is_some()
                || view.microphones.iter().any(|e| e.description == row.from);
            let from = if from_known {
                &row.from
            } else {
                t.missing_device
            };
            (from.to_owned(), output_name(t, name.as_ref(), row))
        }
    };
    format!("{from} → {to}")
}

fn output_name(t: &Texts, name: Option<&String>, row: &Row) -> String {
    match (name, &row.to) {
        (Some(name), Some(described)) => device_name(t, name, described),
        _ => t.system_output.into(),
    }
}

fn languages(t: &Texts, row: &Row) -> Choice<String> {
    choices::languages(t, &row.languages, Some(&row.language))
}

/// The edits that put the row on another real device; none while that is unknown.
fn devices(t: &Texts, view: &View, row: &Row) -> Option<Choice<Edit>> {
    match &row.device {
        RowDevice::Unknown => None,
        RowDevice::Output(current) => {
            let missing = output_name(t, current.as_ref(), row);
            let outputs = choices::outputs(t, &view.outputs, current.as_ref(), missing);
            Some(outputs.map(Edit::Output))
        }
        RowDevice::Microphone(current) => {
            let missing = device_name(t, current, &row.from);
            let microphones = choices::devices(t, &view.microphones, Some(current), missing);
            Some(microphones.map(Edit::Microphone))
        }
    }
}

fn row_view(t: &Texts, local: &Local, row: &Row, old: Option<&RowView>) -> RowView {
    let view = &local.view;
    let state = state(t, row);
    let name = caption(t, &row.caption);
    let label = |text| fill(text, &name).into();
    let (problem, detail) = match (&row.refused, &row.original_problem) {
        (Some(e), _) => (t.not_saved, Some(details(t, e))),
        (None, Some(OriginalProblem::NoDevice)) => (t.original_no_device, None),
        (None, Some(OriginalProblem::Failed(e))) => (t.original_failed, Some(details(t, e))),
        (None, None) => ("", None),
    };
    let detail: Vec<String> = state.detail.into_iter().chain(detail).collect();
    let microphone = matches!(row.device, RowDevice::Microphone(_));
    let devices = devices(t, view, row);
    let volume = match row.original {
        Original::On { volume } => Some(volume),
        Original::Off | Original::Unavailable => None,
    };
    RowView {
        id: row.id.as_str().into(),
        switch_label: label(t.switch_row),
        language_label: label(t.row_language),
        more_label: label(t.row_more),
        caption: name.as_str().into(),
        route: route(t, view, row).into(),
        language: languages(t, row).options(old.map(|o| &o.language)),
        language_code: row.language.to_uppercase().into(),
        enabled: row.enabled,
        saving: row.saving,
        tone: state.tone,
        sign: sign(row),
        state: state.text.into(),
        hint: state.hint.into(),
        action: state.help.map_or("", |help| help.label(t)).into(),
        phrase: match &row.state {
            RowState::Translating { phrase } => phrase.as_deref().unwrap_or_default().into(),
            _ => "".into(),
        },
        problem: problem.into(),
        detail: detail.join("\n").into(),
        expanded: local.open_row.as_ref() == Some(&row.id),
        device_label: if microphone {
            t.microphone
        } else {
            t.play_into
        }
        .into(),
        has_device: devices.is_some(),
        device: devices.map_or_default(|devices| devices.options(old.map(|o| &o.device))),
        key: choices::keys(t, &view.keys, Some(&row.key)).options(old.map(|o| &o.key)),
        has_original: volume.is_some(),
        original_label: if microphone {
            t.voice_volume
        } else {
            t.original_volume
        }
        .into(),
        original_volume: volume.map_or(0.0, |volume| (volume * 100.0).round() as f32),
        original_action: match row.original {
            Original::Off if microphone => t.voice_on,
            Original::Off => t.original_on,
            Original::On { .. } | Original::Unavailable => "",
        }
        .into(),
    }
}

/// The big words at the top: how it goes, what to do, and the label of the button.
fn status(t: &Texts, view: &View) -> (Tone, &'static str, &'static str, &'static str) {
    let starting = || {
        let mut enabled = view.rows.iter().filter(|row| row.enabled).peekable();
        enabled.peek().is_some() && enabled.all(|row| row.state == RowState::Starting)
    };
    match &view.control {
        _ if !view.loaded => (Tone::Quiet, "", "", ""),
        Control::NoProfile => (
            Tone::Quiet,
            t.nothing_set_up,
            t.nothing_set_up_hint,
            t.set_up,
        ),
        Control::AllRowsOff => (Tone::Quiet, t.is_off, t.all_off_hint, t.start),
        Control::RunsElsewhere(_) => (Tone::Busy, t.is_elsewhere, t.elsewhere_hint, ""),
        Control::Start => (Tone::Quiet, t.is_off, t.start_hint, t.start),
        Control::Stop if view.icon == Icon::Attention => (Tone::Bad, t.is_attention, "", t.stop),
        Control::Stop if starting() => (Tone::Busy, t.is_starting, "", t.stop),
        Control::Stop => (Tone::Good, t.is_on, "", t.stop),
    }
}

fn problem(t: &Texts, view: &View) -> Message {
    let message = |title: &str, detail: String, action: &str, can_hide| Message {
        title: title.into(),
        detail: detail.into(),
        action: action.into(),
        can_hide,
    };
    match &view.problem {
        None => Message::default(),
        Some(Problem::Config(e)) => message(t.problem_config, details(t, e), "", false),
        Some(Problem::Audio(e)) => message(t.problem_audio, details(t, e), "", false),
        Some(Problem::Start(ApiError::RunElsewhere(_))) => {
            if matches!(view.control, Control::RunsElsewhere(_)) {
                Message::default()
            } else {
                message(t.is_elsewhere, t.elsewhere_hint.into(), "", true)
            }
        }
        Some(Problem::Start(e)) => message(t.problem_start, details(t, e), t.try_again, true),
        Some(Problem::Leftover(e)) => message(t.problem_leftover, details(t, e), "", true),
        Some(Problem::Restore(e)) => message(t.problem_restore, details(t, e), "", true),
        Some(Problem::Keys(e)) => message(t.problem_keys, details(t, e), "", false),
    }
}

fn cost(t: &Texts, view: &View) -> String {
    match view.cost_usd {
        None => String::new(),
        Some(usd) if usd < 0.01 => t.cost_small.into(),
        Some(usd) => fill(t.cost, &format!("{usd:.2}")),
    }
}

pub fn show(w: &AppWindow, t: &Texts, local: &Local) {
    let state = w.global::<MainState>();
    let view = &local.view;
    let profiles = choices::plain(t, &view.profiles, view.profile.as_ref());
    state.set_profiles(profiles.options(Some(&state.get_profiles())));
    state.set_several_profiles(view.profiles.len() > 1);
    state.set_has_profile(view.profile.is_some());
    let (tone, status, hint, button) = status(t, view);
    state.set_tone(tone);
    state.set_status(status.into());
    state.set_hint(hint.into());
    state.set_button(button.into());
    state.set_button_enabled(view.control != Control::AllRowsOff);
    state.set_problem(problem(t, view));
    let shown = state.get_rows();
    let rows = view.rows.iter().map(|row| {
        let old = shown.iter().find(|old| old.id == row.id.as_str());
        row_view(t, local, row, old.as_ref())
    });
    let rows = rows.collect();
    state.set_rows(choices::list(shown, rows));
    state.set_cost(cost(t, view).into());
}

fn edit(row: &Row, edit: Edit) -> Command {
    Command::Edit {
        row: row.id.clone(),
        edit,
    }
}

pub fn connect(w: &AppWindow, screen: &std::rc::Rc<Screen>) {
    let state = w.global::<MainState>();
    let s = screen.clone();
    state.on_press(move || {
        let command = match s.local.borrow().view.control {
            Control::NoProfile => Command::SetUp,
            Control::Stop => Command::Stop,
            Control::Start | Control::AllRowsOff | Control::RunsElsewhere(_) => Command::Start,
        };
        s.send(command);
    });
    let s = screen.clone();
    state.on_pick_profile(move |i| {
        let picked = {
            let view = &s.local.borrow().view;
            choices::plain(s.texts, &view.profiles, view.profile.as_ref()).value(i)
        };
        if let Some(profile) = picked {
            s.send(Command::Pick(profile));
        }
    });
    // Only a refused start offers an action.
    let s = screen.clone();
    state.on_problem_action(move || s.send(Command::Start));
    let s = screen.clone();
    state.on_problem_hide(move || s.send(Command::ProblemSeen));
    let s = screen.clone();
    state.on_switch_row(move |id, on| {
        s.for_row(&id, |_, row| Some(edit(row, Edit::Enabled(on))));
    });
    let s = screen.clone();
    state.on_pick_language(move |id, i| {
        s.for_row(&id, |_, row| {
            let language = languages(s.texts, row).value(i)?;
            Some(edit(row, Edit::Language(language)))
        });
    });
    let s = screen.clone();
    state.on_pick_device(move |id, i| {
        s.for_row(&id, |view, row| {
            Some(edit(row, devices(s.texts, view, row)?.value(i)?))
        });
    });
    let s = screen.clone();
    state.on_pick_key(move |id, i| {
        s.for_row(&id, |view, row| {
            let key = choices::keys(s.texts, &view.keys, Some(&row.key)).value(i)?;
            Some(edit(row, Edit::Key(key)))
        });
    });
    let s = screen.clone();
    state.on_row_action(move |id| s.help(&id));
    let s = screen.clone();
    state.on_expand(move |id| {
        s.change(|local| {
            let id = Some(id.to_string());
            local.open_row = if local.open_row == id { None } else { id };
        });
    });
    let s = screen.clone();
    state.on_set_original(move |id, percent| {
        let volume = f64::from(percent.round()) / 100.0;
        s.for_row(&id, |_, row| Some(edit(row, Edit::OriginalVolume(volume))));
    });
    let s = screen.clone();
    state.on_original_on(move |id| {
        s.for_row(&id, |_, row| Some(edit(row, Edit::TurnOriginalOn)));
    });
    let s = screen.clone();
    state.on_remove(move |id| {
        let t = s.texts;
        let row = id.to_string();
        let name = s.row(&id).map(|row| caption(t, &row.caption));
        s.ask(
            &fill(t.remove_row_ask, &name.unwrap_or_default()),
            t.remove_row_text,
            t.remove,
            Command::Remove { row },
        );
    });
}

impl Screen {
    fn row(&self, id: &str) -> Option<Row> {
        let local = self.local.borrow();
        local.view.rows.iter().find(|row| row.id == id).cloned()
    }

    /// Sends the command that changes row `id`, if there is one.
    fn for_row(&self, id: &str, command: impl FnOnce(&View, &Row) -> Option<Command>) {
        let command = self
            .row(id)
            .and_then(|row| command(&self.local.borrow().view, &row));
        if let Some(command) = command {
            // Until the presenter says so: its answer is then always a change.
            self.change(|local| {
                if let Some(row) = local.view.rows.iter_mut().find(|row| row.id == id) {
                    row.saving = true;
                }
            });
            self.send(command);
        }
    }

    /// The button of row `id`.
    fn help(&self, id: &str) {
        let Some(row) = self.row(id) else {
            return;
        };
        match state(self.texts, &row).help {
            Some(Help::OpenKeys) => self.open(Page::Settings),
            Some(Help::ChooseDevice) => self.change(|local| local.open_row = Some(row.id)),
            Some(Help::TryAgain) => {
                let running = self.local.borrow().view.control == Control::Stop;
                if running {
                    self.send(edit(&row, Edit::Enabled(false)));
                    self.send(edit(&row, Edit::Enabled(true)));
                } else {
                    self.send(Command::Start);
                }
            }
            None => {}
        }
    }
}
