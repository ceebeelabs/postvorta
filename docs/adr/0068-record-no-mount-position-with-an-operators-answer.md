# 0068. Record no mount position with an operator's answer

- Status: Accepted
- Date: 2026-12-10

## Context

ADR 0064 keeps the mount's reported position in `operator_answered` while the mount tracks. The journal holds no site coordinates, and journals are attached to public bug reports. A reported position with the record's time can give the site away whenever the pose it was reached from is known. A mount that began to track in a known pose and has not slewed keeps the right ascension of that moment, which gives the sidereal time and so the longitude. Where the pose also has a known altitude and azimuth, away from the celestial pole, its declination can give the latitude.

Which positions are safe depends on what the mount did before: slews, tracking changes, a hand controller, restarts. A rule built on that is state that has to be right.

## Decision

We will never record the mount's position in `operator_answered`, whatever the mount reports. This amends ADR 0064: its `position` member and the rule for when to keep it no longer apply. The rest of ADR 0064 stands.

A `position` in an existing record is still read and shown. It is never written, and the journal's format version does not change, since the member was already optional.

## Considered options

- **Never record the position (chosen, the owner's decision).** It needs no new state.
- **Record it only after a go-to or flip by the core ended `done`, with no tracking change, Stop or unknown state since.** That state has to be right.
- **Record the declination only.** It leaves the latitude, and changes the record format.
- **Keep ADR 0064's rule and accept the risk.**

## Consequences

- The journal no longer says where the mount reported it pointed at the moment of an answer, including after a move with the hand controller. The page still shows it. The coordinates of go-tos and flips, and the mount's reported position when a centering ends, are recorded as before.
- Positions already written to existing journals stay there. No committed record is rewritten, so such a journal needs a look before it is shared.
- This decision covers `operator_answered` only.

## References

ADRs 0007, 0054, 0064; docs/06-session-journal.md; issue #414.
