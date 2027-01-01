//! LVM: volumes inside 1 partition, which can change their size later.

use std::collections::BTreeSet;

use super::{InUse, ROOT, SWAP, Storage, Target, unexpected_partitions};
use crate::{
    exec::{Failure, command::Cmd},
    plan::PartitionChange,
};

/// What the names of the groups with a system's volumes start with.
pub(in crate::exec) const GROUP: &str = "tuxsculpt_lvm";

/// The volumes of the new system. Its root uses the room that's left.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Volumes {
    /// The size of its swap, such as `4G`.
    pub(super) swap: Option<String>,
}

impl Storage<'_> {
    /// Returns the name of the group with the system's volumes. It has the ID of the partition that
    /// they're in, because LVM refuses 2 groups with the same name in 1 computer.
    fn group(&self) -> Result<String, Failure> {
        let id = self.ids_of(ROOT).next().ok_or_else(unexpected_partitions)?;
        let id = id.replace('-', "").to_lowercase();
        Ok(format!("{GROUP}_{id}"))
    }

    /// Returns where a volume is.
    pub(super) fn volume(&self, name: &str) -> Result<String, Failure> {
        // A hyphen separates both names, and theirs are doubled.
        Ok(format!("/dev/mapper/{}-{name}", self.group()?))
    }

    /// Creates the volumes in the partition for the root, and turns them on.
    pub(in crate::exec) fn create_volumes(&mut self) -> Result<(), Failure> {
        let Some(volumes) = self.lvm.clone() else {
            return Ok(());
        };
        let (device, group) = (self.container_device(ROOT)?, self.group()?);
        // An interrupted install may have created them already.
        self.free_volumes(&[&device])?;
        self.run("pvcreate", ["--yes", "-ff", "--", &device])?;
        self.run("vgcreate", ["--yes", "--", &group, &device])?;
        self.in_use.push(InUse::Group(group.clone()));
        let create = ["--yes", "--wipesignatures", "y"];
        if let Some(size) = &volumes.swap {
            let args = create
                .into_iter()
                .chain(["--size", size, "--name", SWAP, &group]);
            self.run("lvcreate", args)?;
        }
        let rest = ["--extents", "100%FREE", "--name", ROOT, &group];
        self.run("lvcreate", create.into_iter().chain(rest))
    }

    /// Turns on volumes that were created earlier.
    pub(in crate::exec) fn activate_volumes(&mut self) -> Result<(), Failure> {
        if self.lvm.is_none() {
            return Ok(());
        }
        let used = InUse::Group(self.group()?);
        if self.in_use.contains(&used) {
            return Ok(());
        }
        self.run("vgchange", ["--activate", "y", "--", &self.group()?])?;
        self.in_use.push(used);
        Ok(())
    }

    /// Turns off the volumes on everything that the install replaces, which would keep it in use. Live
    /// systems turn them on by themselves.
    pub(super) fn free_replaced(&self) -> Result<(), Failure> {
        if matches!(self.disk, Target::Image { .. }) || self.shared.is_some() {
            return Ok(());
        }
        if self.edited.is_none() {
            return self.free_volumes(&self.disks()?);
        }
        let replaced = self.partitions.iter().filter(|partition| {
            matches!(
                partition.change,
                PartitionChange::Delete | PartitionChange::Format | PartitionChange::Clear
            )
        });
        let replaced: Vec<_> = replaced
            .filter_map(|partition| partition.device.as_deref())
            .collect();
        self.free_volumes(&replaced)
    }

    /// Turns off the groups with volumes on `devices`, which are disks or partitions. Groups that are
    /// only on other disks stay on.
    pub(super) fn free_volumes(&self, devices: &[&str]) -> Result<(), Failure> {
        let list = ["--noheadings", "--options", "pv_name,vg_name"];
        let groups = match self.runner.run(&Cmd::new("pvs", list)) {
            Ok(groups) => groups,
            // Without LVM's programs, nothing turned volumes on.
            Err(Failure::Problem(_)) => return Ok(()),
            Err(failure) => return Err(failure),
        };
        // The ones that aren't in a group have only 1 name.
        let groups: Vec<_> = groups
            .lines()
            .filter_map(|line| line.trim().split_once(' '))
            .collect();
        if groups.is_empty() || devices.is_empty() {
            return Ok(());
        }
        let list = ["--noheadings", "--raw", "--output", "PATH", "--"];
        let list = list.iter().chain(devices).copied();
        let inside = self.runner.run(&Cmd::new("lsblk", list))?;
        let inside: BTreeSet<_> = inside.lines().map(str::trim).collect();
        let found = groups.iter().filter(|(path, _)| inside.contains(path));
        let found: BTreeSet<_> = found.map(|(_, group)| group.trim()).collect();
        found
            .into_iter()
            .try_for_each(|group| self.run("vgchange", ["--activate", "n", "--", group]))
    }

    pub(super) fn deactivate(group: &str) -> Cmd {
        Cmd::new("vgchange", ["--activate", "n", "--", group])
    }

    /// Returns whether swap is a volume.
    pub(super) fn has_swap_volume(&self) -> bool {
        let volumes = self.lvm.as_ref();
        volumes.is_some_and(|volumes| volumes.swap.is_some())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::exec::{
        target::storage::{Storage, Unlock},
        testing::{Recorder, plan_for, resolved},
    };

    fn recorder() -> Recorder {
        let partitions = json!([
            { "node": "/dev/sda1", "uuid": "AAAA-1" },
            { "node": "/dev/sda2", "uuid": "AAAA-2" },
            { "node": "/dev/sda3", "uuid": "AAAA-3" },
        ]);
        let table =
            json!({ "partitiontable": { "label": "gpt", "id": "X", "partitions": partitions } });
        Recorder::default()
            .answer("sfdisk --json", &table.to_string())
            .answer("blkid", "1111-2222\n")
    }

    #[test]
    fn swap_is_inside_the_encrypted_disk() {
        let config = json!({
            "disk": { "lvm": true, "swap": { "type": "partition", "size": "4G" } },
            "encryption": { "luks": true, "passphrase": { "secret": "disk" }, "hibernation": true },
        });
        let plan = plan_for(&config);
        let runner = recorder();
        let mut storage = Storage::new(&runner, &resolved(&config), &plan, Some("correct horse"));
        storage.partition().unwrap();
        storage.encrypt().unwrap();
        storage.create_volumes().unwrap();
        storage.format().unwrap();
        runner.find("pvcreate --yes -ff -- /dev/mapper/tuxsculpt-root");
        runner.find("--size 4G --name swap tuxsculpt_lvm_aaaa3");
        runner.find("mkswap -- /dev/mapper/tuxsculpt_lvm_aaaa3-swap");
        assert!(!runner.lines().concat().contains("vgchange"));
        let swap = "/dev/mapper/tuxsculpt_lvm_aaaa3-swap";
        assert_eq!(storage.resume_device().unwrap().as_deref(), Some(swap));
        let fstab = storage.fstab().unwrap();
        assert!(fstab.contains(&format!("{swap} none swap")));
        // It has no key of its own.
        assert_eq!(storage.crypttab().unwrap(), "");
        storage.release().unwrap();
        let lines = runner.lines();
        let end = &lines[lines.len() - 2..];
        assert!(end[0].contains("vgchange --activate n") && end[1].contains("cryptsetup close"));
    }

    #[test]
    fn grub_can_read_every_key_of_an_encrypted_boot() {
        let config = json!({
            "disk": { "lvm": true },
            "encryption": { "luks": true, "passphrase": { "secret": "disk" } },
        });
        let plan = plan_for(&config);
        let runner = recorder().fail("cryptsetup open --test-passphrase");
        let unlock = Unlock {
            encrypts_boot: true,
            ..Unlock::default()
        };
        let storage = Storage::new(&runner, &resolved(&config), &plan, Some("correct horse"));
        let mut storage = storage.with_unlock(unlock);
        // This disk has more partitions than the plan, which doesn't matter here.
        let _ = storage.partition();
        storage.add_recovery_key("cbde").unwrap();
        runner.find("cryptsetup luksAddKey --batch-mode --pbkdf pbkdf2 --key-file -");
    }

    #[test]
    fn only_groups_on_the_replaced_disk_are_turned_off() {
        // Also when the new system has no volumes.
        for config in [json!({ "disk": { "lvm": true } }), json!({})] {
            let plan = plan_for(&config);
            let runner = recorder()
                .answer(
                    "pvs",
                    "  /dev/sda3 tuxsculpt_lvm_aaaa\n  /dev/sdb1 other\n  /dev/sda9 \n",
                )
                .answer(
                    "lsblk",
                    "/dev/sda\n/dev/sda3\n/dev/mapper/tuxsculpt_lvm_aaaa-root\n",
                );
            let mut storage = Storage::new(&runner, &resolved(&config), &plan, None);
            // This disk has more partitions than the plan, which doesn't matter here.
            let _ = storage.partition();
            let lines = runner.lines();
            let at = |text: &str| lines.iter().position(|line| line.contains(text)).unwrap();
            assert!(at("vgchange --activate n -- tuxsculpt_lvm_aaaa") < at("sfdisk --wipe"));
            assert!(!lines.concat().contains("-- other"));
        }
    }

    #[test]
    fn a_system_without_lvm_s_programs_has_no_volumes() {
        let plan = plan_for(&json!({}));
        let runner = recorder().fail("pvs");
        let storage = Storage::new(&runner, &resolved(&json!({})), &plan, None);
        storage.free_replaced().unwrap();
        assert!(!runner.lines().concat().contains("vgchange"));
    }
}
