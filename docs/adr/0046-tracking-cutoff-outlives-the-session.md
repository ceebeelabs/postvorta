# 0046. Keep the tracking cutoff of a confirmed mount running after its session

- Status: Proposed
- Date: 2026-12-08

## Context

The server claimed the mount and PHD2 when a session was opened and dropped the claim, and the tracking cutoff with it, when the session was closed. After a session failed to open, or was closed for another one, a tracking mount had no limit and no alert (issue #281). [ADR 0037](0037-second-side-tracking-limit.md) asks for the limit to be checked whenever the core runs and the mount is known, idle included.

Only the operator makes a mount known, a confirmation does not survive a restart ([ADR 0010](0010-unknown-mount-state.md)), and the cutoff's limits are the ones the operator approves. In the server both happen only on the way into a session. So at startup there is no mount a cutoff could send anything to.

## Decision

**At startup** the core connects to the configured mount to read it, over a connection that claims no device, and connects it again when it is lost. It does not claim the mount's commands, and no cutoff runs: it could send nothing. The commands are claimed, and the cutoff started, when the operator has approved the limits for a session, as before.

**A mount the operator has not confirmed in this run gets no command** from any cutoff. The state carries an alert that Postvorta will not stop tracking.

**After the session.** A claim whose mount the operator confirmed is kept when its session is closed, with its cutoff and its PHD2 connection. It is dropped once the operator confirms the mount for a later session, whose cutoff takes over, or presses Stop while a later session's claim is there, whose gate alone is told of it. With no session, Stop goes through the kept claim's gate. A claim never confirmed is dropped with its session. An unknown mount gets no command from a kept claim either, and with no session it cannot be confirmed.

**No journal.** A kept claim has let go of its session's journal. Its cutoff sends PHD2 `stop_capture` and tracking off without a record and says so. This extends the exception of [ADR 0024](0024-cutoff-without-a-journal-record.md) from a journal that cannot be written to there being none. Every other command through its gate needs a record and is refused, except the operator's Stop.

**The state** says whether a cutoff is running, and carries the alert while none can act on the mount.

## Considered options

- **Keep the confirmed claim after its session (chosen).** Sessions claim and ask as they did.
- **One claim for the whole run, made at startup and shared by sessions.** A confirmation would carry into the next session, a cutoff that had begun would need a way to be stood down, and the command connection would need to be made again after a loss.
- **A cutoff from startup with the configured limits.** They are not approved, and it could send nothing.
- **Let the operator confirm the mount with no session.** A new path to a known mount, which the issue does not ask for.

## Consequences

- After a restart there is only the alert until the operator opens a session and confirms the mount.
- A kept claim does not connect again to the INDI server or to PHD2. After the first is lost the mount is unknown. After the second is lost PHD2 cannot be stopped; tracking off is still sent, and a guide pulse may then start the RA motor again, which makes the mount unknown and is alerted.
- A cutoff command under way when its session is closed has a record of intent and none of its outcome, so reopening that session asks the operator about the step.
- The record of a cutoff sent with no session is only the message in the state, which does not survive a restart.
- Tests run against the fakes. Nothing here is checked on hardware.

## References

ADRs 0010, 0011, 0024, 0029, 0037, 0044; docs/07-architecture.md, section 3; issues #274, #281.
