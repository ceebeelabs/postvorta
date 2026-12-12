//! What the camera's properties read as.

use postvorta_model::{Bayer, CameraReport, CoolerState, FrameSize, PixelSize, Reading};

use super::{EXPOSURE, IndiCamera};
use crate::mount::chosen;
use crate::roles::serial_reading;
use crate::state::{LightState, Property, Value, read};
use crate::{Client, Snapshot};

pub(super) const TEMPERATURE: (&str, &str) = ("CCD_TEMPERATURE", "CCD_TEMPERATURE_VALUE");
pub(super) const COOLER: &str = "CCD_COOLER";
pub(super) const CONTROLS: &str = "CCD_CONTROLS";
pub(super) const INFO: &str = "CCD_INFO";
const RAMP: (&str, &str) = ("CCD_TEMP_RAMP", "RAMP_THRESHOLD");
const BAYER: &str = "CCD_CFA";

/// The camera's properties the adapter reads, commands, checks or ignores on
/// purpose. Any other property of the device is listed in the report.
const KNOWN: &[&str] = &[
    "CONNECTION",
    "DRIVER_INFO",
    "DRIVER_INTERFACE",
    "Serial Number",
    "CCD1",
    "CCD_EXPOSURE",
    "CCD_ABORT_EXPOSURE",
    "CCD_FRAME_TYPE",
    "CCD_TRANSFER_FORMAT",
    "CCD_COMPRESSION",
    "UPLOAD_MODE",
    "CCD_VIDEO_FORMAT",
    "CCD_INFO",
    "CCD_FRAME",
    "CCD_BINNING",
    "CCD_TEMPERATURE",
    "CCD_TEMP_RAMP",
    "CCD_COOLER",
    "CCD_CONTROLS",
    "CCD_CFA",
    "FLIP",
    super::setup::FAST_TOGGLE,
    super::setup::FAST_COUNT,
];

fn number(property: &Property, member: &str) -> Option<f64> {
    match property.value(member)? {
        Value::Number(number) => Some(*number),
        _ => None,
    }
}

/// A whole number of pixels. The base driver defines its sizes as zero until
/// the camera has said.
pub(super) fn pixels(property: &Property, member: &str) -> Option<u32> {
    let value = number(property, member)?;
    let whole = value.fract() == 0.0 && value >= 1.0 && value <= f64::from(u32::MAX);
    // Exact: a whole number in the range of the type.
    whole.then_some(value as u32)
}

fn size(property: &Property) -> Option<FrameSize> {
    Some(FrameSize {
        width: pixels(property, "CCD_MAX_X")?,
        height: pixels(property, "CCD_MAX_Y")?,
    })
}

fn pixel_size(property: &Property) -> Option<PixelSize> {
    let side = |member| number(property, member).filter(|um| *um > 0.0);
    Some(PixelSize {
        x_um: side("CCD_PIXEL_SIZE_X")?,
        y_um: side("CCD_PIXEL_SIZE_Y")?,
    })
}

fn bayer(property: &Property) -> Option<Bayer> {
    let text = |member| match property.value(member)? {
        Value::Text(text) if !text.is_empty() => Some(text),
        _ => None,
    };
    Some(Bayer {
        pattern: text("CFA_TYPE")?.clone(),
        x_offset: text("CFA_OFFSET_X")?.parse().ok()?,
        y_offset: text("CFA_OFFSET_Y")?.parse().ok()?,
    })
}

fn exposure_reading(snapshot: &Snapshot, device: &str) -> Reading<f64> {
    snapshot.number(device, EXPOSURE.0, EXPOSURE.1)
}

/// The base driver defines the temperature as an Idle 0 before the camera has
/// been read, so that is not a value.
fn temperature(snapshot: &Snapshot, device: &str) -> Reading<f64> {
    snapshot.whole(device, TEMPERATURE.0, |property| {
        let value = number(property, TEMPERATURE.1)?;
        let unread = property.state == Some(LightState::Idle) && value == 0.0;
        (!unread).then_some(value)
    })
}

/// The ZWO driver leaves the cooler switch Busy for as long as the cooler is
/// on, so Busy with it on says that it is on and not that something is in
/// progress.
fn cooler(snapshot: &Snapshot, device: &str) -> Reading<CoolerState> {
    let mut property = match snapshot.property(device, COOLER) {
        Ok(property) => property.clone(),
        Err(why) => return Reading::Unknown(why),
    };
    let meanings = [
        ("COOLER_ON", CoolerState::On),
        ("COOLER_OFF", CoolerState::Off),
    ];
    let cooler = chosen(&property, &meanings);
    if property.state == Some(LightState::Busy) && cooler == Some(CoolerState::On) {
        property.state = Some(LightState::Ok);
    }
    read(&property, cooler)
}

/// The device's properties that are in none of [`KNOWN`].
fn unattributed(snapshot: &Snapshot, device: &str) -> Vec<String> {
    // The map is ordered by device and then name.
    let found = snapshot.properties.keys();
    let ours = found.filter(|(d, _)| d == device).map(|(_, name)| name);
    ours.filter(|name| !KNOWN.contains(&name.as_str()))
        .cloned()
        .collect()
}

/// Every reading is taken from one snapshot.
fn report(snapshot: &Snapshot, device: &str) -> CameraReport {
    CameraReport {
        connection: snapshot.device_link(device),
        serial: serial_reading(snapshot, device),
        size: snapshot.whole(device, INFO, size),
        pixel_size: snapshot.whole(device, INFO, pixel_size),
        bayer: snapshot.whole(device, BAYER, bayer),
        gain: snapshot.number(device, CONTROLS, "Gain"),
        offset: snapshot.number(device, CONTROLS, "Offset"),
        gain_range: snapshot.range(device, CONTROLS, "Gain"),
        offset_range: snapshot.range(device, CONTROLS, "Offset"),
        temperature_celsius: temperature(snapshot, device),
        cooler: cooler(snapshot, device),
        exposure_seconds: exposure_reading(snapshot, device),
        exposure_range: snapshot.range(device, EXPOSURE.0, EXPOSURE.1),
        unattributed: unattributed(snapshot, device),
    }
}

/// Reads the camera. It holds no send handle, so it cannot command it.
pub struct IndiCameraStatus {
    client: Client,
    device: String,
}

impl IndiCameraStatus {
    pub fn new(client: Client, device: &str) -> Self {
        Self {
            client,
            device: device.to_string(),
        }
    }

    /// What [`Camera::report`](postvorta_model::Camera::report) says.
    pub fn report(&self) -> CameraReport {
        report(&self.client.snapshot(), &self.device)
    }
}

impl IndiCamera {
    pub(super) fn exposure_reading(&self, snapshot: &Snapshot) -> Reading<f64> {
        exposure_reading(snapshot, self.handle.device())
    }

    pub(super) fn temperature(&self, snapshot: &Snapshot) -> Reading<f64> {
        temperature(snapshot, self.handle.device())
    }

    pub(super) fn cooler(&self, snapshot: &Snapshot) -> Reading<CoolerState> {
        cooler(snapshot, self.handle.device())
    }

    pub(super) fn ramp_threshold(&self, snapshot: &Snapshot) -> Reading<f64> {
        snapshot.number(self.handle.device(), RAMP.0, RAMP.1)
    }

    pub(super) fn read(&self, snapshot: &Snapshot) -> CameraReport {
        report(snapshot, self.handle.device())
    }
}
