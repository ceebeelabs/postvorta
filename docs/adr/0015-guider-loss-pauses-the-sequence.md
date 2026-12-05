# 0015. Loss of the guider pauses the sequence for the operator

- Status: Proposed
- Date: 2026-12-05

## Context

PHD2 keeps going after losing a star, reports no reason when guiding stops, may reconnect a camera by itself, and cannot replay a settle result to a client that reconnects. Frames must not be discarded, and a mount-moving command must not be repeated on a guess.

## Decision

The guider counts as lost on any of: the connection closing or an unreadable line; `GuidingStopped`, `LoopingExposuresStopped` or `LockPositionLost` that Postvorta did not cause; an unexpected `Paused` or app state; or no frame with a locked star for 20 seconds (configurable).

- **During an exposure:** we will let it finish, commit it, record in the journal that guiding was interrupted and why, start no further exposure, and ask the operator. A shorter star loss is recorded and does not pause.
- **During settling:** on a failed `SettleDone`, a loss as above, or Postvorta's own deadline, we will start no exposure and ask the operator.
- We will not send `guide`, `dither`, `stop_capture` or `set_connected` automatically in response. Recovery needs the operator's confirmation.
- After reconnecting, we will query and show the state, and treat what happened meanwhile as unknown.

## Considered options

- **Finish, flag and pause (chosen).** Keeps data; invents nothing.
- **Abort the exposure.** Throws away a frame that may be usable.
- **Retry guiding or dithering automatically.** Moves the mount on a guess.
- **Continue unguided.** Produces frames without the operator knowing their risk.

## Consequences

The operator must act on every real loss. PHD2 may still be sending corrections while Postvorta waits. Tests cover each trigger during exposure and settling, and assert that no motion request follows. Revisit with unattended operation.

## References

[Guiding](../03-guiding.md), sections 1 and 2; bench G4 and G5.
