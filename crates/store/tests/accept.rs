//! The operator's acceptance of a finding of the second table of
//! docs/06-session-journal.md, "Accepting a finding". Each case starts from a
//! core stopped at a named point, with a second frame's commit waiting; the
//! damage that makes the finding is done by hand.

mod common;

use std::env;
use std::fs;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use common::delivery::*;
use common::stop::*;
use common::*;
use postvorta_store::DataLock;
use postvorta_store::commit::Frames;
use postvorta_store::crash::{self, CrashPoint};
use postvorta_store::fs::Disk;
use postvorta_store::journal::{Entry, Finding, FindingDecision, Journal};
use postvorta_store::reconcile::{
    AcceptError, Acceptance, Accepted, Problem, Report, Status, accept, reconcile,
};

use FindingDecision::{FrameGone, NotTheFrame};

const ACCEPT_ROOT: &str = "POSTVORTA_TEST_ACCEPT_ROOT";
const ACCEPT_POINT: &str = "POSTVORTA_TEST_ACCEPT_POINT";

#[test]
#[ignore = "run by the other tests of this file, in a process of its own"]
fn child() {
    commit_until_stopped();
}

fn start(root: &TempRoot) -> (Journal, Report) {
    reconcile(root.open(disk()).unwrap(), &Disk).unwrap()
}

fn reconciled(root: &TempRoot) -> Report {
    start(root).1
}

/// Reconciles twice; the second run must say and leave the same.
fn reconciled_twice(root: &TempRoot) -> Report {
    let first = reconciled(root);
    let recorded = entries(root);
    let on_disk = frame_files(root);
    assert_eq!(reconciled(root), first);
    assert_eq!(entries(root)[recorded.len()..], [Entry::RunStarted {}]);
    assert_eq!(frame_files(root), on_disk);
    first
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

fn acceptance(finding: Finding, decision: FindingDecision) -> Acceptance {
    Acceptance {
        frame: frame(1),
        attempt: 1,
        finding,
        decision,
        command_id: "command-1".into(),
    }
}

/// A start of the core, in which the operator makes one decision.
fn decide(root: &TempRoot, finding: Finding, decision: FindingDecision) {
    let (journal, mut report) = start(root);
    accept(&journal, &mut report, acceptance(finding, decision)).unwrap();
}

/// Commits `attempt` at frame `number` with a rename that fails, which leaves
/// a verified `.part` and its `commit_intent`: a commit that waits.
fn leave_waiting(root: &TempRoot, number: u32, attempt: u32) {
    let opened = root.open(disk()).unwrap();
    let faulty = Faulty::default();
    faulty.fail(Op::Rename, 0);
    let frames = Frames::new(Arc::new(opened.journal), Box::new(faulty));
    commit(&frames, number, attempt).unwrap_err();
}

fn commit_again(root: &TempRoot, attempt: u32) {
    let (journal, report) = start(root);
    assert!(!report.must_stop(), "{report:?}");
    commit(&Frames::new(Arc::new(journal), Box::new(Disk)), 1, attempt).unwrap();
}

#[derive(Clone, Copy, Debug)]
enum Damaged {
    SavedRemoved,
    SavedChanged,
    Lost,
    Unexplained,
}

const ALL: [Damaged; 4] = [
    Damaged::SavedRemoved,
    Damaged::SavedChanged,
    Damaged::Lost,
    Damaged::Unexplained,
];

impl Damaged {
    /// A session with this finding about frame 1 and frame 2's commit waiting.
    fn root(self) -> TempRoot {
        let root = stopped_at(match self {
            Self::SavedRemoved | Self::SavedChanged => CrashPoint::AfterSaved,
            Self::Lost => CrashPoint::AfterCommitIntent,
            Self::Unexplained => CrashPoint::AfterRename,
        });
        leave_waiting(&root, 2, 1);
        let at = |path: String| root.directory().join(path);
        match self {
            Self::SavedRemoved => fs::remove_file(at(saved(1))).unwrap(),
            Self::SavedChanged | Self::Unexplained => fs::write(at(saved(1)), b"other").unwrap(),
            Self::Lost => fs::remove_file(at(part(1, 1))).unwrap(),
        }
        root
    }

    fn answer(self) -> (Finding, FindingDecision) {
        match self {
            Self::SavedRemoved => (Finding::SavedMissingOrChanged, FrameGone),
            Self::SavedChanged => (Finding::SavedMissingOrChanged, NotTheFrame),
            Self::Lost => (Finding::LostAfterValidation, FrameGone),
            Self::Unexplained => (Finding::UnexplainedFile, NotTheFrame),
        }
    }

    fn problem(self) -> Problem {
        let (frame, attempt) = (frame(1), 1);
        match self {
            Self::SavedRemoved | Self::SavedChanged => Problem::SavedMissingOrChanged {
                frame,
                attempt,
                path: Some(saved(1)),
                changed: matches!(self, Self::SavedChanged),
            },
            Self::Lost => Problem::LostAfterValidation { frame, attempt },
            Self::Unexplained => Problem::UnexplainedFile {
                path: saved(1),
                attempt: Some((frame, attempt)),
                verified_part: None,
            },
        }
    }

    fn accepted(self) -> Accepted {
        Accepted {
            problem: self.problem(),
            decision: self.answer().1,
            superseded: false,
        }
    }

    /// As listed once a later attempt has a `commit_intent`.
    fn superseded(self) -> Accepted {
        Accepted {
            superseded: true,
            ..self.accepted()
        }
    }
}

/// The finding stops the session and frame 2's commit waits.
fn assert_open(case: Damaged, report: &Report) {
    assert!(report.must_stop(), "{case:?}");
    assert_eq!(report.problems, [case.problem()], "{case:?}");
    assert_eq!(report.accepted, [], "{case:?}");
    assert_eq!(report.frames.len(), 1, "{case:?}: {report:?}");
    assert_eq!(
        report.frames[0].status,
        Status::Waiting { path: part(2, 1) },
        "{case:?}"
    );
}

/// The finding is listed as accepted and frame 2 is saved.
fn assert_settled(case: Damaged, report: &Report) {
    assert!(!report.must_stop(), "{case:?}: {report:?}");
    assert_eq!(report.problems, [], "{case:?}");
    assert_eq!(report.accepted, [case.accepted()], "{case:?}");
    assert_eq!(report.frames.len(), 1, "{case:?}: {report:?}");
    assert_eq!(
        report.frames[0].status,
        Status::Saved {
            path: saved(2),
            recovered: true
        },
        "{case:?}"
    );
}

fn check_the_finding(case: Damaged, told: &str) {
    let root = case.root();
    assert_open(case, &reconciled_twice(&root));
    let before = frame_files(&root);

    let (journal, mut report) = start(&root);
    let (finding, decision) = case.answer();
    accept(&journal, &mut report, acceptance(finding, decision)).unwrap();
    // The report in hand lists it, and still waits for the commit.
    assert_eq!(report.problems, []);
    assert_eq!(report.accepted, [case.accepted()]);
    assert!(report.must_stop());
    drop(journal);
    // The decision itself changes no file.
    assert_eq!(frame_files(&root), before);
    assert_eq!(
        entries(&root).last().unwrap(),
        &Entry::FindingAccepted {
            frame: frame(1),
            attempt: 1,
            finding,
            decision,
            command_id: "command-1".into(),
        }
    );

    let settled = reconciled(&root);
    assert_settled(case, &settled);
    assert_eq!(settled.accepted[0].to_string(), told);
    // Only frame 2's file was renamed; none was removed or rewritten.
    let mut renamed: Vec<_> = before
        .into_iter()
        .map(|(name, bytes)| match name == part(2, 1) {
            true => (saved(2), bytes),
            false => (name, bytes),
        })
        .collect();
    renamed.sort();
    assert_eq!(frame_files(&root), renamed);

    // The same again, and again.
    let again = reconciled_twice(&root);
    assert_eq!(again.accepted, settled.accepted);
    assert_eq!(again.problems, []);
    assert!(!again.must_stop());
}

#[test]
fn a_removed_saved_frame_is_accepted_as_gone() {
    check_the_finding(
        Damaged::SavedRemoved,
        &format!(
            "A saved frame is missing or changed. ({}, {}) Accepted: this frame is gone.",
            frame(1),
            saved(1)
        ),
    );
}

#[test]
fn a_changed_saved_frame_is_accepted_as_not_the_frame() {
    check_the_finding(
        Damaged::SavedChanged,
        &format!(
            "A saved frame is missing or changed. ({}, {}) Accepted: this file is not the frame.",
            frame(1),
            saved(1)
        ),
    );
}

#[test]
fn a_lost_frame_is_accepted_as_gone() {
    check_the_finding(
        Damaged::Lost,
        &format!(
            "Frame lost after validation. ({}) Accepted: this frame is gone.",
            frame(1)
        ),
    );
}

#[test]
fn a_final_file_that_differs_is_accepted_as_not_the_frame() {
    check_the_finding(
        Damaged::Unexplained,
        &format!(
            "Unexplained file. ({}) Accepted: this file is not the frame.",
            saved(1)
        ),
    );
}

fn assert_refused(journal: &Journal, report: &mut Report, root: &TempRoot, wrong: Acceptance) {
    let (bytes, before) = (root.bytes(), report.clone());
    assert_eq!(
        accept(journal, report, wrong.clone()),
        Err(AcceptError::NoSuchFinding),
        "{wrong:?}"
    );
    assert_eq!(root.bytes(), bytes, "{wrong:?}");
    assert_eq!(*report, before, "{wrong:?}");
}

#[test]
fn a_decision_for_a_finding_that_does_not_exist_is_refused() {
    for case in ALL {
        let root = case.root();
        let (journal, mut report) = start(&root);
        let (finding, decision) = case.answer();
        let right = acceptance(finding, decision);
        let other_decision = match decision {
            FrameGone => NotTheFrame,
            NotTheFrame => FrameGone,
        };
        let other_finding = match finding {
            Finding::SavedMissingOrChanged => Finding::LostAfterValidation,
            _ => Finding::SavedMissingOrChanged,
        };
        for wrong in [
            Acceptance {
                frame: frame(2),
                ..right.clone()
            },
            Acceptance {
                attempt: 2,
                ..right.clone()
            },
            Acceptance {
                finding: other_finding,
                ..right.clone()
            },
            Acceptance {
                decision: other_decision,
                ..right.clone()
            },
        ] {
            assert_refused(&journal, &mut report, &root, wrong);
        }
        // A finding is answered once, in this run and after it.
        accept(&journal, &mut report, right.clone()).unwrap();
        assert_refused(&journal, &mut report, &root, right.clone());
        drop(journal);
        let (journal, mut report) = start(&root);
        assert_refused(&journal, &mut report, &root, right);
    }
}

#[test]
fn a_session_with_no_finding_takes_no_decision() {
    let root = stopped_at(CrashPoint::AfterSaved);
    let (journal, mut report) = start(&root);
    for case in ALL {
        let (finding, decision) = case.answer();
        assert_refused(&journal, &mut report, &root, acceptance(finding, decision));
    }
}

// No `commit_intent` names it, so it is no frame's.
#[test]
fn a_file_of_no_frame_takes_no_decision() {
    let root = stopped_at(CrashPoint::AfterSaved);
    fs::write(root.directory().join("stray.fits"), b"invented").unwrap();
    let (journal, mut report) = start(&root);
    assert_eq!(report.problems[0].answer(), None);
    for case in ALL {
        let (finding, decision) = case.answer();
        assert_refused(&journal, &mut report, &root, acceptance(finding, decision));
    }
}

#[test]
fn another_open_finding_still_stops() {
    let root = Damaged::SavedRemoved.root();
    fs::write(root.directory().join("stray.fits"), b"invented").unwrap();
    decide(&root, Finding::SavedMissingOrChanged, FrameGone);
    let report = reconciled_twice(&root);
    assert!(report.must_stop());
    assert_eq!(report.accepted, [Damaged::SavedRemoved.accepted()]);
    assert_eq!(report.problems.len(), 1);
    assert_eq!(
        report.frames[0].status,
        Status::Waiting { path: part(2, 1) }
    );
}

#[test]
fn a_decision_whose_record_fails_is_not_taken() {
    let root = Damaged::Lost.root();
    let faulty = Faulty::default();
    let opened = root.open(environment(faulty.clone())).unwrap();
    let (journal, mut report) = reconcile(opened, &Disk).unwrap();
    let before = report.clone();
    faulty.fail(Op::Sync, 0);
    let error = accept(
        &journal,
        &mut report,
        acceptance(Finding::LostAfterValidation, FrameGone),
    );
    assert!(matches!(error, Err(AcceptError::Journal(_))), "{error:?}");
    assert_eq!(report, before);
    drop(journal);
    assert_open(Damaged::Lost, &reconciled(&root));
}

#[test]
#[ignore = "run by the other tests of this file, in a process of its own"]
fn accept_child() {
    let (Some(root), Ok(point)) = (env::var_os(ACCEPT_ROOT), env::var(ACCEPT_POINT)) else {
        return;
    };
    let (finding, decision) = Damaged::Lost.answer();
    let lock = DataLock::acquire(&PathBuf::from(root)).unwrap();
    let opened = Journal::open(lock, disk(), session(), "run-3".into()).unwrap();
    let (journal, mut report) = reconcile(opened, &Disk).unwrap();
    crash::arm(match point.as_str() {
        "before" => CrashPoint::BeforeAcceptance,
        _ => CrashPoint::AfterAcceptance,
    });
    accept(&journal, &mut report, acceptance(finding, decision)).unwrap();
}

#[test]
fn a_stop_on_each_side_of_the_decision_record() {
    for point in ["before", "after"] {
        let root = Damaged::Lost.root();
        let output = Command::new(env::current_exe().unwrap())
            .args(["accept_child", "--exact", "--ignored", "--test-threads=1"])
            .env(ACCEPT_ROOT, root.path())
            .env(ACCEPT_POINT, point)
            .output()
            .unwrap();
        assert_eq!(
            output.status.signal(),
            Some(SIGABRT),
            "{point}: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        let report = reconciled(&root);
        if point == "before" {
            assert_open(Damaged::Lost, &report);
        } else {
            assert_settled(Damaged::Lost, &report);
        }
    }
}

// "Gone" says there is no file, and "not the frame" that there is one.
#[test]
fn a_decision_holds_only_while_the_files_are_as_it_said() {
    let case = Damaged::SavedRemoved;
    let root = case.root();
    decide(&root, Finding::SavedMissingOrChanged, FrameGone);
    assert_settled(case, &reconciled(&root));

    fs::write(root.directory().join(saved(1)), b"other").unwrap();
    let report = reconciled_twice(&root);
    assert_eq!(report.problems, [Damaged::SavedChanged.problem()]);
    assert_eq!(report.accepted, []);
    decide(&root, Finding::SavedMissingOrChanged, NotTheFrame);
    let report = reconciled_twice(&root);
    assert_eq!(report.problems, []);
    assert_eq!(report.accepted, [Damaged::SavedChanged.accepted()]);

    // The earlier decision holds once the other file is taken away.
    fs::remove_file(root.directory().join(saved(1))).unwrap();
    assert_eq!(reconciled_twice(&root).accepted, [case.accepted()]);
}

#[test]
fn a_lost_file_that_is_back_is_saved_after_all() {
    let root = stopped_at(CrashPoint::AfterCommitIntent);
    let path = root.directory().join(part(1, 1));
    let bytes = fs::read(&path).unwrap();
    fs::remove_file(&path).unwrap();
    decide(&root, Finding::LostAfterValidation, FrameGone);
    fs::write(&path, &bytes).unwrap();
    let report = reconciled_twice(&root);
    assert_eq!(report.accepted, []);
    assert_eq!(
        report.frames[0].status,
        Status::Saved {
            path: saved(1),
            recovered: true
        }
    );
    assert_eq!(frame_files(&root), [(saved(1), bytes)]);

    // The decision came before that commit, and does not outlast it.
    fs::remove_file(root.directory().join(saved(1))).unwrap();
    let report = reconciled(&root);
    assert!(matches!(
        report.problems[..],
        [Problem::SavedMissingOrChanged { changed: false, .. }]
    ));
}

// The attempt's own `.part` is verified, and another file has its name.
#[test]
fn a_verified_part_beside_another_file_is_saved_once_that_file_is_moved() {
    let root = stopped_at(CrashPoint::AfterCommitIntent);
    let bytes = fs::read(root.directory().join(part(1, 1))).unwrap();
    fs::write(root.directory().join(saved(1)), b"other").unwrap();
    decide(&root, Finding::UnexplainedFile, NotTheFrame);
    let report = reconciled_twice(&root);
    assert!(!report.must_stop());
    let mut expected = Damaged::Unexplained.accepted();
    if let Problem::UnexplainedFile { verified_part, .. } = &mut expected.problem {
        *verified_part = Some(part(1, 1));
    }
    assert_eq!(report.accepted, [expected]);
    assert_eq!(report.frames, []);
    assert_eq!(
        frame_files(&root),
        [(part(1, 1), bytes.clone()), (saved(1), b"other".to_vec())]
    );

    fs::remove_file(root.directory().join(saved(1))).unwrap();
    let report = reconciled_twice(&root);
    assert_eq!(report.problems, []);
    assert_eq!(report.accepted, []);
    assert_eq!(frame_files(&root), [(saved(1), bytes)]);
}

// A later attempt takes the final name; the accepted one keeps its listing,
// and the new file is not judged against it.
#[test]
fn a_frame_taken_again_after_a_decision() {
    for case in [Damaged::SavedRemoved, Damaged::Lost] {
        let root = case.root();
        decide(&root, case.answer().0, case.answer().1);
        commit_again(&root, 2);
        let report = reconciled_twice(&root);
        assert_eq!(report.problems, [], "{case:?}");
        assert_eq!(report.accepted, [case.superseded()], "{case:?}");
        assert_eq!(
            report.frames[0].status,
            Status::Saved {
                path: saved(1),
                recovered: false
            }
        );
    }
}

#[test]
fn a_retake_that_waits_is_finished() {
    for case in [Damaged::SavedRemoved, Damaged::Lost] {
        let root = case.root();
        decide(&root, case.answer().0, case.answer().1);
        reconciled(&root);
        leave_waiting(&root, 1, 2);
        let report = reconciled_twice(&root);
        assert_eq!(report.problems, [], "{case:?}");
        assert_eq!(report.accepted, [case.superseded()], "{case:?}");
        assert_eq!(
            report.frames[0].status,
            Status::Saved {
                path: saved(1),
                recovered: true
            }
        );
    }
}

// The file that is not the frame stays, so a retake cannot take its name: the
// retake is a finding of its own, answered on its own.
#[test]
fn a_retake_blocked_by_the_other_file_is_its_own_finding() {
    let case = Damaged::SavedChanged;
    let root = case.root();
    decide(&root, case.answer().0, case.answer().1);
    reconciled(&root);
    leave_waiting(&root, 1, 2);
    let report = reconciled_twice(&root);
    assert_eq!(report.accepted, [case.superseded()]);
    assert_eq!(
        report.problems,
        [Problem::UnexplainedFile {
            path: saved(1),
            attempt: Some((frame(1), 2)),
            verified_part: Some(part(1, 2))
        }]
    );
    assert_eq!(fs::read(root.directory().join(saved(1))).unwrap(), b"other");

    fs::remove_file(root.directory().join(saved(1))).unwrap();
    let report = reconciled_twice(&root);
    assert_eq!(report.problems, []);
    assert_eq!(report.accepted, [case.superseded()]);
    assert_eq!(report.frames[0].attempt, 2);
    assert_eq!(
        report.frames[0].status,
        Status::Saved {
            path: saved(1),
            recovered: true
        }
    );
}

// The accepted listing names the `.part` it named when the operator decided,
// also once a later attempt has taken the final name's place in the journal,
// and it promises no recovery from that part.
#[test]
fn an_accepted_listing_keeps_its_verified_part_after_a_retake_is_intended() {
    let root = stopped_at(CrashPoint::AfterCommitIntent);
    fs::write(root.directory().join(saved(1)), b"other").unwrap();
    decide(&root, Finding::UnexplainedFile, NotTheFrame);
    reconciled(&root);
    leave_waiting(&root, 1, 2);
    let report = reconciled_twice(&root);
    let mut expected = Damaged::Unexplained.superseded();
    if let Problem::UnexplainedFile { verified_part, .. } = &mut expected.problem {
        *verified_part = Some(part(1, 1));
    }
    assert_eq!(report.accepted, [expected]);
    let told = report.accepted[0].to_string();
    assert!(told.contains(&part(1, 1)), "{told}");
    assert!(told.contains("later attempt"), "{told}");
    assert!(!told.contains("reconcile saves"), "{told}");
    // Moving the file away saves attempt 2, not attempt 1.
    fs::remove_file(root.directory().join(saved(1))).unwrap();
    let report = reconciled_twice(&root);
    assert_eq!(report.problems, []);
    assert_eq!(report.frames.len(), 1);
    assert_eq!(report.frames[0].attempt, 2);
    assert_eq!(
        report.frames[0].status,
        Status::Saved {
            path: saved(1),
            recovered: true
        }
    );
}
