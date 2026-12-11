# 0083. Offer the flip on a lost guider

- Status: Proposed
- Date: 2026-12-11

## Context

[ADR 0011](0011-confirmed-meridian-flip.md) has the flip offered while the sequence is paused on `no_room` or `flip_needed`. [ADR 0054](0054-flip-after-a-restart-from-the-journals-centered-target.md) lets a restart adopt the journal's record of a centered target, so a target can be on the mount, past `H_min` with the mount on the west side, while the sequence is paused for another reason. Issue #365 asks to offer the flip there too. The gate's `ask_flip` checks the real preconditions (known mount, tracking, PIER_WEST, TARGETPIERSIDE AUTO, past `H_min`, a held or adopted target); the pause kind is only a filter in front of it.

## Decision

We will also offer the flip on `guider_lost`, and on no other new pause. The gate's preconditions stay as they are. The mount's own question comes first: when PHD2's connection is gone its questions cannot be read, and then the flip is asked if the gate offers it. When it does not, nothing is said. With PHD2 gone the flip cannot stop its capture first, so a confirmation is refused and nothing is sent to the mount.

We will not list `not_centered` or `recalibration_offered`, because the running app cannot offer the flip on them:

- `not_centered`: a failed centering clears the held target and the adopted one, so the gate has no target to flip from and always refuses.
- `recalibration_offered`: its question (the recalibration, or the calibration check) is always open, and answering it runs the sequence on; the flip is then offered by the pause that follows, such as `no_room`, as before.

We will not write a `target_centered` record after a flip: nothing would read it, since the gate offers a flip only from the west side and a second flip is out of scope. We will not add a tolerance of its own for the adopted position: that waits for a bench result of the guiding drift.

## Considered options

- **`guider_lost` only (chosen).** The mount is known and tracking, the pause is not the flip's own failure, and the offer is reachable through the API.
- **Also `not_centered` and `recalibration_offered`.** Not reachable, as above; listing them would only be dead code.
- **Every pause where the gate allows it.** Includes `flip_failed`, `not_tracking` and `path_stopped`, which leave the mount unknown or stopped, where the operator confirms the mount first.
- **Whenever paused with a target.** Same objection, wider.

## Consequences

The flip can be offered on a lost guider whose PHD2 connection is gone, besides the two pauses of ADR 0011. Not checked on hardware: whether a real mount's position stays within the centering tolerance after guiding or dither and a restart. Follow-ups: the post-flip record and the separate tolerance, when a consumer or a bench result exists.

## References

Issue #365; [ADR 0011](0011-confirmed-meridian-flip.md); [ADR 0054](0054-flip-after-a-restart-from-the-journals-centered-target.md).
