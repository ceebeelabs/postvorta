//! Watches the file operations on the data root while a session is opened or a
//! decision on it is recorded, and gives that up when one of them does not
//! return, as on a hung disk (ADR 0093).
//!
//! The limit is on one operation, not on the whole work: a session with many
//! frames, on a disk that answers, takes as long as it takes.
//!
//! The watch stays around the session's journal and frame files for as long as
//! the session is open. Only [`Watch::bounded`] gives up, so once the opening
//! has ended it can no longer do so: no later operation is timed out or
//! refused. The core only looks at it from then on, to alert the operator
//! while an operation has not returned (ADR 0097). Each one still pays for
//! being watched: the watch's lock taken twice (not held while the disk is
//! waited for), one reading of the clock, an entry put in a map and taken out,
//! and a call through the wrapper.

use std::collections::BTreeMap;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use postvorta_store::fs::{FileSystem, FrameFile, Listed, StoreFile};
use postvorta_store::{DataLock, LockError};
use tokio::time::sleep;

/// What is done around each file operation.
pub(crate) trait Around: Clone + Send + Sync + 'static {
    /// Held until the operation returns.
    type Guard;

    /// Called before the operation `name`. An error stands for the
    /// operation's, which is then not made.
    fn before(&self, name: &'static str) -> io::Result<Self::Guard>;
}

/// A file system, or a file of one, with `A` around each operation.
pub(crate) struct Wrapped<T, A> {
    pub(crate) inner: T,
    pub(crate) around: A,
}

/// The operations under way, and whether the work was given up.
#[derive(Default)]
struct Seen {
    under_way: BTreeMap<u64, Instant>,
    next: u64,
    given_up: bool,
}

/// Watches one opening or decision. Once given up, it makes no further
/// operation: the one that did not return may still finish.
#[derive(Clone, Default)]
pub(crate) struct Watch(Arc<Mutex<Seen>>);

pub(crate) struct UnderWay(Watch, u64);

impl Drop for UnderWay {
    fn drop(&mut self) {
        self.0.seen().under_way.remove(&self.1);
    }
}

impl Around for Watch {
    type Guard = UnderWay;

    fn before(&self, _: &'static str) -> io::Result<UnderWay> {
        let mut seen = self.seen();
        if seen.given_up {
            return Err(io::Error::other(
                "given up: the data root did not answer in time",
            ));
        }
        let id = seen.next;
        seen.next += 1;
        seen.under_way.insert(id, Instant::now());
        Ok(UnderWay(self.clone(), id))
    }
}

impl Watch {
    fn seen(&self) -> MutexGuard<'_, Seen> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `files`, watched.
    pub(crate) fn files(&self, files: Box<dyn FileSystem>) -> Box<dyn FileSystem> {
        Box::new(Wrapped {
            inner: files,
            around: self.clone(),
        })
    }

    /// Whether a watched operation has been under way for `limit`. It only
    /// looks: nothing is given up.
    pub(crate) fn unanswered(&self, limit: Duration) -> bool {
        let seen = self.seen();
        seen.under_way
            .values()
            .any(|began| began.elapsed() >= limit)
    }

    /// Waits for `work`, but no longer than until one watched operation has
    /// been under way for `limit`. The work is then dropped and no further
    /// operation is made.
    pub(crate) async fn bounded<T>(
        &self,
        limit: Duration,
        work: impl Future<Output = T>,
    ) -> Result<T, String> {
        tokio::select! {
            biased;
            done = work => Ok(done),
            () = self.stalled(limit) => Err(format!(
                "the data root did not answer within {} s",
                limit.as_secs()
            )),
        }
    }

    /// Returns, having given up, once an operation is `limit` old.
    async fn stalled(&self, limit: Duration) {
        loop {
            let wait = {
                let mut seen = self.seen();
                let age = seen.under_way.values().map(Instant::elapsed).max();
                let left = age.map(|age| limit.saturating_sub(age));
                if left == Some(Duration::ZERO) {
                    seen.given_up = true;
                    return;
                }
                left.map_or(limit / 10, |left| left.min(limit / 10))
            };
            sleep(wait).await;
        }
    }
}

impl<A: Around> FileSystem for Wrapped<Box<dyn FileSystem>, A> {
    fn lock(&self, root: &Path) -> Result<DataLock, LockError> {
        let _held = self
            .around
            .before("lock")
            .map_err(|error| LockError::Io(root.to_owned(), error))?;
        self.inner.lock(root)
    }

    fn create_dir(&self, path: &Path) -> io::Result<()> {
        let _held = self.around.before("create_dir")?;
        self.inner.create_dir(path)
    }

    fn create_new(&self, path: &Path) -> io::Result<Box<dyn StoreFile>> {
        let _held = self.around.before("create_new")?;
        Ok(Box::new(Wrapped {
            inner: self.inner.create_new(path)?,
            around: self.around.clone(),
        }))
    }

    fn open(&self, path: &Path) -> io::Result<Box<dyn StoreFile>> {
        let _held = self.around.before("open")?;
        Ok(Box::new(Wrapped {
            inner: self.inner.open(path)?,
            around: self.around.clone(),
        }))
    }

    fn sync_dir(&self, path: &Path) -> io::Result<()> {
        let _held = self.around.before("sync_dir")?;
        self.inner.sync_dir(path)
    }

    fn create_frame(&self, path: &Path) -> io::Result<Box<dyn FrameFile>> {
        let _held = self.around.before("create_frame")?;
        Ok(Box::new(Wrapped {
            inner: self.inner.create_frame(path)?,
            around: self.around.clone(),
        }))
    }

    fn open_read(&self, path: &Path) -> io::Result<Box<dyn Read + Send>> {
        let _held = self.around.before("open_read")?;
        Ok(Box::new(Wrapped {
            inner: self.inner.open_read(path)?,
            around: self.around.clone(),
        }))
    }

    fn rename_new(&self, from: &Path, to: &Path) -> io::Result<()> {
        let _held = self.around.before("rename_new")?;
        self.inner.rename_new(from, to)
    }

    fn list(&self, directory: &Path) -> io::Result<Vec<Listed>> {
        let _held = self.around.before("list")?;
        self.inner.list(directory)
    }

    fn length(&self, path: &Path) -> io::Result<Option<u64>> {
        let _held = self.around.before("length")?;
        self.inner.length(path)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        let _held = self.around.before("remove_file")?;
        self.inner.remove_file(path)
    }

    fn free_bytes(&self, path: &Path) -> io::Result<u64> {
        let _held = self.around.before("free_bytes")?;
        self.inner.free_bytes(path)
    }
}

impl<A: Around> StoreFile for Wrapped<Box<dyn StoreFile>, A> {
    fn read_all(&mut self) -> io::Result<Vec<u8>> {
        let _held = self.around.before("read_all")?;
        self.inner.read_all()
    }

    fn append(&mut self, bytes: &[u8]) -> io::Result<()> {
        let _held = self.around.before("append")?;
        self.inner.append(bytes)
    }

    fn truncate(&mut self, length: u64) -> io::Result<()> {
        let _held = self.around.before("truncate")?;
        self.inner.truncate(length)
    }

    fn sync(&mut self) -> io::Result<()> {
        let _held = self.around.before("sync")?;
        self.inner.sync()
    }
}

impl<A: Around> FrameFile for Wrapped<Box<dyn FrameFile>, A> {
    fn sync(&mut self) -> io::Result<()> {
        let _held = self.around.before("sync_frame")?;
        self.inner.sync()
    }
}

impl<A: Around> Write for Wrapped<Box<dyn FrameFile>, A> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let _held = self.around.before("write")?;
        self.inner.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        let _held = self.around.before("flush")?;
        self.inner.flush()
    }
}

impl<A: Around> Seek for Wrapped<Box<dyn FrameFile>, A> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let _held = self.around.before("seek")?;
        self.inner.seek(to)
    }
}

impl<A: Around> Read for Wrapped<Box<dyn Read + Send>, A> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let _held = self.around.before("read")?;
        self.inner.read(bytes)
    }
}
