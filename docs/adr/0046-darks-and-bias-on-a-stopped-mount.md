# 0046. Take darks and bias on the second side while the mount is stopped

- Status: Proposed
- Date: 2026-12-08

## Context

ADR 0037 says that on the second side no exposure starts unless it and the margin end before `H_end − L`. That holds darks and bias to the limit too. Once the cutoff has turned tracking off there, a known mount still reports `PIER_EAST` and gets none of them. A night usually ends with lights and then darks with the telescope covered, so the plan's last block is refused.

A dark or a bias does not need tracking, and the limit exists to keep a tracking mount clear of the pier.

## Decision

We will not hold a dark or a bias to the second side's budget while the mount is known and stopped: tracking off, both axes stopped and no command in progress. It does not matter what stopped it. This is checked before the exposure, and again right before it is sent.

While the mount tracks, or a go-to, tracking or stop command is in progress, the dark or bias **waits**: the budget of ADR 0037 holds as before. One that does not fit is not started and the sequence pauses. Once the mount is known to be stopped, running the sequence again takes it. The sequence does not wait or run again by itself.

Lights and centering images stay held to the limit, whether or not the mount tracks. The cutoff itself, the go-to refusal and a dark or bias with an unknown mount (taken, as before) do not change.

## Considered options

- **Exempt a stopped mount (chosen).** The least change that lets a night end with its darks.
- **Exempt every dark and bias, and let the cutoff act during one.** No wait before the cutoff, but it also changes what happens while the mount tracks, which the problem does not need.
- **Have the sequence wait for the cutoff and then go on.** More to build, and a run that continues by itself after a cutoff.

## Consequences

After the cutoff the sequence pauses once to say so, and the operator runs it again for the darks. A dark that does not fit while the mount still tracks pauses the sequence until the cutoff or the operator has stopped tracking. If tracking is started during a dark that began on a stopped mount, the exposure goes on and the cutoff applies to the mount as it does at any time.

The sequence takes frames in plan order, so lights still unsaved at the limit keep it from reaching the blocks after them. This record does not change that.

That a mount reporting tracking off and both axes stopped does not move rests on the driver's reports; it has not been checked on hardware. This amends ADR 0037 ("Before the limit").

## References

ADRs 0010, 0037; docs/02-mount.md, section 3; issues #280, #137.
