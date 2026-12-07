# 0041. Step deadlines come from the configuration, and a rig may have no filter wheel

- Status: Proposed
- Date: 2026-12-06

## Context

ADR 0040 says the wait for the camera's temperature defaults to, and is at
most, 15 minutes. No other step of the sequence had a deadline the operator
could set, and no figure for any of them is measured on hardware. A rig may
also have no filter wheel, which ADR 0004's roles and `docs/05-fits.md`
section 6 (`nofilter`) allow for but the configuration could not say.

## Decision

We will read the deadline of every device step from a `[deadlines]` table of the
configuration (`docs/config.example.toml`): camera connect, camera command,
cooler command, the cooling wait, the exposure's overrun (its start and its
download), and, with a wheel, wheel connect and filter change. None has a
default. A sequence is not started while one is missing, and the refusal names
the key. This replaces the default in ADR 0040: the cooling wait is the
operator's figure, and the cap of 15 minutes stays. The plan no longer carries
a wait.

A rig with no wheel says so with `[filter_wheel] none = true`. Naming no wheel
is not the same, and a sequence does not start on it. A wheel that is named and
missing stops the sequence. On a rig with none, a plan that names a filter is
refused before anything is sent; lights are written without `FILTER`, in the
`nofilter` folder that `docs/05-fits.md` section 6 gives and ADR 0021 adopts.

## Considered options

- **A table of required keys (chosen).** Nothing is assumed; the file says what
  it was measured as.
- **Defaults marked as unmeasured.** A default would run unnoticed on hardware.

## Consequences

The start of a sequence needs a longer file. The exposure's start and download
share one key, because the INDI adapter bounds them together; a split needs a
change there. No figure is measured: each key in the example names its bench check.

## References

ADR 0004; ADR 0021; ADR 0040; `docs/05-fits.md`, section 6; `docs/config.example.toml`.
