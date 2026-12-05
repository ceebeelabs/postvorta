# 0024. Send the tracking cutoff even if it cannot be journaled

- Status: Proposed
- Date: 2026-12-05

## Context

ADR 0011 turns tracking off by `H_max` when the mount's state is known. ADR 0008 requires a synced intent before every device command and excepts only an operator's stop or abort. A full or stalled disk would block the cutoff, and nothing else found stops the mount.

## Decision

We will amend ADR 0008 with one more exception. For the automatic cutoff of ADR 0011 only, we will try to sync `step_intent` for PHD2 `stop_capture` and for tracking off, and send each command if the write fails or has not finished in 2 seconds, never later than `H_max`. We will alert that the command is unrecorded, record outcomes if the journal accepts them, and start nothing else. An unknown mount still gets no command. The rest of ADR 0008 and ADR 0011 stands.

## Considered options

- **Send anyway (chosen).** It only reduces motion, and after a restart the mount is unknown whatever the journal says (ADR 0010), so the missing record cannot cause a replay.
- **Do not send; alert only.** Keeps one rule, but leaves the mount driving toward the pier because a disk is full.
- **Reserve disk space for the journal.** Does not cover a stalled or failing disk.

## Consequences

The journal may not show that tracking was turned off. Tests cover: journal failing and mount known (both commands sent); mount unknown (nothing sent). The 2 seconds is a design choice and must fit within the cutoff lead.

## References

ADRs 0008, 0010, 0011; docs/02-mount.md, "Tracking cutoff"; issue #84.
