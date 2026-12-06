//! The commands to the mount. Only the motion gate holds one (ADR 0029).
//!
//! The property and member names follow the same reading of the INDI
//! telescope base class at v2.2.6 and of indi-eqmod as [`IndiMountStatus`]
//! (see its module), none of it run on a mount.
//!
//! [`IndiMountStatus`]: crate::IndiMountStatus

use std::time::Duration;

use postvorta_model::{Link, MountControl, OfDate, Outcome, Tracking};

use crate::connection;
use crate::{Command, DeviceHandle};

const TRACK: &str = "TELESCOPE_TRACK_STATE";
const ABORT: &str = "TELESCOPE_ABORT_MOTION";
const POSITION: &str = "EQUATORIAL_EOD_COORD";
const ON_COORD_SET: &str = "ON_COORD_SET";

/// How long each command of the mount may take. No figure is measured on
/// hardware, so there is no default.
#[derive(Clone, Copy, Debug)]
pub struct MountDeadlines {
    pub connect: Duration,
    /// Each of the two messages of a go-to waits this long for its answer.
    pub goto: Duration,
    pub tracking: Duration,
    pub abort: Duration,
}

/// Sends to the mount and to nothing else. It takes the device's one send
/// handle, so nothing else can command the mount.
pub struct IndiMountControl {
    handle: DeviceHandle,
    deadlines: MountDeadlines,
}

impl IndiMountControl {
    pub fn new(handle: DeviceHandle, deadlines: MountDeadlines) -> Self {
        Self { handle, deadlines }
    }
}

impl MountControl for IndiMountControl {
    /// `Done` only if the device then reads connected: an Ok can be the
    /// answer to another client's command.
    async fn connect(&self) -> Outcome {
        let outcome = connection::connect(&self.handle, self.deadlines.connect).await;
        let link = self
            .handle
            .client()
            .snapshot()
            .device_link(self.handle.device());
        let connected = link.settled() == Some(&Link::Connected);
        match outcome {
            Outcome::Done if !connected => Outcome::Unknown(
                "the device answered Ok but does not report that it is connected".to_string(),
            ),
            outcome => outcome,
        }
    }

    /// Asks the driver to track after the slew, then sends the coordinates.
    /// The coordinates are not sent unless the first answer is Ok. Whether the
    /// slew arrived is for the reports to show.
    async fn goto(&self, target: OfDate) -> Outcome {
        let meaning = Command::Switch(vec![("TRACK".to_string(), true)]);
        let first = self
            .handle
            .send(ON_COORD_SET, meaning, self.deadlines.goto)
            .await;
        if first != Outcome::Done {
            return first;
        }
        let coordinates = Command::Number(vec![
            ("RA".to_string(), target.ra().get()),
            ("DEC".to_string(), target.dec().get()),
        ]);
        self.handle
            .send(POSITION, coordinates, self.deadlines.goto)
            .await
    }

    /// The EQMod driver never answers tracking on with Ok, so this ends
    /// Unknown there; the mount's reports show what happened.
    async fn set_tracking(&self, tracking: Tracking) -> Outcome {
        let member = match tracking {
            Tracking::On => "TRACK_ON",
            Tracking::Off => "TRACK_OFF",
        };
        let command = Command::Switch(vec![(member.to_string(), true)]);
        self.handle
            .send(TRACK, command, self.deadlines.tracking)
            .await
    }

    async fn abort(&self) -> Outcome {
        let command = Command::Switch(vec![("ABORT".to_string(), true)]);
        self.handle.send(ABORT, command, self.deadlines.abort).await
    }
}
