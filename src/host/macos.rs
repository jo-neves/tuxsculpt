//! What the restart needs from macOS.

use std::{
    fs::{self, OpenOptions},
    io::{self, Read as _, Write as _},
    path::{Path, PathBuf},
};

use super::{
    Temporary,
    media::{HANDOVER, LABEL},
};
use crate::{
    detect::{self, Disk, Hardware, Partition},
    diagnostic::Diagnostic,
    programs::output,
};

/// Runs `diskutil`. `doing` says what for, as in "Couldn't make room".
fn diskutil(args: &[&str], doing: &str) -> Result<String, Diagnostic> {
    output("diskutil", args).map_err(|reason| {
        Diagnostic::general("macos_failed", format!("Couldn't {doing}. {reason}"))
    })
}

pub(super) fn is_administrator() -> bool {
    output("id", &["-u"]).is_ok_and(|id| id.trim() == "0")
}

/// Changes the size of macOS's partition.
pub(super) fn resize(partition: &Partition, size: u64) -> Result<(), Diagnostic> {
    let bytes = format!("{size}b");
    let args: &[&str] = if partition.filesystem.as_deref() == Some("hfsplus") {
        &["resizeVolume", &partition.path, &bytes]
    } else {
        &["apfs", "resizeContainer", &partition.path, &bytes]
    };
    diskutil(args, "change the size of macOS's partition").map(drop)
}

/// Creates the temporary partition after `macos`, on the disk it's on.
pub(super) fn add_partition(
    disk: &Disk,
    macos: &Partition,
    size: u64,
) -> Result<Temporary, Diagnostic> {
    let bytes = format!("{size}b");
    let doing = "create the temporary partition";
    let args = ["addPartition", &macos.path, "FAT32", LABEL, &bytes];
    diskutil(&args, doing)?;
    let missing =
        |reason: &str| Diagnostic::general("macos_failed", format!("Couldn't {doing}. {reason}"));
    let now = detect::detect().map_err(|reason| missing(&reason))?;
    let new = now.disk(&disk.path).and_then(|now| {
        now.partitions
            .iter()
            .find(|partition| !disk.partitions.iter().any(|old| old.ids == partition.ids))
    });
    let guid = new
        .and_then(partition_guid)
        .ok_or_else(|| missing("It isn't on the disk."))?;
    Ok(Temporary {
        guid: guid.to_owned(),
        // macOS mounts it by its name.
        folder: PathBuf::from("/Volumes").join(LABEL),
    })
}

/// Returns the GUID in a partition's stable name.
fn partition_guid(partition: &Partition) -> Option<&str> {
    let id = partition.ids.first()?;
    id.strip_prefix("/dev/disk/by-partuuid/")
}

/// Finishes writing the temporary partition.
pub(super) fn unmount(temporary: &Temporary) -> Result<(), Diagnostic> {
    let folder = temporary.folder.display().to_string();
    diskutil(&["unmount", &folder], "finish the temporary partition").map(drop)
}

/// Overwrites the handover, which can have secrets. Removing its partition would leave them on the disk.
fn overwrite_handover(folder: &Path) -> io::Result<()> {
    let file = folder.join(HANDOVER);
    let length = match fs::metadata(&file) {
        Ok(found) => found.len(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let mut file = OpenOptions::new().write(true).open(file)?;
    io::copy(&mut io::repeat(0).take(length), &mut file)?;
    file.flush()?;
    file.sync_all()
}

/// Removes the temporary partition if it's still there.
pub(super) fn remove(hardware: &Hardware, guid: &str) -> Result<(), Diagnostic> {
    let Some(partition) = hardware.partition(&format!("/dev/disk/by-partuuid/{guid}")) else {
        return Ok(());
    };
    let overwritten = diskutil(&["mount", &partition.path], "open the temporary partition")
        .and_then(|_| {
            overwrite_handover(&Path::new("/Volumes").join(LABEL)).map_err(|error| {
                let message =
                    format!("The config, with its secrets, may still be on the disk: {error}.");
                Diagnostic::general("macos_failed", message)
            })
        });
    // It's removed anyway, and the user gets to know afterwards.
    let args = ["eraseVolume", "free", "none", &partition.path];
    diskutil(&args, "remove the temporary partition")?;
    overwritten
}

/// Lets go of everything on a disk.
pub(super) fn release_stick(path: &str) -> Result<(), Diagnostic> {
    diskutil(&["unmountDisk", path], "unmount the USB stick").map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_overwritten_in_place() {
        let folder = tempfile::tempdir().unwrap();
        // A copy that failed left none.
        overwrite_handover(folder.path()).unwrap();
        let file = folder.path().join(HANDOVER);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "hunter2").unwrap();
        overwrite_handover(folder.path()).unwrap();
        assert_eq!(fs::read(&file).unwrap(), [0; 7]);
    }
}
