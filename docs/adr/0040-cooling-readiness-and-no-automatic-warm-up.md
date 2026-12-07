# 0040. Cooling readiness, and no automatic warm-up

- Status: Proposed
- Date: 2026-12-06

## Context

Dark and bias frames are only useful with lights if the sensor was at the same
temperature, and the base INDI driver reports a temperature and a cooler state
but nothing that says the sensor is stable. The owner's decision 4 in
`docs/08-backlog.md` sets the rule for the sequence (P31, #134): a target, a
tolerance, a wait of at most 15 minutes, and no automatic warm-up. This ADR
records it. Nothing about how real cooler hardware behaves has been measured
(bench check #33).

## Decision

We will let the operator set, in the plan, a cooling target in degrees Celsius,
a tolerance, and a wait. The tolerance defaults to 1 °C, a choice that is not
measured. The wait defaults to, and is at most, 15 minutes.

- The sequence sends the target once per run, as a journaled cooler step, before
  the first exposure that is taken, and again after the operator has
  acknowledged a device change (a restarted driver cannot be assumed to have
  kept it).
- Before every exposure the sequence reads the camera. The exposure starts only
  if the cooler reads on and the temperature reading is settled (not busy,
  alert or unknown) and within the tolerance of the target. Otherwise it reads
  again, every second, until the wait has passed.
- After the wait the sequence pauses, with a reason that says what the camera
  last reported, and asks. Resuming waits again.
- The target is written to `SET-TEMP` of every frame and to the calibration
  folders' names (ADR 0021).
- The core never sends a warm-up or turns the cooler off: not at the end of a
  sequence, on a pause, on a stop or on a failure. Warming up is the
  operator's.
- A cooler step with no outcome after a crash needs the operator's
  confirmation like any other step that is not on ADR 0008's list.

## Considered options

- **Wait for a settled reading within a tolerance, then pause (chosen).** Simple,
  uses only what the driver reports, and leaves the decision to the operator.
- **Wait for the temperature to hold for a period.** Needs a period no
  measurement supports.
- **Warm up at the end.** Rests on a cooler's safe ramp rate, which is not
  known, and is an automatic action the alpha's scope leaves out.

## Consequences

An operator who wants a different tolerance sets it. A camera that cools
slowly pauses the sequence rather than taking frames at the wrong temperature.
The sequence leaves the cooler on; the operator warms the camera up.
Revisit after bench check #33.

## References

`docs/08-backlog.md`, P31 and decision 4; ADR 0008, ADR 0021, ADR 0028; #134.
