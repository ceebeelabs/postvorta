# 0021. Frame file names and folders

- Status: Accepted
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

This amends ADR 0006. The temporary file is `<frame-id>.a<attempt>.part` in the
destination folder, not in the session directory, and is renamed within that
folder. On first use of a folder in a run, the core creates any missing levels
and syncs the parent of every level up to the data root, including levels that
already existed. After the rename it syncs the destination folder. Restart scans
the frame folders, `quarantine/` and `unclaimed/`. A quarantined file is never
counted as saved. The rest of ADR 0006 stands.

## Considered options

- **ID as the name, meaning in folders and header (chosen).**
- **Descriptive names with target, filter and settings.** Longer, and a second
  copy of metadata that can disagree.
- **One flat folder.** Unusable with Siril's scripts without sorting.

## Consequences

File names alone say little. Calibration sets with different settings stay
apart. A new folder costs extra full syncs, unmeasured. As in ADR 0006,
directory durability is a conservative choice, not a documented guarantee.
Folders the operator or Siril adds elsewhere in the session are not scanned.

## References

ADR 0006; `docs/05-fits.md`, section 6; `docs/06-session-journal.md`; Siril `scripts/Mono_Preprocessing.ssf`.
