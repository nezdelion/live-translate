//! The tray behind a small trait; menu choices and host loss arrive as [`TrayEvent`]s.

pub mod ksni;

use crate::texts::Texts;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayEvent {
    Open,
    Start,
    Stop,
    Quit,
    /// The tray host went away; the app is window-only from now on.
    HostLost,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Icon {
    /// Nothing runs; the menu offers Start, in the other states Stop.
    #[default]
    Stopped,
    Working,
    Attention,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayState {
    pub icon: Icon,
    pub profile: Option<String>,
}

impl TrayState {
    pub const STOPPED: Self = Self {
        icon: Icon::Stopped,
        profile: None,
    };

    pub(crate) fn tooltip(&self, t: &Texts) -> String {
        let state = match self.icon {
            Icon::Stopped => t.tray_stopped,
            Icon::Working => t.tray_working,
            Icon::Attention => t.tray_attention,
        };
        match &self.profile {
            Some(profile) => format!("{profile} - {state}"),
            None => state.into(),
        }
    }
}

/// A tray icon with a menu. Implementations deliver menu choices as [`TrayEvent`]s.
pub trait Tray: Send + Sync {
    fn set_state(&self, state: TrayState);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tooltip_names_the_profile_and_the_state() {
        let en = Texts::of(None);
        let working = TrayState {
            icon: Icon::Working,
            profile: Some("main".into()),
        };
        assert_eq!(working.tooltip(en), "main - working");
        assert_eq!(TrayState::STOPPED.tooltip(en), "stopped");
    }
}
