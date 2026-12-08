//! PHD2 client and guider adapter (ADR 0014; docs/03-guiding.md).
//!
//! [`Client`] reads PHD2's event server on loopback or wherever it is told
//! to: continuously, on a task of its own, so that no client of this crate
//! waits for it. It reports what PHD2 said as
//! [`Reading`](postvorta_model::Reading)s and
//! [`GuiderEvent`](postvorta_model::GuiderEvent)s, and it cannot command
//! anything. The one [`Control`] that goes with it can, and it is handed out
//! once, to be moved into the motion gate (ADR 0029).
//!
//! Postvorta never launches, quits or restarts PHD2: this crate opens a TCP
//! connection and nothing else. If PHD2 is not there, connecting fails with
//! a message that says so.

mod client;
mod wire;

pub use client::{Client, ConnectError, Control, Deadlines, Expected, NotConnected, Standing};
