//! The user that compiles things on the new system, because none of it should run as root.

use super::chroot::Chroot;
use crate::exec::{Failure, command::Cmd, succeeded};

pub(super) const HOME: &str = "/var/lib/tuxsculpt/build";
const USER: &str = "tuxsculpt-build";

/// Creates the user with an empty home folder. [`remove`] has to follow, also after a failure.
pub(super) fn create(chroot: Chroot) -> Result<(), Failure> {
    // An interrupted install may have left it.
    remove(chroot)?;
    let args = ["--system", "--create-home", "--home-dir", HOME, "--", USER];
    chroot.run("useradd", args).map(|_| ())
}

/// Removes the user with everything it has. The commands must finish, because a cancelled install
/// would otherwise leave them behind.
pub(super) fn remove(chroot: Chroot) -> Result<(), Failure> {
    let run = |program, args: &[&str]| {
        let command = Chroot::command(program, args.iter().copied()).must_finish();
        chroot.runner.run(&command)
    };
    if succeeded(run("id", &["--user", "--", USER]))? {
        run("userdel", &["--", USER])?;
    }
    // Also without the user, because an interrupted removal can leave the folder. The next user
    // couldn't write to it.
    run("rm", &["--recursive", "--force", "--", HOME]).map(|_| ())
}

/// Returns a command that the user runs in `folder`.
pub(super) fn command<'a>(
    folder: &str,
    program: &str,
    args: impl IntoIterator<Item = &'a str>,
) -> Cmd {
    Chroot::command_as(USER, HOME, folder, program, args)
}

/// Returns a line for `sudo` that lets the user run `program` as root without a password.
pub(super) fn sudo_rule(program: &str) -> String {
    format!("{USER} ALL=(root) NOPASSWD: {program}\n")
}

/// Writes a file that the user can read.
pub(super) fn write(
    chroot: Chroot,
    path: &str,
    contents: impl Into<Vec<u8>>,
) -> Result<(), Failure> {
    let args = ["--mode", "0644", "--", "/dev/stdin", path];
    chroot.run_with_input("install", args, contents).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::testing::Recorder;

    #[test]
    fn a_folder_without_its_user_is_removed_too() {
        let runner = Recorder::default().fail("id --user");
        create(Chroot { runner: &runner }).unwrap();
        let lines = runner.lines();
        let position = |text: &str| lines.iter().position(|line| line.contains(text));
        assert_eq!(position("userdel"), None);
        let removed = position(&format!("rm --recursive --force -- {HOME}"));
        assert!(
            removed.is_some() && removed < position("useradd"),
            "{lines:#?}"
        );
    }
}
