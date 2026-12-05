//! INDI client and the camera, filter wheel and mount adapters
//!
//! The client of the control connection: it keeps what the server reported,
//! hands it out as [`Reading`](postvorta_model::Reading)s and sends commands
//! with its own deadlines (docs/01-indi.md, "The protocol"). It never asks
//! for image data, never sends a command by itself and never sends one twice.
//!
//! [`verify`], when called, connects the camera or the filter wheel, checks
//! that it is the one assigned and disconnects it if it is not (ADR 0004);
//! [`IndiFilterWheel`] is the filter wheel.

mod client;
mod command;
mod connection;
mod element;
mod events;
mod roles;
mod state;
mod wheel;

pub use client::{Claims, Client, ConnectError, DeviceHandle};
pub use command::Command;
pub use events::DeviceWatch;
pub use roles::{Aftermath, Assignment, Problem, RoleStop, Verified, verify};
pub use state::{LightState, Snapshot};
pub use wheel::{IndiFilterWheel, WheelDeadlines};
