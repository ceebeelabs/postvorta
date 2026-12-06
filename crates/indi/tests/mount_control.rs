//! The mount's commands against the fake INDI server: what each one sends,
//! and that a refusal sends nothing. The fake's driver follows a reading of
//! indi-eqmod, none of it run on a mount.

mod common;

use std::time::Duration;

use common::{LONG, runtime, until};
use postvorta_indi::{Client, IndiMountControl, IndiMountStatus, MountDeadlines};
use postvorta_model::{
    Degrees, Hours, Link, MountControl, MountStatus, OfDate, Outcome, Reading, Tracking,
};
use postvorta_testkit::indi::{FakeIndiServer, MOUNT};

struct Rig {
    server: FakeIndiServer,
    client: Client,
    control: IndiMountControl,
    status: IndiMountStatus,
}

async fn rig() -> Rig {
    rig_with(MountDeadlines {
        connect: LONG,
        goto: LONG,
        slew: Duration::ZERO,
        tracking: Duration::from_millis(600),
        abort: LONG,
    })
    .await
}

async fn rig_with(deadlines: MountDeadlines) -> Rig {
    let server = FakeIndiServer::start().unwrap();
    let (client, mut claims) = Client::new(server.address());
    client.connect(LONG).await.unwrap();
    until(&client, |s| {
        s.switch(MOUNT, "CONNECTION", "CONNECT").settled().is_some()
    })
    .await;
    Rig {
        control: IndiMountControl::new(claims.take(MOUNT).unwrap(), deadlines),
        status: IndiMountStatus::new(client.clone(), MOUNT),
        server,
        client,
    }
}

async fn connected() -> Rig {
    let rig = rig().await;
    assert_eq!(rig.control.connect().await, Outcome::Done);
    until(&rig.client, |s| {
        s.switch(MOUNT, "TELESCOPE_TRACK_STATE", "TRACK_ON")
            .settled()
            .is_some()
    })
    .await;
    rig
}

/// What the mount was sent: the property, and each member with its text.
fn sent(server: &FakeIndiServer) -> Vec<(String, Vec<(String, String)>)> {
    server
        .received()
        .into_iter()
        .filter(|r| r.element.name.starts_with("new") && r.element.name != "newBLOBVector")
        .filter(|r| r.element.attribute("device") == Some(MOUNT))
        .map(|r| {
            let name = r.element.attribute("name").unwrap().to_string();
            let members = r
                .element
                .children
                .iter()
                .map(|c| (c.attribute("name").unwrap().to_string(), c.text.clone()))
                .collect();
            (name, members)
        })
        .collect()
}

fn member(name: &str, value: &str) -> (String, String) {
    (name.to_string(), value.to_string())
}

#[test]
fn connect_asks_the_driver_to_connect_and_is_done_only_once_it_reads_connected() {
    runtime(async {
        let rig = rig().await;
        assert_eq!(
            rig.status.report().connection.settled(),
            Some(&Link::Disconnected)
        );
        assert_eq!(rig.control.connect().await, Outcome::Done);
        assert_eq!(
            rig.status.report().connection.settled(),
            Some(&Link::Connected)
        );
        assert_eq!(
            sent(&rig.server),
            [("CONNECTION".to_string(), vec![member("CONNECT", "On")])]
        );
    });
}

#[test]
fn tracking_is_one_switch_and_the_driver_never_answers_on_with_ok() {
    runtime(async {
        let rig = connected().await;
        let on = rig.control.set_tracking(Tracking::On).await;
        assert!(matches!(on, Outcome::Unknown(_)), "{on:?}");
        // The reports still show it: Busy with tracking on reads as on.
        let report = rig.status.report();
        assert_eq!(report.tracking.settled(), Some(&Tracking::On));

        // The client cannot tie an answer to a command while an earlier one to
        // the property is unanswered, so this one is Unknown whatever the
        // driver says: the reports are what show it.
        let off = rig.control.set_tracking(Tracking::Off).await;
        assert!(matches!(off, Outcome::Unknown(_)), "{off:?}");
        // It reads busy until the command's deadline has passed.
        until(&rig.client, |_| {
            rig.status.report().tracking.settled() == Some(&Tracking::Off)
        })
        .await;
        let messages: Vec<_> = sent(&rig.server).split_off(1);
        assert_eq!(
            messages,
            [
                (
                    "TELESCOPE_TRACK_STATE".to_string(),
                    vec![member("TRACK_ON", "On")]
                ),
                (
                    "TELESCOPE_TRACK_STATE".to_string(),
                    vec![member("TRACK_OFF", "On")]
                ),
            ]
        );
    });
}

#[test]
fn abort_is_one_switch() {
    runtime(async {
        let rig = connected().await;
        assert_eq!(rig.control.abort().await, Outcome::Done);
        let messages: Vec<_> = sent(&rig.server).split_off(1);
        assert_eq!(
            messages,
            [(
                "TELESCOPE_ABORT_MOTION".to_string(),
                vec![member("ABORT", "On")]
            )]
        );
    });
}

#[test]
fn a_go_to_asks_to_track_after_the_slew_and_then_sends_the_coordinates() {
    runtime(async {
        let rig = connected().await;
        let target = OfDate::new(Hours::new(3.5).unwrap(), Degrees::new(20.0).unwrap()).unwrap();
        let outcome = rig
            .control
            .goto(target, &|queue| {
                queue();
                true
            })
            .await;
        assert_eq!(outcome, Outcome::Done, "the driver answers Ok on arrival");
        let messages: Vec<_> = sent(&rig.server).split_off(1);
        assert_eq!(
            messages,
            [
                ("ON_COORD_SET".to_string(), vec![member("TRACK", "On")]),
                (
                    "EQUATORIAL_EOD_COORD".to_string(),
                    vec![member("RA", "3.5"), member("DEC", "20")]
                ),
            ]
        );
    });
}

#[test]
fn the_coordinates_are_not_sent_unless_the_meaning_was_accepted() {
    runtime(async {
        let rig = connected().await;
        rig.server.alert_next(MOUNT, "ON_COORD_SET");
        let target = OfDate::new(Hours::new(3.5).unwrap(), Degrees::new(20.0).unwrap()).unwrap();
        let outcome = rig
            .control
            .goto(target, &|queue| {
                queue();
                true
            })
            .await;
        assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
        let messages: Vec<_> = sent(&rig.server).split_off(1);
        assert_eq!(messages.len(), 1, "{messages:?}");
        assert_eq!(messages[0].0, "ON_COORD_SET");
    });
}

#[test]
fn a_mount_that_is_not_connected_is_sent_nothing() {
    runtime(async {
        let rig = rig().await;
        // Its motion properties are not defined while it is not connected.
        assert!(matches!(
            rig.control.set_tracking(Tracking::On).await,
            Outcome::Refused(_)
        ));
        assert!(matches!(rig.control.abort().await, Outcome::Refused(_)));
        let target = OfDate::new(Hours::new(3.5).unwrap(), Degrees::new(20.0).unwrap()).unwrap();
        assert!(matches!(
            rig.control
                .goto(target, &|queue| {
                    queue();
                    true
                })
                .await,
            Outcome::Refused(_)
        ));
        assert!(sent(&rig.server).is_empty());
        assert!(matches!(rig.status.report().tracking, Reading::Unknown(_)));
    });
}

#[test]
fn an_abort_while_the_first_answer_is_awaited_stops_the_coordinates_being_sent() {
    runtime(async {
        let rig = connected().await;
        rig.server.ignore_next(MOUNT, "ON_COORD_SET");
        let target = OfDate::new(Hours::new(3.5).unwrap(), Degrees::new(20.0).unwrap()).unwrap();
        let goto = rig.control.goto(target, &|queue| {
            queue();
            true
        });
        let abort = async {
            // Not `wait_for`, which blocks the thread the go-to runs on.
            while !sent(&rig.server).iter().any(|m| m.0 == "ON_COORD_SET") {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(rig.control.abort().await, Outcome::Done);
            // The late answer to the first message is Ok.
            rig.server.update(
                MOUNT,
                "ON_COORD_SET",
                postvorta_testkit::indi::State::Ok,
                &[("TRACK", "On")],
            );
        };
        let (outcome, ()) = tokio::join!(goto, abort);
        assert!(matches!(outcome, Outcome::Refused(_)), "{outcome:?}");
        let names: Vec<_> = sent(&rig.server).into_iter().map(|m| m.0).collect();
        assert!(
            !names.contains(&"EQUATORIAL_EOD_COORD".to_string()),
            "{names:?}"
        );
    });
}

#[test]
fn a_slew_longer_than_the_reply_timeout_is_waited_for_by_the_slew_allowance() {
    // The fake slews for 600 ms; the reply timeout is shorter.
    for (slew, done) in [(Duration::from_secs(5), true), (Duration::ZERO, false)] {
        runtime(async move {
            let rig = rig_with(MountDeadlines {
                connect: LONG,
                goto: Duration::from_millis(300),
                slew,
                tracking: Duration::from_millis(600),
                abort: LONG,
            })
            .await;
            assert_eq!(rig.control.connect().await, Outcome::Done);
            until(&rig.client, |s| {
                s.switch(MOUNT, "TELESCOPE_TRACK_STATE", "TRACK_ON")
                    .settled()
                    .is_some()
            })
            .await;
            let target =
                OfDate::new(Hours::new(3.5).unwrap(), Degrees::new(20.0).unwrap()).unwrap();
            let outcome = rig
                .control
                .goto(target, &|queue| {
                    queue();
                    true
                })
                .await;
            assert_eq!(outcome == Outcome::Done, done, "{outcome:?}");
        });
    }
}

#[test]
fn a_go_to_that_the_caller_no_longer_allows_sends_no_coordinates() {
    runtime(async {
        let rig = connected().await;
        let target = OfDate::new(Hours::new(3.5).unwrap(), Degrees::new(20.0).unwrap()).unwrap();
        let outcome = rig.control.goto(target, &|_| false).await;
        assert!(matches!(outcome, Outcome::Refused(_)), "{outcome:?}");
        let names: Vec<_> = sent(&rig.server).into_iter().map(|m| m.0).collect();
        assert_eq!(names.last().map(String::as_str), Some("ON_COORD_SET"));
        assert!(
            !names.contains(&"EQUATORIAL_EOD_COORD".to_string()),
            "{names:?}"
        );
    });
}

#[test]
fn a_stop_that_comes_while_the_go_to_is_authorized_is_queued_after_its_coordinates() {
    use std::sync::{Arc, Mutex};
    runtime(async {
        let rig = connected().await;
        let control = Arc::new(rig.control);
        let target = OfDate::new(Hours::new(3.5).unwrap(), Degrees::new(20.0).unwrap()).unwrap();
        let stopper = Mutex::new(None);
        let allowed = |queue: &mut dyn FnMut()| {
            // The operator's Stop arrives on another thread right now, while
            // the go-to is between its last check and queueing the
            // coordinates. It has to wait for that, not slip in before.
            let control = control.clone();
            *stopper.lock().unwrap() = Some(std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap()
                    .block_on(control.abort())
            }));
            std::thread::sleep(Duration::from_millis(300));
            queue();
            true
        };
        let outcome = control.goto(target, &allowed).await;
        // The coordinates were sent, and the Stop then ended the slew.
        assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
        // Not joined: the Stop's answer comes through this runtime, which is
        // what is awaited here.
        drop(stopper.lock().unwrap().take().unwrap());
        tokio::time::sleep(Duration::from_millis(300)).await;
        let names: Vec<_> = sent(&rig.server).into_iter().map(|m| m.0).collect();
        assert_eq!(
            names[1..],
            [
                "ON_COORD_SET",
                "EQUATORIAL_EOD_COORD",
                "TELESCOPE_ABORT_MOTION"
            ],
            "{names:?}"
        );
    });
}
