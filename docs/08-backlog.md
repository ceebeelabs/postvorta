# Seed backlog for M1 to M5

Charter section "Backlog". Repository documents and the issue tracker were read on **2026-12-05**. Nothing was built or run, and no hardware was touched.

## TL;DR

**Recommendation:** file the 45 issues below (P01 to P45), keep the three already filed ([#12](https://github.com/ceebeelabs/postvorta/issues/12), [#43](https://github.com/ceebeelabs/postvorta/issues/43), [#91](https://github.com/ceebeelabs/postvorta/issues/91)), and file five tracking issues labeled `task-group`.

- **First:** #12, then the model crate, the fakes, the FITS writer, the journal and the frame commit. Everything else builds on these in parallel.
- **Sizes:** every new issue is S or M. The large pieces of [07](07-architecture.md#good--better--best) (store, INDI client, mount and gate, cutoff and flip, sequence and API) are split.
- **Motion:** every issue that adds a mount or guider command tests the allowed case and the unknown-state refusal, in which the fake receives nothing.
- **Frames:** every issue on the commit path stops the core on each side of the commit.
- **Bench:** 54 filed checks are placed by milestone ([Bench checks](#bench-checks)). Code issues do not wait for them unless said; milestones do.
- **One new bench issue** is written here (P45, the clear night). The check for the second-side tracking limit, [02](02-mount.md#bench-checks) B10, is filed as [#156](https://github.com/ceebeelabs/postvorta/issues/156).
- **No new ADR here.** This document orders work that ADRs 0001 to 0036 already decide. The owner's [decisions](#decisions) settle the behavior listed there; the cooling rule gets its ADR with P31.

### Good / Better / Best

- **Good (recommended):** this backlog. Committing it is one PR (S).
- **Better (follow-ups, not filed here):** color preview, zoomable preview, QR code for tablet login, TLS ([#92](https://github.com/ceebeelabs/postvorta/issues/92)), JavaScript tests, restarting one driver through the `indiserver` FIFO ([07](07-architecture.md#good--better--best)); pointing keywords, `PIERSIDE` and `CHECKSUM` ([05](05-fits.md#good--better--best)).
- **Best:** a packaged app that starts and watches the outside programs ([07](07-architecture.md#good--better--best)).

## Filing

- `P` numbers are placeholders. Replace each with the real issue number in "After" lines and tracking issues.
- Each issue gets the listed labels and milestone. `prio: p1` marks work that blocks much else.
- A PR says `Fixes #N` only when every "Done when" point holds. Hardware checks stay with the maintainer and do not block `Fixes`.
- Common to every issue, and not repeated: tests run offline, fakes use free loopback ports, and `cargo fmt`, `clippy` and tests pass.
- [`.daedalus/policy.toml`](../.daedalus/policy.toml) allows 2 coders and 3 open PRs, so a wave below runs a few at a time.

## Order: what can start when

An issue can start when everything under "After" has merged.

| Wave | Issue | After |
| --- | --- | --- |
| 0 | #12 workspace and Rust CI; #43 build script; #91 ADR | nothing (#12 is labeled blocked by #8, which is closed) |
| 1 | P01 rule test; P02 model; P03 fake INDI; P20 fake PHD2; P21 fake solver | #12 |
| 2 | P04 fake mount | P03 |
| 2 | P05 FITS writer; P07 journal; P14 configuration; P22 coordinates; P23 mount state | P02 |
| 2 | P09 INDI client | P02, P03 |
| 2 | P26 PHD2 client | P02, P20 |
| 2 | P29 ASTAP adapter | P02, P21 |
| 3 | P06 FITS reader | P05 |
| 3 | P08 frame commit | P05, P07 |
| 3 | P10 image stream; P12 roles and wheel | P09 |
| 3 | P13 mount status | P04, P09 |
| 3 | P36 token and server | P14 |
| 4 | P11 camera | P10 |
| 4 | P16 reconcile; P18 disk failures | P08 |
| 4 | P19 Siril check | P05, P06 |
| 4 | P24 motion gate | P07, P13, P23 |
| 4 | P38 wider access | P36 |
| 5 | P15 one exposure saved | P06, P08, P11, P12, P14 |
| 5 | P25 go-to | P22, P24 |
| 6 | P17 quarantine and unclaimed | P15, P16 |
| 6 | P27 guiding through the gate | P25, P26 |
| 6 | P31 sequence | P15, P16 |
| 7 | P28 calibration record | P14, P27 |
| 7 | P30 centering | P15, P25, P27, P29 |
| 7 | P33 time budget and cutoff | P27, P31 |
| 7 | P37 commands and snapshots | P31, P36 |
| 7 | P41 keep awake | P31 |
| 8 | P32 sequence with pointing and guiding | P12, P28, P30, P31 |
| 8 | P34 second-side limit | #91 ADR, P33 |
| 8 | P39 interface | P37 |
| 9 | P35 meridian flip | P32, P33, P34 |
| 9 | P40 preview | P05, P39 |
| 10 | P42 simulated night | P35, P38, P40, P41 |
| 11 | P43 fault tests | P18, P42 |
| 12 | P44 alpha documentation | P43 |
| 13 | P45 clear night | P44 and the bench checks of M1 to M4 |

**Longest chains.** Capture: #12 → P02 → P05 → P08 → P16 → P31 → P37 → P39 → P40 → P42. Motion: #12 → P02 → P23 → P24 → P25 → P27 → P30 → P32 → P35 → P42. P09 → P10 → P11 → P15 also gates the sequence, so start P03 and P09 early.

## Coverage of the alpha scope

| Charter "In scope" | Issues |
| --- | --- |
| Camera with cooling, filter wheel, equatorial mount through INDI | #43, P03, P04, P09 to P13, P24 |
| Go to a target: slew, solve, correct, bounded, stops on growth | P22, P25, P29, P30 |
| Guiding, dithering, settling through PHD2, which owns the guide camera | P12, P20, P26 to P28, P32 |
| Linear sequence of light, dark, bias with target, filter, exposure, count | P31, P32 |
| Operator-confirmed meridian flip | P35, with P33, P34 |
| No exposure that cannot finish before the flip | P33 |
| FITS for mono and color, full frame, unbinned, Siril-correct | P05, P06, P11, P19, [#78](https://github.com/ceebeelabs/postvorta/issues/78), [#82](https://github.com/ceebeelabs/postvorta/issues/82) |
| Interface: start, saved frames, pause reason | P31, P37, P39 |
| Reconnect from another device without repeating a command | P36 to P39 |
| Reduced, stretched preview | P40 |
| Simulated night in CI | P42 |
| Lose the guider while settling, fill the disk, restart during a flip | P32, P18, P35, P43 |
| Rules and promise: frames on disk are the truth | P07, P08, P16 to P18 |
| Closed by default | P36, P38 |
| Known limitations stated | P39, P44 |
| Laptop stays awake | P41 |

Nothing in the charter's out-of-scope list has an issue.

## M0 and M1: foundation and devices

*Format: title; milestone and labels; dependencies; description; "Done when"; what only hardware can show, by bench issue number.*

### Already filed

- **#12 Scaffold the Cargo workspace and the Rust CI job** (M0, size m). Blocks every code issue. Its comments add a macOS job (there or in P08) and the `motion` and `store` risky paths.
- **#43 Script the pinned INDI build** (M1). Add `size: s` and `prio: p2`. After: nothing. Blocks no code, but should exist before [#30](https://github.com/ceebeelabs/postvorta/issues/30) is repeated. The scope is [01](01-indi.md#good--better--best) "Better": build the pinned `v2.2.6` tags with only the needed drivers, with usage notes.
- **#91 ADR: automatic tracking limit on the second side** (M4). See P34.

### P01. Test the crate dependency rule and finish the CI settings
M0. `type: chore`, `size: s`, `prio: p1`. After: #12. Bench: none.

Enforce [ADR 0027](adr/0027-crate-layout.md).

Done when:
- A test reads the workspace manifests and fails on a forbidden edge; a fixture with one forbidden edge shows that it fails.
- `indi`, `phd2` and `fits` are in `[review.risky]`, and the `rust` job is in `required_checks` after one green merge. The maintainer merges, since `.daedalus/` changes.

### P02. Add the model crate: readings, device traits, IDs and hour angle
M1. `type: feature`, `size: m`, `prio: p1`. After: #12. Bench: none.

Pure types from [07, sections 1 and 2](07-architecture.md#2-device-interfaces): `Reading<T>`, command outcomes, the camera, wheel, mount, guider and solver traits, the journal-intent trait, session and frame IDs, J2000 and of-date coordinate types, hour angle.

Done when:
- Only `settled()` yields a value; `Reading` has no `Default`, `unwrap_or` or conversion to the value (compile-fail or API test).
- Hour-angle tests include both rows of the table in [02, section 3](02-mount.md#trigger-and-sides) and the ±12 h edges.
- ID tests match [ADR 0036](adr/0036-configuration-and-data-locations.md).
- J2000 and of-date coordinates cannot be mixed without a conversion.

### P03. Add a fake INDI server with a camera and a filter wheel
M1. `type: feature`, `size: m`, `prio: p1`. After: #12. Bench: none (a fake is not hardware).

In `testkit`, with its own XML handling, not the client's ([ADR 0034](adr/0034-fakes-and-test-strategy.md)).

Done when:
- It binds `127.0.0.1:0`, reports the port and records every message.
- It serves definitions, updates, `delProperty`, `enableBLOB` and a FITS BLOB on a second connection.
- Tests script each fault: `delProperty`, Alert, silence, dropped connection, short BLOB.

### P04. Add the EQMod mount to the fake INDI server
M1. `type: feature`, `size: m`, `prio: p1`. After: P03. Bench: what it copies is checked by [#58](https://github.com/ceebeelabs/postvorta/issues/58), [#60](https://github.com/ceebeelabs/postvorta/issues/60), [#61](https://github.com/ceebeelabs/postvorta/issues/61), [#65](https://github.com/ceebeelabs/postvorta/issues/65).

Done when one test each shows the behaviors of [02](02-mount.md#good--better--best): light polarity; tracking off during a slew; a pending RA pulse restarting the motor after tracking off; pier side chosen at go-to; Idle after a driver restart; silent pulse refusal; auto-reconnect. Sidereal time can be scripted and runs at the real rate.

### P05. Write FITS files: header model and writer
M1. `type: feature`, `size: m`, `prio: p1`. After: P02. Bench: [#78](https://github.com/ceebeelabs/postvorta/issues/78), [#79](https://github.com/ceebeelabs/postvorta/issues/79).

[ADR 0017](adr/0017-fits-header-set.md), [0018](adr/0018-fits-row-order-and-bayer.md), [0020](adr/0020-own-fits-writer.md): the header set of [05](05-fits.md#the-header-set), 16-bit unsigned, mono and color, `DATASUM`, no new dependency.

Done when:
- Golden-byte tests cover light, dark, bias, mono and color; small fixtures state their origin.
- A missing optional reading is omitted, never defaulted; `GAIN = 0` is written.
- Strings over 68 characters or not printable ASCII are refused.
- The data unit equals the input bytes, padded to 2880.

### P06. Read the delivered FITS through an allow-list
M1. `type: feature`, `size: m`, `prio: p1`. After: P05. Bench: [#80](https://github.com/ceebeelabs/postvorta/issues/80).

[ADR 0019](adr/0019-core-builds-fits-files.md): bounded in-memory header, validation, rebuilt header.

Done when:
- An input holding every keyword of [05, section 5](05-fits.md#5-never-written-without-the-operator-choosing-to), with invented values, yields none of them in the output; logs name keywords, never values.
- Each stop rule has a test: row order, Bayer contradiction, binning, `BITPIX`, non-integral gain or offset, mismatch with the request, oversized header.
- Short and long data are refused.

### P07. Add the append-only session journal
M1. `type: feature`, `size: m`, `prio: p1`. After: P02. Bench: [#55](https://github.com/ceebeelabs/postvorta/issues/55).

[ADR 0007](adr/0007-append-only-session-journal.md) and [06, "The journal"](06-session-journal.md#the-journal): record types, CRC lines, one writer thread, lock file, implementation of the journal-intent trait.

Done when:
- A fixture cut at every byte of its last record is repaired for each unfinished record, and refused when only the newline is missing.
- Bad CRC on a final line, trailing zeros, middle damage, a `seq` gap and an unknown `v` or `type` are refused with the file unchanged.
- An injected append or sync error leaves no record reported as written.
- A second writer on the same data is refused.

### P08. Commit frames durably, with crash points
M1. `type: feature`, `size: m`, `prio: p1`. After: P05, P07. Bench: [#51](https://github.com/ceebeelabs/postvorta/issues/51), [#55](https://github.com/ceebeelabs/postvorta/issues/55).

Steps 1 to 8 of [06](06-session-journal.md#the-protocol), with names and folders of [ADR 0021](adr/0021-frame-file-names.md), file operations behind a trait, rename without replacing.

Done when:
- A child process is aborted at each named crash point except `after_quarantine_rename` (P17), and the disk and journal states are asserted. This stops the core on both sides of the commit.
- An injected error at any step leaves nothing reported as saved.
- With the final name present, the commit fails and the old bytes are unchanged.
- A retry writes a new attempt and leaves the earlier `.part`.
- Header privacy holds for a stop inside the header and inside the data.
- Folder-name collisions and reserved names are refused.
- The release build has no crash hook.
- These tests run on macOS in CI (add the job if #12 did not).

### P09. Add the INDI client: connection, parser and properties
M1. `type: feature`, `size: m`, `prio: p1`. After: P02, P03. Bench: [#38](https://github.com/ceebeelabs/postvorta/issues/38).

Property model mapped to `Reading`, with the client's own deadlines.

Done when:
- Split and unknown elements parse.
- A dropped connection or `delProperty` makes readings unknown; an expired deadline gives an unknown outcome and nothing is resent.
- After reconnecting, state is rebuilt from `getProperties` and no `new*` message is replayed.
- The PR names any XML crate and its license.

### P10. Stream the image BLOB on its own connection
M1. `type: feature`, `size: m`, `prio: p1`. After: P09. Bench: [#40](https://github.com/ceebeelabs/postvorta/issues/40), [#53](https://github.com/ceebeelabs/postvorta/issues/53).

[ADR 0005](adr/0005-stream-image-data.md): a second connection on its own thread, incremental base64 into a frame sink. Whether an existing XML crate can stream a `oneBLOB` is [not verified](07-architecture.md#not-verified); write that part if not.

Done when:
- A large BLOB decodes with buffering bounded independently of its size, with and without line breaks and `enclen`.
- A truncated element, wrong `size` or disconnect fails the sink.
- A stalled control connection does not stop the image reader.

### P11. Add the camera adapter, including cooling
M1. `type: feature`, `size: m`, `prio: p2`. After: P10. Bench: [#33](https://github.com/ceebeelabs/postvorta/issues/33), [#41](https://github.com/ceebeelabs/postvorta/issues/41), [#80](https://github.com/ceebeelabs/postvorta/issues/80).

Done when, against the fake:
- Expose (type, seconds, gain, offset), abort, set cooler and read temperature work; busy and unknown are reported as such.
- FITS, no compression, upload to client, 16-bit raw and full unbinned frame are confirmed, or the exposure is refused.
- Camera flip on or unknown refuses.
- The image is accepted before or after `CCD_EXPOSURE` is Ok; Ok alone saves nothing.
- Blobs are enabled for the imaging camera only.

### P12. Verify device roles; add the filter wheel
M1. `type: feature`, `size: m`, `prio: p2`. After: P09. Bench: [#37](https://github.com/ceebeelabs/postvorta/issues/37), [#38](https://github.com/ceebeelabs/postvorta/issues/38), [#39](https://github.com/ceebeelabs/postvorta/issues/39).

[ADR 0004](adr/0004-device-identity-and-roles.md). Roles are passed in as values; P14 loads them.

Done when:
- A serial mismatch or a missing serial disconnects that device and stops.
- A never-published serial is accepted with a warning only when no other device has that model; two of one model stop.
- The guide camera is never connected, shown by the fake's record.
- Filter select reports busy, settled and alert; an unknown slot stops.
- A driver loss or camera reappearance raises an event that P32 turns into a pause.
- No serial reaches a log.

### P13. Read the mount's status
M1. `type: feature`, `size: m`, `prio: p2`. After: P04, P09. Bench: [#57](https://github.com/ceebeelabs/postvorta/issues/57), [#58](https://github.com/ceebeelabs/postvorta/issues/58).

`MountStatus` only: every property of [02, section 5](02-mount.md#5-restart-and-unknown-state), including sync data.

Done when:
- Lights become running or stopped with the stated polarity; Idle or Alert is not a value.
- Both pier switches off, or both on, is unknown.
- A test with a connected, disconnected and restarted mount shows the fake received no state-changing message.

### P14. Load configuration; set locations, instance lock and logs
M1. `type: feature`, `size: m`, `prio: p2`. After: P02. Bench: none.

[ADR 0036](adr/0036-configuration-and-data-locations.md), [07, section 10](07-architecture.md#10-configuration-and-where-things-live).

Done when:
- An unknown key or unreadable value stops startup with its name.
- The data root has no default; `H_max` and the cutoff lead `L` have no default; there is no key for site coordinates.
- A second instance is refused.
- A test run's logs hold no serial, token, FITS header value, coordinate or raw protocol message.

### P15. Save one exposure from the camera to a committed frame
M1. `type: feature`, `size: m`, `prio: p1`. After: P06, P08, P11, P12, P14. Bench: [#40](https://github.com/ceebeelabs/postvorta/issues/40), [#41](https://github.com/ceebeelabs/postvorta/issues/41).

The first path through `core` and the binary's wiring. No new command-line or network surface.

Done when:
- An integration test against the fake saves one light frame through a filter; the header matches a golden header and the data equals what was sent.
- `step_intent` is synced before the exposure is sent.
- A short BLOB or disconnect saves nothing.
- Stopping before and after the commit is covered through the whole path.
- A test shows that no sync runs on an executor thread.

## M2: crash-safe capture

### P16. Reconcile files with the journal on restart
M2. `type: feature`, `size: m`, `prio: p1`. After: P08. Bench: [#54](https://github.com/ceebeelabs/postvorta/issues/54), [#55](https://github.com/ceebeelabs/postvorta/issues/55).

[06, "Reconciling on restart"](06-session-journal.md#reconciling-on-restart) and [ADR 0008](adr/0008-steps-needing-confirmation-after-a-crash.md).

Done when:
- One test per row of both tables, the crash rows created by stopping the core at the named points.
- Stopping during reconcile and running it again gives the same result.
- No frame file is deleted or replaced; a `.part` found at start stays.
- A dangling intent gets `step_outcome: unknown`.
- A busy camera blocks a new exposure.
- Reconcile has no device handle.

### P17. Keep quarantined and unclaimed images
M2. `type: feature`, `size: m`, `prio: p2`. After: P15, P16. Bench: [#53](https://github.com/ceebeelabs/postvorta/issues/53).

Done when:
- A failed header check with readable pixels writes `quarantine/` with failed values omitted, appends `frame_not_saved` and stops.
- An image with no open intent goes to `unclaimed/` without a frame ID or request values.
- Neither replaces an existing file or gets `commit_intent` or `frame_saved`.
- A stop at `after_quarantine_rename` and an injected folder sync error give the table's result.

### P18. Stop safely on a full disk and failed syncs
M2. `type: feature`, `size: m`, `prio: p1`. After: P08. Bench: [#51](https://github.com/ceebeelabs/postvorta/issues/51), [#52](https://github.com/ceebeelabs/postvorta/issues/52), [#55](https://github.com/ceebeelabs/postvorta/issues/55).

[06, "Full disk"](06-session-journal.md#full-disk), the start-up probe, the free-space preflight, and a small harness for the bench checks.

Done when:
- Injected `StorageFull`, quota and sync errors at each step stop the session; no `frame_saved`; only the `.part` just created is removed; a verified `.part` with `commit_intent` is kept; earlier frames are unchanged.
- A failed journal append is truncated back or left for the torn rules.
- A failed probe refuses the session.
- Less than three frames plus 1 GiB refuses the exposure. A free-space call that cannot be established refuses too.
- The harness commits synthetic frames in a loop to a chosen directory, can disable the preflight, and journals step durations.

### P19. Check the headers and Bayer handling with Siril
M2. `type: chore`, `size: s`, `prio: p2`. After: P05, P06. Bench: [#78](https://github.com/ceebeelabs/postvorta/issues/78).

The script of [05, "Proof"](05-fits.md#proof), outside `cargo test`, pinned to Siril 1.4.5.

Done when:
- All four patterns and odd offsets pass, and a wrong `BAYERPAT` fails.
- `dumpheader` values match, including `GAIN` 0.
- It runs as a CI job, or, if no allowed package source provides Siril, as a documented manual step with its output in the PR.
- The maintainer step with Siril's test images is written down; the images are not committed.

## M3: pointing and guiding

### P20. Add a fake PHD2 event server
M3. `type: feature`, `size: m`, `prio: p1`. After: #12. Bench: its assumptions are checked by [#68](https://github.com/ceebeelabs/postvorta/issues/68) to [#72](https://github.com/ceebeelabs/postvorta/issues/72).

Done when the protocol, events and every scripted fault in [03, section 6](03-guiding.md#6-the-fake-event-server) exist, each with a test; it records every request; fixtures carry no host name.

### P21. Add a fake solver program
M3. `type: feature`, `size: s`, `prio: p1`. After: #12. Bench: [#74](https://github.com/ceebeelabs/postvorta/issues/74).

Done when it answers `-h` with a version line, writes a scripted `.ini`, exits with a scripted code, hangs, or writes an empty or partial file, and records its arguments. Fixtures use relative paths.

### P22. Convert between J2000 and the epoch of date
M3. `type: feature`, `size: m`, `prio: p2`. After: P02. Bench: [#64](https://github.com/ceebeelabs/postvorta/issues/64), [#77](https://github.com/ceebeelabs/postvorta/issues/77).

[ADR 0013](adr/0013-coordinate-frames.md): precession, nutation and annual aberration; also the offset computed on the sphere. The library choice is not verified. If none is suitable and license-compatible, stop and ask.

Done when:
- Results match published reference values, with source and tolerance stated.
- Round trips, high declinations and the 0 h wrap pass.
- Hours and degrees are distinct types.

### P23. Add the mount known and unknown state machine
M3. `type: feature`, `size: m`, `prio: p1`. After: P02. Bench: [#59](https://github.com/ceebeelabs/postvorta/issues/59) to [#61](https://github.com/ceebeelabs/postvorta/issues/61), [#97](https://github.com/ceebeelabs/postvorta/issues/97).

[ADR 0010](adr/0010-unknown-mount-state.md), pure, with an injected clock.

Done when:
- One test per item and per motion phase of [02, section 5](02-mount.md#5-restart-and-unknown-state).
- Start is always unknown.
- Confirmation is accepted only for complete, consistent reports and never survives a restart.

### P24. Add the motion gate, mount connect and Stop
M3. `type: feature`, `size: m`, `prio: p1`. After: P07, P13, P23. Bench: [#57](https://github.com/ceebeelabs/postvorta/issues/57), [#59](https://github.com/ceebeelabs/postvorta/issues/59), [#97](https://github.com/ceebeelabs/postvorta/issues/97). See also: [#102](https://github.com/ceebeelabs/postvorta/issues/102).

[ADR 0029](adr/0029-motion-gate.md): the gate owns `MountControl`; `indi` hands out one send handle per device and has no public send-anything call.

Done when:
- Allowed and refused tests for each command; in unknown the fake receives nothing.
- Connect works while unknown only with confirmation.
- A failed intent write refuses the command.
- Stop is sent in any state, even with a failing journal, and the state stays unknown.
- With a dangling intent for each mount step, restart sends nothing; one confirmation sends exactly one message; an old confirmation sends none.

### P25. Slew through the gate, with pier-side checks
M3. `type: feature`, `size: m`, `prio: p1`. After: P22, P24. Bench: [#58](https://github.com/ceebeelabs/postvorta/issues/58), [#62](https://github.com/ceebeelabs/postvorta/issues/62), [#64](https://github.com/ceebeelabs/postvorta/issues/64).

Go-to, tracking on and off, abort. No sync, park or unpark.

Done when:
- Go-to is converted to epoch of date and preceded by `ON_COORD_SET=TRACK`.
- Parked, `TARGETPIERSIDE` not `AUTO`, or unknown state refuses with nothing sent.
- The expected pier side is predicted and verified; a side change needs an approved new target.
- Between the meridian (with its margin) and the flip, a go-to to that target is refused.
- Timeout, Alert or rejection makes the mount unknown, with no retry.

### P26. Add the PHD2 client and profile selection
M3. `type: feature`, `size: m`, `prio: p2`. After: P02, P20. Bench: [#66](https://github.com/ceebeelabs/postvorta/issues/66), [#67](https://github.com/ceebeelabs/postvorta/issues/67).

[ADR 0014](adr/0014-phd2-owns-the-guide-camera.md). Equipment commands are reachable only through the gate's control object.

Done when:
- Continuous reading; truncated, split and unknown input handled; events before a reply accepted.
- Selection by profile name, then profile, equipment and frame size are checked; any mismatch stops.
- Equipment connected under another profile stops and is not disconnected.
- `set_connected` needs confirmation after a restart or lost connection.
- Postvorta never launches or shuts down PHD2.

### P27. Guide, dither, settle and stop through the gate
M3. `type: feature`, `size: m`, `prio: p1`. After: P25, P26. Bench: [#65](https://github.com/ceebeelabs/postvorta/issues/65), [#68](https://github.com/ceebeelabs/postvorta/issues/68), [#69](https://github.com/ceebeelabs/postvorta/issues/69), [#71](https://github.com/ceebeelabs/postvorta/issues/71).

[ADR 0016](adr/0016-guiding-around-slews-and-flips.md).

Done when:
- Each command has an allowed test and an unknown-state test with nothing sent.
- No go-to unless `stop_capture` reached `Stopped`.
- The client keeps its own settle deadline.
- No dither without the operator's Dither Scale 1 confirmation.
- Nothing is resent after a lost connection.
- Stop also stops PHD2 capture.

### P28. Record the calibration and its pier side
M3. `type: feature`, `size: m`, `prio: p1`. After: P14, P27. Bench: [#72](https://github.com/ceebeelabs/postvorta/issues/72).

[03, "Establishing the saved pier side"](03-guiding.md#establishing-the-saved-pier-side).

Done when:
- `guide` with `recalibrate: false` is sent only with a known current side, a matching record and unchanged data.
- Each missing condition sends no `guide` and offers recalibration for confirmation.
- An overall deadline pauses the sequence, warns that PHD2 may still move the mount, and sends `stop_capture` only on confirmation.
- `flip_calibration` is never sent.

### P29. Add the ASTAP solver adapter
M3. `type: feature`, `size: m`, `prio: p2`. After: P02, P21. Bench: [#73](https://github.com/ceebeelabs/postvorta/issues/73) to [#77](https://github.com/ceebeelabs/postvorta/issues/77).

[ADR 0022](adr/0022-astap-as-the-plate-solver.md), [04](04-plate-solving.md).

Done when:
- The startup check covers binary, field height and each database's completeness; with no solver the core still starts and refuses solve steps.
- Solved requires exit 0, a new `.ini`, `PLTSOLVD=T` and finite values.
- Timeout kills and waits; canceled is distinct from timed out.
- `-r` is always passed and `-update` never; the frame is unchanged.
- Warnings are surfaced.

### P30. Center a target by offset
M3. `type: feature`, `size: m`, `prio: p2`. After: P15, P25, P27, P29. Bench: [#64](https://github.com/ceebeelabs/postvorta/issues/64), [#76](https://github.com/ceebeelabs/postvorta/issues/76).

[ADR 0012](adr/0012-center-by-offset.md), [0023](adr/0023-behavior-on-a-failed-solve.md). Centering exposures are saved so that they cannot count as planned frames and never overwrite anything.

Done when:
- A scripted pointing error converges within attempts and tolerance.
- Error growth and the attempt limit stop.
- A failed solve gets one wider retry, then asks; no slew follows a failure.
- The offset is discarded on new target, restart or unknown.
- No sync is ever sent; an unknown mount gets nothing.

## M4: sequence and interface

### P31. Run a linear sequence that pauses and resumes
M4. `type: feature`, `size: m`, `prio: p1`. After: P15, P16. Bench: [#33](https://github.com/ceebeelabs/postvorta/issues/33). **Needs the cooling ADR**, written with this issue.

A plan of light, dark and bias steps (target, filter, exposure, count), every frame ID assigned at the start; filter changes and cooling. Guiding and pointing come in P32.

Done when:
- A plan of all three types saves each frame ID exactly once in the folders of ADR 0021.
- Every pause carries a reason.
- After a restart, each frame shows saved, not taken or needing attention, and resuming takes only unsaved ones, as new attempts.
- A lost or damaged saved frame is not retaken unasked.
- Cooler and filter commands after a crash need confirmation.
- Exposures wait for a settled temperature within the operator's tolerance (default 1 °C, not measured) of the operator's target; after at most 15 minutes the sequence pauses and asks.
- No automatic warm-up is sent.
- Each block of dark or bias frames starts only after one operator confirmation that the telescope or camera is covered.

### P32. Add pointing, guiding and dithering to the sequence
M4. `type: feature`, `size: m`, `prio: p1`. After: P12, P28, P30, P31. Bench: [#68](https://github.com/ceebeelabs/postvorta/issues/68), [#70](https://github.com/ceebeelabs/postvorta/issues/70).

Per target: approve, slew, center, guide, expose, dither, settle. [ADR 0015](adr/0015-guider-loss-pauses-the-sequence.md).

Done when:
- Each loss trigger, during an exposure and during settling, is tested: an exposure in progress is committed and marked; nothing starts after it.
- A guider lost during settling sends no `guide`, `dither`, `stop_capture` or `set_connected`, and raises a prompt.
- Guiding with tracking not on pauses.
- Existing sync data needs acknowledgment before start.
- A new target shows the expected pier side and needs approval.
- A driver restart or hot-plug pauses and says to check guiding.
- Each plan step dithers every N light frames: default 1, and 0 sends no dither.

### P33. Budget time before the meridian and cut off tracking
M4. `type: feature`, `size: m`, `prio: p1`. After: P27, P31. Bench: [#63](https://github.com/ceebeelabs/postvorta/issues/63), [#65](https://github.com/ceebeelabs/postvorta/issues/65).

[ADR 0011](adr/0011-confirmed-meridian-flip.md), [0024](adr/0024-cutoff-without-a-journal-record.md).

Done when:
- An exposure starts only if it and the margin fit, checked after settling.
- Neither `H_max` nor the lead `L` has a default; the operator sets `L` from the [#65](https://github.com/ceebeelabs/postvorta/issues/65) timings.
- Missing `H_max` or lead, or `H_min` not earlier than `H_max − L`, refuses the sequence; `H_max` is approved at start.
- The cutoff stops PHD2, waits for pulses, turns tracking off and confirms stopped, also while paused or finished.
- Tracking off is sent by `H_max` if earlier steps hang.
- A restarting motor makes the mount unknown, with an alert.
- With a failing or slow journal, both commands are still sent.
- An unknown mount gets nothing, only an alert.

### #91 (already filed). ADR for the second-side limit
M4. After: nothing. Blocks P34 and P35.

Narrowed to the ADR and its bench check; the build points are in P34.

Done when the ADR is accepted. It proposes the bench check that measures the limit, filed as [#156](https://github.com/ceebeelabs/postvorta/issues/156).

### P34. Limit tracking on the second side of the pier
M4. `type: feature`, `size: m`, `prio: p1`. After: #91's ADR accepted, P33. Bench: [#156](https://github.com/ceebeelabs/postvorta/issues/156).

Done when:
- The sequence refuses to start until the operator sets the limit.
- At the limit, a known mount gets the coordinated cutoff and an unknown one only an alert, both tested.
- No motion is started.
- The "no limit after the flip" statement is removed from the README, and from the interface if it exists.

### P35. Add the operator-confirmed meridian flip
M4. `type: feature`, `size: m`, `prio: p1`. After: P32, P33, P34. Bench: [#63](https://github.com/ceebeelabs/postvorta/issues/63), [#72](https://github.com/ceebeelabs/postvorta/issues/72). See also: [#102](https://github.com/ceebeelabs/postvorta/issues/102).

The step of [02, section 3](02-mount.md#the-step), as amended by [ADR 0026](adr/0026-failed-solve-after-a-flip.md).

Done when:
- Only the gate can build the confirmation; it expires when a precondition changes; an early one is not queued.
- Success requires `PIER_EAST`, tracking, both initialized and RA running; then centering from zero, calibration check, guiding, sequence.
- A failure from the go-to on makes the mount unknown with no retry; a refusal before it (guider not stopped, pulses not clear, intent not journaled) and a failed solve after good flip checks leave a known mount known.
- Unknown state sends nothing.
- Stops at `after_flip_intent` and `during_flip` leave the mount unknown on restart, with one go-to only after confirmation.

### P36. Serve on loopback with a token on every request
M4. `type: feature`, `size: m`, `prio: p1`. After: P14. Bench: [#96](https://github.com/ceebeelabs/postvorta/issues/96).

[ADR 0032](adr/0032-network-exposure-and-token.md). This exists before any command endpoint.

Done when:
- It listens on `127.0.0.1` only by default.
- The token is 128 random bits in a user-only file; `token` and `--rotate` work; it never appears in a log or URL.
- Login sets an `HttpOnly`, `SameSite=Strict` cookie; Bearer works.
- No token, a wrong token, a foreign `Host` or `Origin` are refused.

### P37. Accept commands once and stream state snapshots
M4. `type: feature`, `size: m`, `prio: p1`. After: P31, P36. Bench: [#56](https://github.com/ceebeelabs/postvorta/issues/56).

[ADR 0009](adr/0009-command-identity.md), [0030](adr/0030-runtime-and-capture-independence.md), [0031](adr/0031-api-snapshots-and-preview.md): start, resume, confirm, resolve, Stop; `/api/events`. Later issues (P32, P35) add their prompts through the same prompt mechanism.

Done when:
- The start command carries the whole plan.
- One test per row of the command table in [06](06-session-journal.md#commands-that-are-safe-to-send-twice).
- Stop works with an old `run_id`.
- The first event after reconnect is the whole state, including unknown and busy.
- With one client never reading and one flooding commands, every frame is still saved.
- No endpoint answers without the token.

### P38. Let the operator switch on access from other devices
M4. `type: feature`, `size: s`, `prio: p2`. After: P36. Bench: [#31](https://github.com/ceebeelabs/postvorta/issues/31) is separate (the INDI server); [#96](https://github.com/ceebeelabs/postvorta/issues/96).

Done when:
- A wider address comes only from configuration or command line.
- The startup message and state say the core is reachable from the network, over plain HTTP.
- Without the setting, a non-loopback bind never happens.
- Token and `Host` checks hold on the wider address, tested without leaving loopback by checking the decision logic.

### P39. Build the browser interface, with the known limitations
M4. `type: feature`, `size: m`, `prio: p1`. After: P37. Bench: [#56](https://github.com/ceebeelabs/postvorta/issues/56), [#96](https://github.com/ceebeelabs/postvorta/issues/96).

[ADR 0033](adr/0033-interface-without-a-build-step.md): static files in the binary. Start a session, see frames, pause reasons, readings and prompts, press Stop. The operator enters the plan in a simple linear form, with J2000 coordinates typed in, and the start command sends it whole. No target catalog, saved plan library or plan editor.

The interface states, plainly and where the operator sees it before starting:
- **Supervised only.** If the Mac sleeps, loses power or crashes, Postvorta cannot act. Assume nothing else stops the mount (pending [#59](https://github.com/ceebeelabs/postvorta/issues/59)); the driver's horizon limits are not protection.
- **A laptop must stay open and on mains power.** Closing the lid still puts it to sleep.
- **Verified with Siril only.** Not tested with WBPP.
- **Verified on one rig.** Only equipment in the hardware table has been run on real hardware.
- **Cameras that cannot be told apart.** Postvorta stops; two connected cameras of one model are unsupported, even with different serials.
- **No automatic tracking limit after a flip**, only while P34 is not merged.
- **Plain HTTP.** Anyone who can capture the traffic can use the token; trusted network only, never forwarded to the internet.
- Extra tabs on one device can stall.

Done when:
- A test asserts each statement is in the served page.
- Assets need no token and hold no secret; CSP is same-origin; device text is inserted as text.
- Command IDs use `crypto.getRandomValues`.
- The `INSTRUME` value to be written is shown.
- A manual walkthrough against the fakes is recorded in the PR, since there are no JavaScript tests.

### P40. Show a preview of the last frame
M4. `type: feature`, `size: s`, `prio: p2`. After: P05, P39. Bench: [#98](https://github.com/ceebeelabs/postvorta/issues/98).

Done when:
- 4×4 averaging and median-based stretch give a golden PNG; color is gray and labeled.
- It is made from the committed file, latest only, off the capture path, held in memory.
- A slow preview does not delay capture; the frame is unchanged.
- The PR names the PNG crate and license.

### P41. Keep the Mac awake during a session
M4. `type: feature`, `size: s`, `prio: p2`. After: P31. Bench: [#95](https://github.com/ceebeelabs/postvorta/issues/95).

[ADR 0035](adr/0035-keep-awake-with-caffeinate.md).

Done when, with a stand-in program:
- It starts with the documented arguments for an active or paused session and ends with it.
- Failure to start or early exit is reported as "not being kept awake" in the state.

### P42. Run a simulated night in CI
M4. `type: feature`, `size: m`, `prio: p1`. After: P35, P38, P40, P41. Bench: none.

[07, section 8](07-architecture.md#8-the-fakes-and-the-tests): the real binary and all three fakes.

Done when:
- Two filters, one scripted pointing error, dithers, one confirmed flip, darks, bias, and a client that reconnects and resends a command.
- Every planned ID saved exactly once; files validate; the journal reconciles; the fakes got only expected commands.
- It runs in the `rust` job with bounded time.

### P43. Add the three end-to-end fault tests
M4. `type: feature`, `size: m`, `prio: p1`. After: P18, P42. Bench: [#52](https://github.com/ceebeelabs/postvorta/issues/52).

Done when the three rows of the fault table in 07, section 8 pass against the real binary: guider lost during settling, disk full during a write, restart during a flip.

## M5: alpha

### P44. Document how to run the alpha
M5. `type: docs`, `size: s`, `prio: p2`. After: P43.

Done when:
- README covers install order (INDI, PHD2 profile, ASTAP and database), start order, configuration, token and data root, with credit to ESA/Gaia/DPAC.
- It states every limitation listed in P39.
- The hardware table has rows only for passed checks.

[#82](https://github.com/ceebeelabs/postvorta/issues/82) (Siril on a real dataset) is the other M5 item and is already filed.

### P45. Bench: one supervised clear night on the reference rig
M5. `bench`, `prio: p2`. After: P44 and the bench checks of M1 to M4. **New issue.**

- **Claim:** the alpha keeps its promise on real equipment.
- **Source:** charter, "The promise" and "Milestones".
- **Equipment:** the reference rig, the tablet, a clear night.
- **Steps:** (1) Attended, with the mount's power switch in reach, run a plan with two filters, centering, dithers, one confirmed flip, darks and bias. (2) Check it from the tablet and resend nothing by hand. (3) Once, while tracking on the first side far from any limit, kill the core during an exposure; check the mount; restart. (4) Resume. Stop at once on unexpected motion.
- **Record:** versions; planned, saved and unusable frames against files on disk; every pause and its reason; what the mount did while the core was down; any motion without a confirmation. No serials, coordinates, names or token.
- **Passed:** every frame shown as saved opens and is complete; every other frame is listed with a reason; nothing moved after the restart without confirmation.

## Tracking issues (label `task-group`)

### Tracking M1: devices
**Exit test:** against the fake INDI server, one filtered light frame is saved through the commit with the expected header; the mount's status is read and the fake received no mount command (P13, P15).

**Order:**
1. #12 (M0), #43 (independent). P01 (M0).
2. P02 and P03 (after #12).
3. P04 (P03); P05, P07, P14 (P02); P09 (P02, P03).
4. P06 (P05); P08 (P05, P07); P10, P12 (P09); P13 (P04, P09).
5. P11 (P10).
6. P15 (P06, P08, P11, P12, P14).

**Must pass:** [#30](https://github.com/ceebeelabs/postvorta/issues/30), [#31](https://github.com/ceebeelabs/postvorta/issues/31), [#32](https://github.com/ceebeelabs/postvorta/issues/32), [#33](https://github.com/ceebeelabs/postvorta/issues/33), [#35](https://github.com/ceebeelabs/postvorta/issues/35), [#36](https://github.com/ceebeelabs/postvorta/issues/36) (conditional), [#37](https://github.com/ceebeelabs/postvorta/issues/37), [#38](https://github.com/ceebeelabs/postvorta/issues/38), [#40](https://github.com/ceebeelabs/postvorta/issues/40), [#41](https://github.com/ceebeelabs/postvorta/issues/41), [#57](https://github.com/ceebeelabs/postvorta/issues/57), [#80](https://github.com/ceebeelabs/postvorta/issues/80).

### Tracking M2: crash-safe capture
**Exit test:** the core is stopped at every named crash point and restarted; reconcile matches the tables of 06; no committed frame changes; no device command is sent (P08, P16, P17, P18).

**Order:** P16 and P18 (after P08); P19 (P05, P06); P17 (P15, P16).

**Must pass:** [#51](https://github.com/ceebeelabs/postvorta/issues/51), [#52](https://github.com/ceebeelabs/postvorta/issues/52), [#53](https://github.com/ceebeelabs/postvorta/issues/53), [#55](https://github.com/ceebeelabs/postvorta/issues/55), [#78](https://github.com/ceebeelabs/postvorta/issues/78), [#79](https://github.com/ceebeelabs/postvorta/issues/79), [#81](https://github.com/ceebeelabs/postvorta/issues/81).

### Tracking M3: pointing and guiding
**Exit test:** against the fakes, a confirmed go-to to a J2000 target with a scripted pointing error centers within bounds, then guides, dithers and settles; with the mount unknown, the fakes receive no state-changing message (P25, P27, P30).

**Order:**
1. P20, P21 (after #12; can start with M1).
2. P22, P23 (P02); P26 (P02, P20); P29 (P02, P21).
3. P24 (P07, P13, P23).
4. P25 (P22, P24).
5. P27 (P25, P26).
6. P28 (P14, P27); P30 (P15, P25, P27, P29).

**Must pass:** [#34](https://github.com/ceebeelabs/postvorta/issues/34), [#39](https://github.com/ceebeelabs/postvorta/issues/39), [#54](https://github.com/ceebeelabs/postvorta/issues/54), [#58](https://github.com/ceebeelabs/postvorta/issues/58) to [#62](https://github.com/ceebeelabs/postvorta/issues/62), [#64](https://github.com/ceebeelabs/postvorta/issues/64) to [#71](https://github.com/ceebeelabs/postvorta/issues/71), [#73](https://github.com/ceebeelabs/postvorta/issues/73) to [#77](https://github.com/ceebeelabs/postvorta/issues/77), [#97](https://github.com/ceebeelabs/postvorta/issues/97).

### Tracking M4: sequence and interface
**Exit test:** the simulated night and the three fault tests pass in CI against the real binary (P42, P43).

**Order:**
1. #91 ADR (any time); P36 (P14).
2. P38 (P36); P31 (P15, P16).
3. P33 (P27, P31); P37 (P31, P36); P41 (P31).
4. P32 (P12, P28, P30, P31); P34 (#91, P33); P39 (P37).
5. P35 (P32, P33, P34); P40 (P05, P39).
6. P42 (P35, P38, P40, P41), then P43 (P18, P42).

**Must pass:** [#56](https://github.com/ceebeelabs/postvorta/issues/56), [#63](https://github.com/ceebeelabs/postvorta/issues/63), [#72](https://github.com/ceebeelabs/postvorta/issues/72), [#95](https://github.com/ceebeelabs/postvorta/issues/95), [#96](https://github.com/ceebeelabs/postvorta/issues/96), [#98](https://github.com/ceebeelabs/postvorta/issues/98), and [#156](https://github.com/ceebeelabs/postvorta/issues/156).

### Tracking M5: alpha
**Exit test:** every bench check passed, one clear night on the reference rig, and a small real dataset processed in Siril.

**Order:** P44 (P43), then P45; [#82](https://github.com/ceebeelabs/postvorta/issues/82) on that night's data.

**Must pass:** [#82](https://github.com/ceebeelabs/postvorta/issues/82), P45, [#18](https://github.com/ceebeelabs/postvorta/issues/18), [#20](https://github.com/ceebeelabs/postvorta/issues/20), [#21](https://github.com/ceebeelabs/postvorta/issues/21), [#22](https://github.com/ceebeelabs/postvorta/issues/22), [#23](https://github.com/ceebeelabs/postvorta/issues/23), and every check of M1 to M4.

**Counting** ([decision 9](#decisions)): #36 is closed as not needed if none of its triggers fails. #18 and #20 to #23 count as passed once the result is recorded, whatever it shows; a finding that does not reproduce reopens [ADR 0002](adr/0002-scope-and-positioning-of-the-alpha.md).

## Bench checks

All **not checked on hardware**. Steps and records are in the filed issues. Each of the 54 appears once, under the milestone it should pass by. On 2026-12-05 the tracker showed all of them but #156, which this does not cover, in M5 Alpha except #18 (Research); they move to the milestones below ([decision 2](#decisions)).

| By | Source | Issues | Needs code first |
| --- | --- | --- | --- |
| M1 | [01](01-indi.md#bench-checks) B1 to B4, B6 to B9, B11, B12 | #30 to #33, #35 to #38, #40, #41 | no |
| M1 | [02](02-mount.md#bench-checks) B1; [05](05-fits.md#bench-checks) 3 | #57, #80 | no |
| M2 | [06](06-session-journal.md#bench-checks) 1, 2, 5 | #51, #52, #55 | P08, P18 |
| M2 | 06 check 3; 05 checks 1, 2, 4 | #53, #78, #79, #81 | no |
| M3 | 01 B5, B10; 06 check 4 | #34, #39, #54 | no |
| M3 | 02 B2 to B6, B8, B9 | #58 to #62, #64, #65 | no |
| M3 | [03](03-guiding.md#bench-checks) G1 to G6 | #66 to #71 | no |
| M3 | [04](04-plate-solving.md#bench-checks) 1 to 5 | #73 to #77 | no |
| M3 | [07](07-architecture.md#bench-checks) A3 | #97 | no |
| M4 | 02 B7; 03 G7 | #63, #72 | no |
| M4 | 02 B10 | #156 | no |
| M4 | 06 check 6; 07 A1, A2, A4 | #56, #95, #96, #98 | P37, P39, P40, P41 |
| M5 | [00](00-prior-art.md#bench-checks); #18 | #18, #20 to #23 | no |
| M5 | 05 check 5 | #82 | all |

Run early, because their results can change a design or a default: #30, #32, #39 (device sharing), #57, #65 (cutoff lead), #72 (whether calibration can be reused, [ADR 0016](adr/0016-guiding-around-slews-and-flips.md)), #74 (exit codes) and #80 (delivered headers). A result that contradicts an ADR needs a new ADR before the affected issue is built or closed.

Not filed as a bench issue: the maintainer step with Siril's Bayer test images ([05, "Proof"](05-fits.md#proof)). It needs no hardware and is part of P19.

## Not verified

- That any issue fits its size. Sizes are estimates; no code exists. P08, P24, P33, P35 and P39 are the likeliest to need a further split.
- Issue titles, labels, milestones and the contents of #12, #18, #42, #91 and #99 were read from public tracker pages through a summarizing fetch tool, not as raw text.
- The bodies of the 54 bench issues were not re-read. Their numbering is matched to the documents by the documents' own lists and the issue titles; where a document gives no list (06, 07), by title and order.
- "Needs code first" rests on the documents' own statements and the steps they give.
- That a CI runner or a worker can obtain Siril 1.4.5 (P19).
- A suitable coordinate library (P22), and an XML crate that streams (P10).
- That 2 coders and 3 open PRs, as configured on 2026-12-05, stay so.
- Everything about equipment, macOS and tablet behavior.

## Follow-ups outside this document

- #42 and #84 appear answered by ADRs 0025 and 0024 but were open on 2026-12-05.
- #99 (document alignment), #94 and #90 (repo check), #49 and #45 (citations, upstream report) are independent of this order and block none of it.

## Decisions

The owner accepted these answers. The issues above carry them.

1. **The journal and frame commit are in M1** (P07, P08). Reconcile, quarantine and disk failures are in M2. M1 cannot honestly report a saved frame without the commit.
2. **The filed bench checks move** to the milestones in [Bench checks](#bench-checks). Each of M1 to M4 closes only when its checks pass. Code issues still proceed against the fakes; only the milestone's tracking issue waits.
3. **[#91](https://github.com/ceebeelabs/postvorta/issues/91) is narrowed** to the ADR and its bench check. Its build points move to P34.
4. **Cooling readiness.** The operator sets a target and a tolerance (default 1 °C, a choice that is not measured). Exposures wait for a settled temperature within it, for at most 15 minutes, then the sequence pauses and asks. There is no automatic warm-up. P31 records this as an ADR.
5. **Dithering.** Each plan step offers "dither every N light frames", default 1; 0 means off (P32).
6. **Entering a plan.** A simple linear form in the interface sends the whole plan in the start command, with J2000 coordinates typed in. There is no target catalog, saved plan library or plan editor (P37, P39).
7. **Darks and bias.** The sequence pauses before each block and asks the operator to confirm that the telescope or camera is covered: one confirmation per block. Nothing in the rig can establish it (P31).
8. **Cutoff lead.** `L` has no default, like `H_max`: the sequence refuses to start until the operator sets it from the [#65](https://github.com/ceebeelabs/postvorta/issues/65) timings (P14, P33).
9. **Counting checks for M5.** [#36](https://github.com/ceebeelabs/postvorta/issues/36) is closed as not needed if none of its triggers fails. [#18](https://github.com/ceebeelabs/postvorta/issues/18) and [#20](https://github.com/ceebeelabs/postvorta/issues/20) to [#23](https://github.com/ceebeelabs/postvorta/issues/23) count as passed once the result is recorded, whatever it shows. A finding that does not reproduce reopens [ADR 0002](adr/0002-scope-and-positioning-of-the-alpha.md).
