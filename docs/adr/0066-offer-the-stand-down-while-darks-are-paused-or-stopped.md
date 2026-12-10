# 0066. Offer the cutoff stand-down while a darks-only sequence is paused or stopped

- Status: Proposed
- Date: 2026-12-10

## Context

A plan with no lights does not wait for the stand-down of a tracking cutoff ([ADR 0048](0048-standing-down-a-tracking-cutoff.md)): it is offered once the sequence has finished. A sequence that is paused or stopped is offered it only then ([ADR 0062](0062-offer-the-stand-down-after-skipped-lights.md)), so an operator who ends such a session early cannot lift the cutoff from it (issue #383).

## Decision

This amends ADR 0062 in when the stand-down is offered. Where the plan has no lights, we will also offer it while the sequence is paused or stopped.

- Only while no other question is open. A question that lets the darks and bias go on, such as the cover, comes first.
- As before, only while the gate has one to ask, for a finished cutoff on a mount known to be stopped, and withdrawn when that no longer holds.
- Answering it sends nothing and leaves the sequence paused or stopped. Resuming withdraws an open offer.
- A plan whose lights were skipped is unchanged: it is offered the stand-down only once the sequence has finished.

## Considered options

- **Offer it when no other question is open (chosen).** Nothing that the darks wait for is displaced.
- **Offer it in place of the question that is open.** There is one question at a time, so the sequence could not go on until the offer was answered.
- **Offer it after skipped lights too.** ADR 0062 turned this down: opening the session again brings the lights back. Issue #383 asks about darks alone.
- **Leave it.** The cutoff stays in force until the darks are finished.

## Consequences

The operator can stand the cutoff down in a darks-only session that they stop. One that waits at another question is offered it once that question is gone: Stop withdraws one that would let capture go on. Once the capture path has stopped, a paused or stopped session may show the offer, but the answer is refused until a restart, as with no session. Tests run against the fakes. Nothing here is checked on hardware.

## References

ADRs 0048, 0056, 0062; [architecture](../07-architecture.md), section 3; issue #383.
