//! The programs an install runs, and how to get the missing ones.

use std::{
    collections::BTreeSet,
    env,
    ffi::{OsStr, OsString},
    fs,
    path::PathBuf,
};

use super::{
    Failure,
    command::{Cmd, Runner, run_with_retries},
};
use crate::{
    config::storage::{Filesystem, ImageFormat},
    resolve::Resolved,
};

/// A program, and the package that has it on each distro `tuxsculpt` may run on.
#[derive(Debug)]
pub(super) struct Tool {
    pub(super) program: &'static str,
    arch: &'static str,
    /// Debian and Ubuntu.
    debian: &'static str,
    fedora: &'static str,
    alpine: &'static str,
}

const fn tool(program: &'static str, [arch, debian, fedora, alpine]: [&'static str; 4]) -> Tool {
    Tool {
        program,
        arch,
        debian,
        fedora,
        alpine,
    }
}

const ALWAYS: [Tool; 9] = [
    tool("sfdisk", ["util-linux", "fdisk", "util-linux", "sfdisk"]),
    tool("blkid", ["util-linux", "util-linux", "util-linux", "blkid"]),
    tool("mount", ["util-linux", "mount", "util-linux", "mount"]),
    tool("umount", ["util-linux", "mount", "util-linux", "umount"]),
    tool("udevadm", ["systemd", "udev", "systemd-udev", "eudev"]),
    tool("mkfs.ext4", ["e2fsprogs"; 4]),
    tool("mkfs.fat", ["dosfstools"; 4]),
    tool("pacstrap", ["arch-install-scripts"; 4]),
    tool("arch-chroot", ["arch-install-scripts"; 4]),
];
const LUKS: Tool = tool("cryptsetup", ["cryptsetup"; 4]);
const LOOP: Tool = tool("losetup", ["util-linux", "mount", "util-linux", "losetup"]);
const CONVERT: Tool = tool(
    "qemu-img",
    ["qemu-img", "qemu-utils", "qemu-img", "qemu-img"],
);
const BTRFS: [Tool; 2] = [
    tool("mkfs.btrfs", ["btrfs-progs"; 4]),
    tool("btrfs", ["btrfs-progs"; 4]),
];
const XFS: Tool = tool("mkfs.xfs", ["xfsprogs"; 4]);
const F2FS: Tool = tool("mkfs.f2fs", ["f2fs-tools"; 4]);

/// Where programs for administrators are. Some distros leave these out of a normal user's `PATH`.
const ADMIN_FOLDERS: [&str; 3] = ["/usr/local/sbin", "/usr/sbin", "/sbin"];

/// Returns where to look for programs: the folders in `PATH`, and those for administrators.
pub(super) fn search_path() -> OsString {
    with_admin_folders(&env::var_os("PATH").unwrap_or_default())
}

fn with_admin_folders(path: &OsStr) -> OsString {
    let mut folders: Vec<_> = env::split_paths(path)
        .filter(|folder| !folder.as_os_str().is_empty())
        .collect();
    for folder in ADMIN_FOLDERS.map(PathBuf::from) {
        if !folders.contains(&folder) {
            folders.push(folder);
        }
    }
    // These folders came from a list like this one, so none contains the separator.
    env::join_paths(folders).unwrap_or_else(|_| path.to_owned())
}

/// Returns every program that installing this config runs on this computer.
pub(super) fn required(resolved: &Resolved) -> Vec<&'static Tool> {
    let mut tools: Vec<_> = ALWAYS.iter().collect();
    match resolved.filesystem {
        Filesystem::Btrfs => tools.extend(&BTRFS),
        Filesystem::Xfs => tools.push(&XFS),
        Filesystem::F2fs => tools.push(&F2FS),
        Filesystem::Ext4 | Filesystem::Vfat | Filesystem::Zfs => {}
    }
    if resolved
        .config
        .encryption
        .as_ref()
        .is_some_and(|encryption| encryption.luks == Some(true))
    {
        tools.push(&LUKS);
    }
    if resolved.is_image() {
        tools.push(&LOOP);
        let image = resolved
            .config
            .disk
            .as_ref()
            .and_then(|disk| disk.image.as_ref());
        let format = image.and_then(|image| image.format);
        if !matches!(format, None | Some(ImageFormat::Raw)) {
            tools.push(&CONVERT);
        }
    }
    tools
}

/// Returns the required programs that aren't in any folder of `path`.
pub(super) fn missing(resolved: &Resolved, path: &OsStr) -> Vec<&'static Tool> {
    let folders: Vec<_> = env::split_paths(path).collect();
    let is_missing = |tool: &&Tool| {
        !folders
            .iter()
            .any(|folder| folder.join(tool.program).is_file())
    };
    required(resolved).into_iter().filter(is_missing).collect()
}

/// The package manager of the system `tuxsculpt` runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HostManager {
    Pacman,
    Apt,
    Dnf,
    Apk,
}

impl HostManager {
    /// Finds it in the folders of `path`.
    pub(super) fn find(path: &OsStr) -> Option<Self> {
        // pacman is last, because other distros package it to install Arch.
        [
            ("apt-get", Self::Apt),
            ("dnf", Self::Dnf),
            ("apk", Self::Apk),
            ("pacman", Self::Pacman),
        ]
        .into_iter()
        .find(|(program, _)| env::split_paths(path).any(|folder| folder.join(program).is_file()))
        .map(|(_, manager)| manager)
    }

    fn package(self, tool: &Tool) -> &'static str {
        match self {
            Self::Pacman => tool.arch,
            Self::Apt => tool.debian,
            Self::Dnf => tool.fedora,
            Self::Apk => tool.alpine,
        }
    }

    /// Returns the command that installs the packages of `tools`.
    pub(super) fn install_command(self, tools: &[&Tool]) -> Cmd {
        let packages: BTreeSet<_> = tools.iter().map(|tool| self.package(tool)).collect();
        let (program, options): (_, &[&str]) = match self {
            Self::Pacman => (
                "pacman",
                &["--sync", "--refresh", "--needed", "--noconfirm", "--"],
            ),
            Self::Apt => ("apt-get", &["install", "--yes", "--"]),
            Self::Dnf => ("dnf", &["install", "--assumeyes", "--"]),
            Self::Apk => ("apk", &["add", "--"]),
        };
        Cmd::new(program, options.iter().copied().chain(packages))
    }
}

/// Installs the packages of `tools` on the system `tuxsculpt` runs on.
pub(super) fn install(
    runner: &dyn Runner,
    manager: HostManager,
    tools: &[&Tool],
) -> Result<(), Failure> {
    if manager == HostManager::Apt {
        run_with_retries(runner, &Cmd::new("apt-get", ["update"]))?;
    }
    run_with_retries(runner, &manager.install_command(tools)).map(|_| ())
}

/// Returns whether this is a live system, whose changes are lost on restart.
pub(super) fn is_live_system() -> bool {
    let mounts = fs::read_to_string("/proc/mounts").unwrap_or_default();
    mounts.lines().any(|line| {
        let mut fields = line.split(' ').skip(1);
        fields.next() == Some("/")
            && matches!(
                fields.next(),
                Some("overlay" | "squashfs" | "tmpfs" | "ramfs")
            )
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::exec::testing::{Recorder, resolved};

    fn names(tools: &[&Tool]) -> Vec<&'static str> {
        tools.iter().map(|tool| tool.program).collect()
    }

    #[test]
    fn programs_for_administrators_are_found_without_them_in_path() {
        assert_eq!(
            with_admin_folders(OsStr::new("/usr/bin:/usr/sbin")),
            "/usr/bin:/usr/sbin:/usr/local/sbin:/sbin"
        );
        assert_eq!(
            with_admin_folders(OsStr::new("")),
            "/usr/local/sbin:/usr/sbin:/sbin"
        );
    }

    #[test]
    fn only_what_the_config_needs_is_required() {
        let plain = names(&required(&resolved(&json!({}))));
        assert!(
            plain.contains(&"pacstrap") && plain.contains(&"mkfs.ext4"),
            "{plain:?}"
        );
        assert!(
            !plain.contains(&"cryptsetup") && !plain.contains(&"qemu-img"),
            "{plain:?}"
        );
        let image = json!({
            "disk": { "target": "image", "filesystem": "btrfs", "image": { "path": "x", "size": "8G", "format": "qcow2" } },
            "encryption": { "luks": true },
        });
        let more = names(&required(&resolved(&image)));
        for program in ["cryptsetup", "qemu-img", "losetup", "mkfs.btrfs"] {
            assert!(more.contains(&program), "{program}");
        }
    }

    #[test]
    fn programs_are_found_in_the_path() {
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join("sfdisk"), "").unwrap();
        let resolved = resolved(&json!({}));
        let missing = names(&missing(&resolved, folder.path().as_os_str()));
        assert!(!missing.contains(&"sfdisk") && missing.contains(&"pacstrap"));
    }

    #[test]
    fn packages_are_installed_once_each() {
        let resolved = resolved(&json!({}));
        let runner = Recorder::default();
        install(&runner, HostManager::Pacman, &required(&resolved)).unwrap();
        let line = runner.lines().concat();
        assert!(line.contains("arch-install-scripts"), "{line}");
        assert_eq!(line.matches("arch-install-scripts").count(), 1, "{line}");
        let runner = Recorder::default();
        install(&runner, HostManager::Apt, &required(&resolved)).unwrap();
        assert_eq!(runner.lines()[0], "apt-get update");
        runner.find("apt-get install --yes -- ");
    }
}
