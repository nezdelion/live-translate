//! Config file model (`config.toml`). Holds no key values.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

/// Kind id of the built-in Gemini Live provider.
pub const GEMINI_KIND: &str = "gemini-live";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub auto_start: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_profile: Option<String>,
    #[serde(default)]
    pub providers: IndexMap<String, Provider>,
    #[serde(default)]
    pub keys: IndexMap<String, Key>,
    // Empty lists are left out so that `[[devices]]` / `[[profiles]]` tables can be appended.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub devices: Vec<Device>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub profiles: Vec<Profile>,
}

/// Defaults used only when no config file exists yet.
impl Default for Config {
    fn default() -> Self {
        let gemini = Provider {
            kind: GEMINI_KIND.to_owned(),
            endpoint: None,
            rest_endpoint: None,
            model: None,
            price_in: 0.0053,
            price_out: 0.0315,
        };
        let key = |tier, env: &str| Key {
            provider: "gemini".to_owned(),
            tier,
            env: Some(env.to_owned()),
        };
        Self {
            auto_start: false,
            last_profile: None,
            providers: IndexMap::from([("gemini".to_owned(), gemini)]),
            keys: IndexMap::from([
                ("paid".to_owned(), key(Tier::Paid, "GEMINI_API_KEY")),
                ("free".to_owned(), key(Tier::Free, "GEMINI_API_KEY_FREE")),
            ]),
            devices: Vec::new(),
            profiles: Vec::new(),
        }
    }
}

impl Config {
    pub fn device(&self, id: &str) -> Option<&Device> {
        self.devices.iter().find(|d| d.id == id)
    }

    /// The sink audio played into endpoint `name` lands in: the playback sink behind a
    /// managed microphone, else `name` itself.
    pub fn played_sink(&self, name: &str) -> String {
        match self.device(name) {
            Some(device) if device.kind == DeviceKind::Mic => mic_play_sink(name),
            _ => name.to_owned(),
        }
    }
}

/// A translation provider instance: which implementation, where, and what it costs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    pub kind: String,
    /// Session endpoint override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// REST base override (voices and other REST operations).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rest_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// USD per minute of input audio.
    #[serde(default)]
    pub price_in: f64,
    /// USD per minute of output audio.
    #[serde(default)]
    pub price_out: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Key {
    pub provider: String,
    pub tier: Tier,
    /// Environment variable used when the secret store has no value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    Paid,
    Free,
}

/// Shown wherever keys or costs of a free key appear.
pub const FREE_TIER_NOTE: &str = "free tier: the provider may use the data to improve its products";

impl Tier {
    /// Data-use note of free keys.
    pub fn note(self) -> Option<&'static str> {
        (self == Tier::Free).then_some(FREE_TIER_NOTE)
    }
}

/// A virtual device managed by this app.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Device {
    pub id: String,
    pub kind: DeviceKind,
    pub description: String,
    #[serde(default)]
    pub persist: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeviceKind {
    /// Virtual sink applications play into; captured through its monitor.
    Sink,
    /// Virtual microphone `<id>` fed by the playback sink `<id>_play`.
    Mic,
}

impl Device {
    /// Endpoint names this device creates on the audio server.
    pub fn endpoint_names(&self) -> Vec<String> {
        match self.kind {
            DeviceKind::Sink => vec![self.id.clone()],
            DeviceKind::Mic => vec![mic_play_sink(&self.id), self.id.clone()],
        }
    }
}

/// Name of the playback sink behind virtual microphone `id`.
pub fn mic_play_sink(id: &str) -> String {
    format!("{id}_play")
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub name: String,
    pub directions: Vec<Direction>,
}

/// One translation direction: source endpoint -> provider of `key` -> output endpoint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Direction {
    pub source: String,
    /// Spoken language of the source; only for providers that need it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_language: Option<String>,
    pub target: String,
    pub key: String,
    /// Output endpoint; the system default output when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    #[serde(default)]
    pub echo: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Option<String>,
    /// Base playback speed, 0.5-3.0.
    #[serde(default = "default_speed")]
    pub speed: f64,
    /// Energy gate threshold in dBFS, -90 to 0.
    #[serde(default = "default_gate_db")]
    pub gate_db: f64,
    /// Seconds of silence after which the session closes, 10-110.
    #[serde(default = "default_idle_close")]
    pub idle_close: f64,
}

fn default_speed() -> f64 {
    1.0
}

fn default_gate_db() -> f64 {
    -50.0
}

fn default_idle_close() -> f64 {
    90.0
}

impl Direction {
    /// A direction with every option at its default.
    pub fn new(source: &str, target: &str, key: &str) -> Self {
        Self {
            source: source.to_owned(),
            source_language: None,
            target: target.to_owned(),
            key: key.to_owned(),
            output: None,
            echo: false,
            voice: None,
            speed: default_speed(),
            gate_db: default_gate_db(),
            idle_close: default_idle_close(),
        }
    }
}

/// Label of the direction at `index` in a profile: `A`, `B`.
pub fn direction_label(index: usize) -> char {
    u8::try_from(index)
        .ok()
        .filter(|&i| i < 26)
        .map_or('?', |i| (b'A' + i) as char)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: &str = r#"
auto_start = true
last_profile = "call"

[providers.gemini]
kind = "gemini-live"
price_in = 0.0053
price_out = 0.0315

[providers.gemini-proxy]
kind = "gemini-live"
endpoint = "wss://proxy.example/ws"
rest_endpoint = "https://proxy.example"
model = "models/gemini-5-live-translate"

[keys.paid]
provider = "gemini"
tier = "paid"
env = "GEMINI_API_KEY"

[keys.p2]
provider = "gemini-proxy"
tier = "free"

[[devices]]
id = "call_in"
kind = "sink"
description = "Call-In"
persist = true

[[devices]]
id = "translated"
kind = "mic"
description = "Translated Микрофон"

[[profiles]]
name = "call"

[[profiles.directions]]
source = "alsa_input.usb"
target = "en"
key = "paid"
output = "translated"
voice = "Kore"
speed = 1.5
gate_db = -45.0
idle_close = 60.0

[[profiles.directions]]
source = "call_in"
target = "ru"
key = "p2"
echo = true
"#;

    #[test]
    fn toml_round_trip_keeps_everything() {
        let config: Config = toml::from_str(FULL).unwrap();
        let text = toml::to_string(&config).unwrap();
        assert_eq!(toml::from_str::<Config>(&text).unwrap(), config);
        assert_eq!(
            toml::from_str::<Config>(&toml::to_string(&Config::default()).unwrap()).unwrap(),
            Config::default()
        );
        // Key order is config order: it decides which key serves provider-wide operations.
        assert_eq!(config.keys.keys().collect::<Vec<_>>(), ["paid", "p2"]);
    }

    #[test]
    fn minimal_profile_takes_defaults() {
        let config: Config = toml::from_str(
            r#"
[[profiles]]
name = "video"
[[profiles.directions]]
source = "video_in"
target = "ru"
key = "free"
"#,
        )
        .unwrap();
        assert_eq!(
            config.profiles[0].directions,
            [Direction::new("video_in", "ru", "free")]
        );
        let d = &config.profiles[0].directions[0];
        assert_eq!(
            (d.speed, d.gate_db, d.idle_close, d.echo),
            (1.0, -50.0, 90.0, false)
        );
        assert_eq!(
            (&d.output, &d.voice, &d.source_language),
            (&None, &None, &None)
        );
    }

    #[test]
    fn defaults_seed_gemini_provider_and_keys_only_without_a_file() {
        let seeded = Config::default();
        let gemini = &seeded.providers["gemini"];
        assert_eq!(gemini.kind, GEMINI_KIND);
        assert_eq!(
            (gemini.endpoint.as_deref(), gemini.model.as_deref()),
            (None, None)
        );
        assert_eq!((gemini.price_in, gemini.price_out), (0.0053, 0.0315));
        let keys: Vec<_> = seeded
            .keys
            .iter()
            .map(|(name, k)| (name.as_str(), k.provider.as_str(), k.tier, k.env.as_deref()))
            .collect();
        assert_eq!(
            keys,
            [
                ("paid", "gemini", Tier::Paid, Some("GEMINI_API_KEY")),
                ("free", "gemini", Tier::Free, Some("GEMINI_API_KEY_FREE")),
            ]
        );
        assert!(seeded.devices.is_empty() && seeded.profiles.is_empty() && !seeded.auto_start);

        // An existing file without these entries does not get them back.
        let empty: Config = toml::from_str("").unwrap();
        assert!(empty.providers.is_empty() && empty.keys.is_empty());
    }

    #[test]
    fn mic_creates_play_sink_and_source() {
        let mic = Device {
            id: "translated".into(),
            kind: DeviceKind::Mic,
            description: "Mic".into(),
            persist: false,
        };
        assert_eq!(mic.endpoint_names(), ["translated_play", "translated"]);
    }
}
