//! Makes sure only 1 `tuxsculpt` changes this computer at a time.

use std::{
    fs::{File, OpenOptions, TryLockError},
    io::{self, Read as _, Seek as _, Write as _},
    path::Path,
};

/// Held for as long as this value exists. The kernel also releases it when the process ends.
#[derive(Debug)]
pub(in crate::exec) struct Lock(
    #[expect(dead_code, reason = "closing the file releases the lock")] File,
);

/// Why the lock can't be taken.
#[derive(Debug)]
pub(in crate::exec) enum LockError {
    /// Another process has it, with this ID when it's known.
    Held(String),
    Io(io::Error),
}

impl Lock {
    /// Takes the lock at `path` without waiting.
    pub(in crate::exec) fn take(path: &Path) -> Result<Self, LockError> {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(LockError::Io)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                let mut holder = String::new();
                file.read_to_string(&mut holder).map_err(LockError::Io)?;
                return Err(LockError::Held(holder.trim().to_owned()));
            }
            Err(TryLockError::Error(error)) => return Err(LockError::Io(error)),
        }
        file.set_len(0)
            .and_then(|()| file.rewind())
            .and_then(|()| writeln!(file, "{}", std::process::id()))
            .map_err(LockError::Io)?;
        Ok(Self(file))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_one_holder_at_a_time() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("lock");
        let _lock = Lock::take(&path).unwrap();
        match Lock::take(&path) {
            Err(LockError::Held(holder)) => assert_eq!(holder, std::process::id().to_string()),
            other => panic!("{other:?}"),
        }
    }
}
