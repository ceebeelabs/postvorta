//! The instance lock: one core per user, so that two never command the same
//! equipment (ADR 0036). The data lock of `postvorta-store` is another: it
//! guards one data root.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::Path;

const NAME: &str = "instance.lock";

/// Held for as long as the value lives. The lock file itself stays on disk,
/// and the system releases the lock when the process ends, however it ends,
/// except that a program it was just starting holds it until that one runs.
#[derive(Debug)]
pub struct InstanceLock {
    file: File,
}

impl InstanceLock {
    /// Locks in `folder`, which must exist. `None` if another holds it. It
    /// does not wait.
    pub(crate) fn acquire(folder: &Path) -> io::Result<Option<Self>> {
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(folder.join(NAME))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { file })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error),
        }
    }
}

impl Drop for InstanceLock {
    /// Unlocks, and does not leave it to the close: a copy of the descriptor,
    /// such as a process being started holds for a moment, would keep the lock.
    fn drop(&mut self) {
        // If this fails, closing the file is what is left.
        let _ = self.file.unlock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropping_it_unlocks_while_a_copy_of_the_file_is_still_open() {
        let folder = std::env::temp_dir().join(format!("postvorta-lock-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let lock = InstanceLock::acquire(&folder).unwrap().unwrap();
        // What a process being started holds until it runs its program.
        let copy = lock.file.try_clone().unwrap();
        drop(lock);
        assert!(InstanceLock::acquire(&folder).unwrap().is_some());
        drop(copy);
        std::fs::remove_dir_all(folder).unwrap();
    }
}
