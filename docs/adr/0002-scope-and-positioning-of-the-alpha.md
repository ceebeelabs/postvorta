# 0002. Scope and positioning of the Postvorta alpha

- Status: Accepted
- Date: 2026-12-05

## Context

The [charter](../charter.md) asks for a go, narrow or no-go call before any code. KStars/Ekos and CCDciel already run on Apple silicon with sequencing and meridian flips, and INDIGO A1 offers a Mac session that can be checked from another device. See [prior art](../00-prior-art.md).

Source reading on 2026-12-05 found that Ekos and CCDciel write frames directly to their final names, that Ekos counts completed frames by file name, and that CCDciel resumes from stored counts. This was not reproduced by running either program, and INDIGO's behavior was not established.

## Decision

We will **narrow**: build the alpha as a supervised capture tool whose one claim is that after an interruption the operator can see which planned exposures are usable and what needs attention.

The alpha promises:

1. Every planned frame has a stable ID.
2. A frame is reported saved only after it was written to a temporary file, validated and durably committed. A committed frame is never overwritten or deleted.
3. After a restart, the journal is reconciled with the files, and each planned frame is shown as saved, not taken, or needing attention.
4. Nothing repeats a mount motion or other uncertain action without the operator's confirmation.

Points 1 to 3 answer the gap found in Ekos and CCDciel. Point 4 is a Postvorta rule and is not claimed as a difference from other tools. "Usable" means complete and valid as a file, not good image quality.

We will not present Postvorta as a replacement for Ekos. The feature list stays as in the charter.

## Considered options

- **Narrow (chosen).** One testable claim that matches a gap seen in source.
- **Go with a broad claim.** Rejected: existing tools cover Mac support, flips, guiding and remote viewing.
- **No-go.** Rejected for now: the save and resume gap bears directly on the charter's promise. It rests on unreproduced source reading.
- **Contribute the fix to Ekos instead.** Not chosen: it would not by itself give a headless core with a journal and the charter's stop rules. A smaller upstream report remains worthwhile.

## Consequences

- Frame commit and reconciliation come first and need tests that interrupt both sides of the commit.
- Ekos users who need autofocus, scheduling or unattended operation have no reason to switch.
- The claim can disappear if other tools close the gap.
- Revisit if the findings do not reproduce, if Ekos gains validated saving and verified resume, or if INDIGO is shown to reconcile frames after a restart.

## References

- [Prior art](../00-prior-art.md)
- [Charter](../charter.md)
- Issue #1
- [Issue #18](https://github.com/ceebeelabs/postvorta/issues/18): reproducing the Ekos and CCDciel findings with simulators
- [KStars `indicamera.cpp`](https://github.com/KDE/kstars/blob/a2e17347477d1f7f1843f603e7afb283f2efe783/kstars/indi/indicamera.cpp), [`placeholderpath.cpp`](https://github.com/KDE/kstars/blob/a2e17347477d1f7f1843f603e7afb283f2efe783/kstars/ekos/capture/placeholderpath.cpp)
- [CCDciel `cu_fits.pas`](https://github.com/pchev/ccdciel/blob/master/src/cu_fits.pas), [`cu_targets.pas`](https://github.com/pchev/ccdciel/blob/master/src/cu_targets.pas)
