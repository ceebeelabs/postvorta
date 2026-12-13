# Crash-safe sessions and the session journal

Charter section G. Sources checked 2026-12-05. Nothing in this document has been run or checked on hardware.

## TL;DR

A frame is **saved** only when the journal holds `frame_saved`, and that record is written only after the file and its name have been synced. Every device command is preceded by a durable intent record. An intent with no outcome means **unknown**, and the core stops there.

## The frame commit

### What macOS and Rust guarantee

| Fact | Source |
| --- | --- |
| `fsync` moves data from the host to the drive. The drive may still hold it or reorder it, and a power loss or OS crash can leave some or none of it. | [fsync(2)](https://developer.apple.com/library/archive/documentation/System/Conceptual/ManPages_iPhoneOS/man2/fsync.2.html) |
| `F_FULLFSYNC` also asks the drive to flush all buffered data. Data previously `fsync`'d on that device is persisted when it returns. It is implemented on HFS, FAT, UDF and APFS. It "may take quite a while", and some drives have ignored it. | [xnu fcntl.2](https://raw.githubusercontent.com/apple-oss-distributions/xnu/main/bsd/man/man2/fcntl.2), `F_FULLFSYNC` |
| `F_BARRIERFSYNC` orders writes but does not make them durable. | same page, `F_BARRIERFSYNC` |
| On Apple targets, Rust's `File::sync_all` and `sync_data` both call `fcntl(F_FULLFSYNC)`, with no fallback. | [std `sys/fs/unix.rs`, 1.100.0](https://raw.githubusercontent.com/rust-lang/rust/1.100.0/library/std/src/sys/fs/unix.rs), `os_fsync`, `os_datasync` |
| Dropping a `File` ignores close errors. | [std `File`](https://doc.rust-lang.org/std/fs/struct.File.html) |
| `rename` leaves an instance of the new name even if the system crashes midway. | [xnu rename.2](https://raw.githubusercontent.com/apple-oss-distributions/xnu/main/bsd/man/man2/rename.2) |
| `std::fs::rename` **replaces** an existing target. | [std `fs::rename`](https://doc.rust-lang.org/std/fs/fn.rename.html) |
| `renameatx_np` with `RENAME_EXCL` fails with `EEXIST` instead of replacing, and with `ENOTSUP` where the file system lacks support. | [rename.2](https://raw.githubusercontent.com/apple-oss-distributions/xnu/main/bsd/man/man2/rename.2) |
| `rustix` 1.1.6 `renameat_with(NOREPLACE)` maps to `RENAME_EXCL` on Apple and also exists on Linux. | [types.rs](https://raw.githubusercontent.com/bytecodealliance/rustix/v1.1.6/src/backend/libc/fs/types.rs), [at.rs](https://raw.githubusercontent.com/bytecodealliance/rustix/main/src/fs/at.rs) (`main`) |
| The kernel's `F_FULLFSYNC` path does not itself reject a directory descriptor. It passes it to the file system, whose handling is not shown there. | [xnu kern_descrip.c](https://raw.githubusercontent.com/apple-oss-distributions/xnu/main/bsd/kern/kern_descrip.c), `sys_fcntl_nocancel` |

On directory durability, an Apple support engineer [answered on the developer forums](https://developer.apple.com/forums/thread/849633) (October 2026) that `F_FULLFSYNC` is the call to use, that on Apple's own storage "all data should be fully committed" when it returns, and that no strong promise can be made about drive hardware. This is a forum answer, not documentation, and it does not say which descriptor to call it on. We treat it as a lead. Syncing the directory is our conservative choice, not a documented guarantee.

### The protocol

Frame IDs are assigned when the sequence is planned and never reused. Each try at a planned frame has an attempt number. The temporary file is `<frame-id>.a<attempt>.part` and the final file is `<frame-id>.fits`, both in the frame's destination folder below the session directory ([docs/05-fits.md](05-fits.md#6-file-names-and-folders)), so the rename stays within one directory.

1. Check free space (see "Full disk"). Append `step_intent` (exposure, frame ID, attempt) and sync. Then send the exposure.
2. As the image arrives, decode the BLOB incrementally ([ADR 0005](adr/0005-stream-image-data.md), amended by [ADR 0019](adr/0019-core-builds-fits-files.md)). Hold the delivered header in memory only; no byte of it is written to disk. Check it and build the new header ([docs/05-fits.md](05-fits.md#rebuilding-the-header-while-the-image-streams-in)). Then prepare the destination folder (see "Folders") and create the temporary file with [`create_new`](https://doc.rust-lang.org/std/fs/struct.File.html).
3. Write the new header, then the data bytes as they arrive. Go on only if the element closes, the decoded length of the delivered file equals the BLOB's `size` attribute ([INDI protocol 1.7](https://docs.indilib.org/protocol/INDI.pdf), `oneBLOB`; for compressed formats `size` is the uncompressed length), and that length is the delivered header blocks plus the data array rounded up to the next multiple of 2880. A shorter delivery fails even if it matches `size`, and so does a longer one: the alpha accepts a single uncompressed primary array and nothing after it. A file from a transfer that fails is kept, unverified, and the journal gets `frame_not_saved`. Otherwise fill in `DATASUM` and call `sync_all`. The length and CRC32 in the steps below are those of the finished new file.
4. Validate: reopen and read back. Length and CRC32 match what was meant to be written. The header parses and ends with `END`. Dimensions and pixel type match the request. The data is complete: a header is followed by its data array, and each fills whole 2880-byte blocks ([FITS primer](https://fits.gsfc.nasa.gov/fits_primer.html)). The array holds `|BITPIX| / 8 × NAXIS1 × … × NAXISn` bytes, so the file length must equal the header blocks plus that number rounded up to the next multiple of 2880.
5. Append `commit_intent` (frame ID, attempt, both paths relative to the session directory, length, CRC32) and sync.
6. `renameat_with(NOREPLACE)`. Any error stops the sequence. There is no fallback to a replacing rename.
7. Open the destination folder and call `sync_all`. An error stops the sequence.
8. Append `frame_saved` and sync. Only now is the frame reported as saved.

The read-back in step 4 may be served from the operating system's cache. It checks what the kernel holds, not what is on the medium.

Any sync error stops the session. The core never retries a failed sync and then assumes the data is safe.

When a session starts or an existing one is opened, the core runs the same operations on a probe file (create, sync, no-replace rename, directory sync). If any fails, the session does not start or open, with the same message, and nothing in it is changed. The probe is in the data root and runs before the session folder is made. It creates `.probe-<session-id>.part`, renames it to `.probe-<session-id>` and removes it, never replacing or removing a file it did not create. A failure to remove it refuses the session too. A refused probe tries to remove its own file, and the message names the file if it stays. A stop during the probe, when a session starts or is opened, can leave that file; nothing removes it later, and the next open is refused until the operator removes it. APFS is the only supported file system. The probe cannot detect every unsuitable volume, so do not put a session directory on a network volume or in a cloud-synced folder.

### Folders

This subsection and the next follow [ADR 0021](adr/0021-frame-file-names.md), which amends [ADR 0006](adr/0006-frame-commit-protocol.md).

The first time a run uses a destination folder, and before any file is created in it, the core creates the missing levels one at a time and calls `sync_all` on the parent of every level, from the destination up to the data root, which the operator chose and which already exists. This includes the session directory's entry in the data root. Levels that already exist are synced too, because an earlier run may have stopped between creating a folder and syncing it. Any error stops the sequence. Reconcile applies the same rule before it finishes a commit.

### Quarantined frames

When a check on the delivered header fails but the pixels can be read, the core writes the rebuilt file to `quarantine/<frame-id>.a<attempt>.part`, preparing the folder as above. If the transfer passes the checks in step 3, it syncs the file, renames it without replacing to `<frame-id>.a<attempt>.fits`, and syncs `quarantine/`. It then appends `frame_not_saved` with the path and the failed checks, and stops the sequence. A quarantined file never gets `commit_intent` or `frame_saved`. The array's size is written as delivered, since the file cannot be described without it, even where it differs from the request; that is a failed check all the same. `after_quarantine_rename` is the stop after the rename and before the folder sync. If the transfer fails or the later steps fail before `frame_not_saved` is written, the record's reason gives both causes: what cut the quarantine short and the checks the delivered header failed.

### Cost per frame

A 16-megapixel frame at 16 bits is about 32 MB. Each frame costs one file write, one read-back, one rename and **five** full syncs (exposure intent, file, commit intent, directory, saved record), plus the folder syncs the first time a run uses a folder. Apple gives no figure for `F_FULLFSYNC`, and [SQLite's documentation](https://www.sqlite.org/atomiccommit.html) (section 9.2) calls it "profoundly slow" and says it slows other disk I/O; that text may predate current hardware. The time is **unmeasured** (bench check 1). The core records each step's duration in the journal.

The commit runs in the core, off the async executor's threads, and never waits for a client.

## The journal

### Form

One file per session, `journal.jsonl`, only appended to. Each line is:

```text
<CRC32 of the JSON bytes, 8 hex digits> <one JSON object>\n
```

JSON is written without raw newlines, one value per line, as in [JSON Lines](https://jsonlines.org/) (the CRC prefix means the file is not strictly JSON Lines). Every object has `v` (format version), `seq` (contiguous from 1), `at` (UTC), `run` (core run ID) and `type`.

| Type | Content |
| --- | --- |
| `session_started` | the plan, with every frame ID |
| `run_started` | a core start that opened this session |
| `step_intent` | step ID, kind, parameters, command ID if any. The `exposure` of a light has `pier_side`, `west` or `east`, where the mount reported a settled side as the frame was prepared ([ADR 0057](adr/0057-record-the-pier-side-with-each-light.md)) |
| `step_outcome` | step ID, `done`, `failed` or `unknown`, and what the device reported |
| `commit_intent` | frame ID, attempt, relative paths, length, CRC32, durations; `stop_during_exposure` when Stop was pressed on a light of a session with a mount before this record was written, which marks the frame for the operator's attention |
| `frame_saved` | frame ID, attempt, `recovered` flag, durations |
| `frame_not_saved` | frame ID, attempt, reason, relative path of any file kept |
| `operator_resolved` | step ID, the operator's decision, command ID |
| `session_ended` | reason |
| `finding_accepted` | frame ID, attempt, the finding, the operator's decision, command ID ([Accepting a finding](#accepting-a-finding)) |
| `image_not_kept` | reason, relative path of any file kept; for an image no exposure waited for that could not be kept whole, or at all ([Reconciling on restart](#reconciling-on-restart)). It names no frame. |
| `guiding_interrupted` | frame ID, attempt, reason, `pauses` flag: the guider was lost or the mount stopped tracking during that exposure (`pauses` true), or a guide star was lost for a short time (false). Its `at` is when the watch noticed the loss, not when the record was written, so it can be earlier than the `at` of the record before it; `seq` is still the order of writing. It says nothing about whether the frame was saved, and reconcile does not read it ([guiding](03-guiding.md#the-sequence)). |
| `sequence_paused` | reason: why the sequence paused ([The sequence's records](#the-sequences-records)) |
| `cover_confirmed` | the plan's block, counted from 1, and `on` or `off`: the operator's word on whether the telescope or camera is covered; the command ID that gave it, if the record is of format version 8 or later |
| `target_centered` | the target's name and J2000 position, and the mount's reported position in the epoch of date when the centering ended: what a restart may take as the target of the meridian flip once the operator confirms the mount ([ADR 0054](adr/0054-flip-after-a-restart-from-the-journals-centered-target.md)). A later `goto`, `flip`, `tracking_on`, `tracking_off` or `stop` step withdraws it |
| `operator_answered` | the prompt's kind, the command ID, the readings the core held when it accepted the answer ([Readings with an answer](#readings-with-an-answer)), and what the operator chose with it, where the prompt takes a choice |
| `lights_skipped` | the IDs of the frames, and the command ID: the operator's word that these lights are not to be taken, which is why the sequence then open took none of them. Opening the session again brings them back, and nothing is decided from it ([ADR 0067](adr/0067-record-skipped-lights-in-the-journal.md)). Reconcile gives the frames named, and opening the session says how many of them are planned again ([ADR 0070](adr/0070-tell-the-operator-of-skipped-lights-planned-again.md)) |

The `step_intent` kinds are `connect`, `disconnect`, `cooler`, `filter`, `exposure`, `goto`, `flip`, `tracking_on`, `tracking_off`, `guide`, `dither`, `guide_stop` and `stop`. A cutoff adds `reason: "cutoff"`. A meridian flip is one `flip` step; its centering go-tos are separate `goto` steps. `connect` names the device's role. `disconnect` names `camera` or `filter_wheel`, never the mount, whose disconnect would stop both axes ([ADR 0004](adr/0004-device-identity-and-roles.md) disconnects a device whose serial does not match).

The journal records no site coordinates and no device serial numbers. A new journal file is synced, and then its directory. A lock file held with [`File::try_lock`](https://doc.rust-lang.org/std/fs/struct.File.html) (stable since Rust 1.89) stops a second core from using the same data: it is `postvorta.lock` in the data root, so one writer at a time uses a data root. A line's `v` is the lowest format version that has its content: 14 for an `operator_answered` with a `choice`, 13 for any other `operator_answered` with a reading `not_read_on_this_connection`, 12 for a `lights_skipped`, 11 for any other `operator_answered`, 10 for an `exposure` with `pier_side`, 9 for a `target_centered`, 8 for a `cover_confirmed` with a `command_id`, 7 for a `commit_intent` with `stop_during_exposure`, 6 for `sequence_paused` and `cover_confirmed` without a `command_id`, 5 for `guiding_interrupted`, 4 for `image_not_kept`, 3 for `finding_accepted`, 2 for a `disconnect` step, 1 for everything else, so one journal can hold all of them and an older reader refuses exactly what it does not know. The field names are those in `crates/store/src/journal/record.rs`; its reader refuses a field it does not know, and content under a version older than the one that added it.

### The sequence's records

Every pause of the sequence is submitted as `sequence_paused`. The sequence does not wait for it, so a disk that stalls does not hide the pause, and a pause that cannot be written still pauses; a stop of the core right after a pause can lose it. A cover confirmation is different: it counts only once its record is synced.

Reconcile gives the latest `sequence_paused`, with its time, and what the records settle about the cover. Neither stops the session. The time is shown because the record is the last pause, not necessarily how the last run ended: a run that finished or was cut short writes none.

| Records | Cover |
| --- | --- |
| the latest `cover_confirmed` is `on` | on |
| the latest is `off`, with no dark or bias exposure intent after it | off |
| no `cover_confirmed` (every journal before format version 6), or a dark or bias exposure intent after an `off` | not known |

A resumed sequence takes a light only with the cover off; on or not known, it asks the operator. So the first light after a restart is asked about unless the journal says the cover is off. A dark or bias block asks for the cover again after any restart.

The reason of a pause is what the operator is told, with some things left out, since the journal holds no site coordinates, device serial numbers or personal details: the target's hour angle and the time left before the tracking cutoff (either one, beside the record's time, gives the longitude), the name of a device that appeared or went (it is the driver's own text), and the text from outside described below. A go-to refused during centering and the outcome of an exposure withdrawn for a device change leave the same out. So does the last check of a dark or a bias before it is sent: where it does not fit before the cutoff, the time left is left out of the step's outcome and of the pause that follows.

What a running sequence says of a frame that is not saved comes from the records it has written, in the words reconcile uses. After a restart reconcile also looks at the files, and may say more.

### Readings with an answer

When the core accepts the operator's answer to a prompt, it appends `operator_answered` with the readings it held then: those its last published state was written from, not read anew, and not what a browser rendered, which the core cannot know. Nothing is decided from the record. An answer to `calibration_side` whose save was given up is recorded if the save succeeds while its session is still open, with `at` the time of the answer; after the session is closed it is not recorded, and the operator is told ([ADR 0096](adr/0096-record-the-calibration-checks-answer-when-a-given-up-save-succeeds.md), proposed). Reconcile lists these records, and opening a session again says the latest in a message ([ADR 0064](adr/0064-record-the-readings-with-each-operator-answer.md)). The interface lists every one of the open session ([ADR 0075](adr/0075-list-every-recorded-answer-of-the-open-session.md)).

Where the operator chose something with the answer, the record has it in `choice` ([ADR 0079](adr/0079-record-the-choice-made-with-an-operators-answer.md)), since format version 14. It is one of these, and absent for every other prompt:

| Prompt | `choice` |
| --- | --- |
| `target` | `expected_pier_side`: `west` or `east`, the side shown, or, where none could be predicted, the side the operator named |
| `retake` | `retake_frame`: the ID of the frame to be taken again |
| `cutoff_limit` | `cutoff_limits`: `h_max_seconds` and `h_end_seconds`, the approved times past the meridian, as configured |

The interface's list and the message on opening a session again show it in words.

Each reading keeps its state: `settled` with `property` (`idle` or `ok`) and `value`, `busy` or `alert` with `last` where there is one, or `unknown` with `why`. `sync_delta` never has `last`, which would hold the names the driver gives its numbers.

`why` is `never_reported`, `deleted`, `stale`, `unreadable`, `connection_lost` or, since format version 13, `not_read_on_this_connection`. The last is what the state says of a claim's connection to PHD2 that has not read it yet, where the reading would otherwise be `never_reported`, and the record then has the same word ([ADR 0076](adr/0076-record-that-phd2-was-not-read-on-this-connection.md)). Only `state` and `equipment` of `guider` have it. PHD2 as read to decide on an unknown step has been read, and never has it.

| Member of `readings` | Readings | Absent where |
| --- | --- | --- |
| `mount` | `connection`, `tracking`, `park`, `pier_side`, `sync_points`, `sync_delta` (numbers only) | no mount is configured |
| `camera` | `connection`, `cooler`, `temperature_celsius`, `exposure_seconds` | never |
| `filter_wheel` | `connection`, `slot` | the configuration says there is none |
| `guider` | `state`, `equipment` of PHD2 | PHD2 is neither claimed nor read |

No name, profile or other text of a device is kept, and neither is the mount's position, the sidereal time or an hour angle. So the record holds no serial number and no site coordinate.

The mount's position is not recorded. With the record's time and a known pose, a right ascension can give the site's longitude and a declination its latitude, and journals are attached to public bug reports ([ADR 0068](adr/0068-record-no-mount-position-with-an-operators-answer.md)). A record written before that decision can hold `position` (`ra_hours`, `dec_degrees`, of date): it is still read and shown, and stays in its journal.

Every prompt's answer has the record where there is a session's journal. An answer made with no session (a claim's `cutoff_limit`, `mount_state` and `cutoff_stand_down`) goes to the run's answer log instead ([ADR 0080](adr/0080-record-answers-made-with-no-session.md), below). The record is written only for an answer that is taken: one refused as stale writes nothing. It is submitted before a flip, and for the other prompts once the answer has been taken, and nothing waits for the write. So a stop of the core right after an answer can lose it. A failed append is told to the operator, and like any failed append it ends the journal's writing; the frame commit is not changed by it, and no committed frame is.

### Answers made with no session

A claim made with no session ([ADR 0053](adr/0053-confirm-the-mount-with-no-session.md)) has no journal, so its answers go to a log of the core run: `<data root>/answers/<time>-<run>.jsonl`. `<time>` is that of the first answer, as `YYYYMMDDTHHMMSSmmmZ`, and `<run>` the core's run ID. The file is made with the first such answer, so a run with none leaves no file. It is outside the session folders, and the list of sessions ignores the folder.

- **Lines.** The journal's own (checksum, `v`, `seq` from 1, `at`, `run`, the record), all of version 15, and the only record is `operator_answered`, with the readings and `choice` as above. A session's journal refuses version 15, and the log refuses every other version and record. An older core cannot read the files.
- **For bug reports only.** Reconcile, a session opened again, the interface's list and the page do not read them, and nothing is decided from them.
- **No wait.** The write is submitted and not awaited. A failure is told to the operator, ends the log's writing and delays neither the answer, the cutoff nor Stop.
- **Retention.** At start the core keeps the files of the 30 most recent runs, by the time in their names, and removes the older ones. It removes nothing but regular files of that form, and never one of its own run.
- **Before sharing.** Read a file before attaching it to a report. It holds the readings the core had (the mount's pier side, its tracking and park state, counts, the camera's temperature) and the time of each answer. It holds no serial number, name, coordinate or mount position, but nothing checks the file against your own concern.

### Text from outside the journal

Text received from PHD2, the plate solver or an INDI driver is shown to the operator and not written to the journal: nothing verifies that it never names a serial number or a person. No part of it is kept for diagnosis, not even a path cut down to its file name. The record has Postvorta's own words for what failed, with `(left out of the journal)` where the text was. This holds for every record with free text (`step_outcome`, `frame_not_saved`, `image_not_kept`, `guiding_interrupted`, `sequence_paused`, `session_ended`).

| Left out | Where it can come up |
| --- | --- |
| PHD2's error messages, and the reasons of a failed settle or calibration | guiding, dithering, stopping and connecting |
| Profile and equipment names that PHD2 reports, and the configured names compared with them | the profile and equipment checks |
| The solver's stderr, its `ERROR=` and `PLTSOLVD` values | a failed solve |
| The solver's configured program, database and scratch paths, the path of the file given to it, and a configured database name | a solve that is unavailable or failed |
| The parser's message about an unreadable calibration record, which can quote PHD2's text | the offer to recalibrate |
| Device names and the names of the sync delta's members, from INDI | a device that appeared or went, and the driver's sync data |
| Target and filter names quoted by a folder naming error | an exposure refused because its folder cannot be named |

The code marks such text where it enters a message (`live_only` in `crates/model/src/outside.rs`), and the journal's writer replaces what is marked. The writer cannot recognize text that was not marked, so a new source of outside text has to mark it.

Two things from outside do reach the journal. A filter's name, as the wheel's driver reports it, is part of the frame's folder and so of the paths in `commit_intent`, `frame_not_saved` and the reasons that name a file; reconcile needs those paths. Numbers read from a device, such as a temperature or a sync delta, are recorded as numbers. The error text of the operating system and of the connections (a read or a write that failed) is also recorded; it is not from PHD2, the solver or a driver. Journals written before this rule keep what they hold, since the journal is only appended to.

### Torn and damaged records

A line is valid if it ends in `\n`, its CRC matches, it parses, and `seq` follows the previous line.

- **Torn append:** every earlier line is valid, and the bytes after the last `\n` are an unfinished record: they hold no zero byte, and they are not a whole record (a CRC that matches its JSON) missing only its newline. The core copies them to `journal.torn-<n>`, syncs the copy, truncates to the last valid record, syncs, and tells the operator.
- **Anything else that is invalid:** damage. This includes a final line that ends in `\n` but fails its CRC or does not parse, a whole record without its newline, zero bytes at the end, an invalid line with valid records after it, and a `seq` gap. Any of these could be a synced intent whose command was sent. The core changes nothing, shows the problem and the files, refuses to continue that session and sends no device command for it.
- **An unknown `v` or `type`:** refuse the session.

A torn append never authorized anything, because the core acts only after the sync of the intent succeeds. This assumes that bytes whose sync succeeded are not later changed or cut off. The rules above refuse the signs of damage they can see, but cannot detect every violation of that assumption: a journal cut exactly after an earlier record looks complete.

CRC32 detects accidental damage only, not tampering.

### Why not a database

| Option | Checked 2026-12-05 (latest release; last commit not checked) | Verdict |
| --- | --- | --- |
| Append-only file, [`crc32fast`](https://crates.io/crates/crc32fast) 1.5.6 (2026-11-24, MIT OR Apache-2.0) and [`serde_json`](https://crates.io/crates/serde_json) 1.0.154 (2026-10-11, MIT OR Apache-2.0) | | **Chosen.** Few records, no queries, readable with a text editor, exact-byte fixtures. We own the torn-tail rules. |
| SQLite through [`rusqlite`](https://crates.io/crates/rusqlite) 0.43.0 (2026-11-15, MIT) | The `bundled` feature builds SQLite 3.54.1 ([README](https://github.com/rusqlite/rusqlite)); SQLite is [public domain](https://www.sqlite.org/copyright.html) | Mature. On macOS [`fullfsync` is off by default](https://www.sqlite.org/pragma.html#pragma_fullfsync), and WAL needs `synchronous=FULL` to be [durable](https://www.sqlite.org/pragma.html#pragma_synchronous). Public domain is not on this project's license list, and it adds C code. |
| [`redb`](https://github.com/cberner/redb) 5.0.1 (2026-12-02, MIT OR Apache-2.0) | README: "crash-safe by default", stable file format | Pure Rust, but a binary format the operator cannot read, for a need that is only appending. Its sync behavior on macOS was not checked. |

## Reconciling on restart

The core reads the journal and lists the session directory, its frame folders (`<target>/<filter>/lights/`, `dark_…/darks/`, `bias_…/biases/`), `quarantine/` and `unclaimed/`, and applies this table. Other folders, such as those a processing program adds, are not scanned. It sends **no device command**. Reconciling can be repeated safely if the core stops during it.

| Crash point | On disk | Journal says | Core does | Operator sees |
| --- | --- | --- | --- | --- |
| 1. Before the exposure ends | nothing for this attempt | exposure intent, no outcome | records the outcome as `unknown` | "Frame not saved: interrupted." The camera's reported state, including busy. |
| 2. During download | nothing, or an incomplete `.part` | same as 1 | no file: as 1. A file: as 3a | With no file, 1 and 2 cannot be told apart, and the message does not claim to. With a file, as 3a. |
| 3a. While writing, syncing or validating the temporary file | `.part`, possibly incomplete | exposure intent, no `commit_intent` | keeps the file; `frame_not_saved` | "Unverified file kept. Frame not saved." |
| 3b. After `commit_intent`, before rename | `.part` | `commit_intent` | if length and CRC match: steps 6 to 8 with `recovered` | "Saved (recovered)." On a mismatch, as 3a. |
| 4. After rename, before `frame_saved` | final file (or, after power loss, possibly still `.part`) | `commit_intent` | if the final file matches: steps 7 and 8. If only `.part` exists: as 3b. | "Saved (recovered)." |
| 4t. Torn `frame_saved` | final file | torn append after `commit_intent` | repairs the tail, then as 4 | "Saved (recovered)", and a note about the journal. |
| 3q. While writing a quarantined file, before `frame_not_saved` | `.part` or `.fits` under `quarantine/` | exposure intent, no outcome | keeps the file; `frame_not_saved` | "Quarantined file kept. Frame not saved." |
| 5. After `frame_saved` | final file | saved | checks that the file exists with the recorded length | "Saved." |

States that no single crash should produce. In each the core changes no frame file and stops for the operator:

| Finding | Operator sees |
| --- | --- |
| `frame_saved`, but the file is missing or its length differs | "A saved frame is missing or changed." It is not retaken unless the operator asks. |
| `commit_intent`, but neither file | "Frame lost after validation." This points to a file system or hardware fault, or manual deletion. |
| A final file in a frame folder or the session directory with no `commit_intent`, or a file that does not match it | "Unexplained file." It is listed and left alone. |

An image that arrives with no open exposure intent in the current run (for example, from an exposure started before the restart) is never assigned a frame ID. It is written under `unclaimed/`, with its header rebuilt in the same way from the delivered values that pass their checks and no frame ID, target or other value from a request, and shown as such. It replaces no existing file. The file is written like a quarantined one (temporary file, sync, rename that replaces nothing, folder sync) as `unclaimed/image-<n>.fits`, with the first `n` for which neither that name nor `image-<n>.part` exists, and it never gets a `commit_intent` or a `frame_saved`. Without readable pixels nothing is written. The header has the delivered values that can be read, the core's own `SWCREATE` and `PVSESSN`, and no `PVFRAME`, filter, target or set temperature. An image that cannot be kept whole or at all (a failed delivery, a failed sync, or a keeper that cannot give a sink because the session's frames have stopped) is journaled as `image_not_kept`, with the path of any file kept, and reported to the operator: it is never dropped silently. A file under `unclaimed/` has no frame to name, so the operator's acceptance of a finding does not cover it. Reconcile lists every file under `unclaimed/` and says for each whether the journal knows it: an `image_not_kept` record names it as the file kept of an image that could not be kept whole (the report gives that record's reason), or no record names it. The core writes no record for an image it kept whole, by decision ([ADR 0058](adr/0058-no-journal-record-for-a-whole-unclaimed-image.md)): it renames an image to `.fits` only once the data is complete and synced, so a `.fits` file with "no record" is a whole image or a file that came some other way, and a `.part` file with "no record" is one the core did not finish keeping (it stopped, or the journal could not take the record) or a file that came some other way. The journal cannot say which. No decision record exists for an unclaimed file, and none is needed: it is not a finding, it stops nothing, no frame's state depends on it, and the core never moves, replaces or removes it, so a decision would change nothing the core does. The operator keeps it, or moves it away themselves. When the image that could not be kept also had header values that failed their checks, the `image_not_kept` reason and the notice name both causes, as a cut-short quarantine's do. The notices of images that were not kept come in the order of their `image_not_kept` records, also when several deliveries end at once.

Each time a session on disk is opened, the operator is told how many `.fits` files with no record are under `unclaimed/`, in one message that says none counts as a saved frame. Every other file there is named with what the journal says of it, every file under `quarantine/` is named, and the reason for the last pause is said after them, so that these messages cannot push it out.

The core should not count on receiving the old image at all. In the [INDI protocol](https://docs.indilib.org/protocol/INDI.pdf), `enableBLOB` is `Never` on every new connection, a BLOB definition carries no value, and servers may drop BLOBs. What the real server and driver do is bench check 3.

If the camera reports busy after a restart, the core starts no exposure. The operator may wait, or abort it. An exposure reading in alert, or unknown, blocks it too: only a settled one does not ([ADR 0028](adr/0028-device-interfaces-and-readings.md)).

Reconcile also gives each light exposure the journal intends, in order, with the side recorded with it. After a restart the side of a target is the one with its latest light; if that one has none, no side is known for the target ([ADR 0057](adr/0057-record-the-pier-side-with-each-light.md)). It stops nothing.

Reconcile also reads the `PVFRAME` card of each final file it lists. If it is missing or names another frame than the file name does, the file is listed as a name disagreement ([docs/05-fits.md](05-fits.md), section 6). This is only a note: it stops nothing, and no file is renamed or removed because of it. A header with no readable `PVFRAME` (no such card, a value with no closing quote, an `END` before it, or a file that is not FITS) counts as one that names no frame. Files under `quarantine/` and `unclaimed/` are not checked: a quarantined file's name has an attempt suffix, and an unclaimed file has no frame ID in its name or its header.

With any finding of the second table that the operator has not accepted, reconcile changes no frame file at all: a commit it would otherwise finish waits, verified, until the finding is gone or accepted.

### Accepting a finding

The operator can accept a finding about an attempt that has a `commit_intent` or a `frame_saved`. The core appends `finding_accepted` and syncs it. The record names the frame ID and attempt, the finding (`saved_missing_or_changed`, `lost_after_validation` or `unexplained_file`) and what the operator says:

| Finding | State of the files | Decision |
| --- | --- | --- |
| `saved_missing_or_changed` | no file | `frame_gone`: "this frame is gone" |
| `saved_missing_or_changed` | a file of another length | `not_the_frame`: "this file is not the frame" |
| `lost_after_validation` | neither file | `frame_gone` |
| `unexplained_file` | the final file does not match the `commit_intent` | `not_the_frame` |

- A decision that does not match a finding reconcile has open is refused and nothing is recorded. This includes a finding already accepted.
- The decision deletes, replaces and renames nothing. The record is all it writes; the next reconcile finishes the commits that were waiting, and until then the session stays stopped for them.
- Reconcile still lists an accepted finding, as accepted, and it no longer stops the session. The attempt is not counted as saved.
- A decision holds only while the files are as it said. Any other state is judged afresh: a file of another length that appears where a saved frame was accepted as gone is an open finding, to be answered on its own. If the attempt's own file is back and matches, reconcile finishes the commit as in the first table, and the earlier decision no longer counts.
- An `unexplained_file` may leave the attempt's verified `.part` beside the other file. Accepting it keeps both. If the operator moves the other file away, before or after accepting, reconcile finishes the commit from the `.part`.
- Once a later attempt at the same frame has a `commit_intent`, the final name is that attempt's. The accepted finding stays listed as recorded, and the file at the name is not judged against the earlier attempt.
- A file that no `commit_intent` names belongs to no attempt and cannot be accepted. The operator moves it away.

A stop before the record is synced leaves the finding open (a partial record is a torn append). A stop after it leaves the finding accepted.

## Repeating steps and unknown outcomes

[INDI "does not have the notion of query and response"](https://docs.indilib.org/protocol/INDI.pdf), so after a reconnect the core cannot ask whether a particular command was carried out. [PHD2's event server](https://github.com/OpenPHDGuiding/phd2/wiki/EventMonitoring) reports the end of a dither as a `SettleDone` event; I found no documented way to learn the result of one that ended while disconnected.

**The rule:** write and sync `step_intent` before sending a command. If that fails, do not send it. A step with no `done` outcome is unknown. At restart the core appends `step_outcome: unknown`. A timeout, a lost connection or a device error on a motion command is also unknown for gating purposes. For `guide` and `dither`, [ADR 0038](adr/0038-failed-guiding-keeps-mount-known.md) applies instead: the failure pauses the sequence and does not by itself make the mount unknown.

| Step | After a crash or unknown outcome |
| --- | --- |
| Read device properties and state; connect the core's own socket to the INDI server or PHD2 | Core may do it |
| Plate solve an existing file | Core may repeat it |
| Exposure | May be repeated, as a new attempt, once the operator resumes the sequence. No separate prompt per frame. |
| Slew, sync, park, unpark, tracking change | Confirmation required |
| Meridian flip | Confirmation required, through the core's flip step only |
| Dither; guiding start, stop or resume | Confirmation required. A dither is a [random relative shift](https://github.com/OpenPHDGuiding/phd2/wiki/EventMonitoring), so repeating it moves again. |
| Filter change | Confirmation required |
| Device connect or disconnect through a driver, cooler changes, **and anything not listed** | Confirmation required |

A confirmation never replays the old message. The core first reads the current state and shows it. The operator then chooses to treat the step as done, issue it again (a new step ID) or stop. If the state needed to decide (such as pier side) is not reported, the core stays stopped.

**Exception:** an operator's stop or abort command is sent even if the journal cannot be written. A full disk must not block a stop. The automatic tracking cutoff's two commands, PHD2 `stop_capture` and tracking off, are also sent if their `step_intent` cannot be written or the write has not finished in 2 seconds ([ADR 0024](adr/0024-cutoff-without-a-journal-record.md)). A cutoff that outlives its session has no journal and sends them without a record ([ADR 0047](adr/0047-tracking-cutoff-outlives-the-session.md)).

### What stops the capture path

The core's capture of a light frame checks the camera's and the wheel's reports, the wheel's position among them, and the free space before it sends anything; a refusal there sends nothing and may be asked again. Once a command may have been sent, a step that does not end `done`, any frame that is not saved, or a journal that cannot be written stops the path: it sends neither the camera nor the wheel anything more, and keeps the reason in memory (a sequence that then pauses [records it](#the-sequences-records), if the journal can still be written).

A session is opened with reconcile. It stays closed on any finding of the second table above, and while a step other than an exposure has an unknown outcome that the operator has not resolved. The message says which step, what was asked and what is not known.

### Resolving an unknown step

The operator can decide on any step that has `step_outcome: unknown`. The core appends `operator_resolved` with `decision: "reissue"` ("treated as not done") and the command ID, and syncs it. It is a version 1 record: the type and the decision exist in version 1, so no newer reader is needed.

- The decision writes the record and nothing else. It reaches no device, so it moves no mount and sends nothing.
- An exposure is then repeated as a new attempt, as in the table above, with no prompt of its own.
- A filter move is not assumed done or undone. The capture path reads the wheel's position again and selects the slot again before the next exposure, and stops if the wheel does not report it.
- Any other step (a go-to, flip, tracking change, guiding, dither, connect, cooler, stop) is resolved only with the device's state as read now, which the caller got and showed to the operator before they decided (ADR 0008, ADR 0010). Without it the decision is refused, nothing is recorded and the step stays unknown. The state shown is not part of this record, which is a version 1 line; the readings the core held are in the `operator_answered` record that follows ([Readings with an answer](#readings-with-an-answer)).
- The old command is never replayed, and deciding sends no device command. It does not make the mount known: the gate starts unknown on every start and holds until the operator confirms the mount's state (ADR 0010).
- A step that is not unknown, or is already resolved, is refused and nothing is recorded.
- On every later start reconcile replays the record: the step is no longer listed and no longer stops the session. Only `reissue` counts; a `done` or `stop` decision in a journal does not resolve a step.

An image that no exposure waits for is not kept yet.

## Full disk

- [`write`](https://raw.githubusercontent.com/apple-oss-distributions/xnu/main/bsd/man/man2/write.2) fails with `ENOSPC`, or `EDQUOT` for a quota. Rust reports [`StorageFull` (1.83) and `QuotaExceeded` (1.85)](https://doc.rust-lang.org/std/io/enum.ErrorKind.html).
- `rename` also lists [`ENOSPC`](https://raw.githubusercontent.com/apple-oss-distributions/xnu/main/bsd/man/man2/rename.2). [`close`](https://raw.githubusercontent.com/apple-oss-distributions/xnu/main/bsd/man/man2/close.2) can report an earlier write's I/O error, and Rust ignores it on drop, so every written file is synced explicitly.
- Whether APFS can report a full volume only at sync time is not verified. The core therefore treats an error at **any** step as a failed commit.

**Before an exposure:** the core does not start it unless the volume reports room for three frames plus 1 GiB. This is a policy margin, not a measured limit, and it is advisory because other programs share the disk.

- A frame is counted as its 16-bit data rounded up to whole 2880-byte blocks, plus two header blocks, the most the writer holds.
- The figure is `f_bavail × f_bsize` from `statfs` on the session directory, through `rustix` 1.1.6 (`fs::statfs`, checked in the crate's source). macOS's `statvfs` counts blocks in 32 bits (`fsblkcnt_t` in the SDK's `sys/_types.h`), so it is not used there. Other systems, where only tests run, use `statvfs`.
- If the call fails, the block size is zero, a value is -1 (macOS's mark for a field it has no value for, `statfs(2)`) or the product overflows, the free space is not established and the exposure is refused.
- A refusal does not stop the session: the operator can free space and try again.

**When a file operation or the journal fails:** the frame is not saved, and the session's frames stop: no further exposure is accepted and nothing under way is saved. Nothing is retried. This covers every I/O error of the commit except a name that is already taken, which refuses that attempt without replacing the file.

**What is removed:** only a temporary file that this attempt has just created and then failed to write or sync, which was never committed. The removal is not itself synced, so after a power loss the file could be back, and reconcile keeps it as unverified. A `.part` file found at restart is never removed.

**What is kept:** every other file. That includes the `.part` of a failed or short transfer; of a read-back that failed or differed; of an attempt cut off by another attempt's failure; and a verified `.part` whose `commit_intent` was written, or may have been (its append or sync failed), which is left for reconcile.

**What the operator is told:** the failed operation and the system's error, and one of: the partial file's name and that it was removed; the name of the file kept; or, if removal failed, that the file stays and why. `frame_not_saved` records the same, with the path of a kept file. After `commit_intent` was submitted no `frame_not_saved` is added. The probe file above is the only other file the core removes.

**When the journal append fails:** truncate back to the last good length. If that also fails, the next start applies the rules in "Torn and damaged records". Either way the session stops, and the interface reports the error from memory. If the disk is too full to record the failure, the dangling intent leads to "unknown" at restart.

What is left behind: all committed frames, the journal up to its last synced record, and at most one uncommitted `.part` file for the failed attempt.

## Commands that are safe to send twice

Every state-changing request from the interface carries:

- `command_id`: made once per operator action and reused on retries.
- `run_id`: the core run the client is looking at. The core makes a new one at each start.
- `prompt_id`, for confirmations: names the specific question being answered. It is answered at most once.

| Case | Core response |
| --- | --- |
| New `command_id`, current `run_id` | Act, and remember the ID and result for the rest of the run |
| Same ID, same content, finished | Return the stored result; do nothing |
| Same ID, still running | "In progress"; do nothing |
| Same ID, different content | Refuse |
| Old `run_id` | Refuse: "the core restarted; check the current state" |
| `prompt_id` already answered or withdrawn (for example by a second device) | Refuse |

The duplicate-key handling follows the [IETF Idempotency-Key draft](https://datatracker.ietf.org/doc/draft-ietf-httpapi-idempotency-key-header/) (version 09, a draft and not a standard), sections 2.6 and 2.7: 409 while in progress, 422 for a different payload. The run ID means the ID table need not survive a restart. Stop and abort commands are accepted regardless of `run_id` and `prompt_id`: they only reduce activity.

In the code, a `command_id` is 1 to 64 letters, digits, `-` or `_`, and the content compared is the whole request, whatever the order of its members. A request that is not a command, or that found no room to wait for the core, did nothing and is not remembered.

The browser must make IDs with `crypto.getRandomValues`. [`crypto.randomUUID`](https://developer.mozilla.org/en-US/docs/Web/API/Crypto/randomUUID) is limited to secure contexts, and a tablet reaching the Mac over plain HTTP is not expected to be one, while [`getRandomValues`](https://developer.mozilla.org/en-US/docs/Web/API/Crypto/getRandomValues) works in insecure contexts. A command ID is not an access token.

## How tests stop the core on each side of the commit

**Named crash points:** `before_exposure_intent`, `after_exposure_intent`, `after_filter_intent`, `after_goto_intent`, `after_dither_intent` (after that step's intent is synced, before anything is sent for it), `during_download`, `mid_temp_write`, `after_temp_sync`, `after_folder_create`, `after_quarantine_rename`, `after_unclaimed_rename` (an unclaimed image has its final name, and its folder is not yet synced), `after_commit_intent`, `after_rename`, `after_dir_sync`, `mid_saved_append`, `after_saved`, `before_acceptance`, `after_acceptance` (the last two are on each side of `finding_accepted`), `after_flip_intent` (after the flip's intent is synced, before the go-to) and `during_flip` (while the flip's slew runs). A stop at either leaves the mount unknown on restart; one go-to is sent only after the operator confirms.

1. **Process death.** A test starts the core as a child, with a test-only build feature that calls [`std::process::abort`](https://doc.rust-lang.org/std/process/fn.abort.html) at a named point (no destructors or Rust buffers run). Then it restarts the core and checks the reconcile table. [`Child::kill`](https://doc.rust-lang.org/std/process/struct.Child.html) (SIGKILL on Unix) covers an external kill. The release build does not contain the hook.
2. **Injected errors.** File operations go through a small trait, so a test can return `StorageFull` or a sync error at each step.
3. **Torn and damaged bytes.** Cut a journal fixture at every byte of its last record: each unfinished record is repaired, and the cut that removes only the newline is refused. A wrong CRC on a final, newline-terminated dither intent, trailing zeros and damage in the middle are each refused, with the file unchanged and no message sent to the fake PHD2 or INDI server.
4. **Short data.** A FITS payload one 2880-byte data block short, with a BLOB `size` that matches it, gets no `commit_intent` and is not reported saved. The complete payload is saved.
5. **Never overwrite.** With the final name already present, the commit fails and the old bytes are unchanged.
6. **Header privacy.** The input header carries invented site keywords. Stop the core inside the header and inside the data: no file under the data root contains them.
7. **Retry.** After a stop during download, the next attempt saves the frame and the earlier `.part` is unchanged.
8. **Folders and quarantine.** Stop at `after_folder_create` and at `after_quarantine_rename`, restart and check the table. An injected folder sync error leaves nothing reported as saved.
9. **Motion safety.** With a dangling intent for each confirmation-required step, restart against the fake INDI and PHD2 servers and assert they receive **no** state-changing message. With a confirmation, assert exactly one. A confirmation with an old `run_id` produces none.

A process kill leaves the operating system's cache intact. **These tests cannot show power-loss safety** and say nothing about whether a sync call was needed or honored.

## Bench checks

| # | Claim to confirm |
| --- | --- |
| 1 | The commit's time per frame on the reference Mac |
| 2 | A full APFS volume surfaces as an error and leaves the state described |
| 3 | What the camera, server and driver do when the client dies mid-exposure or mid-download |
| 4 | What the mount, filter wheel and PHD2 report to a client that reconnects mid-action |
| 5 | Saved frames survive a forced power-off (a smoke test only) |
| 6 | The tablet's browser can make command IDs over plain HTTP |

Each check is to be filed as an issue labeled `bench`, with these steps.

Checks 1, 2 and 5 can use the commit harness. It talks to no device: it commits synthetic frames in a loop, as one new session in a directory that must exist, through the same probe, journal and frame commit as the core. It records an exposure intent for each frame, and the journal holds the step durations (`durations_ms`) of `commit_intent` and `frame_saved`; the journal's own appends are not timed. It stops at the first failure, prints it and exits with a nonzero status.

```sh
cargo run --release -p postvorta-store --bin commit-harness -- \
  <directory> --count 100 --width 4656 --height 3520 [--no-preflight]
```

`--no-preflight` disables the free-space preflight, and the session's plan records that it did.

### 1. Time per frame of the frame commit

Needs the frame commit code.

- **Equipment:** the reference Mac laptop on mains power; the volume intended for sessions.
- **Steps:** commit 100 frames of the ASI1600MM Pro's size (from the harness; confirm the width and height against the camera) to the internal disk. Repeat on any external APFS drive you would use.
- **Record:** Mac model, macOS version, drive type; median and maximum time for each step from the journal; whether the start-up probe passed.

### 2. Full APFS volume during a commit

Needs the frame commit code. No astronomy equipment.

- **Steps:** create and mount a small APFS disk image (about 200 MB; check the options in `man hdiutil`). Run the harness on it with `--no-preflight`. Fill it (a) before an exposure: fill the volume with another file, then start the harness; and (b) while a frame is being written: ask for more frames than fit.
- **Record:** which call returned the error, the error code, the files left, the last journal record, the message shown, and the reconcile result after freeing space and restarting.

### 3. Client dies during an exposure or download

- **Equipment:** reference Mac, ASI1600MM Pro, INDI server and ZWO driver.
- **Steps:** start a 120 s exposure from a client with BLOBs enabled. Kill the client at 30 s. Reconnect, read `CCD_EXPOSURE` (for example with `indi_getprop`), then enable BLOBs and wait past the end. Repeat, killing the client as the image starts to arrive. Repeat with no reconnect until after the exposure ends.
- **Record:** driver and server versions; the property's state and value after reconnect; whether any image arrives; whether the server or driver logs errors or stops; whether the next exposure works without restarting anything. Also whether a received image is a single uncompressed primary array of the length the frame commit requires.

### 4. Reconnect during a slew, filter change and dither

- **Equipment:** EQ6-R Pro, filter wheel, ASI120MM with PHD2, reference Mac.
- **Safety:** attended, a short slew far from any limit or collision, with the mount's power switch in reach.
- **Steps:** during a slew, kill the client and reconnect. Do the same during a filter change and during a PHD2 dither's settling.
- **Record:** whether each action continued; the states and values reported on reconnect (coordinates, track state, pier side, filter slot); the events PHD2 sends on reconnect; anything reported as unknown or stale.

### 5. Forced power-off smoke test

Needs the frame commit code.

- **Steps:** with nothing else open, run the harness with a count that will not finish (or a fake-camera capture loop), then force the Mac off by holding the power button. Restart and reconcile. Repeat 10 times. If an external APFS drive is used for sessions, repeat by unplugging it.
- **Record:** the last frame reported as saved before each stop; whether every saved frame exists with a matching CRC; every reconcile finding; any torn or damaged journal tail.
- **Note:** passing does not prove power-loss safety. A battery-powered Mac's forced shutdown may not cut power to the drive the way a failure would.

### 6. Command IDs from the tablet over plain HTTP

Needs the API and the interface.

- **Equipment:** reference Mac and the tablet, wider access switched on.
- **Steps:** start a session from the tablet. Turn its network off while sending a command, turn it on and let it retry. Restart the core and retry a confirmation left open on the tablet.
- **Record:** browser and version; that IDs were created; that the command ran once; that the stale confirmation was refused.

## Not verified

- Any formal Apple statement that syncing a directory makes a rename durable. Only the forum answer above.
- Whether `sync_all` on a directory makes anything durable on APFS. The store's tests ran it and the no-replace rename on APFS and both succeeded, which says nothing about durability.
- That the open-source xnu `main` man pages match the installed macOS.
- That any drive honors `F_FULLFSYNC`.
- A second forum thread on directory-entry durability ([857061](https://developer.apple.com/forums/thread/857061)) could not be read (HTTP 429). Nothing rests on it.
- When APFS reports a full volume, and how its free-space figure treats shared containers and purgeable space.
- Whether `statfs`'s free-space figure reflects a quota.
- The `serde` crate's current version and license; check them in the PR that adds it.
- Behavior of any specific INDI server or driver on disconnect, including `UPLOAD_MODE` ([listed property](https://docs.indilib.org/drivers/standard-properties/)).
- Whether connecting a mount driver itself changes tracking or park state (part C).
- Network, cloud-synced and non-APFS volumes.
- Whether the camera's driver delivers a single uncompressed primary array with nothing after it (bench check 3).
- What a journal tail looks like after a power loss. A tail the rules call damage stops the session even if it was only a torn append.

## Decisions

- [ADR 0006: Frame commit protocol](adr/0006-frame-commit-protocol.md)
- [ADR 0007: Append-only session journal](adr/0007-append-only-session-journal.md)
- [ADR 0008: Steps needing confirmation after a crash](adr/0008-steps-needing-confirmation-after-a-crash.md)
- [ADR 0009: Command identity](adr/0009-command-identity.md)
- Amendments from part F: [ADR 0019](adr/0019-core-builds-fits-files.md) (header rebuilt while streaming) and [ADR 0021](adr/0021-frame-file-names.md) (folders, temporary names and recovery)
