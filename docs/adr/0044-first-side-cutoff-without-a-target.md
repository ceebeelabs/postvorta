# 0044. Time the first-side cutoff from the reported RA when there is no target

- Status: Accepted
- Date: 2026-12-08

## Context

ADR 0011 computes the hour angle `H` of the first-side tracking cutoff from the target. A mount can track with no target: the operator confirms one the core has not pointed. In the code before this record it was alerted and never cut off. After an unknown state the code also kept the last go-to's target, although the mount may have been moved meanwhile. ADR 0037 closes both gaps on the second side with the RA the mount reports (issue #157).

## Decision

**Targets that count.** `H` uses the targets of the core's go-tos since the operator last confirmed the mount. A target handed to the cutoff when it is made counts until a go-to ends, or the mount is confirmed after becoming unknown.

**Second side.** A mount that is known and reports `PIER_EAST`, settled, is exempt from the first-side limit, also when no go-to of this run of the core has ended. The operator's confirmation stands in for the ended go-to: it is accepted only when the mount's reports are complete and consistent, pier side included. The exemption uses the reported pier side, never an expected one. A go-to keeps the exemption it began with. An unknown mount is not exempt, and a pier side or position that is unknown or not settled never lifts the limit and makes the mount unknown (ADR 0010).

**With none.** While the mount is known, tracking and not exempt, `H` uses the RA of date it reports in `EQUATORIAL_EOD_COORD`, with LST from `TIME_LST`. During a go-to begun from such a mount, the RA reported before it counts. A mount that is known not to track gets no limit from its position.

**A position that is not settled** is treated as no exemption, not as the limit applying now: it never lifts or moves the limit. The RA last read of the known, tracking mount stays, and times the alerts. Such a reading makes the mount unknown (ADR 0010), so nothing is sent; a mount that has never been confirmed has no RA to keep.

**While unknown.** A cutoff that falls due while the mount is unknown does not begin: the operator is alerted, and after the confirmation it is judged again from what then counts. One that began while the mount was known keeps its targets and goes on when the mount is confirmed.

Nothing new is sent to the mount: no go-to, no flip, no tracking on. This amends ADR 0011.

## Considered options

- **The reported RA when there is no target (chosen).** The same fallback as ADR 0037.
- **Treat an unsettled position as the limit applying now.** An unknown mount gets no command either way, and the cutoff would then act after every confirmation, wherever the mount is.
- **Exempt the second side only after a go-to of this run has ended.** After a restart following a meridian flip, the confirmation would be followed at once by the cutoff, and the session could not continue.
- **Keep the earlier target after an unknown state.** It says nothing about a mount that was moved.
- **Only alert.** Leaves the mount tracking with no limit.

## Consequences

- A restart after a meridian flip can continue: the confirmed mount on `PIER_EAST` is not cut off, and its go-tos are not refused for the first-side limit.
- A pier side that is misreported as `PIER_EAST` on the first side goes uncut. The pier-side bench check (issue #58) covers it.
- Until ADR 0037's limit is built, a mount that is exempt has no automatic tracking limit.
- A mount on `PIER_WEST` whose tracking is turned on where its reported RA is already past the limit is cut off at once. What the EQMod driver reports at the home position was not checked.
- The reported RA is only as good as the driver's step counts and sync data, which the operator has just confirmed. This rests on tests against a fake; nothing was checked on hardware.
- Revisit when ADR 0037's limit is built, and after bench check 7 and issue #58.

## References

ADRs 0010, 0011, 0024, 0037; docs/02-mount.md, section 3, "Tracking cutoff"; issues #58, #157.
