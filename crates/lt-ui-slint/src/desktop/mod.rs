//! What belongs to the desktop of each system. [`LoginItem`] is the entry behind "Launch at
//! login"; a test puts it into a place of its own.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(target_os = "macos", test))]
mod macos;
#[cfg(target_os = "macos")]
mod reopen;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod stub;

use std::io;
use std::path::PathBuf;

#[cfg(target_os = "linux")]
pub use linux::{LoginItem, install_from_env};
#[cfg(target_os = "macos")]
pub use macos::{BUNDLE_ID, LoginItem};
#[cfg(target_os = "macos")]
pub use reopen::on_reopen;
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub use stub::LoginItem;

pub const APP_ID: &str = "live-translate";

/// `$var`, default `$HOME/fallback`.
pub(crate) fn home_dir(var: &str, fallback: &str) -> io::Result<PathBuf> {
    let get = |name| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    get(var)
        .or_else(|| get("HOME").map(|home| home.join(fallback)))
        .ok_or_else(|| io::Error::other(format!("neither {var} nor HOME is set")))
}
