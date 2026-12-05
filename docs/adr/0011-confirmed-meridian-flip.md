# 0011. The meridian flip step and its confirmation

- Status: Accepted
- Date: 2026-12-05

## Context

The driver has no flip command. It picks the pier side from the target's hour angle on each go-to, so a go-to after the meridian flips. Nothing found stops tracking at a meridian limit. This rests on source reading; bench checks 2 and 7 are open.

## Decision

We will measure time past the meridian as the hour angle `H`, the signed difference of local sidereal time and the target's RA of date, normalized to −12 h ≤ `H` < +12 h. We will flip by re-sending the target after `H_min`, only from the core's flip step and only after the operator confirms that flip. The operator sets `H_max` for the rig; no exposure starts that cannot end before the tracking cutoff begins. `H_max` has no default: the sequence refuses to start until the operator sets the value measured in bench check 7, and the operator approves it at session start. `H_min` defaults to 5 minutes past the meridian and is adjustable; this is a margin chosen by design, not a measured figure.

Between the meridian and the flip the core sends no other go-to to that target. Success requires the go-to to finish, pier side to change from `PIER_WEST` to `PIER_EAST`, and tracking and motors to be running; centering follows. Failure makes the mount unknown, with no retry. Without a confirmed flip, including while the sequence is paused or finished, the core turns tracking off no later than `H_max` if the state is known; in an unknown state it only alerts.

The cutoff is coordinated, and starts a lead time before `H_max`: stop PHD2 and wait for it, wait for pending guide pulses to finish, turn tracking off, then confirm both axes stay stopped. If PHD2 or the pulses have not finished by `H_max`, tracking off is sent anyway with an alert. If the axes are not confirmed stopped, the core alerts and treats the mount as unknown. The lead time is not yet set; it depends on part D and bench check 9.

A go-to to a new target that changes pier side is not a flip: the operator starts or approves it, and its expected side is shown beforehand and verified afterward.

## Considered options

- **Confirmed re-send of the target with pier-side check (chosen).**
- **Force the side with `TARGETPIERSIDE`.** Rejected: the driver warns of collisions.
- **Confirm by plate solve only.** Rejected: it does not show the pier side.
- **A single tracking-off command at `H_max`.** Rejected: from source reading, a pending RA guide pulse restarts the motor afterward.
- **Automatic flip or retry.** Out of scope for the alpha.

## Consequences

An absent operator loses imaging time, and tracking stops by `H_max` only while the Mac and core are working. The cutoff lead shortens the usable time before the flip. `H_max` must be measured per rig.

## References

[Charter](../charter.md) rules 2 and 5; [mount control](../02-mount.md), section 3 and bench check 9.
