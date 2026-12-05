# 0017. FITS header set

- Status: Proposed
- Date: 2026-12-05

## Context

Siril reads frame type, filter, exposure, gain, offset, temperature, binning,
time and Bayer keywords. Its stock mono script groups by folder; path parsing
reads headers. PixInsight's WBPP is not tested, and its keyword handling is
mostly known from forum posts. Site coordinates and serial numbers must not be
written unless the operator chooses to.

## Decision

We will write exactly the keywords listed in `docs/05-fits.md`, section 1, as
an allow-list. IMAGETYP uses "Light Frame", "Dark Frame" and "Bias Frame".
GAIN and OFFSET are integers. DATE-OBS is UTC. A missing reading is omitted,
never defaulted. No site keyword, derived altitude or azimuth, OBSERVER or
custom keyword is written, and the alpha has no option to write them.

## Considered options

- **One allow-list for both programs (chosen).** Small, testable, private.
- **Every keyword INDI writes, minus a deny-list.** A new driver keyword would
  leak by default.
- **Separate Siril and WBPP profiles.** Nothing verified calls for it.

## Consequences

Pointing keywords are absent until coordinate frames are settled, so plate
solving in processing tools gets less help. WBPP compatibility stays a claim
about common keywords only. Revisit after a WBPP verification.

## References

`docs/05-fits.md`, sections 1 and 5; FITS Standard 4.0; Siril
`src/io/fits_keywords.c`.
