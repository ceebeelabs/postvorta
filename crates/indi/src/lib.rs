//! INDI client and the camera, filter wheel and mount adapters
//!
//! The client of the control connection: it keeps what the server reported,
//! hands it out as [`Reading`](postvorta_model::Reading)s and sends commands
//! with its own deadlines (docs/01-indi.md, "The protocol"). It never asks
//! for image data, never sends a command by itself and never sends one twice.
//!
//! Images arrive on a second connection, [`ImageStream`], which decodes them
//! into a [`FrameSink`](postvorta_model::FrameSink) as they arrive and sends
//! no command (ADR 0005).
//!
//! [`verify`], when called, connects the camera or the filter wheel, checks
//! that it is the one assigned and disconnects it if it is not (ADR 0004);
//! [`IndiCamera`] is the camera, [`IndiFilterWheel`] the filter wheel and
//! [`IndiMountStatus`] reads the mount and [`IndiMountControl`] commands it;
//! only the motion gate holds the latter (ADR 0029).

mod camera;
mod client;
mod command;
mod connection;
mod element;
mod events;
mod image;
mod mount;
mod mount_control;
mod roles;
mod state;
mod wheel;

pub use camera::{CameraDeadlines, IndiCamera, IndiCameraStatus};
pub use client::{Claims, Client, ConnectError, DeviceHandle};
pub use command::Command;
pub use events::DeviceWatch;
pub use image::{Delivery, ImageStream, Unarmed};
pub use mount::IndiMountStatus;
pub use mount_control::{IndiMountControl, MountDeadlines};
pub use roles::{
    Aftermath, Assignment, Problem, RoleStop, Verified, read_listed, reads_as_assigned, verify,
};
pub use state::{LightState, Snapshot};
pub use wheel::{IndiFilterWheel, IndiFilterWheelStatus, WheelDeadlines};
