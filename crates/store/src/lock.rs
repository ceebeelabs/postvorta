//! The data lock: one core at a time uses a data root (ADR 0007).

use std::fmt;
use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};

const NAME: &str = "postvorta.lock";

/// Held for as long as the value lives. The lock file itself stays on disk.
#[derive(Debug)]
pub struct DataLock {
    root: PathBuf,
    _file: File,
}

impl DataLock {
    /// Locks the data root, which must exist. It does not wait.
    pub fn acquire(root: &Path) -> Result<Self, LockError> {
        let path = root.join(NAME);
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|error| LockError::Io(path.clone(), error))?;
        match file.try_lock() {
            Ok(()) => Ok(Self {
                root: root.to_owned(),
                _file: file,
            }),
            Err(TryLockError::WouldBlock) => Err(LockError::Held(path)),
            Err(TryLockError::Error(error)) => Err(LockError::Io(path, error)),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
}

#[derive(Debug)]
pub enum LockError {
    /// Another writer holds the lock.
    Held(PathBuf),
    Io(PathBuf, io::Error),
}

impl fmt::Display for LockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Held(path) => write!(
                f,
                "the data is in use: another writer holds {}",
                path.display()
            ),
            Self::Io(path, error) => write!(f, "could not lock {}: {error}", path.display()),
        }
    }
}

impl std::error::Error for LockError {}
