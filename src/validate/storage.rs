//! Disks, encryption and dual-boot.

use super::Checker;
use crate::{
    config::{
        storage::{
            Disk, DiskScheme, Filesystem, OtherSystem, PartitionAction, RaidBackend, SwapKind,
            UnlockMethod,
        },
        system::{KernelBuild, SnapshotTool},
        text::{DiskTarget, Size},
    },
    detect::{self, Hardware},
    diagnostic::Diagnostic,
};

const GB: u64 = 1_000_000_000;
const SERVER_GB: u64 = 8;
const DESKTOP_GB: u64 = 25;
const KERNEL_BUILD_GB: u64 = 25;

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
        if disk.keep.is_some() {
            self.report(
                Diagnostic::error(
                    "not_supported_yet",
                    "disk.keep",
                    "tuxsculpt can't keep folders while reinstalling yet.".to_owned(),
                )
                .fix("If the folder has its own partition, set \"scheme\" to \"manual\" and mark that partition as \"keep\"."),
            );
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
        let is_stable = ["/dev/disk/", "/dev/mapper/"]
            .iter()
            .any(|prefix| target.starts_with(prefix));
        if !is_stable {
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
        } else if disk.scheme == Some(DiskScheme::DualBoot) {
            let free = self.target_disk().map(|disk| {
                let used: u64 = disk
                    .partitions
                    .iter()
                    .map(|partition| partition.size_bytes)
                    .sum();
                disk.size_bytes.saturating_sub(used)
            });
            (free, "dual_boot.linux_size")
        } else {
            (
                self.target_disk().map(|disk| disk.size_bytes),
                "disk.target",
            )
        };
        let builds_kernel = self
            .config
            .kernel
            .as_ref()
            .is_some_and(|kernel| kernel.build == Some(KernelBuild::Source));
        let mut needed = if self.has_desktop() {
            DESKTOP_GB
        } else {
            SERVER_GB
        };
        if builds_kernel {
            needed += KERNEL_BUILD_GB;
        }
        if available.is_some_and(|bytes| bytes < needed * GB) {
            self.report(
                Diagnostic::error(
                    "disk_too_small",
                    path,
                    format!("This system needs at least {needed} GB."),
                )
                .fix(if path == "dual_boot.linux_size" {
                    format!(
                        "Set it to \"{needed}G\" or more, to make room next to the other system."
                    )
                } else {
                    "Use more space, or install less.".to_owned()
                }),
            );
        }
    }

    /// Returns what's known about the disk to install to.
    fn target_disk(&self) -> Option<&detect::Disk> {
        let target = self.config.disk.as_ref()?.target.as_ref()?;
        self.resolved.hardware.as_ref()?.disk(target.as_str())
    }

    fn filesystem(&mut self, disk: &Disk) {
        let filesystem = self.resolved.filesystem;
        if filesystem == Filesystem::Vfat {
            self.report(
                Diagnostic::error(
                    "unusable_filesystem",
                    "disk.filesystem",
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
                .fix("Set \"filesystem\" to \"btrfs\", or remove \"subvolumes\"."),
            );
        }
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
                .fix("Set \"disk.filesystem\" to \"btrfs\", or \"tool\" to \"timeshift\"."),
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
        let target = disk.target.as_ref().map(DiskTarget::as_str);
        let includes_target = raid.disks.as_ref().is_none_or(|disks| {
            disks
                .as_slice()
                .iter()
                .any(|disk| Some(disk.as_str()) == target)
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

    fn layout(&mut self, disk: &Disk) {
        let is_manual = disk.scheme == Some(DiskScheme::Manual);
        if !is_manual {
            if disk.partitions.is_some() {
                self.report(
                    Diagnostic::error(
                        "needs_manual_layout",
                        "disk.partitions",
                        "Partitions are only used when \"scheme\" is \"manual\".".to_owned(),
                    )
                    .fix("Set \"scheme\" to \"manual\", or remove \"partitions\"."),
                );
            }
            return;
        }
        let mut mounts = Vec::new();
        for (index, partition) in disk.partitions.iter().flatten().enumerate() {
            self.require(
                partition.device.is_some() || partition.action == PartitionAction::Create,
                &format!("disk.partitions[{index}].device"),
                "An existing partition needs its device.",
                "Set \"device\", like \"/dev/disk/by-id/…-part1\", or \"action\" to \"create\".",
            );
            let missing = partition
                .device
                .as_ref()
                .filter(|device| !self.has_partition(device.as_str()));
            if let Some(device) = missing {
                self.report(
                    Diagnostic::error(
                        "partition_not_found",
                        &format!("disk.partitions[{index}].device"),
                        format!("This computer has no partition named {}.", device.as_str()),
                    )
                    .fix("Run \"lsblk\" to list your partitions."),
                );
            }
            let Some(mount) = &partition.mount else {
                continue;
            };
            if mounts.contains(&mount.as_str()) {
                self.report(
                    Diagnostic::error(
                        "duplicate_mount",
                        &format!("disk.partitions[{index}].mount"),
                        format!("2 partitions use \"{}\".", mount.as_str()),
                    )
                    .fix("Give each partition its own \"mount\"."),
                );
            }
            mounts.push(mount.as_str());
        }
        if !mounts.contains(&"/") {
            self.report(
                Diagnostic::error(
                    "no_root_partition",
                    "disk.partitions",
                    "No partition holds the system.".to_owned(),
                )
                .fix("Set \"mount\" to \"/\" on one of them."),
            );
        }
    }

    /// Returns whether a partition exists, or may exist when the computer isn't known.
    fn has_partition(&self, device: &str) -> bool {
        self.resolved
            .hardware
            .as_ref()
            .is_none_or(|hardware| hardware.partition(device).is_some())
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
        if dual_boot.system == Some(OtherSystem::Windows)
            && dual_boot.linux_size.is_some()
            && has_bitlocker
        {
            self.report(
                Diagnostic::error(
                    "bitlocker",
                    "dual_boot.linux_size",
                    "Windows is encrypted with BitLocker, so Linux can't make room on its partition.".to_owned(),
                )
                .fix("Shrink the partition in Windows Disk Management, then remove \"linux_size\"."),
            );
        }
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
        let swap = self
            .config
            .disk
            .as_ref()
            .and_then(|disk| disk.swap.as_ref())
            .and_then(|swap| swap.kind);
        let swap_is_on_disk = matches!(swap, Some(SwapKind::Partition | SwapKind::File));
        if encryption.hibernation == Some(true) && !swap_is_on_disk {
            self.report(
                Diagnostic::error(
                    "hibernation_needs_swap",
                    "encryption.hibernation",
                    "Hibernation saves memory to swap on the disk, and there's none.".to_owned(),
                )
                .fix("Set \"disk.swap.type\" to \"partition\" or \"file\"."),
            );
        }
    }
}

/// Returns whether a path names a partition. Stable names end in `-part` and a number.
fn is_partition(path: &str, hardware: Option<&Hardware>) -> bool {
    let is_named_like_one = path.starts_with("/dev/disk/")
        && path.rsplit_once("-part").is_some_and(|(_, number)| {
            !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
        });
    is_named_like_one || hardware.is_some_and(|hardware| hardware.partition(path).is_some())
}
