# 0012. Center by offset, without sync

- Status: Proposed
- Date: 2026-12-05

## Context

By default, each EQMod sync appends a point to a driver-side model that corrects later go-tos and reported positions, and can persist through a saved file. A wrong solve stays in it. Source reading; bench check 8 is open.

## Decision

We will center by adding the solved error to the commanded coordinates, holding the offset in the core, with a bounded number of attempts and a stop if the error grows. Postvorta does not send sync in the alpha. If it finds sync points or a sync delta in the driver, it reports them and asks the operator to acknowledge them before the session, and never clears them automatically.

## Considered options

- **Offset (chosen).** Leaves no state in the mount.
- **Sync then go-to.** Rejected as default: persistent, shared, and hard to undo selectively.
- **Offer both.** Deferred.

## Consequences

The mount's reported position keeps its pointing error, so the core relies on solves and the intended target. Each new target converges from scratch. Revisit if bench check 8 shows the loop does not converge.

## References

[Mount control](../02-mount.md), section 4.
