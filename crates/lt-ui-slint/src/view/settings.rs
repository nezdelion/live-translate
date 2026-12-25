//! Settings: keys, profiles and what happens at start.

use std::rc::Rc;

use lt_engine::Credential;
use lt_engine::api::KeyInfo;
use lt_engine::config::Tier;
use slint::ComponentHandle;

use super::choices::list;
use super::ui::{AppWindow, KeyView, ProfileView, SettingsState, Tone};
use super::words::{caption, details, goes_to, key_kind};
use super::{Local, Screen};
use crate::presenter::{
    Command, KeyCheck, KeyCommand, KeyResult, KeyUser, KeyVerdict, NEW_KEY_PROVIDER,
};
use crate::texts::{Texts, fill};

fn status(t: &Texts, key: &KeyInfo) -> String {
    let status = match &key.value {
        Err(_) => t.key_unreadable,
        Ok(None) => t.key_no_value,
        Ok(Some(_)) if !key.approved => t.key_needs_permission,
        Ok(Some(_)) => t.key_saved,
    };
    format!("{}, {status}", key_kind(t, key.tier))
}

fn users(t: &Texts, users: &[KeyUser]) -> String {
    let name = |user: &KeyUser| format!("{} — {}", user.profile, caption(t, &user.row));
    users.iter().map(name).collect::<Vec<_>>().join(", ")
}

/// What came of the last command for key `name`.
fn result(t: &Texts, name: &str, result: &KeyResult) -> (Tone, String, String) {
    match result {
        KeyResult::Working => (Tone::Busy, t.key_checking.into(), String::new()),
        KeyResult::InUse(by) => (Tone::Bad, fill(t.key_in_use, &users(t, by)), String::new()),
        KeyResult::Refused(e) => (Tone::Bad, t.key_not_removed.into(), details(t, e)),
        KeyResult::Checked(KeyCheck { verdict, warnings }) => {
            let (tone, text, mut detail) = match verdict {
                KeyVerdict::Works => (Tone::Good, t.key_works, Vec::new()),
                KeyVerdict::Rejected(e) => (Tone::Bad, t.key_rejected_short, vec![details(t, e)]),
                KeyVerdict::NotChecked(e) => {
                    (Tone::Busy, t.key_not_checked_short, vec![details(t, e)])
                }
                KeyVerdict::NotApproved(addresses) => (Tone::Bad, t.key_address, addresses.clone()),
                KeyVerdict::Unusable(why) => (Tone::Bad, t.key_unusable, vec![details(t, why)]),
            };
            detail.extend(warnings.iter().map(|warning| details(t, warning)));
            (tone, fill(text, name), detail.join("\n"))
        }
    }
}

pub fn show(w: &AppWindow, t: &Texts, local: &Local) {
    let state = w.global::<SettingsState>();
    let view = &local.view;
    let keys = view.keys.iter().map(|key| {
        let last = view.key_results.get(&key.name);
        let (tone, text, detail) = last.map_or_else(
            || (Tone::Quiet, String::new(), String::new()),
            |last| result(t, &key.name, last),
        );
        let label = |text| fill(text, &key.name).into();
        KeyView {
            name: key.name.as_str().into(),
            check_label: label(t.check_key),
            replace_label: label(t.replace_key),
            remove_label: label(t.remove_key),
            status: status(t, key).into(),
            busy: last == Some(&KeyResult::Working),
            tone,
            result: text.into(),
            detail: detail.into(),
            can_allow: matches!(
                last,
                Some(KeyResult::Checked(check))
                    if matches!(check.verdict, KeyVerdict::NotApproved(_))
            ),
            goes_to: goes_to(t, view, &key.provider).into(),
            replacing: local.replacing.as_ref() == Some(&key.name),
        }
    });
    let keys = keys.collect();
    state.set_keys(list(state.get_keys(), keys));
    let taken = view.keys.iter().any(|k| k.name == local.key_name);
    let adding = view.key_results.get(&local.key_name) == Some(&KeyResult::Working);
    state.set_can_add_key(!local.key_name.is_empty() && !taken && !adding);
    state.set_goes_to(goes_to(t, view, NEW_KEY_PROVIDER).into());
    // A key that is not among the stored ones was not added.
    let not_added = view.key_results.iter().find_map(|(name, last)| match last {
        KeyResult::Checked(check) if view.keys.iter().all(|k| k.name != *name) => {
            match &check.verdict {
                KeyVerdict::Unusable(why) => Some((fill(t.key_not_added, name), details(t, why))),
                _ => None,
            }
        }
        _ => None,
    });
    let (error, detail) = if taken {
        (t.name_taken.into(), String::new())
    } else {
        not_added.unwrap_or_default()
    };
    state.set_key_error(error.into());
    state.set_key_detail(detail.into());

    let profiles = view.profiles.iter().map(|name| ProfileView {
        name: name.into(),
        delete_label: fill(t.delete_profile, name).into(),
        deleting: view.settings.deleting.as_ref() == Some(name),
    });
    state.set_profiles(list(state.get_profiles(), profiles.collect()));
    let not_deleted = view.settings.not_deleted.as_ref();
    let not_deleted =
        not_deleted.map(|(name, e)| (fill(t.profile_not_deleted, name), details(t, e)));
    let (error, detail) = not_deleted.unwrap_or_default();
    state.set_profile_error(error.into());
    state.set_profile_detail(detail.into());

    state.set_can_set_up(!view.manual_setup);
    state.set_launch_at_login(view.settings.launch_at_login);
    state.set_start_last(view.settings.start_last_profile);
    let refused = view.settings.refused.as_ref();
    state.set_start_error(refused.map_or("", |_| t.not_saved).into());
    state.set_start_detail(refused.map_or_default(|e| details(t, e)).into());
}

pub fn connect(w: &AppWindow, screen: &Rc<Screen>) {
    let state = w.global::<SettingsState>();
    let s = screen.clone();
    state.on_set_up_another(move || s.send(Command::SetUpAnother));
    let s = screen.clone();
    state.on_delete_profile(move |name| {
        let t = s.texts;
        s.ask(
            &fill(t.delete_profile_ask, &name),
            t.delete_profile_text,
            t.delete,
            Command::DeleteProfile(name.into()),
        );
    });
    let s = screen.clone();
    state.on_check_key(move |name| s.send(Command::Key(KeyCommand::Check(name.into()))));
    let s = screen.clone();
    state.on_allow_key(move |name| s.send(Command::Key(KeyCommand::Approve(name.into()))));
    let s = screen.clone();
    state.on_expand_key(move |name| {
        s.change(|local| {
            let name = Some(name.to_string());
            local.replacing = if local.replacing == name { None } else { name };
        });
    });
    let s = screen.clone();
    state.on_replace_key(move |name, value| {
        s.change(|local| local.replacing = None);
        s.send(Command::Key(KeyCommand::Replace {
            name: name.into(),
            value: Credential::new(value.as_str()),
        }));
    });
    let s = screen.clone();
    state.on_remove_key(move |name| {
        let t = s.texts;
        s.ask(
            &fill(t.remove_key_ask, &name),
            t.remove_key_text,
            t.remove,
            Command::Key(KeyCommand::Remove(name.into())),
        );
    });
    let s = screen.clone();
    state.on_edit_key_name(move |name| {
        s.change(|local| name.trim().clone_into(&mut local.key_name));
    });
    let s = screen.clone();
    state.on_add_key(move |paid, value| {
        let mut name = String::new();
        s.change(|local| name = std::mem::take(&mut local.key_name));
        s.send(Command::Key(KeyCommand::Add {
            name,
            tier: if paid { Tier::Paid } else { Tier::Free },
            value: Credential::new(value.as_str()),
        }));
    });
    let s = screen.clone();
    state.on_set_launch_at_login(move |on| s.send(Command::LaunchAtLogin(on)));
    let s = screen.clone();
    state.on_set_start_last(move |on| s.send(Command::StartLastProfile(on)));
}
