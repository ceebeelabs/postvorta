# 0029. One motion gate owns every command that moves the mount

- Status: Proposed
- Date: 2026-12-05

## Context

Rules 1 and 2. PHD2 guiding, dithering and calibration also move the mount.

## Decision

We will move the mount and guider command objects into a gate in its own crate. It checks state and confirmation, journals intent, sends and judges the outcome. INDI send handles are issued once per device. Only the gate creates a flip confirmation. Mount driver connection is allowed while unknown only with the operator's confirmation.

## Considered options

- **Ownership by one gate (chosen).** No other code can reach the commands.
- **Permit tokens passed to adapters.** Works, but the adapters stay widely reachable.
- **Checks at each call site.** One forgotten check moves the mount.

## Consequences

Other programs can still move the mount; ADR 0010 detects it afterward.

## References

ADRs 0008, 0010, 0011, 0016.
