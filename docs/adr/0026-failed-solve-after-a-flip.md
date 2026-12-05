# 0026. A failed solve after a flip does not make the mount unknown

- Status: Proposed
- Date: 2026-12-05

## Context

docs/02-mount.md says any failure of the flip step makes the mount unknown, with centering as one of its steps. ADR 0023 retries a failed solve once and then asks. ADR 0011 defines flip success by the go-to, pier side, tracking and motors.

## Decision

We will end the flip step as `done` once those checks pass. A solve that fails, times out or is canceled during the following centering is handled by ADR 0023. The mount stays known; guiding and the sequence do not resume. A motion command that does not reach its expected end still makes the mount unknown (ADR 0010).

## Considered options

- **ADR 0023 applies (chosen).** A solve moves nothing; clouds say nothing about the mount's state.
- **Stop and mark unknown.** Forces a mount confirmation for a sky or solver problem and blocks the tracking cutoff.
- **Resume without centering.** Imaging without knowing the framing.

## Consequences

The mount keeps tracking on the second side while the core waits, with no automatic limit there. This amends the reading of docs/02-mount.md, section 3.

## References

ADRs 0010, 0011, 0023; docs/02-mount.md; issue #8.
