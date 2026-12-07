//! A fake INDI server with a camera, a filter wheel and an EQMod mount
//! (ADR 0034; docs/07-architecture.md, section 8).
//!
//! It encodes our assumptions and shows nothing about real drivers or
//! hardware. Camera and wheel names follow captured INDI simulator traffic
//! published as test data in the third-party `indi` crate 5.1.1; the
//! connection states, image framing and two-connection use follow
//! docs/01-indi.md. A serial is published as the property `Serial Number`
//! while the device is connected, as the ZWO drivers do. `indiserver` passes
//! one client's commands, and the definitions it asked for, on to the others.
//!
//! These follow a reading of the INDI sources at v2.2.6 (`indiserver`, the
//! telescope, guider and filter base classes, the CCD base class) and of
//! indi-eqmod at the v2.2.6 release of indi-3rdparty, none of it run:
//!
//! - a connection gets nothing about a device it has not named, unless it sent
//!   a `getProperties` naming none; any message that names a device
//!   subscribes to it;
//! - an `enableBLOB` without a name sets the mode of the whole connection,
//!   whatever device it names; one with a name sets that property's. Only the
//!   connection's `Only` withholds other messages;
//! - a `pingRequest` is answered with a `pingReply` of the same `uid`;
//! - an exposure time or filter slot outside the declared range is answered
//!   with Alert, a fractional slot being cut to a whole one first;
//! - the camera (`indiccd.cpp` and `asi_base.cpp`): an abort is answered Ok
//!   and then leaves the exposure Idle, with no image; a new target switches
//!   the cooler on and leaves the temperature Busy until it is reached; the
//!   cooler switch is Busy for as long as it is on and Idle when off, and
//!   switching it off does not touch the temperature;
//! - the mount: light polarity; tracking read off during a go-to; the pier
//!   side chosen from the target's hour angle at each go-to; tracking read
//!   Idle after any connect, whatever the motors do; a repeated `TRACK_OFF`
//!   sending the motors nothing; pulses dropped as Idle without tracking; a
//!   timed pulse restarting its motor when it ends, even after tracking off or
//!   a stop, and holding up the status reports until then; a requested
//!   disconnect stopping both axes; a link error leaving the motors running
//!   and the driver reconnecting after [`RECONNECT`]; home written after the
//!   mount lost power; coordinates out of range ignored; the park switch
//!   defined with neither member on and then set from what was saved; a go-to
//!   refused with Alert, and tracking on refused, while parked; the sync point
//!   count and delta.
//!
//! These are the fake's own and are not confirmed against a driver or a mount:
//!
//! - a filter move takes [`FILTER_MOVE`], and so does the wheel's first
//!   report of its slot after a connect;
//! - a new exposure replaces a running one;
//! - a temperature is reached after [`COOL_TIME`], at once if the cooler is
//!   on and already there; a gain or offset out of range is answered with
//!   Alert and changes nothing; the image can be made to follow Ok;
//! - any other writable property takes the values sent and answers Ok;
//! - the mount polls every [`MOUNT_POLL`] and every go-to takes
//!   [`GOTO_TIME`], during which the position and pier side stay as they were
//!   and then change at once, with no second correcting slew;
//! - parked and the sync data are what a test scripted, from the next connect
//!   on; a restarted driver keeps the first and has none of the second;
//! - a sync, a park command, a track change during a go-to and a guide time
//!   out of range are answered with Alert and move nothing;
//! - every connect of the mount defines its settings at their defaults;
//! - while the mount is not connected, a property a test defines on it is
//!   treated like any other and moves nothing.
//!
//! Not modeled: the southern hemisphere, the driver's RA and horizon limits,
//! manual motion, what sync data does to positions, track modes and rates,
//! guide rates as properties, and saved driver settings. A value a test writes to a property
//! the mount reports is replaced by its next report.

mod blob;
mod property;
mod server;
mod xml;

pub use property::{CAMERA, FILTER_WHEEL, Kind, MOUNT, Member, Property, State};
pub use server::{
    COOL_TIME, FILTER_MOVE, FakeIndiServer, GOTO_TIME, MOUNT_POLL, PULSE_TIMER_LIMIT_MS, RECONNECT,
    Received,
};
pub use xml::Element;
