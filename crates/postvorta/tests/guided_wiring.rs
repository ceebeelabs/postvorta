//! The binary's wiring of the mount's gate with PHD2's client attached
//! ([`start_guided_mount`]), against the fake INDI server and the fake PHD2
//! server. This shows that the parts work together, nothing about PHD2 or a
//! mount.

mod rig;

use std::time::Duration;

use postvorta::wiring::{GuiderSetup, go_to, start_guided_mount};
use postvorta_indi::{Client, IndiMountStatus, MountDeadlines};
use postvorta_model::{
    Degrees, FrameSize, GuiderStatus, Hours, J2000, MountStatus, Outcome, Settle, Tracking,
};
use postvorta_motion::{Limits, Phase, Refusal, State};
use postvorta_phd2::{Deadlines, Expected};
use postvorta_testkit::indi::{FakeIndiServer, MOUNT};
use postvorta_testkit::phd2::FakePhd2Server;
use rig::*;
use tokio::time::{Instant, sleep, timeout};

const SETTLE: Settle = Settle {
    pixels: 1.5,
    time_seconds: 10.0,
    timeout_seconds: 60.0,
};

fn limits() -> Limits {
    Limits {
        status_timeout: STATUS_ROOM,
        position_jump: Degrees::new(0.5).unwrap(),
        arrival: Degrees::new(0.05).unwrap(),
        meridian_margin: Hours::new(0.1).unwrap(),
    }
}

fn setup(phd2: &FakePhd2Server, support: &TempRoot) -> GuiderSetup {
    GuiderSetup {
        support: support.path().to_owned(),
        address: phd2.address(),
        expected: Expected {
            profile: "Guide".to_string(),
            frame_size: FrameSize {
                width: 1280,
                height: 960,
            },
            camera: "ZWO ASI Camera".to_string(),
            mount: "INDI Mount [EQMod Mount]".to_string(),
        },
        deadlines: Deadlines {
            read: ROOMY,
            connect: ROOMY,
            stop: ROOMY,
            poll: Duration::from_millis(10),
            settle_margin: ROOMY,
            calibration: Duration::from_secs(20),
        },
    }
}

/// The messages that carried coordinates to the mount.
fn coordinates_sent(server: &FakeIndiServer) -> usize {
    server
        .received()
        .iter()
        .filter(|r| r.element.attribute("device") == Some(MOUNT))
        .filter(|r| r.element.attribute("name") == Some("EQUATORIAL_EOD_COORD"))
        .count()
}

fn count(phd2: &FakePhd2Server, method: &str) -> usize {
    phd2.received()
        .iter()
        .filter(|r| r.method == method)
        .count()
}

#[test]
fn the_wired_gate_connects_guides_dithers_and_stops_capture_before_a_go_to() {
    runtime(async {
        let (indi, spy, root) = (fake(), Spy::default(), TempRoot::new());
        let session = create(&root, &spy).await;

        let (client, mut claims) = Client::new(indi.address());
        client.connect(LONG).await.unwrap();
        until(&client, |s| {
            s.switch(MOUNT, "CONNECTION", "CONNECT").settled().is_some()
        })
        .await;
        let handle = claims.take(MOUNT).unwrap();
        let deadlines = MountDeadlines {
            connect: LONG,
            goto: LONG,
            slew: Duration::from_secs(20),
            tracking: TRACKING,
            abort: LONG,
        };
        let phd2 = FakePhd2Server::start().unwrap();
        let (running, phd2_client) = start_guided_mount(
            client.clone(),
            handle,
            session.journal.clone(),
            deadlines,
            Duration::from_secs(5),
            limits(),
            Duration::from_millis(50),
            setup(&phd2, &root),
        );
        let gate = running.gate.clone();

        // The mount: connected by the operator, confirmed, tracking.
        let prompt = gate.ask_connect().unwrap();
        let _ = gate.connect(prompt, None).await.unwrap();
        let wait = Instant::now() + LONG;
        let prompt = loop {
            match gate.ask_state() {
                Ok(prompt) => break prompt,
                Err(why) => {
                    assert!(Instant::now() < wait, "{why:?}");
                    sleep(Duration::from_millis(20)).await;
                }
            }
        };
        gate.confirm_state(prompt, None).unwrap();
        let _ = gate.set_tracking(Tracking::On, None).await.unwrap();
        while gate.state() != State::Known(Phase::Tracking) {
            assert!(Instant::now() < wait, "{:?}", gate.state());
            sleep(Duration::from_millis(20)).await;
        }

        // The guider: connected to PHD2, then its equipment, which needs the
        // operator's confirmation; without it nothing is sent.
        phd2_client.connect(LONG).await.unwrap();
        timeout(LONG, async {
            while phd2_client.report().state.settled().is_none() {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let unconfirmed = gate.connect_guider("Guide", None).await.unwrap();
        assert!(
            matches!(unconfirmed.outcome, Outcome::Refused(_)),
            "{unconfirmed:?}"
        );
        assert_eq!(count(&phd2, "set_connected"), 0);
        gate.confirm_guider_connect().unwrap();
        let connected = timeout(LONG, gate.connect_guider("Guide", None))
            .await
            .expect("the connection did not end")
            .unwrap();
        assert_eq!(connected.outcome, Outcome::Done, "{connected:?}");
        assert!(phd2.state().connected);
        phd2_client.refresh().await;

        gate.confirm_guiding().unwrap();
        gate.confirm_dither_scale().unwrap();
        gate.confirm_recalibration().unwrap();
        let made = timeout(LONG, gate.guide(SETTLE, true, None))
            .await
            .expect("the calibration did not end")
            .unwrap();
        assert_eq!(made.outcome, Outcome::Done, "{made:?}");
        let side = *IndiMountStatus::new(client.clone(), MOUNT)
            .report()
            .pier_side
            .settled()
            .expect("the fake mount reports a pier side");
        gate.confirm_calibration_side(side).unwrap();

        let guided = timeout(LONG, gate.guide(SETTLE, false, None))
            .await
            .expect("guide did not end")
            .unwrap();
        assert_eq!(guided.outcome, Outcome::Done, "{guided:?}");
        let dithered = timeout(LONG, gate.dither(1.0, SETTLE, None))
            .await
            .expect("dither did not end")
            .unwrap();
        assert_eq!(dithered.outcome, Outcome::Done, "{dithered:?}");
        assert_eq!((count(&phd2, "guide"), count(&phd2, "dither")), (2, 1));

        // A go-to through the wiring stops PHD2's capture first, then goes.
        assert_eq!(count(&phd2, "stop_capture"), 0);
        assert_eq!(coordinates_sent(&indi), 0);
        let target = J2000::new(Hours::new(6.0).unwrap(), Degrees::new(20.0).unwrap()).unwrap();
        let moved = timeout(LONG, go_to(&gate, target, None, None))
            .await
            .expect("the go-to did not end")
            .unwrap();
        assert_eq!(moved.outcome, Outcome::Done, "{moved:?}");
        assert_eq!(count(&phd2, "stop_capture"), 1);
        assert_eq!(phd2.state().app_state, "Stopped");
        assert_eq!(coordinates_sent(&indi), 1);
    });
}

#[test]
fn a_go_to_is_not_sent_when_the_guiders_capture_does_not_stop() {
    runtime(async {
        let (indi, spy, root) = (fake(), Spy::default(), TempRoot::new());
        let session = create(&root, &spy).await;
        let (client, mut claims) = Client::new(indi.address());
        client.connect(LONG).await.unwrap();
        until(&client, |s| {
            s.switch(MOUNT, "CONNECTION", "CONNECT").settled().is_some()
        })
        .await;
        let handle = claims.take(MOUNT).unwrap();
        let deadlines = MountDeadlines {
            connect: LONG,
            goto: LONG,
            slew: Duration::from_secs(20),
            tracking: TRACKING,
            abort: LONG,
        };
        let phd2 = FakePhd2Server::start().unwrap();
        // PHD2 is guiding, and does not obey stop_capture.
        phd2.change(|s| s.app_state = "Guiding".to_string());
        phd2.change(|s| s.connected = true);
        let mut guider = setup(&phd2, &root);
        // Short, because it is meant to expire.
        guider.deadlines.stop = Duration::from_millis(300);
        let (running, phd2_client) = start_guided_mount(
            client.clone(),
            handle,
            session.journal.clone(),
            deadlines,
            Duration::from_secs(5),
            limits(),
            Duration::from_millis(50),
            guider,
        );
        let gate = running.gate.clone();
        let prompt = gate.ask_connect().unwrap();
        let _ = gate.connect(prompt, None).await.unwrap();
        let wait = Instant::now() + LONG;
        let prompt = loop {
            match gate.ask_state() {
                Ok(prompt) => break prompt,
                Err(why) => {
                    assert!(Instant::now() < wait, "{why:?}");
                    sleep(Duration::from_millis(20)).await;
                }
            }
        };
        gate.confirm_state(prompt, None).unwrap();
        let _ = gate.set_tracking(Tracking::On, None).await.unwrap();
        while gate.state() != State::Known(Phase::Tracking) {
            assert!(Instant::now() < wait, "{:?}", gate.state());
            sleep(Duration::from_millis(20)).await;
        }
        phd2_client.connect(LONG).await.unwrap();
        timeout(LONG, async {
            while phd2_client.report().state.settled().is_none() {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            phd2_client.report().state.settled(),
            Some(&postvorta_model::GuiderState::Guiding)
        );
        phd2.ignore_stop_capture();
        let target = J2000::new(Hours::new(6.0).unwrap(), Degrees::new(20.0).unwrap()).unwrap();
        let refused = go_to(&gate, target, None, None).await.unwrap_err();
        assert!(
            matches!(
                refused,
                postvorta::wiring::GoToError::Refused(Refusal::Guider(_))
            ),
            "{refused:?}"
        );
        assert_eq!(coordinates_sent(&indi), 0);
    });
}

/// Both kinds of Stop, while PHD2 has still to answer `set_profile`.
#[test]
fn a_stop_while_the_profile_is_selected_connects_no_equipment() {
    for elsewhere in [false, true] {
        runtime(async {
            let (indi, spy, root) = (fake(), Spy::default(), TempRoot::new());
            let session = create(&root, &spy).await;
            let (client, mut claims) = Client::new(indi.address());
            client.connect(LONG).await.unwrap();
            let handle = claims.take(MOUNT).unwrap();
            let deadlines = MountDeadlines {
                connect: LONG,
                goto: LONG,
                slew: Duration::from_secs(20),
                tracking: TRACKING,
                abort: LONG,
            };
            let phd2 = FakePhd2Server::start().unwrap();
            phd2.change(|s| s.selected = 2);
            phd2.before_reply("set_profile", &[], Duration::from_millis(500));
            let (running, phd2_client) = start_guided_mount(
                client.clone(),
                handle,
                session.journal.clone(),
                deadlines,
                Duration::from_secs(5),
                limits(),
                Duration::from_millis(50),
                setup(&phd2, &root),
            );
            let gate = running.gate.clone();
            phd2_client.connect(LONG).await.unwrap();
            gate.confirm_guider_connect().unwrap();

            let (connected, ()) = tokio::join!(gate.connect_guider("Guide", None), async {
                timeout(LONG, async {
                    while count(&phd2, "set_profile") == 0 {
                        sleep(Duration::from_millis(5)).await;
                    }
                })
                .await
                .expect("set_profile was not sent");
                if elsewhere {
                    gate.note_stop_sent_elsewhere();
                } else {
                    let _ = gate.stop(None).await;
                }
            });
            let outcome = connected.unwrap().outcome;
            assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
            assert_eq!(count(&phd2, "set_connected"), 0);
            assert!(!phd2.state().connected);
        });
    }
}
