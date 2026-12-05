# 0033. A static interface with no JavaScript toolchain

- Status: Accepted
- Date: 2026-12-05

## Context

Workers reach only the crates registry. The interface only shows state and sends commands.

## Decision

We will write plain HTML, CSS and JavaScript and compile the files into the binary.

## Considered options

- **Plain files (chosen).** No new registry, build step or dependency tree.
- **A framework with npm.** Nicer for a larger interface; adds a policy and supply chain.
- **Rust compiled to WebAssembly.** Needs extra targets and tools.

## Consequences

No automated page tests. Revisit if the page's logic grows.

## References

`.daedalus/policy.toml`; docs/07-architecture.md, section 7.
