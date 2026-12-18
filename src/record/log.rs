//! Writes what `tuxsculpt` does to files and to standard error, without secrets.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
};

use tracing::Level;
use tracing_subscriber::{
    Layer as _, filter::Targets, fmt, layer::SubscriberExt as _, util::SubscriberInitExt as _,
};

use super::secret;

pub(crate) const FILE_NAME: &str = "tuxsculpt.log";

static FILES: Mutex<Files> = Mutex::new(Files(Vec::new()));

/// Starts the log. Only messages from `tuxsculpt` itself are included. Files are added later.
pub(crate) fn start(print: bool) {
    let console = print.then(|| {
        fmt::layer()
            .with_ansi(false)
            .with_target(false)
            .with_writer(|| WithoutSecrets(io::stderr()))
    });
    let files = fmt::layer()
        .json()
        .flatten_event(true)
        .with_target(false)
        .with_writer(|| WithoutSecrets(SharedFiles));
    let only_ours = || Targets::new().with_target(env!("CARGO_CRATE_NAME"), Level::DEBUG);
    // Only fails when a log was already started, which then keeps working.
    let _ = tracing_subscriber::registry()
        .with(console.with_filter(only_ours()))
        .with(files.with_filter(only_ours()))
        .try_init();
}

/// Writes the log to a file in `folder` too, from now on. The file starts with everything that's in
/// the first file.
#[cfg(target_os = "linux")]
pub(crate) fn add_folder(folder: &Path) -> io::Result<()> {
    files().add(folder)
}

/// Stops writing to the file in `folder`, so that its disk can be unmounted.
#[cfg(target_os = "linux")]
pub(crate) fn remove_folder(folder: &Path) {
    files().0.retain(|(kept, _)| kept != folder);
}

/// Returns the folders with a log file.
pub(super) fn folders() -> Vec<PathBuf> {
    files().0.iter().map(|(folder, _)| folder.clone()).collect()
}

fn files() -> MutexGuard<'static, Files> {
    FILES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Open log files by folder.
struct Files(Vec<(PathBuf, File)>);

impl Files {
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn add(&mut self, folder: &Path) -> io::Result<()> {
        let path = folder.join(FILE_NAME);
        let mut options = OpenOptions::new();
        options.append(true).create(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&path)?;
        if let Some((first, _)) = self.0.first() {
            file.set_len(0)?;
            file.write_all(&fs::read(first.join(FILE_NAME))?)?;
        }
        self.0.push((folder.to_owned(), file));
        Ok(())
    }

    /// Writes to every file. Stops using one that fails, because a full disk mustn't stop an
    /// install. Returns the folders of those.
    fn write(&mut self, message: &[u8]) -> Vec<PathBuf> {
        let mut failed = Vec::new();
        self.0.retain_mut(|(folder, file)| {
            let works = file.write_all(message).is_ok();
            if !works {
                failed.push(folder.clone());
            }
            works
        });
        failed
    }
}

struct SharedFiles;

impl Write for SharedFiles {
    fn write(&mut self, message: &[u8]) -> io::Result<usize> {
        for folder in files().write(message) {
            // Nothing else can be done when standard error is closed.
            let _ = writeln!(
                io::stderr(),
                "Couldn't write to the log in {}. The install continues without it.",
                folder.display()
            );
        }
        Ok(message.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Removes secrets from each message before writing it. Every write has to be a whole message,
/// which `tracing` does.
struct WithoutSecrets<W>(W);

impl<W: Write> Write for WithoutSecrets<W> {
    fn write(&mut self, message: &[u8]) -> io::Result<usize> {
        let text = secret::hide(&String::from_utf8_lossy(message));
        self.0.write_all(text.as_bytes())?;
        Ok(message.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_later_file_has_everything_from_the_start() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let mut files = Files(Vec::new());
        files.add(first.path()).unwrap();
        files.write(b"one\n");
        files.add(second.path()).unwrap();
        files.write(b"two\n");
        for folder in [&first, &second] {
            let text = fs::read_to_string(folder.path().join(FILE_NAME)).unwrap();
            assert_eq!(text, "one\ntwo\n");
        }
    }

    /// Every write to `/dev/full` fails, like on a full disk.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_full_disk_is_reported_once() {
        let full = OpenOptions::new().write(true).open("/dev/full").unwrap();
        let mut files = Files(vec![(PathBuf::from("/full"), full)]);
        assert_eq!(files.write(b"one\n"), [PathBuf::from("/full")]);
        assert_eq!(files.write(b"two\n").len(), 0);
    }
}
