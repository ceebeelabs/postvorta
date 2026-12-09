# 0056. The operator may skip the remaining lights

- Status: Proposed
- Date: 2026-12-09

## Context

The sequence takes frames in plan order. If the tracking limit arrives with lights unsaved, it stops at the first of them and does not reach the darks and bias after it, although those can be taken on a stopped mount ([ADR 0046](0046-darks-and-bias-on-a-stopped-mount.md), issue #291). The only way on was a new session with a plan of darks alone.

## Decision

We will let the operator skip, in one command, every light of the open session that is not saved, while the sequence is paused or stopped, whatever stopped it.

- The command names the session, so that a page that is out of date does not skip another session's lights.
- It sends nothing to a device, touches no file and does not resume the sequence. A question asked only for the sake of a light is withdrawn. Questions about the mount's connection and state, a lost guider and the cover of darks and bias stay open, since the cutoff or the darks need their answers.
- A saved frame stays as it is, and a frame that waits for the operator's decision stays waiting.
- With every light skipped, no flip is offered, and a stand-down of a cutoff and the guiding questions are not asked, except to recover a lost guider. The mount's connection and state are asked as before.
- The skip lasts as long as the open sequence. It is not written to the journal. Opening the session again, after a restart or in the same run, brings the lights back.

## Considered options

- **Skip all remaining lights (chosen).** What the issue asks for.
- **Skip one block or one target.** Finer, and more to choose from at the end of a night; nothing asked for it.
- **Record the skip in the journal and keep it across a restart.** Needs a new record and format version, and a command that takes the skip back. Forgetting it loses no data.
- **Take darks and bias first by itself.** Changes the order of the plan without the operator's word.

## Consequences

The operator ends a night with its darks by skipping, resuming and confirming the cover. After a restart they skip again. The journal does not say that lights were skipped, only that no exposure of them was started. Revisit if the session log has to explain them, or if one target's lights need skipping while another's are taken. This amends the consequence of ADR 0046 that the blocks after unsaved lights are not reached.

## References

ADRs 0010, 0046, 0048; [architecture](../07-architecture.md), section 5; issue #291.
