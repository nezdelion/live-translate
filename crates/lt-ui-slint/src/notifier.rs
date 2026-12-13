//! Desktop notifications; a click or "Open settings" opens the notice's page.

use crate::desktop::APP_ID;
use crate::presenter::Page;
use crate::presenter::notify::Notice;

/// Opens the settings window on a page.
pub type Open = Box<dyn FnOnce(Page) + Send>;

pub trait Notifier: Send + Sync {
    /// Shows `notice`; `open` runs if the user activates it. Failures are ignored: the error
    /// stays visible in the app.
    fn show(&self, notice: Notice, open: Open);
}

pub const OPEN_ACTION: &str = "open-settings";

/// The page an action of a notification for `page` opens: the body click (`default`) and
/// the "Open settings" button do; dismissing does not.
pub fn route(action: &str, page: Page) -> Option<Page> {
    matches!(action, "default" | OPEN_ACTION).then_some(page)
}

/// Freedesktop notifications; each waits for its reply on its own thread, never the UI's.
pub struct DesktopNotifier;

impl Notifier for DesktopNotifier {
    fn show(&self, notice: Notice, open: Open) {
        std::thread::spawn(move || {
            let page = notice.page();
            let shown = notify_rust::Notification::new()
                .appname("Live Translate")
                .icon(APP_ID)
                .summary(&notice.summary)
                .body(&notice.body)
                .action("default", "Open settings")
                .action(OPEN_ACTION, "Open settings")
                .show();
            match shown {
                Ok(handle) => handle.wait_for_action(|action| {
                    if let Some(page) = route(action, page) {
                        open(page);
                    }
                }),
                Err(e) => tracing::warn!("desktop notification: {e}"),
            }
        });
    }
}
