//! The device interfaces of docs/07-architecture.md, section 2 (ADR 0028).
//!
//! Reading and commanding are apart where the motion gate needs them to be.
//! There is no sync, park, unpark or mount disconnect. Only the camera and the
//! filter wheel can be disconnected.
//!
//! A `report` is what the adapter holds now; it does not wait for the device.
//! Commands return a future, so that the caller can stop waiting, and take
//! `&self`, so that an abort, stop or cancel can be sent while another command
//! is still being awaited. Dropping a future does not take back what was sent.

use std::fmt;
use std::future::Future;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use crate::{Degrees, J2000, OfDate, Reading, Shown, SiderealTime, Why, live_only};

/// How a device command ended.
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use]
pub enum Outcome {
    /// The device reported that the command completed.
    Done,
    /// Nothing was sent.
    Refused(String),
    /// The device said it failed.
    Failed(String),
    /// What happened cannot be established; a passed deadline is one such case.
    Unknown(String),
}

/// Whether a device is connected, as it reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Link {
    Connected,
    Disconnected,
}

/// In the words the operator is shown.
impl fmt::Display for Link {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Connected => "connected",
            Self::Disconnected => "disconnected",
        })
    }
}

/// A device serial number. It is private: `Debug` does not print it.
#[derive(Clone, PartialEq, Eq)]
pub struct Serial(String);

impl Serial {
    pub fn new(serial: String) -> Self {
        Self(serial)
    }

    /// For comparing with the configured serial. Never log it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Serial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Serial(..)")
    }
}

// Devices coming and going

/// A change in which devices there are (ADR 0004). The sequence pauses on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DeviceEvent {
    /// The server took a whole device away, as it does when its driver dies or
    /// the device is unplugged.
    Removed { device: String },
    /// A device that was not there is now.
    Appeared { device: String },
    /// The connection to the server is gone, so what the devices do is not
    /// known. No more events follow.
    Lost { reason: String },
}

pub trait DeviceEvents: Send {
    /// Waits for the next event. They arrive in order, and none is dropped
    /// while this is not being awaited.
    fn next_event(&mut self) -> impl Future<Output = DeviceEvent> + Send;
}

// Camera

/// Width and height of an image, in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameSize {
    pub width: u32,
    pub height: u32,
}

/// Pixel dimensions in micrometers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PixelSize {
    pub x_um: f64,
    pub y_um: f64,
}

/// The color filter array, as reported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bayer {
    pub pattern: String,
    pub x_offset: u32,
    pub y_offset: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoolerState {
    On,
    Off,
}

/// In the words the operator is shown.
impl fmt::Display for CoolerState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::On => "on",
            Self::Off => "off",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CoolerSetting {
    Off,
    TargetCelsius(f64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameType {
    Light,
    Dark,
    Bias,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ExposureRequest {
    pub frame_type: FrameType,
    pub seconds: f64,
    pub gain: i32,
    pub offset: i32,
}

/// The least and greatest value a device reports for one of its numbers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NumberRange {
    pub min: f64,
    pub max: f64,
}

#[derive(Clone, Debug)]
pub struct CameraReport {
    pub connection: Reading<Link>,
    pub serial: Reading<Serial>,
    pub size: Reading<FrameSize>,
    pub pixel_size: Reading<PixelSize>,
    pub bayer: Reading<Bayer>,
    pub gain: Reading<f64>,
    pub offset: Reading<f64>,
    /// The values the camera says it takes for each; `None` where it reports
    /// no range.
    pub gain_range: Option<NumberRange>,
    pub offset_range: Option<NumberRange>,
    pub temperature_celsius: Reading<f64>,
    pub cooler: Reading<CoolerState>,
    /// The seconds the device reports for the exposure; busy while one runs.
    pub exposure_seconds: Reading<f64>,
    /// The shortest and longest exposure the camera says it takes; `None`
    /// where it reports no range.
    pub exposure_range: Option<NumberRange>,
    /// Names of the camera's properties the adapter read but does not know,
    /// in name order, so that the operator can see what a driver version
    /// added. Empty when there are none.
    pub unattributed: Vec<String>,
}

impl CameraReport {
    /// Whether an exposure may be started, which is only when the camera's
    /// exposure reading is settled. A busy camera may still be exposing from
    /// before a restart: the operator waits, or aborts it
    /// (docs/06-session-journal.md, "Reconciling on restart").
    pub fn ready_to_expose(&self) -> Result<(), ExposureBlocked> {
        match &self.exposure_seconds {
            Reading::Settled(_) => Ok(()),
            Reading::Busy(last) => Err(ExposureBlocked::Busy(last.clone())),
            Reading::Alert(last) => Err(ExposureBlocked::Alert(last.clone())),
            Reading::Unknown(why) => Err(ExposureBlocked::Unknown(*why)),
        }
    }
}

/// Why no exposure may start, as the camera reported it.
#[derive(Clone, Debug)]
pub enum ExposureBlocked {
    Busy(Shown<f64>),
    Alert(Shown<f64>),
    Unknown(Why),
}

impl fmt::Display for ExposureBlocked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (state, last) = match self {
            Self::Busy(last) => ("busy", last),
            Self::Alert(last) => ("alert", last),
            Self::Unknown(why) => {
                let why = match why {
                    Why::NeverReported => "never reported",
                    Why::Deleted => "deleted",
                    Why::Stale => "stale",
                    Why::Unreadable => "unreadable",
                    Why::ConnectionLost => "the connection was lost",
                };
                return write!(f, "the camera's exposure state is unknown: {why}");
            }
        };
        write!(f, "the camera reports {state}; last exposure value: {last}")
    }
}

/// Why a frame sink did not take what it was given.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SinkError(pub String);

/// Where an image goes as it arrives (ADR 0005, ADR 0019). The bytes are the
/// decoded file the device delivered. The calls block, so they are made on
/// the frame thread (ADR 0030). A sink that returned `Ok` from `finish` has
/// the whole delivery; that alone does not mean a frame is saved. After a
/// call has returned an error, no other call follows.
pub trait FrameSink: Send {
    /// A delivery of `length` bytes starts.
    fn begin(&mut self, length: u64) -> Result<(), SinkError>;
    fn write(&mut self, bytes: &[u8]) -> Result<(), SinkError>;
    /// The delivery is complete.
    fn finish(&mut self) -> Result<(), SinkError>;
    /// The delivery failed and no more bytes follow.
    fn fail(&mut self, reason: &str);
}

/// Where the images go that arrive with no [`Camera::expose`] call waiting for
/// them, such as one still on its way from before a restart.
pub trait UnclaimedImages: Send + Sync {
    /// A sink for one such image, which is lost if this fails. Called on the
    /// frame thread, as the image starts.
    fn sink(&self) -> Result<Box<dyn FrameSink>, SinkError>;
}

pub trait Camera: Send + Sync {
    fn report(&self) -> CameraReport;
    fn connect(&self) -> impl Future<Output = Outcome> + Send;
    /// Closes the device in its driver (ADR 0004).
    fn disconnect(&self) -> impl Future<Output = Outcome> + Send;
    fn set_cooler(&self, setting: CoolerSetting) -> impl Future<Output = Outcome> + Send;
    /// Takes one exposure and delivers its image into `sink`. `Done` only
    /// once the delivery has finished; it does not mean a frame is saved.
    fn expose<S: FrameSink + 'static>(
        &self,
        request: ExposureRequest,
        sink: S,
    ) -> impl Future<Output = Outcome> + Send {
        self.expose_when(request, sink, |_| Ok(()))
    }
    /// [`Camera::expose`], where `ready` is called with the camera's report
    /// at the last point before the exposure command is sent, after any
    /// setting the camera needed first. An `Err` sends no exposure, and the
    /// outcome is `Refused` (or `Failed` with "no exposure was sent" if a
    /// setting had already been sent). `ready` must not block.
    fn expose_when<S, R>(
        &self,
        request: ExposureRequest,
        sink: S,
        ready: R,
    ) -> impl Future<Output = Outcome> + Send
    where
        S: FrameSink + 'static,
        R: FnMut(&CameraReport) -> Result<(), String> + Send;
    fn abort(&self) -> impl Future<Output = Outcome> + Send;
    /// Sets where unclaimed images go. Call it before `connect`: until then
    /// there is nowhere to keep one.
    fn keep_unclaimed(&self, images: Arc<dyn UnclaimedImages>);
}

// Filter wheel

#[derive(Clone, Debug)]
pub struct FilterWheelReport {
    pub connection: Reading<Link>,
    pub serial: Reading<Serial>,
    /// The slot number the device reports.
    pub slot: Reading<u32>,
    pub slot_names: Reading<Vec<String>>,
}

pub trait FilterWheel: Send + Sync {
    fn report(&self) -> FilterWheelReport;
    fn connect(&self) -> impl Future<Output = Outcome> + Send;
    /// Closes the device in its driver (ADR 0004).
    fn disconnect(&self) -> impl Future<Output = Outcome> + Send;
    fn select(&self, slot: u32) -> impl Future<Output = Outcome> + Send;
    /// Whether the rig has no wheel because the configuration says so. Only a
    /// stand-in for a wheel that is not there says `true`: a wheel that is
    /// configured and missing is an error, never this.
    fn absent_by_configuration(&self) -> bool {
        false
    }
}

// Mount

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Park {
    Parked,
    Unparked,
}

/// In the words the operator is shown.
impl fmt::Display for Park {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Parked => "parked",
            Self::Unparked => "unparked",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tracking {
    On,
    Off,
}

/// In the words the operator is shown.
impl fmt::Display for Tracking {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::On => "on",
            Self::Off => "off",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motor {
    Running,
    Stopped,
}

/// The side of the pier, as the driver names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PierSide {
    West,
    East,
}

/// In the words the operator is shown.
impl fmt::Display for PierSide {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::West => "west",
            Self::East => "east",
        })
    }
}

/// The side a go-to is told to use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetPierSide {
    Auto,
    West,
    East,
}

/// In the words the operator is shown.
impl fmt::Display for TargetPierSide {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Auto => "auto",
            Self::West => "west",
            Self::East => "east",
        })
    }
}

/// What the next coordinate sent to the driver will mean.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnCoordSet {
    Slew,
    Track,
    Sync,
}

/// The status lights of one axis.
#[derive(Clone, Debug)]
pub struct Axis {
    pub initialized: Reading<bool>,
    pub motor: Reading<Motor>,
}

/// One number of a property, under the name the driver gives it.
#[derive(Clone, Debug, PartialEq)]
pub struct NamedNumber {
    pub name: String,
    pub value: f64,
}

/// The value of a guide pulse reading that is not busy: no pulse is being
/// timed. A pulse in progress reads busy, and has no value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoPulse;

/// What the core reads from the mount (docs/02-mount.md, section 5).
#[derive(Clone, Debug)]
pub struct MountReport {
    pub connection: Reading<Link>,
    /// How many times the mount's connection, or the server's, has been lost
    /// since the adapter began. It never decreases, so a loss that is over
    /// before the next report shows as a change.
    pub connection_losses: u64,
    pub park: Reading<Park>,
    pub tracking: Reading<Tracking>,
    pub ra_axis: Axis,
    pub dec_axis: Axis,
    pub pier_side: Reading<PierSide>,
    /// Busy while the driver slews.
    pub position: Reading<OfDate>,
    pub sidereal_time: Reading<SiderealTime>,
    pub target_pier_side: Reading<TargetPierSide>,
    pub on_coord_set: Reading<OnCoordSet>,
    /// How many sync points the driver holds.
    pub sync_points: Reading<u32>,
    /// The driver's single sync delta.
    pub sync_delta: Reading<Vec<NamedNumber>>,
    /// The north and south guide pulse property: busy while a pulse is being
    /// timed. The tracking cutoff waits for neither guide pulse to be busy,
    /// because a pending pulse restarts the RA motor when its timer ends
    /// (docs/02-mount.md, "Tracking cutoff").
    pub guide_ns: Reading<NoPulse>,
    /// The west and east guide pulse property, as `guide_ns`.
    pub guide_we: Reading<NoPulse>,
}

pub trait MountStatus: Send + Sync {
    fn report(&self) -> MountReport;
}

/// Commands that move the mount. Only the motion gate holds one (ADR 0029).
pub trait MountControl: Send + Sync {
    fn connect(&self) -> impl Future<Output = Outcome> + Send;
    /// Slews to the target and then tracks it. It is two messages, and
    /// `authorize` is called right before the second, the coordinates, with
    /// a function that queues them and does not wait. The caller holds
    /// whatever keeps its mount's state from changing while it checks and
    /// calls that function, and releases it on return. If it returns false
    /// (its mount became unknown meanwhile, or the go-to is no longer
    /// allowed), the coordinates were not queued and the outcome is
    /// `Refused`. Nothing is aborted by that.
    fn goto(
        &self,
        target: OfDate,
        authorize: &(dyn Fn(&mut dyn FnMut()) -> bool + Send + Sync),
    ) -> impl Future<Output = Outcome> + Send;
    fn set_tracking(&self, tracking: Tracking) -> impl Future<Output = Outcome> + Send;
    fn abort(&self) -> impl Future<Output = Outcome> + Send;
}

// Guider

/// PHD2's application state (docs/03-guiding.md, section 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuiderState {
    Stopped,
    Selected,
    Calibrating,
    Guiding,
    LostLock,
    Paused,
    Looping,
}

/// In the words the operator is shown.
impl fmt::Display for GuiderState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Stopped => "stopped",
            Self::Selected => "selected",
            Self::Calibrating => "calibrating",
            Self::Guiding => "guiding",
            Self::LostLock => "lost lock",
            Self::Paused => "paused",
            Self::Looping => "looping",
        })
    }
}

/// The guider's saved calibration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Calibration {
    NotCalibrated,
    /// The calibration data as reported, to compare with a stored copy.
    Calibrated {
        data: String,
    },
}

/// A calibration whose saved pier side is established (ADR 0016): what is
/// kept of it across restarts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalibrationRecord {
    /// The guider's equipment profile.
    pub profile: String,
    /// The side the mount was on, which the operator checked.
    pub pier_side: PierSide,
    /// The calibration data as the guider reported it when it was made.
    pub data: String,
}

/// Where the one calibration record is kept. The calls block.
pub trait CalibrationStore: Send + Sync {
    /// `None` if none is kept. The error says why what is there cannot be
    /// read.
    fn load(&self) -> Result<Option<CalibrationRecord>, String>;
    /// Replaces the record; it is durable when this returns `Ok`.
    fn save(&self, record: &CalibrationRecord) -> Result<(), String>;
    /// Leaves no record, durably. Having none is not an error.
    fn remove(&self) -> Result<(), String>;
}

/// Why a saved calibration is not reused: the condition that is missing. No
/// `guide` was sent, and a recalibration can be offered to the operator, who
/// confirms it ([`GuiderControl::confirm_recalibration`]). The text is the
/// form to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecalibrationOffer {
    /// The guider does not report a calibration.
    NotCalibrated,
    /// There is no record of a calibration.
    NoRecord,
    /// There is a stored record, but it cannot be read.
    RecordUnreadable { why: String },
    /// The record is for another profile than the guider's current one.
    OtherProfile {
        recorded: String,
        /// `None` if the guider's reply gave no name.
        current: Option<String>,
    },
    /// The guider's calibration data differs from the record's.
    DataDiffers,
    /// A record read back after a restart is for the other side of the pier.
    OtherPierSide {
        recorded: PierSide,
        current: PierSide,
    },
}

impl fmt::Display for RecalibrationOffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotCalibrated => f.write_str("PHD2 does not report a calibration"),
            Self::NoRecord => f.write_str(
                "Postvorta has no record of a calibration it made and the operator checked",
            ),
            // The parser's message can quote the file, which holds PHD2's text.
            Self::RecordUnreadable { why } => write!(
                f,
                "the stored calibration record cannot be read ({}), so there is no record",
                live_only(why)
            ),
            Self::OtherProfile { .. } => {
                f.write_str("the record is for another profile than PHD2's current one")
            }
            Self::DataDiffers => f.write_str("the calibration data differs from the record's"),
            Self::OtherPierSide { recorded, current } => write!(
                f,
                "the stored record is for the {recorded} side of the pier and the mount \
                 reports {current}"
            ),
        }?;
        f.write_str(
            "; the saved calibration's pier side is not established, so no guide was sent: \
             recalibration can be offered to the operator for confirmation; nothing was sent",
        )
    }
}

#[derive(Clone, Debug)]
pub struct GuiderReport {
    pub state: Reading<GuiderState>,
    /// The name of the selected equipment profile.
    pub profile: Reading<String>,
    pub equipment: Reading<Link>,
    /// The guide camera's frame size.
    pub frame_size: Reading<FrameSize>,
    pub calibration: Reading<Calibration>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GuiderEvent {
    /// A guide frame had no star to lock on. Sent for each such frame.
    StarLost {
        /// [`GuiderStatus::locked_frames`] as it was when this arrived, which
        /// may be long before it is read. Two with the same count had no
        /// locked star between them.
        locked_frames: u64,
    },
    LockPositionLost,
    GuidingStopped,
    LoopingExposuresStopped,
    CalibrationComplete,
    CalibrationFailed {
        reason: String,
    },
    Paused,
    Resumed,
    /// A message the guider showed.
    Alert {
        kind: String,
        message: String,
    },
    /// The end of a settle, with the error if it failed.
    SettleDone {
        error: Option<String>,
    },
    /// Events may have been missed: the connection was lost, or a message
    /// could not be read.
    Lost {
        reason: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settle {
    /// The largest guide error, in guide camera pixels, that is in range.
    pub pixels: f64,
    /// How long the error must stay in range.
    pub time_seconds: f64,
    /// When settling fails.
    pub timeout_seconds: f64,
}

pub trait GuiderStatus: Send + Sync {
    fn report(&self) -> GuiderReport;
    /// Waits for the next event. One consumer reads them, in order.
    fn next_event(&self) -> impl Future<Output = GuiderEvent> + Send;
    /// Asks the guider for its app state now. It only reads. `None` if no
    /// answer says it: not connected, no answer, or a state that is not
    /// known. Events the guider sent before its answer are queued for
    /// [`GuiderStatus::next_event`] by the time this returns.
    fn read_state(&self) -> impl Future<Output = Option<GuiderState>> + Send;
    /// How many frames with a locked star the guider has reported since this
    /// was made. It only grows.
    fn locked_frames(&self) -> u64;
    /// Starts measuring afresh the time without a locked star, as if one were
    /// locked now.
    fn restart_star_watch(&self);
    /// The longest time between two frames with a locked star since
    /// [`GuiderStatus::restart_star_watch`], the time since the last one
    /// included. It is measured as the frames arrive, so a loss that ended
    /// while nobody was looking still shows.
    fn longest_without_star(&self) -> std::time::Duration;
}

/// Commands that can move the mount through the guider. Only the motion gate
/// holds one (ADR 0029).
pub trait GuiderControl: Send + Sync {
    /// Selects the profile by name and connects its equipment.
    fn connect_profile(&self, name: &str) -> impl Future<Output = Outcome> + Send;
    /// `Done` once guiding has settled. `recalibrate` clears the calibration
    /// first, which moves the mount, and needs the operator's confirmation
    /// ([`GuiderControl::confirm_recalibration`]) and the overall calibration
    /// deadline. `pier_side` is the mount's current side, which the gate read
    /// as known: without a record of a calibration that matches, no `guide`
    /// with `recalibrate: false` is sent (ADR 0016).
    ///
    /// `authorize` is as for [`MountControl::goto`]: called right before the
    /// request is queued, after every read the command makes, with the gate's
    /// lock held; the request is queued by calling the closure it passes, and
    /// not at all if `authorize` returns false (then the answer is `Refused`).
    ///
    /// The error is the offer of a recalibration: a condition for reusing the
    /// calibration is missing, and no `guide` was sent. Only a `guide` with
    /// `recalibrate: false` gives one.
    fn guide(
        &self,
        settle: Settle,
        recalibrate: bool,
        pier_side: PierSide,
        authorize: &(dyn Fn(&mut dyn FnMut()) -> bool + Send + Sync),
    ) -> impl Future<Output = Result<Outcome, RecalibrationOffer>> + Send;
    /// Tells the control what side the mount reports after a `guide` that
    /// recalibrated and ended `Done`. A calibration is recorded only if this
    /// is the same known side as before.
    fn calibration_pier_side_after(&self, pier_side: Option<PierSide>);
    /// `Done` once guiding has settled again.
    /// `authorize` is as for [`GuiderControl::guide`].
    fn dither(
        &self,
        amount_pixels: f64,
        settle: Settle,
        authorize: &(dyn Fn(&mut dyn FnMut()) -> bool + Send + Sync),
    ) -> impl Future<Output = Outcome> + Send;
    /// `Done` once capture and guiding have stopped: the guider reported
    /// `Stopped`. Anything else is not `Done`, and a go-to must not follow.
    fn stop(&self) -> impl Future<Output = Outcome> + Send;
    /// Records the operator's confirmation that the guider's equipment may be
    /// connected, on the current connection. Only the gate calls it, from the
    /// operator's answer. The error says why it was not recorded.
    fn confirm_connect(&self) -> Result<(), String>;
    /// Withdraws the confirmation of [`GuiderControl::confirm_connect`], so
    /// that the next attempt needs a new answer, and one under way that has
    /// used it sends no further command that changes the guider's profile or
    /// equipment. Only the gate calls it, on a Stop. It sends nothing and does
    /// not wait.
    fn revoke_connect_confirmation(&self);
    /// Drops the confirmation of [`GuiderControl::confirm_connect`] if no
    /// attempt has used it, so that the next one needs a new answer. Unlike
    /// [`GuiderControl::revoke_connect_confirmation`], an attempt that has
    /// used it goes on. Only the gate calls it, on a connect that it refuses.
    /// It sends nothing and does not wait.
    fn discard_connect_confirmation(&self);
    /// Records the operator's confirmation that `guide` and `dither` may be
    /// sent on the current connection: after a start or a loss the guider's
    /// history is not known. It lapses with the connection, and with any
    /// `guide` or `dither` whose end is not known.
    fn confirm_guiding(&self) -> Result<(), String>;
    /// Records the operator's confirmation that the profile's Dither Scale is
    /// 1, on the current connection. No method reads it from the guider.
    fn confirm_dither_scale(&self) -> Result<(), String>;
    /// Records the operator's confirmation that PHD2 may calibrate, which
    /// moves the mount, on the current connection. One `guide` with
    /// `recalibrate: true` uses it up. It lapses with the connection, and
    /// when information from the guider is lost.
    fn confirm_recalibration(&self) -> Result<(), String>;
    /// Drops the confirmation of [`GuiderControl::confirm_recalibration`] if
    /// no `guide` has used it, so that the next one needs a new answer. Only
    /// the gate calls it, on a Stop. It sends nothing and does not wait.
    fn revoke_recalibration_confirmation(&self);
    /// Whether the confirmation of
    /// [`GuiderControl::confirm_recalibration`] still stands: given on the
    /// current connection, and since then not used, revoked or lapsed. It
    /// sends nothing and does not wait.
    fn recalibration_confirmed(&self) -> bool;
    /// Records the operator's check in PHD2 that the calibration just made
    /// is saved with `pier_side`. It takes effect only for a calibration
    /// that this control started and saw complete, with the mount on the
    /// same known side before and after. Without it no calibration is
    /// reused.
    fn confirm_calibration_side(&self, pier_side: PierSide) -> Result<(), String>;
}

// Solver

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Availability {
    Available,
    Unavailable { reason: String },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SolveHint {
    /// Where to start searching. `None` only for a blind solve the operator
    /// asked for.
    pub position: Option<J2000>,
    pub radius: Degrees,
    pub time_limit: Duration,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Solution {
    pub center: J2000,
    /// Sky per pixel along the image's second axis, as the solver reports it
    /// (`CDELT2`).
    pub scale: Degrees,
    /// Shown to the operator.
    pub warnings: Vec<String>,
}

/// How a solve ended (docs/04-plate-solving.md, section 6).
#[derive(Clone, Debug, PartialEq)]
pub enum SolveOutcome {
    Solved(Solution),
    NoSolution,
    NotEnoughStars,
    TimedOut,
    /// The operator canceled it.
    Canceled,
    /// The solver could not run or its answer could not be used.
    Failed {
        reason: String,
    },
}

pub trait Solver: Send + Sync {
    fn availability(&self) -> Availability;
    /// Solves a file without changing it.
    fn solve(&self, file: &Path, hint: SolveHint) -> impl Future<Output = SolveOutcome> + Send;
    fn cancel(&self) -> impl Future<Output = ()> + Send;
}
