# 0032. Loopback by default, a token on every request

- Status: Proposed
- Date: 2026-12-05

## Context

Rule 7. A web page in the Mac's browser can also reach loopback.

## Decision

We will listen on `127.0.0.1` unless the operator sets another address; require a random 128-bit token (cookie or bearer) on every API request, loopback included; and check `Host` and `Origin`. The alpha uses plain HTTP.

## Considered options

- **Token everywhere (chosen).** One code path.
- **Token only from other devices.** Easier locally, but any local page or program could command.
- **Self-signed TLS.** Protects the token, but adds certificate handling on the tablet; deferred.

## Consequences

The token can be captured on an untrusted network. The operator logs in once per browser. Adds `getrandom`.

## References

Charter rule 7; docs/07-architecture.md, section 6.
