# Mount control, the meridian flip and centering

Charter part C. Projects and documents checked on **2026-12-05**. Nothing here was run on hardware or a simulator. Every statement about behavior comes from reading source or vendor documents, and is **not checked on hardware**.

## TL;DR

**Recommendation:** drive the mount only with go-to commands through `indi_eqmod_telescope`. Center by offset without sync. Make the flip a core step that re-sends the target after the meridian and requires a pier-side change. Treat every restart or reconnect as unknown.

The findings that shape the design:

1. **Nothing found stops the mount when the computer is gone.** The motor protocol has no watchdog or limit command. The driver's horizon limits work only while the driver runs. Keep assuming nothing protects the rig.
2. **A go-to can flip the mount.** The driver chooses the pier side from the target's hour angle at each go-to. After a target crosses the meridian, *any* go-to to it, including a small centering correction, changes sides.
3. **"Not tracking" can be wrong.** From the source, a restarted driver does not read running motors into its tracking state. It can report tracking off while the axes turn.
4. **A confident position can be fiction.** Pier side and coordinates come from step counts and an assumed start position. Moving an axis by hand with the clutch loose is not counted.
5. **The driver reconnects by itself** after a communication error and re-initializes the mount. A connection that came back is still unknown.
6. **A refused guide pulse looks like a finished one** (the property goes Idle, not Alert).
7. **`Sync` builds a pointing model in the driver** by default. It does not just correct one position.

## Sources and versions

| Source | State on 2026-12-05 | License |
| --- | --- | --- |
| [indi-eqmod](https://github.com/indilib/indi-3rdparty/tree/6cb899c3f52520661a7c567a9686794895885b3e/indi-eqmod) | last commit to the directory `6cb899c` (2026-11-19); repository release v2.2.6 (2026-12-01); driver version 1.5 | `eqmodbase.cpp` header: GPL-3.0-or-later. A separate program, never linked. |
| [INDI core](https://github.com/indilib/indi) | release v2.2.6 (2026-12-01); files read from `master`, except the go-to answers of section 1, read at tag v2.2.6 | not re-checked here |
| [Sky-Watcher Motor Controller Command Set](https://inter-static.skywatcher.com/downloads/skywatcher_motor_controller_command_set.pdf) | listed as 25-08-2021 on the [vendor page](https://skywatcher.com/download/manual/application-development/) | vendor document |
| [EQ6-R instruction manual](https://inter-static.skywatcher.com/downloads/neq6-r.pdf) | edition `EQ6-R-S-31091815V1-EN` | vendor document |
| [PHD2](https://github.com/OpenPHDGuiding/phd2) | latest release v2.6.14dev1 (2026-08-30); `scope_indi.cpp` read from `master` | not checked here |
| [KStars/Ekos](https://github.com/KDE/kstars) (comparison only) | last commit `a2e1734` (2026-12-04) | `meridianflipstate.cpp`: GPL-2.0-or-later |
| [ASTAP](https://www.hnsky.org/astap.htm) | page lists v2026.11.29 (Windows, Linux), v2026.11.12 (macOS) | see part E |

Short names below: [base.cpp] = `eqmodbase.cpp`, [sky.cpp] = `skywatcher.cpp`, [tel.cpp] = INDI `inditelescope.cpp`.

[base.cpp]: https://github.com/indilib/indi-3rdparty/blob/6cb899c3f52520661a7c567a9686794895885b3e/indi-eqmod/eqmodbase.cpp
[sky.cpp]: https://github.com/indilib/indi-3rdparty/blob/6cb899c3f52520661a7c567a9686794895885b3e/indi-eqmod/skywatcher.cpp
[tel.cpp]: https://github.com/indilib/indi/blob/master/libs/indibase/inditelescope.cpp
[tel.cpp v2.2.6]: https://github.com/indilib/indi/blob/v2.2.6/libs/indibase/inditelescope.cpp

## 1. What the EQMod driver reports and accepts

### Connection

- The driver's initial connection settings are network (UDP, `192.168.4.1:11880`) ([base.cpp], `initProperties`). For this rig the operator must select the serial port.
- **How the Mac reaches the mount (#57).** There are two paths; check which one your mount has.
  - **A mount with a USB port:** connect a USB cable to it directly.
  - **The earlier EQ6-R Pro has no USB port.** Connect an EQMOD (EQDirect) USB-to-RJ45 cable to the HAND CONTROL socket, with the hand controller unplugged. **Never use a network console cable**, which is a different cable that fits the same plug. The baud rate for the cable path is **unconfirmed**: forum posts say 9600 (see [01-indi.md](01-indi.md#mount-usb-serial)), and bench check B1 is where to confirm it.
  - **Name the mount's port.** Another USB serial device on the Mac, a powerbox for example, also appears as a `/dev/cu.usbserial-*` port. Select the mount's port by hand in the driver; never take the only or the first one.
- Connecting initializes the controller if it is not already initialized. Disconnecting sends a stop to both axes and ignores errors ([sky.cpp], `Init`, `Disconnect`). **So `CONNECTION=DISCONNECT` is a tracking change**, and the core never sends it as cleanup.

### Properties the core uses

| Property | Meaning | Notes |
| --- | --- | --- |
| `EQUATORIAL_EOD_COORD` | position and go-to or sync command, RA in hours, Dec in degrees, [epoch of date](https://docs.indilib.org/drivers/standard-properties/) | Busy while slewing or parking, Ok while tracking, Idle while stopped or parked ([tel.cpp], `NewRaDec`). Out-of-range values are ignored with no reply. A go-to while parked is refused with Alert ("Go-to answers", below). |
| `ON_COORD_SET` | what the next coordinate means: `SLEW`, `TRACK`, `SYNC` | Shared with every client. Set it before **every** coordinate command; a leftover `SYNC` turns a go-to into a sync. |
| `TELESCOPE_PIER_SIDE` | `PIER_WEST` (pointing east), `PIER_EAST` (pointing west) | Read-only. Both switches off means unknown ([tel.cpp]). |
| `TELESCOPE_TRACK_STATE`, `_MODE`, `_RATE` | tracking on or off; sidereal (default), solar, lunar, custom | Disabling stops both motors. |
| `TELESCOPE_PARK` and park position/option | park and unpark | See below. |
| `TELESCOPE_ABORT_MOTION` | stop | Stops both motors and ends tracking. |
| `RASTATUS`, `DESTATUS` | lights read from the controller each poll: `*Initialized`, `*Running`, `*Goto`, `*Forward`, `*Highspeed` | The truth about motion. Once initialized, `Running` is **Ok when running and Busy when stopped** ([sky.cpp], `GetRAMotorStatus`). Fakes must copy this. |
| `TIME_LST` (`LST`) | local sidereal time used by the driver | Published from the status poll ([base.cpp], `ReadScopeStatus`). |
| `TARGETPIERSIDE` | `AUTO`, `PIER_WEST`, `PIER_EAST` | The driver warns that forcing a side prevents a flip and may cause collisions. The core requires `AUTO` and never changes it. |
| `TELESCOPE_TIMED_GUIDE_NS`, `_WE`, `GUIDE_RATE` | guide pulses | Section 6. |

Declared capabilities are park, sync, go-to, abort, time, location, pier side, track rate, track mode and track control ([base.cpp], constructor). **There is no flip capability.**

### Go-to answers

From INDI's `libs/indibase/inditelescope.cpp` at tag v2.2.6 ([tel.cpp v2.2.6]), read and not run:

- A go-to the driver accepts sets `EQUATORIAL_EOD_COORD` to Busy. One it refuses, including a go-to while parked, sets it to Alert.
- Position updates (`NewRaDec`) carry the state of the tracking state: Idle when parked or idle, Busy while slewing, Ok while tracking.

So the adapter takes an Idle or Ok update that comes before Busy as a position update, not as the answer. Alert ends the go-to as Failed at any time. After Busy, Ok is Done and Idle is Unknown. A go-to with no such answer by its deadline is Unknown. A failed or unknown go-to, and an Alert, make the mount unknown (section 5).

What indi-eqmod adds to the base class is not checked on hardware ("Not verified").

### Tracking and rates

- Tracking is a host-side state in the driver. It starts as Idle ([tel.cpp], `initProperties`). Nothing found on connect sets it from motors that are already running, and `Init` neither stops nor adopts them ([base.cpp]; [sky.cpp], `Init`). This is an inference from source: **bench check 4**.
- While the state is Idle, the driver refuses guide pulses and `Sync`, and its horizon-limit abort for tracking does not apply.
- A go-to ends in tracking if the mount was tracking before or `ON_COORD_SET` is `TRACK` ([base.cpp], `ReadScopeStatus`).

### Pier side: derivation and reliability

- Derived from the **Dec axis position only**. In the northern hemisphere, a Dec axis angle above 90° and up to 270° gives `PIER_EAST`, else `PIER_WEST` ([base.cpp], `EncodersToRADec`). Southern-hemisphere logic is mirrored.
- The "encoder" is a count of motor steps (or motor-shaft encoder ticks) ([command set §3](https://inter-static.skywatcher.com/downloads/skywatcher_motor_controller_command_set.pdf)). The [manual §2.1](https://inter-static.skywatcher.com/downloads/neq6-r.pdf) says the axes can be rotated by hand with the clutches loose. Inference: such motion is not counted.
- On a freshly powered, unparked mount, the driver writes the home value to the Dec axis, which assumes the mount physically is at home. If parked, it writes the saved park counts to both axes ([sky.cpp], `Init`).
- Home (Dec axis at 90°) sits on the east/west boundary, so the side reported at home carries no information.
- Tracking past the meridian does not move the Dec axis, so the side does not change until a go-to flips.

Verdict: reliable only as far as the counts have been continuous since a correct home or park position. The core cannot verify that from INDI.

### Horizon and meridian limits

- **Horizon limits** ([scope-limits.cpp](https://github.com/indilib/indi-3rdparty/blob/6cb899c3f52520661a7c567a9686794895885b3e/indi-eqmod/scope-limits/scope-limits.cpp)) are minimum-altitude points by azimuth, with separate abort switches for tracking, slew and go-to. With no points, the minimum is 0°. They are a floor in alt/az, not an hour-angle limit, and cannot express a counterweight-up or tube-to-tripod limit high in the sky.
- **RA limits** are applied to go-to targets: about 105° of RA axis either side of the zero position ([base.cpp], `Goto`). A target outside them is rejected **and the driver calls `Abort()`, which stops tracking**. Nothing found applies them while tracking.
- No meridian tracking limit was found in the INDI driver. The Windows ASCOM EQMOD's limit features are a different program.

### Parking

- Park slews to stored axis counts and sets parked only after the motors stop within a threshold. Unpark only clears the flag; it does not start tracking ([base.cpp], `Park`, `UnPark`, `ReadScopeStatus`).
- Parked state and position persist in `~/.indi/ParkData.xml`, keyed by device name. With no data, the mount counts as unparked ([tel.cpp], `LoadParkData`, `InitPark`).
- The default park position is home: pointing at the pole, weights down ([base.cpp], `saveInitialParkPosition`).
- A stored "parked" says where the mount was left, not where it is now.

The alpha does not park or unpark by itself.

## 2. When the computer is gone

**Nothing was found that stops tracking. Assume nothing does.**

- Firmware: in speed (tracking) mode the host sends "Start" and must send "Stop" to end it ([command set §2](https://inter-static.skywatcher.com/downloads/skywatcher_motor_controller_command_set.pdf)). The command list has no watchdog, timeout, limit or pier-side command (§5). The one automatic stop in the manual is on **low supply voltage** ([manual §4.4](https://inter-static.skywatcher.com/downloads/neq6-r.pdf)).
- Driver: no watchdog in [sky.cpp]. A clean disconnect stops the motors. A sleeping or crashed Mac, a killed process or a pulled cable cannot deliver that stop.
- Core gone but INDI server and driver alive: tracking continues. Horizon limits, if configured with abort-on-track, can still stop it, within the limits of section 1.
- Guide pulses are timed by the driver on the host ([base.cpp], `GuideNorth` and related). Inference: if the host dies during a pulse, the axis keeps the altered rate.

For the charter: rule 1 stays as written. The "Supervised only" limitation says that nothing was found in the firmware or driver that stops the mount, pending bench check 3.

EQMod horizon limits may be recommended to operators as an optional partial backstop that works only while the driver runs. They are not protection.

## 3. The meridian flip

### Trigger and sides

A go-to computes `ha = rangeHA(RA − LST)`, the negative of the hour angle. `ha < 0` (target west) selects `PIER_EAST`, otherwise `PIER_WEST` ([base.cpp], `EncoderTarget`). The switch point is exactly the meridian, evaluated on the target **after** the driver's sync corrections. A flip is therefore a go-to to the same target, sent after it has crossed.

The core defines hour angle `H` as the signed difference `LST − RA_of_date`, normalized to −12 h ≤ `H` < +12 h:

```
H = ((LST − RA_of_date + 12 h) mod 24 h) − 12 h      (mod returns a value from 0 h up to, not including, 24 h)
```

| `RA_of_date` | `TIME_LST` | raw difference | `H` |
| --- | --- | --- | --- |
| 23:59 | 00:05 | −23:54 | +00:06 (6 minutes past the meridian) |
| 00:05 | 23:59 | +23:54 | −00:06 (6 minutes before it) |

Negative is before the meridian, positive is past it. The meridian guard, flip eligibility, the exposure budget and the tracking cutoff all use this `H`, never the raw difference. LST comes from `TIME_LST`, so the core needs no site coordinates. RA is the intended target's, not the mount's reported RA, except where the tracking cutoff has no target ([ADR 0044](adr/0044-first-side-cutoff-without-a-target.md)).

Charter rule 2 covers flipping on the current target. A go-to to a new target that changes pier side is not a meridian flip under that rule: the operator starts or approves it, and the core shows the expected pier side beforehand and verifies it afterward.

Three operator settings, in time past the meridian:

- `H_min`: earliest point the flip is offered. It must clear pointing error and corrections so the go-to really selects the other side. Default 5 minutes past the meridian, adjustable. This is a margin chosen by design, not a measured figure.
- `H_max`: latest point the rig may track on the first side. Measured on the rig (bench check 7). No safe default exists, so there is none: the sequence refuses to start until the operator sets the measured value. The operator approves it at session start.
- `H_end`: latest point the rig may track on the second side ([ADR 0037](adr/0037-second-side-tracking-limit.md)). Measured on the rig, with no default, and approved at session start with `H_max`. The sequence refuses to start without it, if it is 12 hours or more, or if `H_end − L` is not later than `H_max`.

### Time budget

Let `L` be the cutoff lead (below) and `T_max` the seconds until `H` reaches `H_max − L`: `(H_max − L − H)` in hours times about 3590 s of clock time. Zero or less means no time is left. Before each exposure, **after** dithering and settling:

```
start only if exposure_time + margin <= T_max      (while on PIER_WEST with the target to be flipped)
```

`margin` covers exposure start latency and clock/poll error. Download and save need no tracking limit. If a frame does not fit, the sequence pauses and says so. It waits until `H >= H_min` and then asks for confirmation. A confirmation that arrives early is not queued.

On `PIER_EAST` with a known mount the same rule holds against `H_end − L`, for every exposure: lights, centering images, darks and bias ([ADR 0037](adr/0037-second-side-tracking-limit.md)), except that a dark or bias is not held to it while the mount is known and stopped ([ADR 0046](adr/0046-darks-and-bias-on-a-stopped-mount.md)). A go-to expected to end on that side with its target at or past `H_end − L` is refused.

### Tracking cutoff

Without a confirmed flip, including while the sequence is paused or finished, the core turns tracking off no later than `H_max` if the state is known. Stopping tracking is not a flip or a slew, and it is the only protection besides the operator. In an unknown state the core only alerts. Each of the cutoff's commands has a `step_intent` and `step_outcome`; see [ADR 0024](adr/0024-cutoff-without-a-journal-record.md).

One tracking-off command is not enough while guiding. In the driver, turning tracking off ([base.cpp], `SetTrackEnabled`) leaves the timer of a pending RA guide pulse running, and its callback (`timedguideWECallback`) then restarts the RA motor. This is source reading, not checked on hardware (bench check 9). The cutoff therefore starts at `H = H_max − L`:

1. Withdraw any flip offer. Stop PHD2 guiding and dithering (part D) and wait for PHD2 to confirm it.
2. Wait until neither `TELESCOPE_TIMED_GUIDE_NS` nor `_WE` is Busy.
3. Turn tracking off.
4. Confirm that tracking is off and both `Running` lights show stopped, and that they stay so for longer than the longest pulse the setup allows.

If step 1 or 2 has not finished when `H` reaches `H_max`, the core still sends tracking off then, and alerts. If step 4 fails, the core alerts the operator that the mount may still be moving and treats it as unknown.

`L` must cover steps 1 to 4. Its value is not set here: it depends on how PHD2 stops (part D) and on bench check 9. The sequence refuses to start unless `H_min` is earlier than `H_max − L`.

`postvorta-motion` implements the cutoff as a run that the caller ticks (`MotionGate::cutoff`, `Cutoff::tick`), at least once a second. Where the text leaves room, it does this (design; nothing here is checked on hardware):

- **Settings.** `H_min` defaults as above; `H_max`, `H_end` and `L` have none, and a missing one refuses (`Proposal::new`). The operator approves the `H_max` and `H_end` shown (`Proposal::approve`), and only the resulting `Plan` starts a cutoff or a budget check. `L` has to be longer than the hold below plus two journal waits (4 seconds), because the doc requires it to cover steps 1 to 4.
- **Target.** The cutoff follows the gate's go-tos, so a sequence hands it nothing. It goes by the target itself, not the coordinates corrected for the pointing error ([ADR 0012](adr/0012-center-by-offset.md)). Only the go-tos since the operator last confirmed the mount count. Of several targets, the one furthest past the meridian counts. While a go-to is under way the earlier targets count, and its own counts from the moment it is over, however it ended; only reports that show it ended drop the earlier ones, so a go-to that fails or is stopped leaves both limits in force until the operator confirms the mount. A go-to refused before it is begun changes nothing. The window does not open while the mount is unknown. Once it has opened, the cutoff keeps the targets it had then.
- **Second side.** The mount is exempt from the first-side limit only while it is known and reports `PIER_EAST`, settled. The operator's confirmation is enough: no go-to has to have ended ([ADR 0044](adr/0044-first-side-cutoff-without-a-target.md)), so a restart after a flip is not cut off. On `PIER_WEST`, with a pier side or position that is unknown or not settled, and with an unknown mount, the limit applies, whatever side a go-to was expected to end on. So a pier side that stops being settled on a target past the limit makes the cutoff due, with an alert; the mount is then unknown. While a go-to is under way, the exemption is the one it began with, and its own target is not yet counted: otherwise a go-to to a target past the limit would be withdrawn before the mount could report the second side. A pier side the driver reports wrongly as east leaves the mount with no first-side limit ([#58](https://github.com/ceebeelabs/postvorta/issues/58)). The mount is then limited by `H_end` instead.
- **Second side's limit.** While the mount is known, reports `PIER_EAST` and is not known to be stopped, the same four steps start at `H = H_end − L` and tracking off is sent by `H_end` ([ADR 0037](adr/0037-second-side-tracking-limit.md)). `H` is that of the last go-to's target, and without one that of the reported RA; a target given to the cutoff does not count. A go-to under way keeps the side it began on. A cutoff that has ended watches again after the operator confirms the mount; what it refuses stays refused unless that confirmation stands it down (below). `MotionGate::second_side` gives what the operator sees: the hour angle, the limit and the time left; the alert that Postvorta will not stop tracking, for an unknown mount or one with no approved settings; or how the cutoff ended. The interface shows it while a cutoff is running, and an alert while none is. A running sequence pauses once for the cutoff and says whether tracking was confirmed off.
- **No new target.** Darks, bias, a pause and a finished sequence move nothing, so the last go-to's target stays. A target the caller gave the cutoff (`start_mount_with_cutoff`) counts until a go-to is over, or the mount is confirmed after becoming unknown; a sequence's (`start_guided_mount_with_cutoff`) is given none.
- **No target.** A mount that tracks with no target, a confirmed one with no go-to since among them, is timed from the RA of date it reports ([ADR 0044](adr/0044-first-side-cutoff-without-a-target.md)). During a go-to from such a mount, the RA reported before it counts. A mount that does not track has no limit from its position. A position that is not settled is no exemption: the RA last read stays, for the alerts, and the mount is unknown.
- **Time.** `H` is taken from the mount's `TIME_LST` and the RA above, and carried forward with the clock between reports at 3590 seconds of clock time for each hour of hour angle, which is slightly fast: the window opens a little early, never late.
- **Step 1.** PHD2's `stop_capture`, skipped without PHD2 and when it already reads `Stopped`. Once the window has begun, the gate refuses a go-to, tracking on, `guide` and `dither`; an operator's Stop and tracking off stay allowed. Standing the cutoff down lifts this.
- **Standing down** ([ADR 0048](adr/0048-standing-down-a-tracking-cutoff.md)). Only a finished cutoff, and only on the operator's word that the mount is stopped: confirming an unknown mount that reports tracking off and both axes stopped (`MotionGate::confirm_state`), or answering the question for one already known to be stopped (`MotionGate::ask_stand_down`, `stand_down`). Nothing is sent. Earlier targets no longer count, and the cutoff watches again. A mount confirmed tracking keeps the refusals, with the limit and its alerts checked anew. The confirmed flip stands it down too once it is built ([#138](https://github.com/ceebeelabs/postvorta/issues/138)).
- **A new cutoff replaces a held finished one.** A finished cutoff that has not been stood down is held, and its report with it. If the mount is then confirmed tracking past its limit, the cutoff acts again (`MotionGate::cutoff_begins`): its report, with the next number and its steps pending, replaces the held one, and it ends as the first did. The refusals (go-to, tracking on, `guide`, `dither`) hold throughout, from the held report through the new cutoff's. [ADR 0048](adr/0048-standing-down-a-tracking-cutoff.md) does not say this in as many words, and [ADR 0052](adr/0052-finished-cutoff-carries-to-the-next-session.md) does not either; this is what the code does, and it is the safe reading. Not checked on hardware.
- **Step 2.** Both pulse properties settled. One that is Busy, Alert or unreadable is not.
- **Step 3.** Sent when step 2 holds, or when `H` reaches the limit (`H_max` or `H_end`) whatever the earlier steps are doing, with an alert for what had not finished. A mount that already reads stopped is sent nothing.
- **Step 4.** The state machine has to show tracking off and both axes stopped, for longer than its status timeout (which has to exceed the longest pulse). A report that breaks this makes the mount unknown, with an alert. Tracking off is never repeated: once the switch reads off, the driver sends the motors nothing for it, so it cannot stop an axis that a pulse restarted (source reading, copied by the fake).
- **Journal.** Per [ADR 0024](adr/0024-cutoff-without-a-journal-record.md), the intent is submitted first, and the command goes out when it is synced, when the write fails, after 2 seconds, or at the limit, whichever is first; a command sent with its intent unsynced after 2 seconds is alerted as unrecorded.
- **Unknown mount.** Nothing is sent, PHD2's stop included; one alert says so when the window is due and one at the limit. A window that falls due while the mount is unknown does not open: after the operator confirms the mount it is judged from what counts then. One that opened while the mount was known goes on from where it is. While the mount is unknown, a cutoff that has not seen tracking off is said as not confirmed, with the advice to check the mount, not as still to come (`MotionGate::cutoff_said`).
- **Budget.** `MotionGate::exposure_room` applies the "start only if" rule from the mount's own sidereal time, after settling: against `H_max − L` on the west side, and against `H_end − L` on the east side (`MotionGate::second_side_room`, which darks, bias and centering images use). An unknown mount or unsettled reading is a refusal; a dark or bias with an unknown mount is taken, as the rule is for a known one, and so is one with a mount that is known and stopped ([ADR 0046](adr/0046-darks-and-bias-on-a-stopped-mount.md)). A dark or bias is checked again right before the exposure is sent, by the mount as it is then; no deadline from the first check carries over. `postvorta_core::budget::fits` gives the proof that `Capture::light_fitting` needs. The go-to refusal applies once the gate has the approved settings (`MotionGate::set_plan`, which starting the cutoff does).

**No go-to between the meridian and the flip.** While on `PIER_WEST` with `H >= 0` (plus a margin before 0), the core refuses centering or any other go-to to that target, because it would flip. Guiding and dithering by pulses are unaffected. The gate reads "that target" as a target within the arrival limit of the position the mount reports, and the margin as a setting without a default (`Limits::meridian_margin`); a go-to to any other target is a new target, and needs the operator's approval of its side if the side changes. A new target within the margin of the meridian, on either side, has no predicted side: the sign of its hour angle does not decide it, because the driver's sync corrections and the pointing error can put the mount on either side. `predict` reports no expected side, and the go-to is refused with nothing sent unless the operator approved a side for it (`approved_side`, either side). The reports are then checked against that side. The refusal for the target the mount already points at is unchanged, and approval does not open it. A go-to whose reports show the mount tracking on another side, or beyond the arrival limit of the target, ends as unknown when that is seen, not at the deadline; nothing is retried. The fake mount's go-to limit is a scripted hour angle (`set_mount_goto_limit`), because how the driver's RA limit maps to the hour angle is not verified.

### The step

1. Preconditions: state known; not parked; `TARGETPIERSIDE=AUTO`; pier side `PIER_WEST`; tracking; `H >= H_min`; no exposure running.
2. The operator confirms this one flip. The confirmation expires if any precondition changes.
3. Stop guiding (part D) and wait until neither guide pulse property is Busy.
4. Append and sync `step_intent` (kind `flip`) before sending; after the checks append `step_outcome`: `done`, `failed` or `unknown`.
5. Set `ON_COORD_SET=TRACK`; send the target, freshly converted to epoch of date.
6. Wait for `EQUATORIAL_EOD_COORD` to go Busy, then Ok, within a timeout.
7. **Confirm all of:** pier side is exactly `PIER_EAST`; tracking state on; both `Initialized` lights Ok and `RARunning` Ok.
8. Center again from a zero offset (pointing error differs between sides).
9. Resume guiding (part D). Resume the sequence only after centering succeeds. A failed `guide` or `dither`, here or at any other time, pauses the sequence and does not by itself make the mount unknown ([ADR 0038](adr/0038-failed-guiding-keeps-mount-known.md)).

A refusal before the go-to is sent sends nothing and does not by itself make the mount unknown, so a mount that was known stays known (a mount that has become unknown before the final checks stays unknown and the flip is refused): PHD2 not reading stopped after the stop in step 3, guide pulses still Busy after the wait in step 3, or the `step_intent` of step 4 not written or synced. After that, a failure or timeout in steps 5 to 7, or a motion command that does not reach its expected end (a centering go-to in step 8 included), stops the sequence and makes the mount unknown. A solve that fails, times out or is canceled during step 8 does not: the `flip` step has already ended `done`, [ADR 0023](adr/0023-behavior-on-a-failed-solve.md) applies, the mount stays known, and guiding and the sequence do not resume ([ADR 0026](adr/0026-failed-solve-after-a-flip.md)). **No automatic retry of the flip.** A plate solve alone never confirms a flip, because both sides can point at the same sky.

### Comparison with Ekos (not a specification)

Ekos plans a flip from an hour-angle offset, treats an unchanged pier side as failure and retries after 4 minutes, up to a 1 hour delay. With unknown pier side it assumes the flip completed ([meridianflipstate.cpp](https://github.com/KDE/kstars/blob/master/kstars/ekos/manager/meridianflipstate.cpp)). Its handbook describes the flip as [unattended](https://kstars-docs.kde.org/en/user_manual/ekos.html). Postvorta differs on all three: confirmation, no retry, unknown is a stop.

## 4. Centering and coordinates

### Frames

| Value | Frame |
| --- | --- |
| Target (stored, shown) | J2000 |
| ASTAP solution (`CRVAL1`, `CRVAL2`, degrees, image center) | J2000 ([ASTAP page](https://www.hnsky.org/astap.htm), `.ini` section) |
| Mount commands and reports (`EQUATORIAL_EOD_COORD`) | epoch of date, RA in hours ([INDI](https://docs.indilib.org/drivers/standard-properties/)) |

The telescope base class does no J2000 conversion ([tel.cpp]) and none was found in the driver. **The client must convert.** The core converts in one place, the mount adapter, just before each command (and back for display). It applies what INDI's [`J2000toObserved`](https://github.com/indilib/indi/blob/master/libs/indicore/libastro.cpp) applies: precession, nutation and annual aberration. No refraction, proper motion or distortion correction (ASTAP's solution is also uncorrected for these).

Note units: ASTAP gives RA in degrees; INDI takes hours.

### Sync: what it changes

`Sync` is accepted only while tracking. It writes nothing to the motor controller; it changes **driver state** ([base.cpp], `Sync`). The defaults are `ALIGNSYNCMODE=ALIGNAPPENDSYNC`, `ALIGN_METHOD=EQMod Align` ([base.cpp]), and `ALIGNMODE=ALIGNNEAREST` ([indi_align_sk.xml](https://github.com/indilib/indi-3rdparty/blob/6cb899c3f52520661a7c567a9686794895885b3e/indi-eqmod/align/indi_align_sk.xml)).

- Each sync **appends a point**. Reported positions and go-to targets are then corrected by the nearest point ([align.cpp](https://github.com/indilib/indi-3rdparty/blob/6cb899c3f52520661a7c567a9686794895885b3e/indi-eqmod/align/align.cpp)). In a default build, an entry is also added to the INDI Alignment Subsystem database, which is [inactive by default](https://github.com/indilib/indi/blob/master/libs/alignment/MathPluginManagement.cpp).
- In `ALIGNSTANDARDSYNC` mode a single RA/Dec delta is replaced instead.
- Points are not saved automatically. A previously written `~/.indi/AlignData.xml` is loaded again.

How sync fails: one wrong solve or wrong epoch is kept and affects later go-tos near it, across targets. It changes the reported position, and near the meridian can change which side a go-to picks. Points left by another program already do this before Postvorta starts. Pier side itself is not changed by a sync.

### Offset without sync (default)

```
t  = target converted to epoch of date
c0 = t
repeat, up to N attempts:
    go to c_n; expose; solve; s = solution converted to epoch of date
    e = separation(t, s); if e <= tolerance: done
    if e grew compared with the previous attempt: stop
    c_n+1 = c_n displaced by the offset from s to t (computed on the sphere, not by raw RA subtraction)
```

The only state is the offset, held in the core, and discarded on a new target, flip, restart or unknown state. Nothing in the mount changes beyond the go-to itself.

How it fails: backlash or a residual the mount cannot resolve stops convergence; the error-growth and attempt bounds end it. The mount's reported position stays off by the pointing error, so the core does not treat it as where the telescope points. Every commanded coordinate is checked against the expected pier side before sending, and the side is checked after.

Proposed defaults (design choices, not measured): 5 attempts, 1 arcminute. The manual quotes pointing accuracy as ["up to 5 arc-minutes (RMS)"](https://inter-static.skywatcher.com/downloads/neq6-r.pdf).

The core reads any existing sync data (`ALIGNCOUNT`, `STANDARDSYNC`). If it finds sync points or a sync delta, it reports them and asks the operator to acknowledge them before the session. It never clears them automatically. Offset centering still closes the loop on the plate solve.

## 5. Restart and unknown state

### What the core reads (reads only, no commands)

`CONNECTION`, `TELESCOPE_PARK`, `TELESCOPE_TRACK_STATE`, `RASTATUS`, `DESTATUS`, `TELESCOPE_PIER_SIDE`, `EQUATORIAL_EOD_COORD` and its state, `TIME_LST`, `TARGETPIERSIDE`, `ON_COORD_SET`, sync data, and the states of `TELESCOPE_TIMED_GUIDE_NS` and `TELESCOPE_TIMED_GUIDE_WE` (Busy while a guide pulse is being timed; the cutoff waits on them, section 3). The state machine does not judge them: pulses are normal while tracking.

`EQUATORIAL_EOD_COORD` is only re-sent when it changes beyond a threshold ([tel.cpp]), so its age is not a liveness test. Use `TIME_LST` or the status lights.

### The mount is unknown when

1. The core has just started, whatever the driver reports.
2. The connection to the INDI server was lost, or `CONNECTION` left Ok at any time, even if it came back.
3. A motion, park, track or sync command did not reach its expected end: timeout, no reply, Alert, abort, or a `step_intent` with no `step_outcome` of `done`.
4. A required property is missing, or in Alert; pier side has zero or two switches on; status updates have stopped.
5. Reports contradict the current motion phase (below), or an axis is not initialized.
6. Something changed that no command from the core explains: pier side, park state, tracking state, a go-to starting, or the position jumping.

Which reports agree depends on what the core has commanded. During a slew the INDI telescope base reports tracking off ([tel.cpp], `NewRaDec`) while the motors run.

| Motion phase | Expected | Unknown if |
| --- | --- | --- |
| Stopped, no command in progress | tracking off, both axes stopped | either axis is running |
| Tracking, no command in progress | tracking on, `RARunning` Ok | `RARunning` shows stopped |
| Go-to or flip the core sent, until its expected end or timeout | `EQUATORIAL_EOD_COORD` Busy; tracking may read off while either axis runs; pier side may change | it does not end as expected (item 3) |
| Tracking off or Stop the core sent, until confirmed or timeout | axes may still be running | they have not stopped by the timeout |

The exception for a go-to or stop starts with the core's own command and ends with it. The same reports with no such command, including after a core restart, are unexplained motion. The timing of these reports is not checked on hardware (bench checks 7 and 9).

In the unknown state the core sends **no** slew, sync, park, unpark, track change, guide pulse, disconnect or automatic abort. It may read, save frames and solve.

### Leaving it

The interface shows the raw reports (including "unknown" and "busy"). The operator looks at the mount, confirms its position and pier side match, and confirms. A plate solve without motion can support this. Confirmation is accepted only if the reports are complete and consistent, and it is never carried across a restart. If the reports are wrong, the operator fixes the mount (for example returns it to home) outside the core.

An operator-pressed **Stop** may send an abort in any state, including unknown: the press is the operator's confirmation. The core never aborts on its own in the unknown state, and the state stays unknown afterward.

### How the state machine reads these

`postvorta-motion` implements the above. Where the text leaves room, it does this (design; nothing here is checked on hardware):

- **Stopped updates:** the sidereal time has not changed for longer than a timeout. The driver reads nothing while it times a guide pulse (a source reading, copied by the fake), so the timeout has to be longer than the longest pulse.
- **Position jumps:** the position moved by more than a limit between two reports, comparing right ascension while tracking and hour angle while stopped. The driver sends the sidereal time of a poll before the position, so each position is compared with the time it was reported at. Where its Idle or Ok state changed, it is judged as during a tracking change. While tracking is being turned on or off, the declination holds and the right ascension may gain anything from nothing to the sidereal time that passed. Slow motion in steps below the limit is not noticed.
- Neither limit has a default; the caller gives both.
- **Tracking on** that the core sent is a phase of its own until the switch reads on and `RARunning` shows running.
- **A go-to** ends when the position has been Busy and then is Ok, not Idle, tracking is on, `RARunning` shows running and the pier side is the expected one.
- **Confirmation** waits for two changes of the sidereal time, so that one whole poll has passed. The count starts again when a command is sent, when it fails, when a Stop is answered and when a command's deadline passes unmet or unanswered, so that older reports are not confirmed. The wait also covers the sync point count, which reads 0 until the driver has loaded its file. A question the operator has not answered is withdrawn when the connection, park state, tracking state, motors, pier side or position change. The Dec motor of a tracking mount does not count, because guide pulses run it.
- A connection loss that is over before the next report has to be passed to the state machine by whoever reads the mount.

### Why a reconnect is not enough

After a communication error the driver disconnects, then reconnects by itself 2 seconds later and runs initialization again ([base.cpp], `abnormalDisconnect`). If the mount lost power meanwhile, initialization writes the home or park counts regardless of where the axes physically are (section 1).

## 6. Guide pulses

Path: **PHD2 → INDI server → `indi_eqmod_telescope` → serial/USB → motor controller.** In PHD2, choose the INDI mount, not "On camera".

PHD2 needs both timed-guide properties, reads `TELESCOPE_PIER_SIDE` and `EQUATORIAL_EOD_COORD`, and waits until the pulse property is no longer Busy ([scope_indi.cpp](https://github.com/OpenPHDGuiding/phd2/blob/master/src/scope_indi.cpp)). Its [manual](https://openphdguiding.org/man/Basic_use.htm) says pointing data lets it adjust calibration, including after a flip.

The driver needs:

- the device connected and its tracking state **on**; otherwise it sets both guide properties **Idle**, logs a warning and drops the pulse ([base.cpp], `ISNewNumber`). Inference: PHD2 sees this as completed. Part D and the core should check tracking state while guiding, not rely on an error;
- `GUIDE_RATE` (default 0.5 on both axes) and `PULSE_LIMITS` (minimum 10 ms; below 100 ms the driver times the pulse synchronously) ([indi_eqmod_sk.xml](https://github.com/indilib/indi-3rdparty/blob/6cb899c3f52520661a7c567a9686794895885b3e/indi-eqmod/indi_eqmod_sk.xml); [base.cpp]).

If PPEC is on, the driver turns it off during east/west pulses. The alternative path (guide camera ST4 port to the mount's AUTO GUIDE port, [manual §4.2](https://inter-static.skywatcher.com/downloads/neq6-r.pdf)) has its own rate setting and is not the alpha default. PHD2's INDI code can also slew the mount; part D should keep any PHD2 feature that does so out of a session.

## Good / Better / Best

**Good (alpha), as PR-sized pieces.** Each motion path carries a test for the allowed case and for the unknown-state refusal.

1. Coordinate types (J2000, of date) and conversion, tested against published reference values. (S)
2. Fake INDI mount reproducing the behaviors above: light polarity, tracking off during a slew, a pending RA pulse restarting the motor after tracking off, pier side chosen at go-to, Idle after driver restart, silent pulse refusal, auto-reconnect. (M)
3. Read-only mount state and the known/unknown state machine, with operator confirmation. (M)
4. Go-to with pier-side prediction, meridian guard, timeouts and Stop. (M)
5. Offset centering with attempt and growth bounds. (M)
6. Time budget, `H_min`/`H_max`, coordinated tracking cutoff by `H_max`. (M)
7. Confirmed flip step, including restart during a flip. (L)

**Better (follow-ups):** check image rotation changed by about 180° across a flip as a second confirmation; a minimum-altitude stop after the flip; guided setup of driver horizon limits.

**Best (follow-ups, out of alpha scope):** automatic flips; parking at sequence end; protection independent of the computer.

## Decisions

- [ADR 0010](adr/0010-unknown-mount-state.md): when the mount's state is unknown.
- [ADR 0011](adr/0011-confirmed-meridian-flip.md): the meridian flip step and its confirmation.
- [ADR 0012](adr/0012-center-by-offset.md): center by offset, without sync.
- [ADR 0013](adr/0013-coordinate-frames.md): coordinate frames and where they are converted.

## Bench checks

**Safety for all of them:** supervised, a hand on the mount's power switch, cables slack, start with no camera attached where possible, stop before any contact. Never record site coordinates or serial numbers. Record driver and INDI versions each time. The checks are filed as issues with the label `bench`: B1 is [#57](https://github.com/ceebeelabs/postvorta/issues/57), B2 is [#58](https://github.com/ceebeelabs/postvorta/issues/58), B3 is [#59](https://github.com/ceebeelabs/postvorta/issues/59), B4 is [#60](https://github.com/ceebeelabs/postvorta/issues/60), B5 is [#61](https://github.com/ceebeelabs/postvorta/issues/61), B6 is [#62](https://github.com/ceebeelabs/postvorta/issues/62), B7 is [#63](https://github.com/ceebeelabs/postvorta/issues/63), B8 is [#64](https://github.com/ceebeelabs/postvorta/issues/64), B9 is [#65](https://github.com/ceebeelabs/postvorta/issues/65), B10 is [#156](https://github.com/ceebeelabs/postvorta/issues/156).

### B1. `bench`: Connect the EQ6-R Pro by USB on the Mac
Steps: identify the mount's port; connect `indi_eqmod_telescope` in serial mode; try 115200, then 9600. Disconnect once while tracking.
Record: macOS version, USB bridge type, whether an extra OS driver was needed, working baud rate, controller firmware version, whether disconnect stopped both axes.

### B2. `bench`: Pier side against the real mount
Steps: set location and time; start at home; record the reported side. Go to targets east and west of the meridian at several declinations; for each, note counterweight and tube positions. Track one target across the meridian. At home, loosen a clutch, move 30°, tighten, and read.
Record: reported side against physical side for each; whether the side changed while tracking; whether the manual move was noticed.

### B3. `bench`: What happens when the computer is gone
Steps: while tracking, one at a time: sleep the Mac; close the lid; kill the driver process; kill the INDI server; stop the INDI server normally; unplug USB; unplug USB during a long guide pulse. Watch each for at least 5 minutes.
Record: whether each axis kept moving and at what rate; what happened on recovery.

### B4. `bench`: Driver state after restarting while tracking
Steps: track; kill and restart the driver with the mount powered; reconnect. Read tracking state, `EQUATORIAL_EOD_COORD` state, all status lights, position, pier side, park. Send one guide pulse. Repeat with a go-to in progress.
Record: all values, and whether the axes were really moving.

### B5. `bench`: Power cycle and reconnect
Steps: away from home and unparked, switch mount power off and on while the driver stays connected. Repeat while parked. Repeat after moving an axis by hand with power off.
Record: connection state changes, time to auto-reconnect, reported position and side against reality.

### B6. `bench`: Driver limits and park persistence
Steps: set horizon points with abort-on-track; approach one while tracking, with no client connected. Restart the driver and check the settings survive. Send a go-to beyond the RA limit. Park, restart the driver, read park state; unpark and read tracking.
Record: whether and where tracking stopped; which settings persisted; state after the rejected go-to.

### B7. `bench`: Measure the meridian limit and run a flip
Steps: with the full imaging train, in daylight, step an east-side target past the meridian at several declinations and find where clearance becomes unacceptable. Then, on a target past the meridian, send the same coordinates with `ON_COORD_SET=TRACK`. Also send a go-to 5 minutes and 5 seconds before and after the meridian. Plate-solve before and after a flip at night.
Record: the safe `H_max`; property state sequence, including tracking state and both `Running` lights during each slew; slew duration and direction (watch for cable and tripod risk); pier side; image rotation difference.

### B8. `bench`: Coordinates, offset centering and sync
Steps: go to a bright field using J2000 converted by an independent tool, then using unconverted J2000; solve both. Run the offset loop by hand for 5 iterations, including corrections of a few arcseconds. Then sync once and read `ALIGNCOUNT`, mode switches and position; restart the driver and read again.
Record: errors per iteration, smallest correction that moves the mount, defaults actually seen, what survived restart.

### B9. `bench`: Guide pulses through PHD2
Steps: calibrate PHD2 with the INDI mount; send pulses of 5, 50 and 500 ms each way; turn tracking off and send one; flip and check calibration.
Record: star motion, pulse property states, PHD2 messages (especially for the refused pulse), Dec direction after the flip.

Stopping during a pulse, well away from any limit and with a hand on the power switch: send a pulse of several seconds west and turn tracking off halfway; repeat east; repeat both with Stop (abort). Then, while PHD2 is guiding, stop PHD2, wait until neither pulse property is Busy, and turn tracking off. Watch the axes for at least a minute each time.
Record: whether RA stopped and whether it started again when the pulse timer ran out; tracking state, `Running` lights and pulse property states; how long PHD2 took to confirm it stopped and the pulses to drain (these set the cutoff lead `L`).

### B10. `bench`: Measure the second-side tracking limit

**Equipment:** the reference rig with the full imaging train, guide scope and cables as used in a session. Daylight, no solar pointing risk (caps on). A hand on the mount's power switch. Record driver and INDI versions. Record no site coordinates or serial numbers.

**Measure**

1. Do B2 first (pier side against the real mount). Start from home.
2. Pick the declinations you will image, including the lowest, the highest and one between.
3. At each, go to a target just west of the meridian and confirm `PIER_EAST`.
4. Step west with go-tos in 15-minute hour-angle steps, watching tube, camera, wheel, guide scope, counterweight, tripod, pier and cables. Use smaller steps, or tracking, near any contact. Stop before contact.
5. A go-to past the driver's RA limit is rejected and stops tracking (source reading, B6). Note it if it happens.
6. Note also where your horizon or obstructions end useful imaging.

**Record:** per declination, `H` (`TIME_LST` minus the reported RA) at the last acceptable position, what limited it, pier side, and any rejected go-to. Then the chosen `H_end`: the smallest value less a margin you choose, and the margin. Confirm `H_end − L` is later than `H_max`, with `L` from [#65](https://github.com/ceebeelabs/postvorta/issues/65).

**Passes when** a value is chosen and every declination was checked up to it.

**After [#137](https://github.com/ceebeelabs/postvorta/issues/137) is built** (add to the same issue or to #137's checks): far from any real limit, set `H_end` a few minutes ahead of the current `H`.

- Let it expire while paused and idle, then again while guiding. Record when the axes stopped against `H_end`, both `Running` lights for at least a minute, and the messages shown.
- Repeat with the core restarted and the mount unconfirmed. Nothing should be sent and the alert should show.

## Not verified

- **Method:** source files were read through a page-summarizing fetch tool that returns short quotes, not as raw text. Citations name file and function, not line numbers. Inferences are marked; the code task should confirm the quoted conditions against the raw source.
- Whether the version installed on the Mac matches the commit read. INDI core, KStars and PHD2 files were read from `master`, not a release tag, except for "Go-to answers" (section 1).
- The EQ6-R Pro's built-in USB port and its baud rate. The manual edition read shows no USB port, and the [product page](https://skywatcher.com/product/eq6r-pro/) mentions an RS232-to-USB adapter. 115200 baud rests on forum posts only.
- Any limit or meridian behavior of the SynScan hand controller (its manual was not read), and any firmware behavior the command set does not document.
- Southern-hemisphere pier-side behavior.
- Whether the driver loads its saved configuration (limits, modes) automatically.
- Whether `TIME_LST` is mean or apparent sidereal time, and its effect (small compared with `H_min`/`H_max` margins is expected, not shown). The behavior with an unset location or wrong clock.
- The pending-pulse behavior of `SetTrackEnabled` and `timedguideWECallback`, and the tracking state reported during a slew by `NewRaDec`, were not observed running. The raw source could not be re-read when the cutoff and motion phases were written; the pending-pulse behavior rests on a review's reading of the linked files.
- The cutoff lead `L`, and the longest guide pulse PHD2 will send (part D).
- The mount's INDI device name, whether its serial port name stays the same across replugs and restarts, and how the driver reports an unplugged cable. The mount's identity ([ADR 0004](adr/0004-device-identity-and-roles.md)) is not settled here. Until it is, the mount is identified by its device name only, and the configuration is refused if `[mount]` has a `serial` ([ADR 0089](adr/0089-identify-the-mount-by-its-device-name-only.md)).
- Whether the nearest-point model takes pier side into account.
- What indi-eqmod itself adds to the go-to answers and position updates of the INDI telescope base ("Go-to answers", section 1): its own refusals, any other state it sends for `EQUATORIAL_EOD_COORD`, and the order of the messages on the wire. **Not checked on hardware.** **Bench check:** with the mount stopped, send a go-to and record every `EQUATORIAL_EOD_COORD` update (state and time) from before the go-to to after the arrival (the INDI command-line client `indi_getprop` can print them); confirm Idle updates while stopped, Busy from the go-to before any Ok, and Ok on arrival. Repeat from a tracking mount, with the mount parked (from a client other than Postvorta, which refuses it) and with a target past the limit, and record the states.
- Whether INDI server shutdown disconnects the device (and so stops the motors).
- A Rust astronomy library for the conversion (parts A and H).

## The meridian flip, as built (#138)

Only the gate builds the flip confirmation (`ask_flip`). It lapses when a precondition changes (a stop, a lost connection, tracking off, another go-to, `TARGETPIERSIDE` changed) and an early request (before the window opens) is refused, not queued. `TARGETPIERSIDE` other than AUTO is refused. The flip stops guiding, waits for guide pulses to clear (bounded by the status timeout), writes the intent, then sends one go-to. Success needs PIER_EAST, tracking on, both axes initialized and RA running; then centering from zero, the calibration check, guiding and the sequence follow. A refusal before the go-to (guider not stopped, pulses not clear, intent not journaled) sends nothing and leaves a known mount known (one that became unknown stays unknown and is refused); a failure from the go-to on makes it unknown with no retry; a failed solve afterwards leaves it known (ADR 0026). A failed guiding resume pauses the sequence; the flip stays done. A confirmed flip stands the finished cutoff down (`Cutoff::stand_down`), so the first-side cutoff does not fire; the second-side limit still turns tracking off. One unsettled pier-side reading past the limit makes the mount unknown and does not open the window. After a restart the core holds no target and offers no flip until the operator has confirmed the mount. Then the journal's `target_centered` record is taken as the target of the flip, if the mount is known and tracking and reports a position within the centering tolerance of where it was centered; otherwise the interface says why no flip is offered ([ADR 0054](adr/0054-flip-after-a-restart-from-the-journals-centered-target.md)). That rests on a fake: not checked on hardware. Not checked on hardware (see #63, #72, #102).
