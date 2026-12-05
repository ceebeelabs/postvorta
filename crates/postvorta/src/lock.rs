//! The instance lock: one core per user, so that two never command the same
//! equipment (ADR 0036). The data lock of `postvorta-store` is another: it
//! guards one data root.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::Path;

const NAME: &str = "instance.lock";

/// Held for as long as the value lives. The lock file itself stays on disk,
/// and the system releases the lock when the process ends, however it ends.
#[derive(Debug)]
pub struct InstanceLock {
    _file: File,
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
            Ok(()) => Ok(Some(Self { _file: file })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(error)) => Err(error),
        }
    }
}
