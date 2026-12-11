//! An error at any file operation of the commit, the journal's included,
//! leaves nothing reported as saved.

mod common;

use std::collections::BTreeSet;
use std::sync::Arc;

use common::delivery::*;
use common::*;
use postvorta_model::FrameSink;
use postvorta_store::commit::{Cause, Frames};
use postvorta_store::fs::Disk;
use postvorta_store::journal::{CameraReadings, Entry, Readings, RecordedReading, RecordedWhy};
use postvorta_store::reconcile::{Status, reconcile};

/// The journal and the commit share the faults, which start once the session
/// exists.
fn faulty(root: &TempRoot, faults: &Faulty) -> Arc<Frames> {
    let journal = root.create(environment(faults.clone())).unwrap();
    Frames::new(Arc::new(journal), Box::new(faults.clone()))
}

#[test]
fn an_error_at_any_step_leaves_nothing_reported_as_saved() {
    let mut met = BTreeSet::new();
    let mut calls = 0;
    loop {
        let root = TempRoot::new();
        let faults = Faulty::default();
        let frames = faulty(&root, &faults);
        let (mut sink, result) = receive(&frames, 1, 1);
        faults.fail_nth(calls);
        let delivered = deliver(&mut sink, &delivery(), 1000);
        let result = result.wait();
        drop((sink, frames));
        let kinds = kinds(&entries(&root));
        let Some(op) = faults.failed() else {
            // Every call has had its turn.
            assert!(result.is_ok());
            break;
        };
        let call = format!("call {calls}, {op:?}");
        assert!(delivered.is_err(), "{call}");
        let error = result.expect_err(&call);
        assert!(!kinds.contains(&"frame_saved"), "{call}: {kinds:?}");
        if let Some(kept) = &error.kept {
            assert!(root.directory().join(kept).is_file(), "{call}: {error}");
        }
        met.insert(format!("{op:?}"));
        calls += 1;
    }
    let all = [
        "Append",
        "CreateDir",
        "CreateFrame",
        "OpenRead",
        "Read",
        "Rename",
        "Seek",
        "Sync",
        "SyncDir",
        "Write",
    ];
    assert_eq!(met.into_iter().collect::<Vec<_>>(), all);
}

/// A failed sync is not retried, and nothing is saved after it.
#[test]
fn nothing_is_saved_after_a_failed_sync() {
    for (op, after) in [(Op::SyncDir, 0), (Op::Sync, 0), (Op::SyncDir, 4)] {
        let root = TempRoot::new();
        let faults = Faulty::default();
        let frames = Frames::new(
            Arc::new(root.create(disk()).unwrap()),
            Box::new(faults.clone()),
        );
        faults.fail(op, after);
        commit(&frames, 1, 1).unwrap_err();
        assert_eq!(faults.unused_faults(), 0, "{op:?} {after}");
        let refused = frames.receive(frame(2), 1, expected(2)).err().unwrap();
        assert_eq!(refused.cause, Cause::Stopped, "{op:?} {after}");
    }
}

/// An earlier run may have made a folder and stopped before syncing it, so
/// the first use in a run syncs the parent of every level, and later ones only
/// the destination after the rename.
#[test]
fn a_run_syncs_every_level_once() {
    let root = TempRoot::new();
    std::fs::create_dir_all(root.directory().join(FOLDER)).unwrap();
    let faults = Faulty::default();
    let frames = Frames::new(
        Arc::new(root.create(disk()).unwrap()),
        Box::new(faults.clone()),
    );
    // Four parents, from the data root down, then the destination.
    commit(&frames, 1, 1).unwrap();
    assert_eq!(faults.count(Op::SyncDir), 5);
    commit(&frames, 2, 1).unwrap();
    assert_eq!(faults.count(Op::SyncDir), 6);
}

#[test]
fn a_delivery_under_way_is_not_saved_after_a_failed_sync() {
    let root = TempRoot::new();
    let faults = Faulty::default();
    let frames = Frames::new(
        Arc::new(root.create(disk()).unwrap()),
        Box::new(faults.clone()),
    );
    // One has its file already and one has none yet.
    let bytes = delivery();
    let (mut written, written_result) = receive(&frames, 1, 1);
    written.begin(bytes.len() as u64).unwrap();
    written.write(&bytes).unwrap();
    let (mut waiting, waiting_result) = receive(&frames, 2, 1);

    faults.fail(Op::Sync, 0);
    commit(&frames, 3, 1).unwrap_err();

    assert!(written.finish().is_err());
    assert!(deliver(&mut waiting, &bytes, 1000).is_err());
    assert_eq!(written_result.wait().unwrap_err().cause, Cause::Stopped);
    assert_eq!(waiting_result.wait().unwrap_err().cause, Cause::Stopped);
    assert!(!root.directory().join(saved(1)).exists());
    assert!(!root.directory().join(part(2, 1)).exists());
}

/// A failed append of the record of an operator's answer (ADR 0064) loses and
/// changes no frame: the committed one stays saved, and nothing more is saved
/// through a journal that cannot be written.
#[test]
fn a_failed_append_of_an_operators_answer_leaves_every_frame_as_it_was() {
    for op in [Op::Append, Op::Sync] {
        let root = TempRoot::new();
        let faults = Faulty::default();
        let journal = Arc::new(root.create(environment(faults.clone())).unwrap());
        let frames = Frames::new(journal.clone(), Box::new(faults.clone()));
        let saved = commit(&frames, 1, 1).unwrap();
        let path = root.directory().join(&saved.path);
        let bytes = std::fs::read(&path).unwrap();

        faults.fail(op, 0);
        let written = journal.written_answers();
        wait(journal.append(answered())).unwrap_err();
        assert_eq!(faults.unused_faults(), 0, "{op:?}");
        // Nor is it listed as written (ADR 0075).
        assert_eq!(written.of("command-1"), None, "{op:?}");
        assert_eq!(std::fs::read(&path).unwrap(), bytes, "{op:?}");
        commit(&frames, 2, 1).unwrap_err();
        drop((frames, journal));

        assert_eq!(std::fs::read(&path).unwrap(), bytes, "{op:?}");
        let (_, report) = reconcile(root.open(disk()).unwrap(), &Disk).unwrap();
        assert!(report.answers.is_empty(), "{op:?}");
        let [one] = report.frames.as_slice() else {
            panic!("{op:?}: {:?}", report.frames);
        };
        assert!(
            matches!(one.status, Status::Saved { .. }),
            "{op:?}: {one:?}"
        );
    }
}

/// What the journal gives as written is what reconcile lists after it.
#[test]
fn a_written_answer_is_given_as_reconcile_lists_it() {
    let root = TempRoot::new();
    let journal = root.create(disk()).unwrap();
    let written = journal.written_answers();
    assert_eq!(written.of("command-1"), None);
    wait(journal.append(answered())).unwrap();
    let one = written.of("command-1").unwrap();
    assert_eq!(written.of("command-2"), None);
    drop(journal);
    // The handle outlives the journal.
    assert_eq!(written.of("command-1").as_ref(), Some(&one));
    let (_, report) = reconcile(root.open(disk()).unwrap(), &Disk).unwrap();
    assert_eq!(report.answers, [one]);
}

fn answered() -> Entry {
    fn unknown<T>() -> RecordedReading<T> {
        RecordedReading::Unknown {
            why: RecordedWhy::NeverReported,
        }
    }
    Entry::OperatorAnswered {
        prompt: "cover".into(),
        command_id: "command-1".into(),
        choice: None,
        readings: Box::new(Readings {
            mount: None,
            camera: CameraReadings {
                connection: unknown(),
                cooler: unknown(),
                temperature_celsius: unknown(),
                exposure_seconds: unknown(),
            },
            filter_wheel: None,
            guider: None,
        }),
    }
}
