//! Disks that are combined, so that the system survives losing 1 of them.

use super::{InUse, Placed, ROOT, Storage};
use crate::{
    config::storage::{RaidBackend, RaidLevel},
    exec::{Failure, command::Cmd, succeeded},
};

/// Where version 1.2 of an array's header is on each disk.
const HEADER_AT: usize = 4096;
/// Every header starts with it.
const HEADER_START: u32 = 0xa92b_4efc;
/// How many words of 4 bytes the header has before the roles of the disks.
const HEADER_WORDS: usize = 64;
/// Where the checksum, the most disks the header can have and the block size are.
const CHECKSUM_WORD: usize = 54;
const DISKS_WORD: usize = 55;
const BLOCK_SIZE_WORD: usize = 56;

/// Every disk of the array has the same partitions.
pub(super) struct Array {
    pub(super) level: RaidLevel,
    pub(super) backend: RaidBackend,
    pub(super) disks: Vec<String>,
}

/// An array of partitions, as the new system finds it again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::exec) struct ArrayId {
    /// The array's path, which is the same on every start.
    pub(in crate::exec) device: String,
    pub(in crate::exec) id: String,
}

/// Returns the path of the array with the partitions called `name`.
pub(super) fn device(name: &str) -> String {
    format!("/dev/md/tuxsculpt-{name}")
}

/// Returns how btrfs spreads data over disks.
fn profile(level: RaidLevel) -> &'static str {
    match level {
        RaidLevel::Raid0 => "raid0",
        RaidLevel::Raid1 => "raid1",
        RaidLevel::Raid10 => "raid10",
    }
}

impl Storage<'_> {
    /// Returns whether the partitions called `name` on each disk are 1 array. The computer's firmware
    /// can't read arrays, so what it starts from is on each disk by itself.
    pub(super) fn is_combined(&self, name: &str) -> bool {
        self.array.as_ref().is_some_and(|array| {
            !matches!(name, "esp" | "bios") && (name != ROOT || array.backend == RaidBackend::Mdadm)
        })
    }

    /// Returns the partitions called `name` on every disk that's there.
    pub(super) fn copies(&self, name: &str) -> Vec<&Placed> {
        let placed = self.placed.iter();
        placed.filter(|placed| placed.name == name).collect()
    }

    fn combined(&self) -> Vec<String> {
        let names = self.partitions.iter().map(|planned| &planned.name);
        names
            .filter(|name| self.is_combined(name))
            .cloned()
            .collect()
    }

    /// Creates the arrays. The disks are copied in the background, and the system can be used
    /// meanwhile.
    pub(in crate::exec) fn combine(&mut self) -> Result<(), Failure> {
        let Some(array) = &self.array else {
            return Ok(());
        };
        let level = array.level;
        for name in self.combined() {
            let array = device(&name);
            // An interrupted install may have left it running.
            if self.is_running(&array)? {
                self.run("mdadm", ["--stop", &array])?;
            }
            let members = self.member_paths(&name);
            let count = members.len().to_string();
            let mut args = vec!["--create", &array, "--run", "--homehost=any"];
            let short = array.trim_start_matches("/dev/md/");
            args.extend(["--name", short, "--metadata", "1.2"]);
            // Computers start from a copy of /boot on any disk.
            let level = if name == "boot" {
                RaidLevel::Raid1
            } else {
                level
            };
            args.extend(["--level", profile(level).trim_start_matches("raid")]);
            args.extend(["--raid-devices", &count]);
            if level != RaidLevel::Raid0 {
                // After a crash, only what was being written is copied again.
                args.extend(["--bitmap", "internal"]);
            }
            args.extend(members.iter().map(String::as_str));
            self.run("mdadm", args)?;
            self.in_use.push(InUse::Array(array.clone()));
            self.support_older_kernels(&array, &members)?;
        }
        self.run("udevadm", ["settle"])
    }

    /// Makes a new, empty array the same as before Linux 6.19. Since then, the kernel writes the block
    /// size into new ones, and older kernels, such as Debian 13's, refuse to start them. It leaves
    /// arrays without it alone. `mdadm` has no option for this.
    fn support_older_kernels(&self, array: &str, members: &[String]) -> Result<(), Failure> {
        self.run("mdadm", ["--stop", array])?;
        for member in members {
            let skip = format!("--skip-bytes={HEADER_AT}");
            let options = [
                "--address-radix=n",
                "--format=x4",
                "--output-duplicates",
                &skip,
                "--read-bytes=4096",
                member,
            ];
            let header = self.runner.run(&Cmd::new("od", options))?;
            let Some(change) = without_block_size(&header)? else {
                continue;
            };
            let seek = HEADER_AT + CHECKSUM_WORD * 4;
            let write = format!(
                "printf '{change}' | dd of={member} bs=1 seek={seek} conv=notrunc,fsync status=none"
            );
            self.run("sh", ["-c", &write])?;
        }
        self.start(array, members)
    }

    fn start(&self, array: &str, members: &[String]) -> Result<(), Failure> {
        let args = ["--assemble", array, "--run", "--homehost=any"];
        let members = members.iter().map(String::as_str);
        self.run("mdadm", args.into_iter().chain(members))
    }

    /// Starts the arrays that an earlier run created.
    pub(in crate::exec) fn assemble(&mut self) -> Result<(), Failure> {
        for name in self.combined() {
            let array = device(&name);
            // The computer may have found it by itself.
            if !self.is_running(&array)? {
                self.start(&array, &self.member_paths(&name))?;
            }
            self.in_use.push(InUse::Array(array));
        }
        if self.array.is_some() {
            self.run("udevadm", ["settle"])?;
        }
        Ok(())
    }

    fn is_running(&self, array: &str) -> Result<bool, Failure> {
        let exists = Cmd::new("test", ["-b", array]);
        succeeded(self.runner.run(&exists).map(|_| ()))
    }

    fn member_paths(&self, name: &str) -> Vec<String> {
        let copies = self.copies(name).into_iter();
        copies.map(|placed| super::by_id(&placed.id)).collect()
    }

    /// Returns the devices of a new filesystem, and the options that spread it over them.
    pub(super) fn native_raid(&self, name: &str) -> Option<(Vec<&'static str>, Vec<String>)> {
        let array = self.array.as_ref()?;
        if name != ROOT || array.backend != RaidBackend::Native {
            return None;
        }
        // Without a copy of its structure, 1 bad sector could lose everything.
        let structure = match array.level {
            RaidLevel::Raid0 => RaidLevel::Raid1,
            level => level,
        };
        let options = [
            "--data",
            profile(array.level),
            "--metadata",
            profile(structure),
        ];
        Some((options.to_vec(), self.member_paths(name)))
    }

    /// Returns every array, for the new system's settings.
    pub(in crate::exec) fn arrays(&self) -> Result<Vec<ArrayId>, Failure> {
        let mut arrays = Vec::new();
        for name in self.combined() {
            let device = device(&name);
            let output = self.read("mdadm", ["--detail", "--export", &device])?;
            let id = output
                .lines()
                .find_map(|line| line.strip_prefix("MD_UUID="));
            let id = id.ok_or_else(|| {
                let message = format!("mdadm didn't say which ID {device} has.");
                Failure::problem("command_failed", message)
            })?;
            let id = id.to_owned();
            arrays.push(ArrayId { device, id });
        }
        Ok(arrays)
    }
}

/// Returns what replaces the checksum, the number of disks and the block size in an array's header, so
/// that it has no block size. It's written for `printf`. `None` when the header has none already.
/// `header` is what `od` printed.
fn without_block_size(header: &str) -> Result<Option<String>, Failure> {
    let words = header.split_whitespace();
    let words: Result<Vec<_>, _> = words.map(|word| u32::from_str_radix(word, 16)).collect();
    let mut words = words.unwrap_or_default();
    let is_header = words.first() == Some(&HEADER_START);
    let disks = words.get(DISKS_WORD).copied().filter(|_| is_header);
    // The role of each disk comes after the header, in 2 bytes.
    let length = disks.map(|disks| HEADER_WORDS + (disks as usize).div_ceil(2));
    let (Some(disks), Some(length)) = (disks, length.filter(|length| *length <= words.len()))
    else {
        let message = "mdadm wrote an array header that tuxsculpt doesn't know.".to_owned();
        return Err(Failure::problem("command_failed", message));
    };
    if words[BLOCK_SIZE_WORD] == 0 {
        return Ok(None);
    }
    words[CHECKSUM_WORD] = 0;
    words[BLOCK_SIZE_WORD] = 0;
    let mut summed = words[..length].to_vec();
    if disks % 2 == 1 {
        // The role after the last disk's isn't a part of the header.
        summed[length - 1] &= u32::from(u16::MAX);
    }
    let sum: u64 = summed.into_iter().map(u64::from).sum();
    let checksum = (sum & u64::from(u32::MAX)) + (sum >> 32);
    // Only the lower 4 bytes count.
    let changed = [checksum, u64::from(disks), 0].map(u64::to_le_bytes);
    let bytes = changed.iter().flat_map(|word| &word[..4]);
    let bytes: Vec<_> = bytes.map(|byte| format!("\\{byte:03o}")).collect();
    Ok(Some(bytes.concat()))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::without_block_size;
    use crate::exec::target::storage::Storage;
    use crate::exec::testing::{Recorder, plan_for, resolved};

    /// The start of a header that Linux 7.3 wrote, for a block size of 512 bytes.
    const HEADER: &str = "\
        a92b4efc 00000001 00000001 00000000 bd8c5bc4 c712b786 afcdb8cd 6a123b32
        3a796e61 73787574 706c7563 6f722d74 0000746f 00000000 00000000 00000000
        6b35318e 00000000 00000001 00000000 01efa800 00000000 00000000 00000002
        00000008 00000000 00000000 00000000 00000000 00000000 00000000 00000000
        00004800 00000000 01efa800 00000000 00000008 00000000 00000000 00000000
        00000000 00000000 96421119 911cd864 0c95365a 0e7c58f8 00080000 00000010
        6b35328c 00000000 00000099 00000000 ffffffff ffffffff f23ec90f 00000002
        00000200 00000000 00000000 00000000 00000000 00000000 00000000 00000000
        00010000 00000000\n";

    /// What `sfdisk` prints for a disk with `count` partitions, whose IDs start with `id`.
    fn table(id: &str, count: u32) -> String {
        let partitions: Vec<_> = (1..=count)
            .map(|number| json!({ "node": format!("/dev/x{number}"), "uuid": format!("{id}-{number}") }))
            .collect();
        json!({ "partitiontable": { "label": "gpt", "id": "X", "partitions": partitions } })
            .to_string()
    }

    fn recorder(partitions: u32) -> Recorder {
        Recorder::default()
            .answer("--json -- /dev/disk/by-id/x", &table("one", partitions))
            .answer("--json -- /dev/disk/by-id/y", &table("two", partitions))
            .answer("blkid", "ABCD-1234\n")
            .answer("mdadm --detail", "MD_LEVEL=raid1\nMD_UUID=1:2:3:4\n")
            .answer("od ", HEADER)
            .fail("test -b")
    }

    fn raid(changes: &Value) -> Value {
        let raid = json!({ "level": "raid1", "disks": ["/dev/disk/by-id/x", "/dev/disk/by-id/y"] });
        let mut raid = json!({ "disk": { "raid": raid } });
        json_patch::merge(&mut raid, changes);
        raid
    }

    fn storage<'a>(runner: &'a Recorder, changes: &Value) -> Storage<'a> {
        let changes = raid(changes);
        let plan = plan_for(&changes);
        Storage::new(runner, &resolved(&changes), &plan, Some("correct horse"))
    }

    fn native() -> Value {
        json!({ "disk": { "filesystem": "btrfs", "raid": { "backend": "native" } } })
    }

    #[test]
    fn every_disk_gets_the_same_partitions() {
        let runner = recorder(2);
        let mut storage = storage(&runner, &json!({}));
        storage.partition().unwrap();
        for disk in ["x", "y"] {
            let write = runner.find(&format!(
                "sfdisk --wipe always --wipe-partitions always -- /dev/disk/by-id/{disk}"
            ));
            assert!(write.has_input("type=uefi, name=\"tuxsculpt-esp\"\n"));
            assert!(write.has_input("type=raid, name=\"tuxsculpt-root\"\n"));
        }
        let names: Vec<_> = storage.layout.partitions.iter().collect();
        assert_eq!(names.len(), 4, "{names:?}");
        assert_eq!(storage.layout.partitions["root"], "one-2");
        assert_eq!(storage.layout.partitions["root#2"], "two-2");
        let (first, others) = storage.start_disks().unwrap();
        assert_eq!(
            (first.path, first.esp_id),
            ("/dev/disk/by-id/x", Some("one-1"))
        );
        let others: Vec<_> = others.iter().map(|disk| (disk.path, disk.esp_id)).collect();
        assert_eq!(others, [("/dev/disk/by-id/y", Some("two-1"))]);
    }

    #[test]
    fn the_root_partitions_become_1_array_with_the_filesystem_on_it() {
        let runner = recorder(2);
        let mut storage = storage(&runner, &json!({}));
        storage.partition().unwrap();
        storage.combine().unwrap();
        storage.format().unwrap();
        runner.find(
            "mdadm --create /dev/md/tuxsculpt-root --run --homehost=any --name tuxsculpt-root --metadata 1.2 --level 1 --raid-devices 2 --bitmap internal /dev/disk/by-partuuid/one-2 /dev/disk/by-partuuid/two-2",
        );
        runner.find("mkfs.ext4 -F -q -- /dev/md/tuxsculpt-root");
        storage.release().unwrap();
        runner.find("mdadm --stop /dev/md/tuxsculpt-root");
    }

    #[test]
    fn older_kernels_can_start_the_array() {
        let runner = recorder(2);
        let mut storage = storage(&runner, &json!({}));
        storage.partition().unwrap();
        storage.combine().unwrap();
        let lines = runner.lines();
        let at = |part: &str| lines.iter().position(|line| line.contains(part));
        let created = at("mdadm --create /dev/md/tuxsculpt-root");
        let stopped = at("mdadm --stop /dev/md/tuxsculpt-root");
        let changed = at("dd of=/dev/disk/by-partuuid/two-2");
        let started = at("mdadm --assemble /dev/md/tuxsculpt-root");
        assert!(created.is_some() && created < stopped, "{lines:#?}");
        assert!(stopped < changed && changed < started, "{lines:#?}");
        // The block size is gone, and the checksum is lower by as much.
        let change = runner.find("dd of=/dev/disk/by-partuuid/one-2").to_string();
        assert!(
            change.contains(r"\\017\\307\\076\\362\\002\\000\\000\\000\\000\\000\\000\\000"),
            "{change}"
        );
    }

    #[test]
    fn an_array_from_an_older_kernel_stays_as_it_is() {
        let header = HEADER.replace("00000200 ", "00000000 ");
        assert_eq!(without_block_size(&header).unwrap(), None);
        assert!(without_block_size("12345678").is_err());
    }

    #[test]
    fn only_the_roles_of_the_disks_count() {
        // 3 disks, so the last 2 bytes come after the header.
        let header = |after: &str| {
            HEADER
                .replace("f23ec90f 00000002", "f23ec90f 00000003")
                .replace("00010000 00000000\n", &format!("00010000 {after}0002\n"))
        };
        let change = without_block_size(&header("0000")).unwrap();
        assert!(change.is_some());
        assert_eq!(without_block_size(&header("ffff")).unwrap(), change);
    }

    #[test]
    fn every_disk_with_an_mbr_table_can_start_the_computer() {
        let runner = recorder(1);
        let changes = json!({ "boot": { "firmware": "bios" }, "disk": { "table": "mbr" } });
        let mut storage = storage(&runner, &changes);
        storage.partition().unwrap();
        let (first, others) = storage.start_disks().unwrap();
        assert_eq!(first.path, "/dev/disk/by-id/x");
        let others: Vec<_> = others.iter().map(|disk| disk.path).collect();
        assert_eq!(others, ["/dev/disk/by-id/y"]);
    }

    #[test]
    fn each_efi_partition_looks_the_same_to_the_new_system() {
        let runner = recorder(2);
        let mut storage = storage(&runner, &json!({}));
        storage.partition().unwrap();
        storage.format().unwrap();
        runner.find("mkfs.fat -F 32 -- /dev/disk/by-partuuid/one-1");
        // /etc/fstab finds whichever is there by this ID.
        runner.find("mkfs.fat -F 32 -i ABCD1234 -- /dev/disk/by-partuuid/two-1");
    }

    #[test]
    fn encryption_goes_around_the_filesystem_and_inside_the_array() {
        let runner = recorder(3);
        let changes = json!({ "encryption": { "luks": true, "passphrase": { "secret": "disk" } } });
        let mut storage = storage(&runner, &changes);
        storage.partition().unwrap();
        storage.combine().unwrap();
        storage.encrypt().unwrap();
        storage.format().unwrap();
        let format = runner.find("luksFormat").to_string();
        assert!(format.ends_with("/dev/md/tuxsculpt-root"), "{format}");
        runner.find("mkfs.ext4 -F -q -- /dev/mapper/tuxsculpt-root");
        runner.find("mkfs.ext4 -F -q -- /dev/md/tuxsculpt-boot");
        let arrays = storage.arrays().unwrap();
        let devices: Vec<_> = arrays.iter().map(|array| array.device.as_str()).collect();
        assert_eq!(
            devices,
            ["/dev/md/tuxsculpt-boot", "/dev/md/tuxsculpt-root"]
        );
        assert_eq!(arrays[0].id, "1:2:3:4");
    }

    #[test]
    fn boot_is_on_every_disk_whatever_the_level() {
        let runner = recorder(3);
        let changes = json!({
            "disk": { "raid": { "level": "raid0" } },
            "encryption": { "luks": true, "passphrase": { "secret": "disk" } },
        });
        let mut storage = storage(&runner, &changes);
        storage.partition().unwrap();
        storage.combine().unwrap();
        assert!(
            runner
                .find("--create /dev/md/tuxsculpt-boot")
                .to_string()
                .contains("--level 1 ")
        );
        let root = runner.find("--create /dev/md/tuxsculpt-root").to_string();
        assert!(
            root.contains("--level 0 ") && !root.contains("--bitmap"),
            "{root}"
        );
    }

    #[test]
    fn btrfs_combines_disks_itself() {
        let runner = recorder(3);
        let mut changes = native();
        changes["disk"]["swap"] = json!({ "type": "partition", "size": "2G" });
        let mut storage = storage(&runner, &changes);
        storage.partition().unwrap();
        storage.combine().unwrap();
        storage.format().unwrap();
        runner.find("mkfs.btrfs --force --quiet --data raid1 --metadata raid1 -- /dev/disk/by-partuuid/one-3 /dev/disk/by-partuuid/two-3");
        runner.find("--create /dev/md/tuxsculpt-swap");
        assert!(
            !runner
                .lines()
                .concat()
                .contains("--create /dev/md/tuxsculpt-root")
        );
    }

    #[test]
    fn an_array_that_is_there_already_is_used() {
        let runner = Recorder::default()
            .answer("--json -- /dev/disk/by-id/x", &table("one", 2))
            .answer("--json -- /dev/disk/by-id/y", &table("two", 2))
            .answer("od ", HEADER);
        let mut storage = storage(&runner, &json!({}));
        storage.partition().unwrap();
        storage.assemble().unwrap();
        assert!(!runner.lines().concat().contains("--assemble"));
        // An interrupted install left it, so it's made again.
        storage.combine().unwrap();
        runner.find("mdadm --stop");
        runner.find("mdadm --create");
    }

    #[test]
    fn a_running_system_uses_the_disks_that_are_left() {
        let blocks = json!({ "blockdevices": [{
            "path": "/dev/sdb", "type": "disk", "children": [
                { "path": "/dev/sdb1", "type": "part", "partuuid": "two-1" },
                { "path": "/dev/sdb2", "type": "part", "partuuid": "two-2", "children": [
                    { "path": "/dev/md127", "type": "raid1" },
                ] },
            ],
        }] });
        let installed = recorder(2);
        let mut before = storage(&installed, &json!({}));
        before.partition().unwrap();
        let runner = Recorder::default().answer("lsblk", &blocks.to_string());
        let mut storage = storage(&runner, &json!({}));
        storage.use_running(before.layout()).unwrap();
        let (start, others) = storage.start_disks().unwrap();
        assert_eq!(
            (start.path, start.esp_number, start.esp_id),
            ("/dev/sdb", Some(1), Some("two-1"))
        );
        assert!(others.is_empty());
        assert_eq!(
            storage.filesystem_device("root").unwrap(),
            "/dev/md/tuxsculpt-root"
        );
    }
}
