# 0088. Say that the core is starting up during the first listing

<!-- Write `Proposed`; the owner sets the final status. Date is the last status change. -->

- Status: Proposed
- Date: 2026-12-12

## Context

The core lists the sessions on disk before it takes commands. No state was published until that listing ended, because it could not say which sessions there are. A listing that stalls, as on a hung disk, so left every client with no state at all: no readings, and no result of a Stop, which is taken and sent meanwhile ([#297](https://github.com/ceebeelabs/postvorta/issues/297)).

## Decision

We will publish the state from the start, with the status `starting_up` and `sessions` `null` until the first listing ends; the status is then `idle`.

- The rest of the state is as it is with no session: the readings, the mount and the result of a Stop.
- A command that comes meanwhile waits its turn, as before. The page turns its command buttons off (Stop stays), so that the operator does not send one that would be carried out later, at a time no one knows.
- The Mac is not kept awake for this status alone: no session is being opened.
- The snapshot's `version` stays 1: no member is added or removed.

## Considered options

- **A status of its own (chosen).** It is what the page shows first, and no other status says this.
- **The status `starting`.** It means a session is being opened, a Stop changes it to `stopping`, and it keeps the Mac awake.
- **A new member beside the status `idle`.** `idle` would read as ready for a command.
- **Refuse commands meanwhile.** It changes what a command is answered, which the issue does not ask.

## Consequences

A client's first state no longer lists the sessions: one that needs them waits for a status other than `starting_up`. A client other than the page can now learn the `run_id` during the listing and send a command, which waits.

This does not reach what is read before the server answers at all, such as the configuration and its check that the data root is a folder. How a hung disk behaves there was not checked.

## References

- [Architecture, section 5](../07-architecture.md#5-the-api)
- [ADR 0031](0031-api-snapshots-and-preview.md)
