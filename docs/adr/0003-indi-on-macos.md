# 0003. Build INDI from source for the alpha on macOS

- Status: Accepted
- Date: 2026-12-05

## Context

Postvorta needs an INDI server with `indi_eqmod_telescope`, `indi_asi_ccd` and
`indi_asi_wheel` on Apple silicon. Users report that the KStars 3.8.5 arm64 DMG
lacks the ZWO drivers, and nothing confirms that 3.8.6 has them. The Homebrew
tap named in the INDI docs was last changed in 2017. Upstream CI builds INDI
and its third-party drivers on macOS, but nothing shows them working with the
reference rig.

In the v2.2.6 source, `indiserver` listens on all interfaces unless compiled
with `SSH_TUNNEL`, and its usage text offers no authentication.

## Decision

We will build INDI core and indi-3rdparty from source at tag `v2.2.6`, install
under `/usr/local`, and have the operator start `indiserver`. We will compile
core with `SSH_TUNNEL` so that it listens on the loopback address only, and
verify that on the Mac with bench check B2.
Postvorta will not install, start or restart the server in the alpha.

If the bench checks show that this setup does not work reliably, we will move
the server and PHD2 to a small computer at the mount, as `docs/01-indi.md`
describes, and record that in a new ADR.

## Considered options

- **Source build at a pinned tag (chosen).** All three drivers from one known
  version. Costs a longer setup.
- **KStars arm64 DMG.** Simplest to install, but the ZWO drivers are reported
  missing in 3.8.5 and unconfirmed in 3.8.6.
- **KStars Intel DMG.** One user reports the ZWO camera working, but it depends
  on running Intel code on Apple silicon.
- **Homebrew tap.** Stale since 2017.
- **Small computer at the mount.** Adds hardware and a network link. Kept as
  the fallback.

## Consequences

The operator needs Homebrew and the Command Line Tools, and rebuilds to
upgrade. The build and the loopback flag are untested until the bench checks
pass; this ADR should not be read as saying the rig works. Bench check B6
looks at the packaged KStars build. Revisit when a packaged build ships all
three drivers and passes the same checks.

## References

- `docs/01-indi.md`
- https://github.com/indilib/indi/blob/v2.2.6/indiserver/TcpServer.cpp
- https://github.com/indilib/indi-3rdparty/tree/v2.2.6
- https://bugs.kde.org/show_bug.cgi?id=528851
- https://github.com/indilib/homebrew-indi
