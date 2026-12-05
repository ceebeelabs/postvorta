# 0021. Frame file names and folders

- Status: Proposed
- Date: 2026-12-05

## Context

A frame's stable ID must be recoverable from disk alone. Siril's scripts work
on folders named lights, darks and biases. The ID format is decided with the
session journal.

## Decision

We will name a frame `<frame-id>.fits`, repeat the ID in PVFRAME, and use the
folder layout in `docs/05-fits.md`, section 6. Folder components are
sanitized, and colliding names are refused. The ID must be unique, limited to
letters, digits and hyphens, and at most 64 characters.

## Considered options

- **ID as the name, meaning in folders and header (chosen).**
- **Descriptive names with target, filter and settings.** Longer, and a second
  copy of metadata that can disagree.
- **One flat folder.** Unusable with Siril's scripts without sorting.

## Consequences

File names alone say little. Calibration sets with different settings stay
apart. The commit procedure belongs to the session journal decision.

## References

`docs/05-fits.md`, section 6; Siril `scripts/Mono_Preprocessing.ssf`.
