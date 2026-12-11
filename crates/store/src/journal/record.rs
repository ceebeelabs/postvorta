//! The records of format versions 1 to 14 (docs/06-session-journal.md,
//! "Form"). Version 2 adds the `disconnect` step, version 3 the
//! `finding_accepted` record, version 4 the `image_not_kept` record, version 5
//! the `guiding_interrupted` record and version 6 the `sequence_paused` and
//! `cover_confirmed` records, version 9 the `target_centered` record and
//! version 10 `pier_side` to the `exposure` step, version 11 the
//! `operator_answered` record, version 12 the `lights_skipped` record,
//! version 13 the `not_read_on_this_connection` reason of an unknown reading
//! and version 14 `choice` to the `operator_answered` record.
//!
//! A change to a name or a shape here changes the format and needs a new
//! version number. A field the reader does not know is refused.

use std::collections::BTreeMap;
use std::fmt;

use postvorta_model::{
    CoolerSetting, CoolerState, Degrees, DeviceRole, FrameId, FrameType, GuiderState, Hours,
    IdleOrOk, ImagingRole, InWords, Link, OfDate, Park, PierSide, Reading, Settle, Shown, Step,
    StepResult, Tracking, Why, for_journal,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One line of the journal.
#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    /// Contiguous from 1.
    pub seq: u64,
    /// UTC, as `YYYY-MM-DDTHH:MM:SS.mmmZ`.
    pub at: String,
    /// The ID of the core run that wrote it.
    pub run: String,
    pub entry: Entry,
}

/// Durations in milliseconds, by step name.
pub type Durations = BTreeMap<String, u64>;

/// What a record says. The variant is the record's `type`.
///
/// Nothing here may hold site coordinates or device serial numbers. The
/// journal leaves out of the free text what its author marked
/// ([`live_only`](postvorta_model::live_only)) and inspects nothing else, the
/// plan included.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Entry {
    SessionStarted {
        plan: Value,
        /// Every planned frame's ID.
        #[serde(with = "frame_ids")]
        frames: Vec<FrameId>,
    },
    RunStarted {},
    StepIntent {
        step: u64,
        command: RecordedStep,
        #[serde(skip_serializing_if = "Option::is_none")]
        command_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<Reason>,
    },
    StepOutcome {
        step: u64,
        outcome: RecordedResult,
        /// What the device reported.
        reported: String,
    },
    CommitIntent {
        #[serde(with = "frame_id")]
        frame: FrameId,
        attempt: u32,
        /// Both paths are relative to the session directory.
        temporary_path: String,
        final_path: String,
        length: u64,
        crc32: u32,
        durations_ms: Durations,
        /// The operator's Stop was sent to the mount or PHD2 while this light
        /// frame's exposure was under way (ADR 0045). The frame is committed
        /// as usual and is for the operator to judge. It is part of this
        /// record so that no frame is committed without it. Since format
        /// version 7.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        stop_during_exposure: bool,
    },
    FrameSaved {
        #[serde(with = "frame_id")]
        frame: FrameId,
        attempt: u32,
        recovered: bool,
        durations_ms: Durations,
    },
    FrameNotSaved {
        #[serde(with = "frame_id")]
        frame: FrameId,
        attempt: u32,
        reason: String,
        /// The path, relative to the session directory, of a file kept.
        #[serde(skip_serializing_if = "Option::is_none")]
        kept_path: Option<String>,
    },
    OperatorResolved {
        step: u64,
        decision: Decision,
        command_id: String,
    },
    SessionEnded {
        reason: String,
    },
    /// The operator's acceptance of a reconcile finding. Since format
    /// version 3. Written only by `reconcile::accept`.
    FindingAccepted {
        #[serde(with = "frame_id")]
        frame: FrameId,
        attempt: u32,
        finding: Finding,
        decision: FindingDecision,
        command_id: String,
    },
    /// An image that no exposure was waiting for, which could not be kept, or
    /// not whole. It has no frame. Since format version 4.
    ImageNotKept {
        reason: String,
        /// The path, relative to the session directory, of a file kept.
        #[serde(skip_serializing_if = "Option::is_none")]
        kept_path: Option<String>,
    },
    /// Guiding was interrupted while this attempt was being exposed
    /// (ADR 0015). The frame is still committed as usual. Since format
    /// version 5.
    GuidingInterrupted {
        #[serde(with = "frame_id")]
        frame: FrameId,
        attempt: u32,
        reason: String,
        /// Whether it pauses the sequence: a lost guider, or a mount that
        /// stopped tracking the target. A shorter star loss does not.
        pauses: bool,
    },
    /// The sequence paused. Since format version 6.
    SequencePaused {
        reason: String,
    },
    /// The operator's word on whether the telescope or camera is covered.
    /// Since format version 6.
    CoverConfirmed {
        /// The block of the plan it was given for, counted from 1.
        block: u64,
        cover: CoverWord,
        /// The ID of the operator's command that gave it. Absent from the
        /// records of format versions 6 and 7. Since format version 8.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command_id: Option<String>,
    },
    /// The sequence centered a target: the mount is on it. Nothing
    /// recorded after it that moves the mount or changes its tracking leaves
    /// it standing (ADR 0054). Since format version 9.
    TargetCentered {
        /// The target's name in the plan.
        target: String,
        /// The target, J2000.
        ra_hours: f64,
        dec_degrees: f64,
        /// What the mount reported as its position, in the epoch of date,
        /// when the centering ended.
        mount_ra_hours: f64,
        mount_dec_degrees: f64,
    },
    /// The core accepted the operator's answer to a prompt, and these are the
    /// readings it held then (ADR 0064). Nothing is decided from it. Since
    /// format version 11.
    OperatorAnswered {
        /// The prompt's kind, a name of our own.
        prompt: String,
        /// The ID of the operator's command that answered it.
        command_id: String,
        readings: Box<Readings>,
        /// What the operator chose with the answer, for a prompt that takes
        /// one (ADR 0078). Since format version 14.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        choice: Option<Choice>,
    },
    /// The operator skipped these lights (ADR 0067): the sequence then open
    /// does not take them. It says why they were not taken and nothing is
    /// decided from it: opening the session again brings them back, and the
    /// operator is told so (ADR 0070). Since format version 12.
    LightsSkipped {
        /// The frames skipped by this command.
        #[serde(with = "frame_ids")]
        frames: Vec<FrameId>,
        /// The ID of the operator's command.
        command_id: String,
    },
}

impl Entry {
    /// Takes the marked parts out of the free text, before it is written.
    pub(super) fn leave_out_outside_text(&mut self) {
        let text = match self {
            Self::StepOutcome { reported: text, .. }
            | Self::FrameNotSaved { reason: text, .. }
            | Self::SessionEnded { reason: text }
            | Self::ImageNotKept { reason: text, .. }
            | Self::GuidingInterrupted { reason: text, .. }
            | Self::SequencePaused { reason: text } => text,
            Self::SessionStarted { .. }
            | Self::RunStarted {}
            | Self::StepIntent { .. }
            | Self::CommitIntent { .. }
            | Self::FrameSaved { .. }
            | Self::OperatorResolved { .. }
            | Self::FindingAccepted { .. }
            | Self::CoverConfirmed { .. }
            | Self::TargetCentered { .. }
            | Self::OperatorAnswered { .. }
            | Self::LightsSkipped { .. } => return,
        };
        *text = for_journal(text);
    }
}

/// What the operator said about the cover.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoverWord {
    On,
    Off,
}

/// What the operator chose with an answer. Nothing is decided from it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Choice {
    /// The side of the pier approved for a target: the one shown, or, where
    /// none could be predicted, the one the operator named.
    ExpectedPierSide(RecordedPierSide),
    /// The frame to be taken again.
    RetakeFrame(#[serde(with = "frame_id")] FrameId),
    /// The approved limits of the tracking cutoff, as time past the meridian.
    /// Both are settings of the configuration, not a reading.
    CutoffLimits {
        h_max_seconds: f64,
        h_end_seconds: f64,
    },
}

impl fmt::Display for Choice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ExpectedPierSide(side) => write!(f, "expected pier side {}", words(side)),
            Self::RetakeFrame(frame) => write!(f, "frame to take again {frame}"),
            Self::CutoffLimits {
                h_max_seconds,
                h_end_seconds,
            } => write!(
                f,
                "tracking cutoff at {h_max_seconds} s past the meridian on the first side of \
                 the pier and {h_end_seconds} s on the second"
            ),
        }
    }
}

/// The devices' readings as the core held them. Only the members named here
/// are kept: no name, serial number, profile, sidereal time or other text a
/// device gave (ADRs 0064 and 0068). A device is absent where the core had
/// none to publish.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Readings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mount: Option<MountReadings>,
    pub camera: CameraReadings,
    /// Absent where the configuration says there is no wheel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter_wheel: Option<WheelReadings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guider: Option<GuiderReadings>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MountReadings {
    pub connection: RecordedReading<RecordedLink>,
    pub tracking: RecordedReading<Switch>,
    pub park: RecordedReading<RecordedPark>,
    pub pier_side: RecordedReading<RecordedPierSide>,
    /// Epoch of date. Only a record written before ADR 0068 holds it, and
    /// the core writes none: with the record's time and a known pose it gives
    /// the site's latitude or longitude. Absent is not unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<RecordedReading<RecordedPosition>>,
    /// How many sync points the driver holds.
    pub sync_points: RecordedReading<u32>,
    /// The numbers of the driver's sync delta, in its order, without the
    /// names it gives them. A busy or alerting one has no `last`, which would
    /// hold the names.
    pub sync_delta: RecordedReading<Vec<f64>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CameraReadings {
    pub connection: RecordedReading<RecordedLink>,
    pub cooler: RecordedReading<Switch>,
    pub temperature_celsius: RecordedReading<f64>,
    pub exposure_seconds: RecordedReading<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WheelReadings {
    pub connection: RecordedReading<RecordedLink>,
    pub slot: RecordedReading<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuiderReadings {
    pub state: RecordedReading<RecordedGuiderState>,
    pub equipment: RecordedReading<RecordedLink>,
}

impl Readings {
    /// Whether a reading is one its connection had not read, which a journal
    /// holds since format version 13. Every member is named, so that a new one
    /// cannot be left out here.
    pub(super) fn has_not_read(&self) -> bool {
        let Self {
            mount,
            camera,
            filter_wheel,
            guider,
        } = self;
        mount.as_ref().is_some_and(|mount| {
            let MountReadings {
                connection,
                tracking,
                park,
                pier_side,
                position,
                sync_points,
                sync_delta,
            } = mount;
            connection.is_not_read()
                || tracking.is_not_read()
                || park.is_not_read()
                || pier_side.is_not_read()
                || position.as_ref().is_some_and(RecordedReading::is_not_read)
                || sync_points.is_not_read()
                || sync_delta.is_not_read()
        }) || {
            let CameraReadings {
                connection,
                cooler,
                temperature_celsius,
                exposure_seconds,
            } = camera;
            connection.is_not_read()
                || cooler.is_not_read()
                || temperature_celsius.is_not_read()
                || exposure_seconds.is_not_read()
        } || filter_wheel.as_ref().is_some_and(|wheel| {
            let WheelReadings { connection, slot } = wheel;
            connection.is_not_read() || slot.is_not_read()
        }) || guider.as_ref().is_some_and(|guider| {
            let GuiderReadings { state, equipment } = guider;
            state.is_not_read() || equipment.is_not_read()
        })
    }
}

impl fmt::Display for Readings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(mount) = &self.mount {
            write!(
                f,
                "mount: connection {}, tracking {}, park {}, pier side {}, position {}, sync \
                 points {}, sync delta {}; ",
                mount.connection,
                mount.tracking,
                mount.park,
                mount.pier_side,
                position_words(mount.position.as_ref()),
                mount.sync_points,
                mount.sync_delta
            )?;
        }
        let camera = &self.camera;
        write!(
            f,
            "camera: connection {}, cooler {}, temperature in C {}, exposure in s {}",
            camera.connection, camera.cooler, camera.temperature_celsius, camera.exposure_seconds
        )?;
        if let Some(wheel) = &self.filter_wheel {
            write!(
                f,
                "; filter wheel: connection {}, slot {}",
                wheel.connection, wheel.slot
            )?;
        }
        if let Some(guider) = &self.guider {
            write!(
                f,
                "; PHD2: state {}, equipment {}",
                guider.state, guider.equipment
            )?;
        }
        Ok(())
    }
}

/// The recorded position, as a step's is worded rather than as it is written.
fn position_words(position: Option<&RecordedReading<RecordedPosition>>) -> String {
    match position {
        None => "not recorded".to_owned(),
        Some(RecordedReading::Settled { value, .. }) => value.to_string(),
        Some(unsettled) => unsettled.to_string(),
    }
}

/// One reading, never a value without its state (ADR 0028).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum RecordedReading<T> {
    Unknown {
        why: RecordedWhy,
    },
    /// `last` is the last report in words, which is not a value.
    Busy {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last: Option<String>,
    },
    Alert {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last: Option<String>,
    },
    /// The device's property state was Idle or Ok.
    Settled {
        property: RecordedProperty,
        value: T,
    },
}

impl<T> RecordedReading<T> {
    /// This reading as one of a connection that has not read its device: what
    /// would be never reported there is not read yet (ADR 0076).
    #[must_use]
    pub fn not_yet_read(self) -> Self {
        match self {
            Self::Unknown {
                why: RecordedWhy::NeverReported,
            } => Self::Unknown {
                why: RecordedWhy::NotReadOnThisConnection,
            },
            other => other,
        }
    }

    fn is_not_read(&self) -> bool {
        matches!(
            self,
            Self::Unknown {
                why: RecordedWhy::NotReadOnThisConnection,
            }
        )
    }

    /// `reading` as it is recorded, with `value` for a settled one.
    pub fn of<U: InWords>(reading: &Reading<U>, value: impl Fn(&U) -> T) -> Self {
        Self::with_last(reading, value, Shown::described)
    }

    /// [`Self::of`] without the words of a busy or alerting property's last
    /// report, for one whose report holds text of the driver's.
    pub fn of_without_last<U>(reading: &Reading<U>, value: impl Fn(&U) -> T) -> Self {
        Self::with_last(reading, value, |_| None)
    }

    fn with_last<U>(
        reading: &Reading<U>,
        value: impl Fn(&U) -> T,
        words: impl Fn(&Shown<U>) -> Option<String>,
    ) -> Self {
        match reading {
            Reading::Unknown(why) => Self::Unknown { why: (*why).into() },
            Reading::Busy(last) => Self::Busy { last: words(last) },
            Reading::Alert(last) => Self::Alert { last: words(last) },
            Reading::Settled(settled) => match reading.settled() {
                Some(found) => Self::Settled {
                    property: match settled.state() {
                        IdleOrOk::Idle => RecordedProperty::Idle,
                        IdleOrOk::Ok => RecordedProperty::Ok,
                    },
                    value: value(found),
                },
                // A settled reading always has its value.
                None => Self::Unknown {
                    why: RecordedWhy::Unreadable,
                },
            },
        }
    }
}

/// A word of the record as it is shown: its name there, with spaces.
fn words(value: &impl Serialize) -> String {
    match serde_json::to_value(value) {
        Ok(Value::String(text)) => text.replace('_', " "),
        Ok(other) => other.to_string(),
        Err(_) => "not shown".to_owned(),
    }
}

impl<T: Serialize> fmt::Display for RecordedReading<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let last = |last: &Option<String>| match last {
            Some(last) => format!(" (last {last})"),
            None => String::new(),
        };
        match self {
            Self::Unknown { why } => write!(f, "unknown ({})", words(why)),
            Self::Busy { last: shown } => write!(f, "busy{}", last(shown)),
            Self::Alert { last: shown } => write!(f, "in alert{}", last(shown)),
            Self::Settled { value, .. } => f.write_str(&words(value)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordedProperty {
    Idle,
    Ok,
}

/// Why a reading is unknown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordedWhy {
    NeverReported,
    Deleted,
    Stale,
    Unreadable,
    ConnectionLost,
    /// The connection to PHD2 had not read it yet (ADR 0076). Since format
    /// version 13.
    NotReadOnThisConnection,
}

impl From<Why> for RecordedWhy {
    fn from(why: Why) -> Self {
        match why {
            Why::NeverReported => Self::NeverReported,
            Why::Deleted => Self::Deleted,
            Why::Stale => Self::Stale,
            Why::Unreadable => Self::Unreadable,
            Why::ConnectionLost => Self::ConnectionLost,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordedLink {
    Connected,
    Disconnected,
}

impl From<Link> for RecordedLink {
    fn from(link: Link) -> Self {
        match link {
            Link::Connected => Self::Connected,
            Link::Disconnected => Self::Disconnected,
        }
    }
}

/// Something that is on or off.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Switch {
    On,
    Off,
}

impl From<Tracking> for Switch {
    fn from(tracking: Tracking) -> Self {
        match tracking {
            Tracking::On => Self::On,
            Tracking::Off => Self::Off,
        }
    }
}

impl From<CoolerState> for Switch {
    fn from(cooler: CoolerState) -> Self {
        match cooler {
            CoolerState::On => Self::On,
            CoolerState::Off => Self::Off,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordedPark {
    Parked,
    Unparked,
}

impl From<Park> for RecordedPark {
    fn from(park: Park) -> Self {
        match park {
            Park::Parked => Self::Parked,
            Park::Unparked => Self::Unparked,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordedPosition {
    pub ra_hours: f64,
    pub dec_degrees: f64,
}

impl fmt::Display for RecordedPosition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        of_date(f, self.ra_hours, self.dec_degrees)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordedGuiderState {
    Stopped,
    Selected,
    Calibrating,
    Guiding,
    LostLock,
    Paused,
    Looping,
}

impl From<GuiderState> for RecordedGuiderState {
    fn from(state: GuiderState) -> Self {
        match state {
            GuiderState::Stopped => Self::Stopped,
            GuiderState::Selected => Self::Selected,
            GuiderState::Calibrating => Self::Calibrating,
            GuiderState::Guiding => Self::Guiding,
            GuiderState::LostLock => Self::LostLock,
            GuiderState::Paused => Self::Paused,
            GuiderState::Looping => Self::Looping,
        }
    }
}

/// Every `type` of versions 1 to 14.
pub(super) const TYPES: [&str; 17] = [
    "session_started",
    "run_started",
    "step_intent",
    "step_outcome",
    "commit_intent",
    "frame_saved",
    "frame_not_saved",
    "operator_resolved",
    "session_ended",
    "finding_accepted",
    "image_not_kept",
    "guiding_interrupted",
    "sequence_paused",
    "cover_confirmed",
    "target_centered",
    "operator_answered",
    "lights_skipped",
];

/// The kind and parameters of a `step_intent`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RecordedStep {
    Connect {
        role: Role,
    },
    /// Since format version 2.
    Disconnect {
        role: Disconnectable,
    },
    Cooler {
        setting: Cooler,
    },
    Filter {
        slot: u32,
    },
    Exposure {
        #[serde(with = "frame_id")]
        frame: FrameId,
        attempt: u32,
        frame_type: FrameKind,
        seconds: f64,
        gain: i32,
        offset: i32,
        /// The side of the pier the mount reported as a light was prepared.
        /// Absent where there was no settled report, and from the records of
        /// format versions 1 to 9. Since format version 10 (ADR 0057).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pier_side: Option<RecordedPierSide>,
    },
    Goto {
        /// Epoch of date.
        ra_hours: f64,
        dec_degrees: f64,
    },
    Flip {
        /// Epoch of date.
        ra_hours: f64,
        dec_degrees: f64,
    },
    TrackingOn {},
    TrackingOff {},
    Guide {
        settle: SettleLimits,
        recalibrate: bool,
    },
    Dither {
        amount_pixels: f64,
        settle: SettleLimits,
    },
    GuideStop {},
    Stop {},
}

/// What was asked, in words for the operator. The journal's own form is the
/// serialized one, never this.
impl fmt::Display for RecordedStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connect { role } => write!(f, "connect {role}"),
            Self::Disconnect { role } => {
                let role = match role {
                    Disconnectable::Camera => Role::Camera,
                    Disconnectable::FilterWheel => Role::FilterWheel,
                };
                write!(f, "disconnect {role}")
            }
            Self::Cooler {
                setting: Cooler::Off,
            } => f.write_str("turn the cooler off"),
            Self::Cooler {
                setting: Cooler::TargetCelsius(celsius),
            } => write!(f, "set the cooler to {celsius} °C"),
            Self::Filter { slot } => write!(f, "select filter slot {slot}"),
            Self::Exposure {
                frame,
                attempt,
                seconds,
                ..
            } => write!(f, "expose {frame} for {seconds} s, attempt {attempt}"),
            Self::Goto {
                ra_hours,
                dec_degrees,
            } => {
                f.write_str("go to ")?;
                of_date(f, *ra_hours, *dec_degrees)
            }
            Self::Flip {
                ra_hours,
                dec_degrees,
            } => {
                f.write_str("flip the mount at the meridian to ")?;
                of_date(f, *ra_hours, *dec_degrees)
            }
            Self::TrackingOn {} => f.write_str("turn tracking on"),
            Self::TrackingOff {} => f.write_str("turn tracking off"),
            Self::Guide { recalibrate, .. } => f.write_str(if *recalibrate {
                "calibrate and start guiding"
            } else {
                "start guiding"
            }),
            Self::Dither { amount_pixels, .. } => {
                write!(f, "dither by {amount_pixels} pixels")
            }
            Self::GuideStop {} => f.write_str("stop guiding"),
            Self::Stop {} => f.write_str("stop the mount"),
        }
    }
}

/// A recorded position of date. One that is not on the sphere is not written
/// as if it were.
fn of_date(f: &mut fmt::Formatter<'_>, ra_hours: f64, dec_degrees: f64) -> fmt::Result {
    let position = Hours::new(ra_hours)
        .zip(Degrees::new(dec_degrees))
        .and_then(|(ra, dec)| OfDate::new(ra, dec));
    match position {
        Some(position) => write!(f, "{position}"),
        None => write!(
            f,
            "an invalid position (RA {ra_hours} h, Dec {dec_degrees}°)"
        ),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Camera,
    FilterWheel,
    Mount,
    Guider,
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Camera => "the camera",
            Self::FilterWheel => "the filter wheel",
            Self::Mount => "the mount",
            Self::Guider => "PHD2's equipment",
        })
    }
}

/// The roles a `disconnect` step may name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Disconnectable {
    Camera,
    FilterWheel,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cooler {
    Off,
    TargetCelsius(f64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameKind {
    Light,
    Dark,
    Bias,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordedPierSide {
    West,
    East,
}

impl From<PierSide> for RecordedPierSide {
    fn from(side: PierSide) -> Self {
        match side {
            PierSide::West => Self::West,
            PierSide::East => Self::East,
        }
    }
}

impl From<RecordedPierSide> for PierSide {
    fn from(side: RecordedPierSide) -> Self {
        match side {
            RecordedPierSide::West => Self::West,
            RecordedPierSide::East => Self::East,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettleLimits {
    pub pixels: f64,
    pub time_seconds: f64,
    pub timeout_seconds: f64,
}

/// Why a step was taken, where the journal says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Cutoff,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordedResult {
    Done,
    Failed,
    Unknown,
}

/// What the operator chose for a step with an unknown outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    /// Treat the step as done.
    Done,
    /// Issue it again, as a new step.
    Reissue,
    Stop,
}

/// A reconcile finding about one attempt at a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Finding {
    SavedMissingOrChanged,
    LostAfterValidation,
    UnexplainedFile,
}

/// What the operator says in accepting a finding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingDecision {
    /// "This frame is gone": there is no file of it.
    FrameGone,
    /// "This file is not the frame."
    NotTheFrame,
}

impl From<Step> for RecordedStep {
    fn from(step: Step) -> Self {
        match step {
            Step::Connect(role) => Self::Connect {
                role: match role {
                    DeviceRole::Camera => Role::Camera,
                    DeviceRole::FilterWheel => Role::FilterWheel,
                    DeviceRole::Mount => Role::Mount,
                    DeviceRole::Guider => Role::Guider,
                },
            },
            Step::Disconnect(role) => Self::Disconnect {
                role: match role {
                    ImagingRole::Camera => Disconnectable::Camera,
                    ImagingRole::FilterWheel => Disconnectable::FilterWheel,
                },
            },
            Step::Cooler(setting) => Self::Cooler {
                setting: match setting {
                    CoolerSetting::Off => Cooler::Off,
                    CoolerSetting::TargetCelsius(celsius) => Cooler::TargetCelsius(celsius),
                },
            },
            Step::Filter { slot } => Self::Filter { slot },
            Step::Exposure {
                frame,
                attempt,
                request,
                pier_side,
            } => Self::Exposure {
                frame,
                attempt,
                frame_type: match request.frame_type {
                    FrameType::Light => FrameKind::Light,
                    FrameType::Dark => FrameKind::Dark,
                    FrameType::Bias => FrameKind::Bias,
                },
                seconds: request.seconds,
                gain: request.gain,
                offset: request.offset,
                pier_side: pier_side.map(RecordedPierSide::from),
            },
            Step::Goto { target } => Self::Goto {
                ra_hours: target.ra().get(),
                dec_degrees: target.dec().get(),
            },
            Step::Flip { target } => Self::Flip {
                ra_hours: target.ra().get(),
                dec_degrees: target.dec().get(),
            },
            Step::TrackingOn => Self::TrackingOn {},
            Step::TrackingOff => Self::TrackingOff {},
            Step::Guide {
                settle,
                recalibrate,
            } => Self::Guide {
                settle: settle.into(),
                recalibrate,
            },
            Step::Dither {
                amount_pixels,
                settle,
            } => Self::Dither {
                amount_pixels,
                settle: settle.into(),
            },
            Step::GuideStop => Self::GuideStop {},
            Step::Stop => Self::Stop {},
        }
    }
}

impl From<Settle> for SettleLimits {
    fn from(settle: Settle) -> Self {
        Self {
            pixels: settle.pixels,
            time_seconds: settle.time_seconds,
            timeout_seconds: settle.timeout_seconds,
        }
    }
}

impl From<StepResult> for RecordedResult {
    fn from(result: StepResult) -> Self {
        match result {
            StepResult::Done => Self::Done,
            StepResult::Failed => Self::Failed,
            StepResult::Unknown => Self::Unknown,
        }
    }
}

mod frame_id {
    use postvorta_model::FrameId;
    use serde::de::{Deserialize, Deserializer, Error};
    use serde::ser::Serializer;

    pub fn serialize<S: Serializer>(id: &FrameId, to: S) -> Result<S::Ok, S::Error> {
        to.collect_str(id)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<FrameId, D::Error> {
        String::deserialize(from)?.parse().map_err(D::Error::custom)
    }
}

mod frame_ids {
    use postvorta_model::FrameId;
    use serde::de::{Deserialize, Deserializer, Error};
    use serde::ser::Serializer;

    pub fn serialize<S: Serializer>(ids: &[FrameId], to: S) -> Result<S::Ok, S::Error> {
        to.collect_seq(ids.iter().map(FrameId::to_string))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<Vec<FrameId>, D::Error> {
        Vec::<String>::deserialize(from)?
            .iter()
            .map(|text| text.parse().map_err(D::Error::custom))
            .collect()
    }
}

#[cfg(test)]
mod words_tests {
    use super::*;

    #[test]
    fn every_step_is_asked_in_words() {
        let settle = SettleLimits {
            pixels: 1.5,
            time_seconds: 10.0,
            timeout_seconds: 60.0,
        };
        let at = "RA 05h 30m 00s, Dec -05° 00′ 00″ of date";
        let (ra_hours, dec_degrees) = (5.5, -5.0);
        for (step, words) in [
            (
                RecordedStep::Connect { role: Role::Guider },
                "connect PHD2's equipment".to_owned(),
            ),
            (
                RecordedStep::Disconnect {
                    role: Disconnectable::FilterWheel,
                },
                "disconnect the filter wheel".to_owned(),
            ),
            (
                RecordedStep::Cooler {
                    setting: Cooler::Off,
                },
                "turn the cooler off".to_owned(),
            ),
            (
                RecordedStep::Cooler {
                    setting: Cooler::TargetCelsius(-10.0),
                },
                "set the cooler to -10 °C".to_owned(),
            ),
            (
                RecordedStep::Filter { slot: 2 },
                "select filter slot 2".to_owned(),
            ),
            (
                RecordedStep::Goto {
                    ra_hours,
                    dec_degrees,
                },
                format!("go to {at}"),
            ),
            (
                RecordedStep::Flip {
                    ra_hours,
                    dec_degrees,
                },
                format!("flip the mount at the meridian to {at}"),
            ),
            (
                RecordedStep::Goto {
                    ra_hours: 24.0,
                    dec_degrees,
                },
                "go to an invalid position (RA 24 h, Dec -5°)".to_owned(),
            ),
            (RecordedStep::TrackingOn {}, "turn tracking on".to_owned()),
            (RecordedStep::TrackingOff {}, "turn tracking off".to_owned()),
            (
                RecordedStep::Guide {
                    settle,
                    recalibrate: false,
                },
                "start guiding".to_owned(),
            ),
            (
                RecordedStep::Guide {
                    settle,
                    recalibrate: true,
                },
                "calibrate and start guiding".to_owned(),
            ),
            (
                RecordedStep::Dither {
                    amount_pixels: 3.0,
                    settle,
                },
                "dither by 3 pixels".to_owned(),
            ),
            (RecordedStep::GuideStop {}, "stop guiding".to_owned()),
            (RecordedStep::Stop {}, "stop the mount".to_owned()),
        ] {
            assert_eq!(step.to_string(), words);
        }
    }
}
