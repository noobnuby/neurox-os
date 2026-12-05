//! The Neurox OS installer screens (docs/decisions/0013 "Screens"): a
//! ratatui front end of the install engine in `neurox_provision::install`.
//!
//! `app` is the state machine (keys in, answers and an `InstallPlan` out),
//! `ui` draws it, `platform` holds every side effect behind a trait so the
//! screens can be tested without a machine to install.

pub mod app;
pub mod console;
pub mod credential;
pub mod i18n;
pub mod input;
pub mod keys;
pub mod platform;
pub mod sysinfo;
pub mod ui;

#[cfg(test)]
mod tests;
