//! A temporary data root, a way to wait for a future, and a file system that
//! fails or stalls where a test tells it to.

// Each test file uses only part of this.
#![allow(dead_code)]

pub mod delivery;
pub mod stop;

use std::fs;
use std::future::Future;
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};
use std::time::{Duration, UNIX_EPOCH};

use postvorta_model::{Degrees, FrameId, Hours, OfDate, SessionId, Settle, Step, UtcSecond};
use postvorta_store::DataLock;
use postvorta_store::fs::{Disk, FileSystem, FrameFile, Listed, StoreFile};
use postvorta_store::journal::{Environment, Journal, OpenError, Opened, SessionStart};

pub struct TempRoot(PathBuf);

impl TempRoot {
    pub fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "postvorta-journal-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// The data lock, once the last holder of an earlier journal has let go:
    /// that happens on a thread of its own.
    pub fn lock(&self) -> DataLock {
        lock_when_free(&self.0)
    }

    pub fn directory(&self) -> PathBuf {
        self.0.join(session().to_string())
    }

    pub fn journal(&self) -> PathBuf {
        self.directory().join("journal.jsonl")
    }

    pub fn bytes(&self) -> Vec<u8> {
        fs::read(self.journal()).unwrap()
    }

    /// Puts `bytes` in place as the session's journal.
    pub fn put(&self, bytes: &[u8]) {
        fs::create_dir_all(self.directory()).unwrap();
        fs::write(self.journal(), bytes).unwrap();
    }

    pub fn torn_copies(&self) -> usize {
        fs::read_dir(self.directory())
            .unwrap()
            .filter(|entry| {
                let name = entry.as_ref().unwrap().file_name();
                name.to_str().unwrap().starts_with("journal.torn-")
            })
            .count()
    }

    pub fn create(&self, environment: Environment) -> Result<Journal, OpenError> {
        let start = SessionStart {
            plan: serde_json::json!({"target": "Example target"}),
            frames: vec![frame(1), frame(2)],
        };
        Journal::create(self.lock(), environment, session(), "run-1".into(), start)
    }

    pub fn open(&self, environment: Environment) -> Result<Opened, OpenError> {
        Journal::open(self.lock(), environment, session(), "run-2".into())
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn session() -> SessionId {
    SessionId::new(UtcSecond::new(2026, 1, 2, 3, 4, 5).unwrap(), [0; 3])
}

pub fn frame(number: u32) -> FrameId {
    FrameId::new(session(), number)
}

pub fn dither() -> Step {
    Step::Dither {
        amount_pixels: 3.0,
        settle: Settle {
            pixels: 1.5,
            time_seconds: 10.0,
            timeout_seconds: 60.0,
        },
    }
}

pub fn target() -> OfDate {
    OfDate::new(Hours::new(1.25).unwrap(), Degrees::new(-2.5).unwrap()).unwrap()
}

/// A clock that starts at 2026-01-02T03:04:05Z and gains a second a reading.
pub fn clock() -> Box<dyn Fn() -> std::time::SystemTime + Send> {
    let seconds = AtomicU64::new(1_767_323_045);
    Box::new(move || UNIX_EPOCH + Duration::from_secs(seconds.fetch_add(1, Ordering::Relaxed)))
}

pub fn environment(files: impl FileSystem + 'static) -> Environment {
    Environment {
        files: Box::new(files),
        clock: clock(),
        ..Environment::default()
    }
}

pub fn disk() -> Environment {
    environment(Disk)
}

struct Unpark(Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

pub fn wait<F: Future>(future: F) -> F::Output {
    let waker = Waker::from(Arc::new(Unpark(thread::current())));
    let mut context = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(output) => return output,
            Poll::Pending => thread::park(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    CreateDir,
    CreateNew,
    Open,
    SyncDir,
    Read,
    Append,
    Truncate,
    Sync,
    CreateFrame,
    Write,
    Seek,
    OpenRead,
    Rename,
    List,
    Length,
    Remove,
    FreeSpace,
}

#[derive(Default)]
struct Script {
    /// Fail the call of this kind after letting this many through. Once.
    faults: Vec<(Op, u32)>,
    /// Fail the call after this many more, whatever its kind. Once.
    nth: Option<u32>,
    /// The kind of the call `nth` failed.
    failed: Option<Op>,
    /// Every call, in order.
    calls: Vec<Op>,
    /// The kind of every injected error; `StorageFull` when not set.
    kind: Option<ErrorKind>,
    /// What the volume reports as free, instead of what it does.
    free: Option<u64>,
    /// The next file sync says it started, then waits to be let go.
    stall: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
    /// As `stall`, for the sync of a frame's temporary file.
    frame_stall: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
}

/// The real disk, with faults. Clones share the script.
#[derive(Clone, Default)]
pub struct Faulty(Arc<Mutex<Script>>);

impl Faulty {
    pub fn fail(&self, op: Op, after: u32) {
        self.0.lock().unwrap().faults.push((op, after));
    }

    /// Returns what tells that the sync started and what lets it finish.
    pub fn stall_sync(&self) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (started, has_started) = mpsc::channel();
        let (release, released) = mpsc::channel();
        self.0.lock().unwrap().stall = Some((started, released));
        (has_started, release)
    }

    /// As [`Self::stall_sync`], for the next sync of a frame's temporary file.
    pub fn stall_frame_sync(&self) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (started, has_started) = mpsc::channel();
        let (release, released) = mpsc::channel();
        self.0.lock().unwrap().frame_stall = Some((started, released));
        (has_started, release)
    }

    pub fn unused_faults(&self) -> usize {
        self.0.lock().unwrap().faults.len()
    }

    /// Fails the call that comes after `after` more calls of any kind.
    pub fn fail_nth(&self, after: u32) {
        self.0.lock().unwrap().nth = Some(after);
    }

    /// The kind of the call that `fail_nth` failed, if it was reached.
    pub fn failed(&self) -> Option<Op> {
        self.0.lock().unwrap().failed
    }

    /// Makes every injected error one of this kind.
    pub fn with_kind(&self, kind: ErrorKind) {
        self.0.lock().unwrap().kind = Some(kind);
    }

    /// Makes the volume report this much as free.
    pub fn report_free(&self, bytes: u64) {
        self.0.lock().unwrap().free = Some(bytes);
    }

    /// How many calls of this kind were made.
    pub fn count(&self, op: Op) -> usize {
        let script = self.0.lock().unwrap();
        script.calls.iter().filter(|&&call| call == op).count()
    }

    fn check(&self, op: Op) -> io::Result<()> {
        let mut script = self.0.lock().unwrap();
        script.calls.push(op);
        let kind = script.kind.unwrap_or(ErrorKind::StorageFull);
        match script.nth {
            Some(0) => {
                script.nth = None;
                script.failed = Some(op);
                return Err(io::Error::new(kind, "injected"));
            }
            Some(left) => script.nth = Some(left - 1),
            None => {}
        }
        let Some(index) = script.faults.iter().position(|fault| fault.0 == op) else {
            return Ok(());
        };
        if script.faults[index].1 > 0 {
            script.faults[index].1 -= 1;
            return Ok(());
        }
        script.faults.remove(index);
        Err(io::Error::new(kind, "injected"))
    }

    fn wrap(&self, file: Box<dyn StoreFile>) -> Box<dyn StoreFile> {
        Box::new(FaultyFile {
            file,
            faults: self.clone(),
        })
    }
}

impl FileSystem for Faulty {
    fn create_dir(&self, path: &Path) -> io::Result<()> {
        self.check(Op::CreateDir)?;
        Disk.create_dir(path)
    }

    fn create_new(&self, path: &Path) -> io::Result<Box<dyn StoreFile>> {
        self.check(Op::CreateNew)?;
        Ok(self.wrap(Disk.create_new(path)?))
    }

    fn open(&self, path: &Path) -> io::Result<Box<dyn StoreFile>> {
        self.check(Op::Open)?;
        Ok(self.wrap(Disk.open(path)?))
    }

    fn sync_dir(&self, path: &Path) -> io::Result<()> {
        self.check(Op::SyncDir)?;
        Disk.sync_dir(path)
    }

    fn create_frame(&self, path: &Path) -> io::Result<Box<dyn FrameFile>> {
        self.check(Op::CreateFrame)?;
        Ok(Box::new(FaultyFrame {
            file: Disk.create_frame(path)?,
            faults: self.clone(),
        }))
    }

    fn open_read(&self, path: &Path) -> io::Result<Box<dyn Read + Send>> {
        self.check(Op::OpenRead)?;
        Ok(Box::new(FaultyRead {
            file: Disk.open_read(path)?,
            faults: self.clone(),
        }))
    }

    fn rename_new(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.check(Op::Rename)?;
        Disk.rename_new(from, to)
    }

    fn list(&self, directory: &Path) -> io::Result<Vec<Listed>> {
        self.check(Op::List)?;
        Disk.list(directory)
    }

    fn length(&self, path: &Path) -> io::Result<Option<u64>> {
        self.check(Op::Length)?;
        Disk.length(path)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        self.check(Op::Remove)?;
        Disk.remove_file(path)
    }

    fn free_bytes(&self, path: &Path) -> io::Result<u64> {
        self.check(Op::FreeSpace)?;
        match self.0.lock().unwrap().free {
            Some(bytes) => Ok(bytes),
            None => Disk.free_bytes(path),
        }
    }
}

struct FaultyFrame {
    file: Box<dyn FrameFile>,
    faults: Faulty,
}

impl Write for FaultyFrame {
    /// A failed write leaves half of the bytes behind, as a full disk can.
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if let Err(error) = self.faults.check(Op::Write) {
            self.file.write_all(&bytes[..bytes.len() / 2])?;
            return Err(error);
        }
        self.file.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl Seek for FaultyFrame {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.faults.check(Op::Seek)?;
        self.file.seek(to)
    }
}

impl FrameFile for FaultyFrame {
    fn sync(&mut self) -> io::Result<()> {
        let stall = self.faults.0.lock().unwrap().frame_stall.take();
        if let Some((started, released)) = stall {
            started.send(()).unwrap();
            released.recv().unwrap();
        }
        self.faults.check(Op::Sync)?;
        self.file.sync()
    }
}

struct FaultyRead {
    file: Box<dyn Read + Send>,
    faults: Faulty,
}

impl Read for FaultyRead {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.faults.check(Op::Read)?;
        self.file.read(buffer)
    }
}

struct FaultyFile {
    file: Box<dyn StoreFile>,
    faults: Faulty,
}

impl StoreFile for FaultyFile {
    fn read_all(&mut self) -> io::Result<Vec<u8>> {
        self.faults.check(Op::Read)?;
        self.file.read_all()
    }

    /// A failed append leaves half of the bytes behind, as a full disk can.
    fn append(&mut self, bytes: &[u8]) -> io::Result<()> {
        if let Err(error) = self.faults.check(Op::Append) {
            self.file.append(&bytes[..bytes.len() / 2])?;
            return Err(error);
        }
        self.file.append(bytes)
    }

    fn truncate(&mut self, length: u64) -> io::Result<()> {
        self.faults.check(Op::Truncate)?;
        self.file.truncate(length)
    }

    fn sync(&mut self) -> io::Result<()> {
        let stall = self.faults.0.lock().unwrap().stall.take();
        if let Some((started, released)) = stall {
            started.send(()).unwrap();
            released.recv().unwrap();
        }
        self.faults.check(Op::Sync)?;
        self.file.sync()
    }
}

/// [`DataLock::acquire`], tried again until the last holder of an earlier
/// journal has let go.
pub fn lock_when_free(root: &Path) -> DataLock {
    let limit = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        match DataLock::acquire(root) {
            Ok(lock) => return lock,
            Err(error) => assert!(std::time::Instant::now() < limit, "{error}"),
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}
