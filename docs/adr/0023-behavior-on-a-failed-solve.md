# 0023. Behavior on a failed plate solve

- Status: Proposed
- Date: 2026-12-05

## Context

A solve can fail for want of stars, a poor position hint, a wrong scale or a
broken installation. The alpha is supervised, and Postvorta stops instead of
guessing. Solving the same frame again moves nothing.

## Decision

On no solution or a timeout we will retry the same frame once with a wider
radius and a longer limit (defaults 10° and 60 s, then 30° and 180 s), then
stop and ask the operator.

A solve the operator cancels is neither a failure nor a timeout. On any
attempt, we discard its result, start no retry and stop the step that asked
for the solve. It never leads to a slew or a sync.

Too few stars, installation errors and unreadable input stop at once. Without
a trustworthy position hint we stop. A blind (180°) solve runs only when the
operator asks. A failed or timed-out solve never leads to a slew or a sync.

## Considered options

- **One wider retry, then ask (chosen).** Covers an ordinary pointing error
  and keeps the wait bounded.
- **Stop at the first failure.** Simplest, but interrupts the operator for
  errors a wider search fixes.
- **Widen automatically up to blind.** Long, unbounded in practice, and hides
  a bad hint or a wrong configuration.
- **Take new exposures automatically.** Deferred until bench results show it
  helps.

## Consequences

Some solvable situations wait for the operator. The radii and limits are
unmeasured and are revisited after the bench checks on real frames.

## References

- docs/04-plate-solving.md, section 6
- docs/charter.md, "The rules"
