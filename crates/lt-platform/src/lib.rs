//! Audio, virtual device and host backends. Linux uses PipeWire and pipewire-pulse; other
//! platforms get a build-only stub where every operation is unsupported.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use lt_core::ports::{AudioBackend, DeviceBackend, HostServices, PassthroughControl};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(test, not(target_os = "linux")))]
mod stub;

/// Run lease, state lock and durable writes. `runtime_dir` is the per-user runtime directory
/// (`XDG_RUNTIME_DIR` on Linux); without it runs and mutations fail closed.
pub fn host(runtime_dir: Option<PathBuf>) -> Arc<dyn HostServices> {
    #[cfg(target_os = "linux")]
    return Arc::new(linux::host::LinuxHost::new(runtime_dir));
    #[cfg(not(target_os = "linux"))]
    {
        let _ = runtime_dir;
        Arc::new(stub::StubHost)
    }
}

/// Capture and playback streams; connects to the audio server on first use.
pub fn audio() -> Arc<dyn AudioBackend> {
    #[cfg(target_os = "linux")]
    return Arc::new(linux::audio::PipeWireAudio::new());
    #[cfg(not(target_os = "linux"))]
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
