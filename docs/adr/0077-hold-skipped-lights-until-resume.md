# 0077. Hold a reopened session that would take skipped lights at once

- Status: Accepted
- Date: 2026-12-11

## Context

[ADR 0070](0070-tell-the-operator-of-skipped-lights-planned-again.md) tells the operator that lights skipped earlier are planned again, and holds nothing. With no mount configured, and with the cover recorded as off, opening the session starts capture at once, so the message comes with an exposure already under way and skipping again takes a Stop first (issue #445). The owner decided that the sequence waits in that case alone.

## Decision

This amends ADR 0070 in that a message is no longer all there is. When a session on disk is opened, its sequence is not run, and its status is `paused`, if all of these hold:

- lights skipped earlier are planned again;
- the sequence would otherwise start at once: no mount is configured, and the first frame left to take is a light for which the cover is not asked about;
- Stop was not pressed since the command.

The pause says that capture is waiting for Resume and how many skipped lights are planned again. The existing `resume` takes them, and the existing `skip_lights` leaves out every light not saved. There is no new command or prompt, and the hold sends nothing to a device.

Nothing else waits. Where the cover is asked about, that question already holds the sequence. With a mount, the questions about it come first, with the skip offered beside them, and the answer to the last one is followed by no further hold.

The hold is not journaled as `sequence_paused`: the sequence has not run, and the record would take the place of the last pause that reconcile reports. Every later opening finds the same lights and holds again while one of them is still to be taken.

## Considered options

- **Open paused (chosen).** It waits only after the operator has said once that those lights were not to be taken.
- **A choice to skip on opening a session.** Nothing is held, but the operator would have to choose before seeing the message.
- **Keep ADR 0070 as it is.** Opening by mistake costs up to one unwanted light exposure.

## Consequences

Taking the lights after all costs one more press, and an operator who opens the session and walks away captures nothing until Resume. Tests run against the fakes.

## References

ADRs 0056, 0067, 0070; issue #445.
