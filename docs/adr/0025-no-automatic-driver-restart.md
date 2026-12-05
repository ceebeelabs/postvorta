# 0025. indiserver does not restart drivers

- Status: Accepted
- Date: 2026-12-05

## Context

`indiserver` 2.2.6 restarts a driver that closes, up to 10 times by default. Source reading suggests a restarted EQMod driver reports tracking off while the axes turn (bench check 4 of docs/02-mount.md is open).

## Decision

We will document and require starting the server with `-r 0`. The operator restarts it after a driver dies. The core treats the loss of the mount device as unknown and says the mount may still be moving.

## Considered options

- **`-r 0` (chosen).** No driver reappears with misleading reports. A restart would add no protection: the core would only alert, and the driver's tracking limit does not act while its tracking state is Idle.
- **Allow restarts.** The camera and wheel recover sooner, but so does the mount driver, and the limit is global.
- **Run two servers to set the limit per driver.** Complicates PHD2 and snooping; not examined.

## Consequences

A camera or wheel driver crash also needs the operator. If all drivers die the server exits. The core cannot verify the option. While the mount driver is gone, no software can stop the mount; use the power switch. The EQMod driver's own reconnect is unaffected. Revisit after bench checks A3 and 4.

## References

INDI v2.2.6 `indiserver/Constants.hpp`, `indiserver.cpp`, `DvrInfo.cpp`; ADR 0010; issue #42.
