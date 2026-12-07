//! The guider's calibration record (ADR 0016), kept in one small file so that
//! it outlives a restart of the core. It is not part of a session: the
//! calibration belongs to the equipment.

use std::fs::{self, File};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};

use postvorta_model::{CalibrationRecord, CalibrationStore, PierSide};
use serde::{Deserialize, Serialize};

const NAME: &str = "calibration.json";
const VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    version: u32,
    profile: String,
    pier_side: Side,
    data: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Side {
    West,
    East,
}

/// The record's file in one folder, which must exist.
pub struct CalibrationFile {
    folder: PathBuf,
}

impl CalibrationFile {
    pub fn in_folder(folder: &Path) -> Self {
        Self {
            folder: folder.to_owned(),
        }
    }

    fn path(&self) -> PathBuf {
        self.folder.join(NAME)
    }

    /// Makes the names in the folder durable.
    fn sync_folder(&self) -> io::Result<()> {
        File::open(&self.folder)?.sync_all()
    }

    /// Written beside the record, synced and then renamed over it, so that a
    /// stop leaves the old record or the new one, never a part of one.
    fn replace(&self, bytes: &[u8]) -> io::Result<()> {
        let part = self.folder.join(format!("{NAME}.part"));
        let mut file = File::create(&part)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&part, self.path())?;
        self.sync_folder()
    }
}

impl CalibrationStore for CalibrationFile {
    fn load(&self) -> Result<Option<CalibrationRecord>, String> {
        let bytes = match fs::read(self.path()) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("{NAME}: {error}")),
        };
        let stored: Stored =
            serde_json::from_slice(&bytes).map_err(|error| format!("{NAME}: {error}"))?;
        if stored.version != VERSION {
            return Err(format!("{NAME}: unknown version {}", stored.version));
        }
        Ok(Some(CalibrationRecord {
            profile: stored.profile,
            pier_side: match stored.pier_side {
                Side::West => PierSide::West,
                Side::East => PierSide::East,
            },
            data: stored.data,
        }))
    }

    fn save(&self, record: &CalibrationRecord) -> Result<(), String> {
        let stored = Stored {
            version: VERSION,
            profile: record.profile.clone(),
            pier_side: match record.pier_side {
                PierSide::West => Side::West,
                PierSide::East => Side::East,
            },
            data: record.data.clone(),
        };
        serde_json::to_vec(&stored)
            .map_err(io::Error::from)
            .and_then(|bytes| self.replace(&bytes))
            .map_err(|error| format!("{NAME}: {error}"))
    }

    fn remove(&self) -> Result<(), String> {
        match fs::remove_file(self.path()) {
            Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
            // Synced also when it was gone: an earlier sync may have failed.
            _ => self.sync_folder(),
        }
        .map_err(|error| format!("{NAME}: {error}"))
    }
}
