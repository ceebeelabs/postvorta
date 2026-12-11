//! Reconciling the files with the journal on restart
//! (docs/06-session-journal.md, "Reconciling on restart"; ADR 0006, ADR 0008,
//! ADR 0021).
//!
//! It takes the journal and the file system and nothing else, so it can send
//! no device command. No frame file is removed or replaced here; the one change
//! made to a frame file is the rename that finishes a commit. It can be run
//! again if it is stopped at any point.
//!
//! A finding that the operator has [accepted](accept) is listed and no longer
//! stops the session. Accepting one writes a journal record and touches no
//! file.

use std::collections::{BTreeMap, BTreeSet, btree_map};
use std::fmt;
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::Instant;

use crc32fast::Hasher;
use postvorta_model::{FrameId, JournalError, PierSide};

use crate::crash::{self, CrashPoint};
use crate::folders::{self, Unprepared};
use crate::fs::{FileSystem, Listed};
use crate::journal::{
    Choice, CoverWord, Decision, Durations, Entry, Finding, FindingDecision, FrameKind, Journal,
    Opened, Readings, Record, RecordedResult, RecordedStep,
};

const QUARANTINE: &str = "quarantine";
const UNCLAIMED: &str = "unclaimed";
const TORN: &str = "journal.torn-";

/// Why an attempt whose exposure ended with nothing more is not saved.
pub(crate) const NO_FRAME: &str = "the exposure ended and no frame was recorded";

/// What is recorded for a step that has no outcome.
const NO_OUTCOME: &str = "nothing: no outcome was recorded before this run";

/// What reconcile found, and did, in one session.
#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    /// Each attempt at a frame that the journal knows and that has no finding,
    /// open or accepted.
    pub frames: Vec<FrameReport>,
    /// What no single crash should produce, and the operator has not
    /// accepted. With any of these no frame file is changed, and the session
    /// stops for the operator.
    pub problems: Vec<Problem>,
    /// The findings the operator has accepted. They stop nothing.
    pub accepted: Vec<Accepted>,
    /// The steps whose outcome is unknown and that the operator has not
    /// resolved, with what each was.
    pub unknown_steps: Vec<(u64, RecordedStep)>,
    /// The files under `quarantine/` and `unclaimed/`.
    pub set_aside: Vec<String>,
    /// Each file under `unclaimed/`, with whether the journal knows it.
    /// Listed only: it stops nothing, and no file is touched because of it.
    pub unclaimed: Vec<UnclaimedFile>,
    /// The frame files whose `PVFRAME` header does not name the frame ID in
    /// their name (docs/05-fits.md, section 6). Listed only: nothing is
    /// renamed or removed because of it, and it stops nothing.
    pub name_disagreements: Vec<NameDisagreement>,
    /// The torn journal appends that were copied aside, oldest first.
    pub torn_journals: Vec<String>,
    /// The latest `sequence_paused` record. It stops nothing.
    pub last_pause: Option<PauseRecord>,
    /// What the records settle about the cover.
    pub cover: Cover,
    /// Each light exposure the journal intends, in the journal's order, with
    /// the side of the pier recorded with it, if any (ADR 0057).
    pub light_sides: Vec<(FrameId, Option<PierSide>)>,
    /// The latest `target_centered` record, if nothing recorded after it moves
    /// the mount or changes its tracking (ADR 0054). It is a claim about a
    /// mount the core has not confirmed: the core adopts it only after the
    /// operator has, and only if the mount still reports the position.
    pub centered: Option<CenteredRecord>,
    /// The attempts whose light was being exposed when the operator's Stop was
    /// sent to the mount or PHD2 (ADR 0045). A saved one is for the operator
    /// to judge. It stops nothing.
    pub stopped_during: BTreeSet<(FrameId, u32)>,
    /// Each `operator_answered` record, in the journal's order (ADR 0064).
    /// It is shown and stops nothing: nothing is decided from it.
    pub answers: Vec<AnsweredRecord>,
    /// The frames that any `lights_skipped` record names (ADR 0067), saved
    /// since or not. The operator is told of those planned again (ADR 0070):
    /// nothing is decided from it.
    pub skipped_lights: BTreeSet<FrameId>,
}

/// An `operator_answered` record: the readings the core held when it accepted
/// the operator's answer to a prompt.
#[derive(Clone, Debug, PartialEq)]
pub struct AnsweredRecord {
    /// The record's place in the journal.
    pub seq: u64,
    /// When it was written, UTC.
    pub at: String,
    /// The prompt's kind.
    pub prompt: String,
    pub command_id: String,
    pub readings: Readings,
    /// What the operator chose with the answer, for a prompt that takes one.
    pub choice: Option<Choice>,
}

impl AnsweredRecord {
    /// What `record` says, if it is an `operator_answered`.
    pub(crate) fn of(record: &Record) -> Option<Self> {
        let Entry::OperatorAnswered {
            prompt,
            command_id,
            readings,
            choice,
        } = &record.entry
        else {
            return None;
        };
        Some(Self {
            seq: record.seq,
            at: record.at.clone(),
            prompt: prompt.clone(),
            command_id: command_id.clone(),
            readings: (**readings).clone(),
            choice: *choice,
        })
    }
}

impl fmt::Display for AnsweredRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the operator's answer to the {} prompt was accepted at {}",
            self.prompt.replace('_', " "),
            self.at
        )?;
        if let Some(choice) = &self.choice {
            write!(f, ", choosing {choice},")?;
        }
        write!(f, " with these readings: {}", self.readings)
    }
}

/// A `target_centered` record: the target the sequence last centered, and
/// where the mount then reported itself.
#[derive(Clone, Debug, PartialEq)]
pub struct CenteredRecord {
    pub target: String,
    /// The target, J2000.
    pub ra_hours: f64,
    pub dec_degrees: f64,
    /// The mount's reported position, epoch of date.
    pub mount_ra_hours: f64,
    pub mount_dec_degrees: f64,
}

/// A pause of the sequence, as the journal holds it. `Display` is what the
/// operator is told.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PauseRecord {
    /// When it was written, UTC.
    pub at: String,
    pub reason: String,
}

impl fmt::Display for PauseRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "The sequence last paused at {}: {}",
            self.at, self.reason
        )
    }
}

/// Whether the telescope or camera is covered, as far as the operator's words
/// settle it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Cover {
    /// Nothing settles it: no word was recorded, or a dark or bias exposure
    /// follows a recorded "off". It is never taken to be off.
    #[default]
    NotKnown,
    Off,
    On,
}

impl Report {
    /// Whether the session must not go on until the operator has looked.
    ///
    /// A commit still waiting stops it too: after [`accept`], only another
    /// reconcile finishes it.
    pub fn must_stop(&self) -> bool {
        !self.problems.is_empty()
            || self
                .frames
                .iter()
                .any(|one| matches!(one.status, Status::Waiting { .. }))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameReport {
    pub frame: FrameId,
    pub attempt: u32,
    pub status: Status,
}

/// What became of one attempt. Paths are relative to the session directory.
/// `Display` is what the operator is told.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Saved {
        path: String,
        /// Reconcile finished the commit, in this run or an earlier one.
        recovered: bool,
    },
    /// An exposure with no file. Whether the stop came during the exposure or
    /// during the download cannot be told.
    Interrupted,
    UnverifiedKept {
        path: String,
    },
    QuarantinedKept {
        path: String,
    },
    /// Not saved, and no file is there for it.
    NotSaved {
        reason: String,
    },
    /// A verified file that is not committed because of a problem elsewhere.
    Waiting {
        path: String,
    },
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Saved {
                recovered: false, ..
            } => f.write_str("Saved."),
            Self::Saved {
                recovered: true, ..
            } => f.write_str("Saved (recovered)."),
            Self::Interrupted => f.write_str("Frame not saved: interrupted."),
            Self::UnverifiedKept { .. } => f.write_str("Unverified file kept. Frame not saved."),
            Self::QuarantinedKept { .. } => f.write_str("Quarantined file kept. Frame not saved."),
            Self::NotSaved { reason } => write!(f, "Frame not saved: {reason}."),
            Self::Waiting { .. } => {
                f.write_str("Verified file kept, not yet saved: another finding comes first.")
            }
        }
    }
}

/// A state that no single crash should produce.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    SavedMissingOrChanged {
        frame: FrameId,
        attempt: u32,
        /// `None` if the journal does not say where the file was.
        path: Option<String>,
        /// A file of another length is at `path`.
        changed: bool,
    },
    LostAfterValidation {
        frame: FrameId,
        attempt: u32,
    },
    UnexplainedFile {
        path: String,
        /// The attempt whose `commit_intent` the file does not match. `None`
        /// for a file that no `commit_intent` names.
        attempt: Option<(FrameId, u32)>,
        /// The attempt's `.part`, still on disk and matching its
        /// `commit_intent`, when the file at `path` differs. Moving the file
        /// at `path` away lets reconcile save the frame from it.
        verified_part: Option<String>,
    },
}

impl Problem {
    /// What accepting this finding names and says. `None` for a file that no
    /// `commit_intent` names: it is no frame's, and the operator moves it
    /// away.
    pub fn answer(&self) -> Option<(FrameId, u32, Finding, FindingDecision)> {
        use FindingDecision::{FrameGone, NotTheFrame};
        match *self {
            Self::SavedMissingOrChanged {
                frame,
                attempt,
                changed,
                ..
            } => Some((
                frame,
                attempt,
                Finding::SavedMissingOrChanged,
                if changed { NotTheFrame } else { FrameGone },
            )),
            Self::LostAfterValidation { frame, attempt } => {
                Some((frame, attempt, Finding::LostAfterValidation, FrameGone))
            }
            Self::UnexplainedFile { attempt, .. } => attempt
                .map(|(frame, attempt)| (frame, attempt, Finding::UnexplainedFile, NotTheFrame)),
        }
    }

    fn order(&self) -> Option<(FrameId, u32)> {
        self.answer().map(|(frame, attempt, ..)| (frame, attempt))
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SavedMissingOrChanged { frame, path, .. } => {
                write!(f, "A saved frame is missing or changed. ({frame}")?;
                if let Some(path) = path {
                    write!(f, ", {path}")?;
                }
                f.write_str(")")
            }
            Self::LostAfterValidation { frame, .. } => {
                write!(f, "Frame lost after validation. ({frame})")
            }
            Self::UnexplainedFile {
                path,
                verified_part,
                ..
            } => {
                write!(f, "Unexplained file. ({path})")?;
                match verified_part {
                    Some(part) => write!(
                        f,
                        " The verified file {part} is still here: if you move {path} away, \
                         reconcile saves the frame from {part}."
                    ),
                    None => Ok(()),
                }
            }
        }
    }
}

/// A file under `unclaimed/` and what the journal says of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnclaimedFile {
    /// Relative to the session directory.
    pub path: String,
    pub journal: InJournal,
}

/// Whether the journal knows a file under `unclaimed/`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InJournal {
    /// An `image_not_kept` record names the file as the one kept of an image
    /// that could not be kept whole. This is what its first such record said.
    NotKept { reason: String },
    /// No record names it. The core writes none for an image it kept whole
    /// (ADR 0058), which has its `.fits` name, so such a file is a whole image
    /// or one that came some other way: the journal cannot tell which. A
    /// `.part` file is never a whole image the core kept: it is one the core
    /// did not finish keeping, or one that came some other way.
    NoRecord,
}

impl fmt::Display for UnclaimedFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.journal {
            InJournal::NotKept { reason } => write!(
                f,
                "Unclaimed image: {} was kept, not whole, and the journal records it: {reason}.",
                self.path
            ),
            InJournal::NoRecord if self.path.ends_with(".part") => write!(
                f,
                "Unclaimed file: {} has no journal record. It is a temporary file of an image \
                 the core did not finish keeping, or a file that came some other way.",
                self.path
            ),
            InJournal::NoRecord => write!(
                f,
                "Unclaimed file: {} has no journal record. The core writes none for an image \
                 it kept whole, so this is a whole image or a file that came some other way.",
                self.path
            ),
        }
    }
}

/// A frame file whose header does not name the frame ID of its file name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NameDisagreement {
    /// Relative to the session directory.
    pub path: String,
    /// The frame ID in the file name.
    pub named: String,
    /// What `PVFRAME` holds. `None` if the header has no readable `PVFRAME`.
    pub header: Option<String>,
}

impl fmt::Display for NameDisagreement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.header {
            Some(header) => write!(
                f,
                "File name and header disagree: {} is named {} and its PVFRAME says {header}.",
                self.path, self.named
            ),
            None => write!(
                f,
                "File name and header disagree: {} is named {} and its header has no readable \
                 PVFRAME.",
                self.path, self.named
            ),
        }
    }
}

/// A finding the operator has accepted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Accepted {
    pub problem: Problem,
    pub decision: FindingDecision,
    /// A later attempt at the frame has a `commit_intent`, so reconcile no
    /// longer finishes this attempt from its `.part`.
    pub superseded: bool,
}

impl fmt::Display for Accepted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let said = match self.decision {
            FindingDecision::FrameGone => "this frame is gone",
            FindingDecision::NotTheFrame => "this file is not the frame",
        };
        match &self.problem {
            Problem::UnexplainedFile {
                path,
                verified_part: Some(part),
                ..
            } if self.superseded => write!(
                f,
                "Unexplained file. ({path}) The verified file {part} of an earlier attempt is \
                 still here; a later attempt has taken over the frame, so moving {path} away \
                 does not save it from {part}. Accepted: {said}."
            ),
            problem => write!(f, "{problem} Accepted: {said}."),
        }
    }
}

/// The operator's decision on one finding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Acceptance {
    pub frame: FrameId,
    pub attempt: u32,
    pub finding: Finding,
    pub decision: FindingDecision,
    /// The ID of the operator's command (ADR 0009).
    pub command_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AcceptError {
    /// The report has no such finding open. Nothing was recorded.
    NoSuchFinding,
    Journal(JournalError),
}

impl fmt::Display for AcceptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSuchFinding => f.write_str("there is no such finding to accept"),
            Self::Journal(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for AcceptError {}

/// Records that the operator accepts one of `report`'s open findings, and
/// moves it to the accepted ones. No file is looked at or changed. A commit
/// that was waiting is finished by the next [`reconcile`].
///
/// This blocks; call it off the async executor's threads.
pub fn accept(
    journal: &Journal,
    report: &mut Report,
    acceptance: Acceptance,
) -> Result<(), AcceptError> {
    let Acceptance {
        frame,
        attempt,
        finding,
        decision,
        command_id,
    } = acceptance;
    let named = Some((frame, attempt, finding, decision));
    let index = report
        .problems
        .iter()
        .position(|problem| problem.answer() == named)
        .ok_or(AcceptError::NoSuchFinding)?;
    journal
        .submit(Entry::FindingAccepted {
            frame,
            attempt,
            finding,
            decision,
            command_id,
        })
        .wait()
        .map_err(AcceptError::Journal)?;
    let problem = report.problems.remove(index);
    report.accepted.push(Accepted {
        problem,
        decision,
        superseded: false,
    });
    report.accepted.sort_by_key(|one| one.problem.order());
    Ok(())
}

/// The operator's decision that an unknown step is treated as not done.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolution {
    pub step: u64,
    /// The ID of the operator's command (ADR 0009).
    pub command_id: String,
    /// The device's state as read now and shown to the operator before they
    /// decided (ADR 0008, ADR 0010). Needed for every step but a filter move
    /// and an exposure; not part of the record, which is a version 1 line.
    pub shown_state: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ResolveError {
    /// The report has no such unknown step open. Nothing was recorded.
    NoSuchStep,
    /// The step needs the device's current state, read now and shown to the
    /// operator, and none was given. Nothing was recorded.
    StateNotShown(RecordedStep),
    Journal(JournalError),
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSuchStep => f.write_str("there is no such unknown step to resolve"),
            Self::StateNotShown(command) => write!(
                f,
                "a step like \"{command}\" is resolved after the device's state, read now, has \
                 been shown to the operator; none was given"
            ),
            Self::Journal(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for ResolveError {}

/// Records that the operator treats one of `report`'s unknown steps as not
/// done, and takes it off the list. A step other than a filter move or an
/// exposure is resolved only with the device's state as read now
/// (`shown_state`), which the caller got and showed to the operator first.
/// The record is all it writes: no device is reached, so nothing is sent and
/// the old command is never replayed. It does not make the mount known: that
/// is the gate's confirmation, and it does not survive a restart (ADR 0010).
/// A filter move is not assumed done: the wheel is read again before the next
/// capture selects anything.
///
/// This blocks; call it off the async executor's threads.
pub fn resolve(
    journal: &Journal,
    report: &mut Report,
    resolution: Resolution,
) -> Result<(), ResolveError> {
    let Resolution {
        step,
        command_id,
        shown_state,
    } = resolution;
    let index = report
        .unknown_steps
        .iter()
        .position(|(open, _)| *open == step)
        .ok_or(ResolveError::NoSuchStep)?;
    let command = &report.unknown_steps[index].1;
    let needs_state = !matches!(
        command,
        RecordedStep::Filter { .. } | RecordedStep::Exposure { .. }
    );
    if needs_state
        && shown_state
            .as_deref()
            .is_none_or(|text| text.trim().is_empty())
    {
        return Err(ResolveError::StateNotShown(command.clone()));
    }
    journal
        .submit(Entry::OperatorResolved {
            step,
            decision: Decision::Reissue,
            command_id,
        })
        .wait()
        .map_err(ResolveError::Journal)?;
    report.unknown_steps.remove(index);
    Ok(())
}

#[derive(Debug)]
pub enum ReconcileError {
    Io {
        doing: &'static str,
        path: PathBuf,
        error: io::Error,
    },
    Journal(JournalError),
    /// A `commit_intent` whose paths are not those of its frame.
    Paths {
        frame: FrameId,
        attempt: u32,
    },
}

impl fmt::Display for ReconcileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { doing, path, error } => {
                write!(f, "{doing} {} failed: {error}", path.display())
            }
            Self::Journal(error) => error.fmt(f),
            Self::Paths { frame, attempt } => write!(
                f,
                "the journal's paths for attempt {attempt} at {frame} are not that frame's"
            ),
        }
    }
}

impl std::error::Error for ReconcileError {}

fn io_error(doing: &'static str, path: &Path) -> impl FnOnce(io::Error) -> ReconcileError {
    let path = path.to_owned();
    move |error| ReconcileError::Io { doing, path, error }
}

/// What `commit_intent` recorded.
struct Intended {
    temporary: String,
    final_path: String,
    length: u64,
    crc32: u32,
    after_stop: bool,
}

/// What the journal says about one attempt.
#[derive(Default)]
struct Attempt {
    /// The step of its exposure.
    step: Option<u64>,
    intended: Option<Intended>,
    /// `frame_saved`, with its `recovered` flag.
    saved: Option<bool>,
    /// `frame_not_saved`: the reason and the path of a file kept.
    not_saved: Option<(String, Option<String>)>,
    /// `finding_accepted` since any `frame_saved` that came after it, oldest
    /// first.
    accepted: Vec<(Finding, FindingDecision)>,
}

#[derive(Default)]
struct History {
    attempts: BTreeMap<(FrameId, u32), Attempt>,
    steps: BTreeMap<u64, RecordedStep>,
    outcomes: BTreeMap<u64, RecordedResult>,
    resolved: BTreeSet<u64>,
    /// The first reason journaled for each file kept of an image no exposure
    /// waited for.
    unclaimed: BTreeMap<String, String>,
    last_pause: Option<PauseRecord>,
    cover: Cover,
    centered: Option<CenteredRecord>,
    light_sides: Vec<(FrameId, Option<PierSide>)>,
    answers: Vec<AnsweredRecord>,
    skipped_lights: BTreeSet<FrameId>,
}

impl History {
    fn read(opened: &Opened) -> Self {
        let mut history = Self::default();
        for record in &opened.records {
            match &record.entry {
                Entry::StepIntent { step, command, .. } => {
                    history.steps.insert(*step, command.clone());
                    // Anything that moves the mount or changes its tracking
                    // ends the claim: the mount may no longer be there.
                    if matches!(
                        command,
                        RecordedStep::Goto { .. }
                            | RecordedStep::Flip { .. }
                            | RecordedStep::TrackingOn {}
                            | RecordedStep::TrackingOff {}
                            | RecordedStep::Stop {}
                    ) {
                        history.centered = None;
                    }
                    if let RecordedStep::Exposure {
                        frame,
                        attempt,
                        frame_type,
                        pier_side,
                        ..
                    } = command
                    {
                        history.attempt(*frame, *attempt).step = Some(*step);
                        if *frame_type == FrameKind::Light {
                            let side = pier_side.map(PierSide::from);
                            history.light_sides.push((*frame, side));
                        }
                        // The core asks for "on" before any of these.
                        if *frame_type != FrameKind::Light && history.cover == Cover::Off {
                            history.cover = Cover::NotKnown;
                        }
                    }
                }
                Entry::StepOutcome { step, outcome, .. } => {
                    history.outcomes.insert(*step, *outcome);
                }
                // Only "not done" counts: nothing records a step as assumed
                // done, and a filter move is never assumed.
                Entry::OperatorResolved {
                    step,
                    decision: Decision::Reissue,
                    ..
                } => {
                    history.resolved.insert(*step);
                }
                Entry::CommitIntent {
                    frame,
                    attempt,
                    temporary_path,
                    final_path,
                    length,
                    crc32,
                    stop_during_exposure,
                    ..
                } => {
                    history.attempt(*frame, *attempt).intended = Some(Intended {
                        temporary: temporary_path.clone(),
                        final_path: final_path.clone(),
                        length: *length,
                        crc32: *crc32,
                        after_stop: *stop_during_exposure,
                    });
                }
                Entry::FrameSaved {
                    frame,
                    attempt,
                    recovered,
                    ..
                } => {
                    let attempt = history.attempt(*frame, *attempt);
                    attempt.saved = Some(*recovered);
                    // A commit finished after a decision outdates it.
                    attempt.accepted.clear();
                }
                Entry::FindingAccepted {
                    frame,
                    attempt,
                    finding,
                    decision,
                    ..
                } => history
                    .attempt(*frame, *attempt)
                    .accepted
                    .push((*finding, *decision)),
                Entry::FrameNotSaved {
                    frame,
                    attempt,
                    reason,
                    kept_path,
                } => {
                    history.attempt(*frame, *attempt).not_saved =
                        Some((reason.clone(), kept_path.clone()));
                }
                Entry::OperatorResolved { .. }
                | Entry::SessionStarted { .. }
                | Entry::RunStarted {}
                | Entry::SessionEnded { .. }
                // A mark on an attempt: it changes nothing about whether the
                // frame is saved.
                | Entry::GuidingInterrupted { .. } => {}
                Entry::ImageNotKept {
                    reason,
                    kept_path: Some(path),
                } => {
                    history
                        .unclaimed
                        .entry(path.clone())
                        .or_insert_with(|| reason.clone());
                }
                Entry::ImageNotKept {
                    kept_path: None, ..
                } => {}
                Entry::SequencePaused { reason } => {
                    history.last_pause = Some(PauseRecord {
                        at: record.at.clone(),
                        reason: reason.clone(),
                    });
                }
                Entry::TargetCentered {
                    target,
                    ra_hours,
                    dec_degrees,
                    mount_ra_hours,
                    mount_dec_degrees,
                } => {
                    history.centered = Some(CenteredRecord {
                        target: target.clone(),
                        ra_hours: *ra_hours,
                        dec_degrees: *dec_degrees,
                        mount_ra_hours: *mount_ra_hours,
                        mount_dec_degrees: *mount_dec_degrees,
                    });
                }
                // Kept only to be told: a skip does not outlast its sequence
                // (ADR 0067).
                Entry::LightsSkipped { frames, .. } => {
                    history.skipped_lights.extend(frames);
                }
                Entry::OperatorAnswered { .. } => {
                    history.answers.extend(AnsweredRecord::of(record));
                }
                Entry::CoverConfirmed { cover, .. } => {
                    history.cover = match cover {
                        CoverWord::On => Cover::On,
                        CoverWord::Off => Cover::Off,
                    };
                }
            }
        }
        history
    }

    fn attempt(&mut self, frame: FrameId, number: u32) -> &mut Attempt {
        self.attempts.entry((frame, number)).or_default()
    }

    /// Whether a later attempt at the frame has a `commit_intent`, which
    /// makes the final name that attempt's.
    fn name_passed_on(&self, frame: FrameId, number: u32) -> bool {
        self.attempts
            .range((frame, number)..=(frame, u32::MAX))
            .skip(1)
            .any(|(_, later)| later.intended.is_some())
    }
}

/// An accepted finding whose files are no longer this attempt's to judge.
fn as_recorded(
    frame: FrameId,
    number: u32,
    path: Option<String>,
    verified_part: Option<String>,
    (finding, decision): (Finding, FindingDecision),
) -> Accepted {
    let problem = match (finding, path) {
        (Finding::SavedMissingOrChanged, path) => Problem::SavedMissingOrChanged {
            frame,
            attempt: number,
            path,
            changed: decision == FindingDecision::NotTheFrame,
        },
        (Finding::UnexplainedFile, Some(path)) => Problem::UnexplainedFile {
            path,
            attempt: Some((frame, number)),
            verified_part,
        },
        // An unexplained file is only ever accepted with a `commit_intent`.
        (Finding::LostAfterValidation | Finding::UnexplainedFile, _) => {
            Problem::LostAfterValidation {
                frame,
                attempt: number,
            }
        }
    };
    Accepted {
        problem,
        decision,
        superseded: true,
    }
}

/// The names in the session directory that reconcile looks at, relative to it.
#[derive(Default)]
struct Found {
    /// Files in the session directory and in the frame folders.
    frames: Vec<String>,
    quarantine: Vec<String>,
    unclaimed: Vec<String>,
    /// The number and name of each torn copy.
    torn: Vec<(u32, String)>,
}

fn list(
    files: &dyn FileSystem,
    session: &Path,
    folder: &str,
) -> Result<Vec<Listed>, ReconcileError> {
    let path = session.join(folder);
    files.list(&path).map_err(io_error("listing", &path))
}

/// The files directly in `folder`, if it is there.
fn files_in(
    files: &dyn FileSystem,
    session: &Path,
    folder: &str,
) -> Result<Vec<String>, ReconcileError> {
    let path = session.join(folder);
    match files.list(&path) {
        Ok(found) => Ok(found
            .into_iter()
            .filter(|entry| !entry.directory)
            .map(|entry| format!("{folder}/{}", entry.name))
            .collect()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(io_error("listing", &path)(error)),
    }
}

/// Lists the session directory, its frame folders, `quarantine/` and
/// `unclaimed/` (ADR 0021). No other folder is looked into.
fn scan(files: &dyn FileSystem, session: &Path) -> Result<Found, ReconcileError> {
    let mut found = Found::default();
    for entry in list(files, session, "")? {
        let name = entry.name;
        if !entry.directory {
            if let Some(number) = name.strip_prefix(TORN).and_then(|n| n.parse().ok()) {
                found.torn.push((number, name));
            } else {
                found.frames.push(name);
            }
        } else if name == QUARANTINE {
            found.quarantine = files_in(files, session, &name)?;
        } else if name == UNCLAIMED {
            found.unclaimed = files_in(files, session, &name)?;
        } else {
            // A target may be named like a calibration folder, so every
            // pattern that fits is looked at.
            for (prefix, kind) in [("dark_", "darks"), ("bias_", "biases")] {
                if name.starts_with(prefix) {
                    let folder = format!("{name}/{kind}");
                    found.frames.extend(files_in(files, session, &folder)?);
                }
            }
            for filter in list(files, session, &name)? {
                if filter.directory {
                    let folder = format!("{name}/{}/lights", filter.name);
                    found.frames.extend(files_in(files, session, &folder)?);
                }
            }
        }
    }
    found.torn.sort();
    Ok(found)
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The folders of a `commit_intent`, whose paths must be the frame's own, in
/// one folder below the session directory.
fn folders_of(frame: FrameId, number: u32, intended: &Intended) -> Option<Vec<String>> {
    let (folder, name) = intended.final_path.rsplit_once('/')?;
    let folders: Vec<String> = folder.split('/').map(str::to_owned).collect();
    let plain = folders
        .iter()
        .all(|level| !matches!(level.as_str(), "" | "." | ".."));
    let temporary = format!("{folder}/{frame}.a{number}.part");
    (plain && name == format!("{frame}.fits") && intended.temporary == temporary).then_some(folders)
}

fn length(
    files: &dyn FileSystem,
    session: &Path,
    relative: &str,
) -> Result<Option<u64>, ReconcileError> {
    let path = session.join(relative);
    files.length(&path).map_err(io_error("looking at", &path))
}

/// Whether the file has the length and CRC32 that `commit_intent` recorded.
fn matches(
    files: &dyn FileSystem,
    session: &Path,
    relative: &str,
    intended: &Intended,
) -> Result<bool, ReconcileError> {
    let path = session.join(relative);
    let read = || -> io::Result<(u64, u32)> {
        let mut file = files.open_read(&path)?;
        let mut sum = Hasher::new();
        let mut length = 0_u64;
        let mut chunk = vec![0; 1 << 16];
        loop {
            match file.read(&mut chunk) {
                Ok(0) => return Ok((length, sum.finalize())),
                Ok(count) => {
                    sum.update(&chunk[..count]);
                    length += count as u64;
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    };
    let found = read().map_err(io_error("reading", &path))?;
    Ok(found == (intended.length, intended.crc32))
}

/// The most header blocks looked at for a `PVFRAME`.
const HEADER_BLOCKS: usize = 32;

/// The value of the `PVFRAME` card in the file's header: `Ok(None)` if the
/// header, read up to its `END`, has no readable one.
fn header_frame(
    files: &dyn FileSystem,
    session: &Path,
    relative: &str,
) -> Result<Option<String>, ReconcileError> {
    let path = session.join(relative);
    let read = || -> io::Result<Option<String>> {
        let mut file = files.open_read(&path)?;
        let mut block = [0_u8; 2880];
        for _ in 0..HEADER_BLOCKS {
            let mut filled = 0;
            while filled < block.len() {
                match file.read(&mut block[filled..]) {
                    Ok(0) => return Ok(None),
                    Ok(count) => filled += count,
                    Err(error) if error.kind() == ErrorKind::Interrupted => {}
                    Err(error) => return Err(error),
                }
            }
            for card in block.chunks(80) {
                if card.starts_with(b"END     ") {
                    return Ok(None);
                }
                if let Some(rest) = card.strip_prefix(b"PVFRAME = '") {
                    let end = rest.iter().position(|&byte| byte == b'\'');
                    return Ok(end
                        .and_then(|end| std::str::from_utf8(&rest[..end]).ok())
                        .map(|value| value.trim_end().to_owned()));
                }
            }
        }
        Ok(None)
    };
    read().map_err(io_error("reading", &path))
}

fn milliseconds(since: Instant) -> u64 {
    u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// A commit to finish once nothing is found that stops it.
struct Recovery {
    frame: FrameId,
    attempt: u32,
    folders: Vec<String>,
    temporary: String,
    final_path: String,
    /// The file already has its final name.
    renamed: bool,
}

impl Recovery {
    /// The file that is verified and on disk now.
    fn present(&self) -> &str {
        if self.renamed {
            &self.final_path
        } else {
            &self.temporary
        }
    }

    /// Steps 6 to 8 of the frame commit, or 7 and 8 after a rename. The folder
    /// rule applies first (ADR 0021).
    fn finish(&self, journal: &Journal, files: &dyn FileSystem) -> Result<(), ReconcileError> {
        let session = journal.directory();
        let folder = session.join(self.folders.join("/"));
        folders::make_durable(files, session, &self.folders).map_err(|error| match error {
            Unprepared::Create(error) => io_error("creating", &folder)(error),
            Unprepared::Sync(error) => io_error("syncing the folders of", &folder)(error),
        })?;
        let mut durations = Durations::new();
        if !self.renamed {
            let start = Instant::now();
            let named = session.join(&self.final_path);
            files
                .rename_new(&session.join(&self.temporary), &named)
                .map_err(io_error("renaming to", &named))?;
            durations.insert("rename".to_owned(), milliseconds(start));
            crash::reached(CrashPoint::AfterRename);
        }
        let start = Instant::now();
        files
            .sync_dir(&folder)
            .map_err(io_error("syncing", &folder))?;
        durations.insert("folder_sync".to_owned(), milliseconds(start));
        crash::reached(CrashPoint::AfterDirSync);
        record(
            journal,
            Entry::FrameSaved {
                frame: self.frame,
                attempt: self.attempt,
                recovered: true,
                durations_ms: durations,
            },
        )
    }
}

fn record(journal: &Journal, entry: Entry) -> Result<(), ReconcileError> {
    journal
        .append(entry)
        .wait()
        .map_err(ReconcileError::Journal)
}

/// Records `run_started` and the unknown step outcomes, then makes the files
/// and the journal agree. On an error the session stops: the journal is
/// dropped, and the next start reconciles again.
///
/// This blocks; call it off the async executor's threads.
pub fn reconcile(
    opened: Opened,
    files: &dyn FileSystem,
) -> Result<(Journal, Report), ReconcileError> {
    let mut history = History::read(&opened);
    let journal = opened.journal;
    record(&journal, Entry::RunStarted {})?;
    for &step in history.steps.keys() {
        if let btree_map::Entry::Vacant(outcome) = history.outcomes.entry(step) {
            record(
                &journal,
                Entry::StepOutcome {
                    step,
                    outcome: RecordedResult::Unknown,
                    reported: NO_OUTCOME.to_owned(),
                },
            )?;
            outcome.insert(RecordedResult::Unknown);
        }
    }

    let session = journal.directory().to_owned();
    let found = scan(files, &session)?;
    let mut frames = Vec::new();
    let mut problems = Vec::new();
    let mut accepted = Vec::new();
    let mut recoveries = Vec::new();
    // The final names that a saved or a pending attempt accounts for.
    let mut explained = BTreeSet::new();

    for (&(frame, number), attempt) in &history.attempts {
        let mut report = |status| {
            frames.push(FrameReport {
                frame,
                attempt: number,
                status,
            });
        };
        let intended = match &attempt.intended {
            Some(intended) => Some((
                intended,
                folders_of(frame, number, intended).ok_or(ReconcileError::Paths {
                    frame,
                    attempt: number,
                })?,
            )),
            None => None,
        };
        if let Some(&last) = attempt.accepted.last()
            && attempt.not_saved.is_none()
            && history.name_passed_on(frame, number)
        {
            let path = intended
                .as_ref()
                .map(|(intended, _)| intended.final_path.clone());
            // Still the attempt's own verified `.part`, if it is there.
            let verified_part = match &intended {
                Some((intended, _))
                    if last.0 == Finding::UnexplainedFile
                        && length(files, &session, &intended.temporary)?.is_some()
                        && matches(files, &session, &intended.temporary, intended)? =>
                {
                    Some(intended.temporary.clone())
                }
                _ => None,
            };
            accepted.push(as_recorded(frame, number, path, verified_part, last));
        } else if let Some(recovered) = attempt.saved {
            let path = intended.map(|(intended, _)| {
                explained.insert(intended.final_path.clone());
                (intended.final_path.clone(), intended.length)
            });
            let found = match &path {
                Some((path, _)) => length(files, &session, path)?,
                None => None,
            };
            match path {
                Some((path, recorded)) if found == Some(recorded) => {
                    report(Status::Saved { path, recovered });
                }
                path => problems.push(Problem::SavedMissingOrChanged {
                    frame,
                    attempt: number,
                    path: path.map(|(path, _)| path),
                    changed: found.is_some(),
                }),
            }
        } else if let Some((reason, kept)) = &attempt.not_saved {
            let kept = match kept {
                Some(path) if length(files, &session, path)?.is_some() => Some(path.clone()),
                Some(_) => None,
                // The removal of a partial file is not synced, so a loss of
                // power can bring the file back.
                None => {
                    let part = format!("{frame}.a{number}.part");
                    let back = found.frames.iter().find(|path| file_name(path) == part);
                    back.cloned()
                }
            };
            report(match kept {
                Some(path) if path.starts_with("quarantine/") => Status::QuarantinedKept { path },
                Some(path) => Status::UnverifiedKept { path },
                None => Status::NotSaved {
                    reason: reason.clone(),
                },
            });
        } else if let Some((intended, folders)) = intended {
            explained.insert(intended.final_path.clone());
            let renamed = length(files, &session, &intended.final_path)?.is_some();
            let present = if renamed {
                &intended.final_path
            } else {
                &intended.temporary
            };
            if !renamed && length(files, &session, present)?.is_none() {
                problems.push(Problem::LostAfterValidation {
                    frame,
                    attempt: number,
                });
            } else if matches(files, &session, present, intended)? {
                recoveries.push(Recovery {
                    frame,
                    attempt: number,
                    folders,
                    temporary: intended.temporary.clone(),
                    final_path: intended.final_path.clone(),
                    renamed,
                });
            } else if renamed {
                let part = &intended.temporary;
                let verified_part = if length(files, &session, part)?.is_some()
                    && matches(files, &session, part, intended)?
                {
                    Some(part.clone())
                } else {
                    None
                };
                problems.push(Problem::UnexplainedFile {
                    path: intended.final_path.clone(),
                    attempt: Some((frame, number)),
                    verified_part,
                });
            } else {
                let path = intended.temporary.clone();
                record(
                    &journal,
                    Entry::FrameNotSaved {
                        frame,
                        attempt: number,
                        reason: "the file does not match its commit_intent".to_owned(),
                        kept_path: Some(path.clone()),
                    },
                )?;
                report(Status::UnverifiedKept { path });
            }
        } else {
            // Only an exposure's intent: any file for it is unverified.
            let stem = format!("{frame}.a{number}");
            let part = format!("{stem}.part");
            let quarantined = found.quarantine.iter().find(|path| {
                let name = file_name(path);
                name == part || name == format!("{stem}.fits")
            });
            let kept =
                quarantined.or_else(|| found.frames.iter().find(|path| file_name(path) == part));
            if let Some(path) = kept {
                record(
                    &journal,
                    Entry::FrameNotSaved {
                        frame,
                        attempt: number,
                        reason: "a file without a commit_intent was found at restart".to_owned(),
                        kept_path: Some(path.clone()),
                    },
                )?;
                let path = path.clone();
                report(if quarantined.is_some() {
                    Status::QuarantinedKept { path }
                } else {
                    Status::UnverifiedKept { path }
                });
            } else {
                let outcome = attempt.step.and_then(|step| history.outcomes.get(&step));
                report(match outcome {
                    Some(RecordedResult::Done | RecordedResult::Failed) => Status::NotSaved {
                        reason: NO_FRAME.to_owned(),
                    },
                    Some(RecordedResult::Unknown) | None => Status::Interrupted,
                });
            }
        }
    }

    // A `.part` is explained by any record of its attempt, wherever it is.
    let parts: BTreeSet<String> = history
        .attempts
        .keys()
        .map(|(frame, number)| format!("{frame}.a{number}.part"))
        .collect();
    for path in &found.frames {
        let name = file_name(path);
        let unexplained = (name.ends_with(".fits") && !explained.contains(path))
            || (name.ends_with(".part") && !parts.contains(name));
        if unexplained {
            problems.push(Problem::UnexplainedFile {
                path: path.clone(),
                attempt: None,
                verified_part: None,
            });
        }
    }

    let mut name_disagreements = Vec::new();
    for path in &found.frames {
        if let Some(named) = file_name(path).strip_suffix(".fits") {
            let header = header_frame(files, &session, path)?;
            if header.as_deref() != Some(named) {
                name_disagreements.push(NameDisagreement {
                    path: path.clone(),
                    named: named.to_owned(),
                    header,
                });
            }
        }
    }
    name_disagreements.sort_by(|a, b| a.path.cmp(&b.path));

    // A decision holds while the finding is as it said: a file that appears
    // after "gone", for one, is a finding again.
    problems.retain(|problem| {
        let held = problem
            .answer()
            .filter(|&(frame, number, finding, decision)| {
                history.attempts[&(frame, number)]
                    .accepted
                    .contains(&(finding, decision))
            });
        if let Some((.., decision)) = held {
            accepted.push(Accepted {
                problem: problem.clone(),
                decision,
                superseded: false,
            });
        }
        held.is_none()
    });
    accepted.sort_by_key(|one| one.problem.order());

    // With a problem, no frame file is changed.
    for recovery in recoveries {
        let status = if problems.is_empty() {
            recovery.finish(&journal, files)?;
            Status::Saved {
                path: recovery.final_path.clone(),
                recovered: true,
            }
        } else {
            Status::Waiting {
                path: recovery.present().to_owned(),
            }
        };
        frames.push(FrameReport {
            frame: recovery.frame,
            attempt: recovery.attempt,
            status,
        });
    }
    frames.sort_by_key(|report| (report.frame, report.attempt));

    let unknown_steps = history
        .steps
        .into_iter()
        .filter(|(step, _)| {
            history.outcomes.get(step) == Some(&RecordedResult::Unknown)
                && !history.resolved.contains(step)
        })
        .collect();
    let unclaimed = found
        .unclaimed
        .iter()
        .map(|path| UnclaimedFile {
            path: path.clone(),
            journal: match history.unclaimed.get(path) {
                Some(reason) => InJournal::NotKept {
                    reason: reason.clone(),
                },
                None => InJournal::NoRecord,
            },
        })
        .collect();
    let mut set_aside = found.quarantine;
    set_aside.extend(found.unclaimed);
    let stopped_during = history
        .attempts
        .iter()
        .filter(|(_, attempt)| {
            attempt
                .intended
                .as_ref()
                .is_some_and(|intended| intended.after_stop)
        })
        .map(|(attempt, _)| *attempt)
        .collect();
    let report = Report {
        frames,
        stopped_during,
        problems,
        accepted,
        unknown_steps,
        set_aside,
        unclaimed,
        name_disagreements,
        torn_journals: found.torn.into_iter().map(|(_, name)| name).collect(),
        last_pause: history.last_pause,
        cover: history.cover,
        centered: history.centered,
        light_sides: history.light_sides,
        answers: history.answers,
        skipped_lights: history.skipped_lights,
    };
    Ok((journal, report))
}
