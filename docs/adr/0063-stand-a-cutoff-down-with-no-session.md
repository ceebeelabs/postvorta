# 0063. Stand a tracking cutoff down with no session

- Status: Proposed
- Date: 2026-12-09

## Context

[ADR 0053](0053-confirm-the-mount-with-no-session.md) lets the operator confirm the mount with the `mount` command and no session, and asks only for the mount's state. A cutoff that ran on an earlier claim is handed to that claim ([ADR 0052](0052-finished-cutoff-carries-to-the-next-session.md)) and stays in force if the mount is confirmed tracking, but the state did not say so, and the stand-down of [ADR 0048](0048-standing-down-a-tracking-cutoff.md) was asked only in a session (issue #382).

## Decision

**The note.** While an earlier cutoff is in force on a claim made with the `mount` command and confirmed, the state says so with no session (`mount.cutoff_in_force`).

**The offer.** On such a claim, with no session open or being resolved and no other question open, the core offers `cutoff_stand_down` whenever its gate has one to ask: a finished cutoff, its own or an earlier one, on a mount known to be stopped (ADR 0048). It is withdrawn when that no longer holds. Answering it sends nothing and runs nothing. This amends ADR 0053, which asked only for the mount's state.

**Unchanged.** A claim kept after its session is not offered it. A mount that is unknown has no offer: the `mount` command, which claims it anew and asks for its state, is the way, as before.

## Considered options

- **Offer it on the claim of the `mount` command (chosen).** The same question and checks as after a plan with no lights.
- **Say the note only, and stand down with the `mount` command again.** Confirming a stopped mount does stand it down, but takes the limits and the confirmation a second time for a mount already known.
- **Offer it on every kept claim.** Also changes what happens after a session, which issue #382 does not ask.

## Consequences

- With no session the operator can lift an earlier cutoff, and the next session's claim then takes over nothing.
- The offer stays open until it is answered or no longer holds.
- It rests on the driver's tracking state and motor lights, as ADR 0048 says. Tests run against the fakes; nothing is checked on hardware.

## References

ADRs 0048, 0052, 0053, 0056; issue #382.
