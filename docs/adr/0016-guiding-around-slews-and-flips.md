# 0016. Stop guiding around slews, and calibrate only on confirmation

- Status: Proposed
- Date: 2026-12-05

## Context

Pause still schedules moves in PHD2's code, and no slew check was found for INDI mounts. PHD2 adjusts calibration for the pier side only when it knows both sides; otherwise it warns and carries on, and can still report calibrated. `get_calibration_data` does not give the saved side. `guide` calibrates, moving the mount, when no calibration exists.

## Decision

We will send `stop_capture` and confirm `Stopped` before any slew or flip, and not slew otherwise. PHD2's mount connection will be the INDI mount. Before reusing a calibration we will require a known current pier side and an established saved side: Postvorta saw that calibration complete on a known side, the operator confirmed in PHD2 that it was saved with that side, and `get_calibration_data` is unchanged. Only then will we send `guide` with `recalibrate: false`. Otherwise we stop and offer recalibration for the operator to confirm. We will not call `flip_calibration`. If `get_calibrated` is false, or the operator asks to recalibrate, we will ask for confirmation first. A confirmed calibration runs under a configurable overall deadline (suggested 10 minutes, a proposal not taken from any source), because PHD2 has no calibration timeout. When it expires we stop the sequence, say that PHD2 may still be calibrating and moving the mount, and send `stop_capture` only on the operator's confirmation. After a restart or lost connection we send no motion-causing PHD2 request without confirmation.

## Considered options

- **Stop and restart (chosen).** One verifiable state before motion.
- **Trust `get_calibrated` after a move.** It can be true when the saved side is unknown.
- **Pause and resume.** May keep moving the mount.
- **Rely on PHD2 stopping on slew.** Not verified for INDI.
- **ST-4 guiding with `flip_calibration`.** PHD2 has no pointing information; Postvorta would have to track calibration sides.

## Consequences

Each target and flip pays for star selection and settling. The mount is shared through INDI by two clients. ST-4 setups are unsupported. The operator checks each new calibration, and calibrations made in PHD2 directly are not reused. If PHD2's flip changes the calibration data, the next start after a flip asks for recalibration. Where PHD2 shows the saved side is not verified; if it does not, no calibration can be reused and this decision must be revisited. Revisit after bench G6 and G7, and with part C's decisions.

## References

[Guiding](../03-guiding.md), section 4; [PHD2 manual](https://openphdguiding.org/man-dev/Basic_use.htm).
