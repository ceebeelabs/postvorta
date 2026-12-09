# 0049. Keep the Mac awake while a tracking cutoff can act

- Status: Accepted
- Date: 2026-12-09

## Context

[ADR 0035](0035-keep-awake-with-caffeinate.md) runs `caffeinate` for the length of a session. The tracking cutoff of a confirmed mount goes on after a sequence has finished and after its session is closed ([ADR 0047](0047-tracking-cutoff-outlives-the-session.md)). A Mac that idle-sleeps then leaves the mount tracking with nothing to stop it (issue #307).

## Decision

This amends ADR 0035 in what the Mac is kept awake for. We will run the same command while a session is active or paused, **or a claim's cutoff may still act**. A cutoff may act while:

- its mount is known and not stopped (tracking, slewing, or starting or stopping tracking); or
- it has begun and not ended, until the axes are confirmed stopped, as long as the mount is known.

An unknown mount is sent nothing, and only the operator's confirmation in a session makes it known. A stopped mount is sent nothing either: if it starts to track without a command of ours, it is unknown. So neither keeps the Mac awake with no session, and nor does a mount never confirmed.

A child that could not start or ended early is reported as before, and is not replaced while it is still wanted for the same opening of a session.

## Considered options

- **While the cutoff can still send to the mount, and to the end of one that has begun (chosen).** The Mac may sleep once there is nothing left to do.
- **While any claim is kept.** Simple, but the Mac would stay awake until the core quits, after the mount was stopped or lost too.
- **While the mount is known, stopped included.** Nothing could be sent to such a mount, and it would stay awake the same way.

## Consequences

- A stopped mount's cutoff that has not begun does not keep the Mac awake, although it would still stop PHD2's capture when due. Once begun, it does until it ends.
- A mount left tracking keeps the Mac awake until its cutoff, on battery too.
- Lid close and forced sleep are not prevented, as before.
- Tests run a stand-in program against the fakes. Nothing here is checked on hardware.

## References

ADRs 0035, 0047; docs/07-architecture.md, section 9; issue #307.
