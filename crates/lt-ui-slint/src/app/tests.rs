//! The app with a fake tray and notifier: tray events and notification
//! clicks reach the window state. A key value typed into the window never reaches the UI
//! state file or the logs; that runs in a child process, which owns the global log
//! subscriber.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use lt_engine::api::{ApiError, FatalError, Outcome, RunEnd};
use lt_engine::provider::ProviderErrorKind;
use slint::Weak;

use super::{App, State};
use crate::notifier::{Notifier, OPEN_ACTION, Open, route};
use crate::presenter::events::Output;
use crate::presenter::keys::AddForm;
use crate::presenter::notify::Notice;
use crate::presenter::reducer::{Effect, Ended};
use crate::presenter::run_control::Source;
use crate::presenter::tray_state::TrayState;
use crate::presenter::window::{Close, Shell};
use crate::presenter::{Core, Load, Page};
use crate::shutdown::UsageLog;
use crate::testing::{CONFIG, Env, until};
use crate::tray::{MenuItem, Tray, TrayEvent};

mod forms;
mod red2_races;
mod red2_simple;
mod red3;
mod red4;
mod run;
mod window;

const CHILD: &str = "LT_UI_KEY_CHILD";
const VALUE: &str = "synthetic-key-value-7f3a91";

pub(crate) struct Silent;

impl Notifier for Silent {
    fn show(&self, _: Notice, _: Open) {}
}

/// Keeps what the app shows until the test acts on it like a user.
struct Recorder(Arc<Mutex<Vec<(Notice, Open)>>>);

impl Notifier for Recorder {
    fn show(&self, notice: Notice, open: Open) {
        self.0.lock().unwrap().push((notice, open));
    }
}

struct NoTray;

impl Tray for NoTray {
    fn set_state(&self, _: &TrayState) {}
    fn set_menu(&self, _: Vec<MenuItem>) {}
}

/// The app as started with a tray (`tray` is its icon, if any), hidden, without a window;
/// files go under `root`. Runs on the current runtime.
pub(crate) fn app(
    core: Core,
    root: &Path,
    tray: Option<Box<dyn Tray>>,
    notifier: Box<dyn Notifier>,
) -> Arc<App> {
    Arc::new(App {
        core,
        state: Mutex::new(State {
            shell: Some(Shell { tray: true }),
            ..State::default()
        }),
        window: Weak::default(),
        rt: tokio::runtime::Handle::current(),
        tray: Mutex::new(tray),
        notifier,
        usage: UsageLog::default(),
        ui_state_path: root.join("ui-state.toml"),
        last_ui: Mutex::new(crate::ui_state::UiState::default()),
        ui_state_write: Arc::new(Mutex::new(super::UiStateWriter::default())),
        config_home: root.join("config"),
        exe: PathBuf::from("live-translate"),
        quitting: std::sync::atomic::AtomicBool::new(false),
        verifying: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        autostart_seq: std::sync::atomic::AtomicU64::new(0),
        autostart_queue: Mutex::new(super::AutostartQueue::default()),
    })
}

fn shown_on(app: &App, page: Page) -> bool {
    app.state().page == Some(page)
}

/// Wait for all writes already issued, including their completion callbacks.
async fn writes_finished(app: &App) {
    let (done, wait) = tokio::sync::oneshot::channel();
    app.core.writes.push(async move {
        let _ = done.send(());
    });
    wait.await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn losing_the_tray_host_while_hidden_shows_the_window_and_close_then_quits() {
    let env = Env::new();
    let temp = tempfile::tempdir().unwrap();
    let core = Core::start(env.engine(), |_| {});
    let app = app(core, temp.path(), Some(Box::new(NoTray)), Box::new(Silent));
    assert_eq!(app.state().shell.map(Shell::close), Some(Close::Hide));

    app.tray_event(TrayEvent::HostLost);
    until(|| shown_on(&app, Page::Run)).await;
    assert_eq!(app.state().shell.map(Shell::close), Some(Close::Quit));
    assert!(app.tray.lock().unwrap().is_none());

    app.tray_event(TrayEvent::About);
    until(|| shown_on(&app, Page::About)).await;
}

fn fatal(run_id: u64, kind: ProviderErrorKind) -> Output {
    Output::Effect(Effect::Ended(Ended {
        profile: Some("video".into()),
        end: RunEnd {
            run_id,
            outcome: Outcome::Fatal(FatalError {
                direction: Some('A'),
                key: Some("paid".into()),
                kind: Some(kind),
                message: "API key not valid".into(),
            }),
            usage: Vec::new(),
        },
    }))
}

#[tokio::test(flavor = "multi_thread")]
async fn notification_clicks_open_the_notice_page_and_dismissal_does_nothing() {
    let env = Env::new();
    let temp = tempfile::tempdir().unwrap();
    let notices = Arc::new(Mutex::new(Vec::new()));
    let core = Core::start(env.engine(), |_| {});
    let app = app(
        core,
        temp.path(),
        Some(Box::new(NoTray)),
        Box::new(Recorder(notices.clone())),
    );
    // What the desktop notifier does with the user's action; returns whether it opened.
    let act = |action: &str| {
        let (notice, open): (Notice, Open) = notices.lock().unwrap().pop().expect("notified");
        route(action, notice.page()).map(open).is_some()
    };

    app.on_output(fatal(1, ProviderErrorKind::InvalidKey));
    assert!(act("default"));
    until(|| shown_on(&app, Page::Keys)).await;

    assert_eq!(app.close_requested((900, 640), None), Close::Hide);
    app.on_output(Output::Effect(Effect::StartFailed {
        profile: Some("call".into()),
        source: Source::Tray,
        error: ApiError::Failed("endpoint `mic` not found".into()),
    }));
    assert!(act(OPEN_ACTION));
    until(|| shown_on(&app, Page::Run)).await;

    app.close_requested((900, 640), None);
    app.on_output(fatal(2, ProviderErrorKind::ModelConfig));
    assert!(!act("__closed"));
    assert!(!app.state().visible);
}

fn child(root: &Path) {
    super::log_to(&root.join("app.log")).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let env = Env::at(root, CONFIG);
    let _guard = runtime.enter();
    let app = app(
        Core::start(env.engine(), |_| {}),
        root,
        None,
        Box::new(Silent),
    );
    let has_key = |name: &str| {
        let s = app.state();
        matches!(&s.keys, Load::Ready(keys) if keys.iter().any(|k| k.name == name))
    };
    let add = |replace| AddForm {
        name: "typed",
        provider: 0,
        free: false,
        value: VALUE,
        env: "",
        replace,
    };
    runtime.block_on(async {
        app.reload(None);
        until(|| has_key("paid")).await;
        app.key_add(&add(false));
        until(|| has_key("typed")).await;
        app.key_add(&add(true));
        app.verify();
        until(|| !app.state().checks.checking() && app.state().keys_message.is_empty()).await;
    });
    app.close_requested((900, 640), None);
    assert!(root.join("ui-state.toml").exists());
}

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files(&path, out);
        } else {
            out.push(path);
        }
    }
}

#[test]
fn a_typed_key_value_never_reaches_the_ui_state_or_the_logs() {
    if let Ok(root) = std::env::var(CHILD) {
        child(Path::new(&root));
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let status = Command::new(std::env::current_exe().unwrap())
        .args([
            "app::tests::a_typed_key_value_never_reaches_the_ui_state_or_the_logs",
            "--exact",
            "--test-threads=1",
        ])
        .env(CHILD, temp.path())
        .env("RUST_LOG", "trace")
        .status()
        .unwrap();
    assert!(status.success());
    let log = std::fs::read_to_string(temp.path().join("app.log")).unwrap();
    assert!(log.contains("key `typed` saved"), "{log}");
    let mut all = Vec::new();
    files(temp.path(), &mut all);
    for path in all {
        let bytes = std::fs::read(&path).unwrap();
        assert!(
            !bytes.windows(VALUE.len()).any(|w| w == VALUE.as_bytes()),
            "{} contains the key value",
            path.display()
        );
    }
}
