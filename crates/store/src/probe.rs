//! The start-up probe: the commit's file operations on a file of its own,
//! before a session writes anything it cares about
//! (docs/06-session-journal.md, "The protocol").
//!
//! It cannot detect every unsuitable volume.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use postvorta_model::SessionId;

use crate::fs::FileSystem;

/// Why the session must not start.
#[derive(Debug)]
pub struct ProbeError {
    /// The operation that failed.
    pub doing: &'static str,
    pub error: io::Error,
    /// The probe's own file, if it could not be removed.
    pub left: Option<PathBuf>,
    /// A file already there under one of the probe's names, as an earlier
    /// probe that was stopped would have left it.
    pub stale: Option<PathBuf>,
}

impl fmt::Display for ProbeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the data root failed the start-up probe: {} failed: {}",
            self.doing, self.error
        )?;
        match &self.left {
            Some(path) => write!(f, "; {} was left", path.display())?,
            None => {}
        }
        match &self.stale {
            Some(path) => write!(
                f,
                "; {} is named for this session's probe and is most likely left by a probe \
                 that was stopped; it holds nothing the session needs, so remove it and open again",
                path.display()
            ),
            None => Ok(()),
        }
    }
}

impl std::error::Error for ProbeError {}

/// Creates, syncs, renames without replacing and syncs the directory, then
/// removes the file. `session` makes the names. It removes only a file it has
/// created, and it blocks.
pub fn probe(
    files: &dyn FileSystem,
    directory: &Path,
    session: SessionId,
) -> Result<(), ProbeError> {
    let temporary = directory.join(format!(".probe-{session}.part"));
    let renamed = directory.join(format!(".probe-{session}"));
    let failed = |doing, error, left| ProbeError {
        doing,
        error,
        left,
        stale: None,
    };
    // An existing file under the probe's name is reported, never replaced.
    let stale = |mut error: ProbeError, ours: &Path| {
        if error.error.kind() == io::ErrorKind::AlreadyExists {
            error.stale = Some(ours.to_owned());
        }
        error
    };
    // The failure to report, after trying to remove the file at `ours`.
    let after = |doing, error, ours: &Path| {
        let left = files.remove_file(ours).err().map(|_| ours.to_owned());
        failed(doing, error, left)
    };

    let mut file = files
        .create_frame(&temporary)
        .map_err(|error| stale(failed("creating a file", error, None), &temporary))?;
    let synced = file.sync();
    drop(file);
    synced.map_err(|error| after("syncing a file", error, &temporary))?;
    files.rename_new(&temporary, &renamed).map_err(|error| {
        stale(
            after("renaming without replacing", error, &temporary),
            &renamed,
        )
    })?;
    files
        .sync_dir(directory)
        .map_err(|error| after("syncing the directory", error, &renamed))?;
    files
        .remove_file(&renamed)
        .map_err(|error| failed("removing the probe file", error, Some(renamed.clone())))
}
