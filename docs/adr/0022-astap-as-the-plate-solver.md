# 0022. ASTAP as the alpha's plate solver

- Status: Accepted
- Date: 2026-12-05

## Context

Centering needs a local plate solver. The charter names ASTAP and forbids
linking GPL code; Postvorta only talks to outside programs. ASTAP is MPL-2.0
and has a command-line build for Apple silicon. Its documented `-D` database
option falls back silently to another database, and its search has no time
limit of its own.

## Decision

We will run `astap_cli` as a separate program behind a solver interface, and
neither link nor ship it or its star databases.

We will take the binary from a configured path (default
`/usr/local/bin/astap_cli`) and the databases from a configured directory
(default `/usr/local/opt/astap/`).

We will support and test only the command-line build in the alpha. A binary
that does not identify itself as the command-line build is reported as
unsupported.

At startup we will run `-h` to identify the binary and version, and check that
a complete database covering the configured field height is installed. If
either check fails, the core still starts, reports solving as unavailable and
why, and refuses to start a step that needs a solve.

Each run gets a new scratch directory, explicit field height, radius, database
and output base, and our own time limit enforced by killing the process. We
never pass `-update`. A solve succeeded only if the exit code is 0 and the
new `.ini` has `PLTSOLVD=T` with valid values. The result is J2000.

## Considered options

- **ASTAP command-line build (chosen).** Named by the charter; solving only,
  with no GUI toolkit in its program file.
- **ASTAP GUI application.** Larger, and its behavior without a display was
  not examined.
- **Local astrometry.net.** Needs index files and more dependencies; a second
  solver is not needed for the alpha.

## Consequences

The operator installs the solver and a database. Tests use a fake solver in
the repository. Behavior rests on documentation and an unofficial source
mirror until the bench checks pass. Revisit if ASTAP fails on the reference
rig, changes its command line, or stops being maintained.

## References

- docs/04-plate-solving.md
- https://www.hnsky.org/astap.htm
