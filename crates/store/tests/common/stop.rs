//! A core stopped at a named crash point of the frame commit, by running the
//! test program again as a child that aborts there. A process kill leaves the
//! operating system's cache intact: nothing here shows safety against a loss of
//! power.

use std::env;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use postvorta_model::{
    ExposureRequest, FrameSink, FrameType, Intent, IntentJournal, PierSide, Step, UnclaimedImages,
};
use postvorta_store::DataLock;
use postvorta_store::commit::Frames;
use postvorta_store::crash::{self, CrashPoint};
use postvorta_store::fs::Disk;
use postvorta_store::journal::{Journal, SessionStart};

use super::delivery::*;
use super::*;

const ROOT: &str = "POSTVORTA_TEST_ROOT";
const POINT: &str = "POSTVORTA_TEST_POINT";
const SCENARIO: &str = "POSTVORTA_TEST_SCENARIO";

/// What the child does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scenario {
    /// A good frame, committed.
    Frame,
    /// A good frame that the operator's Stop was sent during.
    Stopped,
    /// A frame whose header fails a check and whose pixels can be read.
    Quarantine,
    /// An image no exposure waits for.
    Unclaimed,
}
pub const SIGABRT: i32 = 6;

const POINTS: [CrashPoint; 16] = [
    CrashPoint::BeforeExposureIntent,
    CrashPoint::AfterExposureIntent,
    CrashPoint::AfterFilterIntent,
    CrashPoint::AfterGotoIntent,
    CrashPoint::AfterDitherIntent,
    CrashPoint::DuringDownload,
    CrashPoint::MidTempWrite,
    CrashPoint::AfterFolderCreate,
    CrashPoint::AfterQuarantineRename,
    CrashPoint::AfterUnclaimedRename,
    CrashPoint::AfterTempSync,
    CrashPoint::AfterCommitIntent,
    CrashPoint::AfterRename,
    CrashPoint::AfterDirSync,
    CrashPoint::MidSavedAppend,
    CrashPoint::AfterSaved,
];

/// The first part of the delivery, which ends inside the header after the
/// site cards.
const IN_HEADER: usize = 500;

/// The step whose intent `point` stands after, for a point of a step that is
/// not an exposure.
fn step_at(point: CrashPoint) -> Option<Step> {
    match point {
        CrashPoint::AfterFilterIntent => Some(Step::Filter { slot: 2 }),
        CrashPoint::AfterGotoIntent => Some(Step::Goto { target: target() }),
        CrashPoint::AfterDitherIntent => Some(dither()),
        _ => None,
    }
}

/// What a child process does: one exposure, committed, or the intent of the
/// step the point names, stopping at the point its environment names. Each
/// test file that calls [`stopped_at`] has an ignored test `child` that calls
/// this.
pub fn commit_until_stopped() {
    let (Some(root), Ok(point)) = (env::var_os(ROOT), env::var(POINT)) else {
        return;
    };
    let scenario = match env::var(SCENARIO).as_deref() {
        Ok("Quarantine") => Scenario::Quarantine,
        Ok("Unclaimed") => Scenario::Unclaimed,
        Ok("Stopped") => Scenario::Stopped,
        _ => Scenario::Frame,
    };
    let point = *POINTS
        .iter()
        .find(|candidate| format!("{candidate:?}") == point)
        .unwrap();
    let start = SessionStart {
        plan: serde_json::json!({}),
        frames: vec![frame(1)],
    };
    let lock = DataLock::acquire(&PathBuf::from(root)).unwrap();
    let journal =
        Arc::new(Journal::create(lock, disk(), session(), "run-1".into(), start).unwrap());
    let frames = Frames::new(journal.clone(), Box::new(Disk));
    crash::arm(point);

    if let Some(step) = step_at(point) {
        let (_, written) = journal.step_intent(Intent {
            step,
            command_id: None,
            cutoff: false,
        });
        wait(written).unwrap();
        return;
    }

    if scenario == Scenario::Unclaimed {
        let keeper = frames.unclaimed("0.0.0").unwrap();
        let mut sink = keeper.sink().unwrap();
        let bytes = delivery();
        sink.begin(bytes.len() as u64).unwrap();
        sink.write(&bytes[..HEADER + 1000]).unwrap();
        sink.write(&bytes[HEADER + 1000..]).unwrap();
        sink.finish().unwrap();
        return;
    }

    let (_, written) = journal.step_intent(Intent {
        step: Step::Exposure {
            frame: frame(1),
            attempt: 1,
            request: ExposureRequest {
                frame_type: FrameType::Light,
                seconds: 300.0,
                gain: 139,
                offset: 21,
            },
            pier_side: Some(PierSide::East),
        },
        command_id: None,
        cutoff: false,
    });
    wait(written).unwrap();

    let (mut sink, result) = receive(&frames, 1, 1);
    if scenario == Scenario::Stopped {
        sink.mark_if_stopped(|| true);
    }
    let bytes = match scenario {
        Scenario::Quarantine => delivery_with_gain(140),
        _ => delivery(),
    };
    sink.begin(bytes.len() as u64).unwrap();
    // A stop during the download comes in the first part, one while writing in
    // the second.
    let cut = if point == CrashPoint::DuringDownload {
        IN_HEADER
    } else {
        HEADER + 1000
    };
    sink.write(&bytes[..cut]).unwrap();
    sink.write(&bytes[cut..]).unwrap();
    if scenario == Scenario::Quarantine {
        // Not saved: the commit ends with the quarantine.
        assert!(sink.finish().is_err());
        result.wait().unwrap_err();
    } else {
        sink.finish().unwrap();
        result.wait().unwrap();
    }
}

/// Runs the child until it aborts at `point`.
pub fn stopped_at(point: CrashPoint) -> TempRoot {
    stopped_in(Scenario::Frame, point)
}

/// As [`stopped_at`], for the child to do what `scenario` says.
pub fn stopped_in(scenario: Scenario, point: CrashPoint) -> TempRoot {
    let root = TempRoot::new();
    let output = Command::new(env::current_exe().unwrap())
        .args(["child", "--exact", "--ignored", "--test-threads=1"])
        .env(ROOT, root.path())
        .env(POINT, format!("{point:?}"))
        .env(SCENARIO, format!("{scenario:?}"))
        .output()
        .unwrap();
    assert_eq!(
        output.status.signal(),
        Some(SIGABRT),
        "{point:?}: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert_private(root.path());
    root
}
