# 0074. Run the page's script tests from cargo test

- Status: Proposed
- Date: 2026-12-10

## Context

[ADR 0060](0060-run-the-page-script-with-node.md) runs the page's script in tests with Node, and notes that `cargo test` does not run them. A change that breaks the page then passes `cargo test`, and is found only by running a second command or by CI ([#393](https://github.com/ceebeelabs/postvorta/issues/393)).

## Decision

A Rust test of the `postvorta` crate runs `node --test` on `page.test.js`, and fails if Node cannot be run. This amends only that consequence of ADR 0060.

## Considered options

- **Fail without Node (chosen).** A passing `cargo test` means that the page's tests ran.
- **Skip without Node.** `cargo test` would work on a machine with Rust alone, but would pass with the page untested, and the test runner would count the skipped test as passed.
- **Run them only when asked**, with an ignored test or a feature. A plain `cargo test` would still not run them.

## Consequences

`cargo test` for the whole workspace or the `postvorta` crate needs Node on the `PATH`. The CI step that runs `node --test` stays: it prints the Node version and each test's name, so in CI the page's tests run twice.

## References

`crates/postvorta/tests/page.rs`; docs/07-architecture.md, section 7.
