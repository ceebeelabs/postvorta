# 0051. Stop and the token-file check

- Status: Proposed
- Date: 2026-12-09

## Context

Every request, Stop included, is checked against the token file ([ADR 0032](0032-network-exposure-and-token.md)): charter rule 7, and the rule that no command is accepted from another device without the token. The check runs on a thread of its own (`token::Checker`), so it holds neither the executor nor the capture path (charter rule 4). It does hold the request: a Stop waits for the answer of the check.

What the code does today (read, not measured on a machine):

- The file is looked at by its metadata. Only if that changed since the last good read, or the last read failed, is the file read again and `/bin/ls -le` run on macOS to find an access control list that grants access.
- That program is run with no deadline. If it hangs, the check does not end, and every request behind it waits, Stop included.
- Whether `ls -le` can hang on a real Mac, for instance on a stalled volume, was not checked. Nothing here says it does.

The question (issue #317): may Stop skip the check, so that a stalled check cannot delay it? Rule 4 says capture never waits for the interface; rule 7 says a command needs the token. Stop is the one command that must be easy to send.

## Decision

This is a proposal for the owner. We would keep the token on Stop and bound the check: the program the check runs gets a deadline (a few seconds, a figure to choose), and a check that does not end in time fails closed, as a token file that cannot be used does today: the request is refused with a message that says so, and the next request looks again.

## Considered options

- **Keep the check, add a deadline (recommended).** Rule 7 holds for every command, and a hung check ends in a refusal in seconds instead of never. It costs a Stop that is refused in that case; the operator still has Ctrl-C or SIGTERM on the core's terminal, which does not need the token (and, after the change that closes #317, waits for the frame and step under way). Needs a small change in `token.rs` and a test with a stand-in program that hangs.
- **Skip the check for Stop on the loopback address.** Stop is never delayed. It breaks the rule that no command is accepted without the token, for any program on the same Mac. Not recommended.
- **Accept Stop with the last verified token while the check is slow.** Still needs a token, but a token that was rotated away stays good for as long as the check hangs. Weaker than the first option for a small gain.
- **Leave it as it is.** Nothing changes, and a hung check can hold a Stop.

## Consequences

If the first option is accepted, a change follows, with a test and a bench step: run `ls -le` on a token file on the real Mac, with the volume busy if that can be arranged, and note how long it takes. Not checked on hardware: how long `ls -le` takes on a real Mac, and whether it can hang.

## References

Charter, "The rules" 4 and 7; ADR 0032; `crates/postvorta/src/token.rs`; issue #317.
