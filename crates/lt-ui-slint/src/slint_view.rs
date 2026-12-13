//! Thin glue: app state into the `Bridge` global of the Slint window, and window callbacks
//! into [`App`] calls. No logic of its own beyond formatting.

#![allow(clippy::needless_pass_by_value)]

use std::rc::Rc;
use std::sync::Arc;

use lt_engine::api::{DirectionState, KeyInfo, ProviderInfo};
use lt_engine::config::{Tier, direction_label};
use lt_engine::provider::TargetLanguages;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use tokio::sync::oneshot;

use crate::app::{App, State};
use crate::presenter::devices::{self, DeviceState};
use crate::presenter::keys::{self, AddForm, Verification};
use crate::presenter::profile_form::Choice;
use crate::presenter::providers;
use crate::presenter::transcripts::{Line, Lines};
use crate::presenter::tray_state::{cost_text, state_name};
use crate::presenter::window::NO_TRAY_NOTICE;
use crate::presenter::{Load, Page};
use crate::ui_state;

slint::include_modules!();

/// What to re-render.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Notice,
    Run,
    Profiles,
    Form,
    Devices,
    Providers,
    Keys,
    General,
}

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::from(Rc::new(VecModel::from(items)))
}

fn strings(items: impl IntoIterator<Item = String>) -> ModelRc<SharedString> {
    model(items.into_iter().map(SharedString::from).collect())
}

fn index(i: Option<usize>) -> i32 {
    i.and_then(|i| i32::try_from(i).ok()).unwrap_or(-1)
}

fn usize_of(i: i32) -> Option<usize> {
    usize::try_from(i).ok()
}

fn error_of<T>(load: &Load<T>) -> String {
    match load {
        Load::Failed(e) => e.clone(),
        _ => String::new(),
    }
}

fn line_data(lines: &Lines) -> ModelRc<LineData> {
    model(
        lines
            .lines
            .iter()
            .map(|line| match line {
                Line::Text(text) => LineData {
                    text: text.into(),
                    skipped: false,
                },
                Line::Skipped => LineData {
                    text: SharedString::new(),
                    skipped: true,
                },
            })
            .collect(),
    )
}

fn usage_line(u: &lt_engine::api::DirectionUsage) -> String {
    let free = if u.cost.tier == Tier::Free {
        " (free tier)"
    } else {
        ""
    };
    format!(
        "sent {:.0} s, received {:.0} s, ~${:.4}{free}",
        u.usage.sent, u.usage.received, u.cost.estimate_usd
    )
}

fn render_run(w: &AppWindow, s: &State) {
    let b = w.global::<Bridge>();
    let view = &s.run;
    b.set_running(view.stoppable());
    let head = match &view.run {
        Some(run) => {
            let name = run.profile.as_deref().unwrap_or("ad-hoc run");
            let state = if run.started { "running" } else { "starting" };
            match cost_text(view) {
                Some(cost) => format!("{name}: {state}, {cost}"),
                None => format!("{name}: {state}"),
            }
        }
        None if view.pending => "Starting...".into(),
        None => "Stopped".into(),
    };
    b.set_run_head(head.into());
    b.set_run_error(
        view.error
            .as_ref()
            .map_or_default(|e| match &e.profile {
                Some(p) => format!("{p}: {}", e.message),
                None => e.message.clone(),
            })
            .into(),
    );
    b.set_run_warning(view.warning.clone().unwrap_or_default().into());
    let directions = view
        .run
        .iter()
        .flat_map(|r| &r.directions)
        .map(|d| {
            let mut state = state_name(d.state).to_owned();
            if let Some(detail) = &d.detail
                && d.state != DirectionState::Translating
            {
                state = format!("{state} ({detail})");
            }
            DirectionData {
                label: d.label.to_string().into(),
                state: state.into(),
                usage: d.usage.as_ref().map_or_default(usage_line).into(),
            }
        })
        .collect();
    b.set_run_directions(model(directions));
    b.set_transcripts(model(
        view.transcripts
            .0
            .iter()
            .map(|(label, lines)| TranscriptData {
                label: label.to_string().into(),
                heard: line_data(&lines.heard),
                said: line_data(&lines.said),
            })
            .collect(),
    ));
    let last = view.last_end.as_ref().map(|end| {
        let parts: Vec<String> = end
            .end
            .usage
            .iter()
            .map(|u| format!("{}: {}", u.direction, usage_line(u)))
            .collect();
        format!("Last run: {}", parts.join("; "))
    });
    b.set_last_usage(last.unwrap_or_default().into());
}

fn render_profile_selected(w: &AppWindow, s: &State) {
    let names = s.profile_names();
    let selected = s
        .profile
        .form
        .as_ref()
        .and_then(|f| f.loaded.as_ref())
        .and_then(|p| names.iter().position(|n| *n == p.name));
    w.global::<Bridge>().set_profile_selected(index(selected));
}

fn render_profiles(w: &AppWindow, s: &State) {
    let b = w.global::<Bridge>();
    b.set_profiles_error(error_of(&s.profiles).into());
    // Only here, not with every run view, so a pick the user is making is kept.
    let names = s.profile_names();
    b.set_profile_names(strings(names.clone()));
    let pick = s
        .run_pick
        .as_ref()
        .and_then(|p| names.iter().position(|n| n == p));
    b.set_run_pick(index(pick));
    render_profile_selected(w, s);
}

fn joined(errors: Option<String>) -> SharedString {
    errors.unwrap_or_default().into()
}

fn picked(choices: &[Choice], value: &str) -> i32 {
    index(choices.iter().position(|c| c.value == value))
}

fn labels(choices: &[Choice]) -> ModelRc<SharedString> {
    strings(choices.iter().map(|c| c.label.clone()))
}

fn render_form(w: &AppWindow, s: &State) {
    render_profile_selected(w, s);
    let b = w.global::<Bridge>();
    b.set_form_message(s.profile.message.clone().into());
    b.set_form_conflict(s.profile.conflict);
    b.set_form_can_reload(s.profile.can_reload());
    let Some(form) = &s.profile.form else {
        b.set_form_open(false);
        return;
    };
    let (catalog, devices) = (s.catalog(), s.device_list());
    b.set_form_open(true);
    b.set_form_name(form.name.clone().into());
    b.set_form_name_error(joined(form.errors.field("name")));
    b.set_form_errors(form.errors.form.join("\n").into());
    let directions = form
        .directions
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let d = &f.direction;
            let label = direction_label(i);
            let err = |field: &str| joined(form.errors.field(&format!("{label}.{field}")));
            let choices = form.choices(i, &catalog, &devices);
            let shown = &choices.shown;
            let languages = shown.languages.as_deref().unwrap_or_default();
            DirectionForm {
                label: label.to_string().into(),
                source_labels: labels(&choices.sources),
                source_index: picked(&choices.sources, &d.source),
                output_labels: labels(&choices.outputs),
                output_index: picked(&choices.outputs, d.output.as_deref().unwrap_or("")),
                key_labels: labels(&choices.keys),
                key_index: picked(&choices.keys, &d.key),
                target: d.target.clone().into(),
                language_labels: strings(
                    languages.iter().map(|l| format!("{} ({})", l.name, l.code)),
                ),
                language_index: index(languages.iter().position(|l| l.code == d.target)),
                fixed_languages: shown.languages.is_some(),
                source_language: d.source_language.clone().unwrap_or_default().into(),
                voice_labels: strings(choices.voices.clone()),
                voice_index: index(
                    d.voice
                        .as_ref()
                        .and_then(|v| choices.voices.iter().position(|n| n == v))
                        .or(Some(0)),
                ),
                voice_error: f
                    .voices
                    .error
                    .as_ref()
                    .map_or_default(|e| format!("Voices could not be loaded: {e}"))
                    .into(),
                speed: form.number_text(i, "speed").into(),
                echo: d.echo,
                gate_db: form.number_text(i, "gate_db").into(),
                idle_close: form.number_text(i, "idle_close").into(),
                show_voice: shown.voice,
                show_echo: shown.echo,
                show_source_language: shown.source_language,
                source_language_required: shown.source_language_required,
                show_output: shown.output,
                show_speed: shown.speed,
                notes: f.notes.join("\n").into(),
                err_group: joined(form.errors.group(&label.to_string())),
                err_source: err("source"),
                err_output: err("output"),
                err_key: err("key"),
                err_target: err("target"),
                err_source_language: err("source_language"),
                err_voice: err("voice"),
                err_speed: err("speed"),
                err_echo: err("echo"),
                err_gate_db: err("gate_db"),
                err_idle_close: err("idle_close"),
            }
        })
        .collect();
    b.set_form_directions(model(directions));
}

fn render_devices(w: &AppWindow, s: &State) {
    let b = w.global::<Bridge>();
    b.set_devices_error(error_of(&s.devices).into());
    b.set_device_message(s.device_message.clone().into());
    let list = s.devices.ready();
    b.set_can_create_device(list.is_some());
    let rows = list.map_or_default(devices::rows);
    b.set_devices(model(
        rows.into_iter()
            .map(|r| DeviceData {
                removable: r.removable(),
                id: r.id.into(),
                description: r.description.into(),
                kind: r.kind.into(),
                state: match r.state {
                    DeviceState::Present => "present",
                    DeviceState::Missing => "missing",
                    DeviceState::Partial => "partly present - remove again to finish",
                    DeviceState::Orphan => "left over, not in the config",
                    DeviceState::Foreign => "system",
                }
                .into(),
                persist: r.persist.unwrap_or(false),
                has_persist: r.persist.is_some(),
            })
            .collect(),
    ));
}

fn provider_data(p: &ProviderInfo) -> ProviderData {
    let overrides: Vec<&str> = [
        (p.provider.endpoint.is_some(), "session"),
        (p.provider.rest_endpoint.is_some(), "REST"),
        (p.provider.model.is_some(), "model"),
    ]
    .into_iter()
    .filter_map(|(set, name)| set.then_some(name))
    .collect();
    let overrides = if overrides.is_empty() {
        String::new()
    } else {
        format!(" (overridden: {})", overrides.join(", "))
    };
    let prices = format!(
        "${}/min in, ${}/min out",
        p.provider.price_in, p.provider.price_out
    );
    let (session, rest, model, available, capabilities) = match &p.details {
        Ok(d) => {
            let (session, rest) = keys::endpoints_text(&d.endpoints);
            let c = &d.capabilities;
            let caps: Vec<&str> = [
                (c.speech_output, "speech"),
                (!c.speech_output, "transcripts only"),
                (c.voice_selection, "voices"),
                (c.voice_replication, "voice replication"),
                (c.echo, "echo"),
                (c.source_auto_detect, "source auto-detect"),
                (c.source_selection, "source language"),
                (
                    matches!(c.target_languages, TargetLanguages::Fixed(_)),
                    "fixed target languages",
                ),
            ]
            .into_iter()
            .filter_map(|(on, name)| on.then_some(name))
            .collect();
            (
                session,
                rest,
                d.model.clone(),
                "available".to_owned(),
                caps.join(", "),
            )
        }
        Err(e) => (
            String::new(),
            String::new(),
            String::new(),
            format!("unavailable: {e}"),
            String::new(),
        ),
    };
    ProviderData {
        id: p.id.clone().into(),
        kind: p.provider.kind.clone().into(),
        session: session.into(),
        rest: rest.into(),
        overrides: overrides.into(),
        model: model.into(),
        prices: prices.into(),
        available: available.into(),
        capabilities: capabilities.into(),
    }
}

fn render_providers(w: &AppWindow, s: &mut State) {
    let b = w.global::<Bridge>();
    b.set_providers_error(error_of(&s.providers).into());
    let list = s.providers.ready().map_or(&[][..], Vec::as_slice);
    b.set_providers(model(list.iter().map(provider_data).collect()));
    b.set_provider_message(s.provider.message.clone().into());
    b.set_provider_stale(s.provider.stale);
    s.shown_approvals = s.provider.approvals.clone();
    b.set_approvals(model(
        s.shown_approvals
            .iter()
            .map(|a| {
                let (session, rest) = keys::endpoints_text(&a.endpoints);
                ApprovalData {
                    key: a.key.clone().into(),
                    provider: a.provider.clone().into(),
                    session: session.into(),
                    rest: rest.into(),
                }
            })
            .collect(),
    ));
    let kinds = providers::kind_choices(list);
    b.set_kind_labels(strings(kinds.clone()));
    let Some(form) = &s.provider.form else {
        b.set_provider_open(false);
        b.set_provider_selected(-1);
        return;
    };
    b.set_provider_open(true);
    b.set_provider_new(form.loaded.is_none());
    b.set_provider_selected(index(
        form.loaded
            .as_ref()
            .and_then(|id| list.iter().position(|p| p.id == *id)),
    ));
    b.set_provider_id(form.id.clone().into());
    b.set_kind_index(index(kinds.iter().position(|k| *k == form.kind)));
    b.set_provider_endpoint(form.endpoint.clone().into());
    b.set_provider_rest(form.rest_endpoint.clone().into());
    b.set_provider_model(form.model.clone().into());
    b.set_provider_price_in(form.price_text("price_in").into());
    b.set_provider_price_out(form.price_text("price_out").into());
    let errors: Vec<String> = form
        .errors
        .fields
        .iter()
        .map(|(field, e)| format!("{field}: {}", e.join(", ")))
        .chain(form.errors.form.iter().cloned())
        .collect();
    b.set_provider_field_errors(errors.join("\n").into());
}

fn key_data(
    k: &KeyInfo,
    s: &State,
    providers: &[ProviderInfo],
) -> (KeyData, Option<keys::Approval>) {
    let approve = keys::approval(k, providers);
    let (session, rest) = match &approve {
        Ok(a) => keys::endpoints_text(&a.endpoints),
        Err(_) => (String::new(), String::new()),
    };
    let result = match s.checks.state(k, providers) {
        Verification::NotChecked => "not checked".to_owned(),
        Verification::Checking => "checking...".to_owned(),
        Verification::Valid => "valid".to_owned(),
        Verification::Failed(label, reason) => format!("{label}: {reason}"),
    };
    let notes: Vec<&str> = k.note().into_iter().chain(k.warning.as_deref()).collect();
    let can_approve = approve.is_ok();
    let (approval, approve_reason) = match approve {
        Ok(a) => (Some(a), String::new()),
        Err(reason) => (None, reason),
    };
    (
        KeyData {
            name: k.name.clone().into(),
            provider: k.provider.clone().into(),
            tier: if k.tier == Tier::Free { "free" } else { "paid" }.into(),
            origin: keys::origin_text(k).into(),
            env: k.env.clone().unwrap_or_default().into(),
            session: session.into(),
            rest: rest.into(),
            approved: k.approved,
            can_approve,
            approve_reason: approve_reason.into(),
            result: result.into(),
            note: notes.join("\n").into(),
        },
        approval,
    )
}

fn render_keys(w: &AppWindow, s: &mut State) {
    let b = w.global::<Bridge>();
    b.set_keys_error(error_of(&s.keys).into());
    let catalog = s.catalog();
    let mut rows = Vec::with_capacity(catalog.keys.len());
    s.shown_key_approvals.clear();
    for k in &catalog.keys {
        let (row, approval) = key_data(k, s, &catalog.providers);
        if let Some(approval) = approval {
            s.shown_key_approvals.insert(k.name.clone(), approval);
        }
        rows.push(row);
    }
    b.set_keys(model(rows));
    let prev_selected = usize_of(b.get_key_provider_index())
        .and_then(|i| b.get_key_providers().row_data(i))
        .map(|s| s.to_string());
    s.shown_key_providers = catalog
        .providers
        .iter()
        .map(|p| {
            (
                p.id.clone(),
                p.details.as_ref().ok().map(|d| d.endpoints.clone()),
            )
        })
        .collect();
    b.set_key_providers(strings(catalog.providers.iter().map(|p| p.id.clone())));
    if let Some(prev) = prev_selected {
        if let Some(pos) = catalog.providers.iter().position(|p| p.id == prev) {
            b.set_key_provider_index(i32::try_from(pos).unwrap_or(0));
        } else {
            b.set_key_provider_index(-1);
        }
    } else if catalog.providers.is_empty() {
        b.set_key_provider_index(-1);
    }
    b.set_verifying(s.checks.checking());
    let messages: Vec<String> = [s.keys_message.clone()]
        .into_iter()
        .chain(s.checks.error.clone())
        .chain(s.checks.warnings.iter().cloned())
        .filter(|m| !m.is_empty())
        .collect();
    b.set_keys_message(messages.join("\n").into());
}

fn render_general(w: &AppWindow, s: &State) {
    let b = w.global::<Bridge>();
    b.set_auto_start(s.settings.is_some_and(|x| x.auto_start));
    b.set_launch_at_login(s.launch_at_login);
    b.set_general_error(s.general_error.clone().into());
}

/// Re-renders `part` on the UI thread from the current state.
pub fn render(app: &Arc<App>, part: Part) {
    let app = app.clone();
    let _ = slint::invoke_from_event_loop(move || {
        let Some(w) = app.window.upgrade() else {
            return;
        };
        let mut s = app.state();
        match part {
            Part::Notice => w.global::<Bridge>().set_notice(
                if s.tray_available() {
                    ""
                } else {
                    NO_TRAY_NOTICE
                }
                .into(),
            ),
            Part::Run => render_run(&w, &s),
            Part::Profiles => {
                render_profiles(&w, &s);
                render_form(&w, &s);
            }
            Part::Form => render_form(&w, &s),
            Part::Devices => render_devices(&w, &s),
            Part::Providers => render_providers(&w, &mut s),
            Part::Keys => render_keys(&w, &mut s),
            Part::General => render_general(&w, &s),
        }
    });
}

pub fn clear_key_value(app: &Arc<App>) {
    let window = app.window.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(w) = window.upgrade() {
            w.global::<Bridge>().set_key_value(SharedString::new());
        }
    });
}

fn logical_size(w: &AppWindow) -> (u32, u32) {
    let size = w.window().size().to_logical(w.window().scale_factor());
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    (size.width.round() as u32, size.height.round() as u32)
}

/// Live window size and currently displayed page read from the Slint thread while visible.
#[derive(Debug, Clone, Copy)]
pub struct LiveUi {
    pub size: (u32, u32),
    pub page: Option<Page>,
}

/// Queries the window's current logical size and shown page from the Slint thread when visible.
pub fn current_ui(app: &Arc<App>, reply: oneshot::Sender<Option<LiveUi>>) {
    let app = app.clone();
    let _ = slint::invoke_from_event_loop(move || {
        let ui = app.window.upgrade().and_then(|w| {
            w.window().is_visible().then(|| LiveUi {
                size: logical_size(&w),
                page: page_of(w.global::<Bridge>().get_page()),
            })
        });
        let _ = reply.send(ui);
    });
}

/// The size of the monitor the window is on, in logical pixels.
fn screen(w: &AppWindow) -> Option<(u32, u32)> {
    use slint::winit_030::WinitWindowAccessor;
    w.window()
        .with_winit_window(|winit| {
            let monitor = winit.current_monitor()?;
            let size = monitor.size().to_logical::<u32>(monitor.scale_factor());
            Some((size.width, size.height))
        })
        .flatten()
}

/// Shows the window on `page` at the stored size fitted to the screen; `shown` fires after
/// `w.show()` succeeds.
pub fn show(app: &Arc<App>, page: Page, shown: Option<oneshot::Sender<()>>) {
    let app = app.clone();
    let _ = slint::invoke_from_event_loop(move || {
        let Some(w) = app.window.upgrade() else {
            return;
        };
        let stored = app.state().ui;
        let b = w.global::<Bridge>();
        if page != Page::Keys {
            b.set_key_value(SharedString::new());
        }
        b.set_page(i32::try_from(page.index()).unwrap_or(0));
        let first = !w.window().is_visible();
        if first {
            let (width, height) = ui_state::clamp((stored.width, stored.height), None);
            #[allow(clippy::cast_precision_loss)]
            w.window()
                .set_size(slint::LogicalSize::new(width as f32, height as f32));
        }
        if let Err(e) = w.show() {
            tracing::warn!("showing the window: {e}");
            return;
        }
        if first {
            let (width, height) = ui_state::clamp((stored.width, stored.height), screen(&w));
            #[allow(clippy::cast_precision_loss)]
            w.window()
                .set_size(slint::LogicalSize::new(width as f32, height as f32));
        }
        {
            use slint::winit_030::WinitWindowAccessor;
            let _ = w.window().with_winit_window(|winit| {
                winit.set_minimized(false);
                winit.focus_window();
            });
        }
        let actual_size = logical_size(&w);
        let ui = {
            let mut s = app.state();
            s.visible = true;
            s.page = Some(page);
            if actual_size.0 > 0 && actual_size.1 > 0 {
                s.ui.width = actual_size.0;
                s.ui.height = actual_size.1;
            }
            s.ui.page = Some(page);
            s.ui
        };
        app.remember_ui(ui);
        if let Some(shown) = shown {
            let _ = shown.send(());
        }
    });
}

fn page_of(i: i32) -> Option<Page> {
    usize_of(i).and_then(|i| Page::ALL.get(i).copied())
}

/// Connects the window's callbacks to `app`.
#[allow(clippy::too_many_lines)]
pub fn wire(w: &AppWindow, app: &Arc<App>) {
    let b = w.global::<Bridge>();
    macro_rules! on {
        ($setter:ident, |$app:ident $(, $arg:ident)*| $body:expr) => {{
            let $app = app.clone();
            b.$setter(move |$($arg),*| $body);
        }};
    }
    let weak_page = w.as_weak();
    on!(on_page_changed, |app, i| {
        if let Some(page) = page_of(i) {
            let size = weak_page.upgrade().and_then(|w| {
                if page != Page::Keys {
                    w.global::<Bridge>().set_key_value(SharedString::new());
                }
                w.window().is_visible().then(|| logical_size(&w))
            });
            app.page_changed(page, size);
        }
    });
    on!(on_retry, |app, i| app.reload(page_of(i)));
    on!(on_start, |app, i| {
        if let Some(i) = usize_of(i) {
            app.start(i);
        }
    });
    on!(on_stop, |app| app.stop());

    on!(on_profile_select, |app, i| {
        if let Some(i) = usize_of(i) {
            app.profile_select(i);
        }
    });
    on!(on_profile_new, |app| app.profile_new());
    on!(on_profile_duplicate, |app, i, name| {
        if let Some(i) = usize_of(i) {
            app.profile_duplicate(i, name.trim().to_owned());
        }
    });
    on!(on_profile_delete, |app, i| {
        if let Some(i) = usize_of(i) {
            app.profile_delete(i);
        }
    });
    on!(on_profile_add_direction, |app| app.profile_directions(true));
    on!(on_profile_remove_direction, |app| app
        .profile_directions(false));
    on!(on_profile_text, |app, dir, field, value| app.profile_text(
        usize_of(dir),
        &field,
        &value
    ));
    on!(on_profile_pick, |app, dir, field, i| {
        if let (Some(dir), Some(i)) = (usize_of(dir), usize_of(i)) {
            app.profile_pick(dir, &field, i);
        }
    });
    on!(on_profile_toggle, |app, dir, on| {
        if let Some(dir) = usize_of(dir) {
            app.profile_toggle(dir, on);
        }
    });
    on!(on_profile_save, |app| app.profile_save(false));
    on!(on_profile_overwrite, |app| app.profile_save(true));
    on!(on_profile_reload, |app| app.profile_reload());

    on!(on_device_create, |app, id, description, kind, persist| {
        app.device_create(&id, &description, kind == 1, persist);
    });
    on!(on_device_persist, |app, id, persist| app
        .device_persist(id.into(), persist));
    on!(on_device_remove, |app, id| app.device_remove(id.into()));

    on!(on_provider_select, |app, i| {
        if let Some(i) = usize_of(i) {
            app.provider_select(i);
        }
    });
    on!(on_provider_new_form, |app| app.provider_new_form());
    on!(on_provider_text, |app, field, value| app
        .provider_text(&field, &value));
    on!(on_provider_kind, |app, i| {
        if let Some(i) = usize_of(i) {
            app.provider_kind(i);
        }
    });
    on!(on_provider_save, |app| app.provider_save());
    on!(on_provider_delete, |app| app.provider_delete());
    on!(on_provider_reload, |app| app.provider_reload());
    on!(on_approve, |app, i| {
        if let Some(i) = usize_of(i) {
            app.approve_at(i);
        }
    });

    let weak = w.as_weak();
    on!(on_key_add, |app, name, provider, tier, env, replace| {
        let (value, shown_provider) = weak.upgrade().map_or_else(
            || (SharedString::new(), None),
            |w| {
                let b = w.global::<Bridge>();
                let shown = usize_of(provider)
                    .and_then(|i| b.get_key_providers().row_data(i))
                    .map(|s| s.to_string());
                (b.get_key_value(), shown)
            },
        );
        app.key_add_for(
            &AddForm {
                name: &name,
                provider: usize_of(provider).unwrap_or(0),
                free: tier == 1,
                value: &value,
                env: &env,
                replace,
            },
            shown_provider.as_deref(),
        );
    });
    on!(on_key_cancel, |app| clear_key_value(&app));
    on!(on_key_env, |app, name, env| app.key_env(name.into(), &env));
    on!(on_key_approve, |app, name| app.key_approve(&name));
    on!(on_key_remove, |app, name| app.key_remove(name.into()));
    on!(on_verify, |app| app.verify());

    on!(on_set_auto_start, |app, on| app.set_auto_start(on));
    on!(on_set_launch_at_login, |app, on| app
        .set_launch_at_login(on));

    let close_app = app.clone();
    let weak = w.as_weak();
    w.window().on_close_requested(move || {
        if let Some(w) = weak.upgrade() {
            let b = w.global::<Bridge>();
            b.set_key_value(SharedString::new());
            let page = page_of(b.get_page());
            close_app.close_requested(logical_size(&w), page);
        }
        slint::CloseRequestResponse::HideWindow
    });
}
