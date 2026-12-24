//! Composition root: concrete backends and provider kinds behind one [`EngineHandle`].

use std::path::PathBuf;
use std::sync::Arc;

use lt_core::provider::ProviderRegistry;
use lt_dsp::PacedOutputFactory;
use lt_engine::{Deps, EngineHandle, Paths};
use lt_gemini::{Connector, GeminiLiveKind};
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
    /// From the XDG variables, with the usual defaults under `$HOME`.
    pub fn from_env() -> Result<Self, String> {
        let var = |name| {
            std::env::var_os(name)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        let home = || var("HOME").ok_or_else(|| "HOME is not set".to_owned());
        Ok(Self {
            config_home: match var("XDG_CONFIG_HOME") {
                Some(dir) => dir,
                None => home()?.join(".config"),
            },
            state_home: match var("XDG_STATE_HOME") {
                Some(dir) => dir,
                None => home()?.join(".local/state"),
            },
            runtime_dir: var("XDG_RUNTIME_DIR"),
        })
    }
}

/// The language of the system locale, for example `de`.
pub fn locale_language() -> Option<String> {
    for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        let Ok(raw) = std::env::var(var) else {
            continue;
        };
        let code = raw
            .split(['.', '@', '_', '-'])
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if !code.is_empty() && code != "c" && code != "posix" {
            return Some(code);
        }
    }
    None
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
