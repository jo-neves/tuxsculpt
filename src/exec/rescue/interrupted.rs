//! Finds the records of an interrupted install on a disk whose other partitions stayed.

use std::path::{Path, PathBuf};

use super::{ROOT_SUBVOLUMES, mount::Mounts};
use crate::{
    config::{
        Config,
        storage::{Disk, Subvolume},
    },
    detect::{self, Hardware},
    diagnostic::Diagnostic,
    exec::{
        Failure, INSTALLED_FOLDER, MISSING_SECRET,
        command::Runner,
        devices::{self, Access, Device},
        session::journal::Journal,
    },
    readiness::Secrets,
};

/// Reads the journal of an interrupted install of `config`, and hands its folder to `read_log`.
/// Which partitions are new is only known from the journal, so this looks at all of them.
pub(in crate::exec) fn find(
    runner: &dyn Runner,
    folder: &Path,
    config: &Config,
    hardware: Option<&Hardware>,
    secrets: &Secrets,
    read_log: &dyn Fn(&Path),
) -> Result<Option<Journal>, Failure> {
    let disk = config.disk.as_ref();
    let system_disk = disk.and_then(|disk| system_disk(disk, hardware?));
    let Some(system_disk) = system_disk else {
        return Ok(None);
    };
    let passphrase = secrets.disk_passphrase(config);
    let subvolumes = disk.and_then(|disk| disk.subvolumes.as_deref());
    let folders = folders(folder, subvolumes.unwrap_or_default());
    let mut locked = false;
    for device in devices::list(runner)? {
        if device.disk != system_disk.path || !(device.is_locked() || device.may_have_system()) {
            continue;
        }
        let mount = folder.display().to_string();
        let mut mounts = Mounts::new(runner, &mount);
        let found = look(&mut mounts, &device, passphrase, &folders, read_log);
        mounts.release()?;
        match found {
            Ok(None) => {}
            Ok(journal) => return Ok(journal),
            Err(Failure::Cancelled) => return Err(Failure::Cancelled),
            // It can be a kept partition with another filesystem or passphrase.
            Err(Failure::Problem(problem)) => {
                locked |= device.is_locked();
                tracing::warn!(
                    device = device.path,
                    reason = problem.message,
                    "Couldn't look"
                );
            }
        }
    }
    match (locked, passphrase) {
        (false, _) => Ok(None),
        (true, None) => {
            let message = "The disk is encrypted, and its passphrase is missing.".to_owned();
            let problem = Diagnostic::error(MISSING_SECRET, "encryption.passphrase", message);
            let fix = "Provide the passphrase the same way as when you started the install.";
            Err(Failure::Problem(Box::new(problem.fix(fix))))
        }
        (true, Some(_)) => Err(Failure::problem(
            "disk_not_unlocked",
            "Couldn't unlock the disk.".to_owned(),
        )),
    }
}

/// Returns the disk that the config puts the root folder on. A manual layout can choose another one
/// than the target.
fn system_disk<'h>(disk: &Disk, hardware: &'h Hardware) -> Option<&'h detect::Disk> {
    let mut partitions = disk.partitions.iter().flatten();
    let root = partitions.find(|partition| {
        let mount = partition.mount.as_ref();
        mount.is_some_and(|mount| mount.as_str() == "/")
    });
    if let Some(device) = root.and_then(|root| root.device.as_ref()) {
        return hardware.disk_with(device.as_str());
    }
    if let Some(chosen) = root.and_then(|root| root.disk.as_ref()) {
        return hardware.disk(chosen.as_str());
    }
    hardware.disk(disk.target.as_ref()?.as_str())
}

/// Returns where the journal can be, for each subvolume that can have the root folder.
fn folders(mounted: &Path, subvolumes: &[Subvolume]) -> Vec<PathBuf> {
    let chosen = subvolumes
        .iter()
        .find(|subvolume| subvolume.mount.as_str() == "/");
    let chosen = chosen.map(|subvolume| subvolume.name.trim_matches('/'));
    let names = chosen
        .into_iter()
        .chain(ROOT_SUBVOLUMES.into_iter().flatten());
    let roots = names.map(|name| mounted.join(name));
    std::iter::once(mounted.to_owned())
        .chain(roots)
        .map(|root| root.join(INSTALLED_FOLDER.trim_start_matches('/')))
        .collect()
}

fn look(
    mounts: &mut Mounts,
    device: &Device,
    passphrase: Option<&str>,
    folders: &[PathBuf],
    read_log: &dyn Fn(&Path),
) -> Result<Option<Journal>, Failure> {
    let mut inside = device.clone();
    if device.is_locked() {
        let Some(passphrase) = passphrase else {
            return Err(Failure::problem("locked", "It's encrypted.".to_owned()));
        };
        inside = mounts.unlock(device, None, passphrase, Access::ReadWrite)?;
        if !inside.may_have_system() {
            return Ok(None);
        }
    }
    // Reading what was written last before a power loss needs the filesystem's own repair.
    mounts.root(&inside, None, Access::ReadWrite)?;
    for folder in folders {
        let journal = Journal::read(folder).ok().flatten();
        // One that the kept system left behind is about other partitions.
        let is_here = |journal: &Journal| {
            let id = device.partuuid.as_deref();
            id.is_some_and(|id| journal.has_partition(id))
        };
        if let Some(journal) = journal.filter(is_here) {
            read_log(folder);
            return Ok(Some(journal));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::json;

    use super::*;
    use crate::{
        config::system::Firmware,
        exec::{
            session::journal::Layout,
            testing::{Recorder, TODAY, resolved, windows_computer},
        },
    };

    fn recorder(fstype: &str) -> Recorder {
        let partition = |number: u32, fstype: &str| {
            json!({ "path": format!("/dev/sda{number}"), "type": "part", "fstype": fstype,
                    "uuid": format!("fs-{number}"), "partuuid": format!("part-{number}") })
        };
        let children = [partition(1, "vfat"), partition(5, fstype)];
        let disk = json!({ "path": "/dev/sda", "type": "disk", "children": children });
        Recorder::default()
            .answer("lsblk", &json!({ "blockdevices": [disk] }).to_string())
            .answer("blkid", "TYPE=ext4\nUUID=root\n")
    }

    /// Looks for an install whose root is the partition `id`.
    fn look(runner: &Recorder, id: &str) -> Result<Option<Journal>, Failure> {
        let mounted = tempfile::tempdir().unwrap();
        let resolved = resolved(&json!({}));
        let hardware = windows_computer(Firmware::Uefi);
        let mut config = resolved.config.clone();
        let disk = config.disk.as_mut().unwrap();
        disk.target = serde_json::from_value(json!(hardware.disks[0].path)).unwrap();
        let mut journal = Journal::new("plan-1", TODAY, &config, None);
        let mut layout = Layout::default();
        layout.add("root", 0, id);
        journal.set_layout(&layout);
        let folder = mounted.path().join("@").join(&INSTALLED_FOLDER[1..]);
        fs::create_dir_all(&folder).unwrap();
        journal.add_folder(&folder).unwrap();
        find(
            runner,
            mounted.path(),
            &config,
            Some(&hardware),
            &Secrets::default(),
            &|found| assert_eq!(found, folder),
        )
    }

    #[test]
    fn the_journal_is_found_next_to_other_partitions() {
        let runner = recorder("btrfs");
        let journal = look(&runner, "part-5").unwrap().unwrap();
        assert_eq!(journal.plan_id, "plan-1");
        assert!(runner.lines().last().unwrap().starts_with("umount"));
    }

    #[test]
    fn the_system_can_be_on_another_disk_than_the_target() {
        let mut hardware = windows_computer(Firmware::Uefi);
        let mut second = hardware.disks[0].clone();
        second.path = "/dev/sdb".to_owned();
        second.ids = vec!["/dev/disk/by-id/second".to_owned()];
        second.volumes = Vec::new();
        second.partitions.truncate(1);
        second.partitions[0].path = "/dev/sdb1".to_owned();
        second.partitions[0].ids = Vec::new();
        hardware.disks.push(second);
        let target = hardware.disks[0].path.clone();
        for (root, expected) in [
            (json!({ "action": "create", "mount": "/" }), target.as_str()),
            (
                json!({ "action": "create", "mount": "/", "disk": "/dev/disk/by-id/second" }),
                "/dev/sdb",
            ),
            (
                json!({ "action": "format", "mount": "/", "device": "/dev/sdb1" }),
                "/dev/sdb",
            ),
        ] {
            let disk = json!({ "target": target, "partitions": [root] });
            let disk: Disk = serde_json::from_value(disk).unwrap();
            assert_eq!(system_disk(&disk, &hardware).unwrap().path, expected);
        }
    }

    #[test]
    fn a_journal_about_other_partitions_is_ignored() {
        assert!(look(&recorder("btrfs"), "part-9").unwrap().is_none());
    }

    #[test]
    fn an_encrypted_disk_needs_its_passphrase() {
        let Err(Failure::Problem(problem)) = look(&recorder("crypto_LUKS"), "part-5") else {
            panic!("it worked");
        };
        assert_eq!(problem.code, MISSING_SECRET);
    }
}
