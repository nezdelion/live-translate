//! Whole-config validation.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::ops::RangeInclusive;

use url::{Host, Url};

use crate::config::{Config, DeviceKind, Direction, Profile, Provider};
use crate::provider::ProviderRegistry;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationError {
    /// Where the problem is, for example `profiles.video.tv.playback_speed`.
    pub path: String,
    pub message: String,
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path, self.message)
    }
}

const SPEED: RangeInclusive<f64> = 0.5..=3.0;
const GATE_DB: RangeInclusive<f64> = -90.0..=0.0;
const IDLE_CLOSE: RangeInclusive<f64> = 10.0..=110.0;
const VOLUME: RangeInclusive<f64> = 0.0..=1.0;

/// Checks a profile's enabled directions for audio feedback loops, following every output
/// (explicit or resolved `default_output`) through speaker passthroughs.
pub fn check_profile_feedback(
    config: &Config,
    profile: &Profile,
    default_output: Option<&str>,
) -> Vec<String> {
    let enabled: Vec<&Direction> = profile.directions.iter().filter(|d| d.enabled).collect();
    check_directions_feedback(config, &enabled, default_output)
}

/// Checks `directions` for audio feedback loops, following every output (explicit or resolved
/// `default_output`) through speaker passthroughs. Returns human-readable loop descriptions.
pub fn check_directions_feedback(
    config: &Config,
    directions: &[&Direction],
    default_output: Option<&str>,
) -> Vec<String> {
    let captured: Vec<(&str, String)> = directions
        .iter()
        .map(|d| (d.id.as_str(), config.played_sink(&d.input)))
        .collect();
    let mut errors = Vec::new();
    for d in directions {
        let Some(output) = d.output.as_deref().or(default_output) else {
            continue;
        };
        let path = sink_chain(config, &config.played_sink(output));
        for &(target_id, ref sink) in &captured {
            if let Some(pos) = path.iter().position(|s| s == sink) {
                let reached = &path[..=pos];
                let via = if reached.len() == 1 {
                    format!("`{}`", reached[0])
                } else {
                    reached
                        .iter()
                        .map(|s| format!("`{s}`"))
                        .collect::<Vec<_>>()
                        .join(" to ")
                };
                errors.push(format!(
                    "feedback loop: direction {} plays into {via}, which direction {target_id} captures",
                    d.id
                ));
            }
        }
    }
    errors
}

/// Every sink that a default-output playback stream must refuse to route to because playing
/// into it would reach one of `captured_sinks` directly or through speaker passthroughs.
pub fn feedback_avoid_sinks(config: &Config, captured_sinks: &[String]) -> Vec<String> {
    let mut avoid: Vec<String> = captured_sinks.to_vec();
    for device in &config.devices {
        if device.kind != DeviceKind::Speaker || device.passthrough.is_none() {
            continue;
        }
        let chain = sink_chain(config, &device.id);
        if chain.iter().any(|s| captured_sinks.contains(s)) && !avoid.contains(&device.id) {
            avoid.push(device.id.clone());
        }
    }
    avoid
}

/// Warning for a single direction whose resolved output is a managed microphone whose
/// passthrough source differs from the direction's input.
pub fn different_mic_warning(
    config: &Config,
    d: &Direction,
    default_output: Option<&str>,
) -> Option<String> {
    let output = d.output.as_deref().or(default_output)?;
    let played = config.played_sink(output);
    let mic = config.devices.iter().find(|dev| {
        dev.kind == DeviceKind::Mic && (dev.id == output || config.played_sink(&dev.id) == played)
    })?;
    let source = mic.passthrough.as_deref()?;
    (source != d.input).then(|| {
        format!(
            "on translation loss the virtual microphone `{}` carries `{source}` (not `{}`)",
            mic.id, d.input
        )
    })
}

/// Warnings for enabled directions whose resolved output is a managed microphone whose
/// passthrough source differs from the direction's input.
pub fn different_mic_warnings(
    config: &Config,
    profile: &Profile,
    default_output: Option<&str>,
) -> Vec<(String, String)> {
    profile
        .directions
        .iter()
        .filter(|d| d.enabled)
        .filter_map(|d| {
            different_mic_warning(config, d, default_output).map(|msg| (d.id.clone(), msg))
        })
        .collect()
}

/// Follows speaker passthrough hops starting from `sink` without looping infinitely.
fn sink_chain(config: &Config, sink: &str) -> Vec<String> {
    let mut chain = vec![sink.to_owned()];
    let mut current = sink;
    while let Some(dev) = config.device(current) {
        if dev.kind != DeviceKind::Speaker {
            break;
        }
        let Some(next) = dev.passthrough.as_deref() else {
            break;
        };
        if chain.iter().any(|s| s == next) {
            break;
        }
        chain.push(next.to_owned());
        current = next;
    }
    chain
}

/// Checks the whole config; returns every problem found. Providers of unknown kinds are
/// not errors (they are reported as unavailable), but their directions skip capability checks.
pub fn validate(config: &Config, kinds: &ProviderRegistry) -> Result<(), Vec<ValidationError>> {
    let mut v = Validator {
        config,
        kinds,
        errors: Vec::new(),
    };
    if config.language.as_deref().is_some_and(str::is_empty) {
        v.error("language", "language is empty");
    }
    v.providers();
    v.keys();
    v.devices();
    v.profiles();
    if v.errors.is_empty() {
        Ok(())
    } else {
        Err(v.errors)
    }
}

/// Refuses to delete a provider that still has keys, listing them.
pub fn check_provider_removal(config: &Config, id: &str) -> Result<(), ValidationError> {
    let keys: Vec<_> = config
        .keys
        .iter()
        .filter(|(_, k)| k.provider == id)
        .map(|(n, _)| format!("`{n}`"))
        .collect();
    if keys.is_empty() {
        Ok(())
    } else {
        Err(ValidationError {
            path: format!("providers.{id}"),
            message: format!("cannot delete a provider with keys: {}", keys.join(", ")),
        })
    }
}

/// `ws://` and `http://` are allowed only for these hosts.
fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(d)) => d == "localhost",
        Some(Host::Ipv4(ip)) => ip == Ipv4Addr::LOCALHOST,
        Some(Host::Ipv6(ip)) => ip == Ipv6Addr::LOCALHOST,
        None => false,
    }
}

struct Validator<'a> {
    config: &'a Config,
    kinds: &'a ProviderRegistry,
    errors: Vec<ValidationError>,
}

impl Validator<'_> {
    fn error(&mut self, path: impl Into<String>, message: impl Into<String>) {
        self.errors.push(ValidationError {
            path: path.into(),
            message: message.into(),
        });
    }

    fn name(&mut self, path: &str, name: &str) {
        if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
            self.error(
                path,
                "name must be 1-64 characters without control characters",
            );
        }
    }

    fn range(&mut self, path: &str, field: &str, value: f64, range: &RangeInclusive<f64>) {
        if !range.contains(&value) {
            let (lo, hi) = (range.start(), range.end());
            self.error(
                format!("{path}.{field}"),
                format!("`{field}` must be a number from {lo} to {hi}"),
            );
        }
    }

    fn providers(&mut self) {
        for (id, provider) in &self.config.providers {
            let path = format!("providers.{id}");
            self.name(&path, id);
            for (field, price) in [
                ("price_input_per_min", provider.price_input_per_min),
                ("price_output_per_min", provider.price_output_per_min),
            ] {
                if !(price.is_finite() && price >= 0.0) {
                    self.error(
                        format!("{path}.{field}"),
                        format!("`{field}` must be a number >= 0"),
                    );
                }
            }
            if let Some(endpoint) = &provider.session_endpoint {
                self.endpoint(&path, "session_endpoint", endpoint, "wss", "ws");
            }
            if let Some(endpoint) = &provider.rest_endpoint {
                self.endpoint(&path, "rest_endpoint", endpoint, "https", "http");
            }
            if let Some(kind) = self.kinds.get(&provider.kind) {
                for message in kind.validate_instance(provider) {
                    self.error(path.clone(), message);
                }
            }
        }
    }

    fn endpoint(&mut self, path: &str, field: &str, endpoint: &str, secure: &str, plain: &str) {
        let path = format!("{path}.{field}");
        match Url::parse(endpoint) {
            Ok(url) if url.scheme() == secure => {}
            Ok(url) if url.scheme() == plain && is_loopback(&url) => {}
            Ok(url) if url.scheme() == plain => self.error(
                path,
                format!(
                    "`{plain}://` is allowed only for localhost; API keys would be sent unencrypted"
                ),
            ),
            Ok(_) => self.error(path, format!("must be a `{secure}://` URL")),
            Err(e) => self.error(path, format!("invalid URL: {e}")),
        }
    }

    fn keys(&mut self) {
        for (name, key) in &self.config.keys {
            let path = format!("keys.{name}");
            self.name(&path, name);
            if !self.config.providers.contains_key(&key.provider) {
                self.error(path.clone(), format!("unknown provider `{}`", key.provider));
            }
            if let Some(env) = &key.env_var {
                let valid = env
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                    && env.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
                if !valid {
                    self.error(
                        format!("{path}.env_var"),
                        format!("`{env}` is not a valid environment variable name"),
                    );
                }
            }
        }
    }

    fn devices(&mut self) {
        let mut owners: HashMap<String, &str> = HashMap::new();
        for device in &self.config.devices {
            let path = format!("devices.{}", device.id);
            let id_ok = (1..=48).contains(&device.id.len())
                && device
                    .id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c));
            if !id_ok {
                self.error(
                    path.clone(),
                    "id must be 1-48 ASCII letters, digits, `_`, `-` or `.`",
                );
            } else if device.id.ends_with(".monitor") {
                self.error(path.clone(), "id must not end in `.monitor`");
            }
            let description = &device.description;
            let description_ok = (1..=64).contains(&description.chars().count())
                && !description
                    .chars()
                    .any(|c| c.is_control() || "\"'\\".contains(c));
            if !description_ok {
                self.error(
                    format!("{path}.description"),
                    "description must be 1-64 printable characters without `\"`, `'` or `\\`",
                );
            }
            for name in device.endpoint_names() {
                if let Some(other) = owners.insert(name.clone(), &device.id) {
                    self.error(
                        path.clone(),
                        format!("endpoint `{name}` is also created by device `{other}`"),
                    );
                }
            }
        }
        // Validate passthrough after collecting all managed endpoints so device order does
        // not matter.
        for device in &self.config.devices {
            let path = format!("devices.{}", device.id);
            if let Some(vol) = device.original_volume {
                self.range(&path, "original_volume", vol, &VOLUME);
            }
            let Some(target) = &device.passthrough else {
                continue;
            };
            if !device.id.is_empty() && device.id.chars().all(|c| c.is_ascii_digit()) {
                self.error(
                    path.clone(),
                    format!(
                        "id `{}` is all digits; a device with passthrough must not have an all-digit id",
                        device.id
                    ),
                );
            }
            let pt_path = format!("{path}.passthrough");
            if target.is_empty()
                || target
                    .chars()
                    .any(|c| c.is_control() || c.is_whitespace() || "\"'\\".contains(c))
            {
                self.error(
                    pt_path,
                    "passthrough must be non-empty without whitespace, control characters, quotes or backslashes",
                );
            } else if target.chars().all(|c| c.is_ascii_digit()) {
                self.error(
                    pt_path,
                    "passthrough must not be all digits (would be resolved as an object id)",
                );
            } else if target == "off" {
                self.error(pt_path, "`off` is reserved to disable passthrough");
            } else if matches!(
                target.as_str(),
                "@DEFAULT_SINK@" | "@DEFAULT_SOURCE@" | "@DEFAULT_MONITOR@"
            ) {
                self.error(pt_path, "passthrough must not be a default alias");
            } else if target.ends_with(".monitor") {
                self.error(pt_path, "passthrough must not be a monitor");
            } else if let Some(owner) = owners.get(target.as_str()) {
                self.error(
                    pt_path,
                    format!(
                        "passthrough target `{target}` is an endpoint of managed device `{owner}`"
                    ),
                );
            }
        }
    }

    fn profiles(&mut self) {
        let mut names = HashSet::new();
        for profile in &self.config.profiles {
            let path = format!("profiles.{}", profile.name);
            self.name(&path, &profile.name);
            if !names.insert(profile.name.as_str()) {
                self.error(path.clone(), "duplicate profile name");
            }
            let mut ids = HashSet::new();
            for direction in &profile.directions {
                let dir_path = format!("{path}.{}", direction.id);
                self.name(&dir_path, &direction.id);
                if !ids.insert(direction.id.as_str()) {
                    self.error(
                        dir_path.clone(),
                        format!("duplicate direction id `{}`", direction.id),
                    );
                }
                self.direction(&dir_path, direction);
            }
            self.routing(&path, profile);
        }
    }

    fn direction(&mut self, path: &str, d: &Direction) {
        if d.target_language.is_empty() {
            self.error(
                format!("{path}.target_language"),
                "target language is empty",
            );
        }
        if let Some(sink) = d.input.strip_suffix(".monitor") {
            self.error(
                format!("{path}.input"),
                format!("use the sink name `{sink}`, not its monitor"),
            );
        }
        self.range(path, "playback_speed", d.playback_speed, &SPEED);
        self.range(
            path,
            "silence_threshold_db",
            d.silence_threshold_db,
            &GATE_DB,
        );
        self.range(
            path,
            "close_after_silence_s",
            d.close_after_silence_s,
            &IDLE_CLOSE,
        );

        let Some(key) = self.config.keys.get(&d.key) else {
            self.error(format!("{path}.key"), format!("unknown key `{}`", d.key));
            return;
        };
        let Some(provider) = self.config.providers.get(&key.provider) else {
            return; // reported on the key
        };
        self.capabilities(path, d, &key.provider, provider);
    }

    fn capabilities(&mut self, path: &str, d: &Direction, id: &str, provider: &Provider) {
        let Some(kind) = self.kinds.get(&provider.kind) else {
            return;
        };
        let caps = kind.capabilities();
        let unsupported = [
            ("voice", d.voice.is_some() && !caps.voice_selection),
            ("echo_target_language", d.echo_target_language && !caps.echo),
            (
                "source_language",
                d.source_language.is_some() && !caps.source_selection,
            ),
            ("output", d.output.is_some() && !caps.speech_output),
            (
                "playback_speed",
                (d.playback_speed - 1.0).abs() > f64::EPSILON && !caps.speech_output,
            ),
        ];
        for (option, set) in unsupported {
            if set {
                self.error(
                    format!("{path}.{option}"),
                    format!("option `{option}` is not supported by provider `{id}`"),
                );
            }
        }
        if d.source_language.is_none() && caps.requires_source_language() {
            self.error(
                format!("{path}.source_language"),
                format!("provider `{id}` requires `source_language`"),
            );
        }
        if !d.target_language.is_empty() && !caps.target_languages.supports(&d.target_language) {
            self.error(
                format!("{path}.target_language"),
                format!(
                    "`{}` is not supported by provider `{id}`",
                    d.target_language
                ),
            );
        }
    }

    /// One source per enabled direction, and no enabled direction may hear translated output.
    fn routing(&mut self, path: &str, profile: &Profile) {
        let mut seen: HashMap<String, &str> = HashMap::new();
        for d in profile.directions.iter().filter(|d| d.enabled) {
            let sink = self.config.played_sink(&d.input);
            if seen.insert(sink, d.id.as_str()).is_some() {
                self.error(
                    format!("{path}.{}", d.id),
                    "a source can feed only one direction",
                );
            }
        }
        for message in check_profile_feedback(self.config, profile, None) {
            self.error(path.to_owned(), message);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Device, DeviceKind, Key, Tier};
    use crate::credential::Credential;
    use crate::provider::{
        Capabilities, Connected, Endpoints, Language, ProviderError, ProviderKind, SessionConfig,
        TargetLanguages, Voice,
    };
    use async_trait::async_trait;
    use std::sync::Arc;

    /// A kind with configurable capabilities and one instance rule (model must not be "bad").
    struct FakeKind(&'static str, Capabilities);

    #[async_trait]
    impl ProviderKind for FakeKind {
        fn id(&self) -> &'static str {
            self.0
        }
        fn capabilities(&self) -> Capabilities {
            self.1.clone()
        }
        fn validate_instance(&self, provider: &Provider) -> Vec<String> {
            if provider.model.as_deref() == Some("bad") {
                vec!["unknown model `bad`".into()]
            } else {
                vec![]
            }
        }
        fn endpoints(&self, _: &Provider) -> Endpoints {
            unreachable!()
        }
        fn model(&self, _: &Provider) -> String {
            unreachable!()
        }
        async fn connect(
            &self,
            _: &Provider,
            _: &SessionConfig,
            _: &Credential,
        ) -> Result<Connected, ProviderError> {
            unreachable!()
        }
        async fn verify(&self, _: &Provider, _: &Credential) -> Result<(), ProviderError> {
            unreachable!()
        }
        async fn voices(
            &self,
            _: &Provider,
            _: &str,
            _: &Credential,
        ) -> Result<Vec<Voice>, ProviderError> {
            unreachable!()
        }
    }

    fn full_caps() -> Capabilities {
        Capabilities {
            speech_output: true,
            voice_selection: true,
            voice_replication: true,
            echo: true,
            source_auto_detect: true,
            source_selection: false,
            target_languages: TargetLanguages::Fixed(
                ["en", "ru"]
                    .map(|c| Language {
                        code: c.into(),
                        name: c.into(),
                    })
                    .to_vec(),
            ),
        }
    }

    fn registry() -> ProviderRegistry {
        let mut registry = ProviderRegistry::default();
        registry.register(Arc::new(FakeKind("gemini-live", full_caps())));
        registry.register(Arc::new(FakeKind(
            "subtitles",
            Capabilities {
                speech_output: false,
                voice_selection: false,
                voice_replication: false,
                echo: false,
                source_auto_detect: false,
                source_selection: true,
                target_languages: TargetLanguages::Any,
            },
        )));
        registry
    }

    /// Default config plus a `subtitles` provider with key `subs`, devices `video_in`
    /// (sink) and `translated` (mic), and profile `video`.
    fn base() -> Config {
        let mut config = Config::default();
        config.providers.insert(
            "subs".into(),
            Provider {
                kind: "subtitles".into(),
                session_endpoint: None,
                rest_endpoint: None,
                model: None,
                price_input_per_min: 0.0,
                price_output_per_min: 0.0,
            },
        );
        config.keys.insert(
            "subs".into(),
            Key {
                provider: "subs".into(),
                tier: Tier::Paid,
                env_var: None,
            },
        );
        config.devices = vec![
            Device {
                id: "video_in".into(),
                kind: DeviceKind::Speaker,
                description: "Video-In".into(),
                persist: true,
                passthrough: None,
                original_volume: None,
            },
            Device {
                id: "translated".into(),
                kind: DeviceKind::Mic,
                description: "Translated Mic".into(),
                persist: false,
                passthrough: None,
                original_volume: None,
            },
        ];
        config.profiles = vec![Profile {
            name: "video".into(),
            directions: vec![Direction::new("tv", "video_in", "ru", "free")],
        }];
        config
    }

    fn errors(config: &Config) -> Vec<String> {
        validate(config, &registry())
            .err()
            .unwrap_or_default()
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    fn duplex(a: Direction, b: Direction) -> Config {
        let mut config = base();
        config.profiles[0].directions = vec![a, b];
        config
    }

    fn with_direction(edit: impl FnOnce(&mut Direction)) -> Config {
        let mut config = base();
        edit(&mut config.profiles[0].directions[0]);
        config
    }

    fn with_provider(edit: impl FnOnce(&mut Provider)) -> Config {
        let mut config = base();
        edit(config.providers.get_mut("gemini").unwrap());
        config
    }

    #[test]
    fn valid_configs_pass() {
        assert_eq!(errors(&Config::default()), [] as [String; 0]);
        assert_eq!(errors(&base()), [] as [String; 0]);
        let call = duplex(
            Direction {
                output: Some("translated".into()),
                ..Direction::new("call_out", "alsa_input.mic", "en", "paid")
            },
            Direction::new("call_in", "video_in", "ru", "free"),
        );
        assert_eq!(errors(&call), [] as [String; 0]);
        // Empty profile and three+ directions are allowed.
        let mut empty = base();
        empty.profiles[0].directions.clear();
        assert_eq!(errors(&empty), [] as [String; 0]);
        let mut three = call.clone();
        three.profiles[0]
            .directions
            .push(Direction::new("tv", "hdmi_in", "ru", "free"));
        assert_eq!(errors(&three), [] as [String; 0]);
        // Alternative directions on one input when one is disabled.
        let mut alt = base();
        let mut disabled = Direction::new("tv_en", "video_in", "en", "paid");
        disabled.enabled = false;
        alt.profiles[0].directions.push(disabled);
        assert_eq!(errors(&alt), [] as [String; 0]);
        // Loop through a virtual microphone is ignored when one side is disabled.
        let mut disabled_loop = duplex(
            Direction {
                output: Some("translated".into()),
                ..Direction::new("call_out", "alsa_input.mic", "en", "paid")
            },
            Direction {
                enabled: false,
                ..Direction::new("echo", "translated", "ru", "free")
            },
        );
        assert_eq!(errors(&disabled_loop), [] as [String; 0]);
        disabled_loop.profiles[0].directions[0].enabled = false;
        disabled_loop.profiles[0].directions[1].enabled = true;
        assert_eq!(errors(&disabled_loop), [] as [String; 0]);

        let local = with_provider(|p| {
            p.session_endpoint = Some("ws://127.0.0.1:9000/ws".into());
            p.rest_endpoint = Some("http://[::1]:9001".into());
        });
        assert_eq!(errors(&local), [] as [String; 0]);
        let subtitles = with_direction(|d| {
            d.key = "subs".into();
            d.target_language = "xx".into();
            d.source_language = Some("en".into());
        });
        assert_eq!(errors(&subtitles), [] as [String; 0]);
    }

    #[test]
    #[allow(clippy::too_many_lines)] // one table row per rule
    fn each_rule_reports_its_error() {
        let mut duplicate_profile = base();
        duplicate_profile
            .profiles
            .push(duplicate_profile.profiles[0].clone());
        let duplicate_dir_id = duplex(
            Direction::new("tv", "a", "en", "paid"),
            Direction::new("tv", "b", "ru", "free"),
        );
        let mut unknown_provider = base();
        unknown_provider.keys.insert(
            "p2".into(),
            Key {
                provider: "gemini-proxy".into(),
                tier: Tier::Paid,
                env_var: None,
            },
        );
        let mut bad_env = base();
        bad_env.keys["paid"].env_var = Some("MY KEY".into());
        let mut empty_name = base();
        empty_name.profiles[0].name = String::new();
        let mut empty_language = base();
        empty_language.language = Some(String::new());
        let mut bad_device_id = base();
        bad_device_id.devices[0].id = "video in".into();
        bad_device_id.profiles.clear();
        let mut monitor_device_id = base();
        monitor_device_id.devices[0].id = "line.monitor".into();
        monitor_device_id.profiles.clear();
        let mut bad_description = base();
        bad_description.devices[0].description = "Video \"In\"".into();
        let mut long_description = base();
        long_description.devices[0].description = "x".repeat(65);
        let mut taken_play_sink = base();
        taken_play_sink.devices[0].id = "translated_play".into();
        taken_play_sink.profiles.clear();

        let cases: Vec<(&str, Config, &str)> = vec![
            (
                "duplicate profile",
                duplicate_profile,
                "profiles.video: duplicate profile name",
            ),
            (
                "empty language",
                empty_language,
                "language: language is empty",
            ),
            (
                "empty name",
                empty_name,
                "profiles.: name must be 1-64 characters without control characters",
            ),
            (
                "duplicate direction id",
                duplicate_dir_id,
                "profiles.video.tv: duplicate direction id `tv`",
            ),
            (
                "empty direction id",
                with_direction(|d| d.id.clear()),
                "profiles.video.: name must be 1-64 characters without control characters",
            ),
            (
                "empty target",
                with_direction(|d| d.target_language.clear()),
                "profiles.video.tv.target_language: target language is empty",
            ),
            (
                "unknown key",
                with_direction(|d| d.key = "work".into()),
                "profiles.video.tv.key: unknown key `work`",
            ),
            (
                "unknown provider",
                unknown_provider,
                "keys.p2: unknown provider `gemini-proxy`",
            ),
            (
                "bad env name",
                bad_env,
                "keys.paid.env_var: `MY KEY` is not a valid environment variable name",
            ),
            (
                "speed NaN",
                with_direction(|d| d.playback_speed = f64::NAN),
                "profiles.video.tv.playback_speed: `playback_speed` must be a number from 0.5 to 3",
            ),
            (
                "speed range",
                with_direction(|d| d.playback_speed = 3.5),
                "profiles.video.tv.playback_speed: `playback_speed` must be a number from 0.5 to 3",
            ),
            (
                "gate range",
                with_direction(|d| d.silence_threshold_db = 1.0),
                "profiles.video.tv.silence_threshold_db: `silence_threshold_db` must be a number from -90 to 0",
            ),
            (
                "gate infinite",
                with_direction(|d| d.silence_threshold_db = f64::NEG_INFINITY),
                "profiles.video.tv.silence_threshold_db: `silence_threshold_db` must be a number from -90 to 0",
            ),
            (
                "idle low",
                with_direction(|d| d.close_after_silence_s = 9.0),
                "profiles.video.tv.close_after_silence_s: `close_after_silence_s` must be a number from 10 to 110",
            ),
            (
                "idle high",
                with_direction(|d| d.close_after_silence_s = 120.0),
                "profiles.video.tv.close_after_silence_s: `close_after_silence_s` must be a number from 10 to 110",
            ),
            (
                "negative price",
                with_provider(|p| p.price_output_per_min = -1.0),
                "providers.gemini.price_output_per_min: `price_output_per_min` must be a number >= 0",
            ),
            (
                "NaN price",
                with_provider(|p| p.price_input_per_min = f64::NAN),
                "providers.gemini.price_input_per_min: `price_input_per_min` must be a number >= 0",
            ),
            (
                "bad device id",
                bad_device_id,
                "devices.video in: id must be 1-48 ASCII letters, digits, `_`, `-` or `.`",
            ),
            (
                "device id ending in .monitor",
                monitor_device_id,
                "devices.line.monitor: id must not end in `.monitor`",
            ),
            (
                "quote in description",
                bad_description,
                "devices.video_in.description: description must be 1-64 printable characters without `\"`, `'` or `\\`",
            ),
            (
                "long description",
                long_description,
                "devices.video_in.description: description must be 1-64 printable characters without `\"`, `'` or `\\`",
            ),
            (
                "endpoint name taken",
                taken_play_sink,
                "devices.translated: endpoint `translated_play` is also created by device `translated_play`",
            ),
            (
                "same source twice",
                duplex(
                    Direction::new("tv_ru", "video_in", "ru", "free"),
                    Direction::new("tv_en", "video_in", "en", "paid"),
                ),
                "profiles.video.tv_en: a source can feed only one direction",
            ),
            (
                "loop through a virtual microphone",
                duplex(
                    Direction {
                        output: Some("translated".into()),
                        ..Direction::new("call_out", "alsa_input.mic", "en", "paid")
                    },
                    Direction::new("echo", "translated", "ru", "free"),
                ),
                "profiles.video: feedback loop: direction call_out plays into `translated_play`, which direction echo captures",
            ),
            (
                "sink monitor as source",
                with_direction(|d| d.input = "video_in.monitor".into()),
                "profiles.video.tv.input: use the sink name `video_in`, not its monitor",
            ),
            (
                "own output captured",
                with_direction(|d| d.output = Some("video_in".into())),
                "profiles.video: feedback loop: direction tv plays into `video_in`, which direction tv captures",
            ),
            (
                "plain remote session endpoint",
                with_provider(|p| p.session_endpoint = Some("ws://192.168.1.10:8080/ws".into())),
                "providers.gemini.session_endpoint: `ws://` is allowed only for localhost; API keys would be sent unencrypted",
            ),
            (
                "plain remote REST endpoint",
                with_provider(|p| p.rest_endpoint = Some("http://example.com".into())),
                "providers.gemini.rest_endpoint: `http://` is allowed only for localhost; API keys would be sent unencrypted",
            ),
            (
                "wrong scheme",
                with_provider(|p| p.session_endpoint = Some("https://example.com/ws".into())),
                "providers.gemini.session_endpoint: must be a `wss://` URL",
            ),
            (
                "kind rule",
                with_provider(|p| p.model = Some("bad".into())),
                "providers.gemini: unknown model `bad`",
            ),
            (
                "voice unsupported",
                with_direction(|d| {
                    d.key = "subs".into();
                    d.source_language = Some("en".into());
                    d.voice = Some("Kore".into());
                }),
                "profiles.video.tv.voice: option `voice` is not supported by provider `subs`",
            ),
            (
                "echo unsupported",
                with_direction(|d| {
                    d.key = "subs".into();
                    d.source_language = Some("en".into());
                    d.echo_target_language = true;
                }),
                "profiles.video.tv.echo_target_language: option `echo_target_language` is not supported by provider `subs`",
            ),
            (
                "output on transcript-only",
                with_direction(|d| {
                    d.key = "subs".into();
                    d.source_language = Some("en".into());
                    d.output = Some("translated".into());
                }),
                "profiles.video.tv.output: option `output` is not supported by provider `subs`",
            ),
            (
                "speed on transcript-only",
                with_direction(|d| {
                    d.key = "subs".into();
                    d.source_language = Some("en".into());
                    d.playback_speed = 1.5;
                }),
                "profiles.video.tv.playback_speed: option `playback_speed` is not supported by provider `subs`",
            ),
            (
                "source language unsupported",
                with_direction(|d| d.source_language = Some("de".into())),
                "profiles.video.tv.source_language: option `source_language` is not supported by provider `gemini`",
            ),
            (
                "source language required",
                with_direction(|d| d.key = "subs".into()),
                "profiles.video.tv.source_language: provider `subs` requires `source_language`",
            ),
            (
                "target outside list",
                with_direction(|d| d.target_language = "xx".into()),
                "profiles.video.tv.target_language: `xx` is not supported by provider `gemini`",
            ),
        ];
        for (rule, config, expected) in cases {
            assert_eq!(errors(&config), [expected], "{rule}");
        }
    }

    #[test]
    fn invalid_config_reports_all_errors() {
        let mut config = with_provider(|p| p.session_endpoint = Some("ws://example.com".into()));
        config.profiles[0].directions[0].playback_speed = f64::NAN;
        assert_eq!(errors(&config).len(), 2);
    }

    #[test]
    fn unknown_kind_is_not_a_validation_error() {
        let mut config = base();
        config.providers["subs"].kind = "foo-live".into();
        config.profiles[0].directions[0].key = "subs".into();
        config.profiles[0].directions[0].voice = Some("Kore".into());
        assert_eq!(errors(&config), [] as [String; 0]);
    }

    #[test]
    fn provider_with_keys_cannot_be_removed() {
        let config = base();
        assert_eq!(
            check_provider_removal(&config, "gemini")
                .unwrap_err()
                .to_string(),
            "providers.gemini: cannot delete a provider with keys: `paid`, `free`"
        );
        let mut keyless = base();
        keyless.keys.shift_remove("subs");
        assert_eq!(check_provider_removal(&keyless, "subs"), Ok(()));
    }

    #[test]
    fn nan_in_toml_is_rejected() {
        let config: Config = toml::from_str(
            "[[profiles]]\nname = \"v\"\n[[profiles.directions]]\nid = \"tv\"\ninput = \"s\"\ntarget_language = \"ru\"\nkey = \"k\"\nplayback_speed = nan\n",
        )
        .unwrap();
        assert!(
            errors(&config)
                .iter()
                .any(|e| e.starts_with("profiles.v.tv.playback_speed"))
        );
    }

    #[test]
    fn passthrough_validation_rejects_all_invalid_values() {
        let with_pt = |target: &str| {
            let mut c = base();
            c.devices[0].passthrough = Some(target.into());
            c
        };
        for (what, target, substr) in [
            ("empty", "", "non-empty"),
            ("double quote", "foo\"bar", "quotes"),
            ("single quote", "foo'bar", "quotes"),
            ("backslash", "foo\\bar", "backslashes"),
            ("all digits", "57", "all digits"),
            ("off", "off", "`off`"),
            ("default sink", "@DEFAULT_SINK@", "default alias"),
            ("default source", "@DEFAULT_SOURCE@", "default alias"),
            ("monitor", "H.monitor", "monitor"),
            ("own speaker", "video_in", "managed device `video_in`"),
            ("other mic", "translated", "managed device `translated`"),
            (
                "other mic play sink",
                "translated_play",
                "managed device `translated`",
            ),
        ] {
            let errs = errors(&with_pt(target));
            assert_eq!(errs.len(), 1, "{what}: {errs:?}");
            assert!(
                errs[0].starts_with("devices.video_in.passthrough:") && errs[0].contains(substr),
                "{what}: {:?}",
                errs[0]
            );
        }

        // All-digit device id with passthrough is rejected naming the id.
        let mut numeric_id = base();
        numeric_id.devices[0].id = "52".into();
        numeric_id.devices[0].passthrough = Some("alsa_output.usb".into());
        numeric_id.profiles.clear();
        let errs = errors(&numeric_id);
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(
            errs[0].contains("52") && errs[0].contains("all-digit"),
            "{errs:?}"
        );

        // Out-of-range and NaN original_volume are rejected.
        for bad in [-0.01, 1.01, f64::NAN, f64::INFINITY] {
            let mut c = base();
            c.devices[0].original_volume = Some(bad);
            let errs = errors(&c);
            assert_eq!(errs.len(), 1, "{bad}: {errs:?}");
            assert!(
                errs[0].starts_with("devices.video_in.original_volume:"),
                "{bad}: {errs:?}"
            );
        }
    }

    #[test]
    fn passthrough_rejects_mutual_reference_in_both_creation_orders() {
        let make = |speaker_first: bool| {
            let mut c = base();
            let speaker = Device {
                id: "lt_listen".into(),
                kind: DeviceKind::Speaker,
                description: "Listen".into(),
                persist: false,
                passthrough: Some("lt_speak_play".into()),
                original_volume: None,
            };
            let mic = Device {
                id: "lt_speak".into(),
                kind: DeviceKind::Mic,
                description: "Speak".into(),
                persist: false,
                passthrough: Some("lt_listen".into()),
                original_volume: None,
            };
            c.devices = if speaker_first {
                vec![speaker, mic]
            } else {
                vec![mic, speaker]
            };
            c.profiles.clear();
            c
        };
        for speaker_first in [true, false] {
            let errs = errors(&make(speaker_first));
            assert_eq!(errs.len(), 2, "speaker_first={speaker_first}: {errs:?}");
            assert!(
                errs.iter()
                    .any(|e| e.starts_with("devices.lt_listen.passthrough:"))
            );
            assert!(
                errs.iter()
                    .any(|e| e.starts_with("devices.lt_speak.passthrough:"))
            );
        }
    }

    #[test]
    fn feedback_check_follows_speaker_passthroughs_and_resolved_default() {
        let mut c = base();
        c.devices[0].passthrough = Some("H".into());

        // Loop via a second direction: call_out plays into `video_in` -> `H`, call_in captures `H`.
        c.profiles[0].directions = vec![
            Direction {
                output: Some("video_in".into()),
                ..Direction::new("call_out", "alsa_input.mic", "en", "paid")
            },
            Direction::new("call_in", "H", "ru", "free"),
        ];
        let errs = errors(&c);
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(
            errs[0].contains("`video_in` to `H`") && errs[0].contains("direction call_in captures"),
            "{errs:?}"
        );

        // Disabled direction is ignored by passthrough feedback check.
        c.profiles[0].directions[1].enabled = false;
        assert!(errors(&c).is_empty(), "disabled direction ignored");

        // Loop via the resolved default output: direction captures `H`, default output is `video_in`.
        c.profiles[0].directions = vec![Direction::new("tv", "H", "ru", "free")];
        assert!(errors(&c).is_empty(), "explicit outputs have no loop");
        let runtime_errs = check_profile_feedback(&c, &c.profiles[0], Some("video_in"));
        assert_eq!(runtime_errs.len(), 1, "{runtime_errs:?}");
        assert!(
            runtime_errs[0].contains("`video_in` to `H`"),
            "{runtime_errs:?}"
        );

        // `feedback_avoid_sinks` includes `video_in` when `H` is captured.
        let avoid = feedback_avoid_sinks(&c, &["H".into()]);
        assert!(avoid.contains(&"H".to_owned()) && avoid.contains(&"video_in".to_owned()));
    }

    #[test]
    fn different_mic_warning_shown_only_when_input_and_passthrough_differ() {
        let mut c = base();
        c.devices[1].passthrough = Some("alsa_input.builtin".into());

        // Different input -> warning.
        c.profiles[0].directions = vec![Direction {
            output: Some("translated".into()),
            ..Direction::new("call_out", "alsa_input.headset", "en", "paid")
        }];
        let warnings = different_mic_warnings(&c, &c.profiles[0], None);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert_eq!(warnings[0].0, "call_out");
        assert!(warnings[0].1.contains("alsa_input.builtin"), "{warnings:?}");

        // Matching input -> no warning.
        c.profiles[0].directions[0].input = "alsa_input.builtin".into();
        assert_eq!(
            different_mic_warnings(&c, &c.profiles[0], None),
            [] as [(String, String); 0]
        );
    }
}
