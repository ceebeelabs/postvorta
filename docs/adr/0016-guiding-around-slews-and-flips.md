# 0016. Stop guiding around slews, and calibrate only on confirmation

- Status: Proposed
- Date: 2026-12-05

## Context

Pause still schedules moves in PHD2's code, and no slew check was found for INDI mounts. PHD2 adjusts calibration for the pier side only when it knows both sides. `guide` calibrates, moving the mount, when no calibration exists.

## Decision

We will send `stop_capture` and confirm `Stopped` before any slew or flip, and not slew otherwise. PHD2's mount connection will be the INDI mount. After the move we will require a known pier side, then send `guide` with `recalibrate: false`. We will not call `flip_calibration`. If `get_calibrated` is false, or the operator asks to recalibrate, we will ask for confirmation first. A confirmed calibration runs under a configurable overall deadline (suggested 10 minutes, a proposal not taken from any source), because PHD2 has no calibration timeout. After a restart or lost connection we send no motion-causing PHD2 request without confirmation.

## Considered options

- **Stop and restart (chosen).** One verifiable state before motion.
- **Pause and resume.** May keep moving the mount.
- **Rely on PHD2 stopping on slew.** Not verified for INDI.
- **ST-4 guiding with `flip_calibration`.** PHD2 has no pointing information; Postvorta would have to track calibration sides.

## Consequences

Each target and flip pays for star selection and settling. The mount is shared through INDI by two clients. ST-4 setups are unsupported. Revisit after bench G6 and G7, and with part C's decisions.

## References

[Guiding](../03-guiding.md), section 4; [PHD2 manual](https://openphdguiding.org/man-dev/Basic_use.htm).
