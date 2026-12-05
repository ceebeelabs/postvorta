# 0030. Tokio, with capture independent of clients

- Status: Accepted
- Date: 2026-12-05

## Context

Rule 4. Frame syncs block, and `indiserver` drops a client that falls far behind.

## Decision

We will use Tokio; one core task fed by a bounded non-waiting channel; state published with `watch`; a dedicated thread for receiving and committing frames; one journal writer thread.

## Considered options

- **This (chosen).** No path from a client back into capture.
- **Threads only.** Possible, but the HTTP server chosen is async.
- **Broadcast event channel.** A slow client loses events and needs replay logic.
- **A second runtime for the API.** Not needed while nothing blocks the executor.

## Consequences

Clients see the latest state, not every change.

## References

ADRs 0005, 0006; Tokio 1.54.1 `sync` documentation.
