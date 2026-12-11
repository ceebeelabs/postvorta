# 0079. Record the choice made with an operator's answer

- Status: Accepted
- Date: 2026-12-11

## Context

[ADR 0064](0064-record-the-readings-with-each-operator-answer.md) keeps the prompt's kind and the readings held when an answer was accepted, not what the operator chose with it. Three answers carry a choice: a target's approval is for one side of the pier, a retake names a frame, and a cutoff approval is of two limits. The journal could not say which (issue #416). A finding's and an unknown step's decisions already have records of their own.

## Decision

We will add `choice` to `operator_answered`, only for those three prompts. This amends ADR 0064.

- `target`: `expected_pier_side`, the side approved. It is the one shown, or, where none could be predicted, the one the operator named.
- `retake`: `retake_frame`, the frame's ID.
- `cutoff_limit`: `cutoff_limits`, with `h_max_seconds` and `h_end_seconds` as approved. They are settings of the configuration, not a reading of where the mount is, so with the record's time they do not give the site.

It is journal format version 14. Only an `operator_answered` line with a choice carries 14; every other line keeps the version it had. A reader refuses `choice` under an older version. Nothing is decided from it, and it is written with the rest of the record, as ADR 0064 says.

The interface's list ([ADR 0075](0075-list-every-recorded-answer-of-the-open-session.md)) and the message on opening a session again show the choice in words. This adds `choice` to each of `answers` in the snapshot, `null` where there is none.

## Considered options

- **A member of `operator_answered` (chosen).** The choice stands with the command and the readings it was made on.
- **A record of its own for each choice.** Three more types, each to be matched to its answer by command ID.
- **The operator's command as sent.** A side that was shown is not in the command, and the limits never are.
- **The prompt as shown.** It is the interface's words, and its form may change.

## Consequences

- The journal says what was approved, also after the configuration has changed.
- An older core refuses a journal that holds such a line, as `the format version is unknown`. Journals without one read as before.
- A claim made with no session has no journal, so its approval of the limits is still not recorded ([ADR 0053](0053-confirm-the-mount-with-no-session.md)).
- ADR 0064's other terms stand. The frame commit is unchanged, and nothing new is sent to a device.

## References

ADRs 0007, 0053, 0064, 0075, 0076; docs/06-session-journal.md; issue #416.
