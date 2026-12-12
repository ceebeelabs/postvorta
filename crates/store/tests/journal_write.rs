//! Writing: a record is reported written only once it is synced, nothing is
//! written after a failure, and there is one writer.

mod common;

use std::future::Future;
use std::pin::pin;
use std::sync::{Arc, mpsc};
use std::task::{Context, Poll, Waker};
use std::thread;
use std::time::{Duration, Instant};

use common::*;
use postvorta_model::{CoolerSetting, DeviceRole, ExposureRequest, FrameType, Intent};
use postvorta_model::{IntentJournal, Settle, Step, StepId, StepResult, live_only};
use postvorta_store::DataLock;
use postvorta_store::journal::*;

fn intent(step: Step) -> Intent {
    Intent {
        step,
        command_id: None,
        cutoff: false,
    }
}

#[test]
fn every_step_reads_back_with_its_kind() {
    let settle = Settle {
        pixels: 1.5,
        time_seconds: 10.0,
        timeout_seconds: 60.0,
    };
    let exposure = |frame_type| Step::Exposure {
        frame: frame(1),
        attempt: 2,
        request: ExposureRequest {
            frame_type,
            seconds: 0.1,
            gain: 100,
            offset: -1,
        },
        pier_side: None,
    };
    let steps = [
        Step::Connect(DeviceRole::Camera),
        Step::Connect(DeviceRole::FilterWheel),
        Step::Connect(DeviceRole::Mount),
        Step::Connect(DeviceRole::Guider),
        Step::Cooler(CoolerSetting::Off),
        Step::Cooler(CoolerSetting::TargetCelsius(-10.0)),
        Step::Filter { slot: 3 },
        exposure(FrameType::Light),
        exposure(FrameType::Dark),
        exposure(FrameType::Bias),
        Step::Goto { target: target() },
        Step::Flip { target: target() },
        Step::TrackingOn,
        Step::TrackingOff,
        Step::Guide {
            settle,
            recalibrate: true,
        },
        dither(),
        Step::GuideStop,
        Step::Stop,
    ];
    let root = TempRoot::new();
    let journal = root.create(disk()).unwrap();
    for step in steps {
        wait(journal.step_intent(intent(step)).1).unwrap();
    }
    drop(journal);

    let text = String::from_utf8(root.bytes()).unwrap();
    for (step, line) in steps.iter().zip(text.lines().skip(1)) {
        let kind = format!("\"kind\":\"{}\"", step.kind().as_str());
        assert!(line.contains(&kind), "{line}");
    }
    let records = root.open(disk()).unwrap().records;
    let commands: Vec<RecordedStep> = records
        .into_iter()
        .filter_map(|record| match record.entry {
            Entry::StepIntent { command, .. } => Some(command),
            _ => None,
        })
        .collect();
    assert_eq!(commands, steps.map(RecordedStep::from));
}

#[test]
fn every_other_record_reads_back() {
    let durations = Durations::from([("sync".to_owned(), 12)]);
    let entries = [
        Entry::RunStarted {},
        Entry::StepOutcome {
            step: 1,
            outcome: RecordedResult::Unknown,
            reported: "busy,\nthen \u{0} nothing".into(),
        },
        Entry::CommitIntent {
            frame: frame(1),
            attempt: 1,
            temporary_path: "lights/a.part".into(),
            final_path: "lights/a.fits".into(),
            length: 5760,
            crc32: 0xdead_beef,
            stop_during_exposure: false,
            durations_ms: durations.clone(),
        },
        Entry::FrameSaved {
            frame: frame(1),
            attempt: 1,
            recovered: true,
            durations_ms: durations,
        },
        Entry::FrameNotSaved {
            frame: frame(2),
            attempt: 1,
            reason: "interrupted".into(),
            kept_path: None,
        },
        Entry::OperatorResolved {
            step: 1,
            decision: Decision::Reissue,
            command_id: "command-2".into(),
        },
        Entry::SessionEnded {
            reason: "finished".into(),
        },
    ];
    let root = TempRoot::new();
    let journal = root.create(disk()).unwrap();
    for entry in &entries {
        wait(journal.append(entry.clone())).unwrap();
    }
    drop(journal);

    // One line per record, whatever the text holds.
    let newlines = root.bytes().iter().filter(|&&byte| byte == b'\n').count();
    assert_eq!(newlines, entries.len() + 1);
    assert!(!root.bytes().contains(&0));
    let records = root.open(disk()).unwrap().records;
    let read: Vec<Entry> = records
        .into_iter()
        .skip(1)
        .map(|record| record.entry)
        .collect();
    assert_eq!(read, entries);
}

#[test]
fn a_cutoff_says_so_and_step_ids_go_on_after_a_restart() {
    let root = TempRoot::new();
    let journal = root.create(disk()).unwrap();
    let cutoff = Intent {
        cutoff: true,
        ..intent(Step::TrackingOff)
    };
    let (first, written) = journal.step_intent(cutoff);
    wait(written).unwrap();
    let (second, written) = journal.step_intent(intent(Step::Stop));
    wait(written).unwrap();
    assert_eq!((first, second), (StepId(1), StepId(2)));
    drop(journal);
    assert!(
        String::from_utf8(root.bytes())
            .unwrap()
            .contains("\"reason\":\"cutoff\"")
    );

    let journal = root.open(disk()).unwrap().journal;
    assert_eq!(journal.step_intent(intent(Step::Stop)).0, StepId(3));
}

#[test]
fn a_record_that_would_not_read_back_is_not_written() {
    let root = TempRoot::new();
    let journal = root.create(disk()).unwrap();
    let before = root.bytes();
    for celsius in [f64::NAN, f64::INFINITY] {
        let step = Step::Cooler(CoolerSetting::TargetCelsius(celsius));
        assert!(wait(journal.step_intent(intent(step)).1).is_err());
    }
    assert_eq!(root.bytes(), before);
    // Nothing reached the file, so the journal still works.
    wait(journal.append(Entry::RunStarted {})).unwrap();
}

#[test]
fn records_with_their_own_way_in_are_not_appended() {
    let root = TempRoot::new();
    let journal = root.create(disk()).unwrap();
    let before = root.bytes();
    let refused = [
        Entry::SessionStarted {
            plan: serde_json::Value::Null,
            frames: Vec::new(),
        },
        Entry::StepIntent {
            step: 1,
            command: RecordedStep::Stop {},
            command_id: None,
            reason: None,
        },
        Entry::FindingAccepted {
            frame: frame(1),
            attempt: 1,
            finding: Finding::LostAfterValidation,
            decision: FindingDecision::FrameGone,
            command_id: "command-1".into(),
        },
    ];
    for entry in refused {
        assert!(wait(journal.append(entry)).is_err());
    }
    assert_eq!(root.bytes(), before);
}

#[test]
fn an_injected_error_leaves_no_record_reported_as_written() {
    for op in [Op::Append, Op::Sync] {
        let root = TempRoot::new();
        let files = Faulty::default();
        let journal = root.create(environment(files.clone())).unwrap();
        let before = root.bytes();

        files.fail(op, 0);
        let (step, written) = journal.step_intent(intent(dither()));
        assert!(wait(written).is_err(), "{op:?}");
        assert_eq!(files.unused_faults(), 0);
        assert_eq!(root.bytes(), before, "{op:?}: not cut back");

        // The fault was one-off, but the session has stopped.
        assert!(wait(journal.step_outcome(step, StepResult::Failed, "")).is_err());
        assert!(wait(journal.step_intent(intent(dither())).1).is_err());
        assert!(wait(journal.append(Entry::RunStarted {})).is_err());
        assert_eq!(root.bytes(), before);
        drop(journal);

        let opened = root.open(disk()).unwrap();
        assert_eq!((opened.records.len(), opened.repaired), (1, None));
    }
}

#[test]
fn when_cutting_back_fails_too_the_next_open_judges_the_rest() {
    let root = TempRoot::new();
    let files = Faulty::default();
    let journal = root.create(environment(files.clone())).unwrap();
    let before = root.bytes();

    files.fail(Op::Append, 0);
    files.fail(Op::Truncate, 0);
    let error = wait(journal.step_intent(intent(dither())).1).unwrap_err();
    assert!(error.0.contains("partial record"), "{error}");
    assert!(wait(journal.append(Entry::RunStarted {})).is_err());
    drop(journal);
    assert!(root.bytes().len() > before.len());

    let opened = root.open(disk()).unwrap();
    assert_eq!(opened.records.len(), 1);
    assert!(opened.repaired.is_some());
    assert_eq!(root.bytes(), before);
}

#[test]
fn a_record_is_not_reported_before_its_sync_returns() {
    let root = TempRoot::new();
    let files = Faulty::default();
    let journal = root.create(environment(files.clone())).unwrap();
    let (started, release) = files.stall_sync();

    {
        let mut context = Context::from_waker(Waker::noop());
        let (_, written) = journal.step_intent(intent(dither()));
        let mut written = pin!(written);
        started.recv().unwrap();
        assert_eq!(written.as_mut().poll(&mut context), Poll::Pending);
        // Submitting does not wait for the stalled disk, and dropping the
        // future does not withdraw the record.
        drop(journal.step_intent(intent(Step::Stop)));
        release.send(()).unwrap();
        assert_eq!(wait(written), Ok(()));
    }
    drop(journal);

    assert_eq!(root.open(disk()).unwrap().records.len(), 3);
}

fn interruption() -> Entry {
    Entry::GuidingInterrupted {
        frame: frame(1),
        attempt: 1,
        reason: "PHD2 stopped guiding".into(),
        pauses: true,
    }
}

/// The clock of `common` reads 03:04:05 for the first record and a second more
/// for each after it.
#[test]
fn a_record_of_an_earlier_event_is_dated_by_the_event() {
    let root = TempRoot::new();
    let journal = root.create(environment(Faulty::default())).unwrap();
    wait(journal.append_noticed(interruption(), Duration::from_secs(10))).unwrap();
    wait(journal.append(interruption())).unwrap();
    drop(journal);

    let records = root.open(disk()).unwrap().records;
    // The writer read the clock at 03:04:06; the loss was 10 s before.
    assert!(
        records[1].at.starts_with("2026-01-02T03:03:5"),
        "{}",
        records[1].at
    );
    // One appended as before is dated when it is written.
    assert!(
        records[2].at.starts_with("2026-01-02T03:04:07."),
        "{}",
        records[2].at
    );
    assert_eq!(records[1].seq + 1, records[2].seq);
}

/// A writer held up by the disk must not make the loss later.
#[test]
fn a_record_waiting_for_the_writer_is_dated_by_the_event_not_the_write() {
    let root = TempRoot::new();
    let files = Faulty::default();
    let journal = root.create(environment(files.clone())).unwrap();
    let (started, release) = files.stall_sync();
    let held = journal.step_intent(intent(dither())).1;
    started.recv().unwrap();
    let written = journal.append_noticed(interruption(), Duration::ZERO);
    thread::sleep(Duration::from_millis(300));
    release.send(()).unwrap();
    wait(held).unwrap();
    wait(written).unwrap();
    drop(journal);

    let records = root.open(disk()).unwrap().records;
    // Read at 03:04:07 (the intent took 03:04:06), less the 0.3 s or more it waited.
    let at = &records[2].at;
    assert!(at.starts_with("2026-01-02T03:04:06."), "{at}");
    assert!(at.as_str() < "2026-01-02T03:04:06.800", "{at}");
}

#[test]
fn a_record_with_its_own_way_in_is_not_taken_by_append_noticed() {
    let root = TempRoot::new();
    let journal = root.create(environment(Faulty::default())).unwrap();
    let before = root.bytes();
    for refused in [
        Entry::SessionStarted {
            plan: serde_json::Value::Null,
            frames: Vec::new(),
        },
        Entry::StepIntent {
            step: 1,
            command: RecordedStep::Filter { slot: 3 },
            command_id: None,
            reason: None,
        },
        Entry::FindingAccepted {
            frame: frame(1),
            attempt: 1,
            finding: Finding::LostAfterValidation,
            decision: FindingDecision::FrameGone,
            command_id: "command-1".into(),
        },
    ] {
        let error = wait(journal.append_noticed(refused.clone(), Duration::ZERO)).unwrap_err();
        assert!(
            error.0.contains("not appended directly"),
            "{refused:?}: {error}"
        );
    }
    drop(journal);
    assert_eq!(root.bytes(), before);
}

/// For an owner whose thread must not stand still with the disk, as the
/// core's: it would hold the operator's Stop.
#[test]
fn a_journal_told_not_to_wait_is_dropped_while_a_write_stalls() {
    let root = TempRoot::new();
    let files = Faulty::default();
    let journal = root.create(environment(files.clone())).unwrap();
    assert!(journal.waits_on_drop());
    journal.drop_without_waiting();
    assert!(!journal.waits_on_drop());
    let (started, release) = files.stall_sync();
    drop(journal.step_intent(intent(Step::Stop)));
    started.recv().unwrap();

    let (dropped, was_dropped) = mpsc::channel();
    let dropping = thread::spawn(move || {
        drop(journal);
        dropped.send(()).unwrap();
    });
    let in_time = was_dropped.recv_timeout(Duration::from_secs(10));
    // The writer keeps the data lock until it has written.
    let locked = DataLock::acquire(root.path()).is_err();
    release.send(()).unwrap();
    dropping.join().unwrap();
    assert_eq!(in_time, Ok(()), "the drop waited for the disk");
    assert!(locked);

    let until = Instant::now() + Duration::from_secs(10);
    while DataLock::acquire(root.path()).is_err() {
        assert!(Instant::now() < until, "the lock was not released");
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(root.open(disk()).unwrap().records.len(), 2);
}

#[test]
fn a_failed_create_reports_no_journal() {
    // Every call `create` makes, in order, by kind and how many precede it.
    // The first five are the probe's.
    let calls = [
        (Op::CreateFrame, 0),
        (Op::Sync, 0),
        (Op::Rename, 0),
        (Op::SyncDir, 0),
        (Op::Remove, 0),
        (Op::CreateDir, 0),
        (Op::SyncDir, 1),
        (Op::CreateNew, 0),
        (Op::Sync, 1),
        (Op::SyncDir, 2),
        (Op::Append, 0),
        (Op::Sync, 2),
    ];
    for (op, after) in calls {
        let root = TempRoot::new();
        let files = Faulty::default();
        files.fail(op, after);
        assert!(
            root.create(environment(files.clone())).is_err(),
            "{op:?} {after}"
        );
        assert_eq!(files.unused_faults(), 0, "{op:?} {after}");
        if root.journal().exists() {
            assert_eq!(root.bytes(), b"", "{op:?} {after}");
        }
    }
}

#[test]
fn a_failed_open_or_repair_loses_nothing() {
    let prefix = {
        let root = TempRoot::new();
        drop(root.create(disk()).unwrap());
        root.bytes()
    };
    let suffix: &[u8] = b"0123abcd {\"v\"";
    let torn = [&prefix[..], suffix].concat();
    // The calls of an open, in order. The probe takes Sync 0 and SyncDir 0.
    // The torn copy takes Sync 1 and SyncDir 1. The truncation follows, and
    // then the journal's own sync (Sync 2) and directory sync (SyncDir 2).
    // Until the cut, a failure leaves the journal as it was.
    let calls = [
        (Op::Open, 0),
        (Op::Read, 0),
        (Op::CreateNew, 0),
        (Op::Append, 0),
        (Op::Sync, 0),    // the probe's
        (Op::SyncDir, 0), // the probe's
        (Op::Sync, 1),    // the copy's
        (Op::SyncDir, 1), // the copy's
        (Op::Truncate, 0),
    ];
    for (op, after) in calls {
        let root = TempRoot::new();
        root.put(&torn);
        let files = Faulty::default();
        files.fail(op, after);
        assert!(root.open(environment(files.clone())).is_err(), "{op:?}");
        assert_eq!(files.unused_faults(), 0, "{op:?}");
        assert_eq!(root.bytes(), torn, "{op:?}");
    }
    // After it, the torn bytes are already in a synced copy: the journal's
    // sync and directory sync, each the third of its kind, fail.
    for (op, after) in [(Op::Sync, 2), (Op::SyncDir, 2)] {
        let root = TempRoot::new();
        root.put(&torn);
        let files = Faulty::default();
        files.fail(op, after);
        assert!(root.open(environment(files.clone())).is_err(), "{op:?}");
        assert_eq!(files.unused_faults(), 0, "{op:?}");
        let copy = std::fs::read(root.directory().join("journal.torn-1")).unwrap();
        assert_eq!(root.bytes(), prefix, "{op:?}");
        assert_eq!(copy, suffix, "{op:?}");
    }
}

#[test]
fn an_existing_journal_is_not_created_over() {
    let root = TempRoot::new();
    drop(root.create(disk()).unwrap());
    let before = root.bytes();
    assert!(root.create(disk()).is_err());
    assert_eq!(root.bytes(), before);
}

#[test]
fn text_marked_as_from_outside_is_left_out_of_every_record_with_free_text() {
    let said = format!("our words: {}", live_only("EXAMPLE-SN-0001"));
    let root = TempRoot::new();
    let journal = root.create(disk()).unwrap();
    for entry in [
        Entry::StepOutcome {
            step: 1,
            outcome: RecordedResult::Failed,
            reported: said.clone(),
        },
        Entry::FrameNotSaved {
            frame: frame(1),
            attempt: 1,
            reason: said.clone(),
            kept_path: None,
        },
        Entry::ImageNotKept {
            reason: said.clone(),
            kept_path: None,
        },
        Entry::GuidingInterrupted {
            frame: frame(1),
            attempt: 1,
            reason: said.clone(),
            pauses: true,
        },
        Entry::SequencePaused {
            reason: said.clone(),
        },
        Entry::SessionEnded { reason: said },
    ] {
        wait(journal.append(entry)).unwrap();
    }
    // What the running core says of the attempt is the record's text too.
    let (_, last) = journal.last_attempt(frame(1)).unwrap();
    assert!(!last.contains("EXAMPLE"), "{last}");
    drop(journal);

    let text = String::from_utf8(root.bytes()).unwrap();
    assert!(!text.contains("EXAMPLE"), "{text}");
    let kept = "our words: (left out of the journal)";
    assert_eq!(text.matches(kept).count(), 6, "{text}");
}

#[test]
fn a_detached_journal_writes_nothing_and_lets_go_of_the_data_root() {
    let root = TempRoot::new();
    let held = Detachable::new(Arc::new(root.create(disk()).unwrap()));
    let (step, written) = held.step_intent(intent(Step::TrackingOff));
    wait(written).unwrap();
    wait(held.step_outcome(step, StepResult::Done, "off")).unwrap();

    drop(held.detach().expect("the journal"));
    assert!(held.detach().is_none());
    let before = root.bytes();
    assert!(wait(held.step_intent(intent(Step::TrackingOff)).1).is_err());
    assert!(wait(held.step_outcome(step, StepResult::Done, "off")).is_err());
    assert_eq!(root.bytes(), before);
    // The data root is freed, with the detachable still there: the journal is
    // dropped on a thread of its own.
    drop(root.lock());
    root.open(disk()).unwrap();
}
