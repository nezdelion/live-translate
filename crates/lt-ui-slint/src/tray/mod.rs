//! The tray behind a small trait; menu actions and host loss arrive as [`TrayEvent`]s.

pub mod ksni;

use crate::presenter::Load;
use crate::presenter::tray_state::TrayState;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayEvent {
    #[cfg(test)]
    Start(String),
    #[cfg(test)]
    Stop,
    Settings,
    About,
    Quit,
    /// The tray host went away; the app is window-only from now on.
    HostLost,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuItem {
    Profile {
        name: String,
        running: bool,
    },
    /// A disabled line, such as "No profiles".
    Note(String),
    Stop {
        enabled: bool,
    },
    Settings,
    About,
    Quit,
    Separator,
}

/// The menu for `profiles` with `running` marked; only a profiles load failure changes it.
pub fn menu(profiles: &Load<Vec<String>>, running: Option<&str>) -> Vec<MenuItem> {
    menu_with_stop(profiles, running, running.is_some())
}

/// Like [`menu`], with explicit Stop availability (e.g. while a start is preparing).
pub fn menu_with_stop(
    profiles: &Load<Vec<String>>,
    running: Option<&str>,
    can_stop: bool,
) -> Vec<MenuItem> {
    let mut items: Vec<MenuItem> = match profiles {
        Load::Ready(names) if names.is_empty() => vec![MenuItem::Note("No profiles".into())],
        Load::Ready(names) => names
            .iter()
            .map(|name| MenuItem::Profile {
                name: name.clone(),
                running: running == Some(name.as_str()),
            })
            .collect(),
        Load::Loading => Vec::new(),
        Load::Failed(_) => vec![MenuItem::Note("Config error - open settings".into())],
    };
    items.extend([
        MenuItem::Separator,
        MenuItem::Stop { enabled: can_stop },
        MenuItem::Settings,
        MenuItem::About,
        MenuItem::Separator,
        MenuItem::Quit,
    ]);
    items
}

/// A tray icon with a menu. Implementations deliver menu choices as [`TrayEvent`]s.
pub trait Tray: Send + Sync {
    fn set_state(&self, state: &TrayState);
    fn set_menu(&self, menu: Vec<MenuItem>);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_lists_profiles_with_the_running_one_marked() {
        let profiles = Load::Ready(vec!["video".to_owned(), "call".to_owned()]);
        let items = menu(&profiles, Some("call"));
        assert_eq!(
            items[..3],
            [
                MenuItem::Profile {
                    name: "video".into(),
                    running: false
                },
                MenuItem::Profile {
                    name: "call".into(),
                    running: true
                },
                MenuItem::Separator,
            ]
        );
        assert!(items.contains(&MenuItem::Stop { enabled: true }));
        assert!(menu(&profiles, None).contains(&MenuItem::Stop { enabled: false }));
    }

    #[test]
    fn menu_without_profiles_or_with_a_config_error_says_so() {
        assert_eq!(
            menu(&Load::Ready(Vec::new()), None)[0],
            MenuItem::Note("No profiles".into())
        );
        assert_eq!(
            menu(&Load::Failed("bad TOML".into()), None)[0],
            MenuItem::Note("Config error - open settings".into())
        );
    }
}
