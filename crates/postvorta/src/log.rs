//! The log file.
//!
//! Logs never hold serials, the token, FITS header values (device, target and
//! filter names among them), site coordinates or raw protocol messages
//! (docs/07-architecture.md, section 10). So nothing here takes free text: a
//! line is made from an [`Event`], and a new event carries only what is safe
//! to write.
//!
//! A file that has grown large is moved aside by [`rotate`] at a start.

use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::net::SocketAddr;
use std::path::Path;
use std::time::{Duration, SystemTime};

use postvorta_store::journal::Left;

use crate::config::ConfigError;
use crate::token::TokenError;

const NAME: &str = "postvorta.log";
/// Where [`rotate`] puts the log it moves aside.
const OLD: &str = "postvorta.log.1";
/// The size at which a log is moved aside: a choice. A line is short and few
/// are written in a run, so this holds many runs.
const LIMIT: u64 = 1 << 20;

pub(crate) enum Event<'a> {
    Started,
    /// [`rotate`] failed.
    NotRotated(ErrorKind),
    AlreadyRunning,
    LockFailed(ErrorKind),
    ConfigUnreadable(ErrorKind),
    /// Written as [`ConfigError::for_log`] gives it.
    ConfigRefused(&'a ConfigError),
    ConfigRead,
    /// The listen address names no device and no `host_names` are set.
    NoHostNames,
    /// Written as [`TokenError::for_log`] gives it.
    TokenFailed(&'a TokenError),
    ListenFailed(ErrorKind),
    /// A loopback address and a port.
    Listening(SocketAddr),
    /// An address other devices can reach, and a port.
    ListeningOnNetwork(SocketAddr),
    /// `host_names` is set and the address is loopback: the names reach
    /// nothing until `listen` opens the core to other devices.
    HostNamesOnLoopback,
    /// A signal asked the core to quit.
    Quit,
    /// The wait for the journals ran out with this many records unwritten.
    Unwritten(usize, Duration),
    /// The wait for the work under way ran out: frame commits still going on,
    /// and steps recorded as unknown.
    Unfinished(Left, Duration),
    /// caffeinate could not be started.
    AwakeNotStarted(ErrorKind),
    /// caffeinate ended early, with its exit status as the system words it.
    AwakeEndedEarly(String),
    /// Whether caffeinate runs could not be found out.
    AwakeUnknown(ErrorKind),
    /// caffeinate runs again after a failure.
    AwakeRecovered,
}

/// Moves a log in `folder` that has reached [`LIMIT`] aside, over the one
/// moved before. Only a regular file is moved: a link the operator put there is
/// left. Only the holder of the instance lock may call this, before it starts
/// anything that writes the log, so that two never move it at once.
pub(crate) fn rotate(folder: &Path) -> io::Result<()> {
    let log = folder.join(NAME);
    match fs::symlink_metadata(&log) {
        Ok(found) if found.is_file() && found.len() >= LIMIT => fs::rename(log, folder.join(OLD)),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[derive(Debug)]
pub struct Log(File);

impl Log {
    /// Appends to the log in `folder`, which must exist.
    pub(crate) fn open(folder: &Path) -> io::Result<Self> {
        OpenOptions::new()
            .append(true)
            .create(true)
            .open(folder.join(NAME))
            .map(Self)
    }

    /// One line, in one write.
    pub(crate) fn write(&mut self, event: Event<'_>) -> io::Result<()> {
        // A clock that gives no time is said so, not replaced.
        let at = postvorta_store::journal::utc(SystemTime::now())
            .unwrap_or_else(|| "time-unknown".to_string());
        let what = match event {
            Event::Started => format!("started, version {}", env!("CARGO_PKG_VERSION")),
            Event::NotRotated(kind) => {
                format!("the log was not moved aside and goes on growing: {kind}")
            }
            Event::AlreadyRunning => "stopped: another instance holds the lock".to_string(),
            Event::LockFailed(kind) => format!("stopped: the instance lock failed: {kind}"),
            Event::ConfigUnreadable(kind) => {
                format!("stopped: the configuration file could not be read: {kind}")
            }
            Event::ConfigRefused(error) => format!("stopped: configuration: {}", error.for_log()),
            Event::ConfigRead => "configuration read".to_string(),
            Event::NoHostNames => {
                "stopped: the listen address names no device and `host_names` is not set"
                    .to_string()
            }
            Event::TokenFailed(error) => format!("stopped: the token: {}", error.for_log()),
            Event::ListenFailed(kind) => format!("stopped: could not listen: {kind}"),
            Event::Listening(address) => format!("listening on {address}"),
            Event::ListeningOnNetwork(address) => {
                format!("listening on {address}, reachable from the network, over plain HTTP")
            }
            Event::HostNamesOnLoopback => crate::server::HOST_NAMES_ON_LOOPBACK.to_string(),
            Event::Quit => "stopped: asked to by a signal".to_string(),
            Event::Unfinished(left, waited) => format!(
                "work under way after {} s: {} frame commits, {} steps recorded as unknown",
                waited.as_secs_f64(),
                left.commits,
                left.steps
            ),
            Event::Unwritten(records, waited) => format!(
                "journal records not written after {} s: {records}",
                waited.as_secs_f64()
            ),
            Event::AwakeNotStarted(kind) => {
                format!("the Mac is not kept awake: caffeinate could not be started: {kind}")
            }
            Event::AwakeEndedEarly(status) => {
                format!("the Mac is not kept awake: caffeinate ended early ({status})")
            }
            Event::AwakeRecovered => "the Mac is kept awake again: caffeinate runs".to_owned(),
            Event::AwakeUnknown(kind) => format!(
                "the Mac may not be kept awake: whether caffeinate runs is not known: {kind}"
            ),
        };
        self.0.write_all(format!("{at} {what}\n").as_bytes())
    }
}
