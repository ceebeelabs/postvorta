# 0055. Connect PHD2 again for a claim kept with no session

- Status: Accepted
- Date: 2026-12-09

## Context

[ADR 0047](0047-tracking-cutoff-outlives-the-session.md) keeps a confirmed mount's claim, its tracking cutoff and its PHD2 connection after the session, and says that the claim does not connect again. With no session no question connects PHD2 either. So after that connection is lost the cutoff cannot stop PHD2: it sends tracking off anyway, and a guide pulse may then start the RA motor again (issue #295).

## Decision

**A claim with no session connects PHD2 again** when it has no connection: one kept after its session, and one confirmed with no session ([ADR 0053](0053-confirm-the-mount-with-no-session.md)), whose PHD2 may not have been reachable when it was claimed. It tries again a second after a failed attempt or a loss, for as long as the claim is kept. The second is a choice, not a measurement.

**Only the connection is made.** Nothing is requested of PHD2. What may be sent over it is unchanged: the cutoff's `stop_capture` and the operator's Stop. A cutoff sends nothing while the mount is unknown, and every confirmation lapsed with the lost connection.

**Nothing else changes.** The claim does not connect again to the INDI server: after that loss the mount is unknown. An open session's claim connects PHD2 when the operator goes on, as before. This amends the second consequence of ADR 0047 for PHD2 only.

## Considered options

- **Connect again while the claim has no session (chosen).** PHD2 is there before the limit, and a Stop can use the claim's gate.
- **Connect when the cutoff comes to stop PHD2.** An attempt that fails there leaves little time for another, and one under way would have to fit before the limit.
- **Leave it.** The case in the context stays.

## Consequences

- A PHD2 that is still away when the cutoff is due is not stopped; tracking off is sent and the failure is alerted, as before.
- A connection that stays open to a PHD2 that no longer answers is not replaced.
- An open session's claim is not covered: while its sequence is paused, stopped or finished, a lost PHD2 connection stays lost until the operator goes on.
- Tests run against the fake. How PHD2 behaves with a client that connects again is not checked on hardware.

## References

ADRs 0016, 0047, 0053; issue #295.
