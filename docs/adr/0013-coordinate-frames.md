# 0013. Coordinate frames and where they are converted

- Status: Proposed
- Date: 2026-12-05

## Context

ASTAP solves in J2000. INDI's `EQUATORIAL_EOD_COORD` is epoch of date, and neither the INDI telescope base nor the driver was found to convert.

## Decision

We will store targets and solutions in J2000, with distinct types for J2000 and epoch-of-date coordinates, and convert only in the core's mount adapter, at the time of each command. The conversion applies precession, nutation and annual aberration, matching INDI's `J2000toObserved`; no refraction or proper motion.

## Considered options

- **Convert once at the mount boundary (chosen).**
- **Store epoch of date.** Rejected: it ages and disagrees with the solver.
- **Rely on `EQUATORIAL_COORD` or the driver.** Rejected: the driver was not found to accept J2000.

## Consequences

The core needs a tested astronomy routine under a compatible license (parts A and H). Differences from other clients' conventions are visible at the arcsecond level at most is an expectation to test, not a verified claim.

## References

[ASTAP](https://www.hnsky.org/astap.htm); [INDI standard properties](https://docs.indilib.org/drivers/standard-properties/); [libastro.cpp](https://github.com/indilib/indi/blob/master/libs/indicore/libastro.cpp).
