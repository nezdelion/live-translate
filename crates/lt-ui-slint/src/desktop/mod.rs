//! What belongs to the desktop of each system. [`LoginItem`] is the entry behind "Launch at
//! login"; a test puts it into a place of its own.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(target_os = "macos", test))]
mod macos;
#[cfg(target_os = "macos")]
mod reopen;
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod stub;
#[cfg(windows)]
mod windows;

use std::io;
use std::path::PathBuf;

#[cfg(target_os = "linux")]
pub use linux::{LoginItem, install_from_env};
#[cfg(target_os = "macos")]
pub use macos::{BUNDLE_ID, LoginItem};
#[cfg(target_os = "macos")]
pub use reopen::on_reopen;
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
pub use stub::LoginItem;
#[cfg(windows)]
pub use windows::{LoginItem, register_app_id};

pub const APP_ID: &str = "live-translate";

/// `$var`, default `$HOME/fallback`; on Windows `%LOCALAPPDATA%`.
pub(crate) fn home_dir(var: &str, fallback: &str) -> io::Result<PathBuf> {
    let get = |name| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let (base, fallback) = if cfg!(windows) {
        ("LOCALAPPDATA", "")
    } else {
        ("HOME", fallback)
    };
    get(var)
        .or_else(|| get(base).map(|base| base.join(fallback)))
        .ok_or_else(|| io::Error::other(format!("neither {var} nor {base} is set")))
}
