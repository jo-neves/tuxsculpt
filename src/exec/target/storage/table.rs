//! Reads a disk's partition table, and finds room in it for more partitions.

use serde::Deserialize;

use crate::exec::{
    Failure,
    command::{Cmd, Runner},
};

/// Partitions start and end at whole mebibytes, as every current partitioning tool does it.
pub(super) const MEBIBYTE: u64 = 1024 * 1024;
/// The type of an EFI partition, in GPT and in MBR tables.
const ESP: [&str; 2] = ["C12A7328-F81F-11D2-BA4B-00A0C93EC93B", "ef"];
/// How many partitions an MBR table holds, apart from the ones inside an extended partition.
const MBR_SLOTS: usize = 4;
/// MBR tables count sectors with 32 bits.
const MBR_SECTORS: u64 = 1 << 32;

/// A partition table, as `sfdisk --json` describes it.
#[derive(Debug, Clone, Deserialize)]
pub(super) struct Table {
    label: String,
    #[serde(default)]
    id: String,
    #[serde(default = "usual_sector_size")]
    sectorsize: u64,
    /// The last sector that partitions can use. Only GPT tables have it.
    lastlba: Option<u64>,
    #[serde(default)]
    partitions: Vec<Entry>,
}

/// A partition in the table.
#[derive(Debug, Clone, Deserialize)]
pub(super) struct Entry {
    node: String,
    #[serde(default)]
    start: u64,
    #[serde(default)]
    size: u64,
    #[serde(default, rename = "type")]
    kind: String,
    uuid: Option<String>,
    name: Option<String>,
    #[serde(default)]
    bootable: bool,
}

/// Where a new partition goes, in sectors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Place {
    pub(super) start: u64,
    pub(super) size: u64,
}

/// Older versions of `sfdisk` don't print it.
fn usual_sector_size() -> u64 {
    512
}

/// Returns the number at the end of a partition's path, such as 3 for `/dev/nvme0n1p3`.
pub(super) fn number(path: &str) -> Option<u32> {
    let name = path.trim_end_matches(|character: char| character.is_ascii_digit());
    path[name.len()..].parse().ok()
}

fn is_esp(kind: &str) -> bool {
    ESP.iter().any(|esp| esp.eq_ignore_ascii_case(kind))
}

impl Entry {
    pub(super) fn number(&self) -> Option<u32> {
        number(&self.node)
    }

    pub(super) fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// Returns whether an MBR table says that it's for Linux, or for its swap.
    pub(super) fn is_linux(&self) -> bool {
        matches!(self.kind.as_str(), "82" | "83")
    }

    /// Returns whether an MBR table gives it the type of the plan's partition called `name`.
    pub(super) fn is_for(&self, name: &str) -> bool {
        if name == super::ESP {
            return is_esp(&self.kind);
        }
        self.is_linux()
    }

    fn is_extended(&self) -> bool {
        matches!(self.kind.as_str(), "5" | "f" | "85")
    }

    fn is_logical(&self) -> bool {
        self.number()
            .is_some_and(|number| number as usize > MBR_SLOTS)
    }

    pub(super) fn start(&self) -> u64 {
        self.start
    }

    fn end(&self) -> u64 {
        self.start + self.size
    }
}

impl Table {
    /// Reads the partition table of `device`.
    pub(super) fn read(runner: &dyn Runner, device: &str) -> Result<Self, Failure> {
        #[derive(Deserialize)]
        struct Output {
            partitiontable: Table,
        }
        let output = runner.run(&Cmd::new("sfdisk", ["--json", "--", device]))?;
        let output: Output = serde_json::from_str(&output).map_err(|error| {
            Failure::problem(
                "unexpected_partitions",
                format!("Couldn't read the partitions of {device}: {error}."),
            )
        })?;
        Ok(output.partitiontable)
    }

    pub(super) fn is_mbr(&self) -> bool {
        self.label == "dos"
    }

    /// Returns the partitions that fit `is_wanted`, in the table's order.
    pub(super) fn matching(
        &self,
        is_wanted: impl Fn(&Entry) -> bool,
    ) -> impl DoubleEndedIterator<Item = &Entry> {
        self.partitions.iter().filter(move |entry| is_wanted(entry))
    }

    /// Returns the partition that BIOS computers start from.
    pub(super) fn active(&self) -> Option<&Entry> {
        self.partitions.iter().find(|entry| entry.bootable)
    }

    /// Returns the EFI partition.
    pub(super) fn esp(&self) -> Option<&Entry> {
        self.partitions.iter().find(|entry| is_esp(&entry.kind))
    }

    /// Returns the partition with this number.
    pub(super) fn entry(&self, number: u32) -> Option<&Entry> {
        let mut entries = self.partitions.iter();
        entries.find(|entry| entry.number() == Some(number))
    }

    /// Returns the ID of a partition in `/dev/disk/by-partuuid`.
    pub(super) fn id(&self, entry: &Entry) -> String {
        // The kernel makes up an ID from the disk's when the table has none.
        entry.uuid.as_ref().map_or_else(
            || {
                let disk = self.id.trim_start_matches("0x").to_lowercase();
                format!("{disk}-{:02x}", entry.number().unwrap_or_default())
            },
            |uuid| uuid.to_lowercase(),
        )
    }

    /// Returns whether the table has room for `count` more partitions, whatever their size.
    pub(super) fn has_slots(&self, count: usize) -> bool {
        let is_primary = |entry: &&Entry| {
            entry
                .number()
                .is_some_and(|number| number as usize <= MBR_SLOTS)
        };
        !self.is_mbr() || self.partitions.iter().filter(is_primary).count() + count <= MBR_SLOTS
    }

    /// Returns whether deleting the partitions with these numbers also changes one that stays. The
    /// partitions inside an extended one go with it, and get other numbers when an earlier one goes.
    pub(super) fn disturbs_others(&self, numbers: &[u32]) -> bool {
        if !self.is_mbr() {
            return false;
        }
        let is_deleted = |entry: &&Entry| {
            entry
                .number()
                .is_some_and(|number| numbers.contains(&number))
        };
        let (deleted, kept): (Vec<_>, Vec<_>) = self.partitions.iter().partition(is_deleted);
        kept.iter().filter(|entry| entry.is_logical()).any(|kept| {
            deleted.iter().any(|entry| {
                entry.is_extended() || (entry.is_logical() && entry.number() < kept.number())
            })
        })
    }

    /// Returns the size of a partition in bytes.
    pub(super) fn bytes(&self, entry: &Entry) -> u64 {
        entry.size * self.sectorsize
    }

    /// Returns `bytes` in sectors.
    pub(super) fn sectors(&self, bytes: u64) -> u64 {
        bytes / self.sectorsize
    }

    /// Returns this table with a partition that ends earlier.
    pub(super) fn with_size(mut self, number: u32, bytes: u64) -> Self {
        let size = self.sectors(bytes);
        let resize = |entry: Entry| {
            let is_it = entry.number() == Some(number);
            Entry {
                size: if is_it { size } else { entry.size },
                ..entry
            }
        };
        self.partitions = self.partitions.into_iter().map(resize).collect();
        self
    }

    /// Returns this table without the partitions with these numbers.
    pub(super) fn without(&self, numbers: &[u32]) -> Self {
        let is_kept = |entry: &Entry| {
            entry
                .number()
                .is_none_or(|number| !numbers.contains(&number))
        };
        let mut table = self.clone();
        table.partitions.retain(is_kept);
        table
    }

    /// Returns where partitions of these sizes in bytes go: one after another, in the largest free
    /// space. One without a size gets what's left. `None` when they don't fit. `disk_bytes` is the
    /// size of the disk.
    pub(super) fn places(&self, sizes: &[Option<u64>], disk_bytes: u64) -> Option<Vec<Place>> {
        let step = self.sectors(MEBIBYTE);
        let (mut start, end) = self.largest_gap(disk_bytes)?;
        let fixed: u64 = sizes
            .iter()
            .flatten()
            .map(|bytes| self.sectors(*bytes).next_multiple_of(step))
            .sum();
        let left = (end - start).checked_sub(fixed)?;
        let mut places = Vec::new();
        for size in sizes {
            let size = size.map_or(left, |bytes| self.sectors(bytes).next_multiple_of(step));
            if size == 0 {
                return None;
            }
            places.push(Place { start, size });
            start += size;
        }
        Some(places)
    }

    /// Returns the start and end of the largest free space, in whole mebibytes.
    fn largest_gap(&self, disk_bytes: u64) -> Option<(u64, u64)> {
        let step = self.sectors(MEBIBYTE);
        let last = self.lastlba.map_or_else(
            || self.sectors(disk_bytes).min(MBR_SECTORS),
            |sector| sector + 1,
        );
        let mut used: Vec<_> = self
            .partitions
            .iter()
            .map(|entry| (entry.start, entry.end()))
            .collect();
        used.push((last, last));
        used.sort_unstable();
        let mut free_from = step;
        let mut largest: Option<(u64, u64)> = None;
        for (start, end) in used {
            let gap = (free_from.next_multiple_of(step), start / step * step);
            let is_larger =
                largest.is_none_or(|(from, to)| gap.1.saturating_sub(gap.0) > to - from);
            if gap.1 > gap.0 && is_larger {
                largest = Some(gap);
            }
            // Partitions inside an extended one end before it does.
            free_from = free_from.max(end);
        }
        largest
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::exec::testing::Recorder;

    const GIBIBYTE: u64 = 1024 * MEBIBYTE;

    /// A 2 GiB disk like Windows sets up: EFI, reserved, Windows with 600 MiB, free space, recovery.
    fn windows() -> Table {
        serde_json::from_value(json!({
            "label": "gpt", "id": "X", "sectorsize": 512, "firstlba": 2048, "lastlba": 4_194_270,
            "partitions": [
                { "node": "/dev/disk/by-id/x-part1", "start": 2048, "size": 204_800, "type": "c12a7328-f81f-11d2-ba4b-00a0c93ec93b", "uuid": "AAAA-1" },
                { "node": "/dev/disk/by-id/x-part2", "start": 206_848, "size": 32768, "type": "E3C9E316-0B5C-4DB8-817D-F92DF00215AE", "uuid": "AAAA-2" },
                { "node": "/dev/disk/by-id/x-part3", "start": 239_616, "size": 1_228_800, "type": "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7", "uuid": "AAAA-3" },
                { "node": "/dev/disk/by-id/x-part4", "start": 2_697_216, "size": 614_400, "type": "DE94BBA4-06D1-4D40-A16A-BFD50179D6AC", "uuid": "AAAA-4" },
            ],
        }))
        .unwrap()
    }

    fn mbr(partitions: &serde_json::Value) -> Table {
        let table = json!({ "label": "dos", "id": "0x1A2B3C4D", "partitions": partitions });
        serde_json::from_value(table).unwrap()
    }

    #[test]
    fn new_partitions_fill_the_largest_free_space() {
        let places = windows()
            .places(&[Some(100 * MEBIBYTE), None], 2 * GIBIBYTE)
            .unwrap();
        // The free space between Windows and its recovery partition.
        let start = 239_616 + 1_228_800;
        assert_eq!(
            places,
            [
                Place {
                    start,
                    size: 204_800
                },
                Place {
                    start: start + 204_800,
                    size: 2_697_216 - start - 204_800
                },
            ]
        );
    }

    #[test]
    fn partitions_that_do_not_fit_have_no_place() {
        let table = windows();
        assert_eq!(table.places(&[Some(GIBIBYTE), None], 2 * GIBIBYTE), None);
        // The rest would be empty.
        assert_eq!(
            table.places(&[Some(600 * MEBIBYTE), None], 2 * GIBIBYTE),
            None
        );
    }

    #[test]
    fn a_full_disk_has_no_place() {
        let table =
            mbr(&json!([{ "node": "/dev/sda1", "start": 2048, "size": 2_095_104, "type": "7" }]));
        assert_eq!(table.places(&[None], GIBIBYTE), None);
    }

    #[test]
    fn shrinking_a_partition_makes_room() {
        let table = windows().with_size(3, 100 * MEBIBYTE);
        let places = table.places(&[None], 2 * GIBIBYTE).unwrap();
        assert_eq!(places[0].start, 239_616 + 204_800);
        assert_eq!(table.bytes(table.entry(3).unwrap()), 100 * MEBIBYTE);
    }

    #[test]
    fn places_start_at_a_whole_mebibyte() {
        let table = mbr(&json!([{ "node": "/dev/sda1", "start": 63, "size": 4000, "type": "7" }]));
        let places = table.places(&[None], GIBIBYTE).unwrap();
        assert_eq!(
            places,
            [Place {
                start: 4096,
                size: 2_097_152 - 4096
            }]
        );
    }

    #[test]
    fn free_space_inside_an_extended_partition_is_left_alone() {
        let table = mbr(&json!([
            { "node": "/dev/sda1", "start": 2048, "size": 204_800, "type": "7" },
            { "node": "/dev/sda2", "start": 206_848, "size": 1_800_000, "type": "f" },
            { "node": "/dev/sda5", "start": 208_896, "size": 2048, "type": "7" },
        ]));
        let places = table.places(&[None], GIBIBYTE).unwrap();
        assert_eq!(places[0].start, 2_007_040);
    }

    #[test]
    fn partitions_inside_an_extended_one_depend_on_the_others() {
        let table = mbr(&json!([
            { "node": "/dev/sda1", "type": "83" }, { "node": "/dev/sda2", "type": "5" },
            { "node": "/dev/sda5", "type": "82" }, { "node": "/dev/sda6", "type": "83" },
        ]));
        for (deleted, expected) in [
            (&[1][..], false),
            (&[6][..], false),
            (&[1, 2, 5, 6][..], false),
            (&[2][..], true),
            (&[1, 2, 5][..], true),
            (&[5][..], true),
        ] {
            assert_eq!(table.disturbs_others(deleted), expected, "{deleted:?}");
        }
        assert!(!windows().disturbs_others(&[2]));
    }

    #[test]
    fn an_mbr_table_holds_4_partitions() {
        let table = mbr(&json!([
            { "node": "/dev/sda1" }, { "node": "/dev/sda2" }, { "node": "/dev/sda5" },
        ]));
        assert!(table.has_slots(2) && !table.has_slots(3));
        assert!(windows().has_slots(3));
    }

    #[test]
    fn the_efi_partition_is_found_by_its_type() {
        assert_eq!(windows().esp().unwrap().number(), Some(1));
        let old = mbr(
            &json!([{ "node": "/dev/sda1", "type": "7" }, { "node": "/dev/sda2", "type": "ef" }]),
        );
        assert_eq!(old.esp().unwrap().number(), Some(2));
    }

    #[test]
    fn partitions_have_the_ids_that_the_kernel_uses() {
        let table = windows();
        assert_eq!(table.id(&table.partitions[2]), "aaaa-3");
        let old = mbr(&json!([{ "node": "/dev/sda12" }]));
        assert_eq!(old.id(&old.partitions[0]), "1a2b3c4d-0c");
    }

    #[test]
    fn numbers_come_from_the_end_of_the_path() {
        for (path, expected) in [
            ("/dev/sda3", Some(3)),
            ("/dev/nvme0n1p12", Some(12)),
            ("/dev/disk/by-id/x-part4", Some(4)),
            ("/dev/sda", None),
        ] {
            assert_eq!(number(path), expected, "{path}");
        }
    }

    #[test]
    fn an_unreadable_table_is_a_problem() {
        let runner = Recorder::default();
        assert!(Table::read(&runner, "/dev/sda").is_err());
    }
}
