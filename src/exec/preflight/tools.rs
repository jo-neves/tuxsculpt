//! The programs an install runs, and how to get the missing ones.

use std::{borrow::Cow, collections::BTreeSet, env, ffi::OsStr, fs, path::Path};

use crate::{
    catalog::Catalog,
    config::{
        storage::{Filesystem, ImageFormat, UnlockMethod},
        system::DistroName,
    },
    exec::{
        Failure,
        command::{Cmd, Runner, run_with_retries},
    },
    plan::{Action, Plan, uses_timeshift},
    resolve::Resolved,
};

/// A program, and the package that has it on each distro `tuxsculpt` may run on.
#[derive(Debug, Clone)]
pub(in crate::exec) struct Tool {
    /// Its name, or its full path when it's a file other than a program.
    pub(in crate::exec) program: Cow<'static, str>,
    arch: &'static str,
    /// Debian and Ubuntu. Empty when they have no package for it.
    debian: &'static str,
    fedora: &'static str,
    alpine: &'static str,
}

const fn tool(program: &'static str, [arch, debian, fedora, alpine]: [&'static str; 4]) -> Tool {
    Tool {
        program: Cow::Borrowed(program),
        arch,
        debian,
        fedora,
        alpine,
    }
}

const SFDISK: Tool = tool("sfdisk", ["util-linux", "fdisk", "util-linux", "sfdisk"]);
const BLKID: Tool = tool("blkid", ["util-linux", "util-linux", "util-linux", "blkid"]);
const ALWAYS: [Tool; 9] = [
    // Every command starts through it.
    tool(
        "setsid",
        ["util-linux", "util-linux", "util-linux", "util-linux-misc"],
    ),
    SFDISK,
    BLKID,
    tool("mount", ["util-linux", "mount", "util-linux", "mount"]),
    tool("umount", ["util-linux", "mount", "util-linux", "umount"]),
    tool("udevadm", ["systemd", "udev", "systemd-udev", "eudev"]),
    tool("mkfs.ext4", ["e2fsprogs"; 4]),
    tool("mkfs.fat", ["dosfstools"; 4]),
    tool("arch-chroot", ["arch-install-scripts"; 4]),
];
const PACSTRAP: Tool = tool("pacstrap", ["arch-install-scripts"; 4]);
const DEBOOTSTRAP: Tool = tool("debootstrap", ["debootstrap"; 4]);
// The keys that packages are checked with are files, so they're named by their full path.
const DEBIAN_KEYS: Tool = tool(
    "/usr/share/keyrings/debian-archive-keyring.gpg",
    [
        "debian-archive-keyring",
        "debian-archive-keyring",
        "debian-keyring",
        "debian-archive-keyring",
    ],
);
const UBUNTU_KEYS: Tool = tool(
    "/usr/share/keyrings/ubuntu-archive-keyring.gpg",
    [
        "ubuntu-keyring",
        "ubuntu-keyring",
        "ubu-keyring",
        "ubuntu-keyring",
    ],
);
const APK: Tool = tool("apk", ["apk-tools", "", "apk-tools", "apk-tools"]);
const DNF: Tool = tool("dnf5", ["dnf5"; 4]);
/// The package with Fedora's keys. Each release has its own, so the file is named in [`fedora_keys`].
const FEDORA_KEYS: Tool = tool("", ["distribution-gpg-keys"; 4]);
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
/// It combines disks.
const RAID: Tool = tool("mdadm", ["mdadm"; 4]);
const LVM: [Tool; 2] = [tool("vgcreate", ["lvm2"; 4]), tool("vgchange", ["lvm2"; 4])];
/// It adds security keys.
const ENROLL: Tool = tool(
    "systemd-cryptenroll",
    ["systemd", "systemd-cryptsetup", "systemd-udev", ""],
);
const XFS: Tool = tool("mkfs.xfs", ["xfsprogs"; 4]);
const F2FS: Tool = tool("mkfs.f2fs", ["f2fs-tools"; 4]);
/// They make a Windows partition smaller, and check that it's safe to.
const NTFS: [Tool; 2] = [
    tool(
        "ntfsresize",
        ["ntfsprogs", "ntfs-3g", "ntfsprogs", "ntfs-3g-progs"],
    ),
    tool(
        "ntfs-3g.probe",
        ["ntfs-3g", "ntfs-3g", "ntfs-3g", "ntfs-3g-progs"],
    ),
];
const CURL: Tool = tool("curl", ["curl"; 4]);
/// They unpack a base system.
const TAR: Tool = tool("tar", ["tar"; 4]);
const XZ: Tool = tool("xz", ["xz", "xz-utils", "xz", "xz"]);
/// They download and check the keys of repos that the catalog pins.
const KEYS: [Tool; 3] = [
    CURL,
    tool("gpg", ["gnupg", "gpg", "gnupg2", "gnupg"]),
    // gpg starts it. Debian and Ubuntu only recommend it.
    tool("gpg-agent", ["gnupg", "gpg-agent", "gnupg2", "gnupg"]),
];

/// Returns the file with the key that checks the packages of a Fedora `release`.
fn fedora_keys(release: &str) -> Tool {
    Tool {
        program: Cow::Owned(format!(
            "/usr/share/distribution-gpg-keys/fedora/RPM-GPG-KEY-fedora-{release}-primary"
        )),
        ..FEDORA_KEYS
    }
}

/// Returns the programs for a filesystem that not every install needs.
fn filesystem_tools(filesystem: Filesystem) -> Vec<Tool> {
    match filesystem {
        Filesystem::Btrfs => BTRFS.to_vec(),
        Filesystem::Xfs => vec![XFS],
        Filesystem::F2fs => vec![F2FS],
        Filesystem::Ext4 | Filesystem::Vfat | Filesystem::Zfs => Vec::new(),
    }
}

/// Returns every program that installing this config with `plan` runs on this computer.
pub(in crate::exec) fn required(resolved: &Resolved, plan: &Plan) -> Vec<Tool> {
    let mut tools: Vec<_> = ALWAYS.to_vec();
    match resolved.target.distro {
        DistroName::Debian => tools.extend([DEBOOTSTRAP, DEBIAN_KEYS]),
        DistroName::Ubuntu => tools.extend([DEBOOTSTRAP, UBUNTU_KEYS]),
        DistroName::Fedora => tools.extend([DNF, fedora_keys(&resolved.target.release)]),
        DistroName::Alpine => tools.push(APK),
        DistroName::Gentoo => {
            tools.extend(KEYS);
            tools.extend([TAR, XZ]);
        }
        DistroName::Arch => tools.push(PACSTRAP),
    }
    if resolved
        .config
        .encryption
        .as_ref()
        .is_some_and(|encryption| encryption.luks == Some(true))
    {
        tools.push(LUKS);
    }
    if adds_repo_with_own_key(resolved, plan) {
        tools.extend(KEYS);
    }
    for step in &plan.steps {
        match step.action {
            Action::Shrink { .. } => tools.extend(NTFS),
            Action::Raid { .. } => tools.push(RAID),
            Action::CreateVolumes { .. } => tools.extend(LVM),
            Action::Encrypt { ref unlock, .. } if unlock.contains(&UnlockMethod::Fido2) => {
                tools.push(ENROLL);
            }
            Action::Format { ref partitions, .. } => {
                let used: BTreeSet<_> = partitions
                    .iter()
                    .filter_map(|partition| partition.filesystem)
                    .collect();
                tools.extend(used.into_iter().flat_map(filesystem_tools));
            }
            Action::BuildKernel { .. } | Action::InstallRelease { .. } => tools.push(CURL),
            _ => {}
        }
    }
    if resolved.is_image() {
        tools.push(LOOP);
        let image = resolved
            .config
            .disk
            .as_ref()
            .and_then(|disk| disk.image.as_ref());
        let format = image.and_then(|image| image.format);
        if !matches!(format, None | Some(ImageFormat::Raw)) {
            tools.push(CONVERT);
        }
    }
    tools
}

/// Returns the programs that a change with `plan` runs and that aren't in any folder of `path`. The
/// system already has everything else.
pub(in crate::exec) fn missing_for_change(
    resolved: &Resolved,
    plan: &Plan,
    path: &OsStr,
) -> Vec<Tool> {
    let mut tools = Vec::new();
    if adds_repo_with_own_key(resolved, plan) {
        tools.extend(KEYS);
    }
    for step in &plan.steps {
        match &step.action {
            Action::BuildKernel { .. } | Action::InstallRelease { .. } => tools.push(CURL),
            Action::InstallBootloader { .. } => tools.extend([SFDISK, BLKID]),
            // Timeshift's settings name the disk.
            Action::Configure { section, .. }
                if section == "snapshots" && uses_timeshift(&resolved.config) =>
            {
                tools.extend([SFDISK, BLKID]);
            }
            _ => {}
        }
    }
    not_in(tools, path)
}

/// Returns whether a step adds a repo that's signed with its own key instead of the distro's.
fn adds_repo_with_own_key(resolved: &Resolved, plan: &Plan) -> bool {
    let repos = plan.steps.iter().flat_map(|step| match &step.action {
        Action::AddRepo { repo, .. } => vec![repo],
        // dnf's repos fit every release, so they stay.
        Action::PrepareUpgrade {
            distro,
            repos,
            dropped_repos,
            ..
        } if distro.uses_apt() => repos.iter().chain(dropped_repos).collect(),
        _ => Vec::new(),
    });
    let mut repos = repos.filter_map(|repo| Catalog::get().repo(repo));
    repos.any(|repo| {
        let sources = repo.sources(&resolved.target);
        sources.iter().any(|source| source.key.is_some())
    })
}

/// Returns the required programs that aren't in any folder of `path`.
pub(in crate::exec) fn missing(resolved: &Resolved, plan: &Plan, path: &OsStr) -> Vec<Tool> {
    not_in(required(resolved, plan), path)
}

/// Returns the ones of `tools` that aren't in any folder of `path`.
fn not_in(tools: Vec<Tool>, path: &OsStr) -> Vec<Tool> {
    let folders: Vec<_> = env::split_paths(path).collect();
    let is_missing = |tool: &Tool| {
        !folders
            .iter()
            .any(|folder| folder.join(tool.program.as_ref()).is_file())
    };
    tools.into_iter().filter(is_missing).collect()
}

/// The package manager of the system `tuxsculpt` runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::exec) enum HostManager {
    Pacman,
    Apt,
    Dnf,
    Apk,
}

impl HostManager {
    /// Finds it in the folders of `path`, for the system in `root`.
    pub(in crate::exec) fn find(path: &OsStr, root: &Path) -> Option<Self> {
        // Distros package each other's managers, so the system's own files come first.
        let own = [
            ("etc/alpine-release", Self::Apk),
            ("etc/arch-release", Self::Pacman),
            ("etc/fedora-release", Self::Dnf),
            ("etc/debian_version", Self::Apt),
        ]
        .into_iter()
        .find(|(file, _)| root.join(file).exists());
        if let Some((_, manager)) = own {
            return Some(manager);
        }
        [
            ("apt-get", Self::Apt),
            ("dnf", Self::Dnf),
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

    /// Returns the ones of `tools` that this system has no package for.
    pub(in crate::exec) fn unpackaged(self, tools: &[Tool]) -> Vec<Tool> {
        let is_unpackaged = |tool: &&Tool| self.package(tool).is_empty();
        tools.iter().filter(is_unpackaged).cloned().collect()
    }

    /// Returns the command that installs the packages of `tools`.
    fn install_command(self, tools: &[Tool]) -> Cmd {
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

    /// Tells the user how to install the packages of `tools`, on a live system or an installed one.
    pub(in crate::exec) fn install_advice(self, tools: &[Tool], is_live: bool) -> String {
        if self == Self::Apt && !is_live {
            // Otherwise gpg brings a program that needs a mail server since Debian 13.
            let packages: BTreeSet<_> = tools.iter().map(|tool| tool.debian).collect();
            let options = ["install", "--no-install-recommends", "--yes", "--"];
            let command = Cmd::new("apt-get", options.into_iter().chain(packages));
            return format!("Install them with \"{command}\".");
        }
        if self != Self::Pacman || is_live {
            return format!("Install them with \"{}\".", self.install_command(tools));
        }
        // Arch doesn't support partial upgrades: new packages can need newer libraries than the
        // installed ones. Without "--noconfirm", the user can review the upgrade.
        let packages: BTreeSet<_> = tools.iter().map(|tool| self.package(tool)).collect();
        let options = ["--sync", "--refresh", "--sysupgrade", "--needed", "--"];
        let command = Cmd::new("pacman", options.into_iter().chain(packages));
        format!(
            "Install them with \"{command}\". It also upgrades the whole system, because Arch doesn't support partial upgrades."
        )
    }
}

/// Installs the packages of `tools` on the system `tuxsculpt` runs on.
pub(in crate::exec) fn install(
    runner: &dyn Runner,
    manager: HostManager,
    tools: &[Tool],
) -> Result<(), Failure> {
    if manager == HostManager::Apt {
        run_with_retries(runner, &Cmd::new("apt-get", ["update"]))?;
    }
    run_with_retries(runner, &manager.install_command(tools)).map(|_| ())
}

/// Returns whether this is a live system, whose changes are lost on restart.
pub(in crate::exec) fn is_live_system() -> bool {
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
    use crate::{
        config::system::Firmware,
        exec::testing::{Recorder, dual_boot, plan_for, resolved, windows_computer},
    };

    fn names(tools: &[Tool]) -> Vec<String> {
        tools.iter().map(|tool| tool.program.to_string()).collect()
    }

    /// Returns the programs that installing `changes` needs.
    fn needed(changes: &serde_json::Value) -> Vec<Tool> {
        required(&resolved(changes), &plan_for(changes))
    }

    #[test]
    fn only_what_the_config_needs_is_required() {
        let plain = names(&needed(&json!({})));
        assert!(
            ["pacstrap", "mkfs.ext4", "setsid"]
                .iter()
                .all(|program| plain.iter().any(|name| name == program)),
            "{plain:?}"
        );
        assert!(
            !plain.iter().any(|name| name == "cryptsetup")
                && !plain.iter().any(|name| name == "qemu-img"),
            "{plain:?}"
        );
        let image = json!({
            "disk": { "target": "image", "filesystem": "btrfs", "image": { "path": "x", "size": "8G", "format": "qcow2" } },
            "encryption": { "luks": true },
        });
        let more = names(&needed(&image));
        for program in ["cryptsetup", "qemu-img", "losetup", "mkfs.btrfs"] {
            assert!(more.iter().any(|name| name == program), "{program}");
        }
    }

    #[test]
    fn several_disks_and_filesystems_need_their_own_tools() {
        let raid = json!({ "disk": {
            "raid": { "level": "raid1", "disks": ["/dev/disk/by-id/x", "/dev/disk/by-id/y"] },
        } });
        assert!(names(&needed(&raid)).contains(&"mdadm".to_owned()));
        let volumes = json!({ "disk": { "lvm": true } });
        assert!(names(&needed(&volumes)).contains(&"vgcreate".to_owned()));
        let manual = json!({ "disk": { "scheme": "manual", "partitions": [
            { "action": "create", "mount": "/boot/efi", "filesystem": "vfat", "size": "1G" },
            { "action": "create", "mount": "/", "filesystem": "ext4", "size": "20G" },
            { "action": "create", "mount": "/home", "filesystem": "xfs" },
        ] } });
        let manual = names(&needed(&manual));
        assert!(manual.contains(&"mkfs.xfs".to_owned()), "{manual:?}");
        assert!(!manual.contains(&"mdadm".to_owned()));
    }

    #[test]
    fn windows_is_only_shrunk_with_its_own_tools() {
        let hardware = windows_computer(Firmware::Uefi);
        let needs = |changes: serde_json::Value| {
            let (resolved, plan) = dual_boot(&changes, &hardware);
            names(&required(&resolved, &plan))
        };
        let shrinks = needs(json!({}));
        for program in ["ntfsresize", "ntfs-3g.probe"] {
            assert!(shrinks.iter().any(|name| name == program), "{shrinks:?}");
        }
        let no_swap =
            json!({ "dual_boot": { "linux_size": null }, "disk": { "swap": { "type": "none" } } });
        let mut hardware = hardware.clone();
        hardware.disks[0].size_bytes *= 2;
        let (resolved, plan) = dual_boot(&no_swap, &hardware);
        let keeps = names(&required(&resolved, &plan));
        assert!(!keeps.iter().any(|name| name == "ntfsresize"), "{keeps:?}");
    }

    #[test]
    fn a_downloaded_bootloader_needs_curl() {
        let needs = |distro: &str| {
            let changes = json!({ "distro": { "name": distro }, "boot": { "loader": "limine" } });
            names(&needed(&changes)).iter().any(|name| name == "curl")
        };
        assert!(needs("debian"));
        assert!(!needs("arch"));
    }

    #[test]
    fn programs_are_found_in_the_path() {
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join("sfdisk"), "").unwrap();
        let changes = json!({});
        let missing = names(&missing(
            &resolved(&changes),
            &plan_for(&changes),
            folder.path().as_os_str(),
        ));
        assert!(
            !missing.iter().any(|name| name == "sfdisk")
                && missing.iter().any(|name| name == "pacstrap")
        );
    }

    #[test]
    fn packages_are_installed_once_each() {
        let tools = needed(&json!({}));
        let runner = Recorder::default();
        install(&runner, HostManager::Pacman, &tools).unwrap();
        let line = runner.lines().concat();
        assert!(line.contains("arch-install-scripts"), "{line}");
        assert_eq!(line.matches("arch-install-scripts").count(), 1, "{line}");
        let runner = Recorder::default();
        install(&runner, HostManager::Apt, &tools).unwrap();
        assert_eq!(runner.lines()[0], "apt-get update");
        runner.find("apt-get install --yes -- ");
    }

    #[test]
    fn an_installed_arch_is_upgraded_with_its_new_tools() {
        let tools = needed(&json!({}));
        let installed = HostManager::Pacman.install_advice(&tools, false);
        assert!(
            installed.contains("\"pacman --sync --refresh --sysupgrade --needed -- ")
                && installed.contains("upgrades the whole system"),
            "{installed}"
        );
        // A live system has no room for an upgrade, and loses it on restart.
        let live = HostManager::Pacman.install_advice(&tools, true);
        assert!(!live.contains("--sysupgrade"), "{live}");
        let fedora = HostManager::Dnf.install_advice(&tools, false);
        assert!(fedora.contains("\"dnf install "), "{fedora}");
    }

    #[test]
    fn an_installed_debian_gets_no_recommended_packages() {
        let tools = needed(&json!({}));
        let advice = |is_live| HostManager::Apt.install_advice(&tools, is_live);
        let option = "apt-get install --no-install-recommends --yes -- ";
        assert!(advice(false).contains(option), "{}", advice(false));
        assert!(!advice(true).contains(option), "{}", advice(true));
    }

    #[test]
    fn debian_and_ubuntu_are_bootstrapped_with_their_own_keys() {
        for (distro, keyring) in [("debian", "debian-archive"), ("ubuntu", "ubuntu-archive")] {
            let needed = names(&needed(&json!({ "distro": { "name": distro } })));
            assert!(
                needed.iter().any(|name| name == "debootstrap"),
                "{needed:?}"
            );
            assert!(!needed.iter().any(|name| name == "pacstrap"), "{needed:?}");
            assert!(
                needed.iter().any(|name| name.contains(keyring)),
                "{needed:?}"
            );
        }
    }

    #[test]
    fn fedora_is_bootstrapped_with_dnf_and_its_keys() {
        let needed = names(&needed(&json!({ "distro": { "name": "fedora" } })));
        assert!(needed.iter().any(|name| name == "dnf5"), "{needed:?}");
        assert!(
            needed
                .iter()
                .any(|name| name.ends_with("RPM-GPG-KEY-fedora-45-primary")),
            "{needed:?}"
        );
    }

    #[test]
    fn fedora_needs_the_key_of_the_release_it_installs() {
        let changes = json!({ "distro": { "name": "fedora", "release": "44" } });
        let needed = names(&needed(&changes));
        assert!(
            needed
                .iter()
                .any(|name| name.ends_with("RPM-GPG-KEY-fedora-44-primary")),
            "{needed:?}"
        );
    }

    #[test]
    fn repos_with_their_own_key_need_curl_and_gpg() {
        let plain = names(&needed(&json!({ "distro": { "name": "debian" } })));
        assert!(!plain.iter().any(|name| name == "gpg"), "{plain:?}");
        let docker = json!({ "distro": { "name": "debian" }, "apps": { "catalog": ["docker"] } });
        let more = names(&needed(&docker));
        assert!(more.iter().any(|name| name == "gpg") && more.iter().any(|name| name == "curl"));
        // Debian's own keys sign its backports.
        let backports =
            json!({ "distro": { "name": "debian" }, "kernel": { "source": "backports" } });
        assert!(!names(&needed(&backports)).iter().any(|name| name == "gpg"));
    }

    #[test]
    fn alpine_is_bootstrapped_with_apk() {
        let needed = names(&needed(&json!({ "distro": { "name": "alpine" } })));
        assert!(needed.iter().any(|name| name == "apk"), "{needed:?}");
        assert!(!needed.iter().any(|name| name == "pacstrap"), "{needed:?}");
    }

    #[test]
    fn debian_has_no_package_for_apk() {
        let tools = needed(&json!({ "distro": { "name": "alpine" } }));
        assert_eq!(names(&HostManager::Apt.unpackaged(&tools)), ["apk"]);
        for manager in [HostManager::Pacman, HostManager::Dnf, HostManager::Apk] {
            assert_eq!(names(&manager.unpackaged(&tools)), [""; 0], "{manager:?}");
        }
    }

    #[test]
    fn a_change_to_timeshift_reads_the_disk() {
        let missing = |tool: &str| {
            let changes = json!({ "snapshots": { "tool": tool } });
            let (resolved, plan) = (resolved(&changes), plan_for(&changes));
            let mut plan = plan;
            plan.steps.retain(|step| step.id == "configure.snapshots");
            let tools = missing_for_change(&resolved, &plan, OsStr::new(""));
            tools
                .iter()
                .map(|tool| tool.program.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(missing("timeshift"), ["sfdisk", "blkid"]);
        assert_eq!(missing("none"), [""; 0]);
    }

    #[test]
    fn an_upgrade_only_checks_keys_where_repos_are_added_again() {
        for (distro, expected) in [
            ("debian", &["curl", "gpg", "gpg-agent"][..]),
            ("fedora", &[]),
        ] {
            let changes = json!({
                "distro": { "name": distro },
                "package_management": { "third_party_repos": ["docker"] },
            });
            let (resolved, mut plan) = (resolved(&changes), plan_for(&changes));
            plan.steps.truncate(1);
            plan.steps[0].action = Action::PrepareUpgrade {
                distro: resolved.target.distro,
                release: resolved.target.release.clone(),
                repos: Vec::new(),
                dropped_repos: vec!["docker".to_owned()],
            };
            let tools = missing_for_change(&resolved, &plan, OsStr::new(""));
            assert_eq!(names(&tools), expected, "{distro}");
        }
    }

    #[test]
    fn a_system_with_a_foreign_package_manager_keeps_its_own() {
        // Installing Alpine from Arch installs `apk` there, and the other way around.
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("apk"), "").unwrap();
        std::fs::write(bin.join("pacman"), "").unwrap();
        let found = || HostManager::find(bin.as_os_str(), root.path());
        assert_eq!(found(), Some(HostManager::Pacman));
        std::fs::create_dir(root.path().join("etc")).unwrap();
        std::fs::write(root.path().join("etc/alpine-release"), "3.25.1\n").unwrap();
        assert_eq!(found(), Some(HostManager::Apk));
    }

    #[test]
    fn a_system_with_apt_installed_keeps_its_own_manager() {
        for (file, expected) in [
            ("arch-release", HostManager::Pacman),
            ("fedora-release", HostManager::Dnf),
            ("debian_version", HostManager::Apt),
        ] {
            let root = tempfile::tempdir().unwrap();
            for folder in ["bin", "etc"] {
                std::fs::create_dir(root.path().join(folder)).unwrap();
            }
            let bin = root.path().join("bin");
            for program in ["apt-get", "dnf", "pacman"] {
                std::fs::write(bin.join(program), "").unwrap();
            }
            std::fs::write(root.path().join("etc").join(file), "").unwrap();
            let found = HostManager::find(bin.as_os_str(), root.path());
            assert_eq!(found, Some(expected), "{file}");
        }
    }
}
