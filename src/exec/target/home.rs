//! Files in the home folders of the new system's users.

use super::{system::Chroot, users};
use crate::{config::security::Account, exec::Failure, resolve::Resolved};

/// A user's home folder.
#[derive(Clone, Copy)]
pub(super) struct Home<'a> {
    pub(super) chroot: Chroot<'a>,
    pub(super) user: &'a str,
}

impl Home<'_> {
    pub(super) fn path(self) -> String {
        format!("/home/{}", self.user)
    }

    /// Writes a file that belongs to the user. `path` starts in the home folder.
    pub(super) fn write(self, path: &str, text: impl Into<Vec<u8>>) -> Result<(), Failure> {
        let path = format!("{}/{path}", self.path());
        users::create_home_folders(self.chroot, self.user, &path)?;
        self.chroot.write_for_user(self.user, &path, "0644", text)
    }

    /// Runs a program as the user, in the home folder.
    pub(super) fn run(self, program: &str, args: &[&str]) -> Result<String, Failure> {
        let home = self.path();
        let args = args.iter().copied();
        let command = Chroot::command_as(self.user, &home, &home, program, args);
        self.chroot.runner.run(&command)
    }
}

/// Returns every account in the config.
pub(super) fn accounts(resolved: &Resolved) -> impl Iterator<Item = &Account> {
    let users = resolved.config.users.as_ref();
    users
        .and_then(|users| users.accounts.as_ref())
        .into_iter()
        .flatten()
}

/// Returns the home folder of every account in the config.
pub(super) fn homes<'a>(
    chroot: Chroot<'a>,
    resolved: &'a Resolved,
) -> impl Iterator<Item = Home<'a>> {
    accounts(resolved).map(move |account| Home {
        chroot,
        user: account.name.as_str(),
    })
}
