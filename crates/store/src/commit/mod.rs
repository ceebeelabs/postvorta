//! The frame commit: steps 2 to 8 of docs/06-session-journal.md, "The
//! protocol" (ADR 0006, ADR 0019, ADR 0021). Step 1, the exposure's
//! `step_intent`, is the caller's, through the journal, before the exposure is
//! sent.
//!
//! A frame is saved only when [`Saved`] is returned, which is after
//! `frame_saved` is synced. Nothing here replaces a file. The one file removed
//! is a temporary file this attempt created and then failed to write or sync
//! (docs/06-session-journal.md, "Full disk").
//!
//! A storage error or a journal failure stops the session's frames: nothing
//! more is accepted or saved.
//!
//! A delivery whose header fails its checks but whose pixels can be read is
//! kept under `quarantine/` and never saved; an image no exposure waits for is
//! kept under `unclaimed/` by [`Unclaimed`] (docs/06-session-journal.md,
//! "Quarantined frames" and "Reconciling on restart").

mod file;
mod unclaimed;

use std::collections::HashSet;
use std::fmt;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use postvorta_fits::{Data, Expected, Header, HeaderReader, LengthError, Progress, ReadError};
use postvorta_fits::{Rejected, Salvage, Source, Text, WriteError, Writer};
use postvorta_model::{FrameId, FrameSink, JournalError, SinkError, live_only};

use crate::crash::{self, CrashPoint};
use crate::folders::{self, NameError, Unprepared};
use crate::fs::{FileSystem, FrameFile};
use crate::journal::reply::{self, Reply};
use crate::journal::{Busy, Durations, Entry, Held, Journal, Pending};
use file::Tally;
pub use unclaimed::{Notice, Unclaimed};

/// Kept free beyond [`FRAMES_ROOM`] frames. A policy margin, not a measurement.
const MARGIN: u64 = 1 << 30;
/// The frames the volume must have room for before an exposure.
const FRAMES_ROOM: u64 = 3;

// The failures after which the temporary file is only partly written, or not
// known to be.
const WRITING: &str = "writing the temporary file";
const SYNCING: &str = "syncing the temporary file";
const QUARANTINE: &str = "quarantine";

/// What one frame of this size takes: two header blocks, the most that is
/// held for rewriting, and the 16-bit data padded to whole blocks.
fn frame_length(width: u32, height: u32) -> u64 {
    let data = (u64::from(width) * u64::from(height)).saturating_mul(2);
    data.div_ceil(2880).saturating_add(2).saturating_mul(2880)
}

/// Commits the frames of one session. Every call blocks: use the frame thread,
/// never an async executor's (ADR 0030).
pub struct Frames {
    /// Let go of on a thread of its own, whoever drops the frames last.
    journal: Held,
    files: Box<dyn FileSystem>,
    /// The destination folders this run has made durable.
    prepared: Mutex<HashSet<PathBuf>>,
    /// A sync, another file operation or the journal failed. Nothing more is
    /// saved, and nothing is retried.
    stopped: AtomicBool,
    /// Whether free space is checked before an exposure.
    preflight: bool,
}

/// A frame that is saved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Saved {
    pub frame: FrameId,
    pub attempt: u32,
    /// Relative to the session directory.
    pub path: String,
    /// The operator's Stop was sent while it was exposed: it is saved, and
    /// for the operator to judge.
    pub stop_during_exposure: bool,
}

/// A frame that is not to be reported as saved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotSaved {
    pub cause: Cause,
    /// The file left behind for this attempt, relative to the session
    /// directory.
    pub kept: Option<String>,
    /// Set when this attempt had a partial file to remove. Boxed to keep the
    /// error small.
    pub removal: Option<Box<Removal>>,
    /// Set when this attempt was being quarantined for a header that failed
    /// its checks and something else cut it short: the checks that failed,
    /// which `cause` does not say. Not set when `cause` is
    /// [`Cause::Quarantined`], which carries them.
    /// Boxed to keep the error small.
    pub header_faults: Option<Box<Rejected>>,
    /// Set when `frame_not_saved` was due and could not be written.
    pub unrecorded: Option<JournalError>,
}

/// What became of a partial file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Removal {
    /// The path it had, relative to the session directory.
    Removed(String),
    /// It is still there, named in [`NotSaved::kept`]: why.
    Failed(String),
}

impl fmt::Display for Removal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Removed(path) => write!(f, "; the partial file {path} was removed"),
            Self::Failed(error) => write!(f, "; removing it failed: {error}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cause {
    /// The frame, the expected values and the session do not agree.
    Request,
    Name(NameError),
    /// An earlier storage failure stopped the session.
    Stopped,
    /// The volume has no room for three frames and the margin.
    NoRoom {
        needed: u64,
        available: u64,
    },
    /// The free space could not be established.
    FreeSpaceUnknown(String),
    /// The camera's side reported that the delivery failed.
    Delivery(String),
    /// The sink was dropped before the delivery ended.
    Abandoned,
    Unreadable(ReadError),
    /// The delivered header fails its checks.
    Rejected(Rejected),
    /// The delivered header fails its checks and its pixels are kept under
    /// `quarantine/`, with every value that failed left out.
    Quarantined(Rejected),
    Length(LengthError),
    /// The new header or file could not be built.
    Build(String),
    Io {
        /// What was being done.
        doing: &'static str,
        kind: ErrorKind,
        message: String,
    },
    /// The file read back is not what was written.
    ReadBack,
    Journal(JournalError),
}

impl fmt::Display for Cause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Request => f.write_str("the frame does not match the session or the request"),
            // It can quote a filter's name as the wheel's driver reports it.
            Self::Name(error) => {
                write!(
                    f,
                    "the frame's folder cannot be named: {}",
                    live_only(error)
                )
            }
            Self::Stopped => f.write_str("an earlier storage failure stopped the session"),
            Self::NoRoom { needed, available } => write!(
                f,
                "not enough free space: {available} bytes available, {needed} needed \
                 for three frames and 1 GiB"
            ),
            Self::FreeSpaceUnknown(error) => {
                write!(f, "the free space could not be established: {error}")
            }
            Self::Delivery(reason) => write!(f, "the delivery failed: {reason}"),
            Self::Abandoned => f.write_str("the delivery was abandoned"),
            Self::Unreadable(error) => error.fmt(f),
            Self::Rejected(rejected) => rejected.fmt(f),
            Self::Quarantined(rejected) => write!(
                f,
                "the delivered header fails its checks, and its pixels are quarantined \
                 without the values that failed: {rejected}"
            ),
            Self::Length(error) => error.fmt(f),
            Self::Build(error) => write!(f, "the file could not be built: {error}"),
            Self::Io { doing, message, .. } => write!(f, "{doing} failed: {message}"),
            Self::ReadBack => f.write_str("the file read back differs from what was written"),
            Self::Journal(error) => error.fmt(f),
        }
    }
}

impl fmt::Display for NotSaved {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "frame not saved: {}", self.cause)?;
        if let Some(kept) = &self.kept {
            write!(f, "; {kept} was kept")?;
        }
        if let Some(removal) = &self.removal {
            removal.fmt(f)?;
        }
        if let Some(faults) = &self.header_faults {
            write!(f, "{}", Also(faults))?;
        }
        if let Some(error) = &self.unrecorded {
            write!(f, "; this was not recorded: {error}")?;
        }
        Ok(())
    }
}

/// The header checks that failed, named after another cause.
struct Also<'a>(&'a Rejected);

impl fmt::Display for Also<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "; the delivered header also fails its checks, and its pixels were being \
             quarantined without the values that failed: {}",
            self.0
        )
    }
}

impl std::error::Error for NotSaved {}

/// Resolves when the commit of one attempt has ended.
pub type Commit = Pending<Result<Saved, NotSaved>>;

fn io_cause(doing: &'static str) -> impl FnOnce(io::Error) -> Cause {
    move |error| Cause::Io {
        doing,
        kind: error.kind(),
        message: error.to_string(),
    }
}

fn write_cause(error: WriteError) -> Cause {
    match error {
        WriteError::Io(error) => io_cause(WRITING)(error),
        other => Cause::Build(other.to_string()),
    }
}

fn refused(cause: Cause) -> NotSaved {
    NotSaved {
        cause,
        kept: None,
        removal: None,
        header_faults: None,
        unrecorded: None,
    }
}

fn milliseconds(since: Instant) -> u64 {
    u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX)
}

impl Frames {
    pub fn new(journal: Arc<Journal>, files: Box<dyn FileSystem>) -> Arc<Self> {
        Self::build(journal, files, true)
    }

    /// As [`Frames::new`], without the free-space preflight. Only for the
    /// bench harness, which has to fill a volume.
    pub fn without_preflight(journal: Arc<Journal>, files: Box<dyn FileSystem>) -> Arc<Self> {
        Self::build(journal, files, false)
    }

    fn build(journal: Arc<Journal>, files: Box<dyn FileSystem>, preflight: bool) -> Arc<Self> {
        Arc::new(Self {
            journal: Held::new(journal),
            files,
            prepared: Mutex::new(HashSet::new()),
            stopped: AtomicBool::new(false),
            preflight,
        })
    }

    /// The sink for one attempt at a frame, and the result of its commit. Make
    /// it before the exposure is sent: a refusal here means do not send it.
    /// It refuses unless the volume reports room for three frames of this size
    /// and 1 GiB.
    ///
    /// `attempt` must be one that has not been used for this frame; a file an
    /// earlier attempt left is never written over.
    pub fn receive(
        self: &Arc<Self>,
        frame: FrameId,
        attempt: u32,
        expected: Expected,
    ) -> Result<(Incoming, Commit), NotSaved> {
        self.running().map_err(refused)?;
        let named = |text: &Text, id: String| text.as_str() == id;
        if frame.session() != self.journal.session()
            || !named(&expected.frame_id, frame.to_string())
            || !named(&expected.session_id, frame.session().to_string())
        {
            return Err(refused(Cause::Request));
        }
        let folders =
            folders::destination(&expected).map_err(|error| refused(Cause::Name(error)))?;
        if self.preflight {
            self.room_for(expected.width, expected.height)
                .map_err(refused)?;
        }
        let (reply, commit) = reply::pair(|| Err(refused(Cause::Abandoned)));
        let incoming = Incoming {
            attempt: Attempt {
                frames: self.clone(),
                frame,
                number: attempt,
                expected,
                folders,
                kept: None,
                intended: false,
                quarantining: None,
                stopped: None,
            },
            state: State::Waiting,
            reply: Some(reply),
            busy: None,
        };
        Ok((incoming, commit))
    }

    /// The preflight. The figure is advisory: other programs share the volume.
    fn room_for(&self, width: u32, height: u32) -> Result<(), Cause> {
        let available = self
            .files
            .free_bytes(self.journal.directory())
            .map_err(|error| Cause::FreeSpaceUnknown(error.to_string()))?;
        let needed = frame_length(width, height)
            .saturating_mul(FRAMES_ROOM)
            .saturating_add(MARGIN);
        if available < needed {
            return Err(Cause::NoRoom { needed, available });
        }
        Ok(())
    }

    /// Refuses once the session's frames have stopped.
    fn running(&self) -> Result<(), Cause> {
        if self.stopped.load(Ordering::SeqCst) {
            Err(Cause::Stopped)
        } else {
            Ok(())
        }
    }

    /// A sync, after whose failure nothing more is saved.
    fn synced(&self, doing: &'static str, result: io::Result<()>) -> Result<(), Cause> {
        result.map_err(|error| {
            self.stopped.store(true, Ordering::SeqCst);
            io_cause(doing)(error)
        })
    }

    /// Makes the missing levels and syncs the parent of every level up to the
    /// data root, the first time this run uses the folder.
    fn prepare(&self, folders: &[String]) -> Result<PathBuf, Cause> {
        let session = self.journal.directory();
        let mut destination = session.to_owned();
        destination.extend(folders);
        let mut prepared = self.prepared.lock().unwrap_or_else(PoisonError::into_inner);
        if !prepared.contains(&destination) {
            folders::make_durable(self.files.as_ref(), session, folders).map_err(|error| {
                match error {
                    Unprepared::Create(error) => io_cause("creating a folder")(error),
                    Unprepared::Sync(error) => {
                        self.stopped.store(true, Ordering::SeqCst);
                        io_cause("syncing a folder")(error)
                    }
                }
            })?;
            prepared.insert(destination.clone());
        }
        Ok(destination)
    }

    fn record(&self, entry: Entry) -> Result<(), JournalError> {
        self.journal.append(entry).wait()
    }

    /// Removes the temporary file if writing or syncing it is what failed:
    /// the caller created it and never committed it. `kept` is only set once
    /// the caller has created the file, so no other file can be named here.
    fn remove_partial(&self, kept: &mut Option<String>, cause: &Cause) -> Option<Removal> {
        let partial = matches!(
            cause,
            Cause::Io {
                doing: WRITING | SYNCING,
                ..
            }
        );
        let path = kept.take_if(|_| partial)?;
        Some(
            match self
                .files
                .remove_file(&self.journal.directory().join(&path))
            {
                Ok(()) => Removal::Removed(path),
                Err(error) => {
                    *kept = Some(path);
                    Removal::Failed(error.to_string())
                }
            },
        )
    }

    /// A failure after which nothing more is saved. A name that is taken is a
    /// refusal to replace, not a failing volume.
    fn stopped_by(&self, cause: &Cause) {
        if matches!(cause, Cause::Io { kind, .. } if *kind != ErrorKind::AlreadyExists)
            || matches!(cause, Cause::Journal(_))
        {
            self.stopped.store(true, Ordering::SeqCst);
        }
    }

    /// Finishes a file that is kept but is not a frame, whole or not at all:
    /// the data must be complete, the file is synced, renamed to `named`
    /// without replacing anything, and its folder synced. `renamed` is called
    /// once the name is given; a stop at `point` comes right after it.
    fn set_aside(
        &self,
        writer: Writer<Tally<Box<dyn FrameFile>>>,
        data: Data,
        folder: &Path,
        (temporary, named): (&Path, &Path),
        point: Option<CrashPoint>,
        renamed: impl FnOnce(),
    ) -> Result<(), Cause> {
        self.running()?;
        data.finish().map_err(Cause::Length)?;
        let mut file = writer.finish().map_err(write_cause)?;
        self.synced(SYNCING, file.get_mut().sync())?;
        drop(file);
        self.files
            .rename_new(temporary, named)
            .map_err(io_cause("renaming the kept file"))?;
        renamed();
        if let Some(point) = point {
            crash::reached(point);
        }
        self.synced("syncing the folder", self.files.sync_dir(folder))
    }
}

/// What one attempt is, and what it has left behind.
struct Attempt {
    frames: Arc<Frames>,
    frame: FrameId,
    number: u32,
    expected: Expected,
    folders: Vec<String>,
    /// The file on disk for this attempt, relative to the session directory.
    kept: Option<String>,
    /// `commit_intent` was submitted: restart decides what the files mean.
    intended: bool,
    /// The checks the delivered header failed, once the pixels are being
    /// quarantined. Kept here so that a failure after that does not lose them.
    quarantining: Option<Rejected>,
    /// Whether Stop was sent while the exposure was under way, asked when
    /// `commit_intent` is written.
    stopped: Option<Box<dyn Fn() -> bool + Send>>,
}

/// The temporary file while the data arrives.
struct Part {
    writer: Writer<Tally<Box<dyn FrameFile>>>,
    contents: Contents,
    data: Data,
    folder: PathBuf,
    started: Instant,
    durations: Durations,
}

/// What the file is for.
enum Contents {
    /// A frame, to be validated and committed. Its header is the one the file
    /// was written with.
    Frame(Box<Header>),
    /// Pixels kept under `quarantine/`: the checks that failed.
    Quarantine(Rejected),
    /// An image no exposure waited for.
    Unclaimed,
}

enum State {
    /// `begin` has not been called.
    Waiting,
    Header(HeaderReader),
    Data(Box<Part>),
    /// The delivery ended, one way or another.
    Over,
}

/// The sink of one attempt (ADR 0005). The delivered header stays in memory;
/// only the rebuilt file reaches the disk.
///
/// Its calls block: `finish` returns after the whole commit, and `Ok` from it
/// means the frame is saved.
pub struct Incoming {
    attempt: Attempt,
    state: State,
    /// `None` once the commit's result is given.
    reply: Option<Reply<Result<Saved, NotSaved>>>,
    /// Held from the start of the delivery to the commit's result, so that a
    /// process that quits waits for the frame ([`Writers::quit`]).
    ///
    /// [`Writers::quit`]: crate::journal::Writers::quit
    busy: Option<Busy>,
}

impl Incoming {
    /// `stopped` is asked once, when the whole image is on disk and before
    /// `commit_intent`: if it holds, the frame is committed with the mark that
    /// Stop was sent during its exposure ([`Saved::stop_during_exposure`]).
    pub fn mark_if_stopped(&mut self, stopped: impl Fn() -> bool + Send + 'static) {
        self.attempt.stopped = Some(Box::new(stopped));
    }

    /// Ends the attempt without a saved frame and answers the commit.
    fn give_up(&mut self, cause: Cause) -> SinkError {
        self.state = State::Over;
        let Some(reply) = self.reply.take() else {
            return SinkError("the delivery is already over".to_owned());
        };
        let frames = self.attempt.frames.clone();
        frames.stopped_by(&cause);
        let removal = self.attempt.remove_partial(&cause);
        let attempt = &self.attempt;
        let mut reason = cause.to_string();
        if let Some(removal) = &removal {
            reason.push_str(&removal.to_string());
        }
        // A quarantine that ends in the quarantine's own cause already says
        // which checks failed; any other end must not lose them.
        let header_faults = attempt
            .quarantining
            .clone()
            .filter(|_| !matches!(cause, Cause::Quarantined(_)))
            .map(Box::new);
        if let Some(faults) = &header_faults {
            reason.push_str(&Also(faults).to_string());
        }
        // After `commit_intent` nothing is added: a record that the frame was
        // not saved would contradict what restart may still finish.
        let unrecorded = if attempt.intended {
            None
        } else {
            attempt
                .frames
                .record(Entry::FrameNotSaved {
                    frame: attempt.frame,
                    attempt: attempt.number,
                    reason,
                    kept_path: attempt.kept.clone(),
                })
                .err()
        };
        if unrecorded.is_some() {
            frames.stopped.store(true, Ordering::SeqCst);
        }
        let not_saved = NotSaved {
            cause,
            kept: attempt.kept.clone(),
            removal: removal.map(Box::new),
            header_faults,
            unrecorded,
        };
        let error = SinkError(not_saved.to_string());
        reply.send(Err(not_saved));
        self.busy = None;
        error
    }

    /// Takes the next bytes in whatever state the delivery is.
    fn take(&mut self, bytes: &[u8]) -> Result<(), Cause> {
        match std::mem::replace(&mut self.state, State::Over) {
            State::Header(reader) => match reader.read(bytes).map_err(Cause::Unreadable)? {
                Progress::More(reader) => self.state = State::Header(reader),
                Progress::Header(delivered, rest) => {
                    let expected = &self.attempt.expected;
                    let mut part = match delivered.check(expected) {
                        Ok((header, data)) => self.attempt.create(header, data)?,
                        // The pixels may be kept; if they cannot be read,
                        // nothing is written.
                        Err(rejected) => match delivered.salvage(Source::Request(expected)) {
                            Ok(salvage) => self.attempt.create_quarantined(salvage)?,
                            Err(_) => return Err(Cause::Rejected(rejected)),
                        },
                    };
                    part.write(rest)?;
                    self.state = State::Data(part);
                }
            },
            State::Data(mut part) => {
                part.write(bytes)?;
                self.state = State::Data(part);
            }
            State::Waiting => return Err(Cause::Delivery("data before its start".to_owned())),
            State::Over => return Err(Cause::Delivery("data after its end".to_owned())),
        }
        crash::reached(CrashPoint::DuringDownload);
        Ok(())
    }
}

impl Attempt {
    fn name(&self, file: &str) -> String {
        format!("{}/{file}", self.folders.join("/"))
    }

    fn temporary_path(&self) -> String {
        self.name(&format!("{}.a{}.part", self.frame, self.number))
    }

    fn remove_partial(&mut self, cause: &Cause) -> Option<Removal> {
        self.frames.remove_partial(&mut self.kept, cause)
    }

    /// Step 2: the folder, then the temporary file with the new header.
    fn create(&mut self, header: Header, data: Data) -> Result<Box<Part>, Cause> {
        let (file, folder, durations, started) = self.open_temporary()?;
        let writer = Writer::new(Tally::new(file), &header).map_err(write_cause)?;
        Ok(Box::new(Part {
            writer,
            contents: Contents::Frame(Box::new(header)),
            data,
            folder,
            started,
            durations,
        }))
    }

    /// As [`Attempt::create`], for a file under `quarantine/` whose header
    /// has only the values that passed.
    fn create_quarantined(&mut self, salvage: Salvage) -> Result<Box<Part>, Cause> {
        let Salvage {
            header,
            data,
            faults,
        } = salvage;
        self.folders = vec![QUARANTINE.to_owned()];
        let rejected = Rejected::from(faults);
        self.quarantining = Some(rejected.clone());
        let (file, folder, durations, started) = self.open_temporary()?;
        let writer = Writer::partial(Tally::new(file), &header).map_err(write_cause)?;
        Ok(Box::new(Part {
            writer,
            contents: Contents::Quarantine(rejected),
            data,
            folder,
            started,
            durations,
        }))
    }

    /// The folder, made durable, and the temporary file in it.
    fn open_temporary(
        &mut self,
    ) -> Result<(Box<dyn FrameFile>, PathBuf, Durations, Instant), Cause> {
        self.frames.running()?;
        let start = Instant::now();
        let folder = self.frames.prepare(&self.folders)?;
        let durations = Durations::from([("folders".to_owned(), milliseconds(start))]);
        crash::reached(CrashPoint::AfterFolderCreate);
        let started = Instant::now();
        let relative = self.temporary_path();
        let path = self.frames.journal.directory().join(&relative);
        let file = self
            .frames
            .files
            .create_frame(&path)
            .map_err(io_cause("creating the temporary file"))?;
        self.kept = Some(relative);
        Ok((file, folder, durations, started))
    }

    /// The quarantined file: synced, given its final name without replacing
    /// anything, and its folder synced. It never gets a `commit_intent`, and
    /// the frame is never saved: this ends in the cause that says so.
    fn quarantine(
        &mut self,
        writer: Writer<Tally<Box<dyn FrameFile>>>,
        data: Data,
        folder: &Path,
        rejected: Rejected,
    ) -> Result<Saved, Cause> {
        let frames = self.frames.clone();
        let temporary_path = self.temporary_path();
        let final_path = self.name(&format!("{}.a{}.fits", self.frame, self.number));
        let session = frames.journal.directory();
        let (temporary, named) = (session.join(&temporary_path), session.join(&final_path));
        frames.set_aside(
            writer,
            data,
            folder,
            (&temporary, &named),
            Some(CrashPoint::AfterQuarantineRename),
            || self.kept = Some(final_path.clone()),
        )?;
        Err(Cause::Quarantined(rejected))
    }

    /// Steps 3 to 8, once the delivery has ended.
    fn commit(&mut self, part: Part) -> Result<Saved, Cause> {
        let Part {
            writer,
            contents,
            data,
            folder,
            started,
            mut durations,
        } = part;
        let header = match contents {
            Contents::Frame(header) => *header,
            Contents::Quarantine(rejected) => {
                return self.quarantine(writer, data, &folder, rejected);
            }
            Contents::Unclaimed => unreachable!("an attempt has no unclaimed image"),
        };
        let frames = self.frames.clone();
        frames.running()?;
        data.finish().map_err(Cause::Length)?;
        let mut file = writer.finish().map_err(write_cause)?;
        durations.insert("write".to_owned(), milliseconds(started));

        let start = Instant::now();
        frames.synced(SYNCING, file.get_mut().sync())?;
        durations.insert("sync".to_owned(), milliseconds(start));
        crash::reached(CrashPoint::AfterTempSync);
        let (length, crc32) = file.written();
        drop(file);

        let temporary_path = self.temporary_path();
        let final_path = self.name(&format!("{}.fits", self.frame));
        let session = frames.journal.directory();
        let (temporary, named) = (session.join(&temporary_path), session.join(&final_path));

        let start = Instant::now();
        let read = frames
            .files
            .open_read(&temporary)
            .map_err(io_cause("reopening the temporary file"))?;
        file::validate(read, length, crc32, &header, &self.expected)?;
        durations.insert("validate".to_owned(), milliseconds(start));

        let stop_during_exposure = self.stopped.as_ref().is_some_and(|stopped| stopped());
        // From here on the record may be on disk even if the call fails.
        self.intended = true;
        frames
            .record(Entry::CommitIntent {
                frame: self.frame,
                attempt: self.number,
                temporary_path,
                final_path: final_path.clone(),
                length,
                crc32,
                durations_ms: durations,
                stop_during_exposure,
            })
            .map_err(Cause::Journal)?;
        crash::reached(CrashPoint::AfterCommitIntent);

        let start = Instant::now();
        frames
            .files
            .rename_new(&temporary, &named)
            .map_err(io_cause("renaming the temporary file"))?;
        self.kept = Some(final_path.clone());
        let mut durations = Durations::from([("rename".to_owned(), milliseconds(start))]);
        crash::reached(CrashPoint::AfterRename);

        let start = Instant::now();
        frames.synced("syncing the folder", frames.files.sync_dir(&folder))?;
        durations.insert("folder_sync".to_owned(), milliseconds(start));
        crash::reached(CrashPoint::AfterDirSync);

        frames
            .record(Entry::FrameSaved {
                frame: self.frame,
                attempt: self.number,
                recovered: false,
                durations_ms: durations,
            })
            .map_err(Cause::Journal)?;
        Ok(Saved {
            frame: self.frame,
            attempt: self.number,
            path: final_path,
            stop_during_exposure,
        })
    }
}

impl Part {
    /// Step 3: the data bytes as they arrive.
    fn write(&mut self, delivered: &[u8]) -> Result<(), Cause> {
        let array = self.data.take(delivered);
        if !array.is_empty() {
            self.writer.write(array).map_err(write_cause)?;
            crash::reached(CrashPoint::MidTempWrite);
        }
        Ok(())
    }
}

impl FrameSink for Incoming {
    fn begin(&mut self, length: u64) -> Result<(), SinkError> {
        match self.state {
            State::Waiting => {
                self.busy = Some(self.attempt.frames.journal.busy());
                self.state = State::Header(HeaderReader::new(length));
                Ok(())
            }
            _ => Err(self.give_up(Cause::Delivery("it started twice".to_owned()))),
        }
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), SinkError> {
        self.take(bytes).map_err(|cause| self.give_up(cause))
    }

    fn finish(&mut self) -> Result<(), SinkError> {
        let result = match std::mem::replace(&mut self.state, State::Over) {
            State::Data(part) => self.attempt.commit(*part),
            State::Waiting | State::Header(_) => Err(Cause::Length(LengthError::Short)),
            State::Over => Err(Cause::Delivery("it ended twice".to_owned())),
        };
        match result {
            Ok(saved) => {
                if let Some(reply) = self.reply.take() {
                    reply.send(Ok(saved));
                }
                self.busy = None;
                Ok(())
            }
            Err(cause) => Err(self.give_up(cause)),
        }
    }

    fn fail(&mut self, reason: &str) {
        self.give_up(Cause::Delivery(reason.to_owned()));
    }
}
