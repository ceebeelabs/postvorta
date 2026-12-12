# 0091. Give up a listing of the sessions after ten seconds

<!-- Write `Proposed`; the owner sets the final status. Date is the last status change. -->

- Status: Accepted
- Date: 2026-12-12

## Context

The core lists the sessions on disk at startup, after a `start` and on `list_sessions`. While it does, it takes only Stop: other commands wait at startup and are refused as busy later, and the flip and the stand-down are not offered. A listing that never returns, as on a hung disk, so held the core for good ([#535](https://github.com/ceebeelabs/postvorta/issues/535)). The tracking cutoff does not depend on it.

## Decision

We will wait 10 seconds for a listing, at each of the three places, and then give it up as failed: the state's `sessions` is `null` and a message says that the data root did not answer within that time. This amends [ADR 0090](0090-list-the-sessions-again-when-the-operator-asks.md), by which a listing that does not end left the core busy.

- The time is fixed, not configured. It is a choice, not a measurement: far longer than reading one folder should take, and short against the minutes between the flip's offer and the cutoff with the numbers in [config.example.toml](../config.example.toml). No disk was timed.
- A listing runs on a thread of its own, not on one of the runtime's, which the runtime would wait for at its end. The thread of a listing that is given up is left waiting on the disk, and what it may still find is dropped.
- A later `start` or `list_sessions` lists on a new thread, whether or not an earlier one still waits.

## Considered options

- **A time limit (chosen).** The core goes on taking one command at a time, and only the wait changes.
- **List beside the core's work.** Commands would never wait, but an older listing could end after a newer one and would have to be discarded, and the state would need to say that a list is out of date while one is under way.
- **One waiting thread at most.** A later listing would fail at once while an earlier one still waits. A listing that never returns would then stop all others until a restart, also once the disk answers again.

## Consequences

A flip or stand-down that becomes due during a listing is offered up to 10 seconds late. A disk that answers, but after more than 10 seconds, gives no list, and the operator asks again. While a disk stays hung, each `start` or `list_sessions` can leave one more thread waiting.

This bounds the listings only. Other work the core waits for on the same disk, such as opening a session, has no such limit. How a hung disk behaves, and whether the process can end while a thread waits on it, was not checked.

## References

- [Architecture, section 5](../07-architecture.md#5-the-api)
- [ADR 0088](0088-say-the-core-is-starting-up-during-the-first-listing.md)
- [ADR 0090](0090-list-the-sessions-again-when-the-operator-asks.md)
