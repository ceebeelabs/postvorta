# 0051. Confirm the mount and approve the cutoff's limits with no session

- Status: Proposed
- Date: 2026-12-09

## Context

[ADR 0047](0047-tracking-cutoff-outlives-the-session.md) keeps the cutoff of a confirmed mount running after its session, and lists "let the operator confirm the mount with no session" among the options it did not take. After a restart there is then only an alert until the operator opens a session, with a plan, and answers its questions (issue #294). A cutoff cannot be had without a session.

## Decision

**A `mount` command**, accepted with a mount configured and no session open or being resolved, asks the operator to approve the cutoff's limits (`cutoff_limit`, as for a session, with the same limits). On approval the core claims the mount and starts the gate's cutoff as a session's claim does, with no journal, and asks for the mount's state (`mount_state`) with the same text, sync-data acknowledgment and checks as in a session. No session is opened and nothing is sent to the mount.

**Unconfirmed, it sends nothing.** Until the state is confirmed the claim is a session's unconfirmed one: its gate is unknown and no cutoff command is sent. The earlier kept claim, if there is one, goes on until this one is confirmed, then is dropped (ADR 0047). A Stop withdraws the question, goes through this claim's gate and lets the earlier claim go, as beside a session's unconfirmed claim. Opening a session drops it.

**What it asks and does not.** Only the mount's state. A driver that is not connected is not connected from here: connecting is a command through the gate, which needs a record that no session gives, so the request is refused with that said. PHD2 and the pointing are a session's and are not asked. Nothing that needs a record is sent through the claim; its cutoff and Stop are sent without one, as ADR 0047 says.

**Refused** with no mount configured, with a session open, after a Stop pressed since the command was sent. A confirmation does not survive a restart (ADR 0010).

## Considered options

- **A `mount` command with the session's two questions (chosen).** The limits and the confirmation are the operator's, as before; the path in is the only new thing.
- **Connecting the driver with no session.** Needs a command with no record; ADR 0047 refuses those.
- **A cutoff from startup with the configured limits.** The limits are not approved and the mount is not confirmed.
- **A session with an empty plan.** A session on disk for no frames, and one more thing to resolve after a restart.

## Consequences

- After a restart the operator can confirm the mount and have its cutoff without a plan.
- The cutoff of such a claim is sent without a record, said in the state as in ADR 0047, and does not survive a restart.
- A mount that is not connected needs a session, or its driver connected elsewhere, first.
- Tests run against the fakes. Nothing here is checked on hardware.

## References

ADRs 0010, 0024, 0029, 0047, 0048; issue #294.
