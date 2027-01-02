//! A fake solver program (ADR 0034), standing in for `astap_cli`.
//!
//! The program is `fake-solver.sh`, run under the name `astap_cli` from a
//! directory of its own, where it finds its script and records its calls. A
//! test of any crate gets its path from [`FakeSolver::program`] and passes it
//! wherever a solver's path goes. Unix only.
//!
//! It encodes our assumptions and shows nothing about ASTAP. The options `-h`
//! and `-o`, the version line, the `.ini` keys and the exit codes follow
//! docs/04-plate-solving.md, section 1, which was read from ASTAP's
//! documentation and an unofficial source mirror, not from a run.
//!
//! - `-h`, or no arguments, prints the help line and exits 0.
//! - Any other call takes the next scripted [`Run`]; `<base>.ini` is written
//!   for `-o <base>`.
//! - The script's own errors (nothing scripted, no `-o`, a file it cannot
//!   write) exit 64, which is not one of ASTAP's documented codes.
//! - After [`FakeSolver::say_on_stderr`], a solving call writes that text to
//!   stderr.
//! - After [`FakeSolver::flood_output`], a solving call writes
//!   [`FLOOD_BYTES`] to stdout and then as many to stderr before anything
//!   else.
//! - Every call's arguments and process id are recorded.
//!
//! The `.ini` fixtures `solved.ini`, `no-solution.ini` and
//! `not-enough-stars.ini` were written by hand from the same section; no
//! solver produced them. The two `-real-form` fixtures are what `astap_cli`
//! CLI-2026.12.12 wrote on the bench (#74), except for the `CMDLINE=` paths. Their positions and scale are made up. The number format,
//! the line endings and the order of the lines are not confirmed, so no
//! client may depend on them without a check against ASTAP.

use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

const SCRIPT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/src/solver/fake-solver.sh");

/// What `-h` prints unless a test sets another line.
pub const VERSION_LINE: &str = "ASTAP astrometric solver version CLI-2026.11.01";
/// How much each of stdout and stderr gets after [`FakeSolver::flood_output`].
pub const FLOOD_BYTES: usize = 4 * 1024 * 1024;
/// A solved field.
pub const SOLVED_INI: &[u8] = include_bytes!("../../tests/fixtures/solver/solved.ini");
/// No solution, with no cause given.
pub const NO_SOLUTION_INI: &[u8] = include_bytes!("../../tests/fixtures/solver/no-solution.ini");
/// No solution, with a cause in `ERROR=`.
pub const NOT_ENOUGH_STARS_INI: &[u8] =
    include_bytes!("../../tests/fixtures/solver/not-enough-stars.ini");

/// A solved field in the form `astap_cli` CLI-2026.12.12 wrote (bench run,
/// #74): numbers with a leading space and a three-digit exponent, and a
/// `WARNING=` line. Only the `CMDLINE=` paths were replaced.
pub const SOLVED_REAL_FORM_INI: &[u8] =
    include_bytes!("../../tests/fixtures/solver/solved-real-form.ini");
/// No solution, as the same build wrote it: it starts with an empty line and
/// carries a `WARNING=` line. Only the `CMDLINE=` paths were replaced.
pub const NO_SOLUTION_REAL_FORM_INI: &[u8] =
    include_bytes!("../../tests/fixtures/solver/no-solution-real-form.ini");

/// What one solving call does.
#[derive(Debug, Clone, PartialEq)]
pub struct Run {
    /// The exact bytes of the `.ini`, which may be empty or cut short; `None`
    /// writes no file.
    pub ini: Option<Vec<u8>>,
    /// Not used when the run hangs.
    pub exit_code: u8,
    /// Whether the program stays, after writing the file, until it is killed.
    /// It gives up after ten minutes, so that a failed test leaves nothing
    /// behind for good.
    pub hang: bool,
}

impl Run {
    /// Writes `ini` and exits with `exit_code`.
    pub fn new(ini: &[u8], exit_code: u8) -> Self {
        Self {
            ini: Some(ini.to_vec()),
            exit_code,
            hang: false,
        }
    }
}

/// One fake solver, in a directory removed on drop.
///
/// Script it before the program is started. A script set while a call runs
/// is safe: the call keeps the one it began with. A setup step that fails
/// panics.
#[derive(Debug)]
pub struct FakeSolver {
    directory: PathBuf,
    /// How many scripts were set; each has a directory of its own.
    scripts: AtomicU32,
}

impl FakeSolver {
    /// A solver that answers `-h` with [`VERSION_LINE`] and has no run
    /// scripted.
    pub fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let directory = loop {
            let path = std::env::temp_dir().join(format!(
                "postvorta-fake-solver-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => break path,
                // Left behind by an earlier process with the same id.
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => panic!("{}: {error}", path.display()),
            }
        };
        let solver = Self {
            directory,
            scripts: AtomicU32::new(0),
        };
        // A link, not a copy: running a file that was just written can fail
        // while another thread's child still holds it open for writing.
        symlink(SCRIPT, solver.program()).expect("link the fake solver");
        fs::create_dir(solver.directory.join("calls")).expect("the fake's directories");
        fs::create_dir(solver.directory.join("scripts")).expect("the fake's directories");
        solver.set_help_line(VERSION_LINE);
        solver
    }

    /// The path to run.
    pub fn program(&self) -> PathBuf {
        self.directory.join("astap_cli")
    }

    /// The solving calls from now on take these in turn; the last repeats.
    ///
    /// Each script gets directories of its own and nothing is cleared, so a
    /// call of an earlier script that is still alive, such as a dropped
    /// solve's, never loses its files under it.
    pub fn script(&self, runs: &[Run]) {
        let number = self.scripts.fetch_add(1, Ordering::SeqCst) + 1;
        let script = self.directory.join("scripts").join(number.to_string());
        for name in ["", "runs", "solves"] {
            fs::create_dir(script.join(name)).expect("the fake's directories");
        }
        for (index, run) in runs.iter().enumerate() {
            let path = script.join("runs").join((index + 1).to_string());
            fs::create_dir(&path).expect("a run's directory");
            write(&path.join("code"), format!("{}\n", run.exit_code));
            if let Some(ini) = &run.ini {
                write(&path.join("ini"), ini);
            }
            if run.hang {
                write(&path.join("hang"), "");
            }
        }
        // Renamed into place, so that a call never reads half a number.
        let pending = self.directory.join("current.new");
        write(&pending, format!("{number}\n"));
        fs::rename(&pending, self.directory.join("current")).expect("select the script");
    }

    /// What `-h` prints from now on, such as the line of another program.
    pub fn set_help_line(&self, line: &str) {
        write(&self.directory.join("help"), format!("{line}\n"));
    }

    /// From now on `-h` prints nothing and stays until it is killed.
    pub fn hang_on_help(&self) {
        write(&self.directory.join("help-hangs"), "");
    }

    /// From now on a solving call writes `text` to stderr.
    pub fn say_on_stderr(&self, text: &str) {
        write(&self.directory.join("stderr"), text);
    }

    /// From now on a solving call first fills stdout and then stderr with
    /// [`FLOOD_BYTES`] of zeros each.
    pub fn flood_output(&self) {
        write(&self.directory.join("flood"), "");
    }

    /// The arguments of every call so far, in the order the calls started,
    /// without the program's path. A call appears once it has recorded them.
    pub fn calls(&self) -> Vec<Vec<OsString>> {
        (1..)
            .map(|n: u32| self.directory.join("calls").join(n.to_string()))
            .take_while(|call| call.is_dir())
            .filter_map(|call| fs::read(call.join("arguments")).ok())
            .map(|bytes| {
                // Each argument ends in a NUL, which no argument can hold.
                bytes
                    .split_inclusive(|&byte| byte == 0)
                    .map(|word| OsString::from_vec(word[..word.len() - 1].to_vec()))
                    .collect()
            })
            .collect()
    }
}

impl FakeSolver {
    /// The process id of every call that has recorded one, in the order the
    /// calls started; a call that has not recorded its id yet is left out.
    pub fn pids(&self) -> Vec<u32> {
        (1..)
            .map(|n: u32| self.directory.join("calls").join(n.to_string()))
            .take_while(|call| call.is_dir())
            .filter_map(|call| fs::read_to_string(call.join("pid")).ok())
            .filter_map(|text| text.trim().parse().ok())
            .collect()
    }
}

impl Default for FakeSolver {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for FakeSolver {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}

fn write(path: &Path, contents: impl AsRef<[u8]>) {
    fs::write(path, contents).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
}
