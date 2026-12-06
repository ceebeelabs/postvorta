//! Reconcile is stopped, by aborting its process, before each file operation it
//! makes, the journal's included, and run again. The result must be the one an
//! uninterrupted run gives.

mod common;

use std::env;
use std::fs;
use std::io::{self, Read};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use common::delivery::*;
use common::stop::*;
use common::*;
use postvorta_store::DataLock;
use postvorta_store::crash::CrashPoint;
use postvorta_store::fs::{Disk, FileSystem, FrameFile, Listed, StoreFile};
use postvorta_store::journal::{Entry, Finding, FindingDecision, Journal};
use postvorta_store::reconcile::{Acceptance, Report, accept, reconcile};

const RECONCILE_ROOT: &str = "POSTVORTA_TEST_RECONCILE_ROOT";
const AFTER: &str = "POSTVORTA_TEST_AFTER";

/// The real disk, in a process that aborts at the call after `0` more.
#[derive(Clone)]
struct Aborting(Arc<AtomicI64>);

impl Aborting {
    fn due(&self) -> bool {
        self.0.fetch_sub(1, Ordering::SeqCst) == 0
    }

    fn call(&self) {
        if self.due() {
            std::process::abort();
        }
    }
}

struct AbortingFile(Box<dyn StoreFile>, Aborting);

impl StoreFile for AbortingFile {
    fn read_all(&mut self) -> io::Result<Vec<u8>> {
        self.1.call();
        self.0.read_all()
    }

    /// A stop here leaves half of the record.
    fn append(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.1.due() {
            let _ = self.0.append(&bytes[..bytes.len() / 2]);
            std::process::abort();
        }
        self.0.append(bytes)
    }

    fn truncate(&mut self, length: u64) -> io::Result<()> {
        self.1.call();
        self.0.truncate(length)
    }

    fn sync(&mut self) -> io::Result<()> {
        self.1.call();
        self.0.sync()
    }
}

impl FileSystem for Aborting {
    fn create_dir(&self, path: &Path) -> io::Result<()> {
        self.call();
        Disk.create_dir(path)
    }

    fn create_new(&self, path: &Path) -> io::Result<Box<dyn StoreFile>> {
        self.call();
        Ok(Box::new(AbortingFile(Disk.create_new(path)?, self.clone())))
    }

    fn open(&self, path: &Path) -> io::Result<Box<dyn StoreFile>> {
        self.call();
        Ok(Box::new(AbortingFile(Disk.open(path)?, self.clone())))
    }

    fn sync_dir(&self, path: &Path) -> io::Result<()> {
        self.call();
        Disk.sync_dir(path)
    }

    fn create_frame(&self, path: &Path) -> io::Result<Box<dyn FrameFile>> {
        self.call();
        Disk.create_frame(path)
    }

    fn open_read(&self, path: &Path) -> io::Result<Box<dyn Read + Send>> {
        self.call();
        Disk.open_read(path)
    }

    fn rename_new(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.call();
        Disk.rename_new(from, to)
    }

    fn list(&self, directory: &Path) -> io::Result<Vec<Listed>> {
        self.call();
        Disk.list(directory)
    }

    fn length(&self, path: &Path) -> io::Result<Option<u64>> {
        self.call();
        Disk.length(path)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        self.call();
        Disk.remove_file(path)
    }

    fn free_bytes(&self, path: &Path) -> io::Result<u64> {
        self.call();
        Disk.free_bytes(path)
    }
}

#[test]
#[ignore = "run by the other tests of this file, in a process of its own"]
fn child() {
    commit_until_stopped();
}

#[test]
#[ignore = "run by the other tests of this file, in a process of its own"]
fn reconcile_child() {
    let (Some(root), Ok(after)) = (env::var_os(RECONCILE_ROOT), env::var(AFTER)) else {
        return;
    };
    let files = Aborting(Arc::new(AtomicI64::new(after.parse().unwrap())));
    let lock = DataLock::acquire(&PathBuf::from(root)).unwrap();
    let opened =
        Journal::open(lock, environment(files.clone()), session(), "run-3".into()).unwrap();
    reconcile(opened, &files).unwrap();
}

/// A stop inside the start-up probe leaves its file, and nothing removes it
/// later (docs/06-session-journal.md): the operator does.
fn remove_probe_files(root: &TempRoot) {
    for entry in fs::read_dir(root.path()).unwrap() {
        let path = entry.unwrap().path();
        if path
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with(".probe-")
        {
            fs::remove_file(path).unwrap();
        }
    }
}

/// Whether the child was stopped; `false` once it runs to its end.
fn stopped_reconciling(root: &TempRoot, after: u32) -> bool {
    let output = Command::new(env::current_exe().unwrap())
        .args([
            "reconcile_child",
            "--exact",
            "--ignored",
            "--test-threads=1",
        ])
        .env(RECONCILE_ROOT, root.path())
        .env(AFTER, after.to_string())
        .output()
        .unwrap();
    if output.status.success() {
        return false;
    }
    assert_eq!(
        output.status.signal(),
        Some(SIGABRT),
        "{after}: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    true
}

type Outcome = (Report, Vec<&'static str>, Files);
type Files = Vec<(String, Vec<u8>)>;

/// The report, apart from the torn copies, which a stop inside an append adds
/// to; the records, apart from the runs' starts; and the files.
fn result(root: &TempRoot) -> Outcome {
    let opened = root.open(disk()).unwrap();
    let mut report = reconcile(opened, &Disk).unwrap().1;
    report.torn_journals.clear();
    let records = entries(root)
        .iter()
        .filter_map(|entry| match entry {
            Entry::RunStarted {} => None,
            Entry::StepIntent { .. } => Some("step_intent"),
            Entry::StepOutcome { .. } => Some("step_outcome"),
            Entry::CommitIntent { .. } => Some("commit_intent"),
            Entry::FrameSaved { .. } => Some("frame_saved"),
            Entry::FrameNotSaved { .. } => Some("frame_not_saved"),
            Entry::FindingAccepted { .. } => Some("finding_accepted"),
            _ => Some("other"),
        })
        .collect();
    let on_disk = files(&root.directory())
        .into_iter()
        .filter(|name| !name.starts_with("journal."))
        .map(|name| {
            let bytes = fs::read(root.directory().join(&name)).unwrap();
            (name, bytes)
        })
        .collect();
    (report, records, on_disk)
}

#[test]
fn stopping_during_reconcile_and_running_again_gives_the_same_result() {
    for point in [
        CrashPoint::AfterExposureIntent,
        CrashPoint::MidTempWrite,
        CrashPoint::AfterCommitIntent,
        CrashPoint::AfterRename,
        CrashPoint::MidSavedAppend,
        CrashPoint::AfterSaved,
    ] {
        let uninterrupted = result(&stopped_at(point));
        let mut after = 0;
        loop {
            let root = stopped_at(point);
            if !stopped_reconciling(&root, after) {
                break;
            }
            remove_probe_files(&root);
            assert_eq!(result(&root), uninterrupted, "{point:?}, call {after}");
            after += 1;
        }
        assert!(after > 5, "{point:?}: only {after} calls");
    }
}

/// A saved frame removed and accepted as gone, with another commit waiting.
fn accepted_with_a_commit_waiting() -> TempRoot {
    let root = stopped_at(CrashPoint::AfterSaved);
    let opened = root.open(disk()).unwrap();
    let faulty = Faulty::default();
    faulty.fail(Op::Rename, 0);
    let frames = postvorta_store::commit::Frames::new(Arc::new(opened.journal), Box::new(faulty));
    commit(&frames, 2, 1).unwrap_err();
    drop(frames);
    fs::remove_file(root.directory().join(saved(1))).unwrap();
    let (journal, mut report) = reconcile(root.open(disk()).unwrap(), &Disk).unwrap();
    let acceptance = Acceptance {
        frame: frame(1),
        attempt: 1,
        finding: Finding::SavedMissingOrChanged,
        decision: FindingDecision::FrameGone,
        command_id: "command-1".into(),
    };
    accept(&journal, &mut report, acceptance).unwrap();
    drop(journal);
    root
}

#[test]
fn stopping_while_finishing_after_a_decision_gives_the_same_result() {
    let uninterrupted = result(&accepted_with_a_commit_waiting());
    assert_eq!(uninterrupted.0.accepted.len(), 1);
    assert!(!uninterrupted.0.must_stop());
    let mut after = 0;
    loop {
        let root = accepted_with_a_commit_waiting();
        if !stopped_reconciling(&root, after) {
            break;
        }
        remove_probe_files(&root);
        assert_eq!(result(&root), uninterrupted, "call {after}");
        after += 1;
    }
    assert!(after > 5, "only {after} calls");
}
