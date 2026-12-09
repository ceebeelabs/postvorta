//! The append-only session journal (ADR 0007; docs/06-session-journal.md,
//! "The journal").
//!
//! One writer thread appends and syncs one record at a time, in the order the
//! records were submitted. After an append or a sync fails it writes nothing
//! more: the session has stopped.

mod attempts;
mod format;
mod record;
pub(crate) mod reply;
mod time;

use std::fmt;
use std::future::Future;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use postvorta_model::{FrameId, Intent, IntentJournal, JournalError, SessionId};
use postvorta_model::{StepId, StepResult};
use serde_json::Value;

use crate::DataLock;
use crate::crash::{self, CrashPoint};
use crate::fs::{Disk, FileSystem, StoreFile};
use crate::probe::{ProbeError, probe};
use attempts::Attempts;

pub use format::Damage;
pub use record::*;
pub use reply::{Pending, Written};
pub use time::utc;

const FILE_NAME: &str = "journal.jsonl";

/// What the journal takes from outside.
pub struct Environment {
    pub files: Box<dyn FileSystem>,
    pub clock: Box<dyn Fn() -> SystemTime + Send>,
    /// Where the journal is counted among those a shutdown waits for.
    pub writers: Writers,
}

impl Default for Environment {
    /// The real disk and the system clock.
    fn default() -> Self {
        Self {
            files: Box::new(Disk),
            clock: Box::new(SystemTime::now),
            writers: Writers::default(),
        }
    }
}

/// The records that journals have been given and have not yet written, so that
/// a process that is about to end can wait for them. Clones share the count.
#[derive(Clone, Debug, Default)]
pub struct Writers(Arc<Mutex<Vec<Arc<AtomicUsize>>>>);

impl Writers {
    fn add(&self, journal: Arc<AtomicUsize>) {
        let mut journals = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        // A count held only here is of a journal that is gone, writer and all.
        journals.retain(|one| Arc::strong_count(one) > 1);
        journals.push(journal);
    }

    fn unwritten(&self) -> usize {
        let journals = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        journals.iter().map(|one| one.load(Ordering::SeqCst)).sum()
    }

    /// Blocks until every record submitted has been written or has failed,
    /// for `within` at most. Returns how many are still unwritten.
    pub fn wait(&self, within: Duration) -> usize {
        let from = Instant::now();
        loop {
            let left = self.unwritten();
            if left == 0 || from.elapsed() >= within {
                return left;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}

/// What `session_started` records.
pub struct SessionStart {
    pub plan: Value,
    /// Every planned frame's ID.
    pub frames: Vec<FrameId>,
}

/// An existing journal, opened.
pub struct Opened {
    pub journal: Journal,
    /// Every record, in order.
    pub records: Vec<Record>,
    /// Set when a torn append was repaired. The operator is to be told.
    pub repaired: Option<Repair>,
}

/// A torn append that was copied aside and cut off.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repair {
    pub copy: PathBuf,
    pub bytes: usize,
}

/// Why there is no journal to write to.
#[derive(Debug)]
pub enum OpenError {
    /// The session must not be continued, and no device command sent for it.
    /// The journal was not changed.
    Damaged {
        path: PathBuf,
        /// From 1.
        line: usize,
        damage: Damage,
    },
    /// Not one record was ever written, so the session never started.
    NeverStarted {
        path: PathBuf,
        repaired: Option<Repair>,
    },
    Io {
        path: PathBuf,
        error: io::Error,
    },
    /// The data root failed the start-up probe: the session does not start.
    Probe(ProbeError),
    /// The first record of a new journal could not be written.
    Write {
        path: PathBuf,
        error: JournalError,
    },
}

impl fmt::Display for OpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Damaged { path, line, damage } => write!(
                f,
                "{} is damaged at line {line}: {damage}. It was not changed",
                path.display()
            ),
            Self::NeverStarted { path, repaired } => {
                write!(
                    f,
                    "{} holds no record: the session never started",
                    path.display()
                )?;
                match repaired {
                    Some(repair) => write!(
                        f,
                        ". An unfinished record was moved to {}",
                        repair.copy.display()
                    ),
                    None => Ok(()),
                }
            }
            Self::Io { path, error } => write!(f, "{}: {error}", path.display()),
            Self::Probe(error) => error.fmt(f),
            Self::Write { path, error } => write!(f, "{}: {error}", path.display()),
        }
    }
}

impl std::error::Error for OpenError {}

fn at(path: &Path) -> impl FnOnce(io::Error) -> OpenError {
    let path = path.to_owned();
    move |error| OpenError::Io { path, error }
}

type Request = (Entry, reply::Reply<Result<(), JournalError>>);

fn written() -> (reply::Reply<Result<(), JournalError>>, Written) {
    reply::pair(|| Err(JournalError("the journal writer stopped".into())))
}

/// The journal of one session, held under the data lock.
pub struct Journal {
    requests: Option<mpsc::Sender<Request>>,
    writer: Option<JoinHandle<()>>,
    /// Set by [`Journal::drop_without_waiting`].
    left_to_writer: AtomicBool,
    /// Records submitted and not yet written.
    unwritten: Arc<AtomicUsize>,
    next_step: AtomicU64,
    session: SessionId,
    directory: PathBuf,
    /// What the records this run has written say of the attempts.
    attempts: Arc<Mutex<Attempts>>,
}

impl Journal {
    /// Probes the data root, makes `<data root>/<session>/journal.jsonl` and
    /// writes `session_started`. It fails if the session already has a
    /// journal.
    ///
    /// This and `open` block; call them off the async executor's threads.
    pub fn create(
        lock: DataLock,
        environment: Environment,
        session: SessionId,
        run: String,
        start: SessionStart,
    ) -> Result<Self, OpenError> {
        let Environment {
            files,
            clock,
            writers,
        } = environment;
        let directory = lock.root().join(session.to_string());
        let path = directory.join(FILE_NAME);
        // First, so that a refused session leaves no folder.
        probe(files.as_ref(), lock.root(), session).map_err(OpenError::Probe)?;
        match files.create_dir(&directory) {
            Err(error) if error.kind() != ErrorKind::AlreadyExists => {
                return Err(at(&directory)(error));
            }
            _ => {}
        }
        // Also when it was there: an earlier run may have stopped before this.
        files.sync_dir(lock.root()).map_err(at(lock.root()))?;
        let mut file = files.create_new(&path).map_err(at(&path))?;
        file.sync().map_err(at(&path))?;
        files.sync_dir(&directory).map_err(at(&directory))?;
        let mut writer = Writer {
            file,
            length: 0,
            next_seq: 1,
            run,
            clock,
            failed: None,
            attempts: Arc::default(),
            _lock: lock,
        };
        writer
            .write(Entry::SessionStarted {
                plan: start.plan,
                frames: start.frames,
            })
            .map_err(|error| OpenError::Write {
                path: path.clone(),
                error,
            })?;
        let journal = Self::start(writer, 1, session, directory).map_err(at(&path))?;
        writers.add(journal.unwritten.clone());
        Ok(journal)
    }

    /// Probes the data root as `create` does, then reads a session's journal,
    /// repairing a torn append and refusing any
    /// other invalid content. It sends and appends nothing: the caller
    /// records `run_started`.
    pub fn open(
        lock: DataLock,
        environment: Environment,
        session: SessionId,
        run: String,
    ) -> Result<Opened, OpenError> {
        let Environment {
            files,
            clock,
            writers,
        } = environment;
        let directory = lock.root().join(session.to_string());
        let path = directory.join(FILE_NAME);
        // First, so that a volume that stopped being usable changes nothing.
        probe(files.as_ref(), lock.root(), session).map_err(OpenError::Probe)?;
        let mut file = files.open(&path).map_err(at(&path))?;
        let bytes = file.read_all().map_err(at(&path))?;
        let parsed = format::parse(&bytes).map_err(|(line, damage)| OpenError::Damaged {
            path: path.clone(),
            line,
            damage,
        })?;
        let length = parsed.valid_length;
        let torn = &bytes[length..];
        let repaired = if torn.is_empty() {
            None
        } else {
            let copy = copy_aside(files.as_ref(), &directory, torn)?;
            file.truncate(length as u64).map_err(at(&path))?;
            Some(Repair {
                copy,
                bytes: torn.len(),
            })
        };
        // Records just read may be only in the cache, left by a run that
        // stopped before its sync. Make them durable before anyone acts.
        file.sync().map_err(at(&path))?;
        files.sync_dir(&directory).map_err(at(&directory))?;
        if parsed.records.is_empty() {
            return Err(OpenError::NeverStarted { path, repaired });
        }
        let last_step = parsed
            .records
            .iter()
            .filter_map(|record| match record.entry {
                Entry::StepIntent { step, .. } => Some(step),
                _ => None,
            })
            .max();
        let writer = Writer {
            file,
            length: length as u64,
            next_seq: parsed.records.len() as u64 + 1,
            run,
            clock,
            failed: None,
            attempts: Arc::default(),
            _lock: lock,
        };
        let next_step = last_step.map_or(1, |step| step.saturating_add(1));
        let journal = Self::start(writer, next_step, session, directory).map_err(at(&path))?;
        writers.add(journal.unwritten.clone());
        Ok(Opened {
            journal,
            records: parsed.records,
            repaired,
        })
    }

    fn start(
        mut writer: Writer,
        next_step: u64,
        session: SessionId,
        directory: PathBuf,
    ) -> io::Result<Self> {
        let (requests, received) = mpsc::channel::<Request>();
        let attempts = writer.attempts.clone();
        let unwritten = Arc::new(AtomicUsize::new(0));
        let left = unwritten.clone();
        let thread = thread::Builder::new()
            .name("journal".into())
            .spawn(move || {
                for (entry, reply) in received {
                    let written = writer.write(entry);
                    left.fetch_sub(1, Ordering::SeqCst);
                    reply.send(written);
                }
            })?;
        Ok(Self {
            requests: Some(requests),
            writer: Some(thread),
            left_to_writer: AtomicBool::new(false),
            unwritten,
            next_step: AtomicU64::new(next_step),
            session,
            directory,
            attempts,
        })
    }

    /// The latest attempt at `frame` among the records written and synced
    /// since this journal was created or opened, and how it ended, in the
    /// words [`reconcile`](crate::reconcile) uses. `None` if there is no such
    /// attempt, or it is saved. It reads memory only: no file is looked at, so
    /// what a restart finds on disk can say more.
    pub fn last_attempt(&self, frame: FrameId) -> Option<(u32, String)> {
        self.attempts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .last(frame)
    }

    /// Submits a record. It is written whether or not the result is awaited.
    ///
    /// `session_started` is written by `create`, `step_intent` through
    /// [`IntentJournal`], which numbers the steps, and `finding_accepted` by
    /// [`accept`](crate::reconcile::accept), which checks that there is such a
    /// finding; all three are refused here.
    pub fn append(&self, entry: Entry) -> Written {
        if matches!(
            entry,
            Entry::SessionStarted { .. } | Entry::StepIntent { .. } | Entry::FindingAccepted { .. }
        ) {
            let (reply, written) = written();
            reply.send(Err(JournalError(
                "this record type is not appended directly".into(),
            )));
            return written;
        }
        self.submit(entry)
    }

    pub fn session(&self) -> SessionId {
        self.session
    }

    /// The session directory, in the data root this journal holds the lock of.
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// From now on dropping the journal waits for nothing: the writer writes
    /// what was submitted and then releases the data lock by itself. For an
    /// owner whose thread must not stand still with a stalled disk. A process
    /// that ends before the writer does loses the unwritten records, as in a
    /// crash: [`Writers::wait`] is for before that.
    pub fn drop_without_waiting(&self) {
        self.left_to_writer.store(true, Ordering::SeqCst);
    }

    /// Whether dropping it waits for the writer.
    pub fn waits_on_drop(&self) -> bool {
        !self.left_to_writer.load(Ordering::SeqCst)
    }

    pub(crate) fn submit(&self, entry: Entry) -> Written {
        let (reply, written) = written();
        if let Some(requests) = &self.requests {
            self.unwritten.fetch_add(1, Ordering::SeqCst);
            // If the writer is gone, the reply is dropped, which answers.
            if requests.send((entry, reply)).is_err() {
                self.unwritten.fetch_sub(1, Ordering::SeqCst);
            }
        }
        written
    }
}

impl IntentJournal for Journal {
    fn step_intent(
        &self,
        intent: Intent,
    ) -> (
        StepId,
        impl Future<Output = Result<(), JournalError>> + Send,
    ) {
        self.intend(intent)
    }

    fn step_outcome(
        &self,
        step: StepId,
        result: StepResult,
        reported: &str,
    ) -> impl Future<Output = Result<(), JournalError>> + Send {
        self.ended(step, result, reported)
    }
}

impl Journal {
    fn intend(&self, intent: Intent) -> (StepId, Written) {
        let step = self.next_step.fetch_add(1, Ordering::Relaxed);
        let written = self.submit(Entry::StepIntent {
            step,
            command: intent.step.into(),
            command_id: intent.command_id,
            reason: intent.cutoff.then_some(Reason::Cutoff),
        });
        (StepId(step), written)
    }

    fn ended(&self, step: StepId, result: StepResult, reported: &str) -> Written {
        self.submit(Entry::StepOutcome {
            step: step.0,
            outcome: result.into(),
            reported: reported.to_owned(),
        })
    }
}

/// A session's journal as held by something that may outlive the session: the
/// mount's motion gate (ADR 0047). Once detached it records nothing and every
/// write fails, so the gate sends no command that needs a record. It is never
/// attached again.
pub struct Detachable(Mutex<Option<Arc<Journal>>>);

impl Detachable {
    pub fn new(journal: Arc<Journal>) -> Self {
        Self(Mutex::new(Some(journal)))
    }

    /// A journal that was never there, for a claim made with no session
    /// open: it records nothing and every write fails, as after
    /// [`Self::detach`].
    pub fn none() -> Self {
        Self(Mutex::new(None))
    }

    /// Lets go of the journal, and with it of the data root's lock once no one
    /// else holds it. The journal is returned so that the caller chooses where
    /// it is dropped, which waits for its writes.
    pub fn detach(&self) -> Option<Arc<Journal>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    fn no_session() -> Written {
        let (reply, written) = reply::pair(|| Err(JournalError("no session is open".into())));
        drop(reply);
        written
    }
}

impl IntentJournal for Detachable {
    fn step_intent(
        &self,
        intent: Intent,
    ) -> (
        StepId,
        impl Future<Output = Result<(), JournalError>> + Send,
    ) {
        match &*self.0.lock().unwrap_or_else(PoisonError::into_inner) {
            Some(journal) => journal.intend(intent),
            // No journal has this step, so the ID names nothing.
            None => (StepId(0), Self::no_session()),
        }
    }

    fn step_outcome(
        &self,
        step: StepId,
        result: StepResult,
        reported: &str,
    ) -> impl Future<Output = Result<(), JournalError>> + Send {
        match &*self.0.lock().unwrap_or_else(PoisonError::into_inner) {
            Some(journal) => journal.ended(step, result, reported),
            None => Self::no_session(),
        }
    }
}

impl Drop for Journal {
    /// Waits for the submitted records, then releases the data lock, unless
    /// [`Journal::drop_without_waiting`] was called.
    fn drop(&mut self) {
        self.requests = None;
        let waits = self.waits_on_drop();
        if let Some(writer) = self.writer.take()
            && waits
        {
            // A panic there has already answered every waiting caller.
            let _ = writer.join();
        }
    }
}

/// Saves a torn append as `journal.torn-<n>`, durably, replacing nothing.
fn copy_aside(files: &dyn FileSystem, directory: &Path, torn: &[u8]) -> Result<PathBuf, OpenError> {
    let mut number = 1_u32;
    let (path, mut file) = loop {
        let path = directory.join(format!("journal.torn-{number}"));
        match files.create_new(&path) {
            Ok(file) => break (path, file),
            Err(error) if error.kind() == ErrorKind::AlreadyExists && number < u32::MAX => {
                number += 1;
            }
            Err(error) => return Err(at(&path)(error)),
        }
    };
    file.append(torn).map_err(at(&path))?;
    file.sync().map_err(at(&path))?;
    files.sync_dir(directory).map_err(at(directory))?;
    Ok(path)
}

/// The records that a crash point stands next to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Marked {
    Exposure,
    Saved,
    Acceptance,
    Flip,
    Other,
}

/// Owned by the writer thread, lock included.
struct Writer {
    file: Box<dyn StoreFile>,
    /// Up to the end of the last record written and synced.
    length: u64,
    next_seq: u64,
    run: String,
    clock: Box<dyn Fn() -> SystemTime + Send>,
    failed: Option<String>,
    attempts: Arc<Mutex<Attempts>>,
    _lock: DataLock,
}

impl Writer {
    fn write(&mut self, mut entry: Entry) -> Result<(), JournalError> {
        entry.leave_out_outside_text();
        if let Some(first) = &self.failed {
            return Err(JournalError(format!("an earlier write failed: {first}")));
        }
        // A record refused here leaves the file untouched and the journal usable.
        let at = time::utc((self.clock)())
            .ok_or_else(|| JournalError("the clock reads an impossible time".into()))?;
        let marked = match &entry {
            Entry::StepIntent {
                command: RecordedStep::Exposure { .. },
                ..
            } => Marked::Exposure,
            Entry::StepIntent {
                command: RecordedStep::Flip { .. },
                ..
            } => Marked::Flip,
            Entry::FrameSaved { .. } => Marked::Saved,
            Entry::FindingAccepted { .. } => Marked::Acceptance,
            _ => Marked::Other,
        };
        let record = Record {
            seq: self.next_seq,
            at,
            run: self.run.clone(),
            entry,
        };
        let line = format::encode(&record)
            .ok_or_else(|| JournalError("the record could not be read back as written".into()))?;
        if marked == Marked::Exposure {
            crash::reached(CrashPoint::BeforeExposureIntent);
        }
        if marked == Marked::Acceptance {
            crash::reached(CrashPoint::BeforeAcceptance);
        }
        if marked == Marked::Saved {
            crash::reached_after(CrashPoint::MidSavedAppend, || {
                // The process is about to stop: there is no one to tell.
                let _ = self.file.append(&line[..line.len() / 2]);
            });
        }
        if let Err(error) = self.file.append(&line).and_then(|()| self.file.sync()) {
            let mut message = error.to_string();
            // The sync is not retried. If this fails too, the next `open`
            // judges what is left.
            if let Err(also) = self.file.truncate(self.length) {
                message = format!("{message}; removing the partial record failed: {also}");
            }
            self.failed = Some(message.clone());
            return Err(JournalError(message));
        }
        match marked {
            Marked::Exposure => crash::reached(CrashPoint::AfterExposureIntent),
            Marked::Saved => crash::reached(CrashPoint::AfterSaved),
            Marked::Acceptance => crash::reached(CrashPoint::AfterAcceptance),
            Marked::Flip => crash::reached(CrashPoint::AfterFlipIntent),
            Marked::Other => {}
        }
        self.length += line.len() as u64;
        self.next_seq += 1;
        self.attempts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .note(&record.entry);
        Ok(())
    }
}
