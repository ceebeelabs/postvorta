//! The process is aborted at each crash point of the frame commit, and what is
//! left on disk and in the journal is checked
//! (docs/06-session-journal.md, "Reconciling on restart").
//!
//! Each test runs this test program again as a child that commits a frame and
//! stops at the point. A process kill leaves the operating system's cache
//! intact: nothing here shows safety against a loss of power.

mod common;

use std::fs;
use std::sync::Arc;

use common::delivery::*;
use common::stop::*;
use common::*;
use postvorta_model::PierSide;
use postvorta_store::commit::Frames;
use postvorta_store::crash::CrashPoint;
use postvorta_store::fs::Disk;
use postvorta_store::journal::Entry;
use postvorta_store::reconcile::{Status, reconcile};

/// What the child does: one exposure, committed.
#[test]
#[ignore = "run by the other tests of this file, in a process of its own"]
fn child() {
    commit_until_stopped();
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

/// The pier side is part of the exposure's intent, so a stop on either side of
/// the commit leaves it with the frame (ADR 0057).
#[test]
fn the_pier_side_is_there_on_each_side_of_the_commit() {
    for (point, recorded) in [
        (CrashPoint::BeforeExposureIntent, false),
        (CrashPoint::AfterExposureIntent, true),
        (CrashPoint::AfterTempSync, true),
        (CrashPoint::AfterCommitIntent, true),
        (CrashPoint::AfterRename, true),
        (CrashPoint::MidSavedAppend, true),
        (CrashPoint::AfterSaved, true),
    ] {
        let root = stopped_at(point);
        let report = reconcile(root.open(disk()).unwrap(), &Disk).unwrap().1;
        let expected: &[_] = if recorded {
            &[(frame(1), Some(PierSide::East))]
        } else {
            &[]
        };
        assert_eq!(report.light_sides, expected, "{point:?}");
    }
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

/// The mark of a frame that Stop was sent during is part of `commit_intent`:
/// on either side of it, no frame is found saved without its mark.
#[test]
fn the_mark_of_a_stop_is_there_whenever_the_frame_can_be_saved() {
    for point in [
        CrashPoint::AfterTempSync,
        CrashPoint::AfterCommitIntent,
        CrashPoint::AfterRename,
        CrashPoint::AfterDirSync,
        CrashPoint::MidSavedAppend,
        CrashPoint::AfterSaved,
    ] {
        let root = stopped_in(Scenario::Stopped, point);
        let (journal, report) = reconcile(root.open(disk()).unwrap(), &Disk).unwrap();
        drop(journal);
        let saved = report
            .frames
            .iter()
            .any(|one| matches!(one.status, Status::Saved { .. }));
        let committed = point != CrashPoint::AfterTempSync;
        assert_eq!(saved, committed, "{point:?}: {report:?}");
        assert_eq!(
            report.stopped_during.contains(&(frame(1), 1)),
            committed,
            "{point:?}"
        );
        // And after another restart, from the records.
        let (_, again) = reconcile(root.open(disk()).unwrap(), &Disk).unwrap();
        assert_eq!(again.stopped_during, report.stopped_during, "{point:?}");
    }
}

#[test]
fn the_mark_makes_a_version_7_line_and_its_absence_does_not() {
    for (scenario, version) in [(Scenario::Stopped, 7), (Scenario::Frame, 1)] {
        let root = stopped_in(scenario, CrashPoint::AfterSaved);
        let text = String::from_utf8(root.bytes()).unwrap();
        let line = text
            .lines()
            .find(|line| line.contains("commit_intent"))
            .unwrap();
        assert!(line.contains(&format!("\"v\":{version},")), "{line}");
    }
}
