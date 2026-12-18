//! Decides which partitions the new system gets.

use std::collections::BTreeSet;

use super::action::{PartitionChange, PlannedPartition};
use crate::{
    config::{
        storage::{
            Disk, DiskScheme, Encryption, Filesystem, Partition, PartitionAction, PartitionTable,
            SwapKind,
        },
        system::{Bootloader, Firmware},
    },
    resolve::Resolved,
};

const GIB: u64 = 1 << 30;
/// Enough for several kernels and their initramfs images.
const BOOT_SIZE: &str = "1G";
/// Only holds the bootloader when kernels are elsewhere.
const ESP_SIZE: &str = "512M";
/// Where GRUB puts its core image on a GPT disk with BIOS.
const BIOS_BOOT_SIZE: &str = "1M";
/// Swap never needs more than this unless memory is saved to it.
const MAX_SWAP_GIB: u64 = 8;
const UNKNOWN_MEMORY_SWAP_GIB: u64 = 4;

pub(super) fn partitions(resolved: &Resolved, disk: &Disk) -> Vec<PlannedPartition> {
    match disk.scheme {
        Some(DiskScheme::Manual) => {
            let chosen = disk
                .partitions
                .iter()
                .flatten()
                .enumerate()
                .map(|(index, partition)| manual(index, partition, resolved.filesystem));
            // Before the others, because one of them may use the remaining space.
            swap(resolved, disk).into_iter().chain(chosen).collect()
        }
        Some(DiskScheme::DualBoot) => automatic(resolved, disk, true),
        Some(DiskScheme::Auto) | None => automatic(resolved, disk, false),
    }
}

/// Returns the disks whose partitions change, by their names in the config, each listed once.
pub(super) fn changed_disks(resolved: &Resolved, disk: &Disk) -> Vec<String> {
    let hardware = resolved.hardware.as_ref();
    let target = disk
        .target
        .as_ref()
        .map(|target| target.as_str().to_owned());
    let raid = disk.raid.as_ref().and_then(|raid| raid.disks.as_ref());
    let listed: Vec<String> = if disk.scheme == Some(DiskScheme::Manual) {
        partitions(resolved, disk)
            .into_iter()
            .filter(|partition| partition.change != PartitionChange::Keep)
            .filter_map(|partition| match partition.device {
                // Only known on the computer being installed.
                Some(device) => {
                    let disk = hardware?.disk_with(&device)?;
                    Some(disk.ids.first().unwrap_or(&disk.path).clone())
                }
                None => partition.disk.or_else(|| target.clone()),
            })
            .collect()
    } else if let Some(disks) = raid {
        let names = disks.as_slice().iter();
        names.map(|disk| disk.as_str().to_owned()).collect()
    } else {
        target.into_iter().collect()
    };
    let identity = |name: &str| {
        let disk = hardware.and_then(|hardware| hardware.disk(name));
        disk.map_or(name, |disk| &disk.path).to_owned()
    };
    let mut seen = BTreeSet::new();
    listed
        .into_iter()
        .filter(|name| seen.insert(identity(name)))
        .collect()
}

/// Returns whether the whole disk is encrypted.
pub(super) fn is_encrypted(encryption: Option<&Encryption>) -> bool {
    encryption.is_some_and(|encryption| encryption.luks == Some(true))
}

/// `root_filesystem` is for a root partition that doesn't set one.
fn manual(index: usize, partition: &Partition, root_filesystem: Filesystem) -> PlannedPartition {
    let mount = partition
        .mount
        .as_ref()
        .map(|mount| mount.as_str().to_owned());
    let name = match mount.as_deref() {
        Some("/") => "root".to_owned(),
        Some(mount) => mount.trim_matches('/').replace('/', "-"),
        None => format!("partition-{}", index + 1),
    };
    let is_new = matches!(
        partition.action,
        PartitionAction::Create | PartitionAction::Format
    );
    let default = (is_new && name == "root").then_some(root_filesystem);
    PlannedPartition {
        name,
        change: match partition.action {
            PartitionAction::Create => PartitionChange::Create,
            PartitionAction::Keep => PartitionChange::Keep,
            PartitionAction::Format => PartitionChange::Format,
            PartitionAction::Delete => PartitionChange::Delete,
        },
        device: partition.device.clone().map(String::from),
        disk: partition.disk.clone().map(String::from),
        size: partition.size.clone().map(String::from),
        filesystem: partition.filesystem.or(default),
        mount,
        label: partition.label.clone(),
    }
}

fn automatic(resolved: &Resolved, disk: &Disk, shares_disk: bool) -> Vec<PlannedPartition> {
    let encryption = resolved.config.encryption.as_ref();
    let is_grub = resolved.loader == Bootloader::Grub;
    let is_uefi = resolved.target.firmware == Firmware::Uefi;
    let mut partitions = Vec::new();

    if !is_uefi {
        // MBR disks have room for the bootloader before the first partition.
        if disk.table != Some(PartitionTable::Mbr) {
            partitions.push(create("bios", Some(BIOS_BOOT_SIZE), None, None));
        }
    } else if is_grub || shares_disk {
        partitions.push(PlannedPartition {
            // The other system starts from it too.
            change: if shares_disk {
                PartitionChange::Keep
            } else {
                PartitionChange::Create
            },
            ..create(
                "esp",
                (!shares_disk).then_some(ESP_SIZE),
                Some(Filesystem::Vfat),
                Some("/boot/efi"),
            )
        });
    } else {
        // These bootloaders only start kernels from a FAT partition, so it holds both.
        partitions.push(create(
            "esp",
            Some(BOOT_SIZE),
            Some(Filesystem::Vfat),
            Some("/boot"),
        ));
    }

    let keeps_boot_open = is_encrypted(encryption)
        && encryption.is_some_and(|encryption| encryption.encrypted_boot != Some(true));
    let grub_needs_boot = is_grub && (keeps_boot_open || resolved.filesystem == Filesystem::Zfs);
    // An existing ESP is usually too small for kernels.
    let others_need_boot = !is_grub && (shares_disk || !is_uefi);
    if grub_needs_boot || others_need_boot {
        let filesystem = if is_grub {
            Filesystem::Ext4
        } else {
            Filesystem::Vfat
        };
        partitions.push(create(
            "boot",
            Some(BOOT_SIZE),
            Some(filesystem),
            Some("/boot"),
        ));
    }

    partitions.extend(swap(resolved, disk));
    partitions.push(create("root", None, Some(resolved.filesystem), Some("/")));
    partitions
}

/// Returns the swap partition, when the config asks for one.
fn swap(resolved: &Resolved, disk: &Disk) -> Option<PlannedPartition> {
    let swap = disk
        .swap
        .as_ref()
        .filter(|swap| swap.kind == Some(SwapKind::Partition))?;
    let size = swap
        .size
        .clone()
        .map_or_else(|| swap_size(resolved), String::from);
    Some(create("swap", Some(&size), None, None))
}

fn create(
    name: &str,
    size: Option<&str>,
    filesystem: Option<Filesystem>,
    mount: Option<&str>,
) -> PlannedPartition {
    PlannedPartition {
        name: name.to_owned(),
        change: PartitionChange::Create,
        device: None,
        disk: None,
        size: size.map(str::to_owned),
        filesystem,
        mount: mount.map(str::to_owned),
        label: None,
    }
}

fn swap_size(resolved: &Resolved) -> String {
    let memory = resolved
        .hardware
        .as_ref()
        .and_then(|hardware| hardware.memory_bytes)
        .map(|bytes| bytes.div_ceil(GIB));
    let hibernates = resolved
        .config
        .encryption
        .as_ref()
        .is_some_and(|encryption| encryption.hibernation == Some(true));
    let gibibytes = match memory {
        Some(memory) if hibernates => memory,
        Some(memory) => memory.min(MAX_SWAP_GIB),
        None => UNKNOWN_MEMORY_SWAP_GIB,
    };
    format!("{gibibytes}G")
}
