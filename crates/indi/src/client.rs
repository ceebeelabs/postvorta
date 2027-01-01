//! The control connection: one reader task, one writer task and the state
//! between them.

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use postvorta_model::{DeviceEvent, Outcome};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::AbortHandle;
use tokio::time::{Instant, timeout, timeout_at};

use crate::command::{Command, escape};
use crate::element::{Element, Elements};
use crate::events::DeviceWatch;
use crate::state::{Change, LightState, Link, Pending, Snapshot};

/// The version of the protocol the client asks for.
const GET_PROPERTIES: &[u8] = b"<getProperties version='1.7'/>\n";

/// Why there is no new connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectError(pub String);

impl fmt::Display for ConnectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConnectError {}

/// A message on its way out, and the last moment it may still be written.
struct Outgoing {
    bytes: Vec<u8>,
    deadline: Instant,
}

/// One TCP connection. Dropping it stops both tasks, which closes the socket
/// and discards whatever was not yet written.
struct Connection {
    generation: u64,
    queue: mpsc::UnboundedSender<Outgoing>,
    tasks: Vec<AbortHandle>,
}

impl Drop for Connection {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

/// Who waits for the answer to a command, and until when it counts.
struct Waiter {
    deadline: Instant,
    outcome: oneshot::Sender<Outcome>,
}

fn no_answer_in_time() -> Outcome {
    Outcome::Unknown("no answer before the deadline".to_string())
}

struct Inner {
    connection: Option<Connection>,
    generations: u64,
    state: Snapshot,
    /// By device and property.
    waiting: HashMap<(String, String), Waiter>,
    /// Whoever listens for devices coming and going on this connection.
    watchers: Vec<mpsc::UnboundedSender<DeviceEvent>>,
}

impl Inner {
    /// Takes in one element from the server.
    fn take(&mut self, element: &Element) {
        let device = element.attribute("device").unwrap_or_default();
        let had = self.state.has_device(device);
        let change = self.state.apply(element);
        let device = device.to_string();
        let whole = element.name == "delProperty" && element.attribute("name").is_none();
        if had && whole {
            self.tell(DeviceEvent::Removed { device });
        } else if !had && self.state.has_device(&device) {
            self.tell(DeviceEvent::Appeared { device });
        }
        if let Some(change) = change {
            self.apply(change);
        }
    }

    /// Never waits: each watcher has a queue of its own.
    fn tell(&mut self, event: DeviceEvent) {
        self.watchers
            .retain(|watcher| watcher.send(event.clone()).is_ok());
    }

    fn apply(&mut self, change: Change) {
        match change {
            Change::Set {
                device,
                name,
                state,
                accepted,
            } => {
                let outcome = match state {
                    Some(LightState::Busy) if accepted => Outcome::Done,
                    Some(LightState::Busy) => return,
                    Some(LightState::Ok) => Outcome::Done,
                    Some(LightState::Alert) => {
                        Outcome::Failed("the device reported Alert".to_string())
                    }
                    Some(LightState::Idle) => Outcome::Unknown(
                        "the device answered Idle, which does not say that it completed"
                            .to_string(),
                    ),
                    None => Outcome::Unknown("the answer could not be read".to_string()),
                };
                if let Some(waiter) = self.waiting.remove(&(device, name)) {
                    // Judged on arrival: the caller may only look later.
                    let outcome = if Instant::now() < waiter.deadline {
                        outcome
                    } else {
                        no_answer_in_time()
                    };
                    // The caller may have stopped waiting.
                    let _ = waiter.outcome.send(outcome);
                }
            }
            Change::Deleted { device, name } => {
                let gone: Vec<(String, String)> = self
                    .waiting
                    .keys()
                    .filter(|(d, n)| *d == device && name.as_ref().is_none_or(|name| n == name))
                    .cloned()
                    .collect();
                for key in gone {
                    if let Some(waiter) = self.waiting.remove(&key) {
                        let _ = waiter.outcome.send(Outcome::Unknown(
                            "the property was deleted before it answered".to_string(),
                        ));
                    }
                }
            }
        }
    }
}

struct Shared {
    server: SocketAddr,
    inner: Mutex<Inner>,
    /// Marked after every change to what the snapshot says.
    changed: watch::Sender<()>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        // Every change is complete before anything that could panic.
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Ends the connection of this generation, if it is still the current one.
    fn lose(&self, generation: u64, why: &str) {
        let mut inner = self.lock();
        if inner
            .connection
            .as_ref()
            .is_none_or(|c| c.generation != generation)
        {
            return;
        }
        inner.connection = None;
        inner.state = inner.state.after(Link::Lost(why.to_string()), true);
        inner.tell(DeviceEvent::Lost {
            reason: why.to_string(),
        });
        inner.watchers.clear();
        for (_, waiter) in inner.waiting.drain() {
            let outcome = Outcome::Unknown(format!("the connection was lost: {why}"));
            let _ = waiter.outcome.send(outcome);
        }
        drop(inner);
        self.changed.send_replace(());
    }
}

/// The reading side of one INDI server's control connection. Clones share it.
/// It cannot send a command: that takes a [`DeviceHandle`].
#[derive(Clone)]
pub struct Client {
    shared: Arc<Shared>,
}

impl Client {
    /// A client that is not connected yet, and the one set of send handles
    /// that goes with it.
    pub fn new(server: SocketAddr) -> (Self, Claims) {
        let client = Self {
            shared: Arc::new(Shared {
                server,
                inner: Mutex::new(Inner {
                    connection: None,
                    generations: 0,
                    state: Snapshot::new(Link::NeverConnected),
                    waiting: HashMap::new(),
                    watchers: Vec::new(),
                }),
                changed: watch::Sender::new(()),
            }),
        };
        let claims = Claims {
            client: client.clone(),
            claimed: BTreeSet::new(),
        };
        (client, claims)
    }

    /// Connects and asks for the properties, within `within`. The state
    /// starts empty and nothing sent on an earlier connection is sent again.
    /// There is no automatic reconnect: after a loss the caller decides
    /// whether to call this again.
    ///
    /// Must be called within a Tokio runtime, which then runs the connection.
    pub async fn connect(&self, within: Duration) -> Result<(), ConnectError> {
        let already = || ConnectError("already connected".into());
        if self.shared.lock().connection.is_some() {
            return Err(already());
        }
        let opening = async {
            let mut stream = TcpStream::connect(self.shared.server).await?;
            stream.write_all(GET_PROPERTIES).await?;
            Ok::<_, std::io::Error>(stream)
        };
        let stream = timeout(within, opening)
            .await
            .map_err(|_| ConnectError("the server did not take the connection in time".into()))?
            .map_err(|e| ConnectError(format!("cannot connect to the server: {e}")))?;
        let (reading, writing) = stream.into_split();
        let (queue, queued) = mpsc::unbounded_channel();

        let mut inner = self.shared.lock();
        if inner.connection.is_some() {
            return Err(already());
        }
        inner.generations += 1;
        let generation = inner.generations;
        // A snapshot that was already lost has been counted.
        inner.state = inner.state.after(Link::Connected, false);
        // The tasks cannot act before the lock is released.
        let reader = tokio::spawn(read(reading, Arc::downgrade(&self.shared), generation));
        let writer = tokio::spawn(write(
            writing,
            queued,
            Arc::downgrade(&self.shared),
            generation,
        ));
        inner.connection = Some(Connection {
            generation,
            queue,
            tasks: vec![reader.abort_handle(), writer.abort_handle()],
        });
        drop(inner);
        self.shared.changed.send_replace(());
        Ok(())
    }

    /// The server this client connects to.
    pub(crate) fn server(&self) -> SocketAddr {
        self.shared.server
    }

    /// What the server has reported, as it is now. It does not wait.
    pub fn snapshot(&self) -> Snapshot {
        self.shared.lock().state.clone()
    }

    /// Marked each time what a snapshot says may have changed, so that a
    /// caller can wait for it instead of polling. A reading that changes only
    /// because a deadline passed is not marked.
    pub fn changes(&self) -> watch::Receiver<()> {
        self.shared.changed.subscribe()
    }

    /// The devices that are removed and that appear from this call on, until
    /// this connection ends. Without a connection the one event is
    /// [`DeviceEvent::Lost`].
    ///
    /// A device the server has not yet listed when this is called appears.
    pub fn device_events(&self) -> DeviceWatch {
        let (sender, events) = mpsc::unbounded_channel();
        let mut inner = self.shared.lock();
        if inner.connection.is_some() {
            inner.watchers.push(sender);
        } else {
            let _ = sender.send(DeviceEvent::Lost {
                reason: "not connected to the server".to_string(),
            });
        }
        DeviceWatch::new(events)
    }

    /// Asks the server to define one device's properties again.
    pub(crate) fn ask_again(&self, device: &str, within: Duration) -> bool {
        let message = format!(
            "<getProperties version='1.7' device='{}'/>\n",
            escape(device)
        );
        let Some(deadline) = Instant::now().checked_add(within) else {
            return false;
        };
        let inner = self.shared.lock();
        inner.connection.as_ref().is_some_and(|connection| {
            let outgoing = Outgoing {
                bytes: message.into_bytes(),
                deadline,
            };
            connection.queue.send(outgoing).is_ok()
        })
    }

    /// Checks and queues a command; the future waits for the answer.
    fn send(
        &self,
        device: &str,
        property: &str,
        command: &Command,
        within: Duration,
        how: Answer,
    ) -> impl Future<Output = Outcome> + Send + use<> {
        let queued = self.queue(device, property, command, within, how);
        async move {
            let (answer, deadline) = match queued {
                Ok(queued) => queued,
                Err(outcome) => return outcome,
            };
            match timeout_at(deadline, answer).await {
                Ok(Ok(outcome)) => outcome,
                Ok(Err(_)) => Outcome::Unknown("the client was closed".to_string()),
                Err(_) => no_answer_in_time(),
            }
        }
    }

    fn queue(
        &self,
        device: &str,
        name: &str,
        command: &Command,
        within: Duration,
        how: Answer,
    ) -> Result<(oneshot::Receiver<Outcome>, Instant), Outcome> {
        let refused = |why: String| Outcome::Refused(why);
        let mut inner = self.shared.lock();
        let Inner {
            connection,
            state,
            waiting,
            ..
        } = &mut *inner;
        let Some(connection) = connection else {
            return Err(refused("not connected to the server".to_string()));
        };
        let key = (device.to_string(), name.to_string());
        let Some(property) = state.properties.get_mut(&key) else {
            return Err(refused(format!("{name} is not currently defined")));
        };
        let message = command.message(device, name, property).map_err(refused)?;
        let Some(deadline) = Instant::now().checked_add(within) else {
            return Err(refused("the deadline is out of range".to_string()));
        };
        let outgoing = Outgoing {
            bytes: message.into_bytes(),
            deadline,
        };
        if connection.queue.send(outgoing).is_err() {
            return Err(refused("the connection is closing".to_string()));
        }
        let (waiter, answer) = oneshot::channel();
        // The protocol does not say which command an answer belongs to. With
        // an earlier one unanswered, neither outcome can be established, and
        // nor can any later one's: the answers cannot be counted either.
        if property.pending.is_some() {
            state.unattributable.insert(key.clone());
        }
        let overlaps = state.unattributable.contains(&key);
        property.pending = Some(Pending {
            deadline,
            reported: false,
            busy_first: how == Answer::BusyFirst,
            accept_busy: how == Answer::Busy,
        });
        if overlaps {
            let why = "an earlier command to this property was unanswered, so no answer can be told apart";
            if let Some(earlier) = waiting.remove(&key) {
                let _ = earlier.outcome.send(Outcome::Unknown(why.to_string()));
            }
            let _ = waiter.send(Outcome::Unknown(why.to_string()));
        } else {
            let waiter = Waiter {
                deadline,
                outcome: waiter,
            };
            waiting.insert(key, waiter);
        }
        drop(inner);
        // The property reads busy from now.
        self.shared.changed.send_replace(());
        Ok((answer, deadline))
    }
}

async fn read(stream: OwnedReadHalf, shared: Weak<Shared>, generation: u64) {
    let mut elements = Elements::new(stream);
    let why = loop {
        let element = match elements.next().await {
            Ok(Some(element)) => element,
            Ok(None) => break "the server closed the connection".to_string(),
            Err(why) => break why.to_string(),
        };
        let Some(shared) = shared.upgrade() else {
            return;
        };
        let mut inner = shared.lock();
        if inner
            .connection
            .as_ref()
            .is_none_or(|c| c.generation != generation)
        {
            return;
        }
        inner.take(&element);
        drop(inner);
        shared.changed.send_replace(());
    };
    if let Some(shared) = shared.upgrade() {
        shared.lose(generation, &why);
    }
}

async fn write(
    mut stream: OwnedWriteHalf,
    mut queued: mpsc::UnboundedReceiver<Outgoing>,
    shared: Weak<Shared>,
    generation: u64,
) {
    while let Some(outgoing) = queued.recv().await {
        // A command whose deadline has passed was reported as unknown; it
        // must not arrive later.
        if Instant::now() >= outgoing.deadline {
            continue;
        }
        let why = match timeout_at(outgoing.deadline, stream.write_all(&outgoing.bytes)).await {
            Ok(Ok(())) => continue,
            Ok(Err(e)) => format!("a write failed: {e}"),
            // Part of the element may be out, so the stream cannot be used.
            Err(_) => "a command could not be written before its deadline".to_string(),
        };
        if let Some(shared) = shared.upgrade() {
            shared.lose(generation, &why);
        }
        return;
    }
}

/// Hands out the send handles: one per device name, once. Wiring takes what
/// it needs and drops this.
pub struct Claims {
    client: Client,
    claimed: BTreeSet<String>,
}

impl Claims {
    /// `None` if this device's handle was already taken.
    pub fn take(&mut self, device: &str) -> Option<DeviceHandle> {
        self.claimed
            .insert(device.to_string())
            .then(|| DeviceHandle {
                client: self.client.clone(),
                device: device.to_string(),
            })
    }
}

/// The only way to send a command, and only to its own device.
///
/// It cannot be copied:
///
/// ```compile_fail
/// use postvorta_indi::Client;
/// let (_client, mut claims) = Client::new("127.0.0.1:7624".parse().unwrap());
/// let handle = claims.take("Mount").unwrap();
/// let second = handle.clone();
/// ```
pub struct DeviceHandle {
    client: Client,
    device: String,
}

impl DeviceHandle {
    pub fn device(&self) -> &str {
        &self.device
    }

    pub(crate) fn client(&self) -> &Client {
        &self.client
    }

    /// Sends `getProperties` for this device, which commands nothing. False if
    /// it could not be queued.
    pub(crate) fn ask_again(&self, within: Duration) -> bool {
        self.client.ask_again(&self.device, within)
    }

    /// Sends a command once and waits up to `within` for the device's answer.
    /// The `timeout` a property reports is not used.
    ///
    /// The command is checked and queued by this call, not when the future is
    /// first awaited, and dropping the future takes nothing back.
    ///
    /// - [`Outcome::Refused`]: nothing was sent, because there is no
    ///   connection, the property is not currently defined or writable, or the
    ///   command does not fit it.
    /// - [`Outcome::Done`]: the property answered Ok. The protocol cannot tie
    ///   that to this command, and no value is compared.
    /// - [`Outcome::Failed`]: it answered Alert.
    /// - [`Outcome::Unknown`]: the deadline passed, the property or connection
    ///   went away, it answered Idle or unreadably, or an earlier command to
    ///   the same property was unanswered. Nothing is sent again.
    ///
    /// An answer that arrives after the deadline is Unknown, however late the
    /// future is awaited. Once a command has been sent while an earlier one to
    /// the property was unanswered (a deletion or an unreadable answer leaves
    /// it so), every later command to it is sent but ends Unknown, until the
    /// next connection. Whether such a command may be sent is for the caller
    /// (ADR 0042).
    pub fn send(
        &self,
        property: &str,
        command: Command,
        within: Duration,
    ) -> impl Future<Output = Outcome> + Send + use<> {
        self.client
            .send(&self.device, property, &command, within, Answer::Final)
    }

    /// Like [`send`](Self::send) for a command that the device answers Busy
    /// and then Ok: an Idle or Ok update before the device has reported Busy
    /// is not the answer, and the wait goes on. An Alert at any time, or an Ok
    /// or Idle after Busy, ends it as in `send`; the deadline ends a wait that
    /// no answer comes to.
    pub fn send_busy_first(
        &self,
        property: &str,
        command: Command,
        within: Duration,
    ) -> impl Future<Output = Outcome> + Send + use<> {
        self.client
            .send(&self.device, property, &command, within, Answer::BusyFirst)
    }

    /// Like [`send`](Self::send) for a command that the device answers Busy
    /// at once and keeps Busy until the work is done: a Busy update after
    /// the command is sent is the answer, and ends the wait as Done, as an Ok
    /// does. A Busy the property already had is not. An Alert ends it as in
    /// `send`. The device's later Ok is not waited for, and the property is
    /// left free for the next command.
    pub fn send_until_busy(
        &self,
        property: &str,
        command: Command,
        within: Duration,
    ) -> impl Future<Output = Outcome> + Send + use<> {
        self.client
            .send(&self.device, property, &command, within, Answer::Busy)
    }
}

/// What counts as the device's answer to a command.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Answer {
    /// Ok, Alert or Idle.
    Final,
    /// As `Final`, but an Ok or Idle before the device has reported Busy is
    /// not the answer.
    BusyFirst,
    /// As `Final`, and a Busy is the answer too.
    Busy,
}
