//! The named places where a test stops the process
//! (docs/06-session-journal.md, "How tests stop the core on each side of the
//! commit"). Two stand next to the record of an accepted finding.
//!
//! Only the `crash-points` feature can make one do anything: without it there
//! is no way to arm a point and no call that aborts.

// The release profile turns debug assertions off.
#[cfg(all(feature = "crash-points", not(debug_assertions)))]
compile_error!("the crash-points feature is for tests and must not be in a release build");

#[cfg(feature = "crash-points")]
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CrashPoint {
    BeforeExposureIntent,
    AfterExposureIntent,
    /// Some of the delivery has been taken, and more is to come.
    DuringDownload,
    /// The temporary file holds the header and part of the data.
    MidTempWrite,
    AfterTempSync,
    AfterFolderCreate,
    /// A quarantined file has its final name, and its folder is not yet synced.
    AfterQuarantineRename,
    AfterCommitIntent,
    AfterRename,
    AfterDirSync,
    /// The journal holds part of `frame_saved`.
    MidSavedAppend,
    AfterSaved,
    /// The operator's decision on a finding, before and after its record.
    BeforeAcceptance,
    AfterAcceptance,
}

#[cfg(feature = "crash-points")]
static ARMED: OnceLock<CrashPoint> = OnceLock::new();

/// The process aborts when it reaches `point`. One point per process.
#[cfg(feature = "crash-points")]
pub fn arm(point: CrashPoint) {
    ARMED
        .set(point)
        .expect("a crash point is armed once in a process");
}

pub(crate) fn reached(point: CrashPoint) {
    reached_after(point, || {});
}

/// As [`reached`], doing `first` before the process stops.
#[cfg(feature = "crash-points")]
pub(crate) fn reached_after(point: CrashPoint, first: impl FnOnce()) {
    if ARMED.get() == Some(&point) {
        first();
        std::process::abort();
    }
}

#[cfg(not(feature = "crash-points"))]
pub(crate) fn reached_after(_point: CrashPoint, _first: impl FnOnce()) {}
