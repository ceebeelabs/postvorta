# 0083. Offer the flip on more pauses

- Status: Proposed
- Date: 2026-12-11

## Context

[ADR 0011](0011-confirmed-meridian-flip.md) has the flip offered while the sequence is paused on `no_room` or `flip_needed`. [ADR 0054](0054-flip-after-a-restart-from-the-journals-centered-target.md) lets a restart adopt the journal's record of a centered target, so a target can be on the mount, past `H_min` with the mount on the west side, while the sequence is paused for another reason. Issue #365 asks to offer the flip there too. The gate's `ask_flip` checks the real preconditions (known mount, tracking, PIER_WEST, TARGETPIERSIDE AUTO, past `H_min`, a held or adopted target); the pause kind is only a filter in front of it.

## Decision

We will also offer the flip on `not_centered`, `guider_lost` and `recalibration_offered`, and on no other pause. The gate's preconditions stay as they are. Only one question is open at a time: on `guider_lost` and `recalibration_offered` the question the pause already asks stays first, and the flip is offered once no other question is open. On `not_centered` it is the pause's question. When the gate does not offer it, nothing is said on these pauses.

We will not write a `target_centered` record after a flip: nothing would read it, since the gate offers a flip only from the west side and a second flip is out of scope. We will not add a tolerance of its own for the adopted position: that waits for a bench result of the guiding drift.

## Considered options

- **A named list (chosen).** On these the mount is known and tracking, and the pause is not the flip's own failure.
- **Every pause where the gate allows it.** Includes `flip_failed`, `not_tracking` and `path_stopped`, which leave the mount unknown or stopped, where the operator confirms the mount first.
- **Whenever paused with a target.** Same objection, wider.

## Consequences

The flip can be offered after a restart on pauses other than the two of ADR 0011. Not checked on hardware: whether a real mount's position stays within the centering tolerance after guiding or dither and a restart. Follow-ups: the post-flip record and the separate tolerance, when a consumer or a bench result exists.

## References

Issue #365; [ADR 0011](0011-confirmed-meridian-flip.md); [ADR 0054](0054-flip-after-a-restart-from-the-journals-centered-target.md).
