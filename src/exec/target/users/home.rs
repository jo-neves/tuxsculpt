//! Files in the home folders of the new system's users.

use crate::{
    config::security::Account,
    exec::{
        Failure, succeeded,
        target::{chroot::Chroot, users},
    },
    resolve::Resolved,
};

/// A user's home folder.
#[derive(Clone, Copy)]
pub(in crate::exec::target) struct Home<'a> {
    pub(in crate::exec::target) chroot: Chroot<'a>,
    pub(in crate::exec::target) user: &'a str,
}

impl Home<'_> {
    /// Returns the home folder's path on the new system.
    pub(in crate::exec::target) fn path(self) -> String {
        users::home_folder(self.user)
    }

    /// Writes a file that belongs to the user. `path` starts in the home folder. A file from the system
    /// before this one stays as it is.
    pub(in crate::exec::target) fn write(
        self,
        path: &str,
        text: impl Into<Vec<u8>>,
    ) -> Result<(), Failure> {
        let path = format!("{}/{path}", self.path());
        if self.chroot.runner.is_kept(&path) {
            tracing::warn!(path, "Left the user's own file as it is");
            return Ok(());
        }
        self.write_always(&path, text)
    }

    /// Like [`Self::write`], but also replaces a file from the system before this one. For files that
    /// only `tuxsculpt` writes, and for settings that protect the user.
    pub(in crate::exec::target) fn replace(
        self,
        path: &str,
        text: impl Into<Vec<u8>>,
    ) -> Result<(), Failure> {
        self.write_always(&format!("{}/{path}", self.path()), text)
    }

    fn write_always(self, path: &str, text: impl Into<Vec<u8>>) -> Result<(), Failure> {
        users::create_home_folders(self.chroot, self.user, path)?;
        self.chroot.write_for_user(self.user, path, "0644", text)
    }

    /// Writes a file that's the user's own from then on, unless there is one. It isn't recorded, so no
    /// change replaces or removes it.
    pub(in crate::exec::target) fn start_file(
        self,
        path: &str,
        text: impl Into<Vec<u8>>,
    ) -> Result<(), Failure> {
        let path = format!("{}/{path}", self.path());
        if succeeded(self.chroot.run("test", ["-e", &path]))? {
            return Ok(());
        }
        users::create_home_folders(self.chroot, self.user, &path)?;
        self.chroot.give_to_user(self.user, &path, "0644", text)
    }

    /// Runs a program as the user, in the home folder.
    pub(in crate::exec::target) fn run(
        self,
        program: &str,
        args: &[&str],
    ) -> Result<String, Failure> {
        let home = self.path();
        let args = args.iter().copied();
        let command = Chroot::command_as(self.user, &home, &home, program, args);
        self.chroot.runner.run(&command)
    }
}

/// Returns every account in the config.
pub(in crate::exec::target) fn accounts(resolved: &Resolved) -> impl Iterator<Item = &Account> {
    let users = resolved.config.users.as_ref();
    users
        .and_then(|users| users.accounts.as_ref())
        .into_iter()
        .flatten()
}

/// Returns the home folder of every account in the config.
pub(in crate::exec::target) fn homes<'a>(
    chroot: Chroot<'a>,
    resolved: &'a Resolved,
) -> impl Iterator<Item = Home<'a>> {
    accounts(resolved).map(move |account| Home {
        chroot,
        user: account.name.as_str(),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::exec::testing::{Recorder, resolved};

    #[test]
    fn files_belong_to_the_user_and_go_in_the_home_folder() {
        let runner = Recorder::default().fail("test -d");
        let home = Home {
            chroot: Chroot { runner: &runner },
            user: "ana",
        };
        home.write(".config/app/settings", "x").unwrap();
        runner
            .find("--owner ana --group ana --mode 0755 -- /home/ana/.config /home/ana/.config/app");
        let file = runner.find(
            "--owner ana --group ana --mode 0644 -- /dev/stdin /home/ana/.config/app/settings",
        );
        assert!(file.has_input("x"));
    }

    #[test]
    fn a_file_that_the_user_has_is_not_replaced() {
        let start = |runner: &Recorder| {
            let chroot = Chroot { runner };
            let home = Home {
                chroot,
                user: "ana",
            };
            home.start_file("notes", "x").unwrap();
        };
        let runner = Recorder::default();
        start(&runner);
        assert!(!runner.lines().concat().contains("/dev/stdin"));

        let runner = Recorder::default().fail("test -e");
        start(&runner);
        let file = runner.find("--owner ana --group ana --mode 0644 -- /dev/stdin /home/ana/notes");
        assert!(file.has_input("x") && file.writes().is_none());
    }

    #[test]
    fn a_file_in_a_kept_home_folder_stays() {
        let runner = Recorder::default().keep("/home/ana/.bashrc");
        let home = Home {
            chroot: Chroot { runner: &runner },
            user: "ana",
        };
        home.write(".bashrc", "x").unwrap();
        assert_eq!(runner.lines(), [""; 0]);
        home.write(".zshrc", "x").unwrap();
        runner.find("/home/ana/.zshrc");
        home.replace(".bashrc", "x").unwrap();
        runner.find("/home/ana/.bashrc");
    }

    #[test]
    fn programs_run_as_the_user_in_the_home_folder() {
        let runner = Recorder::default();
        let home = Home {
            chroot: Chroot { runner: &runner },
            user: "ana",
        };
        home.run("git", &["status"]).unwrap();
        runner.find(
            "runuser --user ana -- env --ignore-environment --chdir=/home/ana HOME=/home/ana",
        );
        runner.find("git status");
        // Alpine keeps some programs only there.
        runner.find("PATH=/usr/local/bin:/usr/bin:/bin ");
    }

    #[test]
    fn the_home_folder_of_root_is_elsewhere() {
        let runner = Recorder::default();
        let home = Home {
            chroot: Chroot { runner: &runner },
            user: "root",
        };
        home.run("git", &["status"]).unwrap();
        runner.find("--chdir=/root HOME=/root USER=root");
    }

    #[test]
    fn every_account_has_a_home() {
        let config = json!({ "users": { "accounts": [{ "name": "ana" }, { "name": "rui" }] } });
        let resolved = resolved(&config);
        let runner = Recorder::default();
        let paths: Vec<_> = homes(Chroot { runner: &runner }, &resolved)
            .map(Home::path)
            .collect();
        assert_eq!(paths, ["/home/ana", "/home/rui"]);
    }
}
