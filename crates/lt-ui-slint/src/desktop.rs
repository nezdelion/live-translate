//! Desktop integration files on Linux: the application entry with its icons, and the
//! per-user autostart entry behind "Launch at login".

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub const APP_ID: &str = "live-translate";

const ICON: &str = include_str!("../icons/live-translate.svg");
const ICON_SYMBOLIC: &str = include_str!("../icons/live-translate-symbolic.svg");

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

/// One `Exec` argument, quoted per the Desktop Entry spec (paths with spaces work).
fn exec_arg(path: &Path) -> String {
    let mut quoted = String::from("\"");
    for c in path.to_string_lossy().chars() {
        match c {
            // Escaped inside quotes, then the backslash escaped again as a string value.
            '"' | '`' | '$' => {
                quoted.push_str("\\\\");
                quoted.push(c);
            }
            '\\' => quoted.push_str("\\\\\\\\"),
            '%' => quoted.push_str("%%"),
            _ => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted
}

fn entry(exe: &Path, args: &str, extra: &str) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Live Translate\n\
         Comment=Real-time speech translation from the tray\n\
         Exec={}{args}\n\
         Icon={APP_ID}\n\
         Terminal=false\n\
         Categories=AudioVideo;Audio;\n\
         StartupNotify=true\n\
         {extra}",
        exec_arg(exe)
    )
}

fn write(path: &Path, text: &str) -> io::Result<()> {
    fs::create_dir_all(path.parent().expect("file in a directory"))?;
    fs::write(path, text)
}

/// Writes the application entry and icons under `data_home`, replacing earlier ones.
pub fn install(data_home: &Path, exe: &Path) -> io::Result<()> {
    write(
        &data_home.join(format!("applications/{APP_ID}.desktop")),
        &entry(exe, "", ""),
    )?;
    let icons = data_home.join("icons/hicolor");
    write(&icons.join(format!("scalable/apps/{APP_ID}.svg")), ICON)?;
    write(
        &icons.join(format!("symbolic/apps/{APP_ID}-symbolic.svg")),
        ICON_SYMBOLIC,
    )
}

/// `--install-desktop`: for this executable, under `$XDG_DATA_HOME`.
pub fn install_from_env() -> io::Result<()> {
    install(
        &home_dir("XDG_DATA_HOME", ".local/share")?,
        &std::env::current_exe()?,
    )
}

fn autostart_file(config_home: &Path) -> PathBuf {
    config_home.join(format!("autostart/{APP_ID}.desktop"))
}

/// On when the autostart entry exists and is not disabled.
pub fn autostart_enabled(config_home: &Path) -> bool {
    fs::read_to_string(autostart_file(config_home)).is_ok_and(|text| {
        !text
            .lines()
            .map(str::trim)
            .any(|line| line == "Hidden=true" || line == "X-GNOME-Autostart-enabled=false")
    })
}

/// Adds or removes the autostart entry for `exe`, which starts it with the window hidden.
pub fn set_autostart(config_home: &Path, exe: &Path, on: bool) -> io::Result<()> {
    let file = autostart_file(config_home);
    if on {
        write(
            &file,
            &entry(exe, " --hidden", "X-GNOME-Autostart-enabled=true\n"),
        )
    } else {
        match fs::remove_file(file) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exec_line(text: &str) -> &str {
        text.lines().find(|l| l.starts_with("Exec=")).unwrap()
    }

    #[test]
    fn install_writes_the_entry_and_icons_and_overwrites_them() {
        let temp = tempfile::tempdir().unwrap();
        let exe = Path::new("/opt/Live Apps/bin/live-translate");
        install(temp.path(), exe).unwrap();
        install(temp.path(), exe).unwrap();
        let text =
            fs::read_to_string(temp.path().join("applications/live-translate.desktop")).unwrap();
        assert_eq!(
            exec_line(&text),
            r#"Exec="/opt/Live Apps/bin/live-translate""#
        );
        assert!(text.contains("\nIcon=live-translate\n"));
        assert!(
            temp.path()
                .join("icons/hicolor/scalable/apps/live-translate.svg")
                .is_file()
        );
        assert!(
            temp.path()
                .join("icons/hicolor/symbolic/apps/live-translate-symbolic.svg")
                .is_file()
        );
    }

    #[test]
    fn exec_escapes_reserved_characters() {
        assert_eq!(
            exec_arg(Path::new(r#"/a "b"/$c`d\e%f"#)),
            r#""/a \\"b\\"/\\$c\\`d\\\\e%%f""#
        );
    }

    #[test]
    fn autostart_reflects_the_entry_and_its_disabling_keys() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path();
        let exe = Path::new("/home/u/my apps/live-translate");
        assert!(!autostart_enabled(config));
        set_autostart(config, exe, true).unwrap();
        assert!(autostart_enabled(config));
        let file = autostart_file(config);
        let text = fs::read_to_string(&file).unwrap();
        assert_eq!(
            exec_line(&text),
            r#"Exec="/home/u/my apps/live-translate" --hidden"#
        );
        assert!(text.contains("X-GNOME-Autostart-enabled=true"));

        fs::write(&file, format!("{text}Hidden=true\n")).unwrap();
        assert!(!autostart_enabled(config));
        fs::write(&file, text.replace("enabled=true", "enabled=false")).unwrap();
        assert!(!autostart_enabled(config));

        set_autostart(config, exe, false).unwrap();
        assert!(!file.exists());
        set_autostart(config, exe, false).unwrap();
    }

    #[test]
    fn a_failed_write_leaves_the_option_off() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("autostart"), "not a directory").unwrap();
        assert!(set_autostart(temp.path(), Path::new("/x"), true).is_err());
        assert!(!autostart_enabled(temp.path()));
    }
}
