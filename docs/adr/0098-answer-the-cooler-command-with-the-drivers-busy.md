# 0098. Answer the cooler command with the driver's Busy

- Status: Accepted
- Date: 2027-01-01

## Context

`Camera::cool_to` waited for the camera's Ok within `cooler_command_seconds`. On the bench (ASI1600MM Pro, `indi_asi_ccd` 2.8, INDI 2.2.6) the driver answers a new temperature target Busy at once, turns the cooler on, and answers Ok only when the sensor is at the target, 255 to 362 seconds later. The command therefore ended Unknown and stopped the capture path while the camera went on cooling ([#590](https://github.com/ceebeelabs/postvorta/issues/590)). The owner decided on 2027-01-01 that the answer to the command is the driver's acknowledgment, not the arrival at the target.

## Decision

We will end the cooler command Done when, after it is sent, the driver has answered it with Busy or Ok and the camera reports its cooler on, within `cooler_command_seconds`. A Busy that the property had before the send is not the answer. Alert ends it Failed, and no answer by the deadline ends it Unknown, as before. The command no longer requires the temperature to be near the target.

The wait for the temperature stays the sequence's: before every exposure the cooler must read on and the temperature settled (not busy) within the plan's tolerance of the target, until `cooling_wait_seconds` has passed and the sequence pauses (ADR 0040). A reading that is Busy with a last value inside the tolerance is not settled.

## Considered options

- **Busy or Ok, with the cooler on (chosen).** Uses what the driver reports and leaves the temperature to the one loop that already judges it.
- **Ok at the target, with `cooler_command_seconds` as long as the cooldown.** Makes the two deadlines one limit and stops the path if the cooldown is longer.

## Consequences

`cooler_command_seconds` can stay short. A camera that never reaches its target now ends in the cooling timeout pause with the path not stopped, and the cooler stays on. Not known: whether the driver answers Ok for a target the cooler cannot reach. The protocol does not tie an answer to a command, so a Busy update that a running cooldown sends after the command cannot be told from its answer. This was not checked on other cameras.

Known limit, measured on this camera (ASI1600MM Pro, `indi_asi_ccd` 2.8, 2027-01-01, [#590](https://github.com/ceebeelabs/postvorta/issues/590), [#38](https://github.com/ceebeelabs/postvorta/issues/38)): a driver that has lost its camera (USB cable pulled and put back) went on reporting the connection on, the cooler on and the old temperature for 13 minutes, and answered a new target Ok within 4 ms from that stale reading while the camera was not cooling. The command ends Done in that case too. Nothing at the level of this command can tell that answer from a true one; the later checks (the exposure's Alert, "the camera reports alert") are what stopped the session. The staleness of readings is tracked from #38.

## References

- [ADR 0040](0040-cooling-readiness-and-no-automatic-warm-up.md)
- [ADR 0041](0041-step-deadlines-come-from-the-configuration.md)
- [ADR 0042](0042-send-after-an-unanswered-command.md)
- [INDI notes](../01-indi.md)
