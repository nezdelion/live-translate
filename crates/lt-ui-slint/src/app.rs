//! The running app: the presenter, the Slint window, the tray, notifications and the
//! single-instance socket wired together. Handlers run on the Slint thread and hand engine
//! work to the runtime; results come back through [`App::render`].

use std::collections::{BTreeMap, VecDeque};
use std::fs::OpenOptions;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use lt_bootstrap::Locations;
use lt_engine::EngineHandle;
use lt_engine::api::{ApiError, DeviceList, Draft, KeyInfo, ProviderInfo, Settings, StartRequest};
use lt_engine::config::{Device, DeviceKind, Profile};
use slint::ComponentHandle;
use tokio::runtime::Runtime;
use tokio::sync::{mpsc, oneshot};

use crate::desktop::{self, APP_ID};
use crate::instance::Owner;
use crate::notifier::{DesktopNotifier, Notifier};
use crate::presenter::events::Output;
use crate::presenter::keys::{AddForm, Approval, KeyChecks};
use crate::presenter::notify::{Notice, Policy};
use crate::presenter::profile_form::{
    self, Catalog, ProfileForm, ProfilePage, ReloadOutcome, VoiceRequest,
};
use crate::presenter::providers::{self, ProviderForm, ProviderPage};
use crate::presenter::reducer::{Effect, RunView};
use crate::presenter::run_control::Source;
use crate::presenter::window::{Close, Shell, page_on_open};
use crate::presenter::{Core, Load, Page, optional};
use crate::shutdown::{self, UsageLog};
use crate::slint_view::{self, AppWindow, Part};
use crate::tray::ksni::KsniTray;
use crate::tray::{Tray, TrayEvent, menu, menu_with_stop};
use crate::ui_state::{self, UiState};

/// `$XDG_STATE_HOME/live-translate/live-translate.log`.
fn log_path(locations: &Locations) -> PathBuf {
    locations.state_home.join(APP_ID).join("live-translate.log")
}

/// Sends logs (warnings, and run ends of this crate) to `path`, appending.
pub(crate) fn log_to(path: &Path) -> io::Result<()> {
    std::fs::create_dir_all(path.parent().expect("file in a directory"))?;
    let file = OpenOptions::new().create(true).append(true).open(path)?;
    let _ = lt_bootstrap::init_log_bridge();
    let user = std::env::var("RUST_LOG").ok();
    let filter = lt_bootstrap::log_filter(user.as_deref())
        .add_directive("lt_ui_slint=info".parse().expect("valid log directive"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .with_writer(Mutex::new(file))
        .try_init();
    Ok(())
}

pub fn init_log(locations: &Locations) {
    if let Err(e) = log_to(&log_path(locations)) {
        eprintln!("warning: no app log: {e}");
    }
}

/// Everything the window shows, owned by the app; pages render from it.
#[derive(Default)]
pub struct State {
    pub shell: Option<Shell>,
    pub visible: bool,
    pub run: RunView,
    /// Latest running profile name from `Output::Running` (drives the tray menu immediately).
    pub running_profile: Option<String>,
    /// Whether Stop is enabled in the tray menu (includes pending start).
    pub can_stop: bool,
    pub profiles: Load<Vec<Profile>>,
    pub devices: Load<DeviceList>,
    pub providers: Load<Vec<ProviderInfo>>,
    pub keys: Load<Vec<KeyInfo>>,
    /// The config draft the Providers page edits against.
    pub draft: Option<Draft>,
    pub last_profile: Option<String>,
    pub run_pick: Option<String>,
    pub profile: ProfilePage,
    pub provider: ProviderPage,
    /// Approvals currently painted on the Providers page.
    pub shown_approvals: Vec<Approval>,
    /// Approvals currently painted on the Keys page, keyed by key name.
    pub shown_key_approvals: BTreeMap<String, Approval>,
    /// Providers and their endpoints currently painted in the Keys page Add picker.
    pub shown_key_providers: BTreeMap<String, Option<lt_engine::provider::Endpoints>>,
    pub checks: KeyChecks,
    pub keys_message: String,
    pub device_message: String,
    pub settings: Option<Settings>,
    pub launch_at_login: bool,
    pub general_error: String,
    pub policy: Policy,
    pub ui: UiState,
    pub page: Option<Page>,
}

impl State {
    pub fn profile_names(&self) -> Vec<String> {
        self.profiles
            .ready()
            .map_or_default(|list| list.iter().map(|p| p.name.clone()).collect())
    }

    pub fn catalog(&self) -> Catalog {
        Catalog {
            keys: self.keys.ready().cloned().unwrap_or_default(),
            providers: self.providers.ready().cloned().unwrap_or_default(),
        }
    }

    /// The device list, empty until it loaded.
    pub fn device_list(&self) -> DeviceList {
        self.devices.ready().cloned().unwrap_or(DeviceList {
            endpoints: Vec::new(),
            devices: Vec::new(),
            orphans: Vec::new(),
        })
    }

    pub fn tray_available(&self) -> bool {
        self.shell.is_some_and(|s| s.tray)
    }

    /// Keys the running profile uses.
    fn running_keys(&self) -> Vec<String> {
        self.run
            .run
            .iter()
            .flat_map(|r| &r.directions)
            .filter_map(|d| d.usage.as_ref().map(|u| u.key.clone()))
            .collect()
    }

    /// After an endpoint change of `provider`: its keys' results no longer hold, and
    /// Approve is asked per key.
    fn endpoints_moved(&mut self, provider: &str) {
        let catalog = self.catalog();
        for key in providers::keys_of(&catalog.keys, provider) {
            self.checks.touch(&key.name);
        }
        self.provider.ask_approvals(provider, &catalog);
    }
}

pub struct App {
    pub core: Core,
    pub state: Mutex<State>,
    pub window: slint::Weak<AppWindow>,
    rt: tokio::runtime::Handle,
    tray: Mutex<Option<Box<dyn Tray>>>,
    notifier: Box<dyn Notifier>,
    usage: UsageLog,
    ui_state_path: PathBuf,
    last_ui: Mutex<UiState>,
    ui_state_write: Arc<Mutex<UiStateWriter>>,
    config_home: PathBuf,
    exe: PathBuf,
    quitting: AtomicBool,
    verifying: Arc<AtomicUsize>,
    autostart_seq: AtomicU64,
    autostart_queue: Mutex<AutostartQueue>,
}

#[derive(Default)]
struct UiStateWriter {
    quit_written: bool,
}

#[derive(Default)]
struct AutostartQueue {
    running: bool,
    pending: VecDeque<(u64, bool)>,
}

struct VerifyGuard(Arc<AtomicUsize>);

impl Drop for VerifyGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl App {
    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("app state")
    }

    pub(crate) fn remember_ui(&self, ui: UiState) {
        *self.last_ui.lock().expect("last ui") = ui;
    }

    fn save_ui_state(&self, ui: &UiState, is_quit: bool) -> io::Result<()> {
        let mut writer = self.ui_state_write.lock().expect("ui state write");
        if !is_quit && writer.quit_written {
            return Ok(());
        }
        if is_quit {
            writer.quit_written = true;
        }
        ui_state::save(&self.ui_state_path, ui)
    }

    pub fn render(self: &Arc<Self>, part: Part) {
        slint_view::render(self, part);
    }

    fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) {
        self.rt.spawn(task);
    }

    fn engine(&self) -> EngineHandle {
        self.core.engine.clone()
    }

    // ------------------------------------------------------------ loading

    async fn load_profiles(self: &Arc<Self>) {
        self.load_profiles_then(|_, _| ()).await;
    }

    async fn load_profiles_then<R>(
        self: &Arc<Self>,
        then: impl FnOnce(&mut State, &Result<Vec<Profile>, ApiError>) -> R + Send,
    ) -> R {
        let (profiles, draft) = (
            self.engine().profiles().await,
            self.engine().export_draft().await,
        );
        let outcome = {
            let mut s = self.state();
            let outcome = then(&mut s, &profiles);
            s.profiles = Load::from_result(profiles);
            if let Ok(draft) = &draft {
                s.last_profile = crate::presenter::provider_draft::last_profile(&draft.text);
            }
            let names = s.profile_names();
            if s.run_pick.as_ref().is_none_or(|p| !names.contains(p)) {
                s.run_pick = profile_form::preselect(s.last_profile.clone(), &names);
            }
            outcome
        };
        self.update_menu();
        self.render(Part::Profiles);
        outcome
    }

    async fn load_catalog(self: &Arc<Self>) {
        self.load_catalog_then(|_| {}).await;
    }

    /// Reads keys, providers and their matching config draft; `then` runs on the fresh state
    /// before it is rendered.
    async fn load_catalog_then(self: &Arc<Self>, then: impl FnOnce(&mut State) + Send) {
        let draft = self.engine().export_draft().await;
        let (keys, providers) = (self.engine().keys().await, self.engine().providers().await);
        {
            let mut s = self.state();
            s.keys = Load::from_result(keys);
            s.providers = Load::from_result(providers);
            if let Ok(draft) = draft {
                s.draft = Some(draft);
            }
            then(&mut s);
        }
        self.render(Part::Providers);
        self.render(Part::Keys);
    }

    async fn load_devices(self: &Arc<Self>) {
        let devices = self.engine().devices().await;
        self.state().devices = Load::from_result(devices);
        self.render(Part::Devices);
        self.render(Part::Form);
    }

    async fn load_general(self: &Arc<Self>) {
        let (seq, idle) = {
            let q = self.autostart_queue.lock().expect("autostart queue");
            (
                self.autostart_seq.load(Ordering::SeqCst),
                !q.running && q.pending.is_empty(),
            )
        };
        let settings = self.engine().settings().await;
        let config_home = self.config_home.clone();
        let launch_at_login =
            tokio::task::spawn_blocking(move || desktop::autostart_enabled(&config_home))
                .await
                .unwrap_or(false);
        {
            let q = self.autostart_queue.lock().expect("autostart queue");
            let still_idle = idle
                && !q.running
                && q.pending.is_empty()
                && self.autostart_seq.load(Ordering::SeqCst) == seq;
            drop(q);
            let mut s = self.state();
            match settings {
                Ok(settings) => s.settings = Some(settings),
                Err(e) => s.general_error = e.to_string(),
            }
            if still_idle {
                s.launch_at_login = launch_at_login;
            }
        }
        self.render(Part::General);
    }

    /// Everything but the profiles.
    async fn load_rest(self: &Arc<Self>) {
        self.load_catalog().await;
        self.load_devices().await;
        self.load_general().await;
    }

    pub fn reload(self: &Arc<Self>, page: Option<Page>) {
        let app = self.clone();
        self.spawn(async move {
            match page {
                Some(Page::Run | Page::Profiles) => app.load_profiles().await,
                Some(Page::Devices) => app.load_devices().await,
                Some(Page::Providers | Page::Keys) => {
                    app.load_profiles().await;
                    app.load_catalog().await;
                }
                Some(Page::General) => app.load_general().await,
                Some(Page::About) => {}
                None => {
                    app.load_profiles().await;
                    app.load_rest().await;
                }
            }
        });
    }

    fn update_menu(&self) {
        let tray = self.tray.lock().expect("tray");
        let Some(tray) = &*tray else {
            return;
        };
        let menu = {
            let s = self.state();
            let profiles = match &s.profiles {
                Load::Ready(_) => Load::Ready(s.profile_names()),
                Load::Failed(e) => Load::Failed(e.clone()),
                Load::Loading => Load::Loading,
            };
            menu_with_stop(&profiles, s.running_profile.as_deref(), s.can_stop)
        };
        tray.set_menu(menu);
    }

    // ------------------------------------------------------------ window

    /// Shows the settings window on the page chosen for `target`, once the profiles are
    /// read, then reads the other pages; `shown` fires once the window is shown.
    pub fn show(self: &Arc<Self>, target: Option<Page>, shown: Option<oneshot::Sender<()>>) {
        self.core.settings_opened();
        let app = self.clone();
        self.spawn(async move {
            app.load_profiles().await;
            let page = {
                let mut s = app.state();
                let has = s.profiles.ready().map(|p| !p.is_empty());
                let last = if s.visible {
                    s.page.or(s.ui.page)
                } else {
                    s.ui.page
                };
                let page = page_on_open(target, has, last);
                s.page = Some(page);
                page
            };
            slint_view::show(&app, page, shown);
            app.load_rest().await;
        });
    }

    /// The window's close button.
    pub fn close_requested(self: &Arc<Self>, size: (u32, u32), live_page: Option<Page>) -> Close {
        let (close, ui) = {
            let mut s = self.state();
            let close = s.shell.map_or(Close::Quit, Shell::close);
            s.visible = false;
            s.ui = UiState {
                width: size.0,
                height: size.1,
                page: live_page.or(s.ui.page).or(s.page),
            };
            (close, s.ui)
        };
        self.remember_ui(ui);
        if close == Close::Quit {
            self.quit_with_ui(Some(ui));
        } else if let Err(e) = self.save_ui_state(&ui, false) {
            tracing::warn!("saving the window state: {e}");
        }
        close
    }

    pub fn page_changed(self: &Arc<Self>, page: Page, size: Option<(u32, u32)>) {
        let (prev, ui) = {
            let mut s = self.state();
            if let Some((width, height)) = size
                && width > 0
                && height > 0
            {
                s.ui.width = width;
                s.ui.height = height;
            }
            s.ui.page = Some(page);
            (s.page.replace(page), s.ui)
        };
        self.remember_ui(ui);
        if prev == Some(Page::Keys) && page != Page::Keys {
            slint_view::clear_key_value(self);
        }
        self.reload(Some(page));
    }

    pub fn quit(self: &Arc<Self>) {
        self.quit_with_ui(None);
    }

    fn quit_with_ui(self: &Arc<Self>, explicit_ui: Option<UiState>) {
        if self.quitting.swap(true, Ordering::SeqCst) {
            return;
        }
        let deadline = tokio::time::Instant::now() + shutdown::BUDGET;
        self.core.control.close();
        self.core.writes.close_now();
        let app = self.clone();
        self.spawn(async move {
            let save_ui = {
                let app = app.clone();
                tokio::spawn(async move {
                    let ui = if let Some(ui) = explicit_ui {
                        ui
                    } else {
                        let (tx, rx) = oneshot::channel();
                        slint_view::current_ui(&app, tx);
                        let query_deadline = (tokio::time::Instant::now()
                            + std::time::Duration::from_millis(100))
                        .min(deadline);
                        let live = tokio::time::timeout_at(query_deadline, rx)
                            .await
                            .ok()
                            .and_then(Result::ok)
                            .flatten();
                        let base = *app.last_ui.lock().expect("last ui");
                        match live {
                            Some(live) => UiState {
                                width: live.size.0,
                                height: live.size.1,
                                page: live.page.or(base.page),
                            },
                            None => base,
                        }
                    };
                    let app_save = app.clone();
                    tokio::task::spawn_blocking(move || app_save.save_ui_state(&ui, true)).await
                })
            };
            let busy: &[&str] = if app.verifying.load(Ordering::SeqCst) > 0 {
                &["key verification"]
            } else {
                &[]
            };
            shutdown::shutdown_until(&app.core, &app.usage, None, busy, deadline).await;
            let save_deadline = (tokio::time::Instant::now()
                + std::time::Duration::from_millis(200))
            .min(deadline.max(tokio::time::Instant::now() + std::time::Duration::from_millis(100)));
            match tokio::time::timeout_at(save_deadline, save_ui).await {
                Ok(Ok(Ok(Err(e)))) => tracing::warn!("saving the window state: {e}"),
                Err(_) => tracing::warn!("shutdown abandoned: saving window state"),
                _ => {}
            }
            shutdown::exit()
        });
    }

    // ------------------------------------------------------------ presenter output

    fn on_output(self: &Arc<Self>, output: Output) {
        match output {
            Output::View(view) => {
                self.state().run = view;
                self.render(Part::Run);
            }
            Output::Tray(state) => {
                if let Some(tray) = &*self.tray.lock().expect("tray") {
                    tray.set_state(&state);
                }
            }
            Output::Running { profile, can_stop } => {
                let changed_profile = {
                    let mut s = self.state();
                    let changed = s.running_profile != profile;
                    s.running_profile = profile;
                    s.can_stop = can_stop;
                    changed
                };
                self.update_menu();
                if changed_profile {
                    // Changes made by `lt` are picked up on the way.
                    let app = self.clone();
                    self.spawn(async move { app.load_profiles().await });
                }
            }
            Output::Effect(Effect::Ended(end)) => {
                self.usage.log(&end);
                self.core.prune_logged(end.end.run_id);
                let notice = {
                    let mut s = self.state();
                    let hidden = !s.visible;
                    s.policy.ended(&end, hidden, tokio::time::Instant::now())
                };
                self.notify(notice);
            }
            Output::Effect(Effect::StartFailed {
                profile,
                source,
                error,
            }) => {
                let notice = {
                    let mut s = self.state();
                    let hidden = !s.visible;
                    s.policy.start_failed(
                        profile.as_deref(),
                        source,
                        &error,
                        hidden,
                        tokio::time::Instant::now(),
                    )
                };
                self.notify(notice);
            }
            Output::Effect(Effect::Saved(outcome)) => {
                let save_id = self.core.pop_resolved_save();
                if self.state().profile.restarted_for(save_id, &outcome) {
                    self.render(Part::Form);
                }
            }
            Output::Effect(Effect::Resync) => {}
        }
    }

    fn notify(self: &Arc<Self>, notice: Option<Notice>) {
        if let Some(notice) = notice {
            let app = self.clone();
            self.notifier
                .show(notice, Box::new(move |page| app.show(Some(page), None)));
        }
    }

    #[allow(clippy::needless_pass_by_value)]
    fn tray_event(self: &Arc<Self>, event: TrayEvent) {
        match event {
            #[cfg(test)]
            TrayEvent::Start(name) => {
                self.core
                    .control
                    .start(StartRequest::Profile(name), Source::Tray);
            }
            #[cfg(test)]
            TrayEvent::Stop => {
                self.core.control.stop();
            }
            TrayEvent::Settings => self.show(None, None),
            TrayEvent::About => self.show(Some(Page::About), None),
            TrayEvent::Quit => self.quit(),
            TrayEvent::HostLost => {
                *self.tray.lock().expect("tray") = None;
                let show = {
                    let mut s = self.state();
                    let visible = s.visible;
                    s.shell
                        .as_mut()
                        .is_some_and(|shell| shell.host_lost(visible))
                };
                self.render(Part::Notice);
                if show {
                    self.show(None, None);
                }
            }
        }
    }

    // ------------------------------------------------------------ run

    pub fn start(&self, index: usize) {
        let name = self.state().profile_names().get(index).cloned();
        if let Some(name) = name {
            self.state().run_pick = Some(name.clone());
            self.core
                .control
                .start(StartRequest::Profile(name), Source::Window);
        }
    }

    pub fn stop(&self) {
        self.core.control.stop();
    }

    // ------------------------------------------------------------ profiles

    fn request_voices(self: &Arc<Self>) {
        let (gen_id, requests): (u64, Vec<VoiceRequest>) = {
            let mut s = self.state();
            let catalog = s.catalog();
            let gen_id = s.profile.generation();
            let Some(form) = s.profile.form.as_mut() else {
                return;
            };
            let reqs = (0..form.directions.len())
                .filter_map(|i| form.voice_request(i, &catalog))
                .collect();
            (gen_id, reqs)
        };
        for request in requests {
            let app = self.clone();
            self.spawn(async move {
                let result = app
                    .engine()
                    .voices(&request.provider, &request.language, Some(&request.key))
                    .await;
                let applied = {
                    let mut s = app.state();
                    let still_matches = s.profile.generation() == gen_id
                        && s.catalog()
                            .provider_of(&request.key)
                            .and_then(|p| {
                                p.details.as_ref().ok().map(|d| (&p.id, d.model.as_str()))
                            })
                            .is_some_and(|(id, model)| {
                                id == &request.provider && model == request.model
                            });
                    if still_matches && let Some(form) = s.profile.form.as_mut() {
                        form.voices_loaded(&request, &result);
                        true
                    } else {
                        false
                    }
                };
                if applied {
                    app.render(Part::Form);
                }
            });
        }
    }

    fn first_key(&self) -> String {
        self.state()
            .keys
            .ready()
            .and_then(|keys| keys.first())
            .map_or_default(|k| k.name.clone())
    }

    pub fn profile_select(self: &Arc<Self>, index: usize) {
        {
            let mut s = self.state();
            let profile = s.profiles.ready().and_then(|list| list.get(index)).cloned();
            s.profile.open(profile.map(ProfileForm::edit));
        }
        self.request_voices();
        self.render(Part::Form);
    }

    pub fn profile_new(self: &Arc<Self>) {
        let form = ProfileForm::new_profile(&self.first_key());
        self.state().profile.open(Some(form));
        self.render(Part::Form);
    }

    pub fn profile_directions(self: &Arc<Self>, two: bool) {
        let key = self.first_key();
        if let Some(form) = self.state().profile.form.as_mut() {
            form.set_two_directions(two, &key);
        }
        self.render(Part::Form);
    }

    /// A typed field; nothing is re-rendered so typing is not disturbed.
    pub fn profile_text(&self, dir: Option<usize>, field: &str, value: &str) {
        if let Some(form) = self.state().profile.form.as_mut() {
            form.set_text(dir, field, value);
        }
    }

    /// A picker choice: re-renders the form (a key change may hide and reset options).
    pub fn profile_pick(self: &Arc<Self>, dir: usize, field: &str, index: usize) {
        let lookup = {
            let mut s = self.state();
            let (catalog, devices) = (s.catalog(), s.device_list());
            let Some(form) = s.profile.form.as_mut() else {
                return;
            };
            form.pick(dir, field, index, &catalog, &devices)
        };
        if lookup {
            self.request_voices();
        }
        self.render(Part::Form);
    }

    pub fn profile_toggle(&self, dir: usize, on: bool) {
        if let Some(form) = self.state().profile.form.as_mut() {
            form.directions[dir].direction.echo = on;
        }
    }

    pub fn profile_save(self: &Arc<Self>, overwrite: bool) {
        let (gen_id, request) = {
            let mut s = self.state();
            let req = s.profile.begin_save();
            (s.profile.generation(), req)
        };
        let Some((loaded, profile)) = request else {
            self.render(Part::Form);
            return;
        };
        let app = self.clone();
        let saved = profile.clone();
        let save_id = self
            .core
            .save_profile(loaded, profile, overwrite, move |result| {
                if app.state().profile.saved_for(gen_id, saved, result) {
                    app.render(Part::Form);
                }
                app.reload(Some(Page::Profiles));
            });
        let mut s = self.state();
        if s.profile.generation() == gen_id {
            s.profile.set_pending_save_id(save_id);
        }
    }

    /// Takes the stored version of the profile being edited, dropping the input.
    pub fn profile_reload(self: &Arc<Self>) {
        let (gen_id, name) = {
            let s = self.state();
            (s.profile.generation(), s.profile.reload_name())
        };
        let Some(name) = name else {
            return;
        };
        let app = self.clone();
        self.spawn(async move {
            let outcome = app
                .load_profiles_then(|s, result| {
                    s.profile.reloaded_for(gen_id, &name, result.as_deref())
                })
                .await;
            match outcome {
                ReloadOutcome::Ignored => {}
                ReloadOutcome::Updated => app.render(Part::Form),
                ReloadOutcome::Reopened => {
                    app.request_voices();
                    app.render(Part::Form);
                }
            }
        });
    }

    fn selected_profile_at(&self, index: usize) -> Option<String> {
        let s = self.state();
        let name = s.profile_names().get(index)?.clone();
        let open = s
            .profile
            .form
            .as_ref()
            .and_then(|f| f.loaded.as_ref())
            .map(|p| p.name.as_str())?;
        (name == open).then_some(name)
    }

    pub fn profile_duplicate(self: &Arc<Self>, index: usize, copy: String) {
        let Some(name) = self.selected_profile_at(index) else {
            return;
        };
        let gen_id = self.state().profile.generation();
        let (app, engine) = (self.clone(), self.engine());
        self.core.write(
            async move { engine.duplicate_profile(&name, &copy).await },
            move |result| app.after_profile_write(gen_id, result),
        );
    }

    pub fn profile_delete(self: &Arc<Self>, index: usize) {
        let Some(name) = self.selected_profile_at(index) else {
            return;
        };
        let gen_id = {
            let mut s = self.state();
            s.profile.open(None);
            s.profile.generation()
        };
        let (app, engine) = (self.clone(), self.engine());
        self.core.write(
            async move { engine.delete_profile(&name).await },
            move |result| app.after_profile_write(gen_id, result),
        );
    }

    fn after_profile_write(self: &Arc<Self>, gen_id: u64, result: Result<(), ApiError>) {
        let render = {
            let mut s = self.state();
            if s.profile.generation() == gen_id {
                s.profile.message = result.err().map_or_default(|e| e.to_string());
                true
            } else {
                false
            }
        };
        if render {
            self.render(Part::Form);
        }
        self.reload(Some(Page::Profiles));
    }

    // ------------------------------------------------------------ devices

    pub fn device_create(self: &Arc<Self>, id: &str, description: &str, mic: bool, persist: bool) {
        let device = Device {
            id: id.trim().to_owned(),
            kind: if mic {
                DeviceKind::Mic
            } else {
                DeviceKind::Sink
            },
            description: if description.trim().is_empty() {
                id.trim()
            } else {
                description.trim()
            }
            .to_owned(),
            persist,
        };
        let (app, engine) = (self.clone(), self.engine());
        self.core
            .write(async move { engine.add_device(device).await }, move |r| {
                app.after_device(r);
            });
    }

    pub fn device_persist(self: &Arc<Self>, id: String, persist: bool) {
        let (app, engine) = (self.clone(), self.engine());
        self.core.write(
            async move { engine.persist_device(&id, persist).await },
            move |r| app.after_device(r),
        );
    }

    pub fn device_remove(self: &Arc<Self>, id: String) {
        let (app, engine) = (self.clone(), self.engine());
        self.core
            .write(async move { engine.remove_device(&id).await }, move |r| {
                app.after_device(r);
            });
    }

    /// The list is read again after every action: a failed one may have applied a part.
    fn after_device(self: &Arc<Self>, result: Result<(), ApiError>) {
        self.state().device_message = result.err().map_or_default(|e| e.to_string());
        self.reload(Some(Page::Devices));
    }

    // ------------------------------------------------------------ providers

    pub fn provider_select(self: &Arc<Self>, index: usize) {
        {
            let mut s = self.state();
            let form = s
                .providers
                .ready()
                .and_then(|list| list.get(index))
                .map(|p| ProviderForm::edit(&p.id, &p.provider));
            let draft = s.draft.clone();
            s.provider.open_with_draft(form, draft);
        }
        self.render(Part::Providers);
    }

    pub fn provider_new_form(self: &Arc<Self>) {
        {
            let mut s = self.state();
            let draft = s.draft.clone();
            s.provider
                .open_with_draft(Some(ProviderForm::new_provider()), draft);
        }
        self.render(Part::Providers);
    }

    pub fn provider_text(&self, field: &str, value: &str) {
        if let Some(form) = self.state().provider.form.as_mut() {
            form.set_text(field, value);
        }
    }

    pub fn provider_kind(self: &Arc<Self>, index: usize) {
        {
            let mut s = self.state();
            let kinds = providers::kind_choices(s.providers.ready().map_or(&[], Vec::as_slice));
            if let (Some(form), Some(kind)) = (s.provider.form.as_mut(), kinds.get(index)) {
                form.kind.clone_from(kind);
            }
        }
        self.render(Part::Providers);
    }

    pub fn provider_save(self: &Arc<Self>) {
        let request = self.state().provider.begin_save_pinned();
        let Some((gen_id, draft, old, id, provider)) = request else {
            self.render(Part::Providers);
            return;
        };
        let app = self.clone();
        let saved = id.clone();
        self.core
            .save_provider(draft, old, id, provider, move |result| {
                let ok = result.is_ok();
                let moved = result.as_ref().copied().unwrap_or(false);
                if app.state().provider.saved_for(gen_id, &saved, &result) {
                    app.render(Part::Providers);
                }
                if ok {
                    let app2 = app.clone();
                    app.spawn(async move {
                        app2.load_profiles().await;
                        app2.load_catalog_then(|s| {
                            if let Some(providers) = s.providers.ready().cloned() {
                                let draft = s.draft.clone();
                                s.provider.refresh_draft_if_unchanged(draft, &providers);
                            }
                            if moved {
                                s.endpoints_moved(&saved);
                            }
                        })
                        .await;
                    });
                }
            });
    }

    pub fn provider_delete(self: &Arc<Self>) {
        let request = {
            let s = self.state();
            s.provider
                .form
                .as_ref()
                .and_then(|f| f.loaded.clone())
                .zip(s.provider.draft.clone())
                .map(|(id, draft)| (s.provider.generation(), id, draft))
        };
        let Some((gen_id, id, draft)) = request else {
            return;
        };
        let app = self.clone();
        self.core.delete_provider(draft, id, move |result| {
            let ok = result.is_ok();
            if app.state().provider.deleted_for(gen_id, result) {
                app.render(Part::Providers);
            }
            if ok {
                let app2 = app.clone();
                app.spawn(async move {
                    app2.load_profiles().await;
                    app2.load_catalog_then(|s| {
                        if let Some(providers) = s.providers.ready().cloned() {
                            let draft = s.draft.clone();
                            s.provider.refresh_draft_if_unchanged(draft, &providers);
                        }
                    })
                    .await;
                });
            }
        });
    }

    /// Reads the config again; the form keeps the user's input.
    pub fn provider_reload(self: &Arc<Self>) {
        let gen_id = self.state().provider.generation();
        let app = self.clone();
        self.spawn(async move {
            app.load_profiles().await;
            app.load_catalog_then(|s| {
                if s.provider.generation() == gen_id {
                    s.provider.stale = false;
                    s.provider.draft.clone_from(&s.draft);
                }
            })
            .await;
        });
    }

    /// Approve on the Providers page, for approval `index` shown there.
    pub fn approve_at(self: &Arc<Self>, index: usize) {
        let shown = {
            let s = self.state();
            s.shown_approvals
                .get(index)
                .filter(|shown| s.provider.approvals.contains(shown))
                .cloned()
        };
        if let Some(shown) = shown {
            self.approve(shown);
        }
    }

    fn approve(self: &Arc<Self>, shown: Approval) {
        let app = self.clone();
        let key = shown.key.clone();
        self.core.approve(shown, move |result| {
            {
                let mut s = app.state();
                s.checks.touch(&key);
                let message = s.provider.approved(&key, result);
                s.provider.message.clone_from(&message);
                s.keys_message = message;
            }
            let app2 = app.clone();
            app.spawn(async move { app2.load_catalog().await });
        });
    }

    /// Approve on the Keys page, for the endpoints shown there.
    pub fn key_approve(self: &Arc<Self>, name: &str) {
        let shown = self.state().shown_key_approvals.get(name).cloned();
        if let Some(shown) = shown {
            self.approve(shown);
        }
    }

    // ------------------------------------------------------------ keys

    /// Adds a key, or replaces its value; the value field is cleared once it is saved.
    #[cfg(test)]
    pub fn key_add(self: &Arc<Self>, form: &AddForm) {
        let provider = self
            .state()
            .catalog()
            .providers
            .get(form.provider)
            .map(|p| p.id.clone());
        self.key_add_for(form, provider.as_deref());
    }

    /// Adds a key bound to `shown_provider` (the provider id rendered in the picker at click time).
    pub fn key_add_for(self: &Arc<Self>, form: &AddForm, shown_provider: Option<&str>) {
        let (request, expected_endpoints) = {
            let s = self.state();
            let shown_endpoints = shown_provider
                .and_then(|id| s.shown_key_providers.get(id))
                .cloned();
            let result = form.request_for_provider(
                shown_provider,
                shown_endpoints.as_ref().and_then(Option::as_ref),
                &s.catalog(),
                &s.running_keys(),
            );
            (result, shown_endpoints)
        };
        let (request, note) = match request {
            Ok(request) => request,
            Err(e) => {
                e.clone_into(&mut self.state().keys_message);
                self.render(Part::Keys);
                return;
            }
        };
        let key = request.name.clone();
        let (app, engine) = (self.clone(), self.engine());
        self.core.write(
            async move {
                if !request.replace
                    && let Some(expected) = expected_endpoints
                {
                    let providers = engine.providers().await?;
                    let current = providers
                        .iter()
                        .find(|p| p.id == request.provider)
                        .ok_or_else(|| {
                            ApiError::Failed(
                                "the selected provider is no longer available; choose a provider again"
                                    .into(),
                            )
                        })?
                        .details
                        .as_ref()
                        .ok()
                        .map(|d| &d.endpoints);
                    if current != expected.as_ref() {
                        return Err(ApiError::Failed(
                            "the selected provider's endpoints changed; check them and try again"
                                .into(),
                        ));
                    }
                }
                engine.add_key(request).await
            },
            move |result| {
                if result.is_ok() {
                    tracing::info!("key `{key}` saved");
                    slint_view::clear_key_value(&app);
                }
                let result = result.map(|mut warnings| {
                    warnings.extend(note.map(str::to_owned));
                    warnings
                });
                app.after_key_write(&key, result);
            },
        );
    }

    pub fn key_env(self: &Arc<Self>, name: String, env: &str) {
        let env = optional(env);
        let (app, engine) = (self.clone(), self.engine());
        let key = name.clone();
        self.core.write(
            async move { engine.set_key_env(&name, env).await },
            move |result| app.after_key_write(&key, result),
        );
    }

    pub fn key_remove(self: &Arc<Self>, name: String) {
        let (app, engine) = (self.clone(), self.engine());
        let key = name.clone();
        self.core.write(
            async move { engine.remove_key(&name).await },
            move |result| app.after_key_write(&key, result),
        );
    }

    /// After a write of `key`: its result no longer holds; warnings or the error show.
    fn after_key_write(self: &Arc<Self>, key: &str, result: Result<Vec<String>, ApiError>) {
        {
            let mut s = self.state();
            s.checks.touch(key);
            s.keys_message = match result {
                Ok(warnings) => warnings.join("\n"),
                Err(e) => e.to_string(),
            };
        }
        self.render(Part::Keys);
        let app = self.clone();
        self.spawn(async move { app.load_catalog().await });
    }

    pub fn verify(self: &Arc<Self>) {
        self.verifying.fetch_add(1, Ordering::SeqCst);
        let guard = VerifyGuard(self.verifying.clone());
        if self.quitting.load(Ordering::SeqCst) {
            return;
        }
        let id = {
            let mut s = self.state();
            let catalog = s.catalog();
            s.keys_message.clear();
            s.checks.begin(&catalog.keys, &catalog.providers)
        };
        self.render(Part::Keys);
        let app = self.clone();
        self.spawn(async move {
            let _guard = guard;
            let report = app.engine().check_keys().await;
            app.load_catalog_then(move |s| {
                let catalog = s.catalog();
                s.checks
                    .finish(id, report, &catalog.keys, &catalog.providers);
            })
            .await;
        });
    }

    // ------------------------------------------------------------ general

    pub fn set_auto_start(self: &Arc<Self>, on: bool) {
        let (app, engine) = (self.clone(), self.engine());
        self.core.write(
            async move { engine.set_settings(Settings { auto_start: on }).await },
            move |result| {
                app.state().general_error = result.err().map_or_default(|e| e.to_string());
                app.reload(Some(Page::General));
            },
        );
    }

    pub fn set_launch_at_login(self: &Arc<Self>, on: bool) {
        if self.quitting.load(Ordering::SeqCst) {
            return;
        }
        let seq = self.autostart_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let start = {
            let mut q = self.autostart_queue.lock().expect("autostart queue");
            if self.quitting.load(Ordering::SeqCst) {
                return;
            }
            q.pending.push_back((seq, on));
            if q.running {
                false
            } else {
                q.running = true;
                true
            }
        };
        if !start {
            return;
        }
        let app = self.clone();
        self.spawn(async move {
            loop {
                let next = {
                    let mut q = app.autostart_queue.lock().expect("autostart queue");
                    if app.quitting.load(Ordering::SeqCst) {
                        q.pending.clear();
                        q.running = false;
                        None
                    } else if let Some(item) = q.pending.pop_front() {
                        Some(item)
                    } else {
                        q.running = false;
                        None
                    }
                };
                let Some((seq, on)) = next else {
                    break;
                };
                let config_home = app.config_home.clone();
                let exe = app.exe.clone();
                let outcome = tokio::task::spawn_blocking(move || {
                    let result = desktop::set_autostart(&config_home, &exe, on);
                    let enabled = desktop::autostart_enabled(&config_home);
                    (result, enabled)
                })
                .await;
                if let Ok((result, enabled)) = outcome
                    && app.autostart_seq.load(Ordering::SeqCst) == seq
                {
                    {
                        let mut s = app.state();
                        s.general_error = result
                            .err()
                            .map_or_default(|e| format!("Launch at login: {e}"));
                        s.launch_at_login = enabled;
                    }
                    app.render(Part::General);
                }
            }
        });
    }
}

/// Runs the app until Quit, which exits the process.
pub fn run(
    runtime: &Runtime,
    engine: EngineHandle,
    owner: Owner,
    locations: &Locations,
) -> ExitCode {
    let window = match AppWindow::new() {
        Ok(window) => window,
        Err(e) => {
            eprintln!("error: opening the window: {e}");
            return ExitCode::FAILURE;
        }
    };
    let _guard = runtime.enter();
    let (outputs, mut output_rx) = mpsc::unbounded_channel();
    let core = Core::start(engine, move |output| {
        let _ = outputs.send(output);
    });
    let (events, mut event_rx) = mpsc::unbounded_channel();
    let initial = crate::presenter::tray_state::tray_state(&RunView::default());
    let tray = KsniTray::spawn(
        initial,
        menu(&Load::Loading, None),
        events,
        core.control.clone(),
    )
    .inspect_err(|e| tracing::warn!("no tray, window-only: {e}"))
    .ok();
    let tray_available = tray.is_some();
    let ui_state_path = locations.state_home.join(APP_ID).join("ui-state.toml");
    let initial_ui = ui_state::load(&ui_state_path);
    let app = Arc::new(App {
        core,
        state: Mutex::new(State {
            shell: Some(Shell {
                tray: tray_available,
            }),
            ui: initial_ui,
            ..State::default()
        }),
        window: window.as_weak(),
        rt: runtime.handle().clone(),
        tray: Mutex::new(tray.map(|t| Box::new(t) as Box<dyn Tray>)),
        notifier: Box::new(DesktopNotifier),
        usage: UsageLog::default(),
        ui_state_path,
        last_ui: Mutex::new(initial_ui),
        ui_state_write: Arc::new(Mutex::new(UiStateWriter::default())),
        config_home: locations.config_home.clone(),
        exe: std::env::current_exe().unwrap_or_else(|_| PathBuf::from(APP_ID)),
        quitting: AtomicBool::new(false),
        verifying: Arc::new(AtomicUsize::new(0)),
        autostart_seq: AtomicU64::new(0),
        autostart_queue: Mutex::new(AutostartQueue::default()),
    });
    slint_view::wire(&window, &app);

    let forward = app.clone();
    runtime.spawn(async move {
        while let Some(output) = output_rx.recv().await {
            forward.on_output(output);
        }
    });
    let events_app = app.clone();
    runtime.spawn(async move {
        while let Some(event) = event_rx.recv().await {
            events_app.tray_event(event);
        }
    });
    let show_app = app.clone();
    if let Err(e) = owner.serve(move || {
        let app = show_app.clone();
        async move {
            let (shown, wait) = oneshot::channel();
            app.show(None, Some(shown));
            wait.await.is_ok()
        }
    }) {
        eprintln!("error: single-instance socket: {e}");
        return ExitCode::FAILURE;
    }
    let auto = app.core.clone();
    runtime.spawn(async move { auto.auto_start().await });
    if tray_available {
        app.reload(None);
    } else {
        // Showing the window reads every page.
        app.render(Part::Notice);
        app.show(None, None);
    }
    if let Err(e) = slint::run_event_loop_until_quit() {
        eprintln!("error: {e}");
    }
    app.quit();
    // Quit exits the process; this only waits for it.
    std::thread::park();
    ExitCode::SUCCESS
}

#[cfg(test)]
pub(crate) mod tests;
