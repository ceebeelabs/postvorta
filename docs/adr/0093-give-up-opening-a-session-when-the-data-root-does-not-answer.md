# 0093. Give up opening a session when the data root does not answer

- Status: Proposed
- Date: 2026-12-12

## Context

While the core opens or reopens a session, or records the operator's decision on one, it takes only Stop. It takes the data root's lock, reads and writes the journal and reconciles the files, and none of that had a time limit: a disk that hangs held the core for good ([#543](https://github.com/ceebeelabs/postvorta/issues/543)). [ADR 0091](0091-give-up-a-listing-of-the-sessions-after-ten-seconds.md) bounds only the listings. The work is not of one size: reconcile looks at every frame of a session.

## Decision

We will give up an opening, and a `resolve`, when **one file operation** on the data root has not returned after 10 seconds. The lock, the journal's reads, writes and syncs, and reconcile's file operations are watched; on an opening that includes the journal's records of connecting the devices.

- The limit is on one operation, not on the whole work, so that a large session on a disk that answers is never given up. The time is fixed. It is a choice, not a measurement: no disk was timed.
- Once given up, no further file operation is made on behalf of that work. The one that did not return may still finish.
- The session does not open and the state says that the data root did not answer. For a `resolve` it also says that whether the decision was recorded is not known until the session is opened again.
- The disk work runs on threads of its own, as a listing does (ADR 0091), and the one that waits is left waiting.

## Considered options

- **A limit on one operation (chosen).** It tells a hung disk from a long reconcile.
- **A limit on the whole opening.** Simpler, but a session that takes longer than the limit on a healthy disk could never be opened, and it would also count the time the devices take, which has deadlines of its own.
- **Let the abandoned work run on.** It would open the journal, reconcile or record a decision later, at a time no one knows.

## Consequences

A hung disk no longer holds the core while a session is opened. The thread left waiting may keep the data lock, so another opening is refused as in use until the disk answers or Postvorta is restarted. A given-up `start` can leave a session folder, with or without its journal; a journal cut off in a write is repaired on the next open, and a connection whose record has no outcome is asked about. A step whose record did not return is not sent. A disk that takes more than 10 seconds for one operation, such as one that is waking, fails the opening, and the operator asks again.

The watch stays around the session's journal and frame files for as long as the session is open. Nothing gives up once the opening has ended: no later operation is timed out or refused. Each operation, among them every journal append and sync and every write of a frame, still takes the session's one watch lock twice (not held while the disk is waited for), reads the clock once, puts an entry in a map and takes it out, and goes through one more indirect call. That cost was not measured.

The operation that did not return may still finish. A `resolve` whose append or sync of its decision finishes after the limit leaves the decision in the journal, and the next opening takes it. The record of the readings the answer was given with is then missing.

Not bounded: what a running sequence or a flip waits for, among it the frame commit and its journal records; the calibration record in the support folder; and the pruning of old answer logs. How a hung disk behaves, and whether the process can end while a thread waits on it, was not checked.

## References

- [Session journal](../06-session-journal.md)
- [ADR 0030](0030-runtime-and-capture-independence.md)
- [ADR 0091](0091-give-up-a-listing-of-the-sessions-after-ten-seconds.md)
