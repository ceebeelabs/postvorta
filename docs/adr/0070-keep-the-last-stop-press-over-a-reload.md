# 0070. Keep the page's last Stop press over a reload

- Status: Proposed
- Date: 2026-12-10

## Context

The page marks a Stop result that is not known to be the result of its last press ([ADR 0065](0065-name-the-press-a-stop-result-belongs-to.md)). It held that press in the script only, so a reload forgot it: after a press with no answer, the loaded page showed an earlier press's result unmarked, "the mount answered that it stopped" included ([issue #418](https://github.com/ceebeelabs/postvorta/issues/418)).

## Decision

This amends ADR 0065. We will keep what the page knows of its last press in the browser's `sessionStorage`, which is kept for one tab over its reloads. It is written when Stop is pressed, before the request is sent, and again when the answer gives the press's number. A loaded page marks a result by it as the page before the reload did.

Where the browser refuses to read or write it, Stop is sent as before and only the reload forgets the press.

What Stop sends does not change.

The tests give the script a stand-in for the storage. That a real browser keeps `sessionStorage` over a reload was not confirmed against the specification or in a browser; it is a step of bench A2.

## Considered options

- **`sessionStorage` (chosen).** It belongs to the tab that pressed, and nothing changes in the core.
- **`localStorage`.** It would also reach a new tab and a restarted browser. Not chosen: tabs would write over each other's press, and a mark would stay until that browser pressed Stop again.
- **An ID made by the page and sent with Stop.** The page could find its own result when the answer was lost. Not chosen here, as in ADR 0065: Stop would have a body to read, and the page would still have to keep the ID over the reload.

## Consequences

- A reload no longer clears the mark of a press whose answer was lost: it stays until a later press is answered.
- As on a page that stays open, once the core has restarted, a result of the new run is marked on a tab that pressed Stop in an earlier one, until it presses again.
- A new tab has not pressed Stop and shows the latest result unmarked.
- Where there is no result to show, as with no mount configured, a loaded page says nothing of the earlier press.

## References

Issue #418; ADR 0065; [07-architecture.md](../07-architecture.md), section 7; `crates/postvorta/ui/app.js`; `crates/postvorta/tests/page.test.js`.
