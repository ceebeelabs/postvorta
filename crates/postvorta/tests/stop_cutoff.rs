//! Stop and the tracking cutoff against a silent device and a stalled journal
//! (issue #102), with the fake INDI and PHD2 servers and a real journal. This
//! shows what the code sends, not how a mount or PHD2 behaves. The figures
//! here are made up and short.

mod rig;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use postvorta::config::Meridian;
use postvorta::wiring::{
    GuidedMountGate, GuiderSetup, RunningMount, cutoff_proposal, start_guided_mount,
    start_guided_mount_with_cutoff,
};
use postvorta_indi::{Client, MountDeadlines};
use postvorta_model::{
    Degrees, FrameSize, GuiderState, GuiderStatus, Hours, Outcome, StepKind, Tracking,
};
use postvorta_motion::{Alert, Guided, Limits, Phase, Plan, Refusal, State};
use postvorta_phd2::{Client as Phd2Client, Control as Phd2Control, Deadlines, Expected};
use postvorta_testkit::indi::{FakeIndiServer, MOUNT, State as PropertyState};
use postvorta_testkit::phd2::{FakePhd2Server, app_state};
use rig::*;
use tokio::time::{Instant, sleep, timeout};

const SETTLE: Duration = Duration::from_secs(2);
const EVERY: Duration = Duration::from_millis(50);

const MOUNT_DEADLINES: MountDeadlines = MountDeadlines {
    connect: LONG,
    goto: LONG,
    slew: Duration::from_secs(20),
    tracking: Duration::from_secs(1),
    abort: Duration::from_secs(2),
};

fn limits() -> Limits {
    Limits {
        status_timeout: Duration::from_secs(6),
        position_jump: Degrees::new(0.5).unwrap(),
        arrival: Degrees::new(0.05).unwrap(),
        meridian_margin: Hours::new(0.1).unwrap(),
    }
}

/// `H_max` 20 s and a 12 s lead: the cutoff begins at 8 s past the meridian.
fn plan() -> Plan {
    let meridian = Meridian {
        h_min: Duration::from_secs(1),
        h_max: Some(Duration::from_secs(20)),
        h_end: Some(Duration::from_secs(3600)),
        cutoff_lead: Some(Duration::from_secs(12)),
        exposure_margin: None,
    };
    let proposal = cutoff_proposal(&meridian, &limits()).unwrap();
    proposal
        .approve(proposal.h_max(), proposal.h_end())
        .unwrap()
}

fn guider(address: std::net::SocketAddr, root: &TempRoot) -> GuiderSetup {
    GuiderSetup {
        address,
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
            stop: Duration::from_secs(3),
            poll: Duration::from_millis(10),
            settle_margin: Duration::from_secs(2),
            calibration: Duration::from_secs(20),
        },
        support: root.path().to_path_buf(),
    }
}

type Alerts = Arc<Mutex<Vec<Alert>>>;

/// The mount known and tracking, with PHD2 connected and guiding.
struct Guiding {
    server: FakeIndiServer,
    phd2: FakePhd2Server,
    gate: Arc<GuidedMountGate>,
    /// Keeps the gate current, and the cutoff running, until dropped.
    _mount: RunningMount<Guided<Phd2Control, Phd2Client>>,
    client: Client,
    alerts: Alerts,
    spy: Spy,
    _phd2_client: Phd2Client,
    _root: TempRoot,
    _session: postvorta::wiring::Session,
}

async fn guiding(plan: Option<Plan>) -> Guiding {
    let (server, spy, root) = (fake(), Spy::default(), TempRoot::new());
    let session = create(&root, &spy).await;
    let phd2 = FakePhd2Server::start().unwrap();
    phd2.change(|s| {
        s.connected = true;
        s.app_state = app_state::GUIDING.to_string();
    });
    server.set_sidereal_time(5.0);
    let (client, mut claims) = Client::new(server.address());
    client.connect(LONG).await.unwrap();
    until(&client, |s| {
        s.switch(MOUNT, "CONNECTION", "CONNECT").settled().is_some()
    })
    .await;
    let handle = claims.take(MOUNT).unwrap();
    let alerts: Alerts = Arc::default();
    let setup = guider(phd2.address(), &root);
    let journal = session.journal.clone();
    let (mount, phd2_client) = match plan {
        Some(plan) => {
            let seen = alerts.clone();
            start_guided_mount_with_cutoff(
                client.clone(),
                handle,
                journal,
                MOUNT_DEADLINES,
                SETTLE,
                limits(),
                EVERY,
                setup,
                plan,
                move |alert| seen.lock().unwrap().push(alert),
            )
        }
        None => start_guided_mount(
            client.clone(),
            handle,
            journal,
            MOUNT_DEADLINES,
            SETTLE,
            limits(),
            EVERY,
            setup,
        ),
    };
    let gate = mount.gate.clone();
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
    phd2_client.connect(LONG).await.unwrap();
    timeout(LONG, async {
        while gate.state() != State::Known(Phase::Tracking)
            || phd2_client.report().state.settled() != Some(&GuiderState::Guiding)
        {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the rig did not come to guiding");
    Guiding {
        server,
        phd2,
        gate,
        _mount: mount,
        client,
        alerts,
        spy,
        _phd2_client: phd2_client,
        _root: root,
        _session: session,
    }
}

impl Guiding {
    /// Moves the sidereal time so that the position the mount reports is
    /// `seconds` past the meridian.
    fn set_h(&self, seconds: f64) {
        let ra = *self
            .client
            .snapshot()
            .number(MOUNT, "EQUATORIAL_EOD_COORD", "RA")
            .settled()
            .expect("the mount reports its position");
        self.server.set_sidereal_time(ra + seconds / 3600.0);
        let lst = self.server.sidereal_time().to_string();
        self.server
            .update(MOUNT, "TIME_LST", PropertyState::Ok, &[("LST", &lst)]);
    }

    /// The messages the mount got that would move it or change its tracking.
    fn sent(&self, property: &str) -> usize {
        self.server
            .received()
            .iter()
            .filter(|r| r.element.name.starts_with("new"))
            .filter(|r| r.element.attribute("device") == Some(MOUNT))
            .filter(|r| r.element.attribute("name") == Some(property))
            .count()
    }

    fn stop_captures(&self) -> usize {
        let received = self.phd2.received();
        received
            .iter()
            .filter(|r| r.method == "stop_capture")
            .count()
    }

    fn alerted(&self, found: impl Fn(&Alert) -> bool) -> bool {
        self.alerts.lock().unwrap().iter().any(found)
    }

    async fn until(&self, what: &str, done: impl Fn() -> bool) {
        let waiting = async {
            while !done() {
                sleep(Duration::from_millis(20)).await;
            }
        };
        let waited = timeout(LONG, waiting).await;
        waited.unwrap_or_else(|_| {
            panic!(
                "{what}: {:?} {:?}",
                self.gate.state(),
                self.alerts.lock().unwrap()
            )
        });
    }
}

#[test]
fn a_stop_is_sent_to_a_silent_mount_and_a_silent_phd2_and_ends_unknown() {
    runtime(async {
        let rig = guiding(None).await;
        let (tracking, gotos) = (
            rig.sent("TELESCOPE_TRACK_STATE"),
            rig.sent("EQUATORIAL_EOD_COORD"),
        );
        rig.server.silence(MOUNT, None);
        rig.phd2.stall_connections();

        for press in 1..=2 {
            let stopped = timeout(LONG, rig.gate.stop(None))
                .await
                .expect("the Stop did not end");
            assert!(
                matches!(stopped.outcome, Outcome::Unknown(_)),
                "{stopped:?}"
            );
            assert!(
                matches!(stopped.guider, Some(Outcome::Unknown(_))),
                "{stopped:?}"
            );
            // A second press is sent as the first was.
            rig.until("the abort", || rig.sent("TELESCOPE_ABORT_MOTION") == press)
                .await;
            assert_eq!(rig.stop_captures(), press);
        }
        rig.until("an unknown mount", || {
            matches!(rig.gate.state(), State::Unknown(_))
        })
        .await;
        let refused = rig.gate.set_tracking(Tracking::Off, None).await;
        assert!(matches!(refused, Err(Refusal::Mount(_))), "{refused:?}");
        assert_eq!(rig.sent("TELESCOPE_TRACK_STATE"), tracking);
        assert_eq!(rig.sent("EQUATORIAL_EOD_COORD"), gotos);
    });
}

#[test]
fn the_cutoff_against_a_silent_phd2_and_an_unanswered_tracking_off_sends_each_once() {
    runtime(async {
        let rig = guiding(Some(plan())).await;
        let tracking = rig.sent("TELESCOPE_TRACK_STATE");
        rig.phd2.stall_connections();
        rig.server.ignore_next(MOUNT, "TELESCOPE_TRACK_STATE");
        rig.set_h(9.0);

        // PHD2 does not answer; tracking off goes out all the same.
        rig.until("tracking off", || {
            rig.sent("TELESCOPE_TRACK_STATE") > tracking
        })
        .await;
        assert_eq!(rig.stop_captures(), 1);
        rig.until("the alerts", || {
            rig.alerted(|a| matches!(a, Alert::GuiderNotStopped(_)))
                && rig.alerted(|a| matches!(a, Alert::MayStillBeMoving(_)))
        })
        .await;
        // The mount is unknown: tracking off is not sent again.
        assert!(matches!(rig.gate.state(), State::Unknown(_)));
        sleep(Duration::from_secs(1)).await;
        assert_eq!(rig.sent("TELESCOPE_TRACK_STATE"), tracking + 1);
        assert_eq!(rig.sent("TELESCOPE_ABORT_MOTION"), 0);
    });
}

#[test]
fn the_cutoff_sends_nothing_to_a_mount_that_went_silent_before_the_window() {
    runtime(async {
        let rig = guiding(Some(plan())).await;
        let tracking = rig.sent("TELESCOPE_TRACK_STATE");
        // Eight seconds before the window, which is longer than the mount
        // is believed without a new sidereal time.
        rig.set_h(0.0);
        sleep(Duration::from_millis(500)).await;
        rig.server.silence(MOUNT, None);

        rig.until("the alert", || {
            rig.alerted(|a| {
                matches!(
                    a,
                    Alert::MountUnknown {
                        past_limit: false,
                        ..
                    }
                )
            })
        })
        .await;
        sleep(Duration::from_secs(1)).await;
        assert_eq!(rig.sent("TELESCOPE_TRACK_STATE"), tracking);
        assert_eq!(rig.sent("TELESCOPE_ABORT_MOTION"), 0);
        assert_eq!(rig.stop_captures(), 0);
    });
}

#[test]
fn the_cutoff_stops_phd2_and_tracking_while_the_journal_stalls_on_its_intent() {
    runtime(async {
        let rig = guiding(Some(plan())).await;
        let tracking = rig.sent("TELESCOPE_TRACK_STATE");
        // The write of the cutoff's first intent does not end, so neither
        // does any record behind it.
        let held = rig.spy.stall_record("step_intent");
        rig.set_h(9.0);
        held.reached().await;

        rig.until("stop_capture and tracking off", || {
            rig.stop_captures() == 1 && rig.sent("TELESCOPE_TRACK_STATE") > tracking
        })
        .await;
        rig.until("the alerts", || {
            [StepKind::GuideStop, StepKind::TrackingOff]
                .into_iter()
                .all(|kind| rig.alerted(|a| *a == Alert::Unrecorded(kind)))
        })
        .await;
        let _ = held.release.send(());
        assert_eq!(rig.sent("TELESCOPE_TRACK_STATE"), tracking + 1);
    });
}
