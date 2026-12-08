//! The Postvorta binary's parts: where it keeps its files, its configuration,
//! the instance lock and the log (ADR 0036), and the server and its token
//! (ADR 0032). The binary is a library too so that tests can reach them.
//! [`wiring`] puts the capture path together.

pub mod config;
mod lock;
mod log;
mod server;
mod token;
pub mod wiring;

use std::fmt;
use std::fs;
use std::io;
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};

use config::{Config, ConfigError};
use lock::InstanceLock;
use log::{Event, Log};
pub use token::TokenError;

/// Under the user's home: configuration, locks and the token.
const SUPPORT: &str = "Library/Application Support/Postvorta";
const LOGS: &str = "Library/Logs/Postvorta";
const CONFIG: &str = "config.toml";

/// A core that has started. The instance lock is held while it lives.
#[derive(Debug)]
pub struct Running {
    pub config: Config,
    support: PathBuf,
    logs: PathBuf,
    _lock: InstanceLock,
    log: Log,
}

/// Why the core does not start.
#[derive(Debug)]
pub enum StartError {
    /// A folder or file of ours could not be made or opened.
    Files(PathBuf, io::Error),
    AlreadyRunning,
    ConfigUnreadable(PathBuf, io::Error),
    ConfigRefused(PathBuf, ConfigError),
    NotLoopback(SocketAddr),
    Token(PathBuf, TokenError),
    Listen(SocketAddr, io::Error),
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
            Self::NotLoopback(address) => write!(
                f,
                "`listen` is {address}, which is not a loopback address; access from other \
                 devices is not built yet"
            ),
            Self::Token(path, error) => write!(f, "{}: {error}", path.display()),
            Self::Listen(address, error) => write!(f, "could not listen on {address}: {error}"),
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
        support,
        logs,
        _lock: lock,
        log,
    })
}

/// A server that listens and does not answer yet: [`Server::run`] does.
#[derive(Debug)]
pub struct Server {
    listener: TcpListener,
    address: SocketAddr,
    router: axum::Router,
}

impl Running {
    /// Listens where the configuration says, or on loopback, and makes the
    /// token if there is none.
    pub fn listen(&mut self) -> Result<Server, StartError> {
        let address = server::address(self.config.listen).map_err(|refused| {
            let _ = self.log.write(Event::NotLoopback);
            StartError::NotLoopback(refused)
        })?;
        if let Err(error) = token::read_or_create(&self.support) {
            let _ = self.log.write(Event::TokenFailed(&error));
            return Err(StartError::Token(token::path(&self.support), error));
        }
        let bound = TcpListener::bind(address).and_then(|listener| {
            listener.set_nonblocking(true)?;
            // The port chosen, if the configuration named 0.
            let address = listener.local_addr()?;
            Ok((listener, address))
        });
        let (listener, address) = match bound {
            Ok(bound) => bound,
            Err(error) => {
                let _ = self.log.write(Event::ListenFailed(error.kind()));
                return Err(StartError::Listen(address, error));
            }
        };
        self.log
            .write(Event::Listening(address))
            .map_err(|error| StartError::Files(self.logs.clone(), error))?;
        Ok(Server {
            listener,
            address,
            router: server::router(self.support.clone(), address.ip()),
        })
    }
}

impl Server {
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// Answers requests until the process ends.
    pub fn run(self) -> io::Result<()> {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(async {
                let listener = tokio::net::TcpListener::from_std(self.listener)?;
                axum::serve(listener, self.router).await
            })
    }
}

/// The token, made if there is none, or replaced by a new one if `rotate`.
/// It needs no configuration and no instance lock, so it works while the core
/// runs.
pub fn token(home: &Path, rotate: bool) -> Result<String, StartError> {
    let support = home.join(SUPPORT);
    fs::create_dir_all(&support).map_err(|error| StartError::Files(support.clone(), error))?;
    let token = if rotate {
        token::rotate(&support)
    } else {
        token::read_or_create(&support)
    };
    token
        .map(|token| token.reveal().to_string())
        .map_err(|error| StartError::Token(token::path(&support), error))
}
