//! Work inside the new system.

use std::path::Path;

use crate::{
    exec::{
        Failure, TARGET,
        command::{Cmd, Runner},
    },
    readiness::proxy,
};

/// Runs programs and writes files inside the new system.
#[derive(Clone, Copy)]
pub(in crate::exec) struct Chroot<'a> {
    pub(in crate::exec) runner: &'a dyn Runner,
}

impl Chroot<'_> {
    pub(in crate::exec) fn command<'b>(
        program: &'b str,
        args: impl IntoIterator<Item = &'b str>,
    ) -> Cmd {
        Cmd::new("arch-chroot", [TARGET, program].into_iter().chain(args))
    }

    /// Returns a command that runs as a user, in `folder`, with only the variables of a new login.
    /// The ones of this session lead to folders of this computer.
    pub(in crate::exec) fn command_as<'b>(
        user: &str,
        home: &str,
        folder: &str,
        program: &str,
        args: impl IntoIterator<Item = &'b str>,
    ) -> Cmd {
        let switch = [
            TARGET,
            "runuser",
            "--user",
            user,
            "--",
            "env",
            "--ignore-environment",
        ];
        let login = [
            format!("--chdir={folder}"),
            format!("HOME={home}"),
            format!("USER={user}"),
            format!("LOGNAME={user}"),
            // Only Alpine has programs in `/bin` that aren't in `/usr/bin` too.
            "PATH=/usr/local/bin:/usr/bin:/bin".to_owned(),
            "LANG=C.UTF-8".to_owned(),
        ];
        let proxy = proxy::variables().into_iter();
        let proxy = proxy.map(|(name, value)| format!("{name}={value}"));
        let args = args.into_iter().map(str::to_owned);
        Cmd::new(
            "arch-chroot",
            switch
                .map(str::to_owned)
                .into_iter()
                .chain(login)
                .chain(proxy)
                .chain([program.to_owned()])
                .chain(args),
        )
    }

    pub(in crate::exec) fn run<'b>(
        self,
        program: &'b str,
        args: impl IntoIterator<Item = &'b str>,
    ) -> Result<String, Failure> {
        self.runner.run(&Self::command(program, args))
    }

    /// Lets programs in the new system look up names on the internet. `arch-chroot` only shares this
    /// computer's DNS servers with a system that has this file, and some distros only create it when
    /// they start.
    pub(in crate::exec) fn share_dns(self) -> Result<(), Failure> {
        let file = format!("{TARGET}/etc/resolv.conf");
        let args = ["--mode", "0644", "--", "/dev/stdin", &file];
        let write = Cmd::new("install", args).input("");
        self.runner.run(&write).map(|_| ())
    }

    /// Like [`Self::share_dns`], for the system in `root`, which may have its own file already.
    /// Returns whether it made one, which [`Self::stop_sharing_dns`] then has to remove.
    pub(in crate::exec) fn share_dns_if_missing(self, root: &Path) -> Result<bool, Failure> {
        // A link counts too, even when it leads nowhere until the system runs.
        if root.join("etc/resolv.conf").symlink_metadata().is_ok() {
            return Ok(false);
        }
        self.share_dns().map(|()| true)
    }

    /// Runs a program that reads `input`, which is never logged.
    pub(in crate::exec) fn run_with_input<'b>(
        self,
        program: &'b str,
        args: impl IntoIterator<Item = &'b str>,
        input: impl Into<Vec<u8>>,
    ) -> Result<String, Failure> {
        self.runner.run(&Self::command(program, args).input(input))
    }

    /// Removes the file that [`Self::share_dns`] made, unless something replaced it. The new system
    /// then makes its own.
    pub(in crate::exec) fn stop_sharing_dns(self) -> Result<(), Failure> {
        let folder = format!("{TARGET}/etc");
        let args = [
            folder.as_str(),
            "-maxdepth",
            "1",
            "-name",
            "resolv.conf",
            "-type",
            "f",
            "-empty",
            "-delete",
        ];
        let remove = Cmd::new("find", args).must_finish();
        self.runner.run(&remove).map(|_| ())
    }

    /// Writes a file that belongs to root. It's written from inside the new system, so a link there
    /// can't lead to a file of this one.
    pub(in crate::exec) fn write(
        self,
        path: &str,
        mode: &str,
        text: impl Into<Vec<u8>>,
    ) -> Result<(), Failure> {
        self.write_as("root", path, mode, text)
    }

    /// Writes a file that belongs to a user and to the group of the same name.
    pub(in crate::exec) fn write_for_user(
        self,
        user: &str,
        path: &str,
        mode: &str,
        text: impl Into<Vec<u8>>,
    ) -> Result<(), Failure> {
        let install = Self::install_for_user(user, path, mode, text).writing(path);
        self.runner.run(&install).map(|_| ())
    }

    /// Like [`Self::write_for_user`], but doesn't record the file as one of `tuxsculpt`.
    pub(in crate::exec) fn give_to_user(
        self,
        user: &str,
        path: &str,
        mode: &str,
        text: impl Into<Vec<u8>>,
    ) -> Result<(), Failure> {
        let install = Self::install_for_user(user, path, mode, text);
        self.runner.run(&install).map(|_| ())
    }

    fn install_for_user(user: &str, path: &str, mode: &str, text: impl Into<Vec<u8>>) -> Cmd {
        let args = [
            "-D",
            "--owner",
            user,
            "--group",
            user,
            "--mode",
            mode,
            "--",
            "/dev/stdin",
            path,
        ];
        Self::command("install", args).input(text)
    }

    pub(in crate::exec) fn write_as(
        self,
        owner: &str,
        path: &str,
        mode: &str,
        text: impl Into<Vec<u8>>,
    ) -> Result<(), Failure> {
        let args = [
            "-D",
            "--owner",
            owner,
            "--mode",
            mode,
            "--",
            "/dev/stdin",
            path,
        ];
        let install = Self::command("install", args).input(text).writing(path);
        self.runner.run(&install).map(|_| ())
    }
}
