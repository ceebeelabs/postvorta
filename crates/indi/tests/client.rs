//! The client against the fake INDI server.

mod common;

use std::time::Duration;

use common::{LONG, runtime, unknown_because, until};
use postvorta_indi::{Client, Command, DeviceHandle, Snapshot};
use postvorta_model::{Outcome, Reading, Why};
use postvorta_testkit::indi::{
    CAMERA, FILTER_WHEEL, FakeIndiServer, Kind, Member, Property, State,
};
use tokio::time::{Instant, sleep};

const SHORT: Duration = Duration::from_millis(200);
/// The fake's mount. `rig` never connects it, so the switch the test defines
/// is a plain one, answered Ok.
const MOUNT: &str = "Fake Mount";
const TRACK: &str = "TELESCOPE_TRACK_STATE";

struct Rig {
    server: FakeIndiServer,
    client: Client,
    camera: DeviceHandle,
    wheel: DeviceHandle,
    mount: DeviceHandle,
}

fn track_state() -> Property {
    Property::new(
        MOUNT,
        TRACK,
        Kind::Switch,
        "rw",
        vec![
            Member::new("TRACK_ON", "Off"),
            Member::new("TRACK_OFF", "On"),
        ],
    )
}

fn track_on() -> Command {
    Command::Switch(vec![("TRACK_ON".into(), true)])
}

fn connect_switch() -> Command {
    Command::Switch(vec![("CONNECT".into(), true)])
}

fn slot(number: f64) -> Command {
    Command::Number(vec![("FILTER_SLOT_VALUE".into(), number)])
}

fn rig() -> Rig {
    let server = FakeIndiServer::start().unwrap();
    server.define(track_state());
    let (client, mut claims) = Client::new(server.address());
    Rig {
        camera: claims.take(CAMERA).unwrap(),
        wheel: claims.take(FILTER_WHEEL).unwrap(),
        mount: claims.take(MOUNT).unwrap(),
        server,
        client,
    }
}

async fn connect(client: &Client) {
    client.connect(LONG).await.unwrap();
    until(client, |s| {
        s.switch(CAMERA, "CONNECTION", "CONNECT")
            .settled()
            .is_some()
    })
    .await;
}

/// A rig whose client is connected and whose filter wheel is too.
async fn with_wheel() -> Rig {
    let rig = rig();
    connect(&rig.client).await;
    assert_eq!(
        rig.wheel.send("CONNECTION", connect_switch(), LONG).await,
        Outcome::Done
    );
    until(&rig.client, |s| {
        s.text(FILTER_WHEEL, "FILTER_NAME", "FILTER_SLOT_NAME_3")
            .settled()
            .is_some()
    })
    .await;
    rig
}

/// The names of the messages the fake got on one connection.
fn sent_on(server: &FakeIndiServer, connection: u64) -> Vec<String> {
    server
        .received()
        .into_iter()
        .filter(|r| r.connection == connection)
        .map(|r| r.element.name)
        .collect()
}

fn commands(server: &FakeIndiServer) -> usize {
    server
        .received()
        .iter()
        .filter(|r| r.element.name.starts_with("new"))
        .count()
}

/// Waits until the fake has received this many commands, without blocking the
/// runtime that has to write them.
async fn arrived(server: &FakeIndiServer, count: usize) {
    let deadline = Instant::now() + LONG;
    while commands(server) < count {
        assert!(Instant::now() < deadline, "{:?}", server.received());
        sleep(Duration::from_millis(5)).await;
    }
}

/// Waits for this many commands, then checks that no more follow.
async fn exactly_commands(server: &FakeIndiServer, count: usize) {
    arrived(server, count).await;
    sleep(SHORT).await;
    assert_eq!(commands(server), count);
}

fn slot_of(snapshot: &Snapshot) -> Reading<f64> {
    snapshot.number(FILTER_WHEEL, "FILTER_SLOT", "FILTER_SLOT_VALUE")
}

#[test]
fn properties_become_readings_and_only_get_properties_is_sent() {
    runtime(async {
        let rig = rig();
        unknown_because(slot_of(&rig.client.snapshot()), Why::NeverReported);
        connect(&rig.client).await;
        let snapshot = rig.client.snapshot();
        assert!(snapshot.is_connected());
        assert_eq!(
            snapshot.switch(CAMERA, "CONNECTION", "CONNECT").settled(),
            Some(&false)
        );
        // Not defined until the device is connected.
        unknown_because(slot_of(&snapshot), Why::NeverReported);
        // No enableBLOB and no command: just the request.
        assert_eq!(sent_on(&rig.server, 1), ["getProperties"]);
        let first = &rig.server.received()[0].element;
        assert_eq!(first.attribute("version"), Some("1.7"));
        assert!(rig.server.malformed().is_empty());
    });
}

#[test]
fn a_command_ends_as_the_device_says() {
    runtime(async {
        let rig = with_wheel().await;
        let moving = rig.wheel.send("FILTER_SLOT", slot(3.0), LONG);
        // Busy from the moment of sending, whatever was last reported.
        assert!(matches!(slot_of(&rig.client.snapshot()), Reading::Busy(_)));
        assert_eq!(moving.await, Outcome::Done);
        assert_eq!(slot_of(&rig.client.snapshot()).settled(), Some(&3.0));
        assert_eq!(
            rig.client
                .snapshot()
                .members(FILTER_WHEEL, "FILTER_NAME")
                .settled()
                .map(Vec::len),
            Some(3)
        );

        rig.server.alert_next(FILTER_WHEEL, "FILTER_SLOT");
        let failed = rig.wheel.send("FILTER_SLOT", slot(2.0), LONG).await;
        assert!(matches!(failed, Outcome::Failed(_)), "{failed:?}");
        assert!(matches!(slot_of(&rig.client.snapshot()), Reading::Alert(_)));
    });
}

#[test]
fn deletion_and_a_dropped_connection_make_readings_unknown() {
    runtime(async {
        let rig = with_wheel().await;
        rig.server.delete(FILTER_WHEEL, Some("FILTER_SLOT"));
        until(&rig.client, |s| {
            matches!(slot_of(s), Reading::Unknown(Why::Deleted))
        })
        .await;
        let name = |s: &Snapshot| s.text(FILTER_WHEEL, "FILTER_NAME", "FILTER_SLOT_NAME_1");
        assert!(name(&rig.client.snapshot()).settled().is_some());

        rig.server.delete(FILTER_WHEEL, None);
        until(&rig.client, |s| {
            matches!(name(s), Reading::Unknown(Why::Deleted))
        })
        .await;

        rig.server.drop_connections();
        until(&rig.client, |s| !s.is_connected()).await;
        let snapshot = rig.client.snapshot();
        assert!(snapshot.lost_because().is_some());
        unknown_because(
            snapshot.switch(CAMERA, "CONNECTION", "CONNECT"),
            Why::ConnectionLost,
        );
        unknown_because(name(&snapshot), Why::ConnectionLost);
    });
}

#[test]
fn a_property_deleted_while_a_command_waits_gives_unknown() {
    runtime(async {
        let rig = with_wheel().await;
        let moving = rig.wheel.send("FILTER_SLOT", slot(2.0), LONG);
        arrived(&rig.server, 2).await;
        rig.server.delete(FILTER_WHEEL, Some("FILTER_SLOT"));
        let outcome = moving.await;
        assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
    });
}

#[test]
fn an_expired_deadline_is_unknown_and_nothing_is_resent() {
    runtime(async {
        let rig = with_wheel().await;
        rig.server.silence(FILTER_WHEEL, Some("FILTER_SLOT"));
        let before = commands(&rig.server);
        let outcome = rig.wheel.send("FILTER_SLOT", slot(2.0), SHORT).await;
        assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
        unknown_because(slot_of(&rig.client.snapshot()), Why::Stale);
        exactly_commands(&rig.server, before + 1).await;
    });
}

#[test]
fn a_dropped_future_takes_nothing_back_and_the_deadline_still_counts() {
    runtime(async {
        let rig = with_wheel().await;
        rig.server.silence(FILTER_WHEEL, Some("FILTER_SLOT"));
        let before = commands(&rig.server);
        drop(rig.wheel.send("FILTER_SLOT", slot(2.0), SHORT));
        exactly_commands(&rig.server, before + 1).await;
        sleep(SHORT).await;
        unknown_because(slot_of(&rig.client.snapshot()), Why::Stale);
    });
}

#[test]
fn commands_that_overlap_are_both_unknown() {
    runtime(async {
        let rig = with_wheel().await;
        let before = commands(&rig.server);
        let first = rig.wheel.send("FILTER_SLOT", slot(2.0), LONG);
        let second = rig.wheel.send("FILTER_SLOT", slot(3.0), LONG);
        for outcome in [first.await, second.await] {
            assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
        }
        // Both were sent, once each.
        exactly_commands(&rig.server, before + 2).await;
        // The device answering does not say which command it answered.
        until(&rig.client, |s| slot_of(s).settled() == Some(&3.0)).await;
        let outcome = rig.wheel.send("FILTER_SLOT", slot(1.0), LONG).await;
        assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
        until(&rig.client, |s| slot_of(s).settled() == Some(&1.0)).await;
        // A new connection starts afresh.
        rig.server.drop_connections();
        until(&rig.client, |s| !s.is_connected()).await;
        connect(&rig.client).await;
        until(&rig.client, |s| slot_of(s).settled().is_some()).await;
        assert_eq!(
            rig.wheel.send("FILTER_SLOT", slot(2.0), LONG).await,
            Outcome::Done
        );
    });
}

#[test]
fn after_reconnecting_state_is_rebuilt_and_no_command_is_replayed() {
    runtime(async {
        let rig = with_wheel().await;
        rig.server.silence(FILTER_WHEEL, Some("FILTER_SLOT"));
        let waiting = rig.wheel.send("FILTER_SLOT", slot(2.0), LONG);
        arrived(&rig.server, 2).await;
        let before = commands(&rig.server);
        rig.server.drop_connections();
        let outcome = waiting.await;
        assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");

        // Changed while nobody was listening.
        rig.server.update(
            FILTER_WHEEL,
            "FILTER_NAME",
            State::Ok,
            &[("FILTER_SLOT_NAME_1", "Luminance")],
        );
        connect(&rig.client).await;
        until(&rig.client, |s| {
            s.text(FILTER_WHEEL, "FILTER_NAME", "FILTER_SLOT_NAME_1")
                .settled()
                .is_some_and(|n| n == "Luminance")
        })
        .await;
        // Silenced, so not redefined: nothing is left over from before.
        unknown_because(slot_of(&rig.client.snapshot()), Why::NeverReported);
        sleep(SHORT).await;
        assert_eq!(sent_on(&rig.server, 2), ["getProperties"]);
        assert_eq!(commands(&rig.server), before);
        assert!(rig.client.connect(LONG).await.is_err(), "already connected");
    });
}

#[test]
fn a_mount_command_is_sent_only_when_the_property_is_known() {
    runtime(async {
        let rig = rig();
        let refused = |outcome: Outcome| {
            assert!(matches!(outcome, Outcome::Refused(_)), "{outcome:?}");
        };
        // Allowed: connected and defined.
        refused(rig.mount.send(TRACK, track_on(), LONG).await);
        connect(&rig.client).await;
        until(&rig.client, |s| {
            s.switch(MOUNT, TRACK, "TRACK_ON").settled().is_some()
        })
        .await;
        assert_eq!(rig.mount.send(TRACK, track_on(), LONG).await, Outcome::Done);
        exactly_commands(&rig.server, 1).await;

        // The connection is lost.
        rig.server.drop_connections();
        until(&rig.client, |s| !s.is_connected()).await;
        refused(rig.mount.send(TRACK, track_on(), LONG).await);

        // Reconnected, but the mount has not been reported again.
        rig.server.silence(MOUNT, None);
        connect(&rig.client).await;
        refused(rig.mount.send(TRACK, track_on(), LONG).await);
        exactly_commands(&rig.server, 1).await;
    });
}

/// A connected EQMod driver answers tracking on with Busy and never follows it
/// with Ok, so the answer alone does not complete the command.
#[test]
fn tracking_on_to_a_connected_mount_is_sent_once_and_ends_unknown() {
    runtime(async {
        let rig = rig();
        connect(&rig.client).await;
        until(&rig.client, |s| {
            s.switch(MOUNT, "CONNECTION", "CONNECT").settled().is_some()
        })
        .await;
        let connected = rig.mount.send("CONNECTION", connect_switch(), LONG).await;
        assert_eq!(connected, Outcome::Done);
        // The driver has read the controller.
        until(&rig.client, |s| {
            s.number(MOUNT, "TIME_LST", "LST").settled().is_some()
        })
        .await;

        let outcome = rig.mount.send(TRACK, track_on(), SHORT * 5).await;
        assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
        // Answered, not ignored.
        let reading = rig.client.snapshot().switch(MOUNT, TRACK, "TRACK_ON");
        assert!(matches!(reading, Reading::Busy(_)), "{reading:?}");
        exactly_commands(&rig.server, 2).await;
    });
}

#[test]
fn a_mount_command_is_refused_after_the_mount_is_deleted() {
    runtime(async {
        let rig = rig();
        connect(&rig.client).await;
        until(&rig.client, |s| {
            s.switch(MOUNT, TRACK, "TRACK_ON").settled().is_some()
        })
        .await;
        rig.server.delete(MOUNT, None);
        until(&rig.client, |s| {
            matches!(
                s.switch(MOUNT, TRACK, "TRACK_ON"),
                Reading::Unknown(Why::Deleted)
            )
        })
        .await;
        let outcome = rig.mount.send(TRACK, track_on(), LONG).await;
        assert!(matches!(outcome, Outcome::Refused(_)), "{outcome:?}");
        exactly_commands(&rig.server, 0).await;
    });
}

#[test]
fn a_command_that_does_not_fit_the_property_is_refused() {
    runtime(async {
        let rig = with_wheel().await;
        rig.server.define(Property::new(
            CAMERA,
            "CCD_INFO",
            Kind::Number,
            "ro",
            vec![Member::new("CCD_MAX_X", "4")],
        ));
        until(&rig.client, |s| {
            s.number(CAMERA, "CCD_INFO", "CCD_MAX_X")
                .settled()
                .is_some()
        })
        .await;
        let before = commands(&rig.server);
        let text = |name: &str, value: &str| (name.to_string(), value.to_string());
        let names = |first: &str| {
            Command::Text(vec![
                text("FILTER_SLOT_NAME_1", first),
                text("FILTER_SLOT_NAME_2", "G"),
                text("FILTER_SLOT_NAME_3", "B"),
            ])
        };
        let attempts = [
            (
                &rig.camera,
                "CCD_INFO",
                Command::Number(vec![("CCD_MAX_X".into(), 1.0)]),
            ),
            (&rig.wheel, "FILTER_SLOT", connect_switch()),
            (&rig.wheel, "NOT_THERE", slot(1.0)),
            (&rig.wheel, "FILTER_SLOT", slot(f64::NAN)),
            (&rig.wheel, "FILTER_SLOT", Command::Number(Vec::new())),
            (
                &rig.wheel,
                "FILTER_SLOT",
                Command::Number(vec![("OTHER".into(), 1.0)]),
            ),
            // Not every member of a text vector.
            (
                &rig.wheel,
                "FILTER_NAME",
                Command::Text(vec![text("FILTER_SLOT_NAME_1", "R")]),
            ),
            (&rig.wheel, "FILTER_NAME", names("a\u{1}b")),
            // A handle reaches its own device only.
            (&rig.camera, "FILTER_SLOT", slot(1.0)),
        ];
        for (handle, property, command) in attempts {
            let outcome = handle.send(property, command.clone(), LONG).await;
            assert!(
                matches!(outcome, Outcome::Refused(_)),
                "{property} {command:?}: {outcome:?}"
            );
        }
        exactly_commands(&rig.server, before).await;

        // Text that needs escaping arrives as it was given.
        let odd = "<R & 'G' \"B\">";
        assert_eq!(
            rig.wheel.send("FILTER_NAME", names(odd), LONG).await,
            Outcome::Done
        );
        assert_eq!(
            rig.client
                .snapshot()
                .text(FILTER_WHEEL, "FILTER_NAME", "FILTER_SLOT_NAME_1")
                .settled()
                .map(String::as_str),
            Some(odd)
        );
    });
}

#[test]
fn a_device_handle_is_handed_out_once() {
    let (_client, mut claims) = Client::new("127.0.0.1:1".parse().unwrap());
    assert_eq!(claims.take(MOUNT).unwrap().device(), MOUNT);
    assert!(claims.take(MOUNT).is_none());
    assert!(claims.take(CAMERA).is_some());
}
