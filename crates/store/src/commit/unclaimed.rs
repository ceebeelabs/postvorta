//! The images that arrive with no exposure waiting for them, such as one
//! from an exposure that was started before a restart (docs/06-session-journal.md,
//! "Reconciling on restart"; docs/05-fits.md, section 4).
//!
//! Such an image is never given a frame ID, and nothing from a request goes
//! in its header. It is written under `unclaimed/` the way a frame is written
//! (a temporary file, a sync, a rename that replaces nothing, a folder sync)
//! but it never gets a `commit_intent` or a `frame_saved`: it is not a frame.
//! An image that could not be kept, or not whole, is journaled as
//! `image_not_kept` and reported; it is never dropped without a word. One
//! kept whole is not journaled (ADR 0058).

use std::fmt;
use std::io::ErrorKind;
#[cfg(feature = "crash-points")]
use std::sync::TryLockError;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use postvorta_fits::{
    Data, Fault, HeaderReader, Progress, Rejected, Source, Text, TextError, Writer,
};
use postvorta_model::{FrameSink, SinkError, UnclaimedImages};

use super::{Cause, Contents, Frames, Part, Removal, Tally, io_cause, milliseconds, write_cause};
use crate::crash::{self, CrashPoint};
use crate::journal::{Durations, Entry};

const UNCLAIMED: &str = "unclaimed";
/// The most names tried for one image before it is given up.
const NAMES: u32 = 100_000;

/// What became of one unclaimed image, for the operator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    /// Kept whole, under this path relative to the session directory. The
    /// keywords named were left out of its header.
    Kept { path: String, left_out: Vec<String> },
    /// Not kept whole: what was written, if anything, is unverified.
    NotWhole { path: Option<String>, why: String },
    /// Not kept at all.
    Dropped { why: String },
}

impl fmt::Display for Notice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Kept { path, left_out } if left_out.is_empty() => {
                write!(f, "an image no exposure waited for was kept as {path}")
            }
            Self::Kept { path, left_out } => write!(
                f,
                "an image no exposure waited for was kept as {path}, without: {}",
                left_out.join("; ")
            ),
            Self::NotWhole {
                path: Some(path),
                why,
            } => write!(
                f,
                "an image no exposure waited for was not kept whole: {why}; {path} was kept, \
                 unverified"
            ),
            Self::NotWhole { path: None, why } | Self::Dropped { why } => {
                write!(f, "an image no exposure waited for was not kept: {why}")
            }
        }
    }
}

struct Shared {
    frames: Arc<Frames>,
    software_version: Text,
    notices: Mutex<Vec<Notice>>,
    /// Held from a journal record to its notice, so that the notices of
    /// images that were not kept come in the order of their records.
    /// `take_notices` never takes it, so the interface never waits for a sync.
    order: Mutex<()>,
    /// What a test does between an image's journal record and its notice.
    #[cfg(feature = "crash-points")]
    between: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>>,
}

/// Where the images go that no exposure waits for. Hand it to the camera with
/// [`Camera::keep_unclaimed`](postvorta_model::Camera::keep_unclaimed).
#[derive(Clone)]
pub struct Unclaimed(Arc<Shared>);

impl Frames {
    /// The keeper of this session's unclaimed images. `software_version` is
    /// what `SWCREATE` says of the core; it must fit on a card.
    pub fn unclaimed(self: &Arc<Self>, software_version: &str) -> Result<Unclaimed, TextError> {
        Ok(Unclaimed(Arc::new(Shared {
            frames: self.clone(),
            software_version: Text::new(software_version)?,
            notices: Mutex::new(Vec::new()),
            order: Mutex::new(()),
            #[cfg(feature = "crash-points")]
            between: std::sync::OnceLock::new(),
        })))
    }
}

impl Unclaimed {
    /// From now on `hook` runs for every image that is not kept whole, after
    /// its journal record and before its notice. Once per keeper.
    #[cfg(feature = "crash-points")]
    pub fn between_record_and_notice(&self, hook: impl Fn() + Send + Sync + 'static) {
        assert!(
            self.0.between.set(Box::new(hook)).is_ok(),
            "the hook is set once"
        );
    }

    /// Whether the lock that orders records and notices is held now.
    #[cfg(feature = "crash-points")]
    pub fn order_is_held(&self) -> bool {
        matches!(self.0.order.try_lock(), Err(TryLockError::WouldBlock))
    }

    /// What has become of the images since this was last called, oldest first.
    /// Nothing is shown until the caller asks, and the journal has what could
    /// not be kept.
    pub fn take_notices(&self) -> Vec<Notice> {
        std::mem::take(
            &mut *self
                .0
                .notices
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }
}

impl Shared {
    fn notify(&self, notice: Notice) {
        self.notices
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(notice);
    }

    /// An image that is not kept whole: journaled, then reported. If the
    /// journal cannot say so, the report says that too and nothing more is
    /// saved. `faults` are the header checks that failed, which `cause` does
    /// not say.
    fn lost(
        &self,
        path: Option<String>,
        cause: &Cause,
        removal: Option<Removal>,
        faults: &[Fault],
    ) {
        let _in_order = self.order.lock().unwrap_or_else(PoisonError::into_inner);
        self.frames.stopped_by(cause);
        let mut why = cause.to_string();
        if let Some(removal) = &removal {
            why.push_str(&removal.to_string());
        }
        if !faults.is_empty() {
            why.push_str(&format!(
                "; the delivered header also fails its checks, and the values that failed \
                 were being left out: {}",
                Rejected::from(faults.to_vec())
            ));
        }
        let recorded = self.frames.record(Entry::ImageNotKept {
            reason: why.clone(),
            kept_path: path.clone(),
        });
        if let Err(error) = &recorded {
            self.frames
                .stopped
                .store(true, std::sync::atomic::Ordering::SeqCst);
            why.push_str(&format!("; this was not recorded: {error}"));
        }
        #[cfg(feature = "crash-points")]
        if let Some(between) = self.between.get() {
            between();
        }
        self.notify(match path {
            Some(path) => Notice::NotWhole {
                path: Some(path),
                why,
            },
            None => Notice::Dropped { why },
        });
    }
}

impl UnclaimedImages for Unclaimed {
    /// Refuses only once the session's frames have stopped. The refusal is
    /// journaled and reported here, since the stream that asks drops the
    /// image.
    fn sink(&self) -> Result<Box<dyn FrameSink>, SinkError> {
        if let Err(cause) = self.0.frames.running() {
            self.0.lost(None, &cause, None, &[]);
            return Err(SinkError(cause.to_string()));
        }
        Ok(Box::new(Stray {
            shared: self.0.clone(),
            state: State::Waiting,
            kept: None,
            faults: Vec::new(),
        }))
    }
}

enum State {
    Waiting,
    Header(HeaderReader),
    Data(Box<Part>),
    Over,
}

/// The sink for one unclaimed image.
struct Stray {
    shared: Arc<Shared>,
    state: State,
    /// The temporary file this image created, relative to the session
    /// directory, and then the final one.
    kept: Option<String>,
    /// The header checks that failed, whose values are left out. Held here so
    /// that a failure after the header does not lose them.
    faults: Vec<Fault>,
}

impl Stray {
    fn take(&mut self, bytes: &[u8]) -> Result<(), Cause> {
        match std::mem::replace(&mut self.state, State::Over) {
            State::Header(reader) => match reader.read(bytes).map_err(Cause::Unreadable)? {
                Progress::More(reader) => self.state = State::Header(reader),
                Progress::Header(delivered, rest) => {
                    let source = Source::Unclaimed {
                        software_version: &self.shared.software_version,
                        session_id: &Text::new(&self.shared.frames.journal.session().to_string())
                            .map_err(|error| Cause::Build(error.to_string()))?,
                    };
                    let salvage = delivered.salvage(source).map_err(Cause::Rejected)?;
                    self.faults = salvage.faults;
                    let mut part = self.create(salvage.header, salvage.data)?;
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

    /// The folder, then the first temporary file whose name and final name
    /// are both free.
    fn create(&mut self, header: postvorta_fits::Partial, data: Data) -> Result<Box<Part>, Cause> {
        let frames = &self.shared.frames;
        frames.running()?;
        let start = Instant::now();
        let folder = frames.prepare(&[UNCLAIMED.to_owned()])?;
        let durations = Durations::from([("folders".to_owned(), milliseconds(start))]);
        let session = frames.journal.directory();
        let started = Instant::now();
        for number in 1..=NAMES {
            let stem = format!("{UNCLAIMED}/image-{number:04}");
            let (temporary, named) = (format!("{stem}.part"), format!("{stem}.fits"));
            let taken = |path: &str| {
                frames
                    .files
                    .length(&session.join(path))
                    .map(|found| found.is_some())
                    .map_err(io_cause("looking for a free name"))
            };
            if taken(&temporary)? || taken(&named)? {
                continue;
            }
            let file = match frames.files.create_frame(&session.join(&temporary)) {
                // Another file took the name since it was looked for.
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                other => other.map_err(io_cause("creating the temporary file"))?,
            };
            self.kept = Some(temporary);
            let writer = Writer::partial(Tally::new(file), &header).map_err(write_cause)?;
            return Ok(Box::new(Part {
                writer,
                contents: Contents::Unclaimed,
                data,
                folder,
                started,
                durations,
            }));
        }
        Err(Cause::Build(
            "no free name was left in unclaimed/".to_owned(),
        ))
    }

    fn keep(&mut self, part: Part) -> Result<Notice, Cause> {
        let Part {
            writer,
            data,
            folder,
            ..
        } = part;
        let frames = self.shared.frames.clone();
        let temporary = self.kept.clone().unwrap_or_default();
        let named = temporary.replace(".part", ".fits");
        let session = frames.journal.directory();
        frames.set_aside(
            writer,
            data,
            &folder,
            (&session.join(&temporary), &session.join(&named)),
            Some(CrashPoint::AfterUnclaimedRename),
            || self.kept = Some(named.clone()),
        )?;
        Ok(Notice::Kept {
            path: named,
            left_out: self.faults.iter().map(ToString::to_string).collect(),
        })
    }

    /// Ends the image without a kept file, or with an unverified one, and
    /// says so.
    fn give_up(&mut self, cause: Cause) -> SinkError {
        self.state = State::Over;
        let shared = self.shared.clone();
        let removal = shared.frames.remove_partial(&mut self.kept, &cause);
        let error = SinkError(cause.to_string());
        shared.lost(self.kept.take(), &cause, removal, &self.faults);
        error
    }
}

impl FrameSink for Stray {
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
            State::Data(part) => self.keep(*part),
            State::Waiting | State::Header(_) => {
                Err(Cause::Length(postvorta_fits::LengthError::Short))
            }
            State::Over => Err(Cause::Delivery("it ended twice".to_owned())),
        };
        match result {
            Ok(notice) => {
                self.shared.notify(notice);
                Ok(())
            }
            Err(cause) => Err(self.give_up(cause)),
        }
    }

    fn fail(&mut self, reason: &str) {
        if !matches!(self.state, State::Over) {
            self.give_up(Cause::Delivery(reason.to_owned()));
        }
    }
}

/// A delivery that is dropped before it ends is not left unsaid.
impl Drop for Stray {
    fn drop(&mut self) {
        if !matches!(self.state, State::Over | State::Waiting) {
            self.give_up(Cause::Abandoned);
        }
    }
}
