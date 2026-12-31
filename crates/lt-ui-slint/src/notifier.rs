//! Desktop notifications; a click or "Open" opens the window.

use crate::desktop::APP_ID;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub summary: String,
    pub body: String,
}

/// Opens the window.
pub type Open = Box<dyn FnOnce() + Send>;

pub trait Notifier: Send + Sync {
    /// Shows `notice`; `open` runs if the user activates it. Failures are ignored: the error
    /// stays visible in the app.
    fn show(&self, notice: Notice, open: Open);
}

const OPEN_ACTION: &str = "open";

/// Whether an action of a notification opens the window: the body click (`default`) and the
/// "Open" button do; dismissing does not.
fn opens(action: &str) -> bool {
    matches!(action, "default" | OPEN_ACTION)
}

/// Freedesktop notifications; each waits for its reply on its own thread, never the UI's.
pub struct DesktopNotifier {
    /// Label of the button that opens the window.
    pub open: &'static str,
}

impl Notifier for DesktopNotifier {
    fn show(&self, notice: Notice, open: Open) {
        let label = self.open;
        std::thread::spawn(move || {
            // Without this the first notification asks the user to choose an application.
            #[cfg(target_os = "macos")]
            let _ = notify_rust::set_application(crate::desktop::BUNDLE_ID);
            let mut notification = notify_rust::Notification::new();
            notification
                .appname("Live Translate")
                .icon(APP_ID)
                .summary(&notice.summary)
                .body(&notice.body)
                .action("default", label);
            // macOS has the button for this one already, and makes a menu of two.
            if cfg!(not(target_os = "macos")) {
                notification.action(OPEN_ACTION, label);
            }
            match notification.show() {
                Ok(handle) => handle.wait_for_action(|action| {
                    if opens(action) {
                        open();
                    }
                }),
                Err(e) => tracing::warn!("desktop notification: {e}"),
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clicks_open_the_window_and_dismissal_does_nothing() {
        assert!(opens("default"));
        assert!(opens(OPEN_ACTION));
        assert!(!opens("__closed"));
    }
}
