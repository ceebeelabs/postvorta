# 0061. Connect PHD2 again while a sequence runs

- Status: Proposed
- Date: 2026-12-10

## Context

[ADR 0059](0059-connect-phd2-again-while-an-open-sessions-sequence-does-not-run.md) connects PHD2 again for an open session's confirmed claim only while its sequence is paused, stopped or finished. A running sequence that lost PHD2 lets the exposure under way finish before it pauses ([ADR 0015](0015-guider-loss-pauses-the-sequence.md)). A tracking cutoff that comes due before then cannot stop PHD2: it sends tracking off anyway, and a guide pulse may then start the RA motor again (issue #385).

## Decision

**An open session's confirmed claim connects PHD2 again** whenever it has no connection, whether or not the sequence runs. It tries again a second after a failed attempt or a loss, as [ADR 0055](0055-connect-phd2-again-for-a-kept-claim.md) does, and reads PHD2's state.

**The handling of a lost guider is unchanged.** The loss is still a loss after PHD2 is connected again: the exposure under way is finished and committed, no further exposure starts, and the operator is asked. Connecting asks PHD2 to change nothing, and no confirmation carries to the new connection.

## Considered options

- **Connect again whenever a confirmed claim has no connection (chosen).** One rule for every claim a cutoff acts for.
- **Connect again only while an exposure is under way.** A cutoff can come due while the mount is pointed or the guider settles too.
- **Connect when the cutoff comes to stop PHD2.** Rejected in ADR 0055.

## Consequences

- This amends the decision of ADR 0059 that a running sequence is unchanged, and its second consequence.
- A go-to of a running sequence that would have been refused for want of a PHD2 connection can be sent, once PHD2 is connected again. This is a go-to made before the sequence has noticed the loss, such as a correction while centering. It still goes only after `stop_capture` ends with PHD2 reading `Stopped` ([ADR 0016](0016-guiding-around-slews-and-flips.md)), and guiding is not started afterwards without the operator's confirmation.
- A PHD2 that is still away when the cutoff is due is not stopped, and a connection that stays open to a PHD2 that no longer answers is not replaced, as in ADR 0055.
- Tests run against the fake. How PHD2 behaves with a client that connects again is not checked on hardware.

## References

ADRs 0015, 0016, 0047, 0055, 0059; issue #385.
