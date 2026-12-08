# 0044. Time the first-side cutoff from the reported RA when there is no target

- Status: Proposed
- Date: 2026-12-07

## Context

ADR 0011 computes the hour angle `H` of the first-side tracking cutoff from the target. A mount can track with no target: the operator confirms one the core has not pointed. In the code before this record it was alerted and never cut off. After an unknown state the code also kept the last go-to's target, although the mount may have been moved meanwhile. ADR 0037 closes both gaps on the second side with the RA the mount reports (issue #157).

## Decision

**Targets that count.** `H` uses the targets of the core's go-tos since the operator last confirmed the mount. A target handed to the cutoff when it is made counts until a go-to ends, or the mount is confirmed after becoming unknown.

**With none.** While the mount is known and tracking, `H` uses the RA of date it reports in `EQUATORIAL_EOD_COORD`, with LST from `TIME_LST`. During a go-to begun from such a mount, the RA reported before it counts. A mount that is known not to track gets no limit from its position.

**A position that is not settled** is treated as no exemption, not as the limit applying now: it never lifts or moves the limit. The RA last read of the known, tracking mount stays, and times the alerts. Such a reading makes the mount unknown (ADR 0010), so nothing is sent; a mount that has never been confirmed has no RA to keep.

**While unknown.** A cutoff that falls due while the mount is unknown does not begin: the operator is alerted, and after the confirmation it is judged again from what then counts. One that began while the mount was known keeps its targets and goes on when the mount is confirmed.

The second-side exemption is unchanged: `PIER_EAST`, settled, after a go-to of this run of the core has ended. Nothing new is sent to the mount: no go-to, no flip, no tracking on. This amends ADR 0011.

## Considered options

- **The reported RA when there is no target (chosen).** The same fallback as ADR 0037.
- **Treat an unsettled position as the limit applying now.** An unknown mount gets no command either way, and the cutoff would then act after every confirmation, wherever the mount is.
- **Keep the earlier target after an unknown state.** It says nothing about a mount that was moved.
- **Only alert.** Leaves the mount tracking with no limit.

## Consequences

- A confirmed mount that tracks on `PIER_EAST` before any go-to of this run has ended, after a restart following a flip for example, is not exempt: past `H_max - L` it is cut off at once. This loses imaging time and starts no motion.
- The same holds for a mount whose tracking is turned on where its reported RA is already past the limit. What the EQMod driver reports at the home position was not checked.
- The reported RA is only as good as the driver's step counts and sync data, which the operator has just confirmed. This rests on tests against a fake; nothing was checked on hardware.
- Revisit when ADR 0037's limit is built, and after bench check 7.

## References

ADRs 0010, 0011, 0024, 0037; docs/02-mount.md, section 3, "Tracking cutoff"; issue #157.
