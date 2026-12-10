# 0067. Record skipped lights in the journal

- Status: Accepted
- Date: 2026-12-10

## Context

The operator may skip the lights that are not saved ([ADR 0056](0056-skip-the-remaining-lights.md)). That ADR kept the skip out of the journal, which then says only that no exposure of those frames was started, and named the trigger for revisiting it: the session log has to explain them. Issue #375 asks for that.

## Decision

We will append `lights_skipped` (format version 12) for each skip the core takes, with `frames`, the IDs of the frames that command skipped, and `command_id`.

- It explains and decides nothing. Reconcile does not read it, and the skip still lasts only as long as the open sequence: opening the session again brings the lights back, as ADR 0056 decided.
- A refused command writes none.
- The write is submitted in order and not awaited, as for `operator_answered` ([ADR 0064](0064-record-the-readings-with-each-operator-answer.md)), so a disk that stalls delays neither the answer nor Stop. If it fails, the operator is told and the skip stands.

This amends ADR 0056, which left the skip out of the journal. The rest of it holds.

## Considered options

- **A record of its own, with the frames (chosen).** It names exactly which lights were left out.
- **A record with a count.** The reader would have to work out which frames from everything before it.
- **Keep the skip across a restart too.** Needs a command that takes it back; the issue asks only for the explanation.
- **Await the write before taking the skip.** A stalled disk would then hold up a command that sends nothing and only does less.

## Consequences

- The journal says which lights the operator left out, when, and by which command.
- A record does not say that the lights stayed skipped: after the session is opened again they are planned once more, and later records show what became of them.
- A stop of the core right after a skip can lose its record.
- An older core refuses a journal that holds the record. Journals without it read as before.
- The frame commit (ADR 0006) is unchanged.

## References

ADRs 0006, 0007, 0056, 0064; docs/06-session-journal.md; issue #375.
