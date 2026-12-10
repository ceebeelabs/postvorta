//! The mount's status against the fake INDI server.

mod common;

use std::time::Duration;

use common::{LONG, runtime, unknown_because, until};
use postvorta_indi::{Client, Command, DeviceHandle, IndiMountStatus};
use postvorta_model::{
    Link, Motor, MountReport, MountStatus, NamedNumber, NoPulse, OnCoordSet, Outcome, Park,
    PierSide, Reading, TargetPierSide, Tracking, Why,
};
use postvorta_testkit::indi::{CAMERA, FakeIndiServer, Kind, MOUNT, Member, Property, State};
use tokio::time::{Instant, sleep};

/// A client that only reads, and the status built on it.
struct Rig {
    server: FakeIndiServer,
    client: Client,
    status: IndiMountStatus,
}

async fn rig() -> Rig {
    let server = FakeIndiServer::start().unwrap();
    let (client, _claims) = Client::new(server.address());
    client.connect(LONG).await.unwrap();
    until(&client, |s| {
        s.switch(MOUNT, "CONNECTION", "CONNECT").settled().is_some()
    })
    .await;
    Rig {
        status: IndiMountStatus::new(client.clone(), MOUNT),
        server,
        client,
    }
}

async fn reports(rig: &Rig, done: impl Fn(&MountReport) -> bool) -> MountReport {
    let deadline = Instant::now() + LONG;
    loop {
        let report = rig.status.report();
        if done(&report) {
            return report;
        }
        assert!(Instant::now() < deadline, "{report:#?}");
        sleep(Duration::from_millis(5)).await;
    }
}

/// Whoever commands the mount in a test. The status never does.
struct Other {
    client: Client,
    handle: DeviceHandle,
}

async fn other(server: &FakeIndiServer) -> Other {
    let (client, mut claims) = Client::new(server.address());
    client.connect(LONG).await.unwrap();
    until(&client, |s| {
        s.switch(MOUNT, "CONNECTION", "CONNECT").settled().is_some()
    })
    .await;
    Other {
        handle: claims.take(MOUNT).unwrap(),
        client,
    }
}

impl Other {
    async fn switch(&self, property: &str, member: &str, within: Duration) -> Outcome {
        // The tracking switch stays busy, so any report of it will do.
        until(&self.client, |s| {
            !matches!(s.members(MOUNT, property), Reading::Unknown(_))
        })
        .await;
        let command = Command::Switch(vec![(member.to_string(), true)]);
        self.handle.send(property, command, within).await
    }

    async fn connect(&self) {
        let outcome = self.switch("CONNECTION", "CONNECT", LONG).await;
        assert_eq!(outcome, Outcome::Done);
    }
}

/// Every part of the report that comes from a property the mount defines only
/// while connected.
fn all_have_values(r: &MountReport) -> bool {
    r.park.settled().is_some()
        && r.tracking.settled().is_some()
        && r.ra_axis.initialized.settled().is_some()
        && r.ra_axis.motor.settled().is_some()
        && r.dec_axis.initialized.settled().is_some()
        && r.dec_axis.motor.settled().is_some()
        && r.pier_side.settled().is_some()
        && r.position.settled().is_some()
        && r.sidereal_time.settled().is_some()
        && r.target_pier_side.settled().is_some()
        && r.on_coord_set.settled().is_some()
        && r.sync_points.settled().is_some()
        && r.sync_delta.settled().is_some()
        && r.guide_ns.settled().is_some()
        && r.guide_we.settled().is_some()
}

fn all_unknown(report: MountReport, why: Why) {
    unknown_because(report.guide_ns, why);
    unknown_because(report.guide_we, why);
    unknown_because(report.park, why);
    unknown_because(report.tracking, why);
    unknown_because(report.ra_axis.initialized, why);
    unknown_because(report.ra_axis.motor, why);
    unknown_because(report.dec_axis.initialized, why);
    unknown_because(report.dec_axis.motor, why);
    unknown_because(report.pier_side, why);
    unknown_because(report.position, why);
    unknown_because(report.sidereal_time, why);
    unknown_because(report.target_pier_side, why);
    unknown_because(report.on_coord_set, why);
    unknown_because(report.sync_points, why);
    unknown_because(report.sync_delta, why);
}

fn delta(ra: f64, dec: f64) -> Vec<NamedNumber> {
    [("STANDARDSYNC_RA", ra), ("STANDARDSYNC_DE", dec)]
        .map(|(name, value)| NamedNumber {
            name: name.to_string(),
            value,
        })
        .to_vec()
}

/// A property a test makes up on a mount that is not connected, so that the
/// fake's driver never overwrites it.
fn define(rig: &Rig, name: &str, kind: Kind, state: State, members: &[(&str, &str)]) {
    let members = members.iter().map(|(m, v)| Member::new(m, v)).collect();
    let mut property = Property::new(MOUNT, name, kind, "ro", members);
    property.state = state;
    rig.server.define(property);
}

/// Waits until the client has taken in everything defined before this call.
async fn settle(rig: &Rig, marker: &str) {
    define(rig, marker, Kind::Text, State::Ok, &[("M", "x")]);
    until(&rig.client, |s| {
        s.members(MOUNT, marker).settled().is_some()
    })
    .await;
}

#[test]
fn the_report_holds_what_the_mount_reports() {
    runtime(async {
        let rig = rig().await;
        rig.server.set_sidereal_time(5.0);
        let before = rig.status.report();
        assert_eq!(before.connection.settled(), Some(&Link::Disconnected));
        all_unknown(before, Why::NeverReported);

        let other = other(&rig.server).await;
        other.connect().await;
        let report = reports(&rig, all_have_values).await;
        assert_eq!(report.connection.settled(), Some(&Link::Connected));
        assert_eq!(report.park.settled(), Some(&Park::Unparked));
        assert_eq!(report.tracking.settled(), Some(&Tracking::Off));
        for axis in [&report.ra_axis, &report.dec_axis] {
            assert_eq!(axis.initialized.settled(), Some(&true));
            assert_eq!(axis.motor.settled(), Some(&Motor::Stopped));
        }
        assert_eq!(report.pier_side.settled(), Some(&PierSide::West));
        // At home: the pole, six hours of right ascension from the time.
        let position = report.position.settled().unwrap();
        assert_eq!(position.dec().get(), 90.0);
        assert!((position.ra().get() - 11.0).abs() < 0.01, "{position:?}");
        let lst = report.sidereal_time.settled().unwrap().hours().get();
        assert!((5.0..5.01).contains(&lst), "{lst}");
        assert_eq!(
            report.target_pier_side.settled(),
            Some(&TargetPierSide::Auto)
        );
        assert_eq!(report.on_coord_set.settled(), Some(&OnCoordSet::Track));
        assert_eq!(report.sync_points.settled(), Some(&0));
        assert_eq!(report.sync_delta.settled(), Some(&delta(0.0, 0.0)));

        let outcome = other.switch("CONNECTION", "DISCONNECT", LONG).await;
        assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
        let report = reports(&rig, |r| {
            r.connection.settled() == Some(&Link::Disconnected) && r.park.settled().is_none()
        })
        .await;
        all_unknown(report, Why::Deleted);

        rig.server.drop_connections();
        let report = reports(&rig, |r| r.connection.settled().is_none()).await;
        all_unknown(report, Why::ConnectionLost);
    });
}

#[test]
fn a_guide_pulse_being_timed_reads_busy_and_no_pulse_reads_settled() {
    runtime(async {
        let rig = rig().await;
        let other = other(&rig.server).await;
        other.connect().await;
        let report = reports(&rig, all_have_values).await;
        assert_eq!(report.guide_ns.settled(), Some(&NoPulse));
        assert_eq!(report.guide_we.settled(), Some(&NoPulse));

        // The driver answers a pulse it is timing Busy, and Idle when over.
        for (property, busy) in [
            ("TELESCOPE_TIMED_GUIDE_WE", "we"),
            ("TELESCOPE_TIMED_GUIDE_NS", "ns"),
        ] {
            rig.server.update(MOUNT, property, State::Busy, &[]);
            let report = reports(&rig, |r| {
                let reading = if busy == "we" {
                    &r.guide_we
                } else {
                    &r.guide_ns
                };
                matches!(reading, Reading::Busy(_))
            })
            .await;
            // The other axis is not affected.
            let other_reading = if busy == "we" {
                &report.guide_ns
            } else {
                &report.guide_we
            };
            assert_eq!(other_reading.settled(), Some(&NoPulse));
            rig.server.update(MOUNT, property, State::Idle, &[]);
            reports(&rig, |r| {
                r.guide_ns.settled().is_some() && r.guide_we.settled().is_some()
            })
            .await;
        }

        // An alert is no value either.
        rig.server
            .update(MOUNT, "TELESCOPE_TIMED_GUIDE_NS", State::Alert, &[]);
        reports(&rig, |r| matches!(r.guide_ns, Reading::Alert(_))).await;
    });
}

#[test]
fn a_parked_mount_and_its_sync_data_are_reported() {
    runtime(async {
        let rig = rig().await;
        rig.server.set_mount_parked(true);
        rig.server.set_mount_sync_data(3, 0.25, -0.5);
        let other = other(&rig.server).await;
        other.connect().await;
        let report = reports(&rig, |r| {
            all_have_values(r) && r.sync_points.settled() == Some(&3)
        })
        .await;
        assert_eq!(report.park.settled(), Some(&Park::Parked));
        assert_eq!(report.sync_delta.settled(), Some(&delta(0.25, -0.5)));

        // Parked is on disk. Sync data that was not saved is gone with the
        // driver.
        rig.server.restart_mount_driver();
        reports(&rig, |r| r.park.settled().is_none()).await;
        other.connect().await;
        let report = reports(&rig, all_have_values).await;
        assert_eq!(report.park.settled(), Some(&Park::Parked));
        assert_eq!(report.sync_points.settled(), Some(&0));
        assert_eq!(report.sync_delta.settled(), Some(&delta(0.0, 0.0)));
    });
}

/// The driver answers tracking on with Busy and off with Idle, never Ok, so
/// the command itself ends unknown and the report is what confirms it.
#[test]
fn tracking_on_and_off_are_confirmed_by_the_switch_and_the_axes() {
    runtime(async {
        let server = FakeIndiServer::start().unwrap();
        let (client, mut claims) = Client::new(server.address());
        client.connect(LONG).await.unwrap();
        let sender = Other {
            handle: claims.take(MOUNT).unwrap(),
            client: client.clone(),
        };
        let rig = Rig {
            status: IndiMountStatus::new(client.clone(), MOUNT),
            server,
            client,
        };
        sender.connect().await;
        reports(&rig, all_have_values).await;

        let within = Duration::from_secs(1);
        let outcome = sender
            .switch("TELESCOPE_TRACK_STATE", "TRACK_ON", within)
            .await;
        assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
        let report = reports(&rig, |r| {
            r.tracking.settled() == Some(&Tracking::On)
                && r.ra_axis.motor.settled() == Some(&Motor::Running)
        })
        .await;
        assert_eq!(report.dec_axis.motor.settled(), Some(&Motor::Stopped));

        let outcome = sender
            .switch("TELESCOPE_TRACK_STATE", "TRACK_OFF", within)
            .await;
        assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
        reports(&rig, |r| {
            r.tracking.settled() == Some(&Tracking::Off)
                && r.ra_axis.motor.settled() == Some(&Motor::Stopped)
        })
        .await;
    });
}

#[test]
fn a_light_is_running_or_stopped_and_idle_or_alert_is_no_value() {
    runtime(async {
        let rig = rig().await;
        let lights = |initialized, running, state| {
            for axis in ["RA", "DE"] {
                define(
                    &rig,
                    &format!("{axis}STATUS"),
                    Kind::Light,
                    state,
                    &[
                        (&format!("{axis}Initialized"), initialized),
                        (&format!("{axis}Running"), running),
                    ],
                );
            }
        };
        for (running, motor) in [("Ok", Motor::Running), ("Busy", Motor::Stopped)] {
            lights("Ok", running, State::Idle);
            let report = reports(&rig, |r| r.ra_axis.motor.settled() == Some(&motor)).await;
            assert_eq!(report.dec_axis.motor.settled(), Some(&motor));
            assert_eq!(report.ra_axis.initialized.settled(), Some(&true));
        }

        lights("Ok", "Idle", State::Idle);
        let report = reports(&rig, |r| r.ra_axis.motor.settled().is_none()).await;
        unknown_because(report.ra_axis.motor, Why::Unreadable);
        unknown_because(report.dec_axis.motor, Why::Unreadable);

        lights("Alert", "Alert", State::Idle);
        let report = reports(&rig, |r| matches!(r.ra_axis.motor, Reading::Alert(_))).await;
        for axis in [report.ra_axis, report.dec_axis] {
            assert!(matches!(axis.initialized, Reading::Alert(_)), "{axis:?}");
            assert!(matches!(axis.motor, Reading::Alert(_)), "{axis:?}");
        }

        // The driver sends Alert for an axis that is not initialized; what
        // Idle or Busy there would mean is not known.
        for light in ["Idle", "Busy"] {
            lights(light, "Ok", State::Idle);
            let report = reports(&rig, |r| {
                matches!(r.ra_axis.initialized, Reading::Unknown(Why::Unreadable))
            })
            .await;
            unknown_because(report.dec_axis.initialized, Why::Unreadable);
            lights("Ok", "Ok", State::Idle);
            reports(&rig, |r| r.ra_axis.initialized.settled() == Some(&true)).await;
        }

        // The state of the whole property still counts.
        lights("Ok", "Ok", State::Alert);
        let report = reports(&rig, |r| matches!(r.ra_axis.motor, Reading::Alert(_))).await;
        assert!(matches!(report.dec_axis.motor, Reading::Alert(_)));
    });
}

#[test]
fn a_pier_side_is_one_switch_on_and_no_other_number() {
    runtime(async {
        let rig = rig().await;
        let side = |west, east| {
            define(
                &rig,
                "TELESCOPE_PIER_SIDE",
                Kind::Switch,
                State::Ok,
                &[("PIER_WEST", west), ("PIER_EAST", east)],
            );
        };
        for (west, east, expected) in [
            ("On", "Off", Some(PierSide::West)),
            ("Off", "Off", None),
            ("Off", "On", Some(PierSide::East)),
            ("On", "On", None),
            // One that cannot be read may be on.
            ("On", "?", None),
        ] {
            side(west, east);
            settle(&rig, &format!("M{west}{east}")).await;
            let pier = rig.status.report().pier_side;
            match expected {
                Some(side) => assert_eq!(pier.settled(), Some(&side)),
                None => unknown_because(pier, Why::Unreadable),
            }
        }
    });
}

#[test]
fn each_one_of_many_switch_is_read_only_with_one_known_member_on() {
    runtime(async {
        let rig = rig().await;
        let park = |parked, unparked| {
            define(
                &rig,
                "TELESCOPE_PARK",
                Kind::Switch,
                State::Idle,
                &[("PARK", parked), ("UNPARK", unparked)],
            );
        };
        let target = |auto, west, east| {
            define(
                &rig,
                "TARGETPIERSIDE",
                Kind::Switch,
                State::Idle,
                &[("AUTO", auto), ("PIER_WEST", west), ("PIER_EAST", east)],
            );
        };
        let coord = |track, slew, sync, flip| {
            define(
                &rig,
                "ON_COORD_SET",
                Kind::Switch,
                State::Ok,
                &[
                    ("TRACK", track),
                    ("SLEW", slew),
                    ("SYNC", sync),
                    ("FLIP", flip),
                ],
            );
        };
        // As the driver defines the park switch before it knows.
        park("Off", "Off");
        target("Off", "Off", "Off");
        coord("Off", "Off", "Off", "On");
        settle(&rig, "M1").await;
        let report = rig.status.report();
        unknown_because(report.park, Why::Unreadable);
        unknown_because(report.target_pier_side, Why::Unreadable);
        unknown_because(report.on_coord_set, Why::Unreadable);

        park("On", "Off");
        target("Off", "On", "Off");
        coord("Off", "On", "Off", "Off");
        settle(&rig, "M2").await;
        let report = rig.status.report();
        assert_eq!(report.park.settled(), Some(&Park::Parked));
        assert_eq!(
            report.target_pier_side.settled(),
            Some(&TargetPierSide::West)
        );
        assert_eq!(report.on_coord_set.settled(), Some(&OnCoordSet::Slew));

        target("Off", "Off", "On");
        coord("Off", "Off", "On", "Off");
        settle(&rig, "M3").await;
        let report = rig.status.report();
        assert_eq!(
            report.target_pier_side.settled(),
            Some(&TargetPierSide::East)
        );
        assert_eq!(report.on_coord_set.settled(), Some(&OnCoordSet::Sync));

        rig.server.update(MOUNT, "TELESCOPE_PARK", State::Busy, &[]);
        let report = reports(&rig, |r| matches!(r.park, Reading::Busy(_))).await;
        assert_eq!(report.park.settled(), None);
    });
}

/// The driver reports Busy for as long as it is tracking.
#[test]
fn a_busy_tracking_switch_with_tracking_on_is_tracking() {
    runtime(async {
        let rig = rig().await;
        let track = |state, on, off| {
            define(
                &rig,
                "TELESCOPE_TRACK_STATE",
                Kind::Switch,
                state,
                &[("TRACK_ON", on), ("TRACK_OFF", off)],
            );
        };
        track(State::Busy, "On", "Off");
        settle(&rig, "M1").await;
        assert_eq!(rig.status.report().tracking.settled(), Some(&Tracking::On));

        // Nothing else is read out of a busy switch.
        for (marker, on, off) in [("M2", "Off", "On"), ("M3", "On", "On")] {
            track(State::Busy, on, off);
            settle(&rig, marker).await;
            let tracking = rig.status.report().tracking;
            assert!(matches!(tracking, Reading::Busy(_)), "{tracking:?}");
        }

        track(State::Alert, "On", "Off");
        settle(&rig, "M4").await;
        let tracking = rig.status.report().tracking;
        assert!(matches!(tracking, Reading::Alert(_)), "{tracking:?}");
    });
}

/// Before the driver has read the controller it holds start values: 12 h of
/// sidereal time, and 0 h, 0° for the position.
#[test]
fn start_values_are_not_a_sidereal_time_or_a_position() {
    runtime(async {
        let rig = rig().await;
        let numbers = |name: &str, state, members: &[(&str, &str)]| {
            define(&rig, name, Kind::Number, state, members);
        };
        let position = [("RA", "0"), ("DEC", "0")];
        numbers("TIME_LST", State::Idle, &[("LST", "12")]);
        numbers("EQUATORIAL_EOD_COORD", State::Idle, &position);
        settle(&rig, "M1").await;
        let report = rig.status.report();
        unknown_because(report.sidereal_time, Why::Unreadable);
        unknown_because(report.position, Why::Unreadable);

        numbers("TIME_LST", State::Ok, &[("LST", "12")]);
        settle(&rig, "M2").await;
        let report = rig.status.report();
        assert_eq!(report.sidereal_time.settled().unwrap().hours().get(), 12.0);
        assert!(report.position.settled().is_some());

        numbers("EQUATORIAL_EOD_COORD", State::Busy, &position);
        settle(&rig, "M3").await;
        let busy = rig.status.report().position;
        assert!(matches!(busy, Reading::Busy(_)), "{busy:?}");

        // Out of range.
        numbers("TIME_LST", State::Ok, &[("LST", "24")]);
        numbers(
            "EQUATORIAL_EOD_COORD",
            State::Ok,
            &[("RA", "1"), ("DEC", "91")],
        );
        settle(&rig, "M4").await;
        let report = rig.status.report();
        unknown_because(report.sidereal_time, Why::Unreadable);
        unknown_because(report.position, Why::Unreadable);
    });
}

#[test]
fn sync_data_that_is_not_a_count_or_cannot_be_read_is_unknown() {
    runtime(async {
        let rig = rig().await;
        for (marker, points) in [("M1", "1.5"), ("M2", "-1"), ("M3", "many")] {
            define(
                &rig,
                "ALIGNCOUNT",
                Kind::Number,
                State::Idle,
                &[("ALIGNCOUNT_POINTS", points)],
            );
            define(
                &rig,
                "STANDARDSYNC",
                Kind::Number,
                State::Idle,
                &[("STANDARDSYNC_RA", "0"), ("STANDARDSYNC_DE", points)],
            );
            settle(&rig, marker).await;
            let report = rig.status.report();
            unknown_because(report.sync_points, Why::Unreadable);
            if points == "many" {
                unknown_because(report.sync_delta, Why::Unreadable);
            }
        }
    });
}

#[test]
fn reading_a_connected_disconnected_and_restarted_mount_sends_no_command() {
    runtime(async {
        // The first connection is the reader's.
        let rig = rig().await;
        let other = other(&rig.server).await;
        let connected = |r: &MountReport| r.connection.settled() == Some(&Link::Connected);
        let gone = |r: &MountReport| r.park.settled().is_none();

        other.connect().await;
        reports(&rig, all_have_values).await;
        let within = Duration::from_millis(500);
        let outcome = other
            .switch("TELESCOPE_TRACK_STATE", "TRACK_ON", within)
            .await;
        assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
        reports(&rig, |r| r.tracking.settled() == Some(&Tracking::On)).await;

        // The driver loses the controller and reconnects by itself.
        rig.server.drop_mount_link();
        reports(&rig, gone).await;
        let report = reports(&rig, |r| connected(r) && all_have_values(r)).await;
        assert_eq!(report.tracking.settled(), Some(&Tracking::Off));
        assert_eq!(report.ra_axis.motor.settled(), Some(&Motor::Running));

        // The driver restarts: not connected, and the motors still run.
        rig.server.restart_mount_driver();
        reports(&rig, |r| {
            r.connection.settled() == Some(&Link::Disconnected) && gone(r)
        })
        .await;
        other.connect().await;
        let report = reports(&rig, all_have_values).await;
        assert_eq!(report.tracking.settled(), Some(&Tracking::Off));
        assert_eq!(report.ra_axis.motor.settled(), Some(&Motor::Running));

        let outcome = other.switch("CONNECTION", "DISCONNECT", LONG).await;
        assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
        reports(&rig, gone).await;
        other.connect().await;
        reports(&rig, all_have_values).await;

        // The reader loses the server and comes back, as after a restart.
        rig.server.drop_connections();
        reports(&rig, |r| r.connection.settled().is_none()).await;
        rig.client.connect(LONG).await.unwrap();
        reports(&rig, all_have_values).await;

        let received = rig.server.received();
        // The reader was connections 1 and 3.
        assert!(received.iter().any(|r| r.connection == 3));
        let of_the_other = |id| id == 2;
        assert!(
            received
                .iter()
                .filter(|r| !of_the_other(r.connection))
                .all(|r| r.element.name == "getProperties"),
            "{received:#?}"
        );
        // Only what this test's other client was told to send.
        let commands: Vec<String> = received
            .iter()
            .filter(|r| of_the_other(r.connection) && r.element.name != "getProperties")
            .map(|r| r.element.children[0].attribute("name").unwrap().to_string())
            .collect();
        assert_eq!(
            commands,
            ["CONNECT", "TRACK_ON", "CONNECT", "DISCONNECT", "CONNECT"]
        );
    });
}

#[test]
fn the_loss_count_grows_for_a_loss_that_is_over_before_the_next_read() {
    runtime(async {
        let rig = rig().await;
        let other = other(&rig.server).await;
        other.connect().await;
        reports(&rig, |r| r.tracking.settled().is_some()).await;
        let before = rig.status.report().connection_losses;
        assert_eq!(rig.status.report().connection_losses, before);

        // The link drops and the driver connects again by itself, with no
        // read in between.
        rig.server.drop_mount_link();
        let deadline = Instant::now() + LONG;
        let mut lost = false;
        let mut back = false;
        while !back {
            assert!(Instant::now() < deadline);
            let snapshot = rig.client.snapshot();
            let link = snapshot.switch(MOUNT, "CONNECTION", "CONNECT");
            lost |= link.settled() == Some(&false);
            back = lost && link.settled() == Some(&true);
            sleep(Duration::from_millis(5)).await;
        }
        let report = reports(&rig, |r| r.tracking.settled().is_some()).await;
        assert_eq!(report.connection_losses, before + 1);

        // The same device, restarted: its properties are deleted.
        rig.server.restart_mount_driver();
        reports(&rig, |r| {
            r.connection.settled() == Some(&Link::Disconnected)
        })
        .await;
        other.connect().await;
        let report = reports(&rig, |r| r.tracking.settled().is_some()).await;
        assert!(report.connection_losses > before + 1);

        // The server connection itself.
        let before = report.connection_losses;
        rig.server.drop_connections();
        reports(&rig, |r| r.connection.settled().is_none()).await;
        assert!(rig.status.report().connection_losses > before);
        let during = rig.status.report().connection_losses;
        rig.client.connect(LONG).await.unwrap();
        let report = reports(&rig, |r| r.tracking.settled().is_some()).await;
        assert_eq!(report.connection_losses, during);
    });
}

/// `CONNECT` that was on and can no longer be read is a loss: nothing says the
/// connection held.
#[test]
fn a_connect_that_becomes_unreadable_raises_the_loss_count() {
    runtime(async {
        let rig = rig().await;
        let other = other(&rig.server).await;
        other.connect().await;
        reports(&rig, |r| r.tracking.settled().is_some()).await;
        let before = rig.status.report().connection_losses;

        rig.server
            .update(MOUNT, "CONNECTION", State::Ok, &[("CONNECT", "Maybe")]);
        let report = reports(&rig, |r| r.connection.settled().is_none()).await;
        assert_eq!(report.connection_losses, before + 1);
    });
}

#[test]
fn another_devices_loss_leaves_the_mounts_count_unchanged() {
    runtime(async {
        let rig = rig().await;
        let other = other(&rig.server).await;
        other.connect().await;
        reports(&rig, |r| r.tracking.settled().is_some()).await;
        let on = [("CONNECT", "On"), ("DISCONNECT", "Off")];
        rig.server.update(CAMERA, "CONNECTION", State::Ok, &on);
        until(&rig.client, |s| {
            s.switch(CAMERA, "CONNECTION", "CONNECT").settled() == Some(&true)
        })
        .await;
        let mount = rig.status.report().connection_losses;
        let camera = rig.client.snapshot().connection_losses(CAMERA);

        let off = [("CONNECT", "Off"), ("DISCONNECT", "On")];
        rig.server.update(CAMERA, "CONNECTION", State::Ok, &off);
        until(&rig.client, |s| s.connection_losses(CAMERA) == camera + 1).await;
        assert_eq!(rig.status.report().connection_losses, mount);

        // The same for a device that is deleted.
        rig.server.update(CAMERA, "CONNECTION", State::Ok, &on);
        until(&rig.client, |s| {
            s.switch(CAMERA, "CONNECTION", "CONNECT").settled() == Some(&true)
        })
        .await;
        rig.server.delete(CAMERA, None);
        until(&rig.client, |s| s.connection_losses(CAMERA) == camera + 2).await;
        assert_eq!(rig.status.report().connection_losses, mount);
    });
}
