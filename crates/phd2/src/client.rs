//! The connection, what it reports and the commands over it.

use std::collections::HashMap;
use std::fmt;
use std::net::SocketAddr;
use std::sync::mpsc::{self as std_mpsc, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError, Weak};
use std::thread;
use std::time::Duration;

use postvorta_model::{
    Calibration, CalibrationRecord, CalibrationStore, FrameSize, GuiderControl, GuiderEvent,
    GuiderReport, GuiderState, GuiderStatus, IdleOrOk, Link, Outcome, PierSide, Reading,
    RecalibrationOffer, Settle, Why, live_only,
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
    /// For a stop: from `stop_capture` until the app state reads `Stopped`.
    pub stop: Duration,
    /// Between two reads of the app state while a stop waits for `Stopped`.
    pub poll: Duration,
    /// Added to a settle's own `timeout` for the client's deadline, which
    /// covers the guide exposure: PHD2 checks its timeout once per frame.
    pub settle_margin: Duration,
    /// The overall deadline of a `guide` that calibrates, from the request
    /// until the calibration ends, before the settle's own deadline. PHD2
    /// has no calibration timeout. The figure waits for the bench.
    pub calibration: Duration,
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

/// A request whose answer is waited for.
struct Waiter {
    reply: oneshot::Sender<Reply>,
    /// It only reads: its method is a `get_` one.
    reads_only: bool,
}

struct Connection {
    generation: u64,
    /// PHD2 has replied to a request on it.
    answered: bool,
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

/// How a `guide` or `dither` that the client waits on ended, as the events
/// show.
enum Ended {
    Settled,
    Failed(String),
    /// Nothing says how it ended: information was lost.
    Lost(String),
}

/// A calibration that Postvorta started and saw complete, which the operator
/// has not yet checked in PHD2.
struct Pending {
    /// The profile PHD2 reported when the calibration ended.
    profile: String,
    generation: u64,
    side: PierSide,
    data: String,
    /// The mount reported the same known side after the calibration.
    same_side_after: bool,
}

/// The record of a calibration whose saved pier side is established.
struct Held {
    record: CalibrationRecord,
    /// Read from the store, from an earlier run. It is reused only with the
    /// mount on the record's own side.
    restored: bool,
}

struct Inner {
    generations: u64,
    connection: Option<Connection>,
    pending: HashMap<u64, Waiter>,
    next_id: u64,
    observed: Observed,
    /// The connection [`Client::refresh`] last read.
    read_on: Option<u64>,
    /// The connection the operator confirmed `set_connected` for. Unset by
    /// use, so that one confirmation is one attempt.
    confirmed: Option<u64>,
    /// Counts [`Control::revoke_connect_confirmation`], so that an attempt
    /// that has used its confirmation sends nothing more after one.
    connect_revocations: u64,
    /// The connection the operator confirmed that `guide` and `dither` may be
    /// sent on. Not used up by a command, but unset by any whose end is not
    /// known, and by a loss.
    guiding_confirmed: Option<u64>,
    /// The connection the operator confirmed a Dither Scale of 1 for.
    scale_confirmed: Option<u64>,
    /// The connection the operator confirmed that PHD2 may calibrate for.
    /// Used up by one `guide` that recalibrates, dropped by a Stop, and
    /// lapses as every confirmation does ([`Inner::forget_confirmations`]).
    recalibration_confirmed: Option<u64>,
    /// `CalibrationComplete` came while the current `guide` was waited on.
    calibration_seen: bool,
    unchecked: Option<Pending>,
    record: Option<Held>,
    /// Why the stored record could not be read, until one replaces it.
    record_unreadable: Option<String>,
    /// Where the end of the one `guide` or `dither` being waited on goes.
    settle: Option<oneshot::Sender<Ended>>,
    /// Counts each loss of information: a lost connection, or a line that
    /// could not be read. What was read before one is not published after it.
    epoch: u64,
    /// Counts each change of the app state that an event or a loss made, so
    /// that an older reply does not overwrite it.
    state_rev: u64,
    /// Guide and settle frames that reported a locked star.
    locked_frames: u64,
    /// When the last of those arrived, or the star watch was restarted.
    locked_at: Option<Instant>,
    /// The longest time between two of them since the restart.
    longest_unlocked: Duration,
    /// Counts the pauses, stops and lost lock positions PHD2 reported, so
    /// that a `guide` or `dither` is not sent after one that came while it
    /// was being prepared.
    breaks: u64,
    /// Counts the reads that brought bytes from PHD2.
    heard: u64,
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
        self.forget_confirmations();
        self.end_settle(Ended::Lost(format!(
            "information from PHD2 was lost: {reason}"
        )));
        self.observed = Observed::all(Why::Stale);
        self.tell(GuiderEvent::Lost { reason });
    }

    fn star_locked(&mut self) {
        self.locked_frames += 1;
        self.longest_unlocked = self.without_star();
        self.locked_at = Some(Instant::now());
    }

    /// The longest time without a locked star, the one still going included.
    fn without_star(&self) -> Duration {
        let now = self.locked_at.map(|at| at.elapsed()).unwrap_or_default();
        self.longest_unlocked.max(now)
    }

    /// [`Shared::lose`], under the lock already held.
    fn lose(&mut self, generation: u64, why: &str) {
        if self
            .connection
            .as_ref()
            .is_none_or(|c| c.generation != generation)
        {
            return;
        }
        self.connection = None;
        self.forget_confirmations();
        self.end_settle(Ended::Lost(format!("the connection was lost: {why}")));
        self.epoch += 1;
        self.state_rev += 1;
        self.observed = Observed::all(Why::ConnectionLost);
        for (_, waiter) in self.pending.drain() {
            let _ = waiter
                .reply
                .send(Reply::Lost(format!("the connection was lost: {why}")));
        }
        self.tell(GuiderEvent::Lost {
            reason: why.to_string(),
        });
    }

    /// Every confirmation of the operator's lapses.
    fn forget_confirmations(&mut self) {
        self.confirmed = None;
        self.guiding_confirmed = None;
        self.scale_confirmed = None;
        self.recalibration_confirmed = None;
        // The operator's check belongs to the connection it was made on.
        self.unchecked = None;
    }

    /// Hands the end of the `guide` or `dither` being waited on to its waiter.
    fn end_settle(&mut self, ended: Ended) {
        if let Some(waiter) = self.settle.take() {
            let _ = waiter.send(ended);
        }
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
                if let Some(connection) = &mut self.connection {
                    connection.answered = true;
                }
                // A reply nobody waits for any more is dropped.
                if let Some(waiter) = self.pending.remove(&id) {
                    let _ = waiter.reply.send(match outcome {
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
            "StarLost" => GuiderEvent::StarLost {
                locked_frames: self.locked_frames,
            },
            // A guide step is a frame with a star to correct on; a settle's
            // frame says so itself (docs/03-guiding.md, section 2).
            "GuideStep" => {
                self.star_locked();
                return;
            }
            "Settling" => {
                if body.get("StarLocked").and_then(Value::as_bool) == Some(true) {
                    self.star_locked();
                }
                return;
            }
            "LockPositionLost" => GuiderEvent::LockPositionLost,
            "GuidingStopped" => GuiderEvent::GuidingStopped,
            "LoopingExposuresStopped" => GuiderEvent::LoopingExposuresStopped,
            "CalibrationComplete" => {
                // Only a calibration of a `guide` that is waited on counts.
                if self.settle.is_some() {
                    self.calibration_seen = true;
                }
                GuiderEvent::CalibrationComplete
            }
            "CalibrationFailed" => {
                let given = text("Reason");
                let said = given
                    .as_deref()
                    .map_or_else(|| "no reason given".to_string(), live_only);
                let reason = given.unwrap_or_else(|| "no reason given".to_string());
                // The calibration of a `guide` that is waited on ended.
                self.end_settle(Ended::Failed(format!("calibration failed: {said}")));
                GuiderEvent::CalibrationFailed { reason }
            }
            "Paused" => GuiderEvent::Paused,
            "Resumed" => GuiderEvent::Resumed,
            "Alert" => GuiderEvent::Alert {
                kind: text("Type").unwrap_or_default(),
                message: text("Msg").unwrap_or_default(),
            },
            "SettleDone" => {
                let error = match body.get("Status").and_then(Value::as_i64) {
                    Some(0) => None,
                    Some(_) => Some(text("Error").unwrap_or_else(|| "no reason given".into())),
                    // Not read as a success.
                    None => Some("the settle result could not be read".to_string()),
                };
                self.end_settle(match &error {
                    None => Ended::Settled,
                    Some(error) => Ended::Failed(live_only(error)),
                });
                GuiderEvent::SettleDone { error }
            }
            // Events this client does not use, and ones it does not know.
            _ => return,
        };
        if matches!(
            event,
            GuiderEvent::Paused
                | GuiderEvent::LockPositionLost
                | GuiderEvent::GuidingStopped
                | GuiderEvent::LoopingExposuresStopped
        ) {
            self.breaks += 1;
        }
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
    /// Where the calibration record is kept across restarts, if anywhere.
    store: Option<Arc<dyn CalibrationStore>>,
    /// How long the read and the removal of the record are waited for
    /// (ADR 0095). The save's limit is its caller's (ADR 0094).
    record_limit: Duration,
    /// Held while the store is changed together with the record in memory,
    /// never while `inner` is locked. Taken only if it is free: a save or a
    /// removal that has not returned keeps it, and nothing waits behind one
    /// (ADR 0094, ADR 0095).
    storing: Mutex<()>,
}

impl Shared {
    fn storing(&self) -> Result<MutexGuard<'_, ()>, String> {
        match self.storing.try_lock() {
            Ok(held) => Ok(held),
            Err(TryLockError::Poisoned(poisoned)) => Ok(poisoned.into_inner()),
            Err(TryLockError::WouldBlock) => Err(
                "an earlier save or removal of the calibration record has not returned".to_owned(),
            ),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Ends the connection of this generation, if it is still the current one.
    fn lose(&self, generation: u64, why: &str) {
        self.lock().lose(generation, why);
    }
}

impl Client {
    /// Reads the app state and publishes it, unless an event or a loss has
    /// come since. The state, if the reply gave one.
    async fn fetch_state(&self, within: Duration) -> Option<GuiderState> {
        let client = self;
        let (token, state_rev) = {
            let inner = client.shared.lock();
            (inner.token(), inner.state_rev)
        };
        let reply = client.call("get_app_state", None, within).await.ok()?;
        let state = reply.as_str().and_then(app_state);
        let mut inner = client.shared.lock();
        if inner.token() == token && inner.state_rev == state_rev {
            inner.observed.state = match state {
                Some(state) => Reading::reported(state, IdleOrOk::Ok),
                None => Reading::Unknown(Why::Unreadable),
            };
        }
        state
    }
}

/// Reads the record on a thread of its own, and waits for it no longer than
/// `limit`. A thread that has not returned is left waiting.
fn load_within(
    store: &Arc<dyn CalibrationStore>,
    limit: Duration,
) -> Result<Option<CalibrationRecord>, String> {
    let (done, loaded) = std_mpsc::channel();
    let store = store.clone();
    thread::Builder::new()
        .name("calibration".into())
        .spawn(move || {
            // Refused only once the read was given up: it is dropped.
            let _ = done.send(store.load());
        })
        .map_err(|error| format!("reading it failed: {error}"))?;
    match loaded.recv_timeout(limit) {
        Ok(read) => read,
        Err(RecvTimeoutError::Timeout) => Err(format!(
            "the read did not return within {} s",
            limit.as_secs_f64()
        )),
        Err(RecvTimeoutError::Disconnected) => Err("reading it failed".to_owned()),
    }
}

/// A name in quotation marks that the journal leaves out: PHD2's, or the
/// operator's configuration of it.
fn quoted(name: &str) -> String {
    live_only(format!("{name:?}"))
}

/// Why a request got no usable answer.
enum CallError {
    NotConnected,
    /// PHD2 answered with an error.
    Refused(String),
    /// Nothing says whether it was carried out.
    NoAnswer(String),
    /// The gate's authorization ended before the request was queued.
    Withdrawn,
}

type Authorize<'a> = &'a (dyn Fn(&mut dyn FnMut()) -> bool + Send + Sync);

/// A count read earlier: a request is not queued once it has moved on.
#[derive(Clone, Copy)]
enum Since {
    /// [`Inner::breaks`].
    Break(u64),
    /// [`Inner::connect_revocations`].
    Revocation(u64),
}

/// The reading side of the connection to PHD2. Clones share it.
/// [`Client::standing`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Standing {
    /// Which connection this is: another after each reconnect.
    pub connection: u64,
    pub guiding_confirmed: bool,
    pub dither_scale_confirmed: bool,
    /// The side of a calibration made on this connection that the operator has
    /// not yet checked in PHD2.
    pub calibration_to_check: Option<PierSide>,
}

#[derive(Clone)]
pub struct Client {
    shared: Arc<Shared>,
}

impl Client {
    /// A client that is not connected yet, and the one control object that
    /// goes with it. The control object cannot be copied or asked for again.
    ///
    /// The calibration record is held in memory only:
    /// [`Client::with_record_store`] keeps it across restarts.
    pub fn new(server: SocketAddr, expected: Expected, deadlines: Deadlines) -> (Self, Control) {
        Self::build(server, expected, deadlines, None, Duration::ZERO)
    }

    /// [`Client::new`] with the calibration record kept in `store`, which is
    /// read now, blocking. A stored record sends nothing by itself. One that
    /// cannot be read is no record, and [`Client::record_warning`] says why.
    ///
    /// The read, and each removal before a recalibration, are waited for no
    /// longer than `record_limit`, each on a thread of its own (ADR 0095). A
    /// read given up counts as one that failed, whatever it returns later.
    pub fn with_record_store(
        server: SocketAddr,
        expected: Expected,
        deadlines: Deadlines,
        store: Arc<dyn CalibrationStore>,
        record_limit: Duration,
    ) -> (Self, Control) {
        Self::build(server, expected, deadlines, Some(store), record_limit)
    }

    fn build(
        server: SocketAddr,
        expected: Expected,
        deadlines: Deadlines,
        store: Option<Arc<dyn CalibrationStore>>,
        record_limit: Duration,
    ) -> (Self, Control) {
        let loaded = store.as_ref().map(|store| load_within(store, record_limit));
        let (record, record_unreadable) = match loaded {
            Some(Ok(Some(record))) => (
                Some(Held {
                    record,
                    restored: true,
                }),
                None,
            ),
            Some(Err(why)) => (None, Some(why)),
            Some(Ok(None)) | None => (None, None),
        };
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
                    read_on: None,
                    confirmed: None,
                    connect_revocations: 0,
                    guiding_confirmed: None,
                    scale_confirmed: None,
                    recalibration_confirmed: None,
                    calibration_seen: false,
                    unchecked: None,
                    record,
                    record_unreadable,
                    settle: None,
                    epoch: 0,
                    state_rev: 0,
                    locked_frames: 0,
                    locked_at: None,
                    longest_unlocked: Duration::ZERO,
                    breaks: 0,
                    heard: 0,
                    events,
                }),
                events: tokio::sync::Mutex::new(receiver),
                store,
                record_limit,
                storing: Mutex::new(()),
            }),
        };
        let control = Control {
            client: client.clone(),
        };
        (client, control)
    }

    /// The pier side of the calibration that is recorded for reuse, if one
    /// is: Postvorta made it, and the operator checked it in PHD2.
    pub fn recorded_pier_side(&self) -> Option<PierSide> {
        let inner = self.shared.lock();
        inner.record.as_ref().map(|held| held.record.pier_side)
    }

    /// What the operator has answered on the connection that is up now, and
    /// what waits for an answer. `None` without a connection.
    pub fn standing(&self) -> Option<Standing> {
        let inner = self.shared.lock();
        let generation = inner.connection.as_ref()?.generation;
        Some(Standing {
            connection: generation,
            guiding_confirmed: inner.guiding_confirmed == Some(generation),
            dither_scale_confirmed: inner.scale_confirmed == Some(generation),
            calibration_to_check: inner
                .unchecked
                .as_ref()
                .filter(|p| p.generation == generation && p.same_side_after)
                .map(|p| p.side),
        })
    }

    /// Whether there is a connection on which PHD2 has replied to a request,
    /// with a result or an error. A connection that was only taken, or only
    /// told events, has not answered.
    pub fn has_answered(&self) -> bool {
        self.shared
            .lock()
            .connection
            .as_ref()
            .is_some_and(|connection| connection.answered)
    }

    /// What the operator is to be told if the stored calibration record could
    /// not be read: there is no record then.
    pub fn record_warning(&self) -> Option<String> {
        let why = self.shared.lock().record_unreadable.clone()?;
        Some(format!(
            "the stored calibration record cannot be read ({why}); there is no record, so \
             guiding needs a recalibration"
        ))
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
        inner.forget_confirmations();
        inner.epoch += 1;
        inner.state_rev += 1;
        // The tasks cannot act before the lock is released.
        let weak = Arc::downgrade(&self.shared);
        let reader = tokio::spawn(read(reading, weak.clone(), generation));
        let writer = tokio::spawn(write(writing, queued, weak, generation));
        inner.connection = Some(Connection {
            generation,
            answered: false,
            queue,
            tasks: vec![reader.abort_handle(), writer.abort_handle()],
        });
        Ok(())
    }

    /// Closes the connection if PHD2 no longer answers on it (ADR 0069). It
    /// asks for the app state, which only reads, and closes it if no answer
    /// comes within the read deadline, nothing else came from PHD2 meanwhile,
    /// and no other request that does more than read still waits: PHD2 may
    /// take longer over one, such as `set_connected`. A waiting read does not
    /// keep the connection, or reads repeated while PHD2 is silent would keep
    /// it for good. The loss is reported as any other. Without a
    /// connection nothing is done.
    pub async fn drop_if_silent(&self) {
        let (generation, heard) = {
            let inner = self.shared.lock();
            let Some(connection) = &inner.connection else {
                return;
            };
            (connection.generation, inner.heard)
        };
        let read = self.shared.deadlines.read;
        let reply = self.call("get_app_state", None, read).await;
        if !matches!(reply, Err(CallError::NoAnswer(_))) {
            return;
        }
        let mut inner = self.shared.lock();
        // One whose caller gave up waits for nothing.
        let busy = inner
            .pending
            .values()
            .any(|waiter| !waiter.reads_only && !waiter.reply.is_closed());
        if inner.heard == heard && !busy {
            inner.lose(generation, "PHD2 no longer answers");
        }
    }

    /// Whether there is a connection that [`Self::refresh`] has not read.
    pub fn unread(&self) -> bool {
        let inner = self.shared.lock();
        let up = inner.connection.as_ref().map(|c| c.generation);
        up.is_some() && up != inner.read_on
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
        inner.read_on = inner.connection.as_ref().map(|c| c.generation);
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
        self.call_authorized(method, params, within, None, None, None)
            .await
    }

    /// As [`Client::call`]. With a token the request is sent only while that
    /// connection and stretch of information still hold, checked when it is
    /// queued and again when it is about to be written.
    async fn call_authorized(
        &self,
        method: &str,
        params: Option<Value>,
        within: Duration,
        token: Option<Token>,
        authorize: Option<Authorize<'_>>,
        since: Option<Since>,
    ) -> Result<Value, CallError> {
        let (id, answer, deadline) = {
            let mut inner = self.shared.lock();
            if token.is_some_and(|t| inner.token() != Some(t)) {
                return Err(CallError::NoAnswer(
                    "information from PHD2 was lost; nothing was sent".to_string(),
                ));
            }
            let moved_on = match since {
                Some(Since::Break(seen)) => inner.breaks != seen,
                Some(Since::Revocation(seen)) => inner.connect_revocations != seen,
                None => false,
            };
            if moved_on {
                return Err(CallError::Withdrawn);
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
            // The gate's authorization holds, with its lock, until the
            // request is queued; the client's lock is held too.
            let mut out = Some(Outgoing {
                id,
                token,
                bytes,
                deadline,
            });
            let mut queued = None;
            let allowed = {
                let mut queue = || {
                    if let Some(out) = out.take() {
                        queued = Some(connection.queue.send(out).is_ok());
                    }
                };
                match authorize {
                    Some(authorize) => authorize(&mut queue),
                    None => {
                        queue();
                        true
                    }
                }
            };
            if !allowed {
                return Err(CallError::Withdrawn);
            }
            if queued != Some(true) {
                return Err(CallError::NotConnected);
            }
            inner.next_id = id;
            let (sender, answer) = oneshot::channel();
            let waiter = Waiter {
                reply: sender,
                reads_only: method.starts_with("get_"),
            };
            inner.pending.insert(id, waiter);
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

    async fn read_state(&self) -> Option<GuiderState> {
        let within = self.shared.deadlines.read;
        self.fetch_state(within).await
    }

    fn locked_frames(&self) -> u64 {
        self.shared.lock().locked_frames
    }

    fn restart_star_watch(&self) {
        let mut inner = self.shared.lock();
        inner.locked_at = Some(Instant::now());
        inner.longest_unlocked = Duration::ZERO;
    }

    fn longest_without_star(&self) -> Duration {
        self.shared.lock().without_star()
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
        inner.heard += 1;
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
                    let _ = waiter.reply.send(Reply::Lost(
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

impl fmt::Display for NotConnected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("not connected to PHD2; the confirmation was not recorded")
    }
}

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

    /// Withdraws the confirmation of [`Control::confirm_connect`]. An attempt
    /// that has not used it is refused, and one that has queues no further
    /// `set_profile` or `set_connected`. A request already queued is not
    /// called back. Nothing is sent.
    pub fn revoke_connect_confirmation(&self) {
        let mut inner = self.client.shared.lock();
        inner.confirmed = None;
        inner.connect_revocations += 1;
    }

    /// Drops the confirmation of [`Control::confirm_connect`] if no attempt
    /// has used it. An attempt that has goes on. Nothing is sent.
    pub fn discard_connect_confirmation(&self) {
        self.client.shared.lock().confirmed = None;
    }

    /// Uses up the confirmation, if there is one for this connection. What the
    /// attempt then sends goes by the returned count of revocations.
    fn spend_confirmation(&self) -> Option<Since> {
        let mut inner = self.client.shared.lock();
        let current = inner.connection.as_ref().map(|c| c.generation);
        let confirmed = inner.confirmed.take();
        (current.is_some() && confirmed == current)
            .then_some(Since::Revocation(inner.connect_revocations))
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
            CallError::Withdrawn => Outcome::Failed(format!("{what}: withdrawn")),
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
                "PHD2 does not have exactly one profile named {}; Postvorta cannot create or \
                 choose one",
                quoted(name)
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
                "equipment is connected under profile {}, not {}; \
                 Postvorta did not disconnect it, so the operator must",
                quoted(current_name),
                quoted(name)
            ));
        }
        if !connected {
            let Some(since) = self.spend_confirmation() else {
                return Outcome::Refused(
                    "connecting PHD2's equipment needs the operator's confirmation \
                     on this connection; nothing was changed"
                        .to_string(),
                );
            };
            let uncertain = |what: &str, why: CallError| match why {
                CallError::Withdrawn => Outcome::Failed(format!("{what}: withdrawn")),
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
                    .call_authorized(
                        "set_profile",
                        Some(json!([wanted])),
                        read,
                        Some(token),
                        None,
                        Some(since),
                    )
                    .await
            {
                return uncertain("selecting the profile", why);
            }
            let connect = client.shared.deadlines.connect;
            if client.shared.lock().token() != Some(token) {
                return lost();
            }
            if let Err(why) = client
                .call_authorized(
                    "set_connected",
                    Some(json!([true])),
                    connect,
                    Some(token),
                    None,
                    Some(since),
                )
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
            CallError::Withdrawn => Outcome::Failed(format!("{what}: withdrawn")),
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
                return stop(format!(
                    "the profile is {}, not {}",
                    quoted(found),
                    quoted(name)
                ));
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
                        "the {member} is {}, not {}; equipment left connected",
                        quoted(found),
                        quoted(wanted)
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

/// Ends the wait of one `guide` or `dither` when it is dropped. If its end was
/// not seen, the operator's confirmation lapses: the guider's history is not
/// known again.
struct Waiting<'a> {
    shared: &'a Shared,
    generation: u64,
    seen: bool,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let mut inner = self.shared.lock();
        inner.settle = None;
        if !self.seen && inner.guiding_confirmed == Some(self.generation) {
            inner.guiding_confirmed = None;
        }
    }
}

/// How a command that settles ends: its outcome, or the offer of a
/// recalibration, with nothing sent.
type End = Result<Outcome, RecalibrationOffer>;

/// Which of the two commands that settle.
#[derive(Clone, Copy, PartialEq)]
enum Settling {
    Guide { recalibrate: bool, side: PierSide },
    Dither { amount: f64 },
}

impl Control {
    /// The connection and information that a command is sent on, if the
    /// operator's confirmations for it are there. Nothing is sent here.
    fn allowed_to_settle(&self, what: Settling) -> Result<Token, Outcome> {
        let refuse = |why: &str| Outcome::Refused(format!("{why}; nothing was sent"));
        let inner = self.client.shared.lock();
        let Some(token) = inner.token() else {
            return Err(refuse("not connected to PHD2"));
        };
        if inner.guiding_confirmed != Some(token.generation) {
            return Err(refuse(
                "guiding commands need the operator's confirmation on this connection: \
                 after a start or a loss, what PHD2 has been doing is not known",
            ));
        }
        if matches!(
            what,
            Settling::Guide {
                recalibrate: true,
                ..
            }
        ) && inner.recalibration_confirmed != Some(token.generation)
        {
            return Err(refuse(
                "calibrating moves the mount and needs the operator's confirmation on this \
                 connection",
            ));
        }
        if matches!(what, Settling::Dither { .. })
            && inner.scale_confirmed != Some(token.generation)
        {
            return Err(refuse(
                "dithering needs the operator's confirmation that the profile's Dither Scale is 1",
            ));
        }
        if inner.settle.is_some() {
            return Err(refuse("a guide or dither of this client has not ended"));
        }
        Ok(token)
    }

    /// Reads what must hold before `what` is sent. Read-only requests.
    /// The error is how the command ends with nothing sent.
    async fn check_before(&self, what: Settling, token: Token) -> Result<(), End> {
        let client = &self.client;
        let read = client.shared.deadlines.read;
        let refuse =
            |why: String| -> End { Ok(Outcome::Refused(format!("{why}; nothing was sent"))) };
        let unread = |what: &str, why: CallError| match why {
            CallError::Withdrawn => Ok(Outcome::Failed(format!("{what}: withdrawn"))),
            CallError::NotConnected => refuse(format!("{what}: not connected to PHD2")),
            CallError::Refused(m) => refuse(format!("{what}: PHD2 refused: {m}")),
            CallError::NoAnswer(m) => refuse(format!("{what}: no answer ({m})")),
        };
        let state = match client.call("get_app_state", None, read).await {
            Ok(state) => state,
            Err(why) => return Err(unread("reading the app state", why)),
        };
        let state = state.as_str().and_then(app_state);
        let fits = match what {
            Settling::Guide { .. } => matches!(
                state,
                Some(
                    GuiderState::Stopped
                        | GuiderState::Selected
                        | GuiderState::Looping
                        | GuiderState::Guiding
                )
            ),
            Settling::Dither { .. } => state == Some(GuiderState::Guiding),
        };
        if !fits {
            return Err(refuse(format!(
                "PHD2's app state is {}",
                state.map_or_else(|| "not readable".to_string(), |s| s.to_string())
            )));
        }
        match client.call("get_settling", None, read).await {
            Ok(Value::Bool(false)) => {}
            Ok(Value::Bool(true)) => return Err(refuse("PHD2 is settling".to_string())),
            Ok(_) => return Err(refuse("whether PHD2 is settling could not be read".into())),
            Err(why) => return Err(unread("reading whether PHD2 is settling", why)),
        }
        if matches!(what, Settling::Guide { .. }) {
            // PHD2 must be on the configured profile: a guide, and a
            // calibration, move the mount with that profile's equipment
            // (ADR 0014).
            match self.current_profile(read).await {
                Ok(name) if name == client.shared.expected.profile => {}
                Ok(name) => {
                    return Err(refuse(format!(
                        "PHD2's profile is {}, not the configured {}",
                        quoted(&name),
                        quoted(&client.shared.expected.profile)
                    )));
                }
                Err(why) => return Err(unread("reading the profile", why)),
            }
        }
        if let Settling::Guide {
            recalibrate: false,
            side,
        } = what
        {
            // The calibration is reused only if it is the one Postvorta
            // recorded (ADR 0016). Each condition that is missing sends no
            // `guide` and offers recalibration, for the operator to confirm.
            let data = match client.call("get_calibration_data", None, read).await {
                Ok(data) => data,
                Err(why) => return Err(unread("reading the calibration", why)),
            };
            if data.get("calibrated").and_then(Value::as_bool) != Some(true) {
                return Err(Err(RecalibrationOffer::NotCalibrated));
            }
            let profile = match client.call("get_profile", None, read).await {
                Ok(profile) => profile,
                Err(why) => return Err(unread("reading the profile", why)),
            };
            let profile = profile
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_string);
            let now = data.to_string();
            let inner = client.shared.lock();
            let Some(held) = &inner.record else {
                return Err(Err(match &inner.record_unreadable {
                    Some(why) => RecalibrationOffer::RecordUnreadable { why: why.clone() },
                    None => RecalibrationOffer::NoRecord,
                }));
            };
            let record = &held.record;
            if profile.as_deref() != Some(record.profile.as_str()) {
                return Err(Err(RecalibrationOffer::OtherProfile {
                    recorded: record.profile.clone(),
                    current: profile,
                }));
            }
            if record.data != now {
                return Err(Err(RecalibrationOffer::DataDiffers));
            }
            if held.restored && record.pier_side != side {
                return Err(Err(RecalibrationOffer::OtherPierSide {
                    recorded: record.pier_side,
                    current: side,
                }));
            }
        }
        // What was read is for the connection and information it was read on.
        if client.shared.lock().token() != Some(token) {
            return Err(refuse("information from PHD2 was lost".to_string()));
        }
        Ok(())
    }

    /// `guide` or `dither`, and the wait for the settle. Nothing is sent
    /// again, whatever happens: an end that is not known ends the
    /// operator's confirmation instead.
    async fn settling(&self, what: Settling, settle: Settle, authorize: Authorize<'_>) -> End {
        let client = &self.client;
        let shared = &client.shared;
        let mut own = match own_deadline(settle, shared.deadlines.settle_margin) {
            Ok(own) => own,
            Err(why) => return Ok(Outcome::Refused(format!("{why}; nothing was sent"))),
        };
        let calibrating = matches!(
            what,
            Settling::Guide {
                recalibrate: true,
                ..
            }
        );
        if calibrating {
            // The overall deadline covers the calibration and then the settle.
            own = match own.checked_add(shared.deadlines.calibration) {
                Some(own) => own,
                None => {
                    return Ok(Outcome::Refused(
                        "the calibration deadline is out of range; nothing was sent".into(),
                    ));
                }
            };
        }
        if let Settling::Dither { amount } = what
            && !(amount.is_finite() && amount > 0.0)
        {
            return Ok(Outcome::Refused(
                "the dither amount must be a positive number of pixels; nothing was sent"
                    .to_string(),
            ));
        }
        let token = match self.allowed_to_settle(what) {
            Ok(token) => token,
            Err(refused) => return Ok(refused),
        };
        // A pause or a stop PHD2 reports from here on withdraws the command.
        let breaks = shared.lock().breaks;
        if let Err(end) = self.check_before(what, token).await {
            return end;
        }
        // A Stop may have revoked the confirmation during the reads: then the
        // stored record is left alone.
        if calibrating && shared.lock().recalibration_confirmed != Some(token.generation) {
            return Ok(Outcome::Refused(
                "the confirmation to calibrate was withdrawn; nothing was sent".to_string(),
            ));
        }
        // The stored record goes before the request does: a stop during the
        // calibration must not leave it to be reused.
        if calibrating && let Err(why) = self.forget_stored_record().await {
            return Ok(Outcome::Refused(format!(
                "the stored calibration record could not be removed ({why}); nothing was sent"
            )));
        }
        let (method, params) = match what {
            Settling::Guide { recalibrate, .. } => (
                "guide",
                json!({"settle": settle_json(settle), "recalibrate": recalibrate}),
            ),
            Settling::Dither { amount } => (
                "dither",
                json!({"amount": amount, "raOnly": false, "settle": settle_json(settle)}),
            ),
        };
        // Registered before the request is written: PHD2 may send the end of
        // the settle before its reply.
        let (sender, ended) = oneshot::channel();
        let (wait, started) = {
            let mut inner = shared.lock();
            if inner.token() != Some(token)
                || inner.guiding_confirmed != Some(token.generation)
                || (calibrating && inner.recalibration_confirmed != Some(token.generation))
                || inner.settle.is_some()
            {
                return Ok(Outcome::Refused(
                    "the confirmation or the information from PHD2 changed; nothing was sent"
                        .to_string(),
                ));
            }
            if calibrating {
                // Used up by this attempt, whatever comes of it. PHD2 clears
                // its calibration, so no older record describes it.
                inner.recalibration_confirmed = None;
                inner.record = None;
                inner.unchecked = None;
            }
            inner.calibration_seen = false;
            inner.settle = Some(sender);
            (
                Waiting {
                    shared,
                    generation: token.generation,
                    seen: false,
                },
                Instant::now(),
            )
        };
        let mut wait = wait;
        let Some(end) = started.checked_add(own) else {
            return Ok(Outcome::Refused(
                "the deadline is out of range; nothing was sent".into(),
            ));
        };
        let reply = client
            .call_authorized(
                method,
                Some(params),
                shared.deadlines.read,
                Some(token),
                Some(authorize),
                Some(Since::Break(breaks)),
            )
            .await;
        match reply {
            Err(CallError::Withdrawn) => {
                wait.seen = true;
                return Ok(Outcome::Refused(
                    "the command was withdrawn before it was queued; nothing was sent".to_string(),
                ));
            }
            Err(CallError::NotConnected) => {
                wait.seen = true;
                return Ok(Outcome::Refused(
                    "not connected to PHD2; nothing was sent".to_string(),
                ));
            }
            Err(CallError::Refused(message)) => {
                // A failed step is not repeated under the same confirmation
                // (ADR 0038): dropping `wait` ends it.
                return Ok(Outcome::Failed(format!("PHD2 refused {method}: {message}")));
            }
            Err(CallError::NoAnswer(why)) => {
                return Ok(Outcome::Unknown(format!(
                    "{method}: no answer ({why}); whether PHD2 carried it out is not known, \
                     and PHD2 may be moving the mount. The operator's confirmation is used up, \
                     and nothing is sent again"
                )));
            }
            Ok(_) => {}
        }
        Ok(match timeout_at(end, ended).await {
            Ok(Ok(Ended::Settled)) => {
                wait.seen = true;
                if let Settling::Guide {
                    recalibrate: true,
                    side,
                } = what
                {
                    self.keep_pending(token, side).await;
                }
                Outcome::Done
            }
            Ok(Ok(Ended::Failed(why))) => {
                Outcome::Failed(format!("{method} did not settle: {why}"))
            }
            Ok(Ok(Ended::Lost(why))) => Outcome::Unknown(format!(
                "{method}: {why}; how the settle ended is not known, and PHD2 may be moving \
                 the mount. The operator's confirmation is used up, and nothing is sent again"
            )),
            Ok(Err(_)) | Err(_) if calibrating => Outcome::Unknown(format!(
                "guide: the overall calibration deadline of {:.0} s passed without an end; PHD2 \
                 may still be calibrating and moving the mount. The sequence stops. Nothing is \
                 sent by itself: stop_capture is sent only when the operator confirms the \
                 Stop, and the operator can stop PHD2 directly",
                own.as_secs_f64()
            )),
            Ok(Err(_)) | Err(_) => Outcome::Unknown(format!(
                "{method}: no end of the settle before this client's deadline of {:.0} s; PHD2 \
                 may still be settling and moving the mount. The operator's confirmation is \
                 used up, and nothing is sent again",
                own.as_secs_f64()
            )),
        })
    }

    /// Removes the record from the store and from memory, and with it any
    /// calibration still waiting for the operator's check.
    ///
    /// The removal is waited for no longer than the client's limit (ADR
    /// 0095). It has a thread of its own, not one of the runtime's, which
    /// would wait for it at its end, on a hung disk for ever. One given up
    /// that succeeds later removes the record from memory too.
    async fn forget_stored_record(&self) -> Result<(), String> {
        let shared = self.client.shared.clone();
        let Some(store) = shared.store.clone() else {
            return Ok(());
        };
        let limit = shared.record_limit;
        let (done, removed) = oneshot::channel();
        thread::Builder::new()
            .name("calibration".into())
            .spawn(move || {
                let forget = || {
                    let _storing = shared.storing()?;
                    store.remove()?;
                    let mut inner = shared.lock();
                    inner.record = None;
                    inner.record_unreadable = None;
                    inner.unchecked = None;
                    Ok(())
                };
                let _ = done.send(forget());
            })
            .map_err(|error| error.to_string())?;
        match timeout(limit, removed).await {
            Ok(ended) => ended.unwrap_or_else(|_| Err("removing it failed".to_owned())),
            Err(_) => Err(format!(
                "the removal did not return within {} s; whether it was removed is not known",
                limit.as_secs_f64()
            )),
        }
    }

    /// The name of PHD2's selected profile.
    async fn current_profile(&self, read: Duration) -> Result<String, CallError> {
        let profile = self.client.call("get_profile", None, read).await?;
        profile
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| CallError::NoAnswer("the profile name could not be read".into()))
    }

    /// After a calibration of this client's ended and settled: keeps what the
    /// operator is to check in PHD2, if the calibration was seen to complete
    /// and its data can be read. Read-only.
    async fn keep_pending(&self, token: Token, side: PierSide) {
        let client = &self.client;
        if !client.shared.lock().calibration_seen {
            return;
        }
        let read = client.shared.deadlines.read;
        let Ok(data) = client.call("get_calibration_data", None, read).await else {
            return;
        };
        if data.get("calibrated").and_then(Value::as_bool) != Some(true) {
            return;
        }
        // The profile that produced it is read again, and kept with it.
        let Ok(profile) = self.current_profile(read).await else {
            return;
        };
        if profile != client.shared.expected.profile {
            return;
        }
        let mut inner = client.shared.lock();
        if inner.token() == Some(token) {
            inner.unchecked = Some(Pending {
                profile,
                generation: token.generation,
                side,
                data: data.to_string(),
                same_side_after: false,
            });
        }
    }
}

fn settle_json(settle: Settle) -> Value {
    json!({
        "pixels": settle.pixels,
        "time": settle.time_seconds,
        "timeout": settle.timeout_seconds,
    })
}

/// The client's own deadline for a settle: its `timeout` and a margin.
fn own_deadline(settle: Settle, margin: Duration) -> Result<Duration, String> {
    let positive = |v: f64| v.is_finite() && v > 0.0;
    if !positive(settle.pixels) || !positive(settle.timeout_seconds) {
        return Err("the settle's pixels and timeout must be positive numbers".to_string());
    }
    if !settle.time_seconds.is_finite() || settle.time_seconds < 0.0 {
        return Err("the settle's time must be a number, not negative".to_string());
    }
    Duration::try_from_secs_f64(settle.timeout_seconds)
        .ok()
        .and_then(|t| t.checked_add(margin))
        .ok_or_else(|| "the settle's timeout is out of range".to_string())
}

impl GuiderControl for Control {
    async fn connect_profile(&self, name: &str) -> Outcome {
        if name != self.client.shared.expected.profile {
            return Outcome::Refused(format!(
                "{} is not the profile the operator configured; nothing was sent",
                quoted(name)
            ));
        }
        if self.client.shared.lock().connection.is_none() {
            return Outcome::Refused(
                "not connected to PHD2; is it running? Postvorta does not start it".to_string(),
            );
        }
        self.select_and_connect(name).await
    }

    async fn guide(
        &self,
        settle: Settle,
        recalibrate: bool,
        pier_side: PierSide,
        authorize: &(dyn Fn(&mut dyn FnMut()) -> bool + Send + Sync),
    ) -> Result<Outcome, RecalibrationOffer> {
        self.settling(
            Settling::Guide {
                recalibrate,
                side: pier_side,
            },
            settle,
            authorize,
        )
        .await
    }

    fn calibration_pier_side_after(&self, pier_side: Option<PierSide>) {
        let mut inner = self.client.shared.lock();
        match inner.unchecked.as_mut() {
            Some(pending) if pier_side == Some(pending.side) => pending.same_side_after = true,
            // Unknown, or another side: no calibration can be recorded.
            _ => inner.unchecked = None,
        }
    }

    fn confirm_recalibration(&self) -> Result<(), String> {
        let mut inner = self.client.shared.lock();
        let generation = inner
            .connection
            .as_ref()
            .ok_or_else(|| NotConnected.to_string())?
            .generation;
        inner.recalibration_confirmed = Some(generation);
        Ok(())
    }

    fn revoke_recalibration_confirmation(&self) {
        self.client.shared.lock().recalibration_confirmed = None;
    }

    fn recalibration_confirmed(&self) -> bool {
        let inner = self.client.shared.lock();
        inner
            .token()
            .is_some_and(|token| inner.recalibration_confirmed == Some(token.generation))
    }

    /// With a record store, the record is saved before this returns, which
    /// blocks. If it cannot be saved, nothing is recorded and the check can be
    /// confirmed again.
    fn confirm_calibration_side(&self, pier_side: PierSide) -> Result<(), String> {
        let shared = &self.client.shared;
        let _storing = shared.storing()?;
        let record = {
            let mut inner = shared.lock();
            let current = inner.connection.as_ref().map(|c| c.generation);
            let Some(pending) = inner.unchecked.take() else {
                return Err(
                    "no calibration of this client's waits for the operator's check".into(),
                );
            };
            if current != Some(pending.generation) || !pending.same_side_after {
                return Err(
                    "the calibration cannot be recorded: the connection changed, or the mount \
                     was not seen on the same known side before and after"
                        .into(),
                );
            }
            if pending.side != pier_side {
                return Err(format!(
                    "the operator named {pier_side}, but the mount was on {} for the \
                     calibration; it is not recorded",
                    pending.side
                ));
            }
            let record = CalibrationRecord {
                profile: pending.profile.clone(),
                pier_side: pending.side,
                data: pending.data.clone(),
            };
            // Kept until it is saved.
            inner.unchecked = Some(pending);
            record
        };
        if let Some(store) = &shared.store {
            store.save(&record).map_err(|why| {
                format!(
                    "the calibration could not be saved ({why}), so it is not used; the check \
                     can be confirmed again"
                )
            })?;
        }
        let mut inner = shared.lock();
        inner.unchecked = None;
        inner.record_unreadable = None;
        inner.record = Some(Held {
            record,
            restored: false,
        });
        Ok(())
    }

    async fn dither(
        &self,
        amount_pixels: f64,
        settle: Settle,
        authorize: &(dyn Fn(&mut dyn FnMut()) -> bool + Send + Sync),
    ) -> Outcome {
        self.settling(
            Settling::Dither {
                amount: amount_pixels,
            },
            settle,
            authorize,
        )
        .await
        // A dither offers nothing; the text would say the same.
        .unwrap_or_else(|offer| Outcome::Refused(offer.to_string()))
    }

    /// `stop_capture`, then reads until the app state is `Stopped`. The `0`
    /// reply is not the end. It needs no confirmation: it only stops motion.
    async fn stop(&self) -> Outcome {
        let client = &self.client;
        let shared = &client.shared;
        if shared.lock().connection.is_none() {
            return Outcome::Refused(
                "not connected to PHD2; nothing was sent, and PHD2 may still be guiding"
                    .to_string(),
            );
        }
        let Some(end) = Instant::now().checked_add(shared.deadlines.stop) else {
            return Outcome::Refused("the deadline is out of range; nothing was sent".into());
        };
        let left = |end: Instant| end.saturating_duration_since(Instant::now());
        match client.call("stop_capture", None, left(end)).await {
            Ok(_) => {}
            Err(CallError::Withdrawn) => {
                return Outcome::Refused("withdrawn; nothing was sent".to_string());
            }
            Err(CallError::NotConnected) => {
                return Outcome::Refused("not connected to PHD2; nothing was sent".to_string());
            }
            Err(CallError::Refused(m)) => {
                return Outcome::Failed(format!("PHD2 refused stop_capture: {m}"));
            }
            Err(CallError::NoAnswer(why)) => {
                return Outcome::Unknown(format!(
                    "stop_capture: no answer ({why}); whether PHD2 stopped is not known"
                ));
            }
        }
        loop {
            if client.fetch_state(left(end)).await == Some(GuiderState::Stopped) {
                return Outcome::Done;
            }
            if Instant::now() >= end {
                return Outcome::Unknown(
                    "PHD2's app state did not read Stopped after stop_capture before the \
                     deadline"
                        .to_string(),
                );
            }
            tokio::time::sleep(shared.deadlines.poll.min(left(end))).await;
        }
    }

    fn confirm_connect(&self) -> Result<(), String> {
        Self::confirm_connect(self).map_err(|e| e.to_string())
    }

    fn revoke_connect_confirmation(&self) {
        Self::revoke_connect_confirmation(self);
    }

    fn discard_connect_confirmation(&self) {
        Self::discard_connect_confirmation(self);
    }

    /// Records the operator's confirmation that `guide` and `dither` may be
    /// sent on the current connection.
    fn confirm_guiding(&self) -> Result<(), String> {
        let mut inner = self.client.shared.lock();
        let generation = inner
            .connection
            .as_ref()
            .ok_or_else(|| NotConnected.to_string())?
            .generation;
        inner.guiding_confirmed = Some(generation);
        Ok(())
    }

    /// Records the operator's confirmation of a Dither Scale of 1.
    fn confirm_dither_scale(&self) -> Result<(), String> {
        let mut inner = self.client.shared.lock();
        let generation = inner
            .connection
            .as_ref()
            .ok_or_else(|| NotConnected.to_string())?
            .generation;
        inner.scale_confirmed = Some(generation);
        Ok(())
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
            stop: Duration::from_secs(2),
            poll: Duration::from_millis(20),
            settle_margin: Duration::from_secs(1),
            calibration: Duration::from_secs(20),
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
                let call = client.call_authorized(
                    "set_connected",
                    Some(json!([true])),
                    Duration::from_secs(2),
                    Some(token),
                    None,
                    None,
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
