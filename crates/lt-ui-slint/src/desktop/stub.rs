//! Systems without desktop integration yet.

use std::io;
use std::path::Path;

use lt_bootstrap::Locations;

#[derive(Debug, Clone)]
pub struct LoginItem;

impl LoginItem {
    pub fn of_user(_locations: &Locations) -> Self {
        Self
    }

    #[cfg(test)]
    pub fn at(_dir: &Path) -> Self {
        Self
    }

    pub fn enabled(&self) -> bool {
        false
    }

    pub fn set(&self, _exe: &Path, _on: bool) -> io::Result<()> {
        Err(io::Error::other("not supported on this system"))
    }
}
