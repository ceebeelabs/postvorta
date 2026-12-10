# 0060. Offer the cutoff stand-down after a sequence whose lights were skipped

- Status: Proposed
- Date: 2026-12-09

## Context

[ADR 0056](0056-skip-the-remaining-lights.md) lets the operator skip the lights not yet saved, and says that with every light skipped a stand-down of a tracking cutoff is not asked. Only the operator stands a finished cutoff down ([ADR 0048](0048-standing-down-a-tracking-cutoff.md)), so after such a session the cutoff stayed in force until a later session or a restart (issue #381). A plan with no lights had the same gap, and is offered the stand-down once its frames are saved (issue #367).

## Decision

This amends ADR 0056 in when the stand-down is asked. Where lights were skipped and none is left to take, we will offer the stand-down once the sequence has finished, as for a plan with no lights.

- It is not asked before the darks and bias, which do not wait for it.
- It is offered only while the gate has one to ask, for a finished cutoff on a mount known to be stopped, and is withdrawn when that no longer holds.
- Answering it sends nothing and runs nothing.
- This covers a session in which some lights were saved before the rest were skipped.

## Considered options

- **Offer it once the sequence has finished (chosen).** The same as for a plan with no lights, and taking darks never needs the cutoff's refusals lifted.
- **Ask it before the darks.** Holds them for an answer that they do not need.
- **Offer it as soon as the lights are skipped.** The sequence is not resumed yet, and opening the session again brings the lights back.
- **Leave it.** The cutoff stays in force with nothing in the session to stand it down.

## Consequences

The operator can stand the cutoff down at the end of such a night. A sequence that is paused or stopped is offered it only once it has finished. A session whose lights were all saved is not offered it, as before. Tests run against the fakes. Nothing here is checked on hardware.

## References

ADRs 0048, 0056; [architecture](../07-architecture.md), section 3; issues #367, #381.
