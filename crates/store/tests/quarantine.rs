//! A delivery whose header fails a check but whose pixels can be read is kept
//! under `quarantine/` and never saved (docs/06-session-journal.md,
//! "Quarantined frames"). A stop at `after_quarantine_rename` and a failed
//! folder sync give the result the table of "Reconciling on restart" says.
//!
//! Each crash test runs this test program again as a child. A process kill
//! leaves the operating system's cache intact: nothing here shows safety
//! against a loss of power.

mod common;

use std::fs;
use std::io::ErrorKind;

use common::delivery::*;
use common::stop::*;
use common::*;
use postvorta_model::FrameSink;
use postvorta_store::commit::Cause;
use postvorta_store::crash::CrashPoint;
use postvorta_store::fs::Disk;
use postvorta_store::journal::Entry;
use postvorta_store::reconcile::{Status, reconcile};

#[test]
#[ignore = "run by the other tests of this file, in a process of its own"]
fn child() {
    commit_until_stopped();
}

fn quarantined(number: u32, attempt: u32) -> String {
    format!("quarantine/{}.a{attempt}.fits", frame(number))
}

fn quarantined_part(number: u32, attempt: u32) -> String {
    format!("quarantine/{}.a{attempt}.part", frame(number))
}

/// The cards of a file's header.
fn cards(file: &[u8]) -> Vec<String> {
    file[..2880]
        .chunks(80)
        .map(|card| String::from_utf8_lossy(card).trim_end().to_owned())
        .take_while(|card| card != "END")
        .collect()
}

fn has(cards: &[String], keyword: &str) -> bool {
    cards
        .iter()
        .any(|card| card.starts_with(&format!("{keyword:<8}=")))
}

/// Every file of the session but the journal's, sorted.
fn on_disk(root: &TempRoot) -> Vec<String> {
    let mut found = files(&root.directory());
    found.retain(|name| !name.starts_with("journal."));
    found
}

#[test]
fn a_failed_header_check_with_readable_pixels_is_quarantined_and_not_saved() {
    let root = TempRoot::new();
    let frames = frames(&root, Disk);
    let (mut sink, result) = receive(&frames, 1, 1);
    // The gain differs from the request; the rest passes.
    assert!(deliver(&mut sink, &delivery_with_gain(140), 1000).is_err());
    let error = result.wait().unwrap_err();
    assert!(matches!(error.cause, Cause::Quarantined(_)), "{error}");
    assert_eq!(error.kept, Some(quarantined(1, 1)));
    // The alert gives both values, so that a typing mistake can be told from
    // a camera fault.
    let said = "GAIN differs from the request or the camera (expected 139, delivered 140)";
    assert!(error.to_string().contains(said), "{error}");
    drop((sink, frames));

    // One file, with its final name, in the folder of its own.
    assert_eq!(on_disk(&root), [quarantined(1, 1)]);
    let file = fs::read(root.directory().join(quarantined(1, 1))).unwrap();
    let header = cards(&file);
    assert!(!has(&header, "GAIN"), "{header:?}");
    for kept in [
        "OFFSET", "EXPTIME", "IMAGETYP", "DATE-OBS", "PVFRAME", "PVSESSN",
    ] {
        assert!(has(&header, kept), "{kept}");
    }
    assert_eq!(&file[2880..2880 + data().len()], data());
    assert_eq!(file.len(), 3 * 2880);

    let entries = entries(&root);
    assert_eq!(kinds(&entries), ["frame_not_saved"]);
    let Entry::FrameNotSaved {
        attempt,
        reason,
        kept_path,
        ..
    } = &entries[0]
    else {
        unreachable!();
    };
    assert_eq!(*attempt, 1);
    assert!(reason.contains(said), "{reason}");
    assert_eq!(kept_path.as_deref(), Some(quarantined(1, 1).as_str()));
    assert_private(root.path());
}

#[test]
fn a_header_that_fails_in_several_ways_leaves_out_each_value() {
    let root = TempRoot::new();
    let frames = frames(&root, Disk);
    let wanted = postvorta_fits::Expected {
        gain: 1,
        offset: 2,
        exposure_seconds: 5.0,
        ..expected(1)
    };
    let (mut sink, result) = frames.receive(frame(1), 1, wanted).unwrap();
    assert!(deliver(&mut sink, &delivery(), 1000).is_err());
    result.wait().unwrap_err();
    let file = fs::read(root.directory().join(quarantined(1, 1))).unwrap();
    let header = cards(&file);
    for left_out in ["GAIN", "OFFSET", "EXPTIME"] {
        assert!(!has(&header, left_out), "{left_out}");
    }
    assert!(has(&header, "IMAGETYP"));
}

#[test]
fn a_quarantined_file_never_replaces_one_and_gets_no_commit_record() {
    let root = TempRoot::new();
    let frames = frames(&root, Disk);
    let taken = root.directory().join(quarantined(1, 1));
    fs::create_dir_all(taken.parent().unwrap()).unwrap();
    fs::write(&taken, b"invented").unwrap();

    let (mut sink, result) = receive(&frames, 1, 1);
    assert!(deliver(&mut sink, &delivery_with_gain(140), 1000).is_err());
    let error = result.wait().unwrap_err();
    assert!(
        matches!(
            &error.cause,
            Cause::Io {
                kind: ErrorKind::AlreadyExists,
                ..
            }
        ),
        "{error}"
    );
    drop((sink, frames));

    assert_eq!(fs::read(&taken).unwrap(), b"invented");
    // The new file stays where it was written, unverified.
    assert_eq!(error.kept, Some(quarantined_part(1, 1)));
    assert!(root.directory().join(quarantined_part(1, 1)).is_file());
    let entries = entries(&root);
    assert_eq!(kinds(&entries), ["frame_not_saved"]);
}

#[test]
fn pixels_that_cannot_be_read_are_not_quarantined() {
    let root = TempRoot::new();
    let frames = frames(&root, Disk);
    let (mut sink, result) = receive(&frames, 1, 1);
    assert!(deliver(&mut sink, &unreadable_delivery(), 1000).is_err());
    let error = result.wait().unwrap_err();
    assert!(matches!(error.cause, Cause::Rejected(_)), "{error}");
    assert_eq!(error.kept, None);
    drop((sink, frames));
    assert_eq!(on_disk(&root), [""; 0]);
    assert!(!root.directory().join("quarantine").exists());
    assert_eq!(kinds(&entries(&root)), ["frame_not_saved"]);
}

#[test]
fn a_quarantine_cut_short_keeps_its_file_unverified() {
    let root = TempRoot::new();
    let frames = frames(&root, Disk);
    let whole = delivery_with_gain(140);
    let (mut sink, result) = receive(&frames, 1, 1);
    sink.begin(whole.len() as u64).unwrap();
    sink.write(&whole[..HEADER + 100]).unwrap();
    sink.fail("the connection was lost");
    let error = result.wait().unwrap_err();
    assert_eq!(error.kept, Some(quarantined_part(1, 1)));
    drop((sink, frames));
    assert_eq!(on_disk(&root), [quarantined_part(1, 1)]);
    assert_eq!(kinds(&entries(&root)), ["frame_not_saved"]);
}

/// The cause of the quarantine and the cause that cut it short are both said,
/// in the answer to the caller and in the journal.
fn assert_both_causes(error: &postvorta_store::commit::NotSaved, root: &TempRoot, cut: &str) {
    for text in [error.to_string(), journal_reason(root)] {
        assert!(text.contains(cut), "{text}");
        assert!(text.contains("GAIN differs"), "{text}");
    }
}

fn journal_reason(root: &TempRoot) -> String {
    match entries(root).as_slice() {
        [Entry::FrameNotSaved { reason, .. }] => reason.clone(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_quarantine_cut_short_by_the_delivery_records_the_header_faults_too() {
    let root = TempRoot::new();
    let frames = frames(&root, Disk);
    let whole = delivery_with_gain(140);
    let (mut sink, result) = receive(&frames, 1, 1);
    sink.begin(whole.len() as u64).unwrap();
    sink.write(&whole[..HEADER + 100]).unwrap();
    sink.fail("the connection was lost");
    let error = result.wait().unwrap_err();
    assert!(matches!(error.cause, Cause::Delivery(_)), "{error}");
    drop((sink, frames));
    assert_both_causes(&error, &root, "the connection was lost");
}

#[test]
fn a_quarantine_cut_short_by_a_failed_sync_records_the_header_faults_too() {
    let root = TempRoot::new();
    let faults = Faulty::default();
    let journal = root.create(disk()).unwrap();
    let frames = postvorta_store::commit::Frames::new(
        std::sync::Arc::new(journal),
        Box::new(faults.clone()),
    );
    faults.fail(Op::SyncDir, 2);
    let (mut sink, result) = receive(&frames, 1, 1);
    assert!(deliver(&mut sink, &delivery_with_gain(140), 1000).is_err());
    let error = result.wait().unwrap_err();
    assert!(matches!(error.cause, Cause::Io { .. }), "{error}");
    drop((sink, frames));
    assert_both_causes(&error, &root, "syncing the folder failed");
}

#[test]
fn a_delivery_that_fails_with_a_good_header_names_no_header_fault() {
    let root = TempRoot::new();
    let frames = frames(&root, Disk);
    let whole = delivery();
    let (mut sink, result) = receive(&frames, 1, 1);
    sink.begin(whole.len() as u64).unwrap();
    sink.write(&whole[..HEADER + 100]).unwrap();
    sink.fail("the connection was lost");
    let error = result.wait().unwrap_err();
    assert!(!error.to_string().contains("fails its checks"), "{error}");
    drop((sink, frames));
    assert!(!journal_reason(&root).contains("fails its checks"));
}

#[test]
fn a_failed_folder_sync_leaves_the_file_and_saves_nothing() {
    let root = TempRoot::new();
    let faults = Faulty::default();
    let journal = root.create(disk()).unwrap();
    let frames = postvorta_store::commit::Frames::new(
        std::sync::Arc::new(journal),
        Box::new(faults.clone()),
    );
    // Two syncs make `quarantine/` durable; the third is of the folder after
    // the rename.
    faults.fail(Op::SyncDir, 2);
    let (mut sink, result) = receive(&frames, 1, 1);
    assert!(deliver(&mut sink, &delivery_with_gain(140), 1000).is_err());
    let error = result.wait().unwrap_err();
    assert!(
        matches!(
            &error.cause,
            Cause::Io {
                doing: "syncing the folder",
                ..
            }
        ),
        "{error}"
    );
    assert_eq!(faults.unused_faults(), 0);
    assert_eq!(error.kept, Some(quarantined(1, 1)));
    // Nothing more is saved after a failed sync.
    let refused = frames.receive(frame(2), 1, expected(2)).err().unwrap();
    assert_eq!(refused.cause, Cause::Stopped);
    drop((sink, frames));

    assert_eq!(on_disk(&root), [quarantined(1, 1)]);
    assert_eq!(kinds(&entries(&root)), ["frame_not_saved"]);
}

#[test]
fn a_stop_while_writing_a_quarantined_file_leaves_a_part_and_a_dangling_intent() {
    for point in [CrashPoint::DuringDownload, CrashPoint::MidTempWrite] {
        let root = stopped_in(Scenario::Quarantine, point);
        let expected_files = if point == CrashPoint::DuringDownload {
            [""; 0].map(String::from).to_vec()
        } else {
            vec![quarantined_part(1, 1)]
        };
        // `DuringDownload` comes inside the header, before any file.
        assert_eq!(on_disk(&root), expected_files, "{point:?}");
        assert_eq!(kinds(&entries(&root)), ["step_intent"], "{point:?}");
    }
}

#[test]
fn a_stop_after_the_rename_leaves_the_file_and_restart_keeps_it() {
    let root = stopped_in(Scenario::Quarantine, CrashPoint::AfterQuarantineRename);
    assert_eq!(on_disk(&root), [quarantined(1, 1)]);
    // The exposure's intent, and no record of the file or of a commit.
    assert_eq!(kinds(&entries(&root)), ["step_intent"]);

    // Table row 3q: the file is kept and `frame_not_saved` is written.
    let opened = root.open(disk()).unwrap();
    let report = reconcile(opened, &Disk).unwrap().1;
    assert!(!report.must_stop());
    assert_eq!(report.frames.len(), 1);
    assert_eq!(
        report.frames[0].status,
        Status::QuarantinedKept {
            path: quarantined(1, 1)
        }
    );
    assert_eq!(report.set_aside, [quarantined(1, 1)]);
    assert_eq!(on_disk(&root), [quarantined(1, 1)]);
    let entries = entries(&root);
    let kinds = kinds(&entries);
    assert_eq!(kinds, ["step_intent", "other", "other", "frame_not_saved"]);
    assert!(matches!(entries[1], Entry::RunStarted {}));
    let Entry::FrameNotSaved { kept_path, .. } = &entries[3] else {
        unreachable!();
    };
    assert_eq!(kept_path.as_deref(), Some(quarantined(1, 1).as_str()));
}
