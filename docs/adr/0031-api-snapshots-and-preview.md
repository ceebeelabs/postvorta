# 0031. HTTP commands, server-sent snapshots and a PNG preview

- Status: Proposed
- Date: 2026-12-05

## Context

A tablet must reconnect and see the truth without repeating a command (ADR 0009).

## Decision

We will use JSON over HTTP with axum: commands as POST, state as server-sent events that each carry a full versioned snapshot, and a reduced, stretched gray PNG per frame held in memory.

## Considered options

- **SSE snapshots (chosen).** Reconnect is catch-up; no replay protocol.
- **WebSocket.** Two-way, which we do not need; reconnection is ours to write.
- **Polling.** Simple but wasteful or slow.
- **Deltas with replay.** Smaller, more state to get wrong.
- **JPEG preview.** Smaller; its encoders' licenses were not examined.

## Consequences

Repeated bytes; revisit if snapshots grow large. Six-stream browser limit. Adds `axum`, `tokio`, `serde`, `png`.

## References

docs/07-architecture.md, section 5; ADR 0009.
