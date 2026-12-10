//! Readings, device traits, IDs, coordinates, hour angle, the journal-intent trait
//! and the marks for text the journal leaves out.
//!
//! Everything here is pure: no I/O, no clock and no randomness. See
//! docs/07-architecture.md, sections 1 and 2.

mod coords;
mod device;
mod hour_angle;
mod id;
mod journal;
mod outside;
mod reading;

pub use coords::{Degrees, Hours, J2000, OfDate, SiderealTime};
pub use device::*;
pub use hour_angle::HourAngle;
pub use id::{FrameId, ParseIdError, SessionId, UtcSecond};
pub use journal::{
    DeviceRole, ImagingRole, Intent, IntentJournal, JournalError, Step, StepId, StepKind,
    StepResult,
};
pub use outside::{for_journal, for_operator, live_only};
pub use reading::{IdleOrOk, InWords, Reading, Settled, Shown, Why};
