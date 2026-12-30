//! Finds the folders of an installed system that a new one keeps.

use std::path::Path;

use super::{
    Installation, LOOK,
    fstab::Entry,
    mount::{Access, Mounts},
    survey,
};
use crate::{
    config::{
        Config,
        storage::{Disk, DiskScheme, Filesystem},
    },
    detect::{Hardware, KeptFolder},
    diagnostic::Diagnostic,
    exec::{
        Failure, MISSING_SECRET, Reason, Stop,
        command::Runner,
        devices::{self, Device},
    },
    readiness::Secrets,
};

const PATH: &str = "disk.keep";

/// Finds the folders in `disk.keep`, and adds them to `hardware`. Changes nothing on the disks.
/// Validation reports what makes looking pointless, so this leaves it alone.
pub(in crate::exec) fn find(
    runner: &dyn Runner,
    config: &Config,
    hardware: &mut Hardware,
    secrets: &Secrets,
) -> Result<(), Stop> {
    let Some(disk) = config.disk.as_ref().filter(|disk| can_keep(disk)) else {
        return Ok(());
    };
    let target = disk.target.as_ref();
    let Some(target) = target.and_then(|target| hardware.disk(target.as_str())) else {
        return Ok(());
    };
    let encryption = config.encryption.as_ref();
    let secret = encryption.and_then(|encryption| encryption.passphrase.as_ref());
    let look = Search {
        runner,
        folder: Path::new(LOOK),
        disk: &target.path,
        passphrase: secrets.disk_passphrase(config),
        secret: secret.map(|secret| secret.secret.as_str()),
    };
    hardware.folders = Some(look.folders(disk)?);
    Ok(())
}

fn can_keep(disk: &Disk) -> bool {
    !disk.kept().is_empty()
        && disk.raid.is_none()
        && matches!(disk.scheme, None | Some(DiskScheme::Auto))
}

struct Search<'a> {
    runner: &'a dyn Runner,
    /// Where systems are mounted while they're looked at.
    folder: &'a Path,
    /// The disk to reinstall.
    disk: &'a str,
    passphrase: Option<&'a str>,
    /// The name of the passphrase in the config.
    secret: Option<&'a str>,
}

impl Search<'_> {
    fn folders(&self, disk: &Disk) -> Result<Vec<KeptFolder>, Stop> {
        let (mut systems, locked) =
            survey(self.runner, self.folder, self.passphrase).map_err(super::stop)?;
        systems.retain(|system| system.device.disk == self.disk);
        let system = match systems.as_slice() {
            [system] => system,
            [] => return Err(self.no_system(&locked)),
            several => return Err(several_systems(several)),
        };
        let devices = devices::list(self.runner).map_err(super::stop)?;
        let mut folders: Vec<KeptFolder> = Vec::new();
        for path in disk.kept() {
            let folder = self.folder(system, &devices, path.as_str())?;
            if folders.iter().any(|other| other.path == folder.path) {
                continue;
            }
            let other = folders
                .iter()
                .find(|other| other.device == folder.device && !other.with_system);
            if let Some(other) = other.filter(|_| folder.encrypted) {
                let message = format!(
                    "{} and {} are on the same encrypted partition, and tuxsculpt can only keep 1 folder of it.",
                    other.path, folder.path
                );
                return Err(refused(
                    message,
                    "Copy one of them to another disk first, and remove it from \"keep\".",
                ));
            }
            folders.push(folder);
        }
        Ok(folders)
    }

    /// Returns where `system` has the folder `path`.
    fn folder(
        &self,
        system: &Installation,
        devices: &[Device],
        path: &str,
    ) -> Result<KeptFolder, Stop> {
        let name = &system.found.name;
        let path = path.trim_end_matches('/');
        let entry = system.fstab.iter().find(|entry| entry.path == path);
        let Some(entry) = entry else {
            let message = format!(
                "{path} can't be kept, because {name} has it on the same filesystem as the system."
            );
            return Err(refused(
                message,
                "Copy it to another disk first, and remove it from \"keep\".",
            ));
        };
        let root = system.fstab.iter().find(|entry| entry.path == "/");
        let with_system = root.is_some_and(|root| root.source == entry.source);
        let found = if with_system {
            Some(system.device.clone())
        } else {
            self.device(system, devices, entry)?
        };
        let device = found.ok_or_else(|| {
            let message = format!("The partition that {name} has {path} on wasn't found.");
            refused(
                message,
                "Check that its disk is connected, and that the passphrase unlocks it.",
            )
        })?;
        if device.kind != "part" {
            let message = format!("{path} is on {}, which isn't a partition.", device.path);
            let fix =
                "tuxsculpt can't keep folders on LVM or RAID yet. Copy it to another disk first.";
            return Err(refused(message, fix));
        }
        let Some(filesystem) = Filesystem::from_driver(&entry.filesystem) else {
            let message = format!("{path} has the filesystem {}.", entry.filesystem);
            return Err(refused(
                message,
                "Copy it to another disk first, and remove it from \"keep\".",
            ));
        };
        let subvolume = entry
            .subvolume()
            .map(|name| name.trim_matches('/').to_owned());
        let subvolume = subvolume.filter(|name| !name.is_empty());
        let mut options = entry.options.split(',');
        if subvolume.is_none() && options.any(|option| option.starts_with("subvolid=")) {
            let message = format!(
                "{path} can't be kept, because {name} mounts its btrfs subvolume by its ID instead of its name."
            );
            return Err(refused(
                message,
                "Write its name into the old system's /etc/fstab, such as \"subvol=/@home\".",
            ));
        }
        if with_system && subvolume.as_ref().is_none_or(|name| name.contains('/')) {
            let message = format!(
                "{path} can't be kept, because its btrfs subvolume is inside another one of {name}."
            );
            return Err(refused(
                message,
                "Move it to the top of the filesystem, or copy it to another disk first.",
            ));
        }
        Ok(KeptFolder {
            path: path.to_owned(),
            encrypted: device.is_locked(),
            device: device.path,
            subvolume,
            filesystem,
            with_system,
        })
    }

    /// Finds the partition that `entry` mounts, also inside an encrypted one.
    fn device(
        &self,
        system: &Installation,
        devices: &[Device],
        entry: &Entry,
    ) -> Result<Option<Device>, Stop> {
        if let Some(device) = devices.iter().find(|device| device.is(&entry.source)) {
            return Ok(Some(device.clone()));
        }
        let locked = devices.iter().filter(|device| device.is_locked());
        if let Some(name) = entry.source.strip_prefix("/dev/mapper/") {
            let mut lines = system.crypttab.lines().map(str::split_whitespace);
            let source = lines.find_map(|mut fields| {
                (fields.next() == Some(name))
                    .then(|| fields.next())
                    .flatten()
            });
            let mut locked = locked;
            return Ok(source.and_then(|source| locked.find(|device| device.is(source)).cloned()));
        }
        let Some(passphrase) = self.passphrase else {
            return Ok(None);
        };
        let folder = self.folder.display().to_string();
        for device in locked.filter(|device| **device != system.device) {
            let mut mounts = Mounts::new(self.runner, &folder);
            let inside = mounts.unlock(device, None, passphrase, Access::ReadOnly);
            mounts.release().map_err(super::stop)?;
            match inside {
                Ok(inside) if inside.is(&entry.source) => return Ok(Some(device.clone())),
                Err(Failure::Cancelled) => return Err(super::stop(Failure::Cancelled)),
                // Another passphrase, or another filesystem.
                Ok(_) | Err(Failure::Problem(_)) => {}
            }
        }
        Ok(None)
    }

    fn no_system(&self, locked: &[String]) -> Stop {
        if locked.is_empty() {
            let message = format!(
                "There's no installed Linux on {} to keep a folder of.",
                self.disk
            );
            return refused(
                message,
                "Choose the disk with the installed system. To keep a partition without one, set \"scheme\" to \"manual\" and mark it as \"keep\".",
            );
        }
        let message = format!(
            "tuxsculpt can't look for the folders to keep, because these partitions are encrypted: {}.",
            locked.join(", ")
        );
        let fix = match (self.secret, self.passphrase) {
            (_, Some(_)) => "Use the passphrase that they have now. The new system gets the same one.".to_owned(),
            (Some(name), None) => format!("Set the environment variable \"tuxsculpt_{name}\" to their passphrase."),
            (None, None) => "Name their passphrase in \"encryption.passphrase\", such as { \"secret\": \"disk_passphrase\" }.".to_owned(),
        };
        let problem = Diagnostic::error(MISSING_SECRET, "encryption.passphrase", message).fix(fix);
        Stop::new(Reason::NeedsConfirmation, vec![problem])
    }
}

fn several_systems(systems: &[Installation]) -> Stop {
    let names = systems.iter().map(|system| {
        let found = &system.found;
        format!("{} ({})", found.device, found.name)
    });
    let names: Vec<_> = names.collect();
    let message = format!(
        "There's more than 1 system on the disk: {}.",
        names.join(", ")
    );
    refused(
        message,
        "Set \"scheme\" to \"manual\", and mark the partitions to keep, format and delete.",
    )
}

/// Returns why a folder can't be kept.
fn refused(message: String, fix: &str) -> Stop {
    let problem = Diagnostic::error("folder_not_kept", PATH, message).fix(fix);
    Stop::new(Reason::InvalidConfig, vec![problem])
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::{Value, json};

    use super::*;
    use crate::exec::testing::Recorder;

    fn device(number: u32, fstype: &str, uuid: &str) -> Value {
        json!({ "path": format!("/dev/sda{number}"), "type": "part", "fstype": fstype,
                "uuid": uuid, "partuuid": format!("part-{number}") })
    }

    fn disks(partitions: &[Value]) -> String {
        let disk = json!({ "path": "/dev/sda", "type": "disk", "children": partitions });
        json!({ "blockdevices": [disk] }).to_string()
    }

    /// Looks for `/home` of a Debian with this `fstab`.
    fn look(runner: &Recorder, fstab: &str, passphrase: Option<&str>) -> Result<KeptFolder, Stop> {
        look_for(runner, fstab, passphrase, &["/home"]).map(|mut folders| folders.remove(0))
    }

    fn look_for(
        runner: &Recorder,
        fstab: &str,
        passphrase: Option<&str>,
        keep: &[&str],
    ) -> Result<Vec<KeptFolder>, Stop> {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("etc")).unwrap();
        fs::write(
            root.path().join("etc/os-release"),
            "ID=debian\nPRETTY_NAME=Debian\n",
        )
        .unwrap();
        fs::write(root.path().join("etc/fstab"), fstab).unwrap();
        fs::write(
            root.path().join("etc/crypttab"),
            "data UUID=luks-3 none luks\n",
        )
        .unwrap();
        let search = Search {
            runner,
            folder: root.path(),
            disk: "/dev/sda",
            passphrase,
            secret: Some("disk"),
        };
        let disk = serde_json::from_value(json!({ "keep": keep })).unwrap();
        search.folders(&disk)
    }

    fn code(result: Result<KeptFolder, Stop>) -> &'static str {
        result.unwrap_err().problems[0].code
    }

    #[test]
    fn a_partition_of_its_own_is_found() {
        let parts = [device(2, "ext4", "root-1"), device(3, "xfs", "home-1")];
        let runner = Recorder::default()
            .answer("lsblk", &disks(&parts))
            .fail("ro,norecovery -- /dev/sda3");
        let found = look(&runner, "UUID=root-1 / ext4\nUUID=home-1 /home xfs\n", None).unwrap();
        assert_eq!(
            (found.path.as_str(), found.device.as_str()),
            ("/home", "/dev/sda3")
        );
        assert_eq!(found.filesystem, Filesystem::Xfs);
        assert!(!found.encrypted && !found.with_system);
    }

    #[test]
    fn a_subvolume_next_to_the_system_is_found() {
        let runner = Recorder::default().answer("lsblk", &disks(&[device(2, "btrfs", "root-1")]));
        let with = |subvolume: &str| {
            let fstab = format!(
                "UUID=root-1 / btrfs subvol=/@\nUUID=root-1 /home btrfs rw,subvol={subvolume}\n"
            );
            look(&runner, &fstab, None)
        };
        let found = with("/@home").unwrap();
        assert_eq!(found.subvolume.as_deref(), Some("@home"));
        assert!(found.with_system);
        assert_eq!(code(with("/@/home")), "folder_not_kept");
    }

    #[test]
    fn a_subvolume_without_a_name_cannot_be_kept() {
        let parts = [device(2, "ext4", "root-1"), device(3, "btrfs", "home-1")];
        let runner = Recorder::default()
            .answer("lsblk", &disks(&parts))
            .fail("ro,rescue=nologreplay -- /dev/sda3");
        let with = |options: &str| {
            let fstab = format!("UUID=root-1 / ext4\nUUID=home-1 /home btrfs {options}\n");
            look(&runner, &fstab, None)
        };
        assert_eq!(code(with("rw,subvolid=257")), "folder_not_kept");
        let found = with("rw,subvolid=257,subvol=/@home").unwrap();
        assert_eq!(found.subvolume.as_deref(), Some("@home"));
    }

    #[test]
    fn a_folder_without_its_own_filesystem_cannot_be_kept() {
        let runner = Recorder::default().answer("lsblk", &disks(&[device(2, "ext4", "root-1")]));
        assert_eq!(
            code(look(&runner, "UUID=root-1 / ext4\n", None)),
            "folder_not_kept"
        );
    }

    #[test]
    fn an_encrypted_partition_is_found_by_what_is_inside() {
        let parts = [
            device(2, "ext4", "root-1"),
            device(3, "crypto_LUKS", "luks-3"),
        ];
        let runner = Recorder::default()
            .answer("lsblk", &disks(&parts))
            .answer("blkid", "TYPE=ext4\nUUID=home-1\n")
            // There's no system on it.
            .fail("ro,noload -- /dev/mapper/");
        for source in ["UUID=home-1", "/dev/mapper/data"] {
            let fstab = format!("UUID=root-1 / ext4\n{source} /home ext4\n");
            let found = look(&runner, &fstab, Some("correct horse")).unwrap();
            assert_eq!(found.device, "/dev/sda3", "{source}");
            assert!(found.encrypted);
        }
        runner.find("cryptsetup open --readonly");
        let lines = runner.lines();
        let count = |text: &str| lines.iter().filter(|line| line.starts_with(text)).count();
        assert_eq!(count("cryptsetup open"), count("cryptsetup close"));
    }

    #[test]
    fn an_encrypted_partition_is_only_unlocked_for_1_folder() {
        let parts = [
            device(2, "ext4", "root-1"),
            device(3, "crypto_LUKS", "luks-3"),
        ];
        let runner = Recorder::default().answer("lsblk", &disks(&parts));
        let fstab = "UUID=root-1 / ext4\n/dev/mapper/data /home btrfs subvol=home\n/dev/mapper/data /srv btrfs subvol=srv\n";
        let find = |keep: &[&str]| look_for(&runner, fstab, None, keep);
        let stop = find(&["/home", "/srv"]).unwrap_err();
        assert_eq!(stop.problems[0].code, "folder_not_kept");
        // The same folder twice is still 1 folder.
        assert_eq!(find(&["/home", "/home/"]).unwrap().len(), 1);
    }

    #[test]
    fn a_locked_system_needs_its_passphrase() {
        let parts = [device(2, "crypto_LUKS", "luks-2")];
        let runner = Recorder::default().answer("lsblk", &disks(&parts));
        let stop = look(&runner, "", None).unwrap_err();
        assert_eq!(stop.reason, Reason::NeedsConfirmation);
        assert_eq!(stop.problems[0].code, MISSING_SECRET);
        assert!(
            stop.problems[0]
                .fix
                .as_ref()
                .unwrap()
                .contains("tuxsculpt_disk")
        );
    }

    #[test]
    fn a_disk_without_a_system_has_nothing_to_keep() {
        let runner = Recorder::default().answer("lsblk", &disks(&[]));
        assert_eq!(code(look(&runner, "", None)), "folder_not_kept");
    }
}
