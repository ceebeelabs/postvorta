//! The Postvorta binary's parts: where it keeps its files, its configuration,
//! the instance lock and the log (ADR 0036), the server and its token (ADR
//! 0032), and the core's task that takes the interface's commands (ADR 0030,
//! ADR 0031). The binary is a library too so that tests can reach them.
//! [`wiring`] puts the capture path together.

mod commands;
pub mod config;
mod engine;
mod keep_awake;
mod lock;
mod log;
mod mounted;
mod preview;
mod server;
mod snapshot;
mod token;
pub mod wiring;

use std::fmt;
use std::fs;
use std::io;
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use commands::Commands;
use config::{Config, ConfigError};
use keep_awake::KeepAwake;
use lock::InstanceLock;
use log::{Event, Log};
pub use server::Limits;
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
            // A core killed while it was starting another program leaves the
            // lock held for that moment.
            Self::AlreadyRunning => f.write_str(
                "another Postvorta is running for this user; if you have just stopped it, \
                 try again in a moment",
            ),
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
    config: Arc<Config>,
    support: PathBuf,
    limits: Limits,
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
            config: Arc::new(self.config.clone()),
            support: self.support.clone(),
            limits: Limits::default(),
        })
    }
}

impl Server {
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// Other bounds on what clients may take than the usual ones.
    pub fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// Starts the core's task and answers requests until the process ends.
    pub fn run(self) -> io::Result<()> {
        // A new one at each start (ADR 0009).
        let run_id = token::random()?;
        // The support folder also holds the calibration record (ADR 0036).
        let calibration_folder = self.support.clone();
        let checker = token::Checker::start(self.support)?;
        let awake = KeepAwake::new(self.config.keep_awake.clone())?;
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(async {
                let listener = tokio::net::TcpListener::from_std(self.listener)?;
                let (commands, inbox) = Commands::new(run_id.clone());
                let previews = preview::Previews::new();
                let (core, snapshots) = engine::Engine::new(
                    self.config,
                    run_id,
                    commands.clone(),
                    inbox,
                    calibration_folder,
                    awake,
                    previews.clone(),
                );
                let ip = self.address.ip();
                let router =
                    server::router(checker, ip, commands, snapshots, previews, self.limits);
                // The server does not go on without its core, which would
                // leave the last state it published standing as the truth: a
                // core that ends or panics ends this. The core is not spawned,
                // because the compiler cannot show its sequence to be `Send`,
                // and the runtime has one thread either way.
                tokio::select! {
                    () = core.run() => Err(io::Error::other("the core ended")),
                    () = server::serve(listener, router, self.limits) => Ok(()),
                }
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

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::sync::mpsc;
    use std::time::Duration;

    use postvorta_model::{SessionId, UtcSecond};
    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::watch;
    use tokio::time::timeout;

    use super::*;

    /// A folder with a data root, removed when dropped.
    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let name = format!("postvorta-listing-{name}-{}", std::process::id());
            let path = std::env::temp_dir().join(name);
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(path.join("data")).unwrap();
            Self(path)
        }

        fn config(&self) -> Arc<Config> {
            let line = format!("data_root = '{}'\n", self.0.join("data").display());
            Arc::new(Config::parse(&line).unwrap())
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Runs the core and its server on one thread, with one blocking thread,
    /// which `before` may take to hold the listing back, while `client` looks.
    fn serving<F: Future<Output = ()>>(
        folder: &Folder,
        config: Arc<Config>,
        before: impl FnOnce(),
        client: impl FnOnce(SocketAddr, String, watch::Receiver<Arc<str>>) -> F,
    ) {
        let token = token::read_or_create(&folder.0)
            .unwrap()
            .reveal()
            .to_owned();
        let checker = token::Checker::start(folder.0.clone()).unwrap();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap()
            .block_on(async {
                before();
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let address = listener.local_addr().unwrap();
                let (commands, inbox) = Commands::new("a-run".to_owned());
                let previews = preview::Previews::new();
                let (core, snapshots) = engine::Engine::new(
                    config,
                    "a-run".to_owned(),
                    commands.clone(),
                    inbox,
                    folder.0.clone(),
                    KeepAwake::new(folder.0.join("no-caffeinate")).unwrap(),
                    previews.clone(),
                );
                let limits = Limits::default();
                let seen = snapshots.clone();
                let router =
                    server::router(checker, address.ip(), commands, snapshots, previews, limits);
                tokio::select! {
                    () = core.run() => panic!("the core ended"),
                    () = server::serve(listener, router, limits) => panic!("the server ended"),
                    () = client(address, token, seen) => {}
                }
            });
    }

    /// An event stream, with the answer's head read.
    async fn events(address: SocketAddr, token: &str) -> BufReader<TcpStream> {
        let mut stream = TcpStream::connect(address).await.unwrap();
        let request = format!(
            "GET /api/events HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut stream = BufReader::new(stream);
        let mut line = String::new();
        while line != "\r\n" {
            line.clear();
            assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
        }
        stream
    }

    async fn snapshot(stream: &mut BufReader<TcpStream>) -> Value {
        loop {
            let mut line = String::new();
            assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
            if let Some(data) = line.strip_prefix("data: ") {
                return serde_json::from_str(data.trim_end()).unwrap();
            }
        }
    }

    #[test]
    fn no_state_is_sent_before_the_sessions_on_disk_are_listed() {
        let folder = Folder::new("held");
        let start = UtcSecond::new(2026, 1, 2, 3, 4, 5).unwrap();
        let session = SessionId::new(start, [1, 2, 3]).to_string();
        fs::create_dir(folder.0.join("data").join(&session)).unwrap();
        let (release, held) = mpsc::channel::<()>();
        let hold = move || {
            tokio::task::spawn_blocking(move || held.recv());
        };
        serving(
            &folder,
            folder.config(),
            hold,
            async move |address, token, published| {
                let mut stream = events(address, &token).await;
                let early = timeout(Duration::from_millis(300), snapshot(&mut stream)).await;
                assert!(early.is_err(), "sent before the listing: {early:?}");
                assert_eq!(&**published.borrow(), "");

                release.send(()).unwrap();
                let first = timeout(Duration::from_secs(20), snapshot(&mut stream)).await;
                let first = first.unwrap();
                assert_eq!(first["sessions"], json!([session]), "{first:#}");
                assert_eq!(first["revision"], 1);
            },
        );
    }

    #[test]
    fn sessions_that_could_not_be_listed_are_not_said_to_be_none() {
        let folder = Folder::new("failed");
        let config = folder.config();
        // Gone after the configuration was checked, as a disk that is pulled.
        fs::remove_dir(folder.0.join("data")).unwrap();
        serving(
            &folder,
            config,
            || {},
            async |address, token, _| {
                let mut stream = events(address, &token).await;
                let first = timeout(Duration::from_secs(20), snapshot(&mut stream)).await;
                let first = first.unwrap();
                assert_eq!(first.get("sessions"), Some(&Value::Null), "{first:#}");
                let said = first["messages"][0]["text"].as_str().unwrap();
                assert!(
                    said.starts_with("the sessions could not be listed"),
                    "{said}"
                );
            },
        );
    }
}
