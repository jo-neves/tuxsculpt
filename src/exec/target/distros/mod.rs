//! What each distro does in its own way, and what's installed on a system.

pub(in crate::exec) mod alpine;
pub(in crate::exec) mod apt;
pub(in crate::exec) mod fedora;
pub(in crate::exec) mod gentoo;
pub(in crate::exec) mod inventory;
pub(in crate::exec) mod upgrade;
