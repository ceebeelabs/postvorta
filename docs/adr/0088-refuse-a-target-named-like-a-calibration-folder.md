# 0088. Refuse a target named like a calibration folder

- Status: Proposed
- Date: 2026-12-11

## Context

[ADR 0021](0021-frame-file-names.md) names the calibration folders `dark_<exp>s_g<gain>_o<offset>_t<settemp>` and `bias_g<gain>_o<offset>_t<settemp>`, as `docs/05-fits.md` section 6 lays them out, next to the target folders. Before a session starts, `Plan::check_names` refuses a target whose name begins with `dark_` or `bias_`, in any letter case. That is broader than the folder pattern: `dark_sky` or `Bias_notes` is refused though it is no calibration folder (issue #251).

Restart scans every folder of the session directory that begins with `dark_` or `bias_` for calibration frames (`reconcile`), and the match there is on the folder's exact letters. A target folder with such a name would be looked at as a calibration folder as well as a target folder. The check on folder names already compares names without regard to letter case, because a volume may not tell them apart (`distinct` in `crates/store/src/folders.rs`).

## Decision

We keep the prefix rule and write it down. A target is refused if its name, in any letter case, begins with `dark_` or `bias_`. It is not refused on the full pattern. The rule needs no knowledge of the exposure times, gains and offsets of later blocks, and it covers a name that only becomes a calibration folder's name after a plan changes. This adds to ADR 0021 and changes none of its folder layout.

## Considered options

- **Keep the prefix rule, in any letter case (chosen).** Matches what restart scans, and what a case-insensitive volume joins. It refuses some harmless names.
- **Refuse only a name that matches the full pattern.** Fewer refusals, but restart's scan by prefix could still read such a folder, and the pattern's numbers are not known to a check on names.
- **Change the restart scan to the full pattern and refuse the same.** Two places to keep in step, for a rare name.

## Consequences

- A target named `dark_sky` is refused with a message that names the target. The operator renames it.
- A name such as `darkroom` or `bias` has no underscore after the word and is allowed.

## References

- [ADR 0021](0021-frame-file-names.md); `docs/05-fits.md` section 6
- `crates/core/src/plan.rs` (`check_names`), `crates/store/src/reconcile.rs` (`scan`)
