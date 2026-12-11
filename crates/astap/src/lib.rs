//! ASTAP solver adapter (ADR 0022; docs/04-plate-solving.md).
//!
//! [`Astap`] runs `astap_cli` as a separate program, never linked and never
//! shipped. At start it checks the binary, the field height and the star
//! databases; if anything is missing, solving is unavailable with the reason,
//! the rest of the program still runs, and every solve is refused without
//! running anything.
//!
//! Each solve runs in a new scratch directory with `-r` always and `-update`
//! never, so the frame is not modified, and under a time limit of its own:
//! at the limit, or on cancel, the process is killed and waited for.
//! Its stdout and stderr are drained while it runs. A solve is solved only if
//! the exit code is 0 and the new `.ini` says `PLTSOLVD=T` with finite,
//! in-range values.
//!
//! Nothing here commands the mount. Everything about ASTAP's behavior rests
//! on documentation and an unofficial source mirror: not checked on hardware
//! or against a real binary (bench checks #73 to #77).

mod check;
mod ini;
#[cfg(test)]
mod overlap;
mod run;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use postvorta_model::{
    Availability, Degrees, Hours, J2000, Solution, SolveHint, SolveOutcome, Solver, live_only,
};

use crate::ini::Ini;
use crate::run::{Ended, run};

pub use crate::check::DOCUMENTED_VERSION;

/// What the operator configured.
#[derive(Debug, Clone)]
pub struct Config {
    /// The `astap_cli` binary.
    pub program: PathBuf,
    /// The star database directory.
    pub database_dir: PathBuf,
    /// A database name such as `d50`; it overrides the order of preference
    /// but not the checks.
    pub database: Option<String>,
    /// The image height in degrees.
    pub field_height_degrees: Option<f64>,
    /// Where each attempt's new directory goes.
    pub scratch_root: PathBuf,
    /// How long `-h` may take at startup.
    pub help_limit: Duration,
}

impl Config {
    /// No database name, no field height, the system's temporary directory
    /// for scratch space and ten seconds for `-h`.
    pub fn new(program: impl Into<PathBuf>, database_dir: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            database_dir: database_dir.into(),
            database: None,
            field_height_degrees: None,
            scratch_root: std::env::temp_dir(),
            help_limit: Duration::from_secs(10),
        }
    }
}

/// What one solve did, for the operator (section 6 of the document).
#[derive(Debug, Clone, PartialEq)]
pub struct SolveReport {
    pub outcome: SolveOutcome,
    /// Every `WARNING=` of the `.ini`, also when the solve failed.
    pub warnings: Vec<String>,
    /// `None` if the process did not exit by itself or did not run.
    pub exit_code: Option<i32>,
    /// The database and field height the solve used; `None` if nothing ran.
    pub database: Option<String>,
    pub field_height_degrees: Option<f64>,
}

impl SolveReport {
    fn without_run(outcome: SolveOutcome) -> Self {
        Self {
            outcome,
            warnings: Vec::new(),
            exit_code: None,
            database: None,
            field_height_degrees: None,
        }
    }
}

#[derive(Debug)]
struct Ready {
    version: String,
    database: String,
    field_height_degrees: f64,
}

#[derive(Debug)]
struct Inner {
    config: Config,
    ready: Result<Ready, String>,
    warnings: Vec<String>,
    /// The cancel flag of the solve that is running, if any.
    running: Mutex<Option<Arc<AtomicBool>>>,
}

/// The solver. Cheap to clone; clones share one running solve.
#[derive(Debug, Clone)]
pub struct Astap {
    inner: Arc<Inner>,
}

impl Astap {
    /// Runs the startup check. It always returns: if the check fails, the
    /// solver reports itself unavailable and says why.
    pub async fn start(config: Config) -> Self {
        let for_check = config.clone();
        let checked = tokio::task::spawn_blocking(move || check::check(&for_check))
            .await
            .unwrap_or_else(|_| Err("the startup check did not finish".to_string()));
        let (ready, warnings) = match checked {
            Ok(found) => (
                Ok(Ready {
                    version: found.version,
                    database: found.database,
                    field_height_degrees: found.field_height_degrees,
                }),
                found.warnings,
            ),
            Err(reason) => (Err(reason), Vec::new()),
        };
        Self {
            inner: Arc::new(Inner {
                config,
                ready,
                warnings,
                running: Mutex::new(None),
            }),
        }
    }

    /// Warnings from the startup check, such as an unexpected version.
    pub fn warnings(&self) -> &[String] {
        &self.inner.warnings
    }

    /// The version the binary printed, if it was identified.
    pub fn version(&self) -> Option<&str> {
        self.inner.ready.as_ref().ok().map(|r| r.version.as_str())
    }

    /// Solves and says everything it learned.
    pub async fn solve_report(&self, file: &Path, hint: SolveHint) -> SolveReport {
        let ready = match &self.inner.ready {
            Ok(ready) => ready,
            Err(reason) => {
                return SolveReport::without_run(SolveOutcome::Failed {
                    reason: format!("solving is unavailable: {reason}"),
                });
            }
        };
        if hint.radius.get() <= 0.0 || hint.radius.get() > 180.0 {
            return SolveReport::without_run(SolveOutcome::Failed {
                reason: format!(
                    "the search radius {} degrees is not between 0 and 180",
                    hint.radius.get()
                ),
            });
        }
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut running = self
                .inner
                .running
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if running.is_some() {
                return SolveReport::without_run(SolveOutcome::Failed {
                    reason: "a solve is already running".to_string(),
                });
            }
            *running = Some(cancel.clone());
        }
        // If the caller stops waiting, the process is killed rather than left
        // to run to its limit.
        let guard = Attempt {
            cancel: cancel.clone(),
        };
        let inner = self.inner.clone();
        let file = file.to_path_buf();
        let database = ready.database.clone();
        let field = ready.field_height_degrees;
        let report = tokio::task::spawn_blocking(move || {
            // The slot is freed by the worker, after the process has been
            // killed and waited for, and not by a caller that stopped waiting.
            let _slot = Slot {
                inner: inner.clone(),
            };
            // Looked at here: a stalled disk must not hold the caller's
            // thread.
            if !file.is_file() {
                return SolveReport::without_run(SolveOutcome::Failed {
                    reason: format!("{} is not a file", local(&file)),
                });
            }
            attempt(&inner.config, &database, field, &file, hint, &cancel)
        })
        .await
        .unwrap_or_else(|_| {
            SolveReport::without_run(SolveOutcome::Failed {
                reason: "the solve task stopped unexpectedly".to_string(),
            })
        });
        drop(guard);
        report
    }
}

/// Stops the process on drop if it still runs. It does not free the slot: the
/// worker does that once the process is gone.
struct Attempt {
    cancel: Arc<AtomicBool>,
}

impl Drop for Attempt {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
}

/// Frees the running slot on drop, held by the blocking worker so that the
/// next solve starts only after the process was killed and waited for (also
/// when the worker panics).
struct Slot {
    inner: Arc<Inner>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        *self
            .inner
            .running
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
    }
}

impl Solver for Astap {
    fn availability(&self) -> Availability {
        match &self.inner.ready {
            Ok(_) => Availability::Available,
            Err(reason) => Availability::Unavailable {
                reason: reason.clone(),
            },
        }
    }

    async fn solve(&self, file: &Path, hint: SolveHint) -> SolveOutcome {
        self.solve_report(file, hint).await.outcome
    }

    /// Stops the solve that is running; with none, it does nothing and the
    /// next solve is not affected.
    async fn cancel(&self) {
        let running = self
            .inner
            .running
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(flag) = running.as_ref() {
            flag.store(true, Ordering::SeqCst);
        }
    }
}

/// A new, empty directory, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(root: &Path) -> std::io::Result<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        loop {
            let path = root.join(format!(
                "postvorta-solve-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self(path)),
                // Left by an earlier process with the same id: never reused.
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A path of this computer, which can name the operator.
fn local(path: &Path) -> String {
    live_only(path.display())
}

/// The report with `reason` as its failure and the start of stderr beside it.
fn with_reason(mut report: SolveReport, stderr: &[u8], reason: String) -> SolveReport {
    let tail = String::from_utf8_lossy(stderr);
    let tail = tail.trim();
    let reason = if tail.is_empty() {
        reason
    } else {
        let start: String = tail.chars().take(300).collect();
        format!("{reason}; stderr began: {}", live_only(start))
    };
    report.outcome = SolveOutcome::Failed { reason };
    report
}

/// Blocks until the solve ends.
fn attempt(
    config: &Config,
    database: &str,
    field: f64,
    file: &Path,
    hint: SolveHint,
    cancel: &AtomicBool,
) -> SolveReport {
    let fail = |reason: String| SolveReport {
        outcome: SolveOutcome::Failed { reason },
        warnings: Vec::new(),
        exit_code: None,
        database: Some(database.to_string()),
        field_height_degrees: Some(field),
    };
    let scratch = match Scratch::new(&config.scratch_root) {
        Ok(scratch) => scratch,
        Err(error) => {
            return SolveReport::without_run(SolveOutcome::Failed {
                reason: format!(
                    "cannot make a scratch directory in {}: {error}",
                    local(&config.scratch_root)
                ),
            });
        }
    };
    let base = scratch.0.join("solve");
    let ini_path = base.with_extension("ini");

    // Never `-update`: the frame is not modified.
    let mut command = Command::new(&config.program);
    command
        .arg("-f")
        .arg(file)
        .arg("-fov")
        .arg(field.to_string())
        .arg("-r")
        .arg(hint.radius.get().to_string())
        .arg("-d")
        .arg(&config.database_dir)
        .arg("-D")
        .arg(database)
        .arg("-o")
        .arg(&base);
    if let Some(position) = hint.position {
        command
            .arg("-ra")
            .arg(position.ra().get().to_string())
            .arg("-spd")
            .arg((position.dec().get() + 90.0).to_string());
    }

    let ended = run(command, hint.time_limit, cancel);
    let mut report = SolveReport {
        outcome: SolveOutcome::TimedOut,
        warnings: Vec::new(),
        exit_code: None,
        database: Some(database.to_string()),
        field_height_degrees: Some(field),
    };
    let (status, stderr) = match ended {
        Ended::Exited { status, stderr, .. } => (status, stderr),
        // Whatever files it left are ignored.
        Ended::TimedOut => return report,
        Ended::Canceled => {
            report.outcome = SolveOutcome::Canceled;
            return report;
        }
        Ended::CouldNotStart(error) => {
            return fail(format!("cannot run {}: {error}", local(&config.program)));
        }
        Ended::WaitFailed(error) => {
            return fail(format!("waiting for the solver failed: {error}"));
        }
    };
    // A cancel that came as the process ended still discards the result.
    if cancel.load(Ordering::SeqCst) {
        report.outcome = SolveOutcome::Canceled;
        return report;
    }
    report.exit_code = status.code();
    let Some(code) = status.code() else {
        return fail(format!("the solver ended without an exit code ({status})"));
    };
    let bytes = match fs::read(&ini_path) {
        Ok(bytes) => bytes,
        Err(error) => {
            return with_reason(
                report,
                &stderr,
                format!("exit code {code}, and no .ini file was written: {error}"),
            );
        }
    };
    let parsed = match ini::parse(&bytes) {
        Ok(parsed) => parsed,
        Err(why) => return with_reason(report, &stderr, format!("exit code {code}; {why}")),
    };
    match parsed {
        Ini::Solved {
            ra_degrees,
            dec_degrees,
            scale_degrees,
            warnings,
        } => {
            report.warnings = warnings.clone();
            if code != 0 {
                return with_reason(
                    report,
                    &stderr,
                    format!("the .ini says solved but the exit code is {code}"),
                );
            }
            let center = Hours::new(ra_degrees / 15.0)
                .zip(Degrees::new(dec_degrees))
                .and_then(|(ra, dec)| J2000::new(ra, dec));
            match (center, Degrees::new(scale_degrees)) {
                (Some(center), Some(scale)) => {
                    report.outcome = SolveOutcome::Solved(Solution {
                        center,
                        scale,
                        warnings,
                    });
                    report
                }
                _ => with_reason(
                    report,
                    &stderr,
                    "the solved position is not usable".to_string(),
                ),
            }
        }
        Ini::NotSolved { errors, warnings } => {
            report.warnings = warnings;
            let outcome = match (errors.as_slice(), code) {
                ([], 1) => Some(SolveOutcome::NoSolution),
                ([error], 1 | 2)
                    if error
                        .trim_end_matches('.')
                        .eq_ignore_ascii_case("not enough stars") =>
                {
                    Some(SolveOutcome::NotEnoughStars)
                }
                _ => None,
            };
            match outcome {
                Some(outcome) => {
                    report.outcome = outcome;
                    report
                }
                None if errors.is_empty() => with_reason(
                    report,
                    &stderr,
                    format!("exit code {code} with PLTSOLVD=F and no cause given"),
                ),
                None => with_reason(
                    report,
                    &stderr,
                    format!(
                        "ASTAP reported {} with exit code {code}",
                        live_only(format!("{:?}", errors.join(" ")))
                    ),
                ),
            }
        }
    }
}
