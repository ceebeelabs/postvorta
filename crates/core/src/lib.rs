//! Session, sequence and centering
//!
//! So far there is one path: [`Capture::light`] takes one light frame through
//! a filter and commits it (docs/06-session-journal.md, "The protocol"). It
//! commands a camera and a filter wheel through the traits of
//! `postvorta-model`, and nothing here can command a mount.

mod capture;

pub use capture::{Aside, Capture, CaptureError, History, Light};
