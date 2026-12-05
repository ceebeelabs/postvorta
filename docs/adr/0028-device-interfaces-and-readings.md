# 0028. Small device traits and readings that are not values

- Status: Proposed
- Date: 2026-12-05

## Context

Rule 5 forbids inventing values. INDI reports Idle, Ok, Busy and Alert, and properties can vanish.

## Decision

We will split reading from commanding, offer only what the rig and ADRs need (no sync, park or mount disconnect), and represent every reading as `Unknown`, `Busy`, `Alert` or `Settled`, with a value obtainable only from `Settled`.

## Considered options

- **`Reading` type (chosen).** Misuse fails to compile.
- **`Option<T>` plus a state field.** A caller can ignore the state.
- **Generic property map.** No types; every caller interprets INDI.

## Consequences

More match arms. A new device feature needs a deliberate trait change.

## References

docs/01-indi.md; docs/02-mount.md; charter rule 5.
