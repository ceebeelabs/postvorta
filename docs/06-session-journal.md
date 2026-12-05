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

Frame IDs are assigned when the sequence is planned and never reused. Each try at a planned frame has an attempt number. The temporary file is `<frame-id>.a<attempt>.part` and the final file is `<frame-id>.fits`, both in the session directory, so the rename stays within one directory. (Whether a user-facing name should differ is for part F.)

1. Check free space (see "Full disk"). Append `step_intent` (exposure, frame ID, attempt) and sync. Then send the exposure.
2. Receive the image. Check that the decoded length equals the BLOB's `size` attribute ([INDI protocol 1.7](https://docs.indilib.org/protocol/INDI.pdf), `oneBLOB`; for compressed formats `size` is the uncompressed length).
3. Create the temporary file with [`create_new`](https://doc.rust-lang.org/std/fs/struct.File.html), write it, call `sync_all`.
4. Validate: reopen and read back. Length and CRC32 match what was meant to be written. The header parses and ends with `END`. The file is a multiple of 2880 bytes ([FITS primer](https://fits.gsfc.nasa.gov/fits_primer.html)). Dimensions and pixel type match the request.
5. Append `commit_intent` (frame ID, attempt, both names, length, CRC32) and sync.
6. `renameat_with(NOREPLACE)`. Any error stops the sequence. There is no fallback to a replacing rename.
7. Open the session directory and call `sync_all`. An error stops the sequence.
8. Append `frame_saved` and sync. Only now is the frame reported as saved.

The read-back in step 4 may be served from the operating system's cache. It checks what the kernel holds, not what is on the medium.

Any sync error stops the session. The core never retries a failed sync and then assumes the data is safe.

At session start the core runs the same operations on a probe file (create, sync, no-replace rename, directory sync). If any fails, the session does not start. APFS is the only supported file system. The probe cannot detect every unsuitable volume, so do not put a session directory on a network volume or in a cloud-synced folder.

### Cost per frame

A 16-megapixel frame at 16 bits is about 32 MB. Each frame costs one file write, one read-back, one rename and **five** full syncs (exposure intent, file, commit intent, directory, saved record). Apple gives no figure for `F_FULLFSYNC`, and [SQLite's documentation](https://www.sqlite.org/atomiccommit.html) (section 9.2) calls it "profoundly slow" and says it slows other disk I/O; that text may predate current hardware. The time is **unmeasured** (bench check 1). The core records each step's duration in the journal.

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
| `step_intent` | step ID, kind, parameters, command ID if any |
| `step_outcome` | step ID, `done`, `failed` or `unknown`, and what the device reported |
| `commit_intent` | frame ID, attempt, names, length, CRC32, durations |
| `frame_saved` | frame ID, attempt, `recovered` flag, durations |
| `frame_not_saved` | frame ID, attempt, reason |
| `operator_resolved` | step ID, the operator's decision, command ID |
| `session_ended` | reason |

The journal records no site coordinates and no device serial numbers. A new journal file is synced, and then its directory. A lock file held with [`File::try_lock`](https://doc.rust-lang.org/std/fs/struct.File.html) (stable since Rust 1.89) stops a second core from using the same data.

### Torn and damaged records

A line is valid if it ends in `\n`, its CRC matches, it parses, and `seq` follows the previous line.

- **Invalid bytes at the end, with no valid record after them:** a torn append. The core copies them to `journal.torn-<n>`, syncs the copy, truncates to the last valid record and syncs.
- **An invalid line with valid records after it, or a `seq` gap:** damage. The core changes nothing, shows the problem and the files, and refuses to continue that session.
- **An unknown `v` or `type`:** refuse the session.

A torn record never authorized anything: the core acts only after the sync of the intent succeeds.

CRC32 detects accidental damage only, not tampering.

### Why not a database

| Option | Checked 2026-12-05 (latest release; last commit not checked) | Verdict |
| --- | --- | --- |
| Append-only file, [`crc32fast`](https://crates.io/crates/crc32fast) 1.5.6 (2026-11-24, MIT OR Apache-2.0) and [`serde_json`](https://crates.io/crates/serde_json) 1.0.154 (2026-10-11, MIT OR Apache-2.0) | | **Chosen.** Few records, no queries, readable with a text editor, exact-byte fixtures. We own the torn-tail rules. |
| SQLite through [`rusqlite`](https://crates.io/crates/rusqlite) 0.43.0 (2026-11-15, MIT) | The `bundled` feature builds SQLite 3.54.1 ([README](https://github.com/rusqlite/rusqlite)); SQLite is [public domain](https://www.sqlite.org/copyright.html) | Mature. On macOS [`fullfsync` is off by default](https://www.sqlite.org/pragma.html#pragma_fullfsync), and WAL needs `synchronous=FULL` to be [durable](https://www.sqlite.org/pragma.html#pragma_synchronous). Public domain is not on this project's license list, and it adds C code. |
| [`redb`](https://github.com/cberner/redb) 5.0.1 (2026-12-02, MIT OR Apache-2.0) | README: "crash-safe by default", stable file format | Pure Rust, but a binary format the operator cannot read, for a need that is only appending. Its sync behavior on macOS was not checked. |

## Reconciling on restart

The core reads the journal, lists the session directory, and applies this table. It sends **no device command**. Reconciling can be repeated safely if the core stops during it.

| Crash point | On disk | Journal says | Core does | Operator sees |
| --- | --- | --- | --- | --- |
| 1. Before the exposure ends | nothing for this attempt | exposure intent, no outcome | records the outcome as `unknown` | "Frame not saved: interrupted." The camera's reported state, including busy. |
| 2. During download | nothing for this attempt | same as 1 | same as 1 | Same as 1. The two cannot be told apart, and the message does not claim to. |
| 3a. While writing or validating the temporary file | `.part`, possibly incomplete | exposure intent, no `commit_intent` | keeps the file; `frame_not_saved` | "Unverified file kept. Frame not saved." |
| 3b. After `commit_intent`, before rename | `.part` | `commit_intent` | if length and CRC match: steps 6 to 8 with `recovered` | "Saved (recovered)." On a mismatch, as 3a. |
| 4. After rename, before `frame_saved` | final file (or, after power loss, possibly still `.part`) | `commit_intent` | if the final file matches: steps 7 and 8. If only `.part` exists: as 3b. | "Saved (recovered)." |
| 4t. Torn `frame_saved` | final file | damaged tail after `commit_intent` | repairs the tail, then as 4 | "Saved (recovered)", and a note about the journal. |
| 5. After `frame_saved` | final file | saved | checks that the file exists with the recorded length | "Saved." |

States that no single crash should produce. In each the core changes no frame file and stops for the operator:

| Finding | Operator sees |
| --- | --- |
| `frame_saved`, but the file is missing or its length differs | "A saved frame is missing or changed." It is not retaken unless the operator asks. |
| `commit_intent`, but neither file | "Frame lost after validation." This points to a file system or hardware fault, or manual deletion. |
| A final file with no `commit_intent`, or a file that does not match it | "Unexplained file." It is listed and left alone. |

An image that arrives with no open exposure intent in the current run (for example, from an exposure started before the restart) is never assigned a frame ID. It is written under `unclaimed/` and shown as such.

The core should not count on receiving the old image at all. In the [INDI protocol](https://docs.indilib.org/protocol/INDI.pdf), `enableBLOB` is `Never` on every new connection, a BLOB definition carries no value, and servers may drop BLOBs. What the real server and driver do is bench check 3.

If the camera reports busy after a restart, the core starts no exposure. The operator may wait, or abort it.

## Repeating steps and unknown outcomes

[INDI "does not have the notion of query and response"](https://docs.indilib.org/protocol/INDI.pdf), so after a reconnect the core cannot ask whether a particular command was carried out. [PHD2's event server](https://github.com/OpenPHDGuiding/phd2/wiki/EventMonitoring) reports the end of a dither as a `SettleDone` event; I found no documented way to learn the result of one that ended while disconnected.

**The rule:** write and sync `step_intent` before sending a command. If that fails, do not send it. A step with no `done` outcome is unknown. At restart the core appends `step_outcome: unknown`. A timeout, a lost connection or a device error on a motion command is also unknown for gating purposes.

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

**Exception:** an operator's stop or abort command is sent even if the journal cannot be written. A full disk must not block a stop.

## Full disk

- [`write`](https://raw.githubusercontent.com/apple-oss-distributions/xnu/main/bsd/man/man2/write.2) fails with `ENOSPC`, or `EDQUOT` for a quota. Rust reports [`StorageFull` (1.83) and `QuotaExceeded` (1.85)](https://doc.rust-lang.org/std/io/enum.ErrorKind.html).
- `rename` also lists [`ENOSPC`](https://raw.githubusercontent.com/apple-oss-distributions/xnu/main/bsd/man/man2/rename.2). [`close`](https://raw.githubusercontent.com/apple-oss-distributions/xnu/main/bsd/man/man2/close.2) can report an earlier write's I/O error, and Rust ignores it on drop, so every written file is synced explicitly.
- Whether APFS can report a full volume only at sync time is not verified. The core therefore treats an error at **any** step as a failed commit.

**Before an exposure:** the core does not start it unless the volume reports room for three frames plus 1 GiB. This is a policy margin, not a measured limit, and it is advisory because other programs share the disk.

**When a write fails:** stop the sequence. The frame is not saved. The process removes the partial `.part` file **it has just created**, which was never committed. If removal fails, the file stays and is listed. A `.part` file found at restart is never removed. If a `commit_intent` was already written, the verified `.part` file is kept for reconcile.

**When the journal append fails:** truncate back to the last good length. If that also fails, the torn-tail rule handles it at the next start. Either way the session stops, and the interface reports the error from memory. If the disk is too full to record the failure, the dangling intent leads to "unknown" at restart.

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

The browser must make IDs with `crypto.getRandomValues`. [`crypto.randomUUID`](https://developer.mozilla.org/en-US/docs/Web/API/Crypto/randomUUID) is limited to secure contexts, and a tablet reaching the Mac over plain HTTP is not expected to be one, while [`getRandomValues`](https://developer.mozilla.org/en-US/docs/Web/API/Crypto/getRandomValues) works in insecure contexts. A command ID is not an access token.

## How tests stop the core on each side of the commit

**Named crash points:** `before_exposure_intent`, `after_exposure_intent`, `during_download`, `mid_temp_write`, `after_temp_sync`, `after_commit_intent`, `after_rename`, `after_dir_sync`, `mid_saved_append`, `after_saved`.

1. **Process death.** A test starts the core as a child, with a test-only build feature that calls [`std::process::abort`](https://doc.rust-lang.org/std/process/fn.abort.html) at a named point (no destructors or Rust buffers run). Then it restarts the core and checks the reconcile table. [`Child::kill`](https://doc.rust-lang.org/std/process/struct.Child.html) (SIGKILL on Unix) covers an external kill. The release build does not contain the hook.
2. **Injected errors.** File operations go through a small trait, so a test can return `StorageFull` or a sync error at each step.
3. **Torn bytes.** Cut a journal fixture at every byte of its last record; add a wrong CRC, trailing zeros and damage in the middle.
4. **Never overwrite.** With the final name already present, the commit fails and the old bytes are unchanged.
5. **Motion safety.** With a dangling intent for each confirmation-required step, restart against the fake INDI and PHD2 servers and assert they receive **no** state-changing message. With a confirmation, assert exactly one. A confirmation with an old `run_id` produces none.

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

The steps are in the `bench` issues.

## Not verified

- Any formal Apple statement that syncing a directory makes a rename durable. Only the forum answer above.
- That `sync_all` on a directory and `RENAME_EXCL` succeed on APFS. Not run here. PR 2's tests on macOS settle it.
- That the open-source xnu `main` man pages match the installed macOS.
- That any drive honors `F_FULLFSYNC`.
- A second forum thread on directory-entry durability ([857061](https://developer.apple.com/forums/thread/857061)) could not be read (HTTP 429). Nothing rests on it.
- When APFS reports a full volume, and how its free-space figure treats shared containers and purgeable space.
- That `rustix` offers a free-space query on Apple targets that suits the preflight check.
- The `serde` crate's current version and license; check them in the PR that adds it.
- Behavior of any specific INDI server or driver on disconnect, including `UPLOAD_MODE` ([listed property](https://docs.indilib.org/drivers/standard-properties/)).
- Whether connecting a mount driver itself changes tracking or park state (part C).
- Network, cloud-synced and non-APFS volumes.
