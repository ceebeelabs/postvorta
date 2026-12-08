# 0048. What stands a tracking cutoff down

- Status: Proposed
- Date: 2026-12-08

## Context

Once the cutoff of ADR 0011 or ADR 0037 has begun, the core sends no go-to, tracking on, guide or dither. Nothing in the code before this record lifted that, so a session went on only after a restart of the core (issue #275). After a restart the mount is unknown, and once the operator confirms it nothing is refused (ADR 0010).

## Decision

**What stands it down.** Only the operator does:

- **The confirmed meridian flip** (ADR 0011). The flip step stands the cutoff down when it sends the confirmed flip. It is built with issue #138.
- **A confirmation that the mount is stopped.** An unknown mount that the operator confirms from reports of tracking off, with both axes stopped, stands the cutoff down. For a mount that is already known to be stopped, which is how a cutoff normally leaves it, the core asks the operator the same, and the answer lapses with anything that happens to the mount meanwhile.

**Only a finished cutoff.** One whose steps are still being taken is not stood down: it keeps its targets, limit and deadline, as ADR 0044 says.

**A mount confirmed tracking** does not stand it down. The limit is checked again from what then counts, with new alerts (ADR 0037), and the refusals stay. To go on, the operator stops the mount first.

**What then counts.** A stand-down is a confirmation in the sense of ADR 0044: earlier targets, a target handed to the cutoff among them, and the position read before it no longer count. A stopped mount has no limit from its position; the next go-to or tracking gets a new cutoff.

**Nothing is sent** by standing down, and nothing turns tracking on. An unknown mount cannot be stood down by any other means than the confirmation of its reports, and gets no command. This amends ADR 0011 and ADR 0037.

## Considered options

- **The confirmed flip, or a confirmation of a stopped mount (chosen).** A restart followed by the same confirmation already lifts the refusals; this does it without the restart.
- **Only the confirmed flip.** A session whose flip was missed, or that has another target to image, could go on only after a restart. The flip step is not built yet.
- **Any confirmation, a tracking mount too.** A mount found tracking after a cutoff is a sign that tracking off did not hold.
- **Stand down on its own once tracking is confirmed off.** Lets the core move the mount with nobody having looked at it.

## Consequences

- The operator can go on after a cutoff. The gate's other refusals still apply: a go-to that changes pier side needs the operator's approval, and one that would flip is refused.
- A sequence does not send a target that it imaged on the west side again once it is at the meridian: only the flip step does. That check is the sequence's, not the gate's.
- A stopped mount is judged from the driver's tracking state and motor lights. This rests on source reading ([mount control](../02-mount.md), section 5) and tests against a fake; nothing was checked on hardware.
- Revisit when issue #138 is built, and after bench check 9.

## References

ADRs 0010, 0011, 0024, 0037, 0044; issues #138, #275.
