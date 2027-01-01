//! What the restart needs from Windows.

use std::path::PathBuf;

use serde::{Deserialize, de::DeserializeOwned};

use super::{
    Temporary,
    media::{HANDOVER, LABEL},
};
use crate::{diagnostic::Diagnostic, programs::powershell};

const SYSTEM: &str = include_str!("windows/system.ps1");
const RESIZE: &str = include_str!("windows/resize.ps1");
const PARTITION: &str = include_str!("windows/partition.ps1");
const START_ENTRY: &str = include_str!("windows/start-entry.ps1");
const READY: &str = include_str!("windows/ready.ps1");
const UNDO: &str = include_str!("windows/undo.ps1");
const CLEAR_STICK: &str = include_str!("windows/clear-stick.ps1");
/// What the firmware starts from a disk that it has no entry for.
const FALLBACK: &str = r"\EFI\BOOT\BOOTX64.EFI";
/// The copy of the toolbox's own, on the EFI partition of Windows.
const START_FILE: &str = r"\EFI\tuxsculpt-start\BOOTX64.EFI";

/// Where Windows is.
#[derive(Deserialize)]
pub(super) struct System {
    pub(super) is_administrator: bool,
    /// Its disk's number.
    pub(super) disk: u32,
    /// Its partition's GUID. MBR partitions don't have one.
    pub(super) partition: Option<String>,
    /// The largest piece of the disk that no partition uses.
    pub(super) free: u64,
}

#[derive(Deserialize)]
struct Resized {
    fits: bool,
    smallest: u64,
}

#[derive(Deserialize)]
struct Entry {
    entry: String,
}

/// Runs a script. `doing` says what for, as in "Couldn't make room".
fn ask<T: DeserializeOwned>(
    script: &str,
    inputs: &[(&str, &str)],
    doing: &str,
) -> Result<T, Diagnostic> {
    powershell::ask(script, inputs).map_err(|reason| failed(doing, &reason))
}

fn tell(script: &str, inputs: &[(&str, &str)], doing: &str) -> Result<(), Diagnostic> {
    powershell::run(script, inputs)
        .map(drop)
        .map_err(|reason| failed(doing, &reason))
}

fn failed(doing: &str, reason: &str) -> Diagnostic {
    Diagnostic::general("windows_failed", format!("Couldn't {doing}. {reason}"))
}

/// Writes a GUID as Windows does.
fn windows_guid(guid: &str) -> String {
    format!("{{{guid}}}")
}

pub(super) fn system() -> Result<System, Diagnostic> {
    ask(SYSTEM, &[], "look at the disk with Windows")
}

/// Changes the size of a partition. Returns the smallest size that's possible when `size` isn't.
pub(super) fn resize(guid: &str, size: u64) -> Result<Result<(), u64>, Diagnostic> {
    let inputs = [
        ("TUXSCULPT_PARTITION", windows_guid(guid)),
        ("TUXSCULPT_SIZE", size.to_string()),
    ];
    let inputs = inputs
        .each_ref()
        .map(|(name, value)| (*name, value.as_str()));
    let resized: Resized = ask(RESIZE, &inputs, "change the size of a partition")?;
    Ok(resized.fits.then_some(()).ok_or(resized.smallest))
}

/// Creates the temporary partition on the disk with Windows.
pub(super) fn add_partition(system: &System, size: u64) -> Result<Temporary, Diagnostic> {
    #[derive(Deserialize)]
    struct Created {
        id: String,
        folder: PathBuf,
    }
    let (disk, size) = (system.disk.to_string(), size.to_string());
    let inputs = [
        ("TUXSCULPT_DISK", disk.as_str()),
        ("TUXSCULPT_SIZE", &size),
        ("TUXSCULPT_LABEL", LABEL),
    ];
    let created: Created = ask(PARTITION, &inputs, "create the temporary partition")?;
    Ok(Temporary {
        guid: created.id.trim_matches(['{', '}']).to_lowercase(),
        folder: created.folder,
    })
}

/// Adds a boot entry called `name` that starts the system on the EFI partition with this GUID.
pub(super) fn add_system(guid: &str, name: &str) -> Result<(), Diagnostic> {
    let guid = windows_guid(guid);
    let inputs = [
        ("TUXSCULPT_PARTITION", guid.as_str()),
        ("TUXSCULPT_NAME", name),
        ("TUXSCULPT_FILE", FALLBACK),
        ("TUXSCULPT_FROM", ""),
    ];
    ask(START_ENTRY, &inputs, "add an entry to the boot menu").map(|_: Entry| ())
}

/// Makes the next start use the toolbox on the temporary partition, and only that one. Returns the ID of
/// the boot entry called `name`.
pub(super) fn start_once(temporary: &Temporary, name: &str) -> Result<String, Diagnostic> {
    let from = temporary.folder.join("EFI").join("boot");
    let from = from.display().to_string();
    let inputs = [
        ("TUXSCULPT_PARTITION", ""),
        ("TUXSCULPT_NAME", name),
        ("TUXSCULPT_FILE", START_FILE),
        ("TUXSCULPT_FROM", &from),
    ];
    let entry: Entry = ask(START_ENTRY, &inputs, "add an entry to the boot menu")?;
    Ok(entry.entry)
}

/// Turns off Fast Startup, and pauses `BitLocker` until Windows started once.
pub(super) fn get_ready() -> Result<(), Diagnostic> {
    tell(READY, &[], "prepare Windows for the restart")
}

/// Removes the temporary partition and the boot entry that are still there.
pub(super) fn remove(partition: Option<&str>, entry: Option<&str>) -> Result<(), Diagnostic> {
    let partition = partition.map_or_default(windows_guid);
    let inputs = [
        ("TUXSCULPT_PARTITION", partition.as_str()),
        ("TUXSCULPT_ENTRY", entry.unwrap_or_default()),
        ("TUXSCULPT_HANDOVER", HANDOVER),
        ("TUXSCULPT_FILE", START_FILE),
    ];
    tell(UNDO, &inputs, "remove the temporary partition")
}

/// Removes everything from the disk with this number.
pub(super) fn clear_stick(number: &str) -> Result<(), Diagnostic> {
    tell(
        CLEAR_STICK,
        &[("TUXSCULPT_DISK", number)],
        "clear the USB stick",
    )
}
