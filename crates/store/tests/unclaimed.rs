//! An image that no exposure waits for is kept under `unclaimed/` with no
//! frame ID and no value from a request, never replaces a file, and is never
//! dropped without a journal record and a notice to the operator
//! (docs/06-session-journal.md, "Reconciling on restart").
//!
//! The crash test runs this test program again as a child. A process kill
//! leaves the operating system's cache intact: nothing here shows safety
//! against a loss of power.

mod common;

use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use common::delivery::*;
use common::stop::*;
use common::*;
use postvorta_model::UnclaimedImages;
use postvorta_store::commit::{Frames, Notice, Unclaimed};
use postvorta_store::crash::CrashPoint;
use postvorta_store::fs::{Disk, FileSystem};
use postvorta_store::journal::Entry;
use postvorta_store::reconcile::{InJournal, reconcile};

#[test]
#[ignore = "run by the other tests of this file, in a process of its own"]
fn child() {
    commit_until_stopped();
}

fn keeper(root: &TempRoot, files: impl FileSystem + 'static) -> (Arc<Frames>, Unclaimed) {
    let frames = frames(root, files);
    let keeper = frames.unclaimed("0.0.0").unwrap();
    (frames, keeper)
}

/// Delivers `bytes` to a new sink, `chunk` bytes at a time.
fn arrive(keeper: &Unclaimed, bytes: &[u8]) -> Result<(), postvorta_model::SinkError> {
    let mut sink = keeper.sink()?;
    sink.begin(bytes.len() as u64)?;
    for part in bytes.chunks(1000) {
        sink.write(part)?;
    }
    sink.finish()
}

fn on_disk(root: &TempRoot) -> Vec<String> {
    let mut found = files(&root.directory());
    found.retain(|name| !name.starts_with("journal."));
    found
}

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

#[test]
fn an_image_with_no_open_intent_is_kept_without_a_frame_or_request_values() {
    let root = TempRoot::new();
    let (frames, keeper) = keeper(&root, Disk);
    arrive(&keeper, &delivery()).unwrap();
    assert_eq!(
        keeper.take_notices(),
        [Notice::Kept {
            path: "unclaimed/image-0001.fits".to_owned(),
            left_out: vec![]
        }]
    );
    assert_eq!(keeper.take_notices(), []);
    drop((frames, keeper));

    assert_eq!(on_disk(&root), ["unclaimed/image-0001.fits"]);
    let file = fs::read(root.directory().join("unclaimed/image-0001.fits")).unwrap();
    let header = cards(&file);
    for left_out in ["PVFRAME", "OBJECT", "FILTER", "SET-TEMP", "SITELAT"] {
        assert!(!has(&header, left_out), "{left_out}");
    }
    for kept in [
        "IMAGETYP", "EXPTIME", "GAIN", "OFFSET", "DATE-OBS", "INSTRUME", "PVSESSN",
    ] {
        assert!(has(&header, kept), "{kept}");
    }
    assert_eq!(&file[2880..2880 + data().len()], data());
    // It is not a frame: no record of any kind.
    assert_eq!(kinds(&entries(&root)), [""; 0]);
    assert_private(root.path());
}

#[test]
fn a_name_that_is_taken_is_never_replaced() {
    let root = TempRoot::new();
    let taken = root.directory().join("unclaimed");
    fs::create_dir_all(&taken).unwrap();
    // An image of an earlier run, and a part another run left.
    fs::write(taken.join("image-0001.fits"), b"invented").unwrap();
    fs::write(taken.join("image-0002.part"), b"invented").unwrap();
    let (frames, keeper) = keeper(&root, Disk);
    arrive(&keeper, &delivery()).unwrap();
    arrive(&keeper, &delivery()).unwrap();
    drop((frames, keeper));

    assert_eq!(
        on_disk(&root),
        [
            "unclaimed/image-0001.fits",
            "unclaimed/image-0002.part",
            "unclaimed/image-0003.fits",
            "unclaimed/image-0004.fits",
        ]
    );
    assert_eq!(
        fs::read(taken.join("image-0001.fits")).unwrap(),
        b"invented"
    );
    assert_eq!(
        fs::read(taken.join("image-0002.part")).unwrap(),
        b"invented"
    );
}

#[test]
fn a_value_that_fails_is_left_out_and_named() {
    let root = TempRoot::new();
    let (frames, keeper) = keeper(&root, Disk);
    let mut bytes = delivery();
    let at = bytes.windows(8).position(|w| w == b"GAIN    ").unwrap();
    bytes[at..at + 30].copy_from_slice(b"GAIN    =                  1.5");
    arrive(&keeper, &bytes).unwrap();
    let notices = keeper.take_notices();
    assert_eq!(
        notices,
        [Notice::Kept {
            path: "unclaimed/image-0001.fits".to_owned(),
            left_out: vec!["GAIN is not a whole number".to_owned()],
        }]
    );
    drop((frames, keeper));
    let file = fs::read(root.directory().join("unclaimed/image-0001.fits")).unwrap();
    assert!(!has(&cards(&file), "GAIN"));
}

#[test]
fn an_image_whose_pixels_cannot_be_read_is_reported_and_journaled() {
    let root = TempRoot::new();
    let (frames, keeper) = keeper(&root, Disk);
    assert!(arrive(&keeper, &unreadable_delivery()).is_err());
    let notices = keeper.take_notices();
    assert!(matches!(&notices[..], [Notice::Dropped { why }] if why.contains("BITPIX")));
    drop((frames, keeper));
    assert_eq!(on_disk(&root), [""; 0]);
    let entries = entries(&root);
    assert!(
        matches!(&entries[..], [Entry::ImageNotKept { reason, kept_path: None }] if reason.contains("BITPIX")),
        "{entries:?}"
    );
}

#[test]
fn an_image_cut_short_keeps_its_unverified_file_and_says_so() {
    let root = TempRoot::new();
    let (frames, keeper) = keeper(&root, Disk);
    let whole = delivery();
    let mut sink = keeper.sink().unwrap();
    sink.begin(whole.len() as u64).unwrap();
    sink.write(&whole[..HEADER + 100]).unwrap();
    sink.fail("the connection was lost");
    drop(sink);
    let notices = keeper.take_notices();
    assert_eq!(notices.len(), 1);
    assert!(
        matches!(&notices[0], Notice::NotWhole { path: Some(path), why }
            if path == "unclaimed/image-0001.part" && why.contains("connection was lost")),
        "{notices:?}"
    );
    drop((frames, keeper));
    assert_eq!(on_disk(&root), ["unclaimed/image-0001.part"]);
    let entries = entries(&root);
    assert!(
        matches!(&entries[..], [Entry::ImageNotKept { kept_path: Some(path), .. }]
            if path == "unclaimed/image-0001.part"),
        "{entries:?}"
    );
}

/// The delivery with a `GAIN` that fails its check.
fn delivery_with_a_bad_gain() -> Vec<u8> {
    let mut bytes = delivery();
    let at = bytes.windows(8).position(|w| w == b"GAIN    ").unwrap();
    bytes[at..at + 30].copy_from_slice(b"GAIN    =                  1.5");
    bytes
}

const BOTH: &str = "; the delivered header also fails its checks, and the values that failed \
                    were being left out: GAIN is not a whole number";

/// The one record and the one notice of a lost image, which say the same.
/// The keeper is dropped, so that the journal can be read.
fn recorded_and_noticed(
    root: &TempRoot,
    frames: Arc<Frames>,
    keeper: Unclaimed,
) -> (String, Option<String>) {
    let notices = keeper.take_notices();
    drop((frames, keeper));
    let (why, noticed) = match &notices[..] {
        [Notice::NotWhole { path, why }] => (why, path.clone()),
        [Notice::Dropped { why }] => (why, None),
        other => panic!("{other:?}"),
    };
    match &entries(root)[..] {
        [Entry::ImageNotKept { reason, kept_path }] => {
            assert_eq!((reason, kept_path), (why, &noticed));
        }
        other => panic!("{other:?}"),
    }
    (why.clone(), noticed)
}

#[test]
fn a_cut_short_image_whose_header_failed_records_both_causes() {
    let root = TempRoot::new();
    let (frames, keeper) = keeper(&root, Disk);
    let whole = delivery_with_a_bad_gain();
    let mut sink = keeper.sink().unwrap();
    sink.begin(whole.len() as u64).unwrap();
    sink.write(&whole[..HEADER + 100]).unwrap();
    sink.fail("the connection was lost");
    drop(sink);
    let (why, path) = recorded_and_noticed(&root, frames, keeper);
    assert_eq!(path.as_deref(), Some("unclaimed/image-0001.part"));
    assert_eq!(
        why,
        format!("the delivery failed: the connection was lost{BOTH}")
    );
}

#[test]
fn both_causes_are_recorded_when_no_file_could_be_made_or_it_was_removed() {
    for (operation, nth) in [(Op::CreateFrame, 0), (Op::Sync, 0)] {
        let root = TempRoot::new();
        let faults = Faulty::default();
        let (frames, keeper) = keeper(&root, faults.clone());
        faults.fail(operation, nth);
        assert!(arrive(&keeper, &delivery_with_a_bad_gain()).is_err());
        assert_eq!(faults.unused_faults(), 0);
        let (why, path) = recorded_and_noticed(&root, frames, keeper);
        assert_eq!(path, None, "{why}");
        assert!(why.ends_with(BOTH), "{why}");
    }
}

#[test]
fn a_failed_image_whose_header_passed_names_one_cause() {
    let root = TempRoot::new();
    let (frames, keeper) = keeper(&root, Disk);
    let whole = delivery();
    let mut sink = keeper.sink().unwrap();
    sink.begin(whole.len() as u64).unwrap();
    sink.write(&whole[..HEADER + 100]).unwrap();
    sink.fail("the connection was lost");
    drop(sink);
    let (why, _) = recorded_and_noticed(&root, frames, keeper);
    assert_eq!(why, "the delivery failed: the connection was lost");
}

#[test]
fn a_sink_dropped_mid_delivery_is_recorded() {
    let root = TempRoot::new();
    let (frames, keeper) = keeper(&root, Disk);
    let whole = delivery();
    let mut sink = keeper.sink().unwrap();
    sink.begin(whole.len() as u64).unwrap();
    sink.write(&whole[..HEADER + 100]).unwrap();
    drop(sink);
    assert_eq!(keeper.take_notices().len(), 1);
    drop((frames, keeper));
    let entries = entries(&root);
    assert!(
        matches!(&entries[..], [Entry::ImageNotKept { reason, kept_path: Some(_) }] if reason.contains("abandoned")),
        "{entries:?}"
    );
}

#[test]
fn when_no_sink_can_be_given_the_drop_is_journaled_and_reported() {
    let root = TempRoot::new();
    let faults = Faulty::default();
    let (frames, keeper) = keeper(&root, faults.clone());
    // A failed sync stops the session's frames.
    faults.fail(Op::Sync, 0);
    assert!(arrive(&keeper, &delivery()).is_err());
    keeper.take_notices();

    let error = keeper.sink().err().unwrap();
    assert!(error.0.contains("stopped"), "{error:?}");
    let notices = keeper.take_notices();
    assert!(
        matches!(&notices[..], [Notice::Dropped { why }] if why.contains("stopped")),
        "{notices:?}"
    );
    drop((frames, keeper));
    let entries = entries(&root);
    assert_eq!(entries.len(), 2, "{entries:?}");
    assert!(
        matches!(&entries[1], Entry::ImageNotKept { kept_path: None, reason } if reason.contains("stopped")),
        "{entries:?}"
    );
}

#[test]
fn a_failed_folder_sync_is_reported_and_stops_the_frames() {
    let root = TempRoot::new();
    let faults = Faulty::default();
    let (frames, keeper) = keeper(&root, faults.clone());
    // Two syncs make `unclaimed/` durable; the third is after the rename.
    faults.fail(Op::SyncDir, 2);
    assert!(arrive(&keeper, &delivery()).is_err());
    assert_eq!(faults.unused_faults(), 0);
    let notices = keeper.take_notices();
    assert!(
        matches!(&notices[..], [Notice::NotWhole { path: Some(path), .. }] if path == "unclaimed/image-0001.fits"),
        "{notices:?}"
    );
    // No frame is saved after it.
    let refused = frames.receive(frame(1), 1, expected(1)).err().unwrap();
    assert_eq!(refused.cause, postvorta_store::commit::Cause::Stopped);
    drop((frames, keeper));
    assert_eq!(on_disk(&root), ["unclaimed/image-0001.fits"]);
}

#[test]
fn a_stop_while_an_unclaimed_image_is_written_leaves_a_part_that_restart_lists() {
    let root = stopped_in(Scenario::Unclaimed, CrashPoint::MidTempWrite);
    assert_eq!(on_disk(&root), ["unclaimed/image-0001.part"]);
    assert_eq!(kinds(&entries(&root)), [""; 0]);

    let opened = root.open(disk()).unwrap();
    let report = reconcile(opened, &Disk).unwrap().1;
    assert!(!report.must_stop(), "{report:?}");
    assert_eq!(report.set_aside, ["unclaimed/image-0001.part"]);
    assert_eq!(on_disk(&root), ["unclaimed/image-0001.part"]);
    // It has no record, and it is not called a whole image (ADR 0058).
    let said = report.unclaimed[0].to_string();
    assert_eq!(report.unclaimed[0].journal, InJournal::NoRecord);
    assert!(said.contains("did not finish keeping"), "{said}");
    assert!(!said.contains("whole image or"), "{said}");
}

/// The other side of the rename: the image is whole, and has no record.
#[test]
fn a_stop_after_an_unclaimed_image_is_renamed_leaves_it_whole_without_a_record() {
    let root = stopped_in(Scenario::Unclaimed, CrashPoint::AfterUnclaimedRename);
    assert_eq!(on_disk(&root), ["unclaimed/image-0001.fits"]);
    assert_eq!(kinds(&entries(&root)), [""; 0]);
    let file = fs::read(root.directory().join("unclaimed/image-0001.fits")).unwrap();
    assert_eq!(&file[2880..2880 + data().len()], data());

    let report = reconcile(root.open(disk()).unwrap(), &Disk).unwrap().1;
    assert!(!report.must_stop(), "{report:?}");
    assert_eq!(report.unclaimed[0].journal, InJournal::NoRecord);
    let said = report.unclaimed[0].to_string();
    assert!(said.contains("whole image or"), "{said}");
}

#[test]
fn reconcile_says_for_each_unclaimed_file_whether_the_journal_knows_it() {
    let root = TempRoot::new();
    let (frames, keeper) = keeper(&root, Disk);
    // One kept whole: the core writes no record for it. One cut short: kept
    // unverified and journaled.
    arrive(&keeper, &delivery()).unwrap();
    let whole = delivery();
    let mut sink = keeper.sink().unwrap();
    sink.begin(whole.len() as u64).unwrap();
    sink.write(&whole[..HEADER + 100]).unwrap();
    sink.fail("the connection was lost");
    drop((sink, frames, keeper));
    // One that came some other way.
    let folder = root.directory().join("unclaimed");
    fs::write(folder.join("image-0003.fits"), b"invented").unwrap();

    let report = reconcile(root.open(disk()).unwrap(), &Disk).unwrap().1;
    assert!(!report.must_stop(), "{report:?}");
    let [whole, cut, alien] = &report.unclaimed[..] else {
        panic!("{:?}", report.unclaimed);
    };
    assert_eq!(whole.path, "unclaimed/image-0001.fits");
    assert_eq!(whole.journal, InJournal::NoRecord);
    assert_eq!(cut.path, "unclaimed/image-0002.part");
    assert!(
        matches!(&cut.journal, InJournal::NotKept { reason } if reason.contains("connection was lost")),
        "{cut:?}"
    );
    assert_eq!(alien.path, "unclaimed/image-0003.fits");
    assert_eq!(alien.journal, InJournal::NoRecord);
    assert!(cut.to_string().contains("not whole"), "{cut}");
    assert!(alien.to_string().contains("no journal record"), "{alien}");
    assert!(whole.to_string().contains("whole image or"), "{whole}");
    // The existing list is unchanged, and nothing was touched.
    assert_eq!(report.set_aside.len(), 3);
    assert_eq!(on_disk(&root).len(), 3);
}

#[test]
fn a_record_that_names_a_file_that_is_gone_lists_no_file() {
    let root = TempRoot::new();
    let (frames, keeper) = keeper(&root, Disk);
    // A pixel-less image: journaled with no file.
    assert!(arrive(&keeper, &unreadable_delivery()).is_err());
    drop((frames, keeper));
    let report = reconcile(root.open(disk()).unwrap(), &Disk).unwrap().1;
    assert_eq!(report.unclaimed, []);
}

/// The notices of lost images come in the order of their journal records,
/// however the deliveries interleave.
#[test]
fn notices_and_journal_records_of_concurrent_deliveries_are_in_one_order() {
    const THREADS: usize = 8;
    for round in 0..10 {
        let root = TempRoot::new();
        let (frames, keeper) = keeper(&root, Disk);
        let start = std::sync::Barrier::new(THREADS);
        std::thread::scope(|scope| {
            for number in 0..THREADS {
                let (keeper, start) = (&keeper, &start);
                scope.spawn(move || {
                    let mut sink = keeper.sink().unwrap();
                    sink.begin(1).unwrap();
                    start.wait();
                    sink.fail(&format!("delivery {number}"));
                });
            }
        });
        let noticed: Vec<String> = keeper
            .take_notices()
            .into_iter()
            .map(|notice| match notice {
                Notice::Dropped { why } => why,
                other => panic!("{other:?}"),
            })
            .collect();
        drop((frames, keeper));
        let journaled: Vec<String> = entries(&root)
            .into_iter()
            .map(|entry| match entry {
                Entry::ImageNotKept { reason, .. } => reason,
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(journaled.len(), THREADS, "round {round}");
        assert_eq!(noticed, journaled, "round {round}");
    }
}

/// One delivery is held between its journal record and its notice while
/// another is lost. The second is let overtake it if nothing holds it back, so
/// the notices come out of order without the lock, every time.
#[test]
fn a_delivery_held_before_its_notice_is_not_overtaken() {
    let root = TempRoot::new();
    let (frames, keeper) = keeper(&root, Disk);
    let (recorded, paused) = mpsc::channel::<()>();
    let (release, released) = mpsc::channel::<()>();
    let hook = Mutex::new((recorded, released));
    let first = AtomicBool::new(true);
    keeper.between_record_and_notice(move || {
        if first.swap(false, Ordering::SeqCst) {
            let hook = hook.lock().unwrap();
            hook.0.send(()).unwrap();
            hook.1.recv().unwrap();
        }
    });
    let lose = |reason: &'static str| {
        let mut sink = keeper.sink().unwrap();
        sink.begin(1).unwrap();
        sink.fail(reason);
    };
    std::thread::scope(|scope| {
        let held = scope.spawn(|| lose("delivery 1"));
        paused.recv().unwrap();
        let ordered = keeper.order_is_held();
        let other = scope.spawn(|| lose("delivery 2"));
        // With the lock held the second cannot end before the first does.
        let other = if ordered {
            Some(other)
        } else {
            other.join().unwrap();
            None
        };
        release.send(()).unwrap();
        held.join().unwrap();
        if let Some(other) = other {
            other.join().unwrap();
        }
    });
    let noticed: Vec<String> = keeper
        .take_notices()
        .into_iter()
        .map(|notice| match notice {
            Notice::Dropped { why } => why,
            other => panic!("{other:?}"),
        })
        .collect();
    drop((frames, keeper));
    let journaled: Vec<String> = entries(&root)
        .into_iter()
        .map(|entry| match entry {
            Entry::ImageNotKept { reason, .. } => reason,
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(journaled.len(), 2);
    assert_eq!(noticed, journaled);
}
