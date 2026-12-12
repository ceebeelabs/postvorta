# 0092. Keep watching a cutoff under way when Stop is pressed beside a new claim

- Status: Accepted
- Date: 2026-12-12

## Context

[ADR 0047](0047-tracking-cutoff-outlives-the-session.md) drops the claim kept after a session when the operator presses Stop while a later session's claim is there, since the Stop goes through the later claim's gate alone. A cutoff of the kept claim that is still under way ends with it (issue #546). A test against the fakes showed this with tracking off sent and not seen to end: the Stop sent its abort and `stop_capture`, the state dropped the cutoff's line, no alert and no later confirmation said that the end was not seen, and the next claim did not take the cutoff over, because [ADR 0052](0052-finished-cutoff-carries-to-the-next-session.md) hands over only a finished one.

Whether an abort stops tracking on a real mount is not known: it rests on source reading ([mount control](../02-mount.md)) and has not been checked on hardware.

## Decision

This amends ADR 0047 and ADR 0052, and nothing else in them.

**The claim is kept.** A Stop beside an unconfirmed claim no longer drops a kept claim whose cutoff is under way. The claim stays until a mount is confirmed, as before the Stop, so its cutoff is seen to its end. A kept claim whose cutoff has not begun or has finished is dropped as before.

**Its gate is told of the Stop.** The kept claim's gate is told that a Stop was sent, and sends nothing for it. It then expects the mount to stop, within the abort's deadline, as after a Stop of its own: tracking off and both axes stopped confirm the cutoff, and a mount that does not stop by then is unknown to it, and it sends that mount no further command. A tracking off not yet sent is withdrawn. The cutoff's own steps go on as for any claim: its `stop_capture` may still be sent while the mount is known.

**What is said.** The state goes on showing the cutoff's report, and the alerts of the cutoff go on being raised. Where the end is not seen, the report says so until a mount is confirmed.

**At the next confirmation** a cutoff that was told of a Stop and is still not finished is handed to the new claim as one whose tracking off was not confirmed. [ADR 0048](0048-standing-down-a-tracking-cutoff.md) then applies: a confirmation of a stopped mount stands it down, and a mount confirmed tracking keeps its refusals.

The journal gains no record kind: the Stop is recorded through the later claim's gate as before, and the kept claim has no journal.

## Considered options

- **Keep the claim, tell its gate of the Stop (chosen).** Something watches whether tracking stopped, and nothing more is sent to the mount.
- **Keep the claim and do not tell its gate.** A mount that the abort stopped would look like a change that no command explains, and one that it did not stop could be sent tracking off by a gate that does not know a command of unclear effect went before it.
- **Send the Stop through both gates.** The kept gate learns of it from its own abort, but the mount and PHD2 are sent theirs twice.
- **Drop the claim and keep saying that the cutoff's end is unknown, in the state and in the confirmation question.** Sends nothing new, but nothing watches whether tracking stopped, although the claim that can is there.

## Consequences

- If the abort does not stop tracking, the kept claim does not send tracking off either: the mount is unknown to it after the deadline, and only the alert remains. The operator is at the Stop button, and has to look at the mount.
- The kept gate is told at the press, whatever becomes of the abort: the same holds where it fails or is not sent.
- While the kept claim is there, the Mac is kept awake as ADR 0049 says, and its PHD2 connection is made again as ADR 0055 says.
- A Stop with no other claim goes through the kept claim's gate as before. A cutoff still under way at the next confirmation is then not handed over, as before; the new claim's cutoff times its own.
- Tests run against the fakes. Nothing here is checked on hardware: in particular not what an abort does to tracking, nor how soon a real mount reports the axes stopped.

## References

ADRs 0010, 0047, 0048, 0052; issue #546.
