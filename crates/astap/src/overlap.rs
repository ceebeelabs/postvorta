//! A solve that is dropped and followed at once never overlaps the next.
//!
//! The moment in question lies between the worker seeing the cancel and the
//! process being gone, and is too short to be hit reliably from outside. A
//! process cannot delay its own SIGKILL, so the fake solver cannot widen it.
//! The hold here does, from inside the adapter, in its unit tests only.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use postvorta_model::{Degrees, SolveHint, SolveOutcome, Solver};
use postvorta_testkit::solver::{FakeSolver, Run, SOLVED_INI};

use crate::{Astap, Config};

const DEADLINE: Duration = Duration::from_secs(20);

struct Hold {
    program: OsString,
    reached: Sender<()>,
    release: Receiver<()>,
}

/// Each names its program, so that a test holds only its own solver.
static HOLDS: Mutex<Vec<Hold>> = Mutex::new(Vec::new());

/// Holds the next canceled run of `program` before it is killed. The first
/// channel says that the run got there; it goes on when the second is used or
/// dropped, so that a failed test does not leave the worker waiting.
fn hold(program: &Path) -> (Receiver<()>, Sender<()>) {
    let (reached, at_hold) = channel();
    let (go_on, release) = channel();
    HOLDS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(Hold {
            program: program.into(),
            reached,
            release,
        });
    (at_hold, go_on)
}

/// Called by the runner between seeing the cancel and the kill.
pub(crate) fn before_kill(program: &OsStr) {
    let held = {
        let mut holds = HOLDS.lock().unwrap_or_else(PoisonError::into_inner);
        let index = holds.iter().position(|hold| hold.program == program);
        index.map(|index| holds.remove(index))
    };
    if let Some(hold) = held {
        let _ = hold.reached.send(());
        let _ = hold.release.recv();
    }
}

/// A temporary directory removed on drop.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "postvorta-astap-overlap-{}-{name}",
            std::process::id()
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Whether the process exists, a process that was killed and not yet waited
/// for included.
fn alive(pid: u32) -> bool {
    Command::new("/bin/kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .expect("run kill")
        .success()
}

#[tokio::test]
async fn a_solve_dropped_and_followed_at_once_never_overlaps_the_next() {
    let databases = Dir::new("databases");
    for n in 0..1476 {
        fs::write(databases.0.join(format!("d50_{n:04}.1476")), b"x").unwrap();
    }
    let work = Dir::new("work");
    let frame = work.0.join("frame.fits");
    fs::write(&frame, b"not really a FITS file").unwrap();
    let solver = FakeSolver::new();
    let mut config = Config::new(solver.program(), &databases.0);
    config.field_height_degrees = Some(1.34);
    config.scratch_root = work.0.clone();
    let astap = Astap::start(config).await;
    let hint = SolveHint {
        position: None,
        radius: Degrees::new(10.0).unwrap(),
        time_limit: DEADLINE,
    };
    // The calls that solve, as opposed to the startup check's `-h`.
    let solves = || {
        solver
            .calls()
            .iter()
            .filter(|call| *call != &["-h"])
            .count()
    };

    let mut hanging = Run::new(SOLVED_INI, 0);
    hanging.hang = true;
    solver.script(&[hanging]);
    let task = {
        let astap = astap.clone();
        let frame = frame.clone();
        tokio::spawn(async move { astap.solve(&frame, hint).await })
    };
    let start = Instant::now();
    while solves() == 0 {
        assert!(start.elapsed() < DEADLINE, "the solver was not started");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let first = *solver.pids().last().expect("the first solve's pid");
    let (at_hold, go_on) = hold(&solver.program());
    solver.script(&[Run::new(SOLVED_INI, 0)]);
    task.abort();
    let _ = task.await;
    at_hold
        .recv_timeout(DEADLINE)
        .expect("the dropped solve was not canceled");

    // The caller is gone and the first process is not: no second one starts.
    assert!(alive(first));
    let outcome = astap.solve(&frame, hint).await;
    assert!(
        matches!(&outcome, SolveOutcome::Failed { reason } if reason.contains("already running")),
        "{outcome:?}"
    );
    assert_eq!(solves(), 1);

    go_on.send(()).expect("the worker is held");
    let start = Instant::now();
    loop {
        let outcome = astap.solve(&frame, hint).await;
        if matches!(outcome, SolveOutcome::Solved(_)) {
            break;
        }
        assert!(start.elapsed() < DEADLINE, "{outcome:?}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(
        !alive(first),
        "the slot was freed before the process was gone"
    );
    assert_eq!(solves(), 2);
}
