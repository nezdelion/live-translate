//! Engine on fakes over temp files, for the engine's own tests.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use lt_core::config::Config;
use lt_core::provider::ProviderRegistry;
use lt_testkit::{
    FAKE, FakeAudio, FakeDevices, FakeKind, FakeOutputs, FakeSecrets, FaultyHost, Layout,
    full_capabilities,
};

use crate::{Deps, EngineHandle, Paths};

/// An engine on fakes over temp files.
pub struct Harness {
    /// Owns the files of a harness made by [`Harness::with_kinds`].
    temp: Option<tempfile::TempDir>,
    pub root: PathBuf,
    pub paths: Paths,
    pub host: Arc<FaultyHost>,
    pub kinds: ProviderRegistry,
    pub kind: Arc<FakeKind>,
    pub audio: Arc<FakeAudio>,
    pub outputs: Arc<FakeOutputs>,
    pub devices: Arc<FakeDevices>,
    pub secrets: Arc<FakeSecrets>,
    pub engine: EngineHandle,
}

/// Config with provider `p` of the fake kind, keys `paid` and `free` (env `PAID`, `FREE`),
/// managed sink `video_in` and profile `video` on it.
pub const CONFIG: &str = r#"
[providers.p]
kind = "fake"
price_input_per_min = 0.0053
price_output_per_min = 0.0315

[keys.paid]
provider = "p"
tier = "paid"
env_var = "PAID"

[keys.free]
provider = "p"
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

impl Harness {
    pub fn new(config: Option<&str>) -> Self {
        Self::with_kinds(config, &[])
    }

    /// Engine with extra provider kinds besides `fake`.
    pub fn with_kinds(config: Option<&str>, extra: &[Arc<FakeKind>]) -> Self {
        let temp = tempfile::tempdir().unwrap();
        if let Some(text) = config {
            Layout::new(temp.path()).write_config(text);
        }
        let mut harness = Self::at(temp.path(), extra);
        harness.temp = Some(temp);
        harness
    }

    /// Engine on the files and runtime dir under `root`, shared with other processes.
    pub fn at(root: &Path, extra: &[Arc<FakeKind>]) -> Self {
        let layout = Layout::new(root);
        let paths = Paths {
            config: layout.config,
            keys: layout.keys,
        };
        Self::build(
            root.to_owned(),
            paths,
            FaultyHost::new(&layout.runtime_dir),
            extra,
        )
    }

    /// Another engine on the same files and runtime dir.
    pub fn sibling(&self) -> EngineHandle {
        crate::start(self.deps(FaultyHost::new(&self.runtime_dir())))
    }

    fn build(root: PathBuf, paths: Paths, host: Arc<FaultyHost>, extra: &[Arc<FakeKind>]) -> Self {
        let kind = FakeKind::new(FAKE, full_capabilities());
        let mut kinds = ProviderRegistry::default();
        kinds.register(kind.clone());
        for extra in extra {
            kinds.register(extra.clone());
        }
        let secrets = FakeSecrets::with_test_keys();
        let (audio, outputs, devices) = (
            Arc::new(FakeAudio::default()),
            Arc::new(FakeOutputs::default()),
            Arc::new(FakeDevices::default()),
        );
        let engine = crate::start(Deps {
            audio: audio.clone(),
            outputs: outputs.clone(),
            devices: devices.clone(),
            passthrough: devices.clone(),
            host: host.clone(),
            secrets: secrets.clone(),
            kinds: kinds.clone(),
            paths: paths.clone(),
        });
        Self {
            temp: None,
            root,
            paths,
            host,
            kinds,
            kind,
            audio,
            outputs,
            devices,
            secrets,
            engine,
        }
    }

    fn deps(&self, host: Arc<FaultyHost>) -> Deps {
        Deps {
            audio: self.audio.clone(),
            outputs: self.outputs.clone(),
            devices: self.devices.clone(),
            passthrough: self.devices.clone(),
            host,
            secrets: self.secrets.clone(),
            kinds: self.kinds.clone(),
            paths: self.paths.clone(),
        }
    }

    pub fn config(&self) -> Config {
        toml::from_str(&std::fs::read_to_string(&self.paths.config).unwrap()).unwrap()
    }

    pub fn config_text(&self) -> Option<String> {
        std::fs::read_to_string(&self.paths.config).ok()
    }

    pub fn runtime_dir(&self) -> PathBuf {
        Layout::new(&self.root).runtime_dir
    }
}
