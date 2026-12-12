# 0090. List the sessions again when the operator asks

<!-- Write `Proposed`; the owner sets the final status. Date is the last status change. -->

- Status: Proposed
- Date: 2026-12-12

## Context

A listing of the sessions that fails leaves the state's `sessions` `null`. Nothing listed them again until another `start` or a restart, so an operator could not open a session on disk after a passing fault ([#523](https://github.com/ceebeelabs/postvorta/issues/523), which asks for a retry or a way to list again from the page).

## Decision

We will list again only when asked, by a new command, `list_sessions`. The page shows a "List again" button while the sessions could not be listed.

- It takes no argument, reads the data root and sends nothing to a device.
- It is answered `done`, or `refused` with why if the listing failed again, which also drops a list there was.
- The core waits for the listing as it does for the one after a `start`: it takes a Stop meanwhile and refuses other commands as busy. A `confirm` or `resolve` of a prompt that is still open is refused as busy, not as already answered.
- The snapshot's `version` stays 1: no member is added or removed.

## Considered options

- **A command from the page (chosen).** One listing when someone wants the list, with no interval to choose.
- **Retry on a timer.** The list could come back unasked, but it needs an interval, a message at every failure would push the others out of the last 50 unless repeats were held back, and a listing under way would have to be ordered against the one after a `start`.
- **List in the background and answer at once.** Commands would not wait for it, but an older listing could end after a newer one and would have to be discarded.

## Consequences

The list stays away until the operator asks. A listing that does not end, as on a hung disk, leaves the core busy until it does: Stop is still taken, but no other command, and the flip and the stand-down are not offered meanwhile. The listing after a `start` does the same.

## References

- [Architecture, section 5](../07-architecture.md#5-the-api)
- [ADR 0088](0088-say-the-core-is-starting-up-during-the-first-listing.md)
