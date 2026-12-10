# 0060. Run the page's script in tests with Node

- Status: Accepted
- Date: 2026-12-10

## Context

[ADR 0033](0033-interface-without-a-build-step.md) accepted that the page has no automated tests, to be revisited if its logic grows. The page now holds logic that decides what is sent to the core: the rule that turns the command buttons off, the stale-view timer and the reading of a typed position. The tests only checked that certain lines were in the script ([#330](https://github.com/ceebeelabs/postvorta/issues/330)). The owner decided on that issue that CI may use Node to run the script in tests.

## Decision

We will run the page's script in tests with Node's built-in test runner, as a step of the `rust` job. The test uses only Node's own modules and stand-ins it writes itself: no `package.json`, no packages, no registry. The page stays plain files with no build step; this amends only the consequence of ADR 0033 that there are no automated page tests.

## Considered options

- **Node with no packages (chosen).** Runs the file the binary serves, and adds no dependency tree.
- **Move the logic into the core.** Rust tests would reach the parser, but the stale-view timer and the buttons belong to the page.
- **A DOM library or a headless browser.** Closer to a browser; needs a package registry or a browser in CI.

## Consequences

Running these tests needs Node on the machine, and the CI runner must provide it; its version is not pinned. `cargo test` does not run them. The stand-ins show what the script does with them, not what a browser does, so the walkthrough by hand stays.

## References

`crates/postvorta/tests/page.test.js`; docs/07-architecture.md, section 7.
