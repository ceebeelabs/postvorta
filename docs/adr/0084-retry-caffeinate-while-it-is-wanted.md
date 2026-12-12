# 0084. Start caffeinate again while it is wanted

- Status: Accepted
- Date: 2026-12-12

## Context

[ADR 0049](0049-keep-awake-while-a-cutoff-can-act.md) says a child that could not start or ended early is not replaced while it is still wanted for the same opening of a session. A cutoff that outlives its session keeps the last opening's number, so a failure there was never retried, in the stretch where being awake matters most (issue #319).

## Decision

This amends ADR 0049, and ADR 0035 where it agrees. While `caffeinate` is wanted, for a session or for a cutoff alone, a child that could not start or ended early is started again by the keep-awake thread every 10 seconds, with no limit and never faster. The retry runs only in that thread and delays nothing else.

The log has the first failure of a run and the first success after it, not each failed try. A retried child is reported as running, and the "not kept awake" alert clears, once a look finds it alive. Wanting nothing, or a new opening, ends the run.

## Considered options

- **Retry whenever wanted, every 10 s (chosen).** One state, no special case for a cutoff.
- **Retry only while a cutoff alone is wanted.** Two states for little gain.
- **Change nothing.** A failure would last until the next session.
- **Backoff or a limit.** More to explain; the fixed interval already bounds the rate.

## Consequences

- A failing program is started every 10 s for as long as it is wanted.
- The interval is fixed, not configurable.
- Tests use the stand-in program. How the real `caffeinate` behaves when started again is not checked on hardware.

## References

ADRs 0035, 0049; docs/07-architecture.md, section 9; issue #319.
