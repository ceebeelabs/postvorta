# 0006. Frame commit protocol

- Status: Accepted
- Date: 2026-12-05

## Context

A frame must be durably committed before anything calls it saved, and a committed frame is never overwritten. On macOS `fsync` does not flush the drive; `F_FULLFSYNC` does, and Rust's `File::sync_all` uses it on Apple targets. `std::fs::rename` replaces an existing file. No formal Apple document we found says when a renamed directory entry is durable.

## Decision

We will write a `.part` file in the session directory, sync it, read it back and validate it (including that the data array its header implies is complete), journal its length and CRC32 (`commit_intent`), rename it with `RENAME_EXCL` semantics, sync the directory, and journal `frame_saved`. Any error stops the sequence. Restart finishes a commit only when a file matches its `commit_intent`. We will support APFS only and probe these operations at session start. A partial file is removed only by the process that just created it and failed to write it.

## Considered options

- **Full syncs and a recorded checksum (chosen).** Restart can prove which file is whole.
- **Rename, then journal, with no `commit_intent`.** One sync fewer, but restart could judge a file only by its structure.
- **`F_BARRIERFSYNC` for the intermediate steps.** Possibly cheaper, but needs direct system calls; revisit if timings require it.
- **`std::fs::rename` after checking that the target is absent.** The check and the rename are not atomic.

## Consequences

Five full syncs per frame, cost unmeasured. Directory durability rests on a conservative choice and a forum answer, not a documented guarantee, and no drive's behavior is proven. Linux CI exercises the logic, not macOS durability. Adds `rustix` and `crc32fast`. Revisit if bench timings are unacceptable.

## References

- docs/06-session-journal.md, "The frame commit", with sources
- https://raw.githubusercontent.com/apple-oss-distributions/xnu/main/bsd/man/man2/fcntl.2
- https://raw.githubusercontent.com/apple-oss-distributions/xnu/main/bsd/man/man2/rename.2
- Issue #7
