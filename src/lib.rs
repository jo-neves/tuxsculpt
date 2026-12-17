//! Installs a Linux system from a config, and changes it later.
//!
//! Each top-level module is a self-contained part of `tuxsculpt` with its own public interface.
//! They're published together as 1 crate.

pub mod catalog;
pub mod cli;
pub mod config;
pub mod detect;
pub mod diagnostic;
pub mod plan;
pub mod resolve;
mod text;
pub mod validate;
