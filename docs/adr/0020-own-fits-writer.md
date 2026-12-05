# 0020. Our own minimal FITS writer and reader

- Status: Proposed
- Date: 2026-12-05

## Context

We need one header unit and one two-dimensional unsigned 16-bit array. fitsrs
has no writer. fitsio binds CFITSIO, a C library under a notice outside the
pre-approved license list. Newer pure-Rust writers were found but not examined.

## Decision

We will write a small FITS writer and reader in Rust, limited to that case,
with no new dependency. The reader refuses anything else.

## Considered options

- **Own code (chosen).** Small, exact control of bytes and keywords.
- **fitsio with CFITSIO.** Mature, but a C build and a license sign-off.
- **A young pure-Rust crate.** Unexamined; revisit if the needs grow.

## Consequences

We own conformance to the standard, checked by golden bytes and by Siril.
Revisit if we need compression, extensions or floating-point data.

## References

`docs/05-fits.md`, section 7; FITS Standard 4.0, sections 3 to 5.
