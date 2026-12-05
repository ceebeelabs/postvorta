# 0019. The core builds each FITS file

- Status: Accepted
- Date: 2026-12-05

## Context

The FITS that INDI delivers can contain site coordinates, derived altitude and
azimuth, and arbitrary custom keywords. It lacks OBJECT, SET-TEMP and our
frame ID. Raw pixel values must not change.

## Decision

We will treat the delivered FITS as input. The core validates it, copies the
data unit byte for byte, and writes a new header from the allow-list. The
delivered blob and its header are never written to disk or logs, and the driver
is told to upload to the client only. A frame that fails validation is not
reported as saved; its pixels, if readable, are kept with an allow-list header
in quarantine and capture stops.

This amends ADR 0005. The delivered header is decoded into bounded memory only,
checked and rebuilt before the temporary file is created. The file receives the
new header and then the data as it streams in. The length check against `size`
applies to the delivered bytes. There is no site-coordinate opt-in in the alpha.
The rest of ADR 0005 stands.

## Considered options

- **Build a new file (chosen).**
- **Save as delivered.** Leaks data and lacks required keywords.
- **Edit the delivered header.** Deny-list by another name.
- **Request native pixel data.** Loses the description that lets us check it.

## Consequences

The core needs a FITS reader as well as a writer. Useful INDI keywords added
later need a deliberate change. A transfer interrupted inside the header leaves
no file. A delivered file whose header cannot be read is lost.

## References

ADR 0005; `docs/05-fits.md`, sections 3 and 4; INDI `indiccd.cpp`; indi-3rdparty
`indi-asi/asi_base.cpp`.
