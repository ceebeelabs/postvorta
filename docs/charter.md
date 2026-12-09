# Postvorta charter

What Postvorta is for, the rules it never breaks, what the alpha covers, and
the research that comes before any code. The work is planned as GitHub issues
sized for parallel workers and built with Daedalus, a GitHub-first
orchestrator for coding agents.

## Goal

A deep-sky imaging session controller for the Mac: a headless Rust core that
runs the session, and a browser interface served by that core, usable from the
Mac or a tablet on the same network.

Postvorta does not write device drivers, a guider or a plate solver. It talks
to programs that already do those jobs well:

- an [INDI](https://www.indilib.org/) server, for the camera, filter wheel and
  mount;
- [PHD2](https://openphdguiding.org/), for guiding and dithering;
- [ASTAP](https://www.hnsky.org/astap.htm), for plate solving.

## The promise

**Start a sequence on the Mac, check it from a tablet, and after an
interruption see exactly which exposures are usable and what needs your
attention.**

This sentence is the alpha's acceptance test. A feature that does not serve it
waits.

## The rules

These hold in every change, and a change that breaks one is not merged.

1. **Never move the mount from an unknown state.** After a restart, a lost
   connection, or a motion command whose outcome is unclear, Postvorta stops
   and asks the operator. It does not slew, sync, park, flip or change
   tracking until the operator confirms.
2. **One component starts a meridian flip.** Only the core's flip step does,
   and in the alpha only after the operator confirms it.
3. **Frames on disk are the truth.** Every planned frame has a stable ID. A
   frame is written to a temporary file, validated and durably committed
   before anything records it as saved. On restart the core reconciles the
   files with its journal and shows which frames survived. A committed frame
   is never overwritten or deleted.
4. **Capture never waits for the interface.** A slow, closed or disconnected
   browser never delays a file write, a device command or a sequence step.
5. **Stop instead of guessing.** If Postvorta cannot tell which camera is
   which, what side of the pier the mount is on, or whether a step finished,
   it stops and says so. It reports what a device reports, including
   "unknown" and "busy", and never invents a value.
6. **Never guess in the work either.** A decision rests on something
   verified: the code, a test, a primary source, or a check on real hardware.
   A simulator or a fake shows that the code and its assumptions agree; it
   does not show how real hardware behaves.
7. **Closed to the network by default.** The core listens on the loopback
   address only. Access from another device is switched on by the operator
   and needs a token.

## The alpha

The alpha is a **supervised** capture tool. The operator is present for the
whole session.

In scope:

- A camera with cooling, a filter wheel and an equatorial mount, through an
  INDI server on the same Mac.
- Go to a target: slew, plate solve, correct, and repeat until centered, with
  a bounded number of attempts that stops if the error grows.
- Guiding, dithering and settling through PHD2, which owns the guide camera.
- A linear sequence: frame type (light, dark or bias), target, filter,
  exposure and count, with dithering and an operator-confirmed meridian flip.
  Postvorta does not start an exposure it cannot finish before the flip is
  due.
- FITS output, for mono and one-shot-color cameras, full frame and unbinned,
  with headers that Siril groups and calibrates correctly.
- A browser interface: start a session, see which frame was saved, see why
  the sequence paused, reconnect from another device without repeating a
  command, and a reduced, stretched preview of the last frame.
- A simulated night in CI, and tests that deliberately lose the guider during
  settling, fill the disk during a write, and restart the core during a flip.

Out of scope for the alpha:

- Unattended operation: automatic flips, automatic motion after a crash, and
  weather or safety monitoring.
- Autofocus and focuser control.
- ASCOM Alpaca, native camera SDKs and DSLRs.
- Nested or conditional sequences, flats and polar alignment.
- XISF output, GPU processing and a plugin system.
- Region of interest and binning.

## Known limitations

The alpha states these plainly in the README and in the interface.

- **Supervised only.** If the Mac sleeps, loses power or crashes, Postvorta
  cannot act. Nothing was found in the firmware or driver that stops the mount
  when the computer is gone, pending
  [bench check B3](02-mount.md#b3-bench-what-happens-when-the-computer-is-gone),
  so assume nothing does. The driver's horizon limits work only while the
  driver runs and are not protection.
- **A laptop must stay open and on mains power.** Postvorta asks macOS to stay
  awake during a session and while its tracking cutoff can still act, but
  closing the lid still puts the Mac to sleep.
- **Verified with Siril only.** Headers use the common keywords PixInsight
  users report WBPP reading. They are not tested with WBPP and not checked
  against its documentation.
- **Verified on one rig.** The hardware table lists only equipment someone has
  run on real hardware. Passing against a simulator does not count.
- **Cameras that cannot be told apart.** If two connected cameras give no
  stable way to tell which is which, Postvorta stops instead of choosing. Two
  connected cameras of the same model are unsupported, even when their serial
  numbers differ ([ADR 0004](adr/0004-device-identity-and-roles.md)).

## The reference rig

The alpha is checked on real hardware against this equipment:

| Role | Equipment |
| --- | --- |
| Mount | Sky-Watcher EQ6-R Pro, connected by its USB port |
| Imaging camera | ZWO ASI1600MM Pro (mono, cooled) |
| Guide camera | ZWO ASI120MM (mono), on a guide scope |
| Filter wheel | one, model to be recorded in the bench checks |
| Color camera | one ZWO camera, model to be recorded in the bench checks |
| Computer | a Mac laptop with Apple silicon |

## Research phase

**This phase is complete.** Its documents, ADRs and backlog are in the
repository, its bench checks are filed as issues, and implementation began
with M1.

No implementation until this phase is done. Each part below ends in a
document in `docs/`. Each document ends in the ADRs (see
[docs/adr/](adr/README.md)) for the decisions it makes, and in a list of
**bench checks**: the claims only real hardware can confirm, written as steps
the maintainer can run.

### A. Prior art: `docs/00-prior-art.md`

- What do KStars and Ekos, N.I.N.A., INDIGO-based imagers and CCDciel already
  do for a Mac user, and what does each leave undone? Ekos already runs on the
  Mac and coordinates flips, alignment and guiding: say plainly what reason an
  Ekos user would have to try Postvorta.
- Existing Rust crates for the INDI protocol, FITS, astrometry (ERFA or SOFA
  bindings) and the PHD2 event server: maintenance, license, and whether to
  use, fork or write each.
- End with a go, narrow or no-go call, with reasons.

### B. INDI on macOS: `docs/01-indi.md`

- How an INDI server and the drivers for the reference rig are installed and
  run on macOS with Apple silicon today, and from which source. Which of
  those drivers are known to work there, and which are not.
- Known problems with the reference rig on macOS, checked against primary
  sources: the mount's USB serial connection, and the connection history of
  the ASI120MM's USB 2 and USB 3 variants.
- The protocol as Postvorta needs it: device and property messages, states
  (idle, ok, busy, alert), and how image data is delivered. What a frame from
  a 16-megapixel camera costs in memory and time, and whether it can be read
  as a stream.
- Device identity: what the ZWO driver exposes that tells two cameras apart,
  and whether it survives a restart, a different USB port and a reconnect.
  How PHD2 and the INDI server avoid opening the same camera.
- The fallback if INDI cannot run reliably on the Mac: an INDI server on a
  small computer at the mount. Say where each cable ends, how guide pulses
  reach the mount, where PHD2 runs, and where full frames are written.

### C. Mount control: `docs/02-mount.md`

- What the EQMod driver reports and accepts for the EQ6-R Pro: pier side,
  tracking state, limits, parking, and how reliable pier-side reporting is.
- What keeps the mount from tracking into the pier or tripod when the
  computer is gone, if anything does.
- The meridian flip: what triggers it, how the time before a flip is
  budgeted against exposure length, and how success is confirmed (pier side,
  not only a plate solve).
- Centering: the coordinate frames of the target, the solver's answer and the
  mount's commands (J2000 and the current epoch). Sync against correcting by
  an offset without sync: what each changes in the mount's own state, and
  which is the default.
- What the core does on restart to learn the mount's state, and which states
  it must treat as unknown.

### D. Guiding: `docs/03-guiding.md`

- PHD2's event server: the messages for connecting equipment, starting
  guiding, dithering and settling, and the events that report a lost star or
  a lost connection.
- Equipment profiles and camera selection, so that PHD2 opens only the guide
  camera.
- How guiding is paused and resumed around a slew and a flip.

### E. Plate solving: `docs/04-plate-solving.md`

- ASTAP's command line: inputs, outputs, exit codes and time limits.
- Its star databases: which suits which field of view, their size, how they
  are installed, and how Postvorta checks at startup that a usable one is
  present.
- ASTAP's license and what it allows, given that Postvorta only runs it as a
  separate program.

### F. FITS output: `docs/05-fits.md`

- The headers Siril and PixInsight's WBPP read to group and calibrate frames
  (frame type, filter, exposure, gain, offset, temperature, binning), and the
  exact keywords and values each expects.
- Row order and the Bayer pattern and offsets for one-shot-color data, and
  how to prove them with Siril's own test images.
- What must never be written without the operator choosing to: site
  coordinates and device serial numbers.
- Which FITS library to use, and its license.

### G. Crash-safe sessions: `docs/06-session-journal.md`

- The frame commit: temporary file, validation, durable rename, then the
  journal entry. What macOS guarantees about each step.
- The journal: what is recorded, in what form, and how restart reconciles it
  with the files on disk. The table of crash points, each with what the
  operator sees afterward.
- Which steps may be repeated after a crash (an exposure) and which may not
  without confirmation (a slew, a dither, a flip).
- Commands from the interface that are safe to send twice.

### H. Architecture: `docs/07-architecture.md`

- The crate layout. A starting point: one crate per outside protocol (INDI,
  PHD2), a core crate (session, sequence, journal, FITS writing) and the
  binary that serves the API and the interface.
- The device interfaces, kept as small as the reference rig allows: camera,
  filter wheel and mount.
- The API between the core and the interface, and the first way a preview
  reaches the browser.
- The interface's stack, and what it adds to the build.
- The fakes: an INDI server and a PHD2 server inside the repository that
  tests run against on the loopback address, each on a free port chosen at
  start. What the simulated night in CI runs against.
- How macOS is asked to stay awake during a session.

### Backlog: `docs/08-backlog.md`

A seed backlog of issues for milestones M1 to M5, each with a title, a short
description, "Done when" points tied to tests, what it depends on and a size
(S, M or L). The fakes and the frame commit come first, so that the rest can
be built in parallel.

## Bench checks

A worker cannot reach a mount or a camera. Anything only real hardware can
confirm is an issue for the maintainer, labeled `bench`, with the steps to
run and what to record. A claim about hardware is "not checked" until its
bench check has passed, and the alpha is not declared until all of them have.

## Milestones

| Milestone | Outcome |
| --- | --- |
| M0 Foundation | The decision records, the Cargo workspace and CI. |
| Research | The documents above, their ADRs and the backlog. |
| M1 Devices | An INDI client and its fake; camera, wheel and mount; frame IDs, the journal and the frame commit; one exposure saved. |
| M2 Crash-safe capture | Reconcile, quarantine and disk failures; tests that stop the core on both sides of the commit. |
| M3 Pointing and guiding | Solve, center, guide and dither. |
| M4 Sequence and interface | The linear sequence, the confirmed flip, the browser interface with reconnect. |
| M5 Alpha | Every bench check passed, one clear night on the reference rig, and a small real dataset processed in Siril. |

## Constraints

- Rust for the core. macOS on Apple silicon is the first platform; CI may
  also run on Linux.
- No GPL code is linked and no vendor SDK is included. INDI drivers, PHD2 and
  ASTAP stay separate programs that Postvorta talks to.
- License: MIT OR Apache-2.0. Any code or test data taken from other projects
  must have a compatible license.
- No device serial numbers, observing-site coordinates or personal details in
  the repository, its fixtures or its logs.

## Done when (research phase)

- The prior-art call is made and justified with links.
- Parts B to G each have a document with its decisions as ADRs and its bench
  checks filed as issues.
- The architecture document names the crates, the interfaces and the fakes.
- The backlog is ready to file as GitHub issues as written.
