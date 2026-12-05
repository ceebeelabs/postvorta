//! Properties and the messages that describe them.

use super::xml::escape;

/// The camera's device name.
pub const CAMERA: &str = "Fake Camera";
/// The filter wheel's device name.
pub const FILTER_WHEEL: &str = "Fake Filter Wheel";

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
            attributes.push_str(" rule=\"OneOfMany\"");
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

fn connection(device: &str) -> Property {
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

/// What exists before any client connects a device.
pub(super) fn at_start() -> Vec<Property> {
    vec![connection(CAMERA), connection(FILTER_WHEEL)]
}

/// What a device defines when it is connected and deletes when disconnected.
pub(super) fn when_connected(device: &str) -> Vec<Property> {
    match device {
        CAMERA => vec![
            Property::new(
                CAMERA,
                "CCD_EXPOSURE",
                Kind::Number,
                "rw",
                vec![Member::ranged(
                    "CCD_EXPOSURE_VALUE",
                    "0",
                    (0.01, 3600.0, 1.0),
                )],
            ),
            Property::new(
                CAMERA,
                "CCD1",
                Kind::Blob,
                "ro",
                vec![Member::new("CCD1", "")],
            ),
        ],
        FILTER_WHEEL => vec![
            Property::new(
                FILTER_WHEEL,
                "FILTER_SLOT",
                Kind::Number,
                "rw",
                vec![Member::ranged("FILTER_SLOT_VALUE", "1", (1.0, 3.0, 1.0))],
            ),
            Property::new(
                FILTER_WHEEL,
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
        _ => Vec::new(),
    }
}
