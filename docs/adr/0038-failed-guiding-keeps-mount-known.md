# 0038. A failed guide or dither pauses the sequence and does not by itself make the mount unknown

- Status: Accepted
- Date: 2026-12-05

## Context

ADR 0010 makes the mount unknown when a motion-related command does not reach its expected end, and `guide` and `dither` move the mount. ADR 0015 only pauses the sequence when settling fails. After a flip the two readings differ (issue #102). An unknown mount gets no tracking cutoff. In PHD2 v2.6.14 source the settle failure path was not seen to stop guiding.

## Decision

We will treat a `guide` or `dither` that fails, times out, gets no reply or loses its connection as a guider failure (ADR 0015), after a flip or at any other time, including a calibration the operator confirmed. The step ends `failed` or `unknown` in the journal and is not repeated without confirmation. No exposure starts and the sequence pauses. A flip step that passed its checks stays `done`.

This alone does not make the mount unknown. The mount's own reports are still judged by ADR 0010, and any failure there makes it unknown. Guide pulses while PHD2 may still be guiding are not an unexplained change. The cutoffs of ADR 0011 and ADR 0037 stay in force. We send no `guide`, `dither` or `stop_capture` in response; a cutoff, an operator's Stop and the confirmation rule of ADR 0016 are unchanged.

The pause says what failed, that PHD2 may still be moving the mount, the tracking state the mount reports (including unknown or busy), and whether the mount's state is known.

## Considered options

- **Pause, mount stays known (chosen).** Keeps the tracking limits and matches ADR 0015.
- **Make the mount unknown.** Disables the cutoffs while the mount keeps tracking, over a cause such as a lost star.
- **Special rule for the post-flip resume only.** Two behaviors for the same evidence.
- **Retry or continue unguided.** Already rejected by ADR 0015.

## Consequences

The core may be waiting while PHD2 still sends pulses. If PHD2 does not answer at a cutoff, tracking off is sent anyway (ADR 0011), and a motor that restarts makes the mount unknown. This amends ADR 0010: `guide` and `dither` are excepted from its "motion-related command" rule. A failed `stop_capture` before a slew still blocks the slew (ADR 0016) and is not changed here. Tests cover each failure after a flip, the cutoff afterward, and a mount report failing during the same window. Revisit after bench G4 and B9.

## References

ADRs 0010, 0011, 0015, 0016, 0026, 0029; docs/02-mount.md, sections 3 and 6; docs/03-guiding.md, sections 1, 2 and 4; issue #102.
