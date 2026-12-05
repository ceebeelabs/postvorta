# Prior art and the go, narrow or no-go call

All projects, versions and licenses below were checked on **2026-12-05**. This is research from documentation and source. Nothing was installed or run.

## TL;DR

**Narrow.** The alpha is justified only by trustworthy frame accounting after an interruption. It is not an Ekos replacement. See [The call](#the-call) and [ADR 0002](adr/0002-scope-and-positioning-of-the-alpha.md).

The Ekos and CCDciel save and resume findings have not been reproduced. Reproducing them with simulators is [issue #18](https://github.com/ceebeelabs/postvorta/issues/18).

Follow-ups for issue #18, in order:

1. Reproduce the Ekos and CCDciel findings.
2. As a second, separate step: reproduce the [INDIGO findings](#indigo-save-and-resume-paths) with simulators, with a failed local save and a server kill in mid-batch.

## What the existing tools do for a Mac user

| Tool | Last release | Last commit | License | Apple silicon |
| --- | --- | --- | --- | --- |
| KStars/Ekos | 3.8.6, 2026-12-01 ([download](https://kstars.kde.org/download/)) | 2026-12-04 ([`a2e1734`](https://github.com/KDE/kstars/commit/a2e17347477d1f7f1843f603e7afb283f2efe783)) | GPL, file headers read say GPL-2.0-or-later ([repository](https://github.com/KDE/kstars)) | arm64 DMG, macOS 11+ ([macOS page](https://kstars.kde.org/download/macos/)) |
| N.I.N.A. | 3.2 ([download](https://nighttime-imaging.eu/download/)) | 2026-12-05 ([repository](https://github.com/isbeorn/nina)) | MPL-2.0 ([repository](https://github.com/isbeorn/nina)) | No: Windows 10+ on x64 ([requirements](https://nighttime-imaging.eu/docs/master/site/requirements/)) |
| INDIGO framework | tag 3.0-11 (tagged commit 2026-11-11) ([downloads](https://www.indigo-astronomy.org/downloads.html)) | 2026-12-05 ([repository](https://github.com/indigo-astronomy/indigo)) | INDIGO Astronomy license 3.0 ([text](https://github.com/indigo-astronomy/indigo/blob/master/LICENSE.md)) | Builds on macOS ([README](https://github.com/indigo-astronomy/indigo)); some agents list simulator tests on macOS arm64 ([mount agent](https://github.com/indigo-astronomy/indigo/blob/master/indigo_drivers/agent_mount/README.md)) |
| INDIGO A1 (CloudMakers app) | 6.2, November 18, year not shown ([App Store](https://apps.apple.com/us/app/indigo-a1/id1617125771)) | not checked | Free with paid modules ([App Store](https://apps.apple.com/us/app/indigo-a1/id1617125771)) | macOS 14+; processor not stated |
| CCDciel | 0.9.97, 2026-07-15 ([files](https://sourceforge.net/projects/ccdciel/files/ccdciel_0.9.97/)) | 2026-11-27 ([repository](https://github.com/pchev/ccdciel)) | GPL-3.0-or-later ([source header](https://github.com/pchev/ccdciel/blob/master/src/cu_fits.pas)); the README is reported to say GPLv2 | arm64 DMG, macOS 11+ ([install](https://www.ap-i.net/ccdciel/en/documentation/installation_on_mac_os_x)) |

### KStars and Ekos

**Installation.** A DMG for [arm64 or x86_64](https://kstars.kde.org/download/macos/). Whether it is notarized, and which INDI drivers it bundles, was not confirmed.

**What it does.** A sequence queue and scheduler, resumable over several nights ([capture manual](https://kstars-docs.kde.org/en/user_manual/ekos-capture.html)). A meridian flip followed by re-alignment, guiding and capture (same page). A scheduler with weather handling and shutdown ([scheduler manual](https://kstars-docs.kde.org/en/user_manual/ekos-scheduler.html)). An [Analyze log](https://kstars-docs.kde.org/en/user_manual/ekos-analyze.html), saved to `.analyze` files, that shows captures and aborted spans.

**Headless and remote.**
- The command-line options in [`main.cpp`](https://github.com/KDE/kstars/blob/master/kstars/main.cpp) include no headless mode. Whether Ekos can run without a graphical session was not confirmed.
- It has an [MCP server](https://kstars-docs.kde.org/en/user_manual/ekos-mcp.html) that listens on 127.0.0.1 and requires a bearer token. [3.8.5](https://knro.blogspot.com/2026/) added scheduler and capture tools to it.
- StellarMate's manual describes the [EkosLive](https://stellarmate.com/help/manual/remote-control/index.html) web interface for remote control. This is a vendor page, and I did not test it.

**Restart in mid-sequence.** With "Remember Job Progress", Ekos counts images already on disk and captures the rest ([scheduler manual](https://kstars-docs.kde.org/en/user_manual/ekos-scheduler.html)). The manuals read describe no crash recovery. In the source:

1. **Direct write.** [`Camera::WriteImageFileInternal`](https://github.com/KDE/kstars/blob/a2e17347477d1f7f1843f603e7afb283f2efe783/kstars/indi/indicamera.cpp) opens the destination with `QIODevice::WriteOnly`, writes and flushes. There is no temporary file, rename or `fsync`, and an existing file of that name would be truncated.
2. **FITS write result not returned.** In the same file, `saveCurrentImage` runs the FITS write on another thread and returns `true` without reading its result.
3. **Counted before saved.** [`CameraProcess::processFITSData`](https://github.com/KDE/kstars/blob/a2e17347477d1f7f1843f603e7afb283f2efe783/kstars/ekos/capture/cameraprocess.cpp) updates the completed counters before it calls `checkSavingReceivedImage` for a normal frame.
4. **Resume matches names.** [`PlaceholderPath`](https://github.com/KDE/kstars/blob/a2e17347477d1f7f1843f603e7afb283f2efe783/kstars/ekos/capture/placeholderpath.cpp) (`getCompletedFiles`, `getCompletedFileIds`) lists the directory and matches names. It does not open files. The [scheduler](https://github.com/KDE/kstars/blob/master/kstars/ekos/scheduler/schedulerprocess.cpp) uses this count.

**Inference, not tested:** a truncated file left by a kill or a full disk would count as a completed frame, and a failed FITS write might not be reported to the capture logic.

**Left undone for the Postvorta promise.** I found no per-frame statement of "verified on disk, missing, or needs attention". The Analyze log records what happened; its documentation does not say it checks the files or survives a crash.

### N.I.N.A.

It does not serve a Mac user: it [requires Windows](https://nighttime-imaging.eu/docs/master/site/requirements/). It has an advanced sequencer with a [meridian flip trigger](https://nighttime-imaging.eu/docs/master/site/sequencer/advanced/triggers/) and manual [sequence save and load](https://nighttime-imaging.eu/docs/master/site/sequencer/advanced/advanced/). Its save and resume paths are described below. Remote control through third-party plugins appears in search results only, which is a lead, not evidence.

#### N.I.N.A.: save and resume paths

Read on 2026-12-05 at [`2d0b43c`](https://github.com/isbeorn/nina/commit/2d0b43cc9e51c83f754f5752881a2eee5b74a974) (2026-12-05, development branch). The latest GitHub release is Version-3.2, published 2025-11-27, tagged at [`2393eae`](https://github.com/isbeorn/nina/commit/2393eae581145ed5b8114bf07c48ca2580540fd5). License MPL-2.0. Source reading only.

**Counted before written.**

1. [`TakeExposure.Execute`](https://github.com/isbeorn/nina/blob/2d0b43cc9e51c83f754f5752881a2eee5b74a974/NINA.Sequencer/SequenceItem/Imaging/TakeExposure.cs) awaits the capture, starts `ProcessImageData` without awaiting it, and increments `ExposureCount`. The next exposure awaits that task, but the task ends when the frame is **queued** for saving.
2. The loop's `CompletedIterations` ([`LoopCondition`](https://github.com/isbeorn/nina/blob/2d0b43cc9e51c83f754f5752881a2eee5b74a974/NINA.Sequencer/Conditions/LoopCondition.cs)) goes up when a pass through the instructions finishes ([`SequentialStrategy`](https://github.com/isbeorn/nina/blob/2d0b43cc9e51c83f754f5752881a2eee5b74a974/NINA.Sequencer/Container/ExecutionStrategy/SequentialStrategy.cs)). It does not wait for the save.
3. [`ImageSaveController`](https://github.com/isbeorn/nina/blob/2d0b43cc9e51c83f754f5752881a2eee5b74a974/NINA/ViewModel/ImageSaveController.cs) takes frames from a bounded in-memory queue and tries `SaveToDisk` up to three times. A failure is logged and shown to the user. The development branch also raises `ImageSaveFailed`; [3.2](https://github.com/isbeorn/nina/blob/2393eae581145ed5b8114bf07c48ca2580540fd5/NINA/ViewModel/ImageSaveController.cs) does not have that event there. 3.2 also counts before the save finishes ([`TakeExposure`](https://github.com/isbeorn/nina/blob/2393eae581145ed5b8114bf07c48ca2580540fd5/NINA.Sequencer/SequenceItem/Imaging/TakeExposure.cs)).

**How a file is written.** [`BaseImageData`](https://github.com/isbeorn/nina/blob/2d0b43cc9e51c83f754f5752881a2eee5b74a974/NINA.Image/ImageData/BaseImageData.cs) picks a name that does not exist yet ([`GetUniqueFilePath`](https://github.com/isbeorn/nina/blob/2d0b43cc9e51c83f754f5752881a2eee5b74a974/NINA.Core/Utility/CoreUtil.cs)) and writes to it directly. The default FITS writer creates the final path with CFITSIO ([`CFitsioFITS`](https://github.com/isbeorn/nina/blob/2d0b43cc9e51c83f754f5752881a2eee5b74a974/NINA.Image/FileFormat/FITS/CFitsioFITS.cs)). I saw no temporary file or flush-to-disk call. (A DSLR file with a missing sensor temperature is renamed afterwards, which is not a commit step.) In `CFitsioFITS`, header and checksum write errors are only logged.

**Restart.**

- Saving a sequence is a user action in the [documentation](https://nighttime-imaging.eu/docs/master/site/sequencer/advanced/advanced/). I found no autosave in [`Sequence2VM`](https://github.com/isbeorn/nina/blob/2d0b43cc9e51c83f754f5752881a2eee5b74a974/NINA/ViewModel/Sequencer/Sequence2/Sequence2VM.cs) or [`SequenceRootContainer`](https://github.com/isbeorn/nina/blob/2d0b43cc9e51c83f754f5752881a2eee5b74a974/NINA.Sequencer/Container/SequenceRootContainer.cs). At startup, `Sequence2VM` can load a configured template or a sequence file given on the command line.
- `CompletedIterations` is serialized into the sequence file. An item's `Status` is not ([`SequenceItem`](https://github.com/isbeorn/nina/blob/2d0b43cc9e51c83f754f5752881a2eee5b74a974/NINA.Sequencer/SequenceItem/SequenceItem.cs)).

**Inferred, not tested:**

- After a crash, reloading a sequence restores the counts from its last save. Frames taken after that save would be captured again, under new names.
- Frames covered by a saved count would be skipped whether or not their files exist or are complete. This includes a frame still queued when the file was saved and then lost in a crash.
- A failed save would not lower the count. I found no sequencer code that reacts to it, but did not search the whole repository.
- With the default "continue on error" behavior, a pass containing a failed instruction would still advance the loop count.
- Frames still queued when the program exits may not be written. A code comment says they will be, but the loop shown does not clearly drain the queue.

### INDIGO-based imagers

**Installation.** The project sends Apple users to [CloudMakers](https://www.indigo-astronomy.org/downloads.html). The framework also builds from [source](https://github.com/indigo-astronomy/indigo).

**Headless and remote.** `indigo_server` runs the agents, and clients connect over the network ([README](https://github.com/indigo-astronomy/indigo)). The [Imager agent](https://github.com/indigo-astronomy/indigo/blob/master/indigo_drivers/agent_imager/README.md) runs batches with pause, abort and dither coordination. INDIGO A1 has a built-in server on macOS and is client-only on iPad ([CloudMakers](https://www.cloudmakers.eu/)). Its [App Store page](https://apps.apple.com/us/app/indigo-a1/id1617125771) says a sequence can continue if the app disconnects, and can be checked on reconnect.

**This already covers "start on the Mac, check from a tablet".**

**Restart and flip.** Save and restart behavior is described below. The sequencer script has [meridian flip handling](https://github.com/indigo-astronomy/indigo/blob/05d135b70f46ab50679ce694edf02abf28a55dc3/indigo_drivers/agent_scripting/library/Sequencer.md), which was not assessed.

#### INDIGO: save and resume paths

Read on 2026-12-05 at [`05d135b`](https://github.com/indigo-astronomy/indigo/commit/05d135b70f46ab50679ce694edf02abf28a55dc3) (2026-12-05, `master`). Latest tag 3.0-11 ([`e0280e6`](https://github.com/indigo-astronomy/indigo/commit/e0280e6506511cdf15b17d19a980bcd088d76c40), tagged commit 2026-11-11). License: [INDIGO Astronomy 3.0](https://github.com/indigo-astronomy/indigo/blob/05d135b70f46ab50679ce694edf02abf28a55dc3/LICENSE.md). Source reading only.

**Who saves.** The camera driver saves on its own host, not the imager agent ([agent README](https://github.com/indigo-astronomy/indigo/blob/05d135b70f46ab50679ce694edf02abf28a55dc3/indigo_drivers/agent_imager/README.md)). The driver's default upload mode is client only; "Save on server" and "Upload and save" are options ([`indigo_ccd_driver.c`](https://github.com/indigo-astronomy/indigo/blob/05d135b70f46ab50679ce694edf02abf28a55dc3/indigo_libs/indigo_ccd_driver.c), `indigo_ccd_attach`). The sequencer script sets "Upload and save" for batches ([`Sequencer.js`](https://github.com/indigo-astronomy/indigo/blob/05d135b70f46ab50679ce694edf02abf28a55dc3/indigo_drivers/agent_scripting/library/Sequencer.js)). Saving by client applications was not read.

**How a file is written.**

- `indigo_process_image` creates the final name, writes once and closes. [`indigo_uni_create_file`](https://github.com/indigo-astronomy/indigo/blob/05d135b70f46ab50679ce694edf02abf28a55dc3/indigo_libs/indigo_uni_io.c) opens with `O_CREAT | O_TRUNC`. There is no temporary file, rename or `fsync` in this path, although the library has helpers for sync and atomic replace. The close result is not checked. [3.0-11](https://github.com/indigo-astronomy/indigo/blob/3.0-11/indigo_libs/indigo_ccd_driver.c) also writes directly.
- A failed or short write sets `CCD_IMAGE_FILE` to Alert and removes the partial file.
- The default name template, `IMAGE_XXX`, is numbered and skips existing names. **Inferred:** a custom template with no sequence token could overwrite an existing file.

**When it is counted.**

- In [`indigo_ccd_asi.c`](https://github.com/indigo-astronomy/indigo/blob/05d135b70f46ab50679ce694edf02abf28a55dc3/indigo_drivers/ccd_asi/indigo_ccd_asi.c), `acquisition_finalizer` calls `indigo_process_image` and then `acquisition_finish`, which sets `CCD_EXPOSURE` to OK without reading `CCD_IMAGE_FILE`. Only this driver was read.
- The imager agent's [`exposure_batch`](https://github.com/indigo-astronomy/indigo/blob/05d135b70f46ab50679ce694edf02abf28a55dc3/indigo_drivers/agent_imager/indigo_agent_imager.c) judges a frame by the exposure state. Its `FRAME` statistic goes up when a frame **starts**. The agent's use of `CCD_IMAGE_FILE` that I found refreshes the file list.
- **Inferred:** a failed local save would not stop the batch or add a replacement frame. A client could still see the Alert.

**Restart.**

- **Imager agent.** The saved configuration includes the batch settings, not batch progress, and a new batch starts its frame number from zero (same file, `save_config` and `exposure_batch`). **Inferred:** starting again after a restart captures the full count.
- **Sequencer script.** [`Sequencer.js`](https://github.com/indigo-astronomy/indigo/blob/05d135b70f46ab50679ce694edf02abf28a55dc3/indigo_drivers/agent_scripting/library/Sequencer.js) treats a batch as done when the imager's process reports OK. In the part read, running state is held in memory. **Inferred:** a server restart loses the position in the sequence.
- **Scheduler agent.** This is on `master` and not in 3.0-11. Its [documentation](https://github.com/indigo-astronomy/indigo/blob/05d135b70f46ab50679ce694edf02abf28a55dc3/indigo_drivers/agent_scheduler/doc/SCHEDULER.md) says:
  - Finished tasks are not repeated.
  - A task that was running is restored for retry.
  - The scheduler starts stopped and waits for `START`.
  - A re-queued task reruns its sequence from the beginning. Frames saved by a preempted run stay on disk and are not counted.
  - A sequence that ends OK counts as a successful run, even if it ended early.

  So it records progress by **task**, not by frame.

### CCDciel

**Installation.** A DMG, with a documented `xattr -cr` step ([install](https://www.ap-i.net/ccdciel/en/documentation/installation_on_mac_os_x)). It is an INDI client on the Mac.

**What it does.** [Sequences](https://www.ap-i.net/ccdciel/en/documentation/sequence), and an [automatic meridian flip](https://www.ap-i.net/ccdciel/en/documentation/preferences) with optional pauses before and after. A pause has a timeout.

**Headless and remote.** A [JSON-RPC interface](https://www.ap-i.net/ccdciel/en/documentation/jsonrpc_reference) on port 3277 and a status page. The page read mentions no authentication or bind address. No headless mode was confirmed.

**Restart in mid-sequence.** "Record restart information" lets a sequence [resume](https://www.ap-i.net/ccdciel/en/documentation/sequence). In the source, done counts are stored in the sequence file ([`cu_targets.pas`](https://github.com/pchev/ccdciel/blob/master/src/cu_targets.pas)), and I saw no check of the image files (the file was only partly read). Images are written directly to the destination name, without a temporary file and rename ([`cu_fits.pas`](https://github.com/pchev/ccdciel/blob/master/src/cu_fits.pas)).

## What reason would an Ekos user have to try Postvorta?

**Today, none.** Postvorta has no code.

**Once the alpha exists, one:** you want to know after an interruption which planned exposures are really usable, without opening files or comparing counts by hand. Postvorta would record a frame as saved only after validating and durably committing it, never overwrite it, and reconcile its journal with the disk on restart.

**Reasons to stay with Ekos:** everything else. Postvorta's [alpha](charter.md) has no autofocus, scheduler, unattended operation, polar alignment, flats or DSLR support, and is verified on one rig. A user who has not been bitten by a miscounted or damaged frame has little reason to move.

Two limits on this claim:
- "Usable" here means complete and valid as a file. It says nothing about clouds, trailing or focus.
- The gap is small enough that Ekos could close much of it upstream.

Postvorta's rule against moving the mount from an unknown state is a design rule. I did **not** compare it with what these tools do after a restart, so it is not claimed as a difference.

## Rust crates

| Need | Candidate | Last release | License | Call |
| --- | --- | --- | --- | --- |
| INDI | [`indi`](https://crates.io/crates/indi) 5.1.1 | 2025-10-06; last repository commit 2025-10-10 ([twinkle](https://github.com/cconstantine/twinkle)) | MIT OR Apache-2.0 | **Write our own** |
| INDI | [`scopinator-indi`](https://crates.io/crates/scopinator-indi) 0.10.1 | 2026-12-04 | GPL-3.0-or-later | Cannot use |
| INDI | [`indi-client`](https://crates.io/crates/indi-client) 0.0.1 | 2021-08-19 | not checked | Do not use |
| INDIGO | [`libindigo-rs`](https://crates.io/crates/libindigo-rs) 0.3.2 | 2026-03-09 | not checked | Not assessed; the charter names an INDI server |
| PHD2 | [`phd2`](https://crates.io/crates/phd2) 0.2.2 | 2025-05-29 | MIT OR Apache-2.0 | **Write our own** |
| FITS | [`fitsio`](https://crates.io/crates/fitsio) 0.21.10 | 2026-04-20; commit 2026-11-16 | MIT/Apache-2.0, wraps the C library CFITSIO | Not preferred |
| FITS | [`fitsrs`](https://crates.io/crates/fitsrs) 0.4.1 | 2025-10-20 | Apache-2.0 OR MIT | Candidate, settled in part F |
| FITS | [`fitsio-pure`](https://crates.io/crates/fitsio-pure) 0.27.0 | 2026-11-25; first published 2026-02-15 | Apache-2.0 | Candidate, settled in part F |
| FITS | [`fitrs`](https://crates.io/crates/fitrs) 0.5.0 | 2019-10-31 | GPL-3.0 | Cannot use |
| Astrometry | [`erfars`](https://crates.io/crates/erfars) 0.2.0 | 2025-12-19 | MIT OR Apache-2.0; ERFA is [BSD-style](https://github.com/liberfa/erfa/blob/master/LICENSE) | **Use, if part C needs it** |
| Astrometry | [`erfa`](https://crates.io/crates/erfa) 0.2.1, pure Rust | 2022-11-22 | MPL-2.0 | Do not use without sign-off |
| Astrometry | [`celestial-core`](https://crates.io/crates/celestial-core) 0.3.0 | 2026-11-30; first published 2026-02-01 | MIT OR Apache-2.0 | Not assessed for accuracy |
| Alpaca (later) | [`ascom-alpaca`](https://crates.io/crates/ascom-alpaca) 1.0.0-beta.10 | 2026-01-13 | MIT OR Apache-2.0 | Re-evaluate when in scope |

"Write our own" is provisional. Parts B and D settle the protocol designs.

- **INDI.** `indi` lists `axum`, `tokio-tungstenite` (both on non-wasm targets), `ndarray`, `fitsrs` and others as [non-optional dependencies](https://crates.io/crates/indi/5.1.1/dependencies). That is a large tree for a client that needs a few properties and strict control of states. Its behavior was not tested. It remains a license-compatible reference.
- **PHD2.** In [`phd2/src/lib.rs`](https://github.com/cconstantine/twinkle/blob/master/phd2/src/lib.rs): every call has a fixed 1-second timeout, some paths panic, and requests use `write` rather than `write_all`. Its [event type](https://github.com/cconstantine/twinkle/blob/master/phd2/src/serialization.rs) has no catch-all for unknown events (the reader logs the bad message and continues). These conflict with stopping cleanly and reporting what the program said. Forking is possible; the surface Postvorta needs looks small enough to write.
- **FITS.** The `fitsrs` 0.4.1 [README](https://github.com/cds-astro/fitsrs) lists a writer as not done, and its crate description says parser. `fitsio-pure` documents [writing without C code](https://github.com/OrbitalCommons/fitsio-pure), but is young. CFITSIO has its own [permissive NASA terms](https://heasarc.gsfc.nasa.gov/docs/software/fitsio/c/f_user/node9.html), which are not on the project's pre-approved license list. Part F decides, including whether a small writer of our own is better.
- **Astrometry.** `erfars` has a [`cc` build dependency](https://crates.io/crates/erfars/0.2.0/dependencies), so expect C compilation. How it obtains the ERFA source was not confirmed.

## Licenses: reuse or talk to

| Project | License | Rule for Postvorta (MIT OR Apache-2.0) |
| --- | --- | --- |
| KStars/Ekos | [GPL](https://github.com/KDE/kstars) | Copy no code or test data. Bundled data may carry other licenses. |
| CCDciel | [GPL-3.0-or-later](https://github.com/pchev/ccdciel/blob/master/src/cu_fits.pas) | Copy no code or test data. |
| Siril | [GPL-3.0](https://gitlab.com/free-astro/siril/-/blob/master/LICENSE.md) | Separate program. Test image licensing not checked: do not copy. |
| INDI | [LGPL-2.1 and others, including GPL](https://github.com/indilib/indi) | Talk to `indiserver` over the protocol only. Do not link or copy. Latest release [v2.2.6](https://github.com/indilib/indi/releases/tag/v2.2.6), 2026-12-01. |
| N.I.N.A. | [MPL-2.0](https://github.com/isbeorn/nina) | File-level copyleft. Copy nothing without the owner's sign-off. |
| ASTAP | [MPL-2.0](https://sourceforge.net/projects/astap-program/) | Command line only. Part E settles details. Latest listed [v2026.11.29](https://www.hnsky.org/astap.htm); the Apple silicon package listed is v2026.11.12. |
| PHD2 | [BSD-3-Clause](https://github.com/OpenPHDGuiding/phd2/blob/master/LICENSE.txt) | Reuse allowed with the notice. The design still talks to it as a program. |
| INDIGO | [Two-condition, BSD-style text](https://github.com/indigo-astronomy/indigo/blob/master/LICENSE.md) | Appears compatible, but ask the owner before copying. Third-party parts inside drivers were not checked. |
| ERFA | [BSD-style](https://github.com/liberfa/erfa/blob/master/LICENSE) | May be linked, keeping the notice. |

Fixtures should be generated by Postvorta or captured by the maintainer, with identifying headers removed.

## The call

**Narrow.**

Reasons not to say **go** without qualification:
- Ekos runs on the Mac and covers far more than the alpha will.
- CCDciel also runs there, with flips, restart records and remote control.
- INDIGO A1 already offers a Mac-native session checked from another Apple device.

Reasons not to say **no-go**:
- In the Mac options whose source was read (Ekos, CCDciel and INDIGO), saving is a direct write, and no resume path found verifies file contents.
- Crash-safe capture and reconciliation are a bounded piece of work with testable behavior.

**What is narrowed:** the claim, not the charter's feature list. The alpha does not compete on features. Work that does not serve frame accounting or the supervised session around it waits.

**Reconsider if:** the findings above do not reproduce with simulators; Ekos gains validated, atomic saving and verified resume; or INDIGO is shown to reconcile frames after a restart.

> **Follow-up reading (issue #28).** The INDIGO and N.I.N.A. save and resume paths do not change [ADR 0002](adr/0002-scope-and-positioning-of-the-alpha.md). Both write frames to their final names. N.I.N.A. counts a frame before its file is written, and the INDIGO imager agent advances without consulting the save result. I found no reconciliation of planned frames with files after a restart. Some behavior is stronger than a bare direct write: N.I.N.A. avoids existing names and reports save failures, INDIGO removes a partial file after a reported write error, and INDIGO's scheduler keeps task state and starts stopped. None of these shows which planned exposures are usable. This is source reading, partly inferred, and not reproduced.

## Bench checks

None has been run. These use real equipment. Keep serial numbers, coordinates and names out of the records. For any check with the mount powered, stay beside it with its power switch in reach, choose a target far from the meridian and from any collision position, and stop if it moves unexpectedly.

### Proposed issue: "Bench: Ekos runs the reference rig on an Apple silicon Mac" (`bench`)

**Equipment:** Mac laptop, ASI1600MM Pro, filter wheel; mount and ASI120MM in the last step.

**Steps:**
1. Install the arm64 KStars DMG from the official page.
2. Start an Ekos profile for camera and wheel. Capture three short frames through one filter.
3. Add the mount and guide camera and connect them, without slewing.

**Record:** KStars and macOS versions; any Gatekeeper prompt or workaround; driver names and versions; which devices connected; whether the frames open in Siril.

### Proposed issue: "Bench: what Ekos keeps and recaptures after an interrupted sequence" (`bench`)

**Equipment:** Mac, ASI1600MM Pro; mount powered and tracking for step 5 only.

**Steps:**
1. Queue ten frames with "Remember Job Progress" on, run by the scheduler or Capture as you normally would.
2. Force-quit KStars as a download finishes. List every file with its size and try to open each.
3. Restart and resume. Record the count shown and what gets captured.
4. Repeat, unplugging the camera USB cable during an exposure and then during a download.
5. Repeat step 2 with the mount tracking, and record any mount command or motion on restart.
6. Replace one completed file with a truncated copy (keep the original elsewhere) and resume.

**Record:** planned, shown and usable frame counts; sizes of partial files; messages; mount behavior.

### Proposed issue: "Bench: what CCDciel keeps and recaptures after an interrupted sequence" (`bench`)

**Equipment:** Mac, ASI1600MM Pro.

**Steps:** Enable "Record restart information", then repeat steps 1 to 4 and 6 above.

**Record:** the same counts, sizes and messages.

### Proposed issue: "Bench: INDIGO A1 after disconnect, quit and restart" (`bench`)

**Equipment:** Mac, ASI1600MM Pro, a second Apple device as client. Needs the imaging module or its trial.

**Steps:**
1. Run a ten-frame sequence and disconnect and reconnect the client.
2. Force-quit the server app in mid-sequence, restart it, and see whether it resumes.
3. Unplug the camera USB cable during a download.

**Record:** app version; planned, shown and usable counts; whether anything resumed or repeated without confirmation; whether a flip option exists in the interface.

### Proposed issue: "Bench: what INDIGO keeps and recaptures after a failed save or a server restart" (`bench`)

This extends the INDIGO A1 check above. No mount is needed; leave it disconnected.

**Equipment:** Mac, ASI1600MM Pro, an INDIGO server with the imager agent. A small disposable volume for the image directory.

**Steps:**
1. Set "Upload and save" and run a ten-frame batch.
2. Fill the disposable volume so a later save fails. Run the batch again.
3. Kill the server during a download. List the files and sizes and try to open each.
4. Restart the server. Record what resumes by itself, then start the batch again.
5. Run the same through the sequencer, and through the scheduler if the version has it.

**Record:** server and app versions; upload mode and name template; planned, shown and usable counts; `CCD_IMAGE_FILE` and batch states and messages; partial files; anything repeated without confirmation.

## Not verified

- **No program was run.** The save and resume findings are source reading only.
- **How the source was read.** Through a web fetch tool that extracts from pages. Large files were only partly read, and line numbers are not available. Links to `master` may move. The same applies to the INDIGO and N.I.N.A. readings: findings are cited by function, without line numbers.
- **Ekos.** Handling elsewhere of partial files, free-space checks or write errors; behavior of the scheduler's recount after a failed save; saving by the INDI driver in Remote or Both upload modes; running without a graphical session; EkosLive offline setup and account needs; mount behavior after a restart; notarization and bundled drivers on macOS.
- **N.I.N.A.** Not run. The legacy sequencer's progress saving. The default save queue size. Whether CFITSIO syncs on close. Whether any code outside the files read reacts to a save failure or autosaves a sequence. Whether loading a file resets loop counts somewhere not read. Resume in 3.2 beyond the capture and save paths.
- **INDIGO.** Not run. Camera drivers other than ASI. Saving by clients, including INDIGO A1, and which INDIGO version it contains. The end of `Sequencer.js`. Much of the scheduler's code and documentation. Meridian flip behavior. INDIGO A1's source availability, processor support and release year.
- **CCDciel.** Any file check in the unread part of the source; headless operation; which address the remote interface listens on.
- **Crates.** None was built or tested. Last commit dates were checked only for `twinkle` and `rust-fitsio`. Licenses marked "not checked" were not read. Transitive dependency licenses were not checked.
- **Other projects.** This covers the tools the charter names. It is not a survey of all Mac capture software.
