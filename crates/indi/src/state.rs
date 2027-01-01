//! What the server reported, and what that makes readable.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use postvorta_model::{IdleOrOk, Link as DeviceLink, NumberRange, Reading, Shown, Why};
use tokio::time::Instant;

use crate::element::{Child, Element};

/// The state of one light. A light's state is its value; the state of the
/// vector around it is a separate thing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LightState {
    Idle,
    Ok,
    Busy,
    Alert,
}

/// `None` for anything but the four names of the protocol.
fn light(text: &str) -> Option<LightState> {
    match text {
        "Idle" => Some(LightState::Idle),
        "Ok" => Some(LightState::Ok),
        "Busy" => Some(LightState::Busy),
        "Alert" => Some(LightState::Alert),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Text,
    Number,
    Switch,
    Light,
    Blob,
}

impl Kind {
    pub fn tag(self) -> &'static str {
        match self {
            Self::Text => "Text",
            Self::Number => "Number",
            Self::Switch => "Switch",
            Self::Light => "Light",
            Self::Blob => "BLOB",
        }
    }

    fn from_tag(tag: &str) -> Option<Self> {
        [
            Self::Text,
            Self::Number,
            Self::Switch,
            Self::Light,
            Self::Blob,
        ]
        .into_iter()
        .find(|kind| kind.tag() == tag)
    }

    /// `None` if the text does not say what the value is. A number is read
    /// only in decimal form.
    fn value(self, text: &str) -> Option<Value> {
        match self {
            Self::Text => Some(Value::Text(text.to_string())),
            Self::Number => text
                .parse::<f64>()
                .ok()
                .filter(|n| n.is_finite())
                .map(Value::Number),
            Self::Switch => match text {
                "On" => Some(Value::Switch(true)),
                "Off" => Some(Value::Switch(false)),
                _ => None,
            },
            Self::Light => light(text).map(Value::Light),
            Self::Blob => None,
        }
    }
}

#[derive(Clone)]
pub(crate) enum Value {
    Text(String),
    Number(f64),
    Switch(bool),
    Light(LightState),
}

/// Text is left out: it can be a serial number, which no log may hold.
impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Text(_) => f.write_str("Text(..)"),
            Self::Number(number) => write!(f, "Number({number})"),
            Self::Switch(on) => write!(f, "Switch({on})"),
            Self::Light(state) => write!(f, "Light({state:?})"),
        }
    }
}

/// A command the device has not answered with a final state.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Pending {
    pub deadline: Instant,
    /// The device has reported the property's state since: Busy in an update,
    /// or a definition that came after the deadline.
    pub reported: bool,
    /// The command is a go-to's coordinates: an Idle or Ok update before the
    /// device has reported Busy is not its answer. The driver sends position
    /// updates with the state of its tracking, Idle when stopped and Ok when
    /// tracking, and answers a go-to it accepts with Busy (docs/02-mount.md,
    /// "Go-to answers").
    pub busy_first: bool,
    /// The command is a cooler target: the device answers it Busy and keeps
    /// the property Busy until the target is reached, so a Busy update after
    /// the command is its answer (docs/01-indi.md, "Cooling").
    pub accept_busy: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct Property {
    pub kind: Kind,
    pub writable: bool,
    /// `None` if the state reported is not one of the protocol's.
    pub state: Option<LightState>,
    /// In the order of the definition. `None` is a value that was reported in
    /// a form that cannot be read.
    pub members: Vec<(String, Option<Value>)>,
    /// The ranges of the number members that have one.
    pub ranges: BTreeMap<String, NumberRange>,
    pub pending: Option<Pending>,
    /// Which definition of the snapshot this property's latest one was.
    pub defined: u64,
}

impl Property {
    pub fn has_member(&self, name: &str) -> bool {
        self.members.iter().any(|(n, _)| n == name)
    }

    pub fn value(&self, member: &str) -> Option<&Value> {
        let (_, value) = self.members.iter().find(|(n, _)| n == member)?;
        value.as_ref()
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Link {
    NeverConnected,
    Connected,
    Lost(String),
}

/// What an element did to a property, for whoever waits on a command.
pub(crate) enum Change {
    /// A `set` that carried this state; `None` if it could not be read.
    Set {
        device: String,
        name: String,
        state: Option<LightState>,
        /// A Busy that answers a command sent to accept one.
        accepted: bool,
    },
    /// The property, or the whole device when `name` is `None`, is gone.
    Deleted {
        device: String,
        name: Option<String>,
    },
}

/// Everything the server reported, as it was at one moment. Readings taken
/// from one snapshot belong together.
///
/// A reading is [`Why::NeverReported`] until the property is defined,
/// [`Why::Deleted`] after `delProperty`, [`Why::ConnectionLost`] once the
/// connection is gone, [`Why::Stale`] when a command's deadline passed without
/// any answer, and busy while a command waits for one.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub(crate) link: Link,
    pub(crate) properties: BTreeMap<(String, String), Property>,
    deleted: BTreeSet<(String, Option<String>)>,
    /// Properties with a command that may still be answered at any time, so
    /// that no answer can be attributed. Only a new connection clears it.
    pub(crate) unattributable: BTreeSet<(String, String)>,
    /// How many definitions have been taken in.
    pub(crate) definitions: u64,
    /// How many times the connection to the server was lost before this
    /// snapshot's. Every device was lost with it.
    pub(crate) server_losses: u64,
    /// How many times each device's own connection was lost on this server
    /// connection and the ones before it: `CONNECT` off or unreadable after it was on, or the device
    /// or its `CONNECTION` property deleted.
    device_losses: BTreeMap<String, u64>,
}

impl Snapshot {
    pub(crate) fn new(link: Link) -> Self {
        Self {
            link,
            properties: BTreeMap::new(),
            deleted: BTreeSet::new(),
            unattributable: BTreeSet::new(),
            definitions: 0,
            server_losses: 0,
            device_losses: BTreeMap::new(),
        }
    }

    /// A snapshot of a new state of the link that keeps count of the losses
    /// so far; `lost` is whether the one before it ended in a loss.
    pub(crate) fn after(&self, link: Link, lost: bool) -> Self {
        let mut next = Self::new(link);
        next.server_losses = self.server_losses + u64::from(lost);
        next.device_losses = self.device_losses.clone();
        next
    }

    /// How many times this device's connection was lost, the loss of the
    /// connection to the server included. It only grows, so a loss that is
    /// over before a reader looks still shows as a change.
    pub fn connection_losses(&self, device: &str) -> u64 {
        self.server_losses + self.device_losses.get(device).copied().unwrap_or(0)
    }

    /// The `CONNECT` switch as reported, whatever the state of the property.
    fn connect_on(&self, device: &str) -> Option<bool> {
        let property = self
            .properties
            .get(&(device.to_string(), "CONNECTION".to_string()))?;
        match property.value("CONNECT")? {
            Value::Switch(on) => Some(*on),
            _ => None,
        }
    }

    /// Whether the device has reported Busy for a command to this property
    /// that it has not yet answered.
    pub(crate) fn acknowledged(&self, device: &str, name: &str) -> bool {
        let key = (device.to_string(), name.to_string());
        let property = self.properties.get(&key);
        property
            .and_then(|property| property.pending)
            .is_some_and(|pending| pending.reported)
    }

    /// Whether the connection to the server was up. It says nothing about any
    /// device.
    pub fn is_connected(&self) -> bool {
        matches!(self.link, Link::Connected)
    }

    /// Why the connection was lost, if it was.
    pub fn lost_because(&self) -> Option<&str> {
        match &self.link {
            Link::Lost(why) => Some(why),
            Link::NeverConnected | Link::Connected => None,
        }
    }

    pub fn text(&self, device: &str, property: &str, member: &str) -> Reading<String> {
        self.member(device, property, member, |value| match value {
            Value::Text(text) => Some(text.clone()),
            _ => None,
        })
    }

    pub fn number(&self, device: &str, property: &str, member: &str) -> Reading<f64> {
        self.member(device, property, member, |value| match value {
            Value::Number(number) => Some(*number),
            _ => None,
        })
    }

    /// `true` is On.
    pub fn switch(&self, device: &str, property: &str, member: &str) -> Reading<bool> {
        self.member(device, property, member, |value| match value {
            Value::Switch(on) => Some(*on),
            _ => None,
        })
    }

    pub fn light(&self, device: &str, property: &str, member: &str) -> Reading<LightState> {
        self.member(device, property, member, |value| match value {
            Value::Light(state) => Some(*state),
            _ => None,
        })
    }

    /// The range a number member is reported to have, as its definition or a
    /// later update says. `None` if there is none to go by.
    pub fn range(&self, device: &str, property: &str, member: &str) -> Option<NumberRange> {
        let found = self.property(device, property).ok()?;
        found.ranges.get(member).copied()
    }

    /// The names of a property's members, in the order they were defined.
    pub fn members(&self, device: &str, property: &str) -> Reading<Vec<String>> {
        match self.property(device, property) {
            Ok(found) => read(
                found,
                Some(found.members.iter().map(|(n, _)| n.clone()).collect()),
            ),
            Err(why) => Reading::Unknown(why),
        }
    }

    /// The names of the devices the server has a property of, in name order.
    /// The protocol does not say when the list is complete.
    pub fn devices(&self) -> Result<Vec<String>, Why> {
        match self.link {
            Link::NeverConnected => Err(Why::NeverReported),
            Link::Lost(_) => Err(Why::ConnectionLost),
            Link::Connected => {
                let mut names: Vec<String> =
                    self.properties.keys().map(|(d, _)| d.clone()).collect();
                names.dedup();
                Ok(names)
            }
        }
    }

    pub(crate) fn has_device(&self, device: &str) -> bool {
        self.properties.keys().any(|(d, _)| d == device)
    }

    /// Whether a device is connected: the `CONNECT` switch on in an Ok
    /// property, or off (docs/01-indi.md, "What the camera reports").
    pub(crate) fn device_link(&self, device: &str) -> Reading<DeviceLink> {
        self.whole(device, "CONNECTION", |property| {
            match (property.value("CONNECT")?, property.state?) {
                (Value::Switch(true), LightState::Ok) => Some(DeviceLink::Connected),
                (Value::Switch(false), _) => Some(DeviceLink::Disconnected),
                _ => None,
            }
        })
    }

    /// One value made of a whole property.
    pub(crate) fn whole<T>(
        &self,
        device: &str,
        property: &str,
        pick: impl FnOnce(&Property) -> Option<T>,
    ) -> Reading<T> {
        match self.property(device, property) {
            Ok(found) => read(found, pick(found)),
            Err(why) => Reading::Unknown(why),
        }
    }

    pub(crate) fn property(&self, device: &str, name: &str) -> Result<&Property, Why> {
        match self.link {
            Link::NeverConnected => return Err(Why::NeverReported),
            Link::Lost(_) => return Err(Why::ConnectionLost),
            Link::Connected => {}
        }
        let key = (device.to_string(), name.to_string());
        self.properties.get(&key).ok_or_else(|| {
            let whole = (key.0.clone(), None);
            let one = (key.0.clone(), Some(key.1.clone()));
            if self.deleted.contains(&one) || self.deleted.contains(&whole) {
                Why::Deleted
            } else {
                Why::NeverReported
            }
        })
    }

    pub(crate) fn member<T>(
        &self,
        device: &str,
        property: &str,
        member: &str,
        pick: impl Fn(&Value) -> Option<T>,
    ) -> Reading<T> {
        let found = match self.property(device, property) {
            Ok(found) => found,
            Err(why) => return Reading::Unknown(why),
        };
        let Some((_, value)) = found.members.iter().find(|(n, _)| n == member) else {
            return Reading::Unknown(Why::NeverReported);
        };
        read(found, value.as_ref().and_then(pick))
    }

    /// Takes in one element from the server. Anything that is not a
    /// definition, an update or a deletion changes nothing: unknown elements,
    /// messages and other clients' `new*` echoed by the server among them.
    pub(crate) fn apply(&mut self, element: &Element) -> Option<Change> {
        let device = element.attribute("device")?;
        let was_on = self.connect_on(device) == Some(true);
        let change = self.take(element);
        if was_on && self.connect_on(device) != Some(true) {
            *self.device_losses.entry(device.to_string()).or_insert(0) += 1;
        }
        change
    }

    fn take(&mut self, element: &Element) -> Option<Change> {
        let device = element.attribute("device")?.to_string();
        let name = element.attribute("name").map(str::to_string);
        if element.name == "delProperty" {
            self.delete(&device, name.as_deref());
            return Some(Change::Deleted { device, name });
        }
        let name = name?;
        let vector = element.name.strip_suffix("Vector")?;
        if let Some(kind) = vector.strip_prefix("def").and_then(Kind::from_tag) {
            self.define(device, name, kind, element);
            return None;
        }
        let kind = vector.strip_prefix("set").and_then(Kind::from_tag)?;
        self.set(device, name, kind, element)
    }

    fn define(&mut self, device: String, name: String, kind: Kind, element: &Element) {
        let tag = format!("def{}", kind.tag());
        let mut members: Vec<(String, Option<Value>)> = Vec::new();
        let mut ranges = BTreeMap::new();
        for child in element.children.iter().filter(|c| c.name == tag) {
            let Some(member) = child.attribute("name") else {
                continue;
            };
            if members.iter().all(|(n, _)| n != member) {
                members.push((member.to_string(), kind.value(&child.text)));
                if kind == Kind::Number
                    && let Some(found) = range(child)
                {
                    ranges.insert(member.to_string(), found);
                }
            }
        }
        let key = (device, name);
        // A definition is repeated whenever any client asks for properties,
        // so it does not answer a command: the command stays unanswered.
        let mut pending = self.properties.get(&key).and_then(|old| old.pending);
        if let Some(pending) = &mut pending {
            pending.reported |= Instant::now() >= pending.deadline;
        }
        self.deleted.remove(&(key.0.clone(), Some(key.1.clone())));
        self.definitions += 1;
        let property = Property {
            defined: self.definitions,
            kind,
            writable: matches!(element.attribute("perm"), Some("rw" | "wo")),
            state: element.attribute("state").and_then(light),
            members,
            ranges,
            pending,
        };
        self.properties.insert(key, property);
    }

    fn set(
        &mut self,
        device: String,
        name: String,
        kind: Kind,
        element: &Element,
    ) -> Option<Change> {
        let key = (device, name);
        let property = self.properties.get_mut(&key)?;
        // An absent state means no change.
        let state = element.attribute("state").map(light);
        if property.kind == kind {
            let tag = format!("one{}", kind.tag());
            for child in element.children.iter().filter(|c| c.name == tag) {
                update(property, child);
            }
            if let Some(state) = state {
                property.state = state;
            }
        } else {
            // The update contradicts the definition.
            property.state = None;
        }
        let state = if property.kind == kind { state? } else { None };
        // A position update is not the answer: the wait goes on until the
        // deadline. After it, a fresh report settles the property as for any
        // late answer, and the command's outcome stays Unknown.
        if matches!(state, Some(LightState::Idle | LightState::Ok))
            && property.pending.is_some_and(|pending| {
                pending.busy_first && !pending.reported && Instant::now() < pending.deadline
            })
        {
            return None;
        }
        // An unreadable answer leaves the command unanswered.
        if state.is_none() && property.pending.is_some() {
            self.unattributable.insert(key.clone());
        }
        let mut accepted = false;
        match (state, &mut property.pending) {
            (Some(LightState::Busy), Some(pending))
                if pending.accept_busy && Instant::now() < pending.deadline =>
            {
                // The command is answered; later updates are not its.
                accepted = true;
                property.pending = None;
            }
            (Some(LightState::Busy), Some(pending)) => pending.reported = true,
            (_, pending) => *pending = None,
        }
        Some(Change::Set {
            device: key.0,
            name: key.1,
            state,
            accepted,
        })
    }

    fn delete(&mut self, device: &str, name: Option<&str>) {
        let gone: Vec<(String, String)> = self
            .properties
            .keys()
            .filter(|(d, n)| d == device && name.is_none_or(|name| n == name))
            .cloned()
            .collect();
        for key in gone {
            let removed = self.properties.remove(&key);
            if removed.is_some_and(|property| property.pending.is_some()) {
                self.unattributable.insert(key.clone());
            }
            self.deleted.insert((key.0, Some(key.1)));
        }
        self.deleted
            .insert((device.to_string(), name.map(str::to_string)));
    }
}

fn update(property: &mut Property, child: &Child) {
    let kind = property.kind;
    if let Some(name) = child.attribute("name")
        && let Some((_, value)) = property.members.iter_mut().find(|(n, _)| n == name)
    {
        *value = kind.value(&child.text);
        let ranged = ["min", "max"]
            .iter()
            .any(|end| child.attribute(end).is_some());
        if kind == Kind::Number && ranged {
            match range(child) {
                Some(found) => property.ranges.insert(name.to_string(), found),
                None => property.ranges.remove(name),
            };
        }
    }
}

/// A member's `min` and `max`. `indiapi.h` of INDI v2.2.6 says that both are
/// ignored if they are equal; ends that are missing, unreadable or the wrong
/// way round are no range either.
fn range(child: &Child) -> Option<NumberRange> {
    let end = |name| match Kind::Number.value(child.attribute(name)?)? {
        Value::Number(number) => Some(number),
        _ => None,
    };
    let (min, max) = (end("min")?, end("max")?);
    (min < max).then_some(NumberRange { min, max })
}

/// The reading a property's state makes of one of its values.
pub(crate) fn read<T>(property: &Property, value: Option<T>) -> Reading<T> {
    let shown = |value: Option<T>| value.map_or_else(Shown::nothing, Shown::last);
    if let Some(pending) = property.pending {
        if Instant::now() < pending.deadline {
            return Reading::Busy(shown(value));
        }
        if !pending.reported {
            return Reading::Unknown(Why::Stale);
        }
    }
    let settled = match property.state {
        None => return Reading::Unknown(Why::Unreadable),
        Some(LightState::Busy) => return Reading::Busy(shown(value)),
        Some(LightState::Alert) => return Reading::Alert(shown(value)),
        Some(LightState::Idle) => IdleOrOk::Idle,
        Some(LightState::Ok) => IdleOrOk::Ok,
    };
    match value {
        Some(value) => Reading::reported(value, settled),
        None => Reading::Unknown(Why::Unreadable),
    }
}
