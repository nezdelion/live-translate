//! Test harness: an engine over `lt-testkit` fakes, and tests that run in a child process,
//! since Slint permits one event loop per process and Quit ends it.

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use lt_bootstrap::Locations;
use lt_engine::provider::ProviderRegistry;
use lt_engine::{Deps, EngineHandle, Paths};
use lt_testkit::{
    FAKE, FakeAudio, FakeDevices, FakeKind, FakeOutputs, FakeSecrets, FaultyHost, Layout, chunk,
    full_capabilities, lock,
};

const CONFIG: &str = r#"
[providers.p]
kind = "fake"
price_input_per_min = 0.0053
price_output_per_min = 0.0315

[keys.paid]
provider = "p"
tier = "paid"
env_var = "PAID"

[[devices]]
id = "video_in"
kind = "speaker"
description = "Video"

[[profiles]]
name = "video"
[[profiles.directions]]
id = "tv"
input = "video_in"
target_language = "ru"
key = "paid"
"#;

/// Fakes over files under a root dir, with profile `video`.
pub struct Env {
    paths: Paths,
    pub host: Arc<FaultyHost>,
    pub kind: Arc<FakeKind>,
    pub audio: Arc<FakeAudio>,
    pub outputs: Arc<FakeOutputs>,
    pub devices: Arc<FakeDevices>,
    pub secrets: Arc<FakeSecrets>,
}

impl Env {
    pub fn at(root: &Path) -> Self {
        let layout = Layout::new(root);
        if !layout.config.exists() {
            layout.write_config(CONFIG);
        }
        Self {
            host: FaultyHost::new(&layout.runtime_dir),
            paths: Paths {
                config: layout.config,
                keys: layout.keys,
            },
            kind: FakeKind::new(FAKE, full_capabilities()),
            audio: Arc::default(),
            outputs: Arc::default(),
            devices: Arc::default(),
            secrets: FakeSecrets::with_test_keys(),
        }
    }

    /// An engine on these fakes, on the current runtime.
    pub fn engine(&self) -> EngineHandle {
        let mut kinds = ProviderRegistry::default();
        kinds.register(self.kind.clone());
        lt_engine::start(Deps {
            audio: self.audio.clone(),
            outputs: self.outputs.clone(),
            devices: self.devices.clone(),
            passthrough: self.devices.clone(),
            host: self.host.clone(),
            secrets: self.secrets.clone(),
            kinds,
            paths: self.paths.clone(),
        })
    }

    /// Opens the session of the starting `video` profile with one loud chunk.
    pub fn speak(&self) {
        until(|| lock(&self.audio.feeds).contains_key("video_in"));
        self.audio.feed("video_in").send(chunk(1, true)).unwrap();
        until(|| self.kind.session_count() == 1);
    }
}

pub fn until(condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !condition() {
        assert!(Instant::now() < deadline, "condition holds in time");
        std::thread::sleep(Duration::from_millis(5));
    }
}

const CHILD: &str = "LT_UI_TEST_CHILD";
const QUIT_MARK: &str = "quit-now";
const DONE_MARK: &str = "scenario-done";

/// In a child: the next thing the test does is ask for Quit.
pub fn mark_quit() {
    println!("{QUIT_MARK}");
}

/// What a child process left behind.
pub struct Exited {
    pub root: tempfile::TempDir,
    /// From [`mark_quit`] to the end of the process.
    quit: Option<Duration>,
}

impl Exited {
    pub fn log(&self) -> String {
        let file = "state/live-translate/live-translate.log";
        std::fs::read_to_string(self.root.path().join(file)).unwrap()
    }

    /// The process ended by Quit, in time.
    pub fn assert_quit(&self) {
        let quit = self.quit.expect("child reached Quit");
        assert!(quit < Duration::from_secs(3), "{quit:?}");
    }
}

/// Runs `scenario` in a child process: the current test again, with throwaway directories,
/// no session bus and the app log on. The child fails if it hangs; after [`mark_quit`] the
/// scenario must not return.
pub fn in_child(scenario: impl FnOnce(&Path)) -> Exited {
    if let Some(root) = std::env::var_os(CHILD) {
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(20));
            eprintln!("the child hangs");
            std::process::abort();
        });
        crate::init_log(&Locations::from_env().unwrap());
        scenario(Path::new(&root));
        println!("{DONE_MARK}");
        std::process::exit(0);
    }
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            std::thread::current().name().unwrap(),
            "--exact",
            "--nocapture",
        ])
        .env_clear()
        .env(CHILD, root)
        // Otherwise the texts are in the language of the system on macOS and Windows.
        .env("LC_ALL", "en_US.UTF-8")
        .env("HOME", root)
        .env("TMPDIR", root)
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("XDG_RUNTIME_DIR", root.join("run"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path={}/no-bus", root.display()),
        )
        .stdout(Stdio::piped());
    // Windows itself needs it to load its libraries.
    #[cfg(windows)]
    command.env("SystemRoot", std::env::var_os("SystemRoot").unwrap());
    let mut child = command.spawn().unwrap();
    let mut quit = None;
    let mut output = String::new();
    for line in BufReader::new(child.stdout.take().unwrap()).lines() {
        let line = line.unwrap();
        if line.ends_with(QUIT_MARK) {
            quit = Some(Instant::now());
        }
        output.push_str(&line);
        output.push('\n');
    }
    let status = child.wait().unwrap();
    let quit = quit.map(|at| at.elapsed());
    assert!(
        status.success()
            && output.contains("running 1 test")
            && (quit.is_some() || output.contains(DONE_MARK)),
        "{status}\n{output}"
    );
    Exited { root: temp, quit }
}
