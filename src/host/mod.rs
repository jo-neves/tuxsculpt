//! Installs Linux from Windows or macOS. Both can only do a part of it: they make room on their own
//! disk, and start the toolbox, which is the same small Linux that's on the live ISO.

pub(crate) mod asahi;
pub(crate) mod handover;
mod macos;
pub(crate) mod media;
pub(crate) mod stick;
mod windows;
pub(crate) mod wsl;

use std::{
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use self::handover::Handover;
use crate::{
    config::{Config, storage::DiskScheme, system::Firmware, text::Size},
    detect::{Disk, Hardware, Host, Partition},
    diagnostic::Diagnostic,
    plan::{PartitionFate, Plan},
    readiness::{secure_boot, support},
    release::Release,
    resolve::Resolved,
    text::size,
};

/// What the temporary partition needs besides what's on the ISO.
const SPARE_BYTES: u64 = 256 << 20;
const MIB: u64 = 1 << 20;
/// Partitions with this in front of their GUID can be found on every system.
pub(crate) const PARTITION_NAMES: &str = "/dev/disk/by-partuuid/";
const GUID_LENGTH: usize = 36;
/// The folder on the EFI partition of Windows with the files that start the toolbox.
#[cfg(target_os = "linux")]
pub(crate) const START_FOLDER: &str = "EFI/tuxsculpt-start";
/// The name of the entry that starts the toolbox.
const START_NAME: &str = "Install Linux with tuxsculpt";

/// How an install from Windows or macOS runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Route {
    /// Restarts into the toolbox once.
    Restart,
    /// Runs the toolbox in WSL, while Windows keeps running.
    Wsl,
}

/// A partition that holds the toolbox until Linux is installed.
struct Temporary {
    /// As Linux writes it.
    guid: String,
    /// Where its files are now.
    folder: PathBuf,
}

/// What was changed to make room and for a restart, to be able to undo it.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Prepared {
    /// The partitions that were made smaller, by GUID, with the size they had.
    shrunk: Vec<(String, u64)>,
    /// The same, with the size they had before the last command. Trying again only goes back to this, so
    /// that room from an earlier "prepare-dualboot" stays.
    before: Vec<(String, u64)>,
    /// The temporary partition's GUID.
    temporary: Option<String>,
    /// The firmware's boot entry.
    entry: Option<String>,
}

impl Prepared {
    fn file() -> PathBuf {
        folder().join("prepared.json")
    }

    fn read() -> Result<Option<Self>, Diagnostic> {
        let text = match fs::read_to_string(Self::file()) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(folder_failed(&error)),
        };
        serde_json::from_str(&text)
            .map(Some)
            .map_err(|error| folder_failed(&error.into()))
    }

    /// Saves what was done so far. Called before each change, so that an interrupted one can be undone
    /// too.
    fn save(&self) -> Result<(), Diagnostic> {
        let save = || -> io::Result<()> {
            fs::create_dir_all(folder())?;
            fs::write(Self::file(), serde_json::to_vec(self)?)
        };
        save().map_err(|error| folder_failed(&error))
    }

    fn forget() -> Result<(), Diagnostic> {
        fs::remove_file(Self::file()).map_err(|error| folder_failed(&error))
    }
}

/// Returns the folder for downloads, and for what's needed to undo changes. Only administrators can
/// change what's in it, except on Windows, where it's the user's own.
fn folder() -> PathBuf {
    #[cfg(debug_assertions)]
    if let Some(folder) = std::env::var_os("TUXSCULPT_TEST_FOLDER") {
        return folder.into();
    }
    match Host::current() {
        Some(Host::Windows) => std::env::var_os("LOCALAPPDATA")
            .map_or_else(std::env::temp_dir, PathBuf::from)
            .join("tuxsculpt"),
        Some(Host::Macos) => PathBuf::from("/Library/Application Support/tuxsculpt"),
        None => PathBuf::from("/var/cache/tuxsculpt"),
    }
}

fn folder_failed(error: &io::Error) -> Diagnostic {
    let message = format!("Couldn't use the folder {}: {error}.", folder().display());
    Diagnostic::general("folder_not_usable", message)
}

/// Returns the file `name` of this version's release, after downloading it if needed. `instead` is the
/// option that takes a file. `note` tells the user what takes so long.
pub(crate) fn download(
    name: &str,
    instead: &'static str,
    note: impl FnOnce(&Path),
) -> Result<PathBuf, Diagnostic> {
    let path = folder().join(name);
    note(&path);
    Release::this_one(instead).save(name, &path)?;
    Ok(path)
}

/// Returns the name of the live ISO for a computer.
pub(crate) const fn iso_name(is_t2: bool) -> &'static str {
    if is_t2 {
        "tuxsculpt-t2.iso"
    } else {
        "tuxsculpt.iso"
    }
}

/// Gives the texts in `document` that `rename` has a new name for that name.
pub(crate) fn change_names(document: &mut Value, rename: &mut impl FnMut(&str) -> Option<String>) {
    match document {
        Value::String(text) => {
            if let Some(name) = rename(text) {
                *text = name;
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|item| change_names(item, rename)),
        Value::Object(fields) => fields
            .values_mut()
            .for_each(|field| change_names(field, rename)),
        _ => {}
    }
}

/// Gives the disks and partitions in `config` names that Linux can find again. Fails with the ones that
/// have none.
pub(crate) fn with_portable_names(
    config: &Config,
    hardware: &Hardware,
) -> Result<Config, Vec<Diagnostic>> {
    // A config only holds text, numbers, lists and maps with text keys, which always convert.
    let mut document = serde_json::to_value(config).expect("a config converts to JSON");
    let mut problems = Vec::new();
    change_names(&mut document, &mut |name| {
        let ids = match (hardware.disk(name), hardware.partition(name)) {
            (Some(disk), _) => &disk.ids,
            (None, Some(partition)) => &partition.ids,
            (None, None) => return None,
        };
        if ids.is_empty() {
            let message = format!("{name} has no partition table that identifies it in Linux.");
            problems.push(Diagnostic::general("disk_without_table", message).fix(
                "Initialize the disk as GPT, in Disk Management or Disk Utility. This erases it. Then run \"tuxsculpt detect\" for its new name.",
            ));
        }
        ids.first().cloned()
    });
    if !problems.is_empty() {
        return Err(problems);
    }
    serde_json::from_value(document).map_err(|error| {
        let message = format!("Couldn't prepare the config: {error}.");
        vec![Diagnostic::general("invalid_config", message)]
    })
}

/// Returns the stable names of the partitions that a plan erases or shrinks.
pub(crate) fn changes(plan: &Plan, hardware: &Hardware) -> Vec<String> {
    plan.disks
        .iter()
        .flat_map(|disk| &disk.partitions)
        .filter(|partition| partition.fate != PartitionFate::Keep)
        .map(|partition| {
            let found = hardware.partition(&partition.path);
            // A name that isn't stable never matches, so it's asked about again.
            found
                .and_then(stable_name)
                .unwrap_or(&partition.path)
                .to_owned()
        })
        .collect()
}

/// Returns the name of a partition that's the same in Windows, macOS and Linux.
fn stable_name(partition: &Partition) -> Option<&str> {
    let mut names = partition.ids.iter().map(String::as_str);
    names.find(|name| name.starts_with(PARTITION_NAMES))
}

/// Returns a partition's GUID. The names of MBR partitions are shorter, and Windows doesn't know them.
fn guid(partition: &Partition) -> Option<&str> {
    let id = stable_name(partition)?.strip_prefix(PARTITION_NAMES)?;
    (id.len() == GUID_LENGTH).then_some(id)
}

/// Finds what keeps a plan from being installed from here. Everything here is known before anything
/// changes, so nobody has to restart to find out.
pub(crate) fn problems(
    route: Route,
    plan: &Plan,
    resolved: &Resolved,
    hardware: &Hardware,
    today: jiff::civil::Date,
) -> Result<Vec<Diagnostic>, Diagnostic> {
    let refuse = |code, message: &str, fix: &str| {
        Diagnostic::error(code, "disk.target", message.to_owned()).fix(fix)
    };
    let mut found = support::unsupported(plan, resolved, today);
    if hardware.cpu.architecture != "x86_64" {
        let message =
            "This computer's processor isn't an x86-64 one, so the toolbox can't run on it.";
        found.push(Diagnostic::general(
            "unsupported_computer",
            message.to_owned(),
        ));
        return Ok(found);
    }
    let target = resolved
        .config
        .disk
        .as_ref()
        .and_then(|disk| disk.target.as_ref());
    let target = target.and_then(|target| hardware.disk(target.as_str()));
    let Some(target) = target else {
        found.push(refuse(
            "disk_not_found",
            "The disk to install to isn't in this computer.",
            "Run \"tuxsculpt detect\" to list its disks.",
        ));
        return Ok(found);
    };
    found.extend(secure_boot(resolved));
    if !is_administrator(hardware)? {
        found.push(needs_administrator());
    }
    match route {
        Route::Restart => found.extend(restart_problem(hardware)?),
        Route::Wsl => found.extend(wsl::problems(resolved, target)?),
    }
    Ok(found)
}

pub(crate) fn needs_administrator() -> Diagnostic {
    let (message, fix) = if Host::current() == Some(Host::Windows) {
        (
            "Changing disks needs administrator rights.",
            "Open Terminal or PowerShell with \"Run as administrator\", then try again.",
        )
    } else {
        (
            "Changing disks needs root access.",
            "Run the same command with sudo.",
        )
    };
    Diagnostic::general("needs_root", message.to_owned()).fix(fix)
}

pub(crate) fn is_administrator(hardware: &Hardware) -> Result<bool, Diagnostic> {
    match hardware.host {
        Some(Host::Windows) => windows::system().map(|system| system.is_administrator),
        _ => Ok(macos::is_administrator()),
    }
}

/// Finds out whether this computer can start the toolbox from its own disk.
fn restart_problem(hardware: &Hardware) -> Result<Option<Diagnostic>, Diagnostic> {
    let usb = "Use a USB stick instead: \"tuxsculpt make-usb\".";
    if hardware.firmware != Firmware::Uefi {
        let message = "Restarting into the toolbox only works on computers that start with UEFI.";
        return Ok(Some(
            Diagnostic::general("needs_uefi", message.to_owned()).fix(usb),
        ));
    }
    if hardware.host == Some(Host::Windows) && windows::system()?.partition.is_none() {
        let message = "Windows is on a disk without a GPT partition table.".to_owned();
        return Ok(Some(Diagnostic::general("needs_gpt", message).fix(usb)));
    }
    Ok(None)
}

/// A partition to make smaller, and by how much.
struct Shrink<'a> {
    partition: &'a Partition,
    bytes: u64,
}

/// Decides which partitions to make smaller. `for_linux` is what the config asks for on its disk,
/// `own` the partition of the running system, and `temporary` what the temporary partition needs from
/// it.
fn shrinks<'a>(
    for_linux: Option<(&'a Partition, u64)>,
    own: &'a Partition,
    temporary: u64,
) -> Vec<Shrink<'a>> {
    let mut found = Vec::new();
    let mut own_bytes = temporary;
    match for_linux {
        Some((partition, bytes)) if partition.path == own.path => own_bytes += bytes,
        Some((partition, bytes)) => found.push(Shrink { partition, bytes }),
        None => {}
    }
    if own_bytes > 0 {
        found.push(Shrink {
            partition: own,
            // Partitions start and end at a MiB.
            bytes: own_bytes.div_ceil(MIB) * MIB,
        });
    }
    found
}

/// Returns the partition that has to make room, and by how much, when the config asks for it.
fn room_for_linux<'a>(
    config: &Config,
    target: &'a Disk,
    host: Option<Host>,
) -> Option<(&'a Partition, u64)> {
    let scheme = config.disk.as_ref().and_then(|disk| disk.scheme);
    if scheme != Some(DiskScheme::DualBoot) {
        return None;
    }
    let wanted = config.dual_boot.as_ref()?.linux_size.as_ref()?.bytes();
    if host == Some(Host::Macos) {
        // It's how much Linux gets, and some of it may be free already.
        let missing = wanted.saturating_sub(target.free_bytes());
        return Some((target.macos()?, missing)).filter(|(_, missing)| *missing > 0);
    }
    Some((target.largest_partition()?, wanted))
}

/// Returns the partition of the running system.
fn own_partition(hardware: &Hardware) -> Result<&Partition, Diagnostic> {
    let own = if hardware.host == Some(Host::Windows) {
        let guid = windows::system()?.partition.unwrap_or_default();
        let guid = guid.trim_matches(['{', '}']).to_lowercase();
        hardware.partition(&format!("{PARTITION_NAMES}{guid}"))
    } else {
        let mut internal = hardware.disks.iter().filter(|disk| !disk.removable);
        internal.find_map(Disk::macos)
    };
    own.ok_or_else(|| {
        let message = "Couldn't find the partition of the running system.".to_owned();
        Diagnostic::general("disk_not_found", message)
    })
}

/// Prepares the next start: makes room, puts the toolbox and the handover on a temporary partition,
/// and adds a boot entry for it where that's possible. Undoes everything when a part fails.
pub(crate) fn prepare_restart(
    hardware: &Hardware,
    iso: &Path,
    handover: &mut Handover,
) -> Result<(), Diagnostic> {
    let iso_bytes = fs::metadata(iso)
        .map_err(|error| unreadable_iso(iso, &error))?
        .len();
    let bytes = (iso_bytes + SPARE_BYTES).div_ceil(MIB) * MIB;
    // Left by an earlier try, which would otherwise make room again.
    let now;
    let mut prepared = Prepared::read()?.unwrap_or_default();
    let hardware = if prepared.temporary.is_some() {
        go_back(hardware, &mut prepared)?;
        now = crate::detect::detect()
            .map_err(|reason| Diagnostic::general("detection_failed", reason))?;
        &now
    } else {
        hardware
    };
    prepared.before.clear();
    let result = restart_steps(hardware, iso, bytes, handover, &mut prepared);
    undone_after(result, &mut prepared)
}

/// Undoes what the last command did when `result` is a failure, and says so when that fails too.
fn undone_after(result: Result<(), Diagnostic>, prepared: &mut Prepared) -> Result<(), Diagnostic> {
    let Err(problem) = result else {
        return Ok(());
    };
    if prepared.before.is_empty() && prepared.temporary.is_none() {
        return Err(problem);
    }
    let undone = crate::detect::detect()
        .map_err(|reason| Diagnostic::general("detection_failed", reason))
        .and_then(|hardware| go_back(&hardware, prepared));
    Err(match undone {
        Ok(()) => problem,
        Err(also) => {
            let fix = format!(
                "Undoing it failed too: {} Run \"tuxsculpt prepare-dualboot --undo\" to try again.",
                also.message
            );
            problem.fix(fix)
        }
    })
}

fn restart_steps(
    hardware: &Hardware,
    iso: &Path,
    bytes: u64,
    handover: &mut Handover,
    prepared: &mut Prepared,
) -> Result<(), Diagnostic> {
    let target = handover
        .config
        .disk
        .as_ref()
        .and_then(|disk| disk.target.as_ref());
    let target = target.and_then(|target| hardware.disk(target.as_str()));
    let for_linux =
        target.and_then(|target| room_for_linux(&handover.config, target, hardware.host));
    let own = own_partition(hardware)?;
    let is_windows = hardware.host == Some(Host::Windows);
    // Free space that's there already may be what Linux goes on, so it's only used when it's enough
    // for both.
    let own_disk = hardware.disk_with(&own.path);
    let free = if is_windows {
        windows::system()?.free
    } else {
        own_disk.map_or(0, Disk::free_bytes)
    };
    let shares = for_linux.is_some_and(|(partition, _)| partition.path == own.path);
    let temporary = if shares || free < bytes { bytes } else { 0 };
    make_room(&shrinks(for_linux, own, temporary), hardware.host, prepared)?;
    if for_linux.is_some()
        && let Some(dual_boot) = &mut handover.config.dual_boot
    {
        // It's free now, so Linux has nothing to shrink.
        dual_boot.linux_size = None;
    }

    let partition = if is_windows {
        windows::add_partition(&windows::system()?, bytes)?
    } else {
        let Some(disk) = own_disk else {
            let message = "Couldn't find this Mac's disk.".to_owned();
            return Err(Diagnostic::general("disk_not_found", message));
        };
        macos::add_partition(disk, own, bytes)?
    };
    prepared.temporary = Some(partition.guid.clone());
    prepared.save()?;
    media::fill(&partition.folder, iso, &partition.guid, handover)?;
    if !is_windows {
        // Only the user can choose what a Mac starts, by holding a key.
        return macos::unmount(&partition);
    }
    windows::get_ready()?;
    prepared.entry = Some(windows::start_once(&partition, START_NAME)?);
    prepared.save()
}

/// Makes partitions smaller, after writing down how large they were.
fn make_room(
    shrinks: &[Shrink],
    host: Option<Host>,
    prepared: &mut Prepared,
) -> Result<(), Diagnostic> {
    for Shrink { partition, bytes } in shrinks {
        let guid = guid(partition).ok_or_else(|| {
            let message = format!(
                "{} is on a disk without a GPT partition table.",
                partition.path
            );
            Diagnostic::general("needs_gpt", message)
        })?;
        for sizes in [&mut prepared.shrunk, &mut prepared.before] {
            if !sizes.iter().any(|(known, _)| known == guid) {
                sizes.push((guid.to_owned(), partition.size_bytes));
            }
        }
        prepared.save()?;
        let left = partition.size_bytes.saturating_sub(*bytes);
        if host != Some(Host::Windows) {
            macos::resize(partition, left)?;
            continue;
        }
        if let Err(smallest) = windows::resize(guid, left)? {
            let possible = partition.size_bytes.saturating_sub(smallest);
            let message = format!(
                "Windows can only free {} of its partition, and {} are needed.",
                size(possible),
                size(*bytes)
            );
            return Err(Diagnostic::general("cannot_shrink", message).fix(
                "Some files can't be moved while Windows runs. Turn off hibernation with \"powercfg /h off\", turn off System Protection, and restart. Then try again, or use a smaller size.",
            ));
        }
    }
    Ok(())
}

/// Makes room for Linux next to the running system, and gets that ready for another one.
pub(crate) fn prepare_dual_boot(hardware: &Hardware, linux: &Size) -> Result<(), Diagnostic> {
    let own = own_partition(hardware)?;
    let mut prepared = Prepared::read()?.unwrap_or_default();
    if prepared.temporary.is_none() {
        prepared.before.clear();
    }
    let shrink = Shrink {
        partition: own,
        bytes: linux.bytes().div_ceil(MIB) * MIB,
    };
    let result = make_room(&[shrink], hardware.host, &mut prepared).and_then(|()| {
        if hardware.host == Some(Host::Windows) {
            return windows::get_ready();
        }
        Ok(())
    });
    undone_after(result, &mut prepared)
}

/// What undoing did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Undone {
    /// There was nothing to undo.
    Nothing,
    /// Everything is as it was.
    Everything,
    /// The room that was made is in use now, so it stays.
    KeptRoom,
}

/// Removes what was prepared, and gives all the room back.
pub(crate) fn undo(hardware: &Hardware) -> Result<Undone, Diagnostic> {
    let Some(prepared) = Prepared::read()? else {
        return Ok(Undone::Nothing);
    };
    remove_temporary(hardware, &prepared)?;
    let kept = give_back(hardware, &prepared.shrunk)?;
    Prepared::forget()?;
    Ok(if kept.is_empty() {
        Undone::Everything
    } else {
        Undone::KeptRoom
    })
}

/// Undoes only the last command. Room that was made before it stays.
fn go_back(hardware: &Hardware, prepared: &mut Prepared) -> Result<(), Diagnostic> {
    remove_temporary(hardware, prepared)?;
    let kept = give_back(hardware, &prepared.before)?;
    let before = std::mem::take(&mut prepared.before);
    // These have their first size again.
    prepared
        .shrunk
        .retain(|entry| kept.contains(&entry.0) || !before.contains(entry));
    (prepared.temporary, prepared.entry) = (None, None);
    if prepared.shrunk.is_empty() {
        return Prepared::forget();
    }
    prepared.save()
}

/// Removes the temporary partition and what starts it.
fn remove_temporary(hardware: &Hardware, prepared: &Prepared) -> Result<(), Diagnostic> {
    if hardware.host == Some(Host::Windows) {
        return windows::remove(prepared.temporary.as_deref(), prepared.entry.as_deref());
    }
    let Some(guid) = &prepared.temporary else {
        return Ok(());
    };
    macos::remove(hardware, guid)
}

/// Makes partitions as large as in `sizes` again. Returns the GUIDs of the ones that can't grow, because
/// the room is in use.
fn give_back(hardware: &Hardware, sizes: &[(String, u64)]) -> Result<Vec<String>, Diagnostic> {
    let mut kept = Vec::new();
    for (guid, bytes) in sizes {
        let Some(partition) = hardware.partition(&format!("{PARTITION_NAMES}{guid}")) else {
            // Linux replaced it.
            continue;
        };
        if partition.size_bytes >= *bytes {
            continue;
        }
        let has_grown = if hardware.host == Some(Host::Windows) {
            windows::resize(guid, *bytes)?.is_ok()
        } else {
            macos::resize(partition, *bytes).is_ok()
        };
        if !has_grown {
            kept.push(guid.clone());
        }
    }
    Ok(kept)
}

fn unreadable_iso(iso: &Path, error: &io::Error) -> Diagnostic {
    let message = format!("Couldn't read {}: {error}.", iso.display());
    Diagnostic::general("invalid_iso", message)
}

/// Restarts this computer.
pub(crate) fn restart() -> Result<(), Diagnostic> {
    let args: &[&str] = if Host::current() == Some(Host::Windows) {
        &["/r", "/t", "0"]
    } else {
        &["-r", "now"]
    };
    crate::programs::output("shutdown", args)
        .map(drop)
        .map_err(|reason| Diagnostic::general("restart_failed", reason).fix("Restart it yourself."))
}

/// Opens a live ISO, and finds the place for a handover on it.
pub(crate) fn open_iso(iso: &Path) -> Result<(File, u64, Option<u64>), Diagnostic> {
    let read = || -> io::Result<_> {
        let mut file = File::open(iso)?;
        let bytes = file.metadata()?.len();
        let place = stick::reserved_place(&mut file)?;
        Ok((file, bytes, place))
    };
    read().map_err(|error| unreadable_iso(iso, &error))
}

/// Opens a USB stick for writing. Everything on it is lost on Windows from here on.
pub(crate) fn open_stick(stick: &Disk) -> io::Result<File> {
    let name = stick.path.trim_start_matches("/dev/");
    let path = match Host::current() {
        Some(Host::Windows) => {
            let number = name.trim_start_matches("PhysicalDrive");
            windows::clear_stick(number).map_err(|problem| io::Error::other(problem.message))?;
            format!(r"\\.\{name}")
        }
        Some(Host::Macos) => {
            macos::release_stick(&stick.path)
                .map_err(|problem| io::Error::other(problem.message))?;
            // This one isn't cached, so it's faster, and what's read back is really there.
            format!("/dev/r{name}")
        }
        None => stick.path.clone(),
    };
    #[cfg(debug_assertions)]
    let path = std::env::var("TUXSCULPT_TEST_STICK").unwrap_or(path);
    OpenOptions::new().read(true).write(true).open(path)
}

/// Makes the next read come from the USB stick itself. Linux would answer from memory otherwise, and never
/// notice a broken one. Windows and macOS don't keep it in memory, the way it's opened there.
#[cfg_attr(
    not(target_os = "linux"),
    allow(clippy::unnecessary_wraps, clippy::missing_const_for_fn)
)]
pub(crate) fn forget_written(device: &File) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    rustix::fs::fadvise(device, 0, None, rustix::fs::Advice::DontNeed)?;
    #[cfg(not(target_os = "linux"))]
    let _ = device;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const GUID: &str = "aaaaaaaa-0000-0000-0000-000000000001";

    fn partition(path: &str) -> Partition {
        Partition {
            path: path.to_owned(),
            ids: vec![
                "/dev/disk/by-id/a-part1".to_owned(),
                format!("{PARTITION_NAMES}{GUID}"),
            ],
            size_bytes: 100 << 30,
            used_bytes: None,
            filesystem: None,
            label: None,
            mounted: false,
            inside: Vec::new(),
        }
    }

    fn summary(shrinks: &[Shrink]) -> Vec<(String, u64)> {
        shrinks
            .iter()
            .map(|shrink| (shrink.partition.path.clone(), shrink.bytes))
            .collect()
    }

    #[test]
    fn a_partition_is_only_made_smaller_once() {
        let (own, other) = (partition("own"), partition("other"));
        let same = shrinks(Some((&own, 20 * MIB)), &own, 5 * MIB + 1);
        assert_eq!(summary(&same), [("own".to_owned(), 26 * MIB)]);
        let both = shrinks(Some((&other, 20 * MIB)), &own, 5 * MIB);
        assert_eq!(
            summary(&both),
            [("other".to_owned(), 20 * MIB), ("own".to_owned(), 5 * MIB)]
        );
        assert_eq!(summary(&shrinks(None, &own, 0)), []);
    }

    #[test]
    fn partitions_are_known_by_their_guid() {
        assert_eq!(guid(&partition("x")), Some(GUID));
        let mut mbr = partition("x");
        mbr.ids = vec![format!("{PARTITION_NAMES}0000beef-01")];
        assert_eq!(guid(&mbr), None);
    }
}
