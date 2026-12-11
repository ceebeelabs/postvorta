# 0078. Offer the cutoff stand-down after every finished sequence

- Status: Proposed
- Date: 2026-12-11

## Context

A sequence with lights to take is asked about the stand-down of a finished tracking cutoff when it is run or resumed ([ADR 0048](0048-standing-down-a-tracking-cutoff.md)). Once it has finished, it is offered the stand-down only if its plan has no lights or the operator skipped them ([ADR 0062](0062-offer-the-stand-down-after-skipped-lights.md)). Where the lights were saved, a cutoff that finishes after the last frame is not offered, and stays in force until a later session or a restart (issue #404). The same holds while such a sequence is paused or stopped before its darks and bias, since [ADR 0066](0066-offer-the-stand-down-while-darks-are-paused-or-stopped.md) covers only a plan with no lights.

## Decision

This amends ADR 0062 and ADR 0066 in which sequences are offered the stand-down. We will offer it after every finished sequence, whether its lights were saved or skipped, or its plan has none. We will also offer it while a sequence whose lights are all saved is paused or stopped, as for a plan with no lights.

- It is offered only while no other question is open, and only while the gate has one to ask, for a finished cutoff on a mount known to be stopped. It is withdrawn when that no longer holds.
- Answering it sends nothing and runs nothing.
- A paused or stopped sequence with a light skipped, or still to take, is not offered it.
- Resuming is unchanged: a plan with lights that were not all skipped is asked before it goes on, to its darks and bias too ([ADR 0048](0048-standing-down-a-tracking-cutoff.md)).

## Considered options

- **Offer it after every finished sequence, and while one with every light saved is paused or stopped (chosen).** Saved lights do not come back, so only darks and bias are left, as in ADR 0066.
- **Offer it only once the sequence has finished.** An operator who ends the session before its darks cannot lift the cutoff without resuming.
- **Leave it.** The cutoff stays in force with nothing in the session to stand it down.

## Consequences

The operator can stand the cutoff down at the end of a night whose lights were all saved, also when they stop before the darks. Tests run against the fakes. Nothing here is checked on hardware.

## References

ADRs 0048, 0062, 0066; [architecture](../07-architecture.md), section 3; issue #404.
