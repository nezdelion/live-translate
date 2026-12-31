//! In-process tests of `lt` on an engine over fake backends, one per cli scenario.

use std::collections::VecDeque;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lt_engine::api::StartRequest;
use lt_engine::provider::{ProviderRegistry, SessionEvent};
use lt_engine::{Deps, EngineHandle, Paths};
use lt_testkit::{
    FAKE, FakeAudio, FakeDevices, FakeKind, FakeOutputs, FakeSecrets, FaultyHost, Layout, chunk,
    fatal, full_capabilities, lock,
};
use tokio::sync::Notify;

use crate::{Console, FAILED, OK, RUN_ELSEWHERE, USAGE, run};

const CONFIG: &str = r#"
[providers.gemini]
kind = "fake"
price_input_per_min = 0.0053
price_output_per_min = 0.0315

[keys.paid]
provider = "gemini"
tier = "paid"
env_var = "PAID"

[keys.free]
provider = "gemini"
tier = "free"
env_var = "FREE"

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

type Editor = Box<dyn FnMut(&Path) + Send>;

/// A scripted terminal; clones share everything.
#[derive(Clone, Default)]
struct Screen {
    out: Arc<Mutex<Vec<String>>>,
    err: Arc<Mutex<Vec<String>>>,
    secrets: Arc<Mutex<VecDeque<String>>>,
    lines: Arc<Mutex<VecDeque<String>>>,
    interactive: Arc<AtomicBool>,
    answers: Arc<Mutex<VecDeque<bool>>>,
    editor: Arc<Mutex<Option<Editor>>>,
    /// Paths the editor was opened with.
    edited: Arc<Mutex<Vec<PathBuf>>>,
    interrupt: Arc<Notify>,
}

impl Console for Screen {
    fn out(&mut self, text: &str) {
        lock(&self.out).extend(text.lines().map(str::to_owned));
    }

    fn err(&mut self, text: &str) {
        lock(&self.err).extend(text.lines().map(str::to_owned));
    }

    fn secret(&mut self, _: &str) -> io::Result<String> {
        lock(&self.secrets)
            .pop_front()
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "end of input"))
    }

    fn line(&mut self, _: &str) -> io::Result<String> {
        lock(&self.lines)
            .pop_front()
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "end of input"))
    }

    fn interactive(&self) -> bool {
        self.interactive.load(Ordering::SeqCst)
    }

    fn ask(&mut self, _: &str) -> io::Result<bool> {
        Ok(lock(&self.answers)
            .pop_front()
            .unwrap_or_else(|| panic!("scripted answer; stderr: {:?}", lock(&self.err))))
    }

    fn edit(&mut self, path: &Path) -> io::Result<()> {
        lock(&self.edited).push(path.to_owned());
        (lock(&self.editor).as_mut().expect("scripted editor"))(path);
        Ok(())
    }

    fn interrupted(&mut self) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        let interrupt = self.interrupt.clone();
        Box::pin(async move { interrupt.notified().await })
    }
}

impl Screen {
    fn out(&self) -> String {
        lock(&self.out).join("\n")
    }

    fn err(&self) -> String {
        lock(&self.err).join("\n")
    }

    fn editor(&self, edit: impl FnMut(&Path) + Send + 'static) {
        *lock(&self.editor) = Some(Box::new(edit));
    }
}

/// Fakes over a temp dir and a screen; every `lt` call gets its own engine, as every
/// process does.
struct Env {
    _temp: tempfile::TempDir,
    paths: Paths,
    kind: Arc<FakeKind>,
    audio: Arc<FakeAudio>,
    devices: Arc<FakeDevices>,
    secrets: Arc<FakeSecrets>,
    screen: Screen,
    host: Arc<FaultyHost>,
}

impl Env {
    fn new() -> Self {
        Self::with(Some(CONFIG), FAKE)
    }

    /// `config` (none: a fresh start) with a fake provider kind `kind`.
    fn with(config: Option<&str>, kind: &'static str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let layout = Layout::new(temp.path());
        if let Some(config) = config {
            layout.write_config(config);
        }
        let paths = Paths {
            config: layout.config,
            keys: layout.keys,
        };
        let kind = FakeKind::new(kind, full_capabilities());
        let audio = Arc::new(FakeAudio::default());
        let devices = Arc::new(FakeDevices::default());
        let secrets = FakeSecrets::with_test_keys();
        let host = FaultyHost::new(&layout.runtime_dir);
        Self {
            _temp: temp,
            paths,
            kind,
            audio,
            devices,
            secrets,
            screen: Screen::default(),
            host,
        }
    }

    /// An engine on the same files, as another process would have.
    fn engine(&self) -> EngineHandle {
        start_engine(
            &self.host,
            &self.paths,
            &self.kind,
            &self.audio,
            &self.devices,
            &self.secrets,
        )
    }

    async fn lt(&self, args: &str) -> u8 {
        lt_with(self.engine(), self.screen.clone(), args).await
    }

    /// Runs `lt` in a task, for commands that wait.
    fn spawn(&self, args: &str) -> tokio::task::JoinHandle<u8> {
        let (engine, screen, args) = (self.engine(), self.screen.clone(), args.to_owned());
        tokio::spawn(async move { lt_with(engine, screen, &args).await })
    }

    fn config(&self) -> String {
        std::fs::read_to_string(&self.paths.config).unwrap()
    }
}

fn start_engine(
    host: &Arc<FaultyHost>,
    paths: &Paths,
    kind: &Arc<FakeKind>,
    audio: &Arc<FakeAudio>,
    devices: &Arc<FakeDevices>,
    secrets: &Arc<FakeSecrets>,
) -> EngineHandle {
    let mut kinds = ProviderRegistry::default();
    kinds.register(kind.clone());
    lt_engine::start(Deps {
        audio: audio.clone(),
        outputs: Arc::new(FakeOutputs::default()),
        devices: devices.clone(),
        passthrough: devices.clone(),
        host: host.clone(),
        secrets: secrets.clone(),
        kinds,
        paths: paths.clone(),
    })
}

async fn lt_with(engine: EngineHandle, mut screen: Screen, args: &str) -> u8 {
    let args = std::iter::once("lt")
        .chain(args.split_whitespace())
        .map(str::to_owned)
        .collect();
    run(args, move || Ok(engine), &mut screen).await
}

async fn until(condition: impl Fn() -> bool) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("condition holds in time");
}

/// Starts a session of the running profile with one loud chunk.
async fn speak(env: &Env) {
    until(|| lock(&env.audio.feeds).contains_key("video_in")).await;
    env.audio.feed("video_in").send(chunk(1, true)).unwrap();
    until(|| env.kind.session_count() == 1).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn help_needs_no_engine_and_bad_usage_exits_2() {
    let mut screen = Screen::default();
    let never = || -> Result<EngineHandle, String> { panic!("engine built for --help") };
    let code = run(vec!["lt".into(), "--help".into()], never, &mut screen).await;
    assert_eq!(code, OK);
    assert_ne!(screen.out(), "");

    let env = Env::new();
    assert_eq!(
        env.lt("keys add work --tier paid --value secret").await,
        USAGE
    );
    assert!(env.screen.err().contains("unexpected argument '--value'"));
    assert_eq!(
        env.lt("run video --input video_in --language ru --key free")
            .await,
        USAGE
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn device_commands() {
    let env = Env::new();
    assert_eq!(
        env.lt("devices add-speaker call_in --description Video-In --persist")
            .await,
        OK
    );
    assert_eq!(env.lt("devices list").await, OK);
    let out = env.screen.out();
    assert!(
        out.contains("call_in  speaker  \"Video-In\"  present, persistent"),
        "{out}"
    );
    assert!(
        out.contains("video_in  speaker  \"Video\"  missing"),
        "{out}"
    );

    assert_eq!(env.lt("devices persist call_in off").await, OK);
    assert_eq!(env.lt("devices list").await, OK);
    let out = env.screen.out();
    let listed = out.lines().rfind(|l| l.contains("present"));
    assert_eq!(
        listed,
        Some("call_in  speaker  \"Video-In\"  present  clients: -"),
        "{out}"
    );

    env.devices.foreign(
        "alsa_output.usb-headset",
        lt_engine::ports::EndpointKind::Sink,
    );
    *lock(&env.devices.default_sink) = Some("alsa_output.usb-headset".into());
    lock(&env.devices.clients).insert("call_in".into(), vec!["Firefox".into(), "Zoom".into()]);
    assert_eq!(env.lt("devices list").await, OK);
    let out = env.screen.out();
    let listed = out.lines().rfind(|l| l.starts_with("call_in  "));
    assert_eq!(
        listed,
        Some("call_in  speaker  \"Video-In\"  present  clients: Firefox, Zoom"),
        "{out}"
    );
    let default_line = out.lines().rfind(|l| l.contains("alsa_output.usb-headset"));
    assert_eq!(
        default_line,
        Some("  alsa_output.usb-headset  sink  \"alsa_output.usb-headset\"  (default)"),
        "{out}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn engine_error_goes_to_stderr_with_exit_1() {
    let env = Env::new();
    assert_eq!(env.lt("devices remove video_in").await, FAILED);
    assert_eq!(
        env.screen.err(),
        "error: device `video_in` is used by profile `video`"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn key_values_come_from_the_prompt_only() {
    let env = Env::new();
    lock(&env.screen.secrets).push_back("s3cret-value\n".into());
    assert_eq!(env.lt("keys add work --tier paid").await, OK);
    assert_eq!(env.secrets.values(), ["s3cret-value"]);
    assert!(
        env.config()
            .contains("[keys.work]\nprovider = \"gemini\"\ntier = \"paid\"")
    );

    lock(&env.screen.secrets).push_back(String::new());
    assert_eq!(env.lt("keys add spare --tier free --env SPARE").await, OK);
    assert_eq!(env.lt("keys set-env spare --none").await, OK);
    assert!(!env.config().contains("SPARE"));

    assert_eq!(env.lt("keys list").await, OK);
    let out = env.screen.out();
    assert!(
        out.contains("work  provider gemini  paid  stored (12 chars)"),
        "{out}"
    );
    assert!(
        out.contains("free tier: the provider may use the data"),
        "{out}"
    );
    assert!(!out.contains("s3cret") && !env.screen.err().contains("s3cret"));

    // A taken name is refused before the prompt (no secret is scripted).
    assert_eq!(env.lt("keys add work --tier paid").await, FAILED);
    assert!(
        env.screen.err().contains("key `work` already exists"),
        "{}",
        env.screen.err()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn profile_commands() {
    let env = Env::new();
    assert_eq!(env.lt("profiles show video").await, OK);
    assert!(env.screen.out().contains("tv: video_in -> ru (key paid)"));
    assert_eq!(env.lt("profiles disable video tv").await, OK);
    assert_eq!(env.lt("profiles show video").await, OK);
    assert!(
        env.screen
            .out()
            .contains("tv: video_in -> ru (key paid) [off]")
    );
    assert_eq!(env.lt("profiles enable video tv").await, OK);
    assert_eq!(env.lt("profiles disable video nope").await, FAILED);
    assert!(env.screen.err().contains("nope"));
    assert_eq!(env.lt("profiles rename video film").await, OK);
    assert_eq!(env.lt("profiles list").await, OK);
    assert!(env.screen.out().contains("film  video_in -> ru"));
    assert_eq!(env.lt("profiles delete film").await, OK);
    assert!(!env.config().contains("[[profiles]]"));
}

#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn profile_create_and_direction_commands() {
    let env = Env::with(None, "fake");
    // Runs one command on a clean screen.
    let lt = async |args: &str| {
        lock(&env.screen.out).clear();
        lock(&env.screen.err).clear();
        env.lt(args).await
    };
    // No profiles yet: hints point to `lt setup`.
    assert_eq!(lt("profiles list").await, OK);
    assert!(env.screen.out().contains("lt setup"));
    assert_eq!(lt("run").await, USAGE);
    assert!(env.screen.err().contains("lt setup"));
    assert_eq!(lt("--help").await, OK);
    assert!(env.screen.out().contains("lt setup"));

    // Two directions without the editor.
    assert_eq!(lt("profiles add main").await, OK);
    assert_eq!(
        lt("profiles add-direction main video --input video_in --language ru --key free").await,
        OK
    );
    assert_eq!(
        lt("profiles add-direction main call --input call_in --language en --key free --output translated")
            .await,
        OK
    );
    assert_eq!(lt("profiles show main").await, OK);
    let shown = env.screen.out();
    assert!(
        shown.contains("video: video_in -> ru (key free)")
            && shown.contains("call: call_in -> en (key free)")
            && shown.contains("output: translated")
            && shown.contains("playback_speed 1, echo_target_language no"),
        "{shown}"
    );

    // Change one field while keeping the others.
    assert_eq!(lt("profiles set main video --output video_out").await, OK);
    assert_eq!(lt("profiles set main video --language de").await, OK);
    assert_eq!(lt("profiles show main").await, OK);
    let shown = env.screen.out();
    assert!(
        shown.contains("video: video_in -> de (key free)\n   output: video_out"),
        "{shown}"
    );

    // Usage errors (exit 2).
    assert_eq!(lt("profiles set main video").await, USAGE);
    assert_eq!(lt("profiles add-direction main extra").await, USAGE);

    // Errors leave the profile unchanged (exit 1).
    let before = env.config();
    assert_eq!(lt("profiles add main").await, FAILED);
    assert!(env.screen.err().contains("`main`"));
    assert_eq!(
        lt("profiles add-direction missing extra --input video_in --language ru --key free").await,
        FAILED
    );
    assert!(env.screen.err().contains("`missing`"));
    assert_eq!(
        lt("profiles add-direction main video --input video_in --language ru --key free").await,
        FAILED
    );
    assert!(env.screen.err().contains("duplicate direction id `video`"));
    assert_eq!(
        lt("profiles add-direction main extra --input video_in --language ru --key nokey").await,
        FAILED
    );
    let err = env.screen.err();
    assert!(err.contains("extra") && err.contains("nokey"), "{err}");
    assert_eq!(lt("profiles set main nope --language de").await, FAILED);
    assert!(env.screen.err().contains("`nope`"));
    assert_eq!(lt("profiles remove-direction main nope").await, FAILED);
    assert!(env.screen.err().contains("`nope`"));
    assert_eq!(env.config(), before);

    // Profile running in another process exits 3.
    let lease = lt_engine::ports::HostServices::acquire_run_lease(
        &*env.host,
        &lt_engine::ports::RunInfo {
            pid: 42424,
            run_id: 1,
            profile: Some("main".into()),
            endpoints: vec!["video_in".into()],
            keys: vec!["free".into()],
            providers: vec!["gemini".into()],
        },
    )
    .unwrap();
    assert_eq!(
        lt("profiles set main video --language fr").await,
        RUN_ELSEWHERE
    );
    let err = env.screen.err();
    assert!(err.contains("main") && err.contains("42424"), "{err}");
    drop(lease);

    // Remove a direction.
    assert_eq!(lt("profiles remove-direction main call").await, OK);
    assert_eq!(lt("profiles show main").await, OK);
    let shown = env.screen.out();
    assert!(
        shown.contains("video:") && !shown.contains("call:"),
        "{shown}"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn my_language_commands_and_defaults() {
    let env = Env::with(None, "gemini-live");
    lock(&env.secrets.env).insert("GEMINI_API_KEY_FREE".into(), "env-free".into());
    let lt = async |args: &str| {
        lock(&env.screen.out).clear();
        lock(&env.screen.err).clear();
        env.lt(args).await
    };

    // Setup: one virtual speaker, one virtual mic, one profile.
    assert_eq!(lt("devices add-speaker video_in").await, OK);
    assert_eq!(lt("devices add-mic lt_speak").await, OK);
    assert_eq!(lt("profiles add main").await, OK);

    // No language set yet: show reports none; omitted --language tells how to set it.
    assert_eq!(lt("config language").await, OK);
    assert!(
        env.screen.out().contains("lt config language"),
        "{}",
        env.screen.out()
    );

    let before = env.config();
    assert_eq!(
        lt("profiles add-direction main tv --input video_in --key free").await,
        FAILED
    );
    assert!(
        env.screen.err().contains("lt config language"),
        "{}",
        env.screen.err()
    );
    assert_eq!(lt("run --input video_in --key free").await, FAILED);
    assert!(
        env.screen.err().contains("lt config language"),
        "{}",
        env.screen.err()
    );
    assert_eq!(env.config(), before);

    // Empty language is rejected naming `language`.
    lock(&env.screen.err).clear();
    let mut screen = env.screen.clone();
    let code = run(
        vec![
            "lt".into(),
            "config".into(),
            "language".into(),
            String::new(),
        ],
        || Ok(env.engine()),
        &mut screen,
    )
    .await;
    assert_eq!(code, FAILED);
    assert!(
        env.screen.err().contains("language"),
        "{}",
        env.screen.err()
    );

    // Set and show my language.
    assert_eq!(lt("config language ru").await, OK);
    assert_eq!(lt("config language").await, OK);
    assert_eq!(env.screen.out(), "ru");

    // New listening direction takes my language.
    assert_eq!(
        lt("profiles add-direction main tv --input video_in --key free").await,
        OK
    );
    assert_eq!(lt("profiles show main").await, OK);
    assert!(
        env.screen.out().contains("tv: video_in -> ru (key free)"),
        "{}",
        env.screen.out()
    );

    // Speaking direction (output is a virtual microphone) needs --language.
    let before = env.config();
    assert_eq!(
        lt("profiles add-direction main talk --input mic_in --key free --output lt_speak").await,
        FAILED
    );
    let err = env.screen.err();
    assert!(
        err.contains("--language") && err.contains("other side"),
        "{err}"
    );
    assert_eq!(
        lt("run --input mic_in --key free --output lt_speak").await,
        FAILED
    );
    let err = env.screen.err();
    assert!(
        err.contains("--language") && err.contains("other side"),
        "{err}"
    );
    assert_eq!(env.config(), before);

    // Later change of my language leaves existing directions as they are.
    assert_eq!(lt("config language de").await, OK);
    assert_eq!(lt("profiles show main").await, OK);
    assert!(
        env.screen.out().contains("tv: video_in -> ru (key free)"),
        "{}",
        env.screen.out()
    );

    // Ad-hoc run without --language takes my language (now `de`).
    lock(&env.screen.out).clear();
    lock(&env.screen.err).clear();
    let running = env.spawn("run --input video_in --key free");
    until(|| env.screen.out().contains("running ad-hoc")).await;
    speak(&env).await;
    until(|| env.kind.session_count() == 1).await;
    assert_eq!(env.kind.with_session(0, |s| s.config.target.clone()), "de");
    env.screen.interrupt.notify_one();
    assert_eq!(running.await.unwrap(), OK);
}

#[tokio::test(flavor = "multi_thread")]
async fn config_edit_applies_a_valid_draft() {
    let env = Env::new();
    env.screen.editor(|path| {
        let text = std::fs::read_to_string(path).unwrap();
        std::fs::write(
            path,
            text.replace("target_language = \"ru\"", "target_language = \"de\""),
        )
        .unwrap();
    });
    assert_eq!(env.lt("config edit").await, OK);
    assert!(env.config().contains("target_language = \"de\""));
    assert!(!lock(&env.screen.edited)[0].exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn config_edit_cancelled_or_invalid_leaves_the_config_unchanged() {
    let env = Env::new();
    env.screen.editor(|_| {});
    assert_eq!(env.lt("config edit").await, OK);
    assert_eq!(env.config(), CONFIG);

    env.screen.editor(|path| {
        let text = std::fs::read_to_string(path).unwrap();
        std::fs::write(path, text.replace("key = \"paid\"", "key = \"nope\"")).unwrap();
    });
    lock(&env.screen.answers).push_back(false);
    assert_eq!(env.lt("config edit").await, FAILED);
    assert!(
        env.screen.err().contains("unknown key `nope`"),
        "{}",
        env.screen.err()
    );
    assert_eq!(env.config(), CONFIG);
    assert!(lock(&env.screen.edited).iter().all(|p| !p.exists()));
}

#[tokio::test(flavor = "multi_thread")]
async fn config_changed_meanwhile_keeps_both_edits() {
    let env = Env::new();
    let config = env.paths.config.clone();
    env.screen.editor(move |path| {
        // Another process changes the config while the draft is open.
        let current = std::fs::read_to_string(&config).unwrap();
        std::fs::write(&config, format!("auto_start = true\n{current}")).unwrap();
        let text = std::fs::read_to_string(path).unwrap();
        std::fs::write(
            path,
            text.replace("target_language = \"ru\"", "target_language = \"de\""),
        )
        .unwrap();
    });
    assert_eq!(env.lt("config edit").await, FAILED);
    let draft = lock(&env.screen.edited)[0].clone();
    assert!(env.screen.err().contains(&draft.display().to_string()));
    assert!(
        std::fs::read_to_string(&draft)
            .unwrap()
            .contains("target_language = \"de\"")
    );
    std::fs::remove_file(draft).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn run_prints_transcripts_and_stops_on_ctrl_c() {
    let env = Env::new();
    let running = env.spawn("run video");
    speak(&env).await;
    env.kind.with_session(0, |s| {
        s.emit(SessionEvent::Heard("hello".into()));
        s.emit(SessionEvent::Said("привет".into()));
    });
    until(|| env.screen.out().contains("tv said: привет")).await;
    env.screen.interrupt.notify_one();
    assert_eq!(running.await.unwrap(), OK);

    let line = regex::Regex::new(r"(?m)^\[\d\d:\d\d:\d\d\] tv heard: hello$").unwrap();
    let out = env.screen.out();
    assert!(line.is_match(&out), "{out}");
    assert!(out.contains("usage:\n  tv (key paid): sent 0.1 s"), "{out}");
}

#[tokio::test(flavor = "multi_thread")]
async fn fatal_error_prints_the_error_and_usage_with_exit_1() {
    let env = Env::new();
    let running = env.spawn("run video");
    speak(&env).await;
    env.kind.with_session(0, |s| s.fail(fatal()));
    assert_eq!(running.await.unwrap(), FAILED);
    assert!(
        env.screen
            .err()
            .contains("error: direction tv (key `paid`): invalid key: API key not valid")
    );
    assert!(env.screen.out().contains("usage:"));
}

#[tokio::test(flavor = "multi_thread")]
async fn run_without_default_profile_exits_2() {
    let env = Env::new();
    assert_eq!(env.lt("profiles add tv").await, OK);
    assert_eq!(env.lt("run").await, USAGE);
    assert_eq!(
        env.screen.err(),
        "error: no default profile\nprofiles: video, tv"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn ad_hoc_run_saves_no_profile() {
    let env = Env::new();
    let running = env.spawn("run --input video_in --language ru --key free");
    until(|| env.screen.out().contains("running ad-hoc")).await;
    env.screen.interrupt.notify_one();
    assert_eq!(running.await.unwrap(), OK);
    assert_eq!(env.config(), CONFIG);
}

#[tokio::test(flavor = "multi_thread")]
async fn run_elsewhere_exits_3() {
    let env = Env::new();
    let other = env.engine();
    other
        .start(StartRequest::Profile("video".into()))
        .await
        .unwrap();
    assert_eq!(env.lt("run video").await, RUN_ELSEWHERE);
    let pid = std::process::id();
    assert_eq!(
        env.screen.err(),
        format!("error: profile `video` runs in process {pid}")
    );
    assert_eq!(env.kind.connects.load(Ordering::SeqCst), 0);
}

/// Every `lt` command in the shell blocks of the README's usage and of `docs/cli.md` runs as
/// written, in order, from a fresh config (the provider kind is a fake standing in for `gemini-live`).
#[tokio::test(flavor = "multi_thread")]
async fn readme_commands_work_as_written() {
    let readme = include_str!("../../../README.md");
    let usage = &readme[readme.find("## Usage").unwrap()..readme.find("## macOS").unwrap()];
    let blocks: Vec<&str> = [usage, include_str!("../../../docs/cli.md")]
        .into_iter()
        .flat_map(|text| text.split("```").skip(1).step_by(2))
        .collect();
    let commands: Vec<&str> = blocks
        .iter()
        .filter_map(|b| b.strip_prefix("sh\n"))
        .flat_map(str::lines)
        .filter(|l| l.starts_with("lt "))
        .collect();
    for entry in [
        "lt setup",
        "lt devices add-speaker",
        "lt keys add",
        "lt config language",
        "lt profiles add",
        "lt profiles add-direction",
        "lt config edit",
        "lt run video",
        "lt devices reconcile",
    ] {
        assert!(
            commands
                .iter()
                .any(|c| *c == entry || c.starts_with(&format!("{entry} "))),
            "`{entry}` not found in {commands:?}"
        );
    }

    let env = Env::with(None, "gemini-live");
    add_endpoint(
        &env.devices,
        "alsa_output.usb-headset",
        "USB Headset",
        lt_engine::ports::EndpointKind::Sink,
    );
    *lock(&env.devices.default_sink) = Some("alsa_output.usb-headset".into());
    lock(&env.secrets.env).insert("GEMINI_API_KEY".into(), "env-paid".into());
    lock(&env.secrets.env).insert("GEMINI_API_KEY_FREE".into(), "env-free".into());
    env.screen.editor(|_| {});
    for command in commands {
        let args = command.strip_prefix("lt ").unwrap();
        if args == "setup" {
            push_lines(&env.screen, &["ru", "", "n"]);
        }
        if args.starts_with("keys add") {
            let value = if args.contains("--env") {
                ""
            } else {
                "work-value"
            };
            lock(&env.screen.secrets).push_back(value.into());
        }
        let code = if args.starts_with("run") {
            let runs = || env.screen.out().matches("] running").count();
            let before = runs();
            let running = env.spawn(args);
            until(|| runs() > before || running.is_finished()).await;
            env.screen.interrupt.notify_one();
            running.await.unwrap()
        } else {
            env.lt(args).await
        };
        assert_eq!(code, OK, "`{command}` failed:\n{}", env.screen.err());
    }
}

#[tokio::test(start_paused = true)]
async fn m21_ctrl_c_cleans_up_a_pending_start_and_preserves_a_queued_fatal_outcome() {
    use lt_engine::api::{Delivery, EventKind};
    use lt_engine::ports::HostServices;

    let starting = Env::new();
    let engine = starting.engine();
    let (opened, _hold_open) = starting.audio.gate_open();
    let mut cli = std::pin::pin!(lt_with(
        engine.clone(),
        starting.screen.clone(),
        "run video"
    ));
    tokio::select! {
        result = &mut cli => panic!("CLI returned before preflight was interrupted: {result}"),
        result = opened => result.unwrap(),
    }
    starting.screen.interrupt.notify_one();
    let during_start = tokio::time::timeout(Duration::from_millis(100), &mut cli)
        .await
        .is_ok()
        && starting.host.active_run().unwrap().is_none();
    if !during_start {
        engine.stop().await;
        let _ = cli.await;
        engine.shutdown().await;
    }

    let mut terminal_preserved = true;
    for _ in 0..32 {
        let env = Env::new();
        let engine = env.engine();
        let mut events = engine.subscribe();
        let mut cli = std::pin::pin!(lt_with(engine.clone(), env.screen.clone(), "run video"));
        tokio::select! {
            code = &mut cli => panic!("CLI returned before RunStarted: {code}"),
            () = async {
                while !matches!(events.recv().await, Some(Delivery::Event(e)) if matches!(e.kind, EventKind::RunStarted { .. })) {}
            } => {}
        }
        // Stop polling the CLI while the engine processes the rejection.
        env.kind.script(lt_testkit::Connect::Fail(fatal()));
        env.audio.feed("video_in").send(chunk(1, true)).unwrap();
        while !matches!(events.recv().await, Some(Delivery::Event(e)) if matches!(e.kind, EventKind::RunEnded(_)))
        {
        }
        env.screen.interrupt.notify_one();
        let code = cli.await;
        terminal_preserved = code == FAILED
            && env.screen.err().contains("API key not valid")
            && env.screen.out().contains("usage:");
        if !terminal_preserved {
            break;
        }
    }
    assert_eq!(
        (during_start, terminal_preserved),
        (true, true),
        "startup cleanup and fatal error/usage rendering when Ctrl+C races RunEnded"
    );
}

#[tokio::test]
async fn l03_cli_displays_managed_owners_free_tier_notes_and_warnings() {
    use lt_engine::api::{Delivery, EventKind};
    use lt_engine::config::FREE_TIER_NOTE;
    use lt_testkit::Fault;

    let env = Env::new();
    assert_eq!(
        env.lt("devices add-mic call_mic --description Translated")
            .await,
        OK
    );
    assert_eq!(env.lt("devices list").await, OK);
    let rows = env.screen.out();
    let backing_sink = rows
        .lines()
        .find(|row| row.contains("call_mic_play"))
        .expect("backing sink is listed");
    let managed_owner = backing_sink
        .replacen("call_mic_play", "", 1)
        .contains("call_mic");

    let fallback = "keyring unavailable, using environment fallback";
    *lock(&env.secrets.fallback_warning) = Some(fallback.into());
    lock(&env.screen.out).clear();
    lock(&env.screen.err).clear();
    assert_eq!(env.lt("keys list").await, OK);
    let list_warning = env.screen.err().contains(fallback) || env.screen.out().contains(fallback);
    lock(&env.screen.out).clear();
    lock(&env.screen.err).clear();
    assert_eq!(env.lt("keys check").await, OK);
    let check_note =
        env.screen.out().contains(FREE_TIER_NOTE) || env.screen.err().contains(FREE_TIER_NOTE);
    let check_warning = env.screen.err().contains(fallback) || env.screen.out().contains(fallback);
    lock(&env.screen.err).clear();
    *lock(&env.secrets.fallback_warning) = None;

    env.host.inject("config.toml", Fault::NotCommitted);
    let engine = env.engine();
    let mut events = engine.subscribe();
    let screen = env.screen.clone();
    let cli = tokio::spawn(async move { lt_with(engine, screen, "run video").await });
    tokio::time::timeout(Duration::from_secs(3), async {
        while !matches!(events.recv().await, Some(Delivery::Event(e)) if matches!(&e.kind, EventKind::Warning { message, .. } if message.contains("could not remember the last profile"))) {}
        env.audio.feed("video_in").send(chunk(1, true)).unwrap();
        while env.kind.session_count() == 0 {
            tokio::task::yield_now().await;
        }
        env.kind.with_session(0, |s| s.emit(SessionEvent::Said("after the warning".into())));
        while !env.screen.out().contains("after the warning") {
            tokio::task::yield_now().await;
        }
    }).await.expect("the CLI consumed events after the engine warning");
    env.screen.interrupt.notify_one();
    assert_eq!(cli.await.unwrap(), OK);
    let run_warning = env
        .screen
        .err()
        .contains("could not remember the last profile");

    assert_eq!(
        (
            managed_owner,
            check_note,
            list_warning,
            check_warning,
            run_warning
        ),
        (true, true, true, true, true),
        "expected managed owner, free-tier verification note, fallback warnings, and an engine-level run warning"
    );
}

#[tokio::test(start_paused = true)]
async fn r22_ctrl_c_during_start_does_not_report_an_earlier_fatal_run() {
    use lt_engine::api::{Delivery, EventKind, Outcome};

    let env = Env::new();
    let engine = env.engine();
    let mut events = engine.subscribe();
    let prior = engine
        .start(StartRequest::Profile("video".into()))
        .await
        .unwrap();
    env.kind.script(lt_testkit::Connect::Fail(fatal()));
    env.audio.feed("video_in").send(chunk(1, true)).unwrap();
    loop {
        if let Some(Delivery::Event(event)) = events.recv().await
            && let EventKind::RunEnded(end) = event.kind
        {
            assert_eq!(end.run_id, prior);
            assert!(matches!(end.outcome, Outcome::Fatal(_)));
            break;
        }
    }

    let (opened, _hold_open) = env.audio.gate_open();
    let mut cli = std::pin::pin!(lt_with(engine.clone(), env.screen.clone(), "run video"));
    tokio::select! {
        result = &mut cli => panic!("CLI returned before the new start was interrupted: {result}"),
        result = opened => result.unwrap(),
    }
    let status = engine.status().await;
    assert_ne!(status.run.unwrap().run_id, prior);
    assert_eq!(status.last_outcome.unwrap().run_id, prior);
    env.screen.interrupt.notify_one();
    let code = cli.await;

    assert_eq!(
        (
            code,
            env.screen.err().contains("API key not valid"),
            env.screen.out().contains("usage:")
        ),
        (OK, false, false),
        "a user-cancelled startup must not print a previous run's error or usage"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn remove_unknown_and_if_exists() {
    use lt_engine::ports::{Endpoint, EndpointKind};

    let env = Env::new();
    env.devices.foreign("speaker", EndpointKind::Sink);
    lock(&env.devices.live).push(Endpoint {
        name: "ghost".into(),
        description: "Ghost".into(),
        kind: EndpointKind::Sink,
        managed: Some("ghost".into()),
    });

    let clear = |env: &Env| {
        lock(&env.screen.out).clear();
        lock(&env.screen.err).clear();
    };

    // Unknown device fails naming the id; --if-exists exits 0 noting nothing to remove.
    assert_eq!(env.lt("devices remove vidoe_in").await, FAILED);
    assert!(env.screen.out().is_empty(), "stdout: {}", env.screen.out());
    assert!(
        env.screen.err().contains("vidoe_in"),
        "stderr: {}",
        env.screen.err()
    );
    clear(&env);
    assert_eq!(env.lt("devices remove vidoe_in --if-exists").await, OK);
    assert!(
        env.screen.out().contains("nothing to remove")
            || env.screen.err().contains("nothing to remove"),
        "out: {} err: {}",
        env.screen.out(),
        env.screen.err()
    );

    // Orphan is still removed with exit 0; removing it a second time fails without --if-exists.
    clear(&env);
    assert_eq!(env.lt("devices remove ghost").await, OK);
    assert!(!env.devices.names().contains(&"ghost".to_owned()));
    clear(&env);
    assert_eq!(env.lt("devices remove ghost").await, FAILED);
    assert!(
        env.screen.err().contains("ghost"),
        "stderr: {}",
        env.screen.err()
    );
    clear(&env);
    assert_eq!(env.lt("devices remove ghost --if-exists").await, OK);
    assert!(
        env.screen.out().contains("nothing to remove")
            || env.screen.err().contains("nothing to remove"),
        "out: {} err: {}",
        env.screen.out(),
        env.screen.err()
    );

    // Foreign and referenced devices stay errors even with --if-exists.
    clear(&env);
    assert_eq!(env.lt("devices remove speaker --if-exists").await, FAILED);
    assert!(
        env.screen.err().contains("not managed"),
        "stderr: {}",
        env.screen.err()
    );
    clear(&env);
    assert_eq!(env.lt("devices remove video_in --if-exists").await, FAILED);
    assert!(
        env.screen.err().contains("video"),
        "stderr: {}",
        env.screen.err()
    );

    // Unknown key fails naming the key; --if-exists exits 0; referenced key still fails.
    clear(&env);
    assert_eq!(env.lt("keys remove missing_key").await, FAILED);
    assert!(
        env.screen.err().contains("missing_key"),
        "stderr: {}",
        env.screen.err()
    );
    clear(&env);
    assert_eq!(env.lt("keys remove missing_key --if-exists").await, OK);
    clear(&env);
    assert_eq!(env.lt("keys remove paid --if-exists").await, FAILED);
    assert!(
        env.screen.err().contains("video"),
        "stderr: {}",
        env.screen.err()
    );

    // Unknown profile fails naming the profile; --if-exists exits 0.
    clear(&env);
    assert_eq!(env.lt("profiles delete missing_profile").await, FAILED);
    assert!(
        env.screen.err().contains("missing_profile"),
        "stderr: {}",
        env.screen.err()
    );
    clear(&env);
    assert_eq!(
        env.lt("profiles delete missing_profile --if-exists").await,
        OK
    );
}

#[test]
fn checks_render_valid_provider_error_kinds_and_local_problems() {
    use lt_engine::api::{KeyCheck, KeyProblem};
    use lt_engine::config::Tier;
    use lt_engine::provider::{ProviderError, ProviderErrorKind};

    let entry = |name: &str, result: Result<(), KeyProblem>| KeyCheck {
        name: name.into(),
        provider: "gemini".into(),
        tier: Tier::Paid,
        result,
    };
    let rendered = crate::show::checks(&[
        entry("good", Ok(())),
        entry(
            "bad",
            Err(KeyProblem::Provider(ProviderError::new(
                ProviderErrorKind::InvalidKey,
                "API key not valid",
            ))),
        ),
        entry(
            "denied",
            Err(KeyProblem::Provider(ProviderError::new(
                ProviderErrorKind::PermissionDenied,
                "does not have permission",
            ))),
        ),
        entry(
            "badcfg",
            Err(KeyProblem::Provider(ProviderError::new(
                ProviderErrorKind::ModelConfig,
                "invalid argument",
            ))),
        ),
        entry(
            "quota",
            Err(KeyProblem::Provider(ProviderError::new(
                ProviderErrorKind::Quota,
                "exceeded your current quota",
            ))),
        ),
        entry(
            "net",
            Err(KeyProblem::Provider(ProviderError::new(
                ProviderErrorKind::Network,
                "cannot connect to ws://127.0.0.1:1",
            ))),
        ),
        entry(
            "srv",
            Err(KeyProblem::Provider(ProviderError::new(
                ProviderErrorKind::Server,
                "internal error",
            ))),
        ),
        entry(
            "unsup",
            Err(KeyProblem::Provider(ProviderError::new(
                ProviderErrorKind::Unsupported,
                "no REST endpoint",
            ))),
        ),
        entry("empty", Err(KeyProblem::Unusable("no value".into()))),
        entry(
            "stale",
            Err(KeyProblem::Unusable("not approved for 127.0.0.1".into())),
        ),
    ]);

    assert_eq!(
        rendered,
        [
            "good: valid",
            "bad: invalid key: API key not valid",
            "denied: permission denied: does not have permission",
            "badcfg: model or configuration error: invalid argument",
            "quota: quota exceeded: exceeded your current quota",
            "net: network or TLS error: cannot connect to ws://127.0.0.1:1",
            "srv: server error: internal error",
            "unsup: unsupported: no REST endpoint",
            "empty: no value",
            "stale: not approved for 127.0.0.1",
        ]
        .join("\n")
    );
}

#[tokio::test(start_paused = true)]
async fn fatal_run_error_names_direction_key_kind_and_reason() {
    let env = Env::new();
    let engine = env.engine();
    let screen = env.screen.clone();
    env.kind.script(lt_testkit::Connect::Fail(fatal()));
    let cli = tokio::spawn(async move { lt_with(engine, screen, "run video").await });
    tokio::time::timeout(Duration::from_secs(3), async {
        while !env.screen.out().contains("tv waiting for sound") {
            tokio::task::yield_now().await;
        }
        env.audio.feed("video_in").send(chunk(1, true)).unwrap();
    })
    .await
    .expect("run reached waiting for sound");
    assert_eq!(cli.await.unwrap(), FAILED);
    let err = env.screen.err();
    assert!(
        err.contains("error: direction tv (key `paid`): invalid key: API key not valid"),
        "stderr: {err}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn one_direction_fatal_exits_1_after_ctrl_c_and_other_process_switch_exits_3() {
    let two_cfg = format!(
        "{CONFIG}\n\
        [[devices]]\nid = \"call_in\"\nkind = \"speaker\"\ndescription = \"Call\"\n\
        [[profiles]]\nname = \"home\"\n\
        [[profiles.directions]]\nid = \"tv\"\ninput = \"video_in\"\ntarget_language = \"ru\"\nkey = \"paid\"\n\
        [[profiles.directions]]\nid = \"call_in\"\ninput = \"call_in\"\ntarget_language = \"en\"\nkey = \"free\"\n"
    );
    let env = Env::with(Some(&two_cfg), "fake");
    let running = env.spawn("run home");
    until(|| {
        env.screen.out().contains("tv waiting for sound")
            && env.screen.out().contains("call_in waiting for sound")
    })
    .await;
    env.audio.feed("video_in").send(chunk(1, true)).unwrap();
    until(|| env.kind.session_count() == 1).await;
    env.audio.feed("call_in").send(chunk(2, true)).unwrap();
    until(|| env.kind.session_count() == 2).await;

    // `tv` hits a fatal error; `call_in` keeps translating until Ctrl+C.
    env.kind.with_session(0, |s| s.fail(fatal()));
    until(|| env.screen.err().contains("direction tv (key `paid`)")).await;
    env.kind
        .with_session(1, |s| s.emit(SessionEvent::Said("still alive".into())));
    until(|| env.screen.out().contains("call_in said: still alive")).await;
    env.screen.interrupt.notify_one();
    assert_eq!(running.await.unwrap(), FAILED);
    assert!(env.screen.out().contains("usage:"));

    // Another process running `video` makes `profiles disable` exit 3.
    let foreign = Env::new();
    let _lease = lt_engine::ports::HostServices::acquire_run_lease(
        &*foreign.host,
        &lt_engine::ports::RunInfo {
            pid: 42424,
            run_id: 1,
            profile: Some("video".into()),
            endpoints: vec!["video_in".into()],
            keys: vec!["paid".into()],
            providers: vec!["gemini".into()],
        },
    )
    .unwrap();
    assert_eq!(foreign.lt("profiles disable video tv").await, RUN_ELSEWHERE);
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn passthrough_cli_commands_list_rows_and_single_key_check() {
    use lt_engine::ports::{EndpointKind, HostServices};
    let env = Env::new();
    env.devices.foreign("H", EndpointKind::Sink);
    env.devices.foreign("K", EndpointKind::Sink);
    assert_eq!(env.lt("devices add-speaker lt_listen --persist").await, OK);

    // Set with --volume 20 (linear 0.2), then repeat: byte-identical config and one loopback.
    assert_eq!(
        env.lt("devices passthrough lt_listen H --volume 20").await,
        OK
    );
    let cfg_once = std::fs::read(&env.paths.config).unwrap();
    let cfg_text = String::from_utf8(cfg_once.clone()).unwrap();
    assert!(cfg_text.contains("passthrough = \"H\""), "{cfg_text}");
    assert!(cfg_text.contains("original_volume = 0.2"), "{cfg_text}");
    assert_eq!(lock(&env.devices.loopbacks)["lt_listen"].len(), 1);

    assert_eq!(
        env.lt("devices passthrough lt_listen H --volume 20").await,
        OK
    );
    assert_eq!(std::fs::read(&env.paths.config).unwrap(), cfg_once);
    assert_eq!(lock(&env.devices.loopbacks)["lt_listen"].len(), 1);

    // Replace target without --volume keeps 0.2.
    assert_eq!(env.lt("devices passthrough lt_listen K").await, OK);
    let cfg_k = std::fs::read_to_string(&env.paths.config).unwrap();
    assert!(cfg_k.contains("passthrough = \"K\""), "{cfg_k}");
    assert!(cfg_k.contains("original_volume = 0.2"), "{cfg_k}");

    // Usage errors: `off --volume`, out-of-range volume -> exit 2 and nothing changed.
    let before = std::fs::read(&env.paths.config).unwrap();
    assert_eq!(
        env.lt("devices passthrough lt_listen off --volume 20")
            .await,
        USAGE
    );
    assert_eq!(
        env.lt("devices passthrough lt_listen H --volume 150").await,
        USAGE
    );
    assert_eq!(std::fs::read(&env.paths.config).unwrap(), before);

    // Unknown device id -> exit 1.
    assert_eq!(env.lt("devices passthrough nope H").await, FAILED);

    // List rows: linked, waiting (absent target), missing (loopback removed from server).
    lock(&env.devices.loopbacks).get_mut("lt_listen").unwrap()[0].volume = 0.15;
    assert_eq!(env.lt("devices list").await, OK);
    let linked_out = env.screen.out();
    assert!(
        linked_out.contains("passthrough K")
            && linked_out.contains("original 20%")
            && linked_out.contains("volume 15%")
            && linked_out.contains("linked"),
        "{linked_out}"
    );

    assert_eq!(
        env.lt("devices passthrough lt_listen absent_sink").await,
        OK
    );
    assert_eq!(env.lt("devices list").await, OK);
    assert!(env.screen.out().contains("waiting"), "{}", env.screen.out());

    lock(&env.devices.loopbacks).remove("lt_listen");
    assert_eq!(env.lt("devices list").await, OK);
    let missing_out = env.screen.out();
    assert!(
        missing_out.contains("volume unknown") && missing_out.contains("missing"),
        "{missing_out}"
    );

    // Repeated `off`: no loopback, neither field in config; setting again gets default 15%.
    assert_eq!(env.lt("devices passthrough lt_listen off").await, OK);
    assert_eq!(env.lt("devices passthrough lt_listen off").await, OK);
    assert!(!lock(&env.devices.loopbacks).contains_key("lt_listen"));
    let cfg_off = std::fs::read_to_string(&env.paths.config).unwrap();
    assert!(
        !cfg_off.contains("passthrough") && !cfg_off.contains("original_volume"),
        "{cfg_off}"
    );
    assert_eq!(env.lt("devices passthrough lt_listen H").await, OK);
    assert_eq!(env.lt("devices list").await, OK);
    assert!(
        env.screen.out().contains("original 15%"),
        "{}",
        env.screen.out()
    );

    // Foreign run using `lt_listen` -> exit 3 with files unchanged.
    let before_run = std::fs::read(&env.paths.config).unwrap();
    let lease = env
        .host
        .acquire_run_lease(&lt_engine::ports::RunInfo {
            pid: std::process::id() + 1,
            run_id: 99,
            profile: Some("video".into()),
            endpoints: vec!["lt_listen".into()],
            keys: vec!["paid".into()],
            providers: vec!["p".into()],
        })
        .unwrap();
    assert_eq!(
        env.lt("devices passthrough lt_listen off").await,
        RUN_ELSEWHERE
    );
    assert_eq!(std::fs::read(&env.paths.config).unwrap(), before_run);
    drop(lease);

    // `lt keys check <name>`: verifies only that key, prints warnings, exit 0/1.
    lock(&env.secrets.env).insert("PAID".into(), "shared".into());
    lock(&env.secrets.env).insert("FREE".into(), "shared".into());
    lock(&env.kind.verified).clear();
    assert_eq!(env.lt("keys check paid").await, OK);
    assert_eq!(lock(&env.kind.verified).len(), 1);
    assert_eq!(env.screen.out().lines().last(), Some("paid: valid"));
    assert!(!env.screen.out().contains("free: valid"));
    assert!(
        env.screen.err().contains("same key value"),
        "{}",
        env.screen.err()
    );
    assert_eq!(env.lt("keys check nope").await, FAILED);
    assert!(
        env.screen.err().contains("unknown key `nope`"),
        "{}",
        env.screen.err()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_summary_does_not_attribute_accumulated_paid_cost_to_the_current_free_key() {
    use lt_engine::api::{Delivery, DirectionState, EventKind};

    // Key names differ from tier names so a free-tier warning cannot match a key.
    let cfg = CONFIG
        .replace("[keys.paid]", "[keys.work]")
        .replace("key = \"paid\"", "key = \"work\"")
        .replace("[keys.free]", "[keys.trial]");
    let env = Env::with(Some(&cfg), FAKE);
    let engine = env.engine();
    let mut events = engine.subscribe();
    let cli = {
        let engine = engine.clone();
        let screen = env.screen.clone();
        tokio::spawn(async move { lt_with(engine, screen, "run video").await })
    };
    let paid_cost = tokio::time::timeout(Duration::from_secs(5), async {
        while !matches!(
            events.recv().await,
            Some(Delivery::Event(e))
                if matches!(&e.kind, EventKind::State { direction, state: DirectionState::Idle, .. } if direction == "tv")
        ) {}
        env.audio.feed("video_in").send(chunk(1, true)).unwrap();
        while env.kind.session_count() == 0 {
            tokio::task::yield_now().await;
        }
        env.kind.with_session(0, |s| s.emit(SessionEvent::Audio(vec![1; 24_000])));
        loop {
            let status = engine.status().await.run.unwrap();
            let cost = status.directions[0].usage.cost.estimate_usd;
            if status.directions[0].usage.usage.received > 0.0 && status.directions[0].usage.usage.sent > 0.0 {
                break cost;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(paid_cost > 0.0001);

    let mut profile = engine.profiles().await.unwrap().pop().unwrap();
    profile.directions[0].key = "trial".into();
    engine.update_profile(profile).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let status = engine.status().await.run.unwrap();
            let direction = &status.directions[0];
            if direction.usage.key == "trial" && direction.state == DirectionState::Idle {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    env.screen.interrupt.notify_one();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), cli)
            .await
            .unwrap()
            .unwrap(),
        OK
    );

    let out = env.screen.out();
    let (_, summary) = out.rsplit_once("usage:").expect("final usage summary");
    let estimate = format!("${paid_cost:.4}");
    assert!(
        summary.contains("tv") && summary.contains(&estimate),
        "{out}"
    );
    // A summary may omit key labels or distinguish current and billed keys.
    // With only paid audio it must not identify trial as the sole key.
    let has_key = |key: &str| {
        summary
            .split(|c: char| !c.is_alphanumeric())
            .any(|word| word == key)
    };
    assert!(
        !has_key("trial") || has_key("work") || summary.contains("current key trial"),
        "{out}"
    );
}

fn push_lines(screen: &Screen, items: &[&str]) {
    lock(&screen.lines).extend(items.iter().map(|s| (*s).to_owned()));
}

fn add_endpoint(
    devices: &FakeDevices,
    name: &str,
    description: &str,
    kind: lt_engine::ports::EndpointKind,
) {
    lock(&devices.live).push(lt_engine::ports::Endpoint {
        name: name.into(),
        description: description.into(),
        kind,
        managed: None,
    });
}

#[tokio::test(flavor = "multi_thread")]
async fn setup_listening_only_and_input_ends() {
    use lt_engine::ports::EndpointKind;

    // Listening only on a fresh config with default output "USB Headset".
    let env = Env::with(None, "gemini-live");
    lock(&env.secrets.env).clear();
    add_endpoint(
        &env.devices,
        "alsa_output.usb",
        "USB Headset",
        EndpointKind::Sink,
    );
    *lock(&env.devices.default_sink) = Some("alsa_output.usb".into());
    lock(&env.screen.secrets).push_back("valid-key\n".into());
    // tier=free, language=ru, speech=Enter (default no), start=n
    push_lines(&env.screen, &["free", "ru", "", "n"]);

    assert_eq!(env.lt("setup").await, OK);
    let out = env.screen.out();
    assert!(out.contains("https://aistudio.google.com/apikey"), "{out}");
    assert!(out.contains("improve its products"), "{out}");
    assert!(out.contains("USB Headset"), "{out}");
    assert!(out.contains("LT · App sound"), "{out}");
    assert!(out.contains("headphones"), "{out}");
    assert!(!out.contains("LT · Translated mic"), "{out}");
    assert_eq!(env.secrets.values(), ["valid-key"]);
    let cfg = env.config();
    assert!(cfg.contains("id = \"lt_listen\""), "{cfg}");
    assert!(!cfg.contains("id = \"lt_speak\""), "{cfg}");
    assert!(cfg.contains("name = \"main\""), "{cfg}");
    assert!(cfg.contains("target_language = \"ru\""), "{cfg}");
    assert!(cfg.contains("output = \"alsa_output.usb\""), "{cfg}");
    assert!(!cfg.contains("id = \"speak\""), "{cfg}");

    // Input ends at the language question: exits 1, no device or profile created.
    let env2 = Env::with(None, "gemini-live");
    lock(&env2.secrets.env).clear();
    add_endpoint(
        &env2.devices,
        "alsa_output.usb",
        "USB Headset",
        EndpointKind::Sink,
    );
    *lock(&env2.devices.default_sink) = Some("alsa_output.usb".into());
    lock(&env2.screen.secrets).push_back("valid-key\n".into());
    // tier=free, then EOF at language
    push_lines(&env2.screen, &["free"]);
    assert_eq!(env2.lt("setup").await, FAILED);
    let profiles = env2.engine().profiles().await.unwrap();
    let devices = env2.engine().devices().await.unwrap();
    assert!(profiles.is_empty(), "{profiles:?}");
    assert!(devices.devices.is_empty(), "{devices:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn setup_working_key_rejected_key_and_no_network() {
    use lt_engine::ports::EndpointKind;
    use lt_engine::provider::{ProviderError, ProviderErrorKind};

    // Working key exists: says `paid` works and does not ask for a key.
    let env = Env::with(None, "gemini-live");
    lock(&env.secrets.env).clear();
    lock(&env.secrets.env).insert("GEMINI_API_KEY".into(), "good-paid".into());
    add_endpoint(&env.devices, "out", "Headset", EndpointKind::Sink);
    *lock(&env.devices.default_sink) = Some("out".into());
    push_lines(&env.screen, &["ru", "", "n"]);
    assert_eq!(env.lt("setup").await, OK);
    let out = env.screen.out();
    assert!(out.contains("paid") && out.contains("works"), "{out}");
    assert!(!out.contains("aistudio.google.com"), "{out}");
    assert!(env.config().contains("key = \"paid\""));

    // Rejected key then valid key: prints rejection, repeats prompt, continues.
    let env2 = Env::with(None, "gemini-live");
    lock(&env2.secrets.env).clear();
    add_endpoint(&env2.devices, "out", "Headset", EndpointKind::Sink);
    *lock(&env2.devices.default_sink) = Some("out".into());
    lock(&env2.screen.secrets).push_back("bad\n".into());
    lock(&env2.screen.secrets).push_back("good-now\n".into());
    push_lines(&env2.screen, &["", "ru", "", "n"]);
    assert_eq!(env2.lt("setup").await, OK);
    assert!(
        env2.screen.err().contains("API key not valid"),
        "{}",
        env2.screen.err()
    );
    assert_eq!(env2.secrets.values(), ["good-now"]);

    // No network: warns key was not checked and continues.
    let env3 = Env::with(None, "gemini-live");
    lock(&env3.secrets.env).clear();
    add_endpoint(&env3.devices, "out", "Headset", EndpointKind::Sink);
    *lock(&env3.devices.default_sink) = Some("out".into());
    *lock(&env3.kind.verify_error) = Some(ProviderError::new(
        ProviderErrorKind::Network,
        "cannot connect",
    ));
    lock(&env3.screen.secrets).push_back("offline-key\n".into());
    push_lines(&env3.screen, &["", "ru", "", "n"]);
    assert_eq!(env3.lt("setup").await, OK);
    assert!(
        env3.screen.err().contains("not checked"),
        "{}",
        env3.screen.err()
    );
    assert!(env3.config().contains("name = \"main\""));
}

#[tokio::test(flavor = "multi_thread")]
async fn setup_unknown_language_output_fallback_microphone_and_result() {
    use lt_engine::ports::EndpointKind;
    use lt_engine::provider::{Capabilities, Language, TargetLanguages};

    // Fixed target languages to test rejection of `xx`.
    let temp = tempfile::tempdir().unwrap();
    let layout = Layout::new(temp.path());
    let paths = Paths {
        config: layout.config,
        keys: layout.keys,
    };
    let kind = FakeKind::new(
        "gemini-live",
        Capabilities {
            target_languages: TargetLanguages::Fixed(vec![
                Language {
                    code: "en".into(),
                    name: "English".into(),
                },
                Language {
                    code: "ru".into(),
                    name: "Russian".into(),
                },
            ]),
            ..full_capabilities()
        },
    );
    let audio = Arc::new(FakeAudio::default());
    let devices = Arc::new(FakeDevices::default());
    let secrets = FakeSecrets::with_test_keys();
    lock(&secrets.env).clear();
    lock(&secrets.env).insert("GEMINI_API_KEY".into(), "paid-key".into());
    let host = FaultyHost::new(&layout.runtime_dir);
    let screen = Screen::default();

    // Default output is `lt_listen` (an existing LT device); two other sinks and one mic exist.
    add_endpoint(&devices, "sink_a", "USB Headset", EndpointKind::Sink);
    add_endpoint(&devices, "sink_b", "Desk Speakers", EndpointKind::Sink);
    add_endpoint(&devices, "mic_a", "USB Microphone", EndpointKind::Source);
    let init_engine = start_engine(&host, &paths, &kind, &audio, &devices, &secrets);
    init_engine
        .add_device(lt_engine::config::Device {
            id: "lt_listen".into(),
            kind: lt_engine::config::DeviceKind::Speaker,
            description: "LT · App sound".into(),
            persist: true,
            passthrough: Some("sink_a".into()),
            original_volume: None,
        })
        .await
        .unwrap();
    *lock(&devices.default_sink) = Some("lt_listen".into());

    // my language: `xx` (rejected) -> `ru`; speech: `y`; other lang: Enter (default `en`);
    // single mic taken without asking; output: `2` ("Desk Speakers"); start: `n`.
    push_lines(&screen, &["xx", "ru", "y", "", "2", "n"]);
    let engine = start_engine(&host, &paths, &kind, &audio, &devices, &secrets);
    assert_eq!(lt_with(engine, screen.clone(), "setup").await, OK);
    assert!(
        screen.err().contains("`xx` is not supported"),
        "{}",
        screen.err()
    );
    let out = screen.out();
    assert!(
        out.contains("USB Headset") && out.contains("Desk Speakers"),
        "{out}"
    );
    assert!(out.contains("Translation output: Desk Speakers"), "{out}");
    assert!(out.contains("LT · App sound"), "{out}");
    assert!(out.contains("LT · Translated mic"), "{out}");
    assert!(out.contains("untranslated voice"), "{out}");
    let cfg = std::fs::read_to_string(&paths.config).unwrap();
    assert!(cfg.contains("output = \"sink_b\""), "{cfg}");
    assert!(cfg.contains("input = \"mic_a\""), "{cfg}");
    assert!(cfg.contains("target_language = \"en\""), "{cfg}");

    // With no microphone available when speech is requested -> exit 1.
    let env_nomic = Env::with(None, "gemini-live");
    lock(&env_nomic.secrets.env).clear();
    lock(&env_nomic.secrets.env).insert("GEMINI_API_KEY".into(), "paid-key".into());
    add_endpoint(&env_nomic.devices, "out", "Headset", EndpointKind::Sink);
    *lock(&env_nomic.devices.default_sink) = Some("out".into());
    push_lines(&env_nomic.screen, &["ru", "y", ""]);
    assert_eq!(env_nomic.lt("setup").await, FAILED);
    assert!(
        env_nomic.screen.err().contains("no microphone"),
        "{}",
        env_nomic.screen.err()
    );

    // With no audio output available -> exit 1.
    let env_noout = Env::with(None, "gemini-live");
    lock(&env_noout.secrets.env).clear();
    lock(&env_noout.secrets.env).insert("GEMINI_API_KEY".into(), "paid-key".into());
    push_lines(&env_noout.screen, &["ru", ""]);
    assert_eq!(env_noout.lt("setup").await, FAILED);
    assert!(
        env_noout.screen.err().contains("no audio output"),
        "{}",
        env_noout.screen.err()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn setup_switches_empty_key_direction_and_starts_main() {
    use lt_engine::ports::EndpointKind;

    let cfg = r#"
[providers.gemini]
kind = "fake"

[keys.paid]
provider = "gemini"
tier = "paid"
env_var = "PAID"

[keys.free]
provider = "gemini"
tier = "free"
env_var = "FREE"

[[devices]]
id = "video_in"
kind = "speaker"
description = "Video"

[[profiles]]
name = "main"
[[profiles.directions]]
id = "video"
input = "video_in"
target_language = "ru"
key = "free"
"#;
    let env = Env::with(Some(cfg), FAKE);
    lock(&env.secrets.env).clear();
    lock(&env.secrets.env).insert("PAID".into(), "paid-val".into());
    add_endpoint(&env.devices, "headset", "USB Headset", EndpointKind::Sink);
    *lock(&env.devices.default_sink) = Some("headset".into());
    let video_key = async || {
        let main = env.engine().profiles().await.unwrap().remove(0);
        let video = main.directions.into_iter().find(|d| d.id == "video");
        video.unwrap().key
    };

    // Declined: `video` keeps its key.
    push_lines(&env.screen, &["ru", "", "n", "n"]);
    assert_eq!(env.lt("setup").await, OK);
    assert!(lock(&env.screen.lines).is_empty());
    assert_eq!(video_key().await, "free");

    // my language=ru, speech=Enter (no), switch `video` to `paid`=Enter (default yes),
    // start `main`=Enter (default yes).
    push_lines(&env.screen, &["ru", "", "", ""]);
    let task = env.spawn("setup");
    until(|| env.screen.out().contains("running profile `main`")).await;
    env.screen.interrupt.notify_one();
    assert_eq!(task.await.unwrap(), OK);

    assert!(lock(&env.screen.lines).is_empty());
    let out = env.screen.out();
    assert!(out.contains("without a key value: video"), "{out}");
    assert_eq!(video_key().await, "paid");
}

#[tokio::test(flavor = "multi_thread")]
async fn run_opens_setup_in_terminal_and_fails_in_script() {
    use lt_engine::ports::EndpointKind;

    // Script (not a terminal): exits 2 with "no default profile" and hint to run `lt setup`.
    let script_env = Env::with(None, "gemini-live");
    assert_eq!(script_env.lt("run").await, USAGE);
    let err = script_env.screen.err();
    assert!(
        err.contains("no default profile") && err.contains("lt setup"),
        "{err}"
    );

    // Interactive terminal on fresh config: opens setup, then starts `main` without asking.
    let env = Env::with(None, "gemini-live");
    lock(&env.secrets.env).clear();
    add_endpoint(&env.devices, "headset", "USB Headset", EndpointKind::Sink);
    *lock(&env.devices.default_sink) = Some("headset".into());
    env.screen.interactive.store(true, Ordering::SeqCst);
    lock(&env.screen.secrets).push_back("valid-key\n".into());
    // tier=free, my language=ru, speech=Enter (no); NO start prompt!
    push_lines(&env.screen, &["free", "ru", ""]);
    let task = env.spawn("run");
    until(|| env.screen.out().contains("running profile `main`")).await;
    env.screen.interrupt.notify_one();
    assert_eq!(task.await.unwrap(), OK);
    assert!(lock(&env.screen.lines).is_empty());

    // Disabled direction whose key has a value counts as set up: `lt run` does not open setup.
    let disabled_cfg = r#"
[providers.gemini]
kind = "fake"

[keys.paid]
provider = "gemini"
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
enabled = false
input = "video_in"
target_language = "ru"
key = "paid"
"#;
    let disabled_env = Env::with(Some(disabled_cfg), FAKE);
    disabled_env
        .screen
        .interactive
        .store(true, Ordering::SeqCst);
    assert_eq!(disabled_env.lt("run").await, FAILED);
    assert!(
        disabled_env.screen.err().contains("no enabled directions"),
        "{}",
        disabled_env.screen.err()
    );
}

/// A fresh config with a default output, two microphones and a stored key `paid`.
fn setup_env() -> Env {
    use lt_engine::ports::EndpointKind;

    let env = Env::with(None, "gemini-live");
    lock(&env.secrets.env).clear();
    lock(&env.secrets.env).insert("GEMINI_API_KEY".into(), "good-paid".into());
    add_endpoint(&env.devices, "out", "Headset", EndpointKind::Sink);
    add_endpoint(&env.devices, "mic_a", "Built-in", EndpointKind::Source);
    add_endpoint(
        &env.devices,
        "mic_b",
        "USB Microphone",
        EndpointKind::Source,
    );
    *lock(&env.devices.default_sink) = Some("out".into());
    env
}

#[tokio::test(flavor = "multi_thread")]
async fn setup_again_with_enter_keeps_the_answers() {
    let env = setup_env();
    push_lines(&env.screen, &["ru", "y", "de", "2", "n"]);
    assert_eq!(env.lt("setup").await, OK, "{}", env.screen.err());
    let before = env.engine().profiles().await.unwrap();
    let speak = &before[0].directions[1];
    assert_eq!(
        (speak.input.as_str(), speak.target_language.as_str()),
        ("mic_b", "de")
    );

    push_lines(&env.screen, &["", "", "", "", "n"]);
    assert_eq!(env.lt("setup").await, OK, "{}", env.screen.err());
    assert!(lock(&env.screen.lines).is_empty());
    assert_eq!(env.engine().profiles().await.unwrap(), before);
}

#[tokio::test(flavor = "multi_thread")]
async fn setup_uses_a_stored_key_the_provider_did_not_judge() {
    use lt_engine::provider::{ProviderError, ProviderErrorKind};

    for kind in [
        ProviderErrorKind::Network,
        ProviderErrorKind::Quota,
        ProviderErrorKind::Server,
        ProviderErrorKind::ModelConfig,
    ] {
        let env = setup_env();
        *lock(&env.kind.verify_error) = Some(ProviderError::new(kind, "no verdict"));
        push_lines(&env.screen, &["ru", "", "n"]);
        assert_eq!(env.lt("setup").await, OK, "{kind}: {}", env.screen.err());
        assert!(
            env.screen.err().contains("key `paid` was not checked"),
            "{kind}: {}",
            env.screen.err()
        );
        let profiles = env.engine().profiles().await.unwrap();
        assert_eq!(profiles[0].directions[0].key, "paid", "{kind}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn setup_keeps_the_key_of_listen_when_its_quota_is_exhausted() {
    let env = setup_env();
    lock(&env.secrets.env).insert("GEMINI_API_KEY_FREE".into(), "free-value".into());
    push_lines(&env.screen, &["ru", "", "n"]);
    assert_eq!(env.lt("setup").await, OK);
    assert_eq!(env.lt("profiles set main listen --key free").await, OK);

    lock(&env.secrets.env).insert("GEMINI_API_KEY_FREE".into(), "exhausted".into());
    push_lines(&env.screen, &["", "", "n"]);
    assert_eq!(env.lt("setup").await, OK);
    let err = env.screen.err();
    assert!(err.contains("key `free` was not checked"), "{err}");
    let profiles = env.engine().profiles().await.unwrap();
    assert_eq!(profiles[0].directions[0].key, "free");
}

#[tokio::test(flavor = "multi_thread")]
async fn setup_does_not_replace_a_key_waiting_for_approval() {
    let config = CONFIG.replace(
        "kind = \"fake\"",
        "kind = \"fake\"\nsession_endpoint = \"wss://proxy.example/ws\"",
    );
    let env = Env::with(Some(&config), FAKE);
    lock(&env.screen.secrets).push_back("new-value".into());
    push_lines(&env.screen, &["paid"]);
    assert_eq!(env.lt("setup").await, FAILED);
    let err = env.screen.err();
    assert!(err.contains("lt keys approve paid"), "{err}");
    assert_eq!(env.secrets.values(), Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn setup_never_prints_a_key_pasted_at_another_question() {
    use lt_engine::provider::{Language, TargetLanguages};

    let mut env = setup_env();
    let mut capabilities = full_capabilities();
    capabilities.target_languages = TargetLanguages::Fixed(vec![Language {
        code: "ru".into(),
        name: "Russian".into(),
    }]);
    env.kind = FakeKind::new("gemini-live", capabilities);
    // The answers of a first setup piped again: the working key is not asked for any more.
    push_lines(&env.screen, &["free", "AIza-pasted-key", "ru", "", "n"]);
    assert_eq!(env.lt("setup").await, OK);
    let err = env.screen.err();
    assert!(err.contains("`free` is not supported"), "{err}");
    assert!(
        !err.contains("AIza") && !env.screen.out().contains("AIza"),
        "{err}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn unreadable_secret_store_is_not_a_missing_setup() {
    let env = Env::new();
    env.secrets.fail_get.store(true, Ordering::SeqCst);
    env.screen.interactive.store(true, Ordering::SeqCst);
    assert_eq!(env.lt("run").await, FAILED);
    assert_eq!(env.lt("setup").await, FAILED);
    assert!(
        !env.screen.out().contains("aistudio"),
        "{}",
        env.screen.out()
    );
    let err = env.screen.err();
    assert_eq!(err.matches("keyring is locked").count(), 2, "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn without_virtual_devices_a_direction_is_set_up_by_hand() {
    let env = Env::with(None, "gemini-live");
    env.devices.no_virtual_devices.store(true, Ordering::SeqCst);
    for (name, description) in [("cable", "Cable"), ("headphones", "Headphones")] {
        let sink = lt_engine::ports::EndpointKind::Sink;
        add_endpoint(&env.devices, name, description, sink);
    }
    env.screen.interactive.store(true, Ordering::SeqCst);

    assert_eq!(env.lt("devices add-speaker tv").await, FAILED);
    assert_eq!(
        env.screen.err(),
        "error: virtual devices are not supported on this system"
    );
    assert!(!env.paths.config.exists());

    // Neither command asks anything: a question without a scripted answer prints an error.
    for (args, code) in [("setup", FAILED), ("run", USAGE), ("profiles list", OK)] {
        lock(&env.screen.err).clear();
        lock(&env.screen.out).clear();
        assert_eq!(env.lt(args).await, code, "{args}");
        let text = env.screen.out() + &env.screen.err();
        for command in lt_engine::MANUAL_SETUP {
            assert!(text.contains(command), "`{command}` not in: {text}");
        }
        assert!(!text.contains("end of input"), "{text}");
        assert!(!text.contains("lt setup"), "{text}");
    }

    lock(&env.screen.out).clear();
    assert_eq!(env.lt("devices list").await, OK);
    let text = env.screen.out();
    assert!(text.contains("cable") && !text.contains("add-"), "{text}");

    // The commands it names work.
    lock(&env.screen.secrets).push_back("work-value".into());
    let values = [
        ("<paid|free>", "paid"),
        ("<key>", "work"),
        ("<profile>", "tv"),
        ("<id>", "tv"),
        ("<input>", "cable"),
        ("<output>", "headphones"),
        ("<code>", "ru"),
    ];
    for command in lt_engine::MANUAL_SETUP {
        let args = values
            .iter()
            .fold(command.to_owned(), |text, (name, value)| {
                text.replace(name, value)
            });
        let code = env.lt(args.strip_prefix("lt ").unwrap()).await;
        assert_eq!(code, OK, "`{args}` failed:\n{}", env.screen.err());
    }
    let running = env.spawn("run tv");
    until(|| lock(&env.audio.feeds).contains_key("cable") || running.is_finished()).await;
    env.screen.interrupt.notify_one();
    assert_eq!(running.await.unwrap(), OK, "{}", env.screen.err());
}
