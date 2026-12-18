//! Writes a report as a compressed archive.

use std::{
    fs::{self, OpenOptions},
    io::{self, Write as _},
    path::Path,
};

use flate2::{Compression, write::GzEncoder};
use jiff::Timestamp;

use super::File;

/// The folder the files are in, so that unpacking an archive doesn't scatter them.
const FOLDER: &str = "tuxsculpt-report";

/// Writes `files` to a new archive that only this user can read. Nothing is left behind when it
/// fails.
pub(super) fn write(path: &Path, files: &[File]) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let archive = options.open(path)?;
    let result = fill(&archive, files);
    if result.is_err() {
        // Closed first, because Windows can't delete an open file. The first error matters more.
        drop(archive);
        let _ = fs::remove_file(path);
    }
    result
}

fn fill(archive: &fs::File, files: &[File]) -> io::Result<()> {
    let modified = u64::try_from(Timestamp::now().as_second()).unwrap_or_default();
    let mut builder = tar::Builder::new(GzEncoder::new(archive, Compression::default()));
    for file in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(file.text.len() as u64);
        header.set_mode(0o600);
        header.set_mtime(modified);
        let name = format!("{FOLDER}/{}", file.name);
        builder.append_data(&mut header, name, file.text.as_bytes())?;
    }
    builder.into_inner()?.finish()?.flush()
}
