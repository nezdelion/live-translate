//! Audio, virtual device and host backends. Linux uses PipeWire and pipewire-pulse, macOS
//! Core Audio; other platforms get a build-only stub where every audio and device operation
//! is unsupported.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use lt_core::ports::{AudioBackend, DeviceBackend, HostServices, PassthroughControl};

#[cfg_attr(
    not(any(target_os = "linux", target_os = "macos")),
    allow(dead_code, reason = "waits for an adapter")
)]
mod capture;
#[cfg(any(test, target_os = "macos"))]
mod convert;
mod host;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(test, target_os = "macos"))]
mod macos;
#[cfg(any(test, not(target_os = "linux")))]
#[cfg_attr(target_os = "macos", allow(dead_code, reason = "partly replaced"))]
mod stub;

/// Run lease, state lock and durable writes. `runtime_dir` is the per-user runtime directory
/// (`XDG_RUNTIME_DIR` on Linux); without it runs and mutations fail closed.
pub fn host(runtime_dir: Option<PathBuf>) -> Arc<dyn HostServices> {
    Arc::new(host::FileHost::new(runtime_dir))
}

/// The language set in the system where the environment does not have to name one.
pub fn system_language() -> Option<String> {
    #[cfg(target_os = "macos")]
    return macos::system::preferred_language();
    #[cfg(not(target_os = "macos"))]
    None
}

/// Capture and playback streams; connects to the audio server on first use.
pub fn audio() -> Arc<dyn AudioBackend> {
    #[cfg(target_os = "linux")]
    return Arc::new(linux::audio::PipeWireAudio::new());
    #[cfg(target_os = "macos")]
    return Arc::new(macos::audio::CoreAudio::new());
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    Arc::new(stub::StubAudio)
}

/// Virtual devices; `config_dir` is the user's config base (`XDG_CONFIG_HOME` on Linux),
/// where the audio server's persistence file lives.
pub fn devices(config_dir: &Path) -> Arc<dyn DeviceBackend> {
    #[cfg(target_os = "linux")]
    return Arc::new(linux::devices::PactlDevices::new(
        linux::devices::persistence_path(config_dir),
    ));
    #[cfg(not(target_os = "linux"))]
    {
        let _ = config_dir;
        #[cfg(target_os = "macos")]
        return Arc::new(macos::devices::CoreAudioDevices);
        #[cfg(not(target_os = "macos"))]
        Arc::new(stub::StubDevices)
    }
}

/// Passthrough loopback and volume control on the audio server.
pub fn passthrough(config_dir: &Path) -> Arc<dyn PassthroughControl> {
    #[cfg(target_os = "linux")]
    return Arc::new(linux::devices::PactlDevices::new(
        linux::devices::persistence_path(config_dir),
    ));
    #[cfg(not(target_os = "linux"))]
    {
        let _ = config_dir;
        Arc::new(stub::StubDevices)
    }
}
