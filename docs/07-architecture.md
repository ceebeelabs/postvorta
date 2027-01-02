# Architecture, the device interfaces and the fakes

Charter section H. Sources checked **2026-12-05**. Nothing here was built or run, and no hardware was touched. Everything about equipment, macOS and the tablet is **not checked on hardware**. Statements marked "design" are choices of this document, not findings.

## TL;DR

**Recommendation:** one headless binary around a core that owns all session state. All mount motion, including PHD2 guiding and dithering, passes through one **motion gate** that owns those command links. The interface is plain static files, fed full state snapshots over server-sent events. Tests run the real binary against in-repository fakes. No npm or JavaScript build; Node only runs the page's tests.

| Question | Answer | ADR |
| --- | --- | --- |
| Crates | model and FITS pure; one crate per outside program; motion and store apart from core | 0027 |
| Device interfaces | camera, wheel, mount, guider, solver; readings that cannot be used as values unless settled | 0028 |
| Motion gate | its own crate; sole owner of the command links | 0029 |
| Runtime | Tokio; core never awaits a client; frames on their own thread | 0030 |
| API | HTTP commands, SSE snapshots, PNG preview | 0031 |
| Network | loopback by default; a token on every request | 0032 |
| Interface | static HTML, CSS and JavaScript in the binary | 0033, 0060 |
| Fakes | INDI, PHD2 and solver fakes in a test crate | 0034 |
| Keep awake | `caffeinate` child process | 0035 |
| Disk | config and logs under `~/Library`; data root chosen by the operator | 0036 |

Open points:

- **#84:** the automatic tracking cutoff is sent even if its intent cannot be journaled ([ADR 0024](adr/0024-cutoff-without-a-journal-record.md)). The record names are `step_intent` and `step_outcome`.
- **#42:** `indiserver` is started with `-r 0`; it does not restart drivers ([ADR 0025](adr/0025-no-automatic-driver-restart.md)).
- **Failed solve after a flip:** the wider retry of ADR 0023, then stop and ask. The mount does **not** become unknown ([ADR 0026](adr/0026-failed-solve-after-a-flip.md)).
- **Site coordinates:** ADR 0017 stands. There is **no opt-in** in the alpha. [ADR 0019](adr/0019-core-builds-fits-files.md), accepted, already amends ADR 0005 and says so, so no new ADR is needed.

### Good / Better / Best

**Good (alpha), in PR-sized pieces, in order.** This feeds `docs/08-backlog.md`.

1. Workspace, CI Rust job, dependency-rule test, risky paths in `.daedalus/policy.toml`; one macOS CI job for the store and binary tests, here or with piece 3, if the runner cost is acceptable (it proves nothing about power loss). (S)
2. `postvorta-model`: readings, traits, coordinates, hour angle. (M)
3. `postvorta-store`: journal, commit, reconcile, injected file errors. (L)
4. `postvorta-fits`: writer, reader, header rules. (M)
5. Fake INDI server. (M)
6. INDI client, streaming BLOB, camera and wheel adapters. (L)
7. Mount adapter and motion gate: state machine, go-to, Stop. (L)
8. Fake PHD2 and PHD2 client. (M)
9. Fake solver, ASTAP adapter, centering. (M)
10. Tracking cutoff, then the flip step. (L)
11. Sequence, then the API, token and network. (L)
12. Interface and preview. (M)
13. Keep awake, configuration, logs. (S)
14. Simulated night and the three fault tests. (M)

**Better (follow-ups):** color preview; zoomable preview; QR code for tablet login; TLS; tests of the page in a real browser; restarting one driver through the `indiserver` FIFO.

**Best (out of alpha):** a packaged app that starts and watches the outside programs; a Mac-independent tracking limit.

## Projects checked

State on 2026-12-05. Licenses and releases from crates.io, commit dates from the GitHub API. Dependency trees were **not** audited; each PR that adds a crate does that.

| Project | Version (released) | Last commit | License |
| --- | --- | --- | --- |
| [tokio](https://crates.io/crates/tokio) | 1.54.1 (2026-10-21) | [2026-12-02](https://api.github.com/repos/tokio-rs/tokio/commits?per_page=1) | MIT |
| [axum](https://crates.io/crates/axum) | 0.8.9 (2026-04-14) | [2026-12-03](https://api.github.com/repos/tokio-rs/axum/commits?per_page=1) | MIT |
| [serde](https://crates.io/crates/serde) | 1.0.229 (2026-07-18) | [2026-11-24](https://api.github.com/repos/serde-rs/serde/commits?per_page=1) | MIT OR Apache-2.0 |
| [toml](https://crates.io/crates/toml) | 1.2.3 (2026-11-25) | [2026-12-01](https://api.github.com/repos/toml-rs/toml/commits?per_page=1) | MIT OR Apache-2.0 |
| [png](https://crates.io/crates/png) | 0.18.1 (2026-02-14) | [2026-09-23](https://api.github.com/repos/image-rs/image-png/commits?per_page=1) | MIT OR Apache-2.0 |
| [getrandom](https://crates.io/crates/getrandom) | 0.4.3 (2026-06-17) | [2026-12-04](https://api.github.com/repos/rust-random/getrandom/commits?per_page=1) | MIT OR Apache-2.0 |
| [base64](https://crates.io/crates/base64) | 0.23.1 (2026-08-04) | [2026-11-19](https://api.github.com/repos/marshallpierce/rust-base64/commits?per_page=1) | MIT OR Apache-2.0 |
| [`caffeinate`](https://github.com/apple-oss-distributions/PowerManagement/blob/PowerManagement-1846.120.8.0.1/caffeinate/caffeinate.8) | ships with macOS (not checked on the Mac) | not checked | separate program, not linked |

The log needs no logging crate. It is a typed writer in the binary: a line is made from an event, and no event takes free text, which is what keeps private values out ([section 10](#10-configuration-and-where-things-live)).

`serde_json`, `crc32fast` and `rustix` are covered in [06](06-session-journal.md). INDI, PHD2, ASTAP and the coordinate library are covered in parts A to E.

## 1. Crate layout

| Crate (`postvorta-…`, under `crates/`) | Does | I/O | May depend on |
| --- | --- | --- | --- |
| `model` | readings, device traits, IDs, coordinates, hour angle, journal-intent trait | none (pure) | nothing of ours |
| `astro` | J2000 and epoch-of-date conversion, offsets on the sphere (ADR 0013) | none (pure; builds ERFA's C source) | `model` |
| `fits` | FITS header rules, writer and reader on buffers and streams, preview reduce and stretch | none (pure) | `model` |
| `motion` | mount state machine, motion gate, flip, cutoff | none of its own: only `model` traits and an injected clock | `model` |
| `store` | journal, frame commit, reconcile | files | `model`, `fits` |
| `indi` | INDI client; camera, wheel and mount adapters | socket | `model`, `fits` |
| `phd2` | PHD2 client and guider adapter | socket | `model` |
| `astap` | solver adapter | process, files | `model` |
| `core` | session, sequence, centering | none of its own | `model`, `astro`, `fits`, `motion`, `store` |
| `postvorta` (binary) | configuration, wiring, API, interface files, keep awake, logs | all | all above |
| `testkit` | fakes; dev-dependency only | loopback, files | `model` |

**Dependency rule:** arrows point toward `model`. `core` and `motion` never depend on `indi`, `phd2` or `astap`; only the binary names them. The fakes do not reuse the clients' parsers, so one mistake cannot hide on both sides (design). A test reads the workspace manifests and fails on a forbidden edge.

`motion`, `store`, `indi`, `phd2` and `fits` command the mount or build and commit frames. They should join `[review.risky]` in `.daedalus/policy.toml`, as that file anticipates.

## 2. Device interfaces

Only what the reference rig and the accepted ADRs need.

| Trait | Reads | Commands |
| --- | --- | --- |
| `Camera` | connection, serial, size, pixel size, Bayer, gain, offset, temperature, cooler, exposure | connect, disconnect, set cooler, expose (frame type, seconds, gain, offset) into a frame sink, abort, say where an image no exposure waits for goes |
| `FilterWheel` | connection, serial, slot, slot names | connect, disconnect, select |
| `MountStatus` | the list in [02, section 5](02-mount.md#5-restart-and-unknown-state) | none |
| `MountControl` | none | connect, go to (epoch of date, then track), tracking off or on, abort |
| `GuiderStatus` | app state, events, profile, calibration | none |
| `GuiderControl` | none | connect profile, guide, dither, stop |
| `Solver` | availability and reason | solve (file, hint), cancel |

There is deliberately **no** sync ([ADR 0012](adr/0012-center-by-offset.md)), park, unpark or mount disconnect ([02](02-mount.md#connection): disconnecting stops both axes). Only the camera and the wheel can be disconnected, which [ADR 0004](adr/0004-device-identity-and-roles.md) needs on a serial mismatch; the journal's `disconnect` step names no other role.

The INDI client also raises an event when a device is removed or appears and when the server connection is lost; the sequence pauses on it ([ADR 0004](adr/0004-device-identity-and-roles.md)).

### Unknown and busy

```rust
enum Reading<T> {
    Unknown(Why),                           // never reported, deleted, stale, unreadable, connection lost
    Busy(Shown<T>),                         // the device says it is in progress
    Alert(Shown<T>),                        // the device reports a failure
    Settled(Settled<T>),                    // a value and its Idle or Ok state
}
```

- `settled()` is the only way to get a `T`; matching on the `Settled` case does not give it. `Reading` has no `Default`, no `unwrap_or` and no conversion to `T`.
- `Shown<T>` holds an optional last report that can only be displayed or serialized for the operator.
- Where the property state **is** the value, the adapter translates it first. The EQMod status lights become `Running` or `Stopped` with the polarity in [02](02-mount.md#properties-the-core-uses); an Idle or Alert light is not a value.
- Both pier side switches off is `Unknown`, as is any mount switch of which one member must be on and none or several are.
- The EQMod tracking switch is Busy [for as long as tracking is on](https://github.com/indilib/indi/blob/v2.2.6/libs/indibase/inditelescope.cpp) and is never answered Ok, so Busy with tracking on reads as tracking on. A tracking command therefore ends `Unknown`; what it did is read from the switch and the axis lights.
- A mount's sidereal time in an Idle property is `Unknown`: the driver holds a start value until its poll answers Ok. So is an Idle position while there is no sidereal time.
- A filter slot in an Idle property is `Unknown`: the driver framework [starts it at Idle with 1](https://github.com/indilib/indi/blob/v2.2.6/libs/indibase/indifilterinterface.cpp) before the wheel has said anything. So is a number that is not one of the named slots. A select of a slot with an empty name, or one of spaces, is refused.
- A command returns `Done`, `Refused` (nothing was sent), `Failed` (the device said so) or `Unknown`. A deadline that passes is `Unknown` ([01](01-indi.md#timeouts)). A later command to the same property is still sent, though its answer may be `Unknown` for that reason alone ([ADR 0042](adr/0042-send-after-an-unanswered-command.md)).
- The ZWO driver leaves the camera's cooler switch Busy for as long as the cooler is on, so Busy with it on reads as on. An Idle temperature of exactly zero is `Unknown`: the CCD base class defines it so before the camera is read. A cooling target is a whole number of degrees, as [the driver rounds anything else](https://github.com/indilib/indi-3rdparty/blob/v2.2.6/indi-asi/asi_base.cpp).
- When a session starts or is opened, a block with frames still to take whose gain or offset is outside the range the camera reports for it (the `min` and `max` of the `CCD_CONTROLS` member) is refused, naming the block, the value and the range. A camera that reports no range, or one whose ends are equal, which `indiapi.h` says is ignored, refuses nothing here.
- A new session's plan is checked before its folder is made if the camera and, on a rig that has one, the wheel already report connected and pass the role check's reading of kind, name and serial. The core asks the server only for properties then: it sends no device command, and a plan refused there leaves no session. The gain, offset and filter slot refusals read the same either way. Where a listed device does not report so, as on a first start before it is connected, the plan is checked after the session has connected it, and a refused start leaves its session on disk with no frame. Connecting is a device command, which needs a session's journal ([ADR 0007](adr/0007-append-only-session-journal.md)). Where the server has not listed the camera, the wheel or the mount of a session that uses one by the end of its connect deadline, the start is refused before the folder is made, in the words the session would stop with: no session is left and no device command is sent. That holds whether or not the other devices are connected yet. Each of these deadlines runs from the early reading, not from the moment the devices before it were connected.
- An exposure is sent only to a camera that reads idle, with both flips off, 16-bit raw, the full frame and no binning, none of which the adapter changes. It asks for FITS, no compression and upload to the client ([ADR 0005](adr/0005-stream-image-data.md)), the frame type, gain and offset, and reads each back. After an exposure that ended without its image for no known reason, a lost image connection included, none follows until an abort asked after it was sent is confirmed. The start and the download have their own deadlines ([ADR 0043](adr/0043-exposure-start-and-download-deadlines.md)).

## 3. The motion gate

The gate lives in `postvorta-motion`. It **owns** the `MountControl` and `GuiderControl` objects: they are moved into it at startup and no other code holds a reference. PHD2 is included because guiding, dithering and calibration move the mount.

On the INDI side, the connection hands out one send handle per device name, once. The claiming object is consumed during wiring, and the crate has no public "send any message" call. The camera adapter therefore cannot send to the mount.

For every command except the operator's Stop, the gate:

1. refuses if the mount is unknown ([ADR 0010](adr/0010-unknown-mount-state.md));
2. refuses without the confirmation that [ADR 0008](adr/0008-steps-needing-confirmation-after-a-crash.md) or the command requires;
3. for a go-to, predicts the pier side, and refuses a side change unless it is an operator-approved new target ([ADR 0011](adr/0011-confirmed-meridian-flip.md)) and applies the meridian guard;
4. writes and syncs `step_intent`, and refuses if that fails (one exception: ADR 0024);
5. sends, watches the expected motion phase, and writes `step_outcome`.

- **Flip:** `flip()` takes a `FlipConfirmation` that only the gate can construct, from an answer to the one-time prompt it issued.
- **Connect:** connecting a mount driver is the one command allowed while unknown, because the state cannot be read without it. It needs the operator's confirmation. Whether it changes tracking is not verified (B1, [#57](https://github.com/ceebeelabs/postvorta/issues/57)).
- **Stop:** always sent, in any state and without a journal. It aborts the mount and stops PHD2 capture. The state stays unknown if it was.
- **A command that Stop interrupts:** a command not yet sent when Stop is pressed while its intent is being written is never sent afterward ([#102](https://github.com/ceebeelabs/postvorta/issues/102)). When the write ends, the step is recorded as not sent. This holds for connecting the mount or PHD2's equipment, tracking on and off, a go-to, the flip, `guide`, `dither`, and the `stop_capture` sent before a go-to or a flip. The tracking cutoff's commands are not canceled by a Stop, since the cutoff is not the operator's command and only stops motion: the mount's tracking off goes by what the mount then reports (nothing if it is stopped or unknown), and a `stop_capture` whose intent was being written is still sent ([ADR 0024](adr/0024-cutoff-without-a-journal-record.md)). A Stop, of this gate or one it is told of, also withdraws the operator's answer that PHD2's equipment may be connected ([#552](https://github.com/ceebeelabs/postvorta/issues/552), [#562](https://github.com/ceebeelabs/postvorta/issues/562)): an attempt that is still reading PHD2 then connects nothing, and one that is waiting for the reply to `set_profile` sends no `set_connected`. A request already queued to PHD2 is not called back. It also drops the answer that PHD2 may calibrate, if no `guide` has used it ([#564](https://github.com/ceebeelabs/postvorta/issues/564)): a calibrating `guide` not yet queued is not sent, and the sequence offers the recalibration again. A connect that the gate itself refuses, as when it is busy or cannot journal the intent, drops the answer that PHD2's equipment may be connected if no attempt has used it ([#563](https://github.com/ceebeelabs/postvorta/issues/563)), so the next attempt needs a new one; an attempt under way is left alone.

**Limits.** The gate governs Postvorta's own code. PHD2, a hand controller or another INDI client can still move the mount; ADR 0010's unexplained-change rule detects that after the fact. Rust visibility cannot stop a crate from opening its own socket; the dependency test and review do.

**In the code (P24, P25).** `MotionGate` in `postvorta-motion` has connect, tracking on and off, go-to and Stop; the flip and the guider come with later issues. `IndiMountControl` in `postvorta-indi` is the only holder of the mount's send handle, and `wiring::mount_gate` moves it into the gate.

- Connect takes a `ConnectPrompt` from `ask_connect`, which only an unknown mount has. Anything that happens to the mount after the question withdraws it, and it works at one gate only. Connecting leaves the mount unknown; only the operator's confirmation of the reports makes it known.
- A tracking command's answer does not end it. The gate records the end in the journal when the reports show it, or as unknown at the deadline, so `refresh` has to be called at every report change and at least once per deadline (`wiring::keep_current` does so). The client reads the tracking switch busy until its own wait for the command's answer is over, so the gate's deadline is that wait plus a settling time.
- Confirming the state shows the driver's sync points and delta (`StatePrompt::sync`). If either is not zero, the operator has to acknowledge exactly those values, or nothing becomes known ([ADR 0012](adr/0012-center-by-offset.md)). A Stop, a loss or a confirmation while the intent of a mount command, a `guide` or a `dither` is being written cancels that command.
- Stop is queued to the journal and sent without waiting for the write, and its outcome is queued behind the intent and not waited for.
- **Go-to (P25).** `postvorta_core::goto::goto` converts the J2000 target to the epoch of date at a UTC time the caller passes (the binary reads the system clock, `wiring::go_to`), and `MotionGate::goto` takes it. The adapter sends `ON_COORD_SET=TRACK` and, only if that is answered Ok, the coordinates. The gate refuses, with nothing sent, an unknown or busy mount; a mount that reports parked; `TARGETPIERSIDE` other than `AUTO` (which alone does not make the mount unknown); and an unsettled park, side, sidereal time or position reading. It predicts the side from the target's hour angle (east when `H` is above zero, as the driver does) and shows it (`predict`). If that is not the side the mount is on, the go-to is refused unless the caller passes the operator's approval of that side for this target. It also refuses a go-to to where the mount already points (within the arrival limit) from the west side when `H` is within the meridian margin of zero or past it, because that is the flip; no approval allows it. The go-to ends when the reports show tracking, on the predicted side, with the position within the arrival limit of the target, so a go-to that another client replaced, or that ended on the other side, does not end as expected and is unknown at its deadline. A failed, refused or unanswered go-to, an Alert and a passed deadline make the mount unknown; nothing is retried. The arrival limit, the meridian margin and the go-to deadline are set by the operator and have no default; the wiring's go-to deadline is twice the adapter's wait, plus the slew allowance, plus the settling time. `wiring::start_mount` builds the gate and starts `keep_current` with it, so the pair cannot be separated.

Each command path gets two tests: the allowed case, and an unknown state in which the fake receives **nothing**.

**In the server (#274).** With `[mount]` configured, every session claims the mount and PHD2 and runs the tracking cutoff, whose two limits, `H_max` and `H_end`, the operator approves before the session opens. PHD2's event server is connected for every plan, darks alone too, before the mount can be confirmed, so that the cutoff can stop its capture; no sequence runs while it cannot be reached. Connecting, confirming the mount, sync data, each target, a lost guider and recalibration are one-time prompts. So is standing down a finished cutoff on a mount that is known to be stopped, asked when a plan with lights is run or resumed ([ADR 0048](adr/0048-standing-down-a-tracking-cutoff.md)). A plan with no lights does not wait for it: it is offered once every frame is saved, and while the sequence is paused or stopped with no other question open ([ADR 0066](adr/0066-offer-the-stand-down-while-darks-are-paused-or-stopped.md), which amends [ADR 0062](adr/0062-offer-the-stand-down-after-skipped-lights.md)), for as long as the mount stays stopped, and answering it runs nothing. The same holds where the operator skipped the lights and none is left to take: it is not asked before the darks and bias, and is offered once the sequence has finished ([ADR 0062](adr/0062-offer-the-stand-down-after-skipped-lights.md), which amends [ADR 0056](adr/0056-skip-the-remaining-lights.md)). A sequence whose lights are all saved is offered it once it has finished, also when its cutoff finishes after the last frame, and while it is paused or stopped with no other question open ([ADR 0078](adr/0078-offer-the-stand-down-after-every-finished-sequence.md), which amends [ADR 0062](adr/0062-offer-the-stand-down-after-skipped-lights.md) and [ADR 0066](adr/0066-offer-the-stand-down-while-darks-are-paused-or-stopped.md)). A claim with no session, made with the `mount` command ([ADR 0063](adr/0063-stand-a-cutoff-down-with-no-session.md)) or kept after its session ([ADR 0072](adr/0072-stand-a-cutoff-down-on-a-claim-kept-after-its-session.md)), offers it the same way while no session is open or being resolved, and `mount.cutoff_in_force` says there that an earlier cutoff is in force. Otherwise it is asked only of the open session's gate. A cutoff kept after its session that has not been stood down is taken over, once finished, by the next session's claim ([ADR 0052](adr/0052-finished-cutoff-carries-to-the-next-session.md)), so confirming the mount there stands it down only if the mount is stopped. Stop is sent to both through the claim's gate, or over new connections without a journal record when there is no claim or the gate does not get it done; the snapshot says for each whether it answered. The mount is read from startup, over a connection that cannot command it. The cutoff of a mount the operator confirmed goes on after its session is closed; for any other there is only an alert in the snapshot ([ADR 0047](adr/0047-tracking-cutoff-outlives-the-session.md)). A Stop beside a later claim drops the kept one, unless its cutoff is under way: it then stays until a mount is confirmed, and its gate is told of the Stop, sends nothing for it and expects the mount to stop. A cutoff so interrupted and still unfinished at that confirmation is taken over as not confirmed ([ADR 0092](adr/0092-watch-a-cutoff-under-way-through-a-stop.md), which amends ADR 0047 and [ADR 0052](adr/0052-finished-cutoff-carries-to-the-next-session.md)). A claim with no session connects PHD2 again when it has no connection, so that its cutoff can still stop it ([ADR 0055](adr/0055-connect-phd2-again-for-a-kept-claim.md)), and reads it over that connection, so that its profile and equipment are shown ([ADR 0073](adr/0073-read-phd2-after-a-kept-claim-connects.md)). So does an open session's confirmed claim while its sequence is paused, stopped or finished ([ADR 0059](adr/0059-connect-phd2-again-while-an-open-sessions-sequence-does-not-run.md)) or running ([ADR 0061](adr/0061-connect-phd2-again-while-a-sequence-runs.md)), and an answer to a question about PHD2 is taken only for the connection it was asked on ([ADR 0059](adr/0059-connect-phd2-again-while-an-open-sessions-sequence-does-not-run.md)). A claim that connects PHD2 again also replaces a connection that stays open while PHD2 no longer answers on it ([ADR 0069](adr/0069-replace-a-phd2-connection-that-no-longer-answers.md)). The `mount` command has the operator approve the limits and confirm the mount with no session, so that a restart can be followed by a cutoff without opening one ([ADR 0053](adr/0053-confirm-the-mount-with-no-session.md)). What Stop does to the running sequence is in [ADR 0045](adr/0045-what-stop-does-to-a-sequence.md); a light frame it marks is shown as `saved_needs_attention`. Without `[mount]`, nothing is sent to a mount or PHD2, and a plan that asks for a position or a dither is refused.

## 4. Runtime and the capture path

[Tokio](https://crates.io/crates/tokio), one runtime. Four rules:

1. **The core is one task that owns the session.** Commands reach it through a bounded channel written with [`try_send`](https://docs.rs/tokio/1.54.1/tokio/sync/mpsc/struct.Sender.html), which does not wait; a full channel answers "busy". Stop has its own channel, read first.
2. **State leaves through a [`watch` channel](https://docs.rs/tokio/1.54.1/tokio/sync/watch/index.html)**, which keeps only the latest value. The core publishes with [`send_replace`](https://docs.rs/tokio/1.54.1/tokio/sync/watch/struct.Sender.html), which is not `async`. The docs warn that a long-held `borrow()` can block the producer, so every reader clones the `Arc` and drops the borrow at once.
3. **Frames have their own OS thread** with a blocking socket on the image connection ([ADR 0005](adr/0005-stream-image-data.md)): receive, rebuild, write, commit. No sync runs on an executor thread ([06](06-session-journal.md#cost-per-frame)). The thread splits the XML itself, as quick-xml 0.42.0 returns a run of text only whole ([01](01-indi.md#streaming)).
4. **The journal has one writer thread.** The core awaits its replies without blocking the executor.

The preview is made on another thread from the committed file, latest frame only. Nothing in rules 1 to 4 waits for it or for a client.

Test: one client subscribes and never reads, another floods commands; the sequence still saves every frame.

An operator's Stop and the cutoff deadline of [ADR 0024](adr/0024-cutoff-without-a-journal-record.md) can always interrupt a pending journal write or device wait (design). Stop is then sent as in [section 3](#3-the-motion-gate). The cutoff's commands are sent as in [section 11](#tracking-cutoff-and-the-journal-84), and an unknown mount still gets none.

The core's task shares the executor's thread with the server, so a disk must not hold either. File work is done on other threads, and the task takes a Stop while it waits for it, the first listing of the sessions included, during which the state says that the core is starting up ([ADR 0088](adr/0088-say-the-core-is-starting-up-during-the-first-listing.md)). A session's journal is dropped without waiting for its writer.

SIGINT, SIGTERM and SIGHUP (the terminal closing) are taken by a thread of their own. It first waits, for at most 10 s, for the frame commits and the steps under way: a frame is saved and journaled, and a step has its outcome recorded. From the signal on, the journal takes the intent of no new step (the tracking cutoff's is the exception), and the sequence and centering start no exposure or go-to, as after a Stop but with no Stop sent to the mount; what is under way finishes. An intent whose sync ends after its step was given up answers with a refusal, so its command is not sent. A step that has not reported when the 10 s run out is recorded as unknown, and its late report is refused, so that the journal says one thing. Then it waits for every journal record submitted to be written, for at most 10 s, and ends the process. The core and the server go on meanwhile, so a Stop is sent as at any other time. If either time runs out, the log and the terminal say what was left (frame commits still going on, steps recorded as unknown, records unwritten), and the exit code is 1. Both 10 s are a choice: how long a sync takes is [not measured](06-session-journal.md#cost-per-frame), nor is how long a command takes to report. An exposure longer than that is cut off and its step recorded as unknown. The wait for the journals is also made if the core ends by itself. A commit cut off after the time, or by a crash, is dealt with by restart.

The server still reads the token file before it accepts any request, Stop included ([ADR 0032](adr/0032-network-exposure-and-token.md)), so a disk that hangs under that file holds Stop back.

## 5. The API

HTTP/1.1 through [axum](https://crates.io/crates/axum), JSON, same origin as the interface.

| Request | Meaning |
| --- | --- |
| `GET /`, `/app.js`, `/style.css`, `/favicon.ico` (empty) | [the interface](#7-the-interface); no token |
| `POST /api/login` | token in the body, as a JSON string; sets the cookie |
| `GET /api/events` | [server-sent events](https://docs.rs/axum/0.8.9/axum/response/sse/index.html), each a **full snapshot** |
| `POST /api/commands` | `command_id`, `run_id`, `prompt_id` where needed, `type`, arguments |
| `POST /api/stop` | Stop; needs the token, not `run_id` or `prompt_id`. The answer gives `run_id` and `press`, the press's number in this run |
| `GET /api/preview/<frame-id>.png` | reduced, stretched preview |

- A snapshot holds the schema version, `run_id`, revision, status, session, the sessions on disk, plan, every frame's status, `lights_to_skip` (how many `skip_lights` would skip; `null` while a sequence runs or none is open), readings (including unknown and busy), the pause reason, the open prompt, `stop` (what became of the latest Stop sent to the mount and PHD2, and `press`, which press that was; `null` before one, and with no mount configured; [ADR 0065](adr/0065-name-the-press-a-stop-result-belongs-to.md)), `capture_path` (`stopped`, `why` and `restart_needed`: after the capture path stops, the first is true, the second is the reason and the third is true until Postvorta is restarted; the pause reason of such a stop points to that alert and does not repeat the reason), `keep_awake` ([section 9](#9-keeping-the-mac-awake)), `data_root` (`alert`: text while one file operation on the open session's journal or frame files has not returned after 10 s, `null` otherwise; nothing is given up or sent because of it; [ADR 0097](adr/0097-alert-the-operator-when-the-disk-does-not-answer-in-an-open-session.md)), `access` (`reachable_from_network` and `transport`, always `http`) the last 50 messages and `answers` (every `operator_answered` record in the journal of the open session, or of the one being resolved, in its order: `at`, `prompt`, `choice` in words or `null` where the prompt takes none ([ADR 0079](adr/0079-record-the-choice-made-with-an-operators-answer.md)), and `readings` in words; empty while no session is open; [ADR 0075](adr/0075-list-every-recorded-answer-of-the-open-session.md)). It is sent on connect and on change. Until the sessions on disk have been listed, the status is `starting_up` and they are `null`; Stop is taken and its result shown, a command waits for the listing to end, and the page sends none ([ADR 0088](adr/0088-say-the-core-is-starting-up-during-the-first-listing.md)). They are listed again after a `start` and on `list_sessions`. A listing that has not returned after 10 s is given up, its thread is left waiting, and it counts as one that failed ([ADR 0091](adr/0091-give-up-a-listing-of-the-sessions-after-ten-seconds.md)). If they could not be listed, they are `null`, not an empty list or an earlier one, and a message says why; nothing lists them again by itself, and the page offers `list_sessions` ([ADR 0090](adr/0090-list-the-sessions-again-when-the-operator-asks.md)). Opening or reopening a session, and `resolve`, are likewise given up, with a message, once one file operation on the data root has not returned after 10 s; no further one is made for that work ([ADR 0093](adr/0093-give-up-opening-a-session-when-the-data-root-does-not-answer.md)). Changes are looked for every 100 ms, and a client that is behind gets only the latest. A reading is `unknown` with why, `busy` or `alert` with the last value reported, or `settled` with its value. A settled `mount.readings.position` has `ra_hours` and `dec_degrees`, of date, and `text`, the same position in the hours, minutes and seconds of the mount-state prompt, which is what the page shows. While the connection to PHD2 of `mount.guider` has not read it yet, as just after a claim connects again, what would be never reported is `not_read_on_this_connection`. A session that reconcile stopped has the status `needs_resolution` while a decision, or a file to move away, is left, and `ready_to_resume` once neither is; `resume` with the session's ID then opens it again, which the page's Resume button sends. No device serial number is in it. For the interface it also holds `instrume` (the camera's device name, which the driver writes as `INSTRUME`), `camera_ranges` (the `min` and `max` the camera reports for `gain` and for `offset`, each `null` where it reports none, which the page shows where the plan is typed and which is not part of `readings`), `unknown_steps`, `cutoff_alerts` (the last 20, apart from the messages) and, with a claimed mount, `mount.cutoff`, `mount.cutoff_in_force` (text from the confirmation of a mount that tracks until the cutoff taken over from an earlier claim is stood down, also after the cutoff has acted again, and with no session for the claim of the `mount` command or one kept after its session; [ADR 0052](adr/0052-finished-cutoff-carries-to-the-next-session.md), [ADR 0063](adr/0063-stand-a-cutoff-down-with-no-session.md), [ADR 0072](adr/0072-stand-a-cutoff-down-on-a-claim-kept-after-its-session.md)), `mount.cutoff_without_phd2` (text while a claim with no session, or an open session's confirmed claim, has no PHD2 connection on which PHD2 has replied to a request, so that its cutoff is not known to be able to stop PHD2, `null` otherwise: a new connection does not clear it until it has answered, and events alone are no answer; [ADR 0055](adr/0055-connect-phd2-again-for-a-kept-claim.md), [ADR 0061](adr/0061-connect-phd2-again-while-a-sequence-runs.md)) and `mount.second_side`. No string in it, or in a command's reply, holds a control character: the marks around text from outside are dropped and any other becomes a space.
- **Heartbeat.** A quiet stream sends a named `alive` event every 5 s (a choice, not a measurement). A comment line would not reach the page's script. The page treats any message as proof of life. After 15 s of silence it says the view is stale, turns off its command buttons (Stop stays) and opens a new stream. The first snapshot of that stream, or any heartbeat, ends the warning. The check does not run while the tab is hidden, since browsers slow a hidden tab's timers; when the tab is shown again it runs at once against the unchanged time of the last message, so real silence is still reported and a message heard meanwhile keeps the view clear. A network that drops without closing the connection is caught this way; this was not checked on hardware or a real network, and the timer and the warning were not run in a real browser (ADR 0060 keeps one out of CI; the bench walkthrough covers it).
- **Catching up** is reconnecting. Browsers [restart a dropped event stream](https://developer.mozilla.org/en-US/docs/Web/API/Server-sent_events/Using_server-sent_events), and the first event is the whole state. No event log is replayed.
- Command replies follow [ADR 0009](adr/0009-command-identity.md): the stored result for a repeat, 409 while in progress, 422 for a different body, and a refusal naming the restart for an old `run_id`. A body is `{"status": ..., "reason": ...}`: `done` (200), `refused` (409, or 400 for what is not a command), `needs_confirmation` (409, a `start` held back with a warning in `reason`; nothing was done), `in_progress` (409) and `busy` (503, not remembered, so it may be sent again).

| `type` | Arguments | Does |
| --- | --- | --- |
| `start` | `plan`, the whole of it; `confirm_calibration_mismatch` (`true` or `false`, optional) | a new session, and runs it. Without the confirmation, a plan with light blocks is held back (`needs_confirmation`) if no light block has a dark's exposure time, gain and offset, all three, or a bias's gain and offset; the warning names the blocks and both sides' values. This looks only at the plan: no device is read or commanded, and no session folder or journal record is made. The page offers the confirmation only beside the warning, and withdraws it when the plan is edited, on Stop and on a restart of the core |
| `resume` | `session`, or none | opens that session on disk, or goes on with the paused sequence. A session opened from disk is only shown: it sends no command and asks nothing, and is left paused until a further `resume` without a session. Where the camera or wheel reports itself disconnected, opening sends it nothing and that `resume` connects it, then shows the session again. The pause reason says what that will do next; `pause.kind` is `skipped_lights` where lights skipped earlier are planned again, else `opened` ([ADR 0099](adr/0099-open-a-session-from-disk-only-to-show-it.md), which amends [ADR 0077](adr/0077-hold-skipped-lights-until-resume.md)) |
| `skip_lights` | `session`, the open one | with the sequence paused or stopped, the lights not yet saved are not taken; nothing is sent to a device and the sequence is not resumed ([ADR 0056](adr/0056-skip-the-remaining-lights.md)); the journal records which lights ([ADR 0067](adr/0067-record-skipped-lights-in-the-journal.md)), and opening the session again says how many of them are planned again ([ADR 0070](adr/0070-tell-the-operator-of-skipped-lights-planned-again.md)) |
| `list_sessions` | none | lists the sessions on disk again; `refused`, with why, if they could not be listed. Nothing is sent to a device. Like the others it is refused as busy while a sequence runs or other work is under way ([ADR 0090](adr/0090-list-the-sessions-again-when-the-operator-asks.md)) |
| `mount` | none | with a mount configured and no session open, asks for the approval of the tracking cutoff's limits (`cutoff_limit`) and then the mount's state (`mount_state`); no session is opened, and it is refused at once while the mount's driver reports that it is not connected ([ADR 0053](adr/0053-confirm-the-mount-with-no-session.md)); while the driver's connection reads disconnected or alert, the page hides its button and says that the driver has to be connected, or a session opened. While no session is open and the cutoff of the confirmed claim, this command's or one kept after its session, has finished and the mount is stopped, `cutoff_stand_down` is offered ([ADR 0063](adr/0063-stand-a-cutoff-down-with-no-session.md), [ADR 0072](adr/0072-stand-a-cutoff-down-on-a-claim-kept-after-its-session.md)) |
| `confirm` | `prompt_id`; `pier_side` (`east` or `west`) for a `target` with no predicted side | answers `cover`, `uncover`, `devices_changed`, `cutoff_limit`, `mount_connect`, `mount_state`, `cutoff_stand_down`, `sync_data`, `guider_connect`, `guiding`, `dither_scale`, `target`, `recalibration`, `guider_recovery` or `calibration_side` |
| `resolve` | `prompt_id`, and `frame` for `retake` | `retake`: takes that frame again. `finding`, `unknown_step`: records the decision; `resume` the session afterwards, which reconciles again. For a filter move the prompt gives the wheel's slot as read now |

- A question the core has is the snapshot's one prompt, with a one-time ID, its kind, the command that answers it and its text. A later question is another kind of the same.
- A step with an unknown outcome is resolved only with the state it needs [as read now](06-session-journal.md#resolving-an-unknown-step), shown in the prompt. For a mount or guider step it is read from the configured mount and PHD2, and nothing is sent to either that changes them.
- Stop reads no body. A command accepted before a Stop does not override it, and a Stop withdraws a prompt whose answer would let capture go on.
- After a press of Stop on the page, it marks a result that is not known to be that press's or a later one's ([ADR 0065](adr/0065-name-the-press-a-stop-result-belongs-to.md)). A reload of the tab keeps the press ([ADR 0071](adr/0071-keep-the-last-stop-press-over-a-reload.md)).
- After the capture path stops, `start` and `resume` are refused until a restart. After a lost INDI connection the session is resumed by its ID.
- **Limits** (choices, not measurements): 64 connections, 16 of them event streams; 10 s for a request's head, which also ends an idle connection, and 10 s for its body of at most 64 KiB; a client that takes nothing for 30 s is dropped; 16 commands may wait; a plan has at most 10,000 frames.
- The token is checked again before each event and every second while a stream is open (`Limits::token_check`), so after a rotation a stream ends at the next one-second look, with no change of state needed. If the token-file check is slow, the end can take longer: a look has a deadline of 5 s.
- Without HTTP/2, browsers [limit event streams to six per origin](https://developer.mozilla.org/en-US/docs/Web/API/EventSource). Extra tabs on one device can stall; the interface says so.

**Preview (#143):** average 4×4 pixel blocks (4656×3520 becomes 1164×880; a block cut short at an edge is averaged over the pixels it has), apply an automatic stretch from the median and spread, encode 8-bit gray PNG with the [`png`](https://crates.io/crates/png) crate (MIT OR Apache-2.0). The stretch is a choice, not a measurement: black is 2.8 spreads below the median (the spread is the median absolute deviation × 1.4826), white is full scale, and the midtones put the median at a quarter of the range. Color frames are shown gray, labeled as such. It is made on a thread of its own from the committed file, after the frame is saved and its outcome recorded; only the latest frame waits, and an older one that has not started is dropped. It is held in memory, never written under the data root, and never changes the frame. The snapshot's `preview` says which frame, that it is gray and whether the frame is color, or why it failed; only the picture of that frame is served.

## 6. Network exposure and the token

- **Default:** listen on `127.0.0.1` only, port 8080.
- **Wider access:** the operator sets a listen address in the configuration (`listen`) or on the command line (`--listen <address:port>`, which wins over the file). It is never inferred: without one the core binds `127.0.0.1`, and `host_names` alone widens nothing. An address that is not loopback is the network case: the startup message says "reachable from the network, over plain HTTP", the log says the same, and the state's `access.reachable_from_network` is true, which the interface shows as a warning. An address that names no device (`0.0.0.0`, `::`) gives clients no name to send in `Host`, so it stops startup unless `host_names` is set. Which decision is taken is one function (`server::listening`), tested without leaving loopback.
- **Token:** 128 random bits from [`getrandom`](https://crates.io/crates/getrandom), kept in a file readable only by the user. `postvorta token` prints it; `--rotate` replaces it. It is never logged or put in a URL. The server looks at the file's metadata for each request and reads it again when that changed, on a thread of its own, so a rotation ends the old token and its cookies at once; a file that others can use, or that holds no token, is refused. Others can use it if its mode says so or, on macOS, if an entry of its access control list allows anything; a new token file takes no entry from its folder. The system's `ls -le` and `chmod -N` read and remove the lists. The check has a deadline of 5 s (a choice, not a measurement; [ADR 0051](adr/0051-stop-and-the-token-file-check.md)): the program is ended then, and a request waits no longer. A check that does not end in time refuses the request with 503 and a message that says so, and the next request looks again. Stop alone is accepted then, if its token matches the last token a check verified in this run; with none yet, it is refused. The cost: a token that was rotated away can still send Stop while the check is stuck, and only Stop.
- **Required on every API request, loopback included** (design). Only the login and a `GET` or `HEAD` of the interface's three files need none; `Host` and `Origin` are checked for those too. The browser exchanges it for an [`HttpOnly`, `SameSite=Strict` cookie](https://developer.mozilla.org/en-US/docs/Web/HTTP/Reference/Headers/Set-Cookie); scripts may send `Authorization: Bearer`. The cookie lasts a year (a choice), so a browser restart does not ask again; rotating the token ends it sooner. A cookie is used because the browser's `EventSource` API offers no way to set that header (general knowledge of the HTML standard; the MDN page does not say).
- **Browser attacks:** refuse a request whose `Host` is not a loopback name, the listen address or a configured name (against [DNS rebinding](https://github.com/nccgroup/singularity/wiki/Preventing-DNS-Rebinding-Attacks), a third-party wiki), and refuse any request whose `Origin`, if it sends one, is not `http://` followed by its `Host` (another port is another origin). A configured name is an entry of `host_names` (DNS names, IPv4 addresses or bracketed IPv6 addresses, no scheme or port); they are lowercased and compared without regard to case. The cookie is host-only (no `Domain`), so it goes to the name the operator logged in on; whether other services on the same name and another port receive it is [ADR 0050](adr/0050-cookie-and-other-ports-on-the-same-host.md).
- **Plain HTTP.** Anyone who can capture the network's traffic can read the token and use it. The cookie cannot be [`Secure`](https://developer.mozilla.org/en-US/docs/Web/HTTP/Reference/Headers/Set-Cookie). The README and interface say: trusted network only, never forwarded to the internet.

## 7. The interface

Static `index.html`, one stylesheet and one plain JavaScript file in `crates/postvorta/ui/`, included in the binary at compile time with `include_str!`. No framework, bundler or package manager.

- **Adds to the build:** nothing beyond cargo.
- **Adds to the worker policy:** nothing. The `rust` profile already suffices; no npm registry is needed.
- **Logic stays in the core.** The page renders a snapshot and posts commands. It computes no state and shows unknown and busy as such.
- Command IDs come from [`crypto.getRandomValues`](https://developer.mozilla.org/en-US/docs/Web/API/Crypto/getRandomValues) ([ADR 0009](adr/0009-command-identity.md)).
- Device and operator text is inserted as text, never as HTML, under a same-origin Content-Security-Policy.
- Assets contain no secret and are served without the token; everything under `/api` except login needs it.
- A new prompt's answer button is inactive for one second, so that a double tap on one prompt does not answer the next one unread.
- A command that got no answer is not sent again by itself: the operator may send the same bytes again, until they press Stop on that page. A command that arrived late would otherwise be taken as a new wish to go on.
- **Tests:** Rust tests cover the API. `node --test crates/postvorta/tests/page.test.js` runs the script against a stand-in document, stream, clock and `fetch`, with no packages ([ADR 0060](adr/0060-run-the-page-script-with-node.md)): the command buttons' rule, the stale view and the reading of positions. `cargo test` runs it too ([ADR 0074](adr/0074-run-the-page-tests-from-cargo-test.md)). Its states are built from ones the core sent, recorded in `crates/postvorta/tests/fixtures/page-snapshots.json`; a Rust test (`api_mount.rs`) fails when the core's state no longer has their shape. It does not show how a browser behaves, so the page is also checked by hand (bench A2). To walk through it against the fakes, run one of these, open the address it prints, and press Enter on an empty line to end:
  - `cargo test -p postvorta --test api -- --ignored --nocapture serve_for_a_walkthrough` (camera and wheel)
  - `cargo test -p postvorta --test api_mount -- --ignored --nocapture serve_for_a_walkthrough` (mount, PHD2 and solver too)
- The walkthrough's camera answers with the frame type, exposure, gain and offset asked for, so darks and bias run and any gain and offset in the camera's ranges is saved (a dark or bias that matches no light is warned of first); the printed line says what else a plan must hold. To bring up what needs a fault, type a command in the same terminal:

  | To see | Type | Then, on the page |
  | --- | --- | --- |
  | A finding | `remove`, after a frame is saved (it removes the last one of the latest session that has any) | open that session under "Sessions on disk" |
  | A retake | (follows the finding) | record the finding's decision, press "Resume the sequence" and answer what it asks |
  | An unknown step | `unknown`, then run a plan with a light: the core is killed and started again at its filter move (it waits up to 10 minutes; other commands are still read, and an empty line still ends the walkthrough) | open the session |
  | A kept claim without PHD2 (mount walkthrough) | run a plan with a light to its end, `restart`, confirm the mount with no session on the page, then `phd2 away` (`phd2 back` ends it) | read the notice |

  A restart keeps the address and the token, so a page left open needs neither a new address nor a new login. With a mount, opening a session first asks for the cutoff limits.

## 8. The fakes and the tests

`postvorta-testkit` holds three fakes. Each server binds `127.0.0.1:0` and reports the port it got. Each records everything it receives, so tests assert what was **not** sent.

- **Fake INDI server:** camera (including a BLOB on a second connection), wheel and mount, more cameras and wheels, serials, devices that go and come back, and `indiserver` passing one client's commands and requested definitions to the others. It copies the behaviors in [02](02-mount.md#good--better--best): light polarity, tracking off during a slew, a pending RA pulse restarting the motor, pier side chosen at go-to, Idle after a driver restart, silent pulse refusal, auto-reconnect. Faults: `delProperty`, Alert, silence, connection drop, short BLOB.
- **Fake PHD2:** as specified in [03, section 6](03-guiding.md#6-the-fake-event-server).
- **Fake solver:** a small program that writes a scripted `.ini`, exits with a scripted code, or hangs ([ADR 0022](adr/0022-astap-as-the-plate-solver.md)).

**Simulated night in CI.** Starts the real `postvorta` binary as a child with a temporary configuration and data root, all three fakes, and its own port written to a file. A short plan on small frames: two filters, centering with one scripted pointing error, dithers, one confirmed flip, darks, bias, and a client that reconnects and resends a command. The fake's sidereal time starts just before the meridian and runs at the real rate; `H_min`, `H_max` and the cutoff lead are set in seconds. No virtual clock is needed. It asserts that every planned frame ID is saved exactly once, files validate, the journal reconciles, and the fakes received only the expected commands.

| Fault test | Needs | Asserts |
| --- | --- | --- |
| Guider lost during settling | fake PHD2: drop the connection; send `GuidingStopped`; never send `SettleDone` | no exposure starts; no `guide`, `dither`, `stop_capture` or `set_connected` follows ([ADR 0015](adr/0015-guider-loss-pauses-the-sequence.md)); a prompt appears |
| Disk full during a write | injected file operations returning `StorageFull` mid-file ([06](06-session-journal.md#how-tests-stop-the-core-on-each-side-of-the-commit)) | no `frame_saved`; only the new `.part` removed; earlier frames unchanged; restart reconciles |
| Restart during a flip | a test-only crash feature with new points `after_flip_intent` and `during_flip`; the fake mount keeps running | after restart the mount is unknown; no state-changing message; one go-to only after confirmation |

A real full volume stays a bench check ([06, #2](06-session-journal.md#2-full-apfs-volume-during-a-commit)). None of this shows how hardware behaves.

## 9. Keeping the Mac awake

While a session is active (including paused), or a tracking cutoff may still act, the core runs `/usr/bin/caffeinate` (`[keep_awake] path` names another program):

```
caffeinate -i -s -w <core process id>
```

From the [man page](https://github.com/apple-oss-distributions/PowerManagement/blob/PowerManagement-1846.120.8.0.1/caffeinate/caffeinate.8): `-i` prevents idle sleep; `-s` prevents system sleep and "is valid only when system is running on AC power"; `-w` releases the assertion when that process exits. The core ends the child when neither holds any more. If it cannot start, or exits early, the interface says the Mac is **not** being kept awake. CI uses a stand-in.

**In the server.** A session is active or paused from when it starts to open until its sequence finishes, it does not open, or another is opened in its place: opening, running, paused, stopped by the operator, and waiting for decisions on what reconcile found. Each opening gets its own child, and one that failed or ended is started again every 10 s ([ADR 0084](adr/0084-retry-caffeinate-while-it-is-wanted.md), amending ADR 0049), with no limit, for as long as it is wanted (a session or a cutoff alone); the log has the first failure of a run and the first success after it, and the alert clears once a retry's child is seen running. The state's `keep_awake` is `off`, `starting`, `running` or `not_kept`, the last with an alert. `running` says only that the program runs.

**For the tracking cutoff** ([ADR 0049](adr/0049-keep-awake-while-a-cutoff-can-act.md)). After a sequence has finished, and with no session open ([ADR 0047](adr/0047-tracking-cutoff-outlives-the-session.md)), the child goes on while a claim's cutoff may still act: its mount is known and not stopped, or a cutoff that has begun has not ended. It ends once the mount is stopped with no cutoff under way, or is unknown, or the claim is dropped. The child of the last opening serves, so a session that ends with a cutoff keeps its child.

**It cannot prevent** forced sleep: closing the lid, choosing Sleep from the Apple menu, a thermal emergency or a low battery ([Apple QA1340](https://developer.apple.com/library/archive/qa/qa1340/_index.html), archived, updated 2014). Nor power loss or a crash. QA1340 predates Apple silicon, so bench A1 checks it. The display may sleep.

After any sleep, the existing rules apply: lost connections or stale reports make the mount unknown, and the core then only alerts. A cutoff time that passed during sleep is not made up by motion.

## 10. Configuration and where things live

| What | Where (design) |
| --- | --- |
| Configuration (TOML) | `~/Library/Application Support/Postvorta/config.toml`; `--config` overrides |
| Token, guiding calibration record, instance lock | same folder |
| Log | `~/Library/Logs/Postvorta/postvorta.log`, appended to; one of 1 MiB or more at a start is renamed to `postvorta.log.1`, replacing the one there (the size is a choice) |
| Sessions, journals, frames | `<data root>/<session-id>/…` as in [05](05-fits.md#6-file-names-and-folders) and [06](06-session-journal.md) |
| Solver scratch | a new directory per attempt in the system temporary directory, outside the data root |

Apple describes [`Application Support` and `Logs`](https://developer.apple.com/library/archive/documentation/FileManagement/Conceptual/FileSystemProgrammingGuide/MacOSXDirectories/MacOSXDirectories.html) for these uses. It suggests a bundle-identifier folder name; Postvorta has no bundle, so it uses its name.

- **The data root has no default.** The operator creates and chooses it.
- The configuration holds these keys, by table (the values, defaults and bench checks are in [config.example.toml](config.example.toml); the list is the one the code accepts, `KEYS` in `crates/postvorta/src/config.rs`):
  - top level: `data_root` (no default), `listen` (default `127.0.0.1:8080`) and `host_names` ([section 6](#6-network-exposure-and-the-token));
  - `[camera]`: `device`, `serial`; `[filter_wheel]`: `device`, `serial`, `none` (`none = true` for a rig with no wheel); device roles and serials: [ADR 0004](adr/0004-device-identity-and-roles.md);
  - `[mount]`: `device`, `connect_seconds`, `goto_seconds`, `slew_seconds`, `tracking_seconds`, `abort_seconds`, `settle_seconds`, `status_timeout_seconds`, `position_jump_degrees`, `arrival_degrees`, `meridian_margin_hours`; with this table every one is required, and a `serial` is refused: the mount is identified by its device name only ([ADR 0089](adr/0089-identify-the-mount-by-its-device-name-only.md));
  - `[indi]`: `address` (default loopback);
  - `[phd2]`: `address` (default loopback), `profile`, `frame_width`, `frame_height`, `camera`, `mount`, `read_seconds`, `connect_seconds`, `stop_seconds`, `poll_seconds`, `settle_margin_seconds`, `calibration_seconds`, `settle_pixels`, `settle_time_seconds`, `settle_timeout_seconds`, `dither_pixels`, `star_loss_seconds`;
  - `[centering]`: `tolerance_degrees`, `max_attempts`, `exposure_seconds`, `gain`, `offset`; required with `[mount]`;
  - `[solver]`: `path`, `database_dir`, `database`, `field_height_degrees`, `focal_length_mm`;
  - `[keep_awake]`: `path` ([section 9](#9-keeping-the-mac-awake));
  - `[meridian]`: `h_min_seconds` (default 300), `h_max_seconds`, `h_end_seconds` ([ADR 0037](adr/0037-second-side-tracking-limit.md)), `cutoff_lead_seconds`, `exposure_margin_seconds`; the last four have no default;
  - `[deadlines]`, none with a default: `camera_connect_seconds`, `camera_command_seconds`, `cooler_command_seconds`, `cooling_wait_seconds`, `exposure_start_seconds`, `exposure_download_seconds`, and on a rig with a wheel `wheel_connect_seconds`, `filter_change_seconds`.

  No site coordinates.
- An unknown key or unreadable value stops startup with its name. The keys are listed in [config.example.toml](config.example.toml).
- The instance lock stops a second core for the same user from commanding the same equipment, in addition to the data lock of [06](06-session-journal.md#form). Both are unlocked outright when dropped. A program being started holds a copy of each open descriptor until it runs, so a core started just after one was killed at that moment is refused as already running, and the message says to try again.
- **IDs (design):** session `s<UTC as YYYYMMDDTHHMMSSZ>-<6 random hex>`; frame `<session-id>-<4 digits or more>`, in planned order. This meets [05's requirement](05-fits.md#6-file-names-and-folders).
- Logs never hold serials, the token, FITS header values, site coordinates or raw protocol messages.

## 11. Decisions on open points

### Tracking cutoff and the journal (#84)

The cutoff's two commands, PHD2 `stop_capture` and tracking off, are sent even if their `step_intent` cannot be written or the write does not finish within 2 seconds (design). The core alerts that they are unrecorded. Nothing is replayed after a restart, and the mount is unknown then anyway. It is unchanged that an **unknown** mount gets no command. See [ADR 0024](adr/0024-cutoff-without-a-journal-record.md).

**One set of record names**, from [06](06-session-journal.md#form). The code task applies:

| Where in `02-mount.md` | Now | Becomes |
| --- | --- | --- |
| §3 "The step", 4 | Journal "flip started" before sending (part G). | Append and sync `step_intent` (kind `flip`) before sending; after the checks append `step_outcome`: `done`, `failed` or `unknown`. |
| §5, item 3 | a journal entry "started" with no "finished" | a `step_intent` with no `step_outcome` of `done` |
| §3 "Tracking cutoff" | no record named | each command has a `step_intent` and `step_outcome`; see ADR 0024 |

In `06-session-journal.md`, the "Exception" paragraph gains the cutoff, and the `step_intent` kinds are listed: `connect`, `cooler`, `filter`, `exposure`, `goto`, `flip`, `tracking_on`, `tracking_off`, `guide`, `dither`, `guide_stop`, `stop`. A cutoff adds `reason: "cutoff"`. A "flip" is one `flip` step; its centering go-tos are separate `goto` steps.

### Driver restarts (#42)

```
indiserver -r 0 -v indi_eqmod_telescope indi_asi_ccd indi_asi_wheel
```

At v2.2.6 the default is [10 restarts](https://raw.githubusercontent.com/indilib/indi/v2.2.6/indiserver/Constants.hpp); `-r` [sets the limit](https://raw.githubusercontent.com/indilib/indi/v2.2.6/indiserver/indiserver.cpp); when a driver closes, the server sends `delProperty` and [restarts it only below the limit](https://raw.githubusercontent.com/indilib/indi/v2.2.6/indiserver/DvrInfo.cpp). The limit applies to **all** drivers, and without a FIFO the server exits once no driver is left. The core treats a mount `delProperty` as unknown and says the mount may still be moving. See [ADR 0025](adr/0025-no-automatic-driver-restart.md). The same command replaces the one in `01-indi.md`, "Running".

This does not govern the EQMod driver's **own** reconnect after a communication error ([02](02-mount.md#why-a-reconnect-is-not-enough)).

### Failed solve during post-flip centering

The flip succeeds or fails on the go-to, pier side and tracking ([ADR 0011](adr/0011-confirmed-meridian-flip.md)). A solve commands nothing. So:

- flip checks pass: `step_outcome: done` for `flip`; the mount stays known;
- solve fails: [ADR 0023](adr/0023-behavior-on-a-failed-solve.md) applies (one wider retry of the same frame, then stop and ask); no slew, no sync, no guiding, no exposure;
- a centering **go-to** that fails still makes the mount unknown.

Which failures in the flip step make the mount unknown is stated in [02](02-mount.md#the-step). See [ADR 0026](adr/0026-failed-solve-after-a-flip.md).

**A gap this exposed:** the cutoff of [ADR 0011](adr/0011-confirmed-meridian-flip.md) does not cover a mount after a confirmed flip. While the sequence waits, the mount tracks on the second side toward the horizon. **Decided on issue #8** and settled by [ADR 0037](adr/0037-second-side-tracking-limit.md): an automatic limit at `H_end`, an operator-set latest hour angle on the second side, with no default, using the same coordinated cutoff. An unknown mount gets no command.

## Bench checks

All **not checked on hardware**. Record versions; never record serials, coordinates, names or the token.

### A1. `bench`: Keeping the Mac awake during a session
**Equipment:** the reference Mac. Needs PR 13.
1. On mains, lid open, set a short sleep time, start a session with fakes, wait past it. Run `pmset -g assertions`.
2. Repeat on battery.
3. Close the lid; separately choose Sleep.
4. Kill the core with `kill -9`; run `pmset -g assertions` again.

**Record:** macOS version; assertions listed; whether it slept in each case; whether `caffeinate` and its assertion went away; what the interface showed after wake.

### A2. `bench`: The interface from the tablet
**Equipment:** Mac, tablet, home network. Needs PR 12.
1. Switch on wider access. Record any macOS firewall prompt.
2. Log in from the tablet. Try without and with a wrong token.
3. Lock the tablet for 10 minutes, toggle Wi-Fi, restart the core.
4. Open seven tabs.
5. With a mount configured (the mount walkthrough of [section 7](#7-the-interface) will do), press Stop and wait for its result. Switch off the tablet's Wi-Fi, press Stop, switch it on and reload the page: the result is marked as perhaps an earlier press's ([ADR 0071](adr/0071-keep-the-last-stop-press-over-a-reload.md)).

**Record:** browser and version; whether the stream resumed and showed current state; stale prompts refused; time for a preview to appear; behavior with seven tabs; whether the result was still marked after the reload. (Command IDs: also [06, #6](06-session-journal.md#6-command-ids-from-the-tablet-over-plain-http).)

### A3. `bench`: Losing a driver with `-r 0`
**Equipment:** Mac, EQ6-R Pro, ZWO camera. **Safety:** attended, far from limits, hand on the mount power switch.
1. Start with the command above. While tracking, kill the EQMod driver process. Watch the axes for 5 minutes.
2. Record what the server and PHD2 do, and whether anything restarts or reconnects it.
3. Stop and restart the server; watch the axes; connect; read tracking, lights and position.
4. Without the mount moving, kill all three drivers.

**Record:** messages received, whether the axes kept moving and stopped on server restart or reconnect, whether the server exited in step 4.

### A4. `bench`: Capture timing and preview cost with real frames
**Equipment:** Mac on mains, ASI1600MM Pro, capped. Needs PRs 11 and 12.
1. Take 50 full frames with no client, then 50 with the tablet connected and then with its screen locked mid-run.

**Record:** time between frames in each run, preview time and size, memory and CPU of `postvorta`.

## Not verified

- That anything here builds or works; no code exists.
- Transitive dependencies and their licenses; minimum Rust version of the whole set.
- The coordinate library ([00](00-prior-art.md#rust-crates) names `erfars` "if needed"; how it obtains ERFA is still unconfirmed here).
- That `caffeinate` exists unchanged on the reference Mac's macOS, and that its assertions behave as the man page and QA1340 say there.
- Tablet browser behavior: event streams, cookies over plain HTTP, background tabs.
- Whether macOS asks for firewall permission when the core listens beyond loopback (bench #31 is separate; #96).
- The INDI sources were read through a summarizing fetch tool. Whether any driver or client connects a restarted driver by itself: the v2.2.6 [base device](https://raw.githubusercontent.com/indilib/indi/v2.2.6/libs/indibase/defaultdevice.cpp) does not; the EQMod file was only partly read (no startup connect seen); PHD2 was not checked.
- Whether stopping `indiserver` disconnects the mount and stops its motors (bench A3).
- Whether the installed server is v2.2.6, and the core has no known way to read its `-r` value over INDI.
- The EQ6-R Pro's INDI device identity ([02](02-mount.md#not-verified)); roles use the configured device name until that is settled.
- Size of a snapshot for a long session.

## Decisions

ADRs [0024](adr/0024-cutoff-without-a-journal-record.md) to [0036](adr/0036-configuration-and-data-locations.md).
