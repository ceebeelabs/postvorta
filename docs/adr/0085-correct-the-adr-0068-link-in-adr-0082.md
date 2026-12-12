# 0085. Correct the ADR 0068 link in ADR 0082

- Status: Proposed
- Date: 2026-12-12

## Context

[ADR 0082](0082-fix-the-readings-wording-and-prune-regular-files-only.md) links to ADR 0068 as `0068-record-the-mount-state-with-each-operator-answer.md`. No such file exists. The record is [ADR 0068](0068-record-no-mount-position-with-an-operators-answer.md) (issue #498). An accepted ADR is not edited.

## Decision

This amends ADR 0082 only by giving the correct link to ADR 0068: `0068-record-no-mount-position-with-an-operators-answer.md`. No decision changes.

## Considered options

- **A new ADR with the correct link (chosen).** Leaves the accepted ADR as it is.
- **Edit ADR 0082 in place.** An accepted ADR is not edited.

## Consequences

- ADR 0082 keeps its broken link; readers use the link here.
- No behavior changes and nothing needs a hardware check.

## References

- [ADR 0068](0068-record-no-mount-position-with-an-operators-answer.md)
- [ADR 0082](0082-fix-the-readings-wording-and-prune-regular-files-only.md)
