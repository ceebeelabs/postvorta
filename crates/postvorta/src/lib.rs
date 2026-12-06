//! The Postvorta binary's parts: where it keeps its files, its configuration,
//! the instance lock and the log (ADR 0036). The binary is a library too so
//! that tests can reach them. [`wiring`] puts the capture path together.

pub mod config;
mod lock;
mod log;
pub mod wiring;

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use config::{Config, ConfigError};
use lock::InstanceLock;
use log::{Event, Log};

/// Under the user's home: configuration, locks and, later, the token.
const SUPPORT: &str = "Library/Application Support/Postvorta";
const LOGS: &str = "Library/Logs/Postvorta";
const CONFIG: &str = "config.toml";

/// A core that has started. The instance lock is held while it lives.
#[derive(Debug)]
pub struct Running {
    pub config: Config,
    _lock: InstanceLock,
    _log: Log,
}

/// Why the core does not start.
#[derive(Debug)]
pub enum StartError {
    /// A folder or file of ours could not be made or opened.
    Files(PathBuf, io::Error),
    AlreadyRunning,
    ConfigUnreadable(PathBuf, io::Error),
    ConfigRefused(PathBuf, ConfigError),
}

impl fmt::Display for StartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Files(path, error) => write!(f, "could not use {}: {error}", path.display()),
            Self::AlreadyRunning => f.write_str("another Postvorta is running for this user"),
            Self::ConfigUnreadable(path, error) => write!(
                f,
                "could not read the configuration {}: {error}",
                path.display()
            ),
            Self::ConfigRefused(path, error) => {
                write!(f, "configuration {}: {error}", path.display())
            }
        }
    }
}

impl std::error::Error for StartError {}

/// Opens the log, takes the instance lock and reads the configuration, from
/// `config_file` or the default place under `home`. The data root is looked
/// at and left as it is.
pub fn start(home: &Path, config_file: Option<&Path>) -> Result<Running, StartError> {
    let support = home.join(SUPPORT);
    let logs = home.join(LOGS);
    for folder in [&support, &logs] {
        fs::create_dir_all(folder).map_err(|error| StartError::Files(folder.clone(), error))?;
    }
    let cannot_log = |error| StartError::Files(logs.clone(), error);
    let mut log = Log::open(&logs).map_err(cannot_log)?;
    log.write(Event::Started).map_err(cannot_log)?;

    // A log line that cannot be written on the way to a refusal does not
    // change the refusal, which the caller shows.
    let lock = match InstanceLock::acquire(&support) {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            let _ = log.write(Event::AlreadyRunning);
            return Err(StartError::AlreadyRunning);
        }
        Err(error) => {
            let _ = log.write(Event::LockFailed(error.kind()));
            return Err(StartError::Files(support, error));
        }
    };

    let path = config_file.map_or_else(|| support.join(CONFIG), Path::to_path_buf);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => {
            let _ = log.write(Event::ConfigUnreadable(error.kind()));
            return Err(StartError::ConfigUnreadable(path, error));
        }
    };
    let config = match Config::parse(&text) {
        Ok(config) => config,
        Err(error) => {
            let _ = log.write(Event::ConfigRefused(&error));
            return Err(StartError::ConfigRefused(path, error));
        }
    };
    log.write(Event::ConfigRead).map_err(cannot_log)?;

    Ok(Running {
        config,
        _lock: lock,
        _log: log,
    })
}
