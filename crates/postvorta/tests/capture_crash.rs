//! The whole capture path is stopped on each side of the commit, by aborting
//! the process at a named point, and the session is then opened again and
//! captured into (docs/06-session-journal.md, "How tests stop the core on each
//! side of the commit").
//!
//! Each case runs this test program again as the child that captures. The fake
//! server is the parent's, so that it outlives the child. A process kill leaves
//! the operating system's cache intact: nothing here shows safety against a
//! loss of power.

mod rig;

use std::env;
use std::fs;
use std::process::Command;

use postvorta::wiring::capture;
use postvorta_core::CaptureError;
use postvorta_store::DataLock;
use postvorta_store::crash::{self, CrashPoint};
use postvorta_store::fs::Disk;
use postvorta_store::journal::{Environment, Journal, RecordedStep, SessionStart};
use postvorta_store::reconcile::{Resolution, Status, reconcile, resolve};
use postvorta_testkit::indi::{CAMERA, FILTER_WHEEL, FakeIndiServer, State};
use rig::*;
use tokio::time::{Duration, sleep};

const ROOT: &str = "POSTVORTA_TEST_ROOT";
const POINT: &str = "POSTVORTA_TEST_POINT";
const INDI: &str = "POSTVORTA_TEST_INDI";
const TOLD: &str = "POSTVORTA_TEST_TOLD";

const POINTS: [CrashPoint; 12] = [
    CrashPoint::AfterFilterIntent,
    CrashPoint::BeforeExposureIntent,
    CrashPoint::AfterExposureIntent,
    CrashPoint::DuringDownload,
    CrashPoint::AfterFolderCreate,
    CrashPoint::MidTempWrite,
    CrashPoint::AfterTempSync,
    CrashPoint::AfterCommitIntent,
    CrashPoint::AfterRename,
    CrashPoint::AfterDirSync,
    CrashPoint::MidSavedAppend,
    CrashPoint::AfterSaved,
];

/// What the child does: one light frame, with a point armed.
#[test]
#[ignore = "run by the other tests of this file, in a process of its own"]
fn child() {
    let (Ok(root), Ok(point), Ok(indi)) = (env::var(ROOT), env::var(POINT), env::var(INDI)) else {
        return;
    };
    let point = *POINTS.iter().find(|p| format!("{p:?}") == point).unwrap();
    let root = TempRoot::borrowed(root.into());
    runtime(async {
        let spy = Spy::default();
        let session = postvorta::wiring::new_session(
            root.path().to_owned(),
            session_id(),
            "run-1".into(),
            SessionStart {
                plan: Default::default(),
                frames: vec![frame(1)],
            },
            spy.environment(),
            Box::new(spy.clone()),
        )
        .await
        .unwrap();
        let config = config(&root, indi.parse().unwrap());
        let devices = postvorta::wiring::connect_devices(&config, DEADLINES, &session)
            .await
            .unwrap();
        homed(&devices.client).await;
        let mut path = capture(session, devices);
        // What the preview is handed from: it must never run for a frame the
        // core did not finish saving before it was stopped.
        if let Ok(told) = env::var(TOLD) {
            path.on_saved(move |_| fs::write(&told, b"told").unwrap());
        }
        crash::arm(point);
        let _ = path.light(&light(1)).await;
    });
}

/// Runs the child until it aborts at `point`. The last value says whether the
/// preview was handed a saved frame.
fn aborted(point: CrashPoint) -> (FakeIndiServer, TempRoot, bool) {
    let (server, root) = (fake(), TempRoot::new());
    let marks = TempRoot::new();
    let told = marks.path().join("told");
    let output = Command::new(env::current_exe().unwrap())
        .args(["child", "--exact", "--ignored", "--nocapture"])
        .env(ROOT, root.path())
        .env(POINT, format!("{point:?}"))
        .env(INDI, server.address().to_string())
        .env(TOLD, &told)
        .output()
        .unwrap();
    // Aborted, not finished and not failed.
    assert_eq!(output.status.code(), None, "{point:?}: {output:?}");
    let handed = told.exists();
    (server, root, handed)
}

/// Aborts a capture at `point`, then opens the session, checks what reconcile
/// found and asks for the frame again.
fn stopped_at(point: CrashPoint) {
    let (server, root, handed) = aborted(point);

    // Stopped on either side of the commit, no frame was reported as saved,
    // so none was handed to the preview.
    assert!(!handed, "{point:?}");

    use CrashPoint::*;
    let sent = usize::from(!matches!(point, BeforeExposureIntent | AfterExposureIntent));
    assert_eq!(exposures(&server), sent, "{point:?}");
    let whole = matches!(
        point,
        AfterCommitIntent | AfterRename | AfterDirSync | MidSavedAppend | AfterSaved
    );
    // A stop during the download leaves nothing or an incomplete file,
    // depending on how much had arrived.
    let part_left = matches!(point, MidTempWrite | AfterTempSync)
        || (point == DuringDownload && !root.files().is_empty());

    runtime(async {
        let spy = Spy::default();
        let session = reopen(&root, &spy).await.unwrap();
        assert_eq!(session.repaired.is_some(), point == MidSavedAppend);
        let found: Vec<Status> = session
            .report
            .as_ref()
            .unwrap()
            .frames
            .iter()
            .map(|f| f.status.clone())
            .collect();
        let kept = || {
            vec![Status::UnverifiedKept {
                path: part_path(1, 1),
            }]
        };
        let expected = match point {
            BeforeExposureIntent => vec![],
            DuringDownload if part_left => kept(),
            AfterExposureIntent | DuringDownload | AfterFolderCreate => vec![Status::Interrupted],
            MidTempWrite | AfterTempSync => kept(),
            _ => vec![Status::Saved {
                path: saved_path(1),
                recovered: point != AfterSaved,
            }],
        };
        assert_eq!(found, expected, "{point:?}");
        let on_disk = root.files();
        match (whole, part_left) {
            (true, _) => assert_eq!(on_disk, [saved_path(1)], "{point:?}"),
            (_, true) => assert_eq!(on_disk, [part_path(1, 1)], "{point:?}"),
            _ => assert!(on_disk.is_empty(), "{point:?}: {on_disk:?}"),
        }
        let left: Vec<_> = on_disk
            .iter()
            .map(|name| fs::read(root.directory().join(name)).unwrap())
            .collect();

        // The camera finishes what the child started.
        while server
            .property(CAMERA, "CCD_EXPOSURE")
            .is_some_and(|p| p.state == State::Busy)
        {
            sleep(Duration::from_millis(5)).await;
        }
        let devices = devices(&root, &server, &session).await.unwrap();
        until(&devices.client, |s| {
            s.number(CAMERA, "CCD_EXPOSURE", "CCD_EXPOSURE_VALUE")
                .settled()
                .is_some()
        })
        .await;
        let mut path = capture(session, devices);
        let result = path.light(&light(1)).await;
        if whole {
            assert!(
                matches!(&result, Err(CaptureError::Refused(why)) if why.contains("already saved")),
                "{point:?}: {result:?}"
            );
            assert_eq!(exposures(&server), sent, "{point:?}");
        } else {
            let attempt = if point == BeforeExposureIntent { 1 } else { 2 };
            assert_eq!(result.unwrap().attempt, attempt, "{point:?}");
            assert_eq!(exposures(&server), sent + 1, "{point:?}");
        }
        // Nothing that was there has changed.
        for (name, bytes) in on_disk.iter().zip(left) {
            assert_eq!(fs::read(root.directory().join(name)).unwrap(), bytes);
        }
    });
}

/// The filter step comes before the exposure's intent. Its outcome stays
/// unknown: the session stops until the operator has decided on it.
#[test]
fn a_stop_after_the_filters_intent_moves_no_wheel_and_stops_the_session_for_the_operator() {
    let (server, root, handed) = aborted(CrashPoint::AfterFilterIntent);
    assert!(!handed);
    let moves = || {
        let sent = commanded(&server, FILTER_WHEEL);
        sent.iter().filter(|name| *name == "FILTER_SLOT").count()
    };
    assert_eq!(moves(), 0);
    assert!(root.files().is_empty());

    runtime(async {
        let spy = Spy::default();
        let why = match reopen(&root, &spy).await {
            Ok(_) => panic!("the session opened with an unknown filter step"),
            Err(why) => why.to_string(),
        };
        assert!(why.contains("whether the wheel moved"), "{why}");
        assert_eq!(moves(), 0);

        // The operator decides; reconcile alone has sent nothing either.
        drop(root.released());
        let lock = DataLock::acquire(root.path()).unwrap();
        let opened =
            Journal::open(lock, Environment::default(), session_id(), "run-3".into()).unwrap();
        let (journal, mut report) = reconcile(opened, &Disk).unwrap();
        let [(step, command)] = &report.unknown_steps[..] else {
            panic!("{:?}", report.unknown_steps);
        };
        assert_eq!(command, &RecordedStep::Filter { slot: 2 });
        let resolution = Resolution {
            step: *step,
            command_id: "command-1".into(),
            shown_state: None,
        };
        resolve(&journal, &mut report, resolution).unwrap();
        drop(journal);
        assert_eq!(moves(), 0);

        let session = reopen(&root, &spy).await.unwrap();
        let devices = devices(&root, &server, &session).await.unwrap();
        let mut path = capture(session, devices);
        assert_eq!(path.light(&light(1)).await.unwrap().attempt, 1);
        assert_eq!(moves(), 1);
        assert_eq!(exposures(&server), 1);
    });
}

#[test]
fn a_stop_before_the_exposure_is_sent_leaves_no_file() {
    stopped_at(CrashPoint::BeforeExposureIntent);
    stopped_at(CrashPoint::AfterExposureIntent);
}

#[test]
fn a_stop_before_the_commit_saves_nothing() {
    for point in [
        CrashPoint::DuringDownload,
        CrashPoint::AfterFolderCreate,
        CrashPoint::MidTempWrite,
        CrashPoint::AfterTempSync,
    ] {
        stopped_at(point);
    }
}

#[test]
fn a_stop_after_the_commit_intent_ends_with_the_frame_saved() {
    for point in [
        CrashPoint::AfterCommitIntent,
        CrashPoint::AfterRename,
        CrashPoint::AfterDirSync,
        CrashPoint::MidSavedAppend,
        CrashPoint::AfterSaved,
    ] {
        stopped_at(point);
    }
}
