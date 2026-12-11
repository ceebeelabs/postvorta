# 0076. Record that PHD2 was not read on this connection

- Status: Proposed
- Date: 2026-12-11

## Context

[ADR 0064](0064-record-the-readings-with-each-operator-answer.md) keeps, with each answer, the readings the core held when it accepted it, each `unknown` with why. Until a claim's connection to PHD2 has been read, the state says `not_read_on_this_connection` of what no event has reported ([ADR 0073](0073-read-phd2-after-a-kept-claim-connects.md)), while the record said `never_reported`. An answer taken in that window was recorded as something other than what the state showed (issue #468).

The reason is one of a closed list, so a reader of format version 12 does not know a new word. [docs/06-session-journal.md](../06-session-journal.md) gives a line the lowest version that has its content, so that an older reader refuses exactly what it does not know.

## Decision

We will record such a reading as `unknown` with why `not_read_on_this_connection`, the state's word. This amends ADR 0064.

- It is recorded for `state` and `equipment` of `guider`, from the claim's connection, where the state says it. The record keeps no profile. PHD2 as read to decide on an unknown step has been read.
- It is journal format version 13. Only an `operator_answered` line that holds the word carries 13; every other line keeps the version it had. A reader refuses the word under an older version.

## Considered options

- **A new word under format version 13 (chosen).** The record says what the state said, and journals without the word read as before.
- **The word under version 11.** An older core would call the journal damaged (`the content is not a record`) instead of saying that the version is unknown, which breaks the version rule.
- **Keep `never_reported`.** No format change, but the record goes on saying something other than what the state showed.

## Consequences

- An older core refuses a journal that holds such a line, as `the format version is unknown`. Journals without one read as before.
- ADR 0064's other terms stand.
- How a real PHD2 connection behaves between its start and its first read was not checked on hardware.

## References

ADRs 0064 and 0073; docs/06-session-journal.md; issue #468.
