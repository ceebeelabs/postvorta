//! The file operations the journal, the frame commit and reconcile use, behind
//! a trait, so that a test can return an error at each step (docs/06-session-journal.md, "How tests stop
//! the core on each side of the commit").

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

use rustix::fs::{CWD, RenameFlags, renameat_with};

pub trait FileSystem: Send + Sync {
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
}

/// One name in a directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    pub name: String,
    pub directory: bool,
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
                Ok(Listed {
                    name: entry.file_name().to_string_lossy().into_owned(),
                    directory: entry.file_type()?.is_dir(),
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
