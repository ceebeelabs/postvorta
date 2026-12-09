//! One test for each row of the two tables of docs/06-session-journal.md,
//! "Reconciling on restart". The crash rows start from a core stopped at a
//! named point. Where a row needs a state that no stop of the code written so
//! far leaves, the test makes it by hand, or changes the files after a stop,
//! and says so.

mod common;

use std::fs;
use std::sync::Arc;

use common::delivery::*;
use common::stop::*;
use common::*;
use postvorta_model::{
    DeviceRole, ExposureRequest, FrameType, ImagingRole, Intent, IntentJournal, Step,
};
use postvorta_store::crash::CrashPoint;
use postvorta_store::fs::Disk;
use postvorta_store::journal::{Entry, RecordedResult};
use postvorta_store::reconcile::{
    NameDisagreement, Problem, ReconcileError, Report, Status, reconcile,
};

#[test]
#[ignore = "run by the other tests of this file, in a process of its own"]
fn child() {
    commit_until_stopped();
}

fn reconciled(root: &TempRoot) -> Report {
    let opened = root.open(disk()).unwrap();
    reconcile(opened, &Disk).unwrap().1
}

/// Every file but the journal's own, with its bytes.
fn frame_files(root: &TempRoot) -> Vec<(String, Vec<u8>)> {
    files(&root.directory())
        .into_iter()
        .filter(|name| !name.starts_with("journal."))
        .map(|name| {
            let bytes = fs::read(root.directory().join(&name)).unwrap();
            (name, bytes)
        })
        .collect()
}

/// Reconciles twice. The second run must say the same, and add nothing but
/// its `run_started`.
fn reconciled_twice(root: &TempRoot) -> Report {
    let first = reconciled(root);
    let recorded = entries(root);
    let on_disk = frame_files(root);
    assert_eq!(reconciled(root), first);
    let again = entries(root);
    assert_eq!(again[..recorded.len()], recorded);
    assert_eq!(again[recorded.len()..], [Entry::RunStarted {}]);
    assert_eq!(frame_files(root), on_disk);
    first
}

fn only_status(report: &Report) -> &Status {
    assert_eq!(report.problems, [], "{report:?}");
    assert!(!report.must_stop());
    let [one] = report.frames.as_slice() else {
        panic!("{report:?}");
    };
    assert_eq!((one.frame, one.attempt), (frame(1), 1));
    &one.status
}

/// The one problem, with no frame file changed.
fn only_problem(root: &TempRoot) -> Problem {
    let before = frame_files(root);
    let report = reconciled_twice(root);
    assert_eq!(frame_files(root), before);
    assert!(report.must_stop());
    let [problem] = report.problems.as_slice() else {
        panic!("{report:?}");
    };
    problem.clone()
}

fn not_saved_records(root: &TempRoot) -> Vec<Option<String>> {
    entries(root)
        .into_iter()
        .filter_map(|entry| match entry {
            Entry::FrameNotSaved { kept_path, .. } => Some(kept_path),
            _ => None,
        })
        .collect()
}

fn saved_records(root: &TempRoot) -> Vec<bool> {
    entries(root)
        .into_iter()
        .filter_map(|entry| match entry {
            Entry::FrameSaved { recovered, .. } => Some(recovered),
            _ => None,
        })
        .collect()
}

fn unknown_outcomes(root: &TempRoot) -> Vec<u64> {
    entries(root)
        .into_iter()
        .filter_map(|entry| match entry {
            Entry::StepOutcome {
                step,
                outcome: RecordedResult::Unknown,
                ..
            } => Some(step),
            _ => None,
        })
        .collect()
}

fn recovered() -> Status {
    Status::Saved {
        path: saved(1),
        recovered: true,
    }
}

#[test]
fn before_the_exposure_intent_there_is_nothing_to_say() {
    let root = stopped_at(CrashPoint::BeforeExposureIntent);
    let report = reconciled_twice(&root);
    assert_eq!(report.frames, []);
    assert_eq!(report.problems, []);
    assert_eq!(report.unknown_steps, []);
}

// Rows 1 and 2 with no file, which cannot be told apart.
#[test]
fn a_stop_before_a_file_is_an_interrupted_frame() {
    for point in [
        CrashPoint::AfterExposureIntent,
        CrashPoint::DuringDownload,
        CrashPoint::AfterFolderCreate,
    ] {
        let root = stopped_at(point);
        let report = reconciled_twice(&root);
        let status = only_status(&report);
        assert_eq!(*status, Status::Interrupted, "{point:?}");
        assert_eq!(status.to_string(), "Frame not saved: interrupted.");
        assert_eq!(unknown_outcomes(&root), [1]);
        assert_eq!(report.unknown_steps.len(), 1);
        assert!(not_saved_records(&root).is_empty());
        assert!(frame_files(&root).is_empty());
    }
}

// Row 2 with an incomplete file, and row 3a.
#[test]
fn an_unfinished_or_unrecorded_part_is_kept() {
    for point in [CrashPoint::MidTempWrite, CrashPoint::AfterTempSync] {
        let root = stopped_at(point);
        let before = frame_files(&root);
        let report = reconciled_twice(&root);
        let status = only_status(&report);
        assert_eq!(
            *status,
            Status::UnverifiedKept { path: part(1, 1) },
            "{point:?}"
        );
        assert_eq!(status.to_string(), "Unverified file kept. Frame not saved.");
        assert_eq!(frame_files(&root), before);
        assert_eq!(not_saved_records(&root), [Some(part(1, 1))]);
        assert_eq!(unknown_outcomes(&root), [1]);
        assert!(saved_records(&root).is_empty());
    }
}

// Row 3b.
#[test]
fn a_part_that_matches_its_commit_intent_is_saved() {
    let root = stopped_at(CrashPoint::AfterCommitIntent);
    let bytes = fs::read(root.directory().join(part(1, 1))).unwrap();
    let report = reconciled_twice(&root);
    assert_eq!(*only_status(&report), recovered());
    assert_eq!(recovered().to_string(), "Saved (recovered).");
    assert_eq!(frame_files(&root), [(saved(1), bytes)]);
    assert_eq!(saved_records(&root), [true]);
}

// Row 3b with a mismatch: a byte changed, then the length, after the stop.
#[test]
fn a_part_that_differs_from_its_commit_intent_is_kept() {
    for shorten in [false, true] {
        let root = stopped_at(CrashPoint::AfterCommitIntent);
        let path = root.directory().join(part(1, 1));
        let mut bytes = fs::read(&path).unwrap();
        if shorten {
            bytes.truncate(bytes.len() - 1);
        } else {
            *bytes.last_mut().unwrap() ^= 1;
        }
        fs::write(&path, &bytes).unwrap();
        let report = reconciled_twice(&root);
        assert_eq!(
            *only_status(&report),
            Status::UnverifiedKept { path: part(1, 1) }
        );
        assert_eq!(frame_files(&root), [(part(1, 1), bytes)]);
        assert_eq!(not_saved_records(&root), [Some(part(1, 1))]);
        assert!(saved_records(&root).is_empty());
    }
}

// Row 4. Its case with only the `.part` left is the state of row 3b.
#[test]
fn a_renamed_file_that_matches_is_saved() {
    for point in [CrashPoint::AfterRename, CrashPoint::AfterDirSync] {
        let root = stopped_at(point);
        let before = frame_files(&root);
        let report = reconciled_twice(&root);
        assert_eq!(*only_status(&report), recovered(), "{point:?}");
        assert_eq!(frame_files(&root), before);
        assert_eq!(saved_records(&root), [true]);
    }
}

// Row 4t.
#[test]
fn a_torn_saved_record_is_repaired_and_the_frame_saved() {
    let root = stopped_at(CrashPoint::MidSavedAppend);
    let before = frame_files(&root);
    let report = reconciled_twice(&root);
    assert_eq!(*only_status(&report), recovered());
    assert_eq!(report.torn_journals, ["journal.torn-1"]);
    assert_eq!(frame_files(&root), before);
    assert_eq!(saved_records(&root), [true]);
}

// Row 3q. Nothing writes quarantined files yet, so the file and the journal
// are made by hand: an exposure intent with no outcome and a file under
// `quarantine/`. The stop at `after_quarantine_rename` belongs to #120, which
// adds the write.
#[test]
fn a_quarantined_file_is_kept() {
    for extension in ["a1.part", "a1.fits"] {
        let root = TempRoot::new();
        let journal = root.create(disk()).unwrap();
        let exposure = Intent {
            step: Step::Exposure {
                frame: frame(1),
                attempt: 1,
                request: ExposureRequest {
                    frame_type: FrameType::Light,
                    seconds: 300.0,
                    gain: 139,
                    offset: 21,
                },
                pier_side: None,
            },
            command_id: None,
            cutoff: false,
        };
        wait(journal.step_intent(exposure).1).unwrap();
        drop(journal);
        let path = format!("quarantine/{}.{extension}", frame(1));
        fs::create_dir(root.directory().join("quarantine")).unwrap();
        fs::write(root.directory().join(&path), b"invented").unwrap();

        let report = reconciled_twice(&root);
        let status = only_status(&report);
        assert_eq!(*status, Status::QuarantinedKept { path: path.clone() });
        assert_eq!(
            status.to_string(),
            "Quarantined file kept. Frame not saved."
        );
        assert_eq!(report.set_aside, std::slice::from_ref(&path));
        assert_eq!(frame_files(&root), [(path.clone(), b"invented".to_vec())]);
        assert_eq!(not_saved_records(&root), [Some(path)]);
        assert_eq!(unknown_outcomes(&root), [1]);
        assert!(saved_records(&root).is_empty());
    }
}

// Row 5.
#[test]
fn a_saved_frame_is_checked_and_left() {
    let root = stopped_at(CrashPoint::AfterSaved);
    let before = frame_files(&root);
    let report = reconciled_twice(&root);
    let status = only_status(&report);
    let expected = Status::Saved {
        path: saved(1),
        recovered: false,
    };
    assert_eq!(*status, expected);
    assert_eq!(status.to_string(), "Saved.");
    assert_eq!(frame_files(&root), before);
    assert_eq!(saved_records(&root), [false]);
}

// Second table, first row: removed, then changed in length, after the stop.
#[test]
fn a_saved_frame_that_is_missing_or_changed_stops() {
    for remove in [true, false] {
        let root = stopped_at(CrashPoint::AfterSaved);
        let path = root.directory().join(saved(1));
        if remove {
            fs::remove_file(&path).unwrap();
        } else {
            fs::write(&path, b"short").unwrap();
        }
        let problem = only_problem(&root);
        assert_eq!(
            problem,
            Problem::SavedMissingOrChanged {
                frame: frame(1),
                attempt: 1,
                path: Some(saved(1)),
                changed: !remove,
            }
        );
        assert!(
            problem
                .to_string()
                .starts_with("A saved frame is missing or changed.")
        );
    }
}

// Second table, second row.
#[test]
fn a_commit_intent_with_neither_file_is_a_lost_frame() {
    let root = stopped_at(CrashPoint::AfterCommitIntent);
    fs::remove_file(root.directory().join(part(1, 1))).unwrap();
    let problem = only_problem(&root);
    assert_eq!(
        problem,
        Problem::LostAfterValidation {
            frame: frame(1),
            attempt: 1
        }
    );
    assert!(
        problem
            .to_string()
            .starts_with("Frame lost after validation.")
    );
}

// Second table, third row: a final file with no `commit_intent`.
#[test]
fn a_final_file_without_a_commit_intent_is_unexplained() {
    for path in [
        "stray.fits",
        "Other/Ha/lights/stray.fits",
        "dark_300s_g139_o21_t-10/darks/stray.fits",
        "bias_g139_o21_tnone/biases/stray.fits",
        // A target may be named like a calibration folder.
        "dark_nebula/L/lights/stray.fits",
        "Other/Ha/lights/stray.part",
    ] {
        let root = stopped_at(CrashPoint::AfterSaved);
        let full = root.directory().join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(&full, b"invented").unwrap();
        assert_eq!(
            only_problem(&root),
            Problem::UnexplainedFile {
                path: path.into(),
                attempt: None,
                verified_part: None
            }
        );
    }
}

// Second table, third row: a final file that does not match.
#[test]
fn a_final_file_that_differs_from_its_commit_intent_is_unexplained() {
    let root = stopped_at(CrashPoint::AfterRename);
    fs::write(root.directory().join(saved(1)), b"other").unwrap();
    assert_eq!(
        only_problem(&root),
        Problem::UnexplainedFile {
            path: saved(1),
            attempt: Some((frame(1), 1)),
            verified_part: None
        }
    );
    assert!(saved_records(&root).is_empty());
}

// The other file differs, and the attempt's verified `.part` is still on disk.
#[test]
fn a_differing_final_file_names_the_verified_part_beside_it() {
    let root = stopped_at(CrashPoint::AfterRename);
    let dir = root.directory();
    fs::copy(dir.join(saved(1)), dir.join(part(1, 1))).unwrap();
    fs::write(dir.join(saved(1)), b"other").unwrap();
    let problem = only_problem(&root);
    assert_eq!(
        problem,
        Problem::UnexplainedFile {
            path: saved(1),
            attempt: Some((frame(1), 1)),
            verified_part: Some(part(1, 1)),
        }
    );
    let text = problem.to_string();
    assert!(text.contains(&part(1, 1)), "{text}");
    assert!(text.contains("move"), "{text}");
    assert!(text.contains("saves the frame"), "{text}");
    // Nothing is deleted or overwritten by the report.
    assert_eq!(fs::read(dir.join(saved(1))).unwrap(), b"other");
    assert!(dir.join(part(1, 1)).exists());

    // Moving the differing file away saves the frame from the `.part`.
    fs::remove_file(dir.join(saved(1))).unwrap();
    let report = reconciled(&root);
    assert_eq!(report.problems, []);
    assert_eq!(saved_records(&root).len(), 1);
}

// A `.part` that does not match its `commit_intent` is not offered.
#[test]
fn a_differing_part_is_not_named_beside_a_differing_final_file() {
    let root = stopped_at(CrashPoint::AfterRename);
    let dir = root.directory();
    fs::write(dir.join(part(1, 1)), b"torn").unwrap();
    fs::write(dir.join(saved(1)), b"other").unwrap();
    let problem = only_problem(&root);
    assert_eq!(
        problem,
        Problem::UnexplainedFile {
            path: saved(1),
            attempt: Some((frame(1), 1)),
            verified_part: None,
        }
    );
    assert_eq!(
        problem.to_string(),
        format!("Unexplained file. ({})", saved(1))
    );
}

#[test]
fn folders_that_others_add_are_not_scanned() {
    let root = stopped_at(CrashPoint::AfterSaved);
    for path in [
        "Test-Target/L/process/light.fits",
        "Test-Target/masters/dark.fits",
        "Test-Target/result.fits",
        "Test-Target/L/lights/notes.txt",
    ] {
        let full = root.directory().join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, b"invented").unwrap();
    }
    assert_eq!(reconciled(&root).problems, []);
}

#[test]
fn with_a_problem_no_commit_is_finished() {
    let root = stopped_at(CrashPoint::AfterCommitIntent);
    fs::write(root.directory().join("stray.fits"), b"invented").unwrap();
    let before = frame_files(&root);
    let report = reconciled_twice(&root);
    assert!(report.must_stop());
    assert_eq!(
        report.frames[0].status,
        Status::Waiting { path: part(1, 1) }
    );
    assert_eq!(frame_files(&root), before);
    assert!(saved_records(&root).is_empty());

    // Once the operator has taken the file away, the commit is finished.
    fs::remove_file(root.directory().join("stray.fits")).unwrap();
    assert_eq!(*only_status(&reconciled(&root)), recovered());
}

#[test]
fn files_set_aside_and_earlier_torn_copies_are_listed() {
    let root = stopped_at(CrashPoint::AfterSaved);
    for folder in ["quarantine", "unclaimed"] {
        fs::create_dir(root.directory().join(folder)).unwrap();
        fs::write(root.directory().join(folder).join("x.fits"), b"invented").unwrap();
    }
    for name in ["journal.torn-10", "journal.torn-2"] {
        fs::write(root.directory().join(name), b"invented").unwrap();
    }
    let report = reconciled(&root);
    assert_eq!(report.problems, []);
    assert_eq!(report.set_aside, ["quarantine/x.fits", "unclaimed/x.fits"]);
    assert_eq!(report.torn_journals, ["journal.torn-2", "journal.torn-10"]);
}

#[test]
fn every_dangling_intent_gets_an_unknown_outcome_once() {
    let settle = match dither() {
        Step::Dither { settle, .. } => settle,
        _ => unreachable!(),
    };
    let steps = [
        Step::Connect(DeviceRole::Mount),
        Step::Disconnect(ImagingRole::Camera),
        Step::Cooler(postvorta_model::CoolerSetting::Off),
        Step::Filter { slot: 2 },
        Step::Goto { target: target() },
        Step::Flip { target: target() },
        Step::TrackingOn,
        Step::TrackingOff,
        Step::Guide {
            settle,
            recalibrate: false,
        },
        dither(),
        Step::GuideStop,
        Step::Stop,
    ];
    let root = TempRoot::new();
    let journal = Arc::new(root.create(disk()).unwrap());
    for step in steps {
        let intent = Intent {
            step,
            command_id: None,
            cutoff: false,
        };
        wait(journal.step_intent(intent).1).unwrap();
    }
    // One that ended is left as it is.
    let intent = Intent {
        step: Step::Stop,
        command_id: None,
        cutoff: false,
    };
    let (done, written) = journal.step_intent(intent);
    wait(written).unwrap();
    wait(journal.step_outcome(done, postvorta_model::StepResult::Done, "stopped")).unwrap();
    drop(journal);

    let report = reconciled_twice(&root);
    let all: Vec<u64> = (1..=steps.len() as u64).collect();
    assert_eq!(unknown_outcomes(&root), all);
    let listed: Vec<u64> = report.unknown_steps.iter().map(|(step, _)| *step).collect();
    assert_eq!(listed, all);
}

#[test]
fn an_earlier_part_stays_beside_the_retry() {
    let root = stopped_at(CrashPoint::MidTempWrite);
    let earlier = fs::read(root.directory().join(part(1, 1))).unwrap();
    let opened = root.open(disk()).unwrap();
    let (journal, _) = reconcile(opened, &Disk).unwrap();
    let frames = postvorta_store::commit::Frames::new(Arc::new(journal), Box::new(Disk));
    commit(&frames, 1, 2).unwrap();
    drop(frames);
    let report = reconciled(&root);
    assert_eq!(report.problems, []);
    let statuses: Vec<_> = report.frames.iter().map(|one| &one.status).collect();
    assert_eq!(
        statuses,
        [
            &Status::UnverifiedKept { path: part(1, 1) },
            &Status::Saved {
                path: saved(1),
                recovered: false
            },
        ]
    );
    assert_eq!(
        fs::read(root.directory().join(part(1, 1))).unwrap(),
        earlier
    );
}

#[test]
fn a_failed_folder_sync_leaves_nothing_saved() {
    // The session directory's parent, then each level's, then the folder after
    // the rename.
    for after in 0..5 {
        let root = stopped_at(CrashPoint::AfterCommitIntent);
        let opened = root.open(disk()).unwrap();
        let faulty = Faulty::default();
        faulty.fail(Op::SyncDir, after);
        let error = reconcile(opened, &faulty).map(|(_, report)| report);
        assert!(matches!(error, Err(ReconcileError::Io { .. })), "{error:?}");
        assert_eq!(faulty.unused_faults(), 0);
        assert!(saved_records(&root).is_empty(), "{after}");
        assert_eq!(*only_status(&reconciled(&root)), recovered());
    }
}

// The commit removes a partial file without syncing the removal. The file a
// loss of power could bring back is put there by hand.
#[test]
fn a_removed_partial_file_that_is_back_is_kept_as_unverified() {
    let root = TempRoot::new();
    let faulty = Faulty::default();
    faulty.fail(Op::Sync, 0);
    let frames = frames(&root, faulty);
    let not_saved = commit(&frames, 1, 1).unwrap_err();
    drop(frames);
    assert_eq!(not_saved.kept, None);
    assert!(frame_files(&root).is_empty());
    assert!(matches!(
        reconciled(&root).frames[0].status,
        Status::NotSaved { .. }
    ));

    fs::write(root.directory().join(part(1, 1)), b"invented").unwrap();
    let report = reconciled_twice(&root);
    assert_eq!(
        *only_status(&report),
        Status::UnverifiedKept { path: part(1, 1) }
    );
    assert_eq!(frame_files(&root), [(part(1, 1), b"invented".to_vec())]);
}

#[test]
fn a_commit_intent_naming_another_file_is_refused() {
    let root = TempRoot::new();
    let journal = root.create(disk()).unwrap();
    wait(journal.append(Entry::CommitIntent {
        frame: frame(1),
        attempt: 1,
        temporary_path: "../elsewhere.part".into(),
        final_path: "../elsewhere.fits".into(),
        length: 1,
        crc32: 0,
        durations_ms: Default::default(),
        stop_during_exposure: false,
    }))
    .unwrap();
    drop(journal);
    let opened = root.open(disk()).unwrap();
    let error = reconcile(opened, &Disk).map(|(_, report)| report);
    assert!(
        matches!(error, Err(ReconcileError::Paths { .. })),
        "{error:?}"
    );
}

// docs/05-fits.md, section 6: a header that names another frame is reported,
// and nothing is renamed or removed because of it.
#[test]
fn a_header_naming_another_frame_is_listed_and_the_file_is_left() {
    let root = stopped_at(CrashPoint::AfterSaved);
    let path = root.directory().join(saved(1));
    let mut bytes = fs::read(&path).unwrap();
    let (old, new) = (frame(1).to_string(), frame(2).to_string());
    assert_eq!(old.len(), new.len());
    let card = format!("PVFRAME = '{old}'");
    let at = bytes
        .windows(card.len())
        .position(|window| window == card.as_bytes())
        .unwrap();
    bytes[at + 11..at + 11 + old.len()].copy_from_slice(new.as_bytes());
    fs::write(&path, &bytes).unwrap();

    let before = frame_files(&root);
    let report = reconciled_twice(&root);
    assert_eq!(frame_files(&root), before);
    let expected = NameDisagreement {
        path: saved(1),
        named: old,
        header: Some(new.clone()),
    };
    assert_eq!(report.name_disagreements, std::slice::from_ref(&expected));
    assert!(expected.to_string().contains(&new));
    assert_eq!(report.problems, []);
}

#[test]
fn a_header_that_names_its_own_frame_is_not_listed() {
    let root = stopped_at(CrashPoint::AfterSaved);
    assert_eq!(reconciled_twice(&root).name_disagreements, []);
}

/// Changes the saved file's bytes without changing its length, and
/// reconciles.
fn reconciled_after(change: impl FnOnce(&mut [u8])) -> (Report, TempRoot) {
    let root = stopped_at(CrashPoint::AfterSaved);
    let path = root.directory().join(saved(1));
    let mut bytes = fs::read(&path).unwrap();
    change(&mut bytes);
    fs::write(&path, &bytes).unwrap();
    (reconciled_twice(&root), root)
}

fn at_card(bytes: &[u8], keyword: &str) -> usize {
    bytes
        .windows(keyword.len())
        .position(|window| window == keyword.as_bytes())
        .unwrap()
}

/// A header that gives no readable `PVFRAME` is listed with no header value,
/// and the file is still left.
fn assert_listed_without_a_header_value(report: &Report, root: &TempRoot) {
    assert_eq!(
        report.name_disagreements,
        [NameDisagreement {
            path: saved(1),
            named: frame(1).to_string(),
            header: None,
        }]
    );
    assert!(
        report.name_disagreements[0]
            .to_string()
            .contains("no readable PVFRAME")
    );
    assert_eq!(report.problems, []);
    assert_eq!(frame_files(root).len(), 1);
}

#[test]
fn a_header_with_no_pvframe_card_is_listed() {
    let (report, root) = reconciled_after(|bytes| {
        let at = at_card(bytes, "PVFRAME ");
        bytes[at..at + 8].copy_from_slice(b"PVFRAMX ");
    });
    assert_listed_without_a_header_value(&report, &root);
}

#[test]
fn a_pvframe_value_with_no_closing_quote_is_listed() {
    let (report, root) = reconciled_after(|bytes| {
        let at = at_card(bytes, "PVFRAME = '");
        let close = at + 11 + bytes[at + 11..].iter().position(|&b| b == b'\'').unwrap();
        bytes[close] = b' ';
    });
    assert_listed_without_a_header_value(&report, &root);
}

#[test]
fn a_header_that_ends_before_a_pvframe_is_listed() {
    let (report, root) = reconciled_after(|bytes| {
        bytes[..80].copy_from_slice(format!("{:<80}", "END").as_bytes());
    });
    assert_listed_without_a_header_value(&report, &root);
}

#[test]
fn a_file_that_is_not_fits_is_listed() {
    let (report, root) = reconciled_after(|bytes| bytes.fill(0));
    assert_listed_without_a_header_value(&report, &root);
}
