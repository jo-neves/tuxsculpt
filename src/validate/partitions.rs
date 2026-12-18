//! Manual layouts.

use super::{Checker, is_partition};
use crate::{
    config::{
        storage::{Disk, DiskScheme, Filesystem, Partition, PartitionAction, SwapKind},
        system::Firmware,
        text::{AbsolutePath, DevicePath, DiskTarget},
    },
    detect,
    diagnostic::Diagnostic,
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
        let mut mounts = Vec::new();
        for (index, partition) in partitions.iter().enumerate() {
            let path = format!("disk.partitions[{index}]");
            self.device(partition, &partitions[..index], &path);
            self.outer_partition(partition, partitions, &path);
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
            if mounts.contains(&mount) {
                self.report(
                    Diagnostic::error(
                        "duplicate_mount",
                        &format!("{path}.mount"),
                        format!("2 partitions use \"{mount}\"."),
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

    /// Returns whether the computer can start from a partition.
    fn is_efi(&self, partition: &Partition) -> bool {
        let is_mounted = partition
            .mount
            .as_ref()
            .is_some_and(|mount| EFI_MOUNTS.contains(&mount.as_str()));
        let is_fat = partition.filesystem == Some(Filesystem::Vfat);
        is_mounted
            && match partition.action {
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

/// Returns whether an existing partition loses its data.
fn is_erased(partition: &Partition) -> bool {
    matches!(
        partition.action,
        PartitionAction::Format | PartitionAction::Delete
    )
}
