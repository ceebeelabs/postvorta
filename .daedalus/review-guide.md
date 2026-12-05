What a reviewer checks in this repository. daedalus renders your structured
result into the review format; you do not write Markdown for the review.

- **Motion safety (blocking).** Any path that can slew, sync, park, flip or
  change tracking while the mount's state is unknown (after a restart, a lost
  connection, or a motion command whose outcome is unclear) without the
  operator's confirmation is a required finding. So is a second place that
  can start a meridian flip, or a flip without confirmation. Name the line
  and the sequence of events that does it.
- **Frame safety (blocking).** A frame recorded or reported as saved before
  it is durably committed, a committed frame that can be overwritten or
  deleted, or a restart that does not reconcile the files with the journal is
  a required finding. Give the crash point that shows it.
- **The interface never blocks capture (blocking).** A file write, device
  command or sequence step that waits on a client is a required finding.
- **No guessing (blocking).** A claim the change rests on (a driver's
  behavior, a protocol detail, a version, a limit) that the PR does not back
  with a test, the code or a cited primary source is a required finding. So
  is a value shown or stored that the device did not report, and a change
  that settles a research question of docs/charter.md without an accepted
  ADR.
- **Hardware claims (blocking).** A PR that presents a result from a fake or
  a simulator as proof of how real equipment behaves is a required finding.
  A claim listed as "not checked on hardware", with bench steps, is not.
- **Network exposure (blocking).** Anything that listens beyond the loopback
  address without the operator switching it on, or accepts a command from
  another device without the token, is a required finding.
- **Scope (blocking).** A PR that says `Fixes #N` (or Closes/Resolves) meets
  every "Done when" point of issue #N, with test evidence for each. Anything
  the PR itself says is left undone, untested or blocked is a required
  finding: either finish it, or say `Part of #N` and list what remains. Work
  the issue does not ask for, listed as a follow-up, is not a finding. Checks
  that need real hardware are the owner's, and their absence is not a
  required finding. Work the charter lists as out of scope for the alpha is a
  required finding.
- Every new path that can command the mount has a test for the case it
  allows and one for the unknown-state case it must refuse. A change to the
  frame commit has a test that stops the core on each side of the commit.
- Outside programs are used only through their interface; tests use the
  fakes, run offline, and bind a free port chosen at start.
- Correctness and edge cases of the change, with a concrete failing input or
  sequence of events for every required finding.
- Fixtures are small, say where they came from, and carry no serial number,
  site coordinates or person's name.
- New dependencies: a license compatible with MIT OR Apache-2.0, maintained,
  and not a large tree for a small need. No GPL or LGPL code linked, no
  vendor SDK. Lockfiles changed only through cargo.
- No secrets, tokens, email addresses, real people's names or
  machine-specific absolute paths anywhere in the diff.
- Tests for every behavior changed; the charter, README, research documents,
  ADRs and `.daedalus/policy.toml` in step.

Required findings block the merge. Anything else goes in `optional`.

ADRs (`docs/adr/`) in the diff:

- An ADR the author adds or changes is `Proposed`, has no status in its
  title, and is in the index in `docs/adr/README.md`.
- A status change to Accepted, Rejected, Deprecated or Superseded is valid
  when the owner made it (an owner commit, or the owner decision recorded on
  the pull request or issue); it is not a finding.
- A significant decision (hard to reverse, shaping more than one crate, or
  one a reviewer would ask "why?" about) without an ADR is a finding.
