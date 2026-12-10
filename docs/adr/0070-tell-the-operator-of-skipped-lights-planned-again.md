# 0070. Tell the operator that skipped lights are planned again

- Status: Accepted
- Date: 2026-12-10

## Context

A skip of the remaining lights lasts only as long as the open sequence ([ADR 0056](0056-skip-the-remaining-lights.md)), so opening the session again plans those lights once more, and nothing said so (issue #430). The journal names them in `lights_skipped` records, which [ADR 0067](0067-record-skipped-lights-in-the-journal.md) says reconcile does not read.

## Decision

This amends ADR 0067 in that reconcile reads `lights_skipped`. It gives the frames that any of those records names. When a session on disk is opened and its sequence is made, a message says how many of those frames are planned again: not saved, and not waiting for the operator.

- It only informs. The lights are planned as before, nothing waits for an answer, and the other things ADR 0067 decided hold.
- A session that reconcile stops says it when it is opened again after the operator's decisions, which is when its sequence is made.
- It is said at each such opening while one of those frames is still to be taken.

## Considered options

- **A message with the count (chosen).** The messages are where the operator is told what reconcile found, and the frame table names the frames still to take.
- **A prompt that holds the sequence until it is answered.** It would stop capture for a notice, and the issue asks only to tell.
- **Mark each frame in the table.** More in the snapshot and the page for the same news.
- **Read the records outside reconcile.** A second reader of the journal to keep one sentence of ADR 0067.

## Consequences

The operator learns on opening that a skip did not last, and can pause or stop and skip again. A record lost because the core stopped right after a skip, or because its write failed, leaves its lights out of the count. Tests run against the fakes.

## References

ADRs 0056, 0067; [session journal](../06-session-journal.md); issue #430.
