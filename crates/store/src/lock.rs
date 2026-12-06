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
    file: File,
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
                file,
            }),
            Err(TryLockError::WouldBlock) => Err(LockError::Held(path)),
            Err(TryLockError::Error(error)) => Err(LockError::Io(path, error)),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
}

impl Drop for DataLock {
    /// Unlocks, and does not leave it to the close: a copy of the descriptor,
    /// such as a process being started holds for a moment, would keep the lock.
    fn drop(&mut self) {
        // If this fails, closing the file is what is left.
        let _ = self.file.unlock();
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

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    // A process being started holds a copy of every descriptor until it runs
    // its program. Such a copy must not keep a dropped lock held.
    #[test]
    fn dropping_the_lock_releases_it_while_a_copy_is_open() {
        let root = std::env::temp_dir().join(format!("postvorta-lock-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let lock = DataLock::acquire(&root).unwrap();
        let copy = lock.file.try_clone().unwrap();
        assert!(matches!(DataLock::acquire(&root), Err(LockError::Held(_))));
        drop(lock);
        let again = DataLock::acquire(&root).map(drop);
        drop(copy);
        fs::remove_dir_all(&root).unwrap();
        again.unwrap();
    }
}
