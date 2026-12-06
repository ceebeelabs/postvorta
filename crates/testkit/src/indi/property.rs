//! Properties and the messages that describe them.

use super::xml::escape;

/// The camera's device name.
pub const CAMERA: &str = "Fake Camera";
/// The filter wheel's device name.
pub const FILTER_WHEEL: &str = "Fake Filter Wheel";
/// The mount's device name.
pub const MOUNT: &str = "Fake Mount";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Text,
    Number,
    Switch,
    Light,
    Blob,
}

impl Kind {
    fn tag(self) -> &'static str {
        match self {
            Self::Text => "Text",
            Self::Number => "Number",
            Self::Switch => "Switch",
            Self::Light => "Light",
            Self::Blob => "BLOB",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Idle,
    Ok,
    Busy,
    Alert,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Member {
    pub name: String,
    pub value: String,
    /// Minimum, maximum and step; used by number members only.
    pub range: (f64, f64, f64),
}

impl Member {
    pub fn new(name: &str, value: &str) -> Self {
        Self {
            name: name.to_string(),
            value: value.to_string(),
            range: (0.0, 0.0, 0.0),
        }
    }

    fn ranged(name: &str, value: &str, range: (f64, f64, f64)) -> Self {
        Self {
            range,
            ..Self::new(name, value)
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Property {
    pub device: String,
    pub name: String,
    pub kind: Kind,
    /// `ro`, `wo` or `rw`; not sent for lights.
    pub perm: &'static str,
    /// Sent for switches only.
    pub rule: &'static str,
    pub state: State,
    pub members: Vec<Member>,
}

impl Property {
    /// A property in the Idle state.
    pub fn new(
        device: &str,
        name: &str,
        kind: Kind,
        perm: &'static str,
        members: Vec<Member>,
    ) -> Self {
        Self {
            device: device.to_string(),
            name: name.to_string(),
            kind,
            perm,
            rule: "OneOfMany",
            state: State::Idle,
            members,
        }
    }

    pub(super) fn set_value(&mut self, member: &str, value: &str) {
        if let Some(found) = self.members.iter_mut().find(|m| m.name == member) {
            found.value = value.to_string();
        }
    }

    pub(super) fn definition(&self) -> Vec<u8> {
        let tag = self.kind.tag();
        let mut attributes = String::new();
        if self.kind != Kind::Light {
            attributes = format!(" perm=\"{}\"", self.perm);
        }
        if self.kind == Kind::Switch {
            attributes.push_str(&format!(" rule=\"{}\"", self.rule));
        }
        let members: String = self
            .members
            .iter()
            .map(|member| {
                let name = escape(&member.name);
                match self.kind {
                    Kind::Blob => format!("  <defBLOB name=\"{name}\"/>\n"),
                    Kind::Number => {
                        let (min, max, step) = member.range;
                        format!(
                            "  <defNumber name=\"{name}\" format=\"%g\" min=\"{min}\" \
                             max=\"{max}\" step=\"{step}\">\n{}\n  </defNumber>\n",
                            escape(&member.value)
                        )
                    }
                    _ => format!(
                        "  <def{tag} name=\"{name}\">\n{}\n  </def{tag}>\n",
                        escape(&member.value)
                    ),
                }
            })
            .collect();
        self.vector("def", &attributes, &members)
    }

    /// A `set` message with every member. Not used for BLOBs.
    pub(super) fn update(&self) -> Vec<u8> {
        let tag = self.kind.tag();
        let members: String = self
            .members
            .iter()
            .map(|member| {
                format!(
                    "  <one{tag} name=\"{}\">\n{}\n  </one{tag}>\n",
                    escape(&member.name),
                    escape(&member.value)
                )
            })
            .collect();
        self.vector("set", "", &members)
    }

    fn vector(&self, verb: &str, attributes: &str, members: &str) -> Vec<u8> {
        let tag = self.kind.tag();
        format!(
            "<{verb}{tag}Vector device=\"{}\" name=\"{}\" state=\"{:?}\"{attributes}>\n\
             {members}</{verb}{tag}Vector>\n",
            escape(&self.device),
            escape(&self.name),
            self.state,
        )
        .into_bytes()
    }
}

pub(super) fn connection(device: &str) -> Property {
    Property::new(
        device,
        "CONNECTION",
        Kind::Switch,
        "rw",
        vec![
            Member::new("CONNECT", "Off"),
            Member::new("DISCONNECT", "On"),
        ],
    )
}

/// What a device is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Class {
    Camera,
    FilterWheel,
    Mount,
}

impl Class {
    /// `DRIVER_INTERFACE` as the base classes of INDI v2.2.6 number it; the
    /// mount's driver also takes guide pulses.
    fn interface(self) -> &'static str {
        match self {
            Self::Camera => "2",
            Self::FilterWheel => "16",
            Self::Mount => "5",
        }
    }
}

/// One device the server knows.
#[derive(Debug, Clone)]
pub(super) struct Device {
    pub name: String,
    pub class: Class,
    /// Published while connected, if there is one.
    pub serial: Option<String>,
}

impl Device {
    pub fn new(name: &str, class: Class) -> Self {
        Self {
            name: name.to_string(),
            class,
            serial: None,
        }
    }

    /// What exists before any client connects the device.
    pub fn at_start(&self) -> Vec<Property> {
        let mut info = Property::new(
            &self.name,
            "DRIVER_INFO",
            Kind::Text,
            "ro",
            vec![Member::new("DRIVER_INTERFACE", self.class.interface())],
        );
        info.state = State::Idle;
        vec![connection(&self.name), info]
    }
}

pub(super) fn devices_at_start() -> Vec<Device> {
    vec![
        Device::new(CAMERA, Class::Camera),
        Device::new(FILTER_WHEEL, Class::FilterWheel),
        Device::new(MOUNT, Class::Mount),
    ]
}

/// What a device defines when it is connected and deletes when disconnected.
pub(super) fn when_connected(device: &Device) -> Vec<Property> {
    let name = &device.name;
    let mut properties = match device.class {
        Class::Camera => {
            let mut properties = vec![Property::new(
                name,
                "CCD_EXPOSURE",
                Kind::Number,
                "rw",
                vec![Member::ranged(
                    "CCD_EXPOSURE_VALUE",
                    "0",
                    (0.01, 3600.0, 1.0),
                )],
            )];
            properties.extend(camera(name));
            // Last, so that a client that has it has the others.
            properties.push(Property::new(
                name,
                "CCD1",
                Kind::Blob,
                "ro",
                vec![Member::new("CCD1", "")],
            ));
            properties
        }
        Class::FilterWheel => vec![
            Property::new(
                name,
                "FILTER_SLOT",
                Kind::Number,
                "rw",
                vec![Member::ranged("FILTER_SLOT_VALUE", "1", (1.0, 3.0, 1.0))],
            ),
            Property::new(
                name,
                "FILTER_NAME",
                Kind::Text,
                "rw",
                vec![
                    Member::new("FILTER_SLOT_NAME_1", "Red"),
                    Member::new("FILTER_SLOT_NAME_2", "Green"),
                    Member::new("FILTER_SLOT_NAME_3", "Blue"),
                ],
            ),
        ],
        Class::Mount => mount(),
    };
    // Where the ZWO drivers publish theirs (docs/01-indi.md, "Serial number").
    if let Some(serial) = &device.serial {
        properties.push(Property::new(
            name,
            "Serial Number",
            Kind::Text,
            "ro",
            vec![Member::new("SN", serial)],
        ));
    }
    properties
}

/// What the camera adapter reads and commands besides the exposure and the
/// image, under the names of `indiccd.cpp` at v2.2.6 (fast exposure included) and of the ZWO driver
/// (`asi_base.cpp`) for `CCD_COOLER`, `CCD_VIDEO_FORMAT`, `CCD_CONTROLS` and
/// `FLIP`. The sensor is as large as the default image.
fn camera(device: &str) -> Vec<Property> {
    let switch = |name: &str, perm, rule, members: &[(&str, &str)]| Property {
        rule,
        ..Property::new(
            device,
            name,
            Kind::Switch,
            perm,
            members.iter().map(|(m, v)| Member::new(m, v)).collect(),
        )
    };
    let one_of = |name: &str, members: &[(&str, &str)]| switch(name, "rw", "OneOfMany", members);
    type Number<'a> = (&'a str, &'a str, (f64, f64, f64));
    let numbers = |name: &str, perm, members: &[Number]| {
        let members = members
            .iter()
            .map(|&(m, value, range)| Member::ranged(m, value, range))
            .collect();
        Property::new(device, name, Kind::Number, perm, members)
    };
    let pixels = (0.0, 16000.0, 0.0);
    let size = (1.0, 40.0, 0.0);
    vec![
        switch("CCD_ABORT_EXPOSURE", "rw", "AtMostOne", &[("ABORT", "Off")]),
        one_of(
            "CCD_FRAME_TYPE",
            &[
                ("FRAME_LIGHT", "On"),
                ("FRAME_BIAS", "Off"),
                ("FRAME_DARK", "Off"),
                ("FRAME_FLAT", "Off"),
            ],
        ),
        one_of(
            "CCD_TRANSFER_FORMAT",
            &[("FORMAT_FITS", "On"), ("FORMAT_NATIVE", "Off")],
        ),
        one_of(
            "CCD_COMPRESSION",
            &[("INDI_ENABLED", "Off"), ("INDI_DISABLED", "On")],
        ),
        one_of(
            "UPLOAD_MODE",
            &[
                ("UPLOAD_CLIENT", "On"),
                ("UPLOAD_LOCAL", "Off"),
                ("UPLOAD_BOTH", "Off"),
            ],
        ),
        one_of(
            "CCD_VIDEO_FORMAT",
            &[("ASI_IMG_RAW8", "Off"), ("ASI_IMG_RAW16", "On")],
        ),
        numbers(
            "CCD_INFO",
            "ro",
            &[
                ("CCD_MAX_X", "4", pixels),
                ("CCD_MAX_Y", "4", pixels),
                ("CCD_PIXEL_SIZE", "3.8", size),
                ("CCD_PIXEL_SIZE_X", "3.8", size),
                ("CCD_PIXEL_SIZE_Y", "3.8", size),
                ("CCD_BITSPERPIXEL", "16", (8.0, 64.0, 0.0)),
            ],
        ),
        numbers(
            "CCD_FRAME",
            "rw",
            &[
                ("X", "0", pixels),
                ("Y", "0", pixels),
                ("WIDTH", "4", pixels),
                ("HEIGHT", "4", pixels),
            ],
        ),
        numbers(
            "CCD_BINNING",
            "rw",
            &[
                ("HOR_BIN", "1", (1.0, 4.0, 1.0)),
                ("VER_BIN", "1", (1.0, 4.0, 1.0)),
            ],
        ),
        numbers(
            "CCD_TEMPERATURE",
            "rw",
            &[("CCD_TEMPERATURE_VALUE", "20", (-50.0, 50.0, 0.0))],
        ),
        numbers(
            "CCD_TEMP_RAMP",
            "rw",
            &[
                ("RAMP_SLOPE", "0", (0.0, 30.0, 1.0)),
                ("RAMP_THRESHOLD", "0.2", (0.1, 2.0, 0.1)),
            ],
        ),
        switch(
            "CCD_COOLER",
            "wo",
            "OneOfMany",
            &[("COOLER_ON", "Off"), ("COOLER_OFF", "On")],
        ),
        numbers(
            "CCD_CONTROLS",
            "rw",
            &[
                ("Gain", "0", (0.0, 600.0, 1.0)),
                ("Offset", "8", (0.0, 100.0, 1.0)),
                ("BandWidth", "40", (40.0, 100.0, 1.0)),
            ],
        ),
        one_of(
            "CCD_FAST_TOGGLE",
            &[("INDI_ENABLED", "Off"), ("INDI_DISABLED", "On")],
        ),
        numbers(
            "CCD_FAST_COUNT",
            "rw",
            &[("FRAMES", "1", (0.0, 100_000.0, 1.0))],
        ),
        switch(
            "FLIP",
            "rw",
            "AnyOfMany",
            &[("FLIP_HORIZONTAL", "Off"), ("FLIP_VERTICAL", "Off")],
        ),
    ]
}

fn switch(name: &str, perm: &'static str, members: &[(&str, &str)]) -> Property {
    let members = members.iter().map(|(m, v)| Member::new(m, v)).collect();
    Property::new(MOUNT, name, Kind::Switch, perm, members)
}

fn numbers(name: &str, perm: &'static str, members: &[(&str, (f64, f64, f64))]) -> Property {
    let members = members
        .iter()
        .map(|&(m, range)| Member::ranged(m, "0", range))
        .collect();
    Property::new(MOUNT, name, Kind::Number, perm, members)
}

/// The values a driver holds before its first read of the controller.
fn motor_status(name: &str, axis: &str) -> Property {
    let members = ["Initialized", "Running", "Goto", "Forward", "Highspeed"]
        .iter()
        .map(|light| {
            let value = if *light == "Initialized" {
                "Alert"
            } else {
                "Idle"
            };
            Member::new(&format!("{axis}{light}"), value)
        })
        .collect();
    Property::new(MOUNT, name, Kind::Light, "ro", members)
}

/// The part of the EQMod driver's properties that the fake models.
fn mount() -> Vec<Property> {
    let guide = (0.0, 60000.0, 100.0);
    let off = [("PIER_WEST", "Off"), ("PIER_EAST", "Off")];
    vec![
        switch(
            "ON_COORD_SET",
            "rw",
            &[("TRACK", "On"), ("SLEW", "Off"), ("SYNC", "Off")],
        ),
        numbers(
            "EQUATORIAL_EOD_COORD",
            "rw",
            &[("RA", (0.0, 24.0, 0.0)), ("DEC", (-90.0, 90.0, 0.0))],
        ),
        Property {
            rule: "AtMostOne",
            ..switch("TELESCOPE_ABORT_MOTION", "rw", &[("ABORT", "Off")])
        },
        switch(
            "TELESCOPE_TRACK_STATE",
            "rw",
            &[("TRACK_ON", "Off"), ("TRACK_OFF", "On")],
        ),
        // Neither, until the driver has loaded what it saved.
        switch(
            "TELESCOPE_PARK",
            "rw",
            &[("PARK", "Off"), ("UNPARK", "Off")],
        ),
        Property {
            rule: "AtMostOne",
            ..switch("TELESCOPE_PIER_SIDE", "ro", &off)
        },
        numbers(
            "TELESCOPE_TIMED_GUIDE_NS",
            "rw",
            &[("TIMED_GUIDE_N", guide), ("TIMED_GUIDE_S", guide)],
        ),
        numbers(
            "TELESCOPE_TIMED_GUIDE_WE",
            "rw",
            &[("TIMED_GUIDE_W", guide), ("TIMED_GUIDE_E", guide)],
        ),
        numbers("TIME_LST", "ro", &[("LST", (0.0, 24.0, 0.0))]),
        motor_status("RASTATUS", "RA"),
        motor_status("DESTATUS", "DE"),
        numbers(
            "ALIGNCOUNT",
            "ro",
            &[
                ("ALIGNCOUNT_POINTS", (0.0, 10000.0, 1.0)),
                ("ALIGNCOUNT_TRIANGLES", (0.0, 1_000_000.0, 1.0)),
            ],
        ),
        numbers(
            "STANDARDSYNC",
            "ro",
            &[
                ("STANDARDSYNC_RA", (0.0, 24.0, 0.0)),
                ("STANDARDSYNC_DE", (-90.0, 90.0, 0.0)),
            ],
        ),
        switch(
            "TARGETPIERSIDE",
            "rw",
            &[("AUTO", "On"), ("PIER_WEST", "Off"), ("PIER_EAST", "Off")],
        ),
    ]
}
