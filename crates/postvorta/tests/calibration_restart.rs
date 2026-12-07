//! The calibration record across restarts of the core, through the wiring of
//! the binary, against the fake INDI server and the fake PHD2 server. This
//! shows that the parts work together, nothing about PHD2 or a mount.

mod rig;

use std::fs;
use std::time::Duration;

use postvorta::wiring::{GuiderSetup, guided_mount_gate};
use postvorta_indi::{Client, DeviceHandle, MountDeadlines};
use postvorta_model::{
    Degrees, FrameSize, GuiderStatus, Hours, Outcome, PierSide, RecalibrationOffer, Settle,
    Tracking,
};
use postvorta_motion::{GuiderRefusal, Limits, Phase, Refusal, Refused, State};
use postvorta_phd2::{Client as Phd2Client, Deadlines, Expected};
use postvorta_testkit::indi::{FakeIndiServer, MOUNT, State as IndiState};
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

fn setup(phd2: &FakePhd2Server, support: &TempRoot) -> GuiderSetup {
    GuiderSetup {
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
            read: Duration::from_secs(2),
            connect: Duration::from_secs(5),
            stop: Duration::from_secs(5),
            poll: Duration::from_millis(10),
            settle_margin: Duration::from_secs(2),
            calibration: Duration::from_secs(20),
        },
        support: support.path().to_owned(),
    }
}

async fn mount_of(indi: &FakeIndiServer) -> (Client, DeviceHandle) {
    let (client, mut claims) = Client::new(indi.address());
    client.connect(LONG).await.unwrap();
    until(&client, |s| {
        s.switch(MOUNT, "CONNECTION", "CONNECT").settled().is_some()
    })
    .await;
    let handle = claims.take(MOUNT).unwrap();
    (client, handle)
}

/// One run of the core: its gate and PHD2 client, and nothing confirmed.
struct Run {
    gate: postvorta::wiring::GuidedMountGate,
    phd2: Phd2Client,
    /// The reading side of the INDI connection.
    mount: Client,
    _session: postvorta::wiring::Session,
    _root: TempRoot,
}

async fn start(indi: &FakeIndiServer, phd2: &FakePhd2Server, support: &TempRoot) -> Run {
    let (root, spy) = (TempRoot::new(), Spy::default());
    let session = create(&root, &spy).await;
    let (client, handle) = mount_of(indi).await;
    let deadlines = MountDeadlines {
        connect: LONG,
        goto: LONG,
        slew: Duration::from_secs(20),
        tracking: Duration::from_secs(1),
        abort: LONG,
    };
    let (gate, guider) = guided_mount_gate(
        client.clone(),
        handle,
        session.journal.clone(),
        deadlines,
        Duration::from_secs(5),
        limits(),
        setup(phd2, support),
    );
    guider.connect(LONG).await.unwrap();
    timeout(LONG, async {
        while guider.report().state.settled().is_none() {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    guider.refresh().await;
    Run {
        gate,
        phd2: guider,
        mount: client,
        _session: session,
        _root: root,
    }
}

/// The operator connects the mount, confirms its state, turns tracking on
/// and confirms that guiding may be sent.
async fn confirm_mount(run: &Run) {
    let gate = &run.gate;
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
        let _ = gate.refresh().await;
        sleep(Duration::from_millis(20)).await;
    }
    gate.confirm_guiding().unwrap();
}

fn guides(phd2: &FakePhd2Server) -> usize {
    phd2.received()
        .iter()
        .filter(|r| r.method == "guide")
        .count()
}

/// A first run that calibrates and has the operator check the side, then
/// ends. PHD2 and the mount go on. Returns the recorded side.
async fn first_run(indi: &FakeIndiServer, phd2: &FakePhd2Server, support: &TempRoot) -> PierSide {
    let run = start(indi, phd2, support).await;
    assert_eq!(run.phd2.record_warning(), None);
    confirm_mount(&run).await;
    run.gate.confirm_recalibration().unwrap();
    let made = timeout(LONG, run.gate.guide(SETTLE, true, None))
        .await
        .expect("the calibration did not end")
        .unwrap();
    assert_eq!(made.outcome, Outcome::Done, "{made:?}");
    // The fake mount reports one of the two; the check names it.
    let side = [PierSide::West, PierSide::East]
        .into_iter()
        .find(|side| run.gate.confirm_calibration_side(*side).is_ok())
        .expect("a side to record");
    let stopped = timeout(LONG, run.gate.stop(None)).await.unwrap();
    assert_eq!(stopped.guider, Some(Outcome::Done));
    side
}

async fn try_reuse(run: &Run) -> Result<postvorta_motion::Executed, Refusal> {
    timeout(LONG, run.gate.guide(SETTLE, false, None))
        .await
        .expect("guide did not end")
}

#[test]
fn after_a_restart_guide_is_sent_only_when_every_condition_holds() {
    runtime(async {
        let (indi, support) = (fake(), TempRoot::new());
        let phd2 = FakePhd2Server::start().unwrap();
        phd2.change(|s| s.connected = true);
        let side = first_run(&indi, &phd2, &support).await;
        phd2.forget_received();

        let run = start(&indi, &phd2, &support).await;
        assert_eq!(run.phd2.recorded_pier_side(), Some(side));
        assert_eq!(guides(&phd2), 0);

        // The mount is not confirmed.
        let refused = try_reuse(&run).await;
        assert!(
            matches!(refused, Err(Refusal::Mount(Refused::Unknown(_)))),
            "{refused:?}"
        );
        assert_eq!(guides(&phd2), 0);
        confirm_mount(&run).await;
        assert_eq!(guides(&phd2), 0);

        // PHD2's data differs from the record's.
        phd2.change(|s| s.calibration.x_angle += 1.0);
        let offered = try_reuse(&run).await.unwrap();
        assert_eq!(offered.offer, Some(RecalibrationOffer::DataDiffers));
        assert_eq!(guides(&phd2), 0);
        phd2.change(|s| s.calibration.x_angle -= 1.0);

        // The refused guide used no confirmation up: all conditions hold.
        let done = try_reuse(&run).await.unwrap();
        assert_eq!(done.outcome, Outcome::Done, "{done:?}");
        assert_eq!(done.offer, None);
        assert_eq!(guides(&phd2), 1);
    });
}

#[test]
fn after_a_restart_an_unknown_pier_side_sends_nothing() {
    runtime(async {
        let (indi, support) = (fake(), TempRoot::new());
        let phd2 = FakePhd2Server::start().unwrap();
        phd2.change(|s| s.connected = true);
        first_run(&indi, &phd2, &support).await;
        phd2.forget_received();

        let run = start(&indi, &phd2, &support).await;
        confirm_mount(&run).await;
        indi.update(
            MOUNT,
            "TELESCOPE_PIER_SIDE",
            IndiState::Busy,
            &[("PIER_WEST", "Off"), ("PIER_EAST", "Off")],
        );
        until(&run.mount, |s| {
            s.switch(MOUNT, "TELESCOPE_PIER_SIDE", "PIER_WEST")
                .settled()
                .is_none()
        })
        .await;
        let refused = try_reuse(&run).await.expect_err("sent with no side");
        assert!(
            matches!(
                refused,
                Refusal::Guider(GuiderRefusal::PierSideUnknown)
                    | Refusal::Mount(Refused::Unknown(_))
            ),
            "{refused:?}"
        );
        assert_eq!(guides(&phd2), 0);
    });
}

#[test]
fn after_a_restart_the_other_pier_side_sends_nothing() {
    runtime(async {
        let (indi, support) = (fake(), TempRoot::new());
        let phd2 = FakePhd2Server::start().unwrap();
        phd2.change(|s| s.connected = true);
        let side = first_run(&indi, &phd2, &support).await;
        phd2.forget_received();

        // As if the record had been made on the other side.
        let (from, to, other) = match side {
            PierSide::West => ("\"west\"", "\"east\"", PierSide::East),
            PierSide::East => ("\"east\"", "\"west\"", PierSide::West),
        };
        let path = support.path().join("calibration.json");
        let stored = fs::read_to_string(&path).unwrap();
        fs::write(&path, stored.replace(from, to)).unwrap();

        let run = start(&indi, &phd2, &support).await;
        confirm_mount(&run).await;
        let offered = try_reuse(&run).await.unwrap();
        assert_eq!(
            offered.offer,
            Some(RecalibrationOffer::OtherPierSide {
                recorded: other,
                current: side,
            })
        );
        assert_eq!(guides(&phd2), 0);
    });
}

#[test]
fn a_record_that_cannot_be_read_is_no_record_and_the_operator_is_told() {
    runtime(async {
        let (indi, support) = (fake(), TempRoot::new());
        let phd2 = FakePhd2Server::start().unwrap();
        phd2.change(|s| s.connected = true);
        fs::write(support.path().join("calibration.json"), "{\"version\":").unwrap();

        let run = start(&indi, &phd2, &support).await;
        assert_eq!(run.phd2.recorded_pier_side(), None);
        let warning = run.phd2.record_warning().expect("the operator is told");
        assert!(warning.contains("cannot be read"), "{warning}");
        confirm_mount(&run).await;
        let offered = try_reuse(&run).await.unwrap();
        assert!(
            matches!(
                offered.offer,
                Some(RecalibrationOffer::RecordUnreadable { .. })
            ),
            "{offered:?}"
        );
        assert_eq!(guides(&phd2), 0);
    });
}
