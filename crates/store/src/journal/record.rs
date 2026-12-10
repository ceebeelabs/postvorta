//! The records of format versions 1 to 10 (docs/06-session-journal.md,
//! "Form"). Version 2 adds the `disconnect` step, version 3 the
//! `finding_accepted` record, version 4 the `image_not_kept` record, version 5
//! the `guiding_interrupted` record and version 6 the `sequence_paused` and
//! `cover_confirmed` records, version 9 the `target_centered` record and
//! version 10 `pier_side` to the `exposure` step.
//!
//! A change to a name or a shape here changes the format and needs a new
//! version number. A field the reader does not know is refused.

use std::collections::BTreeMap;
use std::fmt;

use postvorta_model::{
    CoolerSetting, Degrees, DeviceRole, FrameId, FrameType, Hours, ImagingRole, OfDate, PierSide,
    Settle, Step, StepResult, for_journal,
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
            | Self::TargetCentered { .. } => return,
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

/// Every `type` of versions 1 to 10.
pub(super) const TYPES: [&str; 15] = [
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
