//! Session, sequence and centering
//!
//! [`sequence::Sequence`] runs a [`plan::Plan`] of light, dark and bias blocks
//! through [`Capture`], and with [`pointing::Pointed`] points, guides and
//! dithers through the motion gate. [`Capture::light`] takes one light frame
//! through a filter and commits it (docs/06-session-journal.md, "The
//! protocol"); it commands a camera and a filter wheel through the traits of
//! `postvorta-model`. [`goto`] converts a J2000 target to the epoch of date
//! and passes it to the motion gate. [`center::Centering`] centers a target by
//! offset, with solves of its own exposures. Nothing here holds a mount
//! command: the gate does.

pub mod budget;
mod capture;
pub mod center;
pub mod goto;
pub mod plan;
pub mod pointing;
pub mod sequence;
pub mod stop;

pub use capture::{Aside, Capture, CaptureError, History, Light, NoWheel, Shot, Subject};
