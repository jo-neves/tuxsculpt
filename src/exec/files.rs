//! Reads, compares and copies files as they are: links are never followed.

use std::{
    fs::{self, File, OpenOptions, Permissions},
    io::{self, Write as _},
    os::unix::fs::{
        MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _, chown, lchown, symlink,
    },
    path::{Path, PathBuf},
};

use sha2::{Digest as _, Sha256};

use crate::text::hex;

/// Reads a file, but doesn't follow a link, which could lead to a file of this computer.
pub(super) fn read_file(path: &Path) -> io::Result<String> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(io::Error::other("it isn't a file"));
    }
    fs::read(path).map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

/// Writes a file that only root can read. It's swapped in, so that a power cut can't leave half of
/// one.
pub(super) fn write_private(path: &Path, text: &str) -> io::Result<()> {
    let new = path.with_extension("new");
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&new)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    fs::rename(new, path)?;
    // The new name is only safe once its folder is.
    path.parent()
        .map_or(Ok(()), |folder| File::open(folder)?.sync_all())
}

/// Returns the digest of a file. `None` when it isn't a file that can be read.
pub(super) fn digest(path: &Path) -> Option<String> {
    let is_file = fs::symlink_metadata(path).is_ok_and(|file| file.is_file());
    let contents = is_file.then(|| fs::read(path).ok()).flatten()?;
    Some(hex(&Sha256::digest(contents)))
}

/// Returns whether there's anything at `path`, also a link that leads nowhere.
pub(super) fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// Copies a file or a link, with its owner and permissions. The copy only gets its name when it's
/// complete.
pub(super) fn copy(from: &Path, to: &Path) -> io::Result<()> {
    if let Some(folder) = to.parent() {
        fs::create_dir_all(folder)?;
    }
    let metadata = fs::symlink_metadata(from)?;
    let mut new = to.as_os_str().to_owned();
    new.push(".tuxsculpt-new");
    let new = PathBuf::from(new);
    if exists(&new) {
        fs::remove_file(&new)?;
    }
    let (owner, group) = (Some(metadata.uid()), Some(metadata.gid()));
    if metadata.is_symlink() {
        symlink(fs::read_link(from)?, &new)?;
        lchown(&new, owner, group)?;
    } else {
        fs::copy(from, &new)?;
        chown(&new, owner, group)?;
        // After the owner, because changing that clears some of them.
        fs::set_permissions(&new, Permissions::from_mode(metadata.mode() & 0o7777))?;
        File::open(&new)?.sync_all()?;
    }
    fs::rename(new, to)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_a_file_that_only_its_owner_can_read() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.json");
        write_private(&path, "1").unwrap();
        write_private(&path, "2").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "2");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 1);
    }

    #[test]
    fn links_are_copied_as_links() {
        let folder = tempfile::tempdir().unwrap();
        let (link, copied) = (folder.path().join("a"), folder.path().join("b/c"));
        symlink("/nowhere", &link).unwrap();
        copy(&link, &copied).unwrap();
        assert_eq!(fs::read_link(copied).unwrap(), Path::new("/nowhere"));
        assert_eq!(digest(&link), None);
    }
}
