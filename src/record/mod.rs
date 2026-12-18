//! What `tuxsculpt` records about itself: its log, crash files and problem reports. Secrets never
//! get into any of them.

pub(crate) mod crash;
pub(crate) mod log;
mod redact;
pub(crate) mod report;
pub(crate) mod secret;
