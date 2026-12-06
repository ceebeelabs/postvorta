//! The connection, what it reports and the commands over it.

use std::collections::HashMap;
use std::fmt;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use postvorta_model::{
    Calibration, FrameSize, GuiderControl, GuiderEvent, GuiderReport, GuiderState, GuiderStatus,
    IdleOrOk, Link, Outcome, Reading, Settle, Why,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::{mpsc, oneshot};
use tokio::task::AbortHandle;
use tokio::time::{Instant, timeout, timeout_at};

use crate::wire::{Framed, Framer, Message, parse};

/// PHD2's request buffer, line and CR LF included (docs/03-guiding.md).
const MAX_REQUEST: usize = 1024;

/// What the operator told Postvorta about the guide equipment (ADR 0014).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Expected {
    /// The profile's name. Ids are reused by PHD2, so only the name is kept.
    pub profile: String,
    /// What the profile's `get_camera_frame_size` answers.
    pub frame_size: FrameSize,
    /// The camera and mount names as `get_current_equipment` gives them.
    pub camera: String,
    pub mount: String,
}

/// How long to wait. There are no defaults: the caller chooses.
#[derive(Clone, Copy, Debug)]
pub struct Deadlines {
    /// For one request that reads.
    pub read: Duration,
    /// For `set_connected`, which is answered after the attempt.
    pub connect: Duration,
}

/// Why there is no connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectError(pub String);

impl fmt::Display for ConnectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConnectError {}

enum Reply {
    Result(Value),
    Error(String),
    Lost(String),
}

struct Outgoing {
    id: u64,
    /// For an equipment command: the stretch of information it was decided
    /// in. The writer drops it if that has ended.
    token: Option<Token>,
    bytes: Vec<u8>,
    deadline: Instant,
}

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

/// What PHD2 last reported.
#[derive(Clone)]
struct Observed {
    state: Reading<GuiderState>,
    profile: Reading<String>,
    equipment: Reading<Link>,
    frame_size: Reading<FrameSize>,
    calibration: Reading<Calibration>,
}

impl Observed {
    fn all(why: Why) -> Self {
        Self {
            state: Reading::Unknown(why),
            profile: Reading::Unknown(why),
            equipment: Reading::Unknown(why),
            frame_size: Reading::Unknown(why),
            calibration: Reading::Unknown(why),
        }
    }
}

struct Inner {
    generations: u64,
    connection: Option<Connection>,
    pending: HashMap<u64, oneshot::Sender<Reply>>,
    next_id: u64,
    observed: Observed,
    /// The connection the operator confirmed `set_connected` for. Unset by
    /// use, so that one confirmation is one attempt.
    confirmed: Option<u64>,
    /// Counts each loss of information: a lost connection, or a line that
    /// could not be read. What was read before one is not published after it.
    epoch: u64,
    /// Counts each change of the app state that an event or a loss made, so
    /// that an older reply does not overwrite it.
    state_rev: u64,
    events: mpsc::UnboundedSender<GuiderEvent>,
}

impl Inner {
    fn tell(&self, event: GuiderEvent) {
        // The receiver lives as long as the client.
        let _ = self.events.send(event);
    }

    /// Something could not be read, so what was reported may be out of date.
    fn lost_information(&mut self, reason: String) {
        self.epoch += 1;
        self.state_rev += 1;
        // Unreadable input is guider loss: the operator confirms again.
        self.confirmed = None;
        self.observed = Observed::all(Why::Stale);
        self.tell(GuiderEvent::Lost { reason });
    }

    /// The connection and information this is read on, if there is one.
    fn token(&self) -> Option<Token> {
        let generation = self.connection.as_ref()?.generation;
        Some(Token {
            generation,
            epoch: self.epoch,
        })
    }

    fn take(&mut self, line: Message) {
        match line {
            Message::Reply { id, outcome } => {
                // A reply nobody waits for any more is dropped.
                if let Some(waiter) = self.pending.remove(&id) {
                    let _ = waiter.send(match outcome {
                        Ok(value) => Reply::Result(value),
                        Err(message) => Reply::Error(message),
                    });
                }
            }
            Message::Event { name, body } => self.event(&name, &body),
            Message::Unreadable(what) => {
                self.lost_information(format!("PHD2 sent {what}"));
            }
        }
    }

    fn event(&mut self, name: &str, body: &Value) {
        let text = |key: &str| body.get(key).and_then(Value::as_str).map(str::to_string);
        let event = match name {
            "AppState" => {
                self.state_rev += 1;
                self.observed.state = match text("State").as_deref().and_then(app_state) {
                    Some(state) => Reading::reported(state, IdleOrOk::Ok),
                    None => Reading::Unknown(Why::Unreadable),
                };
                return;
            }
            "StarLost" => GuiderEvent::StarLost,
            "LockPositionLost" => GuiderEvent::LockPositionLost,
            "GuidingStopped" => GuiderEvent::GuidingStopped,
            "LoopingExposuresStopped" => GuiderEvent::LoopingExposuresStopped,
            "CalibrationComplete" => GuiderEvent::CalibrationComplete,
            "CalibrationFailed" => GuiderEvent::CalibrationFailed {
                reason: text("Reason").unwrap_or_else(|| "no reason given".to_string()),
            },
            "Paused" => GuiderEvent::Paused,
            "Resumed" => GuiderEvent::Resumed,
            "Alert" => GuiderEvent::Alert {
                kind: text("Type").unwrap_or_default(),
                message: text("Msg").unwrap_or_default(),
            },
            "SettleDone" => GuiderEvent::SettleDone {
                error: match body.get("Status").and_then(Value::as_i64) {
                    Some(0) => None,
                    Some(_) => Some(text("Error").unwrap_or_else(|| "no reason given".into())),
                    // Not read as a success.
                    None => Some("the settle result could not be read".to_string()),
                },
            },
            // Events this client does not use, and ones it does not know.
            _ => return,
        };
        self.tell(event);
    }
}

fn app_state(name: &str) -> Option<GuiderState> {
    Some(match name {
        "Stopped" => GuiderState::Stopped,
        "Selected" => GuiderState::Selected,
        "Calibrating" => GuiderState::Calibrating,
        "Guiding" => GuiderState::Guiding,
        "LostLock" => GuiderState::LostLock,
        "Paused" => GuiderState::Paused,
        "Looping" => GuiderState::Looping,
        _ => return None,
    })
}

/// Which connection, and which stretch of it without a loss of information.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Token {
    generation: u64,
    epoch: u64,
}

struct Shared {
    server: SocketAddr,
    expected: Expected,
    deadlines: Deadlines,
    inner: Mutex<Inner>,
    events: tokio::sync::Mutex<mpsc::UnboundedReceiver<GuiderEvent>>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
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
        inner.confirmed = None;
        inner.epoch += 1;
        inner.state_rev += 1;
        inner.observed = Observed::all(Why::ConnectionLost);
        for (_, waiter) in inner.pending.drain() {
            let _ = waiter.send(Reply::Lost(format!("the connection was lost: {why}")));
        }
        inner.tell(GuiderEvent::Lost {
            reason: why.to_string(),
        });
    }
}

/// Why a request got no usable answer.
enum CallError {
    NotConnected,
    /// PHD2 answered with an error.
    Refused(String),
    /// Nothing says whether it was carried out.
    NoAnswer(String),
}

/// The reading side of the connection to PHD2. Clones share it.
#[derive(Clone)]
pub struct Client {
    shared: Arc<Shared>,
}

impl Client {
    /// A client that is not connected yet, and the one control object that
    /// goes with it. The control object cannot be copied or asked for again.
    pub fn new(server: SocketAddr, expected: Expected, deadlines: Deadlines) -> (Self, Control) {
        let (events, receiver) = mpsc::unbounded_channel();
        let client = Self {
            shared: Arc::new(Shared {
                server,
                expected,
                deadlines,
                inner: Mutex::new(Inner {
                    generations: 0,
                    connection: None,
                    pending: HashMap::new(),
                    next_id: 0,
                    observed: Observed::all(Why::NeverReported),
                    confirmed: None,
                    epoch: 0,
                    state_rev: 0,
                    events,
                }),
                events: tokio::sync::Mutex::new(receiver),
            }),
        };
        let control = Control {
            client: client.clone(),
        };
        (client, control)
    }

    /// Connects within `within`. There is no automatic reconnect: after a
    /// loss the caller decides whether to call this again, and `set_connected`
    /// then needs the operator's confirmation again. If PHD2 is not running
    /// the error says so; nothing starts it.
    ///
    /// Must be called within a Tokio runtime, which then runs the connection.
    pub async fn connect(&self, within: Duration) -> Result<(), ConnectError> {
        if self.shared.lock().connection.is_some() {
            return Err(ConnectError("already connected".into()));
        }
        let stream = match timeout(within, TcpStream::connect(self.shared.server)).await {
            Err(_) => {
                return Err(ConnectError(
                    "PHD2 did not take the connection in time".into(),
                ));
            }
            Ok(Err(e)) => {
                return Err(ConnectError(format!(
                    "cannot connect to PHD2's event server; is PHD2 running? ({e})"
                )));
            }
            Ok(Ok(stream)) => stream,
        };
        let (reading, writing) = stream.into_split();
        let (queue, queued) = mpsc::unbounded_channel();
        let mut inner = self.shared.lock();
        if inner.connection.is_some() {
            return Err(ConnectError("already connected".into()));
        }
        inner.generations += 1;
        let generation = inner.generations;
        inner.observed = Observed::all(Why::NeverReported);
        inner.confirmed = None;
        inner.epoch += 1;
        inner.state_rev += 1;
        // The tasks cannot act before the lock is released.
        let weak = Arc::downgrade(&self.shared);
        let reader = tokio::spawn(read(reading, weak.clone(), generation));
        let writer = tokio::spawn(write(writing, queued, weak, generation));
        inner.connection = Some(Connection {
            generation,
            queue,
            tasks: vec![reader.abort_handle(), writer.abort_handle()],
        });
        Ok(())
    }

    /// Asks PHD2 for what the report holds: the app state, the current
    /// profile, whether equipment is connected and, if it is, the frame size
    /// and the calibration. These requests read only. What cannot be read
    /// stays unknown.
    pub async fn refresh(&self) {
        let (token, state_rev) = {
            let inner = self.shared.lock();
            (inner.token(), inner.state_rev)
        };
        let Some(token) = token else {
            return;
        };
        let read = self.shared.deadlines.read;
        let state = self.call("get_app_state", None, read).await;
        let profile = self.call("get_profile", None, read).await;
        let connected = self.call("get_connected", None, read).await;
        let (size, calibration) = if matches!(connected, Ok(Value::Bool(true))) {
            (
                Some(self.call("get_camera_frame_size", None, read).await),
                Some(self.call("get_calibration_data", None, read).await),
            )
        } else {
            (None, None)
        };
        let mut inner = self.shared.lock();
        // Replies from before a loss are not published after it.
        if inner.token() != Some(token) {
            return;
        }
        let state_unchanged = inner.state_rev == state_rev;
        // Why a request gave no value: PHD2 refused it, or no answer came.
        fn why<T>(reply: &Result<T, CallError>) -> Why {
            match reply {
                Err(CallError::Refused(_)) => Why::NeverReported,
                Err(_) => Why::Stale,
                // Answered, but not in a form that says the value.
                Ok(_) => Why::Unreadable,
            }
        }
        // An event since the request is newer than its reply.
        if state_unchanged {
            inner.observed.state = match state.as_ref().ok().and_then(Value::as_str) {
                Some(name) => match app_state(name) {
                    Some(state) => Reading::reported(state, IdleOrOk::Ok),
                    None => Reading::Unknown(Why::Unreadable),
                },
                None => Reading::Unknown(why(&state)),
            };
        }
        inner.observed.profile = match profile.as_ref().ok().and_then(|p| p.get("name")?.as_str()) {
            Some(name) => Reading::reported(name.to_string(), IdleOrOk::Ok),
            None => Reading::Unknown(why(&profile)),
        };
        inner.observed.equipment = match &connected {
            Ok(Value::Bool(true)) => Reading::reported(Link::Connected, IdleOrOk::Ok),
            Ok(Value::Bool(false)) => Reading::reported(Link::Disconnected, IdleOrOk::Ok),
            other => Reading::Unknown(why(other)),
        };
        inner.observed.frame_size = match &size {
            Some(reply) => match reply.as_ref().ok().and_then(frame_size) {
                Some(size) => Reading::reported(size, IdleOrOk::Ok),
                None => Reading::Unknown(why(reply)),
            },
            None => Reading::Unknown(Why::NeverReported),
        };
        inner.observed.calibration = match &calibration {
            Some(Ok(data)) => match data.get("calibrated").and_then(Value::as_bool) {
                Some(true) => Reading::reported(
                    Calibration::Calibrated {
                        data: data.to_string(),
                    },
                    IdleOrOk::Ok,
                ),
                Some(false) => Reading::reported(Calibration::NotCalibrated, IdleOrOk::Ok),
                None => Reading::Unknown(Why::Unreadable),
            },
            Some(reply) => Reading::Unknown(why(reply)),
            None => Reading::Unknown(Why::NeverReported),
        };
    }

    /// Sends one request and waits up to `within` for its reply. Events that
    /// arrive before the reply are taken in by the reader meanwhile.
    async fn call(
        &self,
        method: &str,
        params: Option<Value>,
        within: Duration,
    ) -> Result<Value, CallError> {
        self.call_guarded(method, params, within, None).await
    }

    /// As [`Client::call`]. With a token the request is sent only while that
    /// connection and stretch of information still hold, checked when it is
    /// queued and again when it is about to be written.
    async fn call_guarded(
        &self,
        method: &str,
        params: Option<Value>,
        within: Duration,
        token: Option<Token>,
    ) -> Result<Value, CallError> {
        let (id, answer, deadline) = {
            let mut inner = self.shared.lock();
            if token.is_some_and(|t| inner.token() != Some(t)) {
                return Err(CallError::NoAnswer(
                    "information from PHD2 was lost; nothing was sent".to_string(),
                ));
            }
            let Some(connection) = &inner.connection else {
                return Err(CallError::NotConnected);
            };
            let id = inner.next_id + 1;
            let mut request = json!({"method": method, "id": id});
            if let Some(params) = params {
                request["params"] = params;
            }
            let mut bytes = request.to_string().into_bytes();
            bytes.extend_from_slice(b"\r\n");
            if bytes.len() > MAX_REQUEST {
                return Err(CallError::NoAnswer(
                    "the request does not fit PHD2's buffer".to_string(),
                ));
            }
            let Some(deadline) = Instant::now().checked_add(within) else {
                return Err(CallError::NoAnswer("the deadline is out of range".into()));
            };
            if connection
                .queue
                .send(Outgoing {
                    id,
                    token,
                    bytes,
                    deadline,
                })
                .is_err()
            {
                return Err(CallError::NotConnected);
            }
            inner.next_id = id;
            let (sender, answer) = oneshot::channel();
            inner.pending.insert(id, sender);
            (id, answer, deadline)
        };
        let reply = timeout_at(deadline, answer).await;
        if reply.is_err() {
            // No one waits any more; a late reply is dropped.
            self.shared.lock().pending.remove(&id);
        }
        match reply {
            Ok(Ok(Reply::Result(value))) => Ok(value),
            Ok(Ok(Reply::Error(message))) => Err(CallError::Refused(message)),
            Ok(Ok(Reply::Lost(why))) => Err(CallError::NoAnswer(why)),
            Ok(Err(_)) => Err(CallError::NoAnswer("the client was closed".to_string())),
            Err(_) => Err(CallError::NoAnswer("no answer before the deadline".into())),
        }
    }
}

fn frame_size(value: &Value) -> Option<FrameSize> {
    let size = value.as_array()?;
    let dimension = |at: usize| u32::try_from(size.get(at)?.as_u64()?).ok();
    (size.len() == 2).then_some(())?;
    Some(FrameSize {
        width: dimension(0)?,
        height: dimension(1)?,
    })
}

impl GuiderStatus for Client {
    fn report(&self) -> GuiderReport {
        let observed = self.shared.lock().observed.clone();
        GuiderReport {
            state: observed.state,
            profile: observed.profile,
            equipment: observed.equipment,
            frame_size: observed.frame_size,
            calibration: observed.calibration,
        }
    }

    async fn next_event(&self) -> GuiderEvent {
        let mut events = self.shared.events.lock().await;
        // The sender lives in `Inner`, as long as this client.
        events.recv().await.unwrap_or(GuiderEvent::Lost {
            reason: "the event queue closed".to_string(),
        })
    }
}

async fn read(mut stream: OwnedReadHalf, shared: Weak<Shared>, generation: u64) {
    let mut framer = Framer::default();
    let mut chunk = [0_u8; 4096];
    let why = loop {
        let count = match stream.read(&mut chunk).await {
            Ok(0) => {
                break if framer.has_partial() {
                    "PHD2 closed the connection in the middle of a line".to_string()
                } else {
                    "PHD2 closed the connection".to_string()
                };
            }
            Ok(count) => count,
            Err(e) => break format!("a read failed: {e}"),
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
        for framed in framer.push(&chunk[..count]) {
            match framed {
                Framed::Line(line) => inner.take(parse(&line)),
                Framed::TooLong => {
                    inner.lost_information("PHD2 sent a line that is too long".to_string());
                }
            }
        }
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
        // A request whose deadline has passed was reported as unanswered; it
        // must not arrive later.
        if Instant::now() >= outgoing.deadline {
            continue;
        }
        if let Some(token) = outgoing.token
            && let Some(shared) = shared.upgrade()
        {
            let mut inner = shared.lock();
            if inner.token() != Some(token) {
                if let Some(waiter) = inner.pending.remove(&outgoing.id) {
                    let _ = waiter.send(Reply::Lost(
                        "information from PHD2 was lost before the command was written; \
                         it was not sent"
                            .to_string(),
                    ));
                }
                continue;
            }
        }
        let why = match timeout_at(outgoing.deadline, stream.write_all(&outgoing.bytes)).await {
            Ok(Ok(())) => continue,
            Ok(Err(e)) => format!("a write failed: {e}"),
            Err(_) => "a request could not be written before its deadline".to_string(),
        };
        if let Some(shared) = shared.upgrade() {
            shared.lose(generation, &why);
        }
        return;
    }
}

/// The only way to command PHD2. It is handed out once, with the client, and
/// cannot be copied:
///
/// ```compile_fail
/// use postvorta_phd2::Control;
/// fn copy(control: &Control) -> Control {
///     control.clone()
/// }
/// ```
pub struct Control {
    client: Client,
}

/// The operator's confirmation was not recorded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotConnected;

impl Control {
    /// Records the operator's confirmation that `set_connected` may be sent
    /// on the current connection. It is used up by one attempt and lapses
    /// with the connection, so a restart, a lost connection or an attempt
    /// whose outcome is unclear needs a new one. It does not replay anything:
    /// the attempt reads PHD2's state first.
    pub fn confirm_connect(&self) -> Result<(), NotConnected> {
        let mut inner = self.client.shared.lock();
        let generation = inner.connection.as_ref().ok_or(NotConnected)?.generation;
        inner.confirmed = Some(generation);
        Ok(())
    }

    fn spend_confirmation(&self) -> bool {
        let mut inner = self.client.shared.lock();
        let current = inner.connection.as_ref().map(|c| c.generation);
        let confirmed = inner.confirmed.take();
        current.is_some() && confirmed == current
    }

    async fn select_and_connect(&self, name: &str) -> Outcome {
        let client = &self.client;
        let expected = &client.shared.expected;
        let read = client.shared.deadlines.read;
        let stop = |why: String| Outcome::Failed(why);
        let Some(token) = client.shared.lock().token() else {
            return Outcome::Refused("not connected to PHD2; nothing was sent".to_string());
        };
        let unanswered = |what: &str, why: CallError| match why {
            CallError::NotConnected => Outcome::Failed(format!("{what}: not connected to PHD2")),
            CallError::Refused(m) => Outcome::Failed(format!("{what}: PHD2 refused: {m}")),
            CallError::NoAnswer(m) => Outcome::Failed(format!("{what}: no answer ({m})")),
        };

        // Read first, change nothing yet.
        let profiles = match client.call("get_profiles", None, read).await {
            Ok(profiles) => profiles,
            Err(why) => return unanswered("reading the profiles", why),
        };
        let Some(wanted) = unique_profile(&profiles, name) else {
            return stop(format!(
                "PHD2 does not have exactly one profile named {name:?}; Postvorta cannot create or choose one"
            ));
        };
        let current = match client.call("get_profile", None, read).await {
            Ok(current) => current,
            Err(why) => return unanswered("reading the current profile", why),
        };
        let current_name = current.get("name").and_then(Value::as_str);
        let current_id = current.get("id").and_then(Value::as_u64);
        let (Some(current_name), Some(current_id)) = (current_name, current_id) else {
            return stop("the current profile could not be read".to_string());
        };
        let connected = match client.call("get_connected", None, read).await {
            Ok(Value::Bool(connected)) => connected,
            Ok(_) => return stop("whether equipment is connected could not be read".into()),
            Err(why) => return unanswered("reading whether equipment is connected", why),
        };
        let right_profile = current_id == wanted && current_name == name;

        if connected && !right_profile {
            return stop(format!(
                "equipment is connected under profile {current_name:?}, not {name:?}; \
                 Postvorta did not disconnect it, so the operator must"
            ));
        }
        if !connected {
            if !self.spend_confirmation() {
                return Outcome::Refused(
                    "connecting PHD2's equipment needs the operator's confirmation \
                     on this connection; nothing was changed"
                        .to_string(),
                );
            }
            let uncertain = |what: &str, why: CallError| match why {
                CallError::Refused(m) => Outcome::Failed(format!("{what}: PHD2 refused: {m}")),
                CallError::NotConnected => {
                    Outcome::Failed(format!("{what}: not connected to PHD2"))
                }
                CallError::NoAnswer(m) => Outcome::Unknown(format!(
                    "{what}: no answer ({m}); whether PHD2 carried it out is not known, \
                     and the confirmation is used up"
                )),
            };
            let lost = || {
                Outcome::Unknown(
                    "information from PHD2 was lost during the attempt; nothing more was sent, \
                     and the operator must confirm again"
                        .to_string(),
                )
            };
            if client.shared.lock().token() != Some(token) {
                return lost();
            }
            if !right_profile
                && let Err(why) = client
                    .call_guarded("set_profile", Some(json!([wanted])), read, Some(token))
                    .await
            {
                return uncertain("selecting the profile", why);
            }
            let connect = client.shared.deadlines.connect;
            if client.shared.lock().token() != Some(token) {
                return lost();
            }
            if let Err(why) = client
                .call_guarded("set_connected", Some(json!([true])), connect, Some(token))
                .await
            {
                return uncertain("connecting the equipment", why);
            }
        }

        // The profile, the equipment and the frame size are checked, whether
        // or not this call connected them.
        self.verify(name, expected, token).await
    }

    async fn verify(&self, name: &str, expected: &Expected, token: Token) -> Outcome {
        let client = &self.client;
        let read = client.shared.deadlines.read;
        let stop = |why: String| Outcome::Failed(why);
        let unread = |what: &str, why: CallError| match why {
            CallError::Refused(m) => Outcome::Failed(format!("{what}: PHD2 refused: {m}")),
            CallError::NotConnected => Outcome::Failed(format!("{what}: not connected to PHD2")),
            CallError::NoAnswer(m) => Outcome::Failed(format!("{what}: no answer ({m})")),
        };
        let profile = match client.call("get_profile", None, read).await {
            Ok(profile) => profile,
            Err(why) => return unread("checking the profile", why),
        };
        match profile.get("name").and_then(Value::as_str) {
            Some(found) if found == name => {}
            Some(found) => {
                return stop(format!("the profile is {found:?}, not {name:?}"));
            }
            None => return stop("the profile could not be read".to_string()),
        }
        let equipment = match client.call("get_current_equipment", None, read).await {
            Ok(equipment) => equipment,
            Err(why) => return unread("checking the equipment", why),
        };
        for (member, wanted) in [("camera", &expected.camera), ("mount", &expected.mount)] {
            let device = equipment.get(member);
            let found = device.and_then(|d| d.get("name")?.as_str());
            let connected = device.and_then(|d| d.get("connected")?.as_bool());
            match (found, connected) {
                (Some(found), Some(true)) if found == wanted => {}
                (Some(found), Some(true)) => {
                    return stop(format!(
                        "the {member} is {found:?}, not {wanted:?}; equipment left connected"
                    ));
                }
                (Some(_), Some(false)) => {
                    return stop(format!("the {member} is not connected"));
                }
                _ => {
                    return stop(format!(
                        "the {member} could not be read from the equipment reply"
                    ));
                }
            }
        }
        let size = match client.call("get_camera_frame_size", None, read).await {
            Ok(size) => size,
            Err(why) => return unread("checking the frame size", why),
        };
        let Some(size) = frame_size(&size) else {
            return stop("the frame size could not be read".to_string());
        };
        if size != expected.frame_size {
            return stop(format!(
                "the guide camera's frame size is {}x{}, not {}x{}; equipment left connected",
                size.width, size.height, expected.frame_size.width, expected.frame_size.height
            ));
        }
        {
            let mut inner = client.shared.lock();
            if inner.token() != Some(token) {
                return Outcome::Unknown(
                    "the connection or information from PHD2 was lost during the check".to_string(),
                );
            }
            inner.observed.profile = Reading::reported(name.to_string(), IdleOrOk::Ok);
            inner.observed.equipment = Reading::reported(Link::Connected, IdleOrOk::Ok);
            inner.observed.frame_size = Reading::reported(size, IdleOrOk::Ok);
        }
        Outcome::Done
    }
}

/// The id of the one profile with this name.
fn unique_profile(profiles: &Value, name: &str) -> Option<u64> {
    let mut found = profiles
        .as_array()?
        .iter()
        .filter(|p| p.get("name").and_then(Value::as_str) == Some(name));
    let id = found.next()?.get("id")?.as_u64()?;
    found.next().is_none().then_some(id)
}

const LATER: &str = "guiding commands arrive with the guide, dither and stop piece (P27); \
                     nothing was sent";

impl GuiderControl for Control {
    async fn connect_profile(&self, name: &str) -> Outcome {
        if name != self.client.shared.expected.profile {
            return Outcome::Refused(format!(
                "{name:?} is not the profile the operator configured; nothing was sent"
            ));
        }
        if self.client.shared.lock().connection.is_none() {
            return Outcome::Refused(
                "not connected to PHD2; is it running? Postvorta does not start it".to_string(),
            );
        }
        self.select_and_connect(name).await
    }

    async fn guide(&self, _settle: Settle, _recalibrate: bool) -> Outcome {
        Outcome::Refused(LATER.to_string())
    }

    async fn dither(&self, _amount_pixels: f64, _settle: Settle) -> Outcome {
        Outcome::Refused(LATER.to_string())
    }

    async fn stop(&self) -> Outcome {
        Outcome::Refused(LATER.to_string())
    }
}

#[cfg(test)]
mod tests {
    use std::future::poll_fn;
    use std::pin::pin;
    use std::task::Poll;

    use tokio::io::AsyncReadExt;
    use tokio::net::TcpListener;

    use super::*;

    fn deadlines() -> Deadlines {
        Deadlines {
            read: Duration::from_secs(2),
            connect: Duration::from_secs(2),
        }
    }

    #[test]
    fn a_command_queued_before_a_loss_is_not_written_after_it() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let address = listener.local_addr().unwrap();
                let expected = Expected {
                    profile: "Guide".into(),
                    frame_size: FrameSize {
                        width: 1,
                        height: 1,
                    },
                    camera: "c".into(),
                    mount: "m".into(),
                };
                let (client, _control) = Client::new(address, expected, deadlines());
                client.connect(Duration::from_secs(5)).await.unwrap();
                let (mut server, _) = listener.accept().await.unwrap();
                let token = client.shared.lock().token().unwrap();
                let call = client.call_guarded(
                    "set_connected",
                    Some(json!([true])),
                    Duration::from_secs(2),
                    Some(token),
                );
                let mut call = pin!(call);
                // Polled once: the command is queued, and the writer has not
                // run, because nothing has yielded.
                poll_fn(|cx| {
                    assert!(call.as_mut().poll(cx).is_pending());
                    Poll::Ready(())
                })
                .await;
                // An unreadable line is then read, before the write.
                client
                    .shared
                    .lock()
                    .take(Message::Unreadable("test".into()));
                let result = call.await;
                assert!(matches!(result, Err(CallError::NoAnswer(_))));
                // Nothing reached the socket.
                let mut seen = [0_u8; 64];
                let read =
                    tokio::time::timeout(Duration::from_millis(300), server.read(&mut seen)).await;
                assert!(read.is_err(), "bytes arrived: {read:?}");
            });
    }
}
