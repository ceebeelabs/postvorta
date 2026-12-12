//! The startup check (docs/04-plate-solving.md, section 3).

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::{fs, io};

use postvorta_model::live_only;

use crate::run::{Ended, run};
use crate::{Config, local};

/// The version the document was written against.
pub const DOCUMENTED_VERSION: &str = "2026.11.01";
const VERSION_PREFIX: &str = "ASTAP astrometric solver version CLI-";

/// A star database ASTAP can use, in the order the document picks from.
struct Known {
    name: &'static str,
    /// Field heights, in degrees, the database is for.
    low: f64,
    high: f64,
    /// Whether `low` itself is outside the range (W08: "over 20").
    low_open: bool,
    extension: &'static str,
    files: usize,
}

const DATABASES: [Known; 6] = [
    Known {
        name: "d80",
        low: 0.15,
        high: 6.0,
        low_open: false,
        extension: "1476",
        files: 1476,
    },
    Known {
        name: "d50",
        low: 0.2,
        high: 6.0,
        low_open: false,
        extension: "1476",
        files: 1476,
    },
    Known {
        name: "d20",
        low: 0.3,
        high: 6.0,
        low_open: false,
        extension: "1476",
        files: 1476,
    },
    Known {
        name: "d05",
        low: 0.6,
        high: 6.0,
        low_open: false,
        extension: "1476",
        files: 1476,
    },
    Known {
        name: "g05",
        low: 3.0,
        high: 20.0,
        low_open: false,
        extension: "290",
        files: 290,
    },
    Known {
        name: "w08",
        low: 20.0,
        high: 180.0,
        low_open: true,
        extension: "001",
        files: 1,
    },
];

impl Known {
    fn suits(&self, field: f64) -> bool {
        let above = if self.low_open {
            field > self.low
        } else {
            field >= self.low
        };
        above && field <= self.high
    }

    /// How many files named `<name>_<area>.<extension>` are in `directory`,
    /// or why they cannot be counted.
    fn count(&self, directory: &Path) -> Result<usize, String> {
        let unreadable = |error| format!("cannot read {}: {error}", local(directory));
        let entries = fs::read_dir(directory).map_err(unreadable)?;
        self.count_among(entries.map(|entry| entry.map(|entry| entry.path())))
            .map_err(unreadable)
    }

    /// How many of `entries` are area files of this database. Names are
    /// compared ignoring case. An entry that is an error is not skipped: what
    /// is left would be counted as if it were all there is.
    fn count_among(&self, entries: impl Iterator<Item = io::Result<PathBuf>>) -> io::Result<usize> {
        let prefix = format!("{}_", self.name);
        let suffix = format!(".{}", self.extension);
        let mut count = 0;
        for entry in entries {
            let path = entry?;
            let Some(name) = path.file_name() else {
                continue;
            };
            let name = name.to_string_lossy().to_lowercase();
            let area = name
                .strip_prefix(&prefix)
                .and_then(|rest| rest.strip_suffix(&suffix));
            // `metadata` follows links; a directory or a dangling link is not
            // an area file.
            if area.is_some_and(|a| !a.is_empty()) && fs::metadata(&path).is_ok_and(|m| m.is_file())
            {
                count += 1;
            }
        }
        Ok(count)
    }
}

/// What the check found.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Checked {
    pub version: String,
    pub database: String,
    pub field_height_degrees: f64,
    pub warnings: Vec<String>,
}

/// Blocks while it runs `-h`. The error is the reason solving is unavailable.
pub(crate) fn check(config: &Config) -> Result<Checked, String> {
    let (version, warnings) = identify(config)?;

    let field = config.field_height_degrees.ok_or_else(|| {
        "the field height is not configured: set field_height_degrees, or focal_length_mm \
         together with the camera's pixel size and height"
            .to_string()
    })?;
    if !(field.is_finite() && field > 0.0 && field < 180.0) {
        return Err(format!(
            "the field height {field} degrees is not between 0 and 180"
        ));
    }

    let candidates: Vec<&Known> = match &config.database {
        Some(wanted) => {
            let name = wanted.to_lowercase();
            let known = DATABASES.iter().find(|d| d.name == name).ok_or_else(|| {
                format!(
                    "the configured database {} is not one of {}",
                    live_only(format!("{wanted:?}")),
                    DATABASES.map(|d| d.name).join(", ")
                )
            })?;
            vec![known]
        }
        None => DATABASES.iter().collect(),
    };
    let mut why = Vec::new();
    let mut suited = Vec::new();
    for database in candidates {
        if !database.suits(field) {
            why.push(format!("{} does not cover {field} degrees", database.name));
            continue;
        }
        suited.push(database.name);
        match database.count(&config.database_dir) {
            Ok(n) if n == database.files => {
                return Ok(Checked {
                    version,
                    database: database.name.to_string(),
                    field_height_degrees: field,
                    warnings,
                });
            }
            Ok(n) => why.push(format!(
                "{} has {n} of {} area files",
                database.name, database.files
            )),
            Err(reason) => why.push(reason),
        }
    }
    Err(format!(
        "no usable star database in {} for a field {field} degrees high; databases that suit \
         it: {}; {}",
        local(&config.database_dir),
        if suited.is_empty() {
            "none".to_string()
        } else {
            suited.join(", ")
        },
        why.join("; ")
    ))
}

/// Runs `-h`. Returns the version and any warning about it.
fn identify(config: &Config) -> Result<(String, Vec<String>), String> {
    let path = &config.program;
    if !path.exists() {
        return Err(format!("the solver is not at {}", local(path)));
    }
    let mut command = std::process::Command::new(path);
    command.arg("-h");
    let (stdout, stderr) = match run(command, config.help_limit, &AtomicBool::new(false)) {
        Ended::Exited { stdout, stderr, .. } => (stdout, stderr),
        Ended::TimedOut => {
            return Err(format!(
                "{} -h did not answer within {} s; it was stopped",
                local(path),
                config.help_limit.as_secs_f64()
            ));
        }
        Ended::CouldNotStart(error) => {
            return Err(format!("cannot run {}: {error}", local(path)));
        }
        Ended::WaitFailed(error) => {
            return Err(format!("waiting for {} -h failed: {error}", local(path)));
        }
        Ended::Canceled => return Err("the check was canceled".to_string()),
    };
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&stdout),
        String::from_utf8_lossy(&stderr)
    );
    let version = text
        .lines()
        .find_map(|line| line.trim().strip_prefix(VERSION_PREFIX))
        .map(|rest| rest.trim().to_string())
        .filter(|version| !version.is_empty())
        .ok_or_else(|| {
            format!(
                "{} is not supported: -h did not print a line starting {VERSION_PREFIX:?}, \
                 so it is not identified as the command-line build",
                local(path)
            )
        })?;
    let mut warnings = Vec::new();
    if version != DOCUMENTED_VERSION {
        warnings.push(format!(
            "the solver is version {version}; the behavior Postvorta relies on was read from \
             {DOCUMENTED_VERSION}"
        ));
    }
    Ok((version, warnings))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Issue #518: a directory that could not be read to its end is not
    /// counted, so it is not reported as holding too few area files.
    #[test]
    fn a_count_with_an_unreadable_entry_fails() {
        let w08 = DATABASES.iter().find(|d| d.name == "w08").unwrap();
        let unreadable = io::Error::new(io::ErrorKind::PermissionDenied, "entry unreadable");
        let failed = w08.count_among([Err(unreadable)].into_iter());
        assert_eq!(failed.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }
}
