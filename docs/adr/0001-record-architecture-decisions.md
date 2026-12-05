# 0001. Record architecture decisions

- Status: Accepted
- Date: 2026-12-05

## Context

Postvorta moves a telescope mount and holds the only copy of a night's data.
Decisions about when it may move the mount, how a frame is committed and which
outside programs it relies on are hard to reverse and shape several crates.
The research phase in the [charter](../charter.md) will produce many of them,
and a later contributor needs to find out why one was made without reading old
pull request threads. Much of the work is done by coding agents, which need
the reasons behind the design, not only the code.

## Decision

We will keep architecture decision records in `docs/adr/`, in the lightweight
MADR format of [template.md](template.md), under the process in
[README.md](README.md). Each research document ends in the ADRs for the
decisions it makes. Authors write them as `Proposed`; the maintainer accepts
or rejects them before the pull request merges. An ADR says what each of its
claims rests on, and separates what was checked on real hardware from what
was checked only against a simulator or a fake.

## Considered options

- **ADRs, one file per decision (chosen).** A stable number and status per
  decision, a small file to review, and rejected options are kept.
- **Decisions only inside the research documents.** They sit next to the
  evidence, but a document covers many decisions and is revised, so no single
  decision has a stable status or number.
- **No records.** The reasons live in pull request threads. Cheapest, but
  hard to search and easy to lose.

## Consequences

- Every significant decision gets a file in the pull request that makes it,
  and a reviewer can ask for one when it is missing.
- The maintainer holds the accept or reject decision, so nothing merges as
  `Proposed`.
- Changing a decision means writing a new ADR that supersedes the old one.
- The `adr lint` check enforces numbering, titles, statuses, dates and the
  index on every pull request.

## References

[Architectural Decision Records](https://adr.github.io/) and
[MADR](https://adr.github.io/madr/).
