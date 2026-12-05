# 0039. Install INDI under a prefix the operator names

- Status: Proposed
- Date: 2026-12-05

## Context

[ADR 0003](0003-indi-on-macos.md) installs INDI under `/usr/local`. Issue #43 asks for a build script that installs under a prefix the operator names, never uses `sudo` and writes nowhere else. Upstream's install scripts use `sudo` on `/usr/local`, and whether the operator can write there without it is not checked.

## Decision

We will amend ADR 0003 in one point: INDI may be installed under any prefix the operator can write to, `/usr/local` included. With another prefix, the operator puts its `bin` directory first on the `PATH` when starting `indiserver`. The rest of ADR 0003 stands.

## Considered options

- **Operator-named prefix (chosen).** No `sudo`, and a build can be removed by deleting one directory.
- **Only `/usr/local`.** Matches upstream and the KStars default, but the operator may first have to make it writable.

## Consequences

Programs that look under `/usr/local` by default, KStars among them, need to be pointed at the other prefix. That the server and drivers start from another prefix rests on source reading until bench check B1 (#30) runs.

## References

INDI v2.2.6 `CMakeLists.txt` (install RPATH, data directory) and `indiserver/LocalDvrInfo.cpp`; `docs/01-indi.md`, "Building"; issue #43.
