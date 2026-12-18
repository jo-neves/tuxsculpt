//! Saves the details when `tuxsculpt` crashes, so that the user can report it.

use std::{
    backtrace::Backtrace,
    io::{self, Write as _},
    panic::{self, AssertUnwindSafe, PanicHookInfo},
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
    thread,
};

use jiff::Timestamp;

use super::{log, secret};

/// The first crash. Later ones are usually caused by it.
static CRASH: Mutex<Option<Crash>> = Mutex::new(None);

/// What the name of every crash file starts with.
pub(crate) const FILE_PREFIX: &str = "tuxsculpt-crash-";

/// What `tuxsculpt` is doing.
static STEP: Mutex<String> = Mutex::new(String::new());

/// Remembers what `tuxsculpt` is doing, for the crash file.
#[cfg(target_os = "linux")]
pub(crate) fn set_step(step: &str) {
    step.clone_into(&mut STEP.lock().unwrap_or_else(PoisonError::into_inner));
}

/// What's known about a crash, without secrets.
#[derive(Debug, Clone)]
pub(crate) struct Crash {
    /// The whole text of the crash file.
    pub(crate) details: String,
    /// Where it was saved, unless that failed.
    pub(crate) file: Option<PathBuf>,
}

/// Runs `work`. When it crashes, returns the details instead of printing them.
pub(crate) fn catch<T>(work: impl FnOnce() -> T) -> Result<T, Crash> {
    panic::set_hook(Box::new(record));
    // Nothing that `work` changed is used after a crash.
    panic::catch_unwind(AssertUnwindSafe(work)).map_err(|_| {
        let crash = CRASH.lock().unwrap_or_else(PoisonError::into_inner).take();
        crash.unwrap_or_else(|| Crash {
            details: "No details were recorded.\n".to_owned(),
            file: None,
        })
    })
}

fn record(info: &PanicHookInfo) {
    let details = secret::hide(&describe(info));
    let mut crash = CRASH.lock().unwrap_or_else(PoisonError::into_inner);
    if crash.is_none() {
        tracing::error!(details, "Crashed");
        let file = save(&details);
        *crash = Some(Crash { details, file });
    }
}

fn describe(info: &PanicHookInfo) -> String {
    format!(
        "tuxsculpt {} crashed on {} {}.\n\
         Time: {}\n\
         Message: {}\n\
         Place: {}\n\
         Thread: {}\n\
         Step: {}\n\n\
         {}\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        Timestamp::now(),
        info.payload_as_str().unwrap_or("None"),
        info.location()
            .map_or_else(|| "Unknown".to_owned(), ToString::to_string),
        thread::current().name().unwrap_or("Unnamed"),
        STEP.lock().unwrap_or_else(PoisonError::into_inner),
        Backtrace::force_capture(),
    )
}

/// Saves the details next to every log, or in the temporary folder when there's none. Returns the
/// first file.
fn save(details: &str) -> Option<PathBuf> {
    let saved: Vec<_> = log::folders()
        .iter()
        .filter_map(|folder| save_in(folder, details).ok())
        .collect();
    let in_temporary_folder = || save_in(&std::env::temp_dir(), details).ok();
    saved.into_iter().next().or_else(in_temporary_folder)
}

/// Saves the details to a new file that only this user can read.
fn save_in(folder: &Path, details: &str) -> io::Result<PathBuf> {
    let mut file = tempfile::Builder::new()
        .prefix(FILE_PREFIX)
        .suffix(".txt")
        .tempfile_in(folder)?;
    file.write_all(details.as_bytes())?;
    let (_, path) = file.keep().map_err(|error| error.error)?;
    Ok(path)
}
