//! The `LaunchAgent` behind "Launch at login" on macOS. It takes effect at the next login.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// `CFBundleIdentifier` of `scripts/macos/Info.plist`.
pub const BUNDLE_ID: &str = "local.live-translate";

fn escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Runs `exe` once per login, as an app and not as background work.
fn agent(exe: &Path) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{BUNDLE_ID}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{}</string>
        <string>--hidden</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>ProcessType</key>
    <string>Interactive</string>
</dict>
</plist>
"#,
        escaped(&exe.to_string_lossy())
    )
}

/// The agent of the user.
#[derive(Debug, Clone)]
pub struct LoginItem(PathBuf);

impl LoginItem {
    #[cfg(target_os = "macos")]
    pub fn of_user(_: &lt_bootstrap::Locations) -> Self {
        let home = std::env::home_dir().unwrap_or_default();
        Self::at(&home.join("Library/LaunchAgents"))
    }

    /// In the folder `agents`.
    pub fn at(agents: &Path) -> Self {
        Self(agents.join(format!("{BUNDLE_ID}.plist")))
    }

    pub fn enabled(&self) -> bool {
        self.0.exists()
    }

    /// Adds or removes the agent for `exe`, which starts it with the window hidden.
    pub fn set(&self, exe: &Path, on: bool) -> io::Result<()> {
        if on {
            fs::create_dir_all(self.0.parent().expect("file in a directory"))?;
            fs::write(&self.0, agent(exe))
        } else {
            match fs::remove_file(&self.0) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_agent_starts_the_app_hidden_until_it_is_removed() {
        let temp = tempfile::tempdir().unwrap();
        let agents = temp.path().join("LaunchAgents");
        let item = LoginItem::at(&agents);
        assert!(!item.enabled());
        let exe = "/Applications/R&D <x>/Live Translate.app/Contents/MacOS/live-translate";
        item.set(Path::new(exe), true).unwrap();
        assert!(item.enabled());
        let text = fs::read_to_string(agents.join("local.live-translate.plist")).unwrap();
        assert!(text.contains(
            "<string>/Applications/R&amp;D &lt;x&gt;/Live Translate.app/Contents/MacOS/\
             live-translate</string>\n        <string>--hidden</string>"
        ));
        assert!(text.contains("<key>RunAtLoad</key>\n    <true/>"));

        item.set(Path::new(exe), false).unwrap();
        assert!(!item.enabled());
        item.set(Path::new(exe), false).unwrap();
    }

    #[test]
    fn a_failed_write_leaves_the_option_off() {
        let temp = tempfile::tempdir().unwrap();
        let agents = temp.path().join("LaunchAgents");
        fs::write(&agents, "not a directory").unwrap();
        let item = LoginItem::at(&agents);
        assert!(item.set(Path::new("/x"), true).is_err());
        assert!(!item.enabled());
    }

    #[test]
    fn the_bundle_has_the_same_identifier() {
        let plist = include_str!("../../../../scripts/macos/Info.plist");
        assert!(plist.contains(&format!("<string>{BUNDLE_ID}</string>")));
    }
}
