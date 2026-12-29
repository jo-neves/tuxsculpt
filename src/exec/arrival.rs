//! Continues in Linux what was started in Windows or macOS.

use std::{
    fs::{self, Permissions},
    io,
    os::unix::fs::PermissionsExt as _,
    path::Path,
};

use serde::Deserialize;

use super::{
    Failure, Stop,
    cancel::Cancel,
    command::{Cmd, Runner, System},
};
use crate::{
    config::Config,
    detect::{Hardware, PORTABLE_NAMES, linux},
    diagnostic::Diagnostic,
    host::{
        PARTITION_NAMES, START_FOLDER,
        handover::{self, Handover},
        media,
    },
};

/// Where the live ISO is mounted when it started from a USB stick.
const MEDIUM: &str = "/run/live/medium";
/// Keeps the handover until this computer turns off, because the temporary partition is removed.
const COPY: &str = "/run/tuxsculpt/handover.json";
/// Where the temporary partition is mounted.
const MOUNT: &str = "/run/tuxsculpt/start";

fn this_computer() -> System {
    System {
        cancel: Cancel::default(),
    }
}

/// Finds what Windows or macOS handed over. `None` when nothing was.
pub(crate) fn find() -> Result<Option<Handover>, Diagnostic> {
    let options = fs::read_to_string("/proc/cmdline").unwrap_or_default();
    let Some(guid) = temporary_partition(&options) else {
        return match fs::read(Path::new(MEDIUM).join(handover::FILE)) {
            Ok(bytes) => handover::from_reserved(&bytes),
            // Another ISO, or one that started over the network.
            Err(_) => Ok(None),
        };
    };
    if !Path::new(COPY).exists() {
        copy(&this_computer(), guid).map_err(Failure::into_diagnostic)?;
    }
    let bytes = fs::read(COPY).map_err(|error| unreadable(&error))?;
    handover::from_json(&bytes).map(Some)
}

/// Returns the GUID in the boot options of a computer that started from a temporary partition.
fn temporary_partition(options: &str) -> Option<&str> {
    let mut options = options.split_whitespace();
    let guid = options.find_map(|option| {
        let value = option.strip_prefix(media::BOOT_OPTION)?;
        value.strip_prefix('=')
    })?;
    let is_guid = guid.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
    (is_guid && !guid.is_empty()).then_some(guid)
}

fn unreadable(error: &io::Error) -> Diagnostic {
    let message = format!("Couldn't read the config that was prepared: {error}.");
    Diagnostic::general("invalid_handover", message)
}

/// Copies the handover from the temporary partition to memory, where only root can read it.
fn copy(runner: &dyn Runner, guid: &str) -> Result<(), Failure> {
    let failed = |error: io::Error| Failure::Problem(Box::new(unreadable(&error)));
    fs::create_dir_all(MOUNT).map_err(failed)?;
    let partition = format!("{PARTITION_NAMES}{guid}");
    runner.run(&Cmd::new("mount", ["-o", "ro", "--", &partition, MOUNT]))?;
    let copied = fs::read(Path::new(MOUNT).join(media::HANDOVER)).and_then(|bytes| {
        fs::write(COPY, "")?;
        fs::set_permissions(COPY, Permissions::from_mode(0o600))?;
        fs::write(COPY, bytes)
    });
    runner.run(&Cmd::new("umount", [MOUNT]))?;
    copied.map_err(failed)
}

/// Removes the temporary partition that this computer started from, and its boot entry. The toolbox
/// runs from memory by now.
pub(crate) fn remove_temporary_partition() -> Result<(), Stop> {
    let options = fs::read_to_string("/proc/cmdline").unwrap_or_default();
    let Some(guid) = temporary_partition(&options) else {
        return Ok(());
    };
    remove(&this_computer(), guid).map_err(|failure| Stop::not_ready(failure.into_diagnostic()))
}

fn remove(runner: &dyn Runner, guid: &str) -> Result<(), Failure> {
    // Macs have no entry for it.
    if let Ok(entries) = runner.run(&Cmd::new("efibootmgr", ["--verbose"])) {
        for (number, esp) in start_entries(&entries) {
            let args = ["--quiet", "--delete-bootnum", "--bootnum", number];
            runner.run(&Cmd::new("efibootmgr", args))?;
            remove_start_files(runner, &esp)?;
        }
    }
    let rows = block_devices(runner)?;
    let partition = rows
        .iter()
        .find(|row| row.partuuid.as_deref() == Some(guid));
    let Some((disk, number)) =
        partition.and_then(|row| Some((row.pkname.as_ref()?, row.partn?.to_string())))
    else {
        // Removed by an earlier try.
        return Ok(());
    };
    if let Err(failure) = overwrite_handover(runner, guid) {
        // The install can go on without it.
        tracing::warn!(?failure, "Couldn't overwrite the handover");
    }
    runner.run(&Cmd::new("sfdisk", ["--delete", "--", disk, &number]))?;
    runner.run(&Cmd::new("udevadm", ["settle"])).map(drop)
}

/// Overwrites the handover, which can have secrets. Deleting its partition would leave them on the disk.
fn overwrite_handover(runner: &dyn Runner, guid: &str) -> Result<(), Failure> {
    let partition = format!("{PARTITION_NAMES}{guid}");
    runner.run(&Cmd::new("mkdir", ["--parents", "--", MOUNT]))?;
    runner.run(&Cmd::new("mount", ["--", &partition, MOUNT]))?;
    let file = format!("{MOUNT}/{}", media::HANDOVER);
    let overwritten = runner.run(&Cmd::new("shred", ["--iterations=1", "--", &file]));
    runner.run(&Cmd::new("umount", [MOUNT]))?;
    overwritten.map(drop)
}

/// Returns the numbers of the boot entries that start the toolbox, and the GUIDs of their EFI partitions.
fn start_entries(entries: &str) -> Vec<(&str, String)> {
    let folder = START_FOLDER.replace('/', "\\").to_lowercase();
    let lines = entries.lines().filter_map(|line| {
        let text = line.to_lowercase();
        // Older versions of efibootmgr write the file's path with "/".
        if !text.replace('/', "\\").contains(&folder) {
            return None;
        }
        let number = line.strip_prefix("Boot")?.get(..4)?;
        let esp = text.split_once("gpt,")?.1.split(',').next()?.to_owned();
        let is_guid = !esp.is_empty() && esp.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
        is_guid.then_some((number, esp))
    });
    lines.collect()
}

/// Removes the files that started the toolbox from the EFI partition of Windows.
fn remove_start_files(runner: &dyn Runner, esp: &str) -> Result<(), Failure> {
    let partition = format!("{PARTITION_NAMES}{esp}");
    runner.run(&Cmd::new("mkdir", ["--parents", "--", MOUNT]))?;
    runner.run(&Cmd::new("mount", ["--", &partition, MOUNT]))?;
    let folder = format!("{MOUNT}/{START_FOLDER}");
    let removed = runner.run(&Cmd::new("rm", ["--recursive", "--force", "--", &folder]));
    runner.run(&Cmd::new("umount", [MOUNT]))?;
    removed.map(drop)
}

#[derive(Deserialize)]
struct Rows {
    blockdevices: Vec<Row>,
}

/// A disk or partition, as `lsblk` lists it.
#[derive(Deserialize)]
struct Row {
    path: String,
    #[serde(rename = "type")]
    kind: String,
    /// The ID of the partition table.
    ptuuid: Option<String>,
    partuuid: Option<String>,
    partn: Option<u32>,
    /// The disk that a partition is on.
    pkname: Option<String>,
}

fn block_devices(runner: &dyn Runner) -> Result<Vec<Row>, Failure> {
    let columns = "PATH,TYPE,PTUUID,PARTUUID,PARTN,PKNAME";
    let args = ["--json", "--list", "--paths", "--output", columns];
    let printed = runner.run(&Cmd::new("lsblk", args))?;
    serde_json::from_str(&printed)
        .map(|rows: Rows| rows.blockdevices)
        .map_err(|error| {
            let message = format!("Couldn't read the output of lsblk: {error}.");
            Failure::problem("detection_failed", message)
        })
}

/// Gives the disks in `config` the names they have here. A disk that isn't here keeps its name.
pub(crate) fn with_names_from_here(
    config: &Config,
    hardware: Option<&Hardware>,
) -> Result<Config, Diagnostic> {
    let rows = block_devices(&this_computer()).map_err(Failure::into_diagnostic)?;
    translate(config, &rows, hardware)
}

fn translate(
    config: &Config,
    rows: &[Row],
    hardware: Option<&Hardware>,
) -> Result<Config, Diagnostic> {
    // A config only holds text, numbers, lists and maps with text keys, which always convert.
    let mut document = serde_json::to_value(config).expect("a config converts to JSON");
    let mut problem = None;
    crate::host::change_names(&mut document, &mut |name| {
        let id = name.strip_prefix(PORTABLE_NAMES)?;
        let mut disks: Vec<_> = rows
            .iter()
            .filter_map(|row| match row.kind.as_str() {
                "disk" if row.ptuuid.as_deref() == Some(id) => Some(&row.path),
                "part" if row.partuuid.as_deref() == Some(id) => row.pkname.as_ref(),
                _ => None,
            })
            .collect();
        disks.sort_unstable();
        disks.dedup();
        match disks[..] {
            [] => None,
            [path] => {
                let disk = hardware.and_then(|hardware| hardware.disk(path));
                Some(
                    disk.and_then(|disk| disk.ids.first())
                        .unwrap_or(path)
                        .clone(),
                )
            }
            [..] => {
                let paths: Vec<_> = disks.iter().map(|path| path.as_str()).collect();
                let message = format!(
                    "These disks are copies of each other: {}.",
                    paths.join(", ")
                );
                problem = Some(
                    Diagnostic::general("ambiguous_disk", message)
                        .fix("Unplug the one you're not installing to, then try again."),
                );
                None
            }
        }
    });
    if let Some(problem) = problem {
        return Err(problem);
    }
    serde_json::from_value(document).map_err(|error| {
        let message = format!("Couldn't read the config that was prepared: {error}.");
        Diagnostic::general("invalid_handover", message)
    })
}

/// Returns the computer that Windows described, with the disks that WSL has.
pub(crate) fn hardware_in_wsl(from_windows: Hardware) -> Result<Hardware, Diagnostic> {
    let here = linux::detect().map_err(|reason| Diagnostic::general("detection_failed", reason))?;
    Ok(Hardware {
        disks: here.disks,
        ..from_windows
    })
}

/// Restarts this computer.
pub(crate) fn restart() -> Result<(), Diagnostic> {
    let restart = Cmd::new("systemctl", ["reboot"]);
    let result = this_computer().run(&restart);
    result.map(drop).map_err(Failure::into_diagnostic)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::exec::testing::Recorder;

    const GUID: &str = "aaaaaaaa-0000-0000-0000-000000000009";
    const ESP: &str = "aaaaaaaa-0000-0000-0000-000000000001";

    fn lsblk() -> String {
        json!({ "blockdevices": [
            { "path": "/dev/sda", "type": "disk", "ptuuid": "11111111-2222-3333-4444-555555555555",
              "partuuid": null, "partn": null, "pkname": null },
            { "path": "/dev/sda5", "type": "part", "ptuuid": "11111111-2222-3333-4444-555555555555",
              "partuuid": GUID, "partn": 5, "pkname": "/dev/sda" },
            { "path": "/dev/sdb", "type": "disk", "ptuuid": "0000beef", "partuuid": null,
              "partn": null, "pkname": null },
            { "path": "/dev/sdc", "type": "disk", "ptuuid": "0000beef", "partuuid": null,
              "partn": null, "pkname": null },
        ] })
        .to_string()
    }

    fn rows() -> Vec<Row> {
        serde_json::from_str::<Rows>(&lsblk()).unwrap().blockdevices
    }

    fn target(id: &str) -> Result<String, &'static str> {
        let name = format!("{PORTABLE_NAMES}{id}");
        let config = serde_json::from_value(json!({ "disk": { "target": name } })).unwrap();
        let config = translate(&config, &rows(), None).map_err(|problem| problem.code)?;
        Ok(config.disk.unwrap().target.unwrap().as_str().to_owned())
    }

    #[test]
    fn disks_are_found_by_their_table_or_a_partition() {
        let sda = Ok("/dev/sda".to_owned());
        assert_eq!(target("11111111-2222-3333-4444-555555555555"), sda);
        assert_eq!(target(GUID), sda);
        assert_eq!(target("gone"), Ok("/dev/tuxsculpt/gone".to_owned()));
        assert_eq!(target("0000beef"), Err("ambiguous_disk"));
    }

    #[test]
    fn only_a_guid_in_the_boot_options_counts() {
        let options = format!("boot=live tuxsculpt.handover={GUID} quiet");
        assert_eq!(temporary_partition(&options), Some(GUID));
        for options in [
            "boot=live",
            "tuxsculpt.handover=",
            "tuxsculpt.handover=../a",
        ] {
            assert_eq!(temporary_partition(options), None, "{options}");
        }
    }

    #[test]
    fn the_temporary_partition_and_its_entry_are_removed() {
        let entries = format!(
            "BootCurrent: 0007\nBootOrder: 0001,0007\n\
             Boot0001* Windows\tHD(1,GPT,{ESP},0x800,0x32000)/\\EFI\\Microsoft\\Boot\\bootmgfw.efi\n\
             Boot0007* Install\tHD(1,GPT,{ESP},0x800,0x32000)/\\EFI\\TUXSCULPT-START\\BOOTX64.EFI\n",
        );
        let runner = Recorder::default()
            .answer("efibootmgr --verbose", &entries)
            .answer("lsblk", &lsblk());
        remove(&runner, GUID).unwrap();
        runner.find("efibootmgr --quiet --delete-bootnum --bootnum 0007");
        assert!(!runner.lines().concat().contains("--bootnum 0001"));
        runner.find(&format!("mount -- /dev/disk/by-partuuid/{ESP} {MOUNT}"));
        runner.find(&format!(
            "rm --recursive --force -- {MOUNT}/EFI/tuxsculpt-start"
        ));
        let lines = runner.lines();
        let position = |command: &str| lines.iter().position(|line| line.contains(command));
        let shred =
            position("shred --iterations=1 -- /run/tuxsculpt/start/tuxsculpt/handover.json");
        let delete = position("sfdisk --delete -- /dev/sda 5");
        assert!(shred.is_some() && shred < delete, "{lines:#?}");

        // Nothing is left to remove the second time.
        let runner = Recorder::default().answer("lsblk", r#"{ "blockdevices": [] }"#);
        remove(&runner, GUID).unwrap();
        assert!(!runner.lines().concat().contains("sfdisk"));
    }
}
