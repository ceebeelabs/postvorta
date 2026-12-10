# 0070. Read PHD2 after a claim with no session connects

- Status: Proposed
- Date: 2026-12-10

## Context

[ADR 0055](0055-connect-phd2-again-for-a-kept-claim.md) connects PHD2 again for a claim with no session and requests nothing of it. [ADR 0069](0069-replace-a-phd2-connection-that-no-longer-answers.md) added one read, to see whether PHD2 still answers. Neither reads PHD2's profile or equipment, so after such a connection the operator is shown both as not read on it (issue #422).

## Decision

We will **read PHD2 on every connection that a claim with no session keeps and has not read**, as an open session's claim does ([ADR 0059](0059-connect-phd2-again-while-an-open-sessions-sequence-does-not-run.md)): the app state, the current profile, whether equipment is connected and, if it is, the frame size and the calibration. That includes a connection whose reading was under way when its session closed.

**These requests only read.** What may be sent that changes PHD2 is unchanged. Nothing is checked against the configuration, and nothing is confirmed by what is read.

## Considered options

- **Read as an open session's claim does (chosen).** One way of connecting for both claims, and the same readings shown.
- **Read the profile and equipment only.** A second kind of read to keep, for three requests fewer on each connection.
- **Leave them not read.** The operator cannot see which profile and equipment the PHD2 that the cutoff would stop has.

## Consequences

- This amends the statement of ADR 0055 that nothing is requested of PHD2.
- The connection is not asked whether it still answers until the read has ended. Each request waits up to `read_seconds`, so a connection that is silent from the start is replaced later than before, as for an open session's claim.
- What is shown is what PHD2 answered when it was read. A later change of profile or equipment is not read until the next connection.
- Tests run against the fake. How PHD2 answers these requests is not checked on hardware.

## References

ADRs 0015, 0055, 0059, 0069; issue #422.
