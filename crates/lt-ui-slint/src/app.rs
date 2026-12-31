//! The running app: the presenter, the Slint window, the tray and the single-instance socket
//! wired together. Window work runs on the Slint thread, engine work on the runtime.

use std::fs::OpenOptions;
use std::io;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lt_bootstrap::{Locations, locale_language, report_error};
use lt_engine::api::Delivery;
use lt_engine::{EngineHandle, Subscription};
use slint::winit_030::WinitWindowAccessor;
use slint::{CloseRequestResponse, ComponentHandle};
use tokio::runtime::{Handle, Runtime};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use crate::desktop::{APP_ID, LoginItem};
use crate::instance::Owner;
use crate::notifier::{DesktopNotifier, Notifier};
use crate::presenter::{Command, Desktop, Presenter, Started, View};
use crate::shutdown::{self, UsageLog};
use crate::texts::Texts;
use crate::tray::{self, Tray, TrayEvent, TrayState};
use crate::ui_state::{self, UiState};
use crate::view::{AppWindow, Screen, words};

/// `$XDG_STATE_HOME/live-translate`: the app log and the window size.
fn state_dir(locations: &Locations) -> PathBuf {
    locations.state_home.join(APP_ID)
}

/// Sends logs (warnings, and run ends of this crate) to `live-translate.log`, appending.
fn log_to_file(locations: &Locations) -> io::Result<()> {
    let dir = state_dir(locations);
    std::fs::create_dir_all(&dir)?;
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("live-translate.log"))?;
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
    if let Err(e) = log_to_file(locations) {
        eprintln!("warning: no app log: {e}");
    }
}

fn tray_state(view: &View) -> TrayState {
    TrayState {
        icon: view.icon,
        profile: view.profile.clone(),
    }
}

/// Stores each new size at `path`, one at a time, until the sender is gone.
async fn save_sizes(mut sizes: watch::Receiver<UiState>, path: PathBuf) {
    while sizes.changed().await.is_ok() {
        let (size, path) = (*sizes.borrow_and_update(), path.clone());
        let saved = tokio::task::spawn_blocking(move || {
            if let Err(e) = ui_state::save(&path, size) {
                tracing::warn!("saving the window size: {e}");
            }
        });
        let _ = saved.await;
    }
}

fn logical_size(w: &AppWindow) -> (u32, u32) {
    let size = w.window().size().to_logical(w.window().scale_factor());
    (size.width.round() as u32, size.height.round() as u32)
}

/// `saved` with the size of `w`, which shows the main page if `compact`.
fn remembered(w: &AppWindow, compact: bool, saved: UiState) -> UiState {
    let (width, height) = logical_size(w);
    if compact {
        UiState {
            main_width: width,
            ..saved
        }
    } else {
        UiState {
            width,
            height,
            ..saved
        }
    }
}

fn set_size(w: &AppWindow, (width, height): (u32, u32)) {
    w.window()
        .set_size(slint::LogicalSize::new(width as f32, height as f32));
}

/// The size of the monitor the window is on, in logical pixels.
fn screen(w: &AppWindow) -> Option<(u32, u32)> {
    w.window()
        .with_winit_window(|winit| {
            let monitor = winit.current_monitor()?;
            let size = monitor.size().to_logical::<u32>(monitor.scale_factor());
            Some((size.width, size.height))
        })
        .flatten()
}

/// What the window has been sized for.
#[derive(Debug, Clone, Copy, Default)]
struct Fitted {
    /// The main page and not one of the others.
    compact: bool,
    /// The height before and the one asked for. Any other one is the choice of the user.
    heights: Option<[u32; 2]>,
}

pub(crate) struct App {
    engine: EngineHandle,
    presenter: Presenter,
    texts: &'static Texts,
    rt: Handle,
    window: slint::Weak<AppWindow>,
    /// Until [`App::begin`] hands it to the task that follows the presenter.
    tray: Mutex<Option<Box<dyn Tray>>>,
    /// Without one the app is window-only: closing the window quits.
    has_tray: AtomicBool,
    usage: Arc<UsageLog>,
    /// The window size to open with, stored by `saving`; `None` once quitting.
    size: Mutex<Option<watch::Sender<UiState>>>,
    fitted: Mutex<Fitted>,
    saving: Mutex<Option<JoinHandle<()>>>,
    quitting: AtomicBool,
}

impl App {
    fn new(
        engine: EngineHandle,
        rt: Handle,
        window: &AppWindow,
        tray: Option<Box<dyn Tray>>,
        notifier: Box<dyn Notifier>,
        locations: &Locations,
    ) -> Arc<Self> {
        let locale_language = locale_language();
        let texts = Texts::of(locale_language.as_deref());
        let desktop = Desktop {
            login: LoginItem::of_user(locations),
            locale_language,
        };
        let Started {
            presenter,
            mut notifications,
            work,
        } = Presenter::start(engine.clone(), desktop);
        rt.spawn(work);
        let commands = presenter.clone();
        let screen = Screen::new(window, texts, move |command| commands.send(command));
        if let Err(e) = slint::spawn_local(screen.follow(presenter.view())) {
            tracing::warn!("following the state: {e}");
        }
        let ui_state_path = state_dir(locations).join("ui-state.toml");
        let (size, sizes) = watch::channel(ui_state::load(&ui_state_path));
        let saving = rt.spawn(save_sizes(sizes, ui_state_path));
        let app = Arc::new(Self {
            engine,
            presenter,
            texts,
            rt,
            window: window.as_weak(),
            has_tray: AtomicBool::new(tray.is_some()),
            tray: Mutex::new(tray),
            usage: Arc::default(),
            size: Mutex::new(Some(size)),
            fitted: Mutex::default(),
            saving: Mutex::new(Some(saving)),
            quitting: AtomicBool::new(false),
        });
        let opened = app.clone();
        app.rt.spawn(async move {
            while let Some(notification) = notifications.recv().await {
                let app = opened.clone();
                let notice = words::notice(texts, &notification);
                notifier.show(notice, Box::new(move || app.show(None)));
            }
        });
        let follow = app.clone();
        window.on_content_changed(move || {
            if let Some(w) = follow.window.upgrade() {
                follow.follow_content(&w);
            }
        });
        let close = app.clone();
        window
            .window()
            .on_close_requested(move || close.close_requested());
        app
    }

    /// Follows the runs and the tray, answers later launches, and shows the window. `hidden`
    /// leaves it hidden when there is a tray and nothing needs to be set up.
    fn begin(
        self: &Arc<Self>,
        mut events: mpsc::UnboundedReceiver<TrayEvent>,
        owner: Owner,
        hidden: bool,
    ) -> io::Result<()> {
        let _guard = self.rt.enter();
        let app = self.clone();
        owner.serve(move || {
            let (shown, wait) = oneshot::channel();
            app.show(Some(shown));
            async move { wait.await.is_ok() }
        })?;
        self.rt
            .spawn(self.clone().log_usage(self.engine.subscribe()));
        let tray = self.tray.lock().expect("tray").take();
        if let Some(tray) = tray {
            let app = self.clone();
            std::thread::spawn(move || app.follow_tray(&*tray));
        }
        let app = self.clone();
        self.rt.spawn(async move {
            while let Some(event) = events.recv().await {
                app.tray_event(event);
            }
        });
        if hidden && self.has_tray() {
            let app = self.clone();
            self.rt.spawn(async move {
                // A config that cannot be read needs the user too.
                if app.engine.needs_setup().await != Ok(false) {
                    app.show(None);
                }
            });
        } else {
            self.show(None);
        }
        Ok(())
    }

    fn has_tray(&self) -> bool {
        self.has_tray.load(Ordering::SeqCst)
    }

    pub(crate) fn tray_event(self: &Arc<Self>, event: TrayEvent) {
        match event {
            TrayEvent::Open => self.show(None),
            TrayEvent::Start => self.presenter.send(Command::Start),
            TrayEvent::Stop => self.presenter.send(Command::Stop),
            TrayEvent::Quit => self.quit(),
            TrayEvent::HostLost => {
                self.has_tray.store(false, Ordering::SeqCst);
                self.show(None);
            }
        }
    }

    /// Writes the end of each run to the app log.
    async fn log_usage(self: Arc<Self>, mut events: Subscription) {
        while let Some(delivery) = events.recv().await {
            match delivery {
                Delivery::Event(event) => self.usage.event(&event),
                Delivery::Lagged(_) => self.usage.status(&self.engine.status().await),
            }
        }
    }

    /// Keeps the tray in step with the presenter, on a thread of its own: the tray host may
    /// never answer.
    fn follow_tray(&self, tray: &dyn Tray) {
        let mut views = self.presenter.view();
        let mut shown = TrayState::STOPPED;
        while self.has_tray() {
            let state = tray_state(&views.borrow_and_update());
            if state != shown {
                shown = state.clone();
                tray.set_state(state);
            }
            if self.rt.block_on(views.changed()).is_err() {
                return;
            }
        }
    }

    // ------------------------------------------------------------ window

    /// Remembers the window size and has it stored off the Slint thread.
    fn keep_size(&self, w: &AppWindow) {
        let compact = self.fitted.lock().expect("fitted").compact;
        if let Some(size) = &*self.size.lock().expect("window size") {
            let new = remembered(w, compact, *size.borrow());
            size.send_if_modified(|size| std::mem::replace(size, new) != new);
        }
    }

    /// Sizes the window for the open page: the main one is as high as its rows need.
    fn fit(&self, w: &AppWindow, screen: Option<(u32, u32)>) {
        let Some(saved) = self
            .size
            .lock()
            .expect("window size")
            .as_ref()
            .map(|size| *size.borrow())
        else {
            return;
        };
        let compact = w.get_compact();
        let (least, wanted) = if compact {
            let height = w.get_whole_height().ceil() as u32;
            (ui_state::MAIN_MIN_SIZE, (saved.main_width, height))
        } else {
            (ui_state::MIN_SIZE, (saved.width, saved.height))
        };
        let size = ui_state::clamp(wanted, least, screen);
        *self.fitted.lock().expect("fitted") = Fitted {
            compact,
            heights: Some([logical_size(w).1, size.1]),
        };
        w.set_least_width(least.0 as f32);
        w.set_least_height(least.1 as f32);
        set_size(w, size);
    }

    /// The page or the height of its content is another one.
    fn follow_content(self: &Arc<Self>, w: &AppWindow) {
        if !w.window().is_visible() {
            return;
        }
        let fitted = *self.fitted.lock().expect("fitted");
        if fitted.compact == w.get_compact() {
            let height = logical_size(w).1;
            let by_user = fitted
                .heights
                .is_none_or(|heights| !heights.contains(&height));
            if fitted.compact && !by_user {
                self.fit(w, screen(w));
            }
            return;
        }
        self.keep_size(w);
        self.fit(w, screen(w));
        // X11 refuses a size below the least one, which it learns only now.
        let (app, window) = (self.clone(), w.as_weak());
        slint::Timer::single_shot(Duration::ZERO, move || {
            if let Some(w) = window.upgrade() {
                app.fit(&w, screen(&w));
            }
        });
    }

    /// Shows the window at the remembered size fitted to the screen, or brings it up; `shown`
    /// fires once it is shown.
    fn show(self: &Arc<Self>, shown: Option<oneshot::Sender<()>>) {
        let app = self.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(w) = app.window.upgrade() else {
                return;
            };
            let notice = if app.has_tray() {
                ""
            } else {
                app.texts.no_tray
            };
            w.set_notice(notice.into());
            if w.window().is_visible() {
                // Wayland raises only a newly mapped window.
                app.keep_size(&w);
                let _ = w.hide();
            }
            if app.size.lock().expect("window size").is_none() {
                return;
            }
            app.fit(&w, None);
            if let Err(e) = w.show() {
                tracing::warn!("showing the window: {e}");
                return;
            }
            // The screen is known only once the window is on it.
            app.fit(&w, screen(&w));
            let _ = w.window().with_winit_window(|winit| {
                winit.set_minimized(false);
                winit.focus_window();
            });
            app.presenter.send(Command::Visible(true));
            if let Some(shown) = shown {
                let _ = shown.send(());
            }
        });
    }

    /// The window's close button: hides to the tray, or quits without one.
    fn close_requested(self: &Arc<Self>) -> CloseRequestResponse {
        if !self.has_tray() {
            // Hides the window too, once its size is read.
            self.quit();
            return CloseRequestResponse::KeepWindowShown;
        }
        if let Some(w) = self.window.upgrade() {
            self.keep_size(&w);
        }
        self.presenter.send(Command::Visible(false));
        CloseRequestResponse::HideWindow
    }

    /// Hides the window, stops the run and exits the process.
    fn quit(self: &Arc<Self>) {
        if self.quitting.swap(true, Ordering::SeqCst) {
            return;
        }
        shutdown::exit_in_time();
        // Dropping the size, once read, ends the saving.
        let size = self.size.lock().expect("window size").take();
        let saving = self.saving.lock().expect("saving").take();
        let window = self.window.clone();
        let compact = self.fitted.lock().expect("fitted").compact;
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(w) = window.upgrade()
                && w.window().is_visible()
            {
                if let Some(size) = size {
                    let new = remembered(&w, compact, *size.borrow());
                    size.send_replace(new);
                }
                let _ = w.hide();
            }
        });
        let app = self.clone();
        self.rt.spawn(async move {
            let saving = saving.expect("quits once");
            shutdown::shutdown(&app.engine, &app.usage, saving).await;
            shutdown::exit()
        });
    }
}

/// Runs the app until Quit, which exits the process; `hidden` as in [`App::begin`].
pub fn run(
    runtime: &Runtime,
    engine: EngineHandle,
    owner: Owner,
    locations: &Locations,
    hidden: bool,
) -> ExitCode {
    let window = match AppWindow::new() {
        Ok(window) => window,
        Err(e) => {
            report_error(&format!("opening the window: {e}"));
            return ExitCode::FAILURE;
        }
    };
    let texts = Texts::of(locale_language().as_deref());
    let (events, event_rx) = mpsc::unbounded_channel();
    let tray = tray::spawn(&events, texts)
        .inspect_err(|e| tracing::warn!("no tray, window-only: {e}"))
        .ok();
    let app = App::new(
        engine,
        runtime.handle().clone(),
        &window,
        tray,
        Box::new(DesktopNotifier { open: texts.open }),
        locations,
    );
    if let Err(e) = app.begin(event_rx, owner, hidden) {
        report_error(&format!("single-instance socket: {e}"));
        return ExitCode::FAILURE;
    }
    #[cfg(target_os = "macos")]
    {
        let app = app.clone();
        let _ = slint::invoke_from_event_loop(move || {
            crate::desktop::on_reopen(move || app.show(None));
        });
    }
    if let Err(e) = slint::run_event_loop_until_quit() {
        report_error(&e.to_string());
    }
    app.quit();
    // Quit exits the process; this only waits for it.
    std::thread::park();
    ExitCode::SUCCESS
}

#[cfg(test)]
pub(crate) mod tests;
