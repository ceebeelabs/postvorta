//! The destination folders of ADR 0021 (docs/05-fits.md, section 6).

use std::fmt;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use postvorta_fits::{Expected, Kind};

use crate::fs::FileSystem;

/// Which operation [`make_durable`] failed at.
pub(crate) enum Unprepared {
    Create(io::Error),
    Sync(io::Error),
}

/// Makes the missing levels from the session directory down and syncs the
/// parent of every level, the levels that were there included, up to the data
/// root (ADR 0021). Returns the destination folder.
pub(crate) fn make_durable(
    files: &dyn FileSystem,
    session: &Path,
    folders: &[String],
) -> Result<PathBuf, Unprepared> {
    let mut destination = session.to_owned();
    let mut levels = vec![destination.clone()];
    for folder in folders {
        destination.push(folder);
        levels.push(destination.clone());
    }
    for level in &levels {
        match files.create_dir(level) {
            Err(error) if error.kind() != ErrorKind::AlreadyExists => {
                return Err(Unprepared::Create(error));
            }
            _ => {}
        }
        let parent = level.parent().unwrap_or(Path::new("."));
        files.sync_dir(parent).map_err(Unprepared::Sync)?;
    }
    Ok(destination)
}

/// Why a name or a setting cannot make a folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NameError {
    Empty,
    /// A target whose folder would be one the session uses itself.
    Reserved(String),
    /// Two names that map to the same folder, ignoring case.
    Collision(String, String),
    /// An exposure time or set temperature that is not a finite number.
    Number,
}

impl fmt::Display for NameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("an empty name makes no folder"),
            Self::Reserved(name) => {
                write!(f, "the target \"{name}\" maps to a name the session uses")
            }
            Self::Collision(first, second) => {
                write!(f, "\"{first}\" and \"{second}\" map to the same folder")
            }
            Self::Number => f.write_str("a folder name needs a finite number"),
        }
    }
}

impl std::error::Error for NameError {}

/// A name as a folder: `A-Z a-z 0-9 . _ -` are kept, every other character
/// becomes `-`, and so does each leading dot.
fn component(name: &str) -> Result<String, NameError> {
    let mut leading = true;
    let folder: String = name
        .chars()
        .map(|c| {
            leading &= c == '.';
            if !leading && (c.is_ascii_alphanumeric() || "._-".contains(c)) {
                c
            } else {
                '-'
            }
        })
        .collect();
    if folder.is_empty() {
        Err(NameError::Empty)
    } else {
        Ok(folder)
    }
}

fn target(name: &str) -> Result<String, NameError> {
    let folder = component(name)?;
    let lower = folder.to_ascii_lowercase();
    if lower == "quarantine" || lower == "unclaimed" || lower.starts_with("journal.") {
        return Err(NameError::Reserved(name.to_owned()));
    }
    Ok(folder)
}

/// Refuses, when a plan is configured, the target and filter names that could
/// not each have a folder of their own. A name given twice is one name.
pub fn check_names(targets: &[&str], filters: &[&str]) -> Result<(), NameError> {
    distinct(targets, target)?;
    distinct(filters, component)
}

fn distinct(
    names: &[&str],
    folder: fn(&str) -> Result<String, NameError>,
) -> Result<(), NameError> {
    let mut seen: Vec<(String, &str)> = Vec::new();
    for &name in names {
        let key = folder(name)?.to_ascii_lowercase();
        match seen.iter().find(|(other, _)| *other == key) {
            Some(&(_, first)) if first != name => {
                return Err(NameError::Collision(first.to_owned(), name.to_owned()));
            }
            Some(_) => {}
            None => seen.push((key, name)),
        }
    }
    Ok(())
}

/// A number in a folder name: the shortest decimal that reads back the same.
fn number(value: f64) -> Result<String, NameError> {
    if !value.is_finite() {
        return Err(NameError::Number);
    }
    // Adding zero turns -0 into 0.
    Ok((value + 0.0).to_string())
}

/// The folders below the session directory that a frame goes in, outermost
/// first.
pub fn destination(expected: &Expected) -> Result<Vec<String>, NameError> {
    let settings = || -> Result<String, NameError> {
        let set = match expected.set_temperature_celsius {
            Some(celsius) => number(celsius)?,
            None => "none".to_owned(),
        };
        Ok(format!("g{}_o{}_t{set}", expected.gain, expected.offset))
    };
    Ok(match &expected.kind {
        Kind::Light { filter, object } => {
            let filter = match filter {
                Some(filter) => component(filter.as_str())?,
                None => "nofilter".to_owned(),
            };
            vec![target(object.as_str())?, filter, "lights".to_owned()]
        }
        Kind::Dark => {
            let seconds = number(expected.exposure_seconds)?;
            vec![
                format!("dark_{seconds}s_{}", settings()?),
                "darks".to_owned(),
            ]
        }
        Kind::Bias => vec![format!("bias_{}", settings()?), "biases".to_owned()],
    })
}
