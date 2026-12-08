# 0044. Stop starts nothing more and lets the exposure under way finish

- Status: Proposed
- Date: 2026-12-07

## Context

The operator's Stop is accepted at any time, from an old page too, because it
only reduces activity ([ADR 0009](0009-command-identity.md)). The architecture
defines what it sends the mount and PHD2
([section 3](../07-architecture.md#3-the-motion-gate)). It does not say what it
does to a running sequence: the exposure under way, the cooler, the filter
wheel, or a session that is still opening.

An aborted exposure gives no frame. How a real camera driver answers an abort,
and what it reads afterwards, has not been checked on hardware.

## Decision

On Stop, we will start nothing more in the sequence: no further exposure,
filter move or cooler command, and a wait for the cooling temperature ends.

An exposure under way is not aborted. It is finished and committed as usual,
and the sequence pauses after it. The camera and the wheel are sent nothing for
the Stop itself, and the cooler is left as it is
([ADR 0040](0040-cooling-readiness-and-no-automatic-warm-up.md)).

A session that is opening when Stop is pressed finishes connecting its devices,
then pauses before the first command of the sequence.

Capture goes on only by a later command of the operator.

## Considered options

- **Let the exposure finish (chosen).** No frame is lost and no new device
  command is needed. The operator may wait a whole exposure for the camera to
  be idle.
- **Abort the exposure.** The camera is free at once, but the frame is lost, and
  it needs an abort path through the adapter, the journal and the capture path,
  with real drivers' behavior still unchecked.
- **Ask which.** Stop would then wait for a second answer, which it must not.

## Consequences

A long exposure goes on after Stop, and the state says it is stopping until the
frame is saved. An operator who wants it gone has no way to abort it from
Postvorta. Revisit when aborting an exposure is built or if the bench shows
that waiting is a problem in practice.

## References

- [ADR 0009](0009-command-identity.md), [ADR 0030](0030-runtime-and-capture-independence.md)
- [Architecture](../07-architecture.md), sections 3 to 5
- Issue #140
