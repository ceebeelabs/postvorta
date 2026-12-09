# 0051. Stop and the token-file check

- Status: Accepted
- Date: 2026-12-09

## Context

Every request, Stop included, is checked against the token file ([ADR 0032](0032-network-exposure-and-token.md)): charter rule 7, and the rule that no command is accepted from another device without the token. The check runs on a thread of its own (`token::Checker`), so it holds neither the executor nor the capture path (charter rule 4). It does hold the request: a Stop waits for the answer of the check.

What the code does today (read, not measured on a machine):

- The file is looked at by its metadata. Only if that changed since the last good read, or the last read failed, is the file read again and `/bin/ls -le` run on macOS to find an access control list that grants access.
- That program is run with no deadline. If it hangs, the check does not end, and every request behind it waits, Stop included.
- Whether `ls -le` can hang on a real Mac, for instance on a stalled volume, was not checked. Nothing here says it does.

The question (issue #317): may Stop skip the check, so that a stalled check cannot delay it? Rule 4 says capture never waits for the interface; rule 7 says a command needs the token. Stop is the one command that must always be easy to send, and an operator at a tablet has no Ctrl-C or signal to fall back on.

## Decision

We will give the program the token check runs a deadline, and treat Stop differently from every other request when the check is stuck.

- **The deadline.** The check's program (`/bin/ls -le`) is ended after a few seconds. The figure is a choice, not a measurement: about 5 s, to be set in the change. A check that ends in time works as today.
- **Every request but Stop.** A check that does not end in time fails closed: the request is refused with a message that says the token file could not be checked, and the next request looks again, as a token file that cannot be used is handled today.
- **Stop alone.** When the check has timed out, or is still running past the deadline, a Stop is accepted if its token matches the last token the check verified. If no token has been verified yet in this run, Stop is refused.
- A token is always required. No request is accepted without one.

This does not touch the token file, its mode or its rotation. It changes only what a request waits for, and what Stop may do while the check is stuck.

The change itself is not in this record's pull request. It follows in its own issue, with a test that uses a stand-in program that hangs, one test for Stop accepted with the last verified token, and one for every other request refused.

## Considered options

- **A deadline, fail closed for all requests (the earlier recommendation).** Rule 7 holds without an exception, and a hung check ends in a refusal in seconds instead of never. Not chosen: the refusal covers Stop too, so an operator at a tablet, who has no Ctrl-C or signal, cannot stop the rig while the check is stuck.
- **A deadline, and Stop accepted with the last verified token while the check is stuck (chosen).** Stop only ever makes the rig safer, and it still needs a token. It costs the exception below.
- **Skip the check for Stop on the loopback address.** Stop is never delayed, but it is accepted with no token, from any program on the same Mac. Not chosen: a token would not always be required.
- **Leave it as it is.** A hung check can hold every request, Stop included, for ever. Not chosen.

## Consequences

- A token that was rotated away can still send Stop while the check is stuck, and only Stop. Every other command needs a check that ended.
- With no token verified yet in a run, a stuck check refuses Stop too. The operator has the terminal's Ctrl-C, SIGTERM or SIGHUP then, which need no token and now wait for the frame and step under way.
- Rule 7 still holds in that a token is always required.
- The deadline's figure is a choice. Not checked on hardware: how long `ls -le` takes on a real Mac, and whether it can hang, for instance with a busy or stalled volume. Bench step: run it on a token file on the real Mac with the volume busy, and note the time.
- The change needs its own issue and a test with a stand-in program that hangs. Until it is made, the check has no deadline, as above.

## References

Charter, "The rules" 4 and 7; ADR 0032; `crates/postvorta/src/token.rs`; issue #317.
