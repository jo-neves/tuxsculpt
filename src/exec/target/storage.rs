//! Disks: partitions, encryption, filesystems and mounting.

mod shared;
mod table;

use std::{collections::BTreeMap, fmt::Write as _};

use self::shared::Shared;
pub(in crate::exec) use self::shared::{KEPT, Windows};
use self::table::Table;
use crate::{
    config::storage::{Filesystem, ImageFormat, PartitionTable, Subvolume},
    exec::{
        Failure, TARGET,
        command::{Cmd, Runner},
        journal::{Journal, Layout},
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

/// A partition of the plan that's on the disk.
pub(in crate::exec) struct Found<'a> {
    /// `/dev/disk/by-partuuid` lists it by this.
    pub(in crate::exec) id: &'a str,
    /// Such as 1 for `/dev/sda1`.
    pub(in crate::exec) number: Option<u32>,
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
    /// What the names of open LUKS volumes start with.
    volume_prefix: &'static str,
    layout: Layout,
    /// The number of each partition on the disk, by its name in the plan.
    numbers: BTreeMap<String, u32>,
    /// The disk of a dual-boot, whose partitions are kept.
    shared: Option<Shared>,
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
    Volume(String),
    Mount,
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
            subvolumes: disk
                .and_then(|disk| disk.subvolumes.clone())
                .unwrap_or_default(),
            encrypted: Vec::new(),
            passphrase: passphrase.map(str::to_owned),
            volume_prefix: VOLUME_PREFIX,
            layout: Layout::default(),
            numbers: BTreeMap::new(),
            shared: Shared::new(resolved),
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
                Action::Encrypt { partitions, .. } => storage.encrypted.clone_from(partitions),
                _ => {}
            }
        }
        storage
    }

    /// Writes down which partitions were created.
    pub(in crate::exec) fn remember_partitions(&self, journal: &mut Journal) {
        journal.set_layout(&self.layout);
    }

    /// Returns whether the partitions are the ones in the journal.
    pub(in crate::exec) fn has_partitions_of(&self, journal: &Journal) -> bool {
        journal.has_layout(&self.layout)
    }

    /// Uses the partitions that the running system started from. It unlocked them by their own
    /// names.
    pub(in crate::exec) fn use_running(&mut self) -> Result<(), Failure> {
        self.volume_prefix = "";
        self.find_partitions()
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
        if self.shared.is_some() {
            self.add_partitions()?;
            return self.read_layout();
        }
        let write = [
            "--wipe",
            "always",
            "--wipe-partitions",
            "always",
            "--",
            self.device()?,
        ];
        let write = Cmd::new("sfdisk", write).input(self.script()).must_finish();
        self.runner.run(&write)?;
        self.run("udevadm", ["settle"])?;
        self.read_layout()
    }

    fn script(&self) -> String {
        let is_mbr = self.table == PartitionTable::Mbr;
        let mut script = if is_mbr {
            "label: dos\n"
        } else {
            "label: gpt\n"
        }
        .to_owned();
        // Old BIOS computers may only start from a disk that has a partition marked for it.
        let start = ["boot", "root"].into_iter().find(|name| {
            self.partitions
                .iter()
                .any(|partition| partition.name == *name)
        });
        for partition in &self.partitions {
            if let Some(size) = &partition.size {
                let _ = write!(script, "size={size}, ");
            }
            script.push_str(&self.description(partition));
            if is_mbr && Some(partition.name.as_str()) == start {
                script.push_str(", bootable");
            }
            script.push('\n');
        }
        script
    }

    /// Returns a partition's type and name, as `sfdisk` reads them. MBR tables have no names.
    fn description(&self, partition: &PlannedPartition) -> String {
        let is_mbr = self.table == PartitionTable::Mbr;
        let kind = match partition.name.as_str() {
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

    /// Reads which partitions are on the disk.
    fn read_layout(&mut self) -> Result<(), Failure> {
        let table = Table::read(self.runner, self.device()?)?;
        let entries = match &self.shared {
            Some(shared) => self.match_shared(shared, &table),
            // They're in the same order as in the plan.
            None if table.entries().len() == self.partitions.len() => {
                Some(table.entries().iter().collect())
            }
            None => None,
        };
        let entries = entries.ok_or_else(|| {
            Failure::problem(
                "unexpected_partitions",
                "The disk doesn't have the partitions that tuxsculpt created.".to_owned(),
            )
        })?;
        let mut layout = Layout::default();
        let mut numbers = BTreeMap::new();
        for (planned, entry) in self.partitions.iter().zip(entries) {
            layout
                .partitions
                .insert(planned.name.clone(), table.id(entry));
            if let Some(number) = entry.number() {
                numbers.insert(planned.name.clone(), number);
            }
        }
        (self.layout, self.numbers) = (layout, numbers);
        Ok(())
    }

    /// Finds a partition of the plan on the disk. `None` before it was created.
    pub(in crate::exec) fn find(&self, name: &str) -> Option<Found<'_>> {
        let id = self.layout.partitions.get(name)?;
        let planned = self
            .partitions
            .iter()
            .find(|partition| partition.name == name);
        Some(Found {
            id,
            number: self.numbers.get(name).copied(),
            mount: planned.and_then(|partition| partition.mount.as_deref()),
        })
    }

    /// Encrypts the partitions, and opens them.
    pub(in crate::exec) fn encrypt(&mut self) -> Result<(), Failure> {
        for name in self.volumes() {
            let device = self.partition_device(&name)?;
            let format = [
                "luksFormat",
                "--type",
                "luks2",
                "--batch-mode",
                "--key-file",
                "-",
                "--",
                &device,
            ];
            self.runner
                .run(&Cmd::new("cryptsetup", format).input(self.passphrase()?))?;
        }
        self.open()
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

    pub(in crate::exec) fn format(&mut self) -> Result<(), Failure> {
        for partition in &self.partitions {
            // It holds files of the other system.
            if partition.change == PartitionChange::Keep {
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
            let device = self.filesystem_device(&partition.name)?;
            let (program, options): (_, &[&str]) = match filesystem {
                Filesystem::Ext4 => ("mkfs.ext4", &["-F", "-q"]),
                Filesystem::Btrfs => ("mkfs.btrfs", &["--force", "--quiet"]),
                Filesystem::Xfs => ("mkfs.xfs", &["-f", "-q"]),
                Filesystem::F2fs => ("mkfs.f2fs", &["-f", "-q"]),
                Filesystem::Vfat => ("mkfs.fat", &["-F", "32"]),
                // Refused before anything is changed.
                Filesystem::Zfs => continue,
            };
            self.run(program, options.iter().copied().chain(["--", &device]))?;
        }
        self.create_subvolumes()
    }

    fn create_subvolumes(&mut self) -> Result<(), Failure> {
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
        Ok(fstab)
    }

    /// Returns the partition ID of encrypted swap, which gets a new random key on each start.
    pub(in crate::exec) fn encrypted_swap(&self) -> Option<&str> {
        let id = self.layout.partitions.get(SWAP);
        id.filter(|_| self.is_encrypted(SWAP)).map(String::as_str)
    }

    /// Returns the new system's `/etc/crypttab`, with its encrypted swap. The initramfs unlocks
    /// the rest.
    pub(in crate::exec) fn crypttab(&self) -> String {
        self.encrypted_swap().map_or_default(|id| {
            format!("{SWAP} PARTUUID={id} /dev/urandom swap,cipher=aes-xts-plain64,size=512\n")
        })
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
                InUse::Mount => Cmd::new("umount", ["--recursive", "--", TARGET]),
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
        self.encrypted.iter().any(|encrypted| encrypted == name)
    }

    /// Returns the names of the partitions that the passphrase unlocks.
    fn volumes(&self) -> Vec<String> {
        let names = self.encrypted.iter().filter(|name| *name != SWAP);
        names.cloned().collect()
    }

    fn partition_device(&self, name: &str) -> Result<String, Failure> {
        let id = self.find(name).map(|found| found.id).ok_or_else(|| {
            Failure::problem(
                "unexpected_partitions",
                format!("The partition \"{name}\" wasn't created."),
            )
        })?;
        Ok(format!("/dev/disk/by-partuuid/{id}"))
    }

    /// Returns where a partition's filesystem is, which is inside the encryption if there's any.
    fn filesystem_device(&self, name: &str) -> Result<String, Failure> {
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
            volume_prefix: VOLUME_PREFIX,
            layout: Layout::default(),
            numbers: BTreeMap::new(),
            shared: None,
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
        let crypttab = storage.crypttab();
        assert!(
            crypttab.starts_with("swap PARTUUID=aaaa-3 /dev/urandom swap,"),
            "{crypttab}"
        );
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
        assert_eq!(storage.crypttab(), "");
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
