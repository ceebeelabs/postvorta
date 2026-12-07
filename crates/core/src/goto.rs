//! Go-to a target in J2000 (ADR 0013): converted to the epoch of date here,
//! for this command, and handed to the motion gate, which checks the mount
//! and sends it. The core holds no mount command of its own.
//!
//! The crates read no clock: the caller passes the UTC time of the command.

use postvorta_astro::{Utc, to_of_date};
use postvorta_model::{IntentJournal, J2000, MountControl, MountStatus, PierSide};
use postvorta_motion::{Attachment, Clock, Executed, MotionGate, Prediction, Refusal};

/// What a go-to to `target` would do at `at`: the side it is expected to end
/// on, to show the operator before they approve a new target that changes it.
pub fn predict<M, J, S, C, G>(
    gate: &MotionGate<M, J, S, C, G>,
    target: J2000,
    at: Utc,
) -> Result<Prediction, Refusal>
where
    M: MountControl,
    J: IntentJournal,
    S: MountStatus,
    C: Clock,
    G: Attachment,
{
    gate.predict(to_of_date(target, at))
}

/// Slews to `target` and tracks it: the target is converted to the epoch of
/// date at `at`, and the gate then refuses or sends the go-to
/// ([`MotionGate::goto`], which with a guider attached stops PHD2's capture first). `approved_side` is the operator's approval of this
/// target for the side [`predict`] showed, needed only when it changes sides.
pub async fn goto<M, J, S, C, G>(
    gate: &MotionGate<M, J, S, C, G>,
    target: J2000,
    at: Utc,
    approved_side: Option<PierSide>,
    command_id: Option<&str>,
) -> Result<Executed, Refusal>
where
    M: MountControl,
    J: IntentJournal,
    S: MountStatus,
    C: Clock,
    G: Attachment,
{
    gate.goto(to_of_date(target, at), approved_side, command_id)
        .await
}
