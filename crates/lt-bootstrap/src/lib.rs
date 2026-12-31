//! Composition root: concrete backends and provider kinds behind one [`EngineHandle`].

use std::ffi::OsString;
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

/// Where config and state are under `$HOME` without the XDG variables.
#[cfg(not(windows))]
const CONFIG_HOME: &str = if cfg!(target_os = "macos") {
    "Library/Application Support"
} else {
    ".config"
};
#[cfg(not(windows))]
const STATE_HOME: &str = if cfg!(target_os = "macos") {
    "Library/Application Support"
} else {
    ".local/state"
};

/// Base directories the app works in.
#[derive(Debug, Clone, PartialEq)]
pub struct Locations {
    /// `$XDG_CONFIG_HOME`: holds `live-translate/config.toml` and the PipeWire persistence file.
    pub config_home: PathBuf,
    /// `$XDG_STATE_HOME`: holds `live-translate/keys.toml`.
    pub state_home: PathBuf,
    /// `$XDG_RUNTIME_DIR`, else on macOS the same as the config and on Windows as the state:
    /// run lease and state lock; without it nothing may change.
    pub runtime_dir: Option<PathBuf>,
}

impl Locations {
    /// From the XDG variables, with the usual defaults of the system: under `$HOME`, on Windows
    /// in `%APPDATA%` and `%LOCALAPPDATA%`.
    pub fn from_env() -> Result<Self, String> {
        Self::from_vars(|name| std::env::var_os(name))
    }

    fn from_vars(var: impl Fn(&str) -> Option<OsString>) -> Result<Self, String> {
        let var = |name| var(name).filter(|v| !v.is_empty()).map(PathBuf::from);
        let base = |name| var(name).ok_or_else(|| format!("{name} is not set"));
        #[cfg(not(windows))]
        let (config, state) = (
            || base("HOME").map(|home| home.join(CONFIG_HOME)),
            || base("HOME").map(|home| home.join(STATE_HOME)),
        );
        #[cfg(windows)]
        let (config, state) = (|| base("APPDATA"), || base("LOCALAPPDATA"));
        let runtime_dir = match var("XDG_RUNTIME_DIR") {
            None if cfg!(target_os = "macos") => Some(config()?),
            None if cfg!(windows) => state().ok(),
            dir => dir,
        };
        Ok(Self {
            config_home: var("XDG_CONFIG_HOME").map_or_else(config, Ok)?,
            state_home: var("XDG_STATE_HOME").map_or_else(state, Ok)?,
            runtime_dir,
        })
    }
}

/// The language of the locale in the environment, else of the system, for example `de`.
pub fn locale_language() -> Option<String> {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .filter_map(|var| std::env::var(var).ok())
        .find_map(|raw| language_code(&raw))
        .or_else(|| language_code(&lt_platform::system_language()?))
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
            let (_, value) = vars.iter().find(|(var, _)| *var == name)?;
            Some(value.into())
        })
    }

    #[test]
    fn xdg_variables_win_on_every_system() {
        let xdg = [
            ("XDG_CONFIG_HOME", "/x/config"),
            ("XDG_STATE_HOME", "/x/state"),
            ("XDG_RUNTIME_DIR", "/x/run"),
        ];
        assert_eq!(
            locations(&xdg),
            Ok(Locations {
                config_home: "/x/config".into(),
                state_home: "/x/state".into(),
                runtime_dir: Some("/x/run".into()),
            })
        );
    }

    #[cfg(windows)]
    #[test]
    fn defaults_are_the_application_data() {
        let vars = [("APPDATA", "roaming"), ("LOCALAPPDATA", "local")];
        assert_eq!(
            locations(&vars),
            Ok(Locations {
                config_home: "roaming".into(),
                state_home: "local".into(),
                runtime_dir: Some("local".into()),
            })
        );
        assert!(locations(&[]).is_err());
        // The folders for config and state are enough without those of the system.
        let xdg = [("XDG_CONFIG_HOME", "config"), ("XDG_STATE_HOME", "state")];
        assert_eq!(locations(&xdg).unwrap().runtime_dir, None);
    }

    #[cfg(not(windows))]
    #[test]
    fn defaults_are_under_home() {
        let found = locations(&[("HOME", "/home/me"), ("XDG_CONFIG_HOME", "")]).unwrap();
        let (config, state, runtime) = if cfg!(target_os = "macos") {
            let support = "/home/me/Library/Application Support";
            (support, support, Some(support))
        } else {
            ("/home/me/.config", "/home/me/.local/state", None)
        };
        assert_eq!(found.config_home, PathBuf::from(config));
        assert_eq!(found.state_home, PathBuf::from(state));
        assert_eq!(found.runtime_dir, runtime.map(PathBuf::from));
        assert_eq!(locations(&[]), Err("HOME is not set".into()));
    }

    #[test]
    fn language_of_a_locale() {
        for (locale, code) in [
            ("de_DE.UTF-8", Some("de")),
            ("pt-BR", Some("pt")),
            ("sr@latin", Some("sr")),
            ("zh-Hans-CN", Some("zh")),
            ("C.UTF-8", None),
            ("POSIX", None),
            ("", None),
        ] {
            assert_eq!(language_code(locale).as_deref(), code, "{locale}");
        }
    }

    #[cfg(any(target_os = "macos", windows))]
    #[test]
    fn the_system_names_a_language() {
        let tag = lt_platform::system_language().unwrap();
        assert!(language_code(&tag).is_some_and(|c| c.len() >= 2), "{tag}");
    }
}
