# 0065. Name the press a Stop result belongs to

- Status: Proposed
- Date: 2026-12-10

## Context

The state holds what became of the latest Stop sent to the mount and PHD2, and the page draws it. Nothing in it said which press that was. When Stop was pressed again and the core did not answer, the page showed the earlier press's result, "the mount answered that it stopped" included, under "Stop has NOT been answered" (issue #390).

The core already counts presses ([ADR 0045](0045-what-stop-does-to-a-sequence.md)), and the count begins again with each run. Stop takes no ID and its body is not read ([ADR 0009](0009-command-identity.md)).

## Decision

We will name the press by the core's count in both places:

- the state's `stop.press` is the press whose result `stop` holds;
- the answer to an accepted `POST /api/stop` gives `run_id` and `press`, the number of that press.

Once Stop has been pressed on it, the page shows a result plainly only if its run is the answer's and its `press` is that number or a later one. Anything else, a result under a press with no answer included, stays visible under a line that says it is not known to be the result of the last press.

What Stop sends the core, the mount and PHD2 does not change.

## Considered options

- **The core's press number (chosen).** Nothing new is sent, and a later press, from another device too, counts as newer.
- **An ID made by the page and sent with Stop, echoed in the state.** The page could know its own result even when the answer is lost. Not chosen: Stop would have a body to read.
- **The page remembers the number it saw when Stop was pressed.** No change to the core. Not chosen: a view that is behind, or an earlier press still on its way, would pass an earlier result off as the new one.
- **Remove the result instead of marking it.** Not chosen: after a press that was refused or never arrived, it would hide what the core last knew of the mount and PHD2.

## Consequences

- If the answer to a press is lost although the core got it, its result stays marked on that page until a later press is answered or the page is loaded again.
- A page that has not pressed Stop since it was loaded shows the latest result unmarked, as before.

## References

Issue #390; [07-architecture.md](../07-architecture.md), section 7; `crates/postvorta/ui/app.js`.
