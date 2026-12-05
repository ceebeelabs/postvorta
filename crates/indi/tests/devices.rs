//! Devices coming and going, and what other clients of the server do.

mod common;

use std::time::Duration;

use common::{LONG, runtime, until};
use postvorta_indi::{Client, Command, DeviceWatch};
use postvorta_model::{DeviceEvent, DeviceEvents, Outcome};
use postvorta_testkit::indi::{CAMERA, FILTER_WHEEL, FakeIndiServer, MOUNT};
use tokio::time::timeout;

const GUIDE: &str = "Fake Guide Camera";

async fn listed(client: &Client) {
    until(client, |s| {
        s.devices()
            .is_ok_and(|d| d == [CAMERA, FILTER_WHEEL, MOUNT])
            && s.text(MOUNT, "DRIVER_INFO", "DRIVER_INTERFACE")
                .settled()
                .is_some()
    })
    .await;
}

async fn next(events: &mut DeviceWatch) -> DeviceEvent {
    timeout(LONG, events.next_event()).await.expect("an event")
}

fn removed(device: &str) -> DeviceEvent {
    DeviceEvent::Removed {
        device: device.to_string(),
    }
}

fn appeared(device: &str) -> DeviceEvent {
    DeviceEvent::Appeared {
        device: device.to_string(),
    }
}

fn connect_switch() -> Command {
    Command::Switch(vec![("CONNECT".into(), true)])
}

#[test]
fn a_removed_and_a_reappearing_device_each_raise_an_event() {
    runtime(async {
        let server = FakeIndiServer::start().unwrap();
        let (client, mut claims) = Client::new(server.address());
        client.connect(LONG).await.unwrap();
        listed(&client).await;
        let mut events = client.device_events();
        let camera = claims.take(CAMERA).unwrap();
        // Connecting and disconnecting a device is neither.
        for member in ["CONNECT", "DISCONNECT"] {
            let command = Command::Switch(vec![(member.into(), true)]);
            let _ = camera.send("CONNECTION", command, LONG).await;
        }

        // Quick enough that a look at the list could miss both.
        server.remove_device(CAMERA);
        server.restore_device(CAMERA);
        server.add_camera(GUIDE);
        assert_eq!(next(&mut events).await, removed(CAMERA));
        assert_eq!(next(&mut events).await, appeared(CAMERA));
        assert_eq!(next(&mut events).await, appeared(GUIDE));
        assert!(
            timeout(Duration::from_millis(200), events.next_event())
                .await
                .is_err()
        );

        server.drop_connections();
        assert!(matches!(next(&mut events).await, DeviceEvent::Lost { .. }));
        assert!(matches!(next(&mut events).await, DeviceEvent::Lost { .. }));
        assert!(client.snapshot().devices().is_err());
        let mut late = client.device_events();
        assert!(matches!(next(&mut late).await, DeviceEvent::Lost { .. }));
    });
}

/// What Postvorta sees while PHD2, or another client, uses the same server.
#[test]
fn another_clients_commands_change_nothing_and_command_nothing_here() {
    runtime(async {
        let server = FakeIndiServer::start().unwrap();
        server.add_camera(GUIDE);
        let (ours, _) = Client::new(server.address());
        ours.connect(LONG).await.unwrap();
        until(&ours, |s| s.devices().is_ok_and(|d| d.len() == 4)).await;
        let mut events = ours.device_events();

        let (theirs, mut claims) = Client::new(server.address());
        theirs.connect(LONG).await.unwrap();
        until(&theirs, |s| s.devices().is_ok_and(|d| d.len() == 4)).await;
        let guide = claims.take(GUIDE).unwrap();
        assert_eq!(
            guide.send("CONNECTION", connect_switch(), LONG).await,
            Outcome::Done
        );

        // We see the device's own report of it.
        until(&ours, |s| {
            s.switch(GUIDE, "CONNECTION", "CONNECT").settled() == Some(&true)
        })
        .await;
        // It is no device coming or going, and we sent only our request.
        assert!(
            timeout(Duration::from_millis(200), events.next_event())
                .await
                .is_err()
        );
        let from_us: Vec<String> = server
            .received()
            .into_iter()
            .filter(|r| r.connection == 1)
            .map(|r| r.element.name)
            .collect();
        assert_eq!(from_us, ["getProperties"]);
    });
}
