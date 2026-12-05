//! The frame commit: steps 2 to 8 of docs/06-session-journal.md, "The
//! protocol" (ADR 0006, ADR 0019, ADR 0021). Step 1, the exposure's
//! `step_intent`, is the caller's, through the journal, before the exposure is
//! sent.
//!
//! A frame is saved only when [`Saved`] is returned, which is after
//! `frame_saved` is synced. Nothing here removes or replaces a file.

mod file;

use std::collections::HashSet;
use std::fmt;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use postvorta_fits::{Data, Expected, Header, HeaderReader, LengthError, Progress, ReadError};
use postvorta_fits::{Rejected, Text, WriteError, Writer};
use postvorta_model::{FrameId, FrameSink, JournalError, SinkError};

use crate::crash::{self, CrashPoint};
use crate::folders::{self, NameError};
use crate::fs::{FileSystem, FrameFile};
use crate::journal::reply::{self, Reply};
use crate::journal::{Durations, Entry, Journal, Pending};
use file::Tally;

/// Commits the frames of one session. Every call blocks: use the frame thread,
/// never an async executor's (ADR 0030).
pub struct Frames {
    journal: Arc<Journal>,
    files: Box<dyn FileSystem>,
    /// The destination folders this run has made durable.
    prepared: Mutex<HashSet<PathBuf>>,
    /// A sync failed. Nothing more is saved, and the sync is not retried.
    stopped: AtomicBool,
}

/// A frame that is saved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Saved {
    pub frame: FrameId,
    pub attempt: u32,
    /// Relative to the session directory.
    pub path: String,
}

/// A frame that is not to be reported as saved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotSaved {
    pub cause: Cause,
    /// The file left behind for this attempt, relative to the session
    /// directory.
    pub kept: Option<String>,
    /// Set when `frame_not_saved` was due and could not be written.
    pub unrecorded: Option<JournalError>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cause {
    /// The frame, the expected values and the session do not agree.
    Request,
    Name(NameError),
    /// An earlier sync failed.
    Stopped,
    /// The camera's side reported that the delivery failed.
    Delivery(String),
    /// The sink was dropped before the delivery ended.
    Abandoned,
    Unreadable(ReadError),
    /// The delivered header fails its checks.
    Rejected(Rejected),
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
            Self::Name(error) => error.fmt(f),
            Self::Stopped => f.write_str("an earlier sync failed"),
            Self::Delivery(reason) => write!(f, "the delivery failed: {reason}"),
            Self::Abandoned => f.write_str("the delivery was abandoned"),
            Self::Unreadable(error) => error.fmt(f),
            Self::Rejected(rejected) => rejected.fmt(f),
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
        if let Some(error) = &self.unrecorded {
            write!(f, "; this was not recorded: {error}")?;
        }
        Ok(())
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
        WriteError::Io(error) => io_cause("writing the temporary file")(error),
        other => Cause::Build(other.to_string()),
    }
}

fn refused(cause: Cause) -> NotSaved {
    NotSaved {
        cause,
        kept: None,
        unrecorded: None,
    }
}

fn milliseconds(since: Instant) -> u64 {
    u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX)
}

impl Frames {
    pub fn new(journal: Arc<Journal>, files: Box<dyn FileSystem>) -> Arc<Self> {
        Arc::new(Self {
            journal,
            files,
            prepared: Mutex::new(HashSet::new()),
            stopped: AtomicBool::new(false),
        })
    }

    /// The sink for one attempt at a frame, and the result of its commit. Make
    /// it before the exposure is sent: a refusal here means do not send it.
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
            },
            state: State::Waiting,
            reply: Some(reply),
        };
        Ok((incoming, commit))
    }

    /// Refuses once a sync has failed.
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
        let mut levels = vec![session.to_owned()];
        let mut destination = session.to_owned();
        for folder in folders {
            destination.push(folder);
            levels.push(destination.clone());
        }
        let mut prepared = self.prepared.lock().unwrap_or_else(PoisonError::into_inner);
        if !prepared.contains(&destination) {
            for level in &levels {
                match self.files.create_dir(level) {
                    Err(error) if error.kind() != ErrorKind::AlreadyExists => {
                        return Err(io_cause("creating a folder")(error));
                    }
                    _ => {}
                }
                let parent = level.parent().unwrap_or(Path::new("."));
                self.synced("syncing a folder", self.files.sync_dir(parent))?;
            }
            prepared.insert(destination.clone());
        }
        Ok(destination)
    }

    fn record(&self, entry: Entry) -> Result<(), JournalError> {
        self.journal.append(entry).wait()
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
}

/// The temporary file while the data arrives.
struct Part {
    writer: Writer<Tally<Box<dyn FrameFile>>>,
    header: Header,
    data: Data,
    folder: PathBuf,
    started: Instant,
    durations: Durations,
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
}

impl Incoming {
    /// Ends the attempt without a saved frame and answers the commit.
    fn give_up(&mut self, cause: Cause) -> SinkError {
        self.state = State::Over;
        let Some(reply) = self.reply.take() else {
            return SinkError("the delivery is already over".to_owned());
        };
        let attempt = &self.attempt;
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
                    reason: cause.to_string(),
                    kept_path: attempt.kept.clone(),
                })
                .err()
        };
        let not_saved = NotSaved {
            cause,
            kept: attempt.kept.clone(),
            unrecorded,
        };
        let error = SinkError(not_saved.to_string());
        reply.send(Err(not_saved));
        error
    }

    /// Takes the next bytes in whatever state the delivery is.
    fn take(&mut self, bytes: &[u8]) -> Result<(), Cause> {
        match std::mem::replace(&mut self.state, State::Over) {
            State::Header(reader) => match reader.read(bytes).map_err(Cause::Unreadable)? {
                Progress::More(reader) => self.state = State::Header(reader),
                Progress::Header(delivered, rest) => {
                    let (header, data) = delivered
                        .check(&self.attempt.expected)
                        .map_err(Cause::Rejected)?;
                    let mut part = self.attempt.create(header, data)?;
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

    /// Step 2: the folder, then the temporary file with the new header.
    fn create(&mut self, header: Header, data: Data) -> Result<Box<Part>, Cause> {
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
        let writer = Writer::new(Tally::new(file), &header).map_err(write_cause)?;
        Ok(Box::new(Part {
            writer,
            header,
            data,
            folder,
            started,
            durations,
        }))
    }

    /// Steps 3 to 8, once the delivery has ended.
    fn commit(&mut self, part: Part) -> Result<Saved, Cause> {
        let Part {
            writer,
            header,
            data,
            folder,
            started,
            mut durations,
        } = part;
        let frames = self.frames.clone();
        frames.running()?;
        data.finish().map_err(Cause::Length)?;
        let mut file = writer.finish().map_err(write_cause)?;
        durations.insert("write".to_owned(), milliseconds(started));

        let start = Instant::now();
        frames.synced("syncing the temporary file", file.get_mut().sync())?;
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
                Ok(())
            }
            Err(cause) => Err(self.give_up(cause)),
        }
    }

    fn fail(&mut self, reason: &str) {
        self.give_up(Cause::Delivery(reason.to_owned()));
    }
}
