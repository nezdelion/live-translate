//! Desktop integration on Windows, in the registry of the user.

use std::io;
use std::path::Path;

use lt_bootstrap::Locations;
use windows_registry::CURRENT_USER;

use super::APP_ID;

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// Gives notifications the name of the app; Windows shows none of an unknown one.
pub fn register_app_id() -> io::Result<()> {
    CURRENT_USER
        .create(format!(r"Software\Classes\AppUserModelId\{APP_ID}"))?
        .set_string("DisplayName", "Live Translate")?;
    Ok(())
}

/// The value in the `Run` key of the user, by the path of the key.
#[derive(Debug, Clone)]
pub struct LoginItem(String);

impl LoginItem {
    pub fn of_user(_locations: &Locations) -> Self {
        Self(RUN.into())
    }

    /// In a key of its own for each `dir`.
    #[cfg(test)]
    pub fn at(dir: &Path) -> Self {
        let name = dir.to_string_lossy().replace('\\', "/");
        Self(format!(r"Software\live-translate-test-{name}"))
    }

    pub fn enabled(&self) -> bool {
        CURRENT_USER
            .open(&self.0)
            .and_then(|key| key.get_string(APP_ID))
            .is_ok()
    }

    /// Adds or removes the value for `exe`, which starts it with the window hidden.
    pub fn set(&self, exe: &Path, on: bool) -> io::Result<()> {
        let key = CURRENT_USER.create(&self.0)?;
        if on {
            key.set_string(APP_ID, format!("\"{}\" --hidden", exe.display()))?;
        } else if self.enabled() {
            key.remove_value(APP_ID)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_at_login_is_a_value_with_the_quoted_program() {
        let temp = tempfile::tempdir().unwrap();
        let item = LoginItem::at(temp.path());
        let exe = Path::new(r"C:\Program Files\Live Translate\live-translate.exe");
        assert!(!item.enabled());
        item.set(exe, true).unwrap();
        assert!(item.enabled());
        let key = CURRENT_USER.open(&item.0).unwrap();
        assert_eq!(
            key.get_string(APP_ID).unwrap(),
            r#""C:\Program Files\Live Translate\live-translate.exe" --hidden"#
        );

        item.set(exe, false).unwrap();
        assert!(!item.enabled());
        item.set(exe, false).unwrap();
        CURRENT_USER.remove_tree(&item.0).unwrap();
    }
}
