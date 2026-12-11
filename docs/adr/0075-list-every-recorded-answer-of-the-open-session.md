# 0075. List every recorded answer of the open session

- Status: Proposed
- Date: 2026-12-11

## Context

ADR 0064 records the readings held with each answer, and opening a session again says the latest in a message. The earlier ones could be read only in the journal file (issue #417). The state is sent as whole snapshots (ADR 0031).

## Decision

We will put `answers` in every snapshot: each `operator_answered` record of the open session, or of the one being resolved, in the journal's order, with its time, prompt and readings in words. The page lists them, newest first. This adds to ADR 0064, which stands; the message with the latest stays.

An answer is listed once its record is written and synced, so the list holds nothing a later open would not. It is empty while no session is open.

## Considered options

- **In the snapshot (chosen).** One way to learn the state, and a reconnect catches up as for everything else.
- **A request of its own.** Smaller snapshots, but a second thing for the page to fetch and keep in step.
- **The last few only.** It does not show the whole list, which is what was asked.
- **Listing an answer when it is taken.** It would show records whose write then failed.

## Consequences

- Snapshots grow by a few hundred bytes for each answer of the session, with no limit. ADR 0031's trigger for revisiting is snapshots that grow large.
- An answer given with no session has no journal (ADR 0064) and is not listed.
- Nothing is decided from the list, and nothing waits for it.

## References

ADRs 0031, 0064, 0068; docs/06-session-journal.md; docs/07-architecture.md, section 5; issue #417.
