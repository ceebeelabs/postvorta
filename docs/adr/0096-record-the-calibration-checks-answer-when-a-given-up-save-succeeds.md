# 0096. Record the calibration check's answer when a given-up save succeeds

- Status: Proposed
- Date: 2026-12-13

## Context

[ADR 0094](0094-give-up-waiting-for-the-calibration-records-save-after-ten-seconds.md) gives up waiting for the calibration record's save after 10 seconds, and takes into use one that succeeds later. The operator's answer was then in effect, but the session's journal had no `operator_answered` record of it, which [ADR 0064](0064-record-the-readings-with-each-operator-answer.md) writes for each answer the core accepts ([#568](https://github.com/ceebeelabs/postvorta/issues/568)).

## Decision

We will record the answer when a save that was given up succeeds, in the journal of the session it was given in.

- The record holds what it would have held had the save returned in time: the command ID of the refused command and the readings held when the answer was given. Its `at` is the time of the answer, so it can be earlier than that of the record before it.
- A save that fails later leaves no record: the answer was not taken.
- Where that session was closed before the save returned, nothing is written to any journal, and the operator is told that the answer was not recorded. This holds too if the session has been opened again since.

This amends the sentence of ADR 0094 that says the answer is not recorded.

## Considered options

- **Record in the session's journal while it is still open (chosen).** It takes no hold on the journal while the save is out, so a hung disk does not keep a closed session's journal, or the data root's lock, from being let go.
- **Keep the journal open until the save returns.** On a disk that never answers it is never let go.
- **Keep the answer and write it when the session is opened again.** It covers one more case, with an answer held in memory across sessions.
- **Record when the save is given up.** Whether the answer is taken is not yet known.

## Consequences

The journal and the interface's list show an answer that took effect late. Its command was answered as refused, so the record and that reply differ.

The record is still lost if the session is closed, or the core stops, before the save returns. How a hung disk behaves was not checked.

## References

- [Session journal](../06-session-journal.md#readings-with-an-answer)
- [Guiding](../03-guiding.md)
