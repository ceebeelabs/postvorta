//! A process that is asked to quit waits for the frame commits and the steps
//! under way, for a bound, and records what did not finish as unknown.

mod common;

use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant};

use common::delivery::*;
use common::*;
use postvorta_model::{Intent, IntentJournal, Step, StepResult};
use postvorta_store::commit::Frames;
use postvorta_store::journal::{Entry, Environment, Left, RecordedResult, Writers};

const BOUND: Duration = Duration::from_secs(20);

fn journal_with(root: &TempRoot, writers: &Writers) -> postvorta_store::journal::Journal {
    let environment = Environment {
        writers: writers.clone(),
        ..disk()
    };
    root.create(environment).unwrap()
}

fn intent(cutoff: bool) -> Intent {
    Intent {
        step: Step::Stop,
        command_id: None,
        cutoff,
    }
}

/// The outcomes recorded, as the step and what they say.
fn outcomes(root: &TempRoot) -> Vec<(u64, RecordedResult, String)> {
    entries(root)
        .into_iter()
        .filter_map(|entry| match entry {
            Entry::StepOutcome {
                step,
                outcome,
                reported,
            } => Some((step, outcome, reported)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_commit_between_its_temporary_file_and_its_rename_is_waited_for() {
    let root = TempRoot::new();
    let writers = Writers::default();
    let files = Faulty::default();
    let journal = Arc::new(journal_with(&root, &writers));
    let frames = Frames::new(journal.clone(), Box::new(files.clone()));
    let (started, release) = files.stall_frame_sync();
    let (mut sink, result) = receive(&frames, 1, 1);
    let delivering = thread::spawn(move || deliver(&mut sink, &delivery(), 1000));
    // The temporary file is written and its sync has begun.
    started.recv().unwrap();

    let quitting = {
        let writers = writers.clone();
        thread::spawn(move || {
            let from = Instant::now();
            (writers.quit(BOUND), from.elapsed())
        })
    };
    thread::sleep(Duration::from_millis(300));
    assert!(!quitting.is_finished(), "quit did not wait for the commit");
    release.send(()).unwrap();
    let (left, took) = quitting.join().unwrap();
    assert_eq!(left, Left::default());
    assert!(
        took >= Duration::from_millis(300) && took < BOUND,
        "{took:?}"
    );
    delivering.join().unwrap().unwrap();
    assert!(result.wait().is_ok());
    assert_eq!(writers.wait(BOUND), 0);
    drop((frames, journal));

    assert!(root.directory().join(saved(1)).is_file());
    assert_eq!(
        kinds(&entries(&root)),
        ["commit_intent", "frame_saved"],
        "the frame is saved and journaled"
    );
}

#[test]
fn a_commit_that_does_not_finish_within_the_bound_is_left_to_restart() {
    let root = TempRoot::new();
    let writers = Writers::default();
    let files = Faulty::default();
    let journal = Arc::new(journal_with(&root, &writers));
    let frames = Frames::new(journal.clone(), Box::new(files.clone()));
    let (started, release) = files.stall_frame_sync();
    let (mut sink, _result) = receive(&frames, 1, 1);
    let delivering = thread::spawn(move || deliver(&mut sink, &delivery(), 1000));
    started.recv().unwrap();

    let from = Instant::now();
    let left = writers.quit(Duration::from_millis(300));
    let took = from.elapsed();
    assert_eq!(
        left,
        Left {
            commits: 1,
            steps: 0
        }
    );
    assert!(
        took >= Duration::from_millis(300) && took < BOUND,
        "{took:?}"
    );
    release.send(()).unwrap();
    delivering.join().unwrap().unwrap();
}

#[test]
fn a_step_that_reports_while_quit_waits_has_its_outcome_journaled() {
    let root = TempRoot::new();
    let writers = Writers::default();
    let journal = Arc::new(journal_with(&root, &writers));
    let (step, written) = journal.step_intent(intent(false));
    wait(written).unwrap();
    let reporting = {
        let journal = journal.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            wait(journal.step_outcome(step, StepResult::Done, "done")).unwrap();
        })
    };
    let left = writers.quit(BOUND);
    assert_eq!(left, Left::default());
    reporting.join().unwrap();
    assert_eq!(writers.wait(BOUND), 0);
    drop(journal);
    assert_eq!(
        outcomes(&root),
        [(step.0, RecordedResult::Done, "done".to_owned())]
    );
}

#[test]
fn a_step_with_no_outcome_after_the_bound_is_journaled_as_unknown_once() {
    let root = TempRoot::new();
    let writers = Writers::default();
    let journal = Arc::new(journal_with(&root, &writers));
    let (step, written) = journal.step_intent(intent(false));
    wait(written).unwrap();
    let (done, written) = journal.step_intent(intent(false));
    wait(written).unwrap();
    wait(journal.step_outcome(done, StepResult::Done, "done")).unwrap();

    let from = Instant::now();
    let left = writers.quit(Duration::from_millis(300));
    assert!(from.elapsed() >= Duration::from_millis(300));
    assert_eq!(
        left,
        Left {
            commits: 0,
            steps: 1
        }
    );
    // The report that comes too late is refused: the journal says one thing.
    assert!(wait(journal.step_outcome(step, StepResult::Done, "late")).is_err());
    assert_eq!(writers.wait(BOUND), 0);
    drop(journal);
    let recorded = outcomes(&root);
    assert_eq!(recorded.len(), 2, "{recorded:?}");
    assert_eq!(recorded[0].0, done.0);
    assert_eq!(
        (recorded[1].0, recorded[1].1),
        (step.0, RecordedResult::Unknown)
    );
}

#[test]
fn nothing_under_way_is_not_waited_for() {
    let root = TempRoot::new();
    let writers = Writers::default();
    let journal = journal_with(&root, &writers);
    let (step, written) = journal.step_intent(intent(false));
    wait(written).unwrap();
    wait(journal.step_outcome(step, StepResult::Done, "done")).unwrap();
    let from = Instant::now();
    assert_eq!(writers.quit(BOUND), Left::default());
    assert!(from.elapsed() < Duration::from_secs(2));
}

#[test]
fn once_it_quits_no_new_step_is_taken_but_the_cutoff_is() {
    let root = TempRoot::new();
    let writers = Writers::default();
    let journal = journal_with(&root, &writers);
    // Before the signal, a step is taken.
    wait(journal.step_intent(intent(false)).1).unwrap();
    writers.quit(Duration::from_millis(50));

    let (_, refused) = journal.step_intent(intent(false));
    let error = wait(refused).unwrap_err();
    assert!(error.0.contains("quitting"), "{error}");
    // The tracking cutoff's intent is still recorded (ADR 0024).
    wait(journal.step_intent(intent(true)).1).unwrap();
    assert_eq!(writers.wait(BOUND), 0);
    drop(journal);
    let intents = entries(&root)
        .iter()
        .filter(|entry| matches!(entry, Entry::StepIntent { .. }))
        .count();
    assert_eq!(intents, 2, "the refused step left no record");
}

#[test]
fn an_intent_that_syncs_after_the_bound_does_not_authorize_its_command() {
    let root = TempRoot::new();
    let writers = Writers::default();
    let files = Faulty::default();
    let environment = Environment {
        writers: writers.clone(),
        ..environment(files.clone())
    };
    let journal = root.create(environment).unwrap();
    let (started, release) = files.stall_sync();
    let (step, written) = journal.step_intent(intent(false));
    started.recv().unwrap();

    // The bound runs out with the intent unsynced: the step is given up.
    let left = writers.quit(Duration::from_millis(200));
    assert_eq!(
        left,
        Left {
            commits: 0,
            steps: 1
        }
    );
    release.send(()).unwrap();
    // The sync succeeded, and the answer is still a refusal: nothing is sent.
    let error = wait(written).unwrap_err();
    assert!(error.0.contains("unknown"), "{error}");
    assert_eq!(writers.wait(BOUND), 0);
    drop(journal);
    let recorded = outcomes(&root);
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    assert_eq!(
        (recorded[0].0, recorded[0].1),
        (step.0, RecordedResult::Unknown)
    );
}

/// Whenever quit finds nothing under way and nothing unwritten, the outcome
/// of a step reporting at that moment is on disk, not still to be submitted.
#[test]
fn a_step_reporting_as_quit_looks_is_never_lost_between_the_two_waits() {
    for round in 0..60 {
        let root = TempRoot::new();
        let writers = Writers::default();
        let journal = Arc::new(journal_with(&root, &writers));
        let (step, written) = journal.step_intent(intent(false));
        wait(written).unwrap();
        let barrier = Arc::new(Barrier::new(2));
        let reporting = {
            let (journal, barrier) = (journal.clone(), barrier.clone());
            thread::spawn(move || {
                barrier.wait();
                wait(journal.step_outcome(step, StepResult::Done, "done"))
            })
        };
        barrier.wait();
        let left = writers.quit(Duration::ZERO);
        let unwritten = writers.wait(Duration::ZERO);
        let on_disk = String::from_utf8(root.bytes()).unwrap();
        let reported = reporting.join().unwrap();
        if left.none() && unwritten == 0 {
            // The process could end now: the outcome must be in the file.
            assert!(
                on_disk.contains("\"step_outcome\""),
                "round {round}: nothing under way, nothing unwritten, no outcome"
            );
        }
        // One outcome in the end, whoever made it.
        assert_eq!(writers.wait(BOUND), 0);
        drop(journal);
        let recorded = outcomes(&root);
        assert_eq!(
            recorded.len(),
            1,
            "round {round}: {recorded:?} {reported:?}"
        );
    }
}

/// An intent either is refused or is recorded and then has an outcome: no
/// step slips in after quit has scanned and is left to run unrecorded.
#[test]
fn an_intent_admitted_as_quit_scans_is_always_given_an_outcome() {
    for round in 0..60 {
        let root = TempRoot::new();
        let writers = Writers::default();
        let journal = Arc::new(journal_with(&root, &writers));
        let barrier = Arc::new(Barrier::new(2));
        let admitting = {
            let (journal, barrier) = (journal.clone(), barrier.clone());
            thread::spawn(move || {
                barrier.wait();
                // Waited for here: the answer borrows the journal.
                wait(journal.step_intent(intent(false)).1)
            })
        };
        barrier.wait();
        writers.quit(Duration::ZERO);
        let _ = admitting.join().unwrap();
        assert_eq!(writers.wait(BOUND), 0);
        drop(journal);
        let all = entries(&root);
        let intents = all
            .iter()
            .filter(|entry| matches!(entry, Entry::StepIntent { .. }))
            .count();
        assert_eq!(outcomes(&root).len(), intents, "round {round}");
    }
}
