# Guiding through PHD2

Research for section D of the [charter](charter.md). Decisions: [ADR 0014](adr/0014-phd2-owns-the-guide-camera.md), [ADR 0015](adr/0015-guider-loss-pauses-the-sequence.md), [ADR 0016](adr/0016-guiding-around-slews-and-flips.md).

## Sources and versions

Checked 2026-12-05.

| Item | State |
| --- | --- |
| Latest stable release | [v2.6.14](https://github.com/OpenPHDGuiding/phd2/releases/tag/v2.6.14), 2025-12-10 ([downloads](https://openphdguiding.org/downloads/)) |
| Latest development snapshot | 2.6.14dev1, published 2026-08-29/30 ([snapshots](https://openphdguiding.org/development-snapshots/)) |
| Latest commit seen on `master` | [`9174a18`](https://github.com/OpenPHDGuiding/phd2/commit/9174a18034f2423a5365bffea421b282a08f280c), 2026-11-16 |
| License | [BSD 3-Clause](https://github.com/OpenPHDGuiding/phd2/blob/master/LICENSE.txt). Postvorta only talks to it over TCP |

Source links below point to `master` at `9174a18` unless they name `v2.6.14`. Behavior read only on `master` may differ in the release. Functions are named instead of line numbers.

Short names for links:

- Wiki: [EventMonitoring](https://github.com/OpenPHDGuiding/phd2/wiki/EventMonitoring)
- [`event_server.cpp`](https://github.com/OpenPHDGuiding/phd2/blob/9174a18034f2423a5365bffea421b282a08f280c/src/event_server.cpp) and [at v2.6.14](https://github.com/OpenPHDGuiding/phd2/blob/v2.6.14/src/event_server.cpp)
- [`phdcontrol.cpp`](https://github.com/OpenPHDGuiding/phd2/blob/9174a18034f2423a5365bffea421b282a08f280c/src/phdcontrol.cpp) and [at v2.6.14](https://github.com/OpenPHDGuiding/phd2/blob/v2.6.14/src/phdcontrol.cpp)

## 1. The event server

### Connecting

- TCP, port 4400 for instance 1, `4400 + instance - 1` in general (`EventServerStart`, `event_server.cpp`).
- The server is on by default (`DefaultServerMode`, [`myframe.cpp`](https://github.com/OpenPHDGuiding/phd2/blob/9174a18034f2423a5365bffea421b282a08f280c/src/myframe.cpp)). The operator can switch it off.
- No authentication step appears in the [wiki](https://github.com/OpenPHDGuiding/phd2/wiki/EventMonitoring) or in the handlers read. The code sets a port but no host on the listening socket. **Measured ([#66](https://github.com/ceebeelabs/postvorta/issues/66)):** it listens on every interface, port 4400, without authentication. Postvorta connects to loopback only.
- Messages are JSON objects, one per line, ending CR LF ([wiki](https://github.com/OpenPHDGuiding/phd2/wiki/EventMonitoring)).
- Requests are JSON-RPC 2.0. `params` may be an array or an object. A request without `id` runs but gets no response (`handle_request`, `event_server.cpp`).
- A request line must fit a 1024-byte buffer (`ClientReadBuf::SIZE`).
- Event writes are non-blocking. A short write is only logged, not retried (`send_buf`). A client that reads slowly can therefore receive a truncated line. Postvorta must read continuously on its own task, and treat an unparsable line as lost information.
- Events go to every client. They carry no request `id`, so a `SettleDone` cannot be tied to a request by the protocol.

On connect the server sends `Version`; then, only when they apply, `LockPositionSet`, `StarSelected`, `CalibrationComplete`, and one of `StartGuiding`, `StartCalibration` or `Paused`; then `AppState` (`send_catchup_events`, [v2.6.14](https://github.com/OpenPHDGuiding/phd2/blob/v2.6.14/src/event_server.cpp)). `Version` carries `PHDVersion`, `PHDSubver`, `OverlapSupport` and `MsgVersion` (1).

### Messages Postvorta needs

| Purpose | Method | Notes |
| --- | --- | --- |
| List and read profiles | `get_profiles`, `get_profile` | `{id, name}`; the list marks `selected` |
| Select a profile | `set_profile` [id] | Fails while any equipment is connected, unless the id is already current (`GearDialog::SetProfile`) |
| Connect or disconnect | `set_connected` [bool] | All of the profile's equipment at once. The reply comes after the attempt. Errors name what failed. Refused while capture is active |
| Check equipment | `get_connected`, `get_current_equipment`, `get_camera_frame_size` | `get_connected` covers camera, mount and aux mount |
| Check state | `get_app_state`, `get_settling`, `get_paused`, `get_calibrated`, `get_calibration_data` | |
| Start guiding | `guide` {`settle`, `recalibrate`} | See below |
| Dither | `dither` {`amount`, `raOnly`, `settle`} | `amount` in pixels, before PHD2's Dither Scale |
| Pause and resume | `set_paused` [bool, "full"] | |
| Stop | `stop_capture` | Stops capture and guiding |

Method names are in the table in [`event_server.cpp` at v2.6.14](https://github.com/OpenPHDGuiding/phd2/blob/v2.6.14/src/event_server.cpp). Connection and profile behavior is from [`gear_dialog.cpp`](https://github.com/OpenPHDGuiding/phd2/blob/9174a18034f2423a5365bffea421b282a08f280c/src/gear_dialog.cpp). `set_connected` and `set_profile` also fail while the Connect Equipment dialog is open.

**`guide`**

- The handler checks that all equipment is connected, then starts and returns `0`. A `0` means accepted, not guiding.
- PHD2 starts capture, selects a star if needed, **calibrates if the mount is not calibrated**, starts guiding and settles (`UpdateControllerState`, `phdcontrol.cpp`).
- `recalibrate: true` clears the calibration first. Postvorta sends `false` unless the operator asks.
- The calibration wait has **no timeout** ([`phdcontrol.cpp` at v2.6.14](https://github.com/OpenPHDGuiding/phd2/blob/v2.6.14/src/phdcontrol.cpp)). Postvorta needs its own deadline.
- If already guiding, it only settles again ([wiki](https://github.com/OpenPHDGuiding/phd2/wiki/EventMonitoring)).

**`dither`**

- Fails if another guide or dither operation is in progress (`PhdController::Dither`), or if not guiding (`MyFrame::Dither`: "cannot dither if not guiding"; the controller reports "Dither error").
- PHD2 multiplies `amount` by the profile's Dither Scale. The offset is random, up to `amount` × Dither Scale guide camera pixels on each axis ([wiki](https://github.com/OpenPHDGuiding/phd2/wiki/EventMonitoring#dither-method)). With a scale of 5, an `amount` of 3 allows up to 15 pixels per axis.
- Postvorta requires a Dither Scale of 1, so that the requested amount is the bound. No method found in this research reads the scale, so the operator sets it in the profile and confirms it to Postvorta. Without that confirmation Postvorta does not dither.

**Ordering.** `Guide()` and `Dither()` run the controller inside the request handler. From the code, `SettleBegin` or even `SettleDone` can be sent before the RPC response. The client and the fake must accept either order (an inference from `phdcontrol.cpp`; bench G3).

### Events that report trouble

| Event | Meaning | Fields |
| --- | --- | --- |
| `StarLost` | A frame was dropped. Sent per frame. Guiding does **not** stop | `Frame`, `Time`, `StarMass`, `SNR`, `HFD`, `AvgDist`, sometimes `ErrorCode`, `Status` |
| `LockPositionLost` | The lock position was invalidated | none |
| `GuidingStopped` | Guiding ended | none, so no reason |
| `LoopingExposuresStopped` | Capture ended, including after a camera error | none |
| `CalibrationFailed` | | `Reason` |
| `Paused`, `Resumed` | | |
| `Alert` | A message PHD2 showed | `Msg`, `Type` (`info`, `question`, `warning`, `error`) |
| `SettleDone` | End of a settle | section 2 |

- `get_app_state` returns `Stopped`, `Selected`, `Calibrating`, `Guiding`, `LostLock`, `Paused` or `Looping` ([wiki](https://github.com/OpenPHDGuiding/phd2/wiki/EventMonitoring)). Paused takes priority; inactive capture reads as `Stopped` ([`GetExposedState`](https://github.com/OpenPHDGuiding/phd2/blob/9174a18034f2423a5365bffea421b282a08f280c/src/guider.cpp)). `Guiding` does not mean settled.
- While guiding without a star, PHD2 keeps issuing "deduced" moves to the mount and does not stop by itself (`UpdateGuideState`, `guider.cpp`). After 20 seconds without a star it treats the error as large (`CurrentError`, `THRESHOLD_SECONDS`).
- No equipment-disconnected event is listed in the [wiki](https://github.com/OpenPHDGuiding/phd2/wiki/EventMonitoring).
- **Camera capture error:** PHD2 stops capture and guiding, sends `LoopingExposuresStopped`, and aborts a settle in progress (`OnExposeComplete`, [`myframe_events.cpp`](https://github.com/OpenPHDGuiding/phd2/blob/9174a18034f2423a5365bffea421b282a08f280c/src/myframe_events.cpp)).
- **Hung camera:** PHD2 disconnects it, raises an alert and tries to reconnect, at most 3 times a minute; on success capture resumes by itself ([`camera.cpp`](https://github.com/OpenPHDGuiding/phd2/blob/9174a18034f2423a5365bffea421b282a08f280c/src/camera.cpp) `DisconnectWithAlert`; `DoTryReconnect` in `myframe.cpp`; [manual](https://openphdguiding.org/man-dev/Advanced_settings.htm)).
- **INDI mount:** on losing the INDI server, PHD2 alerts "INDI server disconnected" in one code path ([`scope_indi.cpp`](https://github.com/OpenPHDGuiding/phd2/blob/9174a18034f2423a5365bffea421b282a08f280c/src/scope_indi.cpp)). `Alert` is sent only to clients connected at that moment (`NotifyAlert`).

### After reconnecting

**Can learn:** the app state, whether it is settling, paused, connected or calibrated, the current profile and equipment, and the catch-up events.

**Cannot learn** from anything found in the catch-up events or the method table:

- the result of a settle that ended while disconnected;
- whether a request sent just before the loss was carried out;
- why guiding stopped;
- alerts and `StarLost` events that were missed;
- whether the current settle is the one Postvorta asked for.

So after any loss of the connection, guiding history is unknown. `guide` and `dither` move the mount, so neither is sent again without the operator's confirmation.

## 2. Settling

`settle` is an object with three required members (`parse_settle`, [v2.6.14](https://github.com/OpenPHDGuiding/phd2/blob/v2.6.14/src/event_server.cpp)). A missing one gives "invalid settle params".

| Member | Meaning |
| --- | --- |
| `pixels` | Largest guide error, in guide camera pixels, that counts as in range |
| `time` | Seconds the error must stay in range |
| `timeout` | Seconds before settling fails |

The settle values and the dither amount are all operator settings. They start at `pixels` 1.5, `time` 10, `timeout` 60 and a requested dither `amount` of 3, which bounds the offset at 3 guide camera pixels per axis only at a Dither Scale of 1. These starting values are Postvorta's own proposal, not verified PHD2 recommendations; tune them after bench G3.

Events: `SettleBegin`; then `Settling` per frame (`Distance`, `Time`, `SettleTime`, `StarLocked`); then `SettleDone` with `Status` (0 success, 1 failure), `Error` (only on failure), `TotalFrames` and `DroppedFrames`.

- A lost star does not fail a settle at once. The frame counts as dropped and out of range.
- Timeout gives `Error`: "timed-out waiting for guider to settle".
- Other error strings: "all equipment must be connected first", "unable to start capturing", "failed to find a suitable guide star", "could not start calibration", "could not start guiding". An abort gives "Stopped capturing", "Image capture stopped" or "Error reported capturing image".
- The timeout is checked only when the controller runs, which during settling is once per guide frame (`OnExposeComplete`). If frames stop arriving, `SettleDone` may be late. **Postvorta keeps its own deadline**: `timeout` plus a margin for the guide exposure.
- On a failed settle, the finishing state restores the Dec guide mode and notifies. No step that stops guiding was seen there (bench G4).

## 3. Profiles and camera selection

- Settings, calibration data and camera choice are stored per equipment profile ([manual](https://openphdguiding.org/man-dev/Basic_use.htm), [`gear_dialog.cpp`](https://github.com/OpenPHDGuiding/phd2/blob/9174a18034f2423a5365bffea421b282a08f280c/src/gear_dialog.cpp)).
- The method table has no method that creates a profile or chooses a camera. The operator does both in PHD2.
- A new profile takes the lowest unused id (`CreateProfile`, [`phdconfig.cpp`](https://github.com/OpenPHDGuiding/phd2/blob/9174a18034f2423a5365bffea421b282a08f280c/src/phdconfig.cpp)), so ids can be reused. Postvorta stores the **name** and looks up the id each time.

How the ZWO driver in PHD2 picks a camera ([`cam_zwo.cpp` at v2.6.14](https://github.com/OpenPHDGuiding/phd2/blob/v2.6.14/src/cam_zwo.cpp)):

- The stored selection is `"<CameraID>,<model name>"`. No serial number is read.
- With **no stored selection, PHD2 opens the first ZWO camera**. That could be the imaging camera.
- With a stored selection it matches the model at that position, else the first camera with that model name. If none matches, it fails with "Camera ... not found".
- Listing cameras reads their properties without opening them; only the selected one is opened.
- Two cameras of the same model cannot be told apart this way.
- A position and the SDK's `CameraID` appear to be used interchangeably in this code. Whether that can pick the wrong camera is not verified (bench G2).

What a client can check:

- `get_current_equipment` gives the camera name and connected flag. For this driver the name is always "ZWO ASI Camera", so it does **not** identify the camera.
- `get_camera_frame_size` gives the frame size, which depends on binning and any frame limit. It separates cameras only if their sizes differ, and only after the camera is open.

Procedure:

1. The operator creates a profile, preferably with only the guide camera plugged in ([manual](https://openphdguiding.org/man-dev/Basic_use.htm)), and chooses that camera explicitly. The operator sets the profile's Dither Scale to 1.
2. The operator gives Postvorta the profile name and the frame size that profile reports.
3. Postvorta reads the state. If equipment is connected under another profile, it stops and says so. It does not disconnect it.
4. Otherwise `set_profile`, `set_connected true`, then check `get_profile`, `get_current_equipment` and the frame size. Any mismatch stops with a message.

The INDI ZWO driver briefly opens each new camera, including the guide camera, so the INDI server starts before PHD2 connects ([ADR 0004](adr/0004-device-identity-and-roles.md), [INDI on macOS](01-indi.md#phd2-and-the-indi-server)).

## 4. Pausing, slews and the meridian flip

### Pause is not a safe stop

`set_paused true` pauses guide output; with `"full"` it also pauses looping ([wiki](https://github.com/OpenPHDGuiding/phd2/wiki/EventMonitoring)). While paused and guiding, the code still schedules a zero-offset "deduced" move for each frame it processes (`UpdateGuideState`). Whether that produces pulses depends on the guide algorithms and was not verified. Postvorta does not use pause around motion.

### Slews

The manual says "Stop guiding when mount slews" applies to ASCOM or INDI mounts ([manual](https://openphdguiding.org/man-dev/Advanced_settings.htm)). In the source, `ScopeINDI::Guide` showed no slewing check, and no other INDI path that acts on that setting was found. Postvorta does not rely on it (bench G6).

Sequence:

1. Send `stop_capture`.
2. Wait until `get_app_state` reads `Stopped`. The `0` reply is not completion. If this is not reached in time, do not slew.
3. Slew, center and, if needed, flip (part C).
4. When the mount reports it is no longer moving and the pier side is known, check `get_calibrated` and the saved calibration's pier side (below).
5. Send `guide` with `recalibrate: false` and wait for a successful `SettleDone`.

### Calibration after a flip

PHD2 sends guide corrections through the INDI mount, not through an ST-4 cable. This is the only setup the alpha supports, subject to bench G7 and parts B and C.

- With an INDI or ASCOM pointing source, PHD2 flips the calibration itself when guiding starts, if the reported pier side is opposite to the calibration's (`AdjustCalibrationForScopePointing`, [`mount.cpp`](https://github.com/OpenPHDGuiding/phd2/blob/9174a18034f2423a5365bffea421b282a08f280c/src/mount.cpp); [manual](https://openphdguiding.org/man-dev/Basic_use.htm)).
- **If either pier side is unknown, no flip happens.** PHD2 then warns and carries on with the calibration unflipped, and `get_calibrated` can still be true ([`mount.cpp` at v2.6.14](https://github.com/OpenPHDGuiding/phd2/blob/v2.6.14/src/mount.cpp)). Postvorta therefore needs both the current pier side and the saved one before any `guide`.
- Postvorta does not call `flip_calibration` in this setup. The [manual](https://openphdguiding.org/man-dev/Basic_use.htm) says flipping has no effect with ASCOM or aux-mount connections.
- With an ST-4 ("on-camera") connection and no aux mount, PHD2 has no pier side and does not adjust ([manual](https://openphdguiding.org/man-dev/Basic_use.htm)). The alpha does not support this.
- "Reverse Dec output after meridian flip" must be right for the mount ([manual](https://openphdguiding.org/man-dev/Advanced_settings.htm)). Only the real mount can settle it (bench G7).
- Calibration restore on connect is a per-profile option ([manual](https://openphdguiding.org/man-dev/Advanced_settings.htm)); changing camera clears calibration (`gear_dialog.cpp`). If `get_calibrated` is false, Postvorta asks the operator before any `guide`.
- A calibration the operator confirmed runs under a configurable overall deadline, because PHD2 has no calibration timeout. The suggested value is 10 minutes, a proposal not taken from any source.
- When the deadline expires, Postvorta pauses the sequence and says that **PHD2 may still be calibrating and moving the mount**. It starts no exposure and sends nothing by itself in response. It sends `stop_capture` when the operator confirms, and the operator can also stop PHD2 directly.
- This is a failed guide under [ADR 0038](adr/0038-failed-guiding-keeps-mount-known.md): it does not by itself make the mount unknown, the tracking cutoffs stay in force, and the pause also gives the tracking state the mount reports and whether the mount's state is known.

### Establishing the saved pier side

`get_calibration_data` does not give the pier side the calibration was made on ([`event_server.cpp` at v2.6.14](https://github.com/OpenPHDGuiding/phd2/blob/v2.6.14/src/event_server.cpp)), and no other method found in this research does. Postvorta establishes it as follows:

1. Postvorta records a calibration only if it started it, on the operator's confirmation, saw `CalibrationComplete`, and the mount reported the same known pier side before and after.
2. The operator then checks in PHD2 that the saved calibration shows that pier side, and confirms it. Where PHD2 shows it is not verified (bench G7).
3. Postvorta stores the profile name, the pier side and the `get_calibration_data` reply.
4. Before reusing the calibration, the current pier side must be known, a record must exist for the profile, and `get_calibration_data` must equal the stored reply. A record read back after a restart of the core is also used only with the mount on the record's own pier side.

If any of these fails, the saved side is not established. Postvorta stops, sends no `guide`, and offers `guide` with `recalibrate: true` for the operator to confirm. This includes a calibration made in PHD2 directly, one the operator could not check, and one whose data has changed. Equal data is taken to mean the same calibration; this is an inference. Whether PHD2's own flip changes the reply is not verified; if it does, the next start after a flip stops here (bench G7).

### What the client and the gate do with these commands

Built so far (issues #130 and #131):

- **Gate.** `MotionGate::with_guider` moves the guider's commands into the gate. `guide` and `dither` are sent only with the mount known, tracking and between commands, PHD2's state and equipment read, and a journal intent written first. A failure or an unknown end is recorded and does not make the mount unknown (ADR 0038). The gate holds its one-command slot until the settle ends, so no go-to or tracking command overlaps; the operator's Stop does not wait for it.
- **Wiring.** `postvorta::wiring::start_guided_mount` (and `guided_mount_gate` without the keeping task) builds the PHD2 client and the gate with the client attached. PHD2's address, the expected profile, every deadline and the folder for the calibration record are required arguments (`GuiderSetup`), with no default. The client is returned unconnected; nothing is sent until the operator's confirmations. The server fills them from the configuration when a session with `[mount]` opens.
- **The mount must be tracking.** `guide` and `dither` are refused, with nothing sent, unless the gate has the mount known and in the tracking phase; a mount known to be stopped is refused as "not tracking". This is a choice of Postvorta's, not something PHD2 or a document requires. The reason: guiding and dithering make PHD2 send corrections to the mount, and the gate sends a command that moves the mount only from a state it has established. A mount that is stopped has been stopped on purpose (by the operator's Stop or tracking off, or by a tracking cutoff, ADR 0011), and a guide must not be what moves it again. Starting tracking is its own command, which the operator or the sequence gives and which the reports confirm. What PHD2 itself does when it is asked to guide a mount that does not track is not verified, and the requirement does not depend on it. Relaxing it needs the operator's decision and a bench check.
- **Check and queue are one step.** The check right before the request is queued and the queueing itself happen under the gate's lock, and no lock is held across I/O: the client calls the gate's check after its own reads, and queues the request inside it, without waiting. An Alert, a lost connection, a Stop or tracking turned off after the gate's first check is therefore seen by that check, or happens after the request is queued. The mount's state cannot change between the two.
- **Operator's answers.** Five confirmations reach the client only through the gate, each for the current connection only, and each lapses with a loss of the connection or an unreadable line: that PHD2's equipment may be connected (used up by one attempt, and withdrawn by a Stop, of this gate or one it is told of: an attempt under way queues no further `set_profile` or `set_connected`, and a request already queued is not called back; a connect that the gate refuses, as when it is busy or cannot journal the intent, drops it if no attempt has used it and leaves an attempt under way alone), that guiding commands may be sent (after a start or a loss, what PHD2 did is not known; also lapses when a `guide` or `dither` ends without its end being seen), that the profile's Dither Scale is 1 (without it no `dither` is sent), that PHD2 may calibrate (used up by one `guide` with `recalibrate: true` that the client goes on to queue, sent or withdrawn then; dropped by a Stop, of this gate or one it is told of, if no `guide` has used it; once it has lapsed or been dropped, the sequence no longer asks to calibrate, so that a calibration is offered and confirmed again), and, after a calibration, the operator's check in PHD2 that it is saved with a named pier side. Right before a `guide` or `dither` is queued, after the client's own reads, the gate checks again (same epoch, mount known and tracking, guider readings), so a Stop or a lost mount state while the client waits withdraws it. The guider side is checked by the client itself when it queues (its connection and information token), not by reading its report under its lock. A guide or dither that fails ends the operator's guiding confirmation, so another needs a new one (ADR 0038). A fresh client cannot tell a clean start from a crash, so it always needs them.
- **Settle.** The client registers for the end of the settle before it writes the request, so a `SettleDone` before the reply counts. It reads the app state and `get_settling` first, and sends nothing if PHD2 is settling, is paused, is calibrating or has lost the star. Its own deadline is the settle's `timeout` plus a margin for the guide exposure. Past it, or after a lost answer or connection, the outcome is unknown, and nothing is sent again.
- **Calibration.** The gate passes `guide` the mount's pier side, and refuses with nothing sent if it is not a settled reading. `guide` with `recalibrate: false` is sent only with that known side, a record for the profile, and `get_calibration_data` equal to the record's reply (and `get_profile` naming the record's profile); the gate withdraws it if the mount no longer reports that side when it is about to be queued. Each missing condition sends no `guide`. When the missing condition is one of the calibration's (no calibration in PHD2, no record or an unreadable one, another profile, other data, or the other side for a record read back), the gate returns an offer of recalibration as a value that names it (`RecalibrationOffer`, in `Executed::offer`), with the refusal text as its display form. An unknown mount or pier side is a refusal of the gate instead: no recalibration can be started then either. A recalibration is sent only on the operator's confirmation for the connection, and uses it up. The client then keeps a calibration for the operator's check only if it saw `CalibrationComplete` during that `guide`, the settle ended, and the gate then reported the same known side as before; the operator's check names the side, which must be that one. Only then is a record made. `flip_calibration` is never sent.
- **Record on disk.** The record is kept in `calibration.json` in the support folder ([07](07-architecture.md#10-configuration-and-where-things-live)), written beside the old file, synced and renamed over it. If it cannot be saved, nothing is recorded and the operator can confirm the check again. The core waits 10 seconds for the save ([ADR 0094](adr/0094-give-up-waiting-for-the-calibration-records-save-after-ten-seconds.md)) and then says that whether it was saved is not known; a save that returns after that is reported, and taken into use if it succeeded, and the answer is then recorded in the session's journal if the session is still open ([ADR 0096](adr/0096-record-the-calibration-checks-answer-when-a-given-up-save-succeeds.md)). Until it returns, the check cannot be recorded and no recalibrating `guide` is sent. It is removed, durably, before a recalibrating `guide` is sent; if it cannot be removed, nothing is sent. The core waits 10 seconds for the removal ([ADR 0095](adr/0095-give-up-the-calibration-records-read-and-removal-after-ten-seconds.md)), and then sends nothing and says that whether it was removed is not known; until it returns, the check cannot be recorded and no recalibrating `guide` is sent. It is read when the core builds the PHD2 client and sends nothing by itself: `guide` still needs the operator's confirmation of the mount and of guiding. The core waits 10 seconds for the read; a record that cannot be read, or whose read did not return in that time, is treated as none, and the client says so (`record_warning`, and in the offer). A record read back is for one side only for the whole of that run, so after a meridian flip the core offers recalibration until a new one is made.
- **Calibration deadline.** A `guide` that recalibrates has an overall deadline of `calibration`, then the settle's own deadline and margin. When it passes, the outcome is unknown and says that PHD2 may still be calibrating and moving the mount; nothing is sent by itself, no calibration is recorded and the guiding confirmation lapses. `stop_capture` goes out when the operator confirms the Stop (the gate's Stop, which sends it and waits for `Stopped`).
- **Go-to.** With a guider attached, a go-to first sends `stop_capture` and reads the app state until `Stopped`. If that does not end in `Stopped` the go-to is refused with nothing sent to the mount. The guider's report must still read `Stopped` when the coordinates are queued.
- **Stop.** The operator's Stop sends the mount's abort and `stop_capture` together, in any state, and returns both outcomes. It waits for `Stopped` up to the stop deadline. It does not wait for the journal.
- **Deadlines.** `stop`, `poll`, `settle_margin` and `calibration` have no defaults, like the others; the figures wait for the bench checks.

### The sequence

Built for issue #135: `postvorta_core::pointing::Pointed`, which a sequence takes with `Sequence::with_pointing`. It sends the mount and PHD2 nothing but through the gate; its own requests to PHD2 only read the app state.

Each light target goes: approve, slew, center ([ADR 0012](adr/0012-center-by-offset.md)), `guide`, then for each frame expose, and `dither` with its settle before the next one. The time budget before the meridian is checked after settling, right before each light.

- **Plan.** A light block gives its target's J2000 position and `dither_every`: a dither follows every that many saved lights of the block, default 1, and 0 sends none. It is sent before the next light of the same target, so none follows the last frame, and none is sent after a go-to, which starts guiding afresh.
- **Approval.** A new target pauses the sequence with the side of the pier it is expected on. The approval lapses with a Stop, an unknown mount, tracking not on, or a go-to or tracking command that was not the sequence's, also one made between the approval and the slew. It is not remembered across a restart. Such a command during centering stops it: the solution is not taken for the target.
- **Sync data.** Non-empty sync data in the driver is shown and needs the operator's acknowledgment before the sequence points ([ADR 0012](adr/0012-center-by-offset.md)). Postvorta never clears it.
- **Meridian.** A go-to that would be the flip of a target being imaged is refused: only the flip step makes it. After a restart, the side of a target is the one the journal records with its latest light ([ADR 0057](adr/0057-record-the-pier-side-with-each-light.md)). A target imaged before a restart with no recorded side counts as imaged on the west side.
- **Guider loss** ([ADR 0015](adr/0015-guider-loss-pauses-the-sequence.md)). The triggers are those of the ADR. An exposure in progress finishes, is committed, and gets a `guiding_interrupted` record ([journal](06-session-journal.md#the-journal)). The pause lasts until the operator confirms the recovery. A `guide` or `dither` still being prepared when the loss is seen is withdrawn before it is queued. The time without a locked star is measured as the frames arrive, so a loss longer than the limit that ends during a cooling wait or while the sequence is paused still counts, at the sequence's next look. A star loss during an exposure that is shorter than `star_loss_seconds` is recorded on that frame and does not pause. It is recorded once however late its events are read: each `StarLost` carries the count of locked frames from when it arrived. A frame with a locked star is taken to be a `GuideStep` event, or a `Settling` event with `StarLocked` true. **Not checked on hardware** (bench G3 to G5); were it wrong, guiding would be called lost when it is not.
- **Failed `guide` or `dither`** ([ADR 0038](adr/0038-failed-guiding-keeps-mount-known.md)). The same pause, which says what failed, that PHD2 may still be moving the mount, the tracking reading and whether the mount's state is known. A `guide` or `dither` that may have been sent is not sent again by itself; one refused with nothing sent stays due.
- **Tracking.** Guiding or an exposure with the mount not tracking the target pauses.
- **Calibration.** The sequence guides with the saved calibration. An offer of recalibration pauses it with the offer's text; `approve_recalibration` makes the next `guide` calibrate, unless a Stop, a loss of PHD2's connection or an unreadable line comes first: a calibration is then offered again if its condition still holds.
- **Darks and bias.** The guider is not watched during them, because the cover takes the star away. A loss already seen still pauses before any frame, and the next light starts guiding again.
- **Devices.** A device that appears or goes, a restarted driver included, pauses the sequence and says to check guiding. It is looked for before each go-to, centering exposure, `guide` and `dither`, and again right before the command is sent, after the guider is stopped, the camera set up or PHD2 read; none starts after it, and one under way is finished. The pause says to check guiding; this is what the pause says even when the change also left the mount unknown.
- **Tracking cutoff.** It follows the sequence's go-tos; which target it goes by, with and without one, is in [02, "Tracking cutoff"](02-mount.md#tracking-cutoff).
- **Configuration.** The centering settings and the equipment PHD2 is expected to have are keys that are required with `[mount]` ([config.example.toml](config.example.toml)).

## 5. PHD2 on macOS with Apple silicon

- Release 2.6.14 offers two Mac ZIPs, "Sonoma+" and "Ventura and older", both labeled `OSX-64` ([downloads](https://openphdguiding.org/downloads/)). Neither the page nor the [snapshots page](https://openphdguiding.org/development-snapshots/) states an architecture. **Measured on the reference Mac ([#66](https://github.com/ceebeelabs/postvorta/issues/66), [#589](https://github.com/ceebeelabs/postvorta/issues/589)):** the macOS build is Intel only and runs under Rosetta. macOS 27 says it will not open in macOS 28, so stay on macOS 27 until #589 is settled.
- [PR #1453](https://github.com/OpenPHDGuiding/phd2/pull/1453), for an Apple silicon build, was open when checked. A tester reports an arm64 build working with simulators; real cameras, mounts and signing were not tested. This is not a release.
- Command-line options: `-i` instance number, `-l` load settings and exit, `-s` save settings and exit, `-R` reset, `-v` version, `-?` help ([`phd.cpp`](https://github.com/OpenPHDGuiding/phd2/blob/9174a18034f2423a5365bffea421b282a08f280c/src/phd.cpp)). No headless option is among them.
- A second copy with the same instance number refuses to start (same file).
- Another program can ask it to quit with the `shutdown` method. How another program should launch the app bundle on macOS, and whether `shutdown` can be blocked by a dialog, are not verified.

**Alpha:** the operator starts and quits PHD2, and creates the guiding profile. Postvorta never launches it or calls `shutdown`. It connects, selects the profile by name, and stops with a clear message if PHD2 is not running.

## 6. The fake event server

It listens on loopback on a free port and is scripted by each test. It shows that client and fake agree, nothing about PHD2.

**Protocol**

- CR LF JSON lines; JSON-RPC results and errors; unknown method gives `-32601`.
- Catch-up events on connect, matching the scripted state.
- Several clients, events broadcast to all.
- Methods: `get_profiles`, `get_profile`, `set_profile`, `get_connected`, `set_connected`, `get_current_equipment`, `get_camera_frame_size`, `get_app_state`, `get_settling`, `get_paused`, `get_calibrated`, `get_calibration_data`, `guide`, `dither`, `stop_capture`.
- It records every request, so tests can assert what was **not** sent.
- Dither Scale is a scripted setting, never read over the protocol. The fake records the requested `amount` and keeps each simulated offset within `amount` × scale per axis.

**Events**

`Version`, `AppState`, `StartCalibration`, `CalibrationComplete`, `CalibrationFailed`, `StartGuiding`, `GuideStep`, `GuidingDithered`, `SettleBegin`, `Settling`, `SettleDone`, `StarLost`, `LockPositionLost`, `GuidingStopped`, `LoopingExposuresStopped`, `Paused`, `Alert`.

**Scripted faults**

- calibrated, with calibration data that differs from an earlier reply;
- calibration that never completes;
- failed settle; no `SettleDone` at all; events before the response;
- star lost briefly, then for longer than the limit;
- guiding stopped without a request;
- connection dropped during an exposure, during a settle, and between a request and its response;
- server absent, then back in a different state;
- truncated line; a line split across reads; unknown event; unknown app state;
- error replies to `set_profile`, `set_connected`, `guide`, `dither`;
- wrong profile or frame size; not calibrated; `stop_capture` that never reaches `Stopped`.

**Fixtures** are small hand-written lines, labeled as derived from the source above. Real PHD2 events carry `Host`, the machine's name ([`event_server.cpp`](https://github.com/OpenPHDGuiding/phd2/blob/9174a18034f2423a5365bffea421b282a08f280c/src/event_server.cpp)), so captured logs must be scrubbed; the fake sends a fixed placeholder. Member names that this document does not give follow the captured events and reply types of the third-party [`phd2` crate 0.2.2](https://crates.io/crates/phd2/0.2.2) (MIT OR Apache-2.0), which is not a dependency; the events it captured are from PHD2 2.6.11dev1. That includes the `GuideStep` and `GuidingDithered` fields, which were not checked against the version above; the client must not depend on them without checking.

Neither source confirms these, so the client must not depend on them without a check against PHD2 (bench G3 to G5):

- the member names `camera` and `mount` of `get_current_equipment`;
- that `get_settling` answers a bare boolean;
- that only the selected profile of `get_profiles` carries `selected`;
- every error code but JSON-RPC's own, and which error text goes with which refusal;
- which events follow `stop_capture`, a camera error or a failed calibration, and in what order;
- what PHD2 does with a request line that is too long or does not end in CR LF;
- what a pause does to a calibration or settle under way.

Where PHD2's behavior is not known the fake chooses the stricter side: it runs no request that does not end in CR LF, closes on a line over 1024 bytes, reads `guide` and `dither` parameters only as an object, and refuses `guide` while paused, with the star lost or in an app state it does not know, makes no progress on a calibration or settle while paused, and does not report a settle as successful until the star has been in range for enough frames in a row.

## Bench checks

All are "not checked on hardware". Each is a proposed issue with the `bench` label. Do mount steps with the operator at the mount, clear of the pier and with a way to cut power.

### G1. `bench`: PHD2 on Apple silicon: build, start, listen address, quit
**Equipment:** the Mac.
1. Install 2.6.14 (Sonoma+ ZIP, or the one matching the OS).
2. Run `file` on the executable and the bundled ZWO library.
3. Start it from Finder, then from a terminal with `open -a PHD2`.
4. Run `lsof -nP -iTCP:4400 -sTCP:LISTEN`. From another machine, try port 4400.
5. Send `shutdown`, once idle and once while looping.

**Record:** architecture, macOS prompts, listen address, whether the remote connection works, whether quitting was clean or showed a dialog.

### G2. `bench`: PHD2 opens only the guide camera
**Equipment:** Mac, ASI120MM, ASI1600MM Pro, the color ZWO camera.
1. Make a profile with only the ASI120MM plugged in and choose it explicitly.
2. Plug in all cameras. Connect through `set_connected`.
3. Repeat after changing USB ports and plug order, and after a reboot.
4. Repeat with the ASI120MM unplugged.
5. With the imaging camera held open by the INDI server, repeat in both start orders.

**Record:** which camera opened (cover one at a time), `get_current_equipment`, frame size, error text, debug log lines on camera selection (scrubbed).

### G3. `bench`: connect, select profile, guide, dither, settle
**Equipment:** full rig, night sky.
1. Capture the raw TCP traffic from connect through `set_profile`, `set_connected`, `guide`, three `dither`s and `stop_capture`.
2. Repeat `set_connected` with the mount cable unplugged.

**Record:** the profile's Dither Scale, message order, events arriving before replies, the offset of each dither on both axes, settle times, final distances, error replies.

### G4. `bench`: failed settle
**Equipment:** full rig, night sky or PHD2's simulator (note which).
1. Dither with `pixels` very small and `timeout` short.
2. Dither, then cover the guide scope.

**Record:** `SettleDone`, its delay past `timeout`, and whether guiding continues afterward.

### G5. `bench`: losing the star, camera, mount and PHD2
**Equipment:** full rig.
1. While guiding, cover the guide scope for 10 s, then 2 min.
2. Unplug the guide camera. Replug.
3. Stop the INDI server, then separately unplug the mount.
4. Quit PHD2, then force-kill it. Restart it.
5. Pause with `"full"` and without; during each, watch for guide pulses. Call `guide` while paused.

**Record:** every event with timing, `get_app_state`, `get_connected`, whether anything resumed by itself, pulses while lost or paused.

### G6. `bench`: stop before a slew
**Equipment:** mount, guide camera.
1. While guiding, send `stop_capture` and poll until `Stopped`. Check in the INDI log that no pulse follows.
2. With the operator ready, start a small slew while guiding, with "Stop guiding when mount slews" on.

**Record:** time to `Stopped`, any later pulse, whether PHD2 stopped on its own in step 2.

### G7. `bench`: calibration across a meridian flip
**Equipment:** full rig, night sky. Needs part C's flip bench check.
1. With PHD2's mount set to the INDI mount, calibrate on one side. Record `get_calibration_data` and the pier side.
2. Stop, flip, then `guide` with `recalibrate: false`.
3. Watch RA and Dec for runaway. If Dec runs away, change "Reverse Dec output" and repeat.
4. Restart PHD2 and reconnect.
5. After the first calibration, find where PHD2 shows the saved calibration's pier side.

**Record:** where the saved pier side is shown, if anywhere; pier side before and after, calibration data before and after, the correct Dec setting, whether calibration was restored.

## Not verified

- Whether quitting PHD2 is clean and how it behaves under Rosetta beyond what #66 and #589 measured (bench G1's other steps).
- Whether PHD2's INDI mount connection works in the official Mac build with the EQ6-R Pro.
- How to launch PHD2 from another program, and where it stores settings on macOS.
- What happens when `guide` is called, or a settle is running, while paused.
- What PHD2 does when asked to `guide` or `dither` while the mount is not tracking. The gate refuses that case without relying on it.
- Whether deduced moves send pulses while paused or without a star.
- The `ScopeINDI` side-of-pier behavior when the driver reports none.
- Where PHD2 shows the saved calibration's pier side, and whether its own flip changes the `get_calibration_data` reply.
- The Dither Scale multiplication and the missing pier side in `get_calibration_data` rest on the linked wiki and v2.6.14 source; confirm both against a checkout before code depends on them.
- Fields of `GuideStep` and `GuidingDithered`; the `Inst` field in the code (the wiki lists it).
- Any recommended settle values from PHD2 itself.
- `master` code (guider, mount, camera, gear dialog, event writing) was not compared with the v2.6.14 tag.
- Source and documents were read through a web-fetch tool that returns extracts and summaries, not whole files. Quoted identifiers and strings, and especially "nothing found" statements, should be confirmed against a checkout before code depends on them.
