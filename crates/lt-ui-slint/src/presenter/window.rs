//! Window policy: which page opens, and what closing the window or losing the tray host does.

use super::Page;

/// Page on open: an explicit target, then Profiles when there are none, then the last page,
/// else Run. `has_profiles` is `None` when the profiles could not be read.
pub fn page_on_open(
    explicit: Option<Page>,
    has_profiles: Option<bool>,
    last: Option<Page>,
) -> Page {
    explicit
        .or((has_profiles == Some(false)).then_some(Page::Profiles))
        .or(last)
        .unwrap_or(Page::Run)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Close {
    /// Hide to the tray; translation keeps running.
    Hide,
    /// No tray: closing quits like Quit.
    Quit,
}

/// Whether the app runs with a tray or window-only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shell {
    pub tray: bool,
}

impl Shell {
    pub fn close(self) -> Close {
        if self.tray { Close::Hide } else { Close::Quit }
    }

    /// The tray host went away: from now on window-only. Returns whether the window must be
    /// shown (it was hidden) with the tray-unavailable notice.
    pub fn host_lost(&mut self, visible: bool) -> bool {
        self.tray = false;
        !visible
    }
}

pub const NO_TRAY_NOTICE: &str = "The tray is unavailable, so closing this window quits the app. \
On GNOME, install and enable the AppIndicator and KStatusNotifierItem Support extension, \
then restart live-translate.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_priority() {
        assert_eq!(
            page_on_open(Some(Page::About), Some(false), Some(Page::Keys)),
            Page::About
        );
        assert_eq!(
            page_on_open(None, Some(false), Some(Page::Keys)),
            Page::Profiles
        );
        assert_eq!(page_on_open(None, Some(true), Some(Page::Keys)), Page::Keys);
        assert_eq!(page_on_open(None, None, Some(Page::Keys)), Page::Keys);
        assert_eq!(page_on_open(None, Some(true), None), Page::Run);
    }

    #[test]
    fn losing_the_tray_host_while_visible_shows_nothing_more() {
        let mut shell = Shell { tray: true };
        assert!(!shell.host_lost(true));
        assert_eq!(shell.close(), Close::Quit);
    }
}
