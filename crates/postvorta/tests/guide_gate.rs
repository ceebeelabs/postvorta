//! The motion gate with the real PHD2 client and control, against the fake
//! PHD2 server and the fake INDI server. This shows that the parts work
//! together, nothing about PHD2 or a mount.

mod rig;

use std::time::Duration;

use postvorta::wiring::mount_gate;
use postvorta_indi::{Client, IndiMountStatus, MountDeadlines};
use postvorta_model::{
    Degrees, FrameSize, GuiderStatus, Hours, MountStatus, Outcome, Settle, Tracking,
};
use postvorta_motion::{Limits, Phase, Refusal, State};
use postvorta_phd2::{Client as Phd2Client, Deadlines, Expected};
use postvorta_testkit::indi::MOUNT;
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
        status_timeout: Duration::from_secs(3),
        position_jump: Degrees::new(0.5).unwrap(),
        arrival: Degrees::new(0.05).unwrap(),
        meridian_margin: Hours::new(0.1).unwrap(),
    }
}

#[test]
fn guide_and_dither_go_through_the_gate_with_the_real_client_and_stop_is_not_blocked() {
    runtime(async {
        let (indi, spy, root) = (fake(), Spy::default(), TempRoot::new());
        let session = create(&root, &spy).await;

        // The mount: connected by the operator, confirmed, tracking.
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
            tracking: Duration::from_secs(1),
            abort: LONG,
        };
        let gate = mount_gate(
            client.clone(),
            handle,
            session.journal.clone(),
            deadlines,
            Duration::from_secs(5),
            limits(),
        );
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

        // The guider: the real client and control.
        let phd2 = FakePhd2Server::start().unwrap();
        phd2.change(|s| s.connected = true);
        let expected = Expected {
            profile: "Guide".to_string(),
            frame_size: FrameSize {
                width: 1280,
                height: 960,
            },
            camera: "ZWO ASI Camera".to_string(),
            mount: "INDI Mount [EQMod Mount]".to_string(),
        };
        let guide_deadlines = Deadlines {
            read: Duration::from_secs(2),
            connect: Duration::from_secs(5),
            stop: Duration::from_secs(5),
            poll: Duration::from_millis(10),
            settle_margin: Duration::from_secs(2),
            calibration: Duration::from_secs(20),
        };
        let (phd2_client, control) = Phd2Client::new(phd2.address(), expected, guide_deadlines);
        phd2_client.connect(LONG).await.unwrap();
        timeout(LONG, async {
            while phd2_client.report().state.settled().is_none() {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        // What PHD2 reports about its equipment is read before guiding.
        phd2_client.refresh().await;
        let gate = gate.with_guider(control, phd2_client.clone());
        gate.confirm_guiding().unwrap();
        gate.confirm_dither_scale().unwrap();

        // No calibration of Postvorta's is recorded: no reuse, nothing sent.
        let offer = gate.guide(SETTLE, false, None).await.unwrap();
        assert!(matches!(offer.outcome, Outcome::Refused(_)), "{offer:?}");
        // The operator confirms a calibration, which Postvorta starts and
        // sees complete, and then checks its side in PHD2.
        gate.confirm_recalibration().unwrap();
        let made = timeout(LONG, gate.guide(SETTLE, true, None))
            .await
            .expect("the calibration did not end")
            .unwrap();
        assert_eq!(made.outcome, Outcome::Done);
        let side = *IndiMountStatus::new(client.clone(), MOUNT)
            .report()
            .pier_side
            .settled()
            .expect("the fake mount reports a pier side");
        gate.confirm_calibration_side(side).unwrap();
        assert_eq!(phd2_client.recorded_pier_side(), Some(side));

        // Allowed, and it ends: no deadlock between the gate and the client.
        let executed = timeout(LONG, gate.guide(SETTLE, false, None))
            .await
            .expect("guide did not end")
            .unwrap();
        assert_eq!(executed.outcome, Outcome::Done);
        let executed = timeout(LONG, gate.dither(1.0, SETTLE, None))
            .await
            .expect("dither did not end")
            .unwrap();
        assert_eq!(executed.outcome, Outcome::Done);
        let count = |m: &str| phd2.received().iter().filter(|r| r.method == m).count();
        assert_eq!((count("guide"), count("dither")), (2, 1));

        // A failed settle needs the operator again; nothing is sent.
        phd2.fail_next_settle("timed-out waiting for guider to settle");
        let executed = gate.dither(1.0, SETTLE, None).await.unwrap();
        assert!(matches!(executed.outcome, Outcome::Failed(_)));
        let again = gate.dither(1.0, SETTLE, None).await.unwrap();
        assert!(matches!(again.outcome, Outcome::Refused(_)), "{again:?}");
        assert_eq!(count("dither"), 2);

        // Stop gets the gate and stops PHD2 too.
        let stopped = timeout(LONG, gate.stop(None)).await.expect("stop blocked");
        assert_eq!(stopped.guider, Some(Outcome::Done));
        assert_eq!(phd2.state().app_state, "Stopped");

        // The abort ended the mount's tracking: a guide sends nothing.
        gate.confirm_guiding().unwrap();
        let refused = gate.guide(SETTLE, false, None).await;
        assert!(
            matches!(refused, Err(Refusal::Mount(_) | Refusal::Guider(_))),
            "{refused:?}"
        );
        assert_eq!(count("guide"), 2);
        assert_eq!(count("flip_calibration"), 0);
    });
}
