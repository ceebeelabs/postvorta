# 0037. Stop tracking at an operator-set limit on the second side of the pier

- Status: Accepted
- Date: 2026-12-05

## Context

ADR 0011 turns tracking off only without a confirmed flip. After a flip nothing stops tracking, for example while the sequence is paused on a failed solve (ADR 0026). No meridian tracking limit was found in the INDI driver. A go-to to a target already past the meridian also puts the mount on the second side. These rest on source reading (docs/02-mount.md); no bench check has run.

## Decision

We will add `H_end`, the latest hour angle `H` (as defined in ADR 0011) at which the rig may track while the mount reports `PIER_EAST`. It is time past the meridian, measured on the rig, with no default. The operator approves it at session start with `H_max`. The sequence refuses to start if it is missing, if it is 12 hours or more, or if `H_end - L` is not later than `H_max`, where `L` is the cutoff lead.

**Hour angle.** `H` uses the RA of date of the target of the core's last go-to that ended `done`. If there is none, or the mount has been unknown since, `H` uses the RA the mount reports in `EQUATORIAL_EOD_COORD`. LST comes from `TIME_LST`. If a needed reading is missing, the mount is unknown (ADR 0010).

**When it is checked.** Whenever the core runs, the mount is known, it reports `PIER_EAST` and tracking is on: while exposing, running, paused, finished or idle, and immediately after the operator confirms an unknown mount. It is checked on each status update, and a monotonic deadline computed from the last `H` does not depend on a further update arriving.

**At the limit.** At `H >= H_end - L` we will run the coordinated cutoff of ADR 0011: stop PHD2 and wait, wait for pending guide pulses, turn tracking off, confirm both axes stay stopped. Tracking off is sent by `H_end` even if the earlier steps have not finished. If the axes are not confirmed stopped, we alert and treat the mount as unknown. The journal exception of ADR 0024 applies to this cutoff as well. An unknown mount gets no command.

**Before the limit.** On the second side no exposure starts unless it and the margin end before `H_end - L`. We will refuse a go-to whose predicted side is `PIER_EAST` and whose `H` is not earlier than `H_end - L`.

**No motion is started.** Nothing turns tracking back on, parks or slews after the cutoff.

**What the operator sees.**

- At start: `H_end` to approve, or the reason the start is refused.
- On the second side: the hour angle, the limit and the time left before the cutoff begins.
- At the cutoff: the sequence pauses and says the second-side limit was reached and whether tracking was confirmed off. It also says if PHD2 did not confirm, or if the commands could not be recorded.
- If the mount is unknown, or is tracking on the second side with no usable `H_end` or `L` configured: a persistent alert that Postvorta will not stop tracking and the operator must check the mount.

## Considered options

- **Operator-set hour angle with the existing cutoff (chosen).** One definition of `H` and one tested stop sequence.
- **Limit only after the flip step.** Misses a go-to to a target already past the meridian, and a restart.
- **Only the core's target RA.** Leaves a confirmed mount with no core target without a limit.
- **Driver horizon limits.** An altitude floor; cannot express a clearance limit high in the sky and works only while the driver runs.
- **A default value.** No safe value is known.
- **Park at the limit.** Starts motion.

## Consequences

An absent operator loses imaging time, and tracking stops only while the Mac, core and drivers are working. One value covers every declination, so it must be the smallest measured. If that is too small for `H_end - L` to be later than `H_max`, the operator lowers `H_max`; otherwise a late confirmed flip could be cut off as soon as it lands. `H` assumes sidereal tracking. The mount-reported RA is only as good as the driver's step counts, which the operator has just confirmed. The first-side cutoff of ADR 0011 appears to have the same gap when the core has no target of its own; it is not changed here (issue #157). This amends ADR 0011 (a second cutoff, and more exposure and go-to refusals), ADR 0024 (its exception covers both cutoffs) and ADR 0026 (its consequence that there is no automatic limit on the second side is superseded by this cutoff). Southern hemisphere behavior is not verified. Revisit after bench checks B2, B9 and B10.

## References

ADRs 0010, 0011, 0024, 0026; docs/02-mount.md, sections 1, 3 and 6; issue #91.
