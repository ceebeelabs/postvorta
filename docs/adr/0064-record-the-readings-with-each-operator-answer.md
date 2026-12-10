# 0064. Record the readings held when an operator's answer is taken

- Status: Proposed
- Date: 2026-12-10

## Context

Rule 1 leans on the operator's confirmations: the mount's state, a target, a flip, a stand-down. The journal recorded at most that the operator answered, not what the core had shown them. The owner decided to keep it (issues #142 and #388). The core cannot know what a browser rendered, so what can be kept is what the core itself held. The journal holds no site coordinates and no device serial numbers (charter, "Constraints").

## Decision

**A record of its own.** We will append `operator_answered` (format version 11) with `prompt` (the prompt's kind), `command_id` and `readings`: the devices' readings as the core held them when it accepted the answer, from the sources its published state is read from. Nothing is decided from it. Reconcile lists the records, and a session that is opened again shows the latest.

**Readings.** Each is `settled` with its property state (`idle` or `ok`) and value, `busy` or `alert` with the last report in words where there is one, or `unknown` with why.

| Device | Kept | Left out where |
| --- | --- | --- |
| mount | `connection`, `tracking`, `park`, `pier_side`, `position` (RA and Dec of date), `sync_points`, `sync_delta` | no mount is configured |
| camera | `connection`, `cooler`, `temperature_celsius`, `exposure_seconds` | never |
| filter wheel | `connection`, `slot` | the configuration says there is none |
| PHD2 | `state`, `equipment`, as claimed or as read to decide on an unknown step | there is no claim and no such read |

**No serial number and no site coordinate.** The members are a closed list of switches, sides, counts, a temperature, a duration, a slot number and a position on the sky. No name, profile, filter name or other text of a device is kept, and the sync delta is its numbers without the names the driver gives them. A busy or alerting sync delta is recorded with its state alone, since the words of its last report would hold those names. The sidereal time, which with the record's time gives the longitude, is not kept, nor is an hour angle. A position is a point on the sky, not a place on Earth, and none of the members holds a latitude, longitude or elevation.

**One limit of that.** The position of a mount that is not tracking, in a mechanical pose that is known (parked or at its home position), depends on the sidereal time and, for some poses, on the latitude. Someone who knows the pose can work these out from the position and the record's time. The record keeps the position because issue #388 asks for it. What a real driver reports in such a pose was not checked.

**Which prompts.** Every answer to a prompt that has a session's journal to go to: `cutoff_limit` (written to the session the approval opens), `mount_connect`, `mount_state`, `cutoff_stand_down`, `guider_connect`, `guiding`, `dither_scale`, `guider_recovery`, `recalibration`, `calibration_side`, `flip`, `target`, `sync_data`, `cover`, `uncover`, `devices_changed`, `retake`, `finding` and `unknown_step`. There is none for a claim made with no session (ADR 0053), whose limit and mount confirmation have no journal. `start`, `resume`, `skip_lights`, `mount` and Stop answer no prompt and have none.

**When.** The readings are taken before the answer changes anything. The record is submitted once the core has taken the answer, so an answer refused as stale writes none. For a flip it is submitted before the flip, once the offer is seen not to have lapsed; the gate checks its other preconditions again and may still refuse the flip. For `mount_connect` and `guider_connect` it follows the command's own records, with the same `command_id`.

**Nothing waits for it.** The write is submitted in order and not awaited, so a disk that stalls delays neither the answer nor Stop. If it fails, the operator is told. As after any failed append, the journal then takes nothing more.

## Considered options

- **A record of its own (chosen).** One shape for every prompt, and no change to a record that decides something.
- **A field on the records an answer already makes.** Most answers make none.
- **The published snapshot as it is.** It holds names and text from drivers, and its form is the interface's, which may change.
- **Position only while the mount tracks.** It would close the limit above, and would drop the position from the confirmations of a stopped mount, which are the ones after a start.
- **Awaiting the write before acting.** A full disk would then hold up the confirmation that arms the tracking cutoff.

## Consequences

- The journal says what each confirmation was given against, as the core held it. It does not say what the page showed.
- An older core refuses a journal that holds the record. Journals without it read as before.
- A `cutoff_limit` record can stand in the journal of a session that then failed to open, for example because the mount could not be claimed.
- A stop of the core right after an answer can lose its record. A stop during a driver or PHD2 connect loses it and keeps the command's intent.
- The frame commit (ADR 0006) is unchanged.
- How a real mount, camera or PHD2 reports these readings was not checked on hardware.

## References

ADRs 0006, 0007, 0010, 0031, 0053; docs/06-session-journal.md; issues #142 and #388.
