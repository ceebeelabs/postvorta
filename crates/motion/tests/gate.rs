//! The motion gate (ADR 0029): what it sends to the mount, and what it
//! refuses. The mount, the journal and the reports are made here: nothing in
//! these tests shows how a real mount or driver behaves.

use std::future::{Future, poll_fn};
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use postvorta_model::{
    Axis, Degrees, DeviceRole, Hours, IdleOrOk, Intent, IntentJournal, JournalError, Link, Motor,
    MountControl, MountReport, MountStatus, NamedNumber, OfDate, OnCoordSet, Outcome, Park,
    PierSide, Reading, SiderealTime, Step, StepId, StepResult, TargetPierSide, Tracking,
};
use postvorta_motion::{
    Cause, Clock, Deadlines, Ending, Limits, Motion, MotionGate, NotConfirmable, Phase, Refusal,
    Refused, State, SyncData,
};

const STATUS_TIMEOUT: Duration = Duration::from_secs(5);
const TRACKING: Duration = Duration::from_secs(30);
const STOP: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_secs(1);

/// Runs a future that needs no waking: every one here is ready or stays
/// pending for good.
fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    let mut cx = Context::from_waker(Waker::noop());
    for _ in 0..1000 {
        if let Poll::Ready(done) = future.as_mut().poll(&mut cx) {
            return done;
        }
    }
    panic!("the future did not finish");
}

#[derive(Clone)]
struct TestClock(Arc<Mutex<Instant>>);

impl Clock for TestClock {
    fn now(&self) -> Instant {
        *self.0.lock().unwrap()
    }
}

fn ok<T>(value: T) -> Reading<T> {
    Reading::reported(value, IdleOrOk::Ok)
}

fn idle<T>(value: T) -> Reading<T> {
    Reading::reported(value, IdleOrOk::Idle)
}

fn of_date(ra: f64, dec: f64) -> OfDate {
    OfDate::new(
        Hours::new(ra.rem_euclid(24.0)).unwrap(),
        Degrees::new(dec).unwrap(),
    )
    .unwrap()
}

/// The mount and everything that reads it, and what it was sent.
struct Sim {
    clock: TestClock,
    report: MountReport,
    lst: f64,
    held: f64,
    follows_sky: bool,
    /// Every message the mount received.
    received: Vec<&'static str>,
    /// What the driver answers a tracking command.
    tracking_answer: Outcome,
    /// The mount follows a tracking command as the real driver does.
    obeys: bool,
    hold: Option<Arc<AtomicBool>>,
}

#[derive(Clone)]
struct Mount(Arc<Mutex<Sim>>);

impl Mount {
    fn new(clock: TestClock) -> Self {
        let axis = || Axis {
            initialized: ok(true),
            motor: ok(Motor::Stopped),
        };
        let report = MountReport {
            connection: ok(Link::Connected),
            connection_losses: 0,
            park: ok(Park::Unparked),
            tracking: idle(Tracking::Off),
            ra_axis: axis(),
            dec_axis: axis(),
            pier_side: ok(PierSide::West),
            position: idle(of_date(0.0, 0.0)),
            sidereal_time: ok(SiderealTime::new(Hours::new(5.0).unwrap()).unwrap()),
            target_pier_side: idle(TargetPierSide::Auto),
            on_coord_set: ok(OnCoordSet::Track),
            sync_points: idle(0),
            sync_delta: idle(vec![NamedNumber {
                name: "STANDARDSYNC_RA".to_string(),
                value: 0.0,
            }]),
        };
        Self(Arc::new(Mutex::new(Sim {
            clock,
            report,
            lst: 5.0,
            held: 1.0,
            follows_sky: false,
            received: Vec::new(),
            tracking_answer: Outcome::Unknown("no answer".to_string()),
            obeys: true,
            hold: None,
        })))
    }

    fn with<T>(&self, work: impl FnOnce(&mut Sim) -> T) -> T {
        work(&mut self.0.lock().unwrap())
    }

    fn received(&self) -> Vec<&'static str> {
        self.with(|sim| sim.received.clone())
    }
}

impl Sim {
    fn set_position(&mut self) {
        self.report.position = if self.follows_sky {
            ok(of_date(self.held, 40.0))
        } else {
            idle(of_date(self.lst - self.held, 40.0))
        };
    }

    fn track(&mut self) {
        if !self.follows_sky {
            self.held = self.lst - self.held;
            self.follows_sky = true;
        }
        self.report.tracking = ok(Tracking::On);
        self.report.ra_axis.motor = ok(Motor::Running);
        self.set_position();
    }

    fn halt(&mut self) {
        if self.follows_sky {
            self.held = self.lst - self.held;
            self.follows_sky = false;
        }
        self.report.tracking = idle(Tracking::Off);
        self.report.ra_axis.motor = ok(Motor::Stopped);
        self.set_position();
    }

    /// One driver poll a second later.
    fn poll(&mut self) {
        *self.clock.0.lock().unwrap() += POLL;
        self.lst += 1.0 / 3600.0;
        self.report.sidereal_time =
            ok(SiderealTime::new(Hours::new(self.lst.rem_euclid(24.0)).unwrap()).unwrap());
        self.set_position();
    }
}

impl MountStatus for Mount {
    fn report(&self) -> MountReport {
        self.with(|sim| sim.report.clone())
    }
}

impl MountControl for Mount {
    async fn connect(&self) -> Outcome {
        self.with(|sim| sim.received.push("connect"));
        Outcome::Done
    }

    async fn goto(&self, _target: OfDate) -> Outcome {
        self.with(|sim| sim.received.push("goto"));
        Outcome::Done
    }

    async fn set_tracking(&self, tracking: Tracking) -> Outcome {
        let hold = self.with(|sim| {
            sim.received.push(match tracking {
                Tracking::On => "tracking on",
                Tracking::Off => "tracking off",
            });
            if sim.obeys {
                match tracking {
                    Tracking::On => sim.track(),
                    Tracking::Off => sim.halt(),
                }
            }
            sim.hold.clone()
        });
        if let Some(hold) = hold {
            poll_fn(|_| {
                if hold.load(Ordering::SeqCst) {
                    Poll::Ready(())
                } else {
                    Poll::Pending
                }
            })
            .await;
        }
        self.with(|sim| sim.tracking_answer.clone())
    }

    async fn abort(&self) -> Outcome {
        self.with(|sim| sim.received.push("abort"));
        Outcome::Done
    }
}

/// What the journal was asked, and how it fails.
#[derive(Default)]
struct Written {
    intents: Vec<Intent>,
    outcomes: Vec<(StepId, StepResult, String)>,
    fail_intents: bool,
    /// The write of an intent never ends.
    stall_intents: bool,
    /// The write of an intent ends, successfully, once this is set.
    hold_intents: Option<Arc<AtomicBool>>,
    /// The write of an outcome ends once this is set.
    hold_outcomes: Option<Arc<AtomicBool>>,
}

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Written>>);

impl Log {
    fn with<T>(&self, work: impl FnOnce(&mut Written) -> T) -> T {
        work(&mut self.0.lock().unwrap())
    }

    fn steps(&self) -> Vec<Step> {
        self.with(|w| w.intents.iter().map(|i| i.step).collect())
    }

    fn results(&self) -> Vec<StepResult> {
        self.with(|w| w.outcomes.iter().map(|o| o.1).collect())
    }
}

impl IntentJournal for Log {
    fn step_intent(
        &self,
        intent: Intent,
    ) -> (
        StepId,
        impl Future<Output = Result<(), JournalError>> + Send,
    ) {
        let (id, fail, stall, hold) = self.with(|w| {
            let id = StepId(w.intents.len() as u64);
            w.intents.push(intent);
            (id, w.fail_intents, w.stall_intents, w.hold_intents.clone())
        });
        let written = async move {
            if stall {
                poll_fn(|_| Poll::<()>::Pending).await;
            }
            if let Some(hold) = hold {
                poll_fn(|_| {
                    if hold.load(Ordering::SeqCst) {
                        Poll::Ready(())
                    } else {
                        Poll::Pending
                    }
                })
                .await;
            }
            if fail {
                Err(JournalError("the disk is full".to_string()))
            } else {
                Ok(())
            }
        };
        (id, written)
    }

    fn step_outcome(
        &self,
        step: StepId,
        result: StepResult,
        reported: &str,
    ) -> impl Future<Output = Result<(), JournalError>> + Send {
        let hold = self.with(|w| {
            w.outcomes.push((step, result, reported.to_string()));
            w.hold_outcomes.clone()
        });
        async move {
            if let Some(hold) = hold {
                poll_fn(|_| {
                    if hold.load(Ordering::SeqCst) {
                        Poll::Ready(())
                    } else {
                        Poll::Pending
                    }
                })
                .await;
            }
            Ok(())
        }
    }
}

type Gate = MotionGate<Mount, Log, Mount, TestClock>;

struct Rig {
    mount: Mount,
    log: Log,
    gate: Gate,
}

impl Rig {
    /// Connected, stopped, and not yet confirmed: a core that has just started.
    fn new() -> Self {
        let clock = TestClock(Arc::new(Mutex::new(Instant::now())));
        let mount = Mount::new(clock.clone());
        let log = Log::default();
        let limits = Limits {
            status_timeout: STATUS_TIMEOUT,
            position_jump: Degrees::new(0.1).unwrap(),
        };
        let deadlines = Deadlines {
            tracking: TRACKING,
            stop: STOP,
        };
        let gate = MotionGate::new(
            mount.clone(),
            log.clone(),
            mount.clone(),
            clock,
            limits,
            deadlines,
        );
        Self { mount, log, gate }
    }

    fn set_sync(&self, points: u32, delta: f64) {
        self.mount.with(|sim| {
            sim.report.sync_points = idle(points);
            sim.report.sync_delta = idle(vec![NamedNumber {
                name: "STANDARDSYNC_RA".to_string(),
                value: delta,
            }]);
        });
    }

    fn poll(&self) {
        self.mount.with(Sim::poll);
        block_on(self.gate.refresh()).unwrap();
    }

    /// Three polls, which hold a full one, and the operator's confirmation.
    fn confirm(&self) {
        for _ in 0..3 {
            self.poll();
        }
        let prompt = self.gate.ask_state().unwrap();
        self.gate.confirm_state(prompt, None).unwrap();
    }

    fn known(tracking: bool) -> Self {
        let rig = Self::new();
        rig.mount.with(|sim| {
            if tracking {
                sim.track();
            } else {
                sim.halt();
            }
        });
        rig.confirm();
        let phase = if tracking {
            Phase::Tracking
        } else {
            Phase::Stopped
        };
        assert_eq!(rig.gate.state(), State::Known(phase));
        rig
    }

    fn unknown_cause(&self) -> Cause {
        match self.gate.state() {
            State::Unknown(cause) => cause,
            state => panic!("the mount is {state:?}"),
        }
    }
}

fn tracking(rig: &Rig, on: Tracking) -> Result<postvorta_motion::Executed, Refusal> {
    block_on(rig.gate.set_tracking(on, Some("c1")))
}

// Every command, allowed

#[test]
fn tracking_on_is_sent_once_after_its_intent_and_the_reports_end_it() {
    let rig = Rig::known(false);
    let executed = tracking(&rig, Tracking::On).unwrap();
    // The EQMod driver answers tracking on with Busy and never Ok.
    assert!(matches!(executed.outcome, Outcome::Unknown(_)));
    assert_eq!(rig.mount.received(), ["tracking on"]);
    assert_eq!(rig.log.steps(), [Step::TrackingOn]);
    assert_eq!(
        rig.log.with(|w| w.intents[0].command_id.clone()).as_deref(),
        Some("c1")
    );
    // The answer did not decide it; the reports do.
    assert!(rig.log.results().is_empty());
    rig.poll();
    assert_eq!(rig.gate.state(), State::Known(Phase::Tracking));
    assert_eq!(rig.log.results(), [StepResult::Done]);
}

#[test]
fn tracking_off_is_sent_once_and_the_reports_end_it() {
    let rig = Rig::known(true);
    let executed = tracking(&rig, Tracking::Off).unwrap();
    assert!(matches!(executed.outcome, Outcome::Unknown(_)));
    assert_eq!(rig.mount.received(), ["tracking off"]);
    assert_eq!(rig.log.steps(), [Step::TrackingOff]);
    rig.poll();
    rig.poll();
    assert_eq!(rig.gate.state(), State::Known(Phase::Stopped));
    assert_eq!(rig.log.results(), [StepResult::Done]);
}

#[test]
fn a_tracking_command_the_reports_do_not_show_ends_unknown_at_its_deadline() {
    let rig = Rig::known(false);
    rig.mount.with(|sim| sim.obeys = false);
    let _ = tracking(&rig, Tracking::On).unwrap();
    for _ in 0..3 {
        rig.poll();
    }
    assert_eq!(rig.gate.state(), State::Known(Phase::StartingTracking));
    assert!(rig.log.results().is_empty());
    for _ in 0..30 {
        rig.poll();
    }
    assert_eq!(
        rig.unknown_cause(),
        Cause::Command(Motion::TrackingOn, Ending::TimedOut)
    );
    assert_eq!(rig.log.results(), [StepResult::Unknown]);
}

#[test]
fn a_command_the_driver_fails_leaves_the_mount_unknown_and_is_recorded_failed() {
    let rig = Rig::known(false);
    rig.mount.with(|sim| {
        sim.obeys = false;
        sim.tracking_answer = Outcome::Failed("alert".to_string());
    });
    let executed = tracking(&rig, Tracking::On).unwrap();
    assert!(matches!(executed.outcome, Outcome::Failed(_)));
    assert_eq!(
        rig.unknown_cause(),
        Cause::Command(Motion::TrackingOn, Ending::Failed)
    );
    assert_eq!(rig.log.results(), [StepResult::Failed]);
}

#[test]
fn connect_while_unknown_sends_one_message_after_its_intent_and_stays_unknown() {
    let rig = Rig::new();
    let prompt = rig.gate.ask_connect().unwrap();
    let executed = block_on(rig.gate.connect(prompt, None)).unwrap();
    assert_eq!(executed.outcome, Outcome::Done);
    assert_eq!(rig.mount.received(), ["connect"]);
    assert_eq!(rig.log.steps(), [Step::Connect(DeviceRole::Mount)]);
    assert_eq!(rig.log.results(), [StepResult::Done]);
    // Only the operator's look at the reports makes it known.
    for _ in 0..4 {
        rig.poll();
    }
    assert_eq!(rig.unknown_cause(), Cause::Started);
}

#[test]
fn stop_is_sent_while_the_mount_is_known_and_the_reports_end_it() {
    let rig = Rig::known(true);
    let executed = block_on(rig.gate.stop(Some("c2")));
    assert_eq!(executed.outcome, Outcome::Done);
    assert_eq!(rig.mount.received(), ["abort"]);
    assert_eq!(rig.log.steps(), [Step::Stop]);
    assert_eq!(rig.log.results(), [StepResult::Done]);
    assert_eq!(rig.gate.state(), State::Known(Phase::Stopping));
}

// Every command, refused: the mount receives nothing

#[test]
fn an_unknown_mount_gets_no_tracking_command_and_no_intent() {
    let rig = Rig::new();
    for _ in 0..4 {
        rig.poll();
    }
    for on in [Tracking::On, Tracking::Off] {
        let refused = tracking(&rig, on).unwrap_err();
        assert_eq!(refused, Refusal::Mount(Refused::Unknown(Cause::Started)));
    }
    assert!(rig.mount.received().is_empty());
    assert!(rig.log.steps().is_empty());
}

#[test]
fn a_mount_that_became_unknown_gets_no_command() {
    let rig = Rig::known(true);
    rig.gate.connection_lost();
    assert!(tracking(&rig, Tracking::Off).is_err());
    assert!(tracking(&rig, Tracking::On).is_err());
    assert!(rig.mount.received().is_empty());
    assert!(rig.log.steps().is_empty());
}

#[test]
fn a_known_mount_is_not_connected() {
    let rig = Rig::known(false);
    assert_eq!(rig.gate.ask_connect().unwrap_err(), Refusal::NotUnknown);
    assert!(rig.mount.received().is_empty());
    assert!(rig.log.steps().is_empty());
}

#[test]
fn a_connect_confirmation_is_withdrawn_by_anything_that_happens_after_it() {
    let rig = Rig::new();
    let prompt = rig.gate.ask_connect().unwrap();
    // A stop, a loss and a confirmation of the state each withdraw it.
    let _ = block_on(rig.gate.stop(None));
    let refused = block_on(rig.gate.connect(prompt, None)).unwrap_err();
    assert_eq!(refused, Refusal::Withdrawn);

    let prompt = rig.gate.ask_connect().unwrap();
    rig.gate.connection_lost();
    let refused = block_on(rig.gate.connect(prompt, None)).unwrap_err();
    assert_eq!(refused, Refusal::Withdrawn);

    let prompt = rig.gate.ask_connect().unwrap();
    for _ in 0..3 {
        rig.poll();
    }
    let state = rig.gate.ask_state().unwrap();
    rig.gate.confirm_state(state, None).unwrap();
    let refused = block_on(rig.gate.connect(prompt, None)).unwrap_err();
    assert_eq!(refused, Refusal::Withdrawn);

    // Only the stop reached the mount, and none of the connects.
    assert_eq!(rig.mount.received(), ["abort"]);
    assert_eq!(rig.log.steps(), [Step::Stop]);
}

#[test]
fn a_command_while_another_is_in_progress_is_refused() {
    let rig = Rig::known(false);
    rig.mount.with(|sim| sim.obeys = false);
    let _ = tracking(&rig, Tracking::On).unwrap();
    let refused = tracking(&rig, Tracking::Off).unwrap_err();
    assert_eq!(
        refused,
        Refusal::Mount(Refused::InProgress(Phase::StartingTracking))
    );
    assert_eq!(rig.mount.received(), ["tracking on"]);
    assert_eq!(rig.log.steps(), [Step::TrackingOn]);
}

#[test]
fn a_command_while_another_waits_for_its_answer_is_refused_and_a_stop_is_not() {
    let rig = Rig::known(false);
    let release = Arc::new(AtomicBool::new(false));
    rig.mount.with(|sim| {
        sim.hold = Some(release.clone());
        sim.obeys = false;
    });
    let mut first = pin!(rig.gate.set_tracking(Tracking::On, None));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(first.as_mut().poll(&mut cx).is_pending());
    assert_eq!(rig.mount.received(), ["tracking on"]);

    assert_eq!(
        tracking(&rig, Tracking::Off).unwrap_err(),
        Refusal::Mount(Refused::InProgress(Phase::StartingTracking))
    );
    assert_eq!(rig.mount.received(), ["tracking on"]);

    // The stop goes through whatever the first is doing, and cuts it short.
    let stopped = block_on(rig.gate.stop(None));
    assert_eq!(stopped.outcome, Outcome::Done);
    assert_eq!(rig.mount.received(), ["tracking on", "abort"]);
    assert_eq!(
        rig.unknown_cause(),
        Cause::Command(Motion::TrackingOn, Ending::Aborted)
    );
    release.store(true, Ordering::SeqCst);
    assert!(first.as_mut().poll(&mut cx).is_ready());
    // The gate is free again once the first has ended.
    assert_eq!(rig.mount.received(), ["tracking on", "abort"]);
}

#[test]
fn a_command_while_another_waits_for_its_intent_is_refused_and_sends_nothing() {
    let rig = Rig::known(false);
    rig.log.with(|w| w.stall_intents = true);
    let mut first = Box::pin(rig.gate.set_tracking(Tracking::On, None));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(first.as_mut().poll(&mut cx).is_pending());
    assert_eq!(tracking(&rig, Tracking::Off).unwrap_err(), Refusal::Busy);
    assert!(rig.mount.received().is_empty());
    // A command that never sent frees the gate when it is dropped.
    drop(first);
    rig.log.with(|w| w.stall_intents = false);
    let _ = tracking(&rig, Tracking::On).unwrap();
    assert_eq!(rig.mount.received(), ["tracking on"]);
}

// The journal

#[test]
fn a_failed_intent_write_refuses_each_command_and_sends_nothing() {
    let rig = Rig::known(false);
    rig.log.with(|w| w.fail_intents = true);
    let refused = tracking(&rig, Tracking::On).unwrap_err();
    assert!(matches!(refused, Refusal::Journal(_)));
    assert_eq!(rig.gate.state(), State::Known(Phase::Stopped));
    assert!(rig.mount.received().is_empty());
    assert!(rig.log.results().is_empty());

    // The state was not touched, so once the journal works it is allowed.
    rig.log.with(|w| w.fail_intents = false);
    let _ = tracking(&rig, Tracking::On).unwrap();
    assert_eq!(rig.mount.received(), ["tracking on"]);

    let rig = Rig::new();
    let prompt = rig.gate.ask_connect().unwrap();
    rig.log.with(|w| w.fail_intents = true);
    let refused = block_on(rig.gate.connect(prompt, None)).unwrap_err();
    assert!(matches!(refused, Refusal::Journal(_)));
    assert!(rig.mount.received().is_empty());
}

#[test]
fn a_stop_is_sent_with_a_failing_journal_and_the_state_stays_unknown() {
    let rig = Rig::new();
    rig.log.with(|w| w.fail_intents = true);
    let executed = block_on(rig.gate.stop(None));
    assert_eq!(executed.outcome, Outcome::Done);
    assert!(executed.recorded.is_err());
    assert_eq!(rig.mount.received(), ["abort"]);
    assert_eq!(rig.unknown_cause(), Cause::Started);
    // No outcome is written for an intent that was not.
    assert!(rig.log.results().is_empty());
    for _ in 0..4 {
        rig.poll();
    }
    assert_eq!(rig.unknown_cause(), Cause::Started);
}

#[test]
fn a_stop_is_sent_while_the_journal_stalls_and_does_not_wait_for_it() {
    let rig = Rig::new();
    rig.log.with(|w| w.stall_intents = true);
    let executed = block_on(rig.gate.stop(None));
    assert_eq!(executed.outcome, Outcome::Done);
    assert!(executed.recorded.is_err());
    assert_eq!(rig.mount.received(), ["abort"]);
    assert_eq!(rig.unknown_cause(), Cause::Started);
}

#[test]
fn a_stop_leaves_an_unknown_mount_unknown_in_every_cause() {
    let rig = Rig::known(true);
    rig.gate.connection_lost();
    let _ = block_on(rig.gate.stop(None));
    assert_eq!(rig.unknown_cause(), Cause::ConnectionLost);
    // Not even once its reports are whole again.
    for _ in 0..4 {
        rig.poll();
    }
    assert_eq!(rig.unknown_cause(), Cause::ConnectionLost);
    assert!(tracking(&rig, Tracking::On).is_err());
    assert_eq!(rig.mount.received(), ["abort"]);
}

// Reports

#[test]
fn a_reconnect_with_the_properties_defined_again_does_not_make_the_mount_known() {
    let rig = Rig::known(true);
    // The link drops, the reports show it, and then everything is defined
    // again and reads as before.
    let whole = rig.mount.report();
    rig.mount.with(|sim| {
        sim.report.connection = Reading::Unknown(postvorta_model::Why::ConnectionLost);
    });
    block_on(rig.gate.refresh()).unwrap();
    rig.mount.with(|sim| sim.report = whole);
    for _ in 0..5 {
        rig.poll();
    }
    assert!(matches!(rig.gate.state(), State::Unknown(_)));
    assert!(tracking(&rig, Tracking::Off).is_err());
    assert!(rig.mount.received().is_empty());
}

#[test]
fn a_position_from_before_the_first_full_poll_is_not_the_mounts_position() {
    let rig = Rig::new();
    // The first sidereal time is in and the position still holds the driver's
    // start value, which reads as a stopped mount at 0 h, 0 degrees.
    block_on(rig.gate.refresh()).unwrap();
    assert!(matches!(
        rig.gate.ask_state(),
        Err(NotConfirmable::AwaitingPoll)
    ));
    rig.poll();
    assert!(matches!(
        rig.gate.ask_state(),
        Err(NotConfirmable::AwaitingPoll)
    ));
    assert!(tracking(&rig, Tracking::On).is_err());
    assert!(rig.mount.received().is_empty());
}

#[test]
fn a_state_confirmation_that_is_old_confirms_nothing() {
    let rig = Rig::new();
    rig.mount.with(Sim::halt);
    for _ in 0..3 {
        rig.poll();
    }
    let old = rig.gate.ask_state().unwrap();
    rig.mount.with(Sim::track);
    rig.poll();
    assert!(rig.gate.confirm_state(old, None).is_err());
    assert!(matches!(rig.gate.state(), State::Unknown(_)));
    assert!(tracking(&rig, Tracking::Off).is_err());
    assert!(rig.mount.received().is_empty());
}

#[test]
fn a_confirmation_put_by_another_gate_confirms_nothing() {
    // The same reports and the same counts, as after a restart.
    let before = Rig::new();
    let after = Rig::new();
    for _ in 0..3 {
        before.poll();
        after.poll();
    }
    let old_state = before.gate.ask_state().unwrap();
    let old_connect = before.gate.ask_connect().unwrap();
    assert!(after.gate.confirm_state(old_state, None).is_err());
    let refused = block_on(after.gate.connect(old_connect, None)).unwrap_err();
    assert_eq!(refused, Refusal::Withdrawn);
    assert!(after.mount.received().is_empty());
    assert!(after.log.steps().is_empty());
    assert!(matches!(after.gate.state(), State::Unknown(_)));
}

// Review round 1

#[test]
fn a_stop_while_a_tracking_intent_is_written_cancels_the_command() {
    let rig = Rig::known(false);
    let release = Arc::new(AtomicBool::new(false));
    rig.log.with(|w| w.hold_intents = Some(release.clone()));
    let mut first = Box::pin(rig.gate.set_tracking(Tracking::On, None));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(first.as_mut().poll(&mut cx).is_pending());
    let stopped = block_on(rig.gate.stop(None));
    assert_eq!(stopped.outcome, Outcome::Done);
    // The write of the tracking intent now succeeds.
    release.store(true, Ordering::SeqCst);
    let ended = match first.as_mut().poll(&mut cx) {
        Poll::Ready(done) => done,
        Poll::Pending => panic!("the command did not end"),
    };
    assert_eq!(ended.unwrap_err(), Refusal::Withdrawn);
    assert_eq!(rig.mount.received(), ["abort"]);
    // Its step is ended, as not sent, and not left dangling.
    assert!(rig.log.results().contains(&StepResult::Failed));
}

#[test]
fn a_stop_whose_intent_write_ends_after_the_abort_still_gets_its_outcome() {
    let rig = Rig::known(true);
    let release = Arc::new(AtomicBool::new(false));
    rig.log.with(|w| w.hold_intents = Some(release));
    let executed = block_on(rig.gate.stop(None));
    assert_eq!(executed.outcome, Outcome::Done);
    assert_eq!(rig.mount.received(), ["abort"]);
    // The intent is queued before the outcome, which does not wait for it.
    assert_eq!(rig.log.steps(), [Step::Stop]);
    assert_eq!(rig.log.results(), [StepResult::Done]);
}

#[test]
fn consecutive_tracking_commands_between_refreshes_each_get_their_own_outcome() {
    let rig = Rig::known(false);
    let on = tracking(&rig, Tracking::On).unwrap();
    // No poll and no refresh in between: the reports already show it.
    let off = tracking(&rig, Tracking::Off).unwrap();
    rig.poll();
    rig.poll();
    let ends: Vec<_> = rig
        .log
        .with(|w| w.outcomes.iter().map(|o| (o.0, o.1)).collect());
    assert!(
        ends.contains(&(on.step.unwrap(), StepResult::Done)),
        "{ends:?}"
    );
    assert!(
        ends.contains(&(off.step.unwrap(), StepResult::Done)),
        "{ends:?}"
    );
    assert_eq!(ends.len(), 2);
    assert_eq!(rig.mount.received(), ["tracking on", "tracking off"]);
}

fn ready_to_ask(rig: &Rig) {
    rig.mount.with(Sim::halt);
    for _ in 0..3 {
        rig.poll();
    }
}

#[test]
fn existing_sync_data_must_be_acknowledged_as_reported_before_the_mount_is_known() {
    for (points, delta) in [(2, 0.0), (0, 0.25), (3, -1.5)] {
        let rig = Rig::new();
        rig.set_sync(points, delta);
        ready_to_ask(&rig);
        let shown = SyncData {
            points,
            delta: vec![NamedNumber {
                name: "STANDARDSYNC_RA".to_string(),
                value: delta,
            }],
        };
        let prompt = rig.gate.ask_state().unwrap();
        assert_eq!(prompt.sync(), &shown);
        assert!(!prompt.sync().is_clear());

        // Not acknowledged, or acknowledged as other values: nothing is known
        // and nothing is sent.
        assert_eq!(
            rig.gate.confirm_state(prompt, None),
            Err(NotConfirmable::SyncDataNotAcknowledged)
        );
        let other = SyncData {
            points: points + 1,
            ..shown.clone()
        };
        let prompt = rig.gate.ask_state().unwrap();
        assert_eq!(
            rig.gate.confirm_state(prompt, Some(&other)),
            Err(NotConfirmable::SyncDataNotAcknowledged)
        );
        assert!(matches!(rig.gate.state(), State::Unknown(_)));
        assert!(tracking(&rig, Tracking::On).is_err());
        assert!(rig.mount.received().is_empty());

        let prompt = rig.gate.ask_state().unwrap();
        rig.gate.confirm_state(prompt, Some(&shown)).unwrap();
        assert_eq!(rig.gate.state(), State::Known(Phase::Stopped));
    }
}

#[test]
fn sync_data_that_changes_after_the_question_withdraws_it() {
    let rig = Rig::new();
    rig.set_sync(1, 0.0);
    ready_to_ask(&rig);
    let prompt = rig.gate.ask_state().unwrap();
    let shown = prompt.sync().clone();
    rig.set_sync(2, 0.0);
    assert_eq!(
        rig.gate.confirm_state(prompt, Some(&shown)),
        Err(NotConfirmable::Changed)
    );
    assert!(matches!(rig.gate.state(), State::Unknown(_)));
}

#[test]
fn clear_sync_data_needs_no_acknowledgment() {
    let rig = Rig::new();
    ready_to_ask(&rig);
    let prompt = rig.gate.ask_state().unwrap();
    assert!(prompt.sync().is_clear());
    rig.gate.confirm_state(prompt, None).unwrap();
}

// Review round 2

#[test]
fn a_tracking_end_seen_while_the_reply_is_held_is_kept_through_a_stop() {
    let rig = Rig::known(false);
    let release = Arc::new(AtomicBool::new(false));
    rig.mount.with(|sim| sim.hold = Some(release.clone()));
    let mut first = pin!(rig.gate.set_tracking(Tracking::On, None));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(first.as_mut().poll(&mut cx).is_pending());
    // The reports show tracking on while the reply is still pending.
    rig.poll();
    rig.poll();
    assert_eq!(rig.gate.state(), State::Known(Phase::Tracking));
    let _ = block_on(rig.gate.stop(None));
    release.store(true, Ordering::SeqCst);
    let executed = match first.as_mut().poll(&mut cx) {
        Poll::Ready(done) => done.unwrap(),
        Poll::Pending => panic!("the command did not end"),
    };
    block_on(rig.gate.refresh()).unwrap();
    let step = executed.step.unwrap();
    let ends: Vec<_> = rig.log.with(|w| {
        w.outcomes
            .iter()
            .filter(|o| o.0 == step)
            .map(|o| o.1)
            .collect()
    });
    assert_eq!(ends, [StepResult::Done]);
}

#[test]
fn a_connect_prompt_from_before_a_reported_loss_is_refused_after_reconnection() {
    let rig = Rig::new();
    for _ in 0..3 {
        rig.poll();
    }
    let prompt = rig.gate.ask_connect().unwrap();
    let whole = rig.mount.report();
    rig.mount.with(|sim| {
        sim.report.connection = Reading::Unknown(postvorta_model::Why::ConnectionLost);
    });
    block_on(rig.gate.refresh()).unwrap();
    rig.mount.with(|sim| sim.report = whole);
    block_on(rig.gate.refresh()).unwrap();
    let refused = block_on(rig.gate.connect(prompt, None)).unwrap_err();
    assert_eq!(refused, Refusal::Withdrawn);
    assert!(rig.mount.received().is_empty());
    assert!(rig.log.steps().is_empty());
}

// Review round 3

#[test]
fn a_step_refresh_has_taken_gets_one_outcome_even_if_the_adapter_then_fails() {
    let rig = Rig::known(false);
    // An earlier step whose end is latched, so a batch holds two.
    let first = tracking(&rig, Tracking::On).unwrap();
    let release = Arc::new(AtomicBool::new(false));
    let writes = Arc::new(AtomicBool::new(false));
    rig.mount.with(|sim| {
        sim.hold = Some(release.clone());
        sim.obeys = false;
        sim.tracking_answer = Outcome::Failed("alert".to_string());
    });
    let mut second = Box::pin(rig.gate.set_tracking(Tracking::Off, None));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(second.as_mut().poll(&mut cx).is_pending());
    rig.gate.connection_lost();
    rig.log.with(|w| w.hold_outcomes = Some(writes.clone()));
    // Refresh takes both ends, and its first write stalls.
    let mut refresh = Box::pin(rig.gate.refresh());
    assert!(refresh.as_mut().poll(&mut cx).is_pending());
    // The adapter now answers Failed.
    release.store(true, Ordering::SeqCst);
    let executed = match second.as_mut().poll(&mut cx) {
        Poll::Ready(done) => done.unwrap(),
        Poll::Pending => panic!("the command did not end"),
    };
    writes.store(true, Ordering::SeqCst);
    assert!(refresh.as_mut().poll(&mut cx).is_ready());
    let step = executed.step.unwrap();
    let ends: Vec<_> = rig.log.with(|w| {
        w.outcomes
            .iter()
            .filter(|o| o.0 == step)
            .map(|o| o.1)
            .collect()
    });
    assert_eq!(ends.len(), 1, "{ends:?}");
    let earlier = rig.log.with(|w| {
        w.outcomes
            .iter()
            .filter(|o| o.0 == first.step.unwrap())
            .count()
    });
    assert_eq!(earlier, 1);
}

// Issue 210

fn ends_of(rig: &Rig, step: StepId) -> Vec<(StepResult, String)> {
    rig.log.with(|w| {
        w.outcomes
            .iter()
            .filter(|o| o.0 == step)
            .map(|o| (o.1, o.2.clone()))
            .collect()
    })
}

#[test]
fn a_stop_ends_a_tracking_on_the_reports_had_not_shown() {
    let rig = Rig::known(false);
    rig.mount.with(|sim| sim.obeys = false);
    let on = tracking(&rig, Tracking::On).unwrap().step.unwrap();
    assert!(rig.log.results().is_empty());
    let stop = block_on(rig.gate.stop(None)).step.unwrap();
    rig.poll();
    rig.poll();
    let ends = ends_of(&rig, on);
    assert_eq!(ends.len(), 1, "{ends:?}");
    assert_eq!(ends[0].0, StepResult::Unknown);
    assert!(ends[0].1.contains("interrupted by Stop"));
    assert_eq!(ends_of(&rig, stop).len(), 1);
    // Queued behind the Stop's own outcome.
    let order: Vec<StepId> = rig.log.with(|w| w.outcomes.iter().map(|o| o.0).collect());
    assert_eq!(order, [stop, on]);
    // A later tracking on ends only itself.
    rig.mount.with(|sim| sim.obeys = true);
    rig.confirm();
    let again = tracking(&rig, Tracking::On).unwrap().step.unwrap();
    rig.poll();
    assert_eq!(ends_of(&rig, on).len(), 1);
    assert_eq!(ends_of(&rig, again).len(), 1);
}

#[test]
fn a_stop_ends_a_tracking_off_and_the_reports_then_showing_stopped_add_nothing() {
    let rig = Rig::known(true);
    rig.mount.with(|sim| sim.obeys = false);
    let off = tracking(&rig, Tracking::Off).unwrap().step.unwrap();
    let _ = block_on(rig.gate.stop(None));
    rig.mount.with(Sim::halt);
    rig.poll();
    rig.poll();
    let ends = ends_of(&rig, off);
    assert_eq!(ends.len(), 1, "{ends:?}");
    assert_eq!(ends[0].0, StepResult::Unknown);
    assert!(ends[0].1.contains("interrupted by Stop"));
}

#[test]
fn a_stop_with_a_pending_reply_leaves_one_outcome_when_the_reply_fails() {
    let rig = Rig::known(false);
    let release = Arc::new(AtomicBool::new(false));
    rig.mount.with(|sim| {
        sim.hold = Some(release.clone());
        sim.obeys = false;
        sim.tracking_answer = Outcome::Failed("alert".to_string());
    });
    let mut first = pin!(rig.gate.set_tracking(Tracking::On, None));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(first.as_mut().poll(&mut cx).is_pending());
    let _ = block_on(rig.gate.stop(None));
    release.store(true, Ordering::SeqCst);
    let executed = match first.as_mut().poll(&mut cx) {
        Poll::Ready(done) => done.unwrap(),
        Poll::Pending => panic!("the command did not end"),
    };
    assert_eq!(ends_of(&rig, executed.step.unwrap()).len(), 1);
}
