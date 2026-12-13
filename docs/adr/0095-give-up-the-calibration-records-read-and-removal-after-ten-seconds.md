# 0095. Give up the calibration record's read and removal after ten seconds

- Status: Accepted
- Date: 2026-12-13

## Context

The core reads the calibration record in the support folder when it claims the mount, and removes it before it sends a recalibrating `guide` ([ADR 0016](0016-guiding-around-slews-and-flips.md)). [ADR 0094](0094-give-up-waiting-for-the-calibration-records-save-after-ten-seconds.md) bounds the save and leaves these two out. A disk that hangs held the claim, and so the start of its tracking cutoff, or the sequence before the `guide`, for good ([#567](https://github.com/ceebeelabs/postvorta/issues/567)).

## Decision

We will wait 10 seconds for the read, and 10 seconds for the removal, and then give up waiting. The time is the one ADR 0094 uses. It is a choice, not a measurement: no disk was timed. Each runs on a thread of its own, which is left waiting.

- **A read given up counts as a record that cannot be read**, which is treated as none. The claim goes on, the operator is told why, and guiding offers a recalibration. What the read returns later is not used.
- **A removal given up sends nothing.** The `guide` is refused, saying that whether the record was removed is not known. One that succeeds later removes the record from memory too, and sends nothing.
- While a removal has not returned, another recalibrating `guide` and the check of a calibration are refused at once: the late removal could delete what a save had just written.

## Considered options

- **Go on without the record (chosen).** The mount is claimed, so its cutoff runs, and nothing is guided on a record that was not read.
- **Refuse the claim.** Only guiding needs the record, and the mount would be left with no cutoff.
- **Take a late read.** The record would appear after the operator was told there is none, perhaps while a recalibration is offered.

## Consequences

A hung disk no longer holds the core at either place. After a read given up, the record on disk may be good: a recalibration the operator confirms removes it, while the next claim reads it again.

The guard against a late removal is kept by the PHD2 client that removes. A client made later for the same folder does not know of it, so the removal could finish after that client read the record, or saved a new one. A record lost that way means a recalibration is offered at the next claim.

The operator is not told when a removal given up returns. How a hung disk behaves was not checked.

## References

- [Guiding](../03-guiding.md)
- [ADR 0016](0016-guiding-around-slews-and-flips.md)
- [ADR 0030](0030-runtime-and-capture-independence.md)
