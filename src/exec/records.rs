//! Finds the logs and journals of earlier installs, for problem reports.

use std::{
    fs::{self, DirEntry},
    io,
    path::{Path, PathBuf},
};

use serde::Deserialize;

use super::{
    FOLDER, Failure, INSTALLED_FOLDER,
    cancel::Cancel,
    command::{Cmd, Runner, System},
    journal::Journal,
    needs_root, preflight,
};
use crate::record::{crash, log, report::Records};

/// Where an installed system is mounted to read its logs.
const MOUNT: &str = "/run/tuxsculpt/report";
const VOLUME: &str = "tuxsculpt-report";
/// The folder with a folder for each change.
pub(super) const CHANGES: &str = "var/lib/tuxsculpt/changes";

fn read_records(folder: &Path) -> Records {
    let log = read_file(&folder.join(log::FILE_NAME))
        .map_err(|error| format!("It couldn't be read: {error}."));
    let journal = Journal::read(folder)
        .and_then(|journal| journal.ok_or_else(|| io::Error::other("there isn't one")));
    let (config, hardware) = journal.as_ref().map_or((None, None), |journal| {
        (Some(journal.config.clone()), journal.hardware.clone())
    });
    Records {
        log,
        journal: journal
            .and_then(|journal| Ok(serde_json::to_value(journal)?))
            .map_err(|error| format!("It couldn't be read: {error}.")),
        crash: last_crash(folder),
        config,
        hardware,
    }
}

/// Reads a file, but doesn't follow a link, which could lead to a file of this computer.
pub(super) fn read_file(path: &Path) -> io::Result<String> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(io::Error::other("it isn't a file"));
    }
    fs::read(path).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

/// Removes the log and the crash files of an earlier install, so that a report about the next one
/// doesn't have them.
pub(super) fn remove_old(folder: &Path) {
    let crashes = crash_files(folder).map(|file| file.path());
    for path in crashes.chain([folder.join(log::FILE_NAME)]) {
        match fs::remove_file(&path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                tracing::warn!(path = %path.display(), %error, "Couldn't remove an old file");
            }
            _ => {}
        }
    }
}

fn crash_files(folder: &Path) -> impl Iterator<Item = DirEntry> {
    let files = fs::read_dir(folder).into_iter().flatten().flatten();
    files.filter(|file| {
        let name = file.file_name();
        name.to_string_lossy().starts_with(crash::FILE_PREFIX)
    })
}

fn last_crash(folder: &Path) -> Option<String> {
    let newest = crash_files(folder)
        .max_by_key(|file| file.metadata().and_then(|data| data.modified()).ok())?;
    read_file(&newest.path()).ok()
}

/// Returns what the last install on this computer left, or else the one that installed it.
pub(crate) fn from_this_computer() -> Records {
    let has_records = [FOLDER, INSTALLED_FOLDER]
        .iter()
        .any(|folder| Path::new(folder).exists());
    if !preflight::is_root() && has_records {
        return Records::missing("Run this command with sudo to include it.");
    }
    records_of(Path::new("/"))
}

/// Returns what the last install or change left in `root`. `from_this_computer` explains more.
fn records_of(root: &Path) -> Records {
    let folders =
        [FOLDER, INSTALLED_FOLDER].map(|folder| root.join(folder.trim_start_matches('/')));
    let changes = fs::read_dir(root.join(CHANGES))
        .into_iter()
        .flatten()
        .flatten();
    let changes = changes.map(|change| change.path());
    let written = |folder: &PathBuf| fs::metadata(folder.join(log::FILE_NAME))?.modified();
    // The log on the installed system is a copy, which got its last lines at the same time.
    let logged = folders.into_iter().rev().chain(changes);
    let logged = logged.filter_map(|folder| Some((written(&folder).ok()?, folder)));
    let used = logged.max_by_key(|(time, _)| *time);
    used.map_or_else(
        || Records::missing("Nothing was installed from this computer since it started."),
        |(_, folder)| read_records(&folder),
    )
}

/// Returns what's on a disk with an installed system. Changes nothing on it.
pub(crate) fn from_disk(disk: &str, passphrase: Option<&str>) -> Result<Records, Failure> {
    if !preflight::is_root() {
        return Err(Failure::Problem(Box::new(needs_root(
            "Reading the logs of another system needs root access.",
        ))));
    }
    let system = System {
        cancel: Cancel::default(),
    };
    search(&system, disk, passphrase, Path::new(MOUNT))
}

fn search(
    runner: &dyn Runner,
    disk: &str,
    passphrase: Option<&str>,
    mount: &Path,
) -> Result<Records, Failure> {
    let list = ["--json", "--paths", "--output", "PATH,FSTYPE", "--", disk];
    let output = runner.run(&Cmd::new("lsblk", list))?;
    let listed: Listed = serde_json::from_str(&output).map_err(|error| {
        Failure::problem("disk_not_read", format!("Couldn't read {disk}: {error}."))
    })?;
    let mut is_locked = false;
    let mut first_problem = None;
    for device in listed.flatten() {
        let is_encrypted = device.fstype.as_deref() == Some("crypto_LUKS");
        if is_encrypted && passphrase.is_none() {
            is_locked = true;
            continue;
        }
        match search_device(runner, &device, passphrase, mount) {
            Ok(Some(records)) => return Ok(records),
            Ok(None) => {}
            Err(Failure::Cancelled) => return Err(Failure::Cancelled),
            // Another system on the disk can have its own passphrase or be damaged.
            Err(failure) => {
                first_problem.get_or_insert(failure);
            }
        }
    }
    if let Some(failure) = first_problem {
        return Err(failure);
    }
    if is_locked {
        return Err(Failure::problem(
            "missing_secret",
            format!("{disk} is encrypted, so its passphrase is needed."),
        ));
    }
    Err(Failure::problem(
        "no_records",
        format!("There are no tuxsculpt logs on {disk}."),
    ))
}

/// Looks for logs on one partition or volume, and locks it again if it had to be unlocked.
fn search_device(
    runner: &dyn Runner,
    device: &Device,
    passphrase: Option<&str>,
    mount: &Path,
) -> Result<Option<Records>, Failure> {
    let path = &device.path;
    match (device.fstype.as_deref(), passphrase) {
        (Some("crypto_LUKS"), Some(passphrase)) => {
            let open = ["open", "--readonly", "--key-file", "-", "--", path, VOLUME];
            runner.run(&Cmd::new("cryptsetup", open).input(passphrase))?;
            let volume = format!("/dev/mapper/{VOLUME}");
            let filesystem = ["--match-tag", "TYPE", "--output", "value", "--", &volume];
            let found = runner
                .run(&Cmd::new("blkid", filesystem))
                .and_then(|filesystem| look_in(runner, &volume, filesystem.trim(), mount));
            let close = Cmd::new("cryptsetup", ["close", "--", VOLUME]);
            runner.run(&close.must_finish())?;
            found
        }
        (Some(filesystem @ ("ext4" | "xfs" | "btrfs" | "f2fs")), _) => {
            look_in(runner, path, filesystem, mount)
        }
        _ => Ok(None),
    }
}

/// Mounts a filesystem without changing it, and reads the logs if it has any.
fn look_in(
    runner: &dyn Runner,
    device: &str,
    filesystem: &str,
    mount: &Path,
) -> Result<Option<Records>, Failure> {
    // Without these, even a read-only mount repairs the filesystem after a crash, or fails when the
    // device is read-only too.
    let options = match filesystem {
        "ext4" => "ro,noload",
        "xfs" | "f2fs" => "ro,norecovery",
        "btrfs" => "ro,rescue=nologreplay",
        _ => "ro",
    };
    let target = mount.display().to_string();
    runner.run(&Cmd::new("mkdir", ["--parents", "--", &target]))?;
    runner.run(&Cmd::new(
        "mount",
        ["--options", options, "--", device, &target],
    ))?;
    let records = logs_folder(mount).map(|folder| read_records(&folder));
    runner.run(&Cmd::new("umount", ["--", &target]).must_finish())?;
    Ok(records)
}

/// Finds the folder with logs. btrfs subvolumes are folders here, and 1 may hold only the logs.
fn logs_folder(mount: &Path) -> Option<PathBuf> {
    let subvolumes = fs::read_dir(mount)
        .ok()?
        .flatten()
        .map(|entry| entry.path());
    let places = ["var/log/tuxsculpt", "log/tuxsculpt", "tuxsculpt"];
    let mut folders = std::iter::once(mount.to_owned())
        .chain(subvolumes)
        .flat_map(|base| places.map(|place| base.join(place)));
    folders.find(|folder| {
        // A link could lead to a folder of this computer.
        folder.join(log::FILE_NAME).is_file()
            && folder
                .canonicalize()
                .is_ok_and(|real| real.starts_with(mount))
    })
}

/// The output of `lsblk --json`.
#[derive(Deserialize)]
struct Listed {
    blockdevices: Vec<Nested>,
}

#[derive(Deserialize)]
struct Nested {
    #[serde(flatten)]
    device: Device,
    #[serde(default)]
    children: Vec<Nested>,
}

#[derive(Deserialize)]
struct Device {
    path: String,
    fstype: Option<String>,
}

impl Listed {
    fn flatten(self) -> Vec<Device> {
        let mut devices = Vec::new();
        let mut left = self.blockdevices;
        while let Some(nested) = left.pop() {
            devices.push(nested.device);
            left.extend(nested.children);
        }
        devices
    }
}

#[cfg(test)]
mod tests {
    use super::{super::testing::Recorder, *};

    const ENCRYPTED: &str = r#"{ "blockdevices": [{ "path": "/dev/sda", "fstype": null, "children": [
        { "path": "/dev/sda1", "fstype": "vfat" }, { "path": "/dev/sda2", "fstype": "crypto_LUKS" }] }] }"#;

    fn with_logs(place: &str) -> tempfile::TempDir {
        let mount = tempfile::tempdir().unwrap();
        fs::create_dir_all(mount.path().join(place)).unwrap();
        fs::write(mount.path().join(place).join(log::FILE_NAME), "the log").unwrap();
        mount
    }

    #[test]
    fn logs_are_found_in_subvolumes_too() {
        for place in ["var/log/tuxsculpt", "@/var/log/tuxsculpt", "@log/tuxsculpt"] {
            let mount = with_logs(place);
            assert_eq!(logs_folder(mount.path()), Some(mount.path().join(place)));
        }
        assert_eq!(logs_folder(tempfile::tempdir().unwrap().path()), None);
    }

    #[test]
    fn an_encrypted_disk_is_unlocked_read_only_and_locked_again() {
        let runner = Recorder::default()
            .answer("lsblk", ENCRYPTED)
            .answer("blkid", "ext4\n");
        let mount = with_logs("var/log/tuxsculpt");
        let records = search(&runner, "/dev/sda", Some("correct horse"), mount.path())
            .ok()
            .unwrap();
        assert_eq!(records.log.unwrap(), "the log");
        assert!(
            runner
                .find("mount --options")
                .to_string()
                .contains("ro,noload")
        );
        assert!(runner.find("open").to_string().contains("--readonly"));
        assert!(runner.lines().last().unwrap().contains("close"));
        assert!(!runner.lines().join(" ").contains("correct horse"));
    }

    #[test]
    fn no_filesystem_is_repaired_while_looking_for_logs() {
        for (filesystem, options) in [
            ("ext4", "ro,noload"),
            ("xfs", "ro,norecovery"),
            ("f2fs", "ro,norecovery"),
            ("btrfs", "ro,rescue=nologreplay"),
        ] {
            let runner = Recorder::default();
            let mount = tempfile::tempdir().unwrap();
            look_in(&runner, "/dev/sda1", filesystem, mount.path()).unwrap();
            runner.find(&format!("mount --options {options} -- /dev/sda1"));
        }
    }

    #[test]
    fn an_encrypted_disk_needs_its_passphrase() {
        let runner = Recorder::default().answer("lsblk", ENCRYPTED);
        let mount = with_logs("var/log/tuxsculpt");
        let Err(Failure::Problem(problem)) = search(&runner, "/dev/sda", None, mount.path()) else {
            panic!("it worked");
        };
        assert_eq!(problem.code, "missing_secret");
    }

    #[test]
    fn a_partition_that_cannot_be_read_does_not_hide_the_others() {
        let disk = r#"{ "blockdevices": [{ "path": "/dev/sda", "fstype": null, "children": [
            { "path": "/dev/sda1", "fstype": "ext4" }, { "path": "/dev/sda2", "fstype": "crypto_LUKS" }] }] }"#;
        // The last partition is looked at first.
        let runner = Recorder::default()
            .answer("lsblk", disk)
            .fail("cryptsetup open");
        let mount = with_logs("var/log/tuxsculpt");
        let found = search(&runner, "/dev/sda", Some("wrong"), mount.path());
        assert_eq!(found.ok().unwrap().log.unwrap(), "the log");
        // Without logs elsewhere, the reason is still reported.
        let empty = tempfile::tempdir().unwrap();
        let Err(Failure::Problem(problem)) =
            search(&runner, "/dev/sda", Some("wrong"), empty.path())
        else {
            panic!("it worked");
        };
        assert_eq!(problem.code, "command_failed");
    }

    #[test]
    fn a_new_install_does_not_keep_old_crashes() {
        let folder = tempfile::tempdir().unwrap();
        let crash = format!("{}1.txt", crash::FILE_PREFIX);
        for name in [&crash, log::FILE_NAME, "journal.json"] {
            fs::write(folder.path().join(name), "old").unwrap();
        }
        assert_eq!(last_crash(folder.path()).as_deref(), Some("old"));
        remove_old(folder.path());
        assert_eq!(last_crash(folder.path()), None);
        assert!(!folder.path().join(log::FILE_NAME).exists());
        assert!(folder.path().join("journal.json").exists());
    }

    #[test]
    fn links_are_not_followed() {
        let mount = tempfile::tempdir().unwrap();
        let elsewhere = with_logs("tuxsculpt");
        std::os::unix::fs::symlink(elsewhere.path(), mount.path().join("var")).unwrap();
        assert_eq!(logs_folder(mount.path()), None);
        let link = mount.path().join(log::FILE_NAME);
        std::os::unix::fs::symlink(elsewhere.path().join("tuxsculpt/tuxsculpt.log"), &link)
            .unwrap();
        assert!(read_file(&link).is_err());
    }

    #[test]
    fn the_newest_change_comes_before_the_install() {
        let root = tempfile::tempdir().unwrap();
        let write = |folder: &str, text: &str, minute: u64| {
            let folder = root.path().join(folder);
            fs::create_dir_all(&folder).unwrap();
            let path = folder.join(log::FILE_NAME);
            fs::write(&path, text).unwrap();
            let time = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_mins(minute);
            fs::File::open(path).unwrap().set_modified(time).unwrap();
        };
        write(INSTALLED_FOLDER.trim_start_matches('/'), "install", 1);
        write(&format!("{CHANGES}/9"), "change 9", 2);
        write(&format!("{CHANGES}/10"), "change 10", 3);
        assert_eq!(records_of(root.path()).log.unwrap(), "change 10");
    }
}
