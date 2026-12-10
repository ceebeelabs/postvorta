# 0059. Connect PHD2 again while an open session's sequence does not run

- Status: Accepted
- Date: 2026-12-10

## Context

[ADR 0055](0055-connect-phd2-again-for-a-kept-claim.md) connects PHD2 again for a claim with no session, and leaves an open session's claim to connect when the operator goes on. While that session's sequence is paused, stopped or finished, its tracking cutoff can act, but cannot stop a PHD2 whose connection was lost: it sends tracking off anyway, and a guide pulse may then start the RA motor again (issue #369).

## Decision

**An open session's claim connects PHD2 again** when it has no connection, while the sequence is paused, stopped or finished and the operator has confirmed the mount. It tries again a second after a failed attempt or a loss, as ADR 0055 does.

**The state is read after connecting**, as [ADR 0015](0015-guider-loss-pauses-the-sequence.md) says. Nothing that changes PHD2 is requested. What may be sent over the connection is unchanged, and a cutoff sends nothing while the mount is unknown.

**An answer is for the connection its question was asked on.** The questions that allow something on PHD2's current connection (connecting its equipment, guiding, the Dither Scale, going on after a lost guider, recalibration) can now be open when a new connection comes up. An answer given then is refused, and the operator is asked anew.

**A running sequence is unchanged**, and so is a claim the operator has not confirmed, which no cutoff acts for.

## Considered options

- **Connect again while the sequence does not run (chosen).** The case of issue #369, with the running sequence's handling of a lost guider left as it is.
- **Connect again whenever a confirmed claim has no connection.** Would also cover the rest of an exposure under way after a loss, but changes the running sequence, which the issue does not ask for.
- **Connect when the cutoff comes to stop PHD2.** Rejected in ADR 0055.

## Consequences

- This amends the third consequence of ADR 0055.
- A running sequence that lost PHD2 does not connect again until it pauses. A cutoff that comes due before then cannot stop PHD2.
- A PHD2 that is still away when the cutoff is due is not stopped, and a connection that stays open to a PHD2 that no longer answers is not replaced, as in ADR 0055.
- Tests run against the fake. How PHD2 behaves with a client that connects again is not checked on hardware.

## References

ADRs 0015, 0016, 0047, 0055; issue #369.
