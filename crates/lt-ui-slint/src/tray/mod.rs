//! The tray behind a small trait; menu choices and host loss arrive as [`TrayEvent`]s.

#[cfg(target_os = "linux")]
mod ksni;
#[cfg(any(not(target_os = "linux"), test))]
mod native;

use tokio::sync::mpsc;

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

/// Width and height of the icon.
const SIZE: u8 = 32;

/// The icon as RGBA pixels: a dot in the state's colour, a hollow ring when stopped.
fn pixels(icon: Icon) -> impl Iterator<Item = [u8; 4]> {
    let (r, g, b) = match icon {
        Icon::Stopped => (0x9a, 0x9a, 0x9a),
        Icon::Working => (0x2e, 0xb8, 0x4e),
        Icon::Attention => (0xf0, 0x9a, 0x1a),
    };
    let center = f64::from(SIZE - 1) / 2.0;
    let points = (0..SIZE).flat_map(|y| (0..SIZE).map(move |x| (x, y)));
    points.map(move |(x, y)| {
        let distance = (f64::from(x) - center).hypot(f64::from(y) - center);
        let inside = if icon == Icon::Stopped {
            (9.0..=13.0).contains(&distance)
        } else {
            distance <= 13.0
        };
        if inside { [r, g, b, 0xff] } else { [0; 4] }
    })
}

/// A tray icon with a menu. Implementations deliver menu choices as [`TrayEvent`]s.
pub trait Tray: Send + Sync {
    fn set_state(&self, state: TrayState);
}

/// The tray of this system, stopped. Called on the Slint thread.
pub(crate) fn spawn(
    events: &mpsc::UnboundedSender<TrayEvent>,
    texts: &'static Texts,
) -> Result<Box<dyn Tray>, String> {
    #[cfg(target_os = "linux")]
    let tray = ksni::KsniTray::spawn(events.clone(), texts)?;
    #[cfg(not(target_os = "linux"))]
    let tray = native::SlintTray::follow(native::create(events, texts)?, texts)?;
    Ok(Box::new(tray))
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
