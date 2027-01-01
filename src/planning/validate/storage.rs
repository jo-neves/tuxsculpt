//! Disks, encryption and dual-boot.

use std::{
    ffi::OsStr,
    fs,
    path::{Component, Path, PathBuf},
};

use super::{Checker, is_partition};
use crate::{
    config::{
        storage::{
            Clock, Disk, DiskScheme, DualBoot, Encryption, Filesystem, HomeEncryption, OtherSystem,
            PartitionAction, Raid, RaidBackend, RaidDisks, RaidLevel, Subvolume, SwapKind,
            UnlockMethod,
        },
        system::{Bootloader, Firmware, SnapshotTool},
        text::{AbsolutePath, DevicePath, DiskTarget, Size},
    },
    detect::{self, Hardware, Host},
    diagnostic::Diagnostic,
    text::size,
};

const GB: u64 = 1_000_000_000;

/// Returns why a folder can't stay when the system is replaced, if there's a reason.
fn never_kept(path: &str) -> Option<&'static str> {
    const REPLACED: [&str; 19] = [
        "/bin",
        "/boot",
        "/dev",
        "/efi",
        "/etc",
        "/lib",
        "/lib64",
        "/proc",
        "/run",
        "/sbin",
        "/sys",
        "/tmp",
        "/usr",
        "/.snapshots",
        // What's installed, which has to match the new system.
        "/var/lib/apt",
        "/var/lib/dpkg",
        "/var/lib/pacman",
        "/var/lib/rpm",
        "/var/lib/tuxsculpt",
    ];
    let path = path.trim_end_matches('/');
    if matches!(path, "" | "/var" | "/var/lib") {
        return Some("it's a part of the system that's replaced");
    }
    let is_replaced = REPLACED
        .iter()
        .any(|folder| Path::new(path).starts_with(folder));
    is_replaced.then_some("it belongs to the system that's replaced")
}

/// Returns the folder that `path` means. A slash at its end makes no difference.
pub(super) fn folder(path: &str) -> &str {
    let folder = path.trim_end_matches('/');
    if folder.is_empty() { "/" } else { folder }
}

const SERVER_GB: u64 = 8;
const DESKTOP_GB: u64 = 25;

impl Checker<'_> {
    /// `detected` is the computer tuxsculpt runs on, even when the config is for another one.
    pub(super) fn storage(&mut self, detected: Option<&Hardware>) {
        let Some(disk) = &self.config.disk else {
            return;
        };
        self.target(disk, detected);
        self.size(disk);
        self.filesystem(disk);
        self.raid(disk);
        self.layout(disk);
        self.dual_boot(disk);
        self.kept_folders(disk);
    }

    /// Checks that the folders in `keep` can stay, and that something looked for them.
    fn kept_folders(&mut self, disk: &Disk) {
        const PATH: &str = "disk.keep";
        let kept = disk.kept();
        if kept.is_empty() {
            return;
        }
        for (index, path) in kept.iter().enumerate() {
            if let Some(reason) = never_kept(path.as_str()) {
                let message = format!("{} can't be kept, because {reason}.", path.as_str());
                self.report(
                    Diagnostic::error("folder_not_kept", &format!("{PATH}[{index}]"), message)
                        .fix("Only keep folders with your own files, such as /home."),
                );
            }
        }
        if self.resolved.is_image() || disk.raid.is_some() || disk.scheme != Some(DiskScheme::Auto)
        {
            self.report(
                Diagnostic::error(
                    "keep_needs_auto_layout",
                    PATH,
                    "Folders can only be kept when a single disk is reinstalled with the \"auto\" layout."
                        .to_owned(),
                )
                .fix("Remove \"keep\". With \"scheme\" set to \"manual\", mark the partition as \"keep\" instead."),
            );
            return;
        }
        let hardware = self.resolved.hardware.as_ref();
        let Some(folders) = hardware.and_then(|hardware| hardware.folders.clone()) else {
            self.report(
                Diagnostic::error(
                    "kept_folders_unknown",
                    PATH,
                    "tuxsculpt couldn't look for the folders to keep.".to_owned(),
                )
                .fix("Run the same command with sudo on the computer to reinstall, from a Linux live system."),
            );
            return;
        };
        // It can also be the folder of 1 user.
        let is_home = |path: &AbsolutePath| {
            let (path, home) = (Path::new(path.as_str()), Path::new("/home"));
            home.starts_with(path) || path.starts_with(home)
        };
        if self.config.dotfiles.is_some() && kept.iter().any(is_home) {
            let message = "Dotfiles replace the files with the same names in the kept /home.";
            self.report(
                Diagnostic::warning("dotfiles_replace_files", "dotfiles", message.to_owned())
                    .fix("To keep your own versions, remove \"dotfiles\"."),
            );
        }
        let encryption = self.config.encryption.as_ref();
        let is_encrypted = encryption.is_some_and(|encryption| encryption.luks == Some(true));
        for folder in &folders {
            let path = &folder.path;
            if folder.encrypted && !is_encrypted {
                self.report(super::partitions::kept_is_encrypted(PATH));
            }
            if is_encrypted && !folder.encrypted {
                let message = format!("{path} isn't encrypted, and keeping it can't change that.");
                let problem = if folder.with_system {
                    // The new system goes on the same partition.
                    Diagnostic::error("kept_not_encrypted", PATH, message)
                        .fix("Remove \"encryption\", or copy your files to another disk and reinstall without \"keep\".")
                } else {
                    Diagnostic::warning("kept_not_encrypted", PATH, message)
                        .fix("To encrypt it, copy your files to another disk and reinstall without \"keep\".")
                };
                self.report(problem);
            }
            if folder.with_system && folder.filesystem != self.resolved.filesystem {
                let message = format!(
                    "{path} is on the same {} partition as the old system, so the new one has to use that too.",
                    folder.filesystem.driver()
                );
                self.report(
                    Diagnostic::error("other_filesystem", "disk.filesystem", message).fix(format!(
                        "Set \"filesystem\" to \"{}\".",
                        folder.filesystem.driver()
                    )),
                );
            }
            let has_other_mount = |subvolume: &&Subvolume| {
                Some(subvolume.name.trim_matches('/')) == folder.subvolume.as_deref()
                    && subvolume.mount.as_str() != path
            };
            if folder.with_system
                && disk
                    .subvolumes
                    .iter()
                    .flatten()
                    .any(|found| has_other_mount(&found))
            {
                let name = folder.subvolume.clone().unwrap_or_default();
                let message =
                    format!("The subvolume \"{name}\" already has {path}, which is kept.");
                self.report(
                    Diagnostic::error("duplicate_subvolume", "disk.subvolumes", message)
                        .fix("Give the new subvolume another name."),
                );
            }
        }
    }

    fn target(&mut self, disk: &Disk, detected: Option<&Hardware>) {
        const PATH: &str = "disk.target";
        if self.resolved.is_image() {
            let image = disk.image.as_ref();
            self.require(
                image.is_some_and(|image| image.path.is_some()),
                "disk.image.path",
                "A disk image needs a file to write to.",
                "Set \"path\", like \"system.qcow2\".",
            );
            self.require(
                image.is_some_and(|image| image.size.is_some()),
                "disk.image.size",
                "A disk image needs a size.",
                "Set \"size\", like \"20G\".",
            );
            let path = image.and_then(|image| image.path.as_deref());
            if path.is_some_and(|path| !can_be_image(path)) {
                self.report(
                    Diagnostic::error(
                        "image_is_not_a_file",
                        "disk.image.path",
                        "A disk image can only be written to a file, not to a device or folder."
                            .to_owned(),
                    )
                    .fix("Use a file, like \"system.qcow2\". To install to a disk, set \"disk.target\" to it."),
                );
            }
            return;
        }
        let Some(target) = &disk.target else {
            return;
        };
        let target = target.as_str();
        if is_partition(target, detected) {
            self.report(
                Diagnostic::error(
                    "target_is_a_partition",
                    PATH,
                    format!("{target} is a partition, not a whole disk."),
                )
                .fix("Use the disk it's on. To install on certain partitions, set \"scheme\" to \"manual\"."),
            );
            return;
        }
        let found = detected.and_then(|hardware| hardware.disk(target));
        let is_stable = ["/dev/disk/", "/dev/mapper/", detect::PORTABLE_NAMES]
            .iter()
            .any(|prefix| target.starts_with(prefix));
        // The disk inside these Macs is always the first one.
        if !is_stable && !self.resolved.is_apple_silicon() {
            let stable = found
                .and_then(|disk| disk.ids.first())
                .map_or("a name from \"/dev/disk/by-id/\"".to_owned(), |id| {
                    format!("\"{id}\"")
                });
            self.report(
                Diagnostic::warning(
                    "unstable_disk_name",
                    PATH,
                    format!("{target} can name a different disk after a restart."),
                )
                .fix(format!("Use {stable}.")),
            );
        }
        if detected.is_some() && found.is_none() {
            self.report(
                Diagnostic::warning(
                    "disk_not_found",
                    PATH,
                    format!("{target} isn't in this computer, so hardware checks were skipped."),
                )
                .fix("If you're installing on this computer, run \"tuxsculpt detect\" to list its disks."),
            );
        }
        let erases_disk = disk.scheme == Some(DiskScheme::Auto) && disk.raid.is_none();
        if erases_disk && self.target_disk().is_some_and(detect::Disk::is_in_use) {
            self.in_use(target, PATH);
        }
    }

    fn size(&mut self, disk: &Disk) {
        let image_size = disk.image.as_ref().and_then(|image| image.size.as_ref());
        let linux_size = self
            .config
            .dual_boot
            .as_ref()
            .and_then(|dual_boot| dual_boot.linux_size.as_ref());
        let (available, path) = if self.resolved.is_image() {
            (image_size.map(Size::bytes), "disk.image.size")
        } else if linux_size.is_some() {
            (linux_size.map(Size::bytes), "dual_boot.linux_size")
        // Asahi's installer makes room by itself.
        } else if disk.scheme == Some(DiskScheme::DualBoot) && !self.resolved.is_apple_silicon() {
            let free = self.target_disk().map(|disk| {
                let used: u64 = disk
                    .partitions
                    .iter()
                    .map(|partition| partition.size_bytes)
                    .sum();
                disk.size_bytes.saturating_sub(used)
            });
            (free, "dual_boot.linux_size")
        } else if let Some(raid) = &disk.raid {
            (self.array_size(raid), "disk.raid.disks")
        } else {
            (
                self.target_disk().map(|disk| disk.size_bytes),
                "disk.target",
            )
        };
        // The room of a kept partition isn't free.
        let kept = self.resolved.hardware.as_ref();
        let kept = kept.filter(|_| !disk.kept().is_empty());
        let folders = kept.and_then(|hardware| hardware.folders.as_ref());
        let kept_bytes: u64 = folders
            .into_iter()
            .flatten()
            .filter(|folder| !folder.with_system)
            .filter_map(|folder| {
                self.target_disk()?
                    .partitions
                    .iter()
                    .find(|found| found.is_at(&folder.device))
            })
            .map(|partition| partition.size_bytes)
            .sum();
        let available = available.map(|bytes| bytes.saturating_sub(kept_bytes));
        let kernel = self.config.kernel.as_ref();
        let compiled = kernel.filter(|kernel| kernel.is_from_source());
        let mut needed = if self.has_desktop() {
            DESKTOP_GB
        } else {
            SERVER_GB
        };
        if let Some(kernel) = compiled {
            needed += kernel.base().build_gigabytes();
        }
        // The sizes above include the boot partitions, but not swap, which can be large.
        let swap = self.resolved.swap_size().map_or(0, |size| size.bytes());
        let needed_bytes = (needed * GB).saturating_add(swap);
        if available.is_some_and(|bytes| bytes < needed_bytes) {
            let (needed, swap) = (needed_bytes.div_ceil(GB), swap.div_ceil(GB));
            self.report(
                Diagnostic::error(
                    "disk_too_small",
                    path,
                    if swap == 0 {
                        format!("This system needs at least {needed} GB.")
                    } else {
                        format!("This system needs at least {needed} GB, {swap} GB of it for swap.")
                    },
                )
                .fix(if path == "dual_boot.linux_size" {
                    format!(
                        "Set it to \"{needed}G\" or more, to make room next to the other system."
                    )
                } else if swap > 0 {
                    "Use more space, set a smaller \"disk.swap.size\", or install less.".to_owned()
                } else {
                    "Use more space, or install less.".to_owned()
                }),
            );
        }
    }

    /// Returns how much fits on an array. Each disk only gives as much as the smallest one has.
    fn array_size(&self, raid: &Raid) -> Option<u64> {
        let disks = raid.disks.as_ref()?.as_slice();
        let sizes = disks
            .iter()
            .map(|disk| Some(self.known_disk(disk.as_str())?.size_bytes));
        let smallest = sizes.collect::<Option<Vec<_>>>()?.into_iter().min()?;
        let count = disks.len() as u64;
        let filled = match raid.level? {
            RaidLevel::Raid0 => count,
            RaidLevel::Raid1 => 1,
            RaidLevel::Raid10 => count / 2,
        };
        Some(smallest.saturating_mul(filled))
    }

    /// Checks that each subvolume has its own name and place.
    fn subvolumes(&mut self, subvolumes: &[Subvolume]) {
        let name = |subvolume: &Subvolume| subvolume.name.trim_matches('/').to_owned();
        let mount = |subvolume: &Subvolume| folder(subvolume.mount.as_str()).to_owned();
        for (index, subvolume) in subvolumes.iter().enumerate() {
            let earlier = &subvolumes[..index];
            let path = format!("disk.subvolumes[{index}]");
            if earlier.iter().any(|other| name(other) == name(subvolume)) {
                self.report(
                    Diagnostic::error(
                        "duplicate_subvolume",
                        &format!("{path}.name"),
                        format!("2 subvolumes are named \"{}\".", name(subvolume)),
                    )
                    .fix("Give each subvolume its own name."),
                );
            }
            if earlier.iter().any(|other| mount(other) == mount(subvolume)) {
                self.report(
                    Diagnostic::error(
                        "duplicate_mount",
                        &format!("{path}.mount"),
                        format!("2 subvolumes use \"{}\".", mount(subvolume)),
                    )
                    .fix("Give each subvolume its own \"mount\"."),
                );
            }
        }
    }

    fn filesystem(&mut self, disk: &Disk) {
        let filesystem = self.resolved.filesystem;
        let field = filesystem_field(disk);
        if filesystem == Filesystem::Vfat {
            self.report(
                Diagnostic::error(
                    "unusable_filesystem",
                    &field,
                    "Linux can't run from a FAT filesystem.".to_owned(),
                )
                .fix("Use \"ext4\" or \"btrfs\"."),
            );
        }
        if disk.subvolumes.is_some() && filesystem != Filesystem::Btrfs {
            self.report(
                Diagnostic::error(
                    "needs_btrfs",
                    "disk.subvolumes",
                    "Only btrfs has subvolumes.".to_owned(),
                )
                .fix(format!(
                    "Set \"{field}\" to \"btrfs\", or remove \"subvolumes\"."
                )),
            );
        }
        self.subvolumes(disk.subvolumes.as_deref().unwrap_or_default());
        let tool = self
            .config
            .snapshots
            .as_ref()
            .and_then(|snapshots| snapshots.tool);
        if tool == Some(SnapshotTool::Snapper) && filesystem != Filesystem::Btrfs {
            self.report(
                Diagnostic::error(
                    "needs_btrfs",
                    "snapshots.tool",
                    "Snapper needs btrfs.".to_owned(),
                )
                .fix(format!(
                    "Set \"{field}\" to \"btrfs\", or \"tool\" to \"timeshift\"."
                )),
            );
        }
    }

    fn raid(&mut self, disk: &Disk) {
        let Some(raid) = &disk.raid else {
            return;
        };
        if matches!(disk.scheme, Some(DiskScheme::DualBoot | DiskScheme::Manual)) {
            self.report(
                Diagnostic::error(
                    "raid_uses_whole_disks",
                    "disk.raid",
                    "RAID uses whole disks, so nothing else on them can be kept.".to_owned(),
                )
                .fix("Set \"scheme\" to \"auto\" to erase the disks, or remove \"raid\"."),
            );
        }
        self.require(
            raid.level.is_some(),
            "disk.raid.level",
            "RAID needs a level.",
            "Set \"level\" to \"raid0\", \"raid1\", or \"raid10\".",
        );
        self.require(
            raid.disks.is_some(),
            "disk.raid.disks",
            "RAID needs its list of disks.",
            "List every disk in \"disks\", including the target.",
        );
        let has_native_raid = matches!(
            self.resolved.filesystem,
            Filesystem::Btrfs | Filesystem::Zfs
        );
        if raid.backend == Some(RaidBackend::Native) && !has_native_raid {
            self.report(
                Diagnostic::error(
                    "no_native_raid",
                    "disk.raid.backend",
                    "Only btrfs and ZFS have their own RAID.".to_owned(),
                )
                .fix("Set \"backend\" to \"mdadm\", or \"filesystem\" to \"btrfs\"."),
            );
        }
        self.raid_limits(disk, raid);
        self.raid_disks(raid, disk.scheme == Some(DiskScheme::Auto));
        let target = disk.target.as_ref().map(DiskTarget::as_str);
        let includes_target = raid.disks.as_ref().is_none_or(|disks| {
            disks
                .as_slice()
                .iter()
                .any(|disk| target.is_some_and(|target| self.is_same_disk(disk.as_str(), target)))
        });
        if !includes_target {
            self.report(
                Diagnostic::error(
                    "target_not_in_raid",
                    "disk.raid.disks",
                    "The target disk isn't in the list of RAID disks.".to_owned(),
                )
                .fix("Add the disk in \"disk.target\" to \"disks\"."),
            );
        }
    }

    /// Checks what can't be combined with RAID, and says what it doesn't protect from.
    fn raid_limits(&mut self, disk: &Disk, raid: &Raid) {
        const PATH: &str = "disk.raid.backend";
        const USE_MDADM: &str = "Set \"backend\" to \"mdadm\".";
        let resolved = self.resolved;
        if resolved.target.firmware == Firmware::Bios && resolved.loader != Bootloader::Grub {
            self.report(
                Diagnostic::error(
                    "raid_needs_grub",
                    "boot.loader",
                    "On computers without UEFI, only GRUB can start from RAID.".to_owned(),
                )
                .fix("Set \"loader\" to \"grub\"."),
            );
        }
        if raid.level == Some(RaidLevel::Raid0) {
            self.report(
                Diagnostic::warning(
                    "raid0_has_no_copy",
                    "disk.raid.level",
                    "RAID 0 has no copy of your files. If any of its disks fails, you lose everything."
                        .to_owned(),
                )
                .fix("Use \"raid1\" or \"raid10\" to keep working when a disk fails."),
            );
        }
        if raid.backend != Some(RaidBackend::Native) || resolved.filesystem != Filesystem::Btrfs {
            return;
        }
        let encryption = self.config.encryption.as_ref();
        if encryption.is_some_and(|encryption| encryption.luks == Some(true)) {
            self.report(
                Diagnostic::error(
                    "native_raid_not_encrypted",
                    PATH,
                    "tuxsculpt can't encrypt disks that btrfs combines itself.".to_owned(),
                )
                .fix(USE_MDADM),
            );
        }
        let swap = disk.swap.as_ref().and_then(|swap| swap.kind);
        if swap == Some(SwapKind::File) {
            self.report(
                Diagnostic::error(
                    "swap_file_on_native_raid",
                    "disk.swap.type",
                    "btrfs can't have a swap file on several disks.".to_owned(),
                )
                .fix("Set \"type\" to \"partition\" or \"zram\", or the RAID \"backend\" to \"mdadm\"."),
            );
        }
        if raid.level != Some(RaidLevel::Raid0) {
            self.report(
                Diagnostic::warning(
                    "native_raid_needs_every_disk",
                    PATH,
                    "With btrfs' own RAID, your files survive a failed disk, but the system doesn't start without it."
                        .to_owned(),
                )
                .fix("Set \"backend\" to \"mdadm\" to start with a disk missing."),
            );
        }
    }

    /// Checks that the members are different whole disks that can be erased.
    fn raid_disks(&mut self, raid: &Raid, erases_disks: bool) {
        let members: Vec<_> = raid
            .disks
            .iter()
            .flat_map(RaidDisks::as_slice)
            .map(DevicePath::as_str)
            .collect();
        for (index, &member) in members.iter().enumerate() {
            let path = format!("disk.raid.disks[{index}]");
            if is_partition(member, self.resolved.hardware.as_ref()) {
                self.report(
                    Diagnostic::error(
                        "raid_disk_is_a_partition",
                        &path,
                        format!("{member} is a partition, not a whole disk."),
                    )
                    .fix("Use the disk it's on."),
                );
                continue;
            }
            let known = self.known_disk(member);
            if self.resolved.hardware.is_some() && known.is_none() {
                self.report(
                    Diagnostic::error(
                        "raid_disk_not_found",
                        &path,
                        format!("{member} isn't in this computer."),
                    )
                    .fix("Run \"tuxsculpt detect\" to list its disks."),
                );
                continue;
            }
            let is_repeated = members[..index]
                .iter()
                .any(|other| self.is_same_disk(member, other));
            if is_repeated {
                self.report(
                    Diagnostic::error(
                        "duplicate_disk",
                        &path,
                        format!("{member} is another name for a disk that's already listed."),
                    )
                    .fix("List each disk once."),
                );
            }
            if erases_disks && known.is_some_and(detect::Disk::is_in_use) {
                self.in_use(member, &path);
            }
        }
    }

    fn dual_boot(&mut self, disk: &Disk) {
        let Some(dual_boot) = &self.config.dual_boot else {
            self.require(
                disk.scheme != Some(DiskScheme::DualBoot),
                "dual_boot.system",
                "The dual-boot layout needs the system to keep.",
                "Set \"system\" to \"windows\" or \"macos\".",
            );
            return;
        };
        self.require(
            dual_boot.system.is_some(),
            "dual_boot.system",
            "Dual-boot needs the system to keep.",
            "Set \"system\" to \"windows\" or \"macos\".",
        );
        if disk.scheme == Some(DiskScheme::Auto) {
            self.report(
                Diagnostic::error(
                    "would_erase_other_system",
                    "disk.scheme",
                    "\"auto\" uses the whole disk, so it would erase the system you want to keep."
                        .to_owned(),
                )
                .fix("Set \"scheme\" to \"dual-boot\"."),
            );
        }
        let has_bitlocker = self.target_disk().is_some_and(|disk| {
            disk.partitions
                .iter()
                .any(|partition| partition.filesystem.as_deref() == Some("BitLocker"))
        });
        // Windows can shrink its own partition anyway.
        if dual_boot.system == Some(OtherSystem::Windows)
            && dual_boot.linux_size.is_some()
            && has_bitlocker
            && !self.runs_on(Host::Windows)
        {
            self.report(
                Diagnostic::error(
                    "bitlocker",
                    "dual_boot.linux_size",
                    "Windows is encrypted with BitLocker, so Linux can't make room on its partition.".to_owned(),
                )
                .fix("Run \"tuxsculpt prepare-dualboot\" in Windows, then remove \"linux_size\"."),
            );
        }
        if dual_boot.system == Some(OtherSystem::Windows) {
            self.windows_changes(dual_boot, has_bitlocker);
        }
        // Asahi's installer makes room by itself, and adds an EFI partition for Linux.
        if disk.scheme == Some(DiskScheme::DualBoot)
            && !self.resolved.is_apple_silicon()
            && let Some(target) = self.target_disk()
        {
            self.shared_disk(dual_boot, target);
        }
    }

    /// Warns about what changes for Windows.
    fn windows_changes(&mut self, dual_boot: &DualBoot, has_bitlocker: bool) {
        if has_bitlocker && (dual_boot.linux_size.is_none() || self.runs_on(Host::Windows)) {
            self.report(
                Diagnostic::warning(
                    "bitlocker",
                    "dual_boot.system",
                    "Windows is encrypted with BitLocker, and may ask for its recovery key after the bootloader changes.".to_owned(),
                )
                .fix("Find the recovery key before you install. It's usually in your Microsoft account."),
            );
        }
        if dual_boot.clock != Some(Clock::Local) {
            self.report(
                Diagnostic::warning(
                    "windows_clock",
                    "dual_boot.clock",
                    "Linux sets the computer's clock to UTC, but Windows reads it as local time, so Windows can show the wrong time.".to_owned(),
                )
                .fix(r#"Set "clock" to "local", or run this in Windows as an administrator: reg add HKLM\SYSTEM\CurrentControlSet\Control\TimeZoneInformation /v RealTimeIsUniversal /t REG_DWORD /d 1 /f"#),
            );
        }
    }

    /// Checks that the disk has what the dual-boot layout uses.
    fn shared_disk(&mut self, dual_boot: &DualBoot, target: &detect::Disk) {
        const PATH: &str = "dual_boot.linux_size";
        let has_fat = target
            .partitions
            .iter()
            .any(|partition| partition.filesystem.as_deref() == Some("vfat"));
        if self.resolved.target.firmware == Firmware::Uefi && !has_fat {
            self.report(
                Diagnostic::error(
                    "no_efi_partition",
                    "disk.target",
                    "Dual-boot shares the other system's EFI partition, and this disk has none."
                        .to_owned(),
                )
                .fix("Use the disk that the other system starts from."),
            );
        }
        let live = self.resolved.hardware.as_ref();
        if self.resolved.target.firmware == Firmware::Uefi
            && live.is_some_and(|live| live.firmware == Firmware::Bios)
        {
            self.report(
                Diagnostic::error(
                    "other_firmware",
                    "boot.firmware",
                    "The live system started with BIOS, so it can't add Linux to the computer's UEFI boot menu.".to_owned(),
                )
                .fix("Start the live system in UEFI mode, and try again."),
            );
        }
        if dual_boot.system == Some(OtherSystem::Macos) {
            self.space_next_to_macos(dual_boot, target);
            return;
        }
        let largest = target.largest_partition();
        let shrinks_mounted =
            dual_boot.linux_size.is_some() && largest.is_some_and(|partition| partition.mounted);
        if target.is_in_use() && !shrinks_mounted {
            self.in_use(&target.path, "disk.target");
        }
        let Some(wanted) = dual_boot.linux_size.as_ref().map(Size::bytes) else {
            return;
        };
        // BitLocker has its own error.
        let other = largest
            .and_then(|partition| partition.filesystem.as_deref())
            .filter(|filesystem| !matches!(*filesystem, "ntfs" | "BitLocker"));
        if let Some(filesystem) = other {
            self.report(
                Diagnostic::error(
                    "cannot_shrink",
                    PATH,
                    format!("The disk's largest partition has {filesystem}, and only Windows partitions can be made smaller."),
                )
                .fix("Make room on the disk yourself, then remove \"linux_size\"."),
            );
            return;
        }
        self.space_in(largest, wanted);
        if let Some(partition) = largest.filter(|partition| partition.mounted) {
            self.in_use(&partition.path, PATH);
        }
    }

    /// Returns whether the config is checked in `host`, on the computer that it's for.
    fn runs_on(&self, host: Host) -> bool {
        let hardware = self.resolved.hardware.as_ref();
        hardware.is_some_and(|hardware| hardware.host == Some(host))
    }

    /// Checks that the other system's partition can give `wanted` bytes.
    fn space_in(&mut self, largest: Option<&detect::Partition>, wanted: u64) {
        let spare = largest.map_or(0, |partition| {
            let used = partition.used_bytes.unwrap_or_default();
            partition.size_bytes.saturating_sub(used)
        });
        if wanted < spare {
            return;
        }
        self.report(
            Diagnostic::error(
                "cannot_shrink",
                "dual_boot.linux_size",
                format!(
                    "The disk's largest partition only has {} to spare.",
                    size(spare)
                ),
            )
            .fix("Use a smaller size. If the disk already has free space, remove \"linux_size\"."),
        );
    }

    /// Checks that macOS already made room. Nothing in Linux can shrink its partition safely.
    fn space_next_to_macos(&mut self, dual_boot: &DualBoot, target: &detect::Disk) {
        if target.is_in_use() {
            self.in_use(&target.path, "disk.target");
        }
        let missing = dual_boot
            .linux_size
            .as_ref()
            .map(|wanted| wanted.bytes().saturating_sub(target.free_bytes()))
            .filter(|missing| *missing > 0);
        let Some(missing) = missing else {
            return;
        };
        if self.runs_on(Host::Macos) {
            self.space_in(target.macos(), missing);
            return;
        }
        let fix = target.macos().map_or_else(
            || "Make room on the disk in macOS, with Disk Utility.".to_owned(),
            |macos| shrink_macos(macos, missing),
        );
        self.report(
            Diagnostic::error(
                "macos_needs_shrinking",
                "dual_boot.linux_size",
                format!(
                    "The disk has {} of free space, and only macOS can make its own partition smaller.",
                    size(target.free_bytes())
                ),
            )
            .fix(fix),
        );
    }

    pub(super) fn encryption(&mut self) {
        let Some(encryption) = &self.config.encryption else {
            return;
        };
        let methods = encryption.unlock.as_deref().unwrap_or_default();
        if !methods.is_empty() && encryption.luks != Some(true) {
            self.report(
                Diagnostic::error(
                    "needs_encryption",
                    "encryption.unlock",
                    "There's nothing to unlock, because the disk isn't encrypted.".to_owned(),
                )
                .fix("Set \"luks\" to true, or remove \"unlock\"."),
            );
        }
        if encryption.luks == Some(true) {
            if encryption.unlock.is_some() && methods.is_empty() {
                self.report(
                    Diagnostic::error(
                        "no_unlock_method",
                        "encryption.unlock",
                        "Nothing could unlock the disk, because the list is empty.".to_owned(),
                    )
                    .fix("Add \"passphrase\", or remove \"unlock\" to use one."),
                );
            }
        } else {
            self.unused_encryption(encryption);
        }
        self.require(
            !methods.contains(&UnlockMethod::Keyfile) || encryption.keyfile.is_some(),
            "encryption.keyfile",
            "Unlocking with a keyfile needs the file.",
            "Set \"keyfile\" to a secret, like { \"secret\": \"disk_key\" }.",
        );
        let only_hardware = !methods.is_empty()
            && methods
                .iter()
                .all(|method| matches!(method, UnlockMethod::Tpm2 | UnlockMethod::Fido2));
        if only_hardware && encryption.recovery_key != Some(true) {
            self.report(
                Diagnostic::warning(
                    "no_backup_unlock",
                    "encryption.unlock",
                    "If the chip or security key fails, your data can't be recovered.".to_owned(),
                )
                .fix("Add \"passphrase\", or set \"recovery_key\" to true."),
            );
        }
        let has_tpm2 = self
            .resolved
            .hardware
            .as_ref()
            .is_none_or(|hardware| hardware.tpm2);
        if methods.contains(&UnlockMethod::Tpm2) && !has_tpm2 {
            self.report(
                Diagnostic::error(
                    "no_tpm2",
                    "encryption.unlock",
                    "This computer has no TPM2 chip, or it's turned off.".to_owned(),
                )
                .fix("Turn it on in the firmware settings, or use \"passphrase\"."),
            );
        }
        self.hibernation(encryption);
        if encryption.home == Some(HomeEncryption::Fscrypt) {
            self.encrypted_homes();
        }
    }

    /// Checks what fscrypt needs: a filesystem that it works with, and passwords to open folders with.
    fn encrypted_homes(&mut self) {
        let disk = self.config.disk.as_ref();
        let partitions = disk.and_then(|disk| disk.partitions.as_ref());
        let home = partitions.into_iter().flatten().find(|partition| {
            let mount = partition.mount.as_ref();
            mount.is_some_and(|mount| mount.as_str().trim_end_matches('/') == "/home")
        });
        let filesystem = home
            .and_then(|home| home.filesystem)
            .unwrap_or(self.resolved.filesystem);
        let keeps_home = disk.is_some_and(|disk| !disk.kept().is_empty())
            || home.is_some_and(|home| home.action == PartitionAction::Keep);
        for (is_fine, message, fix) in [
            (
                matches!(filesystem, Filesystem::Ext4 | Filesystem::F2fs),
                "fscrypt only works on ext4 and F2FS.",
                "Set \"disk.filesystem\" to \"ext4\", or encrypt the whole disk with \"luks\".",
            ),
            (
                !keeps_home,
                "Home folders with files in them can't be encrypted.",
                "Remove \"encryption.home\", or don't keep \"/home\".",
            ),
        ] {
            if !is_fine {
                let problem = Diagnostic::error("conflict", "encryption.home", message.to_owned());
                self.report(problem.fix(fix));
            }
        }
        let users = self.config.users.as_ref();
        let accounts = users.and_then(|users| users.accounts.as_ref());
        let without: Vec<_> = accounts
            .into_iter()
            .flatten()
            .enumerate()
            .filter(|(_, account)| account.password.is_none())
            .map(|(index, _)| format!("users.accounts[{index}].password"))
            .collect();
        for path in without {
            self.require(
                false,
                &path,
                "This user's home folder is encrypted with their password, which has to be known.",
                "Set \"password\" to a secret, like { \"secret\": \"my_password\" }.",
            );
        }
    }

    /// Reports settings that would leave the disk open while the config looks encrypted.
    fn unused_encryption(&mut self, encryption: &Encryption) {
        for (field, is_set) in [
            ("passphrase", encryption.passphrase.is_some()),
            ("keyfile", encryption.keyfile.is_some()),
            ("tpm2_pcrs", encryption.tpm2_pcrs.is_some()),
            ("recovery_key", encryption.recovery_key == Some(true)),
            ("encrypted_boot", encryption.encrypted_boot == Some(true)),
        ] {
            if is_set {
                self.report(
                    Diagnostic::error(
                        "needs_encryption",
                        &format!("encryption.{field}"),
                        format!("\"{field}\" does nothing, because the disk isn't encrypted."),
                    )
                    .fix(format!("Set \"luks\" to true, or remove \"{field}\".")),
                );
            }
        }
    }

    fn hibernation(&mut self, encryption: &Encryption) {
        let swap = self
            .config
            .disk
            .as_ref()
            .and_then(|disk| disk.swap.as_ref())
            .and_then(|swap| swap.kind);
        let swap_is_on_disk = swap == Some(SwapKind::Partition);
        if encryption.hibernation == Some(true) && !swap_is_on_disk {
            self.report(
                Diagnostic::error(
                    "hibernation_needs_swap",
                    "encryption.hibernation",
                    "Hibernation saves memory to a swap partition, and there's none.".to_owned(),
                )
                .fix("Set \"disk.swap.type\" to \"partition\"."),
            );
        }
        let disk = self.config.disk.as_ref();
        let has_volumes = disk.is_some_and(|disk| disk.lvm == Some(true));
        if encryption.hibernation == Some(true)
            && swap == Some(SwapKind::Partition)
            && encryption.luks == Some(true)
            && !has_volumes
        {
            self.report(
                Diagnostic::error(
                    "hibernation_needs_lvm",
                    "encryption.hibernation",
                    "An encrypted swap partition gets a new key on each start, so what it held is lost."
                        .to_owned(),
                )
                .fix("Set \"disk.lvm\" to true, which puts swap inside the encrypted disk."),
            );
        }
    }
}

/// Returns the field that sets the root filesystem.
fn filesystem_field(disk: &Disk) -> String {
    let root = disk
        .partitions
        .iter()
        .flatten()
        .position(|partition| {
            partition.filesystem.is_some()
                && partition
                    .mount
                    .as_ref()
                    .is_some_and(|mount| mount.as_str() == "/")
        })
        .filter(|_| disk.scheme == Some(DiskScheme::Manual));
    root.map_or_else(
        || "disk.filesystem".to_owned(),
        |index| format!("disk.partitions[{index}].filesystem"),
    )
}

/// Returns whether a disk image can be written to a path: a new file, or an existing one.
fn can_be_image(path: &str) -> bool {
    // Follows ".." as text, because the path may not exist here.
    let plain = Path::new(path)
        .components()
        .fold(PathBuf::new(), |mut plain, part| {
            match part {
                Component::ParentDir => {
                    plain.pop();
                }
                Component::CurDir => {}
                part => plain.push(part),
            }
            plain
        });
    let is_device = plain.has_root()
        && plain.components().nth(1).map(Component::as_os_str) == Some(OsStr::new("dev"));
    !is_device && fs::metadata(path).map_or(true, |found| found.is_file())
}

/// Says how to free `missing` bytes of macOS's partition.
fn shrink_macos(macos: &detect::Partition, missing: u64) -> String {
    // The partition's number is the same in macOS, where the disk inside a Mac is the first one.
    let digits = |char: char| char.is_ascii_digit();
    let start = macos.path.trim_end_matches(digits).len();
    let number = &macos.path[start..];
    let left = macos.size_bytes.saturating_sub(missing);
    let command = if macos.filesystem.as_deref() == Some("hfsplus") {
        "resizeVolume"
    } else {
        "apfs resizeContainer"
    };
    format!(
        "In macOS, run \"diskutil {command} disk0s{number} {left}b\". Check the name with \"diskutil list\" first."
    )
}
