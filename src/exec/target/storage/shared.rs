//! The disk of a dual-boot: makes room next to the other system, and adds partitions there.

use std::{collections::BTreeSet, fmt::Write as _};

use super::{
    Storage, TARGET,
    table::{self, MEBIBYTE, Place, Table},
};
use crate::{
    config::{
        storage::DiskScheme,
        system::Firmware,
        text::{DiskTarget, Size},
    },
    diagnostic::Diagnostic,
    exec::{Failure, command::Cmd, succeeded},
    plan::{PartitionChange, PlannedPartition},
    resolve::Resolved,
    text::size,
};

/// Where a computer looks for a bootloader when none of its own entries starts one, below the EFI
/// partition.
const FALLBACK: &str = "/boot/efi/EFI/BOOT/BOOTX64.EFI";
/// The end of the name of another system's bootloader while its place is in use.
pub(in crate::exec) const KEPT: &str = ".tuxsculpt";

/// What's known about the disk from before the install.
pub(super) struct Shared {
    /// The numbers of the partitions that were already there.
    known: BTreeSet<u32>,
    /// The size of the disk.
    bytes: u64,
    firmware: Firmware,
    shrink: Option<Shrink>,
    /// macOS makes room itself, and its own menu starts it.
    has_macos: bool,
}

/// A partition with NTFS that has to become smaller.
struct Shrink {
    device: String,
    number: u32,
    /// Its new size. Not how much smaller it gets, so that an interrupted install doesn't shrink it
    /// twice.
    bytes: u64,
}

/// How to start the Windows on the same disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::exec) enum Windows {
    Uefi {
        /// The ID of the EFI partition's filesystem.
        esp_id: String,
    },
    Bios {
        /// The number of the partition it starts from.
        partition: u32,
        /// The ID of that partition's filesystem.
        id: String,
    },
}

impl Shared {
    /// Returns `None` when the config doesn't keep another system.
    pub(super) fn new(resolved: &Resolved) -> Option<Self> {
        let config = &resolved.config;
        let disk = config.disk.as_ref()?;
        if disk.scheme != Some(DiskScheme::DualBoot) {
            return None;
        }
        let target = disk.target.as_ref().map(DiskTarget::as_str);
        let hardware = resolved.hardware.as_ref();
        let found = target.and_then(|target| hardware?.disk(target));
        let partitions = found.map_or(&[][..], |disk| &disk.partitions);
        let free = resolved.space_from_other_system();
        let shrink = free.and_then(|free| {
            let largest = found?.largest_partition()?;
            let bytes = largest.size_bytes.checked_sub(free.bytes())?;
            Some(Shrink {
                device: largest.path.clone(),
                number: table::number(&largest.path)?,
                bytes: bytes / MEBIBYTE * MEBIBYTE,
            })
        });
        Some(Self {
            known: partitions
                .iter()
                .filter_map(|partition| table::number(&partition.path))
                .collect(),
            bytes: found.map_or(0, |disk| disk.size_bytes),
            firmware: resolved.target.firmware,
            shrink,
            has_macos: resolved.shares_disk_with_macos(),
        })
    }

    fn shrink(&self) -> Option<&Shrink> {
        self.shrink.as_ref()
    }

    /// Returns the partition that has to become smaller.
    fn shrinks(&self) -> Option<&str> {
        self.shrink.as_ref().map(|shrink| shrink.device.as_str())
    }

    /// Returns the table once the other system made room.
    fn with_room(&self, table: Table) -> Table {
        match &self.shrink {
            Some(shrink) => table.with_size(shrink.number, shrink.bytes),
            None => table,
        }
    }

    /// Returns the partitions that weren't there before the install.
    fn added<'t>(&self, table: &'t Table) -> Vec<&'t table::Entry> {
        table.matching(|entry| self.is_new(entry)).collect()
    }

    fn is_new(&self, entry: &table::Entry) -> bool {
        entry
            .number()
            .is_some_and(|number| !self.known.contains(&number))
    }
}

/// Returns the sizes of `partitions` in bytes. One that gets the rest has none.
pub(super) fn sizes(partitions: &[&PlannedPartition]) -> Vec<Option<u64>> {
    let bytes = |text: &String| Size::try_from(text.clone()).ok().map(|size| size.bytes());
    partitions
        .iter()
        .map(|partition| partition.size.as_ref().and_then(bytes))
        .collect()
}

pub(super) fn disk_changed() -> Failure {
    let problem = Diagnostic::general(
        "disk_changed",
        "The disk's partitions changed since the install was planned.".to_owned(),
    );
    Failure::Problem(Box::new(problem.fix(
        "Check the disk with \"tuxsculpt detect\", then start again without \"--resume\".",
    )))
}

impl Storage<'_> {
    /// Returns the partitions that are added next to the ones of the other system.
    fn additions(&self) -> Vec<&PlannedPartition> {
        let partitions = self.partitions.iter();
        partitions
            .filter(|partition| partition.change == PartitionChange::Create)
            .collect()
    }

    /// Makes the other system's partition smaller. What an interrupted install already did isn't
    /// done again.
    pub(in crate::exec) fn shrink(&self) -> Result<(), Failure> {
        let shrink = self.shared.as_ref().and_then(Shared::shrink);
        let shrink = shrink.ok_or_else(disk_changed)?;
        let disk = self.device()?;
        let table = Table::read(self.runner, disk)?;
        let entry = table.entry(shrink.number).ok_or_else(disk_changed)?;
        if table.bytes(entry) <= shrink.bytes {
            return Ok(());
        }
        self.shrink_filesystem(shrink)?;
        let size = format!("size={}\n", table.sectors(shrink.bytes));
        let number = shrink.number.to_string();
        let resize = Cmd::new("sfdisk", ["--partno", &number, "--", disk]);
        self.runner.run(&resize.input(size).must_finish())?;
        self.run("udevadm", ["settle"])
    }

    /// The NTFS tools don't accept "--", but the device's path always starts with "/dev/".
    fn shrink_filesystem(&self, shrink: &Shrink) -> Result<(), Failure> {
        // Without "--force" it refuses a filesystem that it shrunk before, until Windows checks it.
        let info = ["--info", "--force", "--no-progress-bar", &shrink.device];
        let info = self.runner.run(&Cmd::new("ntfsresize", info))?;
        if volume_bytes(&info).is_some_and(|bytes| bytes <= shrink.bytes) {
            return Ok(());
        }
        let size = shrink.bytes.to_string();
        let resize = |options: &[&str]| {
            let end = ["--size", &size, &shrink.device];
            let options = options.iter().copied().chain(end);
            Cmd::new(
                "ntfsresize",
                ["--no-progress-bar"].into_iter().chain(options),
            )
        };
        self.runner
            .run(&resize(&["--no-action"]))
            .map_err(cannot_shrink)?;
        self.runner
            .run(&resize(&[]).input("y\n").must_finish())
            .map(|_| ())
    }

    /// Adds the new partitions in the disk's largest free space.
    pub(super) fn add_partitions(&self) -> Result<(), Failure> {
        let disk = self.device()?;
        let table = Table::read(self.runner, disk)?;
        let additions = self.additions();
        let shared = self.shared.as_ref().ok_or_else(disk_changed)?;
        match shared.added(&table).len() {
            0 => {}
            // An interrupted install added them, but didn't get to write that down.
            count if count == additions.len() => return Ok(()),
            _ => return Err(disk_changed()),
        }
        let places = table
            .places(&sizes(&additions), shared.bytes)
            .ok_or_else(disk_changed)?;
        let mut script = String::new();
        for (partition, Place { start, size }) in additions.into_iter().zip(places) {
            let description = super::description(partition, table.is_mbr(), false);
            let _ = writeln!(script, "start={start}, size={size}, {description}");
        }
        self.append(disk, script)?;
        self.run("udevadm", ["settle"])
    }

    /// Finds the partition in `table` for each planned one, in the same order.
    pub(super) fn match_shared<'t>(
        &self,
        shared: &Shared,
        table: &'t Table,
    ) -> Option<Vec<&'t table::Entry>> {
        let count = self.additions().len();
        let new = shared.added(table);
        let last = if new.len() == count {
            new
        } else {
            // After a restart, every partition was already there. New ones fill gaps in the numbers,
            // so the last ones can be the other system's.
            let mut linux: Vec<_> = table.matching(table::Entry::is_linux).collect();
            linux.split_off(linux.len().saturating_sub(count))
        };
        let mut last = last.into_iter();
        let find = |planned: &PlannedPartition| {
            if planned.change != PartitionChange::Create {
                return table.esp();
            }
            if table.is_mbr() {
                return last.next();
            }
            // An earlier install may have left partitions with the same names, before these.
            let name = super::label(&planned.name);
            let named = table.matching(|entry| entry.name() == Some(name.as_str()));
            named.max_by_key(|entry| shared.is_new(entry))
        };
        self.partitions.iter().map(find).collect()
    }

    /// Returns how the Windows on the same disk starts. `None` without one.
    pub(in crate::exec) fn windows(&self) -> Result<Option<Windows>, Failure> {
        let Some(shared) = self.shared.as_ref().filter(|shared| !shared.has_macos) else {
            return Ok(None);
        };
        if shared.firmware == Firmware::Uefi {
            let esp_id = self.filesystem_id(&self.partition_device("esp")?)?;
            return Ok(Some(Windows::Uefi { esp_id }));
        }
        let table = Table::read(self.runner, self.device()?)?;
        let Some((active, partition)) = table
            .active()
            .and_then(|entry| Some((entry, entry.number()?)))
        else {
            return Ok(None);
        };
        let id = self.filesystem_id(&format!("/dev/disk/by-partuuid/{}", table.id(active)))?;
        Ok(Some(Windows::Bios { partition, id }))
    }

    /// Copies the bootloader that starts when the firmware's entries don't, which is Windows' own.
    /// Some bootloaders replace it, and their packages already do when they're installed.
    pub(in crate::exec) fn keep_fallback(&self) -> Result<(), Failure> {
        let (original, copy) = fallback();
        if !self.has_other_fallback() || !self.exists(&original)? || self.exists(&copy)? {
            return Ok(());
        }
        // Half a copy must never be put back.
        let unfinished = format!("{original}.new");
        self.run("cp", ["--", &original, &unfinished])?;
        self.run("mv", ["--force", "--", &unfinished, &copy])
    }

    /// Puts back the copy that [`Self::keep_fallback`] made, also when the install is cancelled.
    pub(in crate::exec) fn restore_fallback(&self) -> Result<(), Failure> {
        let (original, copy) = fallback();
        if !self.has_other_fallback() || !self.exists(&copy)? {
            return Ok(());
        }
        let put_back = Cmd::new("mv", ["--force", "--", &copy, &original]);
        self.runner.run(&put_back.must_finish()).map(|_| ())
    }

    /// Returns whether another system may need the fallback slot. macOS doesn't use it, and it's how
    /// Linux starts on a Mac.
    fn has_other_fallback(&self) -> bool {
        self.shared.as_ref().is_some_and(|shared| !shared.has_macos)
    }

    fn exists(&self, path: &str) -> Result<bool, Failure> {
        succeeded(
            self.runner
                .run(&Cmd::new("test", ["-e", path]).must_finish()),
        )
    }

    /// Finds what would stop a dual-boot install halfway. Changes nothing.
    pub(in crate::exec) fn shared_disk_problems(&self) -> Result<Vec<Diagnostic>, Failure> {
        let Some(shared) = &self.shared else {
            return Ok(Vec::new());
        };
        let table = Table::read(self.runner, self.device()?)?;
        if shared.firmware == Firmware::Bios && table.esp().is_some() {
            return Ok(vec![other_firmware()]);
        }
        if shared.firmware == Firmware::Uefi && table.esp().is_none() {
            let problem = Diagnostic::error(
                "no_efi_partition",
                "disk.target",
                "Dual-boot shares the other system's EFI partition, and this disk has none."
                    .to_owned(),
            );
            return Ok(vec![
                problem.fix("Use the disk that the other system starts from."),
            ]);
        }
        let is_mbr = self.table == crate::config::storage::PartitionTable::Mbr;
        if table.is_mbr() != is_mbr {
            return Ok(vec![other_table(is_mbr)]);
        }
        let additions = self.additions();
        if shared.added(&table).len() == additions.len() {
            // An interrupted install got past this already.
            return Ok(Vec::new());
        }
        if !table.has_slots(additions.len()) {
            return Ok(vec![no_slots(additions.len())]);
        }
        let table = shared.with_room(table);
        let mut problems = Vec::new();
        let sizes = sizes(&additions);
        // The root partition gets the rest, so it has to be a useful size too.
        if table
            .places(&with_smallest_root(&sizes), shared.bytes)
            .is_none()
        {
            let needed: u64 = with_smallest_root(&sizes).into_iter().flatten().sum();
            let message = format!(
                "The new partitions need {} of free space in one piece, and the disk doesn't have that.",
                size(needed)
            );
            let problem =
                Diagnostic::error("not_enough_free_space", "dual_boot.linux_size", message);
            let fix = if shared.has_macos {
                "In macOS, make its partition smaller with \"diskutil apfs resizeContainer\", or \"diskutil resizeVolume\" if it isn't APFS."
            } else {
                "Shrink a partition in Windows Disk Management, or set \"linux_size\"."
            };
            problems.push(problem.fix(fix));
        }
        if let Some(device) = shared.shrinks() {
            let probe = ["--readwrite", device];
            if !succeeded(self.run("ntfs-3g.probe", probe))? {
                let problem = Diagnostic::general(
                    "windows_not_shut_down",
                    "Windows didn't shut down completely, or its partition has errors, so shrinking it could lose data.".to_owned(),
                );
                problems.push(problem.fix(
                    "Start Windows, run \"chkdsk C: /f\" and then \"shutdown /s /f /t 0\" as an administrator, and try again.",
                ));
            }
        }
        Ok(problems)
    }
}

/// The config expects an MBR table, or else a GPT, and the disk has the other one.
pub(super) fn other_table(expects_mbr: bool) -> Diagnostic {
    let (found, name) = if expects_mbr {
        ("a GPT", "gpt")
    } else {
        ("an MBR", "mbr")
    };
    let message = format!("The disk has {found} partition table, which the plan doesn't expect.");
    Diagnostic::error("other_partition_table", "disk.table", message)
        .fix(format!("Set \"disk.table\" to \"{name}\"."))
}

/// An MBR table has no room for `count` more partitions.
pub(super) fn no_slots(count: usize) -> Diagnostic {
    let message = format!(
        "The disk's partition table holds up to 4 partitions, and there's no room for {count} more."
    );
    Diagnostic::general("no_partition_slots", message)
        .fix("Delete a partition that you don't need, or use another disk.")
}

/// Linux and the other system can only start from the same menu when both use UEFI or both use BIOS.
fn other_firmware() -> Diagnostic {
    Diagnostic::error(
        "other_firmware",
        "boot.firmware",
        "The other system on this disk starts with UEFI, but Linux would be installed for BIOS, so they can't share a menu.".to_owned(),
    )
    .fix("Start the live system in UEFI mode, and remove \"boot.firmware\" from the config if it's there.")
}

/// The least space that a system fits in.
pub(super) const SMALLEST_ROOT: u64 = 8 * 1024 * MEBIBYTE;

pub(super) fn with_smallest_root(sizes: &[Option<u64>]) -> Vec<Option<u64>> {
    let sizes = sizes.iter();
    sizes.map(|size| size.or(Some(SMALLEST_ROOT))).collect()
}

/// Returns the path of the bootloader that every computer looks for, and of its copy.
fn fallback() -> (String, String) {
    let original = format!("{TARGET}{FALLBACK}");
    let copy = format!("{original}{KEPT}");
    (original, copy)
}

/// Returns the size of the filesystem that `ntfsresize --info` describes.
fn volume_bytes(info: &str) -> Option<u64> {
    let size = info
        .lines()
        .find_map(|line| line.strip_prefix("Current volume size:"))?;
    size.split_whitespace().next()?.parse().ok()
}

fn cannot_shrink(failure: Failure) -> Failure {
    let Failure::Problem(problem) = failure else {
        return failure;
    };
    let message = format!(
        "The other system's partition can't be made that small: {} Nothing was changed.",
        problem.message
    );
    let problem = Diagnostic::general("cannot_shrink", message);
    Failure::Problem(Box::new(problem.fix(
        "Set a smaller \"dual_boot.linux_size\", or shrink the partition in Windows Disk Management.",
    )))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::{
        config::system::Firmware,
        exec::testing::{Recorder, WINDOWS_BYTES, dual_boot, windows_computer},
        plan::PartitionChange,
    };

    const ESP: &str = "C12A7328-F81F-11D2-BA4B-00A0C93EC93B";
    const MIB: u64 = 2048;
    const DISK_SECTORS: u64 = 200 << 21;

    fn entry(number: u32, start: u64, size: u64, name: &str) -> Value {
        json!({
            "node": format!("/dev/disk/by-id/x-part{number}"),
            "start": start, "size": size, "uuid": format!("AAAA-{number}"),
            "type": if number == 1 { ESP } else { "0FC63DAF-8483-4772-8E79-3D69D8477DE4" },
            "name": name,
        })
    }

    /// Returns what `sfdisk` prints for the disk of [`windows_computer`], with `more` partitions
    /// after Windows, which has `windows_bytes`.
    fn table(windows_bytes: u64, more: &[Value]) -> String {
        let mut partitions = vec![
            entry(1, MIB, 100 * MIB, "EFI system partition"),
            entry(2, 101 * MIB, windows_bytes / 512, "Basic data partition"),
        ];
        partitions.extend_from_slice(more);
        json!({ "partitiontable": {
            "label": "gpt", "id": "X", "sectorsize": 512, "lastlba": DISK_SECTORS - 34,
            "partitions": partitions,
        } })
        .to_string()
    }

    const SHRUNK: u64 = WINDOWS_BYTES - (100 << 30);

    /// The partitions that the default config adds.
    fn added() -> Vec<Value> {
        vec![entry(
            3,
            101 * MIB + SHRUNK / 512,
            200 << 20,
            "tuxsculpt-root",
        )]
    }

    fn storage<'a>(runner: &'a Recorder, changes: &Value) -> Storage<'a> {
        let (resolved, plan) = dual_boot(changes, &windows_computer(Firmware::Uefi));
        Storage::new(runner, &resolved, &plan, Some("correct horse"))
    }

    fn volume(bytes: u64) -> String {
        format!("Device name        : /dev/sda2\nCurrent volume size: {bytes} bytes (1 MB)\n")
    }

    #[test]
    fn windows_is_checked_and_tried_before_it_is_shrunk() {
        let runner = Recorder::default()
            .answer("sfdisk --json", &table(WINDOWS_BYTES, &[]))
            .answer("ntfsresize --info", &volume(WINDOWS_BYTES - 512));
        storage(&runner, &json!({})).shrink().unwrap();
        let lines = runner.lines();
        let at = |text: &str| {
            let found = lines.iter().position(|line| line.starts_with(text));
            found.unwrap_or_else(|| panic!("{text}: {lines:#?}"))
        };
        let size = format!("--size {SHRUNK} /dev/sda2");
        let info = at("ntfsresize --info --force --no-progress-bar /dev/sda2");
        let trial = at(&format!("ntfsresize --no-progress-bar --no-action {size}"));
        let real = at(&format!("ntfsresize --no-progress-bar {size}"));
        let partition = at("sfdisk --partno 2 -- /dev/disk/by-id/x");
        assert!(
            info < trial && trial < real && real < partition,
            "{lines:#?}"
        );
        let commands = runner.commands.borrow();
        // Stopping either one could lose Windows.
        assert!(!commands[real].can_be_stopped() && !commands[partition].can_be_stopped());
        assert!(commands[partition].has_input(&format!("size={}\n", SHRUNK / 512)));
        // It asks before it changes anything.
        assert!(commands[real].has_input("y\n"));
    }

    #[test]
    fn a_failed_trial_changes_nothing() {
        let runner = Recorder::default()
            .answer("sfdisk --json", &table(WINDOWS_BYTES, &[]))
            .answer("ntfsresize --info", &volume(WINDOWS_BYTES))
            .fail("--no-action");
        let Err(Failure::Problem(problem)) = storage(&runner, &json!({})).shrink() else {
            panic!("it should fail");
        };
        assert_eq!(problem.code, "cannot_shrink");
        assert!(
            problem.message.ends_with("Nothing was changed."),
            "{}",
            problem.message
        );
        assert!(!runner.lines().concat().contains("sfdisk --partno"));
    }

    #[test]
    fn an_interrupted_shrink_only_does_what_is_left() {
        // The filesystem was shrunk, but not its partition.
        let runner = Recorder::default()
            .answer("sfdisk --json", &table(WINDOWS_BYTES, &[]))
            .answer("ntfsresize --info", &volume(SHRUNK - 512));
        storage(&runner, &json!({})).shrink().unwrap();
        assert!(!runner.lines().concat().contains("--size"));
        runner.find("sfdisk --partno 2");
        // Both were.
        let runner = Recorder::default().answer("sfdisk --json", &table(SHRUNK, &[]));
        storage(&runner, &json!({})).shrink().unwrap();
        assert_eq!(runner.lines(), ["sfdisk --json -- /dev/disk/by-id/x"]);
    }

    #[test]
    fn partitions_are_added_without_touching_the_others() {
        let runner = Recorder::default().answer("sfdisk --json", &table(SHRUNK, &[]));
        let storage = storage(&runner, &json!({ "boot": { "loader": "systemd-boot" } }));
        storage.add_partitions().unwrap();
        let command = runner.find("sfdisk --append");
        assert_eq!(
            command.to_string(),
            "sfdisk --append --wipe never --wipe-partitions always -- /dev/disk/by-id/x"
        );
        assert!(!command.can_be_stopped());
        let start = 101 * MIB + SHRUNK / 512;
        let size = 1 << 21;
        // systemd-boot only finds a second boot partition by its type.
        assert!(command.has_input(&format!(
            "start={start}, size={size}, type=BC13C2FF-59E6-4262-A352-B275FD6F7172, name=\"tuxsculpt-boot\"\nstart={}, size=",
            start + size
        )), "{command:?}");
        assert!(command.has_input("type=linux, name=\"tuxsculpt-root\"\n"));
        // The EFI partition is Windows', and there's no new table.
        assert!(!command.has_input("esp") && !command.has_input("label"));
    }

    #[test]
    fn partitions_that_were_added_before_an_interruption_are_kept() {
        let runner = Recorder::default().answer("sfdisk --json", &table(SHRUNK, &added()));
        let mut storage = storage(&runner, &json!({}));
        storage.partition().unwrap();
        assert!(!runner.lines().concat().contains("--append"));
        assert_eq!(storage.layout.partitions["root"], "aaaa-3");
        assert_eq!(storage.layout.partitions["esp"], "aaaa-1");
        assert_eq!(storage.start_disks().unwrap().0.esp_number, Some(1));
    }

    #[test]
    fn a_disk_without_room_is_refused() {
        // Something else took the space since the plan was made.
        let other = [entry(3, 101 * MIB + SHRUNK / 512, 200 << 20, "Data")];
        let runner = Recorder::default().answer("sfdisk --json", &table(SHRUNK, &other));
        let storage = storage(&runner, &json!({ "boot": { "loader": "systemd-boot" } }));
        let Err(Failure::Problem(problem)) = storage.add_partitions() else {
            panic!("it should fail");
        };
        assert_eq!(problem.code, "disk_changed");
        assert!(!runner.lines().concat().contains("--append"));
    }

    #[test]
    fn an_earlier_installs_partition_with_the_same_name_is_not_used() {
        let mut hardware = windows_computer(Firmware::Uefi);
        let mut earlier = hardware.disks[0].partitions[0].clone();
        earlier.path = "/dev/sda3".to_owned();
        earlier.filesystem = Some("ext4".to_owned());
        hardware.disks[0].partitions.push(earlier);
        let (resolved, plan) = dual_boot(&json!({}), &hardware);
        let old = entry(3, 150 << 21, MIB, "tuxsculpt-root");
        let new = entry(4, 151 << 21, MIB, "tuxsculpt-root");
        let runner = Recorder::default().answer("sfdisk --json", &table(SHRUNK, &[old, new]));
        let mut storage = Storage::new(&runner, &resolved, &plan, None);
        storage.find_partitions().unwrap();
        assert_eq!(storage.layout.partitions["root"], "aaaa-4");
    }

    #[test]
    fn a_finished_layout_is_found_again_after_a_restart() {
        // Detection now lists the new partitions too.
        let mut hardware = windows_computer(Firmware::Uefi);
        let mut root = hardware.disks[0].partitions[0].clone();
        root.path = "/dev/sda3".to_owned();
        root.filesystem = Some("ext4".to_owned());
        hardware.disks[0].partitions.push(root);
        let (resolved, plan) = dual_boot(&json!({}), &hardware);
        let runner = Recorder::default().answer("sfdisk --json", &table(SHRUNK, &added()));
        let mut storage = Storage::new(&runner, &resolved, &plan, None);
        assert!(storage.find_existing().unwrap());
        assert_eq!(storage.layout.partitions["root"], "aaaa-3");
    }

    #[test]
    fn a_partition_of_windows_is_never_taken_for_the_new_system() {
        // The new one filled a gap in the numbers, so it isn't the last.
        let mut hardware = windows_computer(Firmware::Bios);
        let mut last = hardware.disks[0].partitions[0].clone();
        last.path = "/dev/sda3".to_owned();
        hardware.disks[0].partitions.push(last);
        let node = |number: u32| format!("/dev/disk/by-id/x-part{number}");
        let mbr = json!({ "partitiontable": { "label": "dos", "id": "0x1a2b3c4d", "partitions": [
            { "node": node(1), "start": MIB, "size": 100 * MIB, "type": "7", "bootable": true },
            { "node": node(2), "start": 150_u64 << 21, "size": MIB, "type": "83" },
            { "node": node(3), "start": 190_u64 << 21, "size": MIB, "type": "27" },
        ] } });
        let runner = Recorder::default().answer("sfdisk --json", &mbr.to_string());
        let (resolved, plan) = dual_boot(&json!({}), &hardware);
        let mut storage = Storage::new(&runner, &resolved, &plan, None);
        assert!(storage.find_existing().unwrap());
        assert_eq!(storage.layout.partitions["root"], "1a2b3c4d-02");
    }

    #[test]
    fn only_new_partitions_are_formatted() {
        let runner = Recorder::default().answer("sfdisk --json", &table(SHRUNK, &added()));
        let mut storage = storage(&runner, &json!({}));
        let esp = storage
            .partitions
            .iter()
            .find(|partition| partition.name == "esp");
        assert_eq!(esp.unwrap().change, PartitionChange::Keep);
        storage.partition().unwrap();
        storage.format().unwrap();
        runner.find("mkfs.ext4 -F -q -- /dev/disk/by-partuuid/aaaa-3");
        assert!(!runner.lines().concat().contains("mkfs.fat"));
    }

    #[test]
    fn windows_starts_from_the_shared_efi_partition() {
        let runner = Recorder::default()
            .answer("sfdisk --json", &table(SHRUNK, &added()))
            .answer("blkid", "ABCD-1234\n");
        let mut storage = storage(&runner, &json!({}));
        storage.partition().unwrap();
        let id = "ABCD-1234".to_owned();
        assert_eq!(
            storage.windows().unwrap(),
            Some(Windows::Uefi { esp_id: id })
        );
        runner.find("value -- /dev/disk/by-partuuid/aaaa-1");
    }

    #[test]
    fn windows_starts_from_the_active_partition_on_old_computers() {
        let node = |number: u32| format!("/dev/disk/by-id/x-part{number}");
        let mbr = json!({ "partitiontable": { "label": "dos", "id": "0x1a2b3c4d", "partitions": [
            { "node": node(1), "start": MIB, "size": 100 * MIB, "type": "7", "bootable": true },
            { "node": node(2), "start": 101 * MIB, "size": SHRUNK / 512, "type": "7" },
            { "node": node(3), "start": 150_u64 << 21, "size": MIB, "type": "83" },
        ] } });
        let runner = Recorder::default()
            .answer("sfdisk --json", &mbr.to_string())
            .answer("blkid", "0123456789ABCDEF\n");
        let (resolved, plan) = dual_boot(&json!({}), &windows_computer(Firmware::Bios));
        let mut storage = Storage::new(&runner, &resolved, &plan, None);
        storage.partition().unwrap();
        assert_eq!(storage.layout.partitions["root"], "1a2b3c4d-03");
        let id = "0123456789ABCDEF".to_owned();
        assert_eq!(
            storage.windows().unwrap(),
            Some(Windows::Bios { partition: 1, id })
        );
        runner.find("value -- /dev/disk/by-partuuid/1a2b3c4d-01");
    }

    /// Mounts and releases the disk, and returns the commands with Windows' copy of its bootloader.
    fn fallback_commands(runner: &Recorder) -> Vec<String> {
        let mut storage = storage(runner, &json!({}));
        storage.partition().unwrap();
        storage.mount().unwrap();
        storage.release().unwrap();
        let mut lines = runner.lines();
        let is_about_it = |line: &String| {
            line.contains("BOOTX64.EFI") && !line.starts_with("test") || line.starts_with("umount")
        };
        lines.retain(is_about_it);
        lines
    }

    #[test]
    fn windows_copy_of_its_bootloader_is_put_back() {
        const COPY: &str = "/run/tuxsculpt/target/boot/efi/EFI/BOOT/BOOTX64.EFI";
        // An interrupted install left the first copy, which is Windows' own. The one that's there
        // now could be a new bootloader's.
        let disk = table(SHRUNK, &added());
        let runner = Recorder::default().answer("sfdisk --json", &disk);
        let put_back = format!("mv --force -- {COPY}.tuxsculpt {COPY}");
        let unmount = format!("umount --recursive -- {TARGET}");
        assert_eq!(
            fallback_commands(&runner),
            [put_back.as_str(), unmount.as_str()]
        );
        // Even when the install is being cancelled.
        assert!(!runner.find(&put_back).can_be_stopped());

        let runner = Recorder::default()
            .answer("sfdisk --json", &disk)
            .fail("test -e /run/tuxsculpt/target/boot/efi/EFI/BOOT/BOOTX64.EFI.tuxsculpt");
        assert_eq!(
            fallback_commands(&runner),
            [
                // Half a copy never gets the name that's looked for.
                format!("cp -- {COPY} {COPY}.new"),
                format!("mv --force -- {COPY}.new {COPY}.tuxsculpt"),
                unmount.clone(),
            ]
        );

        let runner = Recorder::default()
            .answer("sfdisk --json", &disk)
            .fail("test -e");
        assert_eq!(fallback_commands(&runner), [unmount]);
    }

    #[test]
    fn the_disk_is_released_when_the_bootloader_cannot_be_put_back() {
        let runner = Recorder::default()
            .answer("sfdisk --json", &table(SHRUNK, &added()))
            .fail("mv --force");
        let mut storage = storage(&runner, &json!({}));
        storage.partition().unwrap();
        storage.mount().unwrap();
        assert!(storage.release().is_err());
        runner.find("umount --recursive");
    }

    fn problems(runner: &Recorder, changes: &Value, firmware: Firmware) -> Vec<&'static str> {
        let (resolved, plan) = dual_boot(changes, &windows_computer(firmware));
        let storage = Storage::new(runner, &resolved, &plan, None);
        let found = storage.shared_disk_problems().unwrap();
        assert!(
            found.iter().all(|problem| problem.fix.is_some()),
            "{found:#?}"
        );
        found.into_iter().map(|problem| problem.code).collect()
    }

    #[test]
    fn a_healthy_disk_with_enough_room_has_no_problems() {
        let runner = Recorder::default().answer("sfdisk --json", &table(WINDOWS_BYTES, &[]));
        assert_eq!(problems(&runner, &json!({}), Firmware::Uefi), [""; 0]);
        runner.find("ntfs-3g.probe --readwrite /dev/sda2");
    }

    #[test]
    fn linux_for_bios_is_a_problem_next_to_a_system_that_uses_uefi() {
        let runner = Recorder::default().answer("sfdisk --json", &table(WINDOWS_BYTES, &[]));
        assert_eq!(
            problems(&runner, &json!({}), Firmware::Bios),
            ["other_firmware"]
        );
    }

    #[test]
    fn a_hibernated_windows_is_a_problem() {
        let runner = Recorder::default()
            .answer("sfdisk --json", &table(WINDOWS_BYTES, &[]))
            .fail("ntfs-3g.probe");
        assert_eq!(
            problems(&runner, &json!({}), Firmware::Uefi),
            ["windows_not_shut_down"]
        );
    }

    #[test]
    fn a_disk_that_already_has_the_new_partitions_is_ready() {
        // MBR tables only hold 4 partitions, so there's no room for the same ones again.
        let changes = json!({});
        let hardware = windows_computer(Firmware::Uefi);
        let (_, plan) = dual_boot(&changes, &hardware);
        let count = u32::try_from(
            plan.steps
                .iter()
                .find_map(|step| match &step.action {
                    crate::plan::Action::Partition { partitions, .. } => {
                        let is_new = |partition: &&PlannedPartition| {
                            partition.change == PartitionChange::Create
                        };
                        Some(partitions.iter().filter(is_new).count())
                    }
                    _ => None,
                })
                .unwrap(),
        )
        .unwrap();
        let start = ((WINDOWS_BYTES - (100 << 30)) >> 9) + (1 << 21);
        let size = (108_u64 << 21) / u64::from(count);
        let added: Vec<_> = (0..count)
            .map(|index| {
                entry(
                    3 + index,
                    start + u64::from(index) * size,
                    size << 9,
                    "tuxsculpt-x",
                )
            })
            .collect();
        let runner = Recorder::default()
            .answer("sfdisk --json", &table(WINDOWS_BYTES - (100 << 30), &added));
        let problems = storage(&runner, &changes).shared_disk_problems().unwrap();
        assert!(problems.is_empty(), "{problems:#?}");
    }

    #[test]
    fn a_disk_without_an_efi_partition_is_a_problem() {
        // A FAT partition of another type isn't one, and Windows must not be shrunk for nothing.
        let without_efi =
            table(WINDOWS_BYTES, &[]).replace(ESP, "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7");
        let runner = Recorder::default().answer("sfdisk --json", &without_efi);
        assert_eq!(
            problems(&runner, &json!({}), Firmware::Uefi),
            ["no_efi_partition"]
        );
    }

    #[test]
    fn free_space_in_pieces_is_a_problem() {
        // 10 GiB are free, but there's a partition in the middle.
        let middle = entry(3, 195 << 21, MIB, "Data");
        let runner = Recorder::default().answer("sfdisk --json", &table(WINDOWS_BYTES, &[middle]));
        let mut hardware = windows_computer(Firmware::Uefi);
        let mut data = hardware.disks[0].partitions[1].clone();
        data.path = "/dev/sda3".to_owned();
        data.size_bytes = MIB << 9;
        hardware.disks[0].partitions.push(data);
        let changes = json!({ "dual_boot": { "linux_size": null } });
        let (resolved, plan) = dual_boot(&changes, &hardware);
        let storage = Storage::new(&runner, &resolved, &plan, None);
        let problems = storage.shared_disk_problems().unwrap();
        let codes: Vec<_> = problems.iter().map(|problem| problem.code).collect();
        assert_eq!(codes, ["not_enough_free_space"]);
        // Nothing is shrunk, so it doesn't matter how Windows was shut down.
        assert!(!runner.lines().concat().contains("probe"));
    }

    #[test]
    fn a_full_mbr_table_is_a_problem() {
        let partitions: Vec<_> = (1..=4_u32)
            .map(|number| json!({ "node": format!("/dev/sda{number}"), "start": u64::from(number) * MIB, "size": MIB }))
            .collect();
        let mbr = json!({ "partitiontable": { "label": "dos", "partitions": partitions } });
        let runner = Recorder::default().answer("sfdisk --json", &mbr.to_string());
        assert_eq!(
            problems(&runner, &json!({}), Firmware::Bios),
            ["no_partition_slots"]
        );
    }

    #[test]
    fn another_kind_of_table_than_planned_is_a_problem() {
        let without_efi = table(WINDOWS_BYTES, &[]).replace(
            "C12A7328-F81F-11D2-BA4B-00A0C93EC93B",
            "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7",
        );
        let runner = Recorder::default().answer("sfdisk --json", &without_efi);
        assert_eq!(
            problems(&runner, &json!({}), Firmware::Bios),
            ["other_partition_table"]
        );
    }

    #[test]
    fn macos_is_only_left_alone() {
        let mut hardware = windows_computer(Firmware::Uefi);
        hardware.disks[0].partitions[1].filesystem = Some("apfs".to_owned());
        let changes = json!({ "dual_boot": { "system": "macos", "linux_size": "9G" } });
        let (resolved, plan) = dual_boot(&changes, &hardware);
        let runner = Recorder::default().answer("sfdisk --json", &table(WINDOWS_BYTES, &[]));
        let storage = Storage::new(&runner, &resolved, &plan, None);
        // GRUB can't start it. The Mac's own menu does.
        assert_eq!(storage.windows().unwrap(), None);
        // A Mac doesn't start macOS from here, and may need Linux to be.
        storage.keep_fallback().unwrap();
        storage.restore_fallback().unwrap();
        assert_eq!(storage.shared_disk_problems().unwrap(), []);
        let lines = runner.lines();
        assert!(
            lines.iter().all(|line| line.contains("sfdisk --json")),
            "{lines:?}"
        );

        // Next to a smaller free piece, the advice is about macOS.
        let middle = entry(3, 195 << 21, MIB, "Data");
        let runner = Recorder::default().answer("sfdisk --json", &table(WINDOWS_BYTES, &[middle]));
        let mut storage_hardware = hardware.clone();
        let mut data = hardware.disks[0].partitions[1].clone();
        data.path = "/dev/sda3".to_owned();
        data.size_bytes = MIB << 9;
        storage_hardware.disks[0].partitions.push(data);
        let (resolved, plan) = dual_boot(&changes, &storage_hardware);
        let problems = Storage::new(&runner, &resolved, &plan, None)
            .shared_disk_problems()
            .unwrap();
        let fix = problems[0].fix.as_deref().unwrap();
        assert!(fix.contains("diskutil apfs resizeContainer"), "{fix}");
    }

    #[test]
    fn a_whole_disk_has_nothing_to_share() {
        let runner = Recorder::default();
        let changes = json!({});
        let storage = Storage::new(
            &runner,
            &crate::exec::testing::resolved(&changes),
            &crate::exec::testing::plan_for(&changes),
            None,
        );
        let problems = storage.shared_disk_problems().unwrap();
        assert!(problems.is_empty(), "{problems:#?}");
        assert_eq!(storage.windows().unwrap(), None);
        storage.keep_fallback().unwrap();
        storage.restore_fallback().unwrap();
        assert_eq!(runner.lines(), [""; 0]);
    }
}
