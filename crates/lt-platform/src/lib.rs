//! Audio, virtual device and host backends. Linux uses PipeWire and pipewire-pulse, Windows
//! WASAPI; other platforms get a build-only stub where every audio and device operation is
//! unsupported.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use lt_core::ports::{AudioBackend, DeviceBackend, HostServices, PassthroughControl};

#[cfg_attr(
    not(any(target_os = "linux", windows)),
    allow(dead_code, reason = "waits for an adapter")
)]
mod capture;
mod host;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(test, not(target_os = "linux")))]
mod stub;
#[cfg(any(test, windows))]
mod windows;

/// Run lease, state lock and durable writes. `runtime_dir` is the per-user runtime directory
/// (`XDG_RUNTIME_DIR` on Linux); without it runs and mutations fail closed.
pub fn host(runtime_dir: Option<PathBuf>) -> Arc<dyn HostServices> {
    Arc::new(host::FileHost::new(runtime_dir))
}

/// Capture and playback streams; connects to the audio server on first use.
pub fn audio() -> Arc<dyn AudioBackend> {
    #[cfg(target_os = "linux")]
    return Arc::new(linux::audio::PipeWireAudio::new());
    #[cfg(windows)]
    return Arc::new(windows::audio::WasapiAudio::new());
    #[cfg(not(any(target_os = "linux", windows)))]
    Arc::new(stub::StubAudio)
}

/// Virtual devices; `config_dir` is the user's config base (`XDG_CONFIG_HOME` on Linux),
/// where the audio server's persistence file lives.
pub fn devices(config_dir: &Path) -> Arc<dyn DeviceBackend> {
    #[cfg(target_os = "linux")]
    return Arc::new(linux::devices::PactlDevices::new(
        linux::devices::persistence_path(config_dir),
    ));
    #[cfg(windows)]
    {
        let _ = config_dir;
        Arc::new(windows::devices::WasapiDevices)
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = config_dir;
        Arc::new(stub::StubDevices)
    }
}

/// Language of the system's interface, for example `de-DE`; on Linux only the environment
/// names one.
pub fn ui_language() -> Option<String> {
    #[cfg(windows)]
    return windows::language::preferred();
    #[cfg(not(windows))]
    None
}

/// Lets another process bring its window to the front in place of this one, which the user has
/// just started. Only Windows asks for it.
pub fn allow_foreground() {
    #[cfg(windows)]
    windows::foreground::allow();
}

/// Tells the user why the program ends: on stderr, and in a message box where a program without
/// a console has none.
pub fn report_error(message: &str) {
    eprintln!("error: {message}");
    #[cfg(windows)]
    windows::message::show_unread(message);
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
