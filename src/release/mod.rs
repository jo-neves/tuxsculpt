//! Downloads files of this version's release. A list of their hashes is signed with a key that only
//! the release has, so a changed file is never used, wherever it comes from.

pub(crate) mod update;
pub(crate) mod web;

use std::{
    fmt::Write as _,
    fs::{self, File},
    io::{self, Cursor, Read, Write},
    path::Path,
};

use flate2::read::GzDecoder;
use minisign_verify::{PublicKey, Signature};
use sha2::{Digest as _, Sha256};
use zip::ZipArchive;

use crate::{diagnostic::Diagnostic, text};

const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Stands for the version of the newest release until its signature says it.
const NEWEST: &str = "latest";
/// Where every release is.
const RELEASES: &str = "https://github.com/jo-neves/tuxsculpt/releases";
/// What `minisign` wrote. Empty until there's a first release.
const KEY: &str = include_str!("release.pub");
/// The hashes, as `sha256sum` writes them.
const LIST: &str = "checksums.txt";
const SIGNATURE: &str = "checksums.txt.minisig";
/// Far more than the list and its signature need.
const MAX_LIST_BYTES: u64 = 1 << 20;
/// Far more than an archive with only `tuxsculpt` needs.
const MAX_PROGRAM_BYTES: u64 = 256 << 20;

/// The files of a release.
pub(crate) struct Release {
    address: String,
    /// The public key, as Base64.
    key: String,
    version: String,
    https_only: bool,
    /// The option that takes a file instead of downloading it, for the advice when that fails.
    /// `None` when there's none.
    instead: Option<&'static str>,
}

impl Release {
    /// The release that this `tuxsculpt` is from. `instead` is the option that takes a file instead of
    /// downloading it.
    pub(crate) fn this_one(instead: &'static str) -> Self {
        Self::at(
            VERSION,
            format!("{RELEASES}/download/v{VERSION}"),
            Some(instead),
        )
    }

    /// Finds the newest release.
    pub(crate) fn newest() -> Result<Self, Diagnostic> {
        Self::at(NEWEST, format!("{RELEASES}/latest/download"), None).signed_version()
    }

    fn at(version: &str, address: String, instead: Option<&'static str>) -> Self {
        let version = version.to_owned();
        #[cfg(debug_assertions)]
        if let (Ok(address), Ok(key)) = (
            std::env::var("TUXSCULPT_TEST_RELEASE"),
            std::env::var("TUXSCULPT_TEST_RELEASE_KEY"),
        ) {
            return Self {
                address,
                key,
                version,
                https_only: false,
                instead,
            };
        }
        Self {
            address,
            // The first line is a comment.
            key: KEY.lines().nth(1).unwrap_or_default().to_owned(),
            version,
            https_only: true,
            instead,
        }
    }

    /// Returns the same release with the version that its signature names.
    fn signed_version(self) -> Result<Self, Diagnostic> {
        let (_, comment) = self.list()?;
        let Some(version) = comment.strip_prefix("tuxsculpt ") else {
            return Err(self.changed(LIST));
        };
        let version = version.to_owned();
        // A newer release can come out before the download starts.
        let address = if self.https_only {
            format!("{RELEASES}/download/v{version}")
        } else {
            self.address
        };
        Ok(Self {
            address,
            version,
            ..self
        })
    }

    pub(crate) fn version(&self) -> &str {
        &self.version
    }

    /// Returns `tuxsculpt` for the computers that `target` names, as Rust does.
    pub(crate) fn program(&self, target: &str) -> Result<Vec<u8>, Diagnostic> {
        let is_windows = target.contains("windows");
        let extension = if is_windows { "zip" } else { "tar.gz" };
        let name = format!("tuxsculpt-{target}.{extension}");
        let hash = self.hash(&name)?;
        let mut archive = Vec::new();
        self.download(&name, MAX_PROGRAM_BYTES, &mut archive)?;
        self.check(&name, &Sha256::digest(&archive), &hash)?;
        let program = if is_windows {
            unzip(&archive)
        } else {
            unpack(&archive)
        };
        program.map_err(|error| self.failed(&name, &format!("{error}.")))
    }

    /// Makes sure that the file `name` of the release is at `path`. Only downloads it when what's
    /// there isn't that file.
    pub(crate) fn save(&self, name: &str, path: &Path) -> Result<(), Diagnostic> {
        let hash = self.hash(name)?;
        let not_saved = |error: io::Error| {
            let message = format!("Couldn't save {}: {error}.", path.display());
            Diagnostic::general("folder_not_usable", message)
                .fix("Make sure that there's enough free space, then try again.")
        };
        if hash_of(path).is_ok_and(|found| found == hash) {
            return Ok(());
        }
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder).map_err(not_saved)?;
        }
        // Nothing else uses it before it's checked.
        let new = path.with_extension("new");
        let mut file = Hashing {
            file: File::create(&new).map_err(not_saved)?,
            hasher: Sha256::new(),
            failed: None,
        };
        let result = self
            .download(name, u64::MAX, &mut file)
            // A full disk isn't a problem of the connection.
            .map_err(|problem| file.failed.take().map_or(problem, not_saved))
            .and_then(|()| self.check(name, &file.hasher.finalize(), &hash))
            .and_then(|()| fs::rename(&new, path).map_err(not_saved));
        if result.is_err() {
            // The reason that matters is the one above.
            let _ = fs::remove_file(&new);
        }
        result
    }

    /// Returns the SHA-256 hash that the signed list has for a file.
    fn hash(&self, name: &str) -> Result<String, Diagnostic> {
        let (list, comment) = self.list()?;
        // Otherwise an older release, with known problems, could take the place of this one.
        if comment != format!("tuxsculpt {}", self.version) {
            return Err(self.changed(LIST));
        }
        list.lines()
            .filter_map(|line| line.split_once("  "))
            .find_map(|(hash, file)| (file == name).then(|| hash.to_owned()))
            .ok_or_else(|| self.failed(name, "The release doesn't have it."))
    }

    /// Returns the list of hashes, and the comment that was signed with it.
    fn list(&self) -> Result<(String, String), Diagnostic> {
        let key = PublicKey::from_base64(&self.key).map_err(|_| {
            let message = "This tuxsculpt isn't from a release, so there's nothing to download.";
            let fix = self.instead.map_or_else(
                || format!("Get a release from {RELEASES}."),
                |option| format!("Use \"{option}\" with a file that you built."),
            );
            Diagnostic::general("no_release", message.to_owned()).fix(fix)
        })?;
        let mut list = Vec::new();
        self.download(LIST, MAX_LIST_BYTES, &mut list)?;
        let mut signature = Vec::new();
        self.download(SIGNATURE, MAX_LIST_BYTES, &mut signature)?;
        let signature = std::str::from_utf8(&signature)
            .ok()
            .and_then(|text| Signature::decode(text).ok())
            .filter(|signature| key.verify(&list, signature, false).is_ok())
            .ok_or_else(|| self.changed(LIST))?;
        let list = String::from_utf8_lossy(&list).into_owned();
        Ok((list, signature.trusted_comment().to_owned()))
    }

    /// Returns what messages call this release.
    fn name(&self) -> String {
        if self.version == NEWEST {
            return "the newest tuxsculpt".to_owned();
        }
        format!("tuxsculpt {}", self.version)
    }

    fn failed(&self, name: &str, reason: &str) -> Diagnostic {
        let message = format!("Couldn't download {name} of {}. {reason}", self.name());
        let mut fix = "Check the internet connection, then try again.".to_owned();
        if let Some(option) = self.instead {
            let _ = write!(fix, " Or use \"{option}\" with a file that you have.");
        }
        Diagnostic::general("download_failed", message).fix(fix)
    }

    fn check(&self, name: &str, found: &[u8], expected: &str) -> Result<(), Diagnostic> {
        if text::hex(found) == expected {
            return Ok(());
        }
        Err(self.changed(name))
    }

    fn changed(&self, name: &str) -> Diagnostic {
        let message = format!(
            "{name} isn't what {} was released with, so it wasn't used.",
            self.name()
        );
        Diagnostic::general("wrong_signature", message)
            .fix("Try again on another network. If it happens again, report it as in SECURITY.md.")
    }

    fn download(&self, name: &str, max_bytes: u64, to: &mut impl Write) -> Result<(), Diagnostic> {
        let mut response = web::agent(None, self.https_only)
            .get(format!("{}/{name}", self.address))
            .call()
            .map_err(|error| self.failed(name, &format!("{error}.")))?;
        let mut body = response.body_mut().with_config().limit(max_bytes).reader();
        io::copy(&mut body, to)
            .map(drop)
            .map_err(|error| self.failed(name, &format!("{error}.")))
    }
}

/// Hashes what's written to a file, because reading it again takes long.
struct Hashing {
    file: File,
    hasher: Sha256,
    /// Why writing failed, to tell it from a download that failed.
    failed: Option<io::Error>,
}

impl Write for Hashing {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = match self.file.write(bytes) {
            Ok(written) => written,
            // The caller tries again.
            Err(error) if error.kind() == io::ErrorKind::Interrupted => return Err(error),
            Err(error) => {
                let kind = error.kind();
                self.failed = Some(error);
                return Err(kind.into());
            }
        };
        self.hasher.update(&bytes[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

fn hash_of(path: &Path) -> io::Result<String> {
    let mut hasher = Sha256::new();
    let mut file = File::open(path)?;
    let mut part = vec![0; 1 << 20];
    loop {
        match file.read(&mut part)? {
            0 => return Ok(text::hex(&hasher.finalize())),
            size => hasher.update(&part[..size]),
        }
    }
}

/// Returns the program in the archive of a release.
fn unpack(archive: &[u8]) -> io::Result<Vec<u8>> {
    let mut archive = tar::Archive::new(GzDecoder::new(archive));
    for entry in archive.entries()? {
        let entry = entry?;
        if entry.path()?.file_name() == Some("tuxsculpt".as_ref())
            && entry.header().entry_type().is_file()
        {
            let mut program = Vec::new();
            entry.take(MAX_PROGRAM_BYTES).read_to_end(&mut program)?;
            return Ok(program);
        }
    }
    Err(io::Error::other("The archive doesn't have tuxsculpt"))
}

/// Returns the program in the archive of a release for Windows.
fn unzip(archive: &[u8]) -> io::Result<Vec<u8>> {
    let mut archive = ZipArchive::new(Cursor::new(archive)).map_err(io::Error::other)?;
    let file = archive.by_name("tuxsculpt.exe").map_err(io::Error::other)?;
    let mut program = Vec::new();
    file.take(MAX_PROGRAM_BYTES).read_to_end(&mut program)?;
    Ok(program)
}

#[cfg(test)]
#[path = "../../tests/common/release.rs"]
pub(crate) mod testing;

#[cfg(test)]
mod tests {
    use super::{testing, *};

    const ARM: &str = "aarch64-unknown-linux-musl";
    const PROGRAM: &str = "tuxsculpt-aarch64-unknown-linux-musl.tar.gz";

    /// Returns the release that `served` pretends to be, as version 2.0.0.
    fn release(served: &testing::Release) -> Release {
        Release {
            address: served.address.clone(),
            key: served.key.clone(),
            version: "2.0.0".to_owned(),
            https_only: false,
            instead: Some("--file"),
        }
    }

    fn archive(name: &str) -> Vec<u8> {
        let zip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut archive = tar::Builder::new(zip);
        for (name, bytes) in [("a/README.md", &b"text"[..]), (name, b"program")] {
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_cksum();
            archive.append_data(&mut header, name, bytes).unwrap();
        }
        archive.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn a_file_is_only_downloaded_once() {
        let served = testing::Release::new("2.0.0", &[("a.bin", b"new"), ("b.bin", b"other")]);
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("cache/a.bin");
        for _ in 0..2 {
            release(&served).save("a.bin", &path).unwrap();
            assert_eq!(fs::read(&path).unwrap(), b"new");
        }
        let asked = served.asked_for();
        assert_eq!(asked.iter().filter(|name| *name == "a.bin").count(), 1);

        // One from another version is replaced.
        fs::write(&path, "old").unwrap();
        release(&served).save("a.bin", &path).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
    }

    #[test]
    fn a_changed_file_is_not_kept() {
        let served = testing::Release::new("2.0.0", &[("a.bin", b"new"), (PROGRAM, b"zip")]);
        served.replace("a.bin", b"bad");
        served.replace(PROGRAM, &archive("a/tuxsculpt"));
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.bin");
        let problem = release(&served).save("a.bin", &path).unwrap_err();
        assert_eq!(problem.code, "wrong_signature");
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 0);
        let problem = release(&served).program(ARM).unwrap_err();
        assert_eq!(problem.code, "wrong_signature");
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn a_full_disk_is_not_a_failed_download() {
        let served = testing::Release::new("2.0.0", &[("a.bin", b"new")]);
        let folder = tempfile::tempdir().unwrap();
        // Writing to it always fails, as on a full disk.
        std::os::unix::fs::symlink("/dev/full", folder.path().join("a.new")).unwrap();
        let path = folder.path().join("a.bin");
        let problem = release(&served).save("a.bin", &path).unwrap_err();
        assert_eq!(problem.code, "folder_not_usable");
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 0);
    }

    #[test]
    fn only_a_list_that_this_release_signed_counts() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.bin");
        let files = [("a.bin", &b"new"[..])];
        let served = testing::Release::new("2.0.0", &files);
        let other = testing::Release::new("2.0.0", &files);
        let older = testing::Release::new("1.9.0", &files);
        let changed = testing::Release::new("2.0.0", &files);
        changed.replace(LIST, b"00  a.bin\n");
        let broken = testing::Release::new("2.0.0", &files);
        broken.replace(SIGNATURE, b"nothing");
        let releases = [
            Release {
                key: other.key.clone(),
                ..release(&served)
            },
            release(&older),
            release(&changed),
            release(&broken),
        ];
        for release in releases {
            let problem = release.save("a.bin", &path).unwrap_err();
            assert_eq!(problem.code, "wrong_signature");
        }
        for served in [served, older, changed, broken] {
            assert!(!served.asked_for().contains(&"a.bin".to_owned()));
        }
        assert!(!path.exists());
    }

    #[test]
    fn what_a_release_does_not_have_fails() {
        let served = testing::Release::new("2.0.0", &[("a.bin", b"new")]);
        let problem = release(&served).program(ARM).unwrap_err();
        assert_eq!(problem.code, "download_failed");

        let unreleased = Release {
            key: String::new(),
            ..release(&served)
        };
        let problem = unreleased.program(ARM).unwrap_err();
        assert_eq!(problem.code, "no_release");
    }

    #[test]
    fn the_program_comes_out_of_its_archive() {
        let file = archive("tuxsculpt-aarch64-unknown-linux-musl/tuxsculpt");
        let served = testing::Release::new("2.0.0", &[(PROGRAM, &file)]);
        assert_eq!(release(&served).program(ARM).unwrap(), b"program");
        let served = testing::Release::new("2.0.0", &[(PROGRAM, &archive("a/other"))]);
        let problem = release(&served).program(ARM).unwrap_err();
        assert_eq!(problem.code, "download_failed");
    }

    #[test]
    fn windows_gets_its_program_from_a_zip_file() {
        let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, bytes) in [("README.md", &b"text"[..]), ("tuxsculpt.exe", b"program")] {
            let options = zip::write::SimpleFileOptions::default();
            archive.start_file(name, options).unwrap();
            archive.write_all(bytes).unwrap();
        }
        let file = archive.finish().unwrap().into_inner();
        let name = "tuxsculpt-x86_64-pc-windows-msvc.zip";
        let served = testing::Release::new("2.0.0", &[(name, &file)]);
        let program = release(&served).program("x86_64-pc-windows-msvc");
        assert_eq!(program.unwrap(), b"program");
    }

    #[test]
    fn the_newest_version_is_the_signed_one() {
        let served = testing::Release::new("3.1.0", &[]);
        let latest = |served: &testing::Release| release(served).signed_version();
        assert_eq!(latest(&served).unwrap().version(), "3.1.0");
        served.replace(LIST, b"changed");
        let unnamed = Release {
            version: NEWEST.to_owned(),
            ..release(&served)
        };
        let problem = unnamed.signed_version().err().unwrap();
        assert_eq!(problem.code, "wrong_signature");
        assert!(problem.message.contains("the newest tuxsculpt"));
    }

    #[test]
    fn real_downloads_need_https() {
        let real = Release::this_one("--file");
        assert!(real.https_only && real.address.starts_with("https://"));
        let served = testing::Release::new("2.0.0", &[("a.bin", b"new")]);
        let release = Release {
            https_only: true,
            ..release(&served)
        };
        assert_eq!(release.hash("a.bin").unwrap_err().code, "download_failed");
        assert_eq!(served.asked_for(), [] as [&str; 0]);
    }
}
