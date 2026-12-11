# 0081. Wait for PHD2 inside the cutoff window

<!-- Write `Proposed`; the owner sets the final status. Date is the last status change. -->

- Status: Accepted
- Date: 2026-12-11

## Context

The cutoff's Guider stage starts at the window's start, before the limit, and sent `stop_capture` once. With no connection to PHD2 that failed at once, the alert was raised and tracking off went on, so a PHD2 that came back a few seconds later was never stopped (issue #401). [ADR 0055](0055-connect-phd2-again-for-a-kept-claim.md) connects PHD2 again in the background, once a second, and rejected a connection made by the cutoff itself.

## Decision

We will keep the Guider stage waiting when the stop is refused with nothing sent, which is how PHD2 not being connected ends. This amends the first consequence of ADR 0055.

- The first refused stop is journaled as before. After it the stage waits and sends nothing, so it journals nothing, while PHD2's app state is not read: a lost connection makes the guider's readings unknown, and the background reconnect reads the state again once it has connected. The gate has a read-only reading of this (`reads_state`), which sends nothing.
- When the state is read again, at least one second after the refusal, the stage sends the stop again, with a step of its own. The cutoff makes no connection of its own.
- A stop that ended any other way (failed, no answer, did not read `Stopped`) is not sent again, as before.
- At the limit the stage gives up with the existing `GuiderNotStopped` alert, carrying the last refusal. Tracking off goes at the limit exactly as before, never later.
- An unknown mount is sent nothing, as before: the stage sends no try while the mount's state is unknown.

## Considered options

- **Retry inside the window (chosen).** The smallest change that closes the gap, with no new connection and no later tracking off.
- **The cutoff connects itself.** It is the option ADR 0055 rejected, and it stays rejected.
- **A shorter beat for the reconnect.** It still races the window.
- **Hold tracking off until PHD2 is stopped.** It would pass the limit, against the charter.

## Consequences

- A PHD2 that is back before the limit is stopped; one that is away to the limit is alerted, with tracking off unchanged.
- While PHD2 is away the window adds no journal steps beyond the first refusal, however long it lasts.
- A connection that is back but whose state cannot be read is waited for to the limit, and is then alerted.
- How real PHD2 behaves with a client that connects again, and whether `stop_capture` is accepted right after, is not checked on hardware.

## References

ADRs 0016, 0055, 0061; issue #401; crates/motion/src/cutoff.rs.
