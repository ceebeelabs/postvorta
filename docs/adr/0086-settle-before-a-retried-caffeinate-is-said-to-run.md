# 0086. Say a retried caffeinate runs only after it has settled

- Status: Proposed
- Date: 2026-12-12

## Context

[ADR 0084](0084-retry-caffeinate-while-it-is-wanted.md) says a retried child is reported as running, and the "not kept awake" alert clears, once a look finds it alive. The first look is about 100 ms after the start. A program that exits a little later than that was reported as running and logged as recovered, then logged as ended early, on every retry, against the same ADR's rule that the log has the first failure of a run and the first success after it (issue #519).

## Decision

This amends ADR 0084 in one point. A child started again is reported as running, the alert cleared and the recovery logged only once it has stayed alive for 1 second, ten looks. A child that ends before then is a failed try: nothing is logged, the alert stays, and it is started again at the next 10-second retry. The first start of a run is unchanged and does not wait. Only the keep-awake thread waits.

One second is well past a program that fails right after it starts and a tenth of the retry interval. It is a choice, not a measurement.

## Considered options

- **1 second (chosen).** Simple, one constant.
- **A single look (ADR 0084).** Reports recovery for a child that is about to fail.
- **The whole retry interval.** Delays the clear of the alert by 10 s for no gain.

## Consequences

- After a failure, a working child clears the alert about 1 second after its start.
- A child that lives less than 1 second is not told as running. A real `caffeinate` that does so is not checked on hardware.

## References

ADR 0084; issue #519.
