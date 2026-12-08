//! The time budget before the tracking cutoff (ADR 0011, ADR 0037;
//! docs/02-mount.md, "Time budget"): an exposure starts only if it and the
//! margin fit before the cutoff begins, checked after dithering and settling,
//! right before the exposure. On the first side of the pier it holds for the
//! lights of a target that is to be flipped, on the second for every exposure.
//!
//! [`fits`] and [`second_side_fits`] make the check and return [`Fits`], which
//! [`crate::Capture::light_fitting`] takes.

use std::time::{Duration, Instant};

use postvorta_model::{IntentJournal, MountControl, MountStatus, OfDate};
use postvorta_motion::{Attachment, Clock, MotionGate, NoRoom, Plan, Refusal};

/// The proof that an exposure of one length fitted before the cutoff when it
/// was checked.
#[derive(Clone, Copy, Debug, PartialEq)]
#[must_use]
pub struct Fits {
    seconds: f64,
    /// The latest moment the exposure may be sent.
    start_by: Instant,
}

impl Fits {
    /// The exposure the check was made for.
    pub fn seconds(&self) -> f64 {
        self.seconds
    }

    /// The latest moment the exposure may be sent.
    pub fn start_by(&self) -> Instant {
        self.start_by
    }
}

/// Checks that an exposure of `seconds` and `margin` fit before the cutoff
/// begins: on the west side for the `target` that is to be flipped, on the
/// east side by the second side's limit. An unknown mount, an unsettled
/// reading, a negative or non-finite length and an exposure that does not fit
/// are refused.
pub fn fits<M, J, S, C, G>(
    gate: &MotionGate<M, J, S, C, G>,
    plan: &Plan,
    target: OfDate,
    seconds: f64,
    margin: Duration,
) -> Result<Fits, Refusal>
where
    M: MountControl,
    J: IntentJournal,
    S: MountStatus,
    C: Clock,
    G: Attachment,
{
    let exposure = length(seconds)?;
    let left = gate.exposure_room(plan, target, exposure, margin)?;
    Ok(proof(gate, seconds, left - exposure - margin))
}

/// The check of the second side alone, for an exposure that is not a light of
/// a target: a centering image, a dark or a bias. `None` on the west side,
/// where no budget applies to it. An unknown mount is refused.
pub fn second_side_fits<M, J, S, C, G>(
    gate: &MotionGate<M, J, S, C, G>,
    plan: &Plan,
    seconds: f64,
    margin: Duration,
) -> Result<Option<Fits>, Refusal>
where
    M: MountControl,
    J: IntentJournal,
    S: MountStatus,
    C: Clock,
    G: Attachment,
{
    let exposure = length(seconds)?;
    let left = gate.second_side_room(plan, exposure, margin)?;
    Ok(left.map(|left| proof(gate, seconds, left - exposure - margin)))
}

fn length(seconds: f64) -> Result<Duration, Refusal> {
    Duration::try_from_secs_f64(seconds).map_err(|_| Refusal::NoRoom(NoRoom::NotALength))
}

fn proof<M, J, S, C, G>(gate: &MotionGate<M, J, S, C, G>, seconds: f64, spare: Duration) -> Fits
where
    M: MountControl,
    J: IntentJournal,
    S: MountStatus,
    C: Clock,
    G: Attachment,
{
    Fits {
        seconds,
        start_by: gate.now() + spare,
    }
}
