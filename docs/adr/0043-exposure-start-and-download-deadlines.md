# 0043. The exposure's start and its download have separate deadlines

- Status: Accepted
- Date: 2026-12-07

## Context

ADR 0041 gave an exposure one deadline, `exposure_overrun_seconds`, because the
INDI adapter bounded its start and its download together. They are different
waits: a camera taking a command, and a whole frame being read out and moved.
`CCD_EXPOSURE` goes `Busy` while the driver counts down and `Ok` on completion
(`docs/01-indi.md`, "What the camera reports"), and the driver sends the image
before `Ok` with fast exposure off (same document, "Order").

## Decision

This amends ADR 0041's single exposure key, `exposure_overrun_seconds`: it
becomes two keys, both required, neither with a default. The rest of ADR 0041
stands.

- `exposure_start_seconds`: from sending the exposure until the camera
  acknowledges it, by reporting `Busy`. An answer or the first of the image
  ends this wait too. Past it, the exposure is unknown: the camera did not
  acknowledge the start.
- `exposure_download_seconds`: what the image may take to arrive once the
  exposure's own time is over, and how long it may stand still while it
  arrives. The exposure's time is counted from the acknowledgment, so what the
  start did not use is not added to the download. An image that does not
  arrive is unknown, with a reason of its own.

`exposure_overrun_seconds` is no longer a key: a file that has it is refused by
name, as any unknown key is.

## Considered options

- **Busy as the acknowledgment (chosen).** It is the state the exposure takes
  while the driver counts down, so it comes before the exposure's end.
- **Ok as the end of the start.** `Ok` follows the exposure and, with fast
  exposure off, the image, so it cannot bound either wait alone.

## Consequences

A configuration written for ADR 0041 has to be edited. A camera or driver that
did not report `Busy` would end every exposure longer than the start's deadline
as unknown; that the real camera reports it, and how soon, is not checked on
hardware, and neither figure is measured. The bench checks are in
`docs/config.example.toml`.

## References

ADR 0005; ADR 0041; `docs/01-indi.md`; `docs/config.example.toml`.
