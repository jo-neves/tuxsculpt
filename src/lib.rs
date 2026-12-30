//! Installs a Linux system from a config, and changes it later.
//!
//! Each top-level module is a self-contained part of `tuxsculpt` with its own public interface.
//! They're published together as 1 crate.

mod asahi;
pub mod catalog;
pub mod cli;
pub mod config;
pub mod detect;
pub mod diagnostic;
#[cfg(target_os = "linux")]
mod exec;
mod host;
#[cfg(target_os = "linux")]
mod migrate;
pub mod plan;
mod powershell;
mod programs;
mod readiness;
mod record;
mod release;
pub mod resolve;
mod text;
mod update;
pub mod validate;
mod web;
mod wizard;
