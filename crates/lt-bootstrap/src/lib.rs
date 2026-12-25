//! Composition root: concrete backends and provider kinds behind one [`EngineHandle`].

use std::path::PathBuf;
use std::sync::Arc;

use lt_core::provider::ProviderRegistry;
use lt_dsp::PacedOutputFactory;
use lt_engine::{Deps, EngineHandle, Paths};
use lt_gemini::{Connector, GeminiLiveKind};
pub use lt_platform::{allow_foreground, report_error};
use lt_secrets::KeyringSecretStore;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::filter::LevelFilter;

const APP: &str = "live-translate";

/// Forwards `log` records into `tracing`, except those of `tungstenite` and
/// `tokio_tungstenite`: their handshake and frame logs can contain credentials,
/// and dropping them here holds whatever filter or span the subscriber uses.
pub fn init_log_bridge() -> Result<(), log::SetLoggerError> {
    tracing_log::LogTracer::builder()
        .ignore_crate("tungstenite")
        .ignore_crate("tokio_tungstenite")
        .init()
}

/// Builds the tracing filter used by binaries.
///
/// Defaults to `warn`, applies any user directives (for example from `RUST_LOG`),
/// and unconditionally pins `tungstenite` and `tokio_tungstenite` to `error` so
/// WebSocket handshake and frame logs can never record credentials.
pub fn log_filter(user: Option<&str>) -> EnvFilter {
    let filtered = user.map_or_default(|raw| {
        raw.split(',')
            .filter(|part| {
                let target = part.trim().split(['=', '[']).next().unwrap_or("").trim();
                target != "tungstenite"
                    && !target.starts_with("tungstenite::")
                    && target != "tokio_tungstenite"
                    && !target.starts_with("tokio_tungstenite::")
            })
            .collect::<Vec<_>>()
            .join(",")
    });
    EnvFilter::builder()
        .with_default_directive(LevelFilter::WARN.into())
        .parse_lossy(filtered)
        .add_directive("tungstenite=error".parse().expect("valid log directive"))
        .add_directive(
            "tokio_tungstenite=error"
                .parse()
                .expect("valid log directive"),
        )
}

/// Base directories the app works in.
#[derive(Debug, Clone)]
pub struct Locations {
    /// `$XDG_CONFIG_HOME`: holds `live-translate/config.toml` and the PipeWire persistence file.
    pub config_home: PathBuf,
    /// `$XDG_STATE_HOME`: holds `live-translate/keys.toml`.
    pub state_home: PathBuf,
    /// `$XDG_RUNTIME_DIR`: run lease and state lock; without it nothing may change.
    pub runtime_dir: Option<PathBuf>,
}

impl Locations {
    /// From the XDG variables, with the usual defaults under `$HOME`, on Windows in
    /// `%APPDATA%` and `%LOCALAPPDATA%`.
    pub fn from_env() -> Result<Self, String> {
        Self::from_vars(|name| {
            std::env::var_os(name)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        })
    }

    fn from_vars(var: impl Fn(&str) -> Option<PathBuf>) -> Result<Self, String> {
        let base = |name| var(name).ok_or_else(|| format!("{name} is not set"));
        #[cfg(not(windows))]
        let (config, state, runtime) = (
            || base("HOME").map(|home| home.join(".config")),
            || base("HOME").map(|home| home.join(".local/state")),
            || None,
        );
        #[cfg(windows)]
        let (config, state, runtime) = (
            || base("APPDATA"),
            || base("LOCALAPPDATA"),
            || var("LOCALAPPDATA"),
        );
        Ok(Self {
            config_home: var("XDG_CONFIG_HOME").map_or_else(config, Ok)?,
            state_home: var("XDG_STATE_HOME").map_or_else(state, Ok)?,
            runtime_dir: var("XDG_RUNTIME_DIR").or_else(runtime),
        })
    }
}

/// The language of the system locale, else of the system's interface, for example `de`.
pub fn locale_language() -> Option<String> {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .find_map(|var| language_code(&std::env::var(var).ok()?))
        .or_else(|| language_code(&lt_platform::ui_language()?))
}

/// `de` from `de_DE.UTF-8` or `de-DE`; `None` for the locale without a language.
fn language_code(locale: &str) -> Option<String> {
    let code = locale
        .split(['.', '@', '_', '-'])
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    (!code.is_empty() && code != "c" && code != "posix").then_some(code)
}

/// Builds the engine on the platform backends. Needs a tokio runtime; opens no device,
/// file or connection until a command needs it.
pub fn engine(locations: &Locations) -> Result<EngineHandle, String> {
    // The design picks ring (no C toolchain for aws-lc); rustls deprecates it only for lacking
    // post-quantum key exchange. Installing fails only if one is installed already.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let audio = lt_platform::audio();
    let mut kinds = ProviderRegistry::default();
    kinds.register(Arc::new(GeminiLiveKind::new(Connector::new()?)));
    Ok(lt_engine::start(Deps {
        outputs: Arc::new(PacedOutputFactory::new(audio.clone())),
        audio,
        devices: lt_platform::devices(&locations.config_home),
        passthrough: lt_platform::passthrough(&locations.config_home),
        host: lt_platform::host(locations.runtime_dir.clone()),
        secrets: Arc::new(KeyringSecretStore::system()),
        kinds,
        paths: Paths {
            config: locations.config_home.join(APP).join("config.toml"),
            keys: locations.state_home.join(APP).join("keys.toml"),
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn locations(vars: &[(&str, &str)]) -> Result<Locations, String> {
        Locations::from_vars(|name| {
            let (_, value) = vars.iter().find(|(n, _)| *n == name)?;
            Some(PathBuf::from(value))
        })
    }

    #[cfg(windows)]
    const SYSTEM: [(&str, &str); 2] = [("APPDATA", "roaming"), ("LOCALAPPDATA", "local")];
    #[cfg(not(windows))]
    const SYSTEM: [(&str, &str); 1] = [("HOME", "home")];

    #[test]
    fn xdg_folders_win_over_those_of_the_system() {
        let xdg = [
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_STATE_HOME", "state"),
            ("XDG_RUNTIME_DIR", "run"),
        ];
        // They are enough on their own as well.
        for vars in [&xdg[..], &[&xdg[..], &SYSTEM[..]].concat()] {
            let found = locations(vars).unwrap();
            assert_eq!(found.config_home, PathBuf::from("config"));
            assert_eq!(found.state_home, PathBuf::from("state"));
            assert_eq!(found.runtime_dir, Some(PathBuf::from("run")));
        }
    }

    #[test]
    fn folders_of_the_system_without_xdg() {
        let found = locations(&SYSTEM).unwrap();
        #[cfg(windows)]
        {
            assert_eq!(found.config_home, PathBuf::from("roaming"));
            assert_eq!(found.state_home, PathBuf::from("local"));
            assert_eq!(found.runtime_dir, Some(PathBuf::from("local")));
            assert_eq!(locations(&[]).unwrap_err(), "APPDATA is not set");
        }
        #[cfg(not(windows))]
        {
            assert_eq!(found.config_home, PathBuf::from("home/.config"));
            assert_eq!(found.state_home, PathBuf::from("home/.local/state"));
            assert_eq!(found.runtime_dir, None);
            assert_eq!(locations(&[]).unwrap_err(), "HOME is not set");
        }
    }

    #[test]
    fn a_locale_gives_its_language() {
        for (locale, code) in [
            ("de_DE.UTF-8", Some("de")),
            ("pt-BR", Some("pt")),
            ("C.UTF-8", None),
            ("POSIX", None),
            ("", None),
        ] {
            assert_eq!(language_code(locale).as_deref(), code, "{locale}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn the_windows_interface_has_a_language() {
        let tag = lt_platform::ui_language().unwrap();
        assert!(language_code(&tag).is_some_and(|c| c.len() >= 2), "{tag}");
    }
}
