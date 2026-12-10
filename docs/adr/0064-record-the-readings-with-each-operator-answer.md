# 0064. Record the readings held when an operator's answer is taken

- Status: Accepted
- Date: 2026-12-10

## Context

Rule 1 leans on the operator's confirmations: the mount's state, a target, a flip, a stand-down. The journal recorded at most that the operator answered, not what the core had shown them. The owner decided to keep it (issues #142 and #388). The core cannot know what a browser rendered, so what can be kept is what the core itself held. The journal holds no site coordinates and no device serial numbers (charter, "Constraints").

## Decision

**A record of its own.** We will append `operator_answered` (format version 11) with `prompt` (the prompt's kind), `command_id` and `readings`: the devices' readings as the core held them when it accepted the answer, from the sources its published state is read from. Nothing is decided from it. Reconcile lists the records, and a session that is opened again shows the latest.

**Readings.** Each is `settled` with its property state (`idle` or `ok`) and value, `busy` or `alert` with the last report in words where there is one, or `unknown` with why.

| Device | Kept | Left out where |
| --- | --- | --- |
| mount | `connection`, `tracking`, `park`, `pier_side`, `position` (RA and Dec of date, only while the mount tracks), `sync_points`, `sync_delta` | no mount is configured |
| camera | `connection`, `cooler`, `temperature_celsius`, `exposure_seconds` | never |
| filter wheel | `connection`, `slot` | the configuration says there is none |
| PHD2 | `state`, `equipment`, as claimed or as read to decide on an unknown step | there is no claim and no such read |

**No serial number and no site coordinate.** The members are a closed list of switches, sides, counts, a temperature, a duration, a slot number and a position on the sky. No name, profile, filter name or other text of a device is kept, and the sync delta is its numbers without the names the driver gives them. A busy or alerting sync delta is recorded with its state alone, since the words of its last report would hold those names. The sidereal time, which with the record's time gives the longitude, is not kept, nor is an hour angle. A position is a point on the sky, not a place on Earth, and none of the members holds a latitude, longitude or elevation.

**The position only while the mount tracks** (the owner's decision). A parked or home position with a timestamp gives the site's longitude, and journals are attached to public bug reports. `position` is kept only where `tracking` is settled `on` and `park` is not settled `parked`. Where the mount is parked, at home or otherwise not tracking, or does not say that it tracks (busy, alert or unknown), the record has no `position` member at all, and so no last report of one either. Absent is not `unknown`, which means that the reading was not available. A mount that reports tracking with a position it cannot give has `position` `unknown`. The core has no reading of its own for the home position: the rule covers it as a mount that does not track.

**What the rule does not cover.** A mount that began to track in a known pose and has not slewed since keeps the right ascension of the moment it began. With that moment, which a `tracking_on` step in the journal may give, a position recorded while it tracks still gives the sidereal time. Whether a real driver reports tracking or a new position first, as tracking begins, was not checked.

**Which prompts.** Every answer to a prompt that has a session's journal to go to: `cutoff_limit` (written to the session the approval opens), `mount_connect`, `mount_state`, `cutoff_stand_down`, `guider_connect`, `guiding`, `dither_scale`, `guider_recovery`, `recalibration`, `calibration_side`, `flip`, `target`, `sync_data`, `cover`, `uncover`, `devices_changed`, `retake`, `finding` and `unknown_step`. There is none for a claim made with no session (ADR 0053), whose limit and mount confirmation have no journal. `start`, `resume`, `skip_lights`, `mount` and Stop answer no prompt and have none.

**When.** The readings are taken before the answer changes anything. The record is submitted once the core has taken the answer, so an answer refused as stale writes none. For a flip it is submitted before the flip, once the offer is seen not to have lapsed; the gate checks its other preconditions again and may still refuse the flip. For `mount_connect` and `guider_connect` it follows the command's own records, with the same `command_id`.

**Nothing waits for it.** The write is submitted in order and not awaited, so a disk that stalls delays neither the answer nor Stop. If it fails, the operator is told. As after any failed append, the journal then takes nothing more.

## Considered options

- **A record of its own (chosen).** One shape for every prompt, and no change to a record that decides something.
- **A field on the records an answer already makes.** Most answers make none.
- **The published snapshot as it is.** It holds names and text from drivers, and its form is the interface's, which may change.
- **The position in every state.** Issue #388 lists it, and it would show where a stopped mount pointed when it was confirmed. The owner decided against it for the longitude it can give away.
- **Awaiting the write before acting.** A full disk would then hold up the confirmation that arms the tracking cutoff.

## Consequences

- The journal says what each confirmation was given against, as the core held it. It does not say what the page showed.
- The confirmations of a mount that does not track, those after a start among them, do not say where it pointed, though the page showed it.
- An older core refuses a journal that holds the record. Journals without it read as before.
- A `cutoff_limit` record can stand in the journal of a session that then failed to open, for example because the mount could not be claimed.
- A stop of the core right after an answer can lose its record. A stop during a driver or PHD2 connect loses it and keeps the command's intent.
- The frame commit (ADR 0006) is unchanged.
- How a real mount, camera or PHD2 reports these readings was not checked on hardware.

## References

ADRs 0006, 0007, 0010, 0031, 0053; docs/06-session-journal.md; issues #142 and #388.
