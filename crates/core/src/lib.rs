//! Session, sequence and centering
//!
//! So far there are two paths. [`Capture::light`] takes one light frame
//! through a filter and commits it (docs/06-session-journal.md, "The
//! protocol"); it commands a camera and a filter wheel through the traits of
//! `postvorta-model`. [`goto`] converts a J2000 target to the epoch of date
//! and passes it to the motion gate. Nothing here holds a mount command: the
//! gate does.

pub mod budget;
mod capture;
pub mod goto;

pub use capture::{Aside, Capture, CaptureError, History, Light};
