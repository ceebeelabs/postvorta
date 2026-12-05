//! The process is aborted at each crash point of the frame commit, and what is
//! left on disk and in the journal is checked
//! (docs/06-session-journal.md, "Reconciling on restart").
//!
//! Each test runs this test program again as a child that commits a frame and
//! stops at the point. A process kill leaves the operating system's cache
//! intact: nothing here shows safety against a loss of power.

mod common;

use std::env;
use std::fs;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use common::delivery::*;
use common::*;
use postvorta_model::{ExposureRequest, FrameSink, FrameType, Intent, IntentJournal, Step};
use postvorta_store::DataLock;
use postvorta_store::commit::Frames;
use postvorta_store::crash::{self, CrashPoint};
use postvorta_store::fs::Disk;
use postvorta_store::journal::{Entry, Journal, SessionStart};

const ROOT: &str = "POSTVORTA_TEST_ROOT";
const POINT: &str = "POSTVORTA_TEST_POINT";
const SIGABRT: i32 = 6;

const POINTS: [CrashPoint; 11] = [
    CrashPoint::BeforeExposureIntent,
    CrashPoint::AfterExposureIntent,
    CrashPoint::DuringDownload,
    CrashPoint::MidTempWrite,
    CrashPoint::AfterFolderCreate,
    CrashPoint::AfterTempSync,
    CrashPoint::AfterCommitIntent,
    CrashPoint::AfterRename,
    CrashPoint::AfterDirSync,
    CrashPoint::MidSavedAppend,
    CrashPoint::AfterSaved,
];

/// The first part of the delivery, which ends inside the header after the
/// site cards.
const IN_HEADER: usize = 500;

/// What the child does: one exposure, committed.
#[test]
#[ignore = "run by the other tests of this file, in a process of its own"]
fn child() {
    let (Some(root), Ok(point)) = (env::var_os(ROOT), env::var(POINT)) else {
        return;
    };
    let point = *POINTS
        .iter()
        .find(|candidate| format!("{candidate:?}") == point)
        .unwrap();
    let start = SessionStart {
        plan: serde_json::json!({}),
        frames: vec![frame(1)],
    };
    let lock = DataLock::acquire(&PathBuf::from(root)).unwrap();
    let journal =
        Arc::new(Journal::create(lock, disk(), session(), "run-1".into(), start).unwrap());
    let frames = Frames::new(journal.clone(), Box::new(Disk));
    crash::arm(point);

    let (_, written) = journal.step_intent(Intent {
        step: Step::Exposure {
            frame: frame(1),
            attempt: 1,
            request: ExposureRequest {
                frame_type: FrameType::Light,
                seconds: 300.0,
                gain: 139,
                offset: 21,
            },
        },
        command_id: None,
        cutoff: false,
    });
    wait(written).unwrap();

    let (mut sink, result) = receive(&frames, 1, 1);
    let bytes = delivery();
    sink.begin(bytes.len() as u64).unwrap();
    // A stop during the download comes in the first part, one while writing in
    // the second.
    let cut = if point == CrashPoint::DuringDownload {
        IN_HEADER
    } else {
        HEADER + 1000
    };
    sink.write(&bytes[..cut]).unwrap();
    sink.write(&bytes[cut..]).unwrap();
    sink.finish().unwrap();
    result.wait().unwrap();
}

/// Runs the child until it aborts at `point`.
fn stopped_at(point: CrashPoint) -> TempRoot {
    let root = TempRoot::new();
    let output = Command::new(env::current_exe().unwrap())
        .args(["child", "--exact", "--ignored", "--test-threads=1"])
        .env(ROOT, root.path())
        .env(POINT, format!("{point:?}"))
        .output()
        .unwrap();
    assert_eq!(
        output.status.signal(),
        Some(SIGABRT),
        "{point:?}: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert_private(root.path());
    root
}

/// The frame's files, without the journal.
fn on_disk(root: &TempRoot) -> Vec<String> {
    let mut found = files(&root.directory());
    found.retain(|name| !name.starts_with("journal."));
    found
}

/// The temporary file holds the new header block and the first `data_bytes`
/// of the array, and no more.
fn assert_incomplete(root: &TempRoot, data_bytes: usize) {
    let part = fs::read(root.directory().join(part(1, 1))).unwrap();
    assert_eq!(part.len(), 2880 + data_bytes);
    assert_eq!(part[2880..], data()[..data_bytes]);
}

/// The file named holds what `commit_intent` records.
fn assert_matches_intent(root: &TempRoot, name: &str, entries: &[Entry]) {
    let intent = entries.iter().find_map(|entry| match entry {
        Entry::CommitIntent { length, crc32, .. } => Some((*length, *crc32)),
        _ => None,
    });
    let bytes = fs::read(root.directory().join(name)).unwrap();
    assert_eq!(intent, Some((bytes.len() as u64, crc32fast::hash(&bytes))));
}

#[test]
fn before_the_exposure_intent_there_is_no_trace() {
    let root = stopped_at(CrashPoint::BeforeExposureIntent);
    assert_eq!(on_disk(&root), [""; 0]);
    assert_eq!(kinds(&entries(&root)), [""; 0]);
}

#[test]
fn before_a_file_there_is_a_dangling_intent() {
    for point in [CrashPoint::AfterExposureIntent, CrashPoint::DuringDownload] {
        let root = stopped_at(point);
        assert_eq!(on_disk(&root), [""; 0], "{point:?}");
        assert!(!root.directory().join("Test-Target").exists(), "{point:?}");
        assert_eq!(kinds(&entries(&root)), ["step_intent"], "{point:?}");
    }
}

#[test]
fn after_the_folders_there_is_no_file() {
    let root = stopped_at(CrashPoint::AfterFolderCreate);
    assert!(root.directory().join(FOLDER).is_dir());
    assert_eq!(on_disk(&root), [""; 0]);
    assert_eq!(kinds(&entries(&root)), ["step_intent"]);
}

#[test]
fn while_writing_there_is_an_incomplete_part() {
    let root = stopped_at(CrashPoint::MidTempWrite);
    assert_eq!(on_disk(&root), [part(1, 1)]);
    assert_incomplete(&root, 1000);
    assert_eq!(kinds(&entries(&root)), ["step_intent"]);
}

#[test]
fn before_the_commit_intent_the_part_is_whole_and_unsaved() {
    let root = stopped_at(CrashPoint::AfterTempSync);
    assert_eq!(on_disk(&root), [part(1, 1)]);
    let length = fs::metadata(root.directory().join(part(1, 1)))
        .unwrap()
        .len();
    assert_eq!(length, delivery().len() as u64);
    assert_eq!(kinds(&entries(&root)), ["step_intent"]);
}

#[test]
fn after_the_commit_intent_the_part_matches_it() {
    let root = stopped_at(CrashPoint::AfterCommitIntent);
    assert_eq!(on_disk(&root), [part(1, 1)]);
    let entries = entries(&root);
    assert_eq!(kinds(&entries), ["step_intent", "commit_intent"]);
    assert_matches_intent(&root, &part(1, 1), &entries);
}

#[test]
fn after_the_rename_the_final_file_is_not_yet_saved() {
    for point in [CrashPoint::AfterRename, CrashPoint::AfterDirSync] {
        let root = stopped_at(point);
        assert_eq!(on_disk(&root), [saved(1)], "{point:?}");
        let entries = entries(&root);
        assert_eq!(kinds(&entries), ["step_intent", "commit_intent"]);
        assert_matches_intent(&root, &saved(1), &entries);
    }
}

#[test]
fn a_stop_in_the_saved_record_leaves_it_torn() {
    let root = stopped_at(CrashPoint::MidSavedAppend);
    assert_eq!(on_disk(&root), [saved(1)]);
    assert_ne!(root.bytes().last(), Some(&b'\n'));
    let opened = root.open(disk()).unwrap();
    assert!(opened.repaired.is_some());
    drop(opened);
    let entries = entries(&root);
    assert_eq!(kinds(&entries), ["step_intent", "commit_intent"]);
    assert_matches_intent(&root, &saved(1), &entries);
}

#[test]
fn after_the_saved_record_the_frame_is_saved() {
    let root = stopped_at(CrashPoint::AfterSaved);
    assert_eq!(on_disk(&root), [saved(1)]);
    let entries = entries(&root);
    assert_eq!(
        kinds(&entries),
        ["step_intent", "commit_intent", "frame_saved"]
    );
    assert_matches_intent(&root, &saved(1), &entries);
}

#[test]
fn a_retry_saves_a_new_attempt_and_leaves_the_earlier_part() {
    let root = stopped_at(CrashPoint::MidTempWrite);
    let earlier = fs::read(root.directory().join(part(1, 1))).unwrap();
    let opened = root.open(disk()).unwrap();
    let frames = Frames::new(Arc::new(opened.journal), Box::new(Disk));
    commit(&frames, 1, 2).unwrap();
    drop(frames);
    assert_eq!(on_disk(&root), [part(1, 1), saved(1)]);
    assert_eq!(
        fs::read(root.directory().join(part(1, 1))).unwrap(),
        earlier
    );
    assert_eq!(kinds(&entries(&root)).last(), Some(&"frame_saved"));
}
