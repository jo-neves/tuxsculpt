//! Manual layouts.

use super::{Checker, is_partition, storage::folder};
use crate::{
    config::{
        storage::{Disk, DiskScheme, Filesystem, Partition, PartitionAction, SwapKind},
        system::{Bootloader, Firmware},
        text::{AbsolutePath, DevicePath, DiskTarget},
    },
    detect::{self, LUKS_FILESYSTEM},
    diagnostic::Diagnostic,
    plan::KERNELS,
};

/// Where the EFI partition can be mounted.
const EFI_MOUNTS: [&str; 3] = ["/boot/efi", "/efi", "/boot"];

impl<'a> Checker<'a> {
    pub(super) fn layout(&mut self, disk: &'a Disk) {
        let partitions = disk.partitions.as_deref().unwrap_or_default();
        if disk.scheme != Some(DiskScheme::Manual) {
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
        let mut mounts: Vec<&str> = Vec::new();
        for (index, partition) in partitions.iter().enumerate() {
            let path = format!("disk.partitions[{index}]");
            self.device(partition, &partitions[..index], &path);
            self.outer_partition(partition, partitions, &path);
            self.partition_label(partition, &path);
            let Some(mount) = partition.mount.as_ref().map(AbsolutePath::as_str) else {
                continue;
            };
            if partition.action == PartitionAction::Delete {
                self.report(
                    Diagnostic::error(
                        "deleted_partition_mounted",
                        &format!("{path}.mount"),
                        "A deleted partition can't be used by the new system.".to_owned(),
                    )
                    .fix("Remove \"mount\", or set \"action\" to \"format\" or \"keep\"."),
                );
                continue;
            }
            self.mounted_partition(partition, mount, &path);
            if mounts.iter().any(|other| folder(other) == folder(mount)) {
                self.report(
                    Diagnostic::error(
                        "duplicate_mount",
                        &format!("{path}.mount"),
                        format!("2 partitions use \"{}\".", folder(mount)),
                    )
                    .fix("Give each partition its own \"mount\"."),
                );
            }
            mounts.push(mount);
        }
        self.new_partitions(disk, partitions);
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
        let has_efi = partitions.iter().any(|partition| self.is_efi(partition));
        if self.resolved.target.firmware == Firmware::Uefi && !has_efi {
            self.report(
                Diagnostic::error(
                    "no_efi_partition",
                    "disk.partitions",
                    "UEFI computers start from a FAT partition, and the layout has none.".to_owned(),
                )
                .fix("Add one with \"mount\" set to \"/boot/efi\" and \"filesystem\" to \"vfat\". If the computer uses BIOS, set \"boot.firmware\" to \"bios\"."),
            );
        } else {
            self.startup_partition(partitions);
        }
    }

    /// Checks that the bootloader finds its own files and the kernels.
    fn startup_partition(&mut self, partitions: &[Partition]) {
        const PATH: &str = "disk.partitions";
        let is_uefi = self.resolved.target.firmware == Firmware::Uefi;
        let (loader, wanted) = match self.resolved.loader {
            Bootloader::Grub if is_uefi => ("GRUB", "/boot/efi"),
            Bootloader::Grub => ("GRUB", ""),
            Bootloader::SystemdBoot | Bootloader::Limine => {
                let mount = match (self.resolved.uses_kernel_install(), is_uefi) {
                    (true, true) => "/boot/efi",
                    (true, false) => KERNELS,
                    (false, _) => "/boot",
                };
                ("This bootloader", mount)
            }
            // They can't be installed yet.
            Bootloader::Refind | Bootloader::EfiStub => return,
        };
        let is_at = |partition: &&Partition, path: &str| {
            let mount = partition.mount.as_ref().map(AbsolutePath::as_str);
            partition.action != PartitionAction::Delete && mount == Some(path)
        };
        let at = |path: &str| partitions.iter().find(|partition| is_at(partition, path));
        if !wanted.is_empty() && !at(wanted).is_some_and(|partition| self.is_fat(partition)) {
            let message = format!("{loader} needs a FAT partition at \"{wanted}\".");
            let fix = format!(
                "Set \"mount\" of the EFI partition to \"{wanted}\", or choose another \"boot.loader\"."
            );
            self.report(Diagnostic::error("other_efi_mount", PATH, message).fix(fix));
        }
        let encryption = self.config.encryption.as_ref();
        let locks_kernels = encryption.is_some_and(|encryption| {
            encryption.luks == Some(true) && encryption.encrypted_boot != Some(true)
        });
        if self.resolved.loader == Bootloader::Grub && locks_kernels && at("/boot").is_none() {
            self.report(
                Diagnostic::error(
                    "no_boot_partition",
                    PATH,
                    "GRUB starts before the disk is unlocked, so it needs /boot on its own partition."
                        .to_owned(),
                )
                .fix("Add one with \"mount\" set to \"/boot\", \"filesystem\" to \"ext4\" and \"size\" to \"1G\"."),
            );
        }
    }

    /// Checks the existing partition that an entry names. `earlier` holds the entries before it.
    fn device(&mut self, partition: &Partition, earlier: &[Partition], path: &str) {
        let path = format!("{path}.device");
        let Some(device) = partition.device.as_ref().map(DevicePath::as_str) else {
            self.require(
                partition.action == PartitionAction::Create,
                &path,
                "An existing partition needs its device.",
                "Set \"device\", like \"/dev/disk/by-id/…-part1\", or \"action\" to \"create\".",
            );
            return;
        };
        let existing = self.existing(device);
        if self.resolved.hardware.is_some() && existing.is_none() {
            self.report(
                Diagnostic::error(
                    "partition_not_found",
                    &path,
                    format!("This computer has no partition named {device}."),
                )
                .fix("Run \"lsblk\" to list your partitions."),
            );
        }
        let is_repeated = earlier
            .iter()
            .filter_map(|other| other.device.as_ref())
            .any(|other| {
                other.as_str() == device
                    || existing.is_some_and(|existing| existing.is_at(other.as_str()))
            });
        if is_repeated {
            self.report(
                Diagnostic::error(
                    "duplicate_partition",
                    &path,
                    format!("{device} is listed twice."),
                )
                .fix("Keep one of them."),
            );
        }
        if is_erased(partition) && existing.is_some_and(|existing| existing.mounted) {
            self.in_use(device, &path);
        }
    }

    /// Checks that a volume isn't inside a partition that the layout erases.
    fn outer_partition(&mut self, partition: &Partition, partitions: &[Partition], path: &str) {
        let (Some(hardware), Some(device)) = (&self.resolved.hardware, &partition.device) else {
            return;
        };
        let device = device.as_str();
        let erased = partitions
            .iter()
            .filter(|other| is_erased(other))
            .filter_map(|other| other.device.as_ref())
            .map(DevicePath::as_str)
            .find(|outer| hardware.is_inside(device, outer));
        let Some(outer) = erased else {
            return;
        };
        self.report(
            Diagnostic::error(
                "volume_is_erased",
                &format!("{path}.device"),
                format!("{device} is inside {outer}, which the layout erases."),
            )
            .fix(format!("Keep {outer}, or remove {device}.")),
        );
    }

    /// Checks the disks that get new partitions.
    fn new_partitions(&mut self, disk: &'a Disk, partitions: &'a [Partition]) {
        let mut uses_target = disk
            .swap
            .as_ref()
            .is_some_and(|swap| swap.kind == Some(SwapKind::Partition));
        for (index, partition) in partitions.iter().enumerate() {
            if partition.action != PartitionAction::Create {
                continue;
            }
            self.remaining_space(disk, partitions, index);
            match &partition.disk {
                Some(name) => {
                    self.chosen_disk(name.as_str(), &format!("disk.partitions[{index}].disk"));
                }
                None => uses_target = true,
            }
        }
        // Partitions in use don't matter here, because they stay where they are.
        if uses_target
            && let Some(target) = disk.target.as_ref().map(DiskTarget::as_str)
            && self.target_disk().is_some_and(|disk| disk.mounted)
        {
            self.in_use(target, "disk.target");
        }
    }

    /// Checks that no earlier partition on the same disk already gets the space that's left.
    fn remaining_space(&mut self, disk: &Disk, partitions: &[Partition], index: usize) {
        let place = |partition: &Partition| {
            let chosen = partition.disk.as_ref().map(DevicePath::as_str);
            let target = disk.target.as_ref().map(DiskTarget::as_str);
            chosen.or(target).unwrap_or_default().to_owned()
        };
        let partition = &partitions[index];
        let is_other = |other: &&Partition| {
            other.action == PartitionAction::Create
                && other.size.is_none()
                && self.is_same_disk(&place(other), &place(partition))
        };
        if partition.size.is_some() || !partitions[..index].iter().any(|other| is_other(&other)) {
            return;
        }
        self.report(
            Diagnostic::error(
                "several_without_size",
                &format!("disk.partitions[{index}].size"),
                "Only 1 new partition on a disk can use the remaining space.".to_owned(),
            )
            .fix("Set \"size\", like \"50G\"."),
        );
    }

    /// Checks the disk that a new partition names.
    fn chosen_disk(&mut self, name: &str, path: &str) {
        if is_partition(name, self.resolved.hardware.as_ref()) {
            self.report(
                Diagnostic::error(
                    "disk_is_a_partition",
                    path,
                    format!("{name} is a partition, not a whole disk."),
                )
                .fix("Use the disk it's on. To reuse the partition, set \"device\" to it and \"action\" to \"format\"."),
            );
            return;
        }
        let known = self.known_disk(name);
        if self.resolved.hardware.is_some() && known.is_none() {
            self.report(
                Diagnostic::error(
                    "partition_disk_not_found",
                    path,
                    format!("{name} isn't in this computer."),
                )
                .fix("Run \"tuxsculpt detect\" to list its disks."),
            );
        }
        if known.is_some_and(|disk| disk.mounted) {
            self.in_use(name, path);
        }
    }

    /// Checks a partition that the new system uses.
    fn mounted_partition(&mut self, partition: &Partition, mount: &str, path: &str) {
        let is_kept = partition.action == PartitionAction::Keep;
        self.require(
            // The root partition gets the default one.
            partition.filesystem.is_some() || is_kept || mount == "/",
            &format!("{path}.filesystem"),
            "A new or formatted partition needs a filesystem.",
            "Set \"filesystem\", like \"ext4\".",
        );
        if is_kept {
            self.kept_partition(partition, mount, path);
        }
        let encrypts_boot = self.config.encryption.as_ref().is_some_and(|encryption| {
            encryption.luks == Some(true) && encryption.encrypted_boot == Some(true)
        });
        let can_be_encrypted = !is_kept && partition.filesystem != Some(Filesystem::Vfat);
        if encrypts_boot && mount == "/boot" && !can_be_encrypted {
            self.report(
                Diagnostic::error(
                    "boot_cannot_be_encrypted",
                    path,
                    "/boot can only be encrypted on a new or formatted partition that isn't FAT."
                        .to_owned(),
                )
                .fix("Use \"ext4\" and mount the FAT partition at \"/boot/efi\", or remove \"encrypted_boot\"."),
            );
        }
    }

    /// Checks that a label fits the filesystem, because the tools refuse longer ones.
    fn partition_label(&mut self, partition: &Partition, path: &str) {
        if !matches!(
            partition.action,
            PartitionAction::Create | PartitionAction::Format
        ) {
            return;
        }
        let filesystem = partition.filesystem.unwrap_or(self.resolved.filesystem);
        let longest = match filesystem {
            Filesystem::Vfat => 11,
            Filesystem::Xfs => 12,
            Filesystem::Ext4 => 16,
            Filesystem::Btrfs | Filesystem::F2fs | Filesystem::Zfs => 255,
        };
        if partition
            .label
            .as_ref()
            .is_none_or(|label| label.len() <= longest)
        {
            return;
        }
        let message = format!("This filesystem's label can have {longest} characters at most.");
        self.report(
            Diagnostic::error("label_too_long", &format!("{path}.label"), message)
                .fix("Use a shorter one."),
        );
    }

    /// Checks that an existing partition can be used as it is.
    fn kept_partition(&mut self, partition: &Partition, mount: &str, path: &str) {
        if mount == "/" {
            self.report(
                Diagnostic::error(
                    "kept_root",
                    &format!("{path}.action"),
                    "The system needs a partition of its own, without old files.".to_owned(),
                )
                .fix("Set \"action\" to \"format\" to erase it. To keep only your files, use \"disk.keep\" instead of a manual layout."),
            );
            return;
        }
        let device = partition.device.as_ref().map(DevicePath::as_str);
        let Some(found) = device
            .and_then(|device| self.existing(device))
            .and_then(|existing| existing.filesystem.as_deref())
        else {
            return;
        };
        let field = format!("{path}.filesystem");
        if found == LUKS_FILESYSTEM {
            self.require(
                partition.filesystem.is_some(),
                &field,
                "This partition is encrypted, so tuxsculpt can't see its filesystem.",
                "Set \"filesystem\" to the one inside, like \"ext4\".",
            );
            let encryption = self.config.encryption.as_ref();
            if encryption.is_none_or(|encryption| encryption.luks != Some(true)) {
                self.report(kept_is_encrypted(&format!("{path}.device")));
            }
            return;
        }
        let Some(known) = Filesystem::from_driver(found).filter(|known| *known != Filesystem::Zfs)
        else {
            self.report(
                Diagnostic::error(
                    "unusable_filesystem",
                    &format!("{path}.device"),
                    format!("tuxsculpt can't mount a partition with {found}."),
                )
                .fix("Remove \"mount\" to leave the partition as it is, and mount it yourself after the install."),
            );
            return;
        };
        if partition.filesystem.is_some_and(|chosen| chosen != known) {
            self.report(
                Diagnostic::error(
                    "other_filesystem",
                    &field,
                    format!("The partition has {found}, and keeping it doesn't change that."),
                )
                .fix("Remove \"filesystem\", or set \"action\" to \"format\" to erase the partition."),
            );
        }
    }

    /// Returns whether the computer can start from a partition.
    fn is_efi(&self, partition: &Partition) -> bool {
        let is_mounted = partition
            .mount
            .as_ref()
            .is_some_and(|mount| EFI_MOUNTS.contains(&mount.as_str()));
        is_mounted && self.is_fat(partition)
    }

    /// Returns whether a partition has a FAT filesystem on the new system.
    fn is_fat(&self, partition: &Partition) -> bool {
        let is_fat = partition.filesystem == Some(Filesystem::Vfat);
        match partition.action {
            PartitionAction::Create | PartitionAction::Format => is_fat,
            PartitionAction::Keep => partition
                .device
                .as_ref()
                .and_then(|device| self.existing(device.as_str()))
                // Without the computer, the config is all there is to go by.
                .map_or(partition.filesystem.is_none() || is_fat, |existing| {
                    existing.filesystem.as_deref() == Some("vfat")
                }),
            PartitionAction::Delete => false,
        }
    }

    /// Returns what's known about an existing partition or volume.
    fn existing(&self, device: &str) -> Option<&'a detect::Partition> {
        self.resolved.hardware.as_ref()?.partition_or_volume(device)
    }
}

/// The key of a kept partition has to be on the new system, where only encryption protects it.
pub(super) fn kept_is_encrypted(path: &str) -> Diagnostic {
    let message = "It's encrypted, and the new system isn't, so anyone could read its key there.";
    Diagnostic::error("needs_encryption", path, message.to_owned()).fix(
        "Set \"encryption.luks\" to true, and \"encryption.passphrase\" to a secret with the passphrase it has now.",
    )
}

/// Returns whether an existing partition loses its data.
fn is_erased(partition: &Partition) -> bool {
    matches!(
        partition.action,
        PartitionAction::Format | PartitionAction::Delete
    )
}
