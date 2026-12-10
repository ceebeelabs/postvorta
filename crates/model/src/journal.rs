//! The journal-intent trait: an intent is durable before a device command is
//! sent (ADR 0007, ADR 0008; docs/06-session-journal.md, "Form").

use std::fmt;
use std::future::Future;

use crate::{CoolerSetting, ExposureRequest, FrameId, OfDate, PierSide, Settle};

/// Which device a connection step is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceRole {
    Camera,
    FilterWheel,
    Mount,
    Guider,
}

/// The devices the core may disconnect. The mount is not one: disconnecting it
/// stops both axes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImagingRole {
    Camera,
    FilterWheel,
}

impl From<ImagingRole> for DeviceRole {
    fn from(role: ImagingRole) -> Self {
        match role {
            ImagingRole::Camera => Self::Camera,
            ImagingRole::FilterWheel => Self::FilterWheel,
        }
    }
}

/// A device command and its parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    Connect(DeviceRole),
    Disconnect(ImagingRole),
    Cooler(CoolerSetting),
    Filter {
        slot: u32,
    },
    Exposure {
        frame: FrameId,
        attempt: u32,
        request: ExposureRequest,
        /// The side of the pier the mount reported, settled, as the exposure
        /// was prepared. `None` for a frame that is not a light, with no mount,
        /// or where the report was not settled (ADR 0057).
        pier_side: Option<PierSide>,
    },
    Goto {
        target: OfDate,
    },
    Flip {
        target: OfDate,
    },
    TrackingOn,
    TrackingOff,
    Guide {
        settle: Settle,
        recalibrate: bool,
    },
    Dither {
        amount_pixels: f64,
        settle: Settle,
    },
    GuideStop,
    Stop,
}

impl Step {
    pub fn kind(&self) -> StepKind {
        match self {
            Self::Connect(_) => StepKind::Connect,
            Self::Disconnect(_) => StepKind::Disconnect,
            Self::Cooler(_) => StepKind::Cooler,
            Self::Filter { .. } => StepKind::Filter,
            Self::Exposure { .. } => StepKind::Exposure,
            Self::Goto { .. } => StepKind::Goto,
            Self::Flip { .. } => StepKind::Flip,
            Self::TrackingOn => StepKind::TrackingOn,
            Self::TrackingOff => StepKind::TrackingOff,
            Self::Guide { .. } => StepKind::Guide,
            Self::Dither { .. } => StepKind::Dither,
            Self::GuideStop => StepKind::GuideStop,
            Self::Stop => StepKind::Stop,
        }
    }
}

/// The `step_intent` kinds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepKind {
    Connect,
    Disconnect,
    Cooler,
    Filter,
    Exposure,
    Goto,
    Flip,
    TrackingOn,
    TrackingOff,
    Guide,
    Dither,
    GuideStop,
    Stop,
}

impl StepKind {
    /// The name in the journal.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Connect => "connect",
            Self::Disconnect => "disconnect",
            Self::Cooler => "cooler",
            Self::Filter => "filter",
            Self::Exposure => "exposure",
            Self::Goto => "goto",
            Self::Flip => "flip",
            Self::TrackingOn => "tracking_on",
            Self::TrackingOff => "tracking_off",
            Self::Guide => "guide",
            Self::Dither => "dither",
            Self::GuideStop => "guide_stop",
            Self::Stop => "stop",
        }
    }
}

/// What `step_intent` records, apart from the step ID.
#[derive(Clone, Debug, PartialEq)]
pub struct Intent {
    pub step: Step,
    /// The ID of the operator's command that asked for it, if one did.
    pub command_id: Option<String>,
    /// Part of the automatic tracking cutoff (`reason: "cutoff"`).
    pub cutoff: bool,
}

/// Identifies one step, from its intent to its outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StepId(pub u64);

/// The result `step_outcome` records.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepResult {
    Done,
    Failed,
    Unknown,
}

/// A record could not be written and synced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JournalError(pub String);

impl fmt::Display for JournalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the journal could not be written: {}", self.0)
    }
}

impl std::error::Error for JournalError {}

pub trait IntentJournal: Send + Sync {
    /// Submits `step_intent`. The step's ID is known at once; the command may
    /// be sent only after the future returns `Ok`. The one exception is the
    /// tracking cutoff (ADR 0024), which needs the ID to record an outcome
    /// even when it stops waiting. Dropping the future does not withdraw the
    /// record.
    fn step_intent(
        &self,
        intent: Intent,
    ) -> (
        StepId,
        impl Future<Output = Result<(), JournalError>> + Send,
    );

    /// Records how a step ended and what the device reported.
    fn step_outcome(
        &self,
        step: StepId,
        result: StepResult,
        reported: &str,
    ) -> impl Future<Output = Result<(), JournalError>> + Send;
}

/// A journal that is shared stays one journal.
impl<J: IntentJournal> IntentJournal for std::sync::Arc<J> {
    fn step_intent(
        &self,
        intent: Intent,
    ) -> (
        StepId,
        impl Future<Output = Result<(), JournalError>> + Send,
    ) {
        (**self).step_intent(intent)
    }

    fn step_outcome(
        &self,
        step: StepId,
        result: StepResult,
        reported: &str,
    ) -> impl Future<Output = Result<(), JournalError>> + Send {
        (**self).step_outcome(step, result, reported)
    }
}
