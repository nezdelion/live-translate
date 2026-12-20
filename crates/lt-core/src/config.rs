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
    pub language: Option<String>,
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
            session_endpoint: None,
            rest_endpoint: None,
            model: None,
            price_input_per_min: 0.0053,
            price_output_per_min: 0.0315,
        };
        let key = |tier, env_var: &str| Key {
            provider: "gemini".to_owned(),
            tier,
            env_var: Some(env_var.to_owned()),
        };
        Self {
            auto_start: false,
            language: None,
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
    pub session_endpoint: Option<String>,
    /// REST base override (voices and other REST operations).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rest_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// USD per minute of input audio.
    #[serde(default)]
    pub price_input_per_min: f64,
    /// USD per minute of output audio.
    #[serde(default)]
    pub price_output_per_min: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Key {
    pub provider: String,
    pub tier: Tier,
    /// Environment variable used when the secret store has no value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_var: Option<String>,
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

/// Default original-audio volume (linear amplitude) for a virtual speaker while translating.
pub const DEFAULT_SPEAKER_ORIGINAL_VOLUME: f64 = 0.15;
/// Default original-audio volume (linear amplitude) for a virtual microphone while translating.
pub const DEFAULT_MIC_ORIGINAL_VOLUME: f64 = 0.0;

/// A virtual device managed by this app.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Device {
    pub id: String,
    pub kind: DeviceKind,
    pub description: String,
    #[serde(default)]
    pub persist: bool,
    /// Target endpoint for audio passthrough (a sink for a speaker, a source for a microphone).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passthrough: Option<String>,
    /// Linear amplitude (0.0-1.0) of the original audio while translating.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_volume: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeviceKind {
    /// Virtual speaker: a sink applications play into, captured through its monitor.
    Speaker,
    /// Virtual microphone `<id>` fed by the playback sink `<id>_play`.
    Mic,
}

impl DeviceKind {
    /// Default original-audio volume (linear amplitude) for this device kind.
    pub fn default_original_volume(self) -> f64 {
        match self {
            DeviceKind::Speaker => DEFAULT_SPEAKER_ORIGINAL_VOLUME,
            DeviceKind::Mic => DEFAULT_MIC_ORIGINAL_VOLUME,
        }
    }
}

impl Device {
    /// Endpoint names this device creates on the audio server.
    pub fn endpoint_names(&self) -> Vec<String> {
        match self.kind {
            DeviceKind::Speaker => vec![self.id.clone()],
            DeviceKind::Mic => vec![mic_play_sink(&self.id), self.id.clone()],
        }
    }

    /// Configured `original_volume`, or the default for this device's kind.
    pub fn effective_original_volume(&self) -> f64 {
        self.original_volume
            .unwrap_or_else(|| self.kind.default_original_volume())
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

/// Direction id used for ad-hoc runs.
pub const ADHOC_DIRECTION_ID: &str = "adhoc";

/// One translation direction: input endpoint -> provider of `key` -> output endpoint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Direction {
    pub id: String,
    /// Whether this direction runs when its profile is active.
    #[serde(default = "default_enabled", skip_serializing_if = "is_true")]
    pub enabled: bool,
    pub input: String,
    /// Spoken language of the input; only for providers that need it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_language: Option<String>,
    pub target_language: String,
    pub key: String,
    /// Output endpoint; the system default output when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<String>,
    /// Also speak speech that is already in the target language.
    #[serde(default)]
    pub echo_target_language: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Option<String>,
    /// Base playback speed, 0.5-3.0.
    #[serde(default = "default_playback_speed")]
    pub playback_speed: f64,
    /// Level in dBFS below which input counts as silence, -90 to 0; silence is not sent except
    /// shortly after speech and just before it resumes.
    #[serde(default = "default_silence_threshold_db")]
    pub silence_threshold_db: f64,
    /// Seconds of silence after which the session closes, 10-110.
    #[serde(default = "default_close_after_silence_s")]
    pub close_after_silence_s: f64,
}

fn default_enabled() -> bool {
    true
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde's skip_serializing_if passes `&T`
fn is_true(v: &bool) -> bool {
    *v
}

fn default_playback_speed() -> f64 {
    1.0
}

fn default_silence_threshold_db() -> f64 {
    -50.0
}

fn default_close_after_silence_s() -> f64 {
    90.0
}

impl Direction {
    /// A direction with every option at its default.
    pub fn new(id: &str, input: &str, target_language: &str, key: &str) -> Self {
        Self {
            id: id.to_owned(),
            enabled: true,
            input: input.to_owned(),
            source_language: None,
            target_language: target_language.to_owned(),
            key: key.to_owned(),
            output: None,
            echo_target_language: false,
            voice: None,
            playback_speed: default_playback_speed(),
            silence_threshold_db: default_silence_threshold_db(),
            close_after_silence_s: default_close_after_silence_s(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: &str = r#"
auto_start = true
language = "ru"
last_profile = "call"

[providers.gemini]
kind = "gemini-live"
price_input_per_min = 0.0053
price_output_per_min = 0.0315

[providers.gemini-proxy]
kind = "gemini-live"
session_endpoint = "wss://proxy.example/ws"
rest_endpoint = "https://proxy.example"
model = "models/gemini-5-live-translate"

[keys.paid]
provider = "gemini"
tier = "paid"
env_var = "GEMINI_API_KEY"

[keys.p2]
provider = "gemini-proxy"
tier = "free"

[[devices]]
id = "call_in"
kind = "speaker"
description = "Call-In"
persist = true

[[devices]]
id = "translated"
kind = "mic"
description = "Translated Микрофон"

[[profiles]]
name = "call"

[[profiles.directions]]
id = "call_out"
input = "alsa_input.usb"
target_language = "en"
key = "paid"
output = "translated"
voice = "Kore"
playback_speed = 1.5
silence_threshold_db = -45.0
close_after_silence_s = 60.0

[[profiles.directions]]
id = "call_in"
input = "call_in"
target_language = "ru"
key = "p2"
echo_target_language = true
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
id = "tv"
input = "video_in"
target_language = "ru"
key = "free"
"#,
        )
        .unwrap();
        assert_eq!(
            config.profiles[0].directions,
            [Direction::new("tv", "video_in", "ru", "free")]
        );
        let d = &config.profiles[0].directions[0];
        assert_eq!(d.id, "tv");
        assert!(d.enabled);
        assert_eq!(
            (
                d.playback_speed,
                d.silence_threshold_db,
                d.close_after_silence_s,
                d.echo_target_language
            ),
            (1.0, -50.0, 90.0, false)
        );
        assert_eq!(
            (&d.output, &d.voice, &d.source_language),
            (&None, &None, &None)
        );
        // `enabled = true` and `language = None` are omitted when serializing.
        let serialized = toml::to_string(&config).unwrap();
        assert!(!serialized.contains("enabled"), "{serialized}");
        assert!(!serialized.contains("\nlanguage"), "{serialized}");
        assert!(!serialized.starts_with("language"), "{serialized}");
    }

    #[test]
    fn direction_without_id_is_rejected_with_line() {
        let text = "[[profiles]]\nname = \"video\"\n[[profiles.directions]]\ninput = \"video_in\"\ntarget_language = \"ru\"\nkey = \"free\"\n";
        let err = toml::from_str::<Config>(text).unwrap_err().to_string();
        assert!(err.contains("missing field `id`"), "{err}");
        assert!(err.contains("line 3"), "{err}");
    }

    #[test]
    fn disabled_direction_round_trips() {
        let text = "[[profiles]]\nname = \"home\"\n[[profiles.directions]]\nid = \"tv\"\nenabled = false\ninput = \"video_in\"\ntarget_language = \"ru\"\nkey = \"free\"\n";
        let config: Config = toml::from_str(text).unwrap();
        assert!(!config.profiles[0].directions[0].enabled);
        let serialized = toml::to_string(&config).unwrap();
        assert!(serialized.contains("enabled = false"), "{serialized}");
        assert_eq!(toml::from_str::<Config>(&serialized).unwrap(), config);
    }

    #[test]
    fn earlier_key_names_are_rejected() {
        let direction = "[[profiles]]\nname = \"v\"\n[[profiles.directions]]\nid = \"d\"\ninput = \"a\"\ntarget_language = \"ru\"\nkey = \"k\"\n";
        let cases = [
            (
                format!("{direction}source = \"a\"\n"),
                "unknown field `source`",
            ),
            (
                format!("{direction}target = \"ru\"\n"),
                "unknown field `target`",
            ),
            (format!("{direction}echo = true\n"), "unknown field `echo`"),
            (format!("{direction}speed = 1.0\n"), "unknown field `speed`"),
            (
                format!("{direction}gate_db = -45.0\n"),
                "unknown field `gate_db`",
            ),
            (
                format!("{direction}idle_close = 60.0\n"),
                "unknown field `idle_close`",
            ),
            (
                "[providers.g]\nkind = \"gemini-live\"\nendpoint = \"wss://x/ws\"\n".to_owned(),
                "unknown field `endpoint`",
            ),
            (
                "[providers.g]\nkind = \"gemini-live\"\nprice_in = 0.1\n".to_owned(),
                "unknown field `price_in`",
            ),
            (
                "[providers.g]\nkind = \"gemini-live\"\nprice_out = 0.1\n".to_owned(),
                "unknown field `price_out`",
            ),
            (
                "[keys.k]\nprovider = \"g\"\ntier = \"paid\"\nenv = \"K\"\n".to_owned(),
                "unknown field `env`",
            ),
            (
                "[[devices]]\nid = \"d\"\nkind = \"sink\"\ndescription = \"d\"\n".to_owned(),
                "unknown variant `sink`",
            ),
        ];
        for (text, expected) in cases {
            let error = toml::from_str::<Config>(&text).unwrap_err().to_string();
            assert!(error.contains(expected), "{text}: {error}");
        }
    }

    #[test]
    fn defaults_seed_gemini_provider_and_keys_only_without_a_file() {
        let seeded = Config::default();
        let gemini = &seeded.providers["gemini"];
        assert_eq!(gemini.kind, GEMINI_KIND);
        assert_eq!(
            (gemini.session_endpoint.as_deref(), gemini.model.as_deref()),
            (None, None)
        );
        assert_eq!(
            (gemini.price_input_per_min, gemini.price_output_per_min),
            (0.0053, 0.0315)
        );
        let keys: Vec<_> = seeded
            .keys
            .iter()
            .map(|(name, k)| {
                (
                    name.as_str(),
                    k.provider.as_str(),
                    k.tier,
                    k.env_var.as_deref(),
                )
            })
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
            passthrough: None,
            original_volume: None,
        };
        assert_eq!(mic.endpoint_names(), ["translated_play", "translated"]);
    }

    #[test]
    fn passthrough_defaults_round_trip_and_unknown_field() {
        // Old TOML without passthrough fields loads unchanged.
        let old: Config = toml::from_str(FULL).unwrap();
        assert_eq!(old.devices[0].passthrough, None);
        assert_eq!(old.devices[0].original_volume, None);
        assert_eq!(old.devices[0].effective_original_volume(), 0.15);
        assert_eq!(old.devices[1].effective_original_volume(), 0.0);

        // Round trip with both device kinds.
        let with_pt = r#"
[[devices]]
id = "lt_listen"
kind = "speaker"
description = "Listen"
passthrough = "alsa_output.usb-headset"

[[devices]]
id = "lt_speak"
kind = "mic"
description = "Speak"
passthrough = "alsa_input.usb"
original_volume = 0.05
"#;
        let parsed: Config = toml::from_str(with_pt).unwrap();
        assert_eq!(
            parsed.devices[0].passthrough.as_deref(),
            Some("alsa_output.usb-headset")
        );
        assert_eq!(parsed.devices[0].original_volume, None);
        assert_eq!(parsed.devices[0].effective_original_volume(), 0.15);
        assert_eq!(
            parsed.devices[1].passthrough.as_deref(),
            Some("alsa_input.usb")
        );
        assert_eq!(parsed.devices[1].original_volume, Some(0.05));
        assert_eq!(parsed.devices[1].effective_original_volume(), 0.05);
        let serialized = toml::to_string(&parsed).unwrap();
        assert_eq!(toml::from_str::<Config>(&serialized).unwrap(), parsed);

        // Misspelled passthrough field is rejected with line number.
        let bad = "[[devices]]\nid = \"d\"\nkind = \"speaker\"\ndescription = \"D\"\npasthrough = \"H\"\n";
        let err = toml::from_str::<Config>(bad).unwrap_err().to_string();
        assert!(err.contains("unknown field `pasthrough`"), "{err}");
        assert!(err.contains("line 5"), "{err}");
    }
}
