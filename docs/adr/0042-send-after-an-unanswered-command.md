# 0042. A command left unanswered does not stop later ones to the same property

- Status: Proposed
- Date: 2026-12-07

## Context

The INDI protocol does not say which command an answer belongs to. So once a command is sent while an earlier one to the same property is unanswered, or an earlier one was left unanswered by a deletion or an unreadable reply, the client ends every later command to that property as `Unknown` until the next server connection. It still sends them (the client's code and its tests). Whether it should was left open: tracking off after an interrupted tracking on ends `Unknown` at the command.

Charter rule 1 forbids moving the mount after a motion command whose outcome is unclear until the operator confirms. An unanswered command is not only a fault: by our reading of the driver source, the EQMod tracking switch stays Busy for as long as tracking is on and is never answered Ok ([architecture](../07-architecture.md#unknown-and-busy), "Unknown and busy"), so a tracking off that follows a tracking on of ours overlaps it.

## Decision

We will keep sending. The client reports that it cannot tell the answer, and does not decide whether a command may be sent. The motion gate decides that (ADRs 0010 and 0029): while the mount is unknown it sends nothing but the operator's Stop, and once the operator has confirmed the mount again, a later command is allowed, to the same property too. Where the client still counts the earlier command as unanswered, the later answer is `Unknown`; for tracking, the mount's reports show what it did.

This keeps rule 1. A motion command whose outcome is unclear leaves the mount unknown: for tracking that is when the reports do not show its end by the deadline, or, as here, when a Stop interrupts it. Nothing then follows until the operator has looked at the mount and confirmed it against complete and consistent reports. A refusal in the client would add nothing to that.

## Considered options

- **Send, and report `Unknown` (chosen).** One place decides what may move the mount.
- **Refuse in the client until the next connection.** Rejected: it would also refuse a second Stop after an unanswered one, which ADR 0010 says is always sent, and the tracking off, the meridian cutoff's included, after a tracking on that the driver never answers Ok. Both only reduce motion.
- **Let the operator's confirmation reset the client's bookkeeping.** Rejected: a late answer to the earlier command could then be taken as the answer to the later one. Looking at the mount does not show which replies are still on the way.

## Consequences

- If the driver does not report the tracking switch again after the Stop, it reads unknown once the command's deadline has passed, and the operator cannot confirm until it is defined or updated again, or the server connection is made again. An update that is not Busy also ends the client's wait for the earlier command, and the answer to the tracking off is then read as usual. What a real driver and mount report there is **not checked on hardware**. The check is the bench step on [#71](https://github.com/ceebeelabs/postvorta/issues/71): with the mount stopped, send tracking on, press Stop before the mount reports tracking, record every `TELESCOPE_TRACK_STATE` update and the axis lights with their times, then confirm, send tracking off and record the same and the journal.
- A driver may still act on the earlier command late. The reports are what show it: tracking that does not read off by the deadline of the tracking off, or that changes afterward, makes the mount unknown.
- The same holds for a go-to. If `ON_COORD_SET` can no longer be told, the coordinates are not sent; if only the coordinates property cannot, the mount slews and the go-to ends unknown. Either way the mount is then unknown. Revisit if this shows up in use.
- The camera adapter's own refusal of an exposure after an unanswered one is unchanged.

## References

[Issue #233](https://github.com/ceebeelabs/postvorta/issues/233); [charter](../charter.md) rule 1; ADRs 0010, 0024 and 0029; `crates/indi/src/client.rs`; the test `after_an_unanswered_tracking_on_and_a_stop_tracking_off_is_sent_once_the_operator_confirms` in `crates/postvorta/tests/mount_gate.rs`.
