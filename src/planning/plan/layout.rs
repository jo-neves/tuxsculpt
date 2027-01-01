//! Decides which partitions the new system gets.

use std::collections::BTreeSet;

use super::action::{PartitionChange, PlannedPartition};
use crate::{
    config::{
        storage::{
            Disk, DiskScheme, Encryption, Filesystem, Partition, PartitionAction, PartitionTable,
            Subvolume, SwapKind,
        },
        system::{Bootloader, Firmware},
        text::{AbsolutePath, DevicePath},
    },
    detect::{self, KeptFolder, LUKS_FILESYSTEM},
    resolve::Resolved,
};

/// Where `kernel-install` copies kernels to when they have their own partition. `/boot` stays on the
/// root filesystem, because `dpkg` can't update files on FAT.
pub(crate) const KERNELS: &str = "/boot/kernels";
/// Enough for several kernels and their initramfs images.
const BOOT_SIZE: &str = "1G";
/// Only holds the bootloader when kernels are elsewhere.
const ESP_SIZE: &str = "512M";
/// Where GRUB puts its core image on a GPT disk with BIOS.
const BIOS_BOOT_SIZE: &str = "1M";
/// Names that say what a partition is for, so one that's only mounted at such a path can't have them.
const RESERVED_NAMES: [&str; 5] = ["root", "esp", "boot", "bios", "swap"];
/// GPT names hold 36 characters, and the disk's have "tuxsculpt-" before these.
const LONGEST_NAME: usize = 26;
/// What the names of partitions in a manual layout start with when their path can't be one.
const NUMBERED: &str = "partition-";

pub(super) fn partitions(resolved: &Resolved, disk: &Disk) -> Vec<PlannedPartition> {
    if !disk.kept().is_empty() {
        return around_kept(resolved, disk);
    }
    match disk.scheme {
        Some(DiskScheme::Manual) => {
            let chosen = disk
                .partitions
                .iter()
                .flatten()
                .enumerate()
                .map(|(index, partition)| manual(resolved, index, partition));
            // Before the others, because one of them may use the remaining space.
            bios(resolved, disk)
                .into_iter()
                .chain(swap(resolved, disk))
                .chain(chosen)
                .collect()
        }
        Some(DiskScheme::DualBoot) => automatic(resolved, disk, true),
        Some(DiskScheme::Auto) | None => automatic(resolved, disk, false),
    }
}

/// Returns the folders that stay, where the installed system has them. Empty when nothing looked for
/// them, which validation reports.
pub(super) fn kept_folders<'r>(resolved: &'r Resolved, disk: &Disk) -> Vec<&'r KeptFolder> {
    let folders = resolved.hardware.as_ref();
    let folders = folders.and_then(|hardware| hardware.folders.as_ref());
    let is_wanted = |folder: &&KeptFolder| {
        let mut kept = disk.kept().iter();
        kept.any(|path| path.as_str().trim_end_matches('/') == folder.path)
    };
    folders.into_iter().flatten().filter(is_wanted).collect()
}

/// Returns the subvolumes of the new system. The ones that stay keep their names.
pub(super) fn subvolumes(resolved: &Resolved, disk: &Disk) -> Vec<Subvolume> {
    let kept = kept_folders(resolved, disk);
    let is_kept = |subvolume: &&Subvolume| {
        let mut kept = kept.iter();
        kept.any(|folder| folder.path == subvolume.mount.as_str())
    };
    let chosen = disk.subvolumes.iter().flatten();
    let mut subvolumes: Vec<_> = chosen
        .filter(|subvolume| !is_kept(subvolume))
        .cloned()
        .collect();
    let stays = kept.iter().filter(|folder| folder.with_system);
    let stays: Vec<_> = stays
        .filter_map(|folder| {
            Some(Subvolume {
                name: folder.subvolume.clone()?,
                mount: AbsolutePath::try_from(folder.path.clone()).ok()?,
            })
        })
        .collect();
    let has_root = subvolumes
        .iter()
        .any(|subvolume| subvolume.mount.as_str() == "/");
    let root = AbsolutePath::try_from("/".to_owned());
    if let (false, false, Ok(mount)) = (stays.is_empty(), has_root, root) {
        // Otherwise the system's folders would be next to the kept subvolumes.
        let name = "@".to_owned();
        subvolumes.push(Subvolume { name, mount });
    }
    subvolumes.extend(stays);
    subvolumes
}

/// Returns the partitions of a reinstall that keeps folders: every other partition of the disk is
/// deleted, and the new system goes in the room that leaves.
fn around_kept(resolved: &Resolved, disk: &Disk) -> Vec<PlannedPartition> {
    let folders = kept_folders(resolved, disk);
    let with_system: Vec<_> = folders.iter().filter(|folder| folder.with_system).collect();
    let hardware = resolved.hardware.as_ref();
    let target = disk.target.as_ref();
    let target = target.and_then(|target| hardware?.disk(target.as_str()));
    let existing = target.into_iter().flat_map(|disk| &disk.partitions);
    let deleted = existing.filter(|partition| {
        let mut folders = folders.iter();
        !folders.any(|folder| partition.is_at(&folder.device))
    });
    let deleted = deleted
        .enumerate()
        .map(|(index, partition)| PlannedPartition {
            change: PartitionChange::Delete,
            device: Some(stable_name(partition)),
            ..create(&format!("old-{}", index + 1), None, None, None)
        });
    let new = automatic(resolved, disk, false)
        .into_iter()
        .map(|partition| {
            let Some(first) = with_system.first().filter(|_| partition.name == "root") else {
                return partition;
            };
            PlannedPartition {
                change: PartitionChange::Clear,
                device: Some(first.device.clone()),
                filesystem: Some(first.filesystem),
                locked: first.encrypted.then_some(true),
                keeps: with_system
                    .iter()
                    .filter_map(|folder| folder.subvolume.clone())
                    .collect(),
                ..partition
            }
        });
    let kept = folders.iter().filter(|folder| !folder.with_system);
    let kept = kept.enumerate().map(|(index, folder)| PlannedPartition {
        change: PartitionChange::Keep,
        device: Some(folder.device.clone()),
        subvolume: folder.subvolume.clone(),
        locked: folder.encrypted.then_some(true),
        ..create(
            &name_of(&folder.path, "kept-", index),
            None,
            Some(folder.filesystem),
            Some(&folder.path),
        )
    });
    deleted.chain(new).chain(kept).collect()
}

/// Returns a partition's name that stays the same after a restart.
fn stable_name(partition: &detect::Partition) -> String {
    partition.ids.first().unwrap_or(&partition.path).clone()
}

/// Returns the disks whose partitions change, by their names in the config, each listed once.
pub(super) fn changed_disks(resolved: &Resolved, disk: &Disk) -> Vec<String> {
    let hardware = resolved.hardware.as_ref();
    let target = disk
        .target
        .as_ref()
        .map(|target| target.as_str().to_owned());
    let raid = disk.raid.as_ref().and_then(|raid| raid.disks.as_ref());
    let listed: Vec<String> = if disk.edits_partitions() {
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

fn manual(resolved: &Resolved, index: usize, partition: &Partition) -> PlannedPartition {
    let mount = partition
        .mount
        .as_ref()
        .map(|mount| mount.as_str().to_owned());
    let device = partition.device.as_ref().map(DevicePath::as_str);
    let existing = device.and_then(|device| {
        let hardware = resolved.hardware.as_ref()?;
        hardware.partition_or_volume(device)?.filesystem.as_deref()
    });
    let is_new = matches!(
        partition.action,
        PartitionAction::Create | PartitionAction::Format
    );
    let filesystem = partition.filesystem.or_else(|| {
        if is_new {
            return (mount.as_deref() == Some("/")).then_some(resolved.filesystem);
        }
        // Only what's mounted matters.
        mount
            .as_ref()
            .and(existing.and_then(Filesystem::from_driver))
    });
    let name = match mount.as_deref() {
        Some("/") => "root".to_owned(),
        Some("/boot/efi" | "/efi") => "esp".to_owned(),
        Some(KERNELS) => "boot".to_owned(),
        Some("/boot") if filesystem == Some(Filesystem::Vfat) && !has_other_esp(resolved) => {
            "esp".to_owned()
        }
        Some("/boot") => "boot".to_owned(),
        Some(mount) => name_of(mount, NUMBERED, index),
        None => format!("{NUMBERED}{}", index + 1),
    };
    let is_locked = partition.action == PartitionAction::Keep
        && mount.is_some()
        && existing == Some(LUKS_FILESYSTEM);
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
        filesystem,
        mount,
        label: partition.label.clone(),
        subvolume: None,
        locked: is_locked.then_some(true),
        keeps: Vec::new(),
    }
}

/// Returns the name of the partition that's mounted at `mount`. It's `prefix` with a number when the
/// path can't be a name, or could be mistaken for another partition's.
fn name_of(mount: &str, prefix: &str, index: usize) -> String {
    let path = mount.trim_matches('/');
    let is_plain = path
        .chars()
        .all(|char| char.is_ascii_alphanumeric() || matches!(char, '/' | '.' | '_'));
    let name = path.replace('/', "-");
    if is_plain
        && !name.is_empty()
        && name.len() <= LONGEST_NAME
        && !RESERVED_NAMES.contains(&name.as_str())
        && !name.starts_with(prefix)
    {
        return name;
    }
    format!("{prefix}{}", index + 1)
}

/// Returns whether the EFI partition of a manual layout isn't at `/boot`.
fn has_other_esp(resolved: &Resolved) -> bool {
    let disk = resolved.config.disk.as_ref();
    let mut partitions = disk
        .and_then(|disk| disk.partitions.as_ref())
        .into_iter()
        .flatten();
    partitions.any(|partition| {
        let mount = partition.mount.as_ref().map(AbsolutePath::as_str);
        matches!(mount, Some("/boot/efi" | "/efi"))
    })
}

/// Returns the place for a bootloader on BIOS computers. MBR disks have room for it before the first
/// partition.
fn bios(resolved: &Resolved, disk: &Disk) -> Option<PlannedPartition> {
    let needs_one =
        resolved.target.firmware == Firmware::Bios && disk.table != Some(PartitionTable::Mbr);
    needs_one.then(|| create("bios", Some(BIOS_BOOT_SIZE), None, None))
}

fn automatic(resolved: &Resolved, disk: &Disk, shares_disk: bool) -> Vec<PlannedPartition> {
    let encryption = resolved.config.encryption.as_ref();
    let is_grub = resolved.loader == Bootloader::Grub;
    let is_uefi = resolved.target.firmware == Firmware::Uefi;
    let mut partitions = Vec::new();

    if !is_uefi {
        partitions.extend(bios(resolved, disk));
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
        // These bootloaders only start kernels from a FAT partition, so it holds both. Where
        // kernel-install copies them there, the distro's packages keep writing to /boot on the
        // root filesystem, as they expect.
        let mount = if resolved.uses_kernel_install() {
            "/boot/efi"
        } else {
            "/boot"
        };
        partitions.push(create(
            "esp",
            Some(BOOT_SIZE),
            Some(Filesystem::Vfat),
            Some(mount),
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
        let mount = if resolved.uses_kernel_install() {
            KERNELS
        } else {
            "/boot"
        };
        partitions.push(create(
            "boot",
            Some(BOOT_SIZE),
            Some(filesystem),
            Some(mount),
        ));
    }

    // With LVM, it's a volume next to the root.
    partitions.extend(swap(resolved, disk).filter(|_| disk.lvm != Some(true)));
    partitions.push(create("root", None, Some(resolved.filesystem), Some("/")));
    partitions
}

/// Returns the swap partition, when the config asks for one.
fn swap(resolved: &Resolved, disk: &Disk) -> Option<PlannedPartition> {
    disk.swap
        .as_ref()
        .filter(|swap| swap.kind == Some(SwapKind::Partition))?;
    let size = resolved.swap_size()?;
    Some(create("swap", Some(size.as_str()), None, None))
}

/// Returns the size of the swap on the disk, when the config asks for it.
pub(super) fn swap_size(resolved: &Resolved, disk: &Disk) -> Option<String> {
    swap(resolved, disk)?.size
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
        subvolume: None,
        locked: None,
        keeps: Vec::new(),
    }
}
