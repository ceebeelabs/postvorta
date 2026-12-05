//! A fake INDI server with a camera and a filter wheel (ADR 0034;
//! docs/07-architecture.md, section 8).
//!
//! It encodes our assumptions and shows nothing about real drivers. Property
//! and member names follow captured INDI simulator traffic published as test
//! data in the third-party `indi` crate 5.1.1; the connection states, image
//! framing and two-connection use follow docs/01-indi.md. These rules are the
//! fake's own and are not confirmed against `indiserver` or a driver:
//!
//! - nothing is sent to a connection before its `getProperties` asks for it;
//! - an `enableBLOB` for a property overrides the one for its device, and
//!   `Only` withholds the other updates within the scope it names;
//! - a filter move takes [`FILTER_MOVE`];
//! - an exposure time or filter slot outside the declared range is answered
//!   with Alert;
//! - a new exposure replaces a running one;
//! - any other writable property takes the values sent and answers Ok.

mod blob;
mod property;
mod server;
mod xml;

pub use property::{CAMERA, FILTER_WHEEL, Kind, Member, Property, State};
pub use server::{FILTER_MOVE, FakeIndiServer, Received};
pub use xml::Element;
