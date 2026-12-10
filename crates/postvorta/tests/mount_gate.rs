//! The motion gate against the fake INDI server and a real journal: what the
//! mount is sent, what it is not, and what a restart with an unfinished
//! mount step does.
//!
//! A fake shows that the code and its assumptions agree, not how a mount or
//! its driver behaves.

mod rig;

use std::sync::Arc;
use std::time::Duration;

use postvorta::wiring::{
    GoToError, MountGate, Session, SessionError, go_to, keep_current, mount_gate, start_mount,
};
use postvorta_astro::{Utc, to_of_date};
use postvorta_indi::{Client, Command, MountDeadlines};
use postvorta_model::{
    Degrees, DeviceRole, Hours, Intent, IntentJournal, J2000, MountStatus, OfDate, Outcome,
    PierSide, Reading, Step, StepKind, TargetPierSide, Tracking,
};
use postvorta_motion::{Cause, GotoRefusal, Limits, NotConfirmable, Phase, Refusal, State};
use postvorta_store::DataLock;
use postvorta_store::fs::Disk;
use postvorta_store::journal::{Entry, Environment, Journal, RecordedResult};
use postvorta_store::reconcile::{Resolution, reconcile};
use postvorta_testkit::indi::{FakeIndiServer, MOUNT};
use rig::*;
use tokio::time::{Instant, sleep};

const DEADLINES: MountDeadlines = MountDeadlines {
    connect: LONG,
    goto: LONG,
    slew: SLEW,
    tracking: Duration::from_secs(1),
    abort: LONG,
};

/// What the reports get after the adapter's wait for an answer.
const SETTLE: Duration = Duration::from_secs(5);

/// How long a go-to may slew, beyond the driver's answers.
const SLEW: Duration = Duration::from_secs(20);

fn limits() -> Limits {
    Limits {
        status_timeout: Duration::from_secs(3),
        position_jump: Degrees::new(0.5).unwrap(),
        arrival: Degrees::new(0.05).unwrap(),
        meridian_margin: Hours::new(0.1).unwrap(),
    }
}

/// What a client sent to the mount, as the property and the members it set.
fn sent(server: &FakeIndiServer) -> Vec<String> {
    server
        .received()
        .into_iter()
        .filter(|r| r.element.name.starts_with("new"))
        .filter(|r| r.element.attribute("device") == Some(MOUNT))
        .map(|r| {
            let members: Vec<_> = r
                .element
                .children
                .iter()
                .map(|c| format!("{}={}", c.attribute("name").unwrap(), c.text))
                .collect();
            format!(
                "{} {}",
                r.element.attribute("name").unwrap(),
                members.join(",")
            )
        })
        .collect()
}

struct Wired {
    client: Client,
    gate: Arc<MountGate>,
}

/// A gate on its own connection to the server.
async fn wired(server: &FakeIndiServer, journal: Arc<Journal>) -> Wired {
    let (client, mut claims) = Client::new(server.address());
    client.connect(LONG).await.unwrap();
    until(&client, |s| {
        s.switch(MOUNT, "CONNECTION", "CONNECT").settled().is_some()
    })
    .await;
    let handle = claims.take(MOUNT).unwrap();
    let gate = mount_gate(client.clone(), handle, journal, DEADLINES, SETTLE, limits());
    Wired {
        client,
        gate: Arc::new(gate),
    }
}

/// The mount's driver connected by another client, as if it had been before.
async fn driver_connected(server: &FakeIndiServer) {
    let (client, mut claims) = Client::new(server.address());
    client.connect(LONG).await.unwrap();
    until(&client, |s| {
        s.switch(MOUNT, "CONNECTION", "CONNECT").settled().is_some()
    })
    .await;
    let handle = claims.take(MOUNT).unwrap();
    let command = Command::Switch(vec![("CONNECT".to_string(), true)]);
    assert_eq!(
        handle.send("CONNECTION", command, LONG).await,
        Outcome::Done
    );
    until(&client, |s| {
        s.switch(MOUNT, "TELESCOPE_TRACK_STATE", "TRACK_ON")
            .settled()
            .is_some()
    })
    .await;
}

/// Waits until the operator can be asked, and says the mount is as reported.
async fn confirm(gate: &MountGate) {
    let deadline = Instant::now() + LONG;
    let prompt = loop {
        match gate.ask_state() {
            Ok(prompt) => break prompt,
            Err(why) => {
                assert!(Instant::now() < deadline, "{why:?}");
                sleep(Duration::from_millis(20)).await;
            }
        }
    };
    gate.confirm_state(prompt, None).unwrap();
}

async fn state_is(gate: &MountGate, wanted: State) {
    let deadline = Instant::now() + LONG;
    while gate.state() != wanted {
        assert!(Instant::now() < deadline, "{:?}", gate.state());
        sleep(Duration::from_millis(20)).await;
    }
}

fn started(session: &Session) -> Arc<Journal> {
    session.journal.clone()
}

fn kinds_of(root: &TempRoot) -> Vec<String> {
    kinds(&root.entries())
}

// The whole path

#[test]
fn connect_then_confirm_then_tracking_each_send_one_message_and_the_reports_end_it() {
    runtime(async {
        let (server, spy, root) = (fake(), Spy::default(), TempRoot::new());
        let session = create(&root, &spy).await;
        let wired = wired(&server, started(&session)).await;
        let gate = wired.gate.clone();
        let keeping = keep_current(gate.clone(), &wired.client, Duration::from_millis(50));

        // Unknown: refused, and the mount is sent nothing.
        let refused = gate.set_tracking(Tracking::On, None).await.unwrap_err();
        assert!(matches!(refused, Refusal::Mount(_)), "{refused:?}");
        assert!(sent(&server).is_empty());

        // Connect, with the operator's confirmation, and nothing else.
        let prompt = gate.ask_connect().unwrap();
        let executed = gate.connect(prompt, Some("c1")).await.unwrap();
        assert_eq!(executed.outcome, Outcome::Done);
        assert_eq!(sent(&server), ["CONNECTION CONNECT=On"]);
        assert!(matches!(gate.state(), State::Unknown(Cause::Started)));
        until(&wired.client, |s| {
            s.switch(MOUNT, "TELESCOPE_TRACK_STATE", "TRACK_ON")
                .settled()
                .is_some()
        })
        .await;
        // Still refused: connecting did not make it known.
        assert!(gate.set_tracking(Tracking::On, None).await.is_err());
        assert_eq!(sent(&server).len(), 1);

        confirm(&gate).await;
        assert_eq!(gate.state(), State::Known(Phase::Stopped));

        // The driver answers tracking on with Busy and never Ok.
        let executed = gate.set_tracking(Tracking::On, Some("c2")).await.unwrap();
        assert!(matches!(executed.outcome, Outcome::Unknown(_)));
        assert_eq!(sent(&server).len(), 2);
        assert_eq!(sent(&server)[1], "TELESCOPE_TRACK_STATE TRACK_ON=On");
        state_is(&gate, State::Known(Phase::Tracking)).await;
        // The reports ended it, and that is what the journal says.
        // The journal is read once the gate has let go of it, so wait for the
        // task that records the end to have done so.
        sleep(Duration::from_millis(300)).await;
        keeping.abort();
        let _ = keeping.await;
        drop(gate);
        drop(wired);
        drop(session);
        let words = kinds_of(&root);
        assert_eq!(words, ["connect", "done", "TrackingOn", "done"]);
    });
}

#[test]
fn a_reconnect_with_the_properties_defined_again_leaves_the_mount_unknown_and_sends_nothing() {
    runtime(async {
        let (server, spy, root) = (fake(), Spy::default(), TempRoot::new());
        let session = create(&root, &spy).await;
        driver_connected(&server).await;
        let wired = wired(&server, started(&session)).await;
        let gate = wired.gate.clone();
        let _keeping = keep_current(gate.clone(), &wired.client, Duration::from_millis(20));
        confirm(&gate).await;
        assert_eq!(gate.state(), State::Known(Phase::Stopped));
        let before = sent(&server).len();

        server.drop_connections();
        let deadline = Instant::now() + LONG;
        while !matches!(gate.state(), State::Unknown(_)) {
            assert!(Instant::now() < deadline);
            sleep(Duration::from_millis(5)).await;
        }
        wired.client.connect(LONG).await.unwrap();
        // Every property is defined again, and the reports are whole.
        until(&wired.client, |s| {
            s.switch(MOUNT, "TELESCOPE_TRACK_STATE", "TRACK_ON")
                .settled()
                .is_some()
        })
        .await;
        sleep(Duration::from_millis(600)).await;
        assert!(wired.client.snapshot().is_connected());
        assert!(matches!(gate.state(), State::Unknown(_)));
        let report = postvorta_indi::IndiMountStatus::new(wired.client.clone(), MOUNT).report();
        assert!(matches!(report.tracking, Reading::Settled(_)));

        for on in [Tracking::On, Tracking::Off] {
            assert!(gate.set_tracking(on, None).await.is_err());
        }
        assert_eq!(sent(&server).len(), before);
    });
}

#[test]
fn a_link_lost_and_regained_between_two_reads_makes_the_mount_unknown_and_sends_nothing() {
    runtime(async {
        let (server, spy, root) = (fake(), Spy::default(), TempRoot::new());
        let session = create(&root, &spy).await;
        driver_connected(&server).await;
        let wired = wired(&server, started(&session)).await;
        let gate = wired.gate.clone();
        // No keeper: the gate reads only when asked.
        confirm(&gate).await;
        assert_eq!(gate.state(), State::Known(Phase::Stopped));
        let before = sent(&server).len();

        server.drop_mount_link();
        // Wait for the link to go and come back without reading the gate.
        let deadline = Instant::now() + LONG;
        let mut lost = false;
        loop {
            assert!(Instant::now() < deadline);
            let snapshot = wired.client.snapshot();
            let link = snapshot.switch(MOUNT, "CONNECTION", "CONNECT");
            lost |= link.settled() == Some(&false);
            let tracking = snapshot.switch(MOUNT, "TELESCOPE_TRACK_STATE", "TRACK_ON");
            if lost && link.settled() == Some(&true) && tracking.settled().is_some() {
                break;
            }
            sleep(Duration::from_millis(5)).await;
        }
        assert!(matches!(
            gate.state(),
            State::Unknown(Cause::ConnectionLost)
        ));
        for on in [Tracking::On, Tracking::Off] {
            assert!(gate.set_tracking(on, None).await.is_err());
        }
        assert_eq!(sent(&server).len(), before);
    });
}

#[test]
fn a_connect_prompt_from_before_a_lost_connection_is_refused_after_reconnection() {
    runtime(async {
        let (server, spy, root) = (fake(), Spy::default(), TempRoot::new());
        let session = create(&root, &spy).await;
        driver_connected(&server).await;
        let wired = wired(&server, started(&session)).await;
        let gate = wired.gate.clone();
        let _keeping = keep_current(gate.clone(), &wired.client, Duration::from_millis(20));
        until(&wired.client, |s| {
            s.switch(MOUNT, "TELESCOPE_TRACK_STATE", "TRACK_ON")
                .settled()
                .is_some()
        })
        .await;
        let prompt = gate.ask_connect().unwrap();
        let before = sent(&server).len();
        server.drop_connections();
        let deadline = Instant::now() + LONG;
        while wired.client.snapshot().is_connected() {
            assert!(Instant::now() < deadline);
            sleep(Duration::from_millis(5)).await;
        }
        // Let the keeper see the loss, then reconnect.
        sleep(Duration::from_millis(200)).await;
        wired.client.connect(LONG).await.unwrap();
        sleep(Duration::from_millis(300)).await;
        let refused = gate.connect(prompt, None).await.unwrap_err();
        assert_eq!(refused, Refusal::Withdrawn);
        assert_eq!(sent(&server).len(), before);
    });
}

#[test]
fn the_first_sidereal_time_is_not_a_whole_poll() {
    runtime(async {
        let (server, spy, root) = (fake(), Spy::default(), TempRoot::new());
        let session = create(&root, &spy).await;
        let wired = wired(&server, started(&session)).await;
        let gate = wired.gate.clone();
        let status = postvorta_indi::IndiMountStatus::new(wired.client.clone(), MOUNT);
        let prompt = gate.ask_connect().unwrap();
        let _ = gate.connect(prompt, None).await.unwrap();
        // Between the first sidereal time and the position that follows it, the
        // position holds the driver's start value.
        let deadline = Instant::now() + LONG;
        while status.report().sidereal_time.settled().is_none() {
            assert!(Instant::now() < deadline);
            sleep(Duration::from_millis(1)).await;
        }
        // Whichever reports have not arrived yet, the question is refused.
        let asked = gate.ask_state();
        assert!(
            matches!(
                asked,
                Err(NotConfirmable::AwaitingPoll
                    | NotConfirmable::NoReport
                    | NotConfirmable::Reports(_))
            ),
            "{asked:?}"
        );
        assert!(gate.set_tracking(Tracking::On, None).await.is_err());
        assert_eq!(sent(&server).len(), 1, "only the connect");
    });
}

#[test]
fn stop_is_sent_in_any_state_with_a_journal_that_fails_and_the_state_stays_unknown() {
    runtime(async {
        let (server, spy, root) = (fake(), Spy::default(), TempRoot::new());
        let session = create(&root, &spy).await;
        driver_connected(&server).await;
        let wired = wired(&server, started(&session)).await;
        let gate = wired.gate.clone();
        spy.0.lock().unwrap().fail_record = Some("step_intent");
        let executed = gate.stop(Some("c1")).await;
        assert!(executed.recorded.is_err());
        assert_eq!(sent(&server)[1..], ["TELESCOPE_ABORT_MOTION ABORT=On"]);
        assert!(matches!(gate.state(), State::Unknown(Cause::Started)));
        // Not made known by it, however long the reports are whole.
        sleep(Duration::from_millis(500)).await;
        assert!(matches!(gate.state(), State::Unknown(Cause::Started)));
    });
}

/// ADR 0042. The driver neither acts on nor answers the tracking on. The
/// definition repeated below stands for whatever report of the property a real
/// driver or server makes after the Stop, which is not checked on hardware.
#[test]
fn after_an_unanswered_tracking_on_and_a_stop_tracking_off_is_sent_once_the_operator_confirms() {
    const TRACK: &str = "TELESCOPE_TRACK_STATE";
    runtime(async {
        let (server, spy, root) = (fake(), Spy::default(), TempRoot::new());
        let session = create(&root, &spy).await;
        driver_connected(&server).await;
        let wired = wired(&server, started(&session)).await;
        let gate = wired.gate.clone();
        let keeping = keep_current(gate.clone(), &wired.client, Duration::from_millis(50));
        confirm(&gate).await;
        let before = sent(&server).len();

        server.ignore_next(MOUNT, TRACK);
        let on = tokio::spawn({
            let gate = gate.clone();
            async move { gate.set_tracking(Tracking::On, None).await }
        });
        let deadline = Instant::now() + LONG;
        while sent(&server).len() == before {
            assert!(Instant::now() < deadline);
            sleep(Duration::from_millis(5)).await;
        }
        let _ = gate.stop(None).await;
        let executed = on.await.unwrap().unwrap();
        assert!(matches!(executed.outcome, Outcome::Unknown(_)));
        assert!(matches!(gate.state(), State::Unknown(_)));

        // Unknown: refused, and the mount is sent nothing.
        let refused = gate.set_tracking(Tracking::Off, None).await.unwrap_err();
        assert!(matches!(refused, Refusal::Mount(_)), "{refused:?}");
        assert_eq!(
            sent(&server)[before..],
            [
                "TELESCOPE_TRACK_STATE TRACK_ON=On",
                "TELESCOPE_ABORT_MOTION ABORT=On"
            ]
        );
        // Nor can the operator confirm: the tracking switch has not been
        // reported since the command.
        let report = postvorta_indi::IndiMountStatus::new(wired.client.clone(), MOUNT).report();
        assert!(matches!(report.tracking, Reading::Unknown(_)));
        assert!(gate.ask_state().is_err());

        server.define(server.property(MOUNT, TRACK).unwrap());
        confirm(&gate).await;
        assert_eq!(gate.state(), State::Known(Phase::Stopped));

        let executed = gate.set_tracking(Tracking::Off, None).await.unwrap();
        // Sent, though its answer cannot be told from the earlier command's.
        assert!(
            matches!(&executed.outcome, Outcome::Unknown(why) if why.contains("unanswered")),
            "{:?}",
            executed.outcome
        );
        let deadline = Instant::now() + LONG;
        while sent(&server).len() < before + 3 {
            assert!(Instant::now() < deadline, "{:?}", sent(&server));
            sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(
            sent(&server)[before + 2..],
            ["TELESCOPE_TRACK_STATE TRACK_OFF=On"]
        );
        // The reports end it.
        state_is(&gate, State::Known(Phase::Stopped)).await;
        sleep(Duration::from_millis(300)).await;
        keeping.abort();
        let _ = keeping.await;
        drop(gate);
        drop(wired);
        drop(session);
        assert_eq!(
            kinds_of(&root),
            [
                "TrackingOn",
                "Stop",
                "done",
                "unknown",
                "TrackingOff",
                "done"
            ]
        );
    });
}

#[test]
fn a_failed_intent_write_refuses_connect_and_tracking_and_the_mount_is_sent_nothing() {
    runtime(async {
        let (server, spy, root) = (fake(), Spy::default(), TempRoot::new());
        let session = create(&root, &spy).await;
        let wired = wired(&server, started(&session)).await;
        let gate = wired.gate.clone();
        spy.0.lock().unwrap().fail_record = Some("step_intent");
        let prompt = gate.ask_connect().unwrap();
        let refused = gate.connect(prompt, None).await.unwrap_err();
        assert!(matches!(refused, Refusal::Journal(_)), "{refused:?}");
        assert!(sent(&server).is_empty());
    });
}

// A restart with an unfinished step

fn mount_steps() -> Vec<Step> {
    let target = OfDate::new(Hours::new(3.5).unwrap(), Degrees::new(20.0).unwrap()).unwrap();
    vec![
        Step::Connect(DeviceRole::Mount),
        Step::Goto { target },
        Step::Flip { target },
        Step::TrackingOn,
        Step::TrackingOff,
        Step::Stop,
    ]
}

/// The journal as a restarted core has it: opened and reconciled, with the
/// steps that have no outcome listed.
fn restarted(root: &TempRoot) -> (Arc<Journal>, Vec<u64>) {
    let lock = DataLock::acquire(root.path()).unwrap();
    let opened = Journal::open(lock, Environment::default(), session_id(), "run-2".into()).unwrap();
    let (journal, report) = reconcile(opened, &Disk).unwrap();
    let unknown = report.unknown_steps.iter().map(|(step, _)| *step).collect();
    (Arc::new(journal), unknown)
}

#[test]
fn with_an_unfinished_step_a_restart_sends_nothing_one_confirmation_sends_one_message_and_an_old_one_none()
 {
    for step in mount_steps() {
        let kind = step.kind();
        runtime(async move {
            let (server, spy, root) = (fake(), Spy::default(), TempRoot::new());
            driver_connected(&server).await;

            // Before the restart: a core that asked the operator both questions.
            let session = create(&root, &spy).await;
            let before = wired(&server, started(&session)).await;
            let old_state = {
                let deadline = Instant::now() + LONG;
                loop {
                    match before.gate.ask_state() {
                        Ok(prompt) => break prompt,
                        Err(why) => {
                            assert!(Instant::now() < deadline, "{why:?}");
                            sleep(Duration::from_millis(20)).await;
                        }
                    }
                }
            };
            let old_connect = before.gate.ask_connect().unwrap();
            // The core stops after the intent and before any outcome.
            let (id, written) = session.journal.step_intent(Intent {
                step,
                command_id: None,
                cutoff: false,
            });
            written.await.unwrap();
            drop(before);
            drop(session);

            // The session itself stays closed until the operator resolves it.
            match reopen(&root, &spy).await {
                Err(SessionError::Stopped { report, .. }) => {
                    assert_eq!(report.unknown_steps.len(), 1, "{kind:?}");
                    assert_eq!(report.unknown_steps[0].0, id.0);
                }
                other => panic!("{kind:?}: {:?}", other.map(|_| ())),
            }

            // The restarted gate is built on the journal with the unfinished step.
            let (journal, unknown) = restarted(&root);
            assert_eq!(unknown, [id.0]);
            let sent_before = sent(&server).len();
            let after = wired(&server, journal).await;
            let gate = after.gate.clone();
            sleep(Duration::from_millis(500)).await;

            // Nothing is sent by the restart or by any command: unknown.
            assert!(matches!(gate.state(), State::Unknown(Cause::Started)));
            for on in [Tracking::On, Tracking::Off] {
                assert!(gate.set_tracking(on, None).await.is_err(), "{kind:?}");
            }
            assert_eq!(sent(&server).len(), sent_before, "{kind:?}");

            // An old confirmation, from before the restart, confirms nothing.
            assert!(gate.confirm_state(old_state, None).is_err());
            let refused = gate.connect(old_connect, None).await.unwrap_err();
            assert_eq!(refused, Refusal::Withdrawn);
            assert_eq!(sent(&server).len(), sent_before, "{kind:?}");

            // One confirmation, and one command: exactly one message.
            if kind == StepKind::Connect {
                let prompt = gate.ask_connect().unwrap();
                let executed = gate.connect(prompt, None).await.unwrap();
                assert!(executed.step.unwrap().0 > id.0, "a new step, not a replay");
                assert_eq!(sent(&server).len(), sent_before + 1, "{kind:?}");
                assert_eq!(sent(&server).last().unwrap(), "CONNECTION CONNECT=On");
            } else {
                confirm(&gate).await;
                let executed = gate.set_tracking(Tracking::On, None).await.unwrap();
                assert!(executed.step.unwrap().0 > id.0, "a new step, not a replay");
                assert_eq!(sent(&server).len(), sent_before + 1, "{kind:?}");
                assert_eq!(
                    sent(&server).last().unwrap(),
                    "TELESCOPE_TRACK_STATE TRACK_ON=On"
                );
            }
            // The unfinished step was not touched.
            drop(gate);
            drop(after);
            let entries = root.entries();
            let outcomes: Vec<_> = entries
                .iter()
                .filter_map(|entry| match entry {
                    Entry::StepOutcome { step, outcome, .. } if *step == id.0 => Some(*outcome),
                    _ => None,
                })
                .collect();
            // Only what reconcile recorded for it: no outcome was recorded.
            assert_eq!(outcomes, [RecordedResult::Unknown], "{kind:?} {entries:?}");
        });
    }
}

/// Deciding on the journal step does not make the mount known: the gate built
/// on the reopened session still refuses, and nothing reaches the mount.
#[test]
fn a_resolved_go_to_lets_the_session_open_and_the_gate_still_holds() {
    runtime(async {
        let (server, spy, root) = (fake(), Spy::default(), TempRoot::new());
        driver_connected(&server).await;
        let session = create(&root, &spy).await;
        let target = OfDate::new(Hours::new(3.5).unwrap(), Degrees::new(20.0).unwrap()).unwrap();
        let (_, written) = session.journal.step_intent(Intent {
            step: Step::Goto { target },
            command_id: None,
            cutoff: false,
        });
        written.await.unwrap();
        drop(session);
        assert!(reopen(&root, &spy).await.is_err());

        drop(root.released());
        let none = postvorta::wiring::resolve_step(
            root.path().to_owned(),
            session_id(),
            "run-2".into(),
            spy.environment(),
            Box::new(spy.clone()),
            Resolution {
                step: 1,
                command_id: "c1".into(),
                shown_state: None,
            },
            |_| {},
        )
        .await;
        assert!(none.is_err(), "no state was shown");
        assert!(reopen(&root, &spy).await.is_err());

        postvorta::wiring::resolve_step(
            root.path().to_owned(),
            session_id(),
            "run-3".into(),
            spy.environment(),
            Box::new(spy.clone()),
            Resolution {
                step: 1,
                command_id: "c1".into(),
                shown_state: Some("mount reports: tracking, not parked".into()),
            },
            |_| {},
        )
        .await
        .unwrap();
        drop(reopen(&root, &spy).await.unwrap());
        let session = reopen(&root, &spy).await.unwrap();
        let before = sent(&server).len();
        let wired = wired(&server, started(&session)).await;
        let gate = wired.gate.clone();
        assert!(matches!(gate.state(), State::Unknown(Cause::Started)));
        let refused = gate.set_tracking(Tracking::Off, None).await.unwrap_err();
        assert!(matches!(refused, Refusal::Mount(_)), "{refused:?}");
        assert_eq!(sent(&server).len(), before);
    });
}

// Go-to

/// The fake's sidereal time, which runs on from here.
const LST: f64 = 5.0;

fn j2000(ra: f64, dec: f64) -> J2000 {
    J2000::new(Hours::new(ra).unwrap(), Degrees::new(dec).unwrap()).unwrap()
}

fn at() -> Utc {
    Utc::new(2026, 12, 6, 0, 0, 0.0).unwrap()
}

/// The numbers a message to the mount set, by member name.
fn coordinates(server: &FakeIndiServer) -> Vec<(f64, f64)> {
    server
        .received()
        .into_iter()
        .filter(|r| r.element.attribute("device") == Some(MOUNT))
        .filter(|r| r.element.attribute("name") == Some("EQUATORIAL_EOD_COORD"))
        .map(|r| {
            let number = |name| {
                let member = r.element.children.iter();
                let member = member
                    .into_iter()
                    .find(|c| c.attribute("name") == Some(name));
                member.unwrap().text.trim().parse().unwrap()
            };
            (number("RA"), number("DEC"))
        })
        .collect()
}

/// A connected mount, known and stopped, with the sidereal time scripted.
async fn known(
    server: &FakeIndiServer,
    journal: Arc<Journal>,
) -> (Wired, Arc<MountGate>, tokio::task::JoinHandle<()>) {
    server.set_sidereal_time(LST);
    driver_connected(server).await;
    let wired = wired(server, journal).await;
    let gate = wired.gate.clone();
    let keeping = keep_current(gate.clone(), &wired.client, Duration::from_millis(20));
    confirm(&gate).await;
    assert_eq!(gate.state(), State::Known(Phase::Stopped));
    (wired, gate, keeping)
}

/// Another client sets a switch of the mount, as the operator's other
/// software would.
async fn other_sets(server: &FakeIndiServer, property: &str, member: &str) {
    let (client, mut claims) = Client::new(server.address());
    client.connect(LONG).await.unwrap();
    until(&client, |s| {
        s.switch(MOUNT, "CONNECTION", "CONNECT").settled().is_some()
    })
    .await;
    // The property is defined for this client only once the server has said so.
    until(&client, |s| {
        s.switch(MOUNT, property, member).settled().is_some()
    })
    .await;
    let handle = claims.take(MOUNT).unwrap();
    let command = Command::Switch(vec![(member.to_string(), true)]);
    assert_eq!(handle.send(property, command, LONG).await, Outcome::Done);
}

#[test]
fn a_go_to_is_converted_to_the_epoch_of_date_preceded_by_track_and_ends_tracking_at_the_target() {
    runtime(async {
        let (server, spy, root) = (fake(), Spy::default(), TempRoot::new());
        let session = create(&root, &spy).await;
        let (wired, gate, keeping) = known(&server, started(&session)).await;
        let before = sent(&server).len();
        // East of the meridian (5 h of sidereal time): the west side, as now.
        let target = j2000(6.0, 20.0);
        let expected = to_of_date(target, at());

        let executed = postvorta_core::goto::goto(&gate, target, at(), None, Some("c4"))
            .await
            .unwrap();
        assert_eq!(executed.outcome, Outcome::Done);
        let sent = sent(&server);
        assert_eq!(sent.len(), before + 2, "{sent:?}");
        // The meaning of the coordinates first, then the coordinates.
        assert_eq!(sent[before], "ON_COORD_SET TRACK=On");
        assert!(sent[before + 1].starts_with("EQUATORIAL_EOD_COORD RA="));
        let (ra, dec) = *coordinates(&server).last().unwrap();
        assert!((ra - expected.ra().get()).abs() < 1e-9, "{ra}");
        assert!((dec - expected.dec().get()).abs() < 1e-9, "{dec}");
        // Not the J2000 values: they differ by the precession of 26 years.
        assert!((ra - 6.0).abs() > 0.005, "{ra}");

        // The reports show it at the target, tracking, on the west side.
        state_is(&gate, State::Known(Phase::Goto)).await;
        state_is(&gate, State::Known(Phase::Tracking)).await;
        let report = postvorta_indi::IndiMountStatus::new(wired.client.clone(), MOUNT).report();
        assert_eq!(report.pier_side.settled(), Some(&PierSide::West));
        sleep(Duration::from_millis(300)).await;
        keeping.abort();
        let _ = keeping.await;
        drop((gate, wired));
        drop(session);
        let words = kinds_of(&root);
        assert_eq!(words.len(), 2, "{words:?}");
        assert!(words[0].starts_with("Goto"), "{words:?}");
        assert_eq!(words[1], "done");
    });
}

#[test]
fn the_wired_go_to_reads_the_clock_and_converts_for_that_moment() {
    runtime(async {
        let (server, spy, root) = (fake(), Spy::default(), TempRoot::new());
        let session = create(&root, &spy).await;
        let (_wired, gate, _keeping) = known(&server, started(&session)).await;
        let target = j2000(6.0, 20.0);
        let seconds = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let now = Utc::from_unix(i64::try_from(seconds).unwrap(), 0).unwrap();
        let executed = go_to(&gate, target, None, None).await.unwrap();
        assert_eq!(executed.outcome, Outcome::Done);
        let expected = to_of_date(target, now);
        let (ra, dec) = *coordinates(&server).last().unwrap();
        // The seconds between the two readings change nothing at this size.
        assert!((ra - expected.ra().get()).abs() < 1e-6, "{ra}");
        assert!((dec - expected.dec().get()).abs() < 1e-5, "{dec}");
    });
}

#[test]
fn an_unknown_parked_or_forced_side_mount_is_refused_a_go_to_and_the_mount_is_sent_nothing() {
    // Unknown: nobody confirmed it.
    runtime(async {
        let (server, spy, root) = (fake(), Spy::default(), TempRoot::new());
        let session = create(&root, &spy).await;
        driver_connected(&server).await;
        let wired = wired(&server, started(&session)).await;
        let before = sent(&server).len();
        let refused = go_to(&wired.gate, j2000(6.0, 20.0), None, None)
            .await
            .unwrap_err();
        assert!(
            matches!(refused, GoToError::Refused(Refusal::Mount(_))),
            "{refused:?}"
        );
        assert_eq!(sent(&server).len(), before);
    });
    // Parked.
    runtime(async {
        let (server, spy, root) = (fake(), Spy::default(), TempRoot::new());
        let session = create(&root, &spy).await;
        server.set_mount_parked(true);
        let (_wired, gate, _keeping) = known(&server, started(&session)).await;
        let before = sent(&server).len();
        let state = gate.state();
        assert_eq!(state, State::Known(Phase::Stopped));
        let refused = go_to(&gate, j2000(6.0, 20.0), None, None)
            .await
            .unwrap_err();
        assert!(
            matches!(
                refused,
                GoToError::Refused(Refusal::Goto(GotoRefusal::Parked))
            ),
            "{refused:?}"
        );
        assert_eq!(sent(&server).len(), before);
        assert_eq!(gate.state(), state);
    });
    // The target pier side is not AUTO: the mount stays known.
    for (member, side) in [
        ("PIER_EAST", TargetPierSide::East),
        ("PIER_WEST", TargetPierSide::West),
    ] {
        runtime(async move {
            let (server, spy, root) = (fake(), Spy::default(), TempRoot::new());
            let session = create(&root, &spy).await;
            let (wired, gate, _keeping) = known(&server, started(&session)).await;
            other_sets(&server, "TARGETPIERSIDE", member).await;
            until(&wired.client, |s| {
                s.switch(MOUNT, "TARGETPIERSIDE", member)
                    .settled()
                    .is_some_and(|on| *on)
            })
            .await;
            let before = sent(&server).len();
            let refused = go_to(&gate, j2000(6.0, 20.0), None, None)
                .await
                .unwrap_err();
            let GoToError::Refused(Refusal::Goto(why)) = refused else {
                panic!("{refused:?}");
            };
            assert_eq!(why, GotoRefusal::TargetPierSide(side));
            assert_eq!(sent(&server).len(), before);
            assert_eq!(gate.state(), State::Known(Phase::Stopped));
        });
    }
}

#[test]
fn a_target_on_the_other_side_of_the_meridian_needs_the_operators_approval() {
    runtime(async {
        let (server, spy, root) = (fake(), Spy::default(), TempRoot::new());
        let session = create(&root, &spy).await;
        let (wired, gate, _keeping) = known(&server, started(&session)).await;
        let before = sent(&server).len();
        // West of the meridian: the east side of the pier, not the one now.
        let target = j2000(3.0, 20.0);
        let prediction = postvorta::wiring::predict_go_to(&gate, target).unwrap();
        assert_eq!(prediction.now, PierSide::West);
        assert_eq!(prediction.expected, Some(PierSide::East));
        let refused = go_to(&gate, target, None, None).await.unwrap_err();
        assert!(
            matches!(
                refused,
                GoToError::Refused(Refusal::Goto(GotoRefusal::SideChange { .. }))
            ),
            "{refused:?}"
        );
        assert_eq!(sent(&server).len(), before);

        let executed = go_to(&gate, target, Some(PierSide::East), None)
            .await
            .unwrap();
        assert_eq!(executed.outcome, Outcome::Done);
        state_is(&gate, State::Known(Phase::Tracking)).await;
        let report = postvorta_indi::IndiMountStatus::new(wired.client.clone(), MOUNT).report();
        assert_eq!(report.pier_side.settled(), Some(&PierSide::East));
    });
}

#[test]
fn a_go_to_the_driver_rejects_and_stops_tracking_for_makes_the_mount_unknown_and_is_not_repeated() {
    runtime(async {
        let (server, spy, root) = (fake(), Spy::default(), TempRoot::new());
        let session = create(&root, &spy).await;
        let (wired, gate, _keeping) = known(&server, started(&session)).await;
        // Tracking first, so that the rejection changes it.
        let _ = gate.set_tracking(Tracking::On, None).await.unwrap();
        state_is(&gate, State::Known(Phase::Tracking)).await;
        // Beyond 1 h from the meridian the driver rejects a go-to.
        server.set_mount_goto_limit(Some(1.0));
        let before = sent(&server).len();
        // 3 h before the meridian, still the west side.
        let executed = go_to(&gate, j2000(8.0, 20.0), None, None).await.unwrap();
        assert!(
            matches!(executed.outcome, Outcome::Failed(_)),
            "{executed:?}"
        );
        // The first cause stays: the answer's, or the position's Alert, which
        // may come first.
        let deadline = Instant::now() + LONG;
        while !matches!(gate.state(), State::Unknown(_)) {
            assert!(Instant::now() < deadline);
            sleep(Duration::from_millis(20)).await;
        }
        // Two messages, once: no retry.
        sleep(Duration::from_millis(500)).await;
        assert_eq!(sent(&server).len(), before + 2);
        // Tracking is off now, as the driver's abort left it.
        let tracking = server.property(MOUNT, "TELESCOPE_TRACK_STATE").unwrap();
        assert_eq!(tracking.members[0].value, "Off");
        // And the gate sends nothing more.
        let refused = go_to(&gate, j2000(6.0, 20.0), None, None)
            .await
            .unwrap_err();
        assert!(matches!(refused, GoToError::Refused(Refusal::Mount(_))));
        assert_eq!(sent(&server).len(), before + 2);
        drop(wired);
    });
}

#[test]
fn a_started_mount_keeps_the_gate_current_so_that_the_end_of_a_go_to_is_recorded() {
    runtime(async {
        let (server, spy, root) = (fake(), Spy::default(), TempRoot::new());
        let session = create(&root, &spy).await;
        server.set_sidereal_time(LST);
        driver_connected(&server).await;
        let (client, mut claims) = Client::new(server.address());
        client.connect(LONG).await.unwrap();
        until(&client, |s| {
            s.switch(MOUNT, "CONNECTION", "CONNECT").settled().is_some()
        })
        .await;
        let handle = claims.take(MOUNT).unwrap();
        let running = start_mount(
            client,
            handle,
            started(&session),
            DEADLINES,
            SETTLE,
            limits(),
            Duration::from_millis(20),
        );
        confirm(&running.gate).await;
        let _ = go_to(&running.gate, j2000(6.0, 20.0), None, None)
            .await
            .unwrap();
        // Nobody calls `refresh`: the started mount does.
        state_is(&running.gate, State::Known(Phase::Tracking)).await;
        sleep(Duration::from_millis(300)).await;
        drop(running);
        // The task ends when the runtime next runs it.
        sleep(Duration::from_millis(200)).await;
        drop(session);
        let words = kinds_of(&root);
        assert_eq!(words.len(), 2, "{words:?}");
        assert!(words[0].starts_with("Goto"), "{words:?}");
        assert_eq!(words[1], "done");
    });
}
