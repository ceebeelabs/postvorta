# Architecture decision records

An ADR is a short note recording one significant decision: the context, what
was decided, and what follows. The [charter](../charter.md) records the
founding plan; ADRs record every decision that settles one of its research
questions or changes it.

A decision that is hard to reverse, affects more than one crate, or that a
reviewer would reasonably ask "why?" about gets an ADR **in the same pull
request** that makes it.

## Format

Lightweight [MADR](https://adr.github.io/madr/): see [`template.md`](template.md).

- One file per decision: `NNNN-short-title.md`, numbered in the order decided.
- **Status** is one of `Proposed`, `Accepted`, `Rejected`, `Deprecated` or
  `Superseded by [NNNN](NNNN-title.md)`. **Date** is the date of the last
  status change (YYYY-MM-DD).
- **Who decides.** Authors only ever write `Proposed`. The maintainer accepts
  or rejects each ADR before its pull request merges, so nothing merges as
  `Proposed`.
- **No guessing.** A decision rests on what was verified. The ADR says what
  each claim rests on (a test, the code, a cited primary source, a bench
  check on real hardware) and what could not be confirmed.
- **Titles never carry a status.**
- **Rejected** ADRs are kept: the reasoning is worth having.
- **Changing a decision.** Accepted records are not rewritten except for
  status, date and superseding links. To replace one, write a new ADR and mark
  the old one `Superseded by` it.

## Index

| ADR | Title | Status |
| --- | --- | --- |
| [0001](0001-record-architecture-decisions.md) | Record architecture decisions | Accepted |
| [0002](0002-scope-and-positioning-of-the-alpha.md) | Scope and positioning of the Postvorta alpha | Accepted |
| [0003](0003-indi-on-macos.md) | Build INDI from source for the alpha on macOS | Accepted |
| [0004](0004-device-identity-and-roles.md) | Identify devices by name and serial, and keep one owner per camera | Accepted |
| [0005](0005-stream-image-data.md) | Stream image data over a separate INDI connection | Accepted |
| [0006](0006-frame-commit-protocol.md) | Frame commit protocol | Accepted |
| [0007](0007-append-only-session-journal.md) | Append-only session journal | Accepted |
| [0008](0008-steps-needing-confirmation-after-a-crash.md) | Steps needing confirmation after a crash | Accepted |
| [0009](0009-command-identity.md) | Command identity | Accepted |
| [0010](0010-unknown-mount-state.md) | When the mount's state is unknown | Accepted |
| [0011](0011-confirmed-meridian-flip.md) | The meridian flip step and its confirmation | Accepted |
| [0012](0012-center-by-offset.md) | Center by offset, without sync | Accepted |
| [0013](0013-coordinate-frames.md) | Coordinate frames and where they are converted | Accepted |
| [0014](0014-phd2-owns-the-guide-camera.md) | PHD2 owns the guide camera, in a profile the operator makes | Accepted |
| [0015](0015-guider-loss-pauses-the-sequence.md) | Loss of the guider pauses the sequence for the operator | Accepted |
| [0016](0016-guiding-around-slews-and-flips.md) | Stop guiding around slews, and calibrate only on confirmation | Accepted |
| [0017](0017-fits-header-set.md) | FITS header set | Accepted |
| [0018](0018-fits-row-order-and-bayer.md) | FITS row order and Bayer handling | Accepted |
| [0019](0019-core-builds-fits-files.md) | The core builds each FITS file | Accepted |
| [0020](0020-own-fits-writer.md) | Our own minimal FITS writer and reader | Accepted |
| [0021](0021-frame-file-names.md) | Frame file names and folders | Accepted |
| [0022](0022-astap-as-the-plate-solver.md) | ASTAP as the alpha's plate solver | Accepted |
| [0023](0023-behavior-on-a-failed-solve.md) | Behavior on a failed plate solve | Accepted |
| [0024](0024-cutoff-without-a-journal-record.md) | Send the tracking cutoff even if it cannot be journaled | Accepted |
| [0025](0025-no-automatic-driver-restart.md) | indiserver does not restart drivers | Accepted |
| [0026](0026-failed-solve-after-a-flip.md) | A failed solve after a flip does not make the mount unknown | Accepted |
| [0027](0027-crate-layout.md) | Crate layout and dependency rule | Accepted |
| [0028](0028-device-interfaces-and-readings.md) | Small device traits and readings that are not values | Accepted |
| [0029](0029-motion-gate.md) | One motion gate owns every command that moves the mount | Accepted |
| [0030](0030-runtime-and-capture-independence.md) | Tokio, with capture independent of clients | Accepted |
| [0031](0031-api-snapshots-and-preview.md) | HTTP commands, server-sent snapshots and a PNG preview | Accepted |
| [0032](0032-network-exposure-and-token.md) | Loopback by default, a token on every request | Accepted |
| [0033](0033-interface-without-a-build-step.md) | A static interface with no JavaScript toolchain | Accepted |
| [0034](0034-fakes-and-test-strategy.md) | In-repository fakes, and a night that runs the real binary | Accepted |
| [0035](0035-keep-awake-with-caffeinate.md) | Keep the Mac awake with caffeinate | Accepted |
| [0036](0036-configuration-and-data-locations.md) | Configuration, data locations and IDs | Accepted |
| [0037](0037-second-side-tracking-limit.md) | Stop tracking at an operator-set limit on the second side of the pier | Accepted |
| [0038](0038-failed-guiding-keeps-mount-known.md) | A failed guide or dither pauses the sequence and does not by itself make the mount unknown | Accepted |
| [0039](0039-operator-named-install-prefix.md) | Install INDI under a prefix the operator names | Accepted |
| [0040](0040-cooling-readiness-and-no-automatic-warm-up.md) | Cooling readiness, and no automatic warm-up | Accepted |
| [0041](0041-step-deadlines-come-from-the-configuration.md) | Step deadlines come from the configuration, and a rig may have no filter wheel | Accepted |
| [0042](0042-send-after-an-unanswered-command.md) | A command left unanswered does not stop later ones to the same property | Accepted |
| [0043](0043-exposure-start-and-download-deadlines.md) | The exposure's start and its download have separate deadlines | Accepted |
| [0044](0044-first-side-cutoff-without-a-target.md) | Time the first-side cutoff from the reported RA when there is no target | Accepted |
| [0045](0045-what-stop-does-to-a-sequence.md) | Stop starts nothing more and lets the exposure under way finish | Accepted |
| [0046](0046-darks-and-bias-on-a-stopped-mount.md) | Take darks and bias on the second side while the mount is stopped | Accepted |
| [0047](0047-tracking-cutoff-outlives-the-session.md) | Keep the tracking cutoff of a confirmed mount running after its session | Accepted |
| [0048](0048-standing-down-a-tracking-cutoff.md) | What stands a tracking cutoff down | Accepted |
| [0049](0049-keep-awake-while-a-cutoff-can-act.md) | Keep the Mac awake while a tracking cutoff can act | Accepted |
| [0050](0050-cookie-and-other-ports-on-the-same-host.md) | The token cookie and other services on the same host name | Accepted |
| [0051](0051-stop-and-the-token-file-check.md) | Stop and the token-file check | Accepted |
| [0052](0052-finished-cutoff-carries-to-the-next-session.md) | A finished cutoff carries to the next session of the same run | Accepted |
| [0053](0053-confirm-the-mount-with-no-session.md) | Confirm the mount and approve the cutoff's limits with no session | Accepted |
| [0054](0054-flip-after-a-restart-from-the-journals-centered-target.md) | Offer the flip after a restart for the target the journal records as centered | Accepted |
| [0055](0055-connect-phd2-again-for-a-kept-claim.md) | Connect PHD2 again for a claim kept with no session | Accepted |
| [0056](0056-skip-the-remaining-lights.md) | The operator may skip the remaining lights | Accepted |
| [0057](0057-record-the-pier-side-with-each-light.md) | Record the pier side with each light | Accepted |
| [0058](0058-no-journal-record-for-a-whole-unclaimed-image.md) | No journal record for an unclaimed image kept whole | Accepted |
| [0059](0059-connect-phd2-again-while-an-open-sessions-sequence-does-not-run.md) | Connect PHD2 again while an open session's sequence does not run | Accepted |
| [0060](0060-run-the-page-script-with-node.md) | Run the page's script in tests with Node | Accepted |
| [0061](0061-connect-phd2-again-while-a-sequence-runs.md) | Connect PHD2 again while a sequence runs | Accepted |
| [0062](0062-offer-the-stand-down-after-skipped-lights.md) | Offer the cutoff stand-down after a sequence whose lights were skipped | Accepted |
| [0063](0063-stand-a-cutoff-down-with-no-session.md) | Stand a tracking cutoff down with no session | Accepted |
| [0064](0064-record-the-readings-with-each-operator-answer.md) | Record the readings held when an operator's answer is taken | Accepted |
| [0065](0065-name-the-press-a-stop-result-belongs-to.md) | Name the press a Stop result belongs to | Accepted |
| [0066](0066-offer-the-stand-down-while-darks-are-paused-or-stopped.md) | Offer the cutoff stand-down while a darks-only sequence is paused or stopped | Accepted |
| [0067](0067-record-skipped-lights-in-the-journal.md) | Record skipped lights in the journal | Accepted |
| [0068](0068-record-no-mount-position-with-an-operators-answer.md) | Record no mount position with an operator's answer | Accepted |
| [0069](0069-replace-a-phd2-connection-that-no-longer-answers.md) | Replace a PHD2 connection that no longer answers | Accepted |
| [0070](0070-tell-the-operator-of-skipped-lights-planned-again.md) | Tell the operator that skipped lights are planned again | Accepted |
| [0071](0071-keep-the-last-stop-press-over-a-reload.md) | Keep the page's last Stop press over a reload | Accepted |
| [0072](0072-stand-a-cutoff-down-on-a-claim-kept-after-its-session.md) | Stand a tracking cutoff down on a claim kept after its session | Accepted |
| [0073](0073-read-phd2-after-a-kept-claim-connects.md) | Read PHD2 after a claim with no session connects | Accepted |
| [0074](0074-run-the-page-tests-from-cargo-test.md) | Run the page's script tests from cargo test | Accepted |
| [0075](0075-list-every-recorded-answer-of-the-open-session.md) | List every recorded answer of the open session | Accepted |
| [0076](0076-record-that-phd2-was-not-read-on-this-connection.md) | Record that PHD2 was not read on this connection | Accepted |
| [0077](0077-hold-skipped-lights-until-resume.md) | Hold a reopened session that would take skipped lights at once | Accepted |
| [0078](0078-offer-the-stand-down-after-every-finished-sequence.md) | Offer the cutoff stand-down after every finished sequence | Accepted |
| [0079](0079-record-the-choice-made-with-an-operators-answer.md) | Record the choice made with an operator's answer | Accepted |
| [0080](0080-record-answers-made-with-no-session.md) | Record the operator's answers made with no session | Accepted |
| [0081](0081-wait-for-phd2-inside-the-cutoff-window.md) | Wait for PHD2 inside the cutoff window | Accepted |
| [0082](0082-fix-the-readings-wording-and-prune-regular-files-only.md) | Say "no mount position" in the answers log, and prune regular files only | Accepted |
| [0083](0083-offer-the-flip-on-a-lost-guider.md) | Offer the flip on a lost guider | Accepted |
| [0084](0084-retry-caffeinate-while-it-is-wanted.md) | Start caffeinate again while it is wanted | Accepted |
| [0085](0085-correct-the-adr-0068-link-in-adr-0082.md) | Correct the ADR 0068 link in ADR 0082 | Accepted |
| [0086](0086-settle-before-a-retried-caffeinate-is-said-to-run.md) | Say a retried caffeinate runs only after it has settled | Accepted |
| [0087](0087-refuse-a-target-named-like-a-calibration-folder.md) | Refuse a target named like a calibration folder | Accepted |
| [0088](0088-say-the-core-is-starting-up-during-the-first-listing.md) | Say that the core is starting up during the first listing | Accepted |
| [0089](0089-identify-the-mount-by-its-device-name-only.md) | Identify the mount by its device name only | Accepted |
| [0090](0090-list-the-sessions-again-when-the-operator-asks.md) | List the sessions again when the operator asks | Accepted |
| [0091](0091-give-up-a-listing-of-the-sessions-after-ten-seconds.md) | Give up a listing of the sessions after ten seconds | Accepted |
| [0092](0092-watch-a-cutoff-under-way-through-a-stop.md) | Keep watching a cutoff under way when Stop is pressed beside a new claim | Accepted |
| [0093](0093-give-up-opening-a-session-when-the-data-root-does-not-answer.md) | Give up opening a session when the data root does not answer | Accepted |
| [0094](0094-give-up-waiting-for-the-calibration-records-save-after-ten-seconds.md) | Give up waiting for the calibration record's save after ten seconds | Accepted |
| [0095](0095-give-up-the-calibration-records-read-and-removal-after-ten-seconds.md) | Give up the calibration record's read and removal after ten seconds | Accepted |
| [0096](0096-record-the-calibration-checks-answer-when-a-given-up-save-succeeds.md) | Record the calibration check's answer when a given-up save succeeds | Accepted |
| [0097](0097-alert-the-operator-when-the-disk-does-not-answer-in-an-open-session.md) | Alert the operator when the disk does not answer in an open session | Accepted |
| [0098](0098-answer-the-cooler-command-with-the-drivers-busy.md) | Answer the cooler command with the driver's Busy | Accepted |
| [0099](0099-open-a-session-from-disk-only-to-show-it.md) | Open a session from disk only to show it | Proposed |
