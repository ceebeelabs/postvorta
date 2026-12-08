//! How the latest attempt at each frame ended, from the records as they are
//! written, so that a running core says of an attempt what the journal says.

use std::collections::BTreeMap;

use postvorta_model::FrameId;

use super::record::{Entry, RecordedResult, RecordedStep};
use crate::reconcile::{NO_FRAME, Status};

/// What `commit_intent` without an end means before a restart has looked.
const UNFINISHED: &str = "the commit did not finish, and a restart checks its file";

#[derive(Default)]
struct Attempt {
    number: u32,
    step: Option<u64>,
    outcome: Option<RecordedResult>,
    intended: bool,
    saved: bool,
    /// `frame_not_saved`: the reason and the path of a file kept.
    not_saved: Option<(String, Option<String>)>,
}

#[derive(Default)]
pub(super) struct Attempts(BTreeMap<FrameId, Attempt>);

impl Attempts {
    /// The attempt a record is about, unless a later one has taken its place.
    fn of(&mut self, frame: FrameId, number: u32) -> Option<&mut Attempt> {
        let latest = self.0.entry(frame).or_default();
        if number > latest.number {
            *latest = Attempt {
                number,
                ..Attempt::default()
            };
        }
        (number == latest.number).then_some(latest)
    }

    pub fn note(&mut self, entry: &Entry) {
        match entry {
            Entry::StepIntent {
                step,
                command: RecordedStep::Exposure { frame, attempt, .. },
                ..
            } => {
                if let Some(one) = self.of(*frame, *attempt) {
                    one.step = Some(*step);
                }
            }
            Entry::StepOutcome { step, outcome, .. } => {
                if let Some(one) = self.0.values_mut().find(|one| one.step == Some(*step)) {
                    one.outcome = Some(*outcome);
                }
            }
            Entry::CommitIntent { frame, attempt, .. } => {
                if let Some(one) = self.of(*frame, *attempt) {
                    one.intended = true;
                }
            }
            Entry::FrameSaved { frame, attempt, .. } => {
                if let Some(one) = self.of(*frame, *attempt) {
                    one.saved = true;
                }
            }
            Entry::FrameNotSaved {
                frame,
                attempt,
                reason,
                kept_path,
            } => {
                if let Some(one) = self.of(*frame, *attempt) {
                    one.not_saved = Some((reason.clone(), kept_path.clone()));
                }
            }
            _ => {}
        }
    }

    pub fn last(&self, frame: FrameId) -> Option<(u32, String)> {
        let one = self.0.get(&frame)?;
        if one.saved {
            return None;
        }
        let status = match (&one.not_saved, one.outcome) {
            (Some((_, Some(path))), _) if path.starts_with("quarantine/") => {
                Status::QuarantinedKept { path: path.clone() }
            }
            (Some((_, Some(path))), _) => Status::UnverifiedKept { path: path.clone() },
            (Some((reason, None)), _) => Status::NotSaved {
                reason: reason.clone(),
            },
            (None, _) if one.intended => Status::NotSaved {
                reason: UNFINISHED.to_owned(),
            },
            (None, Some(RecordedResult::Done | RecordedResult::Failed)) => Status::NotSaved {
                reason: NO_FRAME.to_owned(),
            },
            (None, Some(RecordedResult::Unknown) | None) => Status::Interrupted,
        };
        Some((one.number, status.to_string()))
    }
}
