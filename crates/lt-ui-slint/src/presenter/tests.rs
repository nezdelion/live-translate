//! The presenter over an engine on fakes, on a paused clock.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use lt_engine::config::{DeviceKind, Direction, Profile, Tier};
use lt_engine::ports::{Endpoint, EndpointKind, HostServices, RunInfo, RunLease};
use lt_engine::provider::SessionEvent;
use lt_testkit::{Connect, FaultyHost, Layout, chunk, fatal, lock};
use tokio::task::JoinHandle;

use super::*;
use crate::testing::Env;
use crate::tray::Icon;

mod rows;
mod settings;
mod wizard;

const CONFIG: &str = r#"
last_profile = "main"

[providers.p]
kind = "fake"
price_input_per_min = 60.0

[keys.paid]
provider = "p"
tier = "paid"
env_var = "PAID"

[keys.free]
provider = "p"
tier = "free"
env_var = "FREE"

[keys.empty]
provider = "p"
tier = "free"
env_var = "EMPTY"

[[devices]]
id = "lt_listen"
kind = "speaker"
description = "LT · App sound"
passthrough = "speakers"

[[devices]]
id = "lt_speak"
kind = "mic"
description = "LT · Translated mic"
passthrough = "mic"

[[devices]]
id = "lt_listen_2"
kind = "speaker"
description = "LT · TV"

[[profiles]]
name = "home"
[[profiles.directions]]
id = "listen"
input = "lt_listen"
target_language = "fr"
key = "paid"
output = "headphones"

[[profiles]]
name = "main"
[[profiles.directions]]
id = "listen"
input = "lt_listen"
target_language = "ru"
key = "paid"
output = "speakers"
[[profiles.directions]]
id = "speak"
input = "mic"
target_language = "en"
key = "free"
output = "lt_speak"
[[profiles.directions]]
id = "listen_2"
input = "lt_listen_2"
target_language = "de"
key = "paid"
"#;

fn desktop(root: &Path) -> Desktop {
    Desktop {
        login: LoginItem::at(&root.join("config")),
        locale_language: Some("ru".into()),
    }
}

struct Rig {
    temp: tempfile::TempDir,
    runtime_dir: PathBuf,
    env: Env,
    engine: EngineHandle,
    presenter: Presenter,
    notifications: mpsc::UnboundedReceiver<Notification>,
    worker: Option<JoinHandle<()>>,
    view: watch::Receiver<View>,
}

impl Rig {
    /// A presenter that has read `config`, with the window hidden.
    async fn new(config: &str) -> Self {
        let mut rig = Self::open(config, |_, _| {});
        rig.until(|v| {
            !v.keys.is_empty() && !v.outputs.is_empty() && v.control != Control::NoProfile
        })
        .await;
        rig
    }

    /// A presenter over fakes that `prepare` has changed; it has not read anything yet.
    fn open(config: &str, prepare: impl FnOnce(&Env, &Layout)) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let layout = Layout::new(temp.path());
        layout.write_config(config);
        let env = Env::at(temp.path());
        for name in ["speakers", "headphones"] {
            env.devices.foreign(name, EndpointKind::Sink);
        }
        for name in ["mic", "mic2"] {
            env.devices.foreign(name, EndpointKind::Source);
        }
        *lock(&env.devices.default_sink) = Some("speakers".into());
        prepare(&env, &layout);
        let engine = env.engine();
        let Started {
            presenter,
            notifications,
            work,
        } = Presenter::start(engine.clone(), desktop(temp.path()));
        let view = presenter.view();
        Self {
            temp,
            runtime_dir: layout.runtime_dir,
            env,
            engine,
            presenter,
            notifications,
            worker: Some(tokio::spawn(work)),
            view,
        }
    }

    /// `main` runs, applications use every LT device, and the window is visible.
    async fn running() -> Self {
        let mut rig = Self::new(CONFIG).await;
        rig.connect("lt_listen", &["Player"]);
        rig.connect("lt_speak", &["Zoom"]);
        rig.connect("lt_listen_2", &["Kodi"]);
        rig.send(Command::Visible(true));
        rig.send(Command::Start);
        rig.until(|v| v.rows.iter().all(|r| r.state == RowState::WaitingForSpeech))
            .await;
        rig
    }

    fn connect(&self, device: &str, applications: &[&str]) {
        let applications = applications.iter().map(|&a| a.to_owned()).collect();
        lock(&self.env.devices.clients).insert(device.into(), applications);
    }

    fn send(&self, command: Command) {
        self.presenter.send(command);
    }

    fn edit(&self, row: &str, edit: Edit) {
        let row = row.into();
        self.send(Command::Edit { row, edit });
    }

    async fn until(&mut self, condition: impl Fn(&View) -> bool) -> View {
        let found = time::timeout(Duration::from_secs(60), self.view.wait_for(&condition))
            .await
            .map(|v| v.unwrap().clone());
        found.unwrap_or_else(|_| panic!("never shown; last: {:#?}", *self.view.borrow()))
    }

    async fn until_state(&mut self, id: &str, state: RowState) -> View {
        self.until(|v| row(v, id).state == state).await
    }

    /// The view once everything already asked for is done.
    async fn settled(&mut self) -> View {
        time::sleep(Duration::from_millis(500)).await;
        self.view.borrow().clone()
    }

    /// Direction `id` of `main` as saved.
    async fn saved(&self, id: &str) -> Direction {
        let profiles = self.engine.profiles().await.unwrap();
        let main = profiles.into_iter().find(|p| p.name == "main").unwrap();
        main.directions.into_iter().find(|d| d.id == id).unwrap()
    }

    /// Opens the session of the row that captures `input`; returns the session's number.
    async fn speak(&self, input: &str) -> usize {
        let session = self.env.kind.session_count();
        self.env.audio.feed(input).send(chunk(1, true)).unwrap();
        while self.env.kind.session_count() == session {
            time::sleep(Duration::from_millis(1)).await;
        }
        session
    }

    /// Speech into `input` that nobody answers for as long as the engine waits.
    async fn speak_unanswered(&self, input: &str) {
        for _ in 0..60 {
            self.env.audio.feed(input).send(chunk(1, true)).unwrap();
            time::sleep(Duration::from_millis(100)).await;
        }
    }

    fn emit(&self, session: usize, event: SessionEvent) {
        self.env.kind.with_session(session, |s| s.emit(event));
    }

    /// Ids of the devices in the config.
    async fn devices(&self) -> Vec<String> {
        let list = self.engine.devices().await.unwrap();
        list.devices.into_iter().map(|s| s.device.id).collect()
    }

    async fn profiles(&self) -> Vec<Profile> {
        self.engine.profiles().await.unwrap()
    }

    fn passthrough_target(&self, device: &str) -> String {
        lock(&self.env.devices.loopbacks)[device][0].target.clone()
    }
}

fn row<'v>(view: &'v View, id: &str) -> &'v Row {
    view.rows
        .iter()
        .find(|r| r.id == id)
        .expect("row of the shown profile")
}

/// Holds the run lease as another process running `main`.
fn run_elsewhere(rig: &Rig) -> Box<dyn RunLease> {
    let run = RunInfo {
        pid: 1,
        run_id: 1,
        profile: Some("main".into()),
        endpoints: vec!["lt_listen".into()],
        keys: Vec::new(),
        providers: Vec::new(),
    };
    FaultyHost::new(&rig.runtime_dir)
        .acquire_run_lease(&run)
        .unwrap()
}

// ---------------------------------------------------------------- rows

#[tokio::test(start_paused = true)]
async fn a_call_and_a_tv_are_rows_in_config_order() {
    let rig = Rig::new(CONFIG).await;
    let view = rig.view.borrow().clone();
    assert_eq!(view.profile.as_deref(), Some("main"));
    let shown: Vec<_> = view
        .rows
        .iter()
        .map(|r| {
            (
                r.caption.clone(),
                r.from.as_deref().unwrap(),
                r.to.as_deref(),
                r.language.as_str(),
                r.key.as_str(),
                r.state.clone(),
            )
        })
        .collect();
    assert_eq!(
        shown,
        [
            (
                Caption::IHear,
                "LT · App sound",
                Some("speakers"),
                "ru",
                "paid",
                RowState::Stopped
            ),
            (
                Caption::TheyHearMe,
                "mic",
                Some("LT · Translated mic"),
                "en",
                "free",
                RowState::Stopped
            ),
            (
                Caption::Named("TV".into()),
                "LT · TV",
                None,
                "de",
                "paid",
                RowState::Stopped
            ),
        ]
    );
    let menu: Vec<_> = view
        .rows
        .iter()
        .map(|r| (r.device.clone(), r.original))
        .collect();
    assert_eq!(
        menu,
        [
            (
                RowDevice::Output(Some("speakers".into())),
                Original::On { volume: 0.15 }
            ),
            (
                RowDevice::Microphone("mic".into()),
                Original::On { volume: 0.0 }
            ),
            (RowDevice::Output(None), Original::Off),
        ]
    );
    // The hint for applications names these.
    let hints: Vec<_> = view.rows[..2].iter().map(|r| r.lt_device.clone()).collect();
    assert_eq!(
        hints,
        [
            Some(LtDevice {
                description: "LT · App sound".into(),
                kind: DeviceKind::Speaker
            }),
            Some(LtDevice {
                description: "LT · Translated mic".into(),
                kind: DeviceKind::Mic
            }),
        ]
    );
    let names = |endpoints: &[Endpoint]| -> Vec<String> {
        endpoints.iter().map(|e| e.name.clone()).collect()
    };
    assert_eq!(names(&view.outputs), ["speakers", "headphones"]);
    assert_eq!(names(&view.microphones), ["mic", "mic2"]);
}

#[tokio::test(start_paused = true)]
async fn a_row_between_real_devices_is_a_plain_translation() {
    let config = CONFIG
        .replace("input = \"lt_listen_2\"", "input = \"mic2\"")
        .replace("last_profile = \"main\"\n", "");
    let mut rig = Rig::new(&config).await;
    // Without a last profile the first one is active.
    assert_eq!(rig.view.borrow().profile.as_deref(), Some("home"));
    rig.send(Command::Pick("main".into()));
    let view = rig.until(|v| v.profile.as_deref() == Some("main")).await;
    let plain = row(&view, "listen_2");
    assert_eq!(plain.caption, Caption::Translation);
    assert_eq!(plain.lt_device, None);
    assert_eq!(plain.original, Original::Unavailable);
}

// ---------------------------------------------------------------- staying in sync

#[tokio::test(start_paused = true)]
async fn devices_are_polled_only_while_visible_or_running() {
    let mut rig = Rig::new(CONFIG).await;
    rig.settled().await;
    let observed = || rig.env.devices.observed.load(Ordering::SeqCst);
    let before = observed();
    time::sleep(Duration::from_secs(60)).await;
    assert_eq!(observed(), before, "hidden and stopped");

    rig.send(Command::Visible(true));
    time::sleep(Duration::from_secs(1)).await;
    let before = observed();
    time::sleep(Duration::from_secs(20)).await;
    assert_eq!(observed() - before, 10, "visible");

    rig.send(Command::Visible(false));
    rig.send(Command::Start);
    time::sleep(Duration::from_secs(5)).await;
    let before = observed();
    time::sleep(Duration::from_secs(20)).await;
    assert_eq!(observed() - before, 10, "running");
}

#[tokio::test(start_paused = true)]
async fn a_slow_device_read_is_not_doubled() {
    let mut rig = Rig::new(CONFIG).await;
    rig.settled().await;
    let (entered, release) = rig.env.devices.gate_observe();
    rig.send(Command::Visible(true));
    entered.await.unwrap();
    // The blocked read holds the paused clock back, so time is moved by hand.
    let before = rig.env.devices.observed.load(Ordering::SeqCst);
    for _ in 0..10 {
        time::advance(POLL).await;
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
    }
    assert_eq!(rig.env.devices.observed.load(Ordering::SeqCst), before);
    rig.connect("lt_speak", &["Zoom"]);
    release.send(()).unwrap();
    rig.send(Command::Start);
    rig.until_state("speak", RowState::WaitingForSpeech).await;
}

#[tokio::test(start_paused = true)]
async fn applications_that_come_and_go_are_seen_without_events() {
    let mut rig = Rig::running().await;
    rig.connect("lt_listen_2", &[]);
    let view = rig
        .until_state("listen_2", RowState::NothingConnected)
        .await;
    let tv = row(&view, "listen_2").lt_device.as_ref().unwrap();
    assert_eq!(tv.description, "LT · TV");
    rig.connect("lt_listen_2", &["Kodi"]);
    rig.until_state("listen_2", RowState::WaitingForSpeech)
        .await;
}

/// The worker runs only while polled here, so it can be made to fall behind.
#[tokio::test(start_paused = true)]
async fn missed_events_are_made_up_from_the_status() {
    let mut rig = Rig::new(CONFIG).await;
    rig.worker.take().unwrap().abort();
    let Started {
        presenter, work, ..
    } = Presenter::start(rig.engine.clone(), desktop(rig.temp.path()));
    rig.view = presenter.view();
    rig.presenter = presenter;
    let mut work = Box::pin(work);

    rig.engine
        .start(StartRequest::Profile("main".into()))
        .await
        .unwrap();
    tokio::select! {
        () = &mut work => unreachable!("runs while the presenter lives"),
        _ = rig.until(|v| {
            v.rows.iter().any(|r| r.id == "speak" && r.state != RowState::Stopped)
                && !v.keys.is_empty()
        }) => {}
    }

    rig.env.kind.script(Connect::Fail(fatal()));
    let mut events = rig.engine.subscribe();
    rig.env.audio.feed("mic").send(chunk(1, true)).unwrap();
    let failed = |d| {
        matches!(d, Some(Delivery::Event(e)) if matches!(
            e.kind,
            EventKind::State { state: DirectionState::Error, .. }
        ))
    };
    while !failed(events.recv().await) {}
    let session = rig.speak("lt_listen").await;
    for _ in 0..2000 {
        rig.emit(session, SessionEvent::Said("la".into()));
    }
    time::sleep(Duration::from_secs(1)).await;

    let view = tokio::select! {
        () = &mut work => unreachable!("runs while the presenter lives"),
        view = rig.until(|v| row(v, "speak").state.needs_attention()) => view,
    };
    assert_eq!(
        row(&view, "speak").state,
        RowState::Failed(Cause::KeyRejected),
        "the status names the cause"
    );
    assert_eq!(view.icon, Icon::Attention);
}

#[tokio::test(start_paused = true)]
async fn an_error_that_ends_the_run_stays_until_the_next_start() {
    let config = CONFIG.replace("last_profile = \"main\"", "last_profile = \"home\"");
    let mut rig = Rig::new(&config).await;
    rig.connect("lt_listen", &["Player"]);
    rig.send(Command::Visible(true));
    rig.send(Command::Start);
    rig.until_state("listen", RowState::WaitingForSpeech).await;

    rig.env.kind.script(Connect::Fail(fatal()));
    let loud = chunk(1, true);
    rig.env.audio.feed("lt_listen").send(loud).unwrap();
    let rejected = RowState::Failed(Cause::KeyRejected);
    rig.until(|v| v.control == Control::Start).await;
    let view = rig.settled().await;
    assert_eq!(row(&view, "listen").state, rejected);
    assert_eq!(view.icon, Icon::Stopped);

    // It belongs to the profile that ran, although `main` has a row with the same id.
    rig.send(Command::Pick("main".into()));
    let view = rig.until(|v| v.profile.as_deref() == Some("main")).await;
    assert_eq!(row(&view, "listen").state, RowState::Stopped);
    rig.send(Command::Pick("home".into()));
    rig.until_state("listen", rejected).await;

    rig.send(Command::Start);
    rig.until_state("listen", RowState::WaitingForSpeech).await;
}

// ---------------------------------------------------------------- start, stop, profiles

#[tokio::test(start_paused = true)]
async fn picking_a_profile_switches_the_run_or_only_shows_it() {
    let mut rig = Rig::new(CONFIG).await;
    rig.connect("lt_listen", &["Player"]);
    rig.send(Command::Pick("home".into()));
    rig.until(|v| v.profile.as_deref() == Some("home")).await;
    let view = rig.settled().await;
    assert_eq!(view.control, Control::Start);
    assert!(rig.engine.status().await.run.is_none());

    rig.send(Command::Pick("main".into()));
    rig.send(Command::Start);
    rig.until_state("listen", RowState::WaitingForSpeech).await;
    rig.send(Command::Pick("home".into()));
    let view = rig
        .until(|v| {
            v.profile.as_deref() == Some("home")
                && row(v, "listen").state == RowState::WaitingForSpeech
        })
        .await;
    assert_eq!(view.rows.len(), 1);
    let run = rig.engine.status().await.run.unwrap();
    assert_eq!(run.profile.as_deref(), Some("home"));

    // It stays the active one after the run.
    rig.send(Command::Stop);
    let view = rig.until(|v| v.control == Control::Start).await;
    assert_eq!(view.profile.as_deref(), Some("home"));
}

#[tokio::test(start_paused = true)]
async fn start_is_not_offered_when_every_row_is_off() {
    let mut rig = Rig::new(CONFIG).await;
    rig.send(Command::Pick("home".into()));
    rig.edit("listen", Edit::Enabled(false));
    let view = rig.until(|v| v.control == Control::AllRowsOff).await;
    assert_eq!(row(&view, "listen").state, RowState::Off);
    rig.edit("listen", Edit::Enabled(true));
    rig.until(|v| v.control == Control::Start).await;
}

#[tokio::test(start_paused = true)]
async fn a_run_in_a_terminal_is_shown_and_ends() {
    // No device has passthrough here, so no device tells of the other run.
    let config: String = CONFIG
        .lines()
        .filter(|l| !l.starts_with("passthrough"))
        .flat_map(|l| [l, "\n"])
        .collect();
    let mut rig = Rig::new(&config).await;
    let lease = run_elsewhere(&rig);
    // Hidden, the presenter does not look, so the start finds it out.
    rig.send(Command::Start);
    let view = rig
        .until(|v| matches!(v.control, Control::RunsElsewhere(_)))
        .await;
    assert!(matches!(
        view.problem,
        Some(Problem::Start(ApiError::RunElsewhere(_)))
    ));
    rig.edit("listen", Edit::Language("de".into()));
    rig.until(|v| {
        let listen = row(v, "listen");
        matches!(listen.refused, Some(ApiError::RunElsewhere(_))) && listen.language == "ru"
    })
    .await;

    rig.send(Command::Visible(true));
    drop(lease);
    let view = rig.until(|v| v.control == Control::Start).await;
    assert_eq!(view.problem, None);
}

#[tokio::test(start_paused = true)]
async fn a_start_refused_by_a_run_elsewhere_leaves_the_original() {
    let mut rig = Rig::running().await;
    rig.send(Command::Stop);
    rig.until(|v| v.control == Control::Start).await;
    rig.settled().await;
    rig.send(Command::Pick("home".into()));
    let _lease = run_elsewhere(&rig);
    rig.send(Command::Start);
    let view = rig.until(|v| v.problem.is_some()).await;
    assert_eq!(view.rows[0].original_problem, None);
    assert_eq!(rig.passthrough_target("lt_listen"), "speakers");
}

#[tokio::test(start_paused = true)]
async fn a_failed_start_tells_why() {
    let config = CONFIG.replace("last_profile = \"main\"", "last_profile = \"home\"");
    let mut rig = Rig::new(&config).await;
    rig.edit("listen", Edit::Key("empty".into()));
    rig.send(Command::Start);
    let view = rig.until(|v| v.problem.is_some()).await;
    assert!(matches!(&view.problem, Some(Problem::Start(e)) if e.to_string().contains("no value")));
    assert_eq!(view.control, Control::Start);
    assert!(row(&view, "listen").key_empty);
}

#[tokio::test(start_paused = true)]
async fn stop_overtakes_a_start_that_is_still_moving_the_original() {
    let mut rig = Rig::new(CONFIG).await;
    rig.send(Command::Pick("home".into()));
    let (entered, release) = rig.env.host.gate_state_lock();
    rig.send(Command::Start);
    entered.await.unwrap();
    assert_eq!(rig.view.borrow().control, Control::Stop);
    assert_eq!(rig.view.borrow().rows[0].state, RowState::Starting);
    rig.send(Command::Stop);
    rig.until(|v| v.control == Control::Start).await;
    release.send(()).unwrap();
    rig.settled().await;
    assert!(rig.engine.status().await.run.is_none());
}

// ---------------------------------------------------------------- row edits

#[tokio::test(start_paused = true)]
async fn a_new_language_restarts_only_its_row() {
    let mut rig = Rig::running().await;
    let mut events = rig.engine.subscribe();
    rig.edit("speak", Edit::Language("de".into()));
    rig.until(|v| {
        let speak = row(v, "speak");
        speak.language == "de" && !speak.saving && speak.state == RowState::WaitingForSpeech
    })
    .await;
    let mut restarted = Vec::new();
    while let Some(Some(Delivery::Event(event))) = events.recv().now_or_never() {
        if let EventKind::State { direction, .. } = event.kind {
            restarted.push(direction);
        }
    }
    restarted.dedup();
    assert_eq!(restarted, ["speak"]);
    assert_eq!(rig.saved("speak").await.target_language, "de");
}

#[tokio::test(start_paused = true)]
async fn a_refused_change_keeps_the_old_value_until_the_next_one() {
    let mut rig = Rig::running().await;
    rig.edit("listen", Edit::Key("nonsense".into()));
    let view = rig.until(|v| row(v, "listen").refused.is_some()).await;
    let listen = row(&view, "listen");
    assert_eq!((listen.key.as_str(), listen.saving), ("paid", false));
    assert_eq!(listen.state, RowState::WaitingForSpeech);
    rig.edit("listen", Edit::Key("free".into()));
    let view = rig.until(|v| row(v, "listen").key == "free").await;
    assert_eq!(row(&view, "listen").refused, None);
}

#[tokio::test(start_paused = true)]
async fn a_key_without_a_value_stays_with_the_error_and_other_rows_run() {
    let mut rig = Rig::running().await;
    rig.edit("listen_2", Edit::Key("empty".into()));
    let view = rig
        .until_state("listen_2", RowState::Failed(Cause::KeyEmpty))
        .await;
    let tv = row(&rig.settled().await, "listen_2").clone();
    assert_eq!((tv.key.as_str(), tv.key_empty), ("empty", true));
    assert_eq!(tv.refused, None);
    assert_eq!(view.icon, Icon::Attention);
    for id in ["listen", "speak"] {
        assert_eq!(row(&view, id).state, RowState::WaitingForSpeech);
    }
}

#[tokio::test(start_paused = true)]
async fn a_rejected_key_is_shown_on_its_row_and_other_rows_run() {
    let mut rig = Rig::running().await;
    rig.env.kind.script(Connect::Fail(fatal()));
    let loud = chunk(1, true);
    rig.env.audio.feed("lt_listen_2").send(loud).unwrap();
    let view = rig
        .until_state("listen_2", RowState::Failed(Cause::KeyRejected))
        .await;
    assert_eq!(row(&view, "listen").state, RowState::WaitingForSpeech);
    assert_eq!(view.icon, Icon::Attention);
}

#[tokio::test(start_paused = true)]
async fn a_slow_change_leaves_the_other_controls_working() {
    let mut rig = Rig::running().await;
    let (entered, release) = rig.env.host.gate_state_lock();
    rig.edit("listen", Edit::Language("de".into()));
    entered.await.unwrap();
    rig.until(|v| row(v, "listen").saving).await;
    rig.send(Command::Stop);
    rig.until(|v| v.control == Control::Start).await;
    assert!(row(&rig.view.borrow(), "listen").saving);
    release.send(()).unwrap();
    rig.until(|v| row(v, "listen").language == "de" && !row(v, "listen").saving)
        .await;
}

// ---------------------------------------------------------------- the original

#[tokio::test(start_paused = true)]
async fn new_headphones_get_the_translation_and_the_original() {
    let mut rig = Rig::running().await;
    rig.edit("listen", Edit::Output(Some("headphones".into())));
    let view = rig
        .until(|v| row(v, "listen").to.as_deref() == Some("headphones"))
        .await;
    assert_eq!(row(&view, "listen").original_problem, None);
    rig.until_state("listen", RowState::WaitingForSpeech).await;
    let playing = lock(&rig.env.outputs.routes).last().cloned().flatten();
    assert_eq!(playing.as_deref(), Some("headphones"));
    assert_eq!(rig.passthrough_target("lt_listen"), "headphones");

    // The system output is a device too.
    rig.edit("listen", Edit::Output(None));
    rig.until(|v| row(v, "listen").to.is_none()).await;
    assert_eq!(rig.passthrough_target("lt_listen"), "speakers");
}

#[tokio::test(start_paused = true)]
async fn a_new_microphone_gives_the_original_too() {
    let mut rig = Rig::running().await;
    rig.edit("speak", Edit::Microphone("mic2".into()));
    let view = rig
        .until(|v| row(v, "speak").from.as_deref() == Some("mic2"))
        .await;
    assert_eq!(row(&view, "speak").original_problem, None);
    assert_eq!(rig.passthrough_target("lt_speak"), "mic2");
}

#[tokio::test(start_paused = true)]
async fn an_original_that_cannot_move_is_shown_and_the_translation_goes_on() {
    let mut rig = Rig::running().await;
    let fail = &rig.env.devices.fail_loopback;
    fail.store(true, Ordering::SeqCst);
    rig.edit("listen", Edit::Output(Some("headphones".into())));
    let view = rig
        .until(|v| row(v, "listen").original_problem.is_some())
        .await;
    let listen = row(&view, "listen");
    assert!(matches!(
        listen.original_problem,
        Some(OriginalProblem::Failed(_))
    ));
    assert_eq!(listen.to.as_deref(), Some("headphones"));
    assert_eq!(listen.refused, None);
    rig.until_state("listen", RowState::WaitingForSpeech).await;
    let playing = lock(&rig.env.outputs.routes).last().cloned().flatten();
    assert_eq!(playing.as_deref(), Some("headphones"));
}

#[tokio::test(start_paused = true)]
async fn starting_a_profile_moves_the_original_to_its_output() {
    let mut rig = Rig::running().await;
    assert_eq!(rig.passthrough_target("lt_listen"), "speakers");
    rig.send(Command::Pick("home".into()));
    rig.until(|v| v.rows.len() == 1 && v.rows[0].state == RowState::WaitingForSpeech)
        .await;
    assert_eq!(rig.passthrough_target("lt_listen"), "headphones");
    assert_eq!(rig.view.borrow().rows[0].original_problem, None);
}

/// The change of the original under way cannot be called back, so the next start has to follow it.
#[tokio::test(start_paused = true)]
async fn a_cancelled_start_does_not_move_the_original_of_the_next_one() {
    let mut rig = Rig::running().await;
    rig.send(Command::Stop);
    rig.until(|v| v.control == Control::Start).await;
    rig.send(Command::Pick("home".into()));
    let (entered, release) = rig.env.host.gate_state_lock();
    rig.send(Command::Start);
    entered.await.unwrap();

    rig.send(Command::Stop);
    rig.until(|v| v.control == Control::Start).await;
    rig.send(Command::Pick("main".into()));
    rig.send(Command::Start);
    // The blocked change holds the paused clock back.
    for _ in 0..300 {
        tokio::task::yield_now().await;
        std::thread::sleep(Duration::from_millis(1));
    }
    release.send(()).unwrap();
    rig.until(|v| {
        v.profile.as_deref() == Some("main") && row(v, "listen").state == RowState::WaitingForSpeech
    })
    .await;
    rig.settled().await;
    assert_eq!(rig.passthrough_target("lt_listen"), "speakers");
}

#[tokio::test(start_paused = true)]
async fn a_start_with_every_row_off_leaves_the_original_in_place() {
    let mut rig = Rig::running().await;
    rig.send(Command::Stop);
    rig.until(|v| v.control == Control::Start).await;
    rig.send(Command::Pick("home".into()));
    rig.edit("listen", Edit::Enabled(false));
    rig.until(|v| v.control == Control::AllRowsOff).await;
    rig.send(Command::Start);
    rig.until(|v| matches!(v.problem, Some(Problem::Start(_))))
        .await;
    assert_eq!(rig.passthrough_target("lt_listen"), "speakers");
}

#[tokio::test(start_paused = true)]
async fn the_system_output_that_is_an_lt_device_cannot_take_the_original() {
    let mut rig = Rig::running().await;
    *lock(&rig.env.devices.default_sink) = Some("lt_listen".into());
    rig.edit("listen_2", Edit::PlayOriginal(true));
    let problem = Some(OriginalProblem::NoDevice);
    rig.until(|v| row(v, "listen_2").original_problem == problem)
        .await;
    *lock(&rig.env.devices.default_sink) = Some("speakers".into());
    rig.edit("listen_2", Edit::PlayOriginal(true));
    rig.until(|v| {
        let tv = row(v, "listen_2");
        tv.original_problem.is_none() && tv.original == Original::On { volume: 0.15 }
    })
    .await;
    assert_eq!(rig.passthrough_target("lt_listen_2"), "speakers");
}

#[tokio::test(start_paused = true)]
async fn the_original_is_turned_off_without_a_restart() {
    let mut rig = Rig::running().await;
    let session = rig.speak("lt_listen").await;
    rig.edit("listen", Edit::PlayOriginal(false));
    rig.until(|v| row(v, "listen").original == Original::Off)
        .await;
    rig.settled().await;
    assert_eq!(rig.env.devices.passthrough_volume("lt_listen"), None);
    let closed = |s: &lt_testkit::FakeSessionHandle| s.closed.load(Ordering::SeqCst);
    assert!(!rig.env.kind.with_session(session, closed));
    assert_eq!(rig.env.kind.session_count(), session + 1);
}

#[tokio::test(start_paused = true)]
async fn the_slider_changes_the_volume_without_a_restart() {
    let mut rig = Rig::running().await;
    let session = rig.speak("lt_listen").await;
    rig.edit("listen", Edit::OriginalVolume(0.3));
    rig.until(|v| row(v, "listen").original == Original::On { volume: 0.3 })
        .await;
    rig.settled().await;
    let volume = rig.env.devices.passthrough_volume("lt_listen").unwrap();
    assert!((volume - 0.3).abs() < 1e-9, "{volume}");
    let closed = |s: &lt_testkit::FakeSessionHandle| s.closed.load(Ordering::SeqCst);
    assert!(!rig.env.kind.with_session(session, closed));
    assert_eq!(rig.env.kind.session_count(), session + 1);
}

// ---------------------------------------------------------------- what goes on in the run

#[tokio::test(start_paused = true)]
async fn a_translating_row_shows_the_last_phrase() {
    let mut rig = Rig::running().await;
    let session = rig.speak("lt_listen").await;
    rig.until_state("listen", RowState::Translating { phrase: None })
        .await;
    let phrase = |text: &str| RowState::Translating {
        phrase: Some(text.into()),
    };
    rig.emit(session, SessionEvent::Heard("Guten Tag".into()));
    rig.emit(session, SessionEvent::Said("Good ".into()));
    rig.emit(session, SessionEvent::Said("day".into()));
    rig.until_state("listen", phrase("Good day")).await;
    rig.emit(session, SessionEvent::TurnComplete);
    rig.emit(session, SessionEvent::Said("Bye".into()));
    rig.until_state("listen", phrase("Bye")).await;
}

#[tokio::test(start_paused = true)]
async fn a_lost_translation_warns_who_gets_the_voice() {
    let mut rig = Rig::running().await;
    assert_eq!(rig.settled().await.untranslated_voice, [] as [&str; 0]);
    rig.speak_unanswered("mic").await;
    let view = rig.until(|v| !v.untranslated_voice.is_empty()).await;
    assert_eq!(view.untranslated_voice, ["Zoom"]);
    assert_eq!(
        row(&view, "speak").state,
        RowState::NoAnswer {
            original_plays: true
        }
    );
    assert_eq!(view.icon, Icon::Attention);
}

#[tokio::test(start_paused = true)]
async fn without_passthrough_a_silent_provider_does_not_claim_the_original() {
    let mut rig = Rig::running().await;
    rig.speak_unanswered("lt_listen_2").await;
    let view = rig.settled().await;
    assert_eq!(
        row(&view, "listen_2").state,
        RowState::Translating { phrase: None }
    );
}

#[tokio::test(start_paused = true)]
async fn the_voice_warning_needs_an_application_and_not_a_run() {
    let mut rig = Rig::running().await;
    rig.connect("lt_speak", &[]);
    rig.send(Command::Stop);
    rig.until(|v| v.control == Control::Start).await;
    time::sleep(Duration::from_secs(5)).await;
    assert_eq!(rig.view.borrow().untranslated_voice, [] as [&str; 0]);

    rig.connect("lt_speak", &["Zoom"]);
    let view = rig.until(|v| !v.untranslated_voice.is_empty()).await;
    assert_eq!(view.untranslated_voice, ["Zoom"]);
    assert_eq!(view.icon, Icon::Stopped);
}

#[tokio::test(start_paused = true)]
async fn the_microphone_is_in_use_until_its_row_is_off() {
    let mut rig = Rig::new(CONFIG).await;
    assert!(!rig.view.borrow().microphone_in_use);
    rig.send(Command::Start);
    rig.until(|v| v.microphone_in_use).await;
    rig.edit("speak", Edit::Enabled(false));
    let view = rig.until(|v| !v.microphone_in_use).await;
    assert_eq!(view.control, Control::Stop);
    rig.until_state("speak", RowState::Off).await;
}

#[tokio::test(start_paused = true)]
async fn the_cost_includes_a_removed_row_and_outlives_the_run() {
    let mut rig = Rig::running().await;
    assert_eq!(rig.view.borrow().cost_usd, None);
    // One second of sound at $60 a minute, in chunks of 0.1 s.
    rig.speak("lt_listen_2").await;
    for _ in 0..9 {
        let more = chunk(1, true);
        rig.env.audio.feed("lt_listen_2").send(more).unwrap();
    }
    let costs = |v: &View| v.cost_usd.is_some_and(|c| (c - 1.0).abs() < 1e-6);
    rig.until(costs).await;

    let profiles = rig.engine.profiles().await.unwrap();
    let mut main = profiles.into_iter().find(|p| p.name == "main").unwrap();
    main.directions.retain(|d| d.id != "listen_2");
    rig.engine.update_profile(main).await.unwrap();
    rig.send(Command::Visible(true));
    rig.until(|v| v.rows.len() == 2).await;
    assert!(costs(&rig.settled().await));
    rig.send(Command::Stop);
    rig.until(|v| v.control == Control::Start).await;
    assert!(costs(&rig.settled().await));
}
