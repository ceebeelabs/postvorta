//! The fake solver program, run as a child process the way an adapter would
//! run it. Paths given to it are relative to its working directory.

use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use postvorta_testkit::solver::{
    FLOOD_BYTES, FakeSolver, NO_SOLUTION_INI, NOT_ENOUGH_STARS_INI, Run, SOLVED_INI, VERSION_LINE,
};

const DEADLINE: Duration = Duration::from_secs(10);
/// How long a test watches a program that should be hanging.
const QUIET: Duration = Duration::from_millis(300);
const SOLVE: [&str; 6] = ["-f", "frame.fits", "-r", "10", "-o", "solve"];

/// A working directory for one run, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "postvorta-solver-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn command(&self, solver: &FakeSolver, arguments: &[&str]) -> Command {
        let mut command = Command::new(solver.program());
        command.current_dir(&self.0).args(arguments);
        command
    }

    fn run(&self, solver: &FakeSolver, arguments: &[&str]) -> Output {
        self.command(solver, arguments).output().unwrap()
    }

    fn spawn(&self, solver: &FakeSolver, arguments: &[&str]) -> Child {
        self.command(solver, arguments)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }

    fn ini(&self) -> Option<Vec<u8>> {
        fs::read(self.0.join("solve.ini")).ok()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn words(arguments: &[&str]) -> Vec<OsString> {
    arguments.iter().map(OsString::from).collect()
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < DEADLINE, "{what}");
        thread::sleep(Duration::from_millis(5));
    }
}

/// Checks that the program is still running, kills it, and checks that
/// nothing is left holding its output open.
fn kill_hanging(mut child: Child) {
    thread::sleep(QUIET);
    assert_eq!(child.try_wait().unwrap(), None);
    let start = Instant::now();
    child.kill().unwrap();
    let mut output = Vec::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_end(&mut output)
        .unwrap();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_end(&mut output)
        .unwrap();
    child.wait().unwrap();
    assert!(start.elapsed() < DEADLINE);
    assert!(output.is_empty());
}

#[test]
fn help_answers_with_the_version_line_and_exits_zero() {
    let solver = FakeSolver::new();
    let scratch = Scratch::new();
    for arguments in [&["-h"][..], &[]] {
        let output = scratch.run(&solver, arguments);
        assert_eq!(output.status.code(), Some(0));
        assert_eq!(output.stdout, format!("{VERSION_LINE}\n").as_bytes());
    }
    assert_eq!(
        VERSION_LINE,
        "ASTAP astrometric solver version CLI-2026.11.01"
    );
    assert_eq!(scratch.ini(), None);
}

#[test]
fn the_help_line_can_be_scripted() {
    let solver = FakeSolver::new();
    solver.set_help_line("some other program 1.0");
    let output = Scratch::new().run(&solver, &["-h"]);
    assert_eq!(output.stdout, b"some other program 1.0\n");
}

#[test]
fn help_can_hang() {
    let solver = FakeSolver::new();
    solver.hang_on_help();
    let scratch = Scratch::new();
    let child = scratch.spawn(&solver, &["-h"]);
    wait_for("the call", || !solver.calls().is_empty());
    kill_hanging(child);
}

#[test]
fn a_run_writes_the_scripted_ini_and_exits_with_the_scripted_code() {
    let solver = FakeSolver::new();
    for (ini, code) in [
        (SOLVED_INI, 0),
        (NO_SOLUTION_INI, 1),
        (NOT_ENOUGH_STARS_INI, 2),
        // A solved file beside a failing code, and the reverse.
        (SOLVED_INI, 33),
        (NO_SOLUTION_INI, 0),
    ] {
        solver.script(&[Run::new(ini, code)]);
        let scratch = Scratch::new();
        let output = scratch.run(&solver, &SOLVE);
        assert_eq!(output.status.code(), Some(i32::from(code)));
        assert_eq!(scratch.ini().as_deref(), Some(ini));
    }
}

#[test]
fn a_run_writes_an_empty_a_partial_or_no_file() {
    let solver = FakeSolver::new();
    let partial = &SOLVED_INI[..SOLVED_INI.len() / 2];
    for ini in [Some(&b""[..]), Some(partial), None] {
        solver.script(&[Run {
            ini: ini.map(<[u8]>::to_vec),
            exit_code: 0,
            hang: false,
        }]);
        let scratch = Scratch::new();
        assert_eq!(scratch.run(&solver, &SOLVE).status.code(), Some(0));
        assert_eq!(scratch.ini().as_deref(), ini);
    }
}

#[test]
fn a_run_can_hang_with_or_without_a_file() {
    let solver = FakeSolver::new();
    for ini in [None, Some(SOLVED_INI.to_vec())] {
        solver.script(&[Run {
            ini: ini.clone(),
            exit_code: 0,
            hang: true,
        }]);
        let scratch = Scratch::new();
        let before = solver.calls().len();
        let child = scratch.spawn(&solver, &SOLVE);
        wait_for("the call and its file", || {
            solver.calls().len() > before && scratch.ini() == ini
        });
        kill_hanging(child);
        assert_eq!(scratch.ini(), ini);
    }
}

#[test]
fn successive_runs_follow_the_script_and_the_last_repeats() {
    let solver = FakeSolver::new();
    solver.script(&[Run::new(NO_SOLUTION_INI, 1), Run::new(SOLVED_INI, 0)]);
    let scratch = Scratch::new();
    let run = || {
        let code = scratch.run(&solver, &SOLVE).status.code();
        (code, scratch.ini().unwrap())
    };
    assert_eq!(run(), (Some(1), NO_SOLUTION_INI.to_vec()));
    // Asking for help takes no run.
    scratch.run(&solver, &["-h"]);
    assert_eq!(run(), (Some(0), SOLVED_INI.to_vec()));
    assert_eq!(run(), (Some(0), SOLVED_INI.to_vec()));

    // A new script starts over.
    solver.script(&[Run::new(NOT_ENOUGH_STARS_INI, 2)]);
    assert_eq!(run(), (Some(2), NOT_ENOUGH_STARS_INI.to_vec()));
}

#[test]
fn every_call_is_recorded_with_its_exact_arguments() {
    let solver = FakeSolver::new();
    assert!(solver.calls().is_empty());
    solver.script(&[Run::new(SOLVED_INI, 0)]);
    let scratch = Scratch::new();
    let awkward = ["-f", "a frame.fits", "", "two\nlines", "*", "-o", "solve"];
    scratch.run(&solver, &["-h"]);
    scratch.run(&solver, &[]);
    scratch.run(&solver, &awkward);
    // More than nine calls, so that their order is by number.
    for n in 4..=11 {
        scratch.run(&solver, &["-r", &n.to_string(), "-o", "solve"]);
    }
    let calls = solver.calls();
    assert_eq!(calls.len(), 11);
    assert_eq!(calls[0], words(&["-h"]));
    assert_eq!(calls[1], words(&[]));
    assert_eq!(calls[2], words(&awkward));
    assert_eq!(calls[10], words(&["-r", "11", "-o", "solve"]));
}

#[test]
fn the_output_base_may_hold_spaces() {
    let solver = FakeSolver::new();
    solver.script(&[Run::new(SOLVED_INI, 0)]);
    let scratch = Scratch::new();
    fs::create_dir(scratch.0.join("an attempt")).unwrap();
    let output = scratch.run(&solver, &["-o", "an attempt/solve"]);
    assert_eq!(output.status.code(), Some(0));
    let written = fs::read(scratch.0.join("an attempt/solve.ini")).unwrap();
    assert_eq!(written, SOLVED_INI);
}

#[test]
fn a_mistake_in_the_test_does_not_pass_for_a_solver_outcome() {
    let solver = FakeSolver::new();
    let scratch = Scratch::new();
    let refused = |arguments: &[&str], why: &str| {
        let output = scratch.run(&solver, arguments);
        assert_eq!(output.status.code(), Some(64));
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains(why), "{stderr}");
    };
    refused(&SOLVE, "no run is scripted");
    solver.script(&[Run::new(SOLVED_INI, 0)]);
    refused(&["-f", "frame.fits"], "no -o");
    refused(&["-o", "missing/solve"], "cannot write");
}

#[test]
fn the_fixtures_hold_relative_paths_only() {
    for ini in [SOLVED_INI, NO_SOLUTION_INI, NOT_ENOUGH_STARS_INI] {
        let text = std::str::from_utf8(ini).unwrap();
        let command = text
            .lines()
            .find_map(|line| line.strip_prefix("CMDLINE="))
            .unwrap();
        assert!(!command.split(' ').any(|word| word.starts_with('/')));
        assert!(!text.contains('\r'));
    }
}

#[test]
fn the_directory_goes_with_the_fake() {
    let solver = FakeSolver::new();
    let directory = solver.program().parent().unwrap().to_path_buf();
    assert!(directory.is_dir());
    drop(solver);
    assert!(!directory.exists());
}

#[test]
fn a_solving_call_can_flood_stdout_and_stderr() {
    let solver = FakeSolver::new();
    solver.script(&[Run::new(SOLVED_INI, 0)]);
    solver.flood_output();
    let scratch = Scratch::new();
    // Not `-h`, which is never flooded.
    let output = scratch.run(&solver, &SOLVE);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stdout.len(), FLOOD_BYTES);
    assert_eq!(output.stderr.len(), FLOOD_BYTES);
    assert_eq!(scratch.ini().as_deref(), Some(SOLVED_INI));

    let help = scratch.run(&solver, &["-h"]);
    assert_eq!(help.stdout, format!("{VERSION_LINE}\n").as_bytes());
    assert!(help.stderr.is_empty());
}
