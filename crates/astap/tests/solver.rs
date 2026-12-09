//! The adapter against the fake solver program. The fake encodes our
//! assumptions about ASTAP, so a pass shows that the code and the
//! assumptions agree, not how ASTAP behaves.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use postvorta_astap::{Astap, Config, DOCUMENTED_VERSION};
use postvorta_model::{
    Availability, Degrees, Hours, J2000, SolveHint, SolveOutcome, Solver, for_journal,
};
use postvorta_testkit::solver::{
    FakeSolver, NO_SOLUTION_INI, NOT_ENOUGH_STARS_INI, Run, SOLVED_INI,
};

const DEADLINE: Duration = Duration::from_secs(20);
/// A field height D50 covers.
const FIELD: f64 = 1.34;

/// A temporary directory removed on drop.
struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "postvorta-astap-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    /// Makes `count` files named `<name>_<n>.<extension>`.
    fn database(&self, name: &str, extension: &str, count: usize) {
        for n in 0..count {
            fs::write(self.0.join(format!("{name}_{n:04}.{extension}")), b"x").unwrap();
        }
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A fake solver, its databases, a scratch root and a frame.
struct Bench {
    solver: FakeSolver,
    databases: Dir,
    scratch: Dir,
    frame: PathBuf,
    _frames: Dir,
}

impl Bench {
    fn new() -> Self {
        let databases = Dir::new();
        databases.database("d50", "1476", 1476);
        let frames = Dir::new();
        let frame = frames.path().join("frame.fits");
        fs::write(&frame, b"not really a FITS file").unwrap();
        let solver = FakeSolver::new();
        solver.script(&[Run::new(SOLVED_INI, 0)]);
        Self {
            solver,
            databases,
            scratch: Dir::new(),
            frame,
            _frames: frames,
        }
    }

    fn config(&self) -> Config {
        let mut config = Config::new(self.solver.program(), self.databases.path());
        config.field_height_degrees = Some(FIELD);
        config.scratch_root = self.scratch.path().to_path_buf();
        config.help_limit = Duration::from_secs(5);
        config
    }

    async fn start(&self) -> Astap {
        Astap::start(self.config()).await
    }

    /// Arguments of the solving calls, without the `-h` ones.
    fn solves(&self) -> Vec<Vec<String>> {
        self.solver
            .calls()
            .into_iter()
            .map(|call| {
                call.iter()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
            })
            .filter(|call| call != &["-h"])
            .collect()
    }
}

fn hint(limit: Duration) -> SolveHint {
    SolveHint {
        position: Some(J2000::new(Hours::new(10.0).unwrap(), Degrees::new(30.0).unwrap()).unwrap()),
        radius: Degrees::new(10.0).unwrap(),
        time_limit: limit,
    }
}

fn unavailable_reason(astap: &Astap) -> String {
    match astap.availability() {
        Availability::Unavailable { reason } => reason,
        Availability::Available => panic!("expected the solver to be unavailable"),
    }
}

fn value_of(call: &[String], option: &str) -> Option<String> {
    call.iter()
        .position(|a| a == option)
        .and_then(|i| call.get(i + 1).cloned())
}

// ----- startup -----

#[tokio::test]
async fn a_complete_setup_is_available() {
    let bench = Bench::new();
    let astap = bench.start().await;
    assert_eq!(astap.availability(), Availability::Available);
    assert_eq!(astap.version(), Some(DOCUMENTED_VERSION));
    assert!(astap.warnings().is_empty());
}

#[tokio::test]
async fn a_missing_binary_is_unavailable_and_names_the_path() {
    let bench = Bench::new();
    let mut config = bench.config();
    config.program = bench.databases.path().join("no-such-astap_cli");
    let astap = Astap::start(config).await;
    assert!(unavailable_reason(&astap).contains("no-such-astap_cli"));
}

#[tokio::test]
async fn a_program_that_is_not_the_command_line_build_is_unsupported() {
    let bench = Bench::new();
    for line in [
        "some other program 1.0",
        "ASTAP astrometric solver version 2026.11.29",
        "",
    ] {
        bench.solver.set_help_line(line);
        let astap = bench.start().await;
        assert!(
            unavailable_reason(&astap).contains("not supported"),
            "{line:?}"
        );
    }
}

#[tokio::test]
async fn another_version_is_a_warning_not_a_refusal() {
    let bench = Bench::new();
    bench
        .solver
        .set_help_line("ASTAP astrometric solver version CLI-2027.01.02");
    let astap = bench.start().await;
    assert_eq!(astap.availability(), Availability::Available);
    assert_eq!(astap.version(), Some("2027.01.02"));
    assert!(astap.warnings()[0].contains("2027.01.02"));
}

#[tokio::test]
async fn a_help_that_hangs_is_stopped_at_the_limit() {
    let bench = Bench::new();
    bench.solver.hang_on_help();
    let mut config = bench.config();
    config.help_limit = Duration::from_millis(200);
    let start = Instant::now();
    let astap = Astap::start(config).await;
    assert!(start.elapsed() < DEADLINE);
    assert!(unavailable_reason(&astap).contains("did not answer"));
}

#[tokio::test]
async fn without_a_field_height_it_says_which_value_is_missing() {
    let bench = Bench::new();
    let mut config = bench.config();
    config.field_height_degrees = None;
    let astap = Astap::start(config).await;
    assert!(unavailable_reason(&astap).contains("field height is not configured"));
    for bad in [0.0, -1.0, 180.0, f64::NAN, f64::INFINITY] {
        let mut config = bench.config();
        config.field_height_degrees = Some(bad);
        assert!(matches!(
            Astap::start(config).await.availability(),
            Availability::Unavailable { .. }
        ));
    }
}

#[tokio::test]
async fn each_database_must_be_complete() {
    let bench = Bench::new();
    // One file short, and a database of another name does not count.
    let short = Dir::new();
    short.database("d50", "1476", 1475);
    short.database("d20", "1476", 10);
    let mut config = bench.config();
    config.database_dir = short.path().to_path_buf();
    let reason = unavailable_reason(&Astap::start(config).await);
    assert!(reason.contains("d50 has 1475 of 1476"), "{reason}");
    assert!(reason.contains(short.path().to_str().unwrap()), "{reason}");
    assert!(reason.contains("1.34"), "{reason}");

    // Files of another extension do not count.
    let odd = Dir::new();
    odd.database("d50", "290", 1476);
    let mut config = bench.config();
    config.database_dir = odd.path().to_path_buf();
    assert!(matches!(
        Astap::start(config).await.availability(),
        Availability::Unavailable { .. }
    ));

    let mut config = bench.config();
    config.database_dir = bench.databases.path().join("missing");
    let reason = unavailable_reason(&Astap::start(config).await);
    assert!(reason.contains("missing"), "{reason}");
}

#[tokio::test]
async fn the_first_complete_database_that_covers_the_field_is_used() {
    let bench = Bench::new();
    // D80 is incomplete, D50 is complete: D50 is used.
    bench.databases.database("d80", "1476", 5);
    let astap = bench.start().await;
    assert_eq!(astap.availability(), Availability::Available);
    astap.solve(&bench.frame, hint(DEADLINE)).await;
    assert_eq!(value_of(&bench.solves()[0], "-D").as_deref(), Some("d50"));
}

#[tokio::test]
async fn a_field_outside_every_complete_database_is_unavailable() {
    let bench = Bench::new();
    // D50 only goes up to 6 degrees.
    for field in [0.1, 7.0] {
        let mut config = bench.config();
        config.field_height_degrees = Some(field);
        let reason = unavailable_reason(&Astap::start(config).await);
        assert!(reason.contains("d50 does not cover"), "{reason}");
    }
}

#[tokio::test]
async fn the_other_database_families_use_their_own_file_counts() {
    let bench = Bench::new();
    let directory = Dir::new();
    directory.database("g05", "290", 290);
    directory.database("w08", "001", 1);
    for (field, available) in [(10.0, true), (25.0, true), (20.0, true), (3.0, true)] {
        let mut config = bench.config();
        config.database_dir = directory.path().to_path_buf();
        config.field_height_degrees = Some(field);
        let astap = Astap::start(config).await;
        assert_eq!(
            astap.availability() == Availability::Available,
            available,
            "{field}"
        );
    }
    // Over 20 degrees only W08 suits; at 20 only G05 does.
    let mut config = bench.config();
    config.database_dir = directory.path().to_path_buf();
    config.field_height_degrees = Some(25.0);
    Astap::start(config.clone())
        .await
        .solve(&bench.frame, hint(DEADLINE))
        .await;
    config.field_height_degrees = Some(20.0);
    Astap::start(config)
        .await
        .solve(&bench.frame, hint(DEADLINE))
        .await;
    let solves = bench.solves();
    assert_eq!(value_of(&solves[0], "-D").as_deref(), Some("w08"));
    assert_eq!(value_of(&solves[1], "-D").as_deref(), Some("g05"));
}

#[tokio::test]
async fn a_configured_database_overrides_the_order_but_not_the_checks() {
    let bench = Bench::new();
    bench.databases.database("d20", "1476", 1476);
    let mut config = bench.config();
    config.database = Some("D20".to_string());
    let astap = Astap::start(config).await;
    astap.solve(&bench.frame, hint(DEADLINE)).await;
    assert_eq!(value_of(&bench.solves()[0], "-D").as_deref(), Some("d20"));

    // Named but not installed: D50 is not tried in its place.
    let mut config = bench.config();
    config.database = Some("d80".to_string());
    let reason = unavailable_reason(&Astap::start(config).await);
    assert!(reason.contains("d80 has 0 of 1476"), "{reason}");

    let mut config = bench.config();
    config.database = Some("v50".to_string());
    assert!(unavailable_reason(&Astap::start(config).await).contains("v50"));
}

#[tokio::test]
async fn with_no_solver_the_core_can_start_and_solves_are_refused_without_running() {
    let bench = Bench::new();
    let mut config = bench.config();
    config.program = bench.databases.path().join("missing");
    let astap = Astap::start(config).await;
    let outcome = astap.solve(&bench.frame, hint(DEADLINE)).await;
    let SolveOutcome::Failed { reason } = outcome else {
        panic!("{outcome:?}");
    };
    assert!(reason.contains("unavailable"), "{reason}");
    assert!(bench.solves().is_empty());
    // Cancel with nothing running is harmless.
    astap.cancel().await;
}

// ----- the solve -----

#[tokio::test]
async fn a_solved_run_gives_the_center_and_scale_in_j2000() {
    let bench = Bench::new();
    let astap = bench.start().await;
    let outcome = astap.solve(&bench.frame, hint(DEADLINE)).await;
    let SolveOutcome::Solved(solution) = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(solution.center.ra().get(), 10.0);
    assert_eq!(solution.center.dec().get(), 30.0);
    assert_eq!(solution.scale.get(), 0.00038);
    assert!(solution.warnings.is_empty());
}

#[tokio::test]
async fn the_command_line_always_has_the_radius_and_never_update() {
    let bench = Bench::new();
    let astap = bench.start().await;
    astap.solve(&bench.frame, hint(DEADLINE)).await;
    let mut blind = hint(DEADLINE);
    blind.position = None;
    blind.radius = Degrees::new(180.0).unwrap();
    astap.solve(&bench.frame, blind).await;

    let solves = bench.solves();
    assert_eq!(solves.len(), 2);
    for call in &solves {
        assert!(!call.iter().any(|a| a.starts_with("-update")), "{call:?}");
        assert_eq!(value_of(call, "-f").as_deref(), bench.frame.to_str());
        assert_eq!(value_of(call, "-fov").as_deref(), Some("1.34"));
        assert_eq!(value_of(call, "-D").as_deref(), Some("d50"));
        assert_eq!(
            value_of(call, "-d").as_deref(),
            bench.databases.path().to_str()
        );
        let base = value_of(call, "-o").unwrap();
        assert!(
            base.starts_with(bench.scratch.path().to_str().unwrap()),
            "{base}"
        );
    }
    assert_eq!(value_of(&solves[0], "-r").as_deref(), Some("10"));
    assert_eq!(value_of(&solves[0], "-ra").as_deref(), Some("10"));
    assert_eq!(value_of(&solves[0], "-spd").as_deref(), Some("120"));
    // A blind solve has no hint, so neither option; the radius is still there.
    assert_eq!(value_of(&solves[1], "-r").as_deref(), Some("180"));
    assert!(value_of(&solves[1], "-ra").is_none());
    assert!(value_of(&solves[1], "-spd").is_none());
    // Each attempt had a directory of its own.
    assert_ne!(value_of(&solves[0], "-o"), value_of(&solves[1], "-o"));
}

#[tokio::test]
async fn the_frame_is_not_changed_and_the_scratch_is_removed() {
    let bench = Bench::new();
    let astap = bench.start().await;
    let before = fs::read(&bench.frame).unwrap();
    for run in [
        Run::new(SOLVED_INI, 0),
        Run::new(NO_SOLUTION_INI, 1),
        Run {
            ini: None,
            exit_code: 0,
            hang: true,
        },
    ] {
        bench.solver.script(&[run]);
        let _ = astap
            .solve(&bench.frame, hint(Duration::from_millis(300)))
            .await;
    }
    assert_eq!(fs::read(&bench.frame).unwrap(), before);
    assert_eq!(fs::read_dir(bench.scratch.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn an_attempt_never_reads_an_earlier_attempts_file() {
    let bench = Bench::new();
    let astap = bench.start().await;
    assert!(matches!(
        astap.solve(&bench.frame, hint(DEADLINE)).await,
        SolveOutcome::Solved(_)
    ));
    // The second run exits 0 and writes nothing: not a solve.
    bench.solver.script(&[Run {
        ini: None,
        exit_code: 0,
        hang: false,
    }]);
    let outcome = astap.solve(&bench.frame, hint(DEADLINE)).await;
    let SolveOutcome::Failed { reason } = outcome else {
        panic!("{outcome:?}");
    };
    assert!(reason.contains("no .ini"), "{reason}");
}

#[tokio::test]
async fn only_exit_zero_with_a_solved_ini_is_solved() {
    let bench = Bench::new();
    let astap = bench.start().await;
    let cases: Vec<(Run, &str)> = vec![
        (Run::new(SOLVED_INI, 33), "exit code is 33"),
        (Run::new(SOLVED_INI, 1), "exit code is 1"),
        (Run::new(NO_SOLUTION_INI, 0), "no cause"),
        (Run::new(b"", 0), "empty"),
        (Run::new(&SOLVED_INI[..SOLVED_INI.len() / 4], 0), "CRVAL"),
        (
            Run::new(b"PLTSOLVD=T\nCRVAL1=NaN\nCRVAL2=30\nCDELT2=0.1\n", 0),
            "finite",
        ),
        (
            Run::new(b"PLTSOLVD=T\nCRVAL1=10\nCRVAL2=inf\nCDELT2=0.1\n", 0),
            "finite",
        ),
        (
            Run::new(b"PLTSOLVD=T\nCRVAL1=10\nCRVAL2=30\nCDELT2=-inf\n", 0),
            "finite",
        ),
        (
            Run::new(b"PLTSOLVD=T\nCRVAL1=400\nCRVAL2=30\nCDELT2=0.1\n", 0),
            "outside",
        ),
        (
            Run::new(b"PLTSOLVD=T\nCRVAL1=10\nCRVAL2=130\nCDELT2=0.1\n", 0),
            "outside",
        ),
        (
            Run {
                ini: None,
                exit_code: 0,
                hang: false,
            },
            "no .ini",
        ),
    ];
    for (run, why) in cases {
        bench.solver.script(std::slice::from_ref(&run));
        let outcome = astap.solve(&bench.frame, hint(DEADLINE)).await;
        let SolveOutcome::Failed { reason } = outcome else {
            panic!("{why}: {outcome:?}");
        };
        assert!(reason.contains(why), "{why}: {reason}");
    }
}

#[tokio::test]
async fn a_failed_solve_is_told_apart_by_its_cause() {
    let bench = Bench::new();
    let astap = bench.start().await;
    for (run, expected) in [
        (Run::new(NO_SOLUTION_INI, 1), SolveOutcome::NoSolution),
        (
            Run::new(NOT_ENOUGH_STARS_INI, 1),
            SolveOutcome::NotEnoughStars,
        ),
        (
            Run::new(NOT_ENOUGH_STARS_INI, 2),
            SolveOutcome::NotEnoughStars,
        ),
    ] {
        bench.solver.script(&[run]);
        assert_eq!(astap.solve(&bench.frame, hint(DEADLINE)).await, expected);
    }
    // Any other cause, and any other code, is a failure with the cause shown.
    for ini in [
        &b"\nPLTSOLVD=F\nERROR=No star database found.\n"[..],
        b"\nPLTSOLVD=F\nERROR=Error reading image file.\n",
    ] {
        bench.solver.script(&[Run::new(ini, 1)]);
        let outcome = astap.solve(&bench.frame, hint(DEADLINE)).await;
        let SolveOutcome::Failed { reason } = outcome else {
            panic!("{outcome:?}");
        };
        assert!(
            reason.contains("ASTAP reported") && reason.contains("exit code 1"),
            "{reason}"
        );
    }
    bench.solver.script(&[Run::new(NO_SOLUTION_INI, 16)]);
    assert!(matches!(
        astap.solve(&bench.frame, hint(DEADLINE)).await,
        SolveOutcome::Failed { .. }
    ));
    // "Not enough stars" with a success code contradicts itself.
    bench.solver.script(&[Run::new(NOT_ENOUGH_STARS_INI, 0)]);
    assert!(matches!(
        astap.solve(&bench.frame, hint(DEADLINE)).await,
        SolveOutcome::Failed { .. }
    ));
}

#[tokio::test]
async fn warnings_are_surfaced_with_a_solution_and_with_a_failure() {
    let bench = Bench::new();
    let astap = bench.start().await;
    let mut solved = SOLVED_INI.to_vec();
    solved.extend_from_slice(
        b"WARNING=Solved scale differs 7% from the requested.\r\nWARNING=Second\r\n",
    );
    bench.solver.script(&[Run::new(&solved, 0)]);
    let report = astap.solve_report(&bench.frame, hint(DEADLINE)).await;
    assert_eq!(report.warnings.len(), 2);
    assert_eq!(report.exit_code, Some(0));
    assert_eq!(report.database.as_deref(), Some("d50"));
    assert_eq!(report.field_height_degrees, Some(FIELD));
    let SolveOutcome::Solved(solution) = report.outcome else {
        panic!();
    };
    assert_eq!(solution.warnings, report.warnings);

    let mut failed = NO_SOLUTION_INI.to_vec();
    failed.extend_from_slice(b"WARNING=Check the field of view.\n");
    bench.solver.script(&[Run::new(&failed, 1)]);
    let report = astap.solve_report(&bench.frame, hint(DEADLINE)).await;
    assert_eq!(report.outcome, SolveOutcome::NoSolution);
    assert_eq!(
        report.warnings,
        vec!["Check the field of view.".to_string()]
    );
}

#[tokio::test]
async fn a_missing_frame_or_a_bad_radius_runs_nothing() {
    let bench = Bench::new();
    let astap = bench.start().await;
    let outcome = astap
        .solve(
            &bench.databases.path().join("no-frame.fits"),
            hint(DEADLINE),
        )
        .await;
    assert!(matches!(outcome, SolveOutcome::Failed { .. }));
    for radius in [0.0, -1.0, 181.0] {
        let mut bad = hint(DEADLINE);
        bad.radius = Degrees::new(radius).unwrap();
        assert!(matches!(
            astap.solve(&bench.frame, bad).await,
            SolveOutcome::Failed { .. }
        ));
    }
    assert!(bench.solves().is_empty());
}

// ----- time limit and cancel -----

fn hang() -> Run {
    Run {
        ini: Some(SOLVED_INI.to_vec()),
        exit_code: 0,
        hang: true,
    }
}

#[tokio::test]
async fn a_solve_at_its_limit_is_killed_and_is_timed_out_whatever_it_left() {
    let bench = Bench::new();
    let astap = bench.start().await;
    // The solved file it wrote is ignored.
    bench.solver.script(&[hang()]);
    let start = Instant::now();
    let outcome = astap
        .solve(&bench.frame, hint(Duration::from_millis(300)))
        .await;
    assert_eq!(outcome, SolveOutcome::TimedOut);
    assert!(start.elapsed() >= Duration::from_millis(300));
    assert!(start.elapsed() < DEADLINE);
    // The next solve can start: nothing is left running.
    bench.solver.script(&[Run::new(SOLVED_INI, 0)]);
    assert!(matches!(
        astap.solve(&bench.frame, hint(DEADLINE)).await,
        SolveOutcome::Solved(_)
    ));
}

async fn wait_for_the_solve(bench: &Bench) {
    let start = Instant::now();
    while bench.solves().is_empty() {
        assert!(start.elapsed() < DEADLINE, "the solver was never called");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn a_canceled_solve_is_canceled_not_timed_out_and_discards_its_result() {
    let bench = Bench::new();
    let astap = bench.start().await;
    bench.solver.script(&[hang()]);
    let task = {
        let astap = astap.clone();
        let frame = bench.frame.clone();
        tokio::spawn(async move { astap.solve(&frame, hint(DEADLINE)).await })
    };
    wait_for_the_solve(&bench).await;
    let start = Instant::now();
    astap.cancel().await;
    assert_eq!(task.await.unwrap(), SolveOutcome::Canceled);
    assert!(start.elapsed() < DEADLINE);
    // A cancel with nothing running does not touch the next solve.
    astap.cancel().await;
    bench.solver.script(&[Run::new(SOLVED_INI, 0)]);
    assert!(matches!(
        astap.solve(&bench.frame, hint(DEADLINE)).await,
        SolveOutcome::Solved(_)
    ));
}

#[tokio::test]
async fn a_second_solve_is_refused_while_one_runs() {
    let bench = Bench::new();
    let astap = bench.start().await;
    bench.solver.script(&[hang()]);
    let task = {
        let astap = astap.clone();
        let frame = bench.frame.clone();
        tokio::spawn(async move { astap.solve(&frame, hint(DEADLINE)).await })
    };
    wait_for_the_solve(&bench).await;
    let outcome = astap.solve(&bench.frame, hint(DEADLINE)).await;
    let SolveOutcome::Failed { reason } = outcome else {
        panic!("{outcome:?}");
    };
    assert!(reason.contains("already running"), "{reason}");
    assert_eq!(bench.solves().len(), 1);
    astap.cancel().await;
    assert_eq!(task.await.unwrap(), SolveOutcome::Canceled);
}

#[tokio::test]
async fn a_caller_that_stops_waiting_does_not_leave_the_solver_running() {
    let bench = Bench::new();
    let astap = bench.start().await;
    bench.solver.script(&[hang()]);
    let task = {
        let astap = astap.clone();
        let frame = bench.frame.clone();
        tokio::spawn(async move { astap.solve(&frame, hint(DEADLINE)).await })
    };
    wait_for_the_solve(&bench).await;
    task.abort();
    let _ = task.await;
    // Its scratch directory is removed once the process has been killed.
    let start = Instant::now();
    while fs::read_dir(bench.scratch.path()).unwrap().count() != 0 {
        assert!(start.elapsed() < DEADLINE, "the solver was left running");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    bench.solver.script(&[Run::new(SOLVED_INI, 0)]);
    assert!(matches!(
        astap.solve(&bench.frame, hint(DEADLINE)).await,
        SolveOutcome::Solved(_)
    ));
}

/// Whether the process exists, a process that was killed and not yet waited
/// for included.
fn alive(pid: u32) -> bool {
    std::process::Command::new("/bin/kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .expect("run kill")
        .success()
}

#[tokio::test]
async fn a_solve_dropped_and_followed_at_once_never_overlaps_the_next() {
    // The first process dies within one poll of the drop, and the next call
    // must not start before that: many rounds, so that the old code, which
    // freed the slot at the drop, is caught however the timing falls.
    for _ in 0..30 {
        let bench = Bench::new();
        let astap = bench.start().await;
        bench.solver.script(&[hang()]);
        let task = {
            let astap = astap.clone();
            let frame = bench.frame.clone();
            tokio::spawn(async move { astap.solve(&frame, hint(DEADLINE)).await })
        };
        wait_for_the_solve(&bench).await;
        let first = *bench.solver.pids().last().expect("the first solve's pid");
        task.abort();
        let _ = task.await;
        // The next solve is asked for at once and then again until the slot is
        // free; it may be refused meanwhile, but it never runs beside the
        // first.
        bench.solver.script(&[Run::new(SOLVED_INI, 0)]);
        let start = Instant::now();
        loop {
            let outcome = astap.solve(&bench.frame, hint(DEADLINE)).await;
            if bench.solves().len() > 1 {
                assert!(
                    !alive(first),
                    "the second solve ran while the first process was alive"
                );
            }
            if matches!(outcome, SolveOutcome::Solved(_)) {
                break;
            }
            assert!(start.elapsed() < DEADLINE, "{outcome:?}");
            tokio::task::yield_now().await;
        }
        assert!(!alive(first));
    }
}

#[tokio::test]
async fn a_solve_finishes_when_the_solver_floods_stdout_and_stderr() {
    let bench = Bench::new();
    bench.solver.flood_output();
    let astap = bench.start().await;
    let outcome = astap.solve(&bench.frame, hint(DEADLINE)).await;
    assert!(matches!(outcome, SolveOutcome::Solved(_)), "{outcome:?}");
}

// ----- the journal -----

#[tokio::test]
async fn paths_and_the_solvers_text_are_marked_as_not_for_the_journal() {
    let bench = Bench::new();
    let mut config = bench.config();
    config.program = bench.databases.path().join("no-such-astap_cli");
    let missing = unavailable_reason(&Astap::start(config).await);
    let mut config = bench.config();
    config.database_dir = bench.scratch.path().join("no-such-database");
    let no_database = unavailable_reason(&Astap::start(config).await);

    let astap = bench.start().await;
    bench.solver.say_on_stderr("EXAMPLE-STDERR\n");
    let mut reasons = vec![missing, no_database];
    for ini in [
        &b"PLTSOLVD=F\nERROR=EXAMPLE-ERROR\n"[..],
        b"PLTSOLVD=EXAMPLE-VALUE\n",
    ] {
        bench.solver.script(&[Run::new(ini, 1)]);
        match astap.solve(&bench.frame, hint(DEADLINE)).await {
            SolveOutcome::Failed { reason } => reasons.push(reason),
            other => panic!("{other:?}"),
        }
    }
    for reason in reasons {
        let recorded = for_journal(&reason);
        for kept_out in ["no-such", "EXAMPLE", "postvorta-"] {
            assert!(!recorded.contains(kept_out), "{recorded}");
        }
        assert!(recorded.contains("left out of the journal"), "{recorded}");
    }
}

/// The solver is called on the core's one runtime thread, where a look at a
/// disk that stalls would hold the operator's Stop.
#[test]
fn the_frame_is_looked_at_off_the_callers_thread() {
    let bench = Bench::new();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        let astap = bench.start().await;
        // Takes the one blocking thread, so that what needs it waits.
        let (release, held) = std::sync::mpsc::channel::<()>();
        tokio::task::spawn_blocking(move || held.recv());
        let missing = bench.frame.with_file_name("missing.fits");
        let hint = SolveHint {
            position: None,
            radius: Degrees::new(5.0).unwrap(),
            time_limit: Duration::from_secs(5),
        };
        let mut solving = std::pin::pin!(astap.solve(&missing, hint));
        let early = tokio::time::timeout(Duration::from_millis(200), &mut solving).await;
        assert!(early.is_err(), "looked at on this thread: {early:?}");
        release.send(()).unwrap();
        let outcome = tokio::time::timeout(DEADLINE, solving).await.unwrap();
        assert!(
            matches!(&outcome, SolveOutcome::Failed { reason } if reason.contains("is not a file")),
            "{outcome:?}"
        );
    });
}
