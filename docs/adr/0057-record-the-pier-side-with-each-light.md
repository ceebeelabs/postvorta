# 0057. Record the pier side with each light

- Status: Proposed
- Date: 2026-12-09

## Context

A go-to that would be the meridian flip of a target being imaged is refused: only the flip step makes it (ADR 0011). That needs the side of the pier the target was imaged on. The core holds it only for the run, so after a restart every target already imaged counted as imaged on the west side (issue #259). A target imaged on the east side, past the meridian, was then refused when the mount was on the west side, though a go-to to it flips nothing.

## Decision

**The side goes into the exposure's intent.** The `step_intent` of a light's `exposure` has `pier_side`, `west` or `east`, as the mount reported it, settled, when the frame was prepared (format version 10). It is left out where there was no settled report and with no mount, and darks and bias frames have none. It is written and synced with the intent, so the frame commit (ADR 0006) is unchanged.

**After a restart** the side of a target is the one with its latest light exposure in the journal. If that one has none, the target has no recorded side, whatever earlier ones had, and counts as imaged on the west side if any exposure of it was attempted, as before. A side the run itself establishes by centering the target outranks the journal's.

**It approves nothing.** The recorded side only lifts the assumption that the target was imaged on the west side. The operator still confirms the mount (ADR 0010) and approves the target, and the gate still refuses what it refused.

## Considered options

- **A field of the exposure's intent (chosen).** One synced line holds the frame and its side.
- **A field of `commit_intent`.** A frame that was exposed and not committed would count as imaged with no side, and the commit path would change.
- **A record of its own.** It would have to be joined to the exposure, and a stop between the two would separate them.
- **The side in `target_centered`.** It records a centering, not a frame, and the flip's own centering writes none.

## Consequences

- A target whose latest light was taken on the east side is not refused as a flip after a restart.
- Journals written before this record keep the earlier behavior. An older core refuses a journal that holds the field.
- The record is of frames. A target centered on the west side after its latest light, with no light taken there before a restart, still has the earlier side. The go-to still needs the operator's approval, which shows the side expected.
- Whether a real mount's driver reports the side as the fakes do was not checked on hardware.

## References

ADRs 0006, 0010, 0011, 0054; docs/03-guiding.md, "The sequence"; docs/06-session-journal.md; issue #259.
