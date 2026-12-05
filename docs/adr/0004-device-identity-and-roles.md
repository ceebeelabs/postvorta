# 0004. Identify devices by name and serial, and keep one owner per camera

- Status: Proposed
- Date: 2026-12-05

## Context

INDI addresses a device by name. The ZWO driver builds names from the model and
adds a number for duplicates in creation order, so a name is not identity. It
publishes a serial number (`Serial Number.SN`) when the SDK returns one, only
while the device is connected. It also briefly opens each new camera to read
that serial, including a guide camera PHD2 may hold. This rests on driver and
PHD2 source; nothing here is checked on hardware.

## Decision

We will have the operator assign each role to an INDI device name and, where
published, a serial. On each connection we connect only that name, read the
serial and compare. On a mismatch we disconnect that device and stop. We will
not connect other devices to search for a serial.

A device that published a serial when assigned and now publishes none is a
mismatch. A device that never published one is accepted by name, with a warning,
only if no other connected device is of the same model.

PHD2 owns the guide camera through its own ZWO support. Postvorta never connects
it in INDI. The INDI server starts before PHD2 connects. Two connected cameras of
the same model are unsupported, even when their serials differ. A driver
restart or camera hot-plug during a session pauses the sequence. Serials stay
in local configuration only.

## Considered options

- **Name plus serial, PHD2 native (chosen).** Detects a swapped camera and keeps
  guiding independent of the INDI driver process.
- **Name only.** Cannot detect two same-model cameras trading names.
- **Serial discovery by connecting every camera.** Could open the guide camera.
- **Driver nicknames.** Need a restart and are not checked for uniqueness.
- **PHD2 through INDI.** One process owns both cameras, but one failure takes
  both.

## Consequences

A renamed device needs the operator to assign it again. Bench checks B8 to B10
must pass. Native sharing is a condition of this decision, and it has not been
checked: revisit it if the sharing check (B10) fails. If native sharing fails on
macOS, supersede this with PHD2 through INDI.

## References

- docs/01-indi.md, "Device identity" and "PHD2 and the INDI server"
- Issue #2
