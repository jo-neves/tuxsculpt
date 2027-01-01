//! Disks: partitions, encryption, filesystems and mounting.

mod edited;
mod lvm;
mod raid;
mod shared;
mod table;

use std::fmt::Write as _;

pub(in crate::exec) use self::lvm::GROUP;
pub(in crate::exec) use self::raid::ArrayId;
pub(in crate::exec) use self::shared::{KEPT, Windows};
use self::{edited::Edited, lvm::Volumes, raid::Array, shared::Shared, table::Table};
use crate::{
    config::storage::{Filesystem, ImageFormat, PartitionTable, Subvolume, UnlockMethod},
    diagnostic::Diagnostic,
    exec::{
        Failure, TARGET,
        command::{Cmd, Runner},
        devices,
        session::journal::{Journal, Layout},
        succeeded,
    },
    plan::{Action, PartitionChange, Plan, PlannedPartition},
    resolve::Resolved,
};

/// What the names of LUKS volumes start with while installing. Others may be taken on this computer.
pub(in crate::exec) const VOLUME_PREFIX: &str = "tuxsculpt-";
/// GPT partition type for GRUB's core image.
const BIOS_BOOT: &str = "21686148-6449-6E6F-744E-656564454649";
/// GPT partition type for a boot partition next to the EFI partition, which bootloaders look for.
const EXTENDED_BOOT: &str = "BC13C2FF-59E6-4262-A352-B275FD6F7172";
const SWAP: &str = "swap";
/// The name of the EFI partition.
const ESP: &str = "esp";
/// Where the new system has the keys of its other encrypted partitions. systemd looks there too.
const KEYS: &str = "/etc/cryptsetup-keys.d";
/// The key that the new system adds its TPM2 chip with. It removes both afterwards.
pub(in crate::exec) const ENROLL_KEY: &str = "/etc/cryptsetup-keys.d/tuxsculpt-enroll.key";
/// The key that unlocks the disk again after GRUB did. The initramfs looks there for a volume with
/// this name.
pub(in crate::exec) const BOOT_KEY: &str = "/etc/cryptsetup-keys.d/root.key";
/// Holds the keyfile while it's added. It's in memory.
const NEW_KEY: &str = "/run/tuxsculpt-new-key";
/// The name of the partition with the root folder.
const ROOT: &str = "root";

/// A disk that the computer can start from.
#[derive(Debug, Clone, Copy)]
pub(in crate::exec) struct StartDisk<'a> {
    pub(in crate::exec) path: &'a str,
    /// The EFI partition's number on the disk.
    pub(in crate::exec) esp_number: Option<u32>,
    /// The EFI partition's ID.
    pub(in crate::exec) esp_id: Option<&'a str>,
    /// The number of the partition that holds a bootloader for BIOS computers, on GPT disks.
    pub(in crate::exec) bios_partition: Option<u32>,
}

/// Where a partition of the plan is. Combined disks have 1 with the same name on each.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Placed {
    /// Its name in the plan.
    name: String,
    disk: String,
    /// Such as 1 for `/dev/sda1`.
    number: Option<u32>,
    /// Its ID in `/dev/disk/by-partuuid`.
    id: String,
}

/// A partition of the plan that's on the disk.
pub(in crate::exec) struct Found<'a> {
    /// `/dev/disk/by-partuuid` lists it by this.
    pub(in crate::exec) id: &'a str,
    /// Where it's mounted on the new system.
    pub(in crate::exec) mount: Option<&'a str>,
}

/// The new system's storage.
pub(in crate::exec) struct Storage<'a> {
    runner: &'a dyn Runner,
    /// The disk to install to, or the image file.
    disk: Target,
    partitions: Vec<PlannedPartition>,
    table: PartitionTable,
    subvolumes: Vec<Subvolume>,
    /// Names of the encrypted partitions.
    encrypted: Vec<String>,
    passphrase: Option<String>,
    /// The ways to unlock the disk.
    unlock: Unlock,
    /// The volumes in the partition for the root, with LVM.
    lvm: Option<Volumes>,
    /// What the names of open LUKS volumes start with.
    volume_prefix: &'static str,
    layout: Layout,
    placed: Vec<Placed>,
    /// The disk of a dual-boot, whose partitions are kept.
    shared: Option<Shared>,
    /// Disks whose partitions are changed 1 by 1.
    edited: Option<Edited>,
    /// Disks that are combined, which all have the same partitions.
    array: Option<Array>,
    /// What has to be undone before leaving, in the order it was done.
    in_use: Vec<InUse>,
}

/// Where the new system is written to.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Target {
    Disk(String),
    /// The raw image, and the loop device it's attached to.
    Image {
        raw: String,
        device: Option<String>,
    },
}

/// Returns where an image is built before it's moved to `path`.
pub(in crate::exec) fn partial_image(path: &str) -> String {
    format!("{path}.partial")
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum InUse {
    Loop(String),
    Array(String),
    Volume(String),
    /// The group with LVM's volumes.
    Group(String),
    Mount,
}

/// The ways to unlock the disk besides its passphrase.
#[derive(Debug, Clone, Default)]
pub(in crate::exec) struct Unlock {
    /// What's in the keyfile.
    pub(in crate::exec) keyfile: Option<String>,
    pub(in crate::exec) methods: Vec<UnlockMethod>,
    /// Whether GRUB unlocks the disk too.
    pub(in crate::exec) encrypts_boot: bool,
    /// Whether home folders are encrypted, which the filesystem has to allow.
    pub(in crate::exec) encrypts_homes: bool,
}

/// Where a filesystem goes, and how it's mounted.
struct Mount {
    device: String,
    path: String,
    filesystem: Filesystem,
    options: String,
}

impl<'a> Storage<'a> {
    /// Prepares the storage that `plan` creates. Changes nothing yet.
    pub(in crate::exec) fn new(
        runner: &'a dyn Runner,
        resolved: &Resolved,
        plan: &Plan,
        passphrase: Option<&str>,
    ) -> Self {
        let disk = resolved.config.disk.as_ref();
        let image = disk
            .and_then(|disk| disk.image.as_ref()?.path.as_ref())
            .filter(|_| resolved.is_image());
        let target = match image {
            Some(path) => Target::Image {
                raw: partial_image(path),
                device: None,
            },
            None => Target::Disk(
                disk.and_then(|disk| disk.target.as_ref())
                    .map_or_default(|target| target.as_str().to_owned()),
            ),
        };
        let mut storage = Self {
            runner,
            disk: target,
            partitions: Vec::new(),
            table: PartitionTable::Gpt,
            subvolumes: Vec::new(),
            encrypted: Vec::new(),
            passphrase: passphrase.map(str::to_owned),
            unlock: Unlock::default(),
            lvm: None,
            volume_prefix: VOLUME_PREFIX,
            layout: Layout::default(),
            placed: Vec::new(),
            shared: Shared::new(resolved),
            edited: Edited::new(resolved),
            array: None,
            in_use: Vec::new(),
        };
        for step in &plan.steps {
            match &step.action {
                Action::Partition {
                    partitions, table, ..
                } => {
                    storage.partitions.clone_from(partitions);
                    storage.table = *table;
                }
                Action::Format { subvolumes, .. } => {
                    // The plan wrote it, and has nothing there when there are none.
                    storage.subvolumes =
                        serde_json::from_value(subvolumes.clone()).unwrap_or_default();
                }
                Action::Encrypt { partitions, .. } => storage.encrypted.clone_from(partitions),
                Action::CreateVolumes { swap, .. } => {
                    storage.lvm = Some(Volumes { swap: swap.clone() });
                }
                Action::Raid {
                    level,
                    backend,
                    disks,
                } => {
                    storage.array = Some(Array {
                        level: *level,
                        backend: *backend,
                        disks: disks.clone(),
                    });
                }
                _ => {}
            }
        }
        storage
    }

    /// Adds the ways to unlock the disk besides its passphrase.
    pub(in crate::exec) fn with_unlock(mut self, unlock: Unlock) -> Self {
        self.unlock = unlock;
        self
    }

    /// Writes down which partitions were created.
    pub(in crate::exec) fn remember_partitions(&self, journal: &mut Journal) {
        journal.set_layout(&self.layout);
    }

    /// Returns whether the partitions are the ones in the journal.
    pub(in crate::exec) fn has_partitions_of(&self, journal: &Journal) -> bool {
        journal.has_layout(&self.layout)
    }

    /// Uses the partitions that the running system started from, which are the ones in `installed`.
    /// It unlocked them by their own names.
    pub(in crate::exec) fn use_running(&mut self, installed: &Layout) -> Result<(), Failure> {
        self.volume_prefix = "";
        if installed.partitions.is_empty() {
            // An older tuxsculpt didn't write them down, and only knew layouts that can be read again.
            return self.find_partitions();
        }
        let devices = devices::list(self.runner)?;
        let mut placed = Vec::new();
        for planned in &self.partitions {
            let ids: Vec<_> = installed.copies(&planned.name).collect();
            let found = ids.iter().filter_map(|id| {
                let mut devices = devices.iter();
                let device = devices.find(|device| device.partuuid.as_deref() == Some(id))?;
                Some(Placed {
                    name: planned.name.clone(),
                    disk: device.disk.clone(),
                    number: table::number(&device.path),
                    id: (*id).to_owned(),
                })
            });
            let found: Vec<_> = found.collect();
            // A combined disk can be missing.
            if found.is_empty() && !ids.is_empty() {
                return Err(unexpected_partitions());
            }
            placed.extend(found);
        }
        self.placed = placed;
        self.layout = installed.clone();
        Ok(())
    }

    /// Uses the partitions that are already on the disk.
    pub(in crate::exec) fn find_partitions(&mut self) -> Result<(), Failure> {
        self.read_layout()
    }

    /// Finds the partitions of a system that was installed earlier. Returns `false` when they aren't
    /// on the disk, or aren't encrypted as planned.
    pub(in crate::exec) fn find_existing(&mut self) -> Result<bool, Failure> {
        let found = self.find_partitions();
        if !succeeded(found)? {
            return Ok(false);
        }
        if !succeeded(self.assemble())? {
            return Ok(false);
        }
        for name in self.volumes() {
            let device = self.partition_device(&name)?;
            if !succeeded(self.run("cryptsetup", ["isLuks", "--", &device]))? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Returns the btrfs subvolume with the root folder.
    pub(in crate::exec) fn root_subvolume(&self) -> Option<&str> {
        let root = self
            .subvolumes
            .iter()
            .find(|subvolume| subvolume.mount.as_str() == "/");
        root.map(|subvolume| subvolume.name.as_str())
    }

    /// Creates an empty image file and attaches it as a disk.
    pub(in crate::exec) fn create_image(&mut self, size: &str) -> Result<(), Failure> {
        let Target::Image { raw, .. } = &self.disk else {
            return Ok(());
        };
        // An interrupted install may have left one behind.
        self.run("rm", ["--force", "--", raw])?;
        self.run("truncate", ["--size", size, "--", raw])?;
        self.attach_image()
    }

    /// Attaches the image file as a disk. Does nothing for a real disk.
    pub(in crate::exec) fn attach_image(&mut self) -> Result<(), Failure> {
        let Target::Image { raw, device } = &mut self.disk else {
            return Ok(());
        };
        let attach = Cmd::new("losetup", ["--find", "--show", "--partscan", "--", raw]);
        let found = self.runner.run(&attach)?.trim().to_owned();
        self.in_use.push(InUse::Loop(found.clone()));
        *device = Some(found);
        self.run("udevadm", ["settle"])
    }

    /// Writes the finished image to `path`.
    pub(in crate::exec) fn finish_image(
        &self,
        path: &str,
        format: ImageFormat,
    ) -> Result<(), Failure> {
        let Target::Image { raw, .. } = &self.disk else {
            return Ok(());
        };
        let format = match format {
            ImageFormat::Raw => return self.run("mv", ["--force", "--", raw, path]),
            ImageFormat::Qcow2 => "qcow2",
            ImageFormat::Vhdx => "vhdx",
            ImageFormat::Vmdk => "vmdk",
        };
        // Planning checks whether `path` exists, so an unfinished file there would change the plan,
        // and the install couldn't be continued.
        let converted = format!("{path}.converted");
        self.run("qemu-img", ["convert", "-O", format, "--", raw, &converted])?;
        self.run("mv", ["--force", "--", &converted, path])?;
        self.run("rm", ["--force", "--", raw])
    }

    /// Creates the partitions, and remembers them. Replaces the partition table, unless the disk is
    /// shared with another system.
    pub(in crate::exec) fn partition(&mut self) -> Result<(), Failure> {
        self.free_replaced()?;
        if self.shared.is_some() {
            self.add_partitions()?;
            self.read_layout()?;
            // An interrupted install may have created volumes in it.
            return self.free_volumes(&[&self.partition_device(ROOT)?]);
        }
        if self.edited.is_some() {
            self.edit_partitions()?;
            return self.read_layout();
        }
        let script = script(self.table, &self.partitions, |name| self.is_combined(name));
        for disk in self.disks()? {
            self.write_table(disk, script.clone())?;
        }
        self.run("udevadm", ["settle"])?;
        self.read_layout()
    }

    /// Replaces the partition table of `disk`.
    fn write_table(&self, disk: &str, script: String) -> Result<(), Failure> {
        let options = ["--wipe", "always", "--wipe-partitions", "always", "--"];
        let write = Cmd::new("sfdisk", options.into_iter().chain([disk]));
        self.runner
            .run(&write.input(script).must_finish())
            .map(|_| ())
    }

    /// Adds partitions to the table of `disk`, and leaves the others as they are.
    fn append(&self, disk: &str, script: String) -> Result<(), Failure> {
        let options = ["--append", "--wipe", "never", "--wipe-partitions", "always"];
        let write = Cmd::new("sfdisk", options.into_iter().chain(["--", disk]));
        self.runner
            .run(&write.input(script).must_finish())
            .map(|_| ())
    }

    /// Reads which partitions are on the disk.
    fn read_layout(&mut self) -> Result<(), Failure> {
        let mut layout = Layout::default();
        if self.edited.is_some() {
            self.placed = self.find_edited()?;
            for placed in &self.placed {
                layout.add(&placed.name, 0, &placed.id);
            }
        } else {
            let mut found = Vec::new();
            for (copy, disk) in self.disks()?.into_iter().enumerate() {
                let placed = self.find_on(disk)?;
                for placed in &placed {
                    layout.add(&placed.name, copy, &placed.id);
                }
                found.extend(placed);
            }
            self.placed = found;
        }
        self.layout = layout;
        Ok(())
    }

    /// Returns the disks that get the same partitions.
    fn disks(&self) -> Result<Vec<&str>, Failure> {
        match &self.array {
            Some(array) => Ok(array.disks.iter().map(String::as_str).collect()),
            None => Ok(vec![self.device()?]),
        }
    }

    /// Returns what's known about the partitions, to find them again later.
    pub(in crate::exec) fn layout(&self) -> &Layout {
        &self.layout
    }

    /// Returns the IDs of the partitions called `name`, 1 for each disk.
    pub(super) fn ids_of(&self, name: &str) -> impl Iterator<Item = &str> {
        self.layout.copies(name)
    }

    /// Finds the plan's partitions on `disk`, which has all of them.
    fn find_on(&self, disk: &str) -> Result<Vec<Placed>, Failure> {
        let table = Table::read(self.runner, disk)?;
        let entries = if let Some(shared) = &self.shared {
            self.match_shared(shared, &table)
        } else {
            // They're in the same order as in the plan.
            let entries: Vec<_> = table.matching(|_| true).collect();
            (entries.len() == self.partitions.len()).then_some(entries)
        };
        let entries = entries.ok_or_else(unexpected_partitions)?;
        let placed = self.partitions.iter().zip(entries);
        let placed = placed.map(|(planned, entry)| Placed {
            name: planned.name.clone(),
            disk: disk.to_owned(),
            number: entry.number(),
            id: table.id(entry),
        });
        Ok(placed.collect())
    }

    /// Finds a partition of the plan on the disk. `None` before it was created.
    pub(in crate::exec) fn find(&self, name: &str) -> Option<Found<'_>> {
        let placed = self.placed.iter().find(|placed| placed.name == name)?;
        let planned = self
            .partitions
            .iter()
            .find(|partition| partition.name == name);
        Some(Found {
            id: &placed.id,
            mount: planned.and_then(|partition| partition.mount.as_deref()),
        })
    }

    /// Returns the disk that the computer starts from, and the others that can do the same.
    pub(in crate::exec) fn start_disks(
        &self,
    ) -> Result<(StartDisk<'_>, Vec<StartDisk<'_>>), Failure> {
        let on = |path| {
            let find = |name| {
                let mut placed = self.placed.iter();
                placed.find(|placed| placed.name == name && placed.disk == path)
            };
            let esp = find(ESP);
            StartDisk {
                path,
                esp_number: esp.and_then(|esp| esp.number),
                esp_id: esp.map(|esp| esp.id.as_str()),
                bios_partition: find("bios").and_then(|bios| bios.number),
            }
        };
        // With partitions on several disks, only 1 has what the computer starts from.
        let starts = ["bios", ESP].into_iter().map(|name| self.copies(name));
        let mut starts = starts.max_by_key(Vec::len).unwrap_or_default();
        if starts.is_empty() && self.array.is_some() {
            // MBR disks have room for a bootloader outside the partitions.
            starts = self.copies(ROOT);
        }
        let mut disks = starts.into_iter().map(|placed| on(placed.disk.as_str()));
        match disks.next() {
            Some(first) => Ok((first, disks.collect())),
            None => Ok((on(self.device()?), Vec::new())),
        }
    }

    /// Finds what would stop the changes to disks that keep something. Changes nothing.
    pub(in crate::exec) fn disk_problems(&self) -> Result<Vec<Diagnostic>, Failure> {
        let mut problems = self.shared_disk_problems()?;
        problems.extend(self.edit_problems()?);
        Ok(problems)
    }

    /// Encrypts the partitions, and opens them.
    pub(in crate::exec) fn encrypt(&mut self) -> Result<(), Failure> {
        for name in self.new_volumes() {
            let device = self.partition_device(&name)?;
            let format = ["luksFormat", "--type", "luks2", "--batch-mode"];
            let format = format.iter().chain(self.key_options()).copied();
            let format = format.chain(["--key-file", "-", "--", &device]);
            self.runner
                .run(&Cmd::new("cryptsetup", format).input(self.passphrase()?))?;
        }
        self.open()
    }

    /// Returns how keys are protected. GRUB can't read the other ways to turn a passphrase into a key,
    /// and someone may have to type the recovery key there.
    fn key_options(&self) -> &'static [&'static str] {
        if self.unlock.encrypts_boot {
            &["--pbkdf", "pbkdf2"]
        } else {
            &[]
        }
    }

    /// Unlocks the encrypted partitions.
    pub(in crate::exec) fn open(&mut self) -> Result<(), Failure> {
        for name in self.volumes() {
            let device = self.partition_device(&name)?;
            let volume = format!("{}{name}", self.volume_prefix);
            let open = ["open", "--key-file", "-", "--", &device, &volume];
            self.runner
                .run(&Cmd::new("cryptsetup", open).input(self.passphrase()?))?;
            self.in_use.push(InUse::Volume(volume));
        }
        Ok(())
    }

    /// Returns the ID of an encrypted partition, which the new system unlocks it by.
    pub(in crate::exec) fn luks_id(&self, name: &str) -> Result<String, Failure> {
        self.read(
            "cryptsetup",
            ["luksUUID", "--", &self.partition_device(name)?],
        )
    }

    /// Creates the filesystems. Partitions that are cleared keep theirs.
    pub(in crate::exec) fn format(&mut self) -> Result<(), Failure> {
        let cleared = |partition: &&PlannedPartition| partition.change == PartitionChange::Clear;
        if let Some(partition) = self.partitions.iter().find(cleared).cloned() {
            self.clear(&partition)?;
        }
        for partition in &self.partitions {
            if matches!(
                partition.change,
                PartitionChange::Keep | PartitionChange::Delete | PartitionChange::Clear
            ) {
                continue;
            }
            if partition.name == SWAP {
                if !self.is_encrypted(SWAP) {
                    self.run("mkswap", ["--", &self.partition_device(SWAP)?])?;
                }
                continue;
            }
            let Some(filesystem) = partition.filesystem else {
                continue;
            };
            let (program, options): (_, &[&str]) = match filesystem {
                Filesystem::Ext4 => ("mkfs.ext4", &["-F", "-q"]),
                Filesystem::Btrfs => ("mkfs.btrfs", &["--force", "--quiet"]),
                Filesystem::Xfs => ("mkfs.xfs", &["-f", "-q"]),
                Filesystem::F2fs => ("mkfs.f2fs", &["-f", "-q"]),
                Filesystem::Vfat => ("mkfs.fat", &["-F", "32"]),
                // Refused before anything is changed.
                Filesystem::Zfs => continue,
            };
            let mut options = options.to_vec();
            if self.unlock.encrypts_homes
                && matches!(filesystem, Filesystem::Ext4 | Filesystem::F2fs)
            {
                options.extend(["-O", "encrypt"]);
            }
            if let Some(label) = &partition.label {
                options.extend([label_option(filesystem), label]);
            }
            let mut devices = vec![self.filesystem_device(&partition.name)?];
            if let Some((spread, members)) = self.native_raid(&partition.name) {
                options.extend(spread);
                devices = members;
            }
            let args = options.iter().copied().chain(["--"]);
            self.run(program, args.chain(devices.iter().map(String::as_str)))?;
            if partition.name == ESP {
                self.format_other_esps(&options, &devices[0])?;
            }
        }
        if self.has_swap_volume() {
            self.run("mkswap", ["--", &self.volume(SWAP)?])?;
        }
        self.create_subvolumes()
    }

    /// Erases everything on a btrfs partition, except the subvolumes that it keeps.
    fn clear(&mut self, partition: &PlannedPartition) -> Result<(), Failure> {
        let device = self.filesystem_device(&partition.name)?;
        self.run("mkdir", ["--parents", "--", TARGET])?;
        self.run("mount", ["--options", "subvolid=5", "--", &device, TARGET])?;
        self.in_use.push(InUse::Mount);
        // If one isn't there, something else is wrong, and nothing may be erased.
        for name in &partition.keeps {
            self.run(
                "btrfs",
                ["subvolume", "show", "--", &format!("{TARGET}/{name}")],
            )?;
        }
        // The default one can't be deleted.
        self.run("btrfs", ["subvolume", "set-default", "5", TARGET])?;
        let list = self
            .runner
            .run(&Cmd::new("btrfs", ["subvolume", "list", TARGET]))?;
        let is_kept = |path: &str| {
            let mut kept = partition.keeps.iter();
            kept.any(|name| {
                let inside = path.strip_prefix(name.as_str());
                inside.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            })
        };
        let paths = list
            .lines()
            .filter_map(|line| Some(line.split_once(" path ")?.1));
        let mut deleted: Vec<_> = paths.filter(|path| !is_kept(path)).collect();
        // Inner ones first, because the others aren't empty before.
        deleted.sort_unstable_by(|a, b| b.cmp(a));
        for path in deleted {
            self.run(
                "btrfs",
                ["subvolume", "delete", "--", &format!("{TARGET}/{path}")],
            )?;
        }
        let kept: Vec<_> = partition
            .keeps
            .iter()
            .map(|name| without_patterns(name))
            .collect();
        let mut others = vec![TARGET, "-mindepth", "1", "-maxdepth", "1"];
        for name in &kept {
            others.extend(["!", "-name", name]);
        }
        others.extend([
            "-exec",
            "rm",
            "--recursive",
            "--force",
            "--one-file-system",
            "--",
            "{}",
            "+",
        ]);
        self.run("find", others)?;
        // The new system needs the room, which btrfs only frees in the background.
        self.run("btrfs", ["subvolume", "sync", TARGET])?;
        self.run("umount", ["--", TARGET])?;
        self.in_use.pop();
        Ok(())
    }

    /// Formats the EFI partitions of the other combined disks like the one on `first`. They get its ID,
    /// so that the new system mounts whichever is there.
    fn format_other_esps(&self, options: &[&str], first: &str) -> Result<(), Failure> {
        let others = self.copies(ESP).into_iter().skip(1);
        let others: Vec<_> = others.map(|placed| by_id(&placed.id)).collect();
        if others.is_empty() {
            return Ok(());
        }
        let id = self.filesystem_id(first)?.replace('-', "");
        for device in &others {
            let args = options.iter().copied().chain(["-i", &id, "--", device]);
            self.run("mkfs.fat", args)?;
        }
        Ok(())
    }

    fn create_subvolumes(&mut self) -> Result<(), Failure> {
        let kept: Vec<_> = self
            .partitions
            .iter()
            .flat_map(|partition| &partition.keeps)
            .collect();
        let is_new = |name: &&str| !kept.iter().any(|kept| kept.as_str() == *name);
        if self.subvolumes.is_empty() {
            return Ok(());
        }
        let device = self.filesystem_device("root")?;
        self.run("mkdir", ["--parents", "--", TARGET])?;
        self.run("mount", ["--", &device, TARGET])?;
        self.in_use.push(InUse::Mount);
        let mut names: Vec<_> = self
            .subvolumes
            .iter()
            .map(|subvolume| subvolume.name.trim_matches('/'))
            .filter(is_new)
            .collect();
        // Outer ones first, because a subvolume can't replace the folder of an inner one.
        names.sort_unstable();
        for name in names {
            if let Some((folder, _)) = name.rsplit_once('/') {
                self.run("mkdir", ["--parents", "--", &format!("{TARGET}/{folder}")])?;
            }
            let path = format!("{TARGET}/{name}");
            self.run("btrfs", ["subvolume", "create", "--", &path])?;
        }
        self.run("umount", ["--", TARGET])?;
        self.in_use.pop();
        Ok(())
    }

    /// Mounts the whole new system.
    pub(in crate::exec) fn mount(&mut self) -> Result<(), Failure> {
        for mount in self.mounts()? {
            self.mount_one(&mount)?;
        }
        self.keep_fallback()
    }

    fn mount_one(&mut self, mount: &Mount) -> Result<(), Failure> {
        let target = format!("{TARGET}{}", mount.path.trim_end_matches('/'));
        self.run("mkdir", ["--parents", "--", &target])?;
        self.run(
            "mount",
            ["--options", &mount.options, "--", &mount.device, &target],
        )?;
        if !self.in_use.contains(&InUse::Mount) {
            self.in_use.push(InUse::Mount);
        }
        Ok(())
    }

    /// Returns every mount, with parents before what's inside them.
    fn mounts(&self) -> Result<Vec<Mount>, Failure> {
        let mut mounts = Vec::new();
        for partition in &self.partitions {
            let (Some(filesystem), Some(path)) = (partition.filesystem, &partition.mount) else {
                continue;
            };
            let device = self.filesystem_device(&partition.name)?;
            if partition.name == "root" && !self.subvolumes.is_empty() {
                let mut add = |path: &str, name: &str| {
                    mounts.push(Mount {
                        device: device.clone(),
                        path: path.to_owned(),
                        filesystem,
                        options: format!("rw,relatime,subvol=/{name}"),
                    });
                };
                for subvolume in &self.subvolumes {
                    add(subvolume.mount.as_str(), &subvolume.name);
                }
                if self
                    .subvolumes
                    .iter()
                    .all(|subvolume| subvolume.mount.as_str() != "/")
                {
                    add("/", "");
                }
                continue;
            }
            let mut options = "rw,relatime".to_owned();
            if filesystem == Filesystem::Vfat {
                // It has no file permissions of its own, and holds files others can't read.
                options.push_str(",umask=0077");
            }
            if let Some(subvolume) = &partition.subvolume {
                let _ = write!(options, ",subvol=/{subvolume}");
            }
            mounts.push(Mount {
                device,
                path: path.clone(),
                filesystem,
                options,
            });
        }
        mounts.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(mounts)
    }

    /// Returns where the filesystems are mounted that can have labels for `SELinux`, and where the
    /// others are.
    pub(in crate::exec) fn mount_points(&self) -> Result<(Vec<String>, Vec<String>), Failure> {
        let mounts = self.mounts()?.into_iter();
        let (unlabeled, labeled): (Vec<_>, Vec<_>) =
            mounts.partition(|mount| mount.filesystem == Filesystem::Vfat);
        let paths = |mounts: Vec<Mount>| mounts.into_iter().map(|mount| mount.path).collect();
        Ok((paths(labeled), paths(unlabeled)))
    }

    /// Returns the new system's `/etc/fstab`.
    pub(in crate::exec) fn fstab(&self) -> Result<String, Failure> {
        let mut fstab = "# Written by tuxsculpt.\n".to_owned();
        for mount in self.mounts()? {
            let id = self.filesystem_id(&mount.device)?;
            let name = mount.filesystem.driver();
            let check = match mount.filesystem {
                Filesystem::Ext4 if mount.path == "/" => 1,
                Filesystem::Ext4 | Filesystem::Vfat => 2,
                // These check themselves, except F2FS, which isn't checked.
                Filesystem::Btrfs | Filesystem::Xfs | Filesystem::Zfs | Filesystem::F2fs => 0,
            };
            let path = mount.path.replace(' ', "\\040");
            let _ = writeln!(fstab, "UUID={id} {path} {name} {} 0 {check}", mount.options);
        }
        if self
            .partitions
            .iter()
            .any(|partition| partition.name == SWAP)
        {
            let device = if self.is_encrypted(SWAP) {
                format!("/dev/mapper/{SWAP}")
            } else {
                format!(
                    "UUID={}",
                    self.filesystem_id(&self.partition_device(SWAP)?)?
                )
            };
            let _ = writeln!(fstab, "{device} none swap defaults 0 0");
        }
        if self.has_swap_volume() {
            let _ = writeln!(fstab, "{} none swap defaults 0 0", self.volume(SWAP)?);
        }
        Ok(fstab)
    }

    /// Returns where the kernel finds what it saved in swap when it hibernated, if it can still be read
    /// after a restart.
    pub(in crate::exec) fn resume_device(&self) -> Result<Option<String>, Failure> {
        if self.has_swap_volume() {
            return self.volume(SWAP).map(Some);
        }
        let mut partitions = self.partitions.iter();
        if self.is_encrypted(SWAP) || !partitions.any(|partition| partition.name == SWAP) {
            return Ok(None);
        }
        let id = self.filesystem_id(&self.partition_device(SWAP)?)?;
        Ok(Some(format!("UUID={id}")))
    }

    /// Returns where the root is, when it's one of LVM's volumes.
    pub(in crate::exec) fn root_volume(&self) -> Result<Option<String>, Failure> {
        let volumes = self.lvm.as_ref();
        volumes.map(|_| self.volume(ROOT)).transpose()
    }

    /// Returns where encrypted swap is, which gets a new random key on each start.
    pub(in crate::exec) fn encrypted_swap(&self) -> Option<String> {
        if !self.is_encrypted(SWAP) {
            return None;
        }
        if self.is_combined(SWAP) {
            return Some(raid::device(SWAP));
        }
        let id = self.layout.partitions.get(SWAP)?;
        Some(format!("PARTUUID={id}"))
    }

    /// Returns the encrypted partitions with data, which the new system unlocks after its root.
    pub(in crate::exec) fn data_volumes(&self) -> Result<Vec<DataVolume>, Failure> {
        let names = self.volumes().into_iter().filter(|name| name != ROOT);
        names
            .map(|name| {
                Ok(DataVolume {
                    source: format!("UUID={}", self.luks_id(&name)?),
                    key: format!("{KEYS}/{name}.key"),
                    name,
                })
            })
            .collect()
    }

    /// Adds the other ways to unlock the root. Running it again changes nothing.
    fn add_ways_to_unlock(&self) -> Result<(), Failure> {
        if !self.is_encrypted(ROOT) {
            return Ok(());
        }
        let device = self.partition_device(ROOT)?;
        if let Some(keyfile) = &self.unlock.keyfile {
            self.add_typed_key(&device, keyfile)?;
        }
        if self.unlock.methods.contains(&UnlockMethod::Tpm2) {
            self.create_key(&device, &format!("{TARGET}{ENROLL_KEY}"))?;
        }
        if self.unlock.encrypts_boot {
            self.create_key(&device, &format!("{TARGET}{BOOT_KEY}"))?;
        }
        Ok(())
    }

    /// Lets `key` unlock the root.
    pub(in crate::exec) fn add_recovery_key(&self, key: &str) -> Result<(), Failure> {
        self.add_typed_key(&self.partition_device(ROOT)?, key)
    }

    /// Lets text unlock `device`.
    fn add_typed_key(&self, device: &str, key: &str) -> Result<(), Failure> {
        let save = ["--mode", "0600", "--", "/dev/stdin", NEW_KEY];
        self.runner.run(&Cmd::new("install", save).input(key))?;
        let added = self.add_key(device, NEW_KEY);
        let remove = Cmd::new("rm", ["--force", "--", NEW_KEY]);
        self.runner.run(&remove.must_finish())?;
        added
    }

    /// Lets the security key that's plugged in unlock the root. It blinks until someone touches it.
    pub(in crate::exec) fn add_security_key(&self) -> Result<(), Failure> {
        if !self.unlock.methods.contains(&UnlockMethod::Fido2) {
            return Ok(());
        }
        let device = self.partition_device(ROOT)?;
        let add = [
            "--unlock-key-file=/dev/stdin",
            "--wipe-slot=fido2",
            "--fido2-device=auto",
            "--fido2-with-client-pin=no",
            &device,
        ];
        let add = Cmd::new("systemd-cryptenroll", add).input(self.passphrase()?);
        self.runner.run(&add).map(|_| ())
    }

    /// Creates a key for each encrypted partition with data, so that 1 passphrase unlocks everything.
    /// The keys are on the root, which is encrypted too.
    pub(in crate::exec) fn create_keys(&self) -> Result<(), Failure> {
        self.add_ways_to_unlock()?;
        for volume in self.data_volumes()? {
            let device = self.partition_device(&volume.name)?;
            self.create_key(&device, &format!("{TARGET}{}", volume.key))?;
        }
        Ok(())
    }

    /// Creates a random key at `key` that unlocks `device`, unless there's one already.
    fn create_key(&self, device: &str, key: &str) -> Result<(), Failure> {
        let test = ["open", "--test-passphrase", "--key-file", key, "--", device];
        if succeeded(self.run("cryptsetup", test))? {
            return Ok(());
        }
        let folder = format!("{TARGET}{KEYS}");
        self.run("install", ["--directory", "--mode", "0700", "--", &folder])?;
        let output = format!("of={key}");
        let create = [
            "if=/dev/urandom",
            &output,
            "bs=64",
            "count=1",
            "status=none",
        ];
        self.run("dd", create)?;
        self.run("chmod", ["0400", "--", key])?;
        self.add_key(device, key)
    }

    /// Lets the key in the file `key` unlock `device`, unless it does already.
    fn add_key(&self, device: &str, key: &str) -> Result<(), Failure> {
        let test = ["open", "--test-passphrase", "--key-file", key, "--", device];
        if succeeded(self.run("cryptsetup", test))? {
            return Ok(());
        }
        let add = ["luksAddKey", "--batch-mode"]
            .into_iter()
            .chain(self.key_options().iter().copied())
            .chain(["--key-file", "-", "--", device, key]);
        let add = Cmd::new("cryptsetup", add).input(self.passphrase()?);
        self.runner.run(&add).map(|_| ())
    }

    /// Returns the new system's `/etc/crypttab`, with its encrypted swap and data. The initramfs
    /// unlocks the root.
    pub(in crate::exec) fn crypttab(&self) -> Result<String, Failure> {
        let mut crypttab = self.encrypted_swap().map_or_default(|source| {
            format!("{SWAP} {source} /dev/urandom swap,cipher=aes-xts-plain64,size=512\n")
        });
        for DataVolume { name, source, key } in self.data_volumes()? {
            let _ = writeln!(crypttab, "{name} {source} {key} luks");
        }
        Ok(crypttab)
    }

    /// Returns the line of `/etc/crypttab` that unlocks an encrypted root, for initramfs tools
    /// that read it from there. Empty when the root isn't encrypted.
    pub(in crate::exec) fn root_crypttab(&self) -> Result<String, Failure> {
        if !self.is_encrypted("root") {
            return Ok(String::new());
        }
        // "initramfs" puts it there even when the unlocked volume has another name right now.
        Ok(format!(
            "root UUID={} none luks,initramfs\n",
            self.luks_id("root")?
        ))
    }

    /// Returns the ID of the root filesystem.
    pub(in crate::exec) fn root_id(&self) -> Result<String, Failure> {
        self.filesystem_id(&self.filesystem_device("root")?)
    }

    /// Unmounts, locks and detaches everything. Continues after a failure, and returns the first
    /// one.
    pub(in crate::exec) fn release(&mut self) -> Result<(), Failure> {
        let mut result = if self.in_use.contains(&InUse::Mount) {
            self.restore_fallback()
        } else {
            Ok(())
        };
        while let Some(used) = self.in_use.pop() {
            let command = match used {
                InUse::Group(group) => Self::deactivate(&group),
                InUse::Mount => Cmd::new("umount", ["--recursive", "--", TARGET]),
                InUse::Array(device) => Cmd::new("mdadm", ["--stop", &device]),
                InUse::Volume(name) => Cmd::new("cryptsetup", ["close", "--", &name]),
                InUse::Loop(device) => Cmd::new("losetup", ["--detach", &device]),
            };
            let released = self.runner.run(&command.must_finish());
            result = result.and(released.map(|_| ()));
        }
        result
    }

    /// Returns the disk's path, or the loop device's.
    pub(in crate::exec) fn device(&self) -> Result<&str, Failure> {
        match &self.disk {
            Target::Disk(device)
            | Target::Image {
                device: Some(device),
                ..
            } => Ok(device),
            Target::Image { device: None, .. } => Err(Failure::problem(
                "image_not_attached",
                "The disk image isn't attached.".to_owned(),
            )),
        }
    }

    pub(in crate::exec) fn is_encrypted(&self, name: &str) -> bool {
        let mut kept = self.partitions.iter().filter(|planned| planned.is_locked());
        self.encrypted.iter().any(|encrypted| encrypted == name)
            || kept.any(|planned| planned.name == name)
    }

    /// Returns the names of the partitions that the passphrase unlocks.
    fn volumes(&self) -> Vec<String> {
        let kept = self.partitions.iter().filter(|planned| planned.is_locked());
        let kept = kept.map(|planned| planned.name.clone());
        self.new_volumes().into_iter().chain(kept).collect()
    }

    /// Returns the names of the partitions that get encrypted with the passphrase.
    fn new_volumes(&self) -> Vec<String> {
        let names = self.encrypted.iter().filter(|name| *name != SWAP);
        names.cloned().collect()
    }

    /// Returns the path of a partition, or of the array it's in.
    fn partition_device(&self, name: &str) -> Result<String, Failure> {
        if self.is_combined(name) {
            return Ok(raid::device(name));
        }
        let id = self.find(name).map(|found| found.id).ok_or_else(|| {
            Failure::problem(
                "unexpected_partitions",
                format!("The partition \"{name}\" wasn't created."),
            )
        })?;
        Ok(by_id(id))
    }

    /// Returns where a partition's filesystem is, which is inside the encryption if there's any.
    fn filesystem_device(&self, name: &str) -> Result<String, Failure> {
        if name == ROOT && self.lvm.is_some() {
            return self.volume(ROOT);
        }
        self.container_device(name)
    }

    /// Returns where a partition's contents are, unlocked if it's encrypted.
    fn container_device(&self, name: &str) -> Result<String, Failure> {
        if self.is_encrypted(name) {
            return Ok(format!("/dev/mapper/{}{name}", self.volume_prefix));
        }
        self.partition_device(name)
    }

    fn filesystem_id(&self, device: &str) -> Result<String, Failure> {
        self.read(
            "blkid",
            ["--match-tag", "UUID", "--output", "value", "--", device],
        )
    }

    fn passphrase(&self) -> Result<String, Failure> {
        self.passphrase.clone().ok_or_else(|| {
            Failure::problem("missing_secret", "The disk needs a passphrase.".to_owned())
        })
    }

    fn run<'b>(
        &self,
        program: &str,
        args: impl IntoIterator<Item = &'b str>,
    ) -> Result<(), Failure> {
        self.runner.run(&Cmd::new(program, args)).map(|_| ())
    }

    /// Runs a command that has to print something, and returns that.
    fn read<'b>(
        &self,
        program: &str,
        args: impl IntoIterator<Item = &'b str>,
    ) -> Result<String, Failure> {
        let output = self.runner.run(&Cmd::new(program, args))?;
        let output = output.trim();
        if output.is_empty() {
            return Err(Failure::problem(
                "command_failed",
                format!("{program} didn't return an ID."),
            ));
        }
        Ok(output.to_owned())
    }
}

/// An encrypted partition that isn't the root.
pub(in crate::exec) struct DataVolume {
    /// What it's called when it's unlocked.
    pub(in crate::exec) name: String,
    /// Its partition, by ID.
    pub(in crate::exec) source: String,
    /// The file on the new system that unlocks it.
    pub(in crate::exec) key: String,
}

/// Returns a file name that `find` only matches with itself.
fn without_patterns(name: &str) -> String {
    let mut escaped = String::new();
    for char in name.chars() {
        if matches!(char, '*' | '?' | '[' | ']' | '\\') {
            escaped.push('\\');
        }
        escaped.push(char);
    }
    escaped
}

fn by_id(id: &str) -> String {
    format!("/dev/disk/by-partuuid/{id}")
}

/// Returns the partition table with `partitions`, as `sfdisk` reads it. The ones that `is_combined`
/// chooses are parts of an array.
fn script<'p>(
    table: PartitionTable,
    partitions: impl IntoIterator<Item = &'p PlannedPartition> + Clone,
    is_combined: impl Fn(&str) -> bool,
) -> String {
    let is_mbr = table == PartitionTable::Mbr;
    let mut script = if is_mbr {
        "label: dos\n"
    } else {
        "label: gpt\n"
    }
    .to_owned();
    // Old BIOS computers may only start from a disk that has a partition marked for it.
    let start = ["boot", "root"].into_iter().find(|name| {
        let mut partitions = partitions.clone().into_iter();
        partitions.any(|partition| partition.name == *name)
    });
    for partition in partitions {
        if let Some(size) = &partition.size {
            let _ = write!(script, "size={size}, ");
        }
        script.push_str(&description(
            partition,
            is_mbr,
            is_combined(&partition.name),
        ));
        if is_mbr && Some(partition.name.as_str()) == start {
            script.push_str(", bootable");
        }
        script.push('\n');
    }
    script
}

/// Returns a partition's type and name, as `sfdisk` reads them. MBR tables have no names.
fn description(partition: &PlannedPartition, is_mbr: bool, is_combined: bool) -> String {
    let kind = match partition.name.as_str() {
        _ if is_combined => "raid",
        "esp" => "uefi",
        "bios" => BIOS_BOOT,
        SWAP => "swap",
        "boot" if !is_mbr && partition.filesystem == Some(Filesystem::Vfat) => EXTENDED_BOOT,
        _ => "linux",
    };
    if is_mbr {
        return format!("type={kind}");
    }
    format!("type={kind}, name=\"{}\"", label(&partition.name))
}

fn unexpected_partitions() -> Failure {
    Failure::problem(
        "unexpected_partitions",
        "The disk doesn't have the partitions that tuxsculpt created.".to_owned(),
    )
}

/// Returns the option that names a filesystem.
fn label_option(filesystem: Filesystem) -> &'static str {
    match filesystem {
        Filesystem::Vfat => "-n",
        Filesystem::F2fs => "-l",
        _ => "-L",
    }
}

/// Returns the name that a partition gets on the disk.
fn label(name: &str) -> String {
    format!("tuxsculpt-{name}")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::exec::testing::{Recorder, plan_for, resolved};

    const PASSPHRASE: &str = "correct horse";

    fn partition(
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

    fn partitions() -> Vec<PlannedPartition> {
        vec![
            partition(
                "esp",
                Some("512M"),
                Some(Filesystem::Vfat),
                Some("/boot/efi"),
            ),
            partition("boot", Some("1G"), Some(Filesystem::Ext4), Some("/boot")),
            partition("swap", Some("4G"), None, None),
            partition("root", None, Some(Filesystem::Ext4), Some("/")),
        ]
    }

    fn table() -> String {
        json!({ "partitiontable": { "label": "gpt", "id": "X", "partitions": [
            { "node": "/dev/sda1", "uuid": "AAAA-1" },
            { "node": "/dev/sda2", "uuid": "AAAA-2" },
            { "node": "/dev/sda3", "uuid": "AAAA-3" },
            { "node": "/dev/sda4", "uuid": "AAAA-4" },
        ] } })
        .to_string()
    }

    fn recorder() -> Recorder {
        Recorder::default()
            .answer("sfdisk --json", &table())
            .answer("losetup --find", "/dev/loop7\n")
            .answer("blkid", "1111-2222\n")
    }

    fn on(
        runner: &Recorder,
        disk: Target,
        partitions: Vec<PlannedPartition>,
        table: PartitionTable,
    ) -> Storage<'_> {
        Storage {
            runner,
            disk,
            partitions,
            table,
            subvolumes: Vec::new(),
            encrypted: Vec::new(),
            passphrase: None,
            unlock: Unlock::default(),
            lvm: None,
            volume_prefix: VOLUME_PREFIX,
            layout: Layout::default(),
            placed: Vec::new(),
            shared: None,
            edited: None,
            array: None,
            in_use: Vec::new(),
        }
    }

    #[test]
    fn the_plan_says_what_to_create() {
        let changes = json!({
            "disk": { "target": "image", "image": { "path": "/x/out.raw", "size": "8G" } },
            "encryption": { "luks": true, "passphrase": { "secret": "disk" } },
        });
        let runner = recorder();
        let storage = Storage::new(
            &runner,
            &resolved(&changes),
            &plan_for(&changes),
            Some(PASSPHRASE),
        );
        let raw = "/x/out.raw.partial".to_owned();
        assert_eq!(storage.disk, Target::Image { raw, device: None });
        assert!(
            storage
                .partitions
                .iter()
                .any(|partition| partition.name == "root")
        );
        assert!(storage.is_encrypted("root"));
    }

    fn storage(runner: &Recorder) -> Storage<'_> {
        let disk = Target::Disk("/dev/disk/by-id/x".to_owned());
        on(runner, disk, partitions(), PartitionTable::Gpt)
    }

    fn encrypted(runner: &Recorder) -> Storage<'_> {
        Storage {
            encrypted: vec!["swap".to_owned(), "root".to_owned()],
            passphrase: Some(PASSPHRASE.to_owned()),
            ..storage(runner)
        }
    }

    #[test]
    fn partitions_are_written_in_one_command() {
        let runner = recorder();
        let mut storage = storage(&runner);
        storage.partition().unwrap();
        let command = runner.find("sfdisk --wipe");
        assert!(command.to_string().ends_with("-- /dev/disk/by-id/x"));
        for line in [
            "label: gpt\n",
            "size=512M, type=uefi, name=\"tuxsculpt-esp\"\n",
            "size=4G, type=swap, name=\"tuxsculpt-swap\"\n",
            "\ntype=linux, name=\"tuxsculpt-root\"\n",
        ] {
            assert!(command.has_input(line), "{line}");
        }
        assert_eq!(storage.layout.partitions["root"], "aaaa-4");
    }

    #[test]
    fn old_partition_tables_have_no_names_and_one_start_partition() {
        let dos = json!({ "partitiontable": { "label": "dos", "id": "0x1a2b3c4d", "partitions": [{ "node": "/dev/sda1" }] } });
        let runner = Recorder::default().answer("sfdisk --json", &dos.to_string());
        let root = partition("root", None, Some(Filesystem::Ext4), Some("/"));
        let disk = Target::Disk("/dev/sda".to_owned());
        let mut storage = on(&runner, disk, vec![root], PartitionTable::Mbr);
        storage.partition().unwrap();
        assert!(
            runner
                .find("sfdisk --wipe")
                .has_input("label: dos\ntype=linux, bootable\n")
        );
        assert_eq!(storage.layout.partitions["root"], "1a2b3c4d-01");
    }

    #[test]
    fn a_table_that_does_not_match_stops_the_install() {
        let runner = Recorder::default().answer(
            "sfdisk --json",
            r#"{"partitiontable":{"label":"gpt","partitions":[]}}"#,
        );
        assert!(storage(&runner).partition().is_err());
    }

    #[test]
    fn the_passphrase_is_only_passed_as_input() {
        let runner = recorder();
        let mut storage = encrypted(&runner);
        storage.partition().unwrap();
        storage.encrypt().unwrap();
        let format = runner.find("luksFormat");
        assert!(format.has_input(PASSPHRASE));
        assert!(format.to_string().ends_with("/dev/disk/by-partuuid/aaaa-4"));
        assert!(runner.find("cryptsetup open").has_input(PASSPHRASE));
        assert!(!runner.lines().concat().contains(PASSPHRASE));
        // Swap gets a new random key on each start instead.
        assert!(!runner.lines().concat().contains("aaaa-3"));
    }

    #[test]
    fn filesystems_go_inside_encryption() {
        let runner = recorder();
        let mut storage = encrypted(&runner);
        storage.partition().unwrap();
        storage.encrypt().unwrap();
        storage.format().unwrap();
        runner.find("mkfs.fat -F 32 -- /dev/disk/by-partuuid/aaaa-1");
        runner.find("mkfs.ext4 -F -q -- /dev/mapper/tuxsculpt-root");
        assert!(!runner.lines().concat().contains("mkswap"));
    }

    #[test]
    fn parents_are_mounted_first_and_everything_is_undone_in_reverse() {
        let runner = recorder();
        let mut storage = encrypted(&runner);
        storage.partition().unwrap();
        storage.encrypt().unwrap();
        storage.mount().unwrap();
        let targets: Vec<_> = runner
            .lines()
            .iter()
            .filter(|line| line.starts_with("mount "))
            .map(|line| {
                line.rsplit(' ')
                    .next()
                    .unwrap()
                    .trim_start_matches(TARGET)
                    .to_owned()
            })
            .collect();
        assert_eq!(targets, ["", "/boot", "/boot/efi"]);
        runner.commands.borrow_mut().clear();
        storage.release().unwrap();
        assert_eq!(
            runner.lines(),
            [
                format!("umount --recursive -- {TARGET}"),
                "cryptsetup close -- tuxsculpt-root".to_owned(),
            ]
        );
        runner.commands.borrow_mut().clear();
        storage.release().unwrap();
        assert_eq!(runner.lines(), [""; 0]);
    }

    #[test]
    fn everything_is_released_even_when_a_part_fails() {
        let runner = recorder().fail("umount");
        let mut storage = encrypted(&runner);
        storage.partition().unwrap();
        storage.encrypt().unwrap();
        storage.mount().unwrap();
        assert!(storage.release().is_err());
        runner.find("cryptsetup close");
    }

    #[test]
    fn subvolumes_are_created_and_mounted() {
        let runner = recorder();
        let mut storage = storage(&runner);
        storage.partitions[3].filesystem = Some(Filesystem::Btrfs);
        storage.subvolumes = serde_json::from_value(json!([
            { "name": "@home", "mount": "/home" },
            { "name": "@", "mount": "/" },
        ]))
        .unwrap();
        storage.partition().unwrap();
        storage.format().unwrap();
        runner.find(&format!("btrfs subvolume create -- {TARGET}/@home"));
        runner.find(&format!("umount -- {TARGET}"));
        runner.commands.borrow_mut().clear();
        storage.mount().unwrap();
        let mounts: Vec<_> = runner
            .lines()
            .into_iter()
            .filter(|line| line.starts_with("mount "))
            .collect();
        assert!(mounts[0].contains("subvol=/@ "), "{mounts:?}");
        assert!(
            mounts
                .iter()
                .any(|line| line.contains("subvol=/@home ") && line.ends_with("/home"))
        );
    }

    #[test]
    fn a_subvolume_inside_a_folder_or_another_subvolume_is_created_after_it() {
        let runner = recorder();
        let mut storage = storage(&runner);
        storage.partitions[3].filesystem = Some(Filesystem::Btrfs);
        storage.subvolumes = serde_json::from_value(json!([
            { "name": "srv/data", "mount": "/srv" },
            { "name": "@/logs", "mount": "/var/log" },
            { "name": "@", "mount": "/" },
        ]))
        .unwrap();
        storage.partition().unwrap();
        storage.format().unwrap();
        let lines = runner.lines();
        let at = |end: &str| lines.iter().position(|line| line.ends_with(end)).unwrap();
        let create = |name: &str| at(&format!("btrfs subvolume create -- {TARGET}/{name}"));
        assert!(at(&format!("mkdir --parents -- {TARGET}/srv")) < create("srv/data"));
        assert!(create("@") < create("@/logs"));
    }

    #[test]
    fn fstab_uses_ids_that_do_not_change() {
        let runner = recorder();
        let mut storage = encrypted(&runner);
        storage.partition().unwrap();
        let fstab = storage.fstab().unwrap();
        assert!(
            fstab.contains("UUID=1111-2222 / ext4 rw,relatime 0 1\n"),
            "{fstab}"
        );
        assert!(
            fstab.contains("UUID=1111-2222 /boot/efi vfat rw,relatime,umask=0077 0 2\n"),
            "{fstab}"
        );
        assert!(
            fstab.contains("/dev/mapper/swap none swap defaults 0 0\n"),
            "{fstab}"
        );
        let crypttab = storage.crypttab().unwrap();
        assert!(
            crypttab.starts_with("swap PARTUUID=aaaa-3 /dev/urandom swap,"),
            "{crypttab}"
        );
    }

    #[test]
    fn one_passphrase_unlocks_every_disk() {
        let mut home = partition("home", None, Some(Filesystem::Ext4), Some("/home"));
        home.change = PartitionChange::Keep;
        home.locked = Some(true);
        let runner = Recorder::default()
            .answer("luksUUID", "3333-4444\n")
            .fail("--test-passphrase");
        let mut storage = on(
            &runner,
            Target::Disk("/dev/x".to_owned()),
            vec![home],
            PartitionTable::Gpt,
        );
        storage.placed = vec![Placed {
            name: "home".to_owned(),
            disk: "/dev/x".to_owned(),
            number: Some(3),
            id: "aaaa-3".to_owned(),
        }];
        storage.passphrase = Some(PASSPHRASE.to_owned());
        storage.create_keys().unwrap();
        let key = "/etc/cryptsetup-keys.d/home.key";
        assert_eq!(
            storage.crypttab().unwrap(),
            format!("home UUID=3333-4444 {key} luks\n")
        );
        let lines = runner.lines();
        let position = |text: &str| lines.iter().position(|line| line.contains(text)).unwrap();
        let folder = position("install --directory --mode 0700");
        assert!(folder < position(&format!("of={TARGET}{key}")));
        let add = runner.find("luksAddKey");
        assert!(add.to_string().ends_with(&format!("{TARGET}{key}")));
        assert!(add.has_input(PASSPHRASE));
    }

    /// A disk whose second partition has an old system with `home`, which stays.
    fn cleared(runner: &Recorder) -> Storage<'_> {
        let mut root = partition("root", None, Some(Filesystem::Btrfs), Some("/"));
        root.change = PartitionChange::Clear;
        root.keeps = vec!["home".to_owned()];
        let mut storage = on(
            runner,
            Target::Disk("/dev/x".to_owned()),
            vec![root],
            PartitionTable::Gpt,
        );
        storage.subvolumes = serde_json::from_value(
            json!([{ "name": "@", "mount": "/" }, { "name": "home", "mount": "/home" }]),
        )
        .unwrap();
        storage.placed = vec![Placed {
            name: "root".to_owned(),
            disk: "/dev/x".to_owned(),
            number: Some(2),
            id: "aaaa-2".to_owned(),
        }];
        storage
    }

    #[test]
    fn clearing_a_partition_only_leaves_the_kept_subvolumes() {
        let runner = Recorder::default().answer(
            "subvolume list",
            "ID 256 gen 9 top level 5 path root\nID 257 gen 9 top level 5 path home\n\
             ID 258 gen 9 top level 256 path root/var/lib/machines\nID 259 gen 9 top level 257 path home/.snapshots\n\
             ID 260 gen 9 top level 5 path home2\n",
        );
        cleared(&runner).format().unwrap();
        let lines = runner.lines();
        let deleted: Vec<_> = lines
            .iter()
            .filter(|line| line.contains("subvolume delete"))
            .collect();
        let expected = ["root/var/lib/machines", "root", "home2"];
        assert_eq!(
            deleted,
            expected
                .map(|path| format!("btrfs subvolume delete -- {TARGET}/{path}"))
                .iter()
                .collect::<Vec<_>>()
        );
        runner.find(&format!(
            "find {TARGET} -mindepth 1 -maxdepth 1 ! -name home -exec rm"
        ));
        let text = lines.concat();
        assert!(!text.contains("mkfs"), "{text}");
        let created: Vec<_> = lines
            .iter()
            .filter(|line| line.contains("subvolume create"))
            .collect();
        assert_eq!(created, [&format!("btrfs subvolume create -- {TARGET}/@")]);
    }

    #[test]
    fn nothing_is_erased_when_a_kept_subvolume_is_missing() {
        let runner = Recorder::default().fail("subvolume show");
        cleared(&runner).format().unwrap_err();
        let text = runner.lines().concat();
        assert!(!text.contains("delete") && !text.contains("find"), "{text}");
    }

    #[test]
    fn swap_without_encryption_is_formatted() {
        let runner = recorder().answer("--", "");
        let mut storage = storage(&runner);
        storage.partition().unwrap();
        storage.format().unwrap();
        runner.find("mkswap -- /dev/disk/by-partuuid/aaaa-3");
        assert!(
            storage
                .fstab()
                .unwrap()
                .contains("UUID=1111-2222 none swap defaults 0 0\n")
        );
        assert_eq!(storage.crypttab().unwrap(), "");
    }

    #[test]
    fn an_image_is_built_next_to_its_final_place() {
        let runner = recorder();
        let raw = "/srv/out.qcow2.partial".to_owned();
        let disk = Target::Image { raw, device: None };
        let mut storage = on(&runner, disk, partitions(), PartitionTable::Gpt);
        storage.create_image("8G").unwrap();
        storage.partition().unwrap();
        runner.find("truncate --size 8G -- /srv/out.qcow2.partial");
        assert!(
            runner
                .find("sfdisk --wipe")
                .to_string()
                .ends_with("-- /dev/loop7")
        );
        storage.release().unwrap();
        runner.find("losetup --detach /dev/loop7");
        storage
            .finish_image("/srv/out.qcow2", ImageFormat::Qcow2)
            .unwrap();
        // Only a complete image gets the final name.
        runner.find("qemu-img convert -O qcow2 -- /srv/out.qcow2.partial /srv/out.qcow2.converted");
        runner.find("mv --force -- /srv/out.qcow2.converted /srv/out.qcow2");
        runner.find("rm --force -- /srv/out.qcow2.partial");
    }
}
