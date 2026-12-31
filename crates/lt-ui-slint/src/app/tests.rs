//! The app on the testing backend of Slint with a fake tray: its events, the close button and
//! later launches reach the window and the engine.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use i_slint_backend_testing::{
    AccessibleRole, ElementHandle, ElementQuery, TestingBackend, TestingBackendOptions,
};
use lt_bootstrap::Locations;
use lt_engine::api::RunStatus;
use lt_engine::ports::CaptureEvent;
use lt_testkit::Layout;
use slint::platform::software_renderer::SoftwareRenderer;
use slint::platform::{
    EventLoopProxy, Platform, PlatformError, Renderer, WindowAdapter, WindowEvent,
};
use slint::{ComponentHandle, EventLoopError};
use tokio::runtime::Runtime;
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use super::{App, AppWindow};
use crate::instance;
use crate::notifier::{Notice, Notifier, Open};
use crate::testing::{Env, in_child, mark_quit, until};
use crate::texts::Texts;
use crate::tray::{Icon, Tray, TrayEvent, TrayState};
use crate::ui_state::{self, UiState};

struct FakeTray(watch::Sender<TrayState>);

impl Tray for FakeTray {
    fn set_state(&self, state: TrayState) {
        self.0.send_replace(state);
    }
}

type Shown = (Notice, Open);

struct FakeNotifier(std::sync::mpsc::Sender<Shown>);

impl Notifier for FakeNotifier {
    fn show(&self, notice: Notice, open: Open) {
        let _ = self.0.send((notice, open));
    }
}

/// The app in a child process, its window hidden.
pub(crate) struct Fixture {
    pub env: Env,
    pub rt: Runtime,
    pub app: Arc<App>,
    pub window: AppWindow,
    /// What the tray icon shows.
    tray: watch::Receiver<TrayState>,
    notices: Receiver<Shown>,
}

impl Fixture {
    pub fn new(root: &Path, with_tray: bool) -> Self {
        let (shown, tray) = watch::channel(TrayState::STOPPED);
        let fake = with_tray.then(|| Box::new(FakeTray(shown)) as Box<dyn Tray>);
        Self::with_tray(root, fake, tray)
    }

    fn with_tray(
        root: &Path,
        fake: Option<Box<dyn Tray>>,
        tray: watch::Receiver<TrayState>,
    ) -> Self {
        i_slint_backend_testing::init_integration_test_with_mock_time();
        Self::on_platform(root, fake, tray)
    }

    fn on_platform(
        root: &Path,
        fake: Option<Box<dyn Tray>>,
        tray: watch::Receiver<TrayState>,
    ) -> Self {
        let rt = Runtime::new().unwrap();
        let env = Env::at(root);
        let engine = {
            let _guard = rt.enter();
            env.engine()
        };
        let window = AppWindow::new().unwrap();
        let (notify, notices) = std::sync::mpsc::channel();
        let app = App::new(
            engine,
            rt.handle().clone(),
            &window,
            fake,
            Box::new(FakeNotifier(notify)),
            &Locations::from_env().unwrap(),
        );
        Self {
            env,
            rt,
            app,
            window,
            tray,
            notices,
        }
    }

    /// Starts the app as launch at login does; returns the sender of tray events.
    pub fn begin(&self) -> mpsc::UnboundedSender<TrayEvent> {
        self.begin_with(true)
    }

    fn begin_with(&self, hidden: bool) -> mpsc::UnboundedSender<TrayEvent> {
        let (events, event_rx) = mpsc::unbounded_channel();
        let owner = instance::acquire(&instance::dir().unwrap())
            .unwrap()
            .unwrap();
        self.app.begin(event_rx, owner, hidden).unwrap();
        events
    }

    /// Waits for `condition` while the event loop runs.
    pub fn until(&self, condition: impl Fn(&Self) -> bool) {
        until(|| {
            render_pending();
            condition(self)
        });
    }

    /// The button with this label.
    fn press(&self, label: &str) -> Option<ElementHandle> {
        ElementHandle::find_by_accessible_label(&self.window, label)
            .find(|e| e.accessible_role() == Some(AccessibleRole::Button))
    }

    /// The button that opens the options of the first row.
    fn options(&self) -> Option<ElementHandle> {
        ElementQuery::from_root(&self.window)
            .match_accessible_role(AccessibleRole::Button)
            .find_all()
            .into_iter()
            .find(|e| e.accessible_expandable() == Some(true))
    }

    fn visible(&self) -> bool {
        self.window.window().is_visible()
    }

    pub fn close(&self) {
        self.window
            .window()
            .dispatch_event(WindowEvent::CloseRequested);
    }

    fn icon(&self) -> Icon {
        self.tray.borrow().icon
    }

    pub fn running(&self) -> Option<RunStatus> {
        self.rt.block_on(self.app.engine.status()).run
    }
}

/// Runs everything already posted to the Slint thread.
fn render_pending() {
    slint::quit_event_loop().unwrap();
    slint::run_event_loop_until_quit().unwrap();
}

/// Runs the event loop until Quit ends the process.
pub(crate) fn run_until_exit() -> ! {
    slint::run_event_loop_until_quit().unwrap();
    panic!("the event loop ended before Quit");
}

pub(crate) fn state_file(root: &Path) -> std::path::PathBuf {
    root.join("state/live-translate/ui-state.toml")
}

#[test]
fn a_start_from_the_menu_shows_the_window() {
    in_child(|root| {
        let f = Fixture::new(root, true);
        let _events = f.begin_with(false);
        f.until(Fixture::visible);
        assert_eq!(f.window.get_notice(), "");
    });
}

#[test]
fn a_launch_at_login_leaves_only_the_tray() {
    in_child(|root| {
        let f = Fixture::new(root, true);
        let _events = f.begin();
        // Long enough to find out whether something needs to be set up.
        std::thread::sleep(Duration::from_millis(500));
        render_pending();
        assert!(!f.visible());
    });
}

#[test]
fn a_launch_at_login_shows_the_window_when_setup_is_needed() {
    in_child(|root| {
        Layout::new(root).write_config("");
        let f = Fixture::new(root, true);
        let _events = f.begin();
        f.until(Fixture::visible);
    });
}

#[test]
fn a_second_start_shows_the_hidden_window_of_the_first() {
    in_child(|root| {
        let f = Fixture::new(root, true);
        let _events = f.begin();
        render_pending();
        assert!(!f.visible());

        let dir = instance::dir().unwrap();
        assert!(instance::acquire(&dir).unwrap().is_none());
        let second = f.rt.spawn(async move {
            instance::activate(&dir, Instant::now() + instance::CLIENT_DEADLINE).await
        });
        f.until(|_| second.is_finished());
        assert_eq!(f.rt.block_on(second).unwrap(), Ok(()));
        assert!(f.visible());
    });
}

#[test]
fn closing_the_window_hides_it_and_translation_continues() {
    in_child(|root| {
        let f = Fixture::new(root, true);
        let events = f.begin();
        events.send(TrayEvent::Open).unwrap();
        events.send(TrayEvent::Start).unwrap();
        f.until(Fixture::visible);
        assert_eq!(f.window.get_notice(), "");
        f.env.speak();
        f.until(|f| f.icon() == Icon::Working);

        f.window
            .window()
            .set_size(slint::LogicalSize::new(500.0, 700.0));
        f.close();
        render_pending();
        assert!(!f.visible());
        assert!(f.running().is_some());
        assert!(f.app.has_tray());
        assert_eq!(f.icon(), Icon::Working);
        let size = UiState {
            main_width: 500,
            ..UiState::default()
        };
        f.until(|_| ui_state::load(&state_file(root)) == size);

        events.send(TrayEvent::Open).unwrap();
        f.until(Fixture::visible);
        assert_eq!(super::logical_size(&f.window).0, 500);
    });
}

/// Lets the window follow a change.
fn settle() {
    for _ in 0..3 {
        render_pending();
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(50));
    }
}

#[test]
fn the_main_page_is_as_high_as_its_rows_until_the_user_sizes_it() {
    in_child(|root| {
        let f = Fixture::new(root, true);
        let events = f.begin();
        events.send(TrayEvent::Open).unwrap();
        f.until(Fixture::visible);
        f.until(|f| f.options().is_some());
        settle();
        let whole = || f.window.get_whole_height().ceil() as u32;
        let size = || super::logical_size(&f.window);
        let closed = whole();
        assert_eq!(size(), (336, closed.max(240)));

        f.options().unwrap().invoke_accessible_default_action();
        settle();
        assert!(whole() > closed + 100);
        assert_eq!(size(), (336, whole()));
        f.options().unwrap().invoke_accessible_default_action();
        settle();
        assert_eq!(size(), (336, closed.max(240)));

        let window = f.window.window();
        window.set_size(slint::LogicalSize::new(400.0, 300.0));
        f.options().unwrap().invoke_accessible_default_action();
        settle();
        assert_eq!(size(), (400, 300), "the choice of the user stays");
    });
}

#[test]
fn the_other_pages_have_a_size_of_their_own() {
    in_child(|root| {
        let f = Fixture::new(root, true);
        let events = f.begin();
        events.send(TrayEvent::Open).unwrap();
        f.until(Fixture::visible);
        f.until(|f| f.press("Add translation").is_some());
        settle();
        let open = |button: &str| {
            f.press(button).unwrap().invoke_accessible_default_action();
            settle();
            super::logical_size(&f.window)
        };
        let main = super::logical_size(&f.window);
        assert_eq!(open("Settings"), (640, 640));
        let window = f.window.window();
        window.set_size(slint::LogicalSize::new(1000.0, 700.0));
        assert_eq!(open("Back"), main);
        assert_eq!(open("Settings"), (1000, 700));
        assert_eq!(open("Back"), main);
        let size = UiState {
            width: 1000,
            height: 700,
            ..UiState::default()
        };
        f.until(|_| ui_state::load(&state_file(root)) == size);
    });
}

#[test]
fn losing_the_tray_host_shows_the_window_with_a_notice_and_closing_it_quits() {
    let exited = in_child(|root| {
        let f = Fixture::new(root, true);
        let events = f.begin();
        events.send(TrayEvent::Start).unwrap();
        f.env.speak();
        f.until(|f| f.icon() == Icon::Working);
        assert!(!f.visible());

        events.send(TrayEvent::HostLost).unwrap();
        f.until(Fixture::visible);
        assert_eq!(f.window.get_notice(), Texts::of(None).no_tray);
        assert!(f.running().is_some());

        f.window
            .window()
            .set_size(slint::LogicalSize::new(500.0, 700.0));
        mark_quit();
        f.close();
        run_until_exit();
    });
    exited.assert_quit();
    assert_eq!(exited.log().matches("final usage").count(), 1);
    assert_eq!(
        ui_state::load(&state_file(exited.root.path())),
        UiState {
            main_width: 500,
            ..UiState::default()
        }
    );
}

#[test]
fn starting_without_a_tray_host_shows_the_window_with_a_notice() {
    in_child(|root| {
        let f = Fixture::new(root, false);
        let _events = f.begin();
        f.until(Fixture::visible);
        assert_eq!(f.window.get_notice(), Texts::of(None).no_tray);
    });
}

#[test]
fn the_tray_starts_and_stops_the_last_profile_with_the_window_hidden() {
    in_child(|root| {
        let f = Fixture::new(root, true);
        let events = f.begin();
        events.send(TrayEvent::Start).unwrap();
        let working = TrayState {
            icon: Icon::Working,
            profile: Some("video".into()),
        };
        f.until(|f| *f.tray.borrow() == working);
        assert!(!f.visible());

        events.send(TrayEvent::Stop).unwrap();
        f.until(|f| f.icon() == Icon::Stopped);
        assert_eq!(f.tray.borrow().profile.as_deref(), Some("video"));
        assert!(f.running().is_none());

        // Commands issued back to back reach the engine in that order.
        events.send(TrayEvent::Start).unwrap();
        events.send(TrayEvent::Stop).unwrap();
        events.send(TrayEvent::Open).unwrap();
        f.until(Fixture::visible);
        // Long enough for a start that came last to be running.
        std::thread::sleep(Duration::from_millis(300));
        assert!(f.running().is_none());
    });
}

#[test]
fn a_failed_start_from_the_tray_is_told_and_a_click_shows_the_window() {
    in_child(|root| {
        let config = Layout::new(root).config;
        let f = Fixture::new(root, true);
        let text = std::fs::read_to_string(&config).unwrap();
        std::fs::write(config, format!("{text}enabled = false\n")).unwrap();
        let events = f.begin();
        events.send(TrayEvent::Start).unwrap();
        let (notice, open) = f.notices.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(notice.summary, "Translation did not start");
        assert!(!f.visible());
        open();
        f.until(Fixture::visible);
    });
}

#[test]
fn stop_works_while_the_start_is_still_preparing() {
    in_child(|root| {
        let f = Fixture::new(root, true);
        let events = f.begin();
        let (entered, _release) = f.env.devices.gate_create();
        events.send(TrayEvent::Start).unwrap();
        f.rt.block_on(entered).unwrap();
        f.until(|f| f.icon() == Icon::Working);
        events.send(TrayEvent::Stop).unwrap();
        f.until(|f| f.icon() == Icon::Stopped);
    });
}

#[test]
fn the_tray_shows_that_a_row_needs_attention() {
    in_child(|root| {
        let f = Fixture::new(root, true);
        let events = f.begin();
        events.send(TrayEvent::Start).unwrap();
        f.env.speak();
        f.until(|f| f.icon() == Icon::Working);
        let source = f.env.audio.feed("video_in");
        source
            .send(CaptureEvent::Unavailable("gone".into()))
            .unwrap();
        f.until(|f| f.icon() == Icon::Attention);
        source.send(CaptureEvent::Available).unwrap();
        f.until(|f| f.icon() == Icon::Working);
    });
}

#[test]
fn the_window_size_is_read_once_at_start() {
    let size = |main_width| UiState {
        main_width,
        ..UiState::default()
    };
    in_child(|root| {
        ui_state::save(&state_file(root), size(500)).unwrap();
        let f = Fixture::new(root, true);
        let events = f.begin();
        ui_state::save(&state_file(root), size(400)).unwrap();
        events.send(TrayEvent::Open).unwrap();
        f.until(Fixture::visible);
        assert_eq!(super::logical_size(&f.window).0, 500);
    });
}

/// A window that records when it is mapped and unmapped.
struct MappedWindow {
    window: slint::Window,
    renderer: SoftwareRenderer,
    mapped: Rc<RefCell<Vec<bool>>>,
}

impl WindowAdapter for MappedWindow {
    fn window(&self) -> &slint::Window {
        &self.window
    }

    fn size(&self) -> slint::PhysicalSize {
        slint::PhysicalSize::new(900, 640)
    }

    fn renderer(&self) -> &dyn Renderer {
        &self.renderer
    }

    fn set_visible(&self, visible: bool) -> Result<(), PlatformError> {
        self.mapped.borrow_mut().push(visible);
        Ok(())
    }
}

type Posted = Option<Box<dyn FnOnce() + Send>>;

/// `None` ends the loop.
struct Proxy(std::sync::mpsc::Sender<Posted>);

impl EventLoopProxy for Proxy {
    fn quit_event_loop(&self) -> Result<(), EventLoopError> {
        self.0.send(None).unwrap();
        Ok(())
    }

    fn invoke_from_event_loop(&self, f: Box<dyn FnOnce() + Send>) -> Result<(), EventLoopError> {
        self.0.send(Some(f)).unwrap();
        Ok(())
    }
}

struct MappingPlatform {
    post: std::sync::mpsc::Sender<Posted>,
    posted: Receiver<Posted>,
    mapped: Rc<RefCell<Vec<bool>>>,
}

impl Platform for MappingPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let mapped = self.mapped.clone();
        Ok(Rc::<MappedWindow>::new_cyclic(|adapter| MappedWindow {
            window: slint::Window::new(adapter.clone()),
            renderer: SoftwareRenderer::new(),
            mapped,
        }))
    }

    fn run_event_loop(&self) -> Result<(), PlatformError> {
        while let Some(f) = self.posted.recv().unwrap() {
            f();
        }
        Ok(())
    }

    fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
        Some(Box::new(Proxy(self.post.clone())))
    }
}

#[test]
fn open_maps_a_window_that_is_already_visible_again() {
    in_child(|root| {
        let mapped = Rc::new(RefCell::new(Vec::new()));
        let (post, posted) = std::sync::mpsc::channel();
        slint::platform::set_platform(Box::new(MappingPlatform {
            post,
            posted,
            mapped: mapped.clone(),
        }))
        .unwrap();
        let (_, tray) = watch::channel(TrayState::STOPPED);
        let f = Fixture::on_platform(root, None, tray);
        f.app.show(None);
        render_pending();
        assert_eq!(*mapped.borrow(), [true]);
        f.app.show(None);
        render_pending();
        assert_eq!(*mapped.borrow(), [true, false, true]);
        assert!(f.visible());
    });
}

/// A tray whose host does not answer.
struct StuckTray(watch::Sender<bool>);

impl Tray for StuckTray {
    fn set_state(&self, _: TrayState) {
        self.0.send_replace(true);
        loop {
            std::thread::park();
        }
    }
}

#[test]
fn a_tray_host_that_does_not_answer_does_not_block_the_window() {
    in_child(|root| {
        let (stuck, waiting) = watch::channel(false);
        let (_, tray) = watch::channel(TrayState::STOPPED);
        let f = Fixture::with_tray(root, Some(Box::new(StuckTray(stuck))), tray);
        let events = f.begin();
        events.send(TrayEvent::Start).unwrap();
        until(|| *waiting.borrow());
        events.send(TrayEvent::Open).unwrap();
        f.until(Fixture::visible);
        f.close();
        render_pending();
        assert!(!f.visible());
    });
}

// Nothing in a folder can take the name of a pipe.
#[cfg(unix)]
#[test]
fn a_broken_activation_socket_refuses_to_start() {
    in_child(|root| {
        i_slint_backend_testing::init_integration_test_with_mock_time();
        let dir = instance::dir().unwrap();
        let owner = instance::acquire(&dir).unwrap().unwrap();
        std::fs::create_dir(dir.join("ui.sock")).unwrap();
        let rt = Runtime::new().unwrap();
        let engine = {
            let _guard = rt.enter();
            Env::at(root).engine()
        };
        let code = crate::run(&rt, engine, owner, &Locations::from_env().unwrap(), false);
        assert_eq!(code, std::process::ExitCode::FAILURE);
    });
}

/// An event loop that cannot take a request to show the window.
struct UnavailableLoop {
    backend: TestingBackend,
    second: Receiver<Result<(), String>>,
}

impl Platform for UnavailableLoop {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        self.backend.create_window_adapter()
    }

    fn run_event_loop(&self) -> Result<(), PlatformError> {
        let answer = self.second.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(
            answer.is_err(),
            "the second launch got ok without a window shown"
        );
        // Quit then ends the process.
        mark_quit();
        Ok(())
    }
}

#[test]
fn a_second_start_fails_when_the_window_cannot_be_shown() {
    let exited = in_child(|root| {
        let (answer, second) = std::sync::mpsc::channel();
        slint::platform::set_platform(Box::new(UnavailableLoop {
            backend: TestingBackend::new(TestingBackendOptions::default()),
            second,
        }))
        .unwrap();
        let dir = instance::dir().unwrap();
        let owner = instance::acquire(&dir).unwrap().unwrap();
        let rt = Runtime::new().unwrap();
        let engine = {
            let _guard = rt.enter();
            Env::at(root).engine()
        };
        rt.spawn(async move {
            let deadline = Instant::now() + instance::CLIENT_DEADLINE;
            answer
                .send(instance::activate(&dir, deadline).await)
                .unwrap();
        });
        let code = crate::run(&rt, engine, owner, &Locations::from_env().unwrap(), false);
        panic!("returned {code:?} instead of quitting");
    });
    exited.assert_quit();
}
