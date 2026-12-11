# 0072. Stand a tracking cutoff down on a claim kept after its session

- Status: Accepted
- Date: 2026-12-11

## Context

[ADR 0063](0063-stand-a-cutoff-down-with-no-session.md) says that an earlier cutoff is in force, and offers the stand-down, on the claim of the `mount` command. A confirmed claim kept after its session ([ADR 0047](0047-tracking-cutoff-outlives-the-session.md)) is left out. There is no session then because the next one did not open, and the kept claim's cutoff can still refuse go-to and tracking on, with nothing offered to lift that (issue #407).

## Decision

With no session open or being resolved, the confirmed claim there is, whether the `mount` command made it or it was kept after its session, is treated the same. The state says that an earlier cutoff is in force on it (`mount.cutoff_in_force`), and the core offers `cutoff_stand_down` whenever its gate has one to ask and no other question is open: a finished cutoff, its own or an earlier one, on a mount known to be stopped ([ADR 0048](0048-standing-down-a-tracking-cutoff.md)). The offer is withdrawn when that no longer holds. Answering it sends nothing and runs nothing.

This amends ADR 0063, which left a claim kept after its session out.

**Unchanged.** With a session open or being resolved, a kept claim is offered nothing: the confirmation of that session's mount takes over its finished cutoff ([ADR 0052](0052-finished-cutoff-carries-to-the-next-session.md)). A mount that is unknown has no offer.

## Considered options

- **Offer it on every claim with no session (chosen).** The same question and checks as for the `mount` command's claim.
- **Keep to the `mount` command.** The operator has to confirm the mount anew, with its limits, for a mount already confirmed and known to be stopped.
- **Offer it beside a session whose mount is not yet confirmed.** That session's own questions are about the same mount, and its confirmation of a stopped mount already stands the cutoff down.

## Consequences

- After a session did not open, the operator can lift the cutoff, and the next session's claim then takes over nothing.
- The kept session's journal is closed, so the answer is in no journal, as with no session in ADR 0063.
- It rests on the driver's tracking state and motor lights, as ADR 0048 says. Tests run against the fakes; nothing is checked on hardware.

## References

ADRs 0047, 0048, 0052, 0063; issue #407.
