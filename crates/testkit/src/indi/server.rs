//! The sockets, the device behavior and the scripted faults.
//!
//! All state is behind one lock. Nothing writes to a socket while holding it:
//! each connection has a writer thread fed by a channel, so a client that
//! stops reading stalls only itself.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::blob::{self, BlobFault};
use super::property::{self, Class, Device, Kind, MOUNT, Property, State};
use super::xml::{self, Element, Stop, escape};

mod camera;
mod mount;

pub use camera::COOL_TIME;
pub use mount::{GOTO_TIME, MOUNT_POLL, PULSE_TIMER_LIMIT_MS, RECONNECT};

/// How long the filter wheel stays Busy.
pub const FILTER_MOVE: Duration = Duration::from_millis(50);
/// No command a client sends comes near this.
const MAX_MESSAGE: usize = 1024 * 1024;

/// One message from a client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Received {
    /// Connections are numbered from 1 in the order they were accepted.
    pub connection: u64,
    pub element: Element,
}

/// A device, and one of its properties or all of them.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Scope {
    device: String,
    name: Option<String>,
}

impl Scope {
    fn new(device: &str, name: Option<&str>) -> Self {
        Self {
            device: device.to_string(),
            name: name.map(str::to_string),
        }
    }

    fn covers(&self, device: &str, name: &str) -> bool {
        self.device == device && self.name.as_deref().is_none_or(|n| n == name)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BlobMode {
    Never,
    Also,
    Only,
}

enum Outgoing {
    Bytes(Vec<u8>),
    /// Nothing more is written for this long.
    Pause(Duration),
    /// Close once everything queued before this is written.
    Close,
}

/// A device, or one of its properties, that a connection has named.
struct Subscription {
    device: String,
    name: Option<String>,
    blobs: BlobMode,
}

struct Connection {
    id: u64,
    stream: TcpStream,
    queue: Sender<Outgoing>,
    /// Asked for every device with a `getProperties` that named none.
    everything: bool,
    subscriptions: Vec<Subscription>,
    /// Set by an `enableBLOB` without a name.
    blobs: BlobMode,
    /// Stopped inside an image: nothing more is sent.
    muted: bool,
}

impl Connection {
    /// `name` is `None` for a message about a whole device, which a
    /// subscription to one property does not cover.
    fn wants(&self, device: &str, name: Option<&str>) -> bool {
        self.everything
            || self
                .subscriptions
                .iter()
                .any(|s| s.device == device && s.name.as_deref().is_none_or(|n| Some(n) == name))
    }

    /// Any message that names a device subscribes to what it names.
    fn subscribe(&mut self, device: &str, name: Option<&str>) {
        if !self.wants(device, name) {
            self.add(device, name);
        }
    }

    fn add(&mut self, device: &str, name: Option<&str>) {
        self.subscriptions.push(Subscription {
            device: device.to_string(),
            name: name.map(str::to_string),
            blobs: BlobMode::Never,
        });
    }

    /// With a name the mode is that property's. Without one it is the whole
    /// connection's, whatever device the message names, and replaces the mode
    /// of everything subscribed so far.
    fn enable_blobs(&mut self, device: Option<&str>, name: Option<&str>, mode: BlobMode) {
        let Some(name) = name else {
            self.blobs = mode;
            self.subscriptions.iter_mut().for_each(|s| s.blobs = mode);
            return;
        };
        let Some(device) = device else { return };
        let exact = |s: &Subscription| s.device == device && s.name.as_deref() == Some(name);
        if !self.subscriptions.iter().any(exact) {
            self.add(device, Some(name));
        }
        if let Some(found) = self.subscriptions.iter_mut().find(|s| exact(s)) {
            found.blobs = mode;
        }
    }

    /// Only the connection's own mode withholds other messages; a property's
    /// `Only` does not.
    fn takes_other_messages(&self) -> bool {
        self.blobs != BlobMode::Only
    }

    fn takes_blob(&self, device: &str, name: &str) -> bool {
        let mode = self
            .subscriptions
            .iter()
            .find(|s| s.device == device && s.name.as_deref() == Some(name))
            .map_or(self.blobs, |s| s.blobs);
        self.wants(device, Some(name)) && mode != BlobMode::Never
    }

    fn send(&self, bytes: Vec<u8>) {
        if self.muted {
            return;
        }
        // A closed connection is on its way out of the list.
        let _ = self.queue.send(Outgoing::Bytes(bytes));
    }

    /// As [`Self::send`], with `wait` between the first `cut` bytes and the
    /// rest.
    fn send_slowly(&self, mut bytes: Vec<u8>, cut: usize, wait: Duration) {
        if self.muted {
            return;
        }
        let rest = bytes.split_off(cut.min(bytes.len()));
        let _ = self.queue.send(Outgoing::Bytes(bytes));
        let _ = self.queue.send(Outgoing::Pause(wait));
        let _ = self.queue.send(Outgoing::Bytes(rest));
    }

    fn close_now(&self) {
        let _ = self.stream.shutdown(Shutdown::Both);
        let _ = self.queue.send(Outgoing::Close);
    }
}

enum Action {
    ExposureDone,
    /// The image of an exposure that was answered Ok first.
    Image,
    /// One 0.5 °C step of a cooldown: the reading before it, the target,
    /// and the lowest temperature the cooler can reach.
    CoolStep {
        now: f64,
        target: f64,
        floor: Option<f64>,
    },
    FilterArrived(String),
    /// A command whose handling a test delayed.
    Command(Element),
}

struct Job {
    due: Instant,
    device: String,
    name: String,
    action: Action,
}

struct Inner {
    devices: Vec<Device>,
    /// Devices whose connect holds its definitions back until the next
    /// `getProperties` that names them.
    slow: Vec<String>,
    /// Wheels whose next move ends where it started.
    stuck: Vec<String>,
    /// What those devices still have to define.
    held: Vec<Property>,
    properties: Vec<Property>,
    connections: Vec<Connection>,
    accepted: u64,
    received: Vec<Received>,
    malformed: Vec<(u64, &'static str)>,
    jobs: Vec<Job>,
    mount: mount::Mount,
    silenced: Vec<Scope>,
    alerts: Vec<Scope>,
    ignored: Vec<Scope>,
    /// Commands to be acted on late, by how long.
    delayed: Vec<(Scope, Duration)>,
    /// What the next command to a property is answered with, as it stands.
    garbled: Vec<(Scope, Vec<u8>)>,
    blob_fault: Option<BlobFault>,
    /// The next image waits after this many bytes of its message.
    blob_pause: Option<(usize, Duration)>,
    plain_blobs: bool,
    /// Ok is sent first, and the image this much later.
    ok_first: Option<Duration>,
    /// How long a cooldown of 1 °C takes; `COOL_TIME` is for the whole of
    /// one if not set.
    cool_per_degree: Option<Duration>,
    /// The coldest the cooler gets, for a target it cannot reach.
    cooler_floor: Option<f64>,
    /// How many exposures are still taken before one that does not end.
    hang_after: Option<usize>,
    image: Vec<u8>,
    /// The image says what the latest exposure was asked for with.
    follows_the_request: bool,
    /// What the latest exposure was asked for with.
    asked: Option<blob::Asked>,
    stopping: bool,
}

impl Inner {
    fn find(&mut self, device: &str, name: &str) -> Option<&mut Property> {
        self.properties
            .iter_mut()
            .find(|p| p.device == device && p.name == name)
    }

    fn is_silent(&self, device: &str, name: &str) -> bool {
        self.silenced.iter().any(|s| s.covers(device, name))
    }

    /// Sends a message that is not a BLOB to everyone who asked for it.
    fn publish(&self, device: &str, name: Option<&str>, bytes: &[u8]) {
        for connection in &self.connections {
            if connection.wants(device, name) && connection.takes_other_messages() {
                connection.send(bytes.to_vec());
            }
        }
    }

    fn define(&mut self, property: Property) {
        let (device, name) = (property.device.clone(), property.name.clone());
        let bytes = property.definition();
        match self.find(&device, &name) {
            Some(old) => *old = property,
            None => self.properties.push(property),
        }
        if self.is_silent(&device, &name) {
            return;
        }
        self.publish(&device, Some(&name), &bytes);
    }

    fn update(&mut self, device: &str, name: &str, state: State, values: &[(&str, &str)]) {
        let Some(property) = self.find(device, name) else {
            return;
        };
        property.state = state;
        for (member, value) in values {
            property.set_value(member, value);
        }
        let bytes = property.update();
        if property.kind != Kind::Blob && !self.is_silent(device, name) {
            self.publish(device, Some(name), &bytes);
        }
    }

    fn cancel(&mut self, device: &str, name: &str) {
        self.jobs.retain(|j| j.device != device || j.name != name);
    }

    fn delete(&mut self, device: &str, name: Option<&str>) {
        let scope = Scope::new(device, name);
        let before = self.properties.len();
        self.properties
            .retain(|p| !scope.covers(&p.device, &p.name));
        self.jobs.retain(|j| !scope.covers(&j.device, &j.name));
        if self.properties.len() == before || self.is_silent(device, name.unwrap_or_default()) {
            return;
        }
        let attribute = name.map_or_else(String::new, |n| format!(" name=\"{}\"", escape(n)));
        let bytes = format!("<delProperty device=\"{}\"{attribute}/>\n", escape(device));
        self.publish(device, name, bytes.as_bytes());
    }

    fn handle(&mut self, id: u64, element: &Element) {
        let device = element.attribute("device");
        let name = element.attribute("name");
        // `indiserver` passes one client's commands on to the others
        // (`ClInfo::onMessage` at v2.2.6).
        if element.name.starts_with("new")
            && let Some(device) = device
        {
            let bytes = element.to_bytes();
            for other in self.connections.iter().filter(|c| c.id != id) {
                if other.wants(device, name) && other.takes_other_messages() {
                    other.send(bytes.clone());
                }
            }
        }
        let Some(connection) = self.connections.iter_mut().find(|c| c.id == id) else {
            return;
        };
        if let Some(device) = device {
            connection.subscribe(device, name);
        } else if element.name == "getProperties" && connection.subscriptions.is_empty() {
            connection.everything = true;
        }
        match element.name.as_str() {
            "getProperties" => self.get_properties(id, device, name),
            // Answered by the server itself, in the order read, whatever the
            // connection's BLOB mode.
            "pingRequest" => {
                let uid = escape(element.attribute("uid").unwrap_or_default());
                connection.send(format!("<pingReply uid=\"{uid}\"/>\n").into_bytes());
            }
            "enableBLOB" => {
                let mode = match element.text.as_str() {
                    "Never" => BlobMode::Never,
                    "Also" => BlobMode::Also,
                    "Only" => BlobMode::Only,
                    _ => return,
                };
                connection.enable_blobs(device, name, mode);
            }
            "newTextVector" | "newNumberVector" | "newSwitchVector" => {
                if let (Some(device), Some(name)) = (device, name) {
                    self.command(device, name, element);
                }
            }
            _ => {}
        }
    }

    /// The one asking gets the definitions, and `indiserver` hands each one to
    /// every other client that wants it too.
    fn get_properties(&mut self, id: u64, device: Option<&str>, name: Option<&str>) {
        // A driver gets to a request after the connect it is busy with.
        let (due, held): (Vec<Property>, Vec<Property>) = std::mem::take(&mut self.held)
            .into_iter()
            .partition(|p| device == Some(p.device.as_str()));
        self.held = held;
        for property in due {
            self.define(property);
        }
        for property in &self.properties {
            if device.is_some_and(|d| d != property.device)
                || name.is_some_and(|n| n != property.name)
                || self.is_silent(&property.device, &property.name)
            {
                continue;
            }
            for connection in &self.connections {
                let wanted =
                    connection.id == id || connection.wants(&property.device, Some(&property.name));
                if wanted && connection.takes_other_messages() {
                    connection.send(property.definition());
                }
            }
        }
    }

    fn command(&mut self, device: &str, name: &str, element: &Element) {
        self.command_at(device, name, element, false);
    }

    /// `late` is a command that a test delayed, now due.
    fn command_at(&mut self, device: &str, name: &str, element: &Element, late: bool) {
        if self.is_silent(device, name) {
            return;
        }
        let tag = element.name.clone();
        let Some(property) = self.find(device, name) else {
            return;
        };
        let expected = match property.kind {
            Kind::Text => "newTextVector",
            Kind::Number => "newNumberVector",
            Kind::Switch => "newSwitchVector",
            Kind::Light | Kind::Blob => return,
        };
        if tag != expected || property.perm == "ro" {
            return;
        }
        if let Some(at) = self.ignored.iter().position(|s| s.covers(device, name)) {
            self.ignored.remove(at);
            return;
        }
        if !late && let Some(at) = self.delayed.iter().position(|d| d.0.covers(device, name)) {
            let (_, wait) = self.delayed.remove(at);
            self.jobs.push(Job {
                due: Instant::now() + wait,
                device: device.to_string(),
                name: name.to_string(),
                action: Action::Command(element.clone()),
            });
            return;
        }
        if let Some(at) = self.garbled.iter().position(|g| g.0.covers(device, name)) {
            let (_, bytes) = self.garbled.remove(at);
            self.publish(device, Some(name), &bytes);
            return;
        }
        if let Some(at) = self.alerts.iter().position(|s| s.covers(device, name)) {
            self.alerts.remove(at);
            self.cancel(device, name);
            self.update(device, name, State::Alert, &[]);
            return;
        }
        let values: Vec<(&str, &str)> = element
            .children
            .iter()
            .filter_map(|c| Some((c.attribute("name")?, c.text.as_str())))
            .collect();
        if device == MOUNT && self.mount_command(name, &values) {
            return;
        }
        match name {
            "CONNECTION" => self.connect(device, &values),
            "CCD_EXPOSURE" => self.expose(device, &values),
            "CCD_ABORT_EXPOSURE" => self.abort_exposure(device),
            "CCD_TEMPERATURE" => self.cool(device, &values),
            "CCD_COOLER" => self.switch_cooler(device, &values),
            "CCD_CONTROLS" => self.set_controls(device, &values),
            "FILTER_SLOT" => self.move_filter(device, &values),
            _ => {
                // One of many: switching one on switches the others off.
                if tag == "newSwitchVector" && values.iter().any(|(_, v)| *v == "On") {
                    for member in self
                        .find(device, name)
                        .into_iter()
                        .flat_map(|p| &mut p.members)
                    {
                        member.value = "Off".to_string();
                    }
                }
                self.update(device, name, State::Ok, &values);
            }
        }
    }

    /// `value` as a number within the property's declared range.
    fn in_range(&mut self, device: &str, name: &str, value: &str) -> Option<f64> {
        let (min, max, _) = self.find(device, name)?.members.first()?.range;
        value.parse().ok().filter(|v| (min..=max).contains(v))
    }

    fn connect(&mut self, device: &str, values: &[(&str, &str)]) {
        let connect = values.contains(&("CONNECT", "On"));
        if !connect && !values.contains(&("DISCONNECT", "On")) {
            return;
        }
        let (on, off, state) = if connect {
            ("CONNECT", "DISCONNECT", State::Ok)
        } else {
            ("DISCONNECT", "CONNECT", State::Idle)
        };
        let was_connected = self
            .find(device, "CONNECTION")
            .is_some_and(|p| p.state == State::Ok);
        if device == MOUNT && !connect && was_connected {
            self.mount_disconnected();
        }
        let Some(known) = self.devices.iter().find(|d| d.name == device).cloned() else {
            return;
        };
        if !connect {
            self.held.retain(|p| p.device != device);
            let defined: Vec<String> = self
                .properties
                .iter()
                .filter(|p| p.device == device)
                .map(|p| p.name.clone())
                .filter(|name| name != "CONNECTION" && name != "DRIVER_INFO")
                .collect();
            for name in defined {
                self.delete(device, Some(&name));
            }
        }
        self.update(device, "CONNECTION", state, &[(on, "On"), (off, "Off")]);
        if connect {
            for property in property::when_connected(&known) {
                if self.find(device, &property.name).is_some() {
                    continue;
                }
                if self.slow.iter().any(|d| d == device) {
                    self.held.push(property);
                } else {
                    self.define(property);
                }
            }
            if known.class == Class::FilterWheel && !was_connected {
                self.home_filter(device);
            }
        }
        if device == MOUNT && connect && !was_connected {
            self.mount_connected();
        }
    }

    /// The wheel's driver answers Ok for the slot once it has read where the
    /// wheel is (`asi_wheel.cpp`, `TimerHit`).
    fn home_filter(&mut self, device: &str) {
        self.jobs.push(Job {
            due: Instant::now() + FILTER_MOVE,
            device: device.to_string(),
            name: "FILTER_SLOT".to_string(),
            action: Action::FilterArrived("1".to_string()),
        });
    }

    fn add(&mut self, device: Device) {
        let properties = device.at_start();
        self.devices.push(device);
        for property in properties {
            self.define(property);
        }
    }

    fn expose(&mut self, device: &str, values: &[(&str, &str)]) {
        let Some(&(member, value)) = values.first() else {
            return;
        };
        let Some(seconds) = self.in_range(device, "CCD_EXPOSURE", value) else {
            self.update(device, "CCD_EXPOSURE", State::Alert, &[]);
            return;
        };
        self.cancel(device, "CCD_EXPOSURE");
        self.update(device, "CCD_EXPOSURE", State::Busy, &[(member, value)]);
        self.asked = Some(blob::Asked {
            kind: self.image_type(device),
            seconds,
            gain: self.control(device, "Gain"),
            offset: self.control(device, "Offset"),
        });
        match self.hang_after {
            Some(0) => {
                self.hang_after = None;
                return;
            }
            Some(left) => self.hang_after = Some(left - 1),
            None => {}
        }
        self.jobs.push(Job {
            due: Instant::now() + Duration::from_secs_f64(seconds),
            device: device.to_string(),
            name: "CCD_EXPOSURE".to_string(),
            action: Action::ExposureDone,
        });
    }

    /// What `IMAGETYP` says of the frame type that is on; `None` for one
    /// that Postvorta never asks for.
    fn image_type(&mut self, device: &str) -> Option<&'static str> {
        let property = self.find(device, "CCD_FRAME_TYPE")?;
        let on = property.members.iter().find(|m| m.value == "On")?;
        match on.name.as_str() {
            "FRAME_LIGHT" => Some("Light Frame"),
            "FRAME_DARK" => Some("Dark Frame"),
            "FRAME_BIAS" => Some("Bias Frame"),
            _ => None,
        }
    }

    /// What the camera control `member` is set to, if the camera has it.
    fn control(&mut self, device: &str, member: &str) -> Option<f64> {
        let property = self.find(device, "CCD_CONTROLS")?;
        let found = property.members.iter().find(|m| m.name == member)?;
        found.value.parse().ok()
    }

    fn move_filter(&mut self, device: &str, values: &[(&str, &str)]) {
        let Some(&(_, value)) = values.first() else {
            return;
        };
        // The whole part is what gets checked and selected.
        let whole = value.parse::<f64>().map(|v| v.trunc().to_string());
        let slot = whole
            .ok()
            .and_then(|whole| self.in_range(device, "FILTER_SLOT", &whole));
        self.cancel(device, "FILTER_SLOT");
        let Some(slot) = slot else {
            self.update(device, "FILTER_SLOT", State::Alert, &[]);
            return;
        };
        self.update(device, "FILTER_SLOT", State::Busy, &[]);
        let mut slot = slot.to_string();
        if let Some(at) = self.stuck.iter().position(|d| d == device) {
            self.stuck.remove(at);
            if let Some(property) = self.find(device, "FILTER_SLOT") {
                slot = property.members[0].value.clone();
            }
        }
        self.jobs.push(Job {
            due: Instant::now() + FILTER_MOVE,
            device: device.to_string(),
            name: "FILTER_SLOT".to_string(),
            action: Action::FilterArrived(slot),
        });
    }

    fn finish(&mut self, job: Job) {
        match job.action {
            Action::ExposureDone => {
                // The image comes before Ok (docs/01-indi.md, "Order"),
                // unless a test asked for the other order.
                if self.ok_first.is_none() {
                    self.send_image(&job.device, "CCD1");
                }
                let values = [("CCD_EXPOSURE_VALUE", "0")];
                self.update(&job.device, &job.name, State::Ok, &values);
                if let Some(delay) = self.ok_first {
                    self.jobs.push(Job {
                        due: Instant::now() + delay,
                        device: job.device,
                        name: "CCD1".to_string(),
                        action: Action::Image,
                    });
                }
            }
            Action::Image => self.send_image(&job.device, &job.name),
            Action::CoolStep { now, target, floor } => {
                self.cool_step(&job.device, now, target, floor);
            }
            Action::FilterArrived(slot) => {
                let values = [("FILTER_SLOT_VALUE", slot.as_str())];
                self.update(&job.device, &job.name, State::Ok, &values);
            }
            Action::Command(element) => self.command_at(&job.device, &job.name, &element, true),
        }
    }

    fn send_image(&mut self, device: &str, name: &str) {
        if self.find(device, name).is_none() || self.is_silent(device, name) {
            return;
        }
        let takers: Vec<&Connection> = self
            .connections
            .iter()
            .filter(|c| c.takes_blob(device, name))
            .collect();
        // A scripted fault waits for a delivery to spoil.
        if takers.is_empty() {
            return;
        }
        let fault = self.blob_fault;
        let mut image = self.image.clone();
        if let (true, Some(asked)) = (self.follows_the_request, self.asked) {
            blob::say_what_was_asked(&mut image, asked);
        }
        let bytes = blob::message(device, name, &image, fault, self.plain_blobs);
        let slowly = self.blob_pause.take();
        for connection in &takers {
            match slowly {
                Some((cut, wait)) => connection.send_slowly(bytes.clone(), cut, wait),
                None => connection.send(bytes.clone()),
            }
        }
        if matches!(fault, Some(BlobFault::Stall(_))) {
            let stalled: Vec<u64> = takers.iter().map(|c| c.id).collect();
            drop(takers);
            for connection in &mut self.connections {
                connection.muted |= stalled.contains(&connection.id);
            }
        } else if matches!(fault, Some(BlobFault::Cut(_))) {
            let cut: Vec<u64> = takers.iter().map(|c| c.id).collect();
            // Closed once the partial element is written, and gone from now.
            self.connections.retain(|c| {
                if cut.contains(&c.id) {
                    let _ = c.queue.send(Outgoing::Close);
                }
                !cut.contains(&c.id)
            });
        }
        self.blob_fault = None;
    }
}

struct Shared {
    inner: Mutex<Inner>,
    /// Notified on every received message and every change to the jobs.
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        // A panic elsewhere has already failed the test.
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A fake `indiserver` on a free loopback port. Dropping it closes everything.
pub struct FakeIndiServer {
    shared: Arc<Shared>,
    address: SocketAddr,
    threads: Vec<JoinHandle<()>>,
}

impl FakeIndiServer {
    pub fn start() -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let address = listener.local_addr()?;
        let shared = Arc::new(Shared {
            inner: Mutex::new(Inner {
                properties: property::devices_at_start()
                    .iter()
                    .flat_map(Device::at_start)
                    .collect(),
                devices: property::devices_at_start(),
                slow: Vec::new(),
                stuck: Vec::new(),
                held: Vec::new(),
                connections: Vec::new(),
                accepted: 0,
                received: Vec::new(),
                malformed: Vec::new(),
                jobs: Vec::new(),
                mount: mount::Mount::new(),
                silenced: Vec::new(),
                alerts: Vec::new(),
                ignored: Vec::new(),
                delayed: Vec::new(),
                garbled: Vec::new(),
                blob_fault: None,
                blob_pause: None,
                plain_blobs: false,
                ok_first: None,
                cool_per_degree: None,
                cooler_floor: None,
                hang_after: None,
                image: blob::tiny_fits(),
                follows_the_request: false,
                asked: None,
                stopping: false,
            }),
            changed: Condvar::new(),
        });
        let accepting = Arc::clone(&shared);
        let timing = Arc::clone(&shared);
        let threads = vec![
            thread::spawn(move || accept(&listener, &accepting)),
            thread::spawn(move || run_jobs(&timing)),
        ];
        Ok(Self {
            shared,
            address,
            threads,
        })
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }

    pub fn port(&self) -> u16 {
        self.address.port()
    }

    /// Every message from every connection, in the order it was read.
    pub fn received(&self) -> Vec<Received> {
        self.shared.lock().received.clone()
    }

    /// Connections the fake closed because it could not read them, with why.
    pub fn malformed(&self) -> Vec<(u64, &'static str)> {
        self.shared.lock().malformed.clone()
    }

    /// Waits until `done` accepts the messages received; false on timeout.
    pub fn wait_for(&self, timeout: Duration, done: impl Fn(&[Received]) -> bool) -> bool {
        let (_inner, result) = self
            .shared
            .changed
            .wait_timeout_while(self.shared.lock(), timeout, |i| !done(&i.received))
            .unwrap_or_else(PoisonError::into_inner);
        !result.timed_out()
    }

    pub fn property(&self, device: &str, name: &str) -> Option<Property> {
        self.shared.lock().find(device, name).cloned()
    }

    /// Adds another camera, as hot-plugging one does.
    pub fn add_camera(&self, name: &str) {
        self.shared.lock().add(Device::new(name, Class::Camera));
        self.shared.changed.notify_all();
    }

    /// Adds another filter wheel.
    pub fn add_filter_wheel(&self, name: &str) {
        self.shared
            .lock()
            .add(Device::new(name, Class::FilterWheel));
        self.shared.changed.notify_all();
    }

    /// The serial `device` publishes from its next connect on; `None` for
    /// none, which is how every device starts.
    pub fn set_serial(&self, device: &str, serial: Option<&str>) {
        let mut inner = self.shared.lock();
        if let Some(found) = inner.devices.iter_mut().find(|d| d.name == device) {
            found.serial = serial.map(str::to_string);
        }
    }

    /// Fault: the device goes away, with a `delProperty` naming no property,
    /// as when its driver dies or it is unplugged.
    pub fn remove_device(&self, device: &str) {
        self.shared.lock().delete(device, None);
        self.shared.changed.notify_all();
    }

    /// A removed device is back, not connected.
    pub fn restore_device(&self, device: &str) {
        let mut inner = self.shared.lock();
        if let Some(found) = inner.devices.iter().find(|d| d.name == device) {
            for property in found.at_start() {
                inner.define(property);
            }
        }
    }

    /// Fault: from now on a connect of `device` answers Ok and defines the
    /// device's other properties only when the driver is next asked for them,
    /// as late as a real driver's can arrive.
    pub fn define_late(&self, device: &str) {
        self.shared.lock().slow.push(device.to_string());
    }

    /// Fault: the wheel's next move ends Ok at the slot it started from.
    pub fn stick_filter(&self, device: &str) {
        self.shared.lock().stuck.push(device.to_string());
    }

    /// Adds or replaces a property and sends its definition.
    pub fn define(&self, property: Property) {
        self.shared.lock().define(property);
    }

    /// Changes a property and sends the update. Anything the property was
    /// still doing is abandoned, so `State::Alert` is a failed operation.
    pub fn update(&self, device: &str, name: &str, state: State, values: &[(&str, &str)]) {
        let mut inner = self.shared.lock();
        inner.cancel(device, name);
        inner.update(device, name, state, values);
    }

    /// Sets the bytes later exposures deliver.
    pub fn set_image(&self, bytes: Vec<u8>) {
        self.shared.lock().image = bytes;
    }

    /// From now on each image says, in its `IMAGETYP`, `EXPTIME`, `GAIN` and
    /// `OFFSET` cards, the frame type and exposure that were asked for and
    /// the gain and offset the camera was set to then. A card the image lacks
    /// is not added.
    pub fn image_follows_the_request(&self) {
        self.shared.lock().follows_the_request = true;
    }

    /// Later images come as from the server's other path: base64 without
    /// line breaks, and no `enclen`.
    pub fn plain_blobs(&self) {
        self.shared.lock().plain_blobs = true;
    }

    /// Fault: deletes a property, or the whole device when `name` is `None`,
    /// and sends `delProperty`.
    pub fn delete(&self, device: &str, name: Option<&str>) {
        self.shared.lock().delete(device, name);
    }

    /// Fault: the next command to this property is answered with Alert and
    /// changes no value.
    pub fn alert_next(&self, device: &str, name: &str) {
        let scope = Scope::new(device, Some(name));
        self.shared.lock().alerts.push(scope);
    }

    /// Fault: the next command to this property is not acted on or answered.
    /// Later ones, and other reports of the property, are as usual.
    pub fn ignore_next(&self, device: &str, name: &str) {
        let scope = Scope::new(device, Some(name));
        self.shared.lock().ignored.push(scope);
    }

    /// Fault: the next command to this property is acted on, and answered,
    /// `wait` after it arrives.
    pub fn delay_next(&self, device: &str, name: &str, wait: Duration) {
        let scope = Scope::new(device, Some(name));
        self.shared.lock().delayed.push((scope, wait));
    }

    /// Fault: the next command to this property is not acted on, and `bytes`
    /// are sent as they stand to whoever listens to it.
    pub fn garble_next(&self, device: &str, name: &str, bytes: &[u8]) {
        let scope = Scope::new(device, Some(name));
        self.shared.lock().garbled.push((scope, bytes.to_vec()));
    }

    /// Fault: from now on nothing is sent about this property, or this device
    /// when `name` is `None`. Commands are still recorded, not acted on.
    pub fn silence(&self, device: &str, name: Option<&str>) {
        let mut inner = self.shared.lock();
        let scope = Scope::new(device, name);
        inner.jobs.retain(|j| !scope.covers(&j.device, &j.name));
        inner.silenced.push(scope);
    }

    /// Fault: closes every connection. New ones are still accepted.
    pub fn drop_connections(&self) {
        for connection in self.shared.lock().connections.drain(..) {
            connection.close_now();
        }
    }

    /// Fault: closes one connection, by its number in [`Received`].
    pub fn drop_connection(&self, id: u64) {
        self.shared.lock().connections.retain(|c| {
            if c.id == id {
                c.close_now();
            }
            c.id != id
        });
    }

    /// Fault: the next image delivered carries only `bytes` bytes, in an
    /// element that closes properly and states the full `size`.
    pub fn short_next_blob(&self, bytes: usize) {
        self.shared.lock().blob_fault = Some(BlobFault::Short(bytes));
    }

    /// Cooling takes `wait` for each degree from now on, in steps of 0.5 °C,
    /// instead of `COOL_TIME` for the whole of it.
    pub fn cool_per_degree(&self, wait: Duration) {
        self.shared.lock().cool_per_degree = Some(wait);
    }

    /// The cooler cannot get colder than `celsius`: a cooldown past it stays
    /// Busy there and never answers Ok.
    pub fn cooler_floor(&self, celsius: f64) {
        self.shared.lock().cooler_floor = Some(celsius);
    }

    /// Later exposures are answered Ok first, and the image follows `delay`
    /// after that.
    pub fn ok_before_image(&self, delay: Duration) {
        self.shared.lock().ok_first = Some(delay);
    }

    /// Fault: after `taken` more exposures, one stays Busy and delivers no
    /// image, until a test updates its property.
    pub fn hang_exposure_after(&self, taken: usize) {
        self.shared.lock().hang_after = Some(taken);
    }

    /// The exposure of `device` that hangs ends now, with its image.
    pub fn finish_exposure(&self, device: &str) {
        self.shared.lock().jobs.push(Job {
            due: Instant::now(),
            device: device.to_string(),
            name: "CCD_EXPOSURE".to_string(),
            action: Action::ExposureDone,
        });
        self.shared.changed.notify_all();
    }

    /// The next image is delivered whole, with `wait` between its first
    /// `bytes` bytes (of the whole message) and the rest.
    pub fn slow_next_blob(&self, bytes: usize, wait: Duration) {
        self.shared.lock().blob_pause = Some((bytes, wait));
    }

    /// Fault: the next image stops after `bytes` bytes inside the element, and
    /// its connection stays open with nothing more sent on it.
    pub fn stall_next_blob(&self, bytes: usize) {
        self.shared.lock().blob_fault = Some(BlobFault::Stall(bytes));
    }

    /// Fault: the next image stops after `bytes` bytes and its connection
    /// closes inside the element.
    pub fn cut_next_blob(&self, bytes: usize) {
        self.shared.lock().blob_fault = Some(BlobFault::Cut(bytes));
    }
}

impl Drop for FakeIndiServer {
    fn drop(&mut self) {
        self.shared.lock().stopping = true;
        self.drop_connections();
        self.shared.changed.notify_all();
        // Wakes the accept loop. If this fails, leave the threads behind
        // rather than wait for ever.
        if TcpStream::connect(self.address).is_ok() {
            for thread in self.threads.drain(..) {
                let _ = thread.join();
            }
        }
    }
}

fn accept(listener: &TcpListener, shared: &Arc<Shared>) {
    for stream in listener.incoming() {
        let mut inner = shared.lock();
        if inner.stopping {
            return;
        }
        let Ok(stream) = stream else { continue };
        let (Ok(reading), Ok(mut writing)) = (stream.try_clone(), stream.try_clone()) else {
            continue;
        };
        let (queue, queued) = mpsc::channel();
        inner.accepted += 1;
        let id = inner.accepted;
        inner.connections.push(Connection {
            id,
            stream,
            queue,
            everything: false,
            subscriptions: Vec::new(),
            blobs: BlobMode::Never,
            muted: false,
        });
        thread::spawn(move || {
            for outgoing in queued {
                let bytes = match outgoing {
                    Outgoing::Bytes(bytes) => bytes,
                    Outgoing::Pause(wait) => {
                        thread::sleep(wait);
                        continue;
                    }
                    Outgoing::Close => break,
                };
                if writing.write_all(&bytes).is_err() {
                    break;
                }
            }
            let _ = writing.shutdown(Shutdown::Both);
        });
        let shared = Arc::clone(shared);
        thread::spawn(move || read(id, reading, &shared));
    }
}

fn read(id: u64, mut stream: TcpStream, shared: &Shared) {
    let mut buffer = Vec::new();
    let mut chunk = [0; 4096];
    'connection: while let Ok(n @ 1..) = stream.read(&mut chunk) {
        buffer.extend_from_slice(&chunk[..n]);
        loop {
            let start = buffer.iter().position(|b| !b.is_ascii_whitespace());
            buffer.drain(..start.unwrap_or(buffer.len()));
            if buffer.is_empty() {
                break;
            }
            let problem = match xml::parse(&buffer) {
                Ok((element, used)) => {
                    buffer.drain(..used);
                    let mut inner = shared.lock();
                    // Recorded before it is acted on.
                    inner.received.push(Received {
                        connection: id,
                        element: element.clone(),
                    });
                    // A dropped connection commands nothing more.
                    if inner.connections.iter().any(|c| c.id == id) {
                        inner.handle(id, &element);
                    }
                    shared.changed.notify_all();
                    continue;
                }
                Err(Stop::Incomplete) if buffer.len() <= MAX_MESSAGE => break,
                Err(Stop::Incomplete) => "a message too long",
                Err(Stop::Malformed(why)) => why,
            };
            shared.lock().malformed.push((id, problem));
            break 'connection;
        }
    }
    shared.lock().connections.retain(|c| {
        if c.id == id {
            c.close_now();
        }
        c.id != id
    });
}

fn run_jobs(shared: &Shared) {
    let mut inner = shared.lock();
    while !inner.stopping {
        let now = Instant::now();
        inner.run_mount(now);
        if let Some(at) = inner.jobs.iter().position(|j| j.due <= now) {
            let job = inner.jobs.remove(at);
            inner.finish(job);
            continue;
        }
        let next = inner
            .jobs
            .iter()
            .map(|j| j.due)
            .chain(inner.mount.next_due())
            .map(|due| due.saturating_duration_since(now))
            .min();
        inner = match next {
            Some(wait) => {
                shared
                    .changed
                    .wait_timeout(inner, wait)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0
            }
            None => shared
                .changed
                .wait(inner)
                .unwrap_or_else(PoisonError::into_inner),
        };
    }
}
