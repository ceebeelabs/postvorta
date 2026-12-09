# 0054. Offer the flip after a restart for the target the journal records as centered

- Status: Proposed
- Date: 2026-12-09

## Context

The flip is offered only for the target the sequence centered in this run (ADR 0011). After a restart the core holds no target, so a mount on the first side past the meridian cannot be flipped from Postvorta (issue #334). Every restart makes the mount unknown (ADR 0010), and a confirmation is never carried across one. A target the core held before the restart is therefore a claim about a mount nobody has looked at since.

## Decision

**Nothing is held after a restart.** The core treats no target as held until the operator has confirmed the mount (ADR 0010). The journal's record is only a claim until then, and the flip is not offered.

**What is recorded.** The sequence writes a `target_centered` record (format version 9) when a centering it began has ended: the target's name and J2000 position from the plan, and the position the mount reported, in the epoch of date, at that moment. Reconcile reports the latest such record. Any later `goto`, `flip`, `tracking_on`, `tracking_off` or `stop` step in the journal withdraws it, whatever its outcome: the mount may no longer be there. Guiding steps do not withdraw it.

**What the confirmation adopts.** When the operator confirms the mount after the core started, the record becomes the target the flip goes to only if the mount is known and tracking, and reports a settled position within the centering tolerance of the recorded one. Otherwise nothing is adopted, and the interface says why. The adopted target serves the flip only: the sequence still approves and centers its targets as before. It lapses like a held target: any interruption of the mount or command outside the sequence ends it, and it ends with the flip or the next go-to.

**The offer.** From there the offer is the gate's, under the same preconditions as before (`ask_flip`): a known, tracking mount on `PIER_WEST`, `TARGETPIERSIDE` `AUTO`, the target past `H_min` and the margin, and only on a `no_room` or `flip_needed` pause. A mount that is not within the tolerance of where it was centered is treated as it was before this record: a go-to to its target is a new target for the operator to approve.

## Considered options

- **Adopt the target from the journal after the operator's confirmation, if the mount still reports being on it (chosen).** It needs one record, and the confirmation and the reports decide.
- **Derive it from the last `goto` of the journal.** The goto's target is the centering's own correction, not the plan's target, and says nothing of whether the centering ended.
- **Hold the target from the plan's current block alone.** The sequence never centered it in this run, and the mount may be anywhere.
- **Keep the target across a restart without a confirmation.** Rejected by rule 1 of the charter.
- **Offer the flip from the mount's report alone, with no target.** It would flip to wherever the mount points, with nothing to say it is the target.

## Consequences

- A restart on the first side past the meridian, with the target centered and the mount undisturbed, can be flipped from the interface after the operator confirms the mount.
- A centering that was begun and killed, or a mount moved by anything else, leaves no flip offered, with the reason shown.
- The tolerance is the centering tolerance. Drift from guiding or dither beyond it keeps the flip from being offered after a restart; the operator then approves a go-to as for a new target. Whether the reported position of a real mount stays within it was not checked on hardware.
- Journals written before this record have none: no flip is offered after a restart, as before.
- Not decided here, and left as follow-ups of issue #334: offering the flip on pauses other than `no_room` and `flip_needed`; the calibration reused after a flip without a pier-side check (ADR 0016, bench check of issue #102); the crash point `during_flip` that lives in a test-only wrapper; an ADR for the interpretation decisions in docs/02-mount.md.

## References

ADRs 0010, 0011, 0016, 0044; docs/02-mount.md, section 5 and "The meridian flip, as built"; docs/06-session-journal.md; issues #138, #320, #334.
