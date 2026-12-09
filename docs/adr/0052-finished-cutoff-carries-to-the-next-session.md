# 0052. A finished cutoff carries to the next session of the same run

- Status: Proposed
- Date: 2026-12-09

## Context

ADR 0047 keeps a confirmed mount's claim and its tracking cutoff after the session ends. ADR 0048 says that once a cutoff has finished, only the operator stands it down: by the confirmed flip, or by confirming the mount stopped. The record that the cutoff ran lived in the gate of the session that held the claim, so a session started later did not see it, and the rule was not enforced across sessions (issue #316).

## Decision

**Within a core run.** When the operator confirms the mount in a new session, the core hands the finished cutoff's report from the kept claim's gate to the new session's gate before the confirmation is taken. The new gate then refuses what the earlier one did. The confirmation stands the cutoff down only if the mount is confirmed stopped (ADR 0048); a mount confirmed tracking leaves it in force, and go-to and tracking on are refused with the cutoff's reason. A cutoff still taking its steps is not handed over: the kept claim goes on acting until the new claim takes over, as in ADR 0047.

**Across a restart.** It is not carried. The journal records the cutoff, but a restart leaves the mount unknown (ADR 0047, ADR 0024), nothing is sent until the operator confirms it, and that confirmation is the stand-down ADR 0048 already describes for a restart. Reading the cutoff back from a journal would add a second source for the same refusal and a way to refuse after the operator has looked at the mount.

## Considered options

- **Hand over the report within the run; nothing across a restart (chosen).** Closes the gap with the state the core already has.
- **Also rebuild the cutoff from the journal at startup.** Adds a path that has to be reconciled with the mount read at startup, for a case the confirmation already covers.
- **Leave it.** The new session's own limit check still applies, but the rule of ADR 0048 stays unenforced.

## Consequences

- Tests against the fake cover the gate and the session flow; nothing was checked on hardware.
- Revisit if a restart without the operator's confirmation is ever allowed to act on the mount.

## References

ADRs 0024, 0047, 0048; issue #316.
