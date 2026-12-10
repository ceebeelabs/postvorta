# 0058. No journal record for an unclaimed image kept whole

- Status: Accepted
- Date: 2026-12-10

## Context

An image that no exposure waits for is kept under `unclaimed/`
([docs/06-session-journal.md](../06-session-journal.md), "Reconciling on
restart"). Centering exposures are kept the same way. One that cannot be kept
whole is journaled as `image_not_kept`. One kept whole gets no record, so
reconcile cannot tell it from a file that came some other way.

Such an image is not a frame. It has no frame ID, no frame's state or count
depends on it, and the core never moves, replaces or removes it. The journal
exists so that a restart can decide what to do, and there is nothing to decide
here.

## Decision

We will not journal an unclaimed image that is kept whole.

Reconcile reports a file under `unclaimed/` with no record as what it can be.
The core renames an image to `.fits` only once its data is complete and synced,
so a `.fits` file is a whole image or a file that came some other way. A `.part`
file is one the core did not finish keeping (it stopped, or the journal could
not take the record) or a file that came some other way. This rests on the code
and on tests that stop the core on each side of the rename. A stop is a process
kill: nothing here shows what survives a loss of power.

## Considered options

- **No record (chosen).** The report says less than the journal could, and
  nothing the core does depends on the difference.
- **A record after the rename**, at a new journal format version. A stop between
  the rename and the record would still leave a whole image with no record, so
  "no record" would stay ambiguous. A build that does not know the version
  refuses the journal, and every centering exposure would write one. A failed
  append would be one more way to stop a session's frames.
- **A record before the rename with the length and checksum, as `commit_intent`
  has.** It would remove that gap and show that a file is the one the core
  wrote, at the cost of a second commit protocol for files nothing depends on.

## Consequences

The operator cannot learn from the journal whether a `.fits` file under
`unclaimed/` is the core's. Its header names the session (`PVSESSN`), which is
a hint and not proof.

A record names a file by its path. If the operator moves away a file that has a
record and a later image takes the same name, reconcile gives the old record's
reason for the new file.

Revisit this if anything comes to depend on an unclaimed image, such as the core
using one again after a restart.

## References

- [docs/06-session-journal.md](../06-session-journal.md), "Reconciling on
  restart"
- `crates/store/tests/unclaimed.rs`
- Issues #209 and #232
