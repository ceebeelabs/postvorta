# 0010. When the mount's state is unknown

- Status: Proposed
- Date: 2026-12-05

## Context

The charter forbids moving the mount from an unknown state. The EQMod driver derives position and pier side from step counts and an assumed start, can report tracking off while motors run, and reconnects on its own. These rest on source reading ([mount control](../02-mount.md), sections 1 and 5), not bench checks.

## Decision

We will treat the mount as unknown on core start; on any loss of the server or device connection; on any motion-related command that does not reach its expected end; on missing, Alert, stale or contradictory reports; and on any change no command from the core explains. Reports are judged against the motion phase: while a go-to or stop the core sent is in progress, tracking may read off while motors run. In that state the core sends no slew, sync, park, unpark, tracking change, guide pulse, disconnect or automatic abort. Only an operator confirmation, given against complete and consistent reports, makes the state known, and it does not survive a restart. An operator-pressed Stop is always sent: the press is the operator's confirmation, and the state stays unknown afterward.

## Considered options

- **Always unknown after start or reconnect (chosen).** Simple and matches the charter.
- **Trust the driver if its reports look consistent.** Rejected: a re-initialized mount reports consistently and wrongly.
- **Resume from the journal's last known state.** Rejected: the mount can move or be moved while the core is away.

## Consequences

Every interruption needs the operator. Hand-controller or other-client use during a session pauses it. Revisit after bench checks 4 and 5.

## References

[Charter](../charter.md) rules 1 and 5; [mount control](../02-mount.md).
