# 0097. Alert the operator when the disk does not answer in an open session

- Status: Accepted
- Date: 2026-12-13

## Context

[ADR 0093](0093-give-up-opening-a-session-when-the-data-root-does-not-answer.md) bounds the opening of a session, and nothing after it. On a disk that hangs, a running sequence waits for good on a frame commit or a journal record, and a flip whose intent write hangs is never sent. Stop and the tracking cutoff still act ([ADR 0024](0024-cutoff-without-a-journal-record.md)), but the operator is told nothing ([#558](https://github.com/ceebeelabs/postvorta/issues/558)). The owner decided on 2026-12-13 to alert only.

## Decision

We will alert the operator while **one file operation** on the open session's journal or frame files has not returned after 10 seconds, the limit of ADR 0093, as seen by the watch that ADR 0093 keeps around those files.

- The alert is in the state as `data_root.alert`, and the page shows it among its alerts. It says that the disk is not answering and the sequence is waiting on it, and that nothing more is exposed or saved until it answers. With a mount configured it also says that a flip that is due is not sent, and that the tracking cutoff still turns tracking off. Where no cutoff can act on the mount at that moment, it says that instead, and to check the mount.
- It clears once no operation is that old. A disk that is only slow, such as one that is waking, shows it for a while and then goes on.
- Nothing is given up, paused, ended or refused because of it, and no device command is sent. The frame commit, the journal, reconcile and the start of an exposure are as they were.

## Considered options

- **Alert only (chosen).** The sequence waits as before, and the operator can look at the disk, press Stop or leave it.
- **Give the operation up, or pause the sequence.** A frame commit or a journal record that is given up may still be made later, and what is saved would then not be known. The owner left this out.

## Consequences

The operator is told of a hung disk where the page is open; nothing reaches an operator who is not looking at it, and the alert is not kept once it has cleared.

The text is that of a disk that hangs. One operation that does not return off the sequence's path, such as keeping an image that no exposure waits for, raises it too, though capture may go on.

Not seen: anything on the data root that does not go through the watched files, among it the closing of a file and the reading of a frame for its preview. The alert also goes when the session is closed for another to be opened, whether or not the operation has returned; that opening is then given up or refused (ADR 0093). How a hung disk behaves was not checked.

## References

- [ADR 0011](0011-confirmed-meridian-flip.md)
- [ADR 0030](0030-runtime-and-capture-independence.md)
- [Architecture, section 5](../07-architecture.md#5-the-api)
