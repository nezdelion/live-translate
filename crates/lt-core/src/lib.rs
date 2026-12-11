//! Pure domain of live-translate: config model and validation, gate, pacing policy, cost,
//! API types and the port traits adapters implement. No I/O.

pub mod api;
pub mod audio;
pub mod config;
pub mod cost;
pub mod credential;
pub mod gate;
pub mod pacing;
pub mod ports;
pub mod provider;
pub mod validate;

pub use credential::Credential;
