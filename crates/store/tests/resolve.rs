//! The operator's decision on a step whose outcome is unknown
//! (docs/06-session-journal.md, "Resolving an unknown step"). The exposure
//! case starts from a core stopped after the exposure's intent; the filter
//! case from an intent written by hand, since nothing in the store stops there.

mod common;

use std::fs;
use std::sync::Arc;

use common::delivery::*;
use common::stop::*;
use common::*;
use postvorta_model::{Intent, IntentJournal, Step, StepResult};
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
    let root = intent_only(Step::Filter { slot: 2 });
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

#[test]
fn only_a_filter_move_or_an_exposure_is_resolved_and_nothing_else_is_recorded() {
    for step in [
        Step::Goto { target: target() },
        Step::Flip { target: target() },
        Step::TrackingOn,
        Step::TrackingOff,
        Step::Stop,
        dither(),
    ] {
        let root = intent_only(step);
        let (journal, mut report) = start(&root);
        let error = resolve(&journal, &mut report, resolution(1)).unwrap_err();
        assert!(matches!(error, ResolveError::NotResolvable(_)), "{error}");
        assert_eq!(report.unknown_steps.len(), 1);
        drop(journal);
        assert_eq!(resolved(&root), []);
        // Still unknown on the next start.
        assert_eq!(start(&root).1.unknown_steps.len(), 1);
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
    // a filter move is not assumed done.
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
