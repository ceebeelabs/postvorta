# 0008. Steps needing confirmation after a crash

- Status: Proposed
- Date: 2026-12-05

## Context

INDI has no request and response pairing, so a reconnecting core cannot ask whether a command was carried out. The charter forbids moving the mount from an unknown state.

## Decision

We will sync an intent record before every device command, and treat an intent without a `done` outcome as unknown. The repeatable list is an allow list: reading state, solving an existing file, and an exposure once the operator resumes. Everything else needs confirmation, including slew, sync, park, unpark, tracking, flip, dither, guiding changes, filter changes, cooler changes and driver connections. A confirmation reads the state first and never replays the old message. An operator's stop or abort is sent even if the journal cannot be written.

## Considered options

- **Allow list (chosen).** A step not on the list needs confirmation until someone decides otherwise.
- **Block list of motion steps.** A forgotten step would repeat on its own.
- **Repeat absolute commands (such as a filter slot) automatically.** Rests on device behavior we have not checked.

## Consequences

The operator answers more prompts after a crash. An exposure intent that cannot be written blocks the exposure.

## References

- docs/charter.md, rules 1, 2 and 5
- https://docs.indilib.org/protocol/INDI.pdf
- Issue #7
