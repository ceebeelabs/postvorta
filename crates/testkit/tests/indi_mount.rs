//! The fake EQMod mount, driven over its socket. Each behavior is one of
//! docs/02-mount.md, "Good / Better / Best". None of this shows how a mount
//! behaves.

use std::time::{Duration, Instant};

use postvorta_testkit::indi::{
    FakeIndiServer, Kind, MOUNT, Member, PULSE_TIMER_LIMIT_MS, Property, RECONNECT,
};

mod client;

use client::{Client, DEADLINE};

/// Longer than a few polls.
const SETTLE: Duration = Duration::from_millis(500);
/// Long enough that tracking is turned off well before the pulse ends.
const PULSE_MS: u32 = 1500;
const SIDEREAL_RATE: f64 = 1.002_737_909_35;

/// The value of `member` in a `def` or `set` message.
fn value(element: &str, member: &str) -> String {
    let at = element
        .find(&format!("name=\"{member}\""))
        .unwrap_or_else(|| panic!("no {member}: {element}"));
    let rest = &element[at..];
    let start = rest.find('>').unwrap() + 1;
    let end = start + rest[start..].find('<').unwrap();
    rest[start..end].trim().to_string()
}

fn number(element: &str, member: &str) -> f64 {
    value(element, member).parse().unwrap()
}

fn state(element: &str) -> &str {
    let start = element.find("state=\"").unwrap() + 7;
    &element[start..start + element[start..].find('"').unwrap()]
}

fn is_about(element: &str, name: &str) -> bool {
    element
        .lines()
        .next()
        .is_some_and(|first| first.contains(&format!(" name=\"{name}\"")))
}

impl Client {
    /// The next message whose property is `name`, skipping others.
    fn next(&mut self, name: &str) -> String {
        let start = Instant::now();
        loop {
            while let Some(element) = self.take() {
                if is_about(&element, name) {
                    return element;
                }
            }
            assert!(start.elapsed() < DEADLINE, "no {name}");
            assert!(self.fill(), "closed before {name}");
        }
    }

    /// The next message about `name` that `wanted` accepts.
    fn until(&mut self, name: &str, wanted: impl Fn(&str) -> bool) -> String {
        let start = Instant::now();
        loop {
            let element = self.next(name);
            if wanted(&element) {
                return element;
            }
            assert!(start.elapsed() < DEADLINE, "never: {element}");
        }
    }

    /// Everything that arrives within `time`.
    fn gather(&mut self, time: Duration) -> Vec<String> {
        let start = Instant::now();
        while start.elapsed() < time {
            assert!(self.fill(), "the connection closed");
        }
        std::iter::from_fn(|| self.take()).collect()
    }

    /// A report from a poll later than any before the call.
    fn fresh(&mut self, name: &str) -> String {
        self.gather(Duration::from_millis(250));
        self.next(name)
    }

    fn switch(&mut self, name: &str, member: &str) {
        self.send(&format!(
            r#"<newSwitchVector device="{MOUNT}" name="{name}"><oneSwitch name="{member}">On</oneSwitch></newSwitchVector>"#
        ));
    }

    fn go_to(&mut self, ra: f64, dec: f64) {
        self.send(&format!(
            r#"<newNumberVector device="{MOUNT}" name="EQUATORIAL_EOD_COORD"><oneNumber name="RA">{ra}</oneNumber><oneNumber name="DEC">{dec}</oneNumber></newNumberVector>"#
        ));
    }

    fn pulse(&mut self, property: &str, member: &str, milliseconds: u32) {
        self.send(&format!(
            r#"<newNumberVector device="{MOUNT}" name="{property}"><oneNumber name="{member}">{milliseconds}</oneNumber></newNumberVector>"#
        ));
    }

    /// Turns tracking on and waits until the controller shows it.
    fn track(&mut self) {
        self.switch("TELESCOPE_TRACK_STATE", "TRACK_ON");
        self.until("RASTATUS", |e| value(e, "RARunning") == "Ok");
    }

    /// Goes to a target and waits for the mount to arrive and report it.
    fn arrive(&mut self, ra: f64, dec: f64) {
        self.go_to(ra, dec);
        self.until("EQUATORIAL_EOD_COORD", |e| state(e) == "Busy");
        self.until("EQUATORIAL_EOD_COORD", |e| state(e) != "Busy");
    }
}

/// A connected mount with its first poll still to be read.
fn connect(server: &FakeIndiServer) -> Client {
    let mut client = Client::open(server);
    client.get_properties();
    client.switch("CONNECTION", "CONNECT");
    client.until("TARGETPIERSIDE", |e| e.starts_with("<def"));
    client
}

/// The side of the pier that the mount reports now.
fn pier(server: &FakeIndiServer) -> &'static str {
    let property = server.property(MOUNT, "TELESCOPE_PIER_SIDE").unwrap();
    let on: Vec<&str> = property
        .members
        .iter()
        .filter(|m| m.value == "On")
        .map(|m| m.name.as_str())
        .collect();
    match on.as_slice() {
        ["PIER_WEST"] => "PIER_WEST",
        ["PIER_EAST"] => "PIER_EAST",
        other => panic!("pier side {other:?}"),
    }
}

fn running(client: &mut Client) -> (String, String) {
    let ra = client.fresh("RASTATUS");
    let de = client.next("DESTATUS");
    (value(&ra, "RARunning"), value(&de, "DERunning"))
}

#[test]
fn status_lights_show_ok_when_running_and_busy_when_stopped() {
    let server = FakeIndiServer::start().unwrap();
    let mut client = Client::open(&server);
    client.get_properties();
    client.switch("CONNECTION", "CONNECT");
    // Before the first read of the controller.
    let def = client.until("RASTATUS", |e| e.starts_with("<defLightVector "));
    assert_eq!(value(&def, "RAInitialized"), "Alert");
    assert_eq!(value(&def, "RARunning"), "Idle");

    let stopped = client.next("RASTATUS");
    assert_eq!(value(&stopped, "RAInitialized"), "Ok");
    assert_eq!(value(&stopped, "RARunning"), "Busy");
    let de = client.next("DESTATUS");
    assert_eq!(value(&de, "DEInitialized"), "Ok");
    assert_eq!(value(&de, "DERunning"), "Busy");

    client.track();
    // Sidereal tracking turns the RA axis only, and is not a go-to.
    let tracking = client.fresh("RASTATUS");
    assert_eq!(value(&tracking, "RARunning"), "Ok");
    assert_eq!(value(&tracking, "RAGoto"), "Busy");
    assert_eq!(value(&client.next("DESTATUS"), "DERunning"), "Busy");
}

#[test]
fn tracking_reads_off_while_the_axes_slew() {
    let server = FakeIndiServer::start().unwrap();
    server.set_sidereal_time(5.0);
    let mut client = connect(&server);
    client.track();
    client.go_to(3.0, 20.0);
    client.until("EQUATORIAL_EOD_COORD", |e| state(e) == "Busy");
    let switch = client.next("TELESCOPE_TRACK_STATE");
    assert_eq!(state(&switch), "Idle");
    assert_eq!(value(&switch, "TRACK_OFF"), "On");
    assert_eq!(value(&switch, "TRACK_ON"), "Off");
    let ra = client.next("RASTATUS");
    assert_eq!(value(&ra, "RARunning"), "Ok");
    assert_eq!(value(&ra, "RAGoto"), "Ok");
    assert_eq!(value(&client.next("DESTATUS"), "DERunning"), "Ok");

    // At the end tracking reads on before the position reads Ok.
    let switch = client.until("TELESCOPE_TRACK_STATE", |e| value(e, "TRACK_ON") == "On");
    assert_eq!(state(&switch), "Busy");
    let arrived = client.next("EQUATORIAL_EOD_COORD");
    assert_eq!(state(&arrived), "Ok");
    assert!((number(&arrived, "RA") - 3.0).abs() < 0.001, "{arrived}");
    assert_eq!(number(&arrived, "DEC"), 20.0);
    assert_eq!(running(&mut client), ("Ok".into(), "Busy".into()));
}

#[test]
fn a_pending_ra_pulse_restarts_the_motor_after_tracking_off() {
    let server = FakeIndiServer::start().unwrap();
    let mut client = connect(&server);
    client.track();
    client.pulse("TELESCOPE_TIMED_GUIDE_WE", "TIMED_GUIDE_W", PULSE_MS);
    let busy = client.next("TELESCOPE_TIMED_GUIDE_WE");
    assert_eq!(state(&busy), "Busy");
    client.switch("TELESCOPE_TRACK_STATE", "TRACK_OFF");
    let off = client.next("TELESCOPE_TRACK_STATE");
    assert_eq!(value(&off, "TRACK_OFF"), "On");

    let done = client.next("TELESCOPE_TIMED_GUIDE_WE");
    assert_eq!(state(&done), "Idle");
    // Tracking reads off and the RA axis turns.
    assert_eq!(running(&mut client), ("Ok".into(), "Busy".into()));
    let property = server.property(MOUNT, "TELESCOPE_TRACK_STATE").unwrap();
    assert_eq!(property.members[1].value, "On");

    // The switch already reads off, so asking again sends the motors nothing.
    client.switch("TELESCOPE_TRACK_STATE", "TRACK_OFF");
    client.next("TELESCOPE_TRACK_STATE");
    assert_eq!(running(&mut client).0, "Ok");
    // A stop does reach them.
    client.switch("TELESCOPE_ABORT_MOTION", "ABORT");
    client.next("TELESCOPE_ABORT_MOTION");
    assert_eq!(running(&mut client).0, "Busy");
}

#[test]
fn the_pier_side_is_chosen_at_the_go_to() {
    let server = FakeIndiServer::start().unwrap();
    server.set_sidereal_time(5.0);
    let mut client = connect(&server);
    client.next("RASTATUS");
    assert_eq!(pier(&server), "PIER_WEST");
    // West of the meridian.
    client.arrive(3.0, 20.0);
    assert_eq!(pier(&server), "PIER_EAST");
    // East of the meridian.
    client.arrive(6.0, 20.0);
    assert_eq!(pier(&server), "PIER_WEST");

    // The target crosses the meridian: the side does not change by itself.
    server.set_sidereal_time(7.0);
    client.gather(SETTLE);
    assert_eq!(pier(&server), "PIER_WEST");
    // The next go-to to it changes sides.
    client.arrive(6.0, 20.0);
    assert_eq!(pier(&server), "PIER_EAST");

    // A forced side wins.
    client.switch("TARGETPIERSIDE", "PIER_WEST");
    client.next("TARGETPIERSIDE");
    client.arrive(6.0, 20.0);
    assert_eq!(pier(&server), "PIER_WEST");
}

#[test]
fn a_restarted_driver_reads_idle_while_the_motors_run() {
    let server = FakeIndiServer::start().unwrap();
    let mut client = connect(&server);
    client.track();
    server.restart_mount_driver();
    let gone = client.expect("delProperty");
    assert!(gone.contains(MOUNT) && !gone.contains("name="), "{gone}");
    let connection = client.next("CONNECTION");
    assert_eq!(state(&connection), "Idle");
    assert!(server.property(MOUNT, "RASTATUS").is_none());

    client.switch("CONNECTION", "CONNECT");
    let eq = client.until("EQUATORIAL_EOD_COORD", |e| e.starts_with("<set"));
    assert_eq!(state(&eq), "Idle");
    assert_eq!(running(&mut client), ("Ok".into(), "Busy".into()));
    let tracking = server.property(MOUNT, "TELESCOPE_TRACK_STATE").unwrap();
    assert_eq!(tracking.members[0].value, "Off");
    assert_eq!(tracking.members[1].value, "On");
}

#[test]
fn a_pulse_without_tracking_is_dropped_without_an_error() {
    let server = FakeIndiServer::start().unwrap();
    let mut client = connect(&server);
    client.next("RASTATUS");
    for (property, member) in [
        ("TELESCOPE_TIMED_GUIDE_WE", "TIMED_GUIDE_W"),
        ("TELESCOPE_TIMED_GUIDE_NS", "TIMED_GUIDE_N"),
    ] {
        client.pulse(property, member, PULSE_MS);
        let ns = client.next("TELESCOPE_TIMED_GUIDE_NS");
        let we = client.next("TELESCOPE_TIMED_GUIDE_WE");
        // Looks like a pulse that has finished.
        for reply in [ns, we] {
            assert_eq!(state(&reply), "Idle");
            assert!(!reply.contains("\n1500\n"), "{reply}");
        }
        assert_eq!(running(&mut client), ("Busy".into(), "Busy".into()));
    }
}

#[test]
fn the_driver_reconnects_by_itself_and_leaves_the_motors_running() {
    let server = FakeIndiServer::start().unwrap();
    let mut client = connect(&server);
    client.track();
    let dropped = Instant::now();
    server.drop_mount_link();
    let off = client.next("CONNECTION");
    assert_eq!(state(&off), "Idle");
    assert_eq!(value(&off, "DISCONNECT"), "On");
    let gone = client.expect("delProperty");
    assert!(gone.contains(MOUNT), "{gone}");

    let back = client.next("CONNECTION");
    assert!(dropped.elapsed() >= RECONNECT);
    assert_eq!(state(&back), "Ok");
    assert_eq!(value(&back, "CONNECT"), "On");
    let eq = client.until("EQUATORIAL_EOD_COORD", |e| e.starts_with("<set"));
    assert_eq!(state(&eq), "Idle");
    assert_eq!(running(&mut client), ("Ok".into(), "Busy".into()));
    // The client sent only its first connect and the tracking command.
    let commands = server
        .received()
        .iter()
        .filter(|m| m.element.name.starts_with("new"))
        .count();
    assert_eq!(commands, 2);
}

#[test]
fn after_a_power_cycle_the_reconnected_driver_reports_home() {
    let server = FakeIndiServer::start().unwrap();
    server.set_sidereal_time(5.0);
    let mut client = connect(&server);
    client.track();
    client.arrive(3.0, 20.0);
    server.cycle_mount_power();
    client.until("CONNECTION", |e| state(e) == "Ok");
    let eq = client.until("EQUATORIAL_EOD_COORD", |e| e.starts_with("<set"));
    // Home: the pole, six hours of right ascension from the sidereal time.
    assert_eq!(number(&eq, "DEC"), 90.0);
    assert!((number(&eq, "RA") - 11.0).abs() < 0.01, "{eq}");
    assert_eq!(running(&mut client), ("Busy".into(), "Busy".into()));
    assert_eq!(pier(&server), "PIER_WEST");
}

#[test]
fn sidereal_time_is_scripted_and_runs_at_the_real_rate() {
    let server = FakeIndiServer::start().unwrap();
    let before = Instant::now();
    server.set_sidereal_time(23.999_9);
    let after = Instant::now();
    std::thread::sleep(Duration::from_secs(1));
    let earliest = after.elapsed();
    let now = server.sidereal_time();
    let latest = before.elapsed();
    // It wraps at 24 h.
    let passed = (now - 23.999_9).rem_euclid(24.0) * 3600.0;
    assert!(passed >= earliest.as_secs_f64() * SIDEREAL_RATE - 1e-6);
    assert!(passed <= latest.as_secs_f64() * SIDEREAL_RATE + 1e-6);

    server.set_sidereal_time(5.0);
    let mut client = connect(&server);
    let first = number(&client.next("TIME_LST"), "LST");
    let second = number(&client.next("TIME_LST"), "LST");
    assert!((5.0..5.01).contains(&first), "{first}");
    assert!(second > first);
    server.set_sidereal_time(17.0);
    client.until("TIME_LST", |e| (17.0..17.01).contains(&number(e, "LST")));
}

#[test]
fn a_short_pulse_is_done_at_once_and_a_dec_pulse_stops_when_it_ends() {
    let server = FakeIndiServer::start().unwrap();
    let mut client = connect(&server);
    client.track();
    client.pulse(
        "TELESCOPE_TIMED_GUIDE_WE",
        "TIMED_GUIDE_E",
        PULSE_TIMER_LIMIT_MS - 1,
    );
    assert_eq!(state(&client.next("TELESCOPE_TIMED_GUIDE_WE")), "Idle");

    client.pulse("TELESCOPE_TIMED_GUIDE_NS", "TIMED_GUIDE_N", PULSE_MS);
    assert_eq!(state(&client.next("TELESCOPE_TIMED_GUIDE_NS")), "Busy");
    // Nothing is read from the controller while a timed pulse is pending.
    client.gather(Duration::from_millis(100));
    let during = client.gather(SETTLE);
    assert!(during.is_empty(), "{during:?}");
    assert_eq!(state(&client.next("TELESCOPE_TIMED_GUIDE_NS")), "Idle");
    assert_eq!(running(&mut client), ("Ok".into(), "Busy".into()));
}

#[test]
fn a_held_pulse_outlives_its_length_and_ends_when_told() {
    let server = FakeIndiServer::start().unwrap();
    let mut client = connect(&server);
    client.track();
    server.hold_mount_pulses();
    client.pulse(
        "TELESCOPE_TIMED_GUIDE_WE",
        "TIMED_GUIDE_W",
        PULSE_TIMER_LIMIT_MS,
    );
    assert_eq!(state(&client.next("TELESCOPE_TIMED_GUIDE_WE")), "Busy");
    client.gather(Duration::from_millis(100));
    let during = client.gather(SETTLE);
    assert!(during.is_empty(), "{during:?}");

    server.end_mount_pulses();
    assert_eq!(state(&client.next("TELESCOPE_TIMED_GUIDE_WE")), "Idle");
}

#[test]
fn coordinates_out_of_range_are_ignored_and_what_is_not_modeled_is_alert() {
    let server = FakeIndiServer::start().unwrap();
    let mut client = connect(&server);
    client.next("RASTATUS");
    client.go_to(24.5, 0.0);
    client.go_to(1.0, 91.0);
    let replies = client.gather(SETTLE);
    assert!(
        replies
            .iter()
            .filter(|e| is_about(e, "EQUATORIAL_EOD_COORD"))
            .all(|e| state(e) == "Idle"),
        "{replies:?}"
    );
    assert_eq!(running(&mut client), ("Busy".into(), "Busy".into()));

    client.switch("ON_COORD_SET", "SYNC");
    client.next("ON_COORD_SET");
    client.go_to(1.0, 0.0);
    client.until("EQUATORIAL_EOD_COORD", |e| state(e) == "Alert");
    client.switch("TELESCOPE_PARK", "PARK");
    assert_eq!(state(&client.next("TELESCOPE_PARK")), "Alert");
    assert_eq!(running(&mut client), ("Busy".into(), "Busy".into()));
}

#[test]
fn a_go_to_ends_idle_when_asked_to_slew_and_not_to_track() {
    let server = FakeIndiServer::start().unwrap();
    server.set_sidereal_time(5.0);
    let mut client = connect(&server);
    client.switch("ON_COORD_SET", "SLEW");
    client.next("ON_COORD_SET");
    client.go_to(3.0, 20.0);
    client.until("EQUATORIAL_EOD_COORD", |e| state(e) == "Busy");
    // A second go-to is refused while the first runs.
    client.go_to(4.0, 20.0);
    client.until("EQUATORIAL_EOD_COORD", |e| state(e) == "Alert");
    let arrived = client.until("EQUATORIAL_EOD_COORD", |e| state(e) == "Idle");
    assert!((number(&arrived, "RA") - 3.0).abs() < 0.001, "{arrived}");
    assert_eq!(running(&mut client), ("Busy".into(), "Busy".into()));
}

#[test]
fn only_a_connected_driver_stops_the_motors_when_disconnected() {
    let server = FakeIndiServer::start().unwrap();
    let mut client = connect(&server);
    client.track();
    server.restart_mount_driver();
    client.switch("CONNECTION", "DISCONNECT");
    client.switch("CONNECTION", "CONNECT");
    client.until("CONNECTION", |e| state(e) == "Ok");
    assert_eq!(running(&mut client).0, "Ok");

    client.switch("CONNECTION", "DISCONNECT");
    client.until("CONNECTION", |e| state(e) == "Idle");
    client.switch("CONNECTION", "CONNECT");
    client.until("CONNECTION", |e| state(e) == "Ok");
    assert_eq!(running(&mut client), ("Busy".into(), "Busy".into()));
}

#[test]
fn a_stop_during_a_pulse_leaves_its_timer_to_restart_the_motor() {
    let server = FakeIndiServer::start().unwrap();
    let mut client = connect(&server);
    client.track();
    client.pulse("TELESCOPE_TIMED_GUIDE_WE", "TIMED_GUIDE_E", PULSE_MS);
    assert_eq!(state(&client.next("TELESCOPE_TIMED_GUIDE_WE")), "Busy");
    client.switch("TELESCOPE_ABORT_MOTION", "ABORT");
    assert_eq!(state(&client.next("TELESCOPE_TIMED_GUIDE_WE")), "Idle");
    client.next("TELESCOPE_ABORT_MOTION");
    // The timer's own report.
    client.next("TELESCOPE_TIMED_GUIDE_WE");
    assert_eq!(running(&mut client).0, "Ok");
}

#[test]
fn a_driver_that_is_not_connected_does_not_move_the_mount() {
    let server = FakeIndiServer::start().unwrap();
    // A test's own switch: the driver has not defined one yet.
    server.define(Property::new(
        MOUNT,
        "TELESCOPE_TRACK_STATE",
        Kind::Switch,
        "rw",
        vec![
            Member::new("TRACK_ON", "Off"),
            Member::new("TRACK_OFF", "On"),
        ],
    ));
    let mut client = Client::open(&server);
    client.get_properties();
    client.switch("TELESCOPE_TRACK_STATE", "TRACK_ON");
    // Answered like any other property a test defines.
    let reply = client.until("TELESCOPE_TRACK_STATE", |e| e.starts_with("<set"));
    assert_eq!(state(&reply), "Ok");
    client.switch("CONNECTION", "CONNECT");
    assert_eq!(running(&mut client), ("Busy".into(), "Busy".into()));
}

#[test]
fn a_silenced_mount_reports_nothing_more() {
    let server = FakeIndiServer::start().unwrap();
    let mut client = connect(&server);
    client.next("RASTATUS");
    server.silence(MOUNT, None);
    client.gather(Duration::from_millis(100));
    client.go_to(1.0, 0.0);
    client.assert_quiet();
}

#[test]
fn a_parked_mount_refuses_a_go_to_and_tracking() {
    let server = FakeIndiServer::start().unwrap();
    server.set_mount_parked(true);
    let mut client = connect(&server);
    client.next("RASTATUS");
    client.go_to(3.0, 20.0);
    client.until("EQUATORIAL_EOD_COORD", |e| state(e) == "Alert");
    client.switch("TELESCOPE_TRACK_STATE", "TRACK_ON");
    client.gather(SETTLE);
    assert_eq!(running(&mut client), ("Busy".into(), "Busy".into()));
    let park = server.property(MOUNT, "TELESCOPE_PARK").unwrap();
    assert_eq!(park.members[0].value, "On");
}

#[test]
fn a_go_to_past_a_scripted_limit_is_rejected_and_stops_tracking_and_otherwise_goes() {
    let server = FakeIndiServer::start().unwrap();
    server.set_sidereal_time(5.0);
    let mut client = connect(&server);
    client.next("RASTATUS");
    client.track();
    // No limit by default: a target 9 h from the meridian is slewed to.
    client.arrive(14.0, 20.0);
    client.track();

    server.set_mount_goto_limit(Some(7.0));
    // Within the limit it goes.
    client.arrive(6.0, 20.0);
    client.track();
    // Past it: Alert, nothing slews, and tracking is off.
    client.go_to(14.0, 20.0);
    client.until("EQUATORIAL_EOD_COORD", |e| state(e) == "Alert");
    let lights = client.fresh("RASTATUS");
    assert_eq!(value(&lights, "RARunning"), "Busy", "{lights}");
    let tracking = server.property(MOUNT, "TELESCOPE_TRACK_STATE").unwrap();
    assert_eq!(tracking.members[0].value, "Off");
}
