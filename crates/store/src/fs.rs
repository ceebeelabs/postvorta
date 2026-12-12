//! The file operations the journal, the frame commit and reconcile use, behind
//! a trait, so that a test can return an error at each step (docs/06-session-journal.md, "How tests stop
//! the core on each side of the commit").

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

use rustix::fs::{CWD, RenameFlags, renameat_with};

use crate::{DataLock, LockError};

pub trait FileSystem: Send + Sync {
    /// Takes the data lock of `root` ([`DataLock::acquire`]). It is here so
    /// that a caller that watches the file operations sees this one too.
    fn lock(&self, root: &Path) -> Result<DataLock, LockError> {
        DataLock::acquire(root)
    }
    /// Creates one level. The error is `AlreadyExists` if it is there.
    fn create_dir(&self, path: &Path) -> io::Result<()>;
    /// Creates a file for reading and appending; never replaces one.
    fn create_new(&self, path: &Path) -> io::Result<Box<dyn StoreFile>>;
    /// Opens an existing file for reading and appending.
    fn open(&self, path: &Path) -> io::Result<Box<dyn StoreFile>>;
    /// Syncs a directory, so that the names in it are durable.
    fn sync_dir(&self, path: &Path) -> io::Result<()>;
    /// Creates a frame file for writing at any position; never replaces one.
    fn create_frame(&self, path: &Path) -> io::Result<Box<dyn FrameFile>>;
    /// Opens a file to read it back from the start.
    fn open_read(&self, path: &Path) -> io::Result<Box<dyn Read + Send>>;
    /// Gives `from` the name `to`. It never replaces: the error is
    /// `AlreadyExists` if `to` is there, and an error where the file system
    /// cannot promise that.
    fn rename_new(&self, from: &Path, to: &Path) -> io::Result<()>;
    /// What a directory holds, sorted by name. A link is not followed.
    fn list(&self, directory: &Path) -> io::Result<Vec<Listed>>;
    /// The length of the regular file at `path`, or `None` if nothing is
    /// there. Anything else there is an error.
    fn length(&self, path: &Path) -> io::Result<Option<u64>>;
    /// Removes a file. Only for one this process has just created and that
    /// was never committed (docs/06-session-journal.md, "Full disk").
    fn remove_file(&self, path: &Path) -> io::Result<()>;
    /// The bytes the volume holding `path` reports as available to this user.
    /// An error means it could not be established.
    fn free_bytes(&self, path: &Path) -> io::Result<u64>;
}

/// One name in a directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    pub name: String,
    pub directory: bool,
    /// A regular file: not a directory, a link or another kind of entry.
    pub file: bool,
}

pub trait FrameFile: Write + Seek + Send {
    /// As [`StoreFile::sync`].
    fn sync(&mut self) -> io::Result<()>;
}

pub trait StoreFile: Send {
    /// The whole file.
    fn read_all(&mut self) -> io::Result<Vec<u8>>;
    /// Writes at the end of the file. An error may leave part of `bytes`.
    fn append(&mut self, bytes: &[u8]) -> io::Result<()>;
    fn truncate(&mut self, length: u64) -> io::Result<()>;
    /// Returns once the content is durable. On macOS the standard library
    /// uses `F_FULLFSYNC` for this.
    fn sync(&mut self) -> io::Result<()>;
}

/// The real file system.
pub struct Disk;

impl FileSystem for Disk {
    fn create_dir(&self, path: &Path) -> io::Result<()> {
        fs::create_dir(path)
    }

    fn create_new(&self, path: &Path) -> io::Result<Box<dyn StoreFile>> {
        let file = OpenOptions::new()
            .read(true)
            .append(true)
            .create_new(true)
            .open(path)?;
        Ok(Box::new(file))
    }

    fn open(&self, path: &Path) -> io::Result<Box<dyn StoreFile>> {
        let file = OpenOptions::new().read(true).append(true).open(path)?;
        Ok(Box::new(file))
    }

    fn sync_dir(&self, path: &Path) -> io::Result<()> {
        File::open(path)?.sync_all()
    }

    fn create_frame(&self, path: &Path) -> io::Result<Box<dyn FrameFile>> {
        let file = OpenOptions::new().write(true).create_new(true).open(path)?;
        Ok(Box::new(file))
    }

    fn open_read(&self, path: &Path) -> io::Result<Box<dyn Read + Send>> {
        Ok(Box::new(File::open(path)?))
    }

    /// `renameatx_np` with `RENAME_EXCL` on macOS, `renameat2` with
    /// `RENAME_NOREPLACE` on Linux (ADR 0006).
    fn rename_new(&self, from: &Path, to: &Path) -> io::Result<()> {
        renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE)?;
        Ok(())
    }

    fn list(&self, directory: &Path) -> io::Result<Vec<Listed>> {
        let mut found = fs::read_dir(directory)?
            .map(|entry| {
                let entry = entry?;
                let kind = entry.file_type()?;
                Ok(Listed {
                    name: entry.file_name().to_string_lossy().into_owned(),
                    directory: kind.is_dir(),
                    file: kind.is_file(),
                })
            })
            .collect::<io::Result<Vec<_>>>()?;
        found.sort_by(|first, second| first.name.cmp(&second.name));
        Ok(found)
    }

    fn length(&self, path: &Path) -> io::Result<Option<u64>> {
        match fs::symlink_metadata(path) {
            Ok(found) if found.is_file() => Ok(Some(found.len())),
            Ok(_) => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "not a regular file",
            )),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        fs::remove_file(path)
    }

    /// `statfs` on macOS, whose `statvfs` counts blocks in 32 bits.
    #[cfg(target_vendor = "apple")]
    fn free_bytes(&self, path: &Path) -> io::Result<u64> {
        let volume = rustix::fs::statfs(path)?;
        available(volume.f_bavail, u64::from(volume.f_bsize))
    }

    #[cfg(not(target_vendor = "apple"))]
    fn free_bytes(&self, path: &Path) -> io::Result<u64> {
        let volume = rustix::fs::statvfs(path)?;
        available(volume.f_bavail, volume.f_frsize)
    }
}

/// Blocks times their size, refusing values that say nothing: macOS sets a
/// field it has no value for to -1 (statfs(2)).
fn available(blocks: u64, block_size: u64) -> io::Result<u64> {
    let undefined = block_size == 0
        || block_size == u64::from(u32::MAX)
        || block_size == u64::MAX
        || blocks == u64::MAX;
    blocks
        .checked_mul(block_size)
        .filter(|_| !undefined)
        .ok_or_else(|| io::Error::other("the volume reports no usable free-space figure"))
}

impl FrameFile for File {
    fn sync(&mut self) -> io::Result<()> {
        self.sync_all()
    }
}

impl StoreFile for File {
    fn read_all(&mut self) -> io::Result<Vec<u8>> {
        self.seek(SeekFrom::Start(0))?;
        let mut bytes = Vec::new();
        self.read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    fn append(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.write_all(bytes)
    }

    fn truncate(&mut self, length: u64) -> io::Result<()> {
        self.set_len(length)
    }

    fn sync(&mut self) -> io::Result<()> {
        self.sync_all()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_space_is_blocks_times_their_size() {
        assert_eq!(available(3, 4096).unwrap(), 12_288);
        assert_eq!(available(0, 4096).unwrap(), 0);
    }

    #[test]
    fn a_figure_that_says_nothing_is_refused() {
        let minus_one = u64::from(u32::MAX);
        for (blocks, size) in [
            (3, 0),
            (u64::MAX, 4096),
            (3, minus_one),
            (3, u64::MAX),
            (u64::MAX / 2, 4096),
        ] {
            assert!(available(blocks, size).is_err(), "{blocks} {size}");
        }
    }

    #[test]
    fn the_real_volume_answers_and_a_missing_path_does_not() {
        let here = std::env::temp_dir();
        assert!(Disk.free_bytes(&here).unwrap() > 0);
        assert!(
            Disk.free_bytes(&here.join("postvorta-no-such-folder"))
                .is_err()
        );
    }
}
