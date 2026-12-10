//! The operator's decision on a step whose outcome is unknown
//! (docs/06-session-journal.md, "Resolving an unknown step"). The exposure,
//! filter, go-to and dither cases start from a core stopped after the step's
//! intent; the other steps from an intent written by hand.

mod common;

use std::fs;
use std::sync::Arc;

use common::delivery::*;
use common::stop::*;
use common::*;
use postvorta_model::{
    CoolerSetting, DeviceRole, ImagingRole, Intent, IntentJournal, Step, StepResult,
};
use postvorta_store::crash::CrashPoint;
use postvorta_store::fs::Disk;
use postvorta_store::journal::{Decision, Entry, Journal, RecordedStep};
use postvorta_store::reconcile::{Report, Resolution, ResolveError, reconcile, resolve};

#[test]
#[ignore = "run by the other tests of this file, in a process of its own"]
fn child() {
    commit_until_stopped();
}

fn start(root: &TempRoot) -> (Journal, Report) {
    reconcile(root.open(disk()).unwrap(), &Disk).unwrap()
}

fn resolution(step: u64) -> Resolution {
    Resolution {
        step,
        command_id: "command-1".into(),
        shown_state: None,
    }
}

fn shown(step: u64) -> Resolution {
    Resolution {
        shown_state: Some("mount reads: tracking off, parked: no".into()),
        ..resolution(step)
    }
}

/// A session whose journal ends with the intent of `step` and nothing after.
fn intent_only(step: Step) -> TempRoot {
    let root = TempRoot::new();
    let journal = Arc::new(root.create(disk()).unwrap());
    wait(
        journal
            .step_intent(Intent {
                step,
                command_id: None,
                cutoff: false,
            })
            .1,
    )
    .unwrap();
    drop(journal);
    root
}

fn resolved(root: &TempRoot) -> Vec<Entry> {
    entries(root)
        .into_iter()
        .filter(|entry| matches!(entry, Entry::OperatorResolved { .. }))
        .collect()
}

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

/// Decides on step 1 in one start, then starts twice more: the decision is
/// replayed, no step is listed and the one record is not added to.
fn decided_and_replayed(root: &TempRoot, command: &RecordedStep) {
    let (journal, mut report) = start(root);
    assert_eq!(report.unknown_steps.len(), 1);
    assert_eq!(&report.unknown_steps[0], &(1, command.clone()));
    let on_disk = frame_files(root);
    resolve(&journal, &mut report, resolution(1)).unwrap();
    assert_eq!(report.unknown_steps, []);
    drop(journal);

    for _ in 0..2 {
        let (_, report) = start(root);
        assert_eq!(report.unknown_steps, []);
        assert_eq!(report.problems, []);
    }
    assert_eq!(
        resolved(root),
        [Entry::OperatorResolved {
            step: 1,
            decision: Decision::Reissue,
            command_id: "command-1".into(),
        }]
    );
    // Only the journal changed: no frame file was touched.
    assert_eq!(frame_files(root), on_disk);
}

#[test]
fn an_exposure_stopped_after_its_intent_is_resolved_and_stays_so() {
    let root = stopped_at(CrashPoint::AfterExposureIntent);
    let command = start(&root).1.unknown_steps[0].1.clone();
    assert!(matches!(command, RecordedStep::Exposure { .. }));
    decided_and_replayed(&root, &command);
}

#[test]
fn a_filter_move_stopped_after_its_intent_is_resolved_and_stays_so() {
    let root = stopped_at(CrashPoint::AfterFilterIntent);
    decided_and_replayed(&root, &RecordedStep::Filter { slot: 2 });
}

#[test]
fn the_decision_is_a_version_1_line() {
    let root = intent_only(Step::Filter { slot: 2 });
    let (journal, mut report) = start(&root);
    resolve(&journal, &mut report, resolution(1)).unwrap();
    drop(journal);
    let text = String::from_utf8(root.bytes()).unwrap();
    let line = text
        .lines()
        .find(|line| line.contains("operator_resolved"))
        .unwrap();
    assert!(line.contains("\"v\":1,"), "{line}");
    assert!(line.contains("\"decision\":\"reissue\""), "{line}");
}

fn others() -> Vec<Step> {
    vec![
        Step::Goto { target: target() },
        Step::Flip { target: target() },
        Step::TrackingOn,
        Step::TrackingOff,
        Step::Stop,
        Step::Connect(DeviceRole::Mount),
        Step::Disconnect(ImagingRole::Camera),
        Step::Disconnect(ImagingRole::FilterWheel),
        Step::Cooler(CoolerSetting::Off),
        Step::Cooler(CoolerSetting::TargetCelsius(-10.0)),
        Step::Guide {
            settle: match dither() {
                Step::Dither { settle, .. } => settle,
                _ => unreachable!(),
            },
            recalibrate: false,
        },
        Step::GuideStop,
        dither(),
    ]
}

#[test]
fn a_step_that_moves_something_is_refused_without_the_state_shown_and_nothing_is_recorded() {
    for step in others() {
        let root = intent_only(step);
        let (journal, mut report) = start(&root);
        for state in [None, Some(String::new()), Some("  ".to_string())] {
            let one = Resolution {
                shown_state: state,
                ..resolution(1)
            };
            let error = resolve(&journal, &mut report, one).unwrap_err();
            assert!(matches!(error, ResolveError::StateNotShown(_)), "{error}");
        }
        assert_eq!(report.unknown_steps.len(), 1);
        drop(journal);
        assert_eq!(resolved(&root), []);
        // Still unknown on the next start.
        assert_eq!(start(&root).1.unknown_steps.len(), 1);
    }
}

#[test]
fn every_other_step_is_resolved_with_the_state_shown_and_stays_so_over_two_restarts() {
    for step in others() {
        let root = intent_only(step);
        let command = start(&root).1.unknown_steps[0].1.clone();
        let (journal, mut report) = start(&root);
        resolve(&journal, &mut report, shown(1)).unwrap();
        assert_eq!(report.unknown_steps, []);
        drop(journal);
        for _ in 0..2 {
            let (_, report) = start(&root);
            assert_eq!(report.unknown_steps, [], "{command:?}");
            assert_eq!(report.problems, []);
        }
        // One record, a version 1 line; the state shown is not in it.
        assert_eq!(resolved(&root).len(), 1);
        let text = String::from_utf8(root.bytes()).unwrap();
        let line = text
            .lines()
            .find(|l| l.contains("operator_resolved"))
            .unwrap();
        assert!(
            line.contains("\"v\":1,") && !line.contains("tracking off"),
            "{line}"
        );
    }
}

#[test]
fn a_go_to_stopped_after_its_intent_is_resolved_and_replayed_over_two_restarts() {
    let root = stopped_at(CrashPoint::AfterGotoIntent);
    let (journal, mut report) = start(&root);
    assert!(matches!(
        report.unknown_steps[0].1,
        RecordedStep::Goto { .. }
    ));
    resolve(&journal, &mut report, shown(1)).unwrap();
    drop(journal);
    for _ in 0..2 {
        assert_eq!(start(&root).1.unknown_steps, []);
    }
    assert_eq!(resolved(&root).len(), 1);
}

#[test]
fn a_dither_stopped_after_its_intent_is_resolved_and_replayed_over_two_restarts() {
    let root = stopped_at(CrashPoint::AfterDitherIntent);
    let (journal, mut report) = start(&root);
    assert!(matches!(
        report.unknown_steps[0].1,
        RecordedStep::Dither { .. }
    ));
    resolve(&journal, &mut report, shown(1)).unwrap();
    drop(journal);
    for _ in 0..2 {
        assert_eq!(start(&root).1.unknown_steps, []);
    }
    assert_eq!(resolved(&root).len(), 1);
}

#[test]
fn a_decision_that_cannot_be_written_leaves_the_report_and_the_step_as_they_were() {
    for op in [Op::Append, Op::Sync] {
        let root = stopped_at(CrashPoint::AfterFilterIntent);
        let files = Faulty::default();
        let opened = root.open(environment(files.clone())).unwrap();
        let (journal, mut report) = reconcile(opened, &Disk).unwrap();
        let unknown = report.unknown_steps.clone();
        assert_eq!(unknown, [(1, RecordedStep::Filter { slot: 2 })]);

        files.fail(op, 0);
        let error = resolve(&journal, &mut report, resolution(1)).unwrap_err();
        assert!(matches!(error, ResolveError::Journal(_)), "{op:?}: {error}");
        assert_eq!(files.unused_faults(), 0, "{op:?}");
        assert_eq!(report.unknown_steps, unknown, "{op:?}");
        drop(journal);

        assert_eq!(resolved(&root), [], "{op:?}");
        assert_eq!(start(&root).1.unknown_steps, unknown, "{op:?}");
    }
}

#[test]
fn a_step_that_is_not_unknown_or_not_there_is_refused() {
    let root = TempRoot::new();
    let journal = Arc::new(root.create(disk()).unwrap());
    let (done, written) = journal.step_intent(Intent {
        step: Step::Filter { slot: 1 },
        command_id: None,
        cutoff: false,
    });
    wait(written).unwrap();
    wait(journal.step_outcome(done, StepResult::Done, "slot 1")).unwrap();
    drop(journal);

    let (journal, mut report) = start(&root);
    for step in [1, 2] {
        assert_eq!(
            resolve(&journal, &mut report, resolution(step)),
            Err(ResolveError::NoSuchStep)
        );
    }
    drop(journal);
    assert_eq!(resolved(&root), []);
}

#[test]
fn a_resolved_step_cannot_be_resolved_again() {
    let root = intent_only(Step::Filter { slot: 2 });
    let (journal, mut report) = start(&root);
    resolve(&journal, &mut report, resolution(1)).unwrap();
    assert_eq!(
        resolve(&journal, &mut report, resolution(1)),
        Err(ResolveError::NoSuchStep)
    );
    drop(journal);
    let (journal, mut report) = start(&root);
    assert_eq!(
        resolve(&journal, &mut report, resolution(1)),
        Err(ResolveError::NoSuchStep)
    );
    drop(journal);
    assert_eq!(resolved(&root).len(), 1);
}

#[test]
fn a_decision_that_is_not_not_done_leaves_a_filter_move_unknown() {
    // Nothing writes these; a journal that has one does not count it, because
    // a step is not assumed done.
    for decision in [Decision::Done, Decision::Stop] {
        let root = intent_only(Step::Filter { slot: 2 });
        let (journal, _) = start(&root);
        wait(journal.append(Entry::OperatorResolved {
            step: 1,
            decision,
            command_id: "command-1".into(),
        }))
        .unwrap();
        drop(journal);
        assert_eq!(start(&root).1.unknown_steps.len(), 1, "{decision:?}");
    }
}

#[test]
fn deciding_reaches_the_journal_only() {
    // `resolve` takes the journal and the report: no device handle, so no
    // command to the mount or any device. What it writes is one record.
    let root = intent_only(Step::Filter { slot: 2 });
    let (journal, _) = start(&root);
    drop(journal);
    let before = entries(&root).len();
    let (journal, mut report) = start(&root);
    resolve(&journal, &mut report, resolution(1)).unwrap();
    drop(journal);
    // The new start's `run_started` and the one decision.
    assert_eq!(entries(&root).len(), before + 2);
}
