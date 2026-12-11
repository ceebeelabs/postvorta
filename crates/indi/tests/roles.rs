//! Role checks (ADR 0004) against the fake INDI server.

mod common;

#[path = "common/journal.rs"]
mod journal;

use std::sync::Arc;
use std::time::Duration;

use common::{LONG, runtime, until};
use journal::Journal;
use postvorta_indi::{
    Aftermath, Assignment, Claims, Client, Command, DeviceHandle, Problem, RoleStop, Verified,
    reads_as_assigned, verify,
};
use postvorta_model::{
    DeviceEvent, DeviceEvents, ImagingRole, Outcome, Serial, StepKind, StepResult,
};
use postvorta_testkit::indi::{CAMERA, FILTER_WHEEL, FakeIndiServer, MOUNT, State};
use tokio::time::{Instant, sleep, timeout};

const GUIDE: &str = "Fake Guide Camera";
const OURS: &str = "EXAMPLE-OURS-0001";
const OTHER: &str = "EXAMPLE-OTHER-0002";

struct Rig {
    server: Arc<FakeIndiServer>,
    client: Client,
    claims: Claims,
}

/// A fake with a guide camera beside the imaging camera, and a client that is
/// connected to it.
async fn rig() -> Rig {
    let server = Arc::new(FakeIndiServer::start().unwrap());
    server.add_camera(GUIDE);
    let (client, claims) = Client::new(server.address());
    client.connect(LONG).await.unwrap();
    until(&client, |s| {
        s.text(MOUNT, "DRIVER_INFO", "DRIVER_INTERFACE")
            .settled()
            .is_some()
            && s.text(GUIDE, "DRIVER_INFO", "DRIVER_INTERFACE")
                .settled()
                .is_some()
    })
    .await;
    Rig {
        server,
        client,
        claims,
    }
}

impl Rig {
    fn take(&mut self, device: &str) -> DeviceHandle {
        self.claims.take(device).unwrap()
    }

    /// Every command the fake got, as device and the switch turned on.
    fn commands(&self) -> Vec<(String, String)> {
        self.server
            .received()
            .into_iter()
            .filter(|r| r.element.name.starts_with("new"))
            .map(|r| {
                let device = r.element.attribute("device").unwrap().to_string();
                let member = r.element.children[0].attribute("name").unwrap().to_string();
                (device, member)
            })
            .collect()
    }

    fn is_connected(&self, device: &str) -> bool {
        self.server
            .property(device, "CONNECTION")
            .is_some_and(|p| p.state == State::Ok)
    }
}

fn sent(device: &str, members: &[&str]) -> Vec<(String, String)> {
    members
        .iter()
        .map(|m| (device.to_string(), m.to_string()))
        .collect()
}

fn serial(text: &str) -> Serial {
    Serial::new(text.to_string())
}

async fn check_within(
    handle: &DeviceHandle,
    role: ImagingRole,
    assigned: Option<&str>,
    journal: &Journal,
    within: Duration,
) -> Result<Verified, RoleStop> {
    let assigned = assigned.map(serial);
    let assignment = Assignment {
        role,
        serial: assigned.as_ref(),
        command_id: None,
        within,
    };
    verify(handle, assignment, journal).await
}

async fn check(
    handle: &DeviceHandle,
    role: ImagingRole,
    assigned: Option<&str>,
    journal: &Journal,
) -> Result<Verified, RoleStop> {
    check_within(handle, role, assigned, journal, LONG).await
}

/// No serial in anything that could be logged or journaled.
fn holds_no_serial(text: &str) {
    for secret in [OURS, OTHER] {
        assert!(!text.contains(secret), "{text}");
    }
}

#[test]
fn a_matching_serial_is_accepted_and_the_guide_camera_is_never_connected() {
    runtime(async {
        let mut rig = rig().await;
        rig.server.set_serial(CAMERA, Some(OURS));
        rig.server.set_serial(GUIDE, Some(OTHER));
        // The two cameras are of different models.
        let camera = rig.take(CAMERA);
        let journal = Journal::default();
        let verified = check(&camera, ImagingRole::Camera, Some(OURS), &journal).await;

        assert_eq!(verified, Ok(Verified { warning: None }));
        assert!(rig.is_connected(CAMERA));
        assert!(!rig.is_connected(GUIDE));
        assert_eq!(rig.commands(), sent(CAMERA, &["CONNECT"]));
        assert_eq!(journal.kinds(), [StepKind::Connect]);
        assert_eq!(journal.results(), [StepResult::Done]);
        // Nothing the fake got names the guide camera, and no image is asked
        // for on this connection.
        for received in rig.server.received() {
            assert_ne!(received.element.attribute("device"), Some(GUIDE));
            assert_ne!(received.element.name, "enableBLOB");
        }
        holds_no_serial(&journal.text());
        holds_no_serial(&format!("{:?}", rig.client.snapshot()));

        // Already connected: it is checked again with nothing sent.
        let again = check(&camera, ImagingRole::Camera, Some(OURS), &journal).await;
        assert_eq!(again, Ok(Verified { warning: None }));
        assert_eq!(rig.commands(), sent(CAMERA, &["CONNECT"]));
    });
}

#[test]
fn a_serial_that_is_late_to_arrive_is_waited_for() {
    runtime(async {
        let mut rig = rig().await;
        rig.server.set_serial(CAMERA, Some(OURS));
        rig.server.define_late(CAMERA);
        let camera = rig.take(CAMERA);
        let journal = Journal::default();
        let verified = check(&camera, ImagingRole::Camera, Some(OURS), &journal).await;
        assert_eq!(verified, Ok(Verified { warning: None }));
        assert_eq!(rig.commands(), sent(CAMERA, &["CONNECT"]));
    });
}

#[test]
fn a_mismatch_or_a_missing_serial_disconnects_that_device_and_stops() {
    for (role, device, published, assigned, problem) in [
        (
            ImagingRole::Camera,
            CAMERA,
            Some(OTHER),
            Some(OURS),
            Problem::SerialMismatch,
        ),
        (
            ImagingRole::FilterWheel,
            FILTER_WHEEL,
            Some(OTHER),
            Some(OURS),
            Problem::SerialMismatch,
        ),
        (
            ImagingRole::Camera,
            CAMERA,
            None,
            Some(OURS),
            Problem::SerialMissing,
        ),
        (
            ImagingRole::FilterWheel,
            FILTER_WHEEL,
            None,
            Some(OURS),
            Problem::SerialMissing,
        ),
        (
            ImagingRole::Camera,
            CAMERA,
            Some(OTHER),
            None,
            Problem::SerialNotAssigned,
        ),
    ] {
        runtime(async {
            let mut rig = rig().await;
            rig.server.set_serial(device, published);
            let handle = rig.take(device);
            let journal = Journal::default();
            let stop = check(&handle, role, assigned, &journal).await.unwrap_err();

            assert_eq!(stop.problem, problem);
            assert_eq!(stop.aftermath, Aftermath::Disconnected);
            assert!(!rig.is_connected(device));
            assert_eq!(rig.commands(), sent(device, &["CONNECT", "DISCONNECT"]));
            assert_eq!(journal.kinds(), [StepKind::Connect, StepKind::Disconnect]);
            assert_eq!(journal.results(), [StepResult::Done, StepResult::Done]);

            // The record and the message name the role, not the serial.
            let name = match role {
                ImagingRole::Camera => "camera",
                ImagingRole::FilterWheel => "filter wheel",
            };
            let reported = journal.outcomes.lock().unwrap()[1].2.clone();
            assert!(reported.contains(name), "{reported}");
            assert!(stop.to_string().contains(name), "{stop}");
            holds_no_serial(&journal.text());
            holds_no_serial(&format!("{stop} {stop:?}"));
        });
    }
}

#[test]
fn a_device_that_never_published_a_serial_is_accepted_alone_with_a_warning() {
    for (role, device) in [
        (ImagingRole::Camera, CAMERA),
        (ImagingRole::FilterWheel, FILTER_WHEEL),
    ] {
        runtime(async {
            let mut rig = rig().await;
            let handle = rig.take(device);
            let journal = Journal::default();
            let verified = check(&handle, role, None, &journal).await.unwrap();
            let warning = verified.warning.unwrap();
            assert!(warning.contains("no serial"), "{warning}");
            assert!(rig.is_connected(device));
        });
    }
}

#[test]
fn two_of_one_model_stop_with_nothing_sent() {
    for (role, device, serial) in [
        (ImagingRole::FilterWheel, FILTER_WHEEL, None),
        (ImagingRole::Camera, CAMERA, None),
        // Cameras of one model are unsupported even with serials.
        (ImagingRole::Camera, CAMERA, Some(OURS)),
    ] {
        runtime(async {
            let mut rig = rig().await;
            let twin = format!("{device} 1");
            match role {
                ImagingRole::Camera => rig.server.add_camera(&twin),
                ImagingRole::FilterWheel => rig.server.add_filter_wheel(&twin),
            }
            until(&rig.client, |s| s.devices().unwrap().contains(&twin)).await;
            rig.server.set_serial(device, serial);
            let handle = rig.take(device);
            let journal = Journal::default();
            let stop = check(&handle, role, serial, &journal).await.unwrap_err();
            assert_eq!(stop.problem, Problem::SameModel);
            assert_eq!(stop.aftermath, Aftermath::NotDisconnected);
            assert_eq!(rig.commands(), []);
            assert_eq!(journal.kinds(), []);
        });
    }
}

#[test]
fn a_wheel_with_its_serial_is_told_apart_from_another_of_its_model() {
    runtime(async {
        let mut rig = rig().await;
        rig.server.add_filter_wheel("Fake Filter Wheel 1");
        rig.server.set_serial(FILTER_WHEEL, Some(OURS));
        let wheel = rig.take(FILTER_WHEEL);
        let journal = Journal::default();
        let verified = check(&wheel, ImagingRole::FilterWheel, Some(OURS), &journal).await;
        assert_eq!(verified, Ok(Verified { warning: None }));
    });
}

#[test]
fn a_twin_that_appears_during_the_check_disconnects_and_stops() {
    runtime(async {
        let mut rig = rig().await;
        let server = Arc::clone(&rig.server);
        let camera = rig.take(CAMERA);
        let journal = Journal {
            hook: Some((
                StepKind::Connect,
                Box::new(move || server.add_camera("Fake Camera 1")),
            )),
            ..Journal::default()
        };
        let stop = check(&camera, ImagingRole::Camera, None, &journal)
            .await
            .unwrap_err();
        assert_eq!(stop.problem, Problem::SameModel);
        assert_eq!(stop.aftermath, Aftermath::Disconnected);
        assert_eq!(rig.commands(), sent(CAMERA, &["CONNECT", "DISCONNECT"]));
    });
}

/// A mount named by mistake is never connected, and above all never
/// disconnected, which would stop both axes.
#[test]
fn a_mount_assigned_to_a_camera_or_wheel_role_gets_nothing() {
    for role in [ImagingRole::Camera, ImagingRole::FilterWheel] {
        runtime(async {
            let mut rig = rig().await;
            let mount = rig.take(MOUNT);
            let journal = Journal::default();
            let stop = check(&mount, role, Some(OURS), &journal).await.unwrap_err();
            assert_eq!(stop.problem, Problem::NotThisKind);
            assert_eq!(rig.commands(), []);
        });
    }
}

#[test]
fn a_wheel_assigned_as_the_camera_and_a_device_not_listed_get_nothing() {
    runtime(async {
        let mut rig = rig().await;
        let journal = Journal::default();
        let wheel = rig.take(FILTER_WHEEL);
        let stop = check(&wheel, ImagingRole::Camera, None, &journal)
            .await
            .unwrap_err();
        assert_eq!(stop.problem, Problem::NotThisKind);

        let absent = rig.take("No Such Device");
        let short = Duration::from_millis(200);
        let stop = check_within(&absent, ImagingRole::Camera, None, &journal, short)
            .await
            .unwrap_err();
        assert_eq!(stop.problem, Problem::NotListed);
        assert_eq!(rig.commands(), []);
    });
}

/// Issue #471: the early read says that a device is not listed in the words
/// the role check would, and says so only of a wait that ran its course.
#[test]
fn the_early_read_tells_a_device_not_listed_from_one_it_cannot_read() {
    runtime(async {
        let rig = rig().await;
        let read = |device: &'static str, within| {
            let client = rig.client.clone();
            async move { reads_as_assigned(&client, device, ImagingRole::Camera, None, within).await }
        };
        let short = Duration::from_millis(200);
        let stop = read("No Such Device", short).await.unwrap_err();
        assert_eq!(
            stop.to_string(),
            "the camera is not listed by the INDI server"
        );
        assert_eq!(stop.aftermath, Aftermath::NotDisconnected);
        // Listed, and not connected.
        assert_eq!(read(CAMERA, short).await, Ok(false));
        assert_eq!(rig.commands(), []);

        // The connection is lost while it waits.
        let waiting = tokio::spawn(read("No Such Device", LONG));
        sleep(short).await;
        rig.server.drop_connections();
        assert_eq!(waiting.await.unwrap(), Ok(false));
    });
}

#[test]
fn an_unknown_or_busy_connection_state_gets_nothing() {
    for state in [State::Busy, State::Idle] {
        runtime(async {
            let mut rig = rig().await;
            // Busy, or switched on in an Idle property.
            let on = [("CONNECT", "On"), ("DISCONNECT", "Off")];
            rig.server.update(CAMERA, "CONNECTION", state, &on);
            until(&rig.client, |s| {
                !matches!(
                    s.switch(CAMERA, "CONNECTION", "CONNECT").settled(),
                    Some(false)
                )
            })
            .await;
            let camera = rig.take(CAMERA);
            let journal = Journal::default();
            let stop = check(&camera, ImagingRole::Camera, None, &journal)
                .await
                .unwrap_err();
            assert_eq!(stop.problem, Problem::ConnectionUnknown);
            assert_eq!(rig.commands(), []);
        });
    }
}

#[test]
fn a_connect_that_fails_or_is_not_answered_stops_and_sends_no_more() {
    for silent in [false, true] {
        runtime(async {
            let mut rig = rig().await;
            let camera = rig.take(CAMERA);
            let server = Arc::clone(&rig.server);
            // The fault starts after the device was seen listed.
            let journal = Journal {
                hook: Some((
                    StepKind::Connect,
                    Box::new(move || {
                        if silent {
                            server.silence(CAMERA, Some("CONNECTION"));
                        } else {
                            server.alert_next(CAMERA, "CONNECTION");
                        }
                    }),
                )),
                ..Journal::default()
            };
            let within = Duration::from_millis(300);
            let stop = check_within(&camera, ImagingRole::Camera, None, &journal, within)
                .await
                .unwrap_err();
            let expected = if silent {
                assert!(matches!(
                    stop.problem,
                    Problem::ConnectNotDone(Outcome::Unknown(_))
                ));
                StepResult::Unknown
            } else {
                assert!(matches!(
                    stop.problem,
                    Problem::ConnectNotDone(Outcome::Failed(_))
                ));
                StepResult::Failed
            };
            assert_eq!(stop.aftermath, Aftermath::NotDisconnected);
            assert_eq!(journal.results(), [expected]);
            assert_eq!(rig.commands(), sent(CAMERA, &["CONNECT"]));
        });
    }
}

/// Connecting a camera moves nothing, so a call after a failed connect may
/// send it again; that the operator asked for it is the caller's to see to.
#[test]
fn a_connect_that_failed_is_sent_again_when_asked() {
    runtime(async {
        let mut rig = rig().await;
        rig.server.alert_next(CAMERA, "CONNECTION");
        let camera = rig.take(CAMERA);
        let journal = Journal::default();
        let first = check(&camera, ImagingRole::Camera, None, &journal).await;
        assert!(first.is_err());
        let second = check(&camera, ImagingRole::Camera, None, &journal).await;
        assert!(second.is_ok(), "{second:?}");
        assert_eq!(rig.commands(), sent(CAMERA, &["CONNECT", "CONNECT"]));
    });
}

#[test]
fn a_serial_that_cannot_be_read_stops_and_sends_nothing_more() {
    runtime(async {
        let mut rig = rig().await;
        rig.server.set_serial(CAMERA, Some(OURS));
        let camera = rig.take(CAMERA);
        let journal = Journal::default();
        let first = check(&camera, ImagingRole::Camera, Some(OURS), &journal).await;
        assert!(first.is_ok());
        rig.server
            .update(CAMERA, "Serial Number", State::Alert, &[]);
        until(&rig.client, |s| {
            s.text(CAMERA, "Serial Number", "SN").settled().is_none()
        })
        .await;
        let stop = check(&camera, ImagingRole::Camera, Some(OURS), &journal)
            .await
            .unwrap_err();
        assert_eq!(stop.problem, Problem::SerialUnreadable);
        assert_eq!(rig.commands(), sent(CAMERA, &["CONNECT"]));
        holds_no_serial(&format!("{stop} {stop:?}"));
    });
}

/// The XML reader's own messages quote what it could not read, which here is
/// a serial. None of that reaches the journal, a message or `Debug`.
#[test]
fn malformed_xml_that_holds_a_serial_leaves_it_out_of_every_record_and_message() {
    for failing in [StepKind::Connect, StepKind::Disconnect] {
        for broken in [
            format!("<{OTHER}></wrong>"),
            format!("<a></{OTHER}>"),
            format!("<a><b>&{OTHER};</b></a>"),
            format!("<a><b>&#{OTHER};</b></a>"),
            format!("<a {OTHER}=1></a>"),
            format!("<a {OTHER}='1' {OTHER}='2'></a>"),
        ] {
            runtime(async {
                let mut rig = rig().await;
                rig.server.set_serial(CAMERA, Some(OTHER));
                let server = Arc::clone(&rig.server);
                let camera = rig.take(CAMERA);
                let mut events = rig.client.device_events();
                let bytes = broken.clone();
                let journal = Journal {
                    hook: Some((
                        failing,
                        Box::new(move || {
                            server.garble_next(CAMERA, "CONNECTION", bytes.as_bytes());
                        }),
                    )),
                    ..Journal::default()
                };
                let stop = check(&camera, ImagingRole::Camera, Some(OURS), &journal)
                    .await
                    .unwrap_err();

                if failing == StepKind::Connect {
                    assert!(
                        matches!(stop.problem, Problem::ConnectNotDone(Outcome::Unknown(_))),
                        "{broken}: {stop:?}"
                    );
                } else {
                    assert!(
                        matches!(
                            stop.aftermath,
                            Aftermath::DisconnectNotDone(Outcome::Unknown(_))
                        ),
                        "{broken}: {stop:?}"
                    );
                }
                assert_eq!(journal.results().last(), Some(&StepResult::Unknown));
                let snapshot = rig.client.snapshot();
                assert!(snapshot.lost_because().is_some(), "{broken}");
                let event = timeout(LONG, events.next_event()).await.unwrap();
                assert!(matches!(event, DeviceEvent::Lost { .. }), "{event:?}");
                holds_no_serial(&journal.text());
                holds_no_serial(&format!("{stop} {stop:?} {event:?} {snapshot:?}"));
            });
        }
    }
}

/// Another client's connect is answered Ok while our disconnect is not yet
/// acted on. That answer is not ours, and the device is still connected.
#[test]
fn another_clients_ok_does_not_make_a_disconnect_done() {
    runtime(async {
        let mut rig = rig().await;
        rig.server.set_serial(CAMERA, Some(OTHER));
        let (theirs, mut claims) = Client::new(rig.server.address());
        theirs.connect(LONG).await.unwrap();
        until(&theirs, |s| {
            s.switch(CAMERA, "CONNECTION", "CONNECT")
                .settled()
                .is_some()
        })
        .await;
        let their_camera = claims.take(CAMERA).unwrap();
        let server = Arc::clone(&rig.server);
        let camera = rig.take(CAMERA);
        let journal = Journal {
            hook: Some((
                StepKind::Disconnect,
                Box::new(move || server.ignore_next(CAMERA, "CONNECTION")),
            )),
            ..Journal::default()
        };
        let ours = check(&camera, ImagingRole::Camera, Some(OURS), &journal);
        let other = async {
            let deadline = Instant::now() + LONG;
            // Our connect and disconnect are in.
            while rig.commands().len() < 2 {
                assert!(Instant::now() < deadline);
                sleep(Duration::from_millis(5)).await;
            }
            let command = Command::Switch(vec![("CONNECT".to_string(), true)]);
            their_camera.send("CONNECTION", command, LONG).await
        };
        let (stop, theirs_ended) = tokio::join!(ours, other);

        assert_eq!(theirs_ended, Outcome::Done);
        let stop = stop.unwrap_err();
        assert!(
            matches!(
                stop.aftermath,
                Aftermath::DisconnectNotDone(Outcome::Unknown(_))
            ),
            "{stop:?}"
        );
        assert_eq!(journal.results(), [StepResult::Done, StepResult::Unknown]);
        let reported = journal.outcomes.lock().unwrap()[1].2.clone();
        assert!(!reported.contains("reported disconnected"), "{reported}");
        assert!(rig.is_connected(CAMERA));
    });
}

#[test]
fn nothing_is_sent_whose_intent_was_not_journaled() {
    for (failing, commands) in [
        (StepKind::Connect, &[][..]),
        (StepKind::Disconnect, &["CONNECT"][..]),
    ] {
        runtime(async {
            let mut rig = rig().await;
            rig.server.set_serial(CAMERA, Some(OTHER));
            let camera = rig.take(CAMERA);
            let journal = Journal {
                failing: Some(failing),
                ..Journal::default()
            };
            let stop = check(&camera, ImagingRole::Camera, Some(OURS), &journal)
                .await
                .unwrap_err();
            if failing == StepKind::Connect {
                assert!(matches!(stop.problem, Problem::Journal(_)));
            } else {
                assert_eq!(stop.problem, Problem::SerialMismatch);
                assert!(matches!(stop.aftermath, Aftermath::JournalFailed(_)));
            }
            assert_eq!(rig.commands(), sent(CAMERA, commands));
        });
    }
}

#[test]
fn a_disconnect_that_fails_is_reported() {
    runtime(async {
        let mut rig = rig().await;
        rig.server.set_serial(CAMERA, Some(OTHER));
        let server = Arc::clone(&rig.server);
        let camera = rig.take(CAMERA);
        let journal = Journal {
            hook: Some((
                StepKind::Disconnect,
                Box::new(move || server.alert_next(CAMERA, "CONNECTION")),
            )),
            ..Journal::default()
        };
        let stop = check(&camera, ImagingRole::Camera, Some(OURS), &journal)
            .await
            .unwrap_err();
        assert!(matches!(
            stop.aftermath,
            Aftermath::DisconnectNotDone(Outcome::Failed(_))
        ));
        assert_eq!(journal.results(), [StepResult::Done, StepResult::Failed]);
        let connection = rig.server.property(CAMERA, "CONNECTION").unwrap();
        assert_eq!(connection.members[0].value, "On");
    });
}
