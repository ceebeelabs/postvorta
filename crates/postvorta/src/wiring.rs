//! Puts the parts of the capture path together: the session on disk, the
//! devices on the INDI server and the core's [`Capture`]. Nothing on the
//! command line or the network reaches it yet.
//!
//! Opening a session and its journal blocks, so it runs on a thread that may
//! block (ADR 0030).

use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use postvorta_astro::Utc;
use postvorta_core::{Aside, Capture, History, goto};
use postvorta_indi::{
    CameraDeadlines, Client, ConnectError, DeviceHandle, IndiCamera, IndiFilterWheel,
    IndiMountControl, IndiMountStatus, MountDeadlines, RoleStop, WheelDeadlines,
};
use postvorta_model::{Camera, J2000, OfDate, PierSide, SessionId};
use postvorta_motion::{
    Alert, Clock, Deadlines as GateDeadlines, Executed, Limits, MotionGate, Plan, PlanRefusal,
    Prediction, Proposal, Refusal,
};
use postvorta_store::DataLock;
use postvorta_store::commit::{Frames, Unclaimed};
use postvorta_store::fs::FileSystem;
use postvorta_store::journal::{Entry, Environment, Journal, RecordedStep, Repair, SessionStart};
use postvorta_store::reconcile::{Report, Resolution, ResolveError, reconcile, resolve};

use crate::config::{Config, Device, Meridian};

/// Tokio's blocking threads.
pub struct BlockingThreads;

impl Aside for BlockingThreads {
    fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> impl Future<Output = Option<T>> + Send {
        let task = tokio::task::spawn_blocking(work);
        async { task.await.ok() }
    }
}

/// A session that is open for capture.
pub struct Session {
    pub journal: Arc<Journal>,
    /// What its frames and its unclaimed images are committed through.
    frames: Arc<Frames>,
    /// Keeps the images that no exposure waits for. Keep a clone before the
    /// session is handed to [`capture`], and ask it for
    /// [`Unclaimed::take_notices`] to tell the operator what became of each.
    pub unclaimed: Unclaimed,
    history: History,
    /// A torn journal append that was repaired on opening; the operator is to
    /// be told.
    pub repaired: Option<Repair>,
    /// What reconcile found; `None` for a new session.
    pub report: Option<Report>,
}

/// Why there is no session to capture into.
#[derive(Debug)]
pub enum SessionError {
    /// The data lock, the journal or reconcile failed.
    Failed(String),
    /// Reconcile found something the operator must look at first.
    Stopped {
        report: Box<Report>,
        repaired: Option<Repair>,
    },
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Failed(why) => f.write_str(why),
            Self::Stopped { report, repaired } => {
                f.write_str("the session stops for the operator")?;
                for problem in &report.problems {
                    write!(f, "; {problem}")?;
                }
                for (step, command) in unresolved(report) {
                    write!(
                        f,
                        "; the outcome of step {step} ({command:?}) is unknown: it was asked \
                         and no outcome was recorded, so {}",
                        what_is_not_known(command)
                    )?;
                }
                if let Some(repair) = repaired {
                    write!(
                        f,
                        "; an unfinished journal record was moved to {}",
                        repair.copy.display()
                    )?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for SessionError {}

/// The unknown steps that must not be repeated without the operator's
/// confirmation: all but exposures (ADR 0008).
fn unresolved(report: &Report) -> impl Iterator<Item = &(u64, RecordedStep)> {
    report
        .unknown_steps
        .iter()
        .filter(|(_, command)| !matches!(command, RecordedStep::Exposure { .. }))
}

/// What the journal cannot say about a step that has no outcome.
fn what_is_not_known(command: &RecordedStep) -> &'static str {
    match command {
        RecordedStep::Filter { .. } => {
            "whether the wheel moved, and which slot it is at, is not known"
        }
        _ => "what the device did is not known",
    }
}

fn keeper(frames: &Arc<Frames>) -> Result<Unclaimed, SessionError> {
    frames
        .unclaimed(env!("CARGO_PKG_VERSION"))
        .map_err(|error| SessionError::Failed(format!("the version cannot be written: {error}")))
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, SessionError> + Send + 'static,
) -> Result<T, SessionError> {
    let done = BlockingThreads.run(work).await;
    done.unwrap_or_else(|| Err(SessionError::Failed("opening the session failed".into())))
}

fn failed(error: impl fmt::Display) -> SessionError {
    SessionError::Failed(error.to_string())
}

/// A new session under `data_root`, after the start-up probe.
pub async fn new_session(
    data_root: PathBuf,
    id: SessionId,
    run: String,
    start: SessionStart,
    environment: Environment,
    files: Box<dyn FileSystem>,
) -> Result<Session, SessionError> {
    blocking(move || {
        let history = History::new(start.frames.iter().copied());
        let lock = DataLock::acquire(&data_root).map_err(failed)?;
        let journal = Journal::create(lock, environment, id, run, start).map_err(failed)?;
        let journal = Arc::new(journal);
        let frames = Frames::new(journal.clone(), files);
        Ok(Session {
            unclaimed: keeper(&frames)?,
            frames,
            journal,
            history,
            repaired: None,
            report: None,
        })
    })
    .await
}

/// An existing session, reconciled. It stops if reconcile says so, or if a
/// step other than an exposure has an unknown outcome that the operator has
/// not resolved. It sends no device command.
pub async fn open_session(
    data_root: PathBuf,
    id: SessionId,
    run: String,
    environment: Environment,
    files: Box<dyn FileSystem>,
) -> Result<Session, SessionError> {
    blocking(move || {
        let lock = DataLock::acquire(&data_root).map_err(failed)?;
        let opened = Journal::open(lock, environment, id, run).map_err(failed)?;
        let planned: Vec<_> = opened
            .records
            .iter()
            .filter_map(|record| match &record.entry {
                Entry::SessionStarted { frames, .. } => Some(frames.clone()),
                _ => None,
            })
            .flatten()
            .collect();
        let repaired = opened.repaired.clone();
        let (journal, report) = reconcile(opened, files.as_ref()).map_err(failed)?;
        if report.must_stop() || unresolved(&report).next().is_some() {
            return Err(SessionError::Stopped {
                report: Box::new(report),
                repaired,
            });
        }
        let journal = Arc::new(journal);
        let frames = Frames::new(journal.clone(), files);
        Ok(Session {
            unclaimed: keeper(&frames)?,
            frames,
            journal,
            history: History::resumed(planned, &report.frames),
            repaired,
            report: Some(report),
        })
    })
    .await
}

/// The operator's decision on one unknown step of an existing session: it is
/// treated as not done (a filter move is not assumed; the wheel is read again
/// before the next capture). Opens and reconciles the session, records the
/// decision and closes it again; open the session afterwards. A step other
/// than a filter move or an exposure needs the device's state, read now and
/// shown to the operator, in the resolution. It does not make the mount known. It reaches no
/// device, so it moves nothing. Returns what reconcile found, without the
/// resolved step.
pub async fn resolve_step(
    data_root: PathBuf,
    id: SessionId,
    run: String,
    environment: Environment,
    files: Box<dyn FileSystem>,
    resolution: Resolution,
) -> Result<Report, ResolutionError> {
    let done = BlockingThreads
        .run(move || {
            let lock = DataLock::acquire(&data_root)
                .map_err(|e| ResolutionError::Failed(e.to_string()))?;
            let opened = Journal::open(lock, environment, id, run)
                .map_err(|e| ResolutionError::Failed(e.to_string()))?;
            let (journal, mut report) = reconcile(opened, files.as_ref())
                .map_err(|e| ResolutionError::Failed(e.to_string()))?;
            resolve(&journal, &mut report, resolution).map_err(ResolutionError::Refused)?;
            Ok(report)
        })
        .await;
    done.unwrap_or_else(|| Err(ResolutionError::Failed("resolving the step failed".into())))
}

/// Why a step was not resolved. Nothing was recorded for `Refused` unless it
/// is a journal error.
#[derive(Debug)]
pub enum ResolutionError {
    Failed(String),
    Refused(ResolveError),
}

impl fmt::Display for ResolutionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Failed(why) => f.write_str(why),
            Self::Refused(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for ResolutionError {}

/// How long the devices may take. Nothing here has a default: no figure is
/// measured on hardware.
#[derive(Clone, Copy, Debug)]
pub struct Deadlines {
    pub camera: CameraDeadlines,
    pub wheel: WheelDeadlines,
}

/// The camera and the filter wheel, past their role checks.
pub struct Devices {
    /// The reading side of the control connection, for what shows status. It
    /// cannot send a command.
    pub client: Client,
    camera: IndiCamera,
    wheel: IndiFilterWheel,
    /// What the role checks want the operator told.
    pub warnings: Vec<String>,
}

/// Why there are no devices to capture with. Nothing more is sent to either.
#[derive(Debug)]
pub enum DeviceError {
    /// The configuration assigns no device to this role.
    NotAssigned(&'static str),
    /// Both roles name one device.
    SameDevice,
    Server(ConnectError),
    Role(RoleStop),
}

impl fmt::Display for DeviceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAssigned(role) => write!(f, "no {role} is configured"),
            Self::SameDevice => f.write_str("the camera and the filter wheel name one device"),
            Self::Server(error) => error.fmt(f),
            Self::Role(stop) => stop.fmt(f),
        }
    }
}

impl std::error::Error for DeviceError {}

/// Connects to the INDI server and checks the camera's role, then the filter
/// wheel's (ADR 0004). It claims no other device.
pub async fn connect_devices(
    config: &Config,
    deadlines: Deadlines,
    session: &Session,
) -> Result<Devices, DeviceError> {
    let journal = &*session.journal;
    let assigned = |role: &'static str, device: &Option<Device>| {
        device.clone().ok_or(DeviceError::NotAssigned(role))
    };
    let camera_role = assigned("camera", &config.camera)?;
    let wheel_role = assigned("filter wheel", &config.filter_wheel)?;

    let (client, mut claims) = Client::new(config.indi_address);
    client
        .connect(deadlines.camera.connect)
        .await
        .map_err(DeviceError::Server)?;
    let camera = claims
        .take(&camera_role.device)
        .ok_or(DeviceError::SameDevice)?;
    let wheel = claims
        .take(&wheel_role.device)
        .ok_or(DeviceError::SameDevice)?;
    let camera = IndiCamera::new(camera, deadlines.camera);
    let wheel = IndiFilterWheel::new(wheel, deadlines.wheel);
    camera.keep_unclaimed(Arc::new(session.unclaimed.clone()));

    let checked = camera
        .verify(camera_role.serial.as_ref(), None, journal)
        .await
        .map_err(DeviceError::Role)?;
    let mut warnings: Vec<String> = checked.warning.into_iter().collect();
    let checked = wheel
        .verify(wheel_role.serial.as_ref(), None, journal)
        .await
        .map_err(DeviceError::Role)?;
    warnings.extend(checked.warning);
    Ok(Devices {
        client,
        camera,
        wheel,
        warnings,
    })
}

/// The core's capture path, wired.
pub fn capture(
    session: Session,
    devices: Devices,
) -> Capture<IndiCamera, IndiFilterWheel, BlockingThreads> {
    Capture::new(
        session.journal,
        session.frames,
        session.history,
        devices.camera,
        devices.wheel,
        BlockingThreads,
    )
}

/// The monotonic clock of the operating system.
pub struct MonotonicClock;

impl Clock for MonotonicClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// The only holder of the mount's commands (ADR 0029).
pub type MountGate = MotionGate<IndiMountControl, Arc<Journal>, IndiMountStatus, MonotonicClock>;

/// The motion gate for the mount, with the mount's send handle moved into it.
/// The mount is unknown until the operator confirms it. Nothing is sent.
///
/// `handle` is the mount's one send handle, from the claims of the client
/// that `client` reads.
///
/// The client reads a property busy until the deadline of the command sent to
/// it, so the reports cannot show that a tracking command worked before then.
/// The gate therefore gives each command `settle` more than the adapter
/// waits for its answer, to be read from the reports. A go-to is two
/// messages, and the second waits `deadlines.slew` more for the slew. There is no default for
/// any of them: no figure is measured on hardware.
pub fn mount_gate(
    client: Client,
    handle: DeviceHandle,
    journal: Arc<Journal>,
    deadlines: MountDeadlines,
    settle: Duration,
    limits: Limits,
) -> MountGate {
    let device = handle.device().to_owned();
    let gate_deadlines = GateDeadlines {
        tracking: deadlines.tracking + settle,
        stop: deadlines.abort + settle,
        goto: deadlines.goto * 2 + deadlines.slew + settle,
    };
    MotionGate::new(
        IndiMountControl::new(handle, deadlines),
        journal,
        IndiMountStatus::new(client, &device),
        MonotonicClock,
        limits,
        gate_deadlines,
    )
}

/// Passes every change of the mount's reports to the gate, and looks again at
/// least every `every`, so that a deadline that passes is noticed without a
/// change. It sends nothing and waits for nothing but the next change.
pub fn keep_current(
    gate: Arc<MountGate>,
    client: &Client,
    every: Duration,
) -> tokio::task::JoinHandle<()> {
    keep(gate, client, every, None)
}

type Alerts = Box<dyn FnMut(Alert) + Send>;

fn keep(
    gate: Arc<MountGate>,
    client: &Client,
    every: Duration,
    cutoff: Option<(Plan, OfDate, Alerts)>,
) -> tokio::task::JoinHandle<()> {
    let mut changes = client.changes();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(every);
        let mut cutoff = cutoff.map(|(plan, target, alerts)| (gate.cutoff(plan, target), alerts));
        loop {
            tokio::select! {
                changed = changes.changed() => {
                    if changed.is_err() {
                        break;
                    }
                }
                _ = tick.tick() => {}
            }
            // A journal that cannot be written shows at the next command.
            let _ = gate.refresh().await;
            if let Some((run, alerts)) = &mut cutoff {
                for alert in run.tick().await {
                    alerts(alert);
                }
            }
        }
    })
}

/// The settings of the tracking cutoff from the configuration, checked
/// (ADR 0011): `H_max` and the lead have no default, so a configuration that
/// lacks either, or has an `H_min` that is not earlier than `H_max − L`, is
/// refused. The operator then approves `H_max` ([`Proposal::approve`]) at the
/// start of the session, and a sequence does not start without the
/// [`Plan`] that gives. The time the axes are held stopped is the state
/// machine's status timeout, which is longer than the longest guide pulse by
/// its own definition.
pub fn cutoff_proposal(meridian: &Meridian, limits: &Limits) -> Result<Proposal, PlanRefusal> {
    Proposal::new(
        meridian.h_min,
        meridian.h_max,
        meridian.cutoff_lead,
        limits.status_timeout,
    )
}

/// [`start_mount`] with the tracking cutoff of the approved `plan` for
/// `target`, the target that is to be flipped, run beside the gate's
/// refreshing: it works while the sequence is running, paused or finished,
/// and needs no client. `on_alert` is given each new alert, once; nothing
/// shows them yet. It has to run on a Tokio runtime.
#[allow(clippy::too_many_arguments)]
pub fn start_mount_with_cutoff(
    client: Client,
    handle: DeviceHandle,
    journal: Arc<Journal>,
    deadlines: MountDeadlines,
    settle: Duration,
    limits: Limits,
    every: Duration,
    plan: Plan,
    target: OfDate,
    on_alert: impl FnMut(Alert) + Send + 'static,
) -> RunningMount {
    let gate = Arc::new(mount_gate(
        client.clone(),
        handle,
        journal,
        deadlines,
        settle,
        limits,
    ));
    let keeper = keep(
        gate.clone(),
        &client,
        every,
        Some((plan, target, Box::new(on_alert))),
    );
    RunningMount { gate, keeper }
}

/// The mount's gate with the task that keeps it current, which stops when
/// this is dropped. The gate is not made without the task: a deadline that
/// passes is noticed only when the gate is given the reports again.
pub struct RunningMount {
    pub gate: Arc<MountGate>,
    keeper: tokio::task::JoinHandle<()>,
}

impl Drop for RunningMount {
    fn drop(&mut self) {
        self.keeper.abort();
    }
}

/// [`mount_gate`], started with [`keep_current`], which looks at least every
/// `every`. It has to run on a Tokio runtime. The mount is unknown until the
/// operator confirms it. Nothing is sent.
#[allow(clippy::too_many_arguments)]
pub fn start_mount(
    client: Client,
    handle: DeviceHandle,
    journal: Arc<Journal>,
    deadlines: MountDeadlines,
    settle: Duration,
    limits: Limits,
    every: Duration,
) -> RunningMount {
    let gate = Arc::new(mount_gate(
        client.clone(),
        handle,
        journal,
        deadlines,
        settle,
        limits,
    ));
    let keeper = keep_current(gate.clone(), &client, every);
    RunningMount { gate, keeper }
}

/// Why a go-to was not made.
#[derive(Debug)]
pub enum GoToError {
    /// The system clock does not give a UTC time, so the target cannot be
    /// converted. Nothing was sent.
    Clock(String),
    Refused(Refusal),
}

impl fmt::Display for GoToError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Clock(why) => write!(f, "the time is not known: {why}"),
            Self::Refused(refusal) => refusal.fmt(f),
        }
    }
}

impl std::error::Error for GoToError {}

/// The time of the system clock, which is the only clock the conversion of a
/// target reads (the astronomy crate reads none).
fn utc_now() -> Result<Utc, GoToError> {
    let since = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| GoToError::Clock(error.to_string()))?;
    let seconds = i64::try_from(since.as_secs()).map_err(|e| GoToError::Clock(e.to_string()))?;
    Utc::from_unix(seconds, since.subsec_nanos()).map_err(|e| GoToError::Clock(e.to_string()))
}

/// What a go-to to the J2000 `target` would do now, to show the operator.
pub fn predict_go_to(gate: &MountGate, target: J2000) -> Result<Prediction, GoToError> {
    let at = utc_now()?;
    goto::predict(gate, target, at).map_err(GoToError::Refused)
}

/// A go-to to the J2000 `target`, converted to the epoch of date at the time
/// of the system clock now and sent through the gate ([`goto::goto`]).
pub async fn go_to(
    gate: &MountGate,
    target: J2000,
    approved_side: Option<PierSide>,
    command_id: Option<&str>,
) -> Result<Executed, GoToError> {
    let at = utc_now()?;
    goto::goto(gate, target, at, approved_side, command_id)
        .await
        .map_err(GoToError::Refused)
}
