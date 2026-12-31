//! Audio, virtual device and host backends. Linux uses PipeWire and pipewire-pulse, macOS
//! Core Audio, Windows WASAPI; other platforms get a build-only stub where every audio and
//! device operation is unsupported.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use lt_core::ports::{AudioBackend, DeviceBackend, HostServices, PassthroughControl};

#[cfg_attr(
    not(any(target_os = "linux", target_os = "macos", windows)),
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
#[cfg(any(test, windows))]
mod windows;

/// Run lease, state lock and durable writes. `runtime_dir` is the per-user runtime directory
/// (`XDG_RUNTIME_DIR` on Linux); without it runs and mutations fail closed.
pub fn host(runtime_dir: Option<PathBuf>) -> Arc<dyn HostServices> {
    Arc::new(host::FileHost::new(runtime_dir))
}

/// The language set in the system, for example `de-DE`; on Linux only the environment names one.
pub fn system_language() -> Option<String> {
    #[cfg(target_os = "macos")]
    return macos::system::preferred_language();
    #[cfg(windows)]
    return windows::language::preferred();
    #[cfg(not(any(target_os = "macos", windows)))]
    None
}

/// Capture and playback streams; connects to the audio server on first use.
pub fn audio() -> Arc<dyn AudioBackend> {
    #[cfg(target_os = "linux")]
    return Arc::new(linux::audio::PipeWireAudio::new());
    #[cfg(target_os = "macos")]
    return Arc::new(macos::audio::CoreAudio::new());
    #[cfg(windows)]
    return Arc::new(windows::audio::WasapiAudio::new());
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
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
        #[cfg(windows)]
        return Arc::new(windows::devices::WasapiDevices);
        #[cfg(not(any(target_os = "macos", windows)))]
        Arc::new(stub::StubDevices)
    }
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
