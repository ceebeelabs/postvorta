//! Puts the parts of the capture path together: the session on disk, the
//! devices on the INDI server and the core's [`Capture`], and the mount's gate
//! with PHD2 and the tracking cutoff, for the server's core task.
//!
//! Opening a session and its journal blocks, so it runs on a thread of its
//! own (ADR 0030, ADR 0093).

use std::fmt;
use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use postvorta_astap::Astap;
use postvorta_astro::Utc;
use postvorta_core::center::{Centering, Time};
use postvorta_core::sequence::Timer;
use postvorta_core::{Aside, Capture, History, NoWheel, goto};
use postvorta_indi::{
    CameraDeadlines, Client, ConnectError, DeviceHandle, IndiCamera, IndiFilterWheel,
    IndiMountControl, IndiMountStatus, MountDeadlines, RoleStop, WheelDeadlines,
};
use postvorta_model::{
    Camera, FilterWheel, FilterWheelReport, FrameId, IntentJournal, J2000, OfDate, Outcome,
    PierSide, SessionId,
};
use postvorta_motion::{
    Alert, Attachment, Clock, Deadlines as GateDeadlines, Executed, Guided, Limits, MotionGate,
    NoGuider, Plan, PlanRefusal, Prediction, Proposal, Refusal,
};
use postvorta_phd2::{
    Client as Phd2Client, Control as Phd2Control, Deadlines as Phd2Deadlines, Expected,
};
use postvorta_store::calibration::CalibrationFile;
use postvorta_store::commit::{Frames, Unclaimed};
use postvorta_store::fs::FileSystem;
use postvorta_store::journal::{
    Entry, Environment, Held, Journal, Record, RecordedStep, Repair, SessionStart,
};
use postvorta_store::reconcile::{
    Acceptance, Report, Resolution, ResolveError, accept, reconcile, resolve,
};
use tokio::runtime::Handle;
use tokio::sync::oneshot;

use crate::config::{Config, Device, Meridian, Solver as SolverConfig, StepDeadlines};
use crate::engine::DISK_LIMIT;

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
    pub journal: Held,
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
    /// The plan `session_started` recorded.
    pub plan: serde_json::Value,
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
        /// What `session_started` recorded.
        plan: serde_json::Value,
        frames: Vec<FrameId>,
    },
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Failed(why) => f.write_str(why),
            Self::Stopped {
                report, repaired, ..
            } => {
                f.write_str("the session stops for the operator")?;
                for problem in &report.problems {
                    write!(f, "; {problem}")?;
                }
                for (step, command) in unresolved(report) {
                    write!(
                        f,
                        "; the outcome of step {step} ({command}) is unknown: it was asked \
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
    let done = on_own_thread(work).await;
    done.unwrap_or_else(|| Err(SessionError::Failed("opening the session failed".into())))
}

/// Runs `work` on a thread of its own, inside this runtime. It is not one of
/// the runtime's blocking threads, which the runtime would wait for at its
/// end: a caller may stop waiting for a disk that hangs, and what `work` then
/// returns is dropped there (ADR 0093). `None` if it ended with nothing.
pub(crate) async fn on_own_thread<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let runtime = Handle::current();
    let (done, ended) = oneshot::channel();
    thread::Builder::new()
        .name("data".into())
        .spawn(move || {
            let _entered = runtime.enter();
            let _ = done.send(work());
        })
        .ok()?;
    ended.await.ok()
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
        let plan = start.plan.clone();
        let lock = files.lock(&data_root).map_err(failed)?;
        let journal = Journal::create(lock, environment, id, run, start).map_err(failed)?;
        let journal = Held::new(journal);
        let frames = Frames::new(journal.clone(), files);
        Ok(Session {
            unclaimed: keeper(&frames)?,
            frames,
            journal,
            history,
            repaired: None,
            report: None,
            plan,
        })
    })
    .await
}

/// An existing session, reconciled. It stops if reconcile says so, or if a
/// step other than an exposure has an unknown outcome that the operator has
/// not resolved. It sends no device command. `note` is given the journal once
/// it is reconciled, whether or not the session then stops.
pub async fn open_session(
    data_root: PathBuf,
    id: SessionId,
    run: String,
    environment: Environment,
    files: Box<dyn FileSystem>,
    note: impl FnOnce(&Journal) + Send + 'static,
) -> Result<Session, SessionError> {
    blocking(move || {
        let lock = files.lock(&data_root).map_err(failed)?;
        let opened = Journal::open(lock, environment, id, run).map_err(failed)?;
        let (plan, planned) = started(&opened.records)?;
        let repaired = opened.repaired.clone();
        let (journal, report) = reconcile(opened, files.as_ref()).map_err(failed)?;
        note(&journal);
        if report.must_stop() || unresolved(&report).next().is_some() {
            return Err(SessionError::Stopped {
                report: Box::new(report),
                repaired,
                plan,
                frames: planned,
            });
        }
        let journal = Held::new(journal);
        let frames = Frames::new(journal.clone(), files);
        Ok(Session {
            unclaimed: keeper(&frames)?,
            frames,
            journal,
            history: History::resumed(planned, &report.frames),
            repaired,
            report: Some(report),
            plan,
        })
    })
    .await
}

/// What `session_started` recorded: the plan and its frames.
fn started(records: &[Record]) -> Result<(serde_json::Value, Vec<FrameId>), SessionError> {
    records
        .iter()
        .find_map(|record| match &record.entry {
            Entry::SessionStarted { plan, frames } => Some((plan.clone(), frames.clone())),
            _ => None,
        })
        .ok_or_else(|| SessionError::Failed("the journal has no session_started".into()))
}

/// The operator accepts one finding of an existing session, as
/// [`resolve_step`] does for a step: reconcile, record, close. No file is
/// changed. Returns what reconcile found, without the accepted finding.
/// `note` is given the journal once the decision is recorded, and not where it
/// is refused.
pub async fn accept_finding(
    data_root: PathBuf,
    id: SessionId,
    run: String,
    environment: Environment,
    files: Box<dyn FileSystem>,
    acceptance: Acceptance,
    note: impl FnOnce(&Journal) + Send + 'static,
) -> Result<Report, String> {
    let done = on_own_thread(move || {
        let lock = files.lock(&data_root).map_err(|e| e.to_string())?;
        let opened =
            Journal::open(lock, environment, id, run).map_err(|error| error.to_string())?;
        let (journal, mut report) =
            reconcile(opened, files.as_ref()).map_err(|error| error.to_string())?;
        accept(&journal, &mut report, acceptance).map_err(|error| error.to_string())?;
        note(&journal);
        Ok(report)
    })
    .await;
    done.unwrap_or_else(|| Err("accepting the finding failed".into()))
}

/// The operator's decision on one unknown step of an existing session: it is
/// treated as not done (a filter move is not assumed; the wheel is read again
/// before the next capture). Opens and reconciles the session, records the
/// decision and closes it again; open the session afterwards. A step other
/// than a filter move or an exposure needs the device's state, read now and
/// shown to the operator, in the resolution. It does not make the mount known. It reaches no
/// device, so it moves nothing. Returns what reconcile found, without the
/// resolved step. `note` is as for [`accept_finding`].
pub async fn resolve_step(
    data_root: PathBuf,
    id: SessionId,
    run: String,
    environment: Environment,
    files: Box<dyn FileSystem>,
    resolution: Resolution,
    note: impl FnOnce(&Journal) + Send + 'static,
) -> Result<Report, ResolutionError> {
    let done = on_own_thread(move || {
        let lock = files
            .lock(&data_root)
            .map_err(|e| ResolutionError::Failed(e.to_string()))?;
        let opened = Journal::open(lock, environment, id, run)
            .map_err(|e| ResolutionError::Failed(e.to_string()))?;
        let (journal, mut report) = reconcile(opened, files.as_ref())
            .map_err(|e| ResolutionError::Failed(e.to_string()))?;
        resolve(&journal, &mut report, resolution).map_err(ResolutionError::Refused)?;
        note(&journal);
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

impl StepDeadlines {
    /// The camera's deadlines.
    pub fn camera(&self) -> CameraDeadlines {
        CameraDeadlines {
            connect: self.camera_connect,
            command: self.camera_command,
            cooler: self.cooler_command,
            start: self.exposure_start,
            download: self.exposure_download,
        }
    }

    /// The camera's and the wheel's, `None` on a rig with no wheel.
    pub fn devices(&self) -> Option<Deadlines> {
        let wheel = self.wheel?;
        Some(Deadlines {
            camera: self.camera(),
            wheel: WheelDeadlines {
                connect: wheel.connect,
                select: wheel.filter_change,
            },
        })
    }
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
    /// The configuration says the rig has no wheel, so there is none to
    /// connect: see [`connect_camera`].
    NoWheelByConfiguration,
    /// [`connect_camera`] is for a rig whose configuration says it has no
    /// wheel; this one is not, and a wheel that is not configured is not the
    /// same as none.
    WheelNotDeclaredAbsent,
    /// Both roles name one device.
    SameDevice,
    Server(ConnectError),
    Role(RoleStop),
}

impl fmt::Display for DeviceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAssigned(role) => write!(f, "no {role} is configured"),
            Self::NoWheelByConfiguration => {
                f.write_str("the configuration says there is no filter wheel")
            }
            Self::WheelNotDeclaredAbsent => f.write_str(
                "the configuration does not say that the rig has no filter wheel \
                 (`filter_wheel.none = true`)",
            ),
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
    if config.no_filter_wheel {
        return Err(DeviceError::NoWheelByConfiguration);
    }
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

/// The camera of a rig that has no filter wheel, past its role check.
pub struct CameraOnly {
    /// The reading side of the control connection.
    pub client: Client,
    camera: IndiCamera,
    pub warnings: Vec<String>,
}

/// Connects to the INDI server and checks the camera's role, for a rig whose
/// configuration says outright that it has no wheel (`filter_wheel.none =
/// true`). A rig that merely names no wheel is refused: a wheel that is not
/// configured is not the same as none, and a configured wheel that is missing
/// stops [`connect_devices`].
pub async fn connect_camera(
    config: &Config,
    deadlines: CameraDeadlines,
    session: &Session,
) -> Result<CameraOnly, DeviceError> {
    if !config.no_filter_wheel {
        return Err(DeviceError::WheelNotDeclaredAbsent);
    }
    let camera_role = config
        .camera
        .clone()
        .ok_or(DeviceError::NotAssigned("camera"))?;
    let (client, mut claims) = Client::new(config.indi_address);
    client
        .connect(deadlines.connect)
        .await
        .map_err(DeviceError::Server)?;
    let camera = claims
        .take(&camera_role.device)
        .ok_or(DeviceError::SameDevice)?;
    let camera = IndiCamera::new(camera, deadlines);
    camera.keep_unclaimed(Arc::new(session.unclaimed.clone()));
    let checked = camera
        .verify(camera_role.serial.as_ref(), None, &*session.journal)
        .await
        .map_err(DeviceError::Role)?;
    Ok(CameraOnly {
        client,
        camera,
        warnings: checked.warning.into_iter().collect(),
    })
}

/// The core's capture path for a rig with no filter wheel. Nothing is ever
/// asked of a wheel, and a plan that names a filter is refused when the
/// sequence is made.
pub fn capture_without_wheel(
    session: Session,
    devices: CameraOnly,
) -> Capture<IndiCamera, NoWheel, BlockingThreads> {
    Capture::new(
        session.journal,
        session.frames,
        session.history,
        devices.camera,
        NoWheel,
        BlockingThreads,
    )
}

/// The wheel of a rig, or the lack of one that its configuration states, so
/// that both make one type of capture path.
pub enum Wheel {
    Fitted(IndiFilterWheel),
    Absent(NoWheel),
}

impl FilterWheel for Wheel {
    fn report(&self) -> FilterWheelReport {
        match self {
            Self::Fitted(wheel) => wheel.report(),
            Self::Absent(wheel) => wheel.report(),
        }
    }

    async fn connect(&self) -> Outcome {
        match self {
            Self::Fitted(wheel) => wheel.connect().await,
            Self::Absent(wheel) => wheel.connect().await,
        }
    }

    async fn disconnect(&self) -> Outcome {
        match self {
            Self::Fitted(wheel) => wheel.disconnect().await,
            Self::Absent(wheel) => wheel.disconnect().await,
        }
    }

    async fn select(&self, slot: u32) -> Outcome {
        match self {
            Self::Fitted(wheel) => wheel.select(slot).await,
            Self::Absent(wheel) => wheel.select(slot).await,
        }
    }

    fn absent_by_configuration(&self) -> bool {
        matches!(self, Self::Absent(_))
    }
}

/// What [`connect_devices`] or [`connect_camera`] gave.
pub enum Connected {
    WithWheel(Devices),
    CameraOnly(CameraOnly),
}

impl Connected {
    pub fn client(&self) -> &Client {
        match self {
            Self::WithWheel(devices) => &devices.client,
            Self::CameraOnly(devices) => &devices.client,
        }
    }

    pub fn warnings(&self) -> &[String] {
        match self {
            Self::WithWheel(devices) => &devices.warnings,
            Self::CameraOnly(devices) => &devices.warnings,
        }
    }
}

/// [`capture`] or [`capture_without_wheel`], as one type.
pub fn capture_either(
    session: Session,
    devices: Connected,
) -> Capture<IndiCamera, Wheel, BlockingThreads> {
    let (camera, wheel) = match devices {
        Connected::WithWheel(devices) => (devices.camera, Wheel::Fitted(devices.wheel)),
        Connected::CameraOnly(devices) => (devices.camera, Wheel::Absent(NoWheel)),
    };
    Capture::new(
        session.journal,
        session.frames,
        session.history,
        camera,
        wheel,
        BlockingThreads,
    )
}

/// Waits with tokio's clock, for the sequence.
pub struct TokioTimer;

impl Timer for TokioTimer {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn sleep(&self, duration: Duration) -> impl Future<Output = ()> + Send {
        tokio::time::sleep(duration)
    }
}

/// The clock and pause of the operating system, for centering.
pub struct SystemTime;

impl Time for SystemTime {
    fn utc(&self) -> Result<Utc, String> {
        utc_now().map_err(|error| error.to_string())
    }

    fn sleep(&self, how_long: Duration) -> impl Future<Output = ()> + Send {
        tokio::time::sleep(how_long)
    }
}

/// The centering of targets by offset (ADR 0012), with a keeper of its own for
/// the centering images, so that they are never taken for planned frames. Call
/// it before [`capture`] takes the session. Nothing is sent.
pub fn centering(
    session: &Session,
) -> Result<Centering<BlockingThreads, SystemTime>, SessionError> {
    centering_with(session, SystemTime)
}

/// [`centering`] with another clock and pause.
pub fn centering_with<T: Time>(
    session: &Session,
    time: T,
) -> Result<Centering<BlockingThreads, T>, SessionError> {
    Ok(Centering::new(
        keeper(&session.frames)?,
        session.journal.directory().to_path_buf(),
        BlockingThreads,
        time,
    ))
}

/// The height of the image in degrees, from the focal length and the camera's
/// sensor: `2 * atan(rows * pixel height / (2 * focal length))`. The frame
/// is unbinned and full, as the alpha takes every frame. `None` when a number
/// is not usable.
pub fn field_height_degrees(focal_length_mm: f64, rows: u32, pixel_height_um: f64) -> Option<f64> {
    let sensor_mm = f64::from(rows) * pixel_height_um / 1000.0;
    let degrees = 2.0 * (sensor_mm / (2.0 * focal_length_mm)).atan().to_degrees();
    (degrees.is_finite() && degrees > 0.0 && degrees < 180.0).then_some(degrees)
}

/// The field height to give the solver: the configured one if there is one,
/// else computed from the configured focal length and what the camera reports
/// of its rows and pixel height. `None` if neither is available, and the
/// solver then reports itself unavailable, saying so.
pub fn solver_field_height(config: &SolverConfig, camera: &impl Camera) -> Option<f64> {
    if config.field_height_degrees.is_some() {
        return config.field_height_degrees;
    }
    let report = camera.report();
    let size = report.size.settled()?;
    let pixel = report.pixel_size.settled()?;
    field_height_degrees(config.focal_length_mm?, size.height, pixel.y_um)
}

/// Starts the plate solver from the configuration: `astap_cli` at the
/// configured path, with the scratch directory in the system's temporary
/// directory. It always returns; a solver that fails its startup check says so
/// through [`postvorta_model::Solver::availability`] and refuses every solve.
/// The camera must be connected, or the field height cannot be computed.
pub async fn start_solver(config: &SolverConfig, camera: &impl Camera) -> Astap {
    let mut astap = postvorta_astap::Config::new(&config.path, &config.database_dir);
    astap.database.clone_from(&config.database);
    astap.field_height_degrees = solver_field_height(config, camera);
    Astap::start(astap).await
}

/// The monotonic clock of the operating system.
pub struct MonotonicClock;

impl Clock for MonotonicClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// The only holder of the mount's commands (ADR 0029).
pub type MountGate<J = Held> = MotionGate<IndiMountControl, J, IndiMountStatus, MonotonicClock>;

/// The mount's gate with PHD2's client attached: a go-to stops PHD2's capture
/// first, and guide and dither go through the gate (ADR 0016, ADR 0029).
pub type GuidedMountGate<J = Held> = MotionGate<
    IndiMountControl,
    J,
    IndiMountStatus,
    MonotonicClock,
    Guided<Phd2Control, Phd2Client>,
>;

/// Where PHD2 is and what the operator expects of its profile. Every
/// deadline is a required field of [`Phd2Deadlines`]: no figure is measured
/// on hardware, so there is no default.
#[derive(Clone, Debug)]
pub struct GuiderSetup {
    /// PHD2's event server (loopback; see the configuration).
    pub address: SocketAddr,
    pub expected: Expected,
    pub deadlines: Phd2Deadlines,
    /// The folder the calibration record is kept in, which must exist: the
    /// support folder of ADR 0036.
    pub support: PathBuf,
}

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
pub fn mount_gate<J: IntentJournal + 'static>(
    client: Client,
    handle: DeviceHandle,
    journal: J,
    deadlines: MountDeadlines,
    settle: Duration,
    limits: Limits,
) -> MountGate<J> {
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
pub fn keep_current<G, J>(
    gate: Arc<MotionGate<IndiMountControl, J, IndiMountStatus, MonotonicClock, G>>,
    client: &Client,
    every: Duration,
) -> tokio::task::JoinHandle<()>
where
    G: Attachment + 'static,
    J: IntentJournal + 'static,
{
    keep(gate, client, every, None)
}

type Alerts = Box<dyn FnMut(Alert) + Send>;

fn keep<G, J>(
    gate: Arc<MotionGate<IndiMountControl, J, IndiMountStatus, MonotonicClock, G>>,
    client: &Client,
    every: Duration,
    cutoff: Option<(Plan, Option<OfDate>, Alerts)>,
) -> tokio::task::JoinHandle<()>
where
    G: Attachment + 'static,
    J: IntentJournal + 'static,
{
    let mut changes = client.changes();
    let mut watch = changes.clone();
    tokio::spawn(async move {
        // The cutoff has a task of its own: a journal write that stalls in
        // the refreshing below must never hold it up. It is stopped with
        // this task.
        let _cutoff = cutoff.map(|(plan, given, mut alerts)| {
            let gate = gate.clone();
            AbortOnDrop(tokio::spawn(async move {
                let mut run = gate.cutoff(plan, given);
                let mut tick = tokio::time::interval(every);
                loop {
                    tokio::select! {
                        changed = watch.changed() => {
                            if changed.is_err() {
                                break;
                            }
                        }
                        _ = tick.tick() => {}
                    }
                    for alert in run.tick().await {
                        alerts(alert);
                    }
                }
            }))
        });
        let mut tick = tokio::time::interval(every);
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
        }
    })
}

/// Stops its task when dropped.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}
/// The settings of the tracking cutoff from the configuration, checked
/// (ADR 0011, ADR 0037): `H_max`, `H_end` and the lead have no default, so a
/// configuration that lacks one, has an `H_min` that is not earlier than
/// `H_max − L`, or an `H_end − L` that is not later than `H_max`, is refused.
/// The operator then approves `H_max` and `H_end` ([`Proposal::approve`]) at
/// the start of the session, and a sequence does not start without the
/// [`Plan`] that gives. The time the axes are held stopped is the state
/// machine's status timeout, which is longer than the longest guide pulse by
/// its own definition.
pub fn cutoff_proposal(meridian: &Meridian, limits: &Limits) -> Result<Proposal, PlanRefusal> {
    Proposal::new(
        meridian.h_min,
        meridian.h_max,
        meridian.h_end,
        meridian.cutoff_lead,
        limits.status_timeout,
    )
}

/// [`start_mount`] with the tracking cutoff of the approved `plan`, which goes
/// by `target` until a go-to of the gate has ended, or the mount is confirmed
/// after becoming unknown, and otherwise follows the gate's go-tos. It runs
/// beside the gate's refreshing: it works while the sequence is running,
/// paused or finished, and needs no client. `on_alert` is given each new
/// alert; nothing shows them yet. It has to run on a Tokio runtime.
#[allow(clippy::too_many_arguments)]
pub fn start_mount_with_cutoff<J: IntentJournal + 'static>(
    client: Client,
    handle: DeviceHandle,
    journal: J,
    deadlines: MountDeadlines,
    settle: Duration,
    limits: Limits,
    every: Duration,
    plan: Plan,
    target: OfDate,
    on_alert: impl FnMut(Alert) + Send + 'static,
) -> RunningMount<NoGuider, J> {
    let gate = Arc::new(mount_gate(
        client.clone(),
        handle,
        journal,
        deadlines,
        settle,
        limits,
    ));
    // Before the cutoff's task runs: a go-to is held to `H_end` from the start.
    gate.set_plan(plan);
    let keeper = keep(
        gate.clone(),
        &client,
        every,
        Some((plan, Some(target), Box::new(on_alert))),
    );
    RunningMount { gate, keeper }
}

/// The mount's gate with the task that keeps it current, which stops when
/// this is dropped. The gate is not made without the task: a deadline that
/// passes is noticed only when the gate is given the reports again.
pub struct RunningMount<G = NoGuider, J = Held> {
    pub gate: Arc<MotionGate<IndiMountControl, J, IndiMountStatus, MonotonicClock, G>>,
    keeper: tokio::task::JoinHandle<()>,
}

impl<G, J> Drop for RunningMount<G, J> {
    fn drop(&mut self) {
        self.keeper.abort();
    }
}

/// [`mount_gate`], started with [`keep_current`], which looks at least every
/// `every`. It has to run on a Tokio runtime. The mount is unknown until the
/// operator confirms it. Nothing is sent.
#[allow(clippy::too_many_arguments)]
pub fn start_mount<J: IntentJournal + 'static>(
    client: Client,
    handle: DeviceHandle,
    journal: J,
    deadlines: MountDeadlines,
    settle: Duration,
    limits: Limits,
    every: Duration,
) -> RunningMount<NoGuider, J> {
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
pub fn predict_go_to<G: Attachment>(
    gate: &MotionGate<IndiMountControl, Held, IndiMountStatus, MonotonicClock, G>,
    target: J2000,
) -> Result<Prediction, GoToError> {
    let at = utc_now()?;
    goto::predict(gate, target, at).map_err(GoToError::Refused)
}

/// A go-to to the J2000 `target`, converted to the epoch of date at the time
/// of the system clock now and sent through the gate ([`goto::goto`]).
pub async fn go_to<G: Attachment>(
    gate: &MotionGate<IndiMountControl, Held, IndiMountStatus, MonotonicClock, G>,
    target: J2000,
    approved_side: Option<PierSide>,
    command_id: Option<&str>,
) -> Result<Executed, GoToError> {
    let at = utc_now()?;
    goto::goto(gate, target, at, approved_side, command_id)
        .await
        .map_err(GoToError::Refused)
}

/// [`mount_gate`] with PHD2's client attached. The calibration record kept in
/// `guider.support` is read, which blocks for at most 10 seconds (ADR 0095);
/// show the operator
/// [`Phd2Client::record_warning`] if it gives one. The client is not connected:
/// connect it with [`Phd2Client::connect`], and the operator's confirmations
/// reach it through the gate. Nothing is sent to the mount or to PHD2.
pub fn guided_mount_gate<J: IntentJournal + 'static>(
    client: Client,
    handle: DeviceHandle,
    journal: J,
    deadlines: MountDeadlines,
    settle: Duration,
    limits: Limits,
    guider: GuiderSetup,
) -> (GuidedMountGate<J>, Phd2Client) {
    let (phd2, control) = Phd2Client::with_record_store(
        guider.address,
        guider.expected,
        guider.deadlines,
        Arc::new(CalibrationFile::in_folder(&guider.support)),
        DISK_LIMIT,
    );
    let gate = mount_gate(client, handle, journal, deadlines, settle, limits)
        .with_guider(control, phd2.clone());
    (gate, phd2)
}

/// [`guided_mount_gate`], started with [`keep_current`] as [`start_mount`]
/// is. It has to run on a Tokio runtime.
#[allow(clippy::too_many_arguments)]
pub fn start_guided_mount<J: IntentJournal + 'static>(
    client: Client,
    handle: DeviceHandle,
    journal: J,
    deadlines: MountDeadlines,
    settle: Duration,
    limits: Limits,
    every: Duration,
    guider: GuiderSetup,
) -> (RunningMount<Guided<Phd2Control, Phd2Client>, J>, Phd2Client) {
    let (gate, phd2) = guided_mount_gate(
        client.clone(),
        handle,
        journal,
        deadlines,
        settle,
        limits,
        guider,
    );
    let gate = Arc::new(gate);
    let keeper = keep_current(gate.clone(), &client, every);
    (RunningMount { gate, keeper }, phd2)
}

/// [`start_guided_mount`] with the tracking cutoff of the approved `plan`, run
/// as [`start_mount_with_cutoff`] runs it: what a sequence that points the
/// mount is started with. The cutoff follows the gate's go-tos and is given no
/// target: with none, it goes by the position a tracking mount reports
/// (ADR 0044). Give the sequence the same `plan`, which its time budget uses.
#[allow(clippy::too_many_arguments)]
pub fn start_guided_mount_with_cutoff<J: IntentJournal + 'static>(
    client: Client,
    handle: DeviceHandle,
    journal: J,
    deadlines: MountDeadlines,
    settle: Duration,
    limits: Limits,
    every: Duration,
    guider: GuiderSetup,
    plan: Plan,
    on_alert: impl FnMut(Alert) + Send + 'static,
) -> (RunningMount<Guided<Phd2Control, Phd2Client>, J>, Phd2Client) {
    let (gate, phd2) = guided_mount_gate(
        client.clone(),
        handle,
        journal,
        deadlines,
        settle,
        limits,
        guider,
    );
    // Before the cutoff's task runs: a go-to is held to `H_end` from the start.
    gate.set_plan(plan);
    let gate = Arc::new(gate);
    let keeper = keep(
        gate.clone(),
        &client,
        every,
        Some((plan, None, Box::new(on_alert))),
    );
    (RunningMount { gate, keeper }, phd2)
}
