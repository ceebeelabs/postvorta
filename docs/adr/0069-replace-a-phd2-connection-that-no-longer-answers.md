# 0069. Replace a PHD2 connection that no longer answers

- Status: Accepted
- Date: 2026-12-10

## Context

A claim connects PHD2 again when its connection is lost ([ADR 0055](0055-connect-phd2-again-for-a-kept-claim.md), [ADR 0059](0059-connect-phd2-again-while-an-open-sessions-sequence-does-not-run.md), [ADR 0061](0061-connect-phd2-again-while-a-sequence-runs.md)). A connection counts as lost when it closes or a read or write fails. One that stays open to a PHD2 that no longer answers on it was kept for good, so a tracking cutoff could not stop PHD2 over it even where PHD2 would have taken a new connection (issue #371).

## Decision

**While a claim keeps PHD2 connected, it also asks whether PHD2 still answers:** a second after the last attempt or answer it sends `get_app_state`, which only reads. The second is that of ADR 0055, a choice and not a measurement.

**The connection is closed if all of these hold**, and is then made again at once:

- no answer came within `read_seconds`, the configured wait for a request that only reads;
- nothing else came from PHD2 on the connection since the question was sent;
- no request on it that does more than read is still waiting for its answer. PHD2 may take longer over one, such as `set_connected`, which has its own deadline.

**A waiting read does not keep the connection.** A read, a `get_` method, is itself unanswered, so it says nothing for PHD2. During a long exposure the sequence reads the app state about as often as the connection is probed, so one such read can be waiting every time a probe gives up.

**The closed connection is a lost one** in every respect: a running sequence pauses for a lost guider ([ADR 0015](0015-guider-loss-pauses-the-sequence.md)), every confirmation about PHD2 lapses, and an answer to a question asked on it is not taken.

## Considered options

- **One unanswered read closes it (chosen).** The wait is the operator's own `read_seconds`, so no new setting or limit is needed.
- **Any waiting request keeps the connection.** Simpler, but repeated reads can then keep a silent connection for as long as an exposure lasts.
- **Several unanswered reads in a row.** Fewer connections replaced for a PHD2 that is only slow, but later, and the number would be a guess.
- **TCP keepalive.** Shows that the other machine's network stack answers, not that PHD2 does.
- **Ask only when the cutoff comes.** Rejected for connecting in ADR 0055, for the time it takes before the limit.

## Consequences

- This amends the second consequence of ADR 0055 and the third of ADR 0061, and the statement of ADR 0055 that nothing is requested of PHD2: a claim with no session now sends it `get_app_state`.
- A PHD2 that is busy for longer than `read_seconds` and sends nothing meanwhile has its connection replaced, and the operator is asked about PHD2 again. Whether and when PHD2 does that is not known.
- A PHD2 that takes new connections and answers on none of them has them replaced over and over. The cutoff cannot stop it, as before: tracking off is sent after `stop_capture` gets no answer or has no connection.
- A claim the operator has not confirmed, which no cutoff acts for, does not ask, as it does not connect again.
- Tests run against the fake. How PHD2 behaves is not checked on hardware.

## References

ADRs 0015, 0055, 0059, 0061; issue #371.
