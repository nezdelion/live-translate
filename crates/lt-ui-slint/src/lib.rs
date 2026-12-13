//! `live-translate`: tray app and settings window over the engine API.
//!
//! `presenter` is toolkit-neutral and holds the logic; `slint_view` copies its view state
//! into Slint models; `tray`, `notifier`, `instance` and `desktop` are desktop integration.

mod app;
mod desktop;
pub mod instance;
mod notifier;
mod presenter;
mod shutdown;
mod slint_view;
mod tray;
mod ui_state;

pub use app::{init_log, run};
pub use desktop::install_from_env;

#[cfg(test)]
mod testing;
