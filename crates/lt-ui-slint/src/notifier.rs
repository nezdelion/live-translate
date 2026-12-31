//! Desktop notifications; a click or "Open" opens the window.

use notify_rust::{Notification, NotificationResponse};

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

/// Whether a response to a notification opens the window: a click on it and the "Open" button
/// do; dismissing does not.
fn opens(response: &NotificationResponse) -> bool {
    match response {
        NotificationResponse::Default => true,
        NotificationResponse::Action(action) => action == OPEN_ACTION,
        _ => false,
    }
}

/// Notifications of the system; each waits for its reply on its own thread, never the UI's.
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
            let mut notification = Notification::new();
            notification
                .appname("Live Translate")
                .icon(APP_ID)
                .summary(&notice.summary)
                .body(&notice.body);
            #[cfg(windows)]
            {
                if let Err(e) = crate::desktop::register_app_id() {
                    tracing::warn!("registering the app for notifications: {e}");
                }
                notification.app_id(APP_ID);
            }
            // The click on the notification itself; Windows and macOS report it without this
            // and would show a second button.
            #[cfg(not(any(windows, target_os = "macos")))]
            notification.action("default", label);
            notification.action(OPEN_ACTION, label);
            let done = notification.show().and_then(|handle| {
                handle.wait_for_response(|response: &NotificationResponse| {
                    if opens(response) {
                        open();
                    }
                })
            });
            if let Err(e) = done {
                tracing::warn!("desktop notification: {e}");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use notify_rust::CloseReason;

    use super::*;

    #[test]
    fn clicks_open_the_window_and_dismissal_does_nothing() {
        assert!(opens(&NotificationResponse::Default));
        assert!(opens(&NotificationResponse::Action(OPEN_ACTION.into())));
        assert!(!opens(&NotificationResponse::Closed(
            CloseReason::Dismissed
        )));
    }
}
