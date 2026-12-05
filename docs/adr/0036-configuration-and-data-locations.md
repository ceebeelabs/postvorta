# 0036. Configuration, data locations and IDs

- Status: Accepted
- Date: 2026-12-05

## Context

The core needs configuration, private values and a data root; ADR 0021 requires a frame ID format.

## Decision

We will keep TOML configuration, token and locks under `~/Library/Application Support/Postvorta/`, logs under `~/Library/Logs/Postvorta/`, and sessions under an operator-chosen data root with no default. Session IDs are `s<UTC YYYYMMDDTHHMMSSZ>-<6 hex>`; frame IDs add `-<number of at least 4 digits>`. One core per user.

## Considered options

- **Apple's folders and an explicit data root (chosen).**
- **Everything under one dot folder.** Less conventional on macOS.
- **A default data root.** Could put frames on a volume the operator did not intend.
- **Random frame IDs.** Do not sort in capture order.

## Consequences

First start needs configuration. Moving the data root is manual. Adds `toml`.

## References

Apple File System Programming Guide; ADRs 0004, 0021; docs/07-architecture.md, section 10.
