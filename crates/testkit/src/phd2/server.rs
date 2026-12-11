//! The sockets, the guiding behavior and the scripted faults.
//!
//! All state is behind one lock. Nothing writes to a socket while holding it:
//! each connection has a writer thread fed by a channel, so a client that
//! stops reading stalls only itself. One more thread advances the guide
//! camera: once per frame it takes the next step of whatever is under way.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use super::json::{Json, object};
use super::{PhdState, app_state};

/// The `Host` of every event.
pub const HOST: &str = "fake-phd2.invalid";
/// PHD2's request buffer; a line and its CR LF must fit (an assumption about
/// the exact bound).
const MAX_LINE: usize = 1024;
const FRAME_TIME: Duration = Duration::from_millis(20);
/// How many `Settling` frames come before `SettleDone`.
const SETTLE_FRAMES: u32 = 3;
const MOUNT_NAME: &str = "INDI Mount [EQMod Mount]";
const CAMERA_NAME: &str = "ZWO ASI Camera";

/// One request from a client.
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    /// Connections are numbered from 1 in the order they were accepted.
    pub connection: u64,
    pub id: Option<Json>,
    pub method: String,
    /// [`Json::Null`] when the request has none.
    pub params: Json,
}

/// A `dither` that was accepted.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Dither {
    /// As requested, before the Dither Scale.
    pub amount: f64,
    pub ra_only: bool,
    /// The simulated offset, each within `amount` times the scale.
    pub dx: f64,
    pub dy: f64,
}

enum Outgoing {
    Bytes(Vec<u8>),
    Pause(Duration),
    Close,
}

struct Connection {
    id: u64,
    stream: TcpStream,
    queue: Sender<Outgoing>,
    /// Open, and sent nothing more.
    stalled: bool,
}

impl Connection {
    fn send(&self, outgoing: Outgoing) {
        if self.stalled {
            return;
        }
        // A closed connection is on its way out of the list.
        let _ = self.queue.send(outgoing);
    }

    fn close(&self) {
        let _ = self.stream.shutdown(Shutdown::Both);
        let _ = self.queue.send(Outgoing::Close);
    }
}

/// What the next frames bring.
enum Step {
    /// The calibration finishes and guiding starts.
    Calibrated,
    /// The calibration fails.
    CalibrationFailed(String),
    SettleBegin,
    /// A settle frame, after this many in a row with the star in range.
    Settling(u32),
}

/// How a line is to be damaged on its way out.
enum Damage {
    Truncate(usize),
    Split(Duration),
}

struct Inner {
    state: PhdState,
    connections: Vec<Connection>,
    /// Whether a new connection is stalled from the start.
    stall_new: bool,
    accepted: u64,
    received: Vec<Request>,
    malformed: Vec<(u64, &'static str)>,
    dithers: Vec<Dither>,

    steps: VecDeque<Step>,
    /// A `stop_capture` to be carried out at the next frame.
    stop_requested: bool,
    frame_time: Duration,
    frame: u32,
    dropped: u32,
    total: u32,
    star_lost: bool,
    /// Frames until a lost star is back by itself.
    star_back_in: Option<u32>,

    calibration_hangs: bool,
    calibration_failure: Option<String>,
    settle_failure: Option<String>,
    no_settle_done: bool,
    events_first: bool,
    ignore_stop: bool,
    errors: Vec<(String, String)>,
    /// A method whose next request is not answered, and whether it is run.
    drops: Vec<(String, bool)>,
    damage: Option<Damage>,
    /// A method whose next reply follows these events and this pause.
    preceded: Option<(String, Vec<String>, Duration)>,
    /// Counts the dithers, to vary their offsets.
    random: u64,
    stopping: bool,
}

type Refusal = (i32, String);

fn refuse(message: &str) -> Refusal {
    (1, message.to_string())
}

fn invalid_params(message: &str) -> Refusal {
    (-32602, message.to_string())
}

fn event(name: &str, members: &[(&str, Json)]) -> Vec<u8> {
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |since| since.as_millis() as f64 / 1000.0);
    let mut all = vec![
        ("Event".to_string(), name.into()),
        ("Timestamp".to_string(), timestamp.into()),
        ("Host".to_string(), HOST.into()),
        ("Inst".to_string(), 1.into()),
    ];
    all.extend(members.iter().map(|(k, v)| (k.to_string(), v.clone())));
    line(&Json::Object(all))
}

fn line(value: &Json) -> Vec<u8> {
    format!("{value}\r\n").into_bytes()
}

fn position((x, y): (f64, f64)) -> [(&'static str, Json); 2] {
    [("X", x.into()), ("Y", y.into())]
}

impl Inner {
    fn send_to(&mut self, id: u64, bytes: Vec<u8>) {
        let damage = self.damage.take();
        let Some(connection) = self.connections.iter().find(|c| c.id == id) else {
            return;
        };
        write(connection, bytes, damage.as_ref());
    }

    fn broadcast(&mut self, bytes: Vec<u8>) {
        let damage = self.damage.take();
        for connection in &self.connections {
            write(connection, bytes.clone(), damage.as_ref());
        }
    }

    fn emit(&mut self, name: &str, members: &[(&str, Json)]) {
        let bytes = event(name, members);
        self.broadcast(bytes);
    }

    /// What a new connection is told.
    fn catch_up(&self) -> Vec<Vec<u8>> {
        let state = &self.state;
        let mut events = vec![event(
            "Version",
            &[
                ("PHDVersion", "2.6.14".into()),
                ("PHDSubver", "".into()),
                ("OverlapSupport", true.into()),
                ("MsgVersion", 1.into()),
            ],
        )];
        if let Some(at) = state.lock_position {
            events.push(event("LockPositionSet", &position(at)));
        }
        if let Some(at) = state.star {
            events.push(event("StarSelected", &position(at)));
        }
        if state.calibrated {
            events.push(event(
                "CalibrationComplete",
                &[("Mount", MOUNT_NAME.into())],
            ));
        }
        match state.app_state.as_str() {
            app_state::GUIDING => events.push(event("StartGuiding", &[])),
            app_state::CALIBRATING => {
                events.push(event("StartCalibration", &[("Mount", MOUNT_NAME.into())]));
            }
            app_state::PAUSED => events.push(event("Paused", &[])),
            _ => {}
        }
        events.push(event(
            "AppState",
            &[("State", state.app_state.as_str().into())],
        ));
        events
    }

    fn handle(&mut self, id: u64, request: &Request) {
        if self.connections.iter().any(|c| c.id == id && c.stalled) {
            return;
        }
        let method = request.method.as_str();
        let dropped = self.drops.iter().position(|d| d.0 == method);
        if let Some(at) = dropped {
            if self.drops.remove(at).1 {
                // Gone before it is run, so that it hears nothing of it.
                self.disconnect(id);
                let _ = self.run(request);
            } else {
                self.disconnect(id);
            }
            return;
        }
        let scripted = self.errors.iter().position(|e| e.0 == method);
        let outcome = match scripted {
            Some(at) => Err((1, self.errors.remove(at).1)),
            None => self.run(request),
        };
        if self.events_first && matches!(method, "guide" | "dither") && outcome.is_ok() {
            // Everything the request brings, before its reply.
            while !self.steps.is_empty() && !self.held_up() {
                self.advance();
            }
        }
        if self.preceded.as_ref().is_some_and(|p| p.0 == method)
            && let Some((_, events, pause)) = self.preceded.take()
        {
            for name in &events {
                self.emit(name, &[]);
            }
            if let Some(connection) = self.connections.iter().find(|c| c.id == id) {
                connection.send(Outgoing::Pause(pause));
            }
        }
        if let Some(rpc_id) = &request.id {
            self.reply(id, rpc_id.clone(), outcome);
        }
    }

    fn reply(&mut self, id: u64, rpc_id: Json, outcome: Result<Json, Refusal>) {
        let outcome = match outcome {
            Ok(result) => ("result", result),
            Err((code, message)) => (
                "error",
                object([
                    ("code", f64::from(code).into()),
                    ("message", message.as_str().into()),
                ]),
            ),
        };
        let response = object([("jsonrpc", "2.0".into()), outcome, ("id", rpc_id)]);
        self.send_to(id, line(&response));
    }

    fn run(&mut self, request: &Request) -> Result<Json, Refusal> {
        let params = &request.params;
        let state = &self.state;
        let profile = state.profiles.iter().find(|p| p.id == state.selected);
        let named = |p: &super::Profile| {
            vec![
                ("id".to_string(), p.id.into()),
                ("name".to_string(), p.name.as_str().into()),
            ]
        };
        let done = Json::Number(0.0);
        match request.method.as_str() {
            "get_profiles" => Ok(Json::Array(
                state
                    .profiles
                    .iter()
                    .map(|p| {
                        let mut members = named(p);
                        if p.id == state.selected {
                            members.push(("selected".to_string(), true.into()));
                        }
                        Json::Object(members)
                    })
                    .collect(),
            )),
            "get_profile" => profile
                .map(|p| Json::Object(named(p)))
                .ok_or_else(|| refuse("no profile is selected")),
            "set_profile" => {
                let wanted = params
                    .at(0)
                    .and_then(Json::as_f64)
                    .ok_or_else(|| invalid_params("expected [id]"))?;
                let found = state.profiles.iter().find(|p| f64::from(p.id) == wanted);
                let found = found.ok_or_else(|| refuse("invalid profile id"))?.id;
                if state.connected && found != state.selected {
                    return Err(refuse("cannot set profile while equipment is connected"));
                }
                self.state.selected = found;
                Ok(done)
            }
            "get_connected" => Ok(state.connected.into()),
            "set_connected" => {
                let wanted = params
                    .at(0)
                    .and_then(Json::as_bool)
                    .ok_or_else(|| invalid_params("expected [connected]"))?;
                if state.app_state != app_state::STOPPED {
                    return Err(refuse("cannot connect or disconnect while capturing"));
                }
                self.state.connected = wanted;
                Ok(done)
            }
            "get_current_equipment" => {
                let device = |name: &str| {
                    object([("name", name.into()), ("connected", state.connected.into())])
                };
                Ok(object([
                    ("camera", device(CAMERA_NAME)),
                    ("mount", device(MOUNT_NAME)),
                ]))
            }
            "get_camera_frame_size" => {
                let (width, height) = profile
                    .filter(|_| state.connected)
                    .ok_or_else(|| refuse("camera not connected"))?
                    .frame_size;
                Ok(Json::Array(vec![width.into(), height.into()]))
            }
            "get_app_state" => Ok(state.app_state.as_str().into()),
            "get_settling" => Ok(state.settling.into()),
            "get_paused" => Ok(state.paused.into()),
            "get_calibrated" => Ok(state.calibrated.into()),
            "get_calibration_data" => {
                let data = &state.calibration;
                let mut members = vec![("calibrated".to_string(), state.calibrated.into())];
                if state.calibrated {
                    let parity = |c: char| Json::String(c.to_string());
                    members.extend(
                        [
                            ("xAngle", data.x_angle.into()),
                            ("xRate", data.x_rate.into()),
                            ("xParity", parity(data.x_parity)),
                            ("yAngle", data.y_angle.into()),
                            ("yRate", data.y_rate.into()),
                            ("yParity", parity(data.y_parity)),
                        ]
                        .map(|(k, v)| (k.to_string(), v)),
                    );
                }
                Ok(Json::Object(members))
            }
            "guide" => self.guide(params).map(|()| done),
            "dither" => self.dither(params).map(|()| done),
            "stop_capture" => {
                self.stop_requested = !self.ignore_stop;
                Ok(done)
            }
            _ => Err((-32601, "Method not found".to_string())),
        }
    }

    /// Only the object form of `params` is read.
    fn check_settle(params: &Json) -> Result<(), Refusal> {
        let settle = params.get("settle");
        let complete = ["pixels", "time", "timeout"]
            .iter()
            .all(|m| settle.and_then(|s| s.get(m)?.as_f64()).is_some());
        if complete {
            Ok(())
        } else {
            Err(invalid_params("invalid settle params"))
        }
    }

    fn busy(&self) -> bool {
        !self.steps.is_empty()
            || self.state.settling
            || self.state.app_state == app_state::CALIBRATING
    }

    fn guide(&mut self, params: &Json) -> Result<(), Refusal> {
        Self::check_settle(params)?;
        if !self.state.connected {
            return Err(refuse("all equipment must be connected first"));
        }
        if self.busy() {
            return Err(refuse("another guide or dither operation is in progress"));
        }
        let from = self.state.app_state.as_str();
        let modeled = [
            app_state::STOPPED,
            app_state::SELECTED,
            app_state::LOOPING,
            app_state::GUIDING,
        ];
        if self.state.paused || !modeled.contains(&from) {
            return Err(refuse("the fake does not model guide from this state"));
        }
        let guiding = from == app_state::GUIDING;
        if params.get("recalibrate").and_then(Json::as_bool) == Some(true) {
            self.state.calibrated = false;
        }
        if !self.state.calibrated {
            self.state.app_state = app_state::CALIBRATING.to_string();
            self.emit("StartCalibration", &[("Mount", MOUNT_NAME.into())]);
            if let Some(reason) = self.calibration_failure.take() {
                self.steps.push_back(Step::CalibrationFailed(reason));
            } else if !self.calibration_hangs {
                self.steps.push_back(Step::Calibrated);
            }
        } else {
            if !guiding {
                self.start_guiding();
            }
            self.steps.push_back(Step::SettleBegin);
        }
        Ok(())
    }

    /// Whether what is queued cannot end however many frames pass.
    fn held_up(&self) -> bool {
        let star_gone = self.star_lost && self.star_back_in.is_none();
        self.state.paused || (self.state.settling && star_gone && self.settle_failure.is_none())
    }

    fn start_guiding(&mut self) {
        self.state.app_state = app_state::GUIDING.to_string();
        self.state.star.get_or_insert((640.0, 480.0));
        self.state.lock_position = self.state.star;
        self.emit("StartGuiding", &[]);
    }

    fn dither(&mut self, params: &Json) -> Result<(), Refusal> {
        let amount = params
            .get("amount")
            .and_then(Json::as_f64)
            .ok_or_else(|| invalid_params("expected amount"))?;
        Self::check_settle(params)?;
        if self.busy() {
            return Err(refuse("another guide or dither operation is in progress"));
        }
        if self.state.app_state != app_state::GUIDING {
            return Err(refuse("cannot dither if not guiding"));
        }
        let ra_only = params.get("raOnly").and_then(Json::as_bool) == Some(true);
        let bound = amount.abs() * self.state.dither_scale;
        // Spread over [-bound, bound], and the same in every run.
        let mut offset = || {
            self.random += 1;
            let unit = (self.random as f64 * 0.618_033_988_749_895).fract();
            bound * (2.0 * unit - 1.0)
        };
        let (dx, dy) = (offset(), offset());
        self.dithers.push(Dither {
            amount,
            ra_only,
            dx,
            dy,
        });
        self.emit("GuidingDithered", &[("dx", dx.into()), ("dy", dy.into())]);
        self.steps.push_back(Step::SettleBegin);
        Ok(())
    }

    /// Ends a settle under way, if there is one, as failed with `error`.
    fn abort(&mut self, error: &str) {
        self.steps.clear();
        if self.state.settling {
            self.settle_done(Some(error.to_string()));
        }
    }

    fn settle_done(&mut self, error: Option<String>) {
        self.state.settling = false;
        let mut members = vec![("Status", u32::from(error.is_some()).into())];
        if let Some(error) = &error {
            members.push(("Error", error.as_str().into()));
        }
        members.push(("TotalFrames", self.total.into()));
        members.push(("DroppedFrames", self.dropped.into()));
        self.emit("SettleDone", &members);
    }

    fn stop(&mut self) {
        self.abort("Image capture stopped");
        let was = std::mem::replace(&mut self.state.app_state, app_state::STOPPED.to_string());
        self.state.paused = false;
        let guiding = [app_state::GUIDING, app_state::LOST_LOCK, app_state::PAUSED];
        if guiding.contains(&was.as_str()) {
            self.emit("GuidingStopped", &[]);
        }
        if was != app_state::STOPPED {
            self.emit("LoopingExposuresStopped", &[]);
        }
    }

    /// One frame of the guide camera.
    fn advance(&mut self) {
        if std::mem::take(&mut self.stop_requested) {
            self.stop();
            return;
        }
        let state = self.state.app_state.as_str();
        let guiding = state == app_state::GUIDING || state == app_state::LOST_LOCK;
        if guiding {
            self.camera_frame();
        }
        // A pause holds whatever is queued.
        if self.state.paused {
            return;
        }
        let Some(step) = self.steps.pop_front() else {
            return;
        };
        match step {
            Step::Calibrated => {
                self.state.calibrated = true;
                self.emit("CalibrationComplete", &[("Mount", MOUNT_NAME.into())]);
                self.start_guiding();
                self.steps.push_back(Step::SettleBegin);
            }
            Step::CalibrationFailed(reason) => {
                self.state.app_state = app_state::LOOPING.to_string();
                self.emit("CalibrationFailed", &[("Reason", reason.as_str().into())]);
            }
            Step::SettleBegin => {
                self.state.settling = true;
                self.total = 0;
                self.dropped = 0;
                self.emit("SettleBegin", &[]);
                self.steps.push_back(Step::Settling(0));
            }
            Step::Settling(held) => self.settle_frame(held),
        }
    }

    fn settle_frame(&mut self, held: u32) {
        self.total += 1;
        self.dropped += u32::from(self.star_lost);
        // A lost star is out of range, so the count starts again.
        let held = if self.star_lost { 0 } else { held + 1 };
        self.emit(
            "Settling",
            &[
                ("Distance", 0.5.into()),
                ("Time", f64::from(held.saturating_sub(1)).into()),
                ("SettleTime", f64::from(SETTLE_FRAMES).into()),
                ("StarLocked", (!self.star_lost).into()),
            ],
        );
        // A scripted failure does not wait for the star.
        let failing = self.settle_failure.is_some() && self.total >= SETTLE_FRAMES;
        if held < SETTLE_FRAMES && !failing {
            self.steps.push_back(Step::Settling(held));
        } else if !std::mem::take(&mut self.no_settle_done) {
            let failure = self.settle_failure.take();
            self.settle_done(failure);
        }
    }

    /// What a frame taken while guiding reports.
    fn camera_frame(&mut self) {
        self.frame += 1;
        if let Some(left) = self.star_back_in {
            if left == 0 {
                self.star_lost = false;
                self.star_back_in = None;
            } else {
                self.star_back_in = Some(left - 1);
            }
        }
        let frame = [
            ("Frame", self.frame.into()),
            (
                "Time",
                (f64::from(self.frame) * self.frame_time.as_secs_f64()).into(),
            ),
        ];
        if self.star_lost {
            self.state.app_state = app_state::LOST_LOCK.to_string();
            let mut members = frame.to_vec();
            members.extend([
                ("StarMass", 0.into()),
                ("SNR", 0.0.into()),
                ("HFD", 0.0.into()),
                ("AvgDist", 0.5.into()),
                ("ErrorCode", 2.into()),
                ("Status", "Star lost - low SNR".into()),
            ]);
            self.emit("StarLost", &members);
        } else {
            self.state.app_state = app_state::GUIDING.to_string();
            let mut members = frame.to_vec();
            members.extend([
                ("Mount", MOUNT_NAME.into()),
                ("dx", 0.25.into()),
                ("dy", (-0.25).into()),
                ("RADistanceRaw", 0.25.into()),
                ("DECDistanceRaw", (-0.25).into()),
                ("RADistanceGuide", 0.0.into()),
                ("DECDistanceGuide", 0.0.into()),
                ("StarMass", 50000.into()),
                ("SNR", 30.0.into()),
                ("HFD", 3.0.into()),
                ("AvgDist", 0.5.into()),
            ]);
            self.emit("GuideStep", &members);
        }
    }

    fn disconnect(&mut self, id: u64) {
        self.connections.retain(|c| {
            if c.id == id {
                c.close();
            }
            c.id != id
        });
    }

    fn disconnect_all(&mut self) {
        for connection in self.connections.drain(..) {
            connection.close();
        }
    }
}

fn write(connection: &Connection, mut bytes: Vec<u8>, damage: Option<&Damage>) {
    match damage {
        Some(Damage::Truncate(keep)) => {
            bytes.truncate(*keep);
            connection.send(Outgoing::Bytes(bytes));
        }
        Some(Damage::Split(pause)) => {
            let rest = bytes.split_off(bytes.len() / 2);
            connection.send(Outgoing::Bytes(bytes));
            connection.send(Outgoing::Pause(*pause));
            connection.send(Outgoing::Bytes(rest));
        }
        None => connection.send(Outgoing::Bytes(bytes)),
    }
}

struct Shared {
    inner: Mutex<Inner>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub struct FakePhd2Server {
    shared: Arc<Shared>,
    address: SocketAddr,
    /// `None` while the server is absent.
    accepting: Option<(JoinHandle<()>, Arc<Mutex<bool>>)>,
    camera: Option<JoinHandle<()>>,
}

impl FakePhd2Server {
    /// Listens on a free loopback port, in the state of
    /// [`PhdState::default`].
    pub fn start() -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let address = listener.local_addr()?;
        let shared = Arc::new(Shared {
            inner: Mutex::new(Inner {
                state: PhdState::default(),
                connections: Vec::new(),
                stall_new: false,
                accepted: 0,
                received: Vec::new(),
                malformed: Vec::new(),
                dithers: Vec::new(),
                steps: VecDeque::new(),
                stop_requested: false,
                frame_time: FRAME_TIME,
                frame: 0,
                dropped: 0,
                total: 0,
                star_lost: false,
                star_back_in: None,
                calibration_hangs: false,
                calibration_failure: None,
                settle_failure: None,
                no_settle_done: false,
                events_first: false,
                ignore_stop: false,
                errors: Vec::new(),
                drops: Vec::new(),
                damage: None,
                preceded: None,
                random: 0,
                stopping: false,
            }),
            changed: Condvar::new(),
        });
        let taking = Arc::clone(&shared);
        let camera = thread::spawn(move || run_camera(&taking));
        let accepting = Some(listen(listener, &shared));
        Ok(Self {
            shared,
            address,
            accepting,
            camera: Some(camera),
        })
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }

    pub fn port(&self) -> u16 {
        self.address.port()
    }

    /// How many connections are open.
    pub fn connections(&self) -> usize {
        self.shared.lock().connections.len()
    }

    /// How many connections have been accepted since the start.
    pub fn accepted(&self) -> u64 {
        self.shared.lock().accepted
    }

    /// Every request from every connection, in the order it was read, those
    /// the fake did not run included.
    pub fn received(&self) -> Vec<Request> {
        self.shared.lock().received.clone()
    }

    /// Forgets the requests read so far, so that a test counts only those
    /// that follow its setup.
    pub fn forget_received(&self) {
        self.shared.lock().received.clear();
    }

    /// Lines the fake could not take as requests, by connection, with why.
    pub fn malformed(&self) -> Vec<(u64, &'static str)> {
        self.shared.lock().malformed.clone()
    }

    pub fn dithers(&self) -> Vec<Dither> {
        self.shared.lock().dithers.clone()
    }

    /// Waits until `done` accepts the requests received; false on timeout.
    pub fn wait_for(&self, timeout: Duration, done: impl Fn(&[Request]) -> bool) -> bool {
        let (_inner, result) = self
            .shared
            .changed
            .wait_timeout_while(self.shared.lock(), timeout, |i| !done(&i.received))
            .unwrap_or_else(PoisonError::into_inner);
        !result.timed_out()
    }

    pub fn state(&self) -> PhdState {
        self.shared.lock().state.clone()
    }

    /// Changes what the fake reports, sending no event.
    pub fn change(&self, change: impl FnOnce(&mut PhdState)) {
        change(&mut self.shared.lock().state);
    }

    /// The time from one guide frame to the next, counted from the last one.
    pub fn set_frame_time(&self, time: Duration) {
        self.shared.lock().frame_time = time;
        self.shared.changed.notify_all();
    }

    /// Sends any event, known or not, to every client.
    pub fn send_event(&self, name: &str, members: &[(&str, Json)]) {
        self.shared.lock().emit(name, members);
    }

    /// An `Alert`; `kind` is `info`, `question`, `warning` or `error`.
    pub fn alert(&self, message: &str, kind: &str) {
        self.send_event("Alert", &[("Msg", message.into()), ("Type", kind.into())]);
    }

    /// Fault: guiding pauses, as when the operator pauses it in PHD2. A
    /// calibration or settle under way makes no progress until a stop or
    /// another fault ends the pause.
    pub fn pause(&self) {
        let mut inner = self.shared.lock();
        inner.state.app_state = app_state::PAUSED.to_string();
        inner.state.paused = true;
        inner.emit("Paused", &[]);
    }

    /// Fault: the star is lost for the next `frames` guide frames, or for
    /// good with `None`. Guiding does not stop.
    pub fn lose_star(&self, frames: Option<u32>) {
        let mut inner = self.shared.lock();
        inner.star_lost = true;
        inner.star_back_in = frames;
    }

    /// Fault: the lock position is invalidated.
    pub fn lose_lock_position(&self) {
        let mut inner = self.shared.lock();
        inner.abort("Stopped capturing");
        inner.state.paused = false;
        inner.state.app_state = app_state::LOOPING.to_string();
        inner.state.lock_position = None;
        inner.emit("LockPositionLost", &[]);
    }

    /// Fault: guiding stops with no request, and capture goes on.
    pub fn stop_guiding(&self) {
        let mut inner = self.shared.lock();
        inner.abort("Stopped capturing");
        inner.state.paused = false;
        inner.state.app_state = app_state::LOOPING.to_string();
        inner.emit("GuidingStopped", &[]);
    }

    /// Fault: guiding stops with no request, and nothing else is sent: a
    /// settle under way is not ended, so no `SettleDone` follows, failed or
    /// not. Whether a real PHD2 does this is not known.
    pub fn stop_guiding_alone(&self) {
        let mut inner = self.shared.lock();
        inner.steps.clear();
        inner.state.paused = false;
        inner.state.app_state = app_state::LOOPING.to_string();
        inner.emit("GuidingStopped", &[]);
    }

    /// Fault: capture ends with no request, as after a camera error.
    pub fn fail_camera(&self) {
        let mut inner = self.shared.lock();
        inner.abort("Error reported capturing image");
        inner.state.paused = false;
        inner.state.app_state = app_state::STOPPED.to_string();
        inner.emit("LoopingExposuresStopped", &[]);
    }

    /// Fault: from now on a calibration starts and never ends.
    pub fn hang_calibration(&self) {
        self.shared.lock().calibration_hangs = true;
    }

    /// Fault: the next calibration ends in `CalibrationFailed`, with nothing
    /// after it.
    pub fn fail_next_calibration(&self, reason: &str) {
        self.shared.lock().calibration_failure = Some(reason.to_string());
    }

    /// Fault: the next settle ends as failed with `error`. Guiding goes on.
    pub fn fail_next_settle(&self, error: &str) {
        self.shared.lock().settle_failure = Some(error.to_string());
    }

    /// Fault: the next settle never sends `SettleDone`, and stays settling.
    pub fn withhold_settle_done(&self) {
        self.shared.lock().no_settle_done = true;
    }

    /// From now on everything a `guide` or `dither` brings is sent before its
    /// reply, `SettleDone` included.
    pub fn events_before_reply(&self) {
        self.shared.lock().events_first = true;
    }

    /// Fault: from now on `stop_capture` is answered and changes nothing.
    pub fn ignore_stop_capture(&self) {
        self.shared.lock().ignore_stop = true;
    }

    /// Fault: the next request of `method` is answered with an error carrying
    /// `message`, and is not carried out.
    pub fn fail_next(&self, method: &str, message: &str) {
        let mut inner = self.shared.lock();
        inner.errors.push((method.to_string(), message.to_string()));
    }

    /// Fault: the connection that next requests `method` is closed with no
    /// reply. `carried_out` is what the client cannot learn.
    pub fn drop_before_reply(&self, method: &str, carried_out: bool) {
        let mut inner = self.shared.lock();
        inner.drops.push((method.to_string(), carried_out));
    }

    /// Fault: the next line, an event or a reply, stops after `keep` bytes,
    /// and what follows runs on from there, as after PHD2's short write.
    pub fn truncate_next_line(&self, keep: usize) {
        self.shared.lock().damage = Some(Damage::Truncate(keep));
    }

    /// Fault: the next line arrives in two halves, `pause` apart.
    pub fn split_next_line(&self, pause: Duration) {
        self.shared.lock().damage = Some(Damage::Split(pause));
    }

    /// Fault: the next request of `method` is answered after `events`, sent to
    /// every client, and then `pause`, in which its connection gets nothing.
    pub fn before_reply(&self, method: &str, events: &[&str], pause: Duration) {
        let events = events.iter().map(|e| e.to_string()).collect();
        self.shared.lock().preceded = Some((method.to_string(), events, pause));
    }

    /// Fault: every open connection stays open and is sent nothing more, and
    /// its requests are not run. New ones are answered.
    pub fn stall_connections(&self) {
        for connection in &mut self.shared.lock().connections {
            connection.stalled = true;
        }
    }

    /// Fault: while `on`, a new connection is accepted, sent nothing and has
    /// none of its requests run. Turning it off leaves those stalled.
    pub fn stall_new_connections(&self, on: bool) {
        self.shared.lock().stall_new = on;
    }

    /// Fault: closes every connection. New ones are still accepted.
    pub fn drop_connections(&self) {
        self.shared.lock().disconnect_all();
    }

    /// Fault: the server is gone. Connections close and new ones are refused.
    /// What was under way is forgotten; the state stays until changed.
    pub fn go_away(&mut self) {
        if let Some((thread, stop)) = self.accepting.take() {
            *stop.lock().unwrap_or_else(PoisonError::into_inner) = true;
            // Wakes the accept loop. If this fails, leave the thread behind
            // rather than wait for ever.
            if TcpStream::connect(self.address).is_ok() {
                let _ = thread.join();
            }
        }
        let mut inner = self.shared.lock();
        inner.disconnect_all();
        inner.steps.clear();
        inner.stop_requested = false;
        inner.state.settling = false;
    }

    /// The server is back on the same port.
    pub fn come_back(&mut self) -> io::Result<()> {
        if self.accepting.is_none() {
            let listener = TcpListener::bind(self.address)?;
            self.accepting = Some(listen(listener, &self.shared));
        }
        Ok(())
    }
}

impl Drop for FakePhd2Server {
    fn drop(&mut self) {
        self.go_away();
        self.shared.lock().stopping = true;
        self.shared.changed.notify_all();
        if let Some(thread) = self.camera.take() {
            let _ = thread.join();
        }
    }
}

fn run_camera(shared: &Shared) {
    let mut inner = shared.lock();
    let mut last = Instant::now();
    while !inner.stopping {
        let now = Instant::now();
        if now >= last + inner.frame_time {
            inner.advance();
            last = now;
        }
        // Requests wake this too; the frame stays due when it was.
        let due = last + inner.frame_time;
        inner = shared
            .changed
            .wait_timeout(inner, due.saturating_duration_since(now))
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
}

fn listen(listener: TcpListener, shared: &Arc<Shared>) -> (JoinHandle<()>, Arc<Mutex<bool>>) {
    let stop = Arc::new(Mutex::new(false));
    let (shared, stopped) = (Arc::clone(shared), Arc::clone(&stop));
    let thread = thread::spawn(move || {
        for stream in listener.incoming() {
            if *stopped.lock().unwrap_or_else(PoisonError::into_inner) {
                return;
            }
            if let Ok(stream) = stream {
                accept(stream, &shared);
            }
        }
    });
    (thread, stop)
}

fn accept(stream: TcpStream, shared: &Arc<Shared>) {
    let (Ok(reading), Ok(mut writing)) = (stream.try_clone(), stream.try_clone()) else {
        return;
    };
    // So that the halves of a split line leave when they are written.
    let _ = stream.set_nodelay(true);
    let (queue, queued) = mpsc::channel();
    thread::spawn(move || {
        for outgoing in queued {
            match outgoing {
                Outgoing::Bytes(bytes) => {
                    if writing.write_all(&bytes).is_err() {
                        break;
                    }
                }
                Outgoing::Pause(time) => thread::sleep(time),
                Outgoing::Close => break,
            }
        }
        let _ = writing.shutdown(Shutdown::Both);
    });
    let mut inner = shared.lock();
    inner.accepted += 1;
    let id = inner.accepted;
    let connection = Connection {
        id,
        stream,
        queue,
        stalled: inner.stall_new,
    };
    for bytes in inner.catch_up() {
        connection.send(Outgoing::Bytes(bytes));
    }
    inner.connections.push(connection);
    drop(inner);
    let shared = Arc::clone(shared);
    thread::spawn(move || read(id, reading, &shared));
}

fn read(id: u64, mut stream: TcpStream, shared: &Shared) {
    let mut buffer = Vec::new();
    let mut chunk = [0; 512];
    'connection: while let Ok(n @ 1..) = stream.read(&mut chunk) {
        buffer.extend_from_slice(&chunk[..n]);
        loop {
            let end = buffer.iter().position(|b| *b == b'\n');
            if end.map_or(buffer.len() >= MAX_LINE, |end| end >= MAX_LINE) {
                shared.lock().malformed.push((id, "a line too long"));
                break 'connection;
            }
            let Some(end) = end else { break };
            let bytes: Vec<u8> = buffer.drain(..=end).collect();
            take_line(id, &bytes, shared);
            shared.changed.notify_all();
        }
    }
    shared.lock().disconnect(id);
}

fn take_line(id: u64, bytes: &[u8], shared: &Shared) {
    let mut inner = shared.lock();
    // A dropped connection commands nothing more, but what it had sent is
    // still recorded.
    let open = inner.connections.iter().any(|c| c.id == id);
    let ended = bytes.strip_suffix(b"\r\n");
    let text = ended.unwrap_or_else(|| bytes.trim_ascii_end());
    if ended.is_none() {
        inner.malformed.push((id, "a line not ending in CR LF"));
    }
    let value = std::str::from_utf8(text).ok().and_then(Json::parse);
    let Some(value) = value else {
        inner.malformed.push((id, "not JSON"));
        inner.reply(id, Json::Null, Err((-32700, "Parse error".to_string())));
        return;
    };
    let Some(method) = value.get("method").and_then(Json::as_str) else {
        inner.malformed.push((id, "no method"));
        let rpc_id = value.get("id").cloned().unwrap_or(Json::Null);
        inner.reply(id, rpc_id, Err((-32600, "Invalid Request".to_string())));
        return;
    };
    let request = Request {
        connection: id,
        id: value.get("id").cloned(),
        method: method.to_string(),
        params: value.get("params").cloned().unwrap_or(Json::Null),
    };
    // Recorded before it is acted on.
    inner.received.push(request.clone());
    if open && ended.is_some() {
        inner.handle(id, &request);
    }
}
