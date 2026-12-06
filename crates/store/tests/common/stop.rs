//! A core stopped at a named crash point of the frame commit, by running the
//! test program again as a child that aborts there. A process kill leaves the
//! operating system's cache intact: nothing here shows safety against a loss of
//! power.

use std::env;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use postvorta_model::{ExposureRequest, FrameSink, FrameType, Intent, IntentJournal, Step};
use postvorta_store::DataLock;
use postvorta_store::commit::Frames;
use postvorta_store::crash::{self, CrashPoint};
use postvorta_store::fs::Disk;
use postvorta_store::journal::{Journal, SessionStart};

use super::delivery::*;
use super::*;

const ROOT: &str = "POSTVORTA_TEST_ROOT";
const POINT: &str = "POSTVORTA_TEST_POINT";
pub const SIGABRT: i32 = 6;

const POINTS: [CrashPoint; 11] = [
    CrashPoint::BeforeExposureIntent,
    CrashPoint::AfterExposureIntent,
    CrashPoint::DuringDownload,
    CrashPoint::MidTempWrite,
    CrashPoint::AfterFolderCreate,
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

/// What a child process does: one exposure, committed, stopping at the point
/// its environment names. Each test file that calls [`stopped_at`] has an
/// ignored test `child` that calls this.
pub fn commit_until_stopped() {
    let (Some(root), Ok(point)) = (env::var_os(ROOT), env::var(POINT)) else {
        return;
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
        },
        command_id: None,
        cutoff: false,
    });
    wait(written).unwrap();

    let (mut sink, result) = receive(&frames, 1, 1);
    let bytes = delivery();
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
    sink.finish().unwrap();
    result.wait().unwrap();
}

/// Runs the child until it aborts at `point`.
pub fn stopped_at(point: CrashPoint) -> TempRoot {
    let root = TempRoot::new();
    let output = Command::new(env::current_exe().unwrap())
        .args(["child", "--exact", "--ignored", "--test-threads=1"])
        .env(ROOT, root.path())
        .env(POINT, format!("{point:?}"))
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
