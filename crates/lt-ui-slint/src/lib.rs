//! `live-translate`: tray app and window over the engine API.
//!
//! `app` wires the presenter, the Slint window and the tray together; `presenter` keeps what
//! they show in step with the engine and carries out the user's commands; `view` is the window
//! and `texts` its words; `tray`, `notifier`, `instance` and `desktop` are desktop integration.

mod app;
pub mod desktop;
pub mod instance;
pub mod notifier;
pub mod presenter;
mod shutdown;
mod texts;
pub mod tray;
mod ui_state;
mod view;

pub use app::{init_log, run};

#[cfg(test)]
mod testing;
