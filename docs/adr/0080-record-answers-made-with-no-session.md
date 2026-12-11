# 0080. Record the operator's answers made with no session

- Status: Proposed
- Date: 2026-12-11

## Context

[ADR 0053](0053-confirm-the-mount-with-no-session.md) lets the operator claim the mount with no session: they approve the cutoff's limits (`cutoff_limit`) and confirm the mount's state (`mount_state`), and later the stand-down (`cutoff_stand_down`, [ADR 0063](0063-stand-a-cutoff-down-with-no-session.md)) can be offered with no session too. [ADR 0064](0064-record-the-readings-with-each-operator-answer.md) records each answer in the session's journal, and with no session there is none, so these three answers leave no record (issue #415). The record is wanted for a bug report: what the core held when the operator confirmed.

## Decision

**A file for each core run.** The core appends these answers to `<data root>/answers/<created>-<run>.jsonl`, outside every session's folder. `<created>` is the time of the first answer (UTC, as `YYYYMMDDTHHMMSSmmmZ`), which sorts by time, and `<run>` is the core's run ID. The folder is made with the first answer. A run that is asked none leaves no file. Nothing reads these files back to decide anything: reconcile, a session that is opened again, the interface's list ([ADR 0075](0075-list-every-recorded-answer-of-the-open-session.md)) and the page do not look at them. They are for a bug report.

**The same lines, a new version.** A line is the session journal's: the CRC32, `v`, `seq` (from 1 in each file), `at`, `run`, and the record. The only record allowed is `operator_answered`, with the readings and `choice` as ADRs 0064, 0068, 0076 and 0079 say, and the same closed list of readings: no serial number, no coordinate, no position unless the mount tracks. Every line of the file has version 15, and a session's journal refuses a line of version 15 (`the format version is unknown`), as the file refuses any other version and any other record. An older core cannot read these files.

**Which answers.** `cutoff_limit` (with its `choice`, the limits approved), `mount_state` and `cutoff_stand_down`, taken with no session. The record is written for an answer that is taken: a stale or refused one writes none. `cutoff_limit` is recorded once the approval is taken and the limits are accepted, as for a session's, so one stands in the file where the mount could then not be claimed. The mount command, Stop and a session's answers are unchanged: a session's answer goes to its journal, as before.

**Nothing waits for it.** The write is submitted and not awaited, on a thread of its own, as ADR 0064 says. A failure is told to the operator, and it ends the file's writing, as for a journal. It delays neither the answer, the cutoff nor Stop, and it changes no decision: ADR 0047 sends the cutoff and Stop without a record.

**Retention.** At start the core keeps the files of the 30 most recent runs and removes the older ones, by the time in their names. It never removes a file of the running core, and removes nothing but a regular file of the folder whose name has this form. A failure to remove one is told to the operator.

**Where, and what to do.** docs/06 says where the files are and that they are to be read before they are shared: they hold what the core held, such as the mount's pier side and the times of the answers.

## Considered options

- **A file for each core run (chosen).** No lock is needed, since a run's name is its own, and a crash loses at most the last record.
- **One file for the whole data directory.** Needs the data lock or a writer's election between cores, and grows without a limit.
- **A file for each claim.** More files for the same use, and nothing says which claim a restart belongs to.
- **Reading them back at the next session.** Would make a record decide something; the owner asked for a record for bug reports only.
- **Awaiting the write.** A stalled disk would hold up the confirmation that arms the tracking cutoff.

## Consequences

- The three confirmations made with no session are on record, with the readings, as in a session.
- This amends ADR 0053 (a claim with no session has a record of its answers, not a journal), ADR 0063 (its stand-down answer is recorded with no session) and ADR 0064 (the prompts, and where the record goes).
- The data root has a folder that is no session: the list of sessions takes only names that are session IDs, and ignores it.
- A stop of the core right after an answer can lose its record.
- Not checked on hardware: how a real mount reports the readings recorded.

## References

ADRs 0007, 0047, 0053, 0063, 0064, 0068, 0075, 0076, 0079; docs/06-session-journal.md; issue #415.
