//! The Postvorta binary's parts: where it keeps its files, its configuration,
//! the instance lock and the log (ADR 0036), the server and its token (ADR
//! 0032), and the core's task that takes the interface's commands (ADR 0030,
//! ADR 0031). The binary is a library too so that tests can reach them.
//! [`wiring`] puts the capture path together.

mod commands;
pub mod config;
mod data_root;
mod engine;
mod keep_awake;
mod lock;
mod log;
mod mounted;
mod preview;
mod server;
mod shutdown;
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
use postvorta_store::journal::Writers;
pub use server::Limits;
use server::Listening;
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
    /// An address that names no device, and no `host_names` to reach it by.
    NoHostNames(SocketAddr),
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
            Self::NoHostNames(address) => write!(
                f,
                "`listen` is {address}, which no client can name in `Host`; set `host_names` \
                 to the names this Mac is reached by"
            ),
            Self::Token(path, error) => write!(f, "{}: {error}", path.display()),
            Self::Listen(address, error) => write!(f, "could not listen on {address}: {error}"),
        }
    }
}

impl std::error::Error for StartError {}

/// Takes the instance lock, opens the log and reads the configuration, from
/// `config_file` or the default place under `home`. A log that has grown large
/// is moved aside first, if the lock was taken. The data root is looked
/// at and left as it is.
pub fn start(home: &Path, config_file: Option<&Path>) -> Result<Running, StartError> {
    let support = home.join(SUPPORT);
    let logs = home.join(LOGS);
    for folder in [&support, &logs] {
        fs::create_dir_all(folder).map_err(|error| StartError::Files(folder.clone(), error))?;
    }
    let cannot_log = |error| StartError::Files(logs.clone(), error);
    let lock = InstanceLock::acquire(&support);
    // The log is the running core's: one that is refused only adds to it.
    let rotated = match lock {
        Ok(Some(_)) => log::rotate(&logs),
        _ => Ok(()),
    };
    let mut log = Log::open(&logs).map_err(cannot_log)?;
    log.write(Event::Started).map_err(cannot_log)?;
    // A log that could not be moved still takes lines, so the core starts.
    if let Err(error) = rotated {
        let _ = log.write(Event::NotRotated(error.kind()));
    }

    // A log line that cannot be written on the way to a refusal does not
    // change the refusal, which the caller shows.
    let lock = match lock {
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
    network: bool,
    /// `host_names` is set and the address is loopback.
    names_unused: bool,
    /// What a request's `Host` may be.
    names: Vec<String>,
    config: Arc<Config>,
    support: PathBuf,
    limits: Limits,
    logs: PathBuf,
    writers: Writers,
}

impl Running {
    /// Listens where the configuration says, or on loopback, and makes the
    /// token if there is none.
    pub fn listen(&mut self) -> Result<Server, StartError> {
        let Listening {
            address,
            network,
            names,
        } = server::listening(self.config.listen, &self.config.host_names).map_err(|refused| {
            let _ = self.log.write(Event::NoHostNames);
            StartError::NoHostNames(refused)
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
        let event = if network {
            Event::ListeningOnNetwork(address)
        } else {
            Event::Listening(address)
        };
        self.log
            .write(event)
            .map_err(|error| StartError::Files(self.logs.clone(), error))?;
        let names_unused = !network && !self.config.host_names.is_empty();
        if names_unused {
            self.log
                .write(Event::HostNamesOnLoopback)
                .map_err(|error| StartError::Files(self.logs.clone(), error))?;
        }
        Ok(Server {
            listener,
            address,
            network,
            names_unused,
            names,
            config: Arc::new(self.config.clone()),
            support: self.support.clone(),
            limits: Limits::default(),
            logs: self.logs.clone(),
            writers: Writers::default(),
        })
    }
}

impl Server {
    pub fn address(&self) -> SocketAddr {
        self.address
    }

    /// What the startup message says: where it listens, and whether other
    /// devices can reach it, which is over plain HTTP.
    pub fn startup_message(&self) -> String {
        format!(
            "postvorta: listening on http://{}; {}; `postvorta token` prints the token",
            self.address,
            server::reach(self.network)
        )
    }

    /// The line to print after the startup message when `host_names` is set
    /// and the core listens on loopback only.
    pub fn startup_warning(&self) -> Option<String> {
        self.names_unused
            .then(|| format!("postvorta: warning: {}", server::HOST_NAMES_ON_LOOPBACK))
    }

    /// Other bounds on what clients may take than the usual ones.
    pub fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// From here on SIGINT, SIGTERM and SIGHUP end the process only once the
    /// frame commits and steps under way are done and the journals have
    /// written what they were given, or after a bounded wait. It takes
    /// the signals of the whole process, so only the binary calls it.
    pub fn end_on_signals(&self) -> io::Result<()> {
        shutdown::on_signals(self.writers.clone(), self.logs.clone())
    }

    /// Starts the core's task and answers requests until the process ends.
    pub fn run(self) -> io::Result<()> {
        // A new one at each start (ADR 0009).
        let run_id = token::random()?;
        // The support folder also holds the calibration record (ADR 0036).
        let calibration_folder = self.support.clone();
        let checker = token::Checker::start(self.support)?;
        // Made before the runtime, so dropped after it: also when the core
        // ends or panics, what it recorded is waited for.
        let _written = shutdown::WaitOnDrop(self.writers.clone(), self.logs.clone());
        let awake = KeepAwake::new(self.config.keep_awake.clone(), self.logs)?;
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(async {
                let listener = tokio::net::TcpListener::from_std(self.listener)?;
                let (commands, inbox) = Commands::quitting_with(
                    run_id.clone(),
                    postvorta_core::stop::Presses::with_quit(self.writers.quit_flag()),
                );
                let (core, snapshots) = engine::Engine::new(
                    self.config,
                    run_id,
                    commands.clone(),
                    inbox,
                    calibration_folder,
                    self.writers,
                    awake,
                );
                let previews = core.previews();
                let router = server::router(
                    checker,
                    self.names,
                    commands,
                    snapshots,
                    previews,
                    self.limits,
                );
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
    use std::pin::pin;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Mutex, mpsc};
    use std::time::Duration;

    use postvorta_indi::{Client, Command};
    use postvorta_model::{Intent, IntentJournal, Outcome, SessionId, Step, UtcSecond};
    use postvorta_store::DataLock;
    use postvorta_store::fs::{Disk, FileSystem};
    use postvorta_store::journal::{Environment, Journal, SessionStart, utc};
    use postvorta_testkit::indi::{CAMERA, FILTER_WHEEL, FakeIndiServer, MOUNT};
    use postvorta_testkit::phd2::FakePhd2Server;
    use postvorta_testkit::solver::{FakeSolver, Run};
    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::watch;
    use tokio::time::{sleep, timeout};

    use super::*;
    use crate::data_root::{Around, Wrapped};
    use postvorta_core::plan::Plan;
    use postvorta_store::crash::{self, CrashPoint};
    use postvorta_store::reconcile::Status;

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

    /// A limit of a listing that a test which holds one back does not reach.
    const HELD: Duration = Duration::from_secs(60);

    /// Runs the core and its server on one thread while `client` looks. A
    /// `lister` lists in the place of the real one, and each listing is waited
    /// for no longer than `limit`.
    fn serving<F: Future<Output = ()>>(
        folder: &Folder,
        config: Arc<Config>,
        lister: Option<engine::Lister>,
        limit: Duration,
        writers: Writers,
        client: impl FnOnce(SocketAddr, String, watch::Receiver<Arc<str>>) -> F,
    ) {
        let arrange = |core: &mut engine::Engine| {
            if let Some(lister) = lister {
                core.list_with(lister);
            }
            core.limit_listing(limit);
        };
        serving_with(folder, config, arrange, writers, client);
    }

    /// [`serving`], with `arrange` to change the core before it runs.
    fn serving_with<F: Future<Output = ()>>(
        folder: &Folder,
        config: Arc<Config>,
        arrange: impl FnOnce(&mut engine::Engine),
        writers: Writers,
        client: impl FnOnce(SocketAddr, String, watch::Receiver<Arc<str>>) -> F,
    ) {
        let token = token::read_or_create(&folder.0)
            .unwrap()
            .reveal()
            .to_owned();
        let checker = token::Checker::start(folder.0.clone()).unwrap();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let address = listener.local_addr().unwrap();
                let (commands, inbox) = Commands::new("a-run".to_owned());
                let (mut core, snapshots) = engine::Engine::new(
                    config,
                    "a-run".to_owned(),
                    commands.clone(),
                    inbox,
                    folder.0.clone(),
                    writers,
                    KeepAwake::new(folder.0.join("no-caffeinate"), folder.0.clone()).unwrap(),
                );
                arrange(&mut core);
                let previews = core.previews();
                let limits = Limits::default();
                let names = server::listening(Some(address), &[]).unwrap().names;
                let seen = snapshots.clone();
                let router = server::router(checker, names, commands, snapshots, previews, limits);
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
            // Not the keep-alive, which comes while the state does not change.
            if let Some(data) = line.strip_prefix("data: ")
                && data.trim_end() != "alive"
            {
                return serde_json::from_str(data.trim_end()).unwrap();
            }
        }
    }

    /// Issue #297: a listing that is held back, as by a hung disk, leaves
    /// clients a state that says the core is starting up.
    #[test]
    fn a_state_says_the_core_is_starting_up_while_the_sessions_are_listed() {
        let folder = Folder::new("held");
        let start = UtcSecond::new(2026, 1, 2, 3, 4, 5).unwrap();
        let session = SessionId::new(start, [1, 2, 3]).to_string();
        fs::create_dir(folder.0.join("data").join(&session)).unwrap();
        let (lister, _begun, release) = held_back(0);
        serving(
            &folder,
            folder.config(),
            Some(lister),
            HELD,
            Writers::default(),
            async move |address, token, _| {
                let mut stream = events(address, &token).await;
                let first = state_where(&mut stream, |_| true).await;
                assert_eq!(first["status"], "starting_up", "{first:#}");
                // Not an empty list: which there are is not yet known.
                assert_eq!(first.get("sessions"), Some(&Value::Null), "{first:#}");
                assert_eq!(first["session"], Value::Null);
                assert_eq!(first["prompt"], Value::Null);
                assert_eq!(first["messages"], json!([]));
                // No session is being opened, so the Mac is not kept awake.
                assert_eq!(first["keep_awake"]["state"], "off", "{first:#}");
                assert_eq!(first["revision"], 1);

                // A command still waits for its turn.
                let body = json!({
                    "command_id": "early",
                    "run_id": first["run_id"],
                    "type": "resume",
                    "session": session,
                })
                .to_string();
                let mut answer = pin!(post(address, &token, "/api/commands", &body));
                let early = timeout(Duration::from_millis(300), &mut answer).await;
                assert!(early.is_err(), "answered before the listing: {early:?}");

                release.send(()).unwrap();
                let listed = state_where(&mut stream, |s| s["sessions"] != Value::Null).await;
                assert_eq!(listed["sessions"], json!([session]), "{listed:#}");
                answer.await;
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
            None,
            HELD,
            Writers::default(),
            async |address, token, _| {
                let mut stream = events(address, &token).await;
                let first = state_where(&mut stream, |s| s["status"] == "idle").await;
                assert_eq!(first.get("sessions"), Some(&Value::Null), "{first:#}");
                let said = first["messages"][0]["text"].as_str().unwrap();
                assert!(
                    said.starts_with("the sessions could not be listed"),
                    "{said}"
                );
            },
        );
    }

    /// A lister that holds back the listing numbered `held`, counted from 0,
    /// until it is let go, and says when it has begun to.
    fn held_back(held: usize) -> (engine::Lister, mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (begun, has_begun) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let released = Mutex::new((0, released));
        let lister: engine::Lister = Arc::new(move |root| {
            let mut state = released.lock().unwrap();
            if state.0 == held {
                begun.send(()).unwrap();
                // With a limit, so that a failed test ends: the runtime waits
                // for this thread.
                let _ = state.1.recv_timeout(Duration::from_secs(60));
            }
            state.0 += 1;
            engine::read_sessions(root)
        });
        (lister, has_begun, release)
    }

    /// The names of the commands the fake mount has had.
    fn mount_had(indi: &FakeIndiServer) -> Vec<String> {
        indi.received()
            .into_iter()
            .filter(|r| r.element.name.starts_with("new"))
            .filter(|r| r.element.attribute("device") == Some(MOUNT))
            .filter_map(|r| r.element.attribute("name").map(str::to_owned))
            .collect()
    }

    fn stop_captures(phd2: &FakePhd2Server) -> usize {
        let received = phd2.received();
        received
            .iter()
            .filter(|request| request.method == "stop_capture")
            .count()
    }

    async fn until(what: &str, done: impl Fn() -> bool) {
        let waiting = async {
            while !done() {
                sleep(Duration::from_millis(10)).await;
            }
        };
        let waited = timeout(Duration::from_secs(20), waiting).await;
        waited.unwrap_or_else(|_| panic!("{what}"));
    }

    /// Connects the mount's driver as another client would, so that the abort
    /// can be answered.
    async fn connect_mount(indi: SocketAddr) {
        let (client, mut claims) = Client::new(indi);
        client.connect(Duration::from_secs(20)).await.unwrap();
        let handle = claims.take(MOUNT).unwrap();
        let connect = Command::Switch(vec![("CONNECT".to_string(), true)]);
        let waiting = async {
            let within = Duration::from_secs(5);
            while handle.send("CONNECTION", connect.clone(), within).await != Outcome::Done {
                sleep(Duration::from_millis(20)).await;
            }
        };
        timeout(Duration::from_secs(20), waiting).await.unwrap();
    }

    async fn post(address: SocketAddr, token: &str, path: &str, body: &str) -> String {
        let mut stream = send(address, token, path, body).await;
        let mut answer = String::new();
        let read = stream.read_to_string(&mut answer);
        timeout(Duration::from_secs(20), read)
            .await
            .unwrap()
            .unwrap();
        answer
    }

    /// Sends a request and gives the stream its answer comes on.
    async fn send(address: SocketAddr, token: &str, path: &str, body: &str) -> TcpStream {
        let mut stream = TcpStream::connect(address).await.unwrap();
        let request = format!(
            "POST {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\n\
             Connection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        stream
    }

    /// The first snapshot from here on for which `done` holds.
    async fn state_where(
        stream: &mut BufReader<TcpStream>,
        done: impl Fn(&Value) -> bool,
    ) -> Value {
        let waiting = async {
            loop {
                let state = snapshot(stream).await;
                if done(&state) {
                    return state;
                }
            }
        };
        timeout(Duration::from_secs(20), waiting).await.unwrap()
    }

    fn stop_ended(state: &Value) -> bool {
        ["mount", "guider"].iter().all(|one| {
            state["stop"][one]["state"].is_string() && state["stop"][one]["state"] != "sending"
        })
    }

    // The mount's state is unknown here, as it is after every start: the abort
    // is sent all the same, and nothing else is.
    #[test]
    fn a_stop_during_the_first_listing_is_sent_before_the_listing_ends() {
        let folder = Folder::new("stop-first");
        let indi = FakeIndiServer::start().unwrap();
        let phd2 = FakePhd2Server::start().unwrap();
        let text = format!(
            "data_root = '{}'\n[indi]\naddress = '{}'\n[mount]\ndevice = '{MOUNT}'\n\
             [phd2]\naddress = '{}'\n",
            folder.0.join("data").display(),
            indi.address(),
            phd2.address(),
        );
        let config = Arc::new(Config::parse(&text).unwrap());
        let (lister, begun, release) = held_back(0);
        serving(
            &folder,
            config,
            Some(lister),
            HELD,
            Writers::default(),
            async |address, token, _| {
                connect_mount(indi.address()).await;
                until("the listing", || begun.try_recv().is_ok()).await;
                let before = mount_had(&indi).len();

                let answer = post(address, &token, "/api/stop", "").await;
                assert!(answer.contains("\"status\":\"accepted\""), "{answer}");
                until("the abort and stop_capture", || {
                    mount_had(&indi).len() > before && stop_captures(&phd2) > 0
                })
                .await;
                assert_eq!(mount_had(&indi)[before..], ["TELESCOPE_ABORT_MOTION"]);
                // The outcome is shown while the listing is still held back.
                let mut stream = events(address, &token).await;
                let state = state_where(&mut stream, stop_ended).await;
                assert_eq!(state["status"], "starting_up", "{state:#}");
                assert_eq!(state["stop"]["mount"]["state"], "done", "{state:#}");
                assert_eq!(state["stop"]["guider"]["state"], "done", "{state:#}");

                release.send(()).unwrap();
                let state = state_where(&mut stream, |s| s["status"] == "idle").await;
                assert_eq!(state["sessions"], json!([]), "{state:#}");
            },
        );
    }

    #[test]
    fn a_stop_during_the_first_listing_with_no_mount_says_nothing_was_sent() {
        let folder = Folder::new("stop-no-mount");
        let (lister, begun, release) = held_back(0);
        serving(
            &folder,
            folder.config(),
            Some(lister),
            HELD,
            Writers::default(),
            async |address, token, _| {
                until("the listing", || begun.try_recv().is_ok()).await;
                post(address, &token, "/api/stop", "").await;
                let mut stream = events(address, &token).await;
                let state = state_where(&mut stream, |s| s["messages"][0].is_object()).await;
                assert_eq!(state["status"], "starting_up", "{state:#}");
                release.send(()).unwrap();
                let said = state["messages"][0]["text"].as_str().unwrap();
                assert!(said.contains("sent it nothing"), "{said}");
                assert_eq!(state["stop"], Value::Null);
            },
        );
    }

    /// A camera and a mount with all a session's claim needs.
    fn mounted_config(folder: &Folder, indi: SocketAddr, phd2: SocketAddr) -> String {
        format!(
            "data_root = '{}'\n[indi]\naddress = '{}'\n\
             [camera]\ndevice = '{CAMERA}'\nserial = 'EXAMPLE-CAMERA-0001'\n\
             [filter_wheel]\nnone = true\n\
             [mount]\ndevice = '{MOUNT}'\nconnect_seconds = 10\ngoto_seconds = 10\n\
             slew_seconds = 20\ntracking_seconds = 1\nabort_seconds = 10\nsettle_seconds = 5\n\
             status_timeout_seconds = 6\nposition_jump_degrees = 0.5\narrival_degrees = 0.05\n\
             meridian_margin_hours = 0.1\n\
             [phd2]\naddress = '{}'\nprofile = 'Guide'\nframe_width = 1280\n\
             frame_height = 960\ncamera = 'ZWO ASI Camera'\n\
             mount = 'INDI Mount [EQMod Mount]'\nread_seconds = 2\nconnect_seconds = 5\n\
             stop_seconds = 5\npoll_seconds = 0.01\nsettle_margin_seconds = 0.5\n\
             calibration_seconds = 10\nsettle_time_seconds = 0\nsettle_timeout_seconds = 2\n\
             [centering]\ntolerance_degrees = 0.05\nmax_attempts = 2\nexposure_seconds = 0.8\n\
             gain = 139\noffset = 21\n\
             [solver]\npath = '{}'\ndatabase_dir = '{}'\nfield_height_degrees = 1.34\n\
             [meridian]\nh_max_seconds = 900\nh_end_seconds = 3600\ncutoff_lead_seconds = 60\n\
             exposure_margin_seconds = 0.5\n\
             [deadlines]\ncamera_connect_seconds = 5\ncamera_command_seconds = 5\n\
             cooler_command_seconds = 5\ncooling_wait_seconds = 5\n\
             exposure_start_seconds = 5\nexposure_download_seconds = 5\n",
            folder.0.join("data").display(),
            indi,
            phd2,
            // No solver: it is not asked for anything here.
            folder.0.join("no-solver").display(),
            folder.0.join("no-databases").display(),
        )
    }

    #[test]
    fn a_stop_during_the_listing_after_a_start_is_sent_before_the_listing_ends() {
        let folder = Folder::new("stop-start");
        let indi = FakeIndiServer::start().unwrap();
        indi.set_serial(CAMERA, Some("EXAMPLE-CAMERA-0001"));
        let phd2 = FakePhd2Server::start().unwrap();
        let text = mounted_config(&folder, indi.address(), phd2.address());
        let config = Arc::new(Config::parse(&text).unwrap());
        let (lister, begun, release) = held_back(1);
        serving(
            &folder,
            config,
            Some(lister),
            HELD,
            Writers::default(),
            async |address, token, _| {
                connect_mount(indi.address()).await;
                let mut stream = events(address, &token).await;
                state_where(&mut stream, |_| true).await;
                let dark = json!({
                    "type": "dark", "seconds": 0.05, "count": 1, "gain": 139, "offset": 21,
                });
                let start = json!({
                    "command_id": "a",
                    "run_id": "a-run",
                    "type": "start",
                    "plan": { "cooling": null, "blocks": [dark] },
                })
                .to_string();
                let answer = post(address, &token, "/api/commands", &start).await;
                assert!(answer.contains("needs_confirmation"), "{answer}");
                let asked = state_where(&mut stream, |s| s["prompt"]["id"].is_string()).await;
                let confirm = json!({
                    "command_id": "b",
                    "run_id": "a-run",
                    "type": "confirm",
                    "prompt_id": asked["prompt"]["id"],
                })
                .to_string();
                let confirming = post(address, &token, "/api/commands", &confirm);
                let stopping = async {
                    until("the listing", || begun.try_recv().is_ok()).await;
                    let before = mount_had(&indi).len();
                    post(address, &token, "/api/stop", "").await;
                    until("the abort and stop_capture", || {
                        mount_had(&indi).len() > before && stop_captures(&phd2) > 0
                    })
                    .await;
                    assert_eq!(mount_had(&indi)[before..], ["TELESCOPE_ABORT_MOTION"]);
                    // Said while the listing is still held back.
                    let state = state_where(&mut stream, stop_ended).await;
                    assert_eq!(state["stop"]["mount"]["state"], "done", "{state:#}");
                    assert_eq!(state["stop"]["guider"]["state"], "done", "{state:#}");
                    assert_eq!(state["status"], "stopping", "{state:#}");
                    release.send(()).unwrap();
                };
                let (answer, ()) = tokio::join!(confirming, stopping);
                assert!(answer.contains("\"status\":\"done\""), "{answer}");
            },
        );
    }

    // Issue #299: the list from before a Start does not have the new session,
    // so it must not stay as if it did.
    #[test]
    fn a_list_from_before_a_start_is_dropped_when_the_listing_after_it_fails() {
        let folder = Folder::new("failed-start");
        let indi = FakeIndiServer::start().unwrap();
        indi.set_serial(CAMERA, Some("EXAMPLE-CAMERA-0001"));
        let text = format!(
            "data_root = '{}'\n[indi]\naddress = '{}'\n\
             [camera]\ndevice = '{CAMERA}'\nserial = 'EXAMPLE-CAMERA-0001'\n\
             [filter_wheel]\nnone = true\n\
             [deadlines]\ncamera_connect_seconds = 5\ncamera_command_seconds = 5\n\
             cooler_command_seconds = 5\ncooling_wait_seconds = 5\n\
             exposure_start_seconds = 5\nexposure_download_seconds = 5\n",
            folder.0.join("data").display(),
            indi.address(),
        );
        let config = Arc::new(Config::parse(&text).unwrap());
        let start = UtcSecond::new(2026, 1, 2, 3, 4, 5).unwrap();
        let earlier = SessionId::new(start, [1, 2, 3]).to_string();
        // The first listing finds the earlier session; every later one fails.
        let first = std::sync::atomic::AtomicBool::new(true);
        let found = earlier.clone();
        let lister: engine::Lister = Arc::new(move |_| {
            if first.swap(false, std::sync::atomic::Ordering::SeqCst) {
                Ok(vec![found.clone()])
            } else {
                Err(std::io::Error::other("the disk did not answer"))
            }
        });
        serving(
            &folder,
            config,
            Some(lister),
            HELD,
            Writers::default(),
            async |address, token, _| {
                let mut stream = events(address, &token).await;
                let before = state_where(&mut stream, |_| true).await;
                assert_eq!(before["sessions"], json!([earlier]), "{before:#}");

                let dark = json!({
                    "type": "dark", "seconds": 0.05, "count": 1, "gain": 139, "offset": 21,
                });
                let start = json!({
                    "command_id": "a",
                    "run_id": "a-run",
                    "type": "start",
                    "plan": { "cooling": null, "blocks": [dark] },
                })
                .to_string();
                let answer = post(address, &token, "/api/commands", &start).await;
                assert!(answer.contains("\"status\":\"done\""), "{answer}");

                let after = state_where(&mut stream, |s| s["session"].is_string()).await;
                assert_eq!(after.get("sessions"), Some(&Value::Null), "{after:#}");
                let messages = after["messages"].as_array().unwrap();
                let why = "the sessions could not be listed: the disk did not answer";
                assert!(messages.iter().any(|m| m["text"] == why), "{after:#}");
            },
        );
    }

    /// A lister whose listing numbered `hung`, counted from 0, never returns,
    /// as on a hung disk, and which says when that one has begun.
    fn never_returns(hung: usize) -> (engine::Lister, mpsc::Receiver<()>) {
        let (begun, has_begun) = mpsc::channel();
        let count = std::sync::atomic::AtomicUsize::new(0);
        let lister: engine::Lister = Arc::new(move |root| {
            if count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == hung {
                begun.send(()).unwrap();
                loop {
                    std::thread::park();
                }
            }
            engine::read_sessions(root)
        });
        (lister, has_begun)
    }

    fn gave_up(limit: Duration) -> String {
        let seconds = limit.as_secs();
        format!("the sessions could not be listed: the data root did not answer within {seconds} s")
    }

    fn said(state: &Value, text: &str) -> bool {
        let messages = state["messages"].as_array().unwrap();
        messages.iter().any(|m| m["text"] == text)
    }

    /// Sends a command of `kind` with the members of `more`.
    async fn command(
        address: SocketAddr,
        token: &str,
        id: &str,
        kind: &str,
        mut more: Value,
    ) -> String {
        more["command_id"] = json!(id);
        more["run_id"] = json!("a-run");
        more["type"] = json!(kind);
        post(address, token, "/api/commands", &more.to_string()).await
    }

    // What the core does at its start, with the real disk (ADR 0080).
    #[test]
    fn the_core_removes_the_answer_logs_of_old_runs_at_its_start() {
        let folder = Folder::new("prune-old");
        let logs = folder.0.join("data").join("answers");
        fs::create_dir(&logs).unwrap();
        let log = |day: u32| logs.join(format!("202601{day:02}T000000000Z-earlier.jsonl"));
        for day in 1..=31 {
            fs::write(log(day), "").unwrap();
        }
        serving_with(
            &folder,
            folder.config(),
            |_| {},
            Writers::default(),
            async |_, _, _| until("the oldest log gone", || !log(1).exists()).await,
        );
        assert!((2..=31).all(|day| log(day).exists()));
    }

    // Issue #544: a removal that does not return, as on a hung disk, holds up
    // neither the core nor the end of its runtime.
    #[test]
    fn a_pruning_that_does_not_return_does_not_hold_up_the_end_of_the_runtime() {
        let folder = Folder::new("prune-hung");
        let (begun, has_begun) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let released = Mutex::new(released);
        let returned = Arc::new(AtomicBool::new(false));
        let pruner: engine::Pruner = {
            let returned = returned.clone();
            Arc::new(move |_, _| {
                begun.send(()).unwrap();
                // Bounded, so that a runtime which waits fails the test.
                let _ = released
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(20));
                returned.store(true, Ordering::SeqCst);
                Ok(0)
            })
        };
        serving_with(
            &folder,
            folder.config(),
            |core| core.prune_with(pruner),
            Writers::default(),
            async |address, token, _| {
                until("the pruning", || has_begun.try_recv().is_ok()).await;
                let mut stream = events(address, &token).await;
                state_where(&mut stream, |s| s["status"] == "idle").await;
            },
        );
        // The runtime has ended.
        assert!(
            !returned.load(Ordering::SeqCst),
            "it waited for the pruning"
        );
        release.send(()).unwrap();
    }

    /// Runs the core with `pruner` until it tells the operator `why` the old
    /// logs were not removed.
    fn tells_of_the_pruning(name: &str, pruner: engine::Pruner, why: &str) {
        let folder = Folder::new(name);
        let text = format!("the answer logs of earlier runs were not removed: {why}");
        serving_with(
            &folder,
            folder.config(),
            |core| core.prune_with(pruner),
            Writers::default(),
            async |address, token, _| {
                let mut stream = events(address, &token).await;
                state_where(&mut stream, |s| said(s, &text)).await;
            },
        );
    }

    #[test]
    fn a_pruning_that_fails_is_told_to_the_operator() {
        let failing: engine::Pruner =
            Arc::new(|_, _| Err(std::io::Error::other("the disk did not answer")));
        tells_of_the_pruning("prune-fails", failing, "the disk did not answer");
        let panicking: engine::Pruner = Arc::new(|_, _| panic!("a test panic"));
        let why = "the pruning ended without an answer";
        tells_of_the_pruning("prune-panics", panicking, why);
    }

    // Issue #535, with the limit the core runs with.
    #[test]
    fn a_first_listing_that_never_returns_is_given_up_and_commands_are_taken() {
        let folder = Folder::new("never-first");
        let (lister, _begun) = never_returns(0);
        serving(
            &folder,
            folder.config(),
            Some(lister),
            engine::LIST_LIMIT,
            Writers::default(),
            async |address, token, _| {
                let mut stream = events(address, &token).await;
                let state = state_where(&mut stream, |s| s["status"] == "idle").await;
                assert_eq!(state.get("sessions"), Some(&Value::Null), "{state:#}");
                assert!(said(&state, &gave_up(engine::LIST_LIMIT)), "{state:#}");

                let answer = command(address, &token, "a", "list_sessions", json!({})).await;
                assert!(answer.contains("\"status\":\"done\""), "{answer}");
                state_where(&mut stream, |s| s["sessions"] == json!([])).await;
            },
        );
    }

    // Issue #535.
    #[test]
    fn a_listing_after_a_start_that_never_returns_is_given_up() {
        let folder = Folder::new("never-start");
        let indi = FakeIndiServer::start().unwrap();
        indi.set_serial(CAMERA, Some("EXAMPLE-CAMERA-0001"));
        let text = format!(
            "data_root = '{}'\n[indi]\naddress = '{}'\n\
             [camera]\ndevice = '{CAMERA}'\nserial = 'EXAMPLE-CAMERA-0001'\n\
             [filter_wheel]\nnone = true\n\
             [deadlines]\ncamera_connect_seconds = 5\ncamera_command_seconds = 5\n\
             cooler_command_seconds = 5\ncooling_wait_seconds = 5\n\
             exposure_start_seconds = 5\nexposure_download_seconds = 5\n",
            folder.0.join("data").display(),
            indi.address(),
        );
        let config = Arc::new(Config::parse(&text).unwrap());
        let (lister, _begun) = never_returns(1);
        let limit = Duration::from_secs(2);
        serving(
            &folder,
            config,
            Some(lister),
            limit,
            Writers::default(),
            async |address, token, _| {
                let mut stream = events(address, &token).await;
                state_where(&mut stream, |s| s["status"] == "idle").await;
                let dark = json!({
                    "type": "dark", "seconds": 0.05, "count": 1, "gain": 139, "offset": 21,
                });
                let plan = json!({ "plan": { "cooling": null, "blocks": [dark] } });
                let answer = command(address, &token, "a", "start", plan).await;
                assert!(answer.contains("\"status\":\"done\""), "{answer}");

                // The session opens and runs without the list, up to its first
                // question.
                let state = state_where(&mut stream, |s| s["status"] == "paused").await;
                assert_eq!(state.get("sessions"), Some(&Value::Null), "{state:#}");
                assert!(said(&state, &gave_up(limit)), "{state:#}");

                let answer = command(address, &token, "b", "list_sessions", json!({})).await;
                assert!(answer.contains("\"status\":\"done\""), "{answer}");
                state_where(&mut stream, |s| s["sessions"] == json!([state["session"]])).await;
            },
        );
    }

    // Issue #535. A kept claim's cutoff stops tracking while the sessions are
    // listed, so the stand-down is due: it is offered once the listing is given
    // up, and its answer is taken.
    #[test]
    fn a_stand_down_due_during_a_listing_that_never_returns_is_offered_after_the_limit() {
        let folder = Folder::new("never-asked");
        let indi = FakeIndiServer::start().unwrap();
        let phd2 = FakePhd2Server::start().unwrap();
        let text = mounted_config(&folder, indi.address(), phd2.address());
        let config = Arc::new(Config::parse(&text).unwrap());
        let (lister, begun) = never_returns(1);
        let limit = Duration::from_secs(8);
        serving(
            &folder,
            config,
            Some(lister),
            limit,
            Writers::default(),
            async |address, token, _| {
                connect_mount(indi.address()).await;
                track(indi.address()).await;
                let mut stream = events(address, &token).await;
                state_where(&mut stream, |s| s["status"] == "idle").await;
                command(address, &token, "a", "mount", json!({})).await;
                for (id, kind) in [("b", "cutoff_limit"), ("c", "mount_state")] {
                    let asked = state_where(&mut stream, |s| s["prompt"]["kind"] == kind).await;
                    let prompt = json!({ "prompt_id": asked["prompt"]["id"] });
                    let answer = command(address, &token, id, "confirm", prompt).await;
                    assert!(answer.contains("\"status\":\"done\""), "{answer}");
                }
                let tracking = state_where(&mut stream, |s| {
                    s["mount"]["cutoff_running"] == true
                        && s["mount"]["readings"]["position"]["state"] == "settled"
                })
                .await;
                assert_eq!(tracking["prompt"], Value::Null, "{tracking:#}");
                let ra = &tracking["mount"]["readings"]["position"]["value"]["ra_hours"];
                let ra = ra.as_f64().unwrap();
                let before = mount_had(&indi).len();

                let listing = command(address, &token, "d", "list_sessions", json!({}));
                let meanwhile = async {
                    until("the listing", || begun.try_recv().is_ok()).await;
                    // Past `h_max_seconds` less the lead.
                    indi.set_sidereal_time((ra + 850.0 / 3600.0).rem_euclid(24.0));
                    let cut = state_where(&mut stream, |s| {
                        s["mount"]["cutoff"]
                            .as_str()
                            .is_some_and(|text| text.contains("tracking was confirmed off"))
                    })
                    .await;
                    // Still listing: no offer is made yet.
                    assert!(!said(&cut, &gave_up(limit)), "{cut:#}");
                    assert_eq!(cut["prompt"], Value::Null, "{cut:#}");
                };
                let (answer, ()) = tokio::join!(listing, meanwhile);
                assert!(answer.contains(&gave_up(limit)), "{answer}");

                let asked =
                    state_where(&mut stream, |s| s["prompt"]["kind"] == "cutoff_stand_down").await;
                let prompt = json!({ "prompt_id": asked["prompt"]["id"] });
                let answer = command(address, &token, "e", "confirm", prompt).await;
                assert!(answer.contains("\"status\":\"done\""), "{answer}");
                // The cutoff's one command: neither the listing nor the
                // stand-down sends the mount anything.
                assert_eq!(mount_had(&indi)[before..], ["TELESCOPE_TRACK_STATE"]);
            },
        );
    }

    // Issue #547. A cutoff that finishes after the last look at an open
    // question is not named in it: an answer to it is refused, and sends
    // nothing, and the question asked anew names the cutoff.
    #[test]
    fn an_answer_is_refused_when_an_unnamed_cutoff_finished_after_the_question_was_looked_at() {
        for (name, kind) in [("unlooked-mount", "mount"), ("unlooked-start", "start")] {
            let folder = Folder::new(name);
            let indi = FakeIndiServer::start().unwrap();
            indi.set_serial(CAMERA, Some("EXAMPLE-CAMERA-0001"));
            let phd2 = FakePhd2Server::start().unwrap();
            let text = mounted_config(&folder, indi.address(), phd2.address());
            let config = Arc::new(Config::parse(&text).unwrap());
            let unlooked = Arc::new(AtomicBool::new(false));
            let flag = unlooked.clone();
            serving_with(
                &folder,
                config,
                |core| core.leave_takeover_unlooked(flag),
                Writers::default(),
                async |address, token, _| {
                    connect_mount(indi.address()).await;
                    track(indi.address()).await;
                    let mut stream = events(address, &token).await;
                    state_where(&mut stream, |s| s["status"] == "idle").await;
                    // A claim confirmed with no session, which is then kept.
                    command(address, &token, "a", "mount", json!({})).await;
                    for (id, asked) in [("b", "cutoff_limit"), ("c", "mount_state")] {
                        let state =
                            state_where(&mut stream, |s| s["prompt"]["kind"] == asked).await;
                        let prompt = json!({ "prompt_id": state["prompt"]["id"] });
                        let answer = command(address, &token, id, "confirm", prompt).await;
                        assert!(answer.contains("\"status\":\"done\""), "{answer}");
                    }
                    let tracking = state_where(&mut stream, |s| {
                        s["mount"]["cutoff_running"] == true
                            && s["mount"]["readings"]["position"]["state"] == "settled"
                    })
                    .await;
                    let ra = &tracking["mount"]["readings"]["position"]["value"]["ra_hours"];
                    let ra = ra.as_f64().unwrap();

                    // A second claim, beside the kept one.
                    let dark = json!({
                        "type": "dark", "seconds": 0.05, "count": 1, "gain": 139, "offset": 21,
                    });
                    let body = match kind {
                        "start" => json!({ "plan": { "cooling": null, "blocks": [dark] } }),
                        _ => json!({}),
                    };
                    command(address, &token, "d", kind, body).await;
                    let limit =
                        state_where(&mut stream, |s| s["prompt"]["kind"] == "cutoff_limit").await;
                    let prompt = json!({ "prompt_id": limit["prompt"]["id"] });
                    command(address, &token, "e", "confirm", prompt).await;
                    let asked =
                        state_where(&mut stream, |s| s["prompt"]["kind"] == "mount_state").await;

                    unlooked.store(true, Ordering::SeqCst);
                    // Past `h_max_seconds` less the lead.
                    indi.set_sidereal_time((ra + 850.0 / 3600.0).rem_euclid(24.0));
                    let cut = state_where(&mut stream, |s| {
                        s["mount"]["cutoff"]
                            .as_str()
                            .is_some_and(|text| text.contains("tracking was confirmed off"))
                            && s["mount"]["readings"]["tracking"]["value"] == "off"
                    })
                    .await;
                    assert_eq!(cut["prompt"], asked["prompt"], "{cut:#}");
                    let sent = mount_had(&indi);
                    let prompt = json!({ "prompt_id": asked["prompt"]["id"] });
                    let answer = command(address, &token, "f", "confirm", prompt).await;
                    assert!(
                        answer.contains("an earlier cutoff changed"),
                        "{kind}: {answer}"
                    );
                    assert_eq!(mount_had(&indi), sent, "{kind}");

                    unlooked.store(false, Ordering::SeqCst);
                    let renewed = state_where(&mut stream, |s| {
                        s["prompt"]["text"]
                            .as_str()
                            .is_some_and(|text| text.contains("takes over the cutoff"))
                    })
                    .await;
                    let prompt = json!({ "prompt_id": renewed["prompt"]["id"] });
                    let answer = command(address, &token, "g", "confirm", prompt).await;
                    assert!(answer.contains("\"status\":\"done\""), "{kind}: {answer}");
                    assert_eq!(mount_had(&indi), sent, "{kind}");
                },
            );
        }
    }

    /// A camera, wheel, mount, PHD2 and solver with all a light needs. The
    /// deadlines are ones a loaded runner does not reach.
    fn guided_config(
        folder: &Folder,
        indi: SocketAddr,
        phd2: SocketAddr,
        solver: &FakeSolver,
    ) -> String {
        let databases = folder.0.join("databases");
        fs::create_dir_all(&databases).unwrap();
        for n in 0..1476 {
            fs::write(databases.join(format!("d50_{n:04}.1476")), b"x").unwrap();
        }
        format!(
            "data_root = '{}'\n[indi]\naddress = '{indi}'\n\
             [camera]\ndevice = '{CAMERA}'\nserial = 'EXAMPLE-CAMERA-0001'\n\
             [filter_wheel]\ndevice = '{FILTER_WHEEL}'\nserial = 'EXAMPLE-WHEEL-0001'\n\
             [mount]\ndevice = '{MOUNT}'\nconnect_seconds = 10\ngoto_seconds = 10\n\
             slew_seconds = 20\ntracking_seconds = 1\nabort_seconds = 10\nsettle_seconds = 5\n\
             status_timeout_seconds = 6\nposition_jump_degrees = 0.5\narrival_degrees = 0.05\n\
             meridian_margin_hours = 0.1\n\
             [phd2]\naddress = '{phd2}'\nprofile = 'Guide'\nframe_width = 1280\n\
             frame_height = 960\ncamera = 'ZWO ASI Camera'\n\
             mount = 'INDI Mount [EQMod Mount]'\nread_seconds = 60\nconnect_seconds = 60\n\
             stop_seconds = 60\npoll_seconds = 0.01\nsettle_margin_seconds = 60\n\
             calibration_seconds = 60\nsettle_time_seconds = 0\nsettle_timeout_seconds = 60\n\
             [centering]\ntolerance_degrees = 0.05\nmax_attempts = 2\nexposure_seconds = 0.8\n\
             gain = 139\noffset = 21\n\
             [solver]\npath = '{}'\ndatabase_dir = '{}'\nfield_height_degrees = 1.34\n\
             [meridian]\nh_max_seconds = 900\nh_end_seconds = 3600\ncutoff_lead_seconds = 60\n\
             exposure_margin_seconds = 0.5\n\
             [deadlines]\ncamera_connect_seconds = 60\ncamera_command_seconds = 60\n\
             cooler_command_seconds = 60\ncooling_wait_seconds = 60\n\
             exposure_start_seconds = 60\nexposure_download_seconds = 60\n\
             wheel_connect_seconds = 60\nfilter_change_seconds = 60\n",
            folder.0.join("data").display(),
            solver.program().display(),
            databases.display(),
        )
    }

    /// Confirms the question of `kind` once it is asked.
    async fn confirm(
        address: SocketAddr,
        token: &str,
        stream: &mut BufReader<TcpStream>,
        kind: &str,
    ) {
        let state = state_where(stream, |s| s["prompt"]["kind"] == kind).await;
        let prompt = json!({ "prompt_id": state["prompt"]["id"] });
        let answer = command(address, token, kind, "confirm", prompt).await;
        assert!(answer.contains("\"status\":\"done\""), "{kind}: {answer}");
    }

    /// The fakes, and the core's configuration, of a guided night whose first
    /// light asks for a recalibration.
    struct Guided {
        indi: FakeIndiServer,
        _phd2: FakePhd2Server,
        _solver: FakeSolver,
        config: Arc<Config>,
    }

    fn guided(folder: &Folder) -> Guided {
        let indi = FakeIndiServer::start().unwrap();
        indi.set_serial(CAMERA, Some("EXAMPLE-CAMERA-0001"));
        indi.set_serial(FILTER_WHEEL, Some("EXAMPLE-WHEEL-0001"));
        // The centering exposure's delivery.
        let mut image = delivery();
        for (from, to) in [
            ("                0.05", "                 0.8"),
            ("'Dark Frame'", "'Light Frame'"),
        ] {
            let at = image.windows(from.len()).position(|w| w == from.as_bytes());
            let at = at.unwrap();
            image[at..at + to.len()].copy_from_slice(to.as_bytes());
        }
        indi.set_image(image);
        // About an hour before the target's meridian.
        indi.set_sidereal_time(5.0);
        let phd2 = FakePhd2Server::start().unwrap();
        let solver = FakeSolver::new();
        // A solution at the target, written by hand.
        let solved = b"PLTSOLVD=T\nCRPIX1=2328.5\nCRPIX2=1760.5\nCRVAL1=90\nCRVAL2=20\n\
            CDELT1=-0.00038\nCDELT2=0.00038\nCROTA1=0.0\nCROTA2=0.0\nCD1_1=-0.00038\n\
            CD1_2=0.0\nCD2_1=0.0\nCD2_2=0.00038\n\
            CMDLINE=astap_cli -f frame.fits -o scratch/solve\n";
        solver.script(&vec![Run::new(solved, 0); 8]);
        let text = guided_config(folder, indi.address(), phd2.address(), &solver);
        let config = Arc::new(Config::parse(&text).unwrap());
        Guided {
            indi,
            _phd2: phd2,
            _solver: solver,
            config,
        }
    }

    /// The plan of one light, which [`to_calibration_check`] starts.
    fn one_light() -> Value {
        let light = json!({
            "type": "light", "target": "First", "filter_slot": 2, "seconds": 0.8,
            "count": 1, "gain": 139, "offset": 21,
            "position": { "ra_hours": 6.0, "dec_degrees": 20.0 },
        });
        json!({ "plan": { "cooling": null, "blocks": [light] } })
    }

    /// Answers every question up to the calibration's check, and gives the
    /// state that asks it.
    async fn to_calibration_check(
        address: SocketAddr,
        token: &str,
        stream: &mut BufReader<TcpStream>,
    ) -> Value {
        state_where(stream, |s| s["status"] == "idle").await;
        command(address, token, "start", "start", one_light()).await;
        for kind in [
            "cutoff_limit",
            "mount_connect",
            "mount_state",
            "guider_connect",
            "guiding",
            "dither_scale",
            "target",
            "recalibration",
        ] {
            confirm(address, token, stream, kind).await;
        }
        state_where(stream, |s| s["prompt"]["kind"] == "calibration_side").await
    }

    /// The `operator_answered` records of the calibration's check in a
    /// session's journal.
    fn calibration_answers(folder: &Folder, session: &str) -> Vec<Value> {
        let path = folder.0.join("data").join(session).join("journal.jsonl");
        fs::read_to_string(path)
            .unwrap()
            .split_inclusive('\n')
            .filter(|line| line.ends_with('\n'))
            .map(|line| serde_json::from_str::<Value>(&line[9..]).unwrap())
            .filter(|r| r["type"] == "operator_answered" && r["prompt"] == "calibration_side")
            .collect()
    }

    /// The limit of a save that the next two tests hold past it.
    const SHORT_LIMIT: Duration = Duration::from_secs(5);

    /// Answers the calibration's check with a save that is held until it has
    /// been given up, and gives the refusal and what lets the save go on.
    async fn give_up_the_save(
        address: SocketAddr,
        token: &str,
        stream: &mut BufReader<TcpStream>,
        release: &mpsc::Sender<()>,
    ) -> (String, impl FnOnce() + use<>) {
        let asked = to_calibration_check(address, token, stream).await;
        let session = asked["session"].as_str().unwrap().to_owned();
        let prompt = json!({ "prompt_id": asked["prompt"]["id"] });
        let answer = command(address, token, "side", "confirm", prompt).await;
        assert!(
            answer.contains("whether it was saved is not known"),
            "{answer}"
        );
        let release = release.clone();
        (session, move || release.send(()).unwrap())
    }

    /// Whether any message has `part` in it.
    fn mentions(state: &Value, part: &str) -> bool {
        state["messages"].to_string().contains(part)
    }

    /// A save of the calibration record that waits to be released.
    fn held_save() -> (Arc<dyn Fn() + Send + Sync>, mpsc::Sender<()>) {
        let (release, released) = mpsc::channel::<()>();
        let released = Mutex::new(released);
        let hold = move || {
            let released = released.lock().unwrap();
            let _ = released.recv_timeout(Duration::from_secs(120));
        };
        (Arc::new(hold), release)
    }

    /// Issue #568: a save that was given up and then succeeds records the
    /// answer in the session's journal, with the time it was given.
    #[test]
    fn a_calibration_save_that_succeeds_late_records_the_answer() {
        let folder = Folder::new("late-save");
        let night = guided(&folder);
        let (hold, release) = held_save();
        serving_with(
            &folder,
            night.config.clone(),
            |core| {
                core.open_with(Arc::new(|| Box::new(Disk)), SHORT_LIMIT);
                core.before_calibration_save(hold);
            },
            Writers::default(),
            async |address, token, _| {
                let mut stream = events(address, &token).await;
                let (session, release) =
                    give_up_the_save(address, &token, &mut stream, &release).await;
                assert_eq!(calibration_answers(&folder, &session), [] as [Value; 0]);
                // The record's time is to be the answer's, which is before this.
                let refused = utc(std::time::SystemTime::now()).unwrap();
                sleep(Duration::from_millis(1100)).await;
                release();
                let state = state_where(&mut stream, |s| {
                    mentions(s, "the calibration is saved")
                        && s["answers"].as_array().is_some_and(|all| {
                            all.iter().any(|a| a["prompt"] == "calibration_side")
                        })
                })
                .await;
                assert!(!mentions(&state, "not recorded"), "{state}");
                let answers = calibration_answers(&folder, &session);
                assert_eq!(answers.len(), 1, "{answers:?}");
                assert_eq!(answers[0]["command_id"], "side");
                let at = answers[0]["at"].as_str().unwrap();
                assert!(at < refused.as_str(), "{at} {refused}");
            },
        );
    }

    /// Issue #568: the journal of a session that was closed before the save
    /// returned is not written to, nor is the next one, and that is said.
    #[test]
    fn a_late_save_after_its_session_closed_says_the_answer_is_not_recorded() {
        let folder = Folder::new("closed-save");
        let night = guided(&folder);
        let (hold, release) = held_save();
        serving_with(
            &folder,
            night.config.clone(),
            |core| {
                core.open_with(Arc::new(|| Box::new(Disk)), SHORT_LIMIT);
                core.before_calibration_save(hold);
            },
            Writers::default(),
            async |address, token, _| {
                let mut stream = events(address, &token).await;
                let (first, release) =
                    give_up_the_save(address, &token, &mut stream, &release).await;
                command(address, &token, "again", "start", one_light()).await;
                let asked =
                    state_where(&mut stream, |s| s["prompt"]["kind"] == "cutoff_limit").await;
                let prompt = json!({ "prompt_id": asked["prompt"]["id"] });
                command(address, &token, "limits", "confirm", prompt).await;
                let second = state_where(&mut stream, |s| {
                    s["session"].is_string() && s["session"] != first.as_str()
                })
                .await;
                let second = second["session"].as_str().unwrap().to_owned();
                release();
                let state = state_where(&mut stream, |s| mentions(s, "was closed before")).await;
                assert!(mentions(&state, "the calibration is saved"), "{state}");
                assert_eq!(calibration_answers(&folder, &first), [] as [Value; 0]);
                assert_eq!(calibration_answers(&folder, &second), [] as [Value; 0]);
            },
        );
    }

    /// Issues #559 and #569: while the calibration record's save stalls, the
    /// cutoff acts and Stop is sent. The limit of the save is one this test
    /// does not reach, so a loaded runner does not end the save's wait first.
    #[test]
    fn a_stalled_calibration_save_holds_neither_stop_nor_the_cutoff() {
        let folder = Folder::new("stalled-save");
        let night = guided(&folder);
        let indi = &night.indi;
        let config = night.config.clone();
        // Opening it blocks until the other end is opened, as a disk that
        // stalls would.
        let part = folder.0.join("calibration.json.part");
        let made = std::process::Command::new("mkfifo").arg(&part).status();
        assert!(made.unwrap().success());
        // Lets the save end when told to, or when the test fails. The time
        // limit ends a save that holds this thread's runtime, which would
        // otherwise hang the test.
        let (release, released) = mpsc::channel::<()>();
        let reader = std::thread::spawn(move || {
            let _ = released.recv_timeout(Duration::from_secs(120));
            fs::read(part).unwrap();
        });
        serving_with(
            &folder,
            config,
            |core| core.open_with(Arc::new(|| Box::new(Disk)), Duration::from_secs(600)),
            Writers::default(),
            async |address, token, _| {
                let mut stream = events(address, &token).await;
                let asked = to_calibration_check(address, &token, &mut stream).await;
                let body = json!({
                    "command_id": "side",
                    "run_id": "a-run",
                    "type": "confirm",
                    "prompt_id": asked["prompt"]["id"],
                })
                .to_string();
                let mut held = send(address, &token, "/api/commands", &body).await;
                let confirming = tokio::spawn(async move {
                    let mut answer = String::new();
                    held.read_to_string(&mut answer).await.unwrap();
                    answer
                });
                // The question is gone once the answer is taken, and with it
                // the save has been begun.
                let state = state_where(&mut stream, |s| {
                    s["prompt"]["kind"] != "calibration_side"
                        && s["mount"]["readings"]["position"]["state"] == "settled"
                })
                .await;
                let ra = &state["mount"]["readings"]["position"]["value"]["ra_hours"];
                let ra = ra.as_f64().unwrap();

                // The cutoff is due, and acts.
                let tracking = |indi: &FakeIndiServer| {
                    let had = mount_had(indi);
                    had.iter().filter(|n| *n == "TELESCOPE_TRACK_STATE").count()
                };
                let sent = tracking(indi);
                indi.set_sidereal_time((ra + 850.0 / 3600.0).rem_euclid(24.0));
                until("tracking off", || tracking(indi) > sent).await;
                post(address, &token, "/api/stop", "").await;
                state_where(&mut stream, |s| s["stop"]["mount"]["state"] == "done").await;
                let had = mount_had(indi);
                let aborts = had.iter().filter(|n| *n == "TELESCOPE_ABORT_MOTION");
                assert_eq!(aborts.count(), 1, "{had:?}");
                assert!(!confirming.is_finished(), "the save did not stall");

                release.send(()).unwrap();
                confirming.await.unwrap();
            },
        );
        reader.join().unwrap();
    }

    /// Starts tracking as another client would.
    async fn track(indi: SocketAddr) {
        let (client, mut claims) = Client::new(indi);
        client.connect(Duration::from_secs(20)).await.unwrap();
        let handle = claims.take(MOUNT).unwrap();
        let on = Command::Switch(vec![("TRACK_ON".to_string(), true)]);
        let waiting = async {
            let within = Duration::from_secs(1);
            // Only a refusal means that nothing was sent.
            while matches!(
                handle
                    .send("TELESCOPE_TRACK_STATE", on.clone(), within)
                    .await,
                Outcome::Refused(_)
            ) {
                sleep(Duration::from_millis(20)).await;
            }
        };
        timeout(Duration::from_secs(20), waiting).await.unwrap();
    }

    fn list_again(id: &str) -> String {
        json!({ "command_id": id, "run_id": "a-run", "type": "list_sessions" }).to_string()
    }

    // Issue #523. The mount's state is unknown here, as after every start:
    // listing again sends nothing to it or to PHD2.
    #[test]
    fn the_sessions_are_listed_again_when_asked_after_a_listing_failed() {
        let folder = Folder::new("again");
        let indi = FakeIndiServer::start().unwrap();
        let phd2 = FakePhd2Server::start().unwrap();
        let text = mounted_config(&folder, indi.address(), phd2.address());
        let config = Arc::new(Config::parse(&text).unwrap());
        let start = UtcSecond::new(2026, 1, 2, 3, 4, 5).unwrap();
        let session = SessionId::new(start, [1, 2, 3]).to_string();
        // Listings 0 and 1 fail, 2 finds the session, and 3 fails.
        let count = std::sync::atomic::AtomicUsize::new(0);
        let found = session.clone();
        let lister: engine::Lister = Arc::new(move |_| {
            if count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 2 {
                Ok(vec![found.clone()])
            } else {
                Err(std::io::Error::other("the disk did not answer"))
            }
        });
        serving(
            &folder,
            config,
            Some(lister),
            HELD,
            Writers::default(),
            async |address, token, _| {
                connect_mount(indi.address()).await;
                let before = mount_had(&indi).len();
                let mut stream = events(address, &token).await;
                let first = state_where(&mut stream, |s| s["status"] == "idle").await;
                assert_eq!(first.get("sessions"), Some(&Value::Null), "{first:#}");

                let why = "the sessions could not be listed: the disk did not answer";
                let answer = post(address, &token, "/api/commands", &list_again("a")).await;
                assert!(answer.contains("\"status\":\"refused\""), "{answer}");
                assert!(answer.contains(why), "{answer}");

                let answer = post(address, &token, "/api/commands", &list_again("b")).await;
                assert!(answer.contains("\"status\":\"done\""), "{answer}");
                let listed = state_where(&mut stream, |s| s["sessions"] != Value::Null).await;
                assert_eq!(listed["sessions"], json!([session]), "{listed:#}");
                assert_eq!(listed["status"], "idle", "{listed:#}");
                assert_eq!(listed["prompt"], Value::Null, "{listed:#}");

                // A list that could not be read again is dropped, as after a
                // Start.
                post(address, &token, "/api/commands", &list_again("c")).await;
                state_where(&mut stream, |s| s["sessions"] == Value::Null).await;

                assert_eq!(mount_had(&indi).len(), before);
                assert_eq!(stop_captures(&phd2), 0);
            },
        );
    }

    // While it lists again the core takes a Stop, and refuses a command as
    // busy: the open prompt has not been answered.
    #[test]
    fn a_stop_is_sent_and_commands_are_refused_as_busy_while_the_sessions_are_listed_again() {
        let folder = Folder::new("again-held");
        let indi = FakeIndiServer::start().unwrap();
        let phd2 = FakePhd2Server::start().unwrap();
        let text = mounted_config(&folder, indi.address(), phd2.address());
        let config = Arc::new(Config::parse(&text).unwrap());
        let (lister, begun, release) = held_back(1);
        serving(
            &folder,
            config,
            Some(lister),
            HELD,
            Writers::default(),
            async |address, token, _| {
                connect_mount(indi.address()).await;
                let mut stream = events(address, &token).await;
                state_where(&mut stream, |s| s["status"] == "idle").await;
                let mount = json!({ "command_id": "a", "run_id": "a-run", "type": "mount" });
                let answer = post(address, &token, "/api/commands", &mount.to_string()).await;
                assert!(answer.contains("needs_confirmation"), "{answer}");
                let asked = state_where(&mut stream, |s| s["prompt"]["id"].is_string()).await;

                let body = list_again("b");
                let listing = post(address, &token, "/api/commands", &body);
                let meanwhile = async {
                    until("the listing", || begun.try_recv().is_ok()).await;
                    let confirm = json!({
                        "command_id": "c",
                        "run_id": "a-run",
                        "type": "confirm",
                        "prompt_id": asked["prompt"]["id"],
                    })
                    .to_string();
                    let answer = post(address, &token, "/api/commands", &confirm).await;
                    assert!(answer.contains("the core is busy"), "{answer}");
                    let answer = post(address, &token, "/api/commands", &list_again("d")).await;
                    assert!(answer.contains("the core is busy"), "{answer}");

                    let before = mount_had(&indi).len();
                    post(address, &token, "/api/stop", "").await;
                    until("the abort and stop_capture", || {
                        mount_had(&indi).len() > before && stop_captures(&phd2) > 0
                    })
                    .await;
                    assert_eq!(mount_had(&indi)[before..], ["TELESCOPE_ABORT_MOTION"]);
                    release.send(()).unwrap();
                };
                let (answer, ()) = tokio::join!(listing, meanwhile);
                assert!(answer.contains("\"status\":\"done\""), "{answer}");
            },
        );
    }

    #[test]
    fn a_stop_is_sent_while_the_end_of_the_process_waits_for_a_journal() {
        let folder = Folder::new("stop-ending");
        let indi = FakeIndiServer::start().unwrap();
        let phd2 = FakePhd2Server::start().unwrap();
        let text = format!(
            "data_root = '{}'\n[indi]\naddress = '{}'\n[mount]\ndevice = '{MOUNT}'\n\
             [phd2]\naddress = '{}'\n",
            folder.0.join("data").display(),
            indi.address(),
            phd2.address(),
        );
        let config = Arc::new(Config::parse(&text).unwrap());
        // A journal of another data root, whose writer stalls.
        let stalled = Folder::new("stop-ending-journal");
        let writers = Writers::default();
        let (release, released) = mpsc::channel::<()>();
        let first = std::sync::atomic::AtomicBool::new(true);
        let environment = Environment {
            clock: Box::new(move || {
                if !first.swap(false, std::sync::atomic::Ordering::SeqCst) {
                    let _ = released.recv_timeout(Duration::from_secs(60));
                }
                std::time::SystemTime::now()
            }),
            writers: writers.clone(),
            ..Environment::default()
        };
        let start = SessionStart {
            plan: json!({}),
            frames: Vec::new(),
        };
        let id = SessionId::new(UtcSecond::new(2026, 1, 2, 3, 4, 5).unwrap(), [0; 3]);
        let lock = DataLock::acquire(&stalled.0.join("data")).unwrap();
        let journal = Journal::create(lock, environment, id, "a-run".into(), start).unwrap();
        journal.drop_without_waiting();
        drop(journal.step_intent(Intent {
            step: Step::Stop,
            command_id: None,
            cutoff: false,
        }));
        let logs = folder.0.clone();
        serving(
            &folder,
            config,
            None,
            HELD,
            writers.clone(),
            async |address, token, _| {
                connect_mount(indi.address()).await;
                let ending = std::thread::spawn(move || {
                    shutdown::finish(&writers, Duration::from_secs(60), &logs)
                });
                let before = mount_had(&indi).len();
                post(address, &token, "/api/stop", "").await;
                until("the abort and stop_capture", || {
                    mount_had(&indi).len() > before && stop_captures(&phd2) > 0
                })
                .await;
                assert!(
                    !ending.is_finished(),
                    "the wait ended with the writer stalled"
                );
                release.send(()).unwrap();
                until("the end", || ending.is_finished()).await;
                assert_eq!(ending.join().unwrap(), 0);
            },
        );
    }

    // Issue #102: the core's task waits for the journal before it connects
    // the mount, and reads Stop meanwhile. The connection is then not made.
    #[test]
    fn a_stop_is_read_while_the_core_waits_for_the_journal_and_the_command_is_not_sent() {
        let folder = Folder::new("stop-journal");
        let indi = FakeIndiServer::start().unwrap();
        indi.set_serial(CAMERA, Some("EXAMPLE-CAMERA-0001"));
        let phd2 = FakePhd2Server::start().unwrap();
        let text = mounted_config(&folder, indi.address(), phd2.address());
        let config = Arc::new(Config::parse(&text).unwrap());
        // The writer of the session's journal stalls at its next record once
        // this is set.
        let armed = Arc::new(AtomicBool::new(false));
        let (stalled, has_stalled) = mpsc::channel::<()>();
        let (release, released) = mpsc::channel::<()>();
        let held = Mutex::new(Some((stalled, released)));
        let recorder: engine::Recorder = {
            let armed = armed.clone();
            Arc::new(move |writers| {
                let (armed, held) = (armed.clone(), held.lock().unwrap().take());
                Environment {
                    clock: Box::new(move || {
                        if let Some((stalled, released)) = &held
                            && armed.swap(false, Ordering::SeqCst)
                        {
                            stalled.send(()).unwrap();
                            // With a limit, so that a failed test ends.
                            let _ = released.recv_timeout(Duration::from_secs(60));
                        }
                        std::time::SystemTime::now()
                    }),
                    writers,
                    ..Environment::default()
                }
            })
        };
        serving_with(
            &folder,
            config,
            |core| core.record_with(recorder),
            Writers::default(),
            async |address, token, _| {
                // The driver is left disconnected, so that the core asks to
                // connect it.
                let mut stream = events(address, &token).await;
                state_where(&mut stream, |s| s["status"] == "idle").await;
                let dark = json!({
                    "type": "dark", "seconds": 0.05, "count": 1, "gain": 139, "offset": 21,
                });
                let start = json!({
                    "command_id": "a",
                    "run_id": "a-run",
                    "type": "start",
                    "plan": { "cooling": null, "blocks": [dark] },
                })
                .to_string();
                let answer = post(address, &token, "/api/commands", &start).await;
                assert!(answer.contains("needs_confirmation"), "{answer}");
                // The tracking limits, and then the mount's connection.
                let limit = state_where(&mut stream, |s| s["prompt"]["id"].is_string()).await;
                let confirm = |command: &str, asked: &Value| {
                    json!({
                        "command_id": command,
                        "run_id": "a-run",
                        "type": "confirm",
                        "prompt_id": asked["prompt"]["id"],
                    })
                    .to_string()
                };
                post(address, &token, "/api/commands", &confirm("b", &limit)).await;
                let asked = state_where(&mut stream, |s| {
                    s["prompt"]["id"].is_string() && s["prompt"]["id"] != limit["prompt"]["id"]
                })
                .await;
                assert_eq!(asked["prompt"]["kind"], "mount_connect", "{asked:#}");

                let before = mount_had(&indi).len();
                armed.store(true, Ordering::SeqCst);
                let body = confirm("c", &asked);
                let answered = AtomicBool::new(false);
                let connecting = async {
                    let answer = post(address, &token, "/api/commands", &body).await;
                    answered.store(true, Ordering::SeqCst);
                    answer
                };
                let stopping = async {
                    until("the stalled record", || has_stalled.try_recv().is_ok()).await;
                    post(address, &token, "/api/stop", "").await;
                    until("stop_capture", || stop_captures(&phd2) > 0).await;
                    // Said while the record is still held back.
                    let state = state_where(&mut stream, stop_ended).await;
                    assert_eq!(state["stop"]["guider"]["state"], "done", "{state:#}");
                    assert!(!answered.load(Ordering::SeqCst), "{state:#}");
                    release.send(()).unwrap();
                };
                let (answer, ()) = tokio::join!(connecting, stopping);
                assert!(!answer.contains("\"status\":\"done\""), "{answer}");
                // Time for anything that was queued to arrive.
                sleep(Duration::from_millis(500)).await;
                let after = &mount_had(&indi)[before..];
                assert!(!after.iter().any(|sent| sent == "CONNECTION"), "{after:?}");
            },
        );
    }

    /// Where the file operations of a test stop: the first one `at` picks,
    /// and counts to `skip`, does not return until `release` is used.
    #[derive(Clone)]
    struct Hang {
        at: &'static str,
        /// Picked operations that are let through first.
        skip: Arc<AtomicUsize>,
        armed: Arc<AtomicBool>,
        /// How long each operation takes that does return.
        each: Duration,
        /// Operations made, and those made since the hung one.
        made: Arc<AtomicUsize>,
        held: Arc<Mutex<mpsc::Receiver<()>>>,
        release: mpsc::Sender<()>,
    }

    impl Hang {
        fn at(at: &'static str) -> Self {
            let (release, held) = mpsc::channel();
            Self {
                at,
                skip: Arc::default(),
                armed: Arc::new(AtomicBool::new(true)),
                each: Duration::ZERO,
                made: Arc::default(),
                held: Arc::new(Mutex::new(held)),
                release,
            }
        }

        fn files(&self) -> engine::Files {
            let hang = self.clone();
            Arc::new(move || {
                Box::new(Wrapped {
                    inner: Box::new(Disk) as Box<dyn FileSystem>,
                    around: hang.clone(),
                })
            })
        }

        fn release(&self) {
            self.release.send(()).unwrap();
        }
    }

    impl Around for Hang {
        type Guard = ();

        fn before(&self, name: &'static str) -> std::io::Result<()> {
            self.made.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(self.each);
            if name == self.at
                && self.armed.load(Ordering::SeqCst)
                && self.skip.fetch_sub(1, Ordering::SeqCst).wrapping_sub(1) == usize::MAX
                && self.armed.swap(false, Ordering::SeqCst)
            {
                // With a limit, so that a failed test ends.
                let held = self.held.lock().unwrap();
                let _ = held.recv_timeout(Duration::from_secs(60));
            }
            Ok(())
        }
    }

    /// The limit of a test's file operations.
    const DISK: Duration = Duration::from_secs(2);

    fn unanswered() -> String {
        "the data root did not answer within 2 s".to_owned()
    }

    fn dark_plan() -> Value {
        let dark = json!({
            "type": "dark", "seconds": 0.05, "count": 1, "gain": 139, "offset": 21,
        });
        json!({ "plan": { "cooling": null, "blocks": [dark] } })
    }

    fn camera_config(folder: &Folder, indi: SocketAddr) -> Arc<Config> {
        let text = format!(
            "data_root = '{}'\n[indi]\naddress = '{indi}'\n\
             [camera]\ndevice = '{CAMERA}'\nserial = 'EXAMPLE-CAMERA-0001'\n\
             [filter_wheel]\nnone = true\n\
             [deadlines]\ncamera_connect_seconds = 5\ncamera_command_seconds = 5\n\
             cooler_command_seconds = 5\ncooling_wait_seconds = 5\n\
             exposure_start_seconds = 5\nexposure_download_seconds = 5\n",
            folder.0.join("data").display(),
        );
        Arc::new(Config::parse(&text).unwrap())
    }

    /// The journal of the one session under the data root.
    fn journal_of(folder: &Folder, session: &str) -> String {
        let path = folder.0.join("data").join(session).join("journal.jsonl");
        fs::read_to_string(path).unwrap_or_default()
    }

    /// A session on disk whose journal has no more than its start and, if
    /// `unresolved`, a filter move with no outcome.
    fn session_on_disk(folder: &Folder, unresolved: bool) -> SessionId {
        let start = UtcSecond::new(2026, 1, 2, 3, 4, 5).unwrap();
        let id = SessionId::new(start, [1, 2, 3]);
        let lock = DataLock::acquire(&folder.0.join("data")).unwrap();
        let plan = Plan::from_json(&dark_plan()["plan"]).unwrap();
        let start = SessionStart {
            plan: plan.to_json(),
            frames: plan.shots(id).iter().map(|(_, shot)| shot.frame).collect(),
        };
        let environment = Environment::default();
        let journal = Journal::create(lock, environment, id, "a-run".into(), start).unwrap();
        if unresolved {
            drop(journal.step_intent(Intent {
                step: Step::Filter { slot: 2 },
                command_id: None,
                cutoff: false,
            }));
        }
        id
    }

    // Issue #543. The open that is given up holds the data lock until the
    // disk answers, and makes no further operation then.
    #[test]
    fn a_reopen_that_the_disk_never_answers_is_given_up_and_writes_nothing_more() {
        let folder = Folder::new("hung-reopen");
        let indi = FakeIndiServer::start().unwrap();
        indi.set_serial(CAMERA, Some("EXAMPLE-CAMERA-0001"));
        let id = session_on_disk(&folder, false);
        // Reconcile's look at the session's folder.
        let hang = Hang::at("list");
        let files = hang.files();
        serving_with(
            &folder,
            camera_config(&folder, indi.address()),
            |core| core.open_with(files, DISK),
            Writers::default(),
            async |address, token, _| {
                let mut stream = events(address, &token).await;
                state_where(&mut stream, |s| s["status"] == "idle").await;
                let resume = json!({ "session": id.to_string() });
                let answer = command(address, &token, "a", "resume", resume.clone()).await;
                assert!(answer.contains(&unanswered()), "{answer}");
                let state = state_where(&mut stream, |s| s["status"] == "idle").await;
                assert!(
                    said(
                        &state,
                        &format!("the session was not opened: {}", unanswered())
                    ),
                    "{state:#}"
                );
                assert_eq!(state["session"], Value::Null, "{state:#}");

                // The core takes commands again.
                let answer = command(address, &token, "b", "list_sessions", json!({})).await;
                assert!(answer.contains("\"status\":\"done\""), "{answer}");

                let made = hang.made.load(Ordering::SeqCst);
                let before = journal_of(&folder, &id.to_string());
                hang.release();
                until("the lock", || {
                    DataLock::acquire(&folder.0.join("data")).is_ok()
                })
                .await;
                assert_eq!(hang.made.load(Ordering::SeqCst), made);
                assert_eq!(journal_of(&folder, &id.to_string()), before);

                // With the disk answering, the session opens.
                let answer = command(address, &token, "c", "resume", resume).await;
                assert!(answer.contains("\"status\":\"done\""), "{answer}");
            },
        );
    }

    // Issue #543, the data root's lock.
    #[test]
    fn a_start_whose_lock_never_returns_is_given_up() {
        let folder = Folder::new("hung-lock");
        let indi = FakeIndiServer::start().unwrap();
        indi.set_serial(CAMERA, Some("EXAMPLE-CAMERA-0001"));
        let hang = Hang::at("lock");
        let files = hang.files();
        serving_with(
            &folder,
            camera_config(&folder, indi.address()),
            |core| core.open_with(files, DISK),
            Writers::default(),
            async |address, token, _| {
                let mut stream = events(address, &token).await;
                state_where(&mut stream, |s| s["status"] == "idle").await;
                let answer = command(address, &token, "a", "start", dark_plan()).await;
                assert!(answer.contains(&unanswered()), "{answer}");
                let state = state_where(&mut stream, |s| s["status"] == "idle").await;
                assert!(
                    said(
                        &state,
                        &format!("the session did not start: {}", unanswered())
                    ),
                    "{state:#}"
                );
                assert_eq!(state["sessions"], json!([]), "{state:#}");
                hang.release();
            },
        );
    }

    // Issue #543. Here the disk stops answering once the session is made, at
    // the record of the camera's connection, which is then not sent.
    #[test]
    fn a_start_whose_journal_stops_answering_is_given_up_and_sends_no_more() {
        let folder = Folder::new("hung-intent");
        let indi = FakeIndiServer::start().unwrap();
        indi.set_serial(CAMERA, Some("EXAMPLE-CAMERA-0001"));
        let (release, released) = mpsc::channel::<()>();
        let released = Mutex::new(Some(released));
        let recorder: engine::Recorder = Arc::new(move |writers| {
            let released = released.lock().unwrap().take();
            let mut environment = Environment {
                writers,
                ..Environment::default()
            };
            if let Some(released) = released {
                let hang = Hang {
                    held: Arc::new(Mutex::new(released)),
                    ..Hang::at("append")
                };
                // After `session_started`.
                hang.skip.store(1, Ordering::SeqCst);
                environment.files = (hang.files())();
            }
            environment
        });
        serving_with(
            &folder,
            camera_config(&folder, indi.address()),
            |core| {
                core.record_with(recorder);
                core.open_with(Arc::new(|| Box::new(Disk)), DISK);
            },
            Writers::default(),
            async |address, token, _| {
                let mut stream = events(address, &token).await;
                state_where(&mut stream, |s| s["status"] == "idle").await;
                let answer = command(address, &token, "a", "start", dark_plan()).await;
                assert!(answer.contains(&unanswered()), "{answer}");
                let state = state_where(&mut stream, |s| s["status"] == "idle").await;
                assert!(
                    said(
                        &state,
                        &format!("the session did not start: {}", unanswered())
                    ),
                    "{state:#}"
                );
                let sent = indi.received().into_iter();
                let sent = sent.filter(|r| r.element.name.starts_with("new")).count();
                assert_eq!(sent, 0);
                release.send(()).unwrap();
            },
        );
    }

    // Issue #543. The mount's state is unknown, as after every start: an open
    // that is given up sends it nothing.
    #[test]
    fn a_reopen_with_a_mount_that_is_given_up_sends_the_mount_nothing() {
        let folder = Folder::new("hung-mounted");
        let indi = FakeIndiServer::start().unwrap();
        indi.set_serial(CAMERA, Some("EXAMPLE-CAMERA-0001"));
        let phd2 = FakePhd2Server::start().unwrap();
        let text = mounted_config(&folder, indi.address(), phd2.address());
        let config = Arc::new(Config::parse(&text).unwrap());
        let id = session_on_disk(&folder, false);
        let hang = Hang::at("list");
        let files = hang.files();
        serving_with(
            &folder,
            config,
            |core| core.open_with(files, DISK),
            Writers::default(),
            async |address, token, _| {
                connect_mount(indi.address()).await;
                let before = mount_had(&indi).len();
                let mut stream = events(address, &token).await;
                state_where(&mut stream, |s| s["status"] == "idle").await;
                let resume = json!({ "session": id.to_string() });
                command(address, &token, "a", "resume", resume).await;
                let asked =
                    state_where(&mut stream, |s| s["prompt"]["kind"] == "cutoff_limit").await;
                let prompt = json!({ "prompt_id": asked["prompt"]["id"] });
                let answer = command(address, &token, "b", "confirm", prompt).await;
                assert!(answer.contains(&unanswered()), "{answer}");
                let state = state_where(&mut stream, |s| s["status"] == "idle").await;
                assert!(
                    said(
                        &state,
                        &format!("the session was not opened: {}", unanswered())
                    ),
                    "{state:#}"
                );
                assert_eq!(state["prompt"], Value::Null, "{state:#}");
                hang.release();
                sleep(Duration::from_millis(500)).await;
                assert_eq!(mount_had(&indi).len(), before);
                assert_eq!(stop_captures(&phd2), 0);
            },
        );
    }

    // Issue #543, a decision on a session: a reopening of it.
    #[test]
    fn a_resolve_that_the_disk_never_answers_is_given_up() {
        let folder = Folder::new("hung-resolve");
        let indi = FakeIndiServer::start().unwrap();
        indi.set_serial(CAMERA, Some("EXAMPLE-CAMERA-0001"));
        let id = session_on_disk(&folder, true);
        let hang = Hang::at("list");
        hang.armed.store(false, Ordering::SeqCst);
        let files = hang.files();
        serving_with(
            &folder,
            camera_config(&folder, indi.address()),
            |core| core.open_with(files, DISK),
            Writers::default(),
            async |address, token, _| {
                let mut stream = events(address, &token).await;
                state_where(&mut stream, |s| s["status"] == "idle").await;
                let resume = json!({ "session": id.to_string() });
                command(address, &token, "a", "resume", resume).await;
                let asked = state_where(&mut stream, |s| s["prompt"]["id"].is_string()).await;
                assert_eq!(asked["status"], "needs_resolution", "{asked:#}");

                hang.armed.store(true, Ordering::SeqCst);
                let before = journal_of(&folder, &id.to_string());
                let prompt = json!({ "prompt_id": asked["prompt"]["id"] });
                let answer = command(address, &token, "b", "resolve", prompt).await;
                assert!(
                    answer.contains(&format!("{}; whether", unanswered())),
                    "{answer}"
                );
                // Asked again, and nothing was resolved.
                let again = state_where(&mut stream, |s| {
                    s["prompt"]["id"].is_string() && s["prompt"]["id"] != asked["prompt"]["id"]
                })
                .await;
                assert_eq!(again["status"], "needs_resolution", "{again:#}");
                hang.release();
                until("the lock", || {
                    DataLock::acquire(&folder.0.join("data")).is_ok()
                })
                .await;
                let added = journal_of(&folder, &id.to_string()).split_off(before.len());
                assert!(!added.contains("operator_resolved"), "{added}");

                let prompt = json!({ "prompt_id": again["prompt"]["id"] });
                let answer = command(address, &token, "c", "resolve", prompt).await;
                assert!(answer.contains("\"status\":\"done\""), "{answer}");
                state_where(&mut stream, |s| s["status"] == "ready_to_resume").await;
            },
        );
    }

    // The limit is on one operation: an open that takes longer than it in all,
    // on a disk that answers, goes through.
    #[test]
    fn an_open_on_a_slow_disk_that_answers_is_not_given_up() {
        let folder = Folder::new("slow-disk");
        let indi = FakeIndiServer::start().unwrap();
        indi.set_serial(CAMERA, Some("EXAMPLE-CAMERA-0001"));
        let id = session_on_disk(&folder, false);
        let mut hang = Hang::at("nothing");
        hang.each = Duration::from_millis(400);
        let files = hang.files();
        let limit = Duration::from_secs(1);
        serving_with(
            &folder,
            camera_config(&folder, indi.address()),
            |core| core.open_with(files, limit),
            Writers::default(),
            async |address, token, _| {
                let mut stream = events(address, &token).await;
                state_where(&mut stream, |s| s["status"] == "idle").await;
                let from = std::time::Instant::now();
                let resume = json!({ "session": id.to_string() });
                let answer = command(address, &token, "a", "resume", resume).await;
                assert!(answer.contains("\"status\":\"done\""), "{answer}");
                assert!(from.elapsed() > limit, "{:?}", from.elapsed());
            },
        );
    }
    /// Waits until `hang` holds an operation, keeps it held for longer than
    /// the limit, and lets it go.
    async fn held_past_the_limit(hang: &Hang) {
        until("the hung operation", || !hang.armed.load(Ordering::SeqCst)).await;
        sleep(DISK + Duration::from_secs(1)).await;
        hang.release();
    }

    // The watch stays around an open session's journal and frame files, and
    // gives nothing up there: an operation that takes longer than the limit is
    // waited for, and none after it is refused.
    #[test]
    fn a_write_of_an_open_session_that_takes_longer_than_the_limit_is_not_refused() {
        let folder = Folder::new("slow-capture");
        let indi = FakeIndiServer::start().unwrap();
        indi.set_serial(CAMERA, Some("EXAMPLE-CAMERA-0001"));
        indi.set_image(delivery());
        let (journal, frames) = (Hang::at("sync"), Hang::at("sync_frame"));
        journal.armed.store(false, Ordering::SeqCst);
        frames.armed.store(false, Ordering::SeqCst);
        let recorder: engine::Recorder = {
            let files = journal.files();
            Arc::new(move |writers| Environment {
                files: files(),
                writers,
                ..Environment::default()
            })
        };
        let files = frames.files();
        serving_with(
            &folder,
            camera_config(&folder, indi.address()),
            |core| {
                core.record_with(recorder);
                core.open_with(files, DISK);
            },
            Writers::default(),
            async |address, token, _| {
                let mut stream = events(address, &token).await;
                state_where(&mut stream, |s| s["status"] == "idle").await;
                command(address, &token, "a", "start", dark_plan()).await;
                let asked = state_where(&mut stream, |s| s["prompt"]["kind"] == "cover").await;

                // The session is open. The next record's sync is the cover's,
                // and the next frame file synced is the dark.
                journal.armed.store(true, Ordering::SeqCst);
                frames.armed.store(true, Ordering::SeqCst);
                let prompt = json!({ "prompt_id": asked["prompt"]["id"] });
                let confirming = command(address, &token, "b", "confirm", prompt);
                let meanwhile = async {
                    held_past_the_limit(&journal).await;
                    held_past_the_limit(&frames).await;
                };
                let (answer, ()) = tokio::join!(confirming, meanwhile);
                assert!(answer.contains("\"status\":\"done\""), "{answer}");
                let state = state_where(&mut stream, |s| s["status"] == "finished").await;
                let session = state["session"].as_str().unwrap();
                let records = journal_of(&folder, session);
                assert!(records.contains("frame_saved"), "{records}");
            },
        );
    }

    fn disk_alert(state: &Value) -> Option<&str> {
        state["data_root"]["alert"].as_str()
    }

    /// Holds one operation of an open session's journal or frame files, and
    /// expects the alert once it has not returned for the limit, and none
    /// once it has. With `reopened` the session is one opened again.
    fn alerts_while_held(name: &str, at: &'static str, journal: bool, reopened: bool) {
        let folder = Folder::new(name);
        let indi = FakeIndiServer::start().unwrap();
        indi.set_serial(CAMERA, Some("EXAMPLE-CAMERA-0001"));
        indi.set_image(delivery());
        let on_disk = reopened.then(|| session_on_disk(&folder, false));
        let hang = Hang::at(at);
        hang.armed.store(false, Ordering::SeqCst);
        let recorder: Option<engine::Recorder> = journal.then(|| {
            let files = hang.files();
            Arc::new(move |writers| Environment {
                files: files(),
                writers,
                ..Environment::default()
            }) as engine::Recorder
        });
        let files = if journal {
            Arc::new(|| Box::new(Disk) as Box<dyn FileSystem>) as engine::Files
        } else {
            hang.files()
        };
        serving_with(
            &folder,
            camera_config(&folder, indi.address()),
            |core| {
                if let Some(recorder) = recorder {
                    core.record_with(recorder);
                }
                core.open_with(files, DISK);
            },
            Writers::default(),
            async |address, token, _| {
                let mut stream = events(address, &token).await;
                state_where(&mut stream, |s| s["status"] == "idle").await;
                match on_disk {
                    Some(id) => {
                        let resume = json!({ "session": id.to_string() });
                        command(address, &token, "a", "resume", resume).await;
                        // Opened only, with the devices not yet connected;
                        // one Resume connects them, the next takes it on.
                        command(address, &token, "r", "resume", json!({})).await;
                        command(address, &token, "s", "resume", json!({})).await;
                    }
                    None => {
                        command(address, &token, "a", "start", dark_plan()).await;
                    }
                }
                let asked = state_where(&mut stream, |s| s["prompt"]["kind"] == "cover").await;
                assert_eq!(disk_alert(&asked), None, "{asked:#}");

                hang.armed.store(true, Ordering::SeqCst);
                let prompt = json!({ "prompt_id": asked["prompt"]["id"] });
                let confirming = command(address, &token, "b", "confirm", prompt);
                let meanwhile = async {
                    until("the hung operation", || !hang.armed.load(Ordering::SeqCst)).await;
                    let held = std::time::Instant::now();
                    let state = state_where(&mut stream, |s| disk_alert(s).is_some()).await;
                    // Not before the limit. The margin is the time it took to
                    // see that the operation was held.
                    let waited = held.elapsed();
                    assert!(waited > DISK - Duration::from_millis(500), "{waited:?}");
                    let alert = disk_alert(&state).unwrap();
                    assert!(alert.contains("The disk is not answering"), "{alert}");
                    assert!(alert.contains("has not returned within 2 s"), "{alert}");
                    assert!(alert.contains("the sequence is waiting on it"), "{alert}");
                    assert!(
                        alert.contains("Nothing more is exposed or saved"),
                        "{alert}"
                    );
                    // No mount here: nothing is said of one.
                    assert!(!alert.contains("flip"), "{alert}");
                    assert!(!alert.contains("cutoff"), "{alert}");
                    // Nothing is given up: it stays as long as the disk does
                    // not answer, and the sequence with it.
                    sleep(Duration::from_secs(1)).await;
                    hang.release();
                    // It clears, and the sequence goes on to its end. One
                    // wait: a single snapshot may say both.
                    let state = state_where(&mut stream, |s| {
                        disk_alert(s).is_none() && s["status"] == "finished"
                    })
                    .await;
                    assert_eq!(state["data_root"]["alert"], Value::Null, "{state:#}");
                    state
                };
                let (answer, state) = tokio::join!(confirming, meanwhile);
                assert!(answer.contains("\"status\":\"done\""), "{answer}");
                let records = journal_of(&folder, state["session"].as_str().unwrap());
                assert!(records.contains("frame_saved"), "{records}");
            },
        );
    }

    // Issue #558.
    #[test]
    fn a_journal_append_that_does_not_return_raises_an_alert_until_it_does() {
        alerts_while_held("alert-append", "append", true, false);
    }

    #[test]
    fn a_frame_write_that_does_not_return_raises_an_alert_until_it_does() {
        alerts_while_held("alert-write", "write", false, false);
    }

    #[test]
    fn a_frame_sync_of_a_reopened_session_that_does_not_return_raises_an_alert() {
        alerts_while_held("alert-reopened", "sync_frame", false, true);
    }

    // Issue #558: an operation that returns within the limit raises nothing.
    #[test]
    fn a_write_that_returns_within_the_limit_raises_no_alert() {
        let folder = Folder::new("alert-none");
        let indi = FakeIndiServer::start().unwrap();
        indi.set_serial(CAMERA, Some("EXAMPLE-CAMERA-0001"));
        indi.set_image(delivery());
        let frames = Hang::at("sync_frame");
        frames.armed.store(false, Ordering::SeqCst);
        let files = frames.files();
        serving_with(
            &folder,
            camera_config(&folder, indi.address()),
            |core| core.open_with(files, DISK),
            Writers::default(),
            async |address, token, _| {
                let mut stream = events(address, &token).await;
                state_where(&mut stream, |s| s["status"] == "idle").await;
                command(address, &token, "a", "start", dark_plan()).await;
                let asked = state_where(&mut stream, |s| s["prompt"]["kind"] == "cover").await;

                frames.armed.store(true, Ordering::SeqCst);
                let prompt = json!({ "prompt_id": asked["prompt"]["id"] });
                let confirming = command(address, &token, "b", "confirm", prompt);
                let meanwhile = async {
                    until("the hung operation", || {
                        !frames.armed.load(Ordering::SeqCst)
                    })
                    .await;
                    sleep(DISK / 2).await;
                    frames.release();
                };
                let watching = state_where(&mut stream, |s| {
                    assert_eq!(disk_alert(s), None, "{s:#}");
                    s["status"] == "finished"
                });
                let (answer, (), _) = tokio::join!(confirming, meanwhile, watching);
                assert!(answer.contains("\"status\":\"done\""), "{answer}");
            },
        );
    }

    // Issue #558: the alert changes nothing. With the journal not answering,
    // the cutoff still turns tracking off (ADR 0024) and Stop is still sent.
    #[test]
    fn stop_and_the_cutoff_act_while_the_disk_alert_shows() {
        let folder = Folder::new("alert-mounted");
        let indi = FakeIndiServer::start().unwrap();
        indi.set_serial(CAMERA, Some("EXAMPLE-CAMERA-0001"));
        indi.set_image(delivery());
        let phd2 = FakePhd2Server::start().unwrap();
        let text = mounted_config(&folder, indi.address(), phd2.address());
        let config = Arc::new(Config::parse(&text).unwrap());
        let journal = Hang::at("append");
        journal.armed.store(false, Ordering::SeqCst);
        let recorder: engine::Recorder = {
            let files = journal.files();
            Arc::new(move |writers| Environment {
                files: files(),
                writers,
                ..Environment::default()
            })
        };
        serving_with(
            &folder,
            config,
            |core| {
                core.record_with(recorder);
                core.open_with(Arc::new(|| Box::new(Disk)), DISK);
            },
            Writers::default(),
            async |address, token, _| {
                connect_mount(indi.address()).await;
                track(indi.address()).await;
                let mut stream = events(address, &token).await;
                state_where(&mut stream, |s| s["status"] == "idle").await;
                command(address, &token, "a", "start", dark_plan()).await;
                for (id, kind) in [("b", "cutoff_limit"), ("c", "mount_state")] {
                    let asked = state_where(&mut stream, |s| s["prompt"]["kind"] == kind).await;
                    let prompt = json!({ "prompt_id": asked["prompt"]["id"] });
                    let answer = command(address, &token, id, "confirm", prompt).await;
                    assert!(answer.contains("\"status\":\"done\""), "{answer}");
                }
                let asked = state_where(&mut stream, |s| {
                    s["prompt"]["kind"] == "cover"
                        && s["mount"]["readings"]["position"]["state"] == "settled"
                })
                .await;
                let ra = &asked["mount"]["readings"]["position"]["value"]["ra_hours"];
                let ra = ra.as_f64().unwrap();
                let before = mount_had(&indi).len();

                journal.armed.store(true, Ordering::SeqCst);
                let prompt = json!({ "prompt_id": asked["prompt"]["id"] });
                let confirming = command(address, &token, "d", "confirm", prompt);
                let meanwhile = async {
                    let state = state_where(&mut stream, |s| disk_alert(s).is_some()).await;
                    let alert = disk_alert(&state).unwrap();
                    assert!(alert.contains("a flip that is due is not sent"), "{alert}");
                    assert!(
                        alert.contains("The tracking cutoff still turns tracking off"),
                        "{alert}"
                    );
                    // The alert itself sends nothing.
                    assert_eq!(mount_had(&indi).len(), before);
                    assert_eq!(stop_captures(&phd2), 0);

                    // Past `h_max_seconds` less the lead.
                    indi.set_sidereal_time((ra + 850.0 / 3600.0).rem_euclid(24.0));
                    let cut = state_where(&mut stream, |s| {
                        s["mount"]["cutoff"]
                            .as_str()
                            .is_some_and(|text| text.contains("tracking was confirmed off"))
                    })
                    .await;
                    let alert = disk_alert(&cut).unwrap();
                    // It has acted, and no longer can.
                    assert!(alert.contains("No tracking cutoff can act"), "{alert}");
                    assert_eq!(mount_had(&indi)[before..], ["TELESCOPE_TRACK_STATE"]);

                    let stops = stop_captures(&phd2);
                    post(address, &token, "/api/stop", "").await;
                    let stopped = state_where(&mut stream, stop_ended).await;
                    assert!(disk_alert(&stopped).is_some(), "{stopped:#}");
                    assert_eq!(stopped["stop"]["mount"]["state"], "done", "{stopped:#}");
                    assert!(stop_captures(&phd2) > stops);
                    journal.release();
                };
                let (_, ()) = tokio::join!(confirming, meanwhile);
                state_where(&mut stream, |s| {
                    disk_alert(s).is_none() && s["status"] == "stopped"
                })
                .await;
            },
        );
    }

    /// A `resolve` whose decision is held at the operation `at`, after `skip`
    /// of those, until it has been given up. The session is then opened again.
    fn resolve_held_at(at: &'static str, skip: usize) {
        let folder = Folder::new(&format!("late-{at}"));
        let indi = FakeIndiServer::start().unwrap();
        indi.set_serial(CAMERA, Some("EXAMPLE-CAMERA-0001"));
        let id = session_on_disk(&folder, true);
        let hang = Hang::at(at);
        hang.armed.store(false, Ordering::SeqCst);
        let files = hang.files();
        serving_with(
            &folder,
            camera_config(&folder, indi.address()),
            |core| core.open_with(files, DISK),
            Writers::default(),
            async |address, token, _| {
                let mut stream = events(address, &token).await;
                state_where(&mut stream, |s| s["status"] == "idle").await;
                let resume = json!({ "session": id.to_string() });
                command(address, &token, "a", "resume", resume.clone()).await;
                let asked = state_where(&mut stream, |s| s["prompt"]["id"].is_string()).await;
                assert_eq!(asked["status"], "needs_resolution", "{asked:#}");

                hang.skip.store(skip, Ordering::SeqCst);
                hang.armed.store(true, Ordering::SeqCst);
                let before = journal_of(&folder, &id.to_string());
                let prompt = json!({ "prompt_id": asked["prompt"]["id"] });
                let answer = command(address, &token, "b", "resolve", prompt).await;
                assert!(answer.contains(&unanswered()), "{answer}");
                assert!(
                    answer.contains("whether the decision was recorded is not known"),
                    "{answer}"
                );
                hang.release();
                until("the lock", || {
                    DataLock::acquire(&folder.0.join("data")).is_ok()
                })
                .await;
                // The held operation finished, so the decision is there.
                let added = journal_of(&folder, &id.to_string()).split_off(before.len());
                assert!(added.contains("operator_resolved"), "{added}");
                assert!(!added.contains("operator_answered"), "{added}");

                let answer = command(address, &token, "c", "resume", resume).await;
                assert!(answer.contains("\"status\":\"done\""), "{answer}");
                command(address, &token, "r", "resume", json!({})).await;
                command(address, &token, "s", "resume", json!({})).await;
                let state = state_where(&mut stream, |s| s["prompt"]["kind"] == "cover").await;
                assert_eq!(state["unknown_steps"], json!([]), "{state:#}");
            },
        );
    }

    // The appends of a resolve are `run_started` and then the decision.
    #[test]
    fn a_decision_appended_after_the_limit_is_found_when_the_session_is_opened_again() {
        resolve_held_at("append", 1);
    }

    // Its syncs are the journal's on opening, `run_started`'s and then the
    // decision's.
    #[test]
    fn a_decision_synced_after_the_limit_is_found_when_the_session_is_opened_again() {
        resolve_held_at("sync", 2);
    }

    const CRASH_ROOT: &str = "POSTVORTA_TEST_OPEN_ROOT";
    const CRASH_POINT: &str = "POSTVORTA_TEST_OPEN_POINT";
    const CRASH_INDI: &str = "POSTVORTA_TEST_OPEN_INDI";
    const CRASH_POINTS: [CrashPoint; 3] = [
        CrashPoint::AfterTempSync,
        CrashPoint::AfterCommitIntent,
        CrashPoint::AfterSaved,
    ];

    /// A delivery of the fake camera: a 4 by 4 image, made here by hand, with
    /// the header cards a driver gives.
    fn delivery() -> Vec<u8> {
        let cards = [
            "SIMPLE  =                    T",
            "BITPIX  =                   16",
            "NAXIS   =                    2",
            "NAXIS1  =                    4",
            "NAXIS2  =                    4",
            "BZERO   =                32768",
            "BSCALE  =                    1",
            "ROWORDER= 'TOP-DOWN'",
            "INSTRUME= 'Fake Camera'",
            "EXPTIME =                 0.05",
            "XBINNING=                    1",
            "YBINNING=                    1",
            "XPIXSZ  =                  3.8",
            "YPIXSZ  =                  3.8",
            "CCD-TEMP=                -10.0",
            "IMAGETYP= 'Dark Frame'",
            "DATE-OBS= '2000-01-02T03:04:05.678'",
            "GAIN    =                  139",
            "OFFSET  =                   21",
            "END",
        ];
        let header: String = cards.iter().map(|card| format!("{card:<80}")).collect();
        let mut bytes = format!("{header:<2880}").into_bytes();
        // Sixteen pixels of value 32768, in a block of their own.
        bytes.resize(2 * 2880, 0);
        bytes
    }

    /// The core takes one dark, in a session it opened through the watched
    /// files, and is stopped at a point of its commit.
    #[test]
    #[ignore = "run by the test below, in a process of its own"]
    fn crash_child() {
        let (Ok(root), Ok(point), Ok(indi)) = (
            std::env::var(CRASH_ROOT),
            std::env::var(CRASH_POINT),
            std::env::var(CRASH_INDI),
        ) else {
            return;
        };
        let point = CRASH_POINTS.into_iter().find(|p| format!("{p:?}") == point);
        let folder = Folder(root.into());
        crash::arm(point.unwrap());
        serving_with(
            &folder,
            camera_config(&folder, indi.parse().unwrap()),
            |_| {},
            Writers::default(),
            async |address, token, _| {
                let mut stream = events(address, &token).await;
                state_where(&mut stream, |s| s["status"] == "idle").await;
                command(address, &token, "a", "start", dark_plan()).await;
                let asked = state_where(&mut stream, |s| s["prompt"]["id"].is_string()).await;
                let prompt = json!({ "prompt_id": asked["prompt"]["id"] });
                command(address, &token, "b", "confirm", prompt).await;
                sleep(Duration::from_secs(60)).await;
            },
        );
    }

    // A session's frames are written through the files it was opened on
    // (ADR 0093): stopped on each side of the commit, restart finds the same
    // as before.
    #[test]
    fn a_stop_on_each_side_of_the_commit_of_a_frame_of_an_opened_session() {
        for point in CRASH_POINTS {
            let folder = Folder::new(&format!("crash-{point:?}"));
            let indi = FakeIndiServer::start().unwrap();
            indi.set_serial(CAMERA, Some("EXAMPLE-CAMERA-0001"));
            indi.set_image(delivery());
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["tests::crash_child", "--exact", "--ignored", "--nocapture"])
                .env(CRASH_ROOT, &folder.0)
                .env(CRASH_POINT, format!("{point:?}"))
                .env(CRASH_INDI, indi.address().to_string())
                .output()
                .unwrap();
            // Aborted, not finished and not failed.
            assert_eq!(output.status.code(), None, "{point:?}: {output:?}");

            let data = folder.0.join("data");
            let sessions = engine::read_sessions(data.clone()).unwrap();
            let id = sessions[0].parse().unwrap();
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let session = runtime.block_on(wiring::open_session(
                data,
                id,
                "run-2".into(),
                Environment::default(),
                Box::new(Disk),
                |_| {},
            ));
            let frames = session.unwrap().report.unwrap().frames;
            let [frame] = frames.as_slice() else {
                panic!("{point:?}: {frames:?}");
            };
            match (point, &frame.status) {
                (CrashPoint::AfterTempSync, Status::UnverifiedKept { .. }) => {}
                (CrashPoint::AfterCommitIntent, Status::Saved { recovered, .. }) => {
                    assert!(*recovered);
                }
                (CrashPoint::AfterSaved, Status::Saved { recovered, .. }) => {
                    assert!(!recovered);
                }
                (point, status) => panic!("{point:?}: {status:?}"),
            }
        }
    }
}
