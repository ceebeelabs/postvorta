# 0035. Keep the Mac awake with caffeinate

- Status: Proposed
- Date: 2026-12-05

## Context

The Mac should not idle-sleep during a session. Forced sleep cannot be prevented.

## Decision

We will run `caffeinate -i -s -w <our process>` for the length of a session and say when it is not running.

## Considered options

- **`caffeinate` (chosen).** No unsafe code or binding crate; released if the core dies.
- **IOKit power assertions.** Finer control; needs foreign function calls.
- **Ask the operator to change settings.** Easy to forget.

## Consequences

Depends on a system program. Lid close still sleeps the Mac. Revisit after bench check A1.

## References

`caffeinate(8)`, PowerManagement-1846.120.8.0.1; Apple QA1340.
