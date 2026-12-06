//! What must hold before an exposure, and what is asked for to make it so.

use postvorta_model::{ExposureRequest, FrameType, Outcome, Reading, Why};

use super::report::{CONTROLS, INFO, pixels};
use super::{EXPOSURE, IndiCamera};
use crate::state::{Property, Value, read};
use crate::{Command, Snapshot};

const FRAME_TYPE: &str = "CCD_FRAME_TYPE";
const GAIN: &str = "Gain";
const OFFSET: &str = "Offset";

/// A switch that must read as `members` say.
struct Switches {
    property: &'static str,
    members: &'static [(&'static str, bool)],
    what: &'static str,
}

/// Asked for if the camera does not report them (ADR 0005).
const REQUESTED: [Switches; 3] = [
    Switches {
        property: "CCD_TRANSFER_FORMAT",
        members: &[("FORMAT_FITS", true)],
        what: "FITS transfer",
    },
    Switches {
        property: "CCD_COMPRESSION",
        members: &[("INDI_DISABLED", true), ("INDI_ENABLED", false)],
        what: "no compression",
    },
    Switches {
        property: "UPLOAD_MODE",
        members: &[("UPLOAD_CLIENT", true)],
        what: "upload to the client",
    },
];

/// Never changed. A flip that is on, or unknown, stops (docs/05-fits.md,
/// section 2).
const CHECKED: [Switches; 2] = [
    Switches {
        property: "FLIP",
        members: &[("FLIP_HORIZONTAL", false), ("FLIP_VERTICAL", false)],
        what: "both flips off",
    },
    Switches {
        property: "CCD_VIDEO_FORMAT",
        members: &[("ASI_IMG_RAW16", true)],
        what: "the 16-bit raw format",
    },
];

/// The base class's fast exposure switch and count (`indiccd.cpp` at v2.2.6;
/// not checked on a camera, and the ZWO driver was not read for an override
/// or a rename). With `INDI_ENABLED` on and a count above one the driver
/// starts the next capture at once, and its extra images arrive unclaimed.
pub(super) const FAST_TOGGLE: &str = "CCD_FAST_TOGGLE";
pub(super) const FAST_COUNT: &str = "CCD_FAST_COUNT";
const FAST_ON: &str = "INDI_ENABLED";

fn frame_type_member(frame_type: FrameType) -> &'static str {
    match frame_type {
        FrameType::Light => "FRAME_LIGHT",
        FrameType::Dark => "FRAME_DARK",
        FrameType::Bias => "FRAME_BIAS",
    }
}

/// Every number of the controls, if each can be read and gain and offset are
/// among them.
fn controls(property: &Property) -> Option<Vec<(String, f64)>> {
    let numbers = property
        .members
        .iter()
        .map(|(name, value)| match value {
            Some(Value::Number(number)) => Some((name.clone(), *number)),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    let has = |wanted| numbers.iter().any(|(name, _)| name == wanted);
    (has(GAIN) && has(OFFSET)).then_some(numbers)
}

impl IndiCamera {
    /// Whether the switches read as wanted, in a settled property.
    fn reads(&self, snapshot: &Snapshot, property: &str, members: &[(&str, bool)]) -> bool {
        members.iter().all(|(member, on)| {
            snapshot
                .switch(self.handle.device(), property, member)
                .settled()
                == Some(on)
        })
    }

    /// A property that is there and not in progress.
    fn at_rest<'a>(&self, snapshot: &'a Snapshot, name: &str) -> Result<&'a Property, String> {
        let device = self.handle.device();
        let property = snapshot
            .property(device, name)
            .map_err(|_| format!("{name} is unknown"))?;
        if matches!(read(property, Some(())), Reading::Busy(_)) {
            return Err(format!("{name} is busy"));
        }
        Ok(property)
    }

    /// Everything about the camera that the adapter does not change, and that
    /// what it does change can be read. Nothing is sent if this fails.
    pub(super) fn ready(&self, snapshot: &Snapshot) -> Result<(), String> {
        let device = self.handle.device();
        if !self.connected(snapshot) {
            return Err("the camera is not reported connected".to_string());
        }
        let key = (device.to_string(), EXPOSURE.0.to_string());
        if snapshot.unattributable.contains(&key) {
            return Err(
                "an exposure command was never answered, so no later answer can be told \
                 apart: reconnect to the server"
                    .to_string(),
            );
        }
        match self.exposure_reading(snapshot) {
            Reading::Settled(_) => {}
            Reading::Busy(_) => return Err("the camera is busy".to_string()),
            Reading::Alert(_) => {
                return Err("the last exposure failed: abort the camera first".to_string());
            }
            Reading::Unknown(_) => {
                return Err("whether the camera is exposing is unknown".to_string());
            }
        }
        for wanted in &CHECKED {
            if !self.reads(snapshot, wanted.property, wanted.members) {
                return Err(format!("the camera does not report {}", wanted.what));
            }
        }
        self.fast_exposure_off(snapshot)?;
        let info = |member: &str| {
            let reading = snapshot.whole(device, INFO, |p| pixels(p, member));
            reading.settled().copied()
        };
        let (Some(width), Some(height)) = (info("CCD_MAX_X"), info("CCD_MAX_Y")) else {
            return Err("the sensor's size is unknown".to_string());
        };
        if info("CCD_BITSPERPIXEL") != Some(16) {
            return Err("the camera does not report 16 bits per pixel".to_string());
        }
        let is = |property: &str, member: &str, wanted: u32| {
            let reading = snapshot.number(device, property, member);
            reading.settled() == Some(&f64::from(wanted))
        };
        if !is("CCD_BINNING", "HOR_BIN", 1) || !is("CCD_BINNING", "VER_BIN", 1) {
            return Err("the camera does not report that it is unbinned".to_string());
        }
        let frame = [("X", 0), ("Y", 0), ("WIDTH", width), ("HEIGHT", height)];
        if !frame.iter().all(|&(m, v)| is("CCD_FRAME", m, v)) {
            return Err("the camera does not report the full frame".to_string());
        }
        for wanted in &REQUESTED {
            self.at_rest(snapshot, wanted.property)?;
        }
        self.at_rest(snapshot, FRAME_TYPE)?;
        let found = self.at_rest(snapshot, CONTROLS)?;
        if controls(found).is_none() {
            return Err("the camera's gain and offset cannot be read".to_string());
        }
        Ok(())
    }

    /// A driver that does not define the fast exposure switch has none to
    /// refuse. One that does must read it settled and off; nothing is sent
    /// to change it.
    fn fast_exposure_off(&self, snapshot: &Snapshot) -> Result<(), String> {
        let device = self.handle.device();
        let defined = snapshot.property(device, FAST_TOGGLE);
        if matches!(defined, Err(Why::NeverReported | Why::Deleted)) {
            return Ok(());
        }
        match snapshot.switch(device, FAST_TOGGLE, FAST_ON).settled() {
            Some(false) => Ok(()),
            Some(true) => Err(format!(
                "fast exposure is on ({FAST_TOGGLE} {FAST_ON}): the driver would send extra \
                 images; turn it off at the driver"
            )),
            None => Err(format!(
                "{FAST_TOGGLE} cannot be read as settled, so whether fast exposure is on \
                 is unknown"
            )),
        }
    }

    fn takes(&self, snapshot: &Snapshot, request: &ExposureRequest) -> bool {
        let reads = |member, wanted: i32| {
            let reading = snapshot.number(self.handle.device(), CONTROLS, member);
            reading.settled() == Some(&f64::from(wanted))
        };
        reads(GAIN, request.gain) && reads(OFFSET, request.offset)
    }

    /// Sends one setting and reads it back. `sent` says whether anything has
    /// been sent for this exposure.
    async fn ask(
        &self,
        property: &str,
        command: Command,
        what: &str,
        sent: &mut bool,
        reads: impl Fn(&Snapshot) -> bool,
    ) -> Result<(), Outcome> {
        let why = |reason: String| format!("no exposure was sent: asking for {what}: {reason}");
        let within = self.deadlines.command;
        let outcome = self.handle.send(property, command, within).await;
        match outcome {
            Outcome::Refused(reason) if !*sent => Err(Outcome::Refused(why(reason))),
            Outcome::Refused(reason) | Outcome::Failed(reason) => Err(Outcome::Failed(why(reason))),
            Outcome::Unknown(reason) => Err(Outcome::Unknown(why(reason))),
            Outcome::Done => {
                *sent = true;
                if reads(&self.snapshot()) {
                    Ok(())
                } else {
                    Err(Outcome::Unknown(why(
                        "the camera answered Ok but does not report it".to_string(),
                    )))
                }
            }
        }
    }

    /// Asks for whatever the camera does not already report.
    pub(super) async fn set_up(
        &self,
        request: &ExposureRequest,
        sent: &mut bool,
    ) -> Result<(), Outcome> {
        for wanted in &REQUESTED {
            if self.reads(&self.snapshot(), wanted.property, wanted.members) {
                continue;
            }
            let members = wanted.members.iter();
            let command = Command::Switch(members.map(|&(m, on)| (m.to_string(), on)).collect());
            self.ask(wanted.property, command, wanted.what, sent, |s| {
                self.reads(s, wanted.property, wanted.members)
            })
            .await?;
        }
        let member = frame_type_member(request.frame_type);
        if !self.reads(&self.snapshot(), FRAME_TYPE, &[(member, true)]) {
            let command = Command::Switch(vec![(member.to_string(), true)]);
            self.ask(FRAME_TYPE, command, "the frame type", sent, |s| {
                self.reads(s, FRAME_TYPE, &[(member, true)])
            })
            .await?;
        }
        let snapshot = self.snapshot();
        if !self.takes(&snapshot, request) {
            // Every member must be sent; the others keep what they read.
            let found = self.at_rest(&snapshot, CONTROLS).ok().and_then(controls);
            let Some(mut numbers) = found else {
                let why = "the camera's gain and offset cannot be read";
                return Err(if *sent {
                    Outcome::Failed(format!("no exposure was sent: {why}"))
                } else {
                    Outcome::Refused(why.to_string())
                });
            };
            for (name, value) in &mut numbers {
                match name.as_str() {
                    GAIN => *value = f64::from(request.gain),
                    OFFSET => *value = f64::from(request.offset),
                    _ => {}
                }
            }
            let command = Command::Number(numbers);
            self.ask(CONTROLS, command, "the gain and offset", sent, |s| {
                self.takes(s, request)
            })
            .await?;
        }
        Ok(())
    }

    /// Everything, as it must read at the moment the exposure is sent.
    pub(super) fn confirm(
        &self,
        snapshot: &Snapshot,
        request: &ExposureRequest,
    ) -> Result<(), String> {
        self.ready(snapshot)?;
        for wanted in &REQUESTED {
            if !self.reads(snapshot, wanted.property, wanted.members) {
                return Err(format!("the camera does not report {}", wanted.what));
            }
        }
        let member = frame_type_member(request.frame_type);
        if !self.reads(snapshot, FRAME_TYPE, &[(member, true)]) {
            return Err("the camera does not report the frame type".to_string());
        }
        if !self.takes(snapshot, request) {
            return Err("the camera does not report the gain and offset".to_string());
        }
        Ok(())
    }
}
