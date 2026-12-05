# 0034. In-repository fakes, and a night that runs the real binary

- Status: Accepted
- Date: 2026-12-05

## Context

Tests run offline, on loopback, with no hardware.

## Decision

We will keep fake INDI, PHD2 and solver programs in `testkit`, on free ports, sharing no parsing code with the clients. The simulated night and restart tests run the real binary; disk faults are injected. Time stays real, with short settings.

## Considered options

- **Own fakes (chosen).** Scriptable faults and documented quirks.
- **INDI simulators and PHD2.** External programs in CI, with faults hard to script.
- **Mock traits only.** Skips the protocol code.

## Consequences

Fakes encode our assumptions and can be wrong; bench results must be fed back.

## References

docs/07-architecture.md, section 8; docs/02-mount.md; docs/03-guiding.md, section 6.
