//! The meridian flip is stopped on each side of its go-to, by aborting the
//! process at a named point, and the core is then started again
//! (docs/07-architecture.md, section 8, "Restart during a flip").
//!
//! Each case runs this test program again as the child that flips. The fake
//! INDI server is the parent's, so that the mount keeps running after the
//! child is gone. `after_flip_intent` is in the journal's writer; `during_flip`
//! is where the child's mount wrapper sees the position busy, after the go-to
//! was sent. A process kill leaves the operating system's cache intact: nothing
//! here shows safety against a loss of power, and a fake shows that the code and
//! its assumptions agree, not how a mount or its driver behaves.

mod rig;

use std::env;
use std::future::Future;
use std::process::Command as Process;
use std::sync::Arc;
use std::time::Duration;

use postvorta::wiring::{MonotonicClock, mount_gate};
use postvorta_indi::{Client, IndiMountControl, IndiMountStatus, MountDeadlines};
use postvorta_model::{
    Degrees, Hours, MountControl, MountStatus, OfDate, Outcome, PierSide, Reading, Tracking,
};
use postvorta_motion::{
    Cause, Deadlines, FlipRefusal, Limits, MotionGate, Phase, Plan, Proposal, Refusal, State,
};
use postvorta_store::DataLock;
use postvorta_store::crash::{self, CrashPoint};
use postvorta_store::fs::Disk;
use postvorta_store::journal::{Entry, Environment, Journal, RecordedStep, SessionStart};
use postvorta_store::reconcile::reconcile;
use postvorta_testkit::indi::{FakeIndiServer, MOUNT};
use rig::*;
use tokio::time::{Instant, sleep};

const ROOT: &str = "POSTVORTA_TEST_ROOT";
const POINT: &str = "POSTVORTA_TEST_POINT";
const INDI: &str = "POSTVORTA_TEST_INDI";

const POINTS: [CrashPoint; 2] = [CrashPoint::AfterFlipIntent, CrashPoint::DuringFlip];

/// The fake's sidereal time while the mount is set up on the west side, and
/// where the target then is: an hour before the meridian.
const LST_SETUP: f64 = 5.0;
const TARGET_RA: f64 = 6.0;
/// 600 s past the meridian at the target: past `H_min` and the margin.
const LST_FLIP: f64 = TARGET_RA + 600.0 / 3600.0;

const DEADLINES: MountDeadlines = MountDeadlines {
    connect: LONG,
    goto: LONG,
    slew: Duration::from_secs(20),
    tracking: Duration::from_secs(1),
    abort: LONG,
};
const SETTLE: Duration = Duration::from_secs(5);

fn limits() -> Limits {
    Limits {
        status_timeout: Duration::from_secs(3),
        position_jump: Degrees::new(0.5).unwrap(),
        arrival: Degrees::new(0.05).unwrap(),
        meridian_margin: Hours::new(0.1).unwrap(),
    }
}

fn target(ra: f64) -> OfDate {
    OfDate::new(Hours::new(ra).unwrap(), Degrees::new(20.0).unwrap()).unwrap()
}

fn plan() -> Plan {
    let secs = Duration::from_secs;
    Proposal::new(
        secs(300),
        Some(secs(1200)),
        Some(secs(7200)),
        Some(secs(60)),
        secs(5),
    )
    .unwrap()
    .approve(secs(1200), secs(7200))
    .unwrap()
}

/// The child's mount: sends what the real one does, and stops the process
/// while the position is busy, which is while the slew of a go-to is under way.
struct Crashing {
    inner: IndiMountControl,
    status: IndiMountStatus,
}

impl MountControl for Crashing {
    fn connect(&self) -> impl Future<Output = Outcome> + Send {
        self.inner.connect()
    }

    async fn goto(
        &self,
        target: OfDate,
        authorize: &(dyn Fn(&mut dyn FnMut()) -> bool + Send + Sync),
    ) -> Outcome {
        let slewing = async {
            loop {
                if matches!(self.status.report().position, Reading::Busy(_)) {
                    crash::reached(CrashPoint::DuringFlip);
                }
                sleep(Duration::from_millis(2)).await;
            }
        };
        tokio::select! {
            outcome = self.inner.goto(target, authorize) => outcome,
            () = slewing => unreachable!("the wait for a slew does not end"),
        }
    }

    fn set_tracking(&self, tracking: Tracking) -> impl Future<Output = Outcome> + Send {
        self.inner.set_tracking(tracking)
    }

    fn abort(&self) -> impl Future<Output = Outcome> + Send {
        self.inner.abort()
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

/// A client with the mount's handle, once the server lists the driver as
/// connected.
async fn client_of(server_address: std::net::SocketAddr) -> (Client, postvorta_indi::DeviceHandle) {
    let (client, mut claims) = Client::new(server_address);
    client.connect(LONG).await.unwrap();
    until(&client, |s| {
        s.switch(MOUNT, "CONNECTION", "CONNECT").settled().is_some()
    })
    .await;
    let handle = claims.take(MOUNT).unwrap();
    (client, handle)
}

/// Waits until the operator can be asked, and says the mount is as reported.
async fn confirm<M, J, S, G>(gate: &MotionGate<M, J, S, MonotonicClock, G>)
where
    M: MountControl,
    J: postvorta_model::IntentJournal,
    S: MountStatus,
    G: postvorta_motion::Attachment,
{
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

async fn state_is<M, J, S, G>(gate: &MotionGate<M, J, S, MonotonicClock, G>, wanted: State)
where
    M: MountControl,
    J: postvorta_model::IntentJournal,
    S: MountStatus,
    G: postvorta_motion::Attachment,
{
    let deadline = Instant::now() + LONG;
    while gate.state() != wanted {
        assert!(Instant::now() < deadline, "{:?}", gate.state());
        sleep(Duration::from_millis(20)).await;
    }
}

/// Keeps a gate current as the core's task does.
fn refreshing<M, J, S, G>(
    gate: Arc<MotionGate<M, J, S, MonotonicClock, G>>,
) -> tokio::task::JoinHandle<()>
where
    M: MountControl + 'static,
    J: postvorta_model::IntentJournal + 'static,
    S: MountStatus + 'static,
    G: postvorta_motion::Attachment + 'static,
{
    tokio::spawn(async move {
        loop {
            let _ = gate.refresh().await;
            sleep(Duration::from_millis(20)).await;
        }
    })
}

fn gate_deadlines() -> Deadlines {
    Deadlines {
        tracking: DEADLINES.tracking + SETTLE,
        stop: DEADLINES.abort + SETTLE,
        goto: DEADLINES.goto * 2 + DEADLINES.slew + SETTLE,
    }
}

/// What the child does: confirms the mount, which tracks on the west side
/// past `H_min`, is offered the flip and confirms it, with a point armed.
#[test]
#[ignore = "run by the other tests of this file, in a process of its own"]
fn child() {
    let (Ok(root), Ok(point), Ok(indi)) = (env::var(ROOT), env::var(POINT), env::var(INDI)) else {
        return;
    };
    let point = *POINTS.iter().find(|p| format!("{p:?}") == point).unwrap();
    let root = TempRoot::borrowed(root.into());
    runtime(async {
        let spy = Spy::default();
        let session = postvorta::wiring::new_session(
            root.path().to_owned(),
            session_id(),
            "run-1".into(),
            SessionStart {
                plan: Default::default(),
                frames: vec![frame(1)],
            },
            spy.environment(),
            Box::new(spy.clone()),
        )
        .await
        .unwrap();
        let (client, handle) = client_of(indi.parse().unwrap()).await;
        let control = Crashing {
            inner: IndiMountControl::new(handle, DEADLINES),
            status: IndiMountStatus::new(client.clone(), MOUNT),
        };
        let status = IndiMountStatus::new(client, MOUNT);
        let gate = Arc::new(MotionGate::new(
            control,
            session.journal.clone(),
            status,
            MonotonicClock,
            limits(),
            gate_deadlines(),
        ));
        let _keeping = refreshing(gate.clone());
        confirm(&*gate).await;
        state_is(&*gate, State::Known(Phase::Tracking)).await;
        gate.set_plan(plan());
        let deadline = Instant::now() + LONG;
        let prompt = loop {
            match gate.ask_flip(target(TARGET_RA)) {
                Ok(prompt) => break prompt,
                Err(why) => {
                    assert!(Instant::now() < deadline, "{why}");
                    sleep(Duration::from_millis(20)).await;
                }
            }
        };
        crash::arm(point);
        let _ = gate
            .flip_while(prompt, target(TARGET_RA), None, &|| true, |wait| {
                sleep(wait)
            })
            .await;
    });
}

/// The journal as a restarted core has it: opened and reconciled, with the
/// steps that have no outcome listed.
fn restarted(
    root: &TempRoot,
) -> (
    Arc<Journal>,
    Vec<(u64, postvorta_store::journal::RecordedStep)>,
) {
    let lock = DataLock::acquire(root.path()).unwrap();
    let opened = Journal::open(lock, Environment::default(), session_id(), "run-2".into()).unwrap();
    let (journal, report) = reconcile(opened, &Disk).unwrap();
    (Arc::new(journal), report.unknown_steps.clone())
}

/// Brings the fake mount to tracking `target(TARGET_RA)` on the west side
/// with a gate of its own, in a session of its own, which is then dropped: the
/// mount keeps what it was given.
async fn mount_tracking_west(server: &FakeIndiServer) {
    server.set_sidereal_time(LST_SETUP);
    // The driver connected, as by an earlier client.
    let (other, handle) = client_of(server.address()).await;
    let connect = postvorta_indi::Command::Switch(vec![("CONNECT".to_string(), true)]);
    assert_eq!(
        handle.send("CONNECTION", connect, LONG).await,
        Outcome::Done
    );
    until(&other, |s| {
        s.switch(MOUNT, "TELESCOPE_TRACK_STATE", "TRACK_ON")
            .settled()
            .is_some()
    })
    .await;
    let (spy, root) = (Spy::default(), TempRoot::new());
    let session = create(&root, &spy).await;
    let (client, handle) = client_of(server.address()).await;
    let gate = Arc::new(mount_gate(
        client,
        handle,
        session.journal.clone(),
        DEADLINES,
        SETTLE,
        limits(),
    ));
    let keeping = refreshing(gate.clone());
    confirm(&*gate).await;
    let _ = gate.set_tracking(Tracking::On, None).await.unwrap();
    state_is(&*gate, State::Known(Phase::Tracking)).await;
    let _ = gate.goto(target(TARGET_RA), None, None).await.unwrap();
    state_is(&*gate, State::Known(Phase::Tracking)).await;
    keeping.abort();
    // From here the target is past the meridian by `H_min`; the mount tracks
    // on, and tracking holds its right ascension.
    server.set_sidereal_time(LST_FLIP);
    sleep(Duration::from_millis(300)).await;
}

/// Aborts a flip at `point`, then starts the core again.
fn stopped_at(point: CrashPoint) {
    let (server, root) = (fake(), TempRoot::new());
    let sent_to_setup = runtime(async {
        mount_tracking_west(&server).await;
        sent(&server).len()
    });
    let output = Process::new(env::current_exe().unwrap())
        .args(["child", "--exact", "--ignored", "--nocapture"])
        .env(ROOT, root.path())
        .env(POINT, format!("{point:?}"))
        .env(INDI, server.address().to_string())
        .output()
        .unwrap();
    // Aborted, not finished and not failed.
    assert_eq!(output.status.code(), None, "{point:?}: {output:?}");

    // The go-to: not sent before its intent was synced, and sent once after.
    let during = point == CrashPoint::DuringFlip;
    let messages = sent(&server);
    assert_eq!(
        messages.len(),
        sent_to_setup + if during { 2 } else { 0 },
        "{point:?}: {messages:?}"
    );

    runtime(async {
        // The intent is in the journal with no outcome: the session stops for
        // the operator.
        let entries = root.entries();
        let flips: Vec<_> = entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::StepIntent {
                    step,
                    command: RecordedStep::Flip { .. },
                    ..
                } => Some(*step),
                _ => None,
            })
            .collect();
        assert_eq!(flips.len(), 1, "{point:?}: {entries:?}");

        let (journal, unknown) = restarted(&root);
        assert_eq!(unknown.len(), 1, "{point:?}: {unknown:?}");
        let flip_step = unknown[0].0;
        assert_eq!(flips, [flip_step], "{point:?}");
        // The core starts again: the mount is unknown, whatever it reports,
        // and nothing is sent.
        let (client, handle) = client_of(server.address()).await;
        let gate = Arc::new(mount_gate(
            client,
            handle,
            journal,
            DEADLINES,
            SETTLE,
            limits(),
        ));
        let keeping = refreshing(gate.clone());
        gate.set_plan(plan());
        sleep(Duration::from_millis(500)).await;
        assert!(matches!(gate.state(), State::Unknown(Cause::Started)));
        let before = sent(&server).len();
        assert!(gate.ask_flip(target(TARGET_RA)).is_err(), "{point:?}");
        for refused in [
            gate.goto(target(8.0), None, None).await.map(|_| ()),
            gate.set_tracking(Tracking::On, None).await.map(|_| ()),
            gate.set_tracking(Tracking::Off, None).await.map(|_| ()),
        ] {
            assert!(matches!(refused, Err(Refusal::Mount(_))), "{point:?}");
        }
        assert_eq!(sent(&server).len(), before, "{point:?}");

        // The fake mount kept running: after a flip that was sent it ends
        // tracking on the east side, and otherwise it is where it was.
        sleep(Duration::from_secs(2)).await;
        confirm(&*gate).await;
        state_is(&*gate, State::Known(Phase::Tracking)).await;
        assert_eq!(sent(&server).len(), before, "{point:?}");
        // Known, the flip is refused all the same when the mount is already
        // on the east side, and offered when it is not: the operator looked.
        let flip = gate.ask_flip(target(TARGET_RA));
        if during {
            assert_eq!(
                flip.unwrap_err(),
                Refusal::Flip(FlipRefusal::NotWest(PierSide::East)),
                "{point:?}"
            );
        } else {
            assert!(flip.is_ok(), "{point:?}");
        }
        assert_eq!(sent(&server).len(), before, "{point:?}");

        // One go-to, and only now: a second message pair is not sent by
        // anything else.
        let ra = if during { 5.9 } else { 8.0 };
        let executed = gate.goto(target(ra), None, None).await.unwrap();
        assert_eq!(executed.outcome, Outcome::Done, "{point:?}");
        assert!(
            executed.step.unwrap().0 > flip_step,
            "a new step, not a replay"
        );
        assert_eq!(sent(&server).len(), before + 2, "{point:?}");
        state_is(&*gate, State::Known(Phase::Tracking)).await;
        keeping.abort();
        let _ = keeping.await;
        drop(gate);

        // The unfinished step was not touched: reconcile's record is its only
        // outcome.
        let outcomes: Vec<_> = root
            .entries()
            .iter()
            .filter_map(|entry| match entry {
                Entry::StepOutcome { step, outcome, .. } if *step == flip_step => Some(*outcome),
                _ => None,
            })
            .collect();
        assert_eq!(
            outcomes,
            [postvorta_store::journal::RecordedResult::Unknown],
            "{point:?}"
        );
    });
}

#[test]
fn a_stop_after_the_flips_intent_and_before_its_go_to_leaves_the_mount_unknown_on_restart() {
    stopped_at(CrashPoint::AfterFlipIntent);
}

#[test]
fn a_stop_during_the_flips_slew_leaves_the_mount_unknown_on_restart() {
    stopped_at(CrashPoint::DuringFlip);
}
