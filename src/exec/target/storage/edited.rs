//! Disks whose partitions are changed 1 by 1: some stay, some are deleted, and some are new.

use std::fmt::Write as _;

use super::{
    Placed, Storage, label,
    shared::{SMALLEST_ROOT, disk_changed, sizes, with_smallest_root},
    table::{self, Entry, Place, Table},
};
use crate::{
    config::{storage::PartitionTable, system::Firmware},
    detect::{self, Partition},
    diagnostic::Diagnostic,
    exec::{Failure, command::Cmd},
    plan::{PartitionChange, PlannedPartition},
    resolve::Resolved,
    text::size,
};

/// The links to partitions by their ID.
const BY_ID: &str = "/dev/disk/by-partuuid/";

/// The computer's disks from before the install.
pub(super) struct Edited {
    disks: Vec<detect::Disk>,
    firmware: Firmware,
}

impl Edited {
    /// Returns `None` when the install doesn't keep any partition by itself.
    pub(super) fn new(resolved: &Resolved) -> Option<Self> {
        let disk = resolved.config.disk.as_ref()?;
        if !disk.edits_partitions() {
            return None;
        }
        let hardware = resolved.hardware.as_ref();
        Some(Self {
            disks: hardware.map_or_default(|hardware| hardware.disks.clone()),
            firmware: resolved.target.firmware,
        })
    }

    fn disk(&self, name: &str) -> Option<&detect::Disk> {
        let mut disks = self.disks.iter();
        disks.find(|disk| disk.path == name || disk.ids.iter().any(|id| id == name))
    }

    /// Returns 1 name for a disk, whichever one is used.
    fn name<'n>(&'n self, disk: &'n str) -> &'n str {
        self.disk(disk).map_or(disk, stable_name)
    }

    /// Returns an existing partition and the disk it's on.
    fn partition(&self, device: &str) -> Option<(&detect::Disk, &Partition)> {
        self.disks.iter().find_map(|disk| {
            let mut partitions = disk.partitions.iter();
            let found = partitions.find(|partition| partition.is_at(device))?;
            Some((disk, found))
        })
    }
}

fn stable_name(disk: &detect::Disk) -> &str {
    disk.ids.first().unwrap_or(&disk.path)
}

/// Returns whether `entry` is this partition, which was there before the install.
fn is_it(table: &Table, entry: &Entry, partition: &Partition) -> bool {
    let id = partition.ids.iter().find_map(|id| id.strip_prefix(BY_ID));
    entry.number() == table::number(&partition.path)
        && id.is_none_or(|id| id.eq_ignore_ascii_case(&table.id(entry)))
}

/// What to do with the partitions of 1 disk.
struct Edit<'e> {
    /// The disk's name.
    disk: &'e str,
    /// `None` for a disk that's empty.
    known: Option<&'e detect::Disk>,
    /// The existing partitions to delete.
    deleted: Vec<&'e Partition>,
    created: Vec<&'e PlannedPartition>,
}

impl Edit<'_> {
    /// Returns the numbers of the partitions to delete, including the ones that an interrupted
    /// install created. `None` when the disk isn't what it was.
    fn unwanted(&self, table: &Table) -> Option<Vec<u32>> {
        let known = self.known.map_or(&[][..], |disk| &disk.partitions);
        let is_deleted = |known: &Partition| {
            self.deleted
                .iter()
                .any(|deleted| deleted.path == known.path)
        };
        let kept: Vec<_> = known.iter().filter(|known| !is_deleted(known)).collect();
        let entries = table.entries();
        let is_there = |partition: &&Partition| {
            let mut entries = entries.iter();
            entries.any(|entry| is_it(table, entry, partition))
        };
        if !kept.iter().all(is_there) {
            return None;
        }
        let is_among = |partitions: &[&Partition], entry: &Entry| {
            let mut partitions = partitions.iter();
            partitions.any(|partition| is_it(table, entry, partition))
        };
        let others = entries.iter().filter(|entry| !is_among(&kept, entry));
        let is_unwanted =
            |entry: &Entry| is_among(&self.deleted, entry) || self.is_own(table, entry);
        others
            .map(|entry| entry.number().filter(|_| is_unwanted(entry)))
            .collect()
    }

    /// Returns whether an install of this plan created `entry`, as far as the table tells.
    fn is_own(&self, table: &Table, entry: &Entry) -> bool {
        if table.is_mbr() {
            let mut created = self.created.iter();
            return created.any(|partition| entry.is_for(&partition.name));
        }
        let mut names = self.created.iter().map(|partition| label(&partition.name));
        names.any(|name| entry.name() == Some(&name))
    }
}

impl Storage<'_> {
    fn edited(&self) -> Result<&Edited, Failure> {
        self.edited.as_ref().ok_or_else(disk_changed)
    }

    /// Returns the disk that a new partition goes on.
    fn chosen_disk<'s>(
        &'s self,
        edited: &'s Edited,
        partition: &'s PlannedPartition,
    ) -> Result<&'s str, Failure> {
        let name = partition
            .disk
            .as_deref()
            .map_or_else(|| self.device(), Ok)?;
        Ok(edited.name(name))
    }

    /// Returns what changes on each disk.
    fn edits(&self) -> Result<Vec<Edit<'_>>, Failure> {
        let edited = self.edited()?;
        let mut edits: Vec<Edit> = Vec::new();
        for planned in &self.partitions {
            let existing = planned
                .device
                .as_deref()
                .and_then(|device| edited.partition(device));
            let disk = match (planned.change, existing) {
                (PartitionChange::Create, _) => self.chosen_disk(edited, planned)?,
                (PartitionChange::Delete, Some((disk, _))) => stable_name(disk),
                (PartitionChange::Delete, None) => return Err(disk_changed()),
                (PartitionChange::Keep | PartitionChange::Format | PartitionChange::Clear, _) => {
                    continue;
                }
            };
            let at = edits.iter().position(|edit| edit.disk == disk);
            let at = at.unwrap_or_else(|| {
                edits.push(Edit {
                    disk,
                    known: edited.disk(disk),
                    deleted: Vec::new(),
                    created: Vec::new(),
                });
                edits.len() - 1
            });
            match existing {
                Some((_, partition)) => edits[at].deleted.push(partition),
                None => edits[at].created.push(planned),
            }
        }
        Ok(edits)
    }

    /// Reads a disk's partition table. `None` when it has none, and never had partitions.
    fn table_of(&self, edit: &Edit) -> Result<Option<Table>, Failure> {
        let had_partitions = edit.known.is_some_and(|disk| !disk.partitions.is_empty());
        match Table::read(self.runner, edit.disk) {
            Ok(table) => Ok(Some(table)),
            Err(Failure::Problem(_)) if !had_partitions => Ok(None),
            Err(failure) => Err(failure),
        }
    }

    /// Deletes and creates partitions, and leaves all the others as they are. Nothing is on the new
    /// ones yet, so what an interrupted install did is done again.
    pub(super) fn edit_partitions(&self) -> Result<(), Failure> {
        let edits = self.edits()?;
        let mut work = Vec::new();
        // Checks every disk before the first one changes.
        for edit in &edits {
            let table = self.table_of(edit)?;
            let unwanted = match &table {
                Some(table) => {
                    let unwanted = edit.unwanted(table).ok_or_else(disk_changed)?;
                    if table.disturbs_others(&unwanted) {
                        return Err(Failure::Problem(Box::new(disturbs_others(edit.disk))));
                    }
                    unwanted
                }
                None => Vec::new(),
            };
            work.push((edit, table, unwanted));
        }
        for (edit, table, unwanted) in work {
            match table {
                Some(table) => self.edit_table(edit, &table, &unwanted)?,
                None => self.create_table(edit)?,
            }
        }
        self.run("udevadm", ["settle"])
    }

    fn edit_table(&self, edit: &Edit, table: &Table, unwanted: &[u32]) -> Result<(), Failure> {
        if !unwanted.is_empty() {
            // The last ones first, because deleting one inside an extended partition gives the ones
            // after it other numbers.
            let mut numbers = unwanted.to_vec();
            numbers.sort_unstable_by(|a, b| b.cmp(a));
            let numbers: Vec<_> = numbers.iter().map(u32::to_string).collect();
            let args = ["--delete", "--", edit.disk].into_iter();
            let delete = Cmd::new("sfdisk", args.chain(numbers.iter().map(String::as_str)));
            self.runner.run(&delete.must_finish())?;
        }
        if edit.created.is_empty() {
            return Ok(());
        }
        let table = table.without(unwanted);
        let bytes = edit.known.map_or(0, |disk| disk.size_bytes);
        let places = table
            .places(&sizes(&edit.created), bytes)
            .ok_or_else(disk_changed)?;
        let mut script = String::new();
        for (partition, Place { start, size }) in edit.created.iter().zip(places) {
            let description = super::description(partition, table.is_mbr(), false);
            let _ = writeln!(script, "start={start}, size={size}, {description}");
        }
        self.append(edit.disk, script)
    }

    fn create_table(&self, edit: &Edit) -> Result<(), Failure> {
        let created = edit.created.iter().copied();
        let script = super::script(self.table, created, |_| false);
        self.write_table(edit.disk, script)
    }

    /// Finds the partitions that the new system uses.
    pub(super) fn find_edited(&self) -> Result<Vec<Placed>, Failure> {
        let edited = self.edited()?;
        let mut placed = Vec::new();
        let mut used: Vec<(String, u32)> = Vec::new();
        for planned in &self.partitions {
            if planned.change == PartitionChange::Delete {
                continue;
            }
            let existing = match &planned.device {
                Some(device) => Some(edited.partition(device).ok_or_else(disk_changed)?),
                None => None,
            };
            let disk = match existing {
                Some((disk, _)) => stable_name(disk),
                None => self.chosen_disk(edited, planned)?,
            };
            let table = Table::read(self.runner, disk)?;
            let known = edited.disk(disk).map_or(&[][..], |disk| &disk.partitions);
            let is_new = |entry: &&Entry| {
                let mut known = known.iter();
                !known.any(|partition| is_it(&table, entry, partition))
            };
            let entries = table.entries().iter();
            let entry = match existing {
                Some((_, partition)) => entries
                    .into_iter()
                    .find(|entry| is_it(&table, entry, partition)),
                // Its number may be the one of a partition that was deleted, so they come in order.
                None if table.is_mbr() => entries
                    .filter(|entry| entry.is_for(&planned.name))
                    .filter(|entry| self.is_free(edited, &table, entry, disk, &used))
                    .min_by_key(|entry| entry.start()),
                None => {
                    let name = label(&planned.name);
                    entries
                        .filter(|entry| entry.name() == Some(&name))
                        .max_by_key(is_new)
                }
            };
            let entry = entry.ok_or_else(super::unexpected_partitions)?;
            let number = entry.number().ok_or_else(super::unexpected_partitions)?;
            used.push((disk.to_owned(), number));
            placed.push(Placed {
                name: planned.name.clone(),
                disk: disk.to_owned(),
                number: Some(number),
                id: table.id(entry),
            });
        }
        Ok(placed)
    }

    /// Returns whether a partition on an MBR disk is neither kept nor another one of the plan.
    fn is_free(
        &self,
        edited: &Edited,
        table: &Table,
        entry: &Entry,
        disk: &str,
        used: &[(String, u32)],
    ) -> bool {
        let is_used = used
            .iter()
            .any(|(other, number)| other == disk && entry.number() == Some(*number));
        let known = edited.disk(disk).map_or(&[][..], |disk| &disk.partitions);
        let is_deleted = |partition: &Partition| {
            self.partitions.iter().any(|planned| {
                planned.change == PartitionChange::Delete
                    && planned
                        .device
                        .as_deref()
                        .is_some_and(|device| partition.is_at(device))
            })
        };
        let is_kept = known
            .iter()
            .any(|partition| is_it(table, entry, partition) && !is_deleted(partition));
        !is_used && !is_kept
    }

    /// Finds what would stop the changes halfway. Changes nothing.
    pub(super) fn edit_problems(&self) -> Result<Vec<Diagnostic>, Failure> {
        let Some(edited) = &self.edited else {
            return Ok(Vec::new());
        };
        let mut problems = Vec::new();
        for edit in self.edits()? {
            let Some(table) = self.table_of(&edit)? else {
                continue;
            };
            let unwanted = edit.unwanted(&table).ok_or_else(disk_changed)?;
            if table.disturbs_others(&unwanted) {
                problems.push(disturbs_others(edit.disk));
                continue;
            }
            let table = table.without(&unwanted);
            // Where GRUB goes depends on the table.
            let is_mbr = self.table == PartitionTable::Mbr;
            let has_start = self.device()? == edit.disk && edited.firmware == Firmware::Bios;
            if has_start && table.is_mbr() != is_mbr {
                problems.push(super::shared::other_table(is_mbr));
                continue;
            }
            if !table.has_slots(edit.created.len()) {
                problems.push(super::shared::no_slots(edit.created.len()));
                continue;
            }
            let sizes = sizes(&edit.created);
            let is_root = |partition: &&PlannedPartition| partition.name == "root";
            let sizes = if edit.created.iter().any(is_root) {
                with_smallest_root(&sizes)
            } else {
                sizes
            };
            let bytes = edit.known.map_or(0, |disk| disk.size_bytes);
            if !sizes.is_empty() && table.places(&sizes, bytes).is_none() {
                problems.push(no_room(edit.disk, sizes.into_iter().flatten().sum()));
            }
        }
        problems.extend(self.unlock_problems()?);
        Ok(problems)
    }

    /// Checks that the passphrase opens the encrypted partitions that are kept.
    fn unlock_problems(&self) -> Result<Vec<Diagnostic>, Failure> {
        // An install never gets here without its passphrase. Checking the computer can.
        let (Some(edited), Some(passphrase)) = (&self.edited, &self.passphrase) else {
            return Ok(Vec::new());
        };
        let mut problems = Vec::new();
        for planned in self.partitions.iter().filter(|planned| planned.is_locked()) {
            let device = planned.device.as_deref().unwrap_or_default();
            let device = edited
                .partition(device)
                .map_or(device, |(_, partition)| &partition.path);
            let args = ["open", "--test-passphrase", "--key-file", "-", "--", device];
            let test = Cmd::new("cryptsetup", args).input(passphrase.clone());
            if !crate::exec::succeeded(self.runner.run(&test).map(|_| ()))? {
                let message = format!("The passphrase doesn't unlock {device}.");
                let problem =
                    Diagnostic::error("wrong_passphrase", "encryption.passphrase", message);
                problems.push(problem.fix(
                    "Use the passphrase that this partition has now. The new system gets the same one.",
                ));
            }
        }
        Ok(problems)
    }
}

/// A partition inside an extended one can't stay when the extended one, or one before it, goes.
fn disturbs_others(disk: &str) -> Diagnostic {
    let message =
        format!("A partition to keep on {disk} is inside an extended partition that would change.");
    Diagnostic::general("extended_partition_changes", message).fix(
        "Copy its files to another disk first. With \"scheme\" set to \"manual\", you can also keep the extended partition and everything in it.",
    )
}

fn no_room(disk: &str, needed: u64) -> Diagnostic {
    let message = format!(
        "The new partitions need {} of free space in one piece, and {disk} doesn't have that.",
        size(needed)
    );
    Diagnostic::error("not_enough_free_space", "disk", message).fix(format!(
        "Delete more partitions, or use smaller sizes. The system needs at least {}.",
        size(SMALLEST_ROOT)
    ))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::super::{Failure, Storage};
    use crate::{
        detect::Hardware,
        exec::testing::{Recorder, planned},
    };

    const MIB: u64 = 2048;
    const GIB: u64 = 1024 * MIB;

    fn entry(disk: &str, number: u32, (start, size): (u64, u64), id: &str, name: &str) -> Value {
        json!({
            "node": format!("{disk}{number}"), "start": start, "size": size, "uuid": id,
            "type": "0FC63DAF-8483-4772-8E79-3D69D8477DE4", "name": name,
        })
    }

    fn table(label: &str, partitions: &[Value]) -> String {
        json!({ "partitiontable": {
            "label": label, "id": "0x1a2b3c4d", "sectorsize": 512, "partitions": partitions,
        } })
        .to_string()
    }

    /// The first disk's partitions: EFI, an old system, and home folders.
    fn old() -> Vec<Value> {
        vec![
            entry("/dev/sda", 1, (MIB, GIB), "OLD-1", "EFI"),
            entry(
                "/dev/sda",
                2,
                (MIB + GIB, 40 * GIB),
                "OLD-2",
                "tuxsculpt-root",
            ),
            entry("/dev/sda", 3, (MIB + 41 * GIB, 100 * GIB), "OLD-3", "home"),
        ]
    }

    /// A computer with [`old`] on its first disk, and a second disk that's empty.
    fn computer() -> Hardware {
        let partition = |number: u32, gibibytes: u64, filesystem: &str| {
            json!({
                "path": format!("/dev/sda{number}"),
                "ids": [format!("/dev/disk/by-partuuid/old-{number}")],
                "size_bytes": gibibytes << 30, "filesystem": filesystem, "mounted": false,
            })
        };
        let disk = |path: &str, id: &str, partitions: &[Value]| {
            json!({
                "path": path, "ids": [id], "size_bytes": 200_u64 << 30, "removable": false,
                "partitions": partitions,
            })
        };
        let first = [
            partition(1, 1, "vfat"),
            partition(2, 40, "ext4"),
            partition(3, 100, "xfs"),
        ];
        serde_json::from_value(json!({
            "cpu": { "architecture": "x86_64", "threads": 4 },
            "firmware": "uefi", "tpm2": false, "apple_t2": false, "gpus": [],
            "disks": [
                disk("/dev/sda", "/dev/disk/by-id/x", &first),
                disk("/dev/sdb", "/dev/disk/by-id/second", &[]),
            ],
        }))
        .unwrap()
    }

    fn layout(partitions: &Value) -> Value {
        json!({ "disk": { "scheme": "manual", "partitions": partitions } })
    }

    /// Replaces the system, and keeps the EFI partition and the home folders.
    fn reinstall() -> Value {
        layout(&json!([
            { "action": "keep", "device": "/dev/sda1", "mount": "/boot/efi" },
            { "action": "delete", "device": "/dev/sda2" },
            { "action": "keep", "device": "/dev/sda3", "mount": "/home" },
            { "action": "create", "mount": "/", "filesystem": "ext4" },
        ]))
    }

    fn storage<'a>(runner: &'a Recorder, changes: &Value) -> Storage<'a> {
        let (resolved, plan) = planned(changes, &computer());
        Storage::new(runner, &resolved, &plan, Some("correct horse"))
    }

    #[test]
    fn only_marked_partitions_are_deleted_and_new_ones_get_their_space() {
        let runner = Recorder::default().answer("sfdisk --json", &table("gpt", &old()));
        let storage = storage(&runner, &reinstall());
        storage.edit_partitions().unwrap();
        let lines = runner.lines();
        let at = |text: &str| lines.iter().position(|line| line == text);
        let delete = at("sfdisk --delete -- /dev/disk/by-id/x 2");
        let append =
            at("sfdisk --append --wipe never --wipe-partitions always -- /dev/disk/by-id/x");
        assert!(delete.is_some() && delete < append, "{lines:#?}");
        let append = runner.find("--append");
        // The largest free space is after the home folders.
        assert!(
            append.has_input(&format!("start={}, size=", MIB + 141 * GIB)),
            "{append:?}"
        );
        assert!(append.has_input("type=linux, name=\"tuxsculpt-root\"\n"));
        assert!(!append.can_be_stopped() && !runner.find("--delete").can_be_stopped());
    }

    #[test]
    fn an_interrupted_change_starts_over_without_the_partitions_it_made() {
        let mut half = old();
        half[1] = entry(
            "/dev/sda",
            2,
            (MIB + GIB, 40 * GIB),
            "NEW-2",
            "tuxsculpt-root",
        );
        let runner = Recorder::default().answer("sfdisk --json", &table("gpt", &half));
        storage(&runner, &reinstall()).edit_partitions().unwrap();
        runner.find("sfdisk --delete -- /dev/disk/by-id/x 2");
    }

    #[test]
    fn a_disk_that_changed_since_the_plan_is_left_alone() {
        let without_home = old()[..2].to_vec();
        let mut with_another = old();
        with_another.push(entry(
            "/dev/sda",
            4,
            (MIB + 150 * GIB, GIB),
            "PHOTOS",
            "photos",
        ));
        for partitions in [without_home, with_another] {
            let runner = Recorder::default().answer("sfdisk --json", &table("gpt", &partitions));
            let Err(Failure::Problem(problem)) = storage(&runner, &reinstall()).edit_partitions()
            else {
                panic!("it should fail");
            };
            assert_eq!(problem.code, "disk_changed");
            assert_eq!(runner.lines().len(), 1, "{:#?}", runner.lines());
        }
    }

    /// Puts the home folders on the second disk.
    fn two_disks() -> Value {
        layout(&json!([
            { "action": "keep", "device": "/dev/sda1", "mount": "/boot/efi" },
            { "action": "format", "device": "/dev/sda2", "mount": "/", "filesystem": "ext4", "label": "system" },
            { "action": "create", "disk": "/dev/disk/by-id/second", "mount": "/home", "filesystem": "xfs" },
        ]))
    }

    #[test]
    fn an_empty_disk_gets_a_partition_table() {
        let runner = Recorder::default()
            .answer("sfdisk --json -- /dev/disk/by-id/x", &table("gpt", &old()))
            .fail("sfdisk --json -- /dev/disk/by-id/second");
        storage(&runner, &two_disks()).edit_partitions().unwrap();
        let write = runner.find("sfdisk --wipe always");
        assert!(write.to_string().ends_with("-- /dev/disk/by-id/second"));
        assert!(write.has_input("label: gpt\ntype=linux, name=\"tuxsculpt-home\"\n"));
        // Nothing about the first disk's partitions changes.
        assert!(!runner.lines().concat().contains("--append"));
    }

    #[test]
    fn partitions_are_found_on_their_own_disks() {
        let home = entry("/dev/sdb", 1, (MIB, GIB), "NEW-HOME", "tuxsculpt-home");
        let runner = Recorder::default()
            .answer("-- /dev/disk/by-id/x", &table("gpt", &old()))
            .answer("-- /dev/disk/by-id/second", &table("gpt", &[home]))
            .answer("blkid", "1111-2222\n");
        let mut storage = storage(&runner, &two_disks());
        storage.find_partitions().unwrap();
        assert_eq!(storage.layout.partitions["root"], "old-2");
        assert_eq!(storage.layout.partitions["home"], "new-home");
        let (start, others) = storage.start_disks().unwrap();
        assert_eq!(
            (start.path, start.esp_number),
            ("/dev/disk/by-id/x", Some(1))
        );
        assert!(others.is_empty());
        storage.format().unwrap();
        let formatted: Vec<_> = runner
            .lines()
            .into_iter()
            .filter(|line| line.starts_with("mkfs"))
            .collect();
        assert_eq!(
            formatted,
            [
                "mkfs.ext4 -F -q -L system -- /dev/disk/by-partuuid/old-2",
                "mkfs.xfs -f -q -- /dev/disk/by-partuuid/new-home",
            ]
        );
    }

    #[test]
    fn a_new_partition_is_not_mistaken_for_an_old_one_with_its_name() {
        let mut partitions = old();
        partitions.push(entry(
            "/dev/sda",
            4,
            (MIB + 141 * GIB, GIB),
            "NEW",
            "tuxsculpt-root",
        ));
        let runner = Recorder::default().answer("sfdisk --json", &table("gpt", &partitions));
        let changes = layout(&json!([
            { "action": "keep", "device": "/dev/sda1", "mount": "/boot/efi" },
            { "action": "create", "mount": "/", "filesystem": "ext4" },
        ]));
        let mut storage = storage(&runner, &changes);
        storage.find_partitions().unwrap();
        assert_eq!(storage.layout.partitions["root"], "new");
    }

    /// [`computer`] with an MBR table, whose partitions have these numbers.
    fn mbr_computer(numbers: &[u32]) -> Hardware {
        let mut hardware = computer();
        for (partition, number) in hardware.disks[0].partitions.iter_mut().zip(numbers) {
            partition.path = format!("/dev/sda{number}");
            partition.ids = vec![format!("/dev/disk/by-partuuid/1a2b3c4d-{number:02x}")];
        }
        hardware
    }

    fn mbr_entry(number: u32, start: u64, size: u64, kind: &str) -> Value {
        json!({ "node": format!("/dev/sda{number}"), "start": start, "size": size, "type": kind })
    }

    #[test]
    fn a_new_efi_partition_on_an_mbr_disk_is_found_by_its_type() {
        let partitions = [
            mbr_entry(1, MIB + 141 * GIB, GIB, "ef"),
            mbr_entry(2, MIB + 142 * GIB, 40 * GIB, "83"),
            mbr_entry(3, MIB + 41 * GIB, 100 * GIB, "83"),
        ];
        let changes = layout(&json!([
            { "action": "delete", "device": "/dev/sda1" },
            { "action": "delete", "device": "/dev/sda2" },
            { "action": "keep", "device": "/dev/sda3", "mount": "/home" },
            { "action": "create", "mount": "/boot/efi", "filesystem": "vfat", "size": "1G" },
            { "action": "create", "mount": "/", "filesystem": "ext4" },
        ]));
        let (resolved, plan) = planned(&changes, &mbr_computer(&[1, 2, 3]));
        let runner = Recorder::default().answer("sfdisk --json", &table("dos", &partitions));
        let mut storage = Storage::new(&runner, &resolved, &plan, None);
        storage.find_partitions().unwrap();
        assert_eq!(storage.layout.partitions["esp"], "1a2b3c4d-01");
        assert_eq!(storage.layout.partitions["root"], "1a2b3c4d-02");
        // An interrupted change starts over.
        storage.edit_partitions().unwrap();
        runner.find("sfdisk --delete -- /dev/disk/by-id/x 2 1");
    }

    #[test]
    fn a_kept_partition_never_goes_with_the_extended_one_around_it() {
        let partitions = [
            mbr_entry(1, MIB, GIB, "83"),
            mbr_entry(2, MIB + GIB, 150 * GIB, "5"),
            mbr_entry(5, 2 * MIB + GIB, 100 * GIB, "83"),
        ];
        let runner = Recorder::default().answer("sfdisk --json", &table("dos", &partitions));
        let changes = layout(&json!([
            { "action": "delete", "device": "/dev/sda1" },
            { "action": "delete", "device": "/dev/sda2" },
            { "action": "keep", "device": "/dev/sda5", "mount": "/home" },
            { "action": "create", "mount": "/boot/efi", "filesystem": "vfat", "size": "1G" },
            { "action": "create", "mount": "/", "filesystem": "ext4" },
        ]));
        let (resolved, plan) = planned(&changes, &mbr_computer(&[1, 2, 5]));
        let storage = Storage::new(&runner, &resolved, &plan, None);
        let problems = storage.edit_problems().unwrap();
        assert_eq!(problems[0].code, "extended_partition_changes");
        assert!(storage.edit_partitions().is_err());
        assert!(!runner.lines().concat().contains("--delete"));
    }

    #[test]
    fn a_disk_without_room_is_found_before_anything_changes() {
        let runner = Recorder::default().answer("sfdisk --json", &table("gpt", &old()));
        let changes = |size: &str| {
            layout(&json!([
                { "action": "keep", "device": "/dev/sda1", "mount": "/boot/efi" },
                { "action": "create", "mount": "/", "filesystem": "ext4", "size": size },
            ]))
        };
        assert_eq!(
            storage(&runner, &changes("50G")).edit_problems().unwrap(),
            []
        );
        let problems = storage(&runner, &changes("70G")).edit_problems().unwrap();
        assert_eq!(problems[0].code, "not_enough_free_space");
    }

    #[test]
    fn the_passphrase_has_to_unlock_what_is_kept() {
        let mut hardware = computer();
        hardware.disks[0].partitions[2].filesystem = Some("crypto_LUKS".to_owned());
        let mut changes = layout(&json!([
            { "action": "keep", "device": "/dev/sda1", "mount": "/boot/efi" },
            { "action": "delete", "device": "/dev/sda2" },
            { "action": "keep", "device": "/dev/sda3", "mount": "/home", "filesystem": "xfs" },
            { "action": "create", "mount": "/boot", "filesystem": "ext4", "size": "1G" },
            { "action": "create", "mount": "/", "filesystem": "ext4" },
        ]));
        changes["encryption"] = json!({ "luks": true, "passphrase": { "secret": "disk" } });
        let (resolved, plan) = planned(&changes, &hardware);
        let problems = |runner: &Recorder, passphrase| {
            let storage = Storage::new(runner, &resolved, &plan, passphrase);
            let problems = storage.edit_problems().unwrap();
            problems
                .into_iter()
                .map(|problem| problem.code)
                .collect::<Vec<_>>()
        };
        let runner = || Recorder::default().answer("sfdisk --json", &table("gpt", &old()));
        let right = runner();
        assert_eq!(problems(&right, Some("correct horse")), [""; 0]);
        let test = right.find("cryptsetup open --test-passphrase --key-file - -- /dev/sda3");
        assert!(test.has_input("correct horse"));

        let wrong = runner().fail("--test-passphrase");
        assert_eq!(problems(&wrong, Some("battery")), ["wrong_passphrase"]);
        // "preflight" also runs without secrets.
        assert_eq!(problems(&runner(), None), [""; 0]);
    }
}
