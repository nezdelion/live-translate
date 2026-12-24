//! Adding a translation, and what to pick in the applications.

use std::rc::Rc;

use lt_engine::config::Tier;
use slint::ComponentHandle;

use super::choices::{self, Choice};
use super::ui::{AddState, AppWindow, ConnectState};
use super::words::{details, pick};
use super::{Local, Screen};
use crate::presenter::{Addition, Command, NewRow, RowDevice, View};
use crate::texts::Texts;

/// The answers so far.
#[derive(Default)]
pub struct Form {
    voice: bool,
    name: String,
    language: Option<String>,
    output: Option<String>,
    microphone: Option<String>,
}

impl Form {
    fn voice(&self, view: &View) -> bool {
        self.voice && view.new_row.my_voice
    }

    /// The chosen language; at first that of a row with the same listener.
    fn language(&self, view: &View) -> Option<String> {
        self.language.clone().or_else(|| {
            let voice = self.voice(view);
            let same = |device: &RowDevice| match device {
                RowDevice::Microphone(_) => voice,
                RowDevice::Output(_) => !voice,
                RowDevice::Unknown => false,
            };
            let row = view.rows.iter().find(|row| same(&row.device));
            let english = || view.new_row.languages.iter().any(|l| l.code == "en");
            row.map(|row| row.language.clone())
                .or_else(|| (voice && english()).then(|| "en".into()))
        })
    }

    fn microphone(&self, view: &View) -> Option<String> {
        let only = || match view.microphones.as_slice() {
            [only] => Some(only.name.clone()),
            _ => None,
        };
        self.microphone.clone().or_else(only)
    }

    fn languages(&self, t: &Texts, view: &View) -> Choice<String> {
        choices::languages(t, &view.new_row.languages, self.language(view).as_deref())
    }

    fn microphones(&self, t: &Texts, view: &View) -> Choice<String> {
        let current = self.microphone(view);
        choices::devices(
            t,
            &view.microphones,
            current.as_ref(),
            t.missing_device.into(),
        )
    }

    fn outputs(&self, t: &Texts, view: &View) -> Choice<Option<String>> {
        choices::outputs(
            t,
            &view.outputs,
            self.output.as_ref(),
            t.missing_device.into(),
        )
    }

    /// The command, once every answer is given.
    fn command(&self, view: &View) -> Option<Command> {
        view.new_row.tier?;
        let new = if self.voice(view) {
            NewRow::MyVoice {
                microphone: self.microphone(view)?,
            }
        } else {
            let name = self.name.trim();
            (!name.is_empty()).then(|| NewRow::Application {
                name: name.into(),
                output: self.output.clone(),
            })?
        };
        Some(Command::Add {
            new,
            language: self.language(view)?,
        })
    }
}

pub fn show(w: &AppWindow, t: &Texts, local: &Local) {
    let state = w.global::<AddState>();
    let (view, form) = (&local.view, &local.form);
    let voice = form.voice(view);
    state.set_voice_offered(view.new_row.my_voice);
    state.set_voice(voice);
    state.set_language(form.languages(t, view).options(Some(&state.get_language())));
    state.set_device_label(if voice { t.microphone } else { t.play_into }.into());
    let old = state.get_device();
    state.set_device(if voice {
        form.microphones(t, view).options(Some(&old))
    } else {
        form.outputs(t, view).options(Some(&old))
    });
    let tier = view.new_row.tier;
    let key_note = match tier {
        None => t.no_key,
        Some(Tier::Free) => t.uses_free_key,
        Some(Tier::Paid) => t.uses_paid_key,
    };
    state.set_key_note(key_note.into());
    let saving = view.addition == Addition::Saving;
    state.set_saving(saving);
    state.set_can_add(!saving && form.command(view).is_some());
    let (error, detail) = match &view.addition {
        Addition::Refused(e) => (t.not_added, details(t, e)),
        _ => ("", String::new()),
    };
    state.set_error(error.into());
    state.set_error_detail(detail.into());
    state.set_added(match &view.addition {
        Addition::Added(device) => pick(t, device).into(),
        _ => "".into(),
    });

    let mut devices: Vec<_> = Vec::new();
    for device in view.rows.iter().filter_map(|row| row.lt_device.as_ref()) {
        if !devices.contains(&device) {
            devices.push(device);
        }
    }
    let steps = devices.into_iter().map(|device| pick(t, device).into());
    let connect = w.global::<ConnectState>();
    connect.set_steps(choices::strings(
        Some(&connect.get_steps()),
        steps.collect(),
    ));
}

pub fn connect(w: &AppWindow, screen: &Rc<Screen>) {
    let state = w.global::<AddState>();
    let s = screen.clone();
    state.on_pick_voice(move |voice| {
        s.change(|local| {
            local.form.voice = voice;
            // Its field goes away.
            local.form.name.clear();
            // The default differs.
            local.form.language = None;
        });
    });
    let s = screen.clone();
    state.on_edit_name(move |name| s.change(|local| local.form.name = name.into()));
    let s = screen.clone();
    state.on_pick_language(move |i| {
        s.change(|local| {
            if let Some(code) = local.form.languages(s.texts, &local.view).value(i) {
                local.form.language = Some(code);
            }
        });
    });
    let s = screen.clone();
    state.on_pick_device(move |i| {
        s.change(|local| {
            if local.form.voice(&local.view) {
                if let Some(name) = local.form.microphones(s.texts, &local.view).value(i) {
                    local.form.microphone = Some(name);
                }
            } else if let Some(output) = local.form.outputs(s.texts, &local.view).value(i) {
                local.form.output = output;
            }
        });
    });
    let s = screen.clone();
    state.on_add(move || {
        let command = {
            let local = s.local.borrow();
            local.form.command(&local.view)
        };
        if let Some(command) = command {
            s.send(command);
        }
    });
}
