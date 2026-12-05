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

mod client;
mod command;
mod element;
mod image;
mod state;

pub use client::{Claims, Client, ConnectError, DeviceHandle};
pub use command::Command;
pub use image::{Delivery, ImageStream, Unarmed};
pub use state::{LightState, Snapshot};
