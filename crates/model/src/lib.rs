//! Readings, device traits, IDs, coordinates, hour angle and the journal-intent trait.
//!
//! Everything here is pure: no I/O, no clock and no randomness. See
//! docs/07-architecture.md, sections 1 and 2.

mod coords;
mod device;
mod hour_angle;
mod id;
mod journal;
mod reading;

pub use coords::{Degrees, Hours, J2000, OfDate, SiderealTime};
pub use device::*;
pub use hour_angle::HourAngle;
pub use id::{FrameId, ParseIdError, SessionId, UtcSecond};
pub use journal::{
    DeviceRole, ImagingRole, Intent, IntentJournal, JournalError, Step, StepId, StepKind,
    StepResult,
};
pub use reading::{IdleOrOk, Reading, Settled, Shown, Why};
