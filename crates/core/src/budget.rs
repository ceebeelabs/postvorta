//! The time budget before the meridian (ADR 0011; docs/02-mount.md, "Time
//! budget"): an exposure starts only if it and the margin fit before the
//! tracking cutoff begins, checked after dithering and settling, right before
//! the exposure.
//!
//! [`fits`] makes the check and returns [`Fits`], which
//! [`crate::Capture::light_fitting`] takes. The sequence that calls it comes
//! with its own issue.

use std::time::Duration;

use postvorta_model::{IntentJournal, MountControl, MountStatus, OfDate};
use postvorta_motion::{Attachment, Clock, MotionGate, NoRoom, Plan, Refusal};

/// The proof that an exposure of one length fitted before the cutoff when it
/// was checked.
#[derive(Clone, Copy, Debug, PartialEq)]
#[must_use]
pub struct Fits {
    seconds: f64,
}

impl Fits {
    /// The exposure the check was made for.
    pub fn seconds(&self) -> f64 {
        self.seconds
    }
}

/// Checks that an exposure of `seconds` and `margin` fit before the cutoff
/// begins, for the `target` that is to be flipped. Nothing is checked of a
/// mount that is on the east side. An unknown mount, an unsettled reading, a
/// negative or non-finite length and an exposure that does not fit are
/// refused.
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
    let exposure =
        Duration::try_from_secs_f64(seconds).map_err(|_| Refusal::NoRoom(NoRoom::NotALength))?;
    gate.exposure_room(plan, target, exposure, margin)?;
    Ok(Fits { seconds })
}
