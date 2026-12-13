//! Test harness: an engine over `lt-testkit` fakes and a presenter whose output is recorded.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::time::Instant;

use lt_engine::provider::{
    Capabilities, Language, ProviderKind, ProviderRegistry, TargetLanguages,
};
use lt_engine::{Deps, EngineHandle, Paths};
use lt_testkit::{
    FAKE, FakeAudio, FakeDevices, FakeKind, FakeOutputs, FakeSecrets, FaultyHost, Layout, chunk,
    full_capabilities, lock,
};

use crate::presenter::Core;
use crate::presenter::events::Output;
use crate::presenter::reducer::{Effect, RunView};

pub const CONFIG: &str = r#"
[providers.gemini]
kind = "fake"
price_in = 0.0053
price_out = 0.0315

[keys.paid]
provider = "gemini"
tier = "paid"
env = "PAID"

[keys.free]
provider = "gemini"
tier = "free"
env = "FREE"

[[devices]]
id = "video_in"
kind = "sink"
description = "Video"

[[profiles]]
name = "video"
[[profiles.directions]]
source = "video_in"
target = "ru"
key = "paid"

[[profiles]]
name = "call"
[[profiles.directions]]
source = "mic"
target = "en"
key = "paid"
"#;

pub fn text_capabilities() -> Capabilities {
    let language = |code: &str| Language {
        code: code.into(),
        name: code.into(),
    };
    Capabilities {
        speech_output: false,
        voice_selection: false,
        voice_replication: false,
        echo: false,
        source_auto_detect: false,
        source_selection: true,
        target_languages: TargetLanguages::Fixed(vec![language("en"), language("de")]),
    }
}

pub struct Env {
    temp: Option<tempfile::TempDir>,
    pub paths: Paths,
    pub kind: Arc<FakeKind>,
    /// Kind `text`: transcripts only, needs a source language, targets `en` and `de`.
    pub text: Arc<FakeKind>,
    pub audio: Arc<FakeAudio>,
    pub devices: Arc<FakeDevices>,
    pub secrets: Arc<FakeSecrets>,
    pub host: Arc<FaultyHost>,
}

impl Env {
    pub fn new() -> Self {
        Self::with(CONFIG)
    }

    pub fn with(config: &str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let mut env = Self::at(temp.path(), config);
        env.temp = Some(temp);
        env
    }

    /// Fakes over files under `root`, written with `config` unless one exists already.
    pub fn at(root: &std::path::Path, config: &str) -> Self {
        let layout = Layout::new(root);
        if !layout.config.exists() {
            layout.write_config(config);
        }
        let host = FaultyHost::new(&layout.runtime_dir);
        Self {
            temp: None,
            paths: Paths {
                config: layout.config,
                keys: layout.keys,
            },
            kind: FakeKind::new(FAKE, full_capabilities()),
            text: FakeKind::new("text", text_capabilities()),
            audio: Arc::new(FakeAudio::default()),
            devices: Arc::new(FakeDevices::default()),
            secrets: FakeSecrets::with_test_keys(),
            host,
        }
    }

    /// An engine on these fakes, as one process has.
    pub fn engine(&self) -> EngineHandle {
        self.engine_with(self.kind.clone())
    }

    /// An engine whose `fake` kind is `kind`.
    pub fn engine_with(&self, kind: Arc<dyn ProviderKind>) -> EngineHandle {
        let mut kinds = ProviderRegistry::default();
        kinds.register(kind);
        kinds.register(self.text.clone());
        lt_engine::start(Deps {
            audio: self.audio.clone(),
            outputs: Arc::new(FakeOutputs::default()),
            devices: self.devices.clone(),
            host: self.host.clone(),
            secrets: self.secrets.clone(),
            kinds,
            paths: self.paths.clone(),
        })
    }
}

/// A presenter on an engine, recording everything it publishes.
pub struct Ui {
    pub core: Core,
    /// Everything published, with the (possibly paused) time it was published at.
    pub out: Arc<Mutex<Vec<(Instant, Output)>>>,
}

impl Ui {
    pub fn new(engine: EngineHandle) -> Self {
        let out = Arc::new(Mutex::new(Vec::new()));
        let sink = out.clone();
        let core = Core::start(engine, move |o| lock(&sink).push((Instant::now(), o)));
        Self { core, out }
    }

    pub fn effects(&self) -> Vec<Effect> {
        lock(&self.out)
            .iter()
            .filter_map(|(_, o)| match o {
                Output::Effect(e) => Some(e.clone()),
                _ => None,
            })
            .collect()
    }

    /// The latest published run view.
    pub fn view(&self) -> RunView {
        lock(&self.out)
            .iter()
            .rev()
            .find_map(|(_, o)| match o {
                Output::View(v) => Some(v.clone()),
                _ => None,
            })
            .unwrap_or_default()
    }

    pub async fn until_view(&self, condition: impl Fn(&RunView) -> bool) -> RunView {
        until(|| condition(&self.view())).await;
        self.view()
    }
}

pub async fn until(condition: impl Fn() -> bool) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("condition holds in time");
}

/// Opens the session of the running `video` profile with one loud chunk.
pub async fn speak(env: &Env) {
    until(|| lock(&env.audio.feeds).contains_key("video_in")).await;
    env.audio.feed("video_in").send(chunk(1, true)).unwrap();
    until(|| env.kind.session_count() == 1).await;
}
