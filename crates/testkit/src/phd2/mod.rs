//! A fake PHD2 event server (ADR 0034; docs/03-guiding.md, section 6),
//! scripted by each test.
//!
//! It encodes our assumptions and shows nothing about PHD2. Method names,
//! behavior and error texts follow docs/03-guiding.md, which was read from
//! the PHD2 sources and wiki. The members of events, replies and parameters
//! also follow the captured 2.6.11dev1 events and the types in the
//! third-party `phd2` crate 0.2.2 (MIT OR Apache-2.0). Real events carry the
//! machine's name in `Host`; the fake always sends [`HOST`].
//!
//! Not confirmed by any source read, so no client may depend on them without
//! a check against PHD2:
//!
//! - the member names `camera` and `mount` of `get_current_equipment`;
//! - that `get_settling` answers a bare boolean;
//! - that only the selected profile of `get_profiles` carries `selected`;
//! - every error code but JSON-RPC's own, and which text goes with which
//!   refusal;
//! - which events follow `stop_capture`, a camera error or a failed
//!   calibration, and in what order;
//! - what PHD2 does with a request line that is too long or does not end in
//!   CR LF.

mod json;
mod server;

pub use json::Json;
pub use server::{Dither, FakePhd2Server, HOST, Request};

/// The app states of `get_app_state`. [`PhdState::app_state`] is a string, so
/// a test can also script one that no client knows.
pub mod app_state {
    pub const STOPPED: &str = "Stopped";
    pub const SELECTED: &str = "Selected";
    pub const CALIBRATING: &str = "Calibrating";
    pub const GUIDING: &str = "Guiding";
    pub const LOST_LOCK: &str = "LostLock";
    pub const PAUSED: &str = "Paused";
    pub const LOOPING: &str = "Looping";
}

#[derive(Debug, Clone, PartialEq)]
pub struct Profile {
    pub id: u32,
    pub name: String,
    /// What `get_camera_frame_size` answers while this profile is connected.
    pub frame_size: (u32, u32),
}

/// What `get_calibration_data` answers for a calibrated mount.
#[derive(Debug, Clone, PartialEq)]
pub struct Calibration {
    pub x_angle: f64,
    pub x_rate: f64,
    pub x_parity: char,
    pub y_angle: f64,
    pub y_rate: f64,
    pub y_parity: char,
}

/// What the fake reports, and the settings no client can read.
#[derive(Debug, Clone, PartialEq)]
pub struct PhdState {
    pub profiles: Vec<Profile>,
    /// The id of the selected profile.
    pub selected: u32,
    pub connected: bool,
    pub app_state: String,
    pub settling: bool,
    pub paused: bool,
    pub calibrated: bool,
    pub calibration: Calibration,
    /// The selected star and the lock position, once there are any.
    pub star: Option<(f64, f64)>,
    pub lock_position: Option<(f64, f64)>,
    /// No method of the protocol reads it.
    pub dither_scale: f64,
}

impl Default for PhdState {
    /// Idle, nothing connected, calibrated, with two profiles. The first is
    /// selected and has the frame size of an ASI120MM.
    fn default() -> Self {
        let profile = |id, name: &str, frame_size| Profile {
            id,
            name: name.to_string(),
            frame_size,
        };
        Self {
            profiles: vec![
                profile(1, "Guide", (1280, 960)),
                profile(2, "Other", (4656, 3520)),
            ],
            selected: 1,
            connected: false,
            app_state: app_state::STOPPED.to_string(),
            settling: false,
            paused: false,
            calibrated: true,
            calibration: Calibration {
                x_angle: 12.5,
                x_rate: 3.5,
                x_parity: '+',
                y_angle: 102.5,
                y_rate: 3.25,
                y_parity: '-',
            },
            star: None,
            lock_position: None,
            dither_scale: 1.0,
        }
    }
}
