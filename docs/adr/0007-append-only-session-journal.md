# 0007. Append-only session journal

- Status: Proposed
- Date: 2026-12-05

## Context

The journal must survive a crash at any byte, show which steps have unknown outcomes, and stay small and inspectable. A session writes a few records per frame and needs no queries.

## Decision

We will keep one append-only file per session: each line is a CRC32, a space, one JSON object with a version and a contiguous sequence number, and a newline. Each record is synced before the core acts on it. An invalid tail with nothing valid after it is copied aside and truncated. Any other damage stops the session without changes. A file lock allows one core at a time.

## Considered options

- **Checksummed lines (chosen).** Readable, small dependencies, exact-byte test fixtures.
- **SQLite with `rusqlite`.** Proven, but needs `fullfsync=ON` and `synchronous=FULL` set correctly, builds C code, and its public-domain license would need the owner's sign-off.
- **`redb`.** Pure Rust, but an opaque format for an append-only need; its macOS sync behavior was not checked.

## Consequences

We own recovery code and must test it byte by byte. Format changes need a version number. Adds `serde`, `serde_json` and `crc32fast`. Revisit if the interface needs queries across sessions.

## References

- docs/06-session-journal.md, "The journal"
- https://www.sqlite.org/pragma.html
- Issue #7
