//! The EQMod mount: what its controller does and what the driver says about
//! it. The two are kept apart because the motors outlive the driver.
//!
//! What this copies and what it makes up is listed in the `indi` module.

use std::time::{Duration, Instant};

use super::{FakeIndiServer, Inner};
use crate::indi::property::{self, Class, Device, MOUNT, State};

/// How often the driver reads the controller.
pub const MOUNT_POLL: Duration = Duration::from_millis(100);
/// How long every go-to slews.
pub const GOTO_TIME: Duration = Duration::from_millis(600);
/// How long after a link error the driver connects again.
pub const RECONNECT: Duration = Duration::from_secs(2);
/// A shorter pulse is over when it is answered.
pub const PULSE_TIMER_LIMIT_MS: u32 = 100;
/// Sidereal seconds in one second.
const SIDEREAL_RATE: f64 = 1.002_737_909_35;
/// A position is sent again when it moves by more than this, in degrees.
const NOTIFY_DEGREES: f64 = 1.0 / 36_000.0;

const EQ: &str = "EQUATORIAL_EOD_COORD";
const TRACK: &str = "TELESCOPE_TRACK_STATE";
const PARK: &str = "TELESCOPE_PARK";
const GUIDE_NS: &str = "TELESCOPE_TIMED_GUIDE_NS";
const GUIDE_WE: &str = "TELESCOPE_TIMED_GUIDE_WE";

#[derive(Clone, Copy, Default)]
struct Motor {
    running: bool,
    goto: bool,
    forward: bool,
    fast: bool,
}

impl Motor {
    /// Turning at a tracking or guiding rate.
    const SLOW: Self = Self {
        running: true,
        goto: false,
        forward: true,
        fast: false,
    };
    const SLEWING: Self = Self {
        running: true,
        goto: true,
        forward: true,
        fast: true,
    };

    /// The other bits stay as the last motion left them.
    fn stopped(self) -> Self {
        Self {
            running: false,
            ..self
        }
    }
}

struct Slew {
    arrives: Instant,
    ra: f64,
    dec: f64,
    east: bool,
}

/// The mount's own electronics.
struct Controller {
    initialized: bool,
    ra: Motor,
    de: Motor,
    /// The right ascension while the RA axis follows the sky, and otherwise
    /// the hour angle.
    held: f64,
    dec: f64,
    /// The pier side is east.
    east: bool,
    slew: Option<Slew>,
}

impl Controller {
    /// As powered up: at home, pointing at the pole, nothing running.
    fn unpowered() -> Self {
        Self {
            initialized: false,
            ra: Motor::default(),
            de: Motor::default(),
            held: -6.0,
            dec: 90.0,
            east: false,
            slew: None,
        }
    }

    fn follows_sky(&self) -> bool {
        self.ra.running && !self.ra.goto
    }

    fn right_ascension(&self, lst: f64) -> f64 {
        let ra = if self.follows_sky() {
            self.held
        } else {
            lst - self.held
        };
        ra.rem_euclid(24.0)
    }

    fn set_ra(&mut self, motor: Motor, lst: f64) {
        let followed = self.follows_sky();
        self.ra = motor;
        if followed != self.follows_sky() {
            // Turns a right ascension into an hour angle and back.
            self.held = lst - self.held;
        }
    }

    fn stop(&mut self, lst: f64) {
        self.slew = None;
        self.set_ra(self.ra.stopped(), lst);
        self.de = self.de.stopped();
    }

    /// Sidereal tracking: the RA axis turns and the Dec axis does not.
    fn track(&mut self, lst: f64) {
        self.set_ra(Motor::SLOW, lst);
        self.de = self.de.stopped();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tracking {
    Off,
    Slewing,
    On,
}

#[derive(Clone, Copy)]
enum Axis {
    Ra,
    Dec,
}

/// What the driver process remembers.
struct Driver {
    tracking: Tracking,
    /// Tracking was on when the go-to was asked for.
    remember_tracking: bool,
    pulses: Vec<(Instant, Axis)>,
    /// The pier side last sent.
    east: Option<bool>,
    /// The position last sent: state, RA and Dec.
    sent: (State, f64, f64),
    /// `None` while not connected to the controller.
    next_poll: Option<Instant>,
}

impl Driver {
    fn new() -> Self {
        Self {
            tracking: Tracking::Off,
            remember_tracking: false,
            pulses: Vec::new(),
            east: None,
            sent: (State::Idle, 0.0, 0.0),
            next_poll: None,
        }
    }
}

pub(super) struct Mount {
    controller: Controller,
    driver: Driver,
    /// Local sidereal time in hours, and when it was that.
    sidereal: (f64, Instant),
    reconnect: Option<Instant>,
    /// Pulse timers do not end until the test ends them.
    hold_pulses: bool,
    /// The driver reads the controller no more.
    hold_polls: bool,
    /// What the driver saved on disk, so that it outlives the driver.
    parked: bool,
    /// What the driver holds and has not saved.
    sync: SyncData,
    /// The hour angle in hours, either side of the meridian, beyond which the
    /// driver rejects a go-to. `None`: it has no limit here.
    goto_limit: Option<f64>,
}

#[derive(Clone, Copy, Default)]
struct SyncData {
    points: u32,
    delta_ra: f64,
    delta_dec: f64,
}

impl Mount {
    pub(super) fn new() -> Self {
        Self {
            controller: Controller::unpowered(),
            driver: Driver::new(),
            sidereal: (0.0, Instant::now()),
            reconnect: None,
            hold_pulses: false,
            hold_polls: false,
            parked: false,
            sync: SyncData::default(),
            goto_limit: None,
        }
    }

    fn lst(&self, at: Instant) -> f64 {
        let (hours, since) = self.sidereal;
        // `at` may be a moment before the time was scripted.
        let seconds = match at.checked_duration_since(since) {
            Some(after) => after.as_secs_f64(),
            None => -since.duration_since(at).as_secs_f64(),
        };
        (hours + seconds * SIDEREAL_RATE / 3600.0).rem_euclid(24.0)
    }

    /// Ends a slew whose time has come, and returns the sidereal time.
    fn advance(&mut self, now: Instant) -> f64 {
        if let Some(slew) = self.controller.slew.take_if(|s| s.arrives <= now) {
            let lst = self.lst(slew.arrives);
            self.controller.stop(lst);
            self.controller.held = lst - slew.ra;
            self.controller.dec = slew.dec;
            self.controller.east = slew.east;
        }
        self.lst(now)
    }

    pub(super) fn next_due(&self) -> Option<Instant> {
        let pulses = self.driver.pulses.iter().map(|(due, _)| *due);
        pulses
            .filter(|_| !self.hold_pulses)
            .chain(self.driver.next_poll.filter(|_| !self.hold_polls))
            .chain(self.reconnect)
            .min()
    }
}

fn on_off(on: bool) -> &'static str {
    if on { "On" } else { "Off" }
}

fn number(values: &[(&str, &str)], member: &str) -> Option<f64> {
    let (_, value) = values.iter().find(|(m, _)| *m == member)?;
    value.parse().ok()
}

impl Inner {
    fn switched_on(&mut self, name: &str, member: &str) -> bool {
        self.find(MOUNT, name).is_some_and(|p| {
            p.members
                .iter()
                .any(|m| m.name == member && m.value == "On")
        })
    }

    /// A reply that changes the state and no value.
    fn answer(&mut self, name: &str, state: State) {
        self.update(MOUNT, name, state, &[]);
    }

    fn answer_position(&mut self, state: State) {
        self.mount.driver.sent.0 = state;
        self.answer(EQ, state);
    }

    /// False for a property that takes values like any other, as every one
    /// does while the driver is not connected: it has defined none of these
    /// then and cannot reach the controller, so a test's own stays the test's.
    pub(super) fn mount_command(&mut self, name: &str, values: &[(&str, &str)]) -> bool {
        if self.mount.driver.next_poll.is_none() {
            return false;
        }
        match name {
            EQ => self.go_to(values),
            TRACK => self.set_tracking(values),
            "TELESCOPE_ABORT_MOTION" => self.abort(values),
            GUIDE_NS => self.guide(Axis::Dec, values),
            GUIDE_WE => self.guide(Axis::Ra, values),
            // Not modeled.
            PARK => self.answer(name, State::Alert),
            _ => return false,
        }
        true
    }

    fn go_to(&mut self, values: &[(&str, &str)]) {
        let ra = number(values, "RA").filter(|ra| (0.0..=24.0).contains(ra));
        let dec = number(values, "DEC").filter(|dec| (-90.0..=90.0).contains(dec));
        // Ignored with no reply.
        let (Some(ra), Some(dec)) = (ra, dec) else {
            return;
        };
        // Refused while parked.
        if self.switched_on(PARK, "PARK") {
            self.answer_position(State::Alert);
            return;
        }
        // Sync is not modeled.
        if self.switched_on("ON_COORD_SET", "SYNC") {
            self.answer_position(State::Alert);
            return;
        }
        let now = Instant::now();
        let lst = self.mount.advance(now);
        // Rejected past the RA limit: the driver aborts, which ends tracking
        // (docs/02-mount.md, "Horizon and meridian limits").
        let hour_angle = (lst - ra + 12.0).rem_euclid(24.0) - 12.0;
        if self.mount.goto_limit.is_some_and(|l| hour_angle.abs() > l) {
            self.mount.controller.stop(lst);
            self.mount.driver.tracking = Tracking::Off;
            self.answer_position(State::Alert);
            return;
        }
        let tracking = self.mount.driver.tracking;
        self.mount.driver.remember_tracking = tracking == Tracking::On;
        if tracking == Tracking::Slewing {
            self.answer_position(State::Alert);
            return;
        }
        let east = if self.switched_on("TARGETPIERSIDE", "PIER_EAST") {
            true
        } else if self.switched_on("TARGETPIERSIDE", "PIER_WEST") {
            false
        } else {
            // A target west of the meridian: the pier side is east.
            (ra - lst + 12.0).rem_euclid(24.0) - 12.0 < 0.0
        };
        let controller = &mut self.mount.controller;
        controller.stop(lst);
        controller.set_ra(Motor::SLEWING, lst);
        controller.de = Motor::SLEWING;
        controller.slew = Some(Slew {
            arrives: now + GOTO_TIME,
            ra,
            dec,
            east,
        });
        self.mount.driver.tracking = Tracking::Slewing;
        self.answer_position(State::Busy);
    }

    fn set_tracking(&mut self, values: &[(&str, &str)]) {
        let on = values.contains(&("TRACK_ON", "On"));
        if !on && !values.contains(&("TRACK_OFF", "On")) {
            return;
        }
        // The switch, not the motors, decides whether anything is sent to them.
        if on == self.switched_on(TRACK, "TRACK_ON") {
            if let Some(state) = self.find(MOUNT, TRACK).map(|p| p.state) {
                self.answer(TRACK, state);
            }
            return;
        }
        // Refused while parked, with no reply.
        if on && self.switched_on(PARK, "PARK") {
            return;
        }
        if self.mount.driver.tracking == Tracking::Slewing {
            self.answer(TRACK, State::Alert);
            return;
        }
        let lst = self.mount.advance(Instant::now());
        let state = if on {
            self.mount.driver.tracking = Tracking::On;
            self.mount.controller.track(lst);
            State::Busy
        } else {
            // A pending pulse keeps its timer.
            self.mount.driver.tracking = Tracking::Off;
            self.mount.controller.stop(lst);
            State::Idle
        };
        self.send_track_switch(state, on);
    }

    fn send_track_switch(&mut self, state: State, on: bool) {
        let values = [("TRACK_ON", on_off(on)), ("TRACK_OFF", on_off(!on))];
        self.update(MOUNT, TRACK, state, &values);
    }

    fn abort(&mut self, values: &[(&str, &str)]) {
        if !values.contains(&("ABORT", "On")) {
            return;
        }
        let lst = self.mount.advance(Instant::now());
        // Pulse timers are left running here too.
        self.mount.controller.stop(lst);
        self.mount.driver.tracking = Tracking::Off;
        self.answer(GUIDE_NS, State::Idle);
        self.answer(GUIDE_WE, State::Idle);
        self.update(
            MOUNT,
            "TELESCOPE_ABORT_MOTION",
            State::Ok,
            &[("ABORT", "Off")],
        );
        if self.find(MOUNT, EQ).is_some_and(|p| p.state == State::Busy) {
            self.answer_position(State::Idle);
        }
    }

    fn guide(&mut self, axis: Axis, values: &[(&str, &str)]) {
        // Dropped, and it looks like a finished pulse.
        if self.mount.driver.tracking != Tracking::On {
            self.answer(GUIDE_NS, State::Idle);
            self.answer(GUIDE_WE, State::Idle);
            return;
        }
        let (name, second) = match axis {
            Axis::Ra => (GUIDE_WE, "TIMED_GUIDE_E"),
            Axis::Dec => (GUIDE_NS, "TIMED_GUIDE_S"),
        };
        let allowed = |v: &str| v.parse().is_ok_and(|v: f64| (0.0..=60_000.0).contains(&v));
        if !values.iter().all(|(_, v)| allowed(v)) {
            self.answer(name, State::Alert);
            return;
        }
        let Some(property) = self.find(MOUNT, name) else {
            return;
        };
        for (member, value) in values {
            property.set_value(member, value);
        }
        // West or north wins when both directions are set.
        let mut held = property
            .members
            .iter()
            .map(|m| m.value.parse::<f64>().unwrap_or(0.0));
        let (first, other) = (held.next().unwrap_or(0.0), held.next().unwrap_or(0.0));
        if first != 0.0 {
            property.set_value(second, "0");
        }
        let milliseconds = if first != 0.0 { first } else { other } as u32;
        let unchanged = property.state;
        let state = if milliseconds >= PULSE_TIMER_LIMIT_MS {
            let now = Instant::now();
            let lst = self.mount.advance(now);
            match axis {
                Axis::Ra => self.mount.controller.set_ra(Motor::SLOW, lst),
                Axis::Dec => self.mount.controller.de = Motor::SLOW,
            }
            let due = now + Duration::from_millis(u64::from(milliseconds));
            self.mount.driver.pulses.push((due, axis));
            State::Busy
        } else if milliseconds != 0 {
            // Done by the time it is answered, or too short to do at all.
            State::Idle
        } else {
            unchanged
        };
        self.answer(name, state);
    }

    /// The timer of a pulse puts its axis back to the tracking rate, whether
    /// or not tracking is still on.
    fn end_pulse(&mut self, axis: Axis, now: Instant) {
        let lst = self.mount.advance(now);
        let name = match axis {
            Axis::Ra => {
                self.mount.controller.set_ra(Motor::SLOW, lst);
                GUIDE_WE
            }
            Axis::Dec => {
                // Sidereal tracking has no Dec rate.
                self.mount.controller.de = self.mount.controller.de.stopped();
                GUIDE_NS
            }
        };
        self.answer(name, State::Idle);
    }

    /// Every connect, whether asked for or by itself, starts the driver with
    /// tracking off and leaves running motors as they are.
    pub(super) fn mount_connected(&mut self) {
        let controller = &mut self.mount.controller;
        if !controller.initialized {
            *controller = Controller::unpowered();
            controller.initialized = true;
        }
        self.mount.reconnect = None;
        self.mount.driver = Driver::new();
        self.mount.driver.next_poll = Some(Instant::now() + MOUNT_POLL);
        self.report_saved();
    }

    /// What the driver loads as it connects, before it reads the controller.
    fn report_saved(&mut self) {
        let parked = self.mount.parked;
        let values = [("PARK", on_off(parked)), ("UNPARK", on_off(!parked))];
        self.update(MOUNT, PARK, State::Ok, &values);
        self.report_sync();
    }

    fn report_sync(&mut self) {
        let sync = self.mount.sync;
        let points = sync.points.to_string();
        let values = [("ALIGNCOUNT_POINTS", points.as_str())];
        self.update(MOUNT, "ALIGNCOUNT", State::Idle, &values);
        let (ra, dec) = (sync.delta_ra.to_string(), sync.delta_dec.to_string());
        let values = [
            ("STANDARDSYNC_RA", ra.as_str()),
            ("STANDARDSYNC_DE", dec.as_str()),
        ];
        self.update(MOUNT, "STANDARDSYNC", State::Idle, &values);
    }

    /// A disconnect that was asked for stops both axes. A driver that is not
    /// connected has nothing to stop them with.
    pub(super) fn mount_disconnected(&mut self) {
        let lst = self.mount.advance(Instant::now());
        self.mount.controller.stop(lst);
        self.mount.reconnect = None;
        self.mount.driver = Driver::new();
    }

    fn drop_mount_link(&mut self) {
        if self.mount.driver.next_poll.is_none() {
            return;
        }
        // No stop reaches the motors.
        self.mount.driver = Driver::new();
        self.mount.reconnect = Some(Instant::now() + RECONNECT);
        let values = [("CONNECT", "Off"), ("DISCONNECT", "On")];
        self.update(MOUNT, "CONNECTION", State::Idle, &values);
        for property in property::when_connected(&Device::new(MOUNT, Class::Mount)) {
            self.delete(MOUNT, Some(&property.name));
        }
    }

    pub(super) fn run_mount(&mut self, now: Instant) {
        if self.mount.reconnect.is_some_and(|due| due <= now) {
            self.mount.reconnect = None;
            self.connect(MOUNT, &[("CONNECT", "On")]);
        }
        while !self.mount.hold_pulses
            && let Some(at) = self
                .mount
                .driver
                .pulses
                .iter()
                .position(|(due, _)| *due <= now)
        {
            let (_, axis) = self.mount.driver.pulses.remove(at);
            self.end_pulse(axis, now);
        }
        if !self.mount.hold_polls && self.mount.driver.next_poll.is_some_and(|due| due <= now) {
            self.mount.driver.next_poll = Some(now + MOUNT_POLL);
            self.poll(now);
        }
    }

    fn poll(&mut self, now: Instant) {
        let lst = self.mount.advance(now);
        // The driver reads nothing while it times a pulse.
        if !self.mount.driver.pulses.is_empty() {
            return;
        }
        self.update(MOUNT, "TIME_LST", State::Ok, &[("LST", &lst.to_string())]);

        let controller = &self.mount.controller;
        let (ra, dec, east) = (
            controller.right_ascension(lst),
            controller.dec,
            controller.east,
        );
        let motors = [("RA", controller.ra), ("DE", controller.de)];
        let initialized = controller.initialized;
        if self.mount.driver.east != Some(east) {
            self.mount.driver.east = Some(east);
            let values = [("PIER_WEST", on_off(!east)), ("PIER_EAST", on_off(east))];
            self.update(MOUNT, "TELESCOPE_PIER_SIDE", State::Ok, &values);
        }

        // Ok when set and Busy when not, so a running motor reads Ok.
        let light = |set: bool| if set { "Ok" } else { "Busy" };
        for (axis, motor) in motors {
            let lights = [
                ("Initialized", initialized),
                ("Running", motor.running),
                ("Goto", motor.goto),
                ("Forward", motor.forward),
                ("Highspeed", motor.fast),
            ];
            let names = lights.map(|(light, _)| format!("{axis}{light}"));
            let values: Vec<(&str, &str)> = names
                .iter()
                .zip(lights)
                .map(|(name, (_, set))| (name.as_str(), light(set)))
                .collect();
            self.update(MOUNT, &format!("{axis}STATUS"), State::Idle, &values);
        }

        let stopped = motors.iter().all(|(_, motor)| !motor.running);
        if self.mount.driver.tracking == Tracking::Slewing && stopped {
            let track =
                self.mount.driver.remember_tracking || self.switched_on("ON_COORD_SET", "TRACK");
            self.mount.driver.tracking = if track {
                self.mount.controller.track(lst);
                Tracking::On
            } else {
                Tracking::Off
            };
        }
        self.report_position(ra, dec);
    }

    /// The state follows the driver's tracking state, and so does the switch.
    fn report_position(&mut self, ra: f64, dec: f64) {
        let tracking = self.mount.driver.tracking;
        let state = match tracking {
            Tracking::Off => State::Idle,
            Tracking::Slewing => State::Busy,
            Tracking::On => State::Ok,
        };
        let on = tracking == Tracking::On;
        if on != self.switched_on(TRACK, "TRACK_ON") {
            self.send_track_switch(if on { State::Busy } else { State::Idle }, on);
        }
        let (sent_state, sent_ra, sent_dec) = self.mount.driver.sent;
        if state != sent_state
            || (ra - sent_ra).abs() > NOTIFY_DEGREES / 15.0
            || (dec - sent_dec).abs() > NOTIFY_DEGREES
        {
            self.mount.driver.sent = (state, ra, dec);
            let values = [("RA", &*ra.to_string()), ("DEC", &*dec.to_string())];
            self.update(MOUNT, EQ, state, &values);
        }
    }
}

impl FakeIndiServer {
    /// Sets the mount's local sidereal time, in hours. It runs on from there
    /// at the sidereal rate.
    pub fn set_sidereal_time(&self, hours: f64) {
        let mut inner = self.shared.lock();
        let now = Instant::now();
        inner.mount.advance(now);
        inner.mount.sidereal = (hours.rem_euclid(24.0), now);
    }

    /// The mount's local sidereal time now, in hours.
    pub fn sidereal_time(&self) -> f64 {
        self.shared.lock().mount.lst(Instant::now())
    }

    /// From now on the driver does not read the controller, so it reports no
    /// position, status or sidereal time of its own. It still answers
    /// commands, and a test's updates are sent as usual.
    pub fn hold_mount_polls(&self) {
        self.shared.lock().mount.hold_polls = true;
    }

    /// From now on a timed guide pulse stays pending, whatever its length,
    /// until [`Self::end_mount_pulses`].
    pub fn hold_mount_pulses(&self) {
        self.shared.lock().mount.hold_pulses = true;
    }

    /// Ends the timers of the pending pulses now, and holds no more.
    pub fn end_mount_pulses(&self) {
        let mut inner = self.shared.lock();
        let now = Instant::now();
        inner.mount.hold_pulses = false;
        for (due, _) in &mut inner.mount.driver.pulses {
            *due = now;
        }
        drop(inner);
        self.shared.changed.notify_all();
    }

    /// Fault: from now on the driver rejects a go-to to a target whose hour
    /// angle is more than `hours` from the meridian, and the rejection aborts
    /// the mount, which stops tracking; the position property is Alert. The
    /// driver's own limit is about 105 degrees of RA axis either side of its
    /// zero position (docs/02-mount.md); how that maps to the hour angle is
    /// not known here, so a test sets the figure. `None` removes the limit.
    pub fn set_mount_goto_limit(&self, hours: Option<f64>) {
        self.shared.lock().mount.goto_limit = hours;
    }

    /// Whether the driver has the mount saved as parked, from its next
    /// connect on. It moves nothing.
    pub fn set_mount_parked(&self, parked: bool) {
        self.shared.lock().mount.parked = parked;
    }

    /// The sync data the driver holds from its next connect on: how many
    /// points, and the single delta in hours and degrees. It changes no
    /// position, and a restarted driver has none.
    pub fn set_mount_sync_data(&self, points: u32, delta_ra: f64, delta_dec: f64) {
        self.shared.lock().mount.sync = SyncData {
            points,
            delta_ra,
            delta_dec,
        };
    }

    /// Another client synced the connected mount: the driver reports new sync
    /// data now.
    pub fn sync_mount_elsewhere(&self, points: u32, delta_ra: f64, delta_dec: f64) {
        self.set_mount_sync_data(points, delta_ra, delta_dec);
        self.shared.lock().report_sync();
    }

    /// Fault: the mount's driver dies and is started again, not connected. The
    /// motors carry on with whatever they were doing.
    pub fn restart_mount_driver(&self) {
        let mut inner = self.shared.lock();
        inner.mount.driver = Driver::new();
        inner.mount.reconnect = None;
        inner.mount.sync = SyncData::default();
        inner.delete(MOUNT, None);
        for property in Device::new(MOUNT, Class::Mount).at_start() {
            inner.define(property);
        }
    }

    /// Fault: a connected mount driver loses its link to the controller. It
    /// disconnects without stopping anything and connects again by itself.
    pub fn drop_mount_link(&self) {
        self.shared.lock().drop_mount_link();
        self.shared.changed.notify_all();
    }

    /// Fault: the mount is switched off and on, which stops its motors, and
    /// the driver's link drops.
    pub fn cycle_mount_power(&self) {
        let mut inner = self.shared.lock();
        inner.mount.controller = Controller::unpowered();
        inner.drop_mount_link();
        drop(inner);
        self.shared.changed.notify_all();
    }
}
