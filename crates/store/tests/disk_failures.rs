//! A full disk, a quota and a failed sync stop the session safely
//! (docs/06-session-journal.md, "Full disk").

mod common;

use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::sync::Arc;

use common::delivery::*;
use common::*;
use postvorta_model::FrameSink;
use postvorta_store::commit::{Cause, Frames, Removal};
use postvorta_store::fs::Disk;
use postvorta_store::journal::{Entry, OpenError};

const GIB: u64 = 1 << 30;

/// What the preflight counts for one frame of `expected`: two header blocks
/// and the 4,800 data bytes rounded up to two blocks.
const FRAME: u64 = 4 * 2880;

/// Full disk, quota, and a sync's input/output error.
const KINDS: [ErrorKind; 3] = [
    ErrorKind::StorageFull,
    ErrorKind::QuotaExceeded,
    ErrorKind::Other,
];

/// The journal and the commit share the faults.
fn faulty(root: &TempRoot, faults: &Faulty) -> Arc<Frames> {
    let journal = root.create(environment(faults.clone())).unwrap();
    Frames::new(Arc::new(journal), Box::new(faults.clone()))
}

/// Frame 1 is saved; then each file operation of frame 2's commit fails in
/// turn, with each kind of error.
#[test]
fn an_error_at_any_step_stops_the_session_and_removes_only_a_partial_file() {
    for kind in KINDS {
        let mut removed_at = BTreeSet::new();
        let mut verified_kept = 0;
        for calls in 0.. {
            let root = TempRoot::new();
            let faults = Faulty::default();
            faults.with_kind(kind);
            let frames = faulty(&root, &faults);
            commit(&frames, 1, 1).unwrap();
            let earlier = fs::read(root.directory().join(saved(1))).unwrap();
            // A file an earlier attempt at frame 2 left.
            fs::write(root.directory().join(part(2, 1)), b"an earlier try").unwrap();

            let (mut sink, result) = receive(&frames, 2, 2);
            faults.fail_nth(calls);
            let _ = deliver(&mut sink, &delivery(), 1000);
            let result = result.wait();
            let Some(op) = faults.failed() else {
                result.unwrap();
                break;
            };
            let call = format!("{kind:?}, call {calls}, {op:?}");
            let error = result.expect_err(&call);
            let refused = frames.receive(frame(3), 1, expected(3)).err();
            assert_eq!(refused.map(|r| r.cause), Some(Cause::Stopped), "{call}");
            drop((sink, frames));

            assert_eq!(
                fs::read(root.directory().join(saved(1))).unwrap(),
                earlier,
                "{call}"
            );
            assert_eq!(
                fs::read(root.directory().join(part(2, 1))).unwrap(),
                b"an earlier try",
                "{call}"
            );
            let entries = entries(&root);
            let saved_frames = entries.iter().filter(
                |entry| matches!(entry, Entry::FrameSaved { frame: id, .. } if *id == frame(2)),
            );
            assert_eq!(saved_frames.count(), 0, "{call}");

            let temporary = root.directory().join(part(2, 2));
            let intended = entries.iter().any(
                |entry| matches!(entry, Entry::CommitIntent { frame: id, .. } if *id == frame(2)),
            );
            if intended && !root.directory().join(saved(2)).exists() {
                assert!(temporary.is_file(), "{call}: the verified file is kept");
                assert_eq!(error.removal, None, "{call}");
                verified_kept += 1;
            }
            if let Some(removal) = &error.removal {
                let Removal::Removed(removed) = removal.as_ref() else {
                    panic!("{call}: {error}");
                };
                assert_eq!(removed, &part(2, 2), "{call}");
                assert!(!temporary.exists(), "{call}");
                assert_eq!(error.kept, None, "{call}");
                assert!(error.to_string().contains("was removed"), "{error}");
                let recorded = entries.iter().any(|entry| {
                    matches!(entry, Entry::FrameNotSaved { reason, kept_path: None, .. }
                        if reason.contains("was removed"))
                });
                assert!(recorded, "{call}: {entries:?}");
                removed_at.insert(format!("{op:?}"));
            }
            if let Some(kept) = &error.kept {
                assert!(root.directory().join(kept).is_file(), "{call}: {error}");
            }
        }
        // Writing and syncing the temporary file, and nothing else.
        assert_eq!(
            removed_at.into_iter().collect::<Vec<_>>(),
            ["Seek", "Sync", "Write"],
            "{kind:?}"
        );
        assert!(verified_kept > 0, "{kind:?}");
    }
}

#[test]
fn a_partial_file_that_cannot_be_removed_stays_and_is_listed() {
    let root = TempRoot::new();
    let faults = Faulty::default();
    let frames = faulty(&root, &faults);
    faults.fail(Op::Write, 1);
    faults.fail(Op::Remove, 0);
    let error = commit(&frames, 1, 1).unwrap_err();
    assert_eq!(faults.unused_faults(), 0);
    assert_eq!(error.kept, Some(part(1, 1)));
    assert!(matches!(error.removal.as_deref(), Some(Removal::Failed(_))));
    assert!(error.to_string().contains("removing it failed"), "{error}");
    drop(frames);

    assert!(root.directory().join(part(1, 1)).is_file());
    let entries = entries(&root);
    let [
        Entry::FrameNotSaved {
            reason, kept_path, ..
        },
    ] = &entries[..]
    else {
        panic!("{entries:?}");
    };
    assert_eq!(*kept_path, Some(part(1, 1)));
    assert!(reason.contains("removing it failed"), "{reason}");
}

/// A verified file whose `commit_intent` may or may not have reached the
/// journal is kept.
#[test]
fn a_failed_commit_intent_keeps_the_verified_file() {
    for op in [Op::Append, Op::Sync] {
        let root = TempRoot::new();
        let faults = Faulty::default();
        let journal = root.create(environment(faults.clone())).unwrap();
        let frames = Frames::new(Arc::new(journal), Box::new(Faulty::default()));
        let before = root.bytes();
        faults.fail(op, 0);
        let error = commit(&frames, 1, 1).unwrap_err();
        assert!(matches!(error.cause, Cause::Journal(_)), "{error}");
        assert_eq!((error.kept, error.removal), (Some(part(1, 1)), None));
        let refused = frames.receive(frame(2), 1, expected(2)).err().unwrap();
        assert_eq!(refused.cause, Cause::Stopped);
        drop(frames);
        assert!(root.directory().join(part(1, 1)).is_file());
        assert_eq!(root.bytes(), before, "{op:?}: not cut back");
    }
}

/// What a transfer left is evidence, not a failed write.
#[test]
fn a_failed_transfer_still_keeps_its_file() {
    let root = TempRoot::new();
    let faults = Faulty::default();
    let frames = faulty(&root, &faults);
    let (mut sink, result) = receive(&frames, 1, 1);
    sink.begin(delivery().len() as u64).unwrap();
    sink.write(&delivery()[..HEADER + 100]).unwrap();
    sink.fail("the connection was lost");
    let error = result.wait().unwrap_err();
    assert_eq!((error.kept, error.removal), (Some(part(1, 1)), None));
    assert_eq!(faults.count(Op::Remove), 1); // the probe's own file
    assert!(root.directory().join(part(1, 1)).is_file());
}

#[test]
fn less_than_three_frames_and_a_gibibyte_refuses_the_exposure() {
    let root = TempRoot::new();
    let faults = Faulty::default();
    let frames = faulty(&root, &faults);
    let needed = 3 * FRAME + GIB;

    faults.report_free(needed - 1);
    let refused = frames.receive(frame(1), 1, expected(1)).err().unwrap();
    assert_eq!(
        refused.cause,
        Cause::NoRoom {
            needed,
            available: needed - 1
        }
    );
    assert_eq!((refused.kept, refused.removal), (None, None));

    // Space was freed: the refusal stopped the exposure, not the session.
    faults.report_free(needed);
    commit(&frames, 1, 1).unwrap();
}

#[test]
fn free_space_that_cannot_be_established_refuses_the_exposure() {
    let root = TempRoot::new();
    let faults = Faulty::default();
    let frames = faulty(&root, &faults);
    faults.fail(Op::FreeSpace, 0);
    let refused = frames.receive(frame(1), 1, expected(1)).err().unwrap();
    assert!(
        matches!(refused.cause, Cause::FreeSpaceUnknown(_)),
        "{refused}"
    );
}

#[test]
fn the_preflight_can_be_disabled_for_the_bench() {
    let root = TempRoot::new();
    let faults = Faulty::default();
    faults.report_free(0);
    let journal = root.create(environment(faults.clone())).unwrap();
    let frames = Frames::without_preflight(Arc::new(journal), Box::new(faults.clone()));
    commit(&frames, 1, 1).unwrap();
    assert_eq!(faults.count(Op::FreeSpace), 0);
}

/// The probe's five calls, each failing in turn.
#[test]
fn a_failed_probe_refuses_the_session() {
    for kind in KINDS {
        for op in [
            Op::CreateFrame,
            Op::Sync,
            Op::Rename,
            Op::SyncDir,
            Op::Remove,
        ] {
            let root = TempRoot::new();
            let faults = Faulty::default();
            faults.with_kind(kind);
            faults.fail(op, 0);
            let error = root.create(environment(faults.clone())).err().unwrap();
            assert!(matches!(error, OpenError::Probe(_)), "{op:?}: {error}");
            assert!(!root.directory().exists(), "{op:?}");
            // Its own file is gone, unless removing it is what failed.
            let left = files(root.path());
            if op == Op::Remove {
                assert_eq!(left.len(), 2, "{left:?}");
                assert!(error.to_string().contains(".probe-"), "{error}");
            } else {
                assert_eq!(left, ["postvorta.lock"], "{op:?}");
            }
        }
    }
}

/// Every file under the root with its bytes, but for the lock and the
/// probe's own file.
fn snapshot(root: &TempRoot) -> Vec<(String, Vec<u8>)> {
    files(root.path())
        .into_iter()
        .filter(|name| name != "postvorta.lock" && !name.contains(".probe-"))
        .map(|name| {
            let bytes = fs::read(root.path().join(&name)).unwrap();
            (name, bytes)
        })
        .collect()
}

/// Opening an existing session runs the probe first: each of its calls
/// failing in turn refuses the open and changes no file.
#[test]
fn a_failed_probe_refuses_an_existing_session() {
    for kind in KINDS {
        for op in [
            Op::CreateFrame,
            Op::Sync,
            Op::Rename,
            Op::SyncDir,
            Op::Remove,
        ] {
            let root = TempRoot::new();
            let frames = Frames::new(Arc::new(root.create(disk()).unwrap()), Box::new(Disk));
            commit(&frames, 1, 1).unwrap();
            drop(frames);
            // A torn tail the open would otherwise repair.
            let mut torn = root.bytes();
            torn.extend_from_slice(b"{\"seq\":");
            root.put(&torn);
            let before = snapshot(&root);
            assert!(before.len() >= 2, "{before:?}");

            let faults = Faulty::default();
            faults.with_kind(kind);
            faults.fail(op, 0);
            let error = root.open(environment(faults.clone())).err().unwrap();
            assert!(matches!(error, OpenError::Probe(_)), "{op:?}: {error}");
            assert_eq!(faults.unused_faults(), 0, "{op:?}");
            assert_eq!(snapshot(&root), before, "{op:?}");
            if op == Op::Remove {
                assert!(error.to_string().contains(".probe-"), "{error}");
            }
        }
    }
}

#[test]
fn a_probe_that_passes_lets_an_existing_session_open() {
    let root = TempRoot::new();
    drop(root.create(disk()).unwrap());
    let opened = root.open(disk()).unwrap();
    drop(opened);
    let journal = format!("{}/journal.jsonl", session());
    assert_eq!(files(root.path()), ["postvorta.lock".to_owned(), journal]);
}

#[test]
fn a_probe_replaces_and_removes_no_file_it_did_not_make() {
    let part_name = format!(".probe-{}.part", session());
    let done_name = format!(".probe-{}", session());
    for name in [part_name, done_name] {
        let root = TempRoot::new();
        fs::write(root.path().join(&name), b"not the probe's").unwrap();
        assert!(matches!(root.create(disk()), Err(OpenError::Probe(_))));
        assert_eq!(
            fs::read(root.path().join(&name)).unwrap(),
            b"not the probe's"
        );
        assert_eq!(files(root.path()).len(), 2, "{name}");
        // The refusal names the file and says it is safe to remove.
        let message = match root.create(disk()) {
            Err(error) => error.to_string(),
            Ok(_) => panic!("{name}"),
        };
        assert!(message.contains(&name), "{message}");
        assert!(message.contains("remove it and open again"), "{message}");
    }
}

/// Removing the file the message names is all it takes.
#[test]
fn removing_the_named_leftover_lets_the_session_start() {
    let part_name = format!(".probe-{}.part", session());
    let done_name = format!(".probe-{}", session());
    for name in [part_name, done_name] {
        let root = TempRoot::new();
        fs::write(root.path().join(&name), b"left").unwrap();
        assert!(root.create(disk()).is_err());
        fs::remove_file(root.path().join(&name)).unwrap();
        drop(root.create(disk()).unwrap());
    }
}

#[test]
fn a_session_that_starts_leaves_no_probe_file() {
    let root = TempRoot::new();
    drop(root.create(disk()).unwrap());
    let journal = format!("{}/journal.jsonl", session());
    assert_eq!(files(root.path()), ["postvorta.lock".to_owned(), journal]);
}

#[test]
fn a_failed_journal_append_is_cut_back_for_every_kind_of_error() {
    for kind in KINDS {
        for op in [Op::Append, Op::Sync] {
            let root = TempRoot::new();
            let faults = Faulty::default();
            faults.with_kind(kind);
            let journal = root.create(environment(faults.clone())).unwrap();
            let before = root.bytes();
            faults.fail(op, 0);
            assert!(wait(journal.append(Entry::RunStarted {})).is_err());
            assert_eq!(root.bytes(), before, "{kind:?} {op:?}");
        }
    }
}
