# 0027. Crate layout and dependency rule

- Status: Proposed
- Date: 2026-12-05

## Context

The charter suggests a crate per protocol, a core and a binary. Review policy needs the mount and frame code to be identifiable.

## Decision

We will use the crates and rule in docs/07-architecture.md, section 1: pure `model` and `fits`; `motion` and `store` separate from `core`; `indi`, `phd2`, `astap` known only to the binary; `testkit` for tests. A test enforces the edges.

## Considered options

- **This split (chosen).** The compiler enforces who can reach the mount.
- **The charter's four.** Simpler, but the gate would be a convention inside a large crate.
- **One crate.** No enforcement.

## Consequences

More manifests and some trait plumbing.

## References

docs/charter.md, section H; `.daedalus/policy.toml`.
