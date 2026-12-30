//! Makes an installed system's files available, and lets go of them again.

use super::fstab::Entry;
use crate::exec::{
    Failure,
    command::{Cmd, Runner},
    devices::Device,
    succeeded,
};

/// What unlocked disks are called while looking for systems.
const TEMPORARY_VOLUME: &str = "tuxsculpt-rescue";

/// How a system is mounted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::exec) enum Access {
    /// Changes nothing, not even what a filesystem repairs by itself.
    ReadOnly,
    ReadWrite,
}

/// The mounts and unlocked disks that are in use. They're let go of in the opposite order.
pub(super) struct Mounts<'a> {
    runner: &'a dyn Runner,
    folder: &'a str,
    is_mounted: bool,
    volume: Option<String>,
}

impl<'a> Mounts<'a> {
    /// Uses `folder` for the mounts. Changes nothing yet.
    pub(super) fn new(runner: &'a dyn Runner, folder: &'a str) -> Self {
        Self {
            runner,
            folder,
            is_mounted: false,
            volume: None,
        }
    }

    /// Unlocks a disk as `name`, or under a temporary name, and returns what's inside.
    pub(super) fn unlock(
        &mut self,
        device: &Device,
        name: Option<&str>,
        passphrase: &str,
        access: Access,
    ) -> Result<Device, Failure> {
        let name = name.unwrap_or(TEMPORARY_VOLUME);
        let mut args = vec!["open"];
        if access == Access::ReadOnly {
            args.push("--readonly");
        }
        args.extend(["--key-file", "-", "--", &device.path, name]);
        self.runner
            .run(&Cmd::new("cryptsetup", args).input(passphrase))?;
        self.volume = Some(name.to_owned());
        let path = format!("/dev/mapper/{name}");
        let tags = self
            .runner
            .run(&Cmd::new("blkid", ["--output", "export", "--", &path]))?;
        Ok(device.unlocked(path, &tags))
    }

    /// Mounts the root filesystem.
    pub(super) fn root(
        &mut self,
        device: &Device,
        subvolume: Option<&str>,
        access: Access,
    ) -> Result<(), Failure> {
        self.run("mkdir", &["--parents", "--", self.folder])?;
        let filesystem = device.fstype.as_deref().unwrap_or_default();
        let mut options = options(filesystem, access).to_owned();
        if let Some(subvolume) = subvolume {
            options.push_str(",subvol=");
            options.push_str(subvolume);
        }
        self.run(
            "mount",
            &["--options", &options, "--", &device.path, self.folder],
        )?;
        self.is_mounted = true;
        Ok(())
    }

    /// Mounts another part of the system. Returns whether it worked, because a damaged one is a
    /// finding, not a reason to stop.
    pub(super) fn part(
        &self,
        entry: &Entry,
        device: &Device,
        access: Access,
    ) -> Result<bool, Failure> {
        let mut options = options(&entry.filesystem, access).to_owned();
        if let Some(subvolume) = entry.subvolume() {
            options.push_str(",subvol=");
            options.push_str(subvolume);
        }
        if entry.filesystem == "vfat" {
            options.push_str(",umask=0077");
        }
        let target = format!("{}{}", self.folder, entry.path);
        succeeded(self.run(
            "mount",
            &["--options", &options, "--", &device.path, &target],
        ))
    }

    /// Unmounts and locks everything. Continues after a failure, and returns the first one.
    pub(super) fn release(&mut self) -> Result<(), Failure> {
        let mut result = Ok(());
        if std::mem::take(&mut self.is_mounted) {
            let command = Cmd::new("umount", ["--recursive", "--", self.folder]);
            result = self.runner.run(&command.must_finish()).map(|_| ());
        }
        if let Some(volume) = self.volume.take() {
            let command = Cmd::new("cryptsetup", ["close", "--", &volume]);
            result = result.and(self.runner.run(&command.must_finish()).map(|_| ()));
        }
        result
    }

    fn run(&self, program: &str, args: &[&str]) -> Result<(), Failure> {
        self.runner
            .run(&Cmd::new(program, args.iter().copied()))
            .map(|_| ())
    }
}

/// Returns the options to mount a filesystem with.
pub(in crate::exec) fn options(filesystem: &str, access: Access) -> &'static str {
    if access == Access::ReadWrite {
        return "rw";
    }
    // Without these, even a read-only mount repairs the filesystem after a crash, or fails when the
    // device is read-only too.
    match filesystem {
        "ext4" => "ro,noload",
        "xfs" | "f2fs" => "ro,norecovery",
        "btrfs" => "ro,rescue=nologreplay",
        _ => "ro",
    }
}
