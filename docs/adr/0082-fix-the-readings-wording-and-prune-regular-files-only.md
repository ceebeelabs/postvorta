# 0082. Say "no mount position" in the answers log, and prune regular files only

- Status: Accepted
- Date: 2026-12-11

## Context

[ADR 0080](0080-record-answers-made-with-no-session.md) says the readings of the answers log are the closed list of ADRs 0064, 0068, 0076 and 0079, with "no position unless the mount tracks". [ADR 0068](0068-record-no-mount-position-with-an-operators-answer.md) and the implementation say "no mount position". The line is wrong, and an accepted ADR is not edited (issue #492).

ADR 0080 also has the pruning of old files touch "a regular file of the folder whose name has the form". The code skipped directories only, so a link or another kind of entry named like a log could be removed.

## Decision

We will read the closed list of readings in ADR 0080 as "no serial number, no coordinate, no mount position". This amends ADR 0080 and changes no behavior.

We will prune only entries that are regular files: a link or any other entry stays, as a directory does. The listing of a folder says whether an entry is a regular file.

## Considered options

- **Amend with a new ADR (chosen).** An accepted ADR is not edited.
- **Edit ADR 0080.** Not allowed for an accepted record.

## Consequences

Pruning no longer removes a link named like a log. A reader of ADR 0080 finds this one in the index.

## References

- Issue #492, from #490.
