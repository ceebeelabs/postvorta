# 0018. FITS row order and Bayer handling

- Status: Accepted
- Date: 2026-12-05

## Context

INDI writes ROWORDER = 'TOP-DOWN'. Siril reads bottom-up and uses ROWORDER to
correct the Bayer pattern, and its documentation says not to flip stored data.
The ZWO driver's flip control does not change the reported pattern. What the
real camera delivers is not checked on hardware.

## Decision

We will keep the received row order and copy ROWORDER, BAYERPAT, XBAYROFF and
YBAYROFF. We will never flip or debayer stored pixels. A missing or
contradictory value, or a camera flip that is on or unknown, stops capture
with a message.

## Considered options

- **Keep received order and describe it (chosen).** Raw bytes survive.
- **Flip to bottom-up and adjust the pattern.** Changes data and adds a place
  for parity errors.
- **Assume defaults when keywords are missing.** Guessing.

## Consequences

Frames may look mirrored in some viewers. Color correctness rests on bench
check 1 and on a Siril test with a negative control.

## References

`docs/05-fits.md`, section 2; Siril FITS documentation and
`src/algos/demosaicing.c`; INDI `libs/indibase/indiccd.cpp`.
