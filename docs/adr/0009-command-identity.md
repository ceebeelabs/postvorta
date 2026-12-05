# 0009. Command identity

- Status: Proposed
- Date: 2026-12-05

## Context

A tablet may reconnect and resend a request, two devices may answer the same prompt, and a request queued before a restart must not act afterward.

## Decision

We will require on every state-changing request a client-made command ID and the current core run ID, and on confirmations a one-time prompt ID. Duplicates return the stored result, reuse with different content is refused, and an old run ID is refused. Stop and abort are accepted regardless of run and prompt IDs. The browser makes IDs with `crypto.getRandomValues`.

## Considered options

- **Command ID plus run ID (chosen).** The ID table can live in memory.
- **Persisted command IDs only.** Needs recovery of the table, and a stale confirmation could still be accepted if never seen before.
- **State revision number only.** Cannot tell a retry from a new request.

## Consequences

After a restart the operator must act again from a fresh view. The API (part H) must carry these fields. Command IDs are not authentication; the token remains required for other devices.

## References

- docs/06-session-journal.md, "Commands that are safe to send twice"
- https://datatracker.ietf.org/doc/draft-ietf-httpapi-idempotency-key-header/
- https://developer.mozilla.org/en-US/docs/Web/API/Crypto/randomUUID
- Issue #7
