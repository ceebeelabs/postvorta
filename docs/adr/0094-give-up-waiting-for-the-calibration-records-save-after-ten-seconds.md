# 0094. Give up waiting for the calibration record's save after ten seconds

- Status: Accepted
- Date: 2026-12-12

## Context

When the operator confirms a calibration's check, the core saves the record in the support folder before it answers ([ADR 0016](0016-guiding-around-slews-and-flips.md)). Meanwhile it takes only Stop. The save had no limit, so a disk that hangs held the core for good ([#559](https://github.com/ceebeelabs/postvorta/issues/559)). [ADR 0093](0093-give-up-opening-a-session-when-the-data-root-does-not-answer.md) bounds work on the data root and leaves this save out.

## Decision

We will wait 10 seconds for the calibration record's save, and then give up waiting for it.

- The limit is on the whole save, not on each file operation: it is one small file, whose size does not grow with a session. The time is the one ADR 0093 uses. It is a choice, not a measurement: no disk was timed.
- The answer is refused, saying that whether the record was saved is not known, and the question is asked again.
- The save runs on a thread of its own and is left waiting. If it returns, the operator is told what became of it. One that succeeded is taken into use, and the question is withdrawn.
- While it has not returned, another check is refused at once, and no recalibrating `guide` is sent: the record must be removed first, and the late save could put it back.

## Considered options

- **Give up waiting and take a late result (chosen).** The record in memory stays as the one on disk.
- **Ignore a late success.** The record would be on disk and not in memory, and the next run would use what this one said it had not saved.
- **A limit on each file operation, with none made after giving up, as ADR 0093.** It stops a late rename, at the cost of watching a second store for a file of one size.

## Consequences

A hung disk no longer holds the core at this check. The operator's answer is not recorded in the journal when the save is given up, even if it succeeds later.

The guard against removing the record is kept by the PHD2 client that saves it. A client made later for the same folder does not know of the save, which could then finish after that client removed or replaced the record, or write into its part file. A record put back that way is used only if PHD2's profile and calibration data equal it, on its own pier side ([ADR 0016](0016-guiding-around-slews-and-flips.md)); one that cannot be read is no record.

Not bounded: the read of the record when the mount is claimed, and its removal before a recalibration. How a hung disk behaves was not checked.

## References

- [Guiding](../03-guiding.md)
- [ADR 0030](0030-runtime-and-capture-independence.md)
