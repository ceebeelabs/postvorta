# 0099. Open a session from disk only to show it

- Status: Proposed
- Date: 2027-01-01

## Context

Opening a session from disk is how the operator goes on after a crash, and also how they look at an old one. Until now, opening it also started its sequence, except in the one case [ADR 0077](0077-hold-skipped-lights-until-resume.md) holds: with no mount configured, lights skipped earlier and a light first in line. On the bench (issue [#592](https://github.com/ceebeelabs/postvorta/issues/592)), the operator opened a session after a crash, Postvorta recorded the interrupted step as unknown and paused for the cover of the dark block, and answering that one prompt sent the cooler target and started the next exposure. No Resume was asked for, and nothing said the sequence was about to go on. The owner decided on 2027-01-01 that going on after a restart is the operator's explicit choice.

## Decision

This amends ADR 0077, and the rest of what earlier records say about opening a session, in that the hold is no longer a case but the rule. Opening a session from disk only shows it: its frames, its last pause and what is recorded as unknown. It sends no device command and answers no prompt on the way to capturing. Its status is `paused`, and capture goes on only after an explicit `resume` without a session.

Reconcile is unchanged: the interrupted step is still recorded as unknown on opening, and a finding, or a step other than an exposure with an unknown outcome, still stops the session for the operator first (`needs_resolution`).

The pause says what Resume will do next: the question of the cover that it asks first, if it does; with a mount, that the mount's questions come first; the cooler target it sends, if it is not yet sent in this run; and the frames it takes, a retake named as one ("retake frame 2, then frames 3 and 4"). Where no frame is left, it says so. The text is built from the same state the run uses. When lights skipped earlier are planned again, the pause has the kind `skipped_lights` and says so as ADR 0077 does; otherwise its kind is `opened`. A pause made by opening is not journaled as `sequence_paused`, as in ADR 0077.

Connecting a device is a command. Before it verifies the camera and the wheel, opening only looks at what they report. If one reports itself disconnected, or a failed connection, opening sends it nothing: the session is shown with the reason that the device is not reported connected, with no sequence made, and a `resume` without a session connects the devices through their role checks and shows the session again, now with what a further Resume does. A device that reports itself connected is only asked for its properties, as before.

Every question that belongs to the resumed work (the cover, the mount, the guider) is asked after Resume, not before. With a mount, the confirmation of the cutoff limits still comes with opening, because the claim of the mount and its cutoff belong to the session being open and not to its sequence.

## Considered options

- **Open shows, Resume goes on (chosen).** Looking at a session can never start an exposure or a command.
- **Keep one step, and have the prompt say that answering it resumes the sequence.** The operator still starts capture by answering a question about something else.

## Consequences

An operator who opens a session to go on with it presses Resume once more. Every test that reopened a session and expected capture now sends Resume. The page already shows Resume for a paused sequence; wording of the interface beyond the Resume text is left to issue #96. Tests run against the fakes; how a real camera and mount behave after a reopened session is not checked.

## References

ADRs 0008, 0070, 0077; issues #592, #445, #96.
