//! The motion gate (ADR 0029): what it sends to the mount, and what it
//! refuses. The mount, the journal and the reports are made here: nothing in
//! these tests shows how a real mount or driver behaves.

use std::future::{Future, poll_fn};
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use postvorta_model::{
    Axis, Calibration, Degrees, DeviceRole, FrameSize, GuiderControl, GuiderEvent, GuiderReport,
    GuiderState, GuiderStatus, Hours, IdleOrOk, Intent, IntentJournal, JournalError, Link, Motor,
    MountControl, MountReport, MountStatus, NamedNumber, NoPulse, OfDate, OnCoordSet, Outcome,
    Park, PierSide, Reading, RecalibrationOffer, Settle, Shown, SiderealTime, Step, StepId,
    StepResult, TargetPierSide, Tracking, Why,
};
use postvorta_motion::{
    Alert, Cause, Clock, Deadlines, Ending, GotoRefusal, Guided, GuiderRefusal, Limits, Miss,
    Motion, MotionGate, NoRoom, NotConfirmable, Phase, Plan, Proposal, Refusal, Refused,
    SecondSide, State, SyncData, TrackingOff, Unlimited,
};

const STATUS_TIMEOUT: Duration = Duration::from_secs(5);
const TRACKING: Duration = Duration::from_secs(30);
const STOP: Duration = Duration::from_secs(10);
const GOTO: Duration = Duration::from_secs(120);
const POLL: Duration = Duration::from_secs(1);
/// The margin before the meridian, in hours.
const MARGIN_HOURS: f64 = 0.1;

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
    /// The declination the position holds.
    dec: f64,
    /// What the driver answers a go-to.
    goto_answer: Outcome,
    /// The targets of the go-tos the mount received.
    targets: Vec<OfDate>,
    /// The driver rejects a go-to and aborts: tracking is off at once.
    rejects: bool,
    /// The position reads Alert between the two messages of a go-to.
    alert_between: bool,
    /// Run while the coordinates are being queued, before they count.
    queue_hook: Option<Arc<dyn Fn() + Send + Sync>>,
    /// The sidereal time is this between the two messages of a go-to.
    lst_between: Option<f64>,
    /// How many times the coordinates were sent.
    coordinates: usize,
    /// Run between the two messages of a go-to, before the check that
    /// precedes the coordinates.
    between_hook: Option<Arc<dyn Fn() + Send + Sync>>,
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
            guide_ns: idle(NoPulse),
            guide_we: idle(NoPulse),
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
            dec: 40.0,
            goto_answer: Outcome::Done,
            targets: Vec::new(),
            rejects: false,
            alert_between: false,
            queue_hook: None,
            lst_between: None,
            coordinates: 0,
            between_hook: None,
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
            ok(of_date(self.held, self.dec))
        } else {
            idle(of_date(self.lst - self.held, self.dec))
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

    /// As during a slew: the position busy, the axes running, tracking off.
    fn slew(&mut self) {
        self.halt();
        self.report.position = Reading::Busy(postvorta_model::Shown::nothing());
        self.report.ra_axis.motor = ok(Motor::Running);
        self.report.dec_axis.motor = ok(Motor::Running);
    }

    /// The mount tracks at the position, on the side.
    fn arrive(&mut self, ra: f64, dec: f64, side: PierSide) {
        self.follows_sky = false;
        self.held = self.lst - ra;
        self.dec = dec;
        self.report.dec_axis.motor = ok(Motor::Stopped);
        self.report.pier_side = ok(side);
        self.track();
    }

    /// One driver poll a second later.
    fn poll(&mut self) {
        *self.clock.0.lock().unwrap() += POLL;
        self.lst += 1.0 / 3600.0;
        self.report.sidereal_time =
            ok(SiderealTime::new(Hours::new(self.lst.rem_euclid(24.0)).unwrap()).unwrap());
        // A busy or alerting position stays as it is.
        if let Reading::Settled(_) = self.report.position {
            self.set_position();
        }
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

    async fn goto(
        &self,
        target: OfDate,
        authorize: &(dyn Fn(&mut dyn FnMut()) -> bool + Send + Sync),
    ) -> Outcome {
        let _ = self.with(|sim| {
            sim.received.push("goto");
            sim.targets.push(target);
            if sim.alert_between {
                // The position goes to Alert while the first message is
                // answered.
                sim.report.position = Reading::Alert(Shown::nothing());
            }
            if let Some(lst) = sim.lst_between {
                // The sidereal time runs on while the first message waits.
                sim.lst = lst;
                sim.report.sidereal_time = ok(SiderealTime::new(Hours::new(lst).unwrap()).unwrap());
            }
            sim.goto_answer.clone()
        });
        if let Some(hook) = self.with(|sim| sim.between_hook.clone()) {
            hook();
        }
        let hook = self.with(|sim| sim.queue_hook.clone());
        let queue = &mut || {
            if let Some(hook) = &hook {
                hook();
            }
            self.with(|sim| sim.coordinates += 1);
        };
        if !authorize(queue) {
            return Outcome::Refused("cancelled".to_string());
        }
        self.with(|sim| {
            if sim.rejects {
                sim.halt();
            }
            sim.goto_answer.clone()
        })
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
            arrival: Degrees::new(0.05).unwrap(),
            meridian_margin: Hours::new(MARGIN_HOURS).unwrap(),
        };
        let deadlines = Deadlines {
            tracking: TRACKING,
            stop: STOP,
            goto: GOTO,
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

    /// A second of the clock with the reports as they are.
    fn poll_clock_only(&self) {
        *self.mount.with(|sim| sim.clock.0.clone()).lock().unwrap() += POLL;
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

/// A loss that is over before the next report shows in the count alone, with
/// the connection reading as before.
#[test]
fn a_change_of_the_loss_count_alone_withdraws_a_connect_prompt() {
    for lost in [false, true] {
        let rig = Rig::new();
        for _ in 0..3 {
            rig.poll();
        }
        let prompt = rig.gate.ask_connect().unwrap();
        if lost {
            rig.mount.with(|sim| sim.report.connection_losses += 1);
        }
        rig.poll();
        let answer = block_on(rig.gate.connect(prompt, None));
        if lost {
            assert_eq!(answer.unwrap_err(), Refusal::Withdrawn);
            assert!(rig.mount.received().is_empty());
            assert!(rig.log.steps().is_empty());
        } else {
            assert_eq!(answer.unwrap().outcome, Outcome::Done);
            assert_eq!(rig.mount.received(), ["connect"]);
        }
    }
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

/// ADR 0092: a gate told of a Stop that another gate sends.
#[test]
fn a_stop_sent_elsewhere_sends_nothing_and_the_reports_end_it() {
    let rig = Rig::known(true);
    rig.gate.note_stop_sent_elsewhere();
    assert_eq!(rig.gate.state(), State::Known(Phase::Stopping));
    // What the other gate's abort does.
    rig.mount.with(Sim::halt);
    rig.poll();
    rig.poll();
    assert_eq!(rig.gate.state(), State::Known(Phase::Stopped));
    assert!(rig.mount.received().is_empty());
    assert!(rig.log.steps().is_empty());
}

#[test]
fn a_stop_sent_elsewhere_that_does_not_stop_the_mount_leaves_it_unknown() {
    let rig = Rig::known(true);
    rig.gate.note_stop_sent_elsewhere();
    let until = rig.gate.now() + STOP;
    while rig.gate.now() <= until {
        rig.poll();
    }
    assert!(matches!(rig.gate.state(), State::Unknown(_)));
    assert!(matches!(
        tracking(&rig, Tracking::Off),
        Err(Refusal::Mount(Refused::Unknown(_)))
    ));
    assert!(rig.mount.received().is_empty());
}

#[test]
fn a_stop_sent_elsewhere_leaves_an_unknown_mount_unknown() {
    let rig = Rig::new();
    let before = rig.unknown_cause();
    rig.gate.note_stop_sent_elsewhere();
    assert_eq!(rig.unknown_cause(), before);
    assert!(rig.mount.received().is_empty());
}

#[test]
fn a_stop_sent_elsewhere_withdraws_a_tracking_command_not_yet_sent() {
    let rig = Rig::known(false);
    let release = Arc::new(AtomicBool::new(false));
    rig.log.with(|w| w.hold_intents = Some(release.clone()));
    let mut first = Box::pin(rig.gate.set_tracking(Tracking::On, None));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(first.as_mut().poll(&mut cx).is_pending());
    rig.gate.note_stop_sent_elsewhere();
    release.store(true, Ordering::SeqCst);
    let ended = match first.as_mut().poll(&mut cx) {
        Poll::Ready(done) => done,
        Poll::Pending => panic!("the command did not end"),
    };
    assert_eq!(ended.unwrap_err(), Refusal::Withdrawn);
    assert!(rig.mount.received().is_empty());
}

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

// Go-to

/// The mount tracking at `(ra, dec)` on `side`, confirmed by the operator.
/// The sidereal time is 5 h.
fn tracking_at(ra: f64, dec: f64, side: PierSide) -> Rig {
    let rig = Rig::new();
    rig.mount.with(|sim| sim.arrive(ra, dec, side));
    rig.confirm();
    assert_eq!(rig.gate.state(), State::Known(Phase::Tracking));
    rig
}

fn go_to(rig: &Rig, ra: f64, dec: f64, approved: Option<PierSide>) -> Result<Executed, Refusal> {
    block_on(rig.gate.goto(of_date(ra, dec), approved, Some("c2")))
}

use postvorta_motion::Executed;

/// Nothing was sent and nothing was written.
fn nothing_happened(rig: &Rig) {
    assert!(
        rig.mount.received().is_empty(),
        "{:?}",
        rig.mount.received()
    );
    assert!(rig.log.steps().is_empty());
    assert!(rig.log.results().is_empty());
}

/// A go-to as the driver does it: slewing, then tracking at the target.
fn slew_and_arrive(rig: &Rig, ra: f64, dec: f64, side: PierSide) {
    rig.mount.with(Sim::slew);
    rig.poll();
    rig.mount.with(|sim| sim.arrive(ra, dec, side));
    rig.poll();
}

#[test]
fn a_go_to_is_sent_after_its_intent_and_the_reports_end_it_at_the_target() {
    // The target is east of the meridian (5 h of sidereal time): west side.
    let rig = tracking_at(4.0, 40.0, PierSide::West);
    let executed = go_to(&rig, 6.0, 20.0, None).unwrap();
    assert_eq!(executed.outcome, Outcome::Done);
    assert_eq!(rig.mount.received(), ["goto"]);
    assert_eq!(
        rig.mount.with(|sim| sim.targets.clone()),
        [of_date(6.0, 20.0)]
    );
    assert_eq!(
        rig.log.steps(),
        [Step::Goto {
            target: of_date(6.0, 20.0)
        }]
    );
    assert_eq!(
        rig.log.with(|w| w.intents[0].command_id.clone()).as_deref(),
        Some("c2")
    );
    // The driver's answer is not the end.
    assert!(rig.log.results().is_empty());
    assert_eq!(rig.gate.state(), State::Known(Phase::Goto));
    slew_and_arrive(&rig, 6.0, 20.0, PierSide::West);
    assert_eq!(rig.gate.state(), State::Known(Phase::Tracking));
    assert_eq!(rig.log.results(), [StepResult::Done]);
}

#[test]
fn a_go_to_from_a_stopped_mount_is_sent_too() {
    let rig = Rig::known(false);
    let executed = go_to(&rig, 6.0, 20.0, None).unwrap();
    assert_eq!(executed.outcome, Outcome::Done);
    assert_eq!(rig.mount.received(), ["goto"]);
    slew_and_arrive(&rig, 6.0, 20.0, PierSide::West);
    assert_eq!(rig.gate.state(), State::Known(Phase::Tracking));
}

#[test]
fn an_unknown_mount_is_sent_no_go_to_and_nothing_is_written() {
    let rig = Rig::new();
    let refused = go_to(&rig, 6.0, 20.0, None).unwrap_err();
    assert!(
        matches!(refused, Refusal::Mount(Refused::Unknown(Cause::Started))),
        "{refused:?}"
    );
    nothing_happened(&rig);
    // Also when the operator approves any side.
    let refused = go_to(&rig, 3.0, 20.0, Some(PierSide::East)).unwrap_err();
    assert!(matches!(refused, Refusal::Mount(_)), "{refused:?}");
    nothing_happened(&rig);
}

#[test]
fn a_go_to_while_another_command_is_in_progress_is_refused() {
    let rig = tracking_at(4.0, 40.0, PierSide::West);
    let _ = go_to(&rig, 6.0, 20.0, None).unwrap();
    let refused = go_to(&rig, 7.0, 20.0, None).unwrap_err();
    assert_eq!(refused, Refusal::Mount(Refused::InProgress(Phase::Goto)));
    assert_eq!(rig.mount.received(), ["goto"]);
}

#[test]
fn a_parked_mount_is_sent_no_go_to() {
    let rig = tracking_at(4.0, 40.0, PierSide::West);
    rig.mount.with(|sim| sim.report.park = ok(Park::Parked));
    // A parked mount that tracks is a contradiction: the state is unknown, or
    // the go-to is refused as parked; either way nothing is sent.
    let refused = go_to(&rig, 6.0, 20.0, None).unwrap_err();
    assert!(matches!(refused, Refusal::Mount(_)), "{refused:?}");
    nothing_happened(&rig);
    // A stopped, parked mount, which the operator confirmed after parking it.
    let rig = Rig::new();
    rig.mount.with(|sim| {
        sim.halt();
        sim.report.park = ok(Park::Parked);
    });
    rig.confirm();
    assert_eq!(rig.gate.state(), State::Known(Phase::Stopped));
    let refused = go_to(&rig, 6.0, 20.0, None).unwrap_err();
    assert_eq!(refused, Refusal::Goto(GotoRefusal::Parked));
    nothing_happened(&rig);
    assert_eq!(rig.gate.state(), State::Known(Phase::Stopped));
}

#[test]
fn a_target_pier_side_other_than_auto_is_sent_no_go_to() {
    for forced in [TargetPierSide::West, TargetPierSide::East] {
        let rig = tracking_at(4.0, 40.0, PierSide::West);
        rig.mount
            .with(|sim| sim.report.target_pier_side = idle(forced));
        let refused = go_to(&rig, 6.0, 20.0, None).unwrap_err();
        assert_eq!(refused, Refusal::Goto(GotoRefusal::TargetPierSide(forced)));
        nothing_happened(&rig);
        // The mount stays known: the setting alone does not make it unknown.
        assert_eq!(rig.gate.state(), State::Known(Phase::Tracking));
        // Nor does the operator's approval of a side change it.
        let refused = go_to(&rig, 3.0, 20.0, Some(PierSide::East)).unwrap_err();
        assert_eq!(refused, Refusal::Goto(GotoRefusal::TargetPierSide(forced)));
        nothing_happened(&rig);
    }
}

#[test]
fn the_pier_side_is_predicted_before_the_go_to() {
    let rig = tracking_at(4.0, 40.0, PierSide::West);
    // West of the meridian (target RA 3 h, sidereal time 5 h): east side.
    let prediction = rig.gate.predict(of_date(3.0, 20.0)).unwrap();
    assert_eq!(prediction.now, PierSide::West);
    assert_eq!(prediction.expected, Some(PierSide::East));
    assert!(prediction.changes_side());
    assert!((prediction.hour_angle.hours().get() - 2.0).abs() < 1e-3);
    let prediction = rig.gate.predict(of_date(6.0, 20.0)).unwrap();
    assert_eq!(prediction.expected, Some(PierSide::West));
    assert!(!prediction.changes_side());
    nothing_happened(&rig);
    // An unknown mount has no prediction.
    let rig = Rig::new();
    assert!(matches!(
        rig.gate.predict(of_date(6.0, 20.0)),
        Err(Refusal::Mount(_))
    ));
}

#[test]
fn a_side_change_needs_the_operators_approval_of_that_side() {
    let rig = tracking_at(4.0, 40.0, PierSide::West);
    let wanted = Refusal::Goto(GotoRefusal::SideChange {
        now: PierSide::West,
        expected: PierSide::East,
    });
    assert_eq!(go_to(&rig, 3.0, 20.0, None).unwrap_err(), wanted);
    // An approval for the side the mount is on is not one for the other.
    assert_eq!(
        go_to(&rig, 3.0, 20.0, Some(PierSide::West)).unwrap_err(),
        wanted
    );
    nothing_happened(&rig);
    let _ = go_to(&rig, 3.0, 20.0, Some(PierSide::East)).unwrap();
    assert_eq!(rig.mount.received(), ["goto"]);
    slew_and_arrive(&rig, 3.0, 20.0, PierSide::East);
    assert_eq!(rig.gate.state(), State::Known(Phase::Tracking));
    assert_eq!(rig.log.results(), [StepResult::Done]);
}

#[test]
fn a_go_to_that_ends_on_the_side_that_was_not_predicted_is_unknown_when_seen() {
    let rig = tracking_at(4.0, 40.0, PierSide::West);
    let _ = go_to(&rig, 6.0, 20.0, None).unwrap();
    rig.mount.with(Sim::slew);
    rig.poll();
    // Still slewing: nothing is decided yet.
    assert_eq!(rig.gate.state(), State::Known(Phase::Goto));
    rig.mount.with(|sim| sim.arrive(6.0, 20.0, PierSide::East));
    rig.poll();
    // Not at the deadline: at once.
    assert_eq!(rig.unknown_cause(), Cause::WrongArrival(Miss::Side));
    assert_eq!(rig.log.results(), [StepResult::Unknown]);
    // Nothing is sent or retried.
    rig.poll();
    assert_eq!(rig.mount.received(), ["goto"]);
    assert_eq!(rig.mount.with(|sim| sim.coordinates), 1);
}

#[test]
fn a_go_to_that_ends_tracking_away_from_its_target_is_unknown_when_seen() {
    let rig = tracking_at(4.0, 40.0, PierSide::West);
    let _ = go_to(&rig, 6.0, 20.0, None).unwrap();
    slew_and_arrive(&rig, 7.0, 20.0, PierSide::West);
    assert_eq!(rig.unknown_cause(), Cause::WrongArrival(Miss::Position));
    assert_eq!(rig.log.results(), [StepResult::Unknown]);
    rig.poll();
    assert_eq!(rig.mount.received(), ["goto"]);
    assert_eq!(rig.mount.with(|sim| sim.coordinates), 1);
}

#[test]
fn a_target_inside_the_margin_has_no_predicted_side_on_either_side_of_the_meridian() {
    // Sidereal time 5 h, margin 0.1 h: 5.05 h is 0.05 h before the meridian,
    // 4.95 h is 0.05 h past it, and 5.0 h is on it.
    for from in [PierSide::West, PierSide::East] {
        for ra in [5.05, 5.0, 4.95] {
            // The mount points elsewhere, so this is a new target.
            let rig = tracking_at(8.0, 40.0, from);
            let prediction = rig.gate.predict(of_date(ra, 20.0)).unwrap();
            assert_eq!(prediction.expected, None, "{from:?} {ra}");
            assert!(prediction.side_uncertain());
            assert_eq!(prediction.now, from);
            let refused = go_to(&rig, ra, 20.0, None).unwrap_err();
            assert!(
                matches!(refused, Refusal::Goto(GotoRefusal::SideUncertain { .. })),
                "{from:?} {ra}: {refused:?}"
            );
            nothing_happened(&rig);
            assert_eq!(rig.gate.state(), State::Known(Phase::Tracking));
        }
    }
    // Just outside the margin the side is predicted again.
    let rig = tracking_at(8.0, 40.0, PierSide::West);
    let p = rig.gate.predict(of_date(5.2, 20.0)).unwrap();
    assert_eq!(p.expected, Some(PierSide::West));
    let p = rig.gate.predict(of_date(4.8, 20.0)).unwrap();
    assert_eq!(p.expected, Some(PierSide::East));
}

#[test]
fn an_approved_side_for_a_target_inside_the_margin_is_what_the_reports_are_checked_against() {
    for from in [PierSide::West, PierSide::East] {
        for ra in [5.05, 4.95] {
            for approved in [PierSide::West, PierSide::East] {
                // The reports show the approved side: an arrival.
                let rig = tracking_at(8.0, 40.0, from);
                let _ = go_to(&rig, ra, 20.0, Some(approved)).unwrap();
                assert_eq!(rig.mount.received(), ["goto"]);
                slew_and_arrive(&rig, ra, 20.0, approved);
                assert_eq!(rig.gate.state(), State::Known(Phase::Tracking));
                assert_eq!(rig.log.results(), [StepResult::Done]);
                // The reports show the other side: unknown at once.
                let other = match approved {
                    PierSide::West => PierSide::East,
                    _ => PierSide::West,
                };
                let rig = tracking_at(8.0, 40.0, from);
                let _ = go_to(&rig, ra, 20.0, Some(approved)).unwrap();
                slew_and_arrive(&rig, ra, 20.0, other);
                assert_eq!(
                    rig.unknown_cause(),
                    Cause::WrongArrival(Miss::Side),
                    "{from:?} {ra} {approved:?}"
                );
                assert_eq!(rig.log.results(), [StepResult::Unknown]);
                assert_eq!(rig.mount.received(), ["goto"]);
            }
        }
    }
}

#[test]
fn an_unknown_mount_is_sent_no_go_to_to_a_target_inside_the_margin() {
    let rig = Rig::new();
    let refused = go_to(&rig, 5.05, 20.0, Some(PierSide::West)).unwrap_err();
    assert!(matches!(refused, Refusal::Mount(Refused::Unknown(_))));
    nothing_happened(&rig);
}

#[test]
fn from_the_west_side_a_go_to_to_where_the_mount_points_is_refused_near_the_meridian() {
    // Sidereal time 5 h, margin 0.1 h. At 5.05 h the target is 0.05 h before
    // the meridian, inside the margin; at 4.0 h it is past it.
    for ra in [5.05, 5.0, 4.0] {
        let rig = tracking_at(ra, 40.0, PierSide::West);
        let refused = go_to(&rig, ra, 40.0, None).unwrap_err();
        assert!(
            matches!(refused, Refusal::Goto(GotoRefusal::WouldFlip { .. })),
            "{ra}: {refused:?}"
        );
        // The operator's approval of the east side does not allow a flip.
        let refused = go_to(&rig, ra, 40.0, Some(PierSide::East)).unwrap_err();
        assert!(
            matches!(refused, Refusal::Goto(GotoRefusal::WouldFlip { .. })),
            "{ra}: {refused:?}"
        );
        nothing_happened(&rig);
        assert_eq!(rig.gate.state(), State::Known(Phase::Tracking));
    }
}

#[test]
fn outside_the_margin_the_same_target_is_sent_and_so_is_a_new_one_near_the_meridian() {
    // 0.2 h before the meridian: outside the 0.1 h margin.
    let rig = tracking_at(5.2, 40.0, PierSide::West);
    let _ = go_to(&rig, 5.2, 40.0, None).unwrap();
    assert_eq!(rig.mount.received(), ["goto"]);
    // A new target, where the mount does not point, is not the flip.
    let rig = tracking_at(6.0, 40.0, PierSide::West);
    let _ = go_to(&rig, 5.5, 40.0, None).unwrap();
    assert_eq!(rig.mount.received(), ["goto"]);
    // From the east side the guard of the west side does not apply.
    let rig = tracking_at(4.0, 40.0, PierSide::East);
    let _ = go_to(&rig, 4.0, 40.0, None).unwrap();
    assert_eq!(rig.mount.received(), ["goto"]);
}

#[test]
fn a_failed_refused_or_unanswered_go_to_makes_the_mount_unknown_and_is_not_repeated() {
    let answers = [
        (
            Outcome::Failed("alert".into()),
            Ending::Failed,
            StepResult::Failed,
        ),
        (
            Outcome::Refused("no".into()),
            Ending::Failed,
            StepResult::Failed,
        ),
        (
            Outcome::Unknown("silent".into()),
            Ending::NoReply,
            StepResult::Unknown,
        ),
    ];
    for (answer, ending, result) in answers {
        let rig = tracking_at(4.0, 40.0, PierSide::West);
        rig.mount.with(|sim| sim.goto_answer = answer.clone());
        let executed = go_to(&rig, 6.0, 20.0, None).unwrap();
        assert_eq!(executed.outcome, answer);
        assert_eq!(
            rig.unknown_cause(),
            Cause::Command(
                Motion::Goto {
                    side: PierSide::West
                },
                ending
            )
        );
        assert_eq!(rig.log.results(), [result]);
        // No retry, and no command while it is unknown.
        rig.poll();
        let refused = go_to(&rig, 6.0, 20.0, None).unwrap_err();
        assert!(matches!(refused, Refusal::Mount(Refused::Unknown(_))));
        assert_eq!(rig.mount.received(), ["goto"]);
        assert_eq!(rig.log.results(), [result]);
    }
}

#[test]
fn a_go_to_that_does_not_end_by_its_deadline_makes_the_mount_unknown() {
    let rig = tracking_at(4.0, 40.0, PierSide::West);
    let _ = go_to(&rig, 6.0, 20.0, None).unwrap();
    rig.mount.with(Sim::slew);
    rig.poll();
    assert_eq!(rig.gate.state(), State::Known(Phase::Goto));
    rig.mount.with(|sim| *sim.clock.0.lock().unwrap() += GOTO);
    rig.poll();
    assert_eq!(
        rig.unknown_cause(),
        Cause::Command(
            Motion::Goto {
                side: PierSide::West
            },
            Ending::TimedOut
        )
    );
    assert_eq!(rig.log.results(), [StepResult::Unknown]);
    assert_eq!(rig.mount.received(), ["goto"]);
}

#[test]
fn an_alert_during_a_go_to_makes_the_mount_unknown() {
    let rig = tracking_at(4.0, 40.0, PierSide::West);
    let _ = go_to(&rig, 6.0, 20.0, None).unwrap();
    rig.mount.with(Sim::slew);
    rig.poll();
    rig.mount
        .with(|sim| sim.report.position = Reading::Alert(Shown::nothing()));
    rig.poll();
    assert_eq!(
        rig.unknown_cause(),
        Cause::Alert(postvorta_motion::Item::Position)
    );
    assert_eq!(rig.log.results(), [StepResult::Unknown]);
}

#[test]
fn a_go_to_that_the_driver_rejects_and_stops_tracking_for_is_unknown_not_tracking() {
    // As the driver does for a target beyond its RA limit: it answers with an
    // Alert, and has aborted, so tracking is off and nothing moves.
    let rig = tracking_at(4.0, 40.0, PierSide::West);
    rig.mount.with(|sim| {
        sim.goto_answer = Outcome::Failed("alert".into());
        sim.rejects = true;
    });
    let _ = go_to(&rig, 6.0, 20.0, None).unwrap();
    // Unknown at once, from the answer, and not waiting for a deadline.
    assert_eq!(
        rig.unknown_cause(),
        Cause::Command(
            Motion::Goto {
                side: PierSide::West
            },
            Ending::Failed
        )
    );
    rig.poll();
    assert!(matches!(rig.gate.state(), State::Unknown(_)));
    assert!(!rig.mount.with(|sim| sim.follows_sky));
    assert_eq!(rig.log.results(), [StepResult::Failed]);
}

#[test]
fn a_stop_during_a_go_to_leaves_it_unknown_and_recorded() {
    let rig = tracking_at(4.0, 40.0, PierSide::West);
    let _ = go_to(&rig, 6.0, 20.0, None).unwrap();
    let _stopped = block_on(rig.gate.stop(Some("c3")));
    rig.poll();
    assert_eq!(
        rig.unknown_cause(),
        Cause::Command(
            Motion::Goto {
                side: PierSide::West
            },
            Ending::Aborted
        )
    );
    assert!(rig.log.results().contains(&StepResult::Unknown));
    assert_eq!(rig.mount.received(), ["goto", "abort"]);
}

#[test]
fn a_go_to_whose_intent_cannot_be_written_is_not_sent() {
    let rig = tracking_at(4.0, 40.0, PierSide::West);
    rig.log.with(|w| w.fail_intents = true);
    let refused = go_to(&rig, 6.0, 20.0, None).unwrap_err();
    assert!(matches!(refused, Refusal::Journal(_)), "{refused:?}");
    assert!(rig.mount.received().is_empty());
    assert_eq!(rig.gate.state(), State::Known(Phase::Tracking));
}

#[test]
fn a_go_to_is_withdrawn_when_something_happens_while_its_intent_is_written() {
    let rig = tracking_at(4.0, 40.0, PierSide::West);
    let hold = Arc::new(AtomicBool::new(false));
    rig.log.with(|w| w.hold_intents = Some(hold.clone()));
    let mut goto = Box::pin(rig.gate.goto(of_date(6.0, 20.0), None, None));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(goto.as_mut().poll(&mut cx).is_pending());
    // The operator presses Stop while the intent is being written.
    let _ = block_on(rig.gate.stop(None));
    hold.store(true, Ordering::SeqCst);
    let refused = block_on(goto).unwrap_err();
    assert_eq!(refused, Refusal::Withdrawn);
    assert_eq!(rig.mount.received(), ["abort"]);
}

#[test]
fn an_alert_between_the_two_messages_of_a_go_to_stops_the_coordinates() {
    let rig = tracking_at(4.0, 40.0, PierSide::West);
    rig.mount.with(|sim| sim.alert_between = true);
    let executed = go_to(&rig, 6.0, 20.0, None).unwrap();
    assert!(
        matches!(executed.outcome, Outcome::Refused(_)),
        "{executed:?}"
    );
    assert_eq!(rig.mount.with(|sim| sim.coordinates), 0);
    assert_eq!(
        rig.unknown_cause(),
        Cause::Alert(postvorta_motion::Item::Position)
    );
    assert_eq!(rig.log.results(), [StepResult::Failed]);
}

#[test]
fn a_go_to_with_nothing_in_between_sends_its_coordinates() {
    let rig = tracking_at(4.0, 40.0, PierSide::West);
    let _ = go_to(&rig, 6.0, 20.0, None).unwrap();
    assert_eq!(rig.mount.with(|sim| sim.coordinates), 1);
}

#[test]
fn a_target_that_crosses_the_meridian_while_the_first_message_waits_is_not_sent() {
    // West side, sidereal time 5 h; the target is 0.3 h before the meridian,
    // outside the margin, so the go-to is expected to end on the west side, as
    // now. While the first message waits the time runs to 5.5 h: the target is past the
    // meridian and the go-to would pick the east side, which was not approved.
    let rig = tracking_at(4.0, 40.0, PierSide::West);
    rig.mount.with(|sim| sim.lst_between = Some(5.5));
    let executed = go_to(&rig, 5.3, 20.0, None).unwrap();
    assert!(
        matches!(executed.outcome, Outcome::Refused(_)),
        "{executed:?}"
    );
    assert_eq!(rig.mount.with(|sim| sim.coordinates), 0);
    assert!(matches!(rig.gate.state(), State::Unknown(_)));
    // The approved side is the one the go-to is checked against: approving
    // east for the target that is past the meridian now does not help, as
    // the approval was for what was predicted at the start.
    assert_eq!(rig.log.results(), [StepResult::Failed]);
}

#[test]
fn a_change_that_makes_the_mount_unknown_waits_for_the_coordinates_to_be_queued() {
    use std::sync::mpsc;
    let rig = tracking_at(4.0, 40.0, PierSide::West);
    let (started, begun) = mpsc::channel::<()>();
    let (answer, answered) = mpsc::channel::<bool>();
    let hook = Mutex::new((started, answered));
    // Whether the gate's lock was held as the coordinates were being queued.
    let held = Arc::new(AtomicBool::new(false));
    rig.mount.with(|sim| {
        let held = held.clone();
        sim.queue_hook = Some(Arc::new(move || {
            // Inside the gate's check-and-queue step: the other thread looks
            // at the lock and has the position go to Alert, and only then is
            // the step let go on.
            let hook = hook.lock().unwrap();
            hook.0.send(()).unwrap();
            held.store(hook.1.recv().unwrap(), Ordering::SeqCst);
        }));
    });
    let seen_by_the_other = std::thread::scope(|scope| {
        let rig = &rig;
        let other = scope.spawn(move || {
            begun.recv().unwrap();
            let held = rig.gate.lock_is_held();
            rig.mount
                .with(|sim| sim.report.position = Reading::Alert(Shown::nothing()));
            answer.send(held).unwrap();
            // Takes the gate's lock for the report: with the lock held it
            // returns only once the step has ended.
            let state = rig.gate.state();
            (state, rig.mount.with(|sim| sim.coordinates))
        });
        let executed = go_to(rig, 6.0, 20.0, None).unwrap();
        assert_eq!(executed.outcome, Outcome::Done);
        other.join().unwrap()
    });
    assert!(
        held.load(Ordering::SeqCst),
        "a report could have been taken between the check and the queueing"
    );
    // The coordinates were queued first, and the mount is unknown after.
    assert_eq!(seen_by_the_other.1, 1);
    assert!(matches!(seen_by_the_other.0, State::Unknown(_)));
    assert_eq!(rig.mount.with(|sim| sim.coordinates), 1);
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

// Guiding through the gate

/// The guider and what it was sent.
struct GSim {
    received: Vec<&'static str>,
    report: GuiderReport,
    guide_answer: Outcome,
    dither_answer: Outcome,
    stop_answer: Outcome,
    /// A stop that answers `Done` leaves the report at `Stopped`.
    stop_makes_stopped: bool,
    /// What a dither was asked for.
    amounts: Vec<f64>,
    /// The operator's confirmations the gate passed on.
    confirmations: Vec<&'static str>,
    /// A connect was confirmed, and no Stop has revoked it since.
    connect_confirmed: bool,
    /// How often the gate revoked, which also withdraws an attempt under way.
    connect_revocations: usize,
    /// The same of a recalibration.
    recalibration_confirmed: bool,
    /// Run after the guider's own reads, right before the request is queued.
    before_queue: Option<Arc<dyn Fn() + Send + Sync>>,
    /// The stop stays pending for this many polls.
    stop_polls: usize,
    /// How many requests were queued.
    queued: usize,
    /// What each `guide` was asked: whether to recalibrate, and the side.
    guides: Vec<(bool, PierSide)>,
    /// What the gate told the guider about the side after a recalibration.
    after: Vec<Option<PierSide>>,
    /// A `guide` ends in this offer, and queues nothing.
    offer: Option<RecalibrationOffer>,
    /// Run as a `guide` is answered, after it was queued.
    on_guide_answer: Option<Arc<dyn Fn() + Send + Sync>>,
}

#[derive(Clone)]
struct Guider(Arc<Mutex<GSim>>);

impl Guider {
    fn new() -> Self {
        Self(Arc::new(Mutex::new(GSim {
            received: Vec::new(),
            report: GuiderReport {
                state: ok(GuiderState::Guiding),
                profile: ok("Guide".to_string()),
                equipment: ok(Link::Connected),
                frame_size: ok(FrameSize {
                    width: 1280,
                    height: 960,
                }),
                calibration: ok(Calibration::NotCalibrated),
            },
            guide_answer: Outcome::Done,
            dither_answer: Outcome::Done,
            stop_answer: Outcome::Done,
            stop_makes_stopped: true,
            amounts: Vec::new(),
            confirmations: Vec::new(),
            connect_confirmed: false,
            connect_revocations: 0,
            recalibration_confirmed: false,
            before_queue: None,
            stop_polls: 0,
            queued: 0,
            guides: Vec::new(),
            after: Vec::new(),
            on_guide_answer: None,
            offer: None,
        })))
    }

    fn with<T>(&self, work: impl FnOnce(&mut GSim) -> T) -> T {
        work(&mut self.0.lock().unwrap())
    }

    fn received(&self) -> Vec<&'static str> {
        self.with(|g| g.received.clone())
    }

    fn set_state(&self, state: Reading<GuiderState>) {
        self.with(|g| g.report.state = state);
    }
}

impl Guider {
    /// The client's queueing, after its reads: the hook runs first.
    fn queue(&self, authorize: &(dyn Fn(&mut dyn FnMut()) -> bool + Send + Sync)) -> bool {
        if let Some(hook) = self.with(|g| g.before_queue.clone()) {
            hook();
        }
        authorize(&mut || self.with(|g| g.queued += 1))
    }
}

impl GuiderStatus for Guider {
    async fn read_state(&self) -> Option<GuiderState> {
        self.report().state.settled().copied()
    }

    fn restart_star_watch(&self) {}

    fn longest_without_star(&self) -> Duration {
        Duration::ZERO
    }

    fn locked_frames(&self) -> u64 {
        0
    }

    fn report(&self) -> GuiderReport {
        self.with(|g| g.report.clone())
    }

    async fn next_event(&self) -> GuiderEvent {
        std::future::pending().await
    }
}

impl GuiderControl for Guider {
    async fn connect_profile(&self, _name: &str) -> Outcome {
        self.with(|g| g.received.push("connect_profile"));
        Outcome::Done
    }

    async fn guide(
        &self,
        _settle: Settle,
        recalibrate: bool,
        pier_side: PierSide,
        authorize: &(dyn Fn(&mut dyn FnMut()) -> bool + Send + Sync),
    ) -> Result<Outcome, RecalibrationOffer> {
        if let Some(offer) = self.with(|g| g.offer.clone()) {
            return Err(offer);
        }
        if !self.queue(authorize) {
            return Ok(Outcome::Refused("withdrawn".to_string()));
        }
        if let Some(hook) = self.with(|g| g.on_guide_answer.clone()) {
            hook();
        }
        Ok(self.with(|g| {
            g.received.push("guide");
            g.guides.push((recalibrate, pier_side));
            g.guide_answer.clone()
        }))
    }

    async fn dither(
        &self,
        amount_pixels: f64,
        _settle: Settle,
        authorize: &(dyn Fn(&mut dyn FnMut()) -> bool + Send + Sync),
    ) -> Outcome {
        if !self.queue(authorize) {
            return Outcome::Refused("withdrawn".to_string());
        }
        self.with(|g| {
            g.received.push("dither");
            g.amounts.push(amount_pixels);
            g.dither_answer.clone()
        })
    }

    async fn stop(&self) -> Outcome {
        let mut waits = self.with(|g| g.stop_polls);
        poll_fn(|cx| {
            if waits == 0 {
                Poll::Ready(())
            } else {
                waits -= 1;
                cx.waker().wake_by_ref();
                Poll::Pending
            }
        })
        .await;
        self.with(|g| {
            g.received.push("stop");
            if g.stop_makes_stopped && g.stop_answer == Outcome::Done {
                g.report.state = ok(GuiderState::Stopped);
            }
            g.stop_answer.clone()
        })
    }

    fn confirm_connect(&self) -> Result<(), String> {
        self.with(|g| {
            g.confirmations.push("connect");
            g.connect_confirmed = true;
        });
        Ok(())
    }

    fn revoke_connect_confirmation(&self) {
        self.with(|g| {
            g.connect_confirmed = false;
            g.connect_revocations += 1;
        });
    }

    fn discard_connect_confirmation(&self) {
        self.with(|g| g.connect_confirmed = false);
    }

    fn confirm_guiding(&self) -> Result<(), String> {
        self.with(|g| g.confirmations.push("guiding"));
        Ok(())
    }

    fn confirm_dither_scale(&self) -> Result<(), String> {
        self.with(|g| g.confirmations.push("scale"));
        Ok(())
    }

    fn confirm_recalibration(&self) -> Result<(), String> {
        self.with(|g| {
            g.confirmations.push("recalibration");
            g.recalibration_confirmed = true;
        });
        Ok(())
    }

    fn revoke_recalibration_confirmation(&self) {
        self.with(|g| g.recalibration_confirmed = false);
    }

    fn recalibration_confirmed(&self) -> bool {
        self.with(|g| g.recalibration_confirmed)
    }

    fn confirm_calibration_side(&self, pier_side: PierSide) -> Result<(), String> {
        self.with(|g| {
            g.confirmations.push(match pier_side {
                PierSide::West => "side west",
                PierSide::East => "side east",
            });
        });
        Ok(())
    }

    fn calibration_pier_side_after(&self, pier_side: Option<PierSide>) {
        self.with(|g| g.after.push(pier_side));
    }
}

type GuidedGate = MotionGate<Mount, Log, Mount, TestClock, Guided<Guider, Guider>>;

struct GRig {
    mount: Mount,
    log: Log,
    guider: Guider,
    gate: GuidedGate,
}

impl GRig {
    /// The mount as `rig` has it, with a guider that is guiding.
    fn of(rig: Rig) -> Self {
        let Rig { mount, log, gate } = rig;
        let guider = Guider::new();
        let gate = gate.with_guider(guider.clone(), guider.clone());
        Self {
            mount,
            log,
            guider,
            gate,
        }
    }

    fn tracking() -> Self {
        Self::of(Rig::known(true))
    }

    fn poll(&self) {
        self.mount.with(Sim::poll);
        block_on(self.gate.refresh()).unwrap();
    }

    /// Nothing reached the guider, and the journal heard of nothing.
    fn nothing_happened(&self) {
        assert!(
            self.guider.received().is_empty(),
            "{:?}",
            self.guider.received()
        );
        assert!(self.mount.received().is_empty());
        assert!(self.log.steps().is_empty());
    }
}

const GUIDE_SETTLE: Settle = Settle {
    pixels: 1.5,
    time_seconds: 10.0,
    timeout_seconds: 60.0,
};

fn guide(rig: &GRig) -> Result<Executed, Refusal> {
    block_on(rig.gate.guide(GUIDE_SETTLE, false, Some("g1")))
}

fn dither(rig: &GRig) -> Result<Executed, Refusal> {
    block_on(rig.gate.dither(3.0, GUIDE_SETTLE, Some("g2")))
}

fn goto_with_guider(rig: &GRig) -> Result<Executed, Refusal> {
    block_on(rig.gate.goto(of_date(6.0, 20.0), None, Some("g3")))
}

fn tracking_guided_at(ra: f64, dec: f64, side: PierSide) -> GRig {
    GRig::of(tracking_at(ra, dec, side))
}

#[test]
fn guide_is_sent_after_its_intent_and_recorded() {
    let rig = GRig::tracking();
    let executed = guide(&rig).unwrap();
    assert_eq!(executed.outcome, Outcome::Done);
    assert_eq!(rig.guider.received(), ["guide"]);
    assert!(rig.mount.received().is_empty());
    assert_eq!(
        rig.log.steps(),
        [Step::Guide {
            settle: GUIDE_SETTLE,
            recalibrate: false
        }]
    );
    assert_eq!(rig.log.results(), [StepResult::Done]);
    // Guiding does not change what the gate knows of the mount.
    assert_eq!(rig.gate.state(), State::Known(Phase::Tracking));
}

#[test]
fn dither_is_sent_with_its_amount_after_its_intent_and_recorded() {
    let rig = GRig::tracking();
    let executed = dither(&rig).unwrap();
    assert_eq!(executed.outcome, Outcome::Done);
    assert_eq!(rig.guider.received(), ["dither"]);
    assert_eq!(rig.guider.with(|g| g.amounts.clone()), [3.0]);
    assert_eq!(
        rig.log.steps(),
        [Step::Dither {
            amount_pixels: 3.0,
            settle: GUIDE_SETTLE
        }]
    );
    assert_eq!(rig.log.results(), [StepResult::Done]);
}

#[test]
fn guide_passes_the_known_pier_side_and_asks_nothing_after_a_reuse() {
    let rig = tracking_guided_at(5.0, 40.0, PierSide::East);
    assert_eq!(guide(&rig).unwrap().outcome, Outcome::Done);
    assert_eq!(
        rig.guider.with(|g| g.guides.clone()),
        [(false, PierSide::East)]
    );
    assert!(rig.guider.with(|g| g.after.is_empty()));
}

#[test]
fn guide_with_an_unknown_pier_side_sends_nothing() {
    for reading in [
        Reading::Unknown(Why::Stale),
        Reading::Busy(Shown::nothing()),
    ] {
        let rig = GRig::tracking();
        rig.mount.with(|sim| sim.report.pier_side = reading.clone());
        for recalibrate in [false, true] {
            // The mount's own state may already be unknown without it.
            let refused = block_on(rig.gate.guide(GUIDE_SETTLE, recalibrate, Some("g1")));
            assert!(
                matches!(
                    refused.unwrap_err(),
                    Refusal::Guider(GuiderRefusal::PierSideUnknown)
                        | Refusal::Mount(Refused::Unknown(_))
                ),
                "not refused for the unknown side"
            );
        }
        rig.nothing_happened();
    }
}

#[test]
fn a_recalibration_tells_the_guider_the_side_after_it_and_the_confirmations_pass_on() {
    let rig = GRig::tracking();
    rig.gate.confirm_recalibration().unwrap();
    let done = block_on(rig.gate.guide(GUIDE_SETTLE, true, Some("g1"))).unwrap();
    assert_eq!(done.outcome, Outcome::Done);
    assert_eq!(
        rig.guider.with(|g| g.guides.clone()),
        [(true, PierSide::West)]
    );
    assert_eq!(rig.guider.with(|g| g.after.clone()), [Some(PierSide::West)]);
    rig.gate.confirm_calibration_side(PierSide::West).unwrap();
    assert_eq!(
        rig.guider.with(|g| g.confirmations.clone()),
        ["recalibration", "side west"]
    );
}

#[test]
fn a_recalibration_that_did_not_end_done_tells_the_guider_nothing() {
    let rig = GRig::tracking();
    rig.guider
        .with(|g| g.guide_answer = Outcome::Failed("calibration failed".into()));
    let ended = block_on(rig.gate.guide(GUIDE_SETTLE, true, Some("g1"))).unwrap();
    assert!(matches!(ended.outcome, Outcome::Failed(_)));
    assert!(rig.guider.with(|g| g.after.is_empty()));
}

#[test]
fn a_recalibration_after_which_the_side_is_unknown_is_reported_as_unknown() {
    let rig = GRig::tracking();
    let mount = rig.mount.clone();
    rig.guider.with(|g| {
        g.on_guide_answer = Some(Arc::new(move || {
            // The mount stops reporting its side while the guide runs.
            mount.with(|sim| sim.report.pier_side = Reading::Unknown(Why::Stale));
        }));
    });
    let done = block_on(rig.gate.guide(GUIDE_SETTLE, true, Some("g1"))).unwrap();
    assert_eq!(done.outcome, Outcome::Done);
    assert_eq!(rig.guider.with(|g| g.after.clone()), [None]);
}

#[test]
fn guide_and_dither_from_an_unknown_mount_send_nothing() {
    let rig = GRig::of(Rig::new());
    for _ in 0..4 {
        rig.poll();
    }
    for refused in [guide(&rig).unwrap_err(), dither(&rig).unwrap_err()] {
        assert!(
            matches!(refused, Refusal::Mount(Refused::Unknown(Cause::Started))),
            "{refused:?}"
        );
    }
    rig.nothing_happened();
    // A mount that became unknown after being known.
    let rig = GRig::tracking();
    rig.gate.connection_lost();
    assert!(guide(&rig).is_err());
    assert!(dither(&rig).is_err());
    rig.nothing_happened();
}

#[test]
fn guide_and_dither_with_a_stopped_or_busy_mount_send_nothing() {
    let rig = GRig::of(Rig::known(false));
    for refused in [guide(&rig).unwrap_err(), dither(&rig).unwrap_err()] {
        assert_eq!(refused, Refusal::Guider(GuiderRefusal::NotTracking));
    }
    rig.nothing_happened();
    // A go-to under way.
    let rig = tracking_guided_at(4.0, 40.0, PierSide::West);
    let _ = goto_with_guider(&rig).unwrap();
    let sent = rig.guider.received();
    assert!(matches!(
        guide(&rig).unwrap_err(),
        Refusal::Mount(Refused::InProgress(Phase::Goto))
    ));
    assert_eq!(rig.guider.received(), sent);
}

#[test]
fn guide_and_dither_with_unknown_guider_readings_send_nothing() {
    let rig = GRig::tracking();
    rig.guider.set_state(Reading::Unknown(Why::ConnectionLost));
    for refused in [guide(&rig).unwrap_err(), dither(&rig).unwrap_err()] {
        assert_eq!(refused, Refusal::Guider(GuiderRefusal::NotRead("state")));
    }
    rig.guider.set_state(ok(GuiderState::Guiding));
    rig.guider
        .with(|g| g.report.equipment = Reading::Unknown(Why::Stale));
    assert_eq!(
        guide(&rig).unwrap_err(),
        Refusal::Guider(GuiderRefusal::NotRead("equipment"))
    );
    rig.guider
        .with(|g| g.report.equipment = ok(Link::Disconnected));
    assert_eq!(
        dither(&rig).unwrap_err(),
        Refusal::Guider(GuiderRefusal::NotConnected(Link::Disconnected))
    );
    rig.nothing_happened();
}

#[test]
fn a_guide_that_cannot_be_recorded_is_not_sent() {
    let rig = GRig::tracking();
    rig.log.with(|w| w.fail_intents = true);
    assert!(matches!(guide(&rig).unwrap_err(), Refusal::Journal(_)));
    assert!(matches!(dither(&rig).unwrap_err(), Refusal::Journal(_)));
    assert!(rig.guider.received().is_empty());
}

#[test]
fn a_guide_is_withdrawn_when_the_mount_changes_while_its_intent_is_written() {
    let rig = GRig::tracking();
    let hold = Arc::new(AtomicBool::new(false));
    rig.log.with(|w| w.hold_intents = Some(hold.clone()));
    let mut guiding = Box::pin(rig.gate.guide(GUIDE_SETTLE, false, None));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(guiding.as_mut().poll(&mut cx).is_pending());
    // The operator's Stop while the intent is written.
    let _ = block_on(rig.gate.stop(None));
    hold.store(true, Ordering::SeqCst);
    assert_eq!(block_on(guiding).unwrap_err(), Refusal::Withdrawn);
    // Only the Stop's own commands were sent.
    assert_eq!(rig.guider.received(), ["stop"]);
}

#[test]
fn a_guide_that_fails_or_is_unknown_is_recorded_and_leaves_the_mount_known() {
    for (answer, result) in [
        (Outcome::Failed("did not settle".into()), StepResult::Failed),
        (Outcome::Unknown("no answer".into()), StepResult::Unknown),
        (Outcome::Refused("not confirmed".into()), StepResult::Failed),
    ] {
        let rig = GRig::tracking();
        rig.guider.with(|g| g.guide_answer = answer.clone());
        let executed = guide(&rig).unwrap();
        assert_eq!(executed.outcome, answer);
        assert_eq!(rig.log.results(), [result]);
        assert_eq!(rig.gate.state(), State::Known(Phase::Tracking));
        // Nothing is sent again by the gate.
        assert_eq!(rig.guider.received(), ["guide"]);
    }
}

#[test]
fn the_operators_confirmations_reach_the_guider_only_through_the_gate() {
    let rig = GRig::tracking();
    rig.gate.confirm_guider_connect().unwrap();
    rig.gate.confirm_guiding().unwrap();
    rig.gate.confirm_dither_scale().unwrap();
    assert_eq!(
        rig.guider.with(|g| g.confirmations.clone()),
        ["connect", "guiding", "scale"]
    );
    // Nothing was sent by confirming.
    rig.nothing_happened();
}

/// Issue #552: a connect that a Stop withdraws does not leave the operator's
/// confirmation for a later one. A Stop sent through another gate counts too.
#[test]
fn a_stop_revokes_the_connect_confirmation() {
    for elsewhere in [false, true] {
        let rig = GRig::tracking();
        rig.gate.confirm_guider_connect().unwrap();
        assert!(rig.guider.with(|g| g.connect_confirmed));
        if elsewhere {
            rig.gate.note_stop_sent_elsewhere();
        } else {
            let _ = block_on(rig.gate.stop(None));
        }
        assert!(!rig.guider.with(|g| g.connect_confirmed), "{elsewhere}");
        // A new answer of the operator's counts again.
        rig.gate.confirm_guider_connect().unwrap();
        assert!(rig.guider.with(|g| g.connect_confirmed), "{elsewhere}");
    }
}

/// Issue #563: a connect that the gate refuses does not leave the operator's
/// confirmation for a later one.
#[test]
fn a_connect_refused_as_busy_revokes_the_connect_confirmation() {
    let rig = GRig::of(Rig::new());
    rig.log.with(|w| w.stall_intents = true);
    let mut first = Box::pin(rig.gate.connect_guider("Guide", Some("g4")));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(first.as_mut().poll(&mut cx).is_pending());
    rig.gate.confirm_guider_connect().unwrap();
    let refused = block_on(rig.gate.connect_guider("Guide", Some("g5"))).unwrap_err();
    assert_eq!(refused, Refusal::Busy);
    assert!(!rig.guider.with(|g| g.connect_confirmed));
    // The attempt under way is not withdrawn, as a Stop would.
    assert_eq!(rig.guider.with(|g| g.connect_revocations), 0);
    assert!(rig.guider.received().is_empty());
}

#[test]
fn a_connect_whose_intent_cannot_be_journaled_revokes_the_connect_confirmation() {
    let rig = GRig::of(Rig::new());
    rig.log.with(|w| w.fail_intents = true);
    rig.gate.confirm_guider_connect().unwrap();
    let refused = block_on(rig.gate.connect_guider("Guide", Some("g4"))).unwrap_err();
    assert!(matches!(refused, Refusal::Journal(_)), "{refused:?}");
    assert!(!rig.guider.with(|g| g.connect_confirmed));
    assert!(rig.guider.received().is_empty());
    // A new answer of the operator's reaches the attempt.
    rig.log.with(|w| w.fail_intents = false);
    rig.gate.confirm_guider_connect().unwrap();
    let _ = block_on(rig.gate.connect_guider("Guide", Some("g5"))).unwrap();
    assert!(rig.guider.with(|g| g.connect_confirmed));
    assert_eq!(rig.guider.received(), ["connect_profile"]);
}

/// Issue #564: nor is a recalibration's confirmation left for a later `guide`.
#[test]
fn a_stop_revokes_the_recalibration_confirmation() {
    for elsewhere in [false, true] {
        let rig = GRig::tracking();
        rig.gate.confirm_recalibration().unwrap();
        assert!(rig.guider.with(|g| g.recalibration_confirmed));
        if elsewhere {
            rig.gate.note_stop_sent_elsewhere();
        } else {
            let _ = block_on(rig.gate.stop(None));
        }
        assert!(
            !rig.guider.with(|g| g.recalibration_confirmed),
            "{elsewhere}"
        );
        assert_eq!(rig.gate.stops(), 1, "{elsewhere}");
        // A new answer of the operator's counts again.
        rig.gate.confirm_recalibration().unwrap();
        assert!(
            rig.guider.with(|g| g.recalibration_confirmed),
            "{elsewhere}"
        );
    }
}

#[test]
fn the_guiders_connection_is_a_recorded_step_that_leaves_the_mount_alone() {
    let rig = GRig::of(Rig::new());
    let executed = block_on(rig.gate.connect_guider("Guide", Some("g4"))).unwrap();
    assert_eq!(executed.outcome, Outcome::Done);
    assert_eq!(rig.guider.received(), ["connect_profile"]);
    assert_eq!(rig.log.steps(), [Step::Connect(DeviceRole::Guider)]);
    assert!(rig.mount.received().is_empty());
    assert_eq!(rig.log.results(), [StepResult::Done]);
}

#[test]
fn a_go_to_stops_capture_first_and_goes_once_stopped() {
    let rig = tracking_guided_at(4.0, 40.0, PierSide::West);
    rig.guider.set_state(ok(GuiderState::Guiding));
    let executed = goto_with_guider(&rig).unwrap();
    assert_eq!(executed.outcome, Outcome::Done);
    assert_eq!(rig.guider.received(), ["stop"]);
    assert_eq!(rig.mount.received(), ["goto"]);
    assert_eq!(
        rig.log.steps(),
        [
            Step::GuideStop,
            Step::Goto {
                target: of_date(6.0, 20.0)
            }
        ]
    );
    // The stop's end was recorded before the go-to's intent.
    assert_eq!(rig.log.results()[0], StepResult::Done);
}

#[test]
fn no_go_to_unless_stop_capture_reached_stopped() {
    let answers = [
        Outcome::Unknown("no answer".to_string()),
        Outcome::Failed("PHD2 refused".to_string()),
        Outcome::Refused("not connected".to_string()),
    ];
    for answer in answers {
        let rig = tracking_guided_at(4.0, 40.0, PierSide::West);
        rig.guider.with(|g| g.stop_answer = answer.clone());
        let refused = goto_with_guider(&rig).unwrap_err();
        assert!(
            matches!(refused, Refusal::Guider(GuiderRefusal::NotStopped(_))),
            "{refused:?}"
        );
        // The mount heard nothing, and no go-to was recorded.
        assert!(rig.mount.received().is_empty(), "{answer:?}");
        assert_eq!(rig.log.steps(), [Step::GuideStop]);
        assert_eq!(rig.gate.state(), State::Known(Phase::Tracking));
    }
    // The answer was Done, but the guider does not read Stopped.
    let rig = tracking_guided_at(4.0, 40.0, PierSide::West);
    rig.guider.with(|g| g.stop_makes_stopped = false);
    let refused = goto_with_guider(&rig).unwrap_err();
    assert_eq!(refused, Refusal::Guider(GuiderRefusal::LeftStopped));
    assert!(rig.mount.received().is_empty());
}

#[test]
fn a_go_to_is_not_sent_when_capture_starts_again_before_the_coordinates() {
    let rig = tracking_guided_at(4.0, 40.0, PierSide::West);
    let guider = rig.guider.clone();
    // Between the go-to's two messages PHD2 reads Looping again.
    rig.mount.with(|sim| {
        sim.between_hook = Some(Arc::new(move || {
            guider.set_state(ok(GuiderState::Looping));
        }));
    });
    let executed = goto_with_guider(&rig).unwrap();
    assert!(
        matches!(executed.outcome, Outcome::Refused(_)),
        "{executed:?}"
    );
    assert_eq!(rig.mount.with(|sim| sim.coordinates), 0);
}

#[test]
fn a_go_to_with_an_unknown_guider_state_after_the_stop_is_not_sent() {
    let rig = tracking_guided_at(4.0, 40.0, PierSide::West);
    let guider = rig.guider.clone();
    rig.mount.with(|sim| {
        sim.between_hook = Some(Arc::new(move || {
            guider.set_state(Reading::Unknown(Why::ConnectionLost));
        }));
    });
    let executed = goto_with_guider(&rig).unwrap();
    assert!(matches!(executed.outcome, Outcome::Refused(_)));
    assert_eq!(rig.mount.with(|sim| sim.coordinates), 0);
}

#[test]
fn a_go_to_that_is_refused_for_the_mount_sends_no_stop_capture() {
    let rig = GRig::of(Rig::new());
    for _ in 0..4 {
        rig.poll();
    }
    assert!(goto_with_guider(&rig).is_err());
    rig.nothing_happened();
}

#[test]
fn a_go_to_without_a_guider_is_as_before() {
    // The gate with no guider attached sends no stop_capture and writes no
    // guide step.
    let rig = tracking_at(4.0, 40.0, PierSide::West);
    let _ = go_to(&rig, 6.0, 20.0, None).unwrap();
    assert_eq!(
        rig.log.steps(),
        [Step::Goto {
            target: of_date(6.0, 20.0)
        }]
    );
}

#[test]
fn stop_also_stops_phd2_capture_and_is_sent_in_any_state() {
    let rig = GRig::tracking();
    let executed = block_on(rig.gate.stop(Some("g5")));
    assert_eq!(executed.outcome, Outcome::Done);
    assert_eq!(executed.guider, Some(Outcome::Done));
    assert_eq!(rig.mount.received(), ["abort"]);
    assert_eq!(rig.guider.received(), ["stop"]);
    assert_eq!(rig.log.steps(), [Step::Stop, Step::GuideStop]);
    assert_eq!(rig.log.results(), [StepResult::Done, StepResult::Done]);
    // Also from an unknown mount and with the guider's readings unknown.
    let rig = GRig::of(Rig::new());
    rig.guider.set_state(Reading::Unknown(Why::Stale));
    let executed = block_on(rig.gate.stop(None));
    assert_eq!(executed.guider, Some(Outcome::Done));
    assert_eq!(rig.guider.received(), ["stop"]);
}

#[test]
fn a_stop_whose_guider_stop_fails_still_stops_the_mount_and_says_so() {
    let rig = GRig::tracking();
    rig.guider
        .with(|g| g.stop_answer = Outcome::Unknown("no answer".to_string()));
    let executed = block_on(rig.gate.stop(None));
    assert_eq!(executed.outcome, Outcome::Done);
    assert!(matches!(executed.guider, Some(Outcome::Unknown(_))));
    assert_eq!(rig.mount.received(), ["abort"]);
    assert_eq!(rig.log.results(), [StepResult::Done, StepResult::Unknown]);
}

#[test]
fn a_stop_is_not_held_by_a_journal_that_cannot_be_written() {
    let rig = GRig::tracking();
    rig.log.with(|w| w.stall_intents = true);
    let executed = block_on(rig.gate.stop(None));
    assert_eq!(executed.outcome, Outcome::Done);
    assert_eq!(executed.guider, Some(Outcome::Done));
    assert_eq!(rig.guider.received(), ["stop"]);
}

#[test]
fn a_stop_without_a_guider_has_no_guider_outcome() {
    let rig = Rig::known(true);
    let executed = block_on(rig.gate.stop(None));
    assert_eq!(executed.guider, None);
    assert_eq!(rig.log.steps(), [Step::Stop]);
}

#[test]
fn a_stop_during_the_guiders_reads_withdraws_the_guide_and_the_dither() {
    for dithering in [false, true] {
        let rig = Arc::new(GRig::tracking());
        let hold = rig.clone();
        // The operator's Stop lands while the client waits for PHD2.
        rig.guider.with(|g| {
            g.before_queue = Some(Arc::new(move || {
                let _ = block_on(hold.gate.stop(None));
            }));
        });
        let executed = if dithering {
            dither(&rig).unwrap()
        } else {
            guide(&rig).unwrap()
        };
        assert!(
            matches!(executed.outcome, Outcome::Refused(_)),
            "{executed:?}"
        );
        assert_eq!(rig.guider.with(|g| g.queued), 0);
        assert!(!rig.guider.received().contains(&"guide"));
        assert!(!rig.guider.received().contains(&"dither"));
    }
}

#[test]
fn a_lost_mount_state_during_the_guiders_reads_withdraws_the_guide_and_the_dither() {
    for dithering in [false, true] {
        let rig = Arc::new(GRig::tracking());
        let hold = rig.clone();
        rig.guider.with(|g| {
            g.before_queue = Some(Arc::new(move || hold.gate.connection_lost()));
        });
        let executed = if dithering {
            dither(&rig).unwrap()
        } else {
            guide(&rig).unwrap()
        };
        assert!(
            matches!(executed.outcome, Outcome::Refused(_)),
            "{executed:?}"
        );
        assert_eq!(rig.guider.with(|g| g.queued), 0);
        assert!(rig.guider.received().is_empty());
    }
}

#[test]
fn an_alert_from_the_mount_during_the_guiders_reads_withdraws_the_guide_and_the_dither() {
    for dithering in [false, true] {
        let rig = Arc::new(GRig::tracking());
        let mount = rig.mount.clone();
        // The mount's position goes to Alert after the gate's first check and
        // before the request is queued.
        rig.guider.with(|g| {
            g.before_queue = Some(Arc::new(move || {
                mount.with(|sim| {
                    sim.report.position = Reading::Alert(postvorta_model::Shown::nothing());
                });
            }));
        });
        let executed = if dithering {
            dither(&rig).unwrap()
        } else {
            guide(&rig).unwrap()
        };
        assert!(
            matches!(executed.outcome, Outcome::Refused(_)),
            "{executed:?}"
        );
        assert_eq!(rig.guider.with(|g| g.queued), 0);
        assert!(rig.guider.received().is_empty());
        assert!(matches!(rig.gate.state(), State::Unknown(_)));
    }
}

#[test]
fn tracking_turned_off_during_the_guiders_reads_withdraws_the_guide_and_the_dither() {
    for dithering in [false, true] {
        let rig = Arc::new(GRig::tracking());
        let mount = rig.mount.clone();
        rig.guider.with(|g| {
            g.before_queue = Some(Arc::new(move || mount.with(Sim::halt)));
        });
        let executed = if dithering {
            dither(&rig).unwrap()
        } else {
            guide(&rig).unwrap()
        };
        assert!(
            matches!(executed.outcome, Outcome::Refused(_)),
            "{executed:?}"
        );
        assert_eq!(rig.guider.with(|g| g.queued), 0);
        assert!(rig.guider.received().is_empty());
    }
}

#[test]
fn a_guide_whose_checks_still_hold_is_queued_once() {
    let rig = GRig::tracking();
    let _ = guide(&rig).unwrap();
    assert_eq!(rig.guider.with(|g| g.queued), 1);
}

#[test]
fn a_stop_polls_the_guider_intent_only_until_it_is_written() {
    // The intents are written at once, and the guider's stop needs more polls.
    let rig = GRig::tracking();
    rig.guider.with(|g| g.stop_polls = 5);
    let executed = block_on(rig.gate.stop(None));
    assert_eq!(executed.guider, Some(Outcome::Done));
    assert_eq!(rig.log.steps(), [Step::Stop, Step::GuideStop]);
}

#[test]
fn an_offer_of_recalibration_is_returned_as_a_value_with_its_text() {
    let rig = GRig::tracking();
    rig.guider
        .with(|g| g.offer = Some(RecalibrationOffer::DataDiffers));
    let executed = guide(&rig).unwrap();
    assert_eq!(executed.offer, Some(RecalibrationOffer::DataDiffers));
    assert_eq!(
        executed.outcome,
        Outcome::Refused(RecalibrationOffer::DataDiffers.to_string())
    );
    assert!(rig.guider.received().is_empty());
    assert_eq!(rig.log.results(), [StepResult::Failed]);
}

#[test]
fn a_side_lost_or_changed_before_the_queue_withdraws_a_reuse() {
    for after in [
        Reading::Unknown(Why::Stale),
        ok(PierSide::East),
        Reading::Busy(Shown::nothing()),
    ] {
        let rig = GRig::tracking();
        let mount = rig.mount.clone();
        let reading = after.clone();
        rig.guider.with(|g| {
            g.before_queue = Some(Arc::new(move || {
                mount.with(|sim| sim.report.pier_side = reading.clone());
            }));
        });
        let executed = guide(&rig).unwrap();
        assert!(
            matches!(executed.outcome, Outcome::Refused(_)),
            "{after:?}: {executed:?}"
        );
        assert!(rig.guider.received().is_empty(), "{after:?}");
    }
}

#[test]
fn a_reuse_is_withdrawn_when_the_callers_condition_stops_holding_before_the_queue() {
    // `holds` is what the caller's condition says by the time of the queue,
    // `side` what the mount reports then. Both have to be right.
    for (holds, side, sent) in [
        (true, PierSide::West, true),
        (false, PierSide::West, false),
        (true, PierSide::East, false),
        (false, PierSide::East, false),
    ] {
        let rig = GRig::tracking();
        let still = Arc::new(AtomicBool::new(true));
        let (mount, flag) = (rig.mount.clone(), still.clone());
        rig.guider.with(|g| {
            g.before_queue = Some(Arc::new(move || {
                flag.store(holds, Ordering::SeqCst);
                mount.with(|sim| sim.report.pier_side = ok(side));
            }));
        });
        let executed = block_on(
            rig.gate
                .guide_while(GUIDE_SETTLE, false, None, &|| still.load(Ordering::SeqCst)),
        )
        .unwrap();
        assert_eq!(
            executed.outcome == Outcome::Done,
            sent,
            "{holds} {side:?}: {executed:?}"
        );
        assert_eq!(!rig.guider.received().is_empty(), sent, "{holds} {side:?}");
    }
}

#[test]
fn a_recalibration_and_a_dither_are_withdrawn_by_the_callers_condition_too() {
    let rig = GRig::tracking();
    let recalibration = block_on(rig.gate.guide_while(GUIDE_SETTLE, true, None, &|| false));
    let dithered = block_on(rig.gate.dither_while(3.0, GUIDE_SETTLE, None, &|| false));
    for executed in [recalibration.unwrap(), dithered.unwrap()] {
        assert!(
            matches!(executed.outcome, Outcome::Refused(_)),
            "{executed:?}"
        );
    }
    assert!(rig.guider.received().is_empty());
}

// The tracking cutoff (ADR 0011, ADR 0024)

fn secs(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

/// `H_max` 1200 s and `H_end` 7200 s past the meridian, a 60 s lead, `H_min`
/// at 300 s, and the axes held stopped for 5 s. The figures are made up.
fn plan() -> Plan {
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

/// With the mount's sidereal time at 5 h, this target is 0.3 h = 1080 s past
/// the meridian: the cutoff begins in 60 s of polls (at 1140 s) and `H_max`
/// is 120 s away.
fn cutoff_target() -> OfDate {
    of_date(4.7, 40.0)
}

/// Polls of the mount, one second each, with a tick of the cutoff after each.
fn run<G>(
    poll: &dyn Fn(),
    cutoff: &mut postvorta_motion::Cutoff<'_, Mount, Log, Mount, TestClock, G>,
    seconds: u32,
) -> Vec<Alert>
where
    G: postvorta_motion::Attachment,
{
    let mut alerts = Vec::new();
    for _ in 0..seconds {
        poll();
        alerts.extend(block_on(cutoff.tick()));
    }
    alerts
}

fn busy<T>() -> Reading<T> {
    Reading::Busy(Shown::nothing())
}

#[test]
fn before_the_window_the_cutoff_sends_nothing_and_records_nothing() {
    let rig = GRig::tracking();
    let mut cutoff = rig.gate.cutoff(plan(), cutoff_target());
    let alerts = run(&|| rig.poll(), &mut cutoff, 50);
    assert!(alerts.is_empty(), "{alerts:?}");
    rig.guider.with(|g| assert!(g.received.is_empty()));
    assert!(rig.mount.received().is_empty());
    assert!(rig.log.steps().is_empty());
    // Nothing is refused yet either.
    assert!(guide(&rig).is_ok());
}

#[test]
fn the_cutoff_stops_phd2_waits_for_the_pulses_turns_tracking_off_and_confirms_stopped() {
    let rig = GRig::tracking();
    rig.mount.with(|sim| sim.report.guide_we = busy());
    let mut cutoff = rig.gate.cutoff(plan(), cutoff_target());
    // Past the start of the window, a pulse still being timed.
    let alerts = run(&|| rig.poll(), &mut cutoff, 70);
    assert!(alerts.is_empty(), "{alerts:?}");
    assert_eq!(rig.guider.received(), ["stop"]);
    // PHD2 first, and tracking not yet: a pulse is pending.
    assert!(rig.mount.received().is_empty());
    assert_eq!(rig.log.steps(), [Step::GuideStop]);

    rig.mount
        .with(|sim| sim.report.guide_we = idle(postvorta_model::NoPulse));
    let alerts = run(&|| rig.poll(), &mut cutoff, 1);
    assert!(alerts.is_empty(), "{alerts:?}");
    assert_eq!(rig.mount.received(), ["tracking off"]);
    assert_eq!(rig.log.steps(), [Step::GuideStop, Step::TrackingOff]);
    // Both are marked as the cutoff's.
    assert!(rig.log.with(|w| w.intents.iter().all(|i| i.cutoff)));

    // The axes have to stay stopped for the hold before it counts.
    assert!(!cutoff.cut_off());
    let alerts = run(&|| rig.poll(), &mut cutoff, 10);
    assert!(alerts.is_empty(), "{alerts:?}");
    assert!(cutoff.cut_off());
    assert_eq!(rig.gate.state(), State::Known(Phase::Stopped));
    // One command each, and the reports ended the tracking step.
    assert_eq!(rig.mount.received(), ["tracking off"]);
    assert_eq!(rig.guider.received(), ["stop"]);
    assert_eq!(
        rig.log.results(),
        [StepResult::Done, StepResult::Done],
        "{:?}",
        rig.log.with(|w| w.outcomes.clone())
    );
}

#[test]
fn tracking_off_is_sent_by_h_max_when_phd2_and_the_pulses_hang() {
    let rig = GRig::tracking();
    // PHD2's stop never ends, and a pulse is always being timed.
    rig.guider.with(|g| g.stop_polls = usize::MAX);
    rig.mount.with(|sim| sim.report.guide_ns = busy());
    let mut cutoff = rig.gate.cutoff(plan(), cutoff_target());
    // The mount was confirmed after three polls, so the window begins at the
    // 57th and H_max at the 117th.
    let alerts = run(&|| rig.poll(), &mut cutoff, 110);
    assert!(alerts.is_empty(), "{alerts:?}");
    assert!(
        rig.mount.received().is_empty(),
        "{:?}",
        rig.mount.received()
    );
    let alerts = run(&|| rig.poll(), &mut cutoff, 10);
    assert_eq!(rig.mount.received(), ["tracking off"]);
    assert!(
        alerts
            .iter()
            .any(|a| matches!(a, Alert::GuiderNotStopped(_))),
        "{alerts:?}"
    );
    assert!(alerts.contains(&Alert::PulsesNotFinished), "{alerts:?}");
    // The state is not made unknown by it.
    assert!(matches!(
        rig.gate.state(),
        State::Known(Phase::Stopped | Phase::Stopping)
    ));
}

#[test]
fn a_phd2_that_comes_back_inside_the_window_is_stopped_before_tracking_off() {
    let rig = GRig::tracking();
    // No connection: the stop is refused, nothing having been sent.
    rig.guider.with(|g| {
        g.stop_answer = Outcome::Refused("not connected to PHD2; nothing was sent".into());
        g.report.state = Reading::Unknown(Why::ConnectionLost);
    });
    let mut cutoff = rig.gate.cutoff(plan(), cutoff_target());
    // The window begins at the 57th poll; PHD2 is away for ten seconds of it.
    let alerts = run(&|| rig.poll(), &mut cutoff, 67);
    assert!(alerts.is_empty(), "{alerts:?}");
    // One try was sent and journaled; none follows while PHD2 is away.
    assert_eq!(rig.guider.received(), ["stop"]);
    assert_eq!(rig.log.steps(), [Step::GuideStop]);
    let tries = 1;
    assert!(rig.mount.received().is_empty());
    assert!(!cutoff.cut_off());
    // The background reconnect has made the connection: the next try stops it.
    rig.guider.with(|g| {
        g.stop_answer = Outcome::Done;
        g.report.state = ok(GuiderState::Guiding);
    });
    let alerts = run(&|| rig.poll(), &mut cutoff, 5);
    assert!(alerts.is_empty(), "{alerts:?}");
    assert_eq!(rig.guider.received().len(), tries + 1);
    assert_eq!(rig.mount.received(), ["tracking off"]);
    assert_eq!(
        rig.guider.with(|g| g.report.state.settled().copied()),
        Some(GuiderState::Stopped)
    );
    assert!(!rig.gate.cutoff_report().unwrap().guider_unconfirmed);
}

#[test]
fn a_phd2_away_to_the_limit_is_an_alert_and_tracking_off_goes_at_the_limit() {
    let rig = GRig::tracking();
    rig.guider.with(|g| {
        g.stop_answer = Outcome::Refused("not connected to PHD2; nothing was sent".into());
        g.report.state = Reading::Unknown(Why::ConnectionLost);
    });
    let mut cutoff = rig.gate.cutoff(plan(), cutoff_target());
    // H_max is at the 117th poll: nothing is said or sent before it.
    let alerts = run(&|| rig.poll(), &mut cutoff, 110);
    assert!(alerts.is_empty(), "{alerts:?}");
    assert!(rig.mount.received().is_empty());
    let alerts = run(&|| rig.poll(), &mut cutoff, 10);
    let said: Vec<_> = alerts
        .iter()
        .filter_map(|a| match a {
            Alert::GuiderNotStopped(why) => Some(why.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(said.len(), 1, "{alerts:?}");
    assert!(said[0].contains("not connected"), "{said:?}");
    // Tracking off is sent as it is today, by the limit and not after it.
    assert_eq!(rig.mount.received(), ["tracking off"]);
    assert!(rig.gate.cutoff_report().unwrap().guider_unconfirmed);
    // Only the first refusal was sent and journaled.
    assert_eq!(rig.guider.received(), ["stop"]);
    assert_eq!(rig.log.steps(), [Step::GuideStop, Step::TrackingOff]);
}

#[test]
fn a_stop_that_is_not_refused_is_not_tried_again() {
    for answer in [
        Outcome::Failed("PHD2 refused stop_capture".into()),
        Outcome::Unknown("no answer".into()),
    ] {
        let rig = GRig::tracking();
        rig.guider.with(|g| g.stop_answer = answer.clone());
        let mut cutoff = rig.gate.cutoff(plan(), cutoff_target());
        let alerts = run(&|| rig.poll(), &mut cutoff, 80);
        assert!(
            alerts
                .iter()
                .any(|a| matches!(a, Alert::GuiderNotStopped(_))),
            "{answer:?}: {alerts:?}"
        );
        // One stop was sent, and tracking off followed at once.
        assert_eq!(rig.guider.received(), ["stop"], "{answer:?}");
        assert_eq!(rig.mount.received(), ["tracking off"], "{answer:?}");
    }
}

#[test]
fn a_mount_that_turns_unknown_while_phd2_is_away_is_sent_no_stop() {
    let rig = GRig::tracking();
    rig.guider.with(|g| {
        g.stop_answer = Outcome::Refused("not connected to PHD2; nothing was sent".into());
        g.report.state = Reading::Unknown(Why::ConnectionLost);
    });
    let mut cutoff = rig.gate.cutoff(plan(), cutoff_target());
    let _ = run(&|| rig.poll(), &mut cutoff, 62);
    let before = rig.guider.received().len();
    assert!(before >= 1);
    rig.gate.connection_lost();
    // PHD2's state reads again, but the mount is unknown.
    rig.guider.with(|g| {
        g.stop_answer = Outcome::Done;
        g.report.state = ok(GuiderState::Guiding);
    });
    let alerts = run(&|| rig.poll(), &mut cutoff, 70);
    assert!(
        alerts
            .iter()
            .any(|a| matches!(a, Alert::MountUnknown { .. })),
        "{alerts:?}"
    );
    // Neither the stop nor tracking off was sent to or for an unknown mount.
    assert_eq!(rig.guider.received().len(), before);
    assert!(rig.mount.received().is_empty());
}

#[test]
fn a_motor_that_starts_again_before_the_hold_ends_is_an_alert_and_unknown() {
    let rig = GRig::tracking();
    let mut cutoff = rig.gate.cutoff(plan(), cutoff_target());
    let _ = run(&|| rig.poll(), &mut cutoff, 62);
    assert_eq!(rig.mount.received(), ["tracking off"]);
    // A guide pulse's timer ended and put the RA motor back to work.
    rig.mount
        .with(|sim| sim.report.ra_axis.motor = ok(Motor::Running));
    let alerts = run(&|| rig.poll(), &mut cutoff, 2);
    assert!(
        alerts
            .iter()
            .any(|a| matches!(a, Alert::MayStillBeMoving(_))),
        "{alerts:?}"
    );
    assert!(matches!(rig.gate.state(), State::Unknown(_)));
    // Tracking off is not repeated: it cannot stop an axis that a pulse
    // restarted, and an unknown mount is sent nothing.
    let _ = run(&|| rig.poll(), &mut cutoff, 20);
    assert_eq!(rig.mount.received(), ["tracking off"]);
    assert!(!cutoff.cut_off());
}

#[test]
fn a_motor_that_starts_after_the_cutoff_makes_the_mount_unknown_with_an_alert() {
    let rig = GRig::tracking();
    let mut cutoff = rig.gate.cutoff(plan(), cutoff_target());
    let _ = run(&|| rig.poll(), &mut cutoff, 80);
    assert!(cutoff.cut_off());
    rig.mount
        .with(|sim| sim.report.ra_axis.motor = ok(Motor::Running));
    let alerts = run(&|| rig.poll(), &mut cutoff, 2);
    assert!(
        alerts.contains(&Alert::MountUnknownAfterCutoff(Cause::Contradiction(
            postvorta_motion::Contradiction::RunningWhileTrackingOff
        ))),
        "{alerts:?}"
    );
    assert!(matches!(rig.gate.state(), State::Unknown(_)));
    assert_eq!(rig.mount.received(), ["tracking off"]);
}

#[test]
fn with_a_failing_journal_both_commands_are_still_sent_and_the_alerts_say_so() {
    let rig = GRig::tracking();
    rig.log.with(|w| w.fail_intents = true);
    let mut cutoff = rig.gate.cutoff(plan(), cutoff_target());
    let alerts = run(&|| rig.poll(), &mut cutoff, 70);
    assert_eq!(rig.guider.received(), ["stop"]);
    assert_eq!(rig.mount.received(), ["tracking off"]);
    assert!(alerts.contains(&Alert::Unrecorded(postvorta_model::StepKind::GuideStop)));
    assert!(alerts.contains(&Alert::Unrecorded(postvorta_model::StepKind::TrackingOff)));
}

#[test]
fn with_a_slow_journal_each_command_waits_two_seconds_and_then_goes() {
    let rig = GRig::tracking();
    rig.log
        .with(|w| w.hold_intents = Some(Arc::new(AtomicBool::new(false))));
    let mut cutoff = rig.gate.cutoff(plan(), cutoff_target());
    // The window begins at the 57th poll; PHD2's stop waits for the journal.
    let _ = run(&|| rig.poll(), &mut cutoff, 58);
    assert!(rig.guider.received().is_empty());
    let alerts = run(&|| rig.poll(), &mut cutoff, 2);
    assert_eq!(rig.guider.received(), ["stop"]);
    assert!(alerts.contains(&Alert::Unrecorded(postvorta_model::StepKind::GuideStop)));
    // Tracking off is not waiting for the pulses (none), only the journal.
    assert!(rig.mount.received().is_empty());
    let alerts = run(&|| rig.poll(), &mut cutoff, 3);
    assert_eq!(rig.mount.received(), ["tracking off"]);
    assert!(alerts.contains(&Alert::Unrecorded(postvorta_model::StepKind::TrackingOff)));
}

#[test]
fn a_stalled_journal_does_not_hold_tracking_off_past_limit() {
    let rig = Rig::known(true);
    rig.log.with(|w| w.stall_intents = true);
    let mut cutoff = rig.gate.cutoff(plan(), cutoff_target());
    let alerts = run(&|| rig.poll(), &mut cutoff, 125);
    assert_eq!(rig.mount.received(), ["tracking off"]);
    assert!(alerts.contains(&Alert::Unrecorded(postvorta_model::StepKind::TrackingOff)));
}

#[test]
fn an_unknown_mount_is_sent_nothing_and_the_alert_is_raised_once_per_kind() {
    let rig = GRig::tracking();
    rig.gate.connection_lost();
    let mut cutoff = rig.gate.cutoff(plan(), cutoff_target());
    let alerts = run(&|| rig.poll(), &mut cutoff, 130);
    assert!(
        alerts.iter().any(|a| matches!(
            a,
            Alert::MountUnknown {
                past_limit: false,
                ..
            }
        )),
        "{alerts:?}"
    );
    assert!(
        alerts.iter().any(|a| matches!(
            a,
            Alert::MountUnknown {
                past_limit: true,
                ..
            }
        )),
        "{alerts:?}"
    );
    // Once each, not every second.
    assert!(alerts.len() <= 2, "{alerts:?}");
    rig.guider.with(|g| assert!(g.received.is_empty()));
    assert!(rig.mount.received().is_empty());
    assert!(rig.log.steps().is_empty());
}

#[test]
fn a_mount_the_operator_confirms_after_h_max_is_cut_off_at_once() {
    let rig = GRig::tracking();
    rig.gate.connection_lost();
    let mut cutoff = rig.gate.cutoff(plan(), cutoff_target());
    let _ = run(&|| rig.poll(), &mut cutoff, 130);
    assert!(rig.mount.received().is_empty());
    // Three polls hold a full one; then the operator confirms.
    for _ in 0..3 {
        rig.poll();
    }
    let prompt = rig.gate.ask_state().unwrap();
    rig.gate.confirm_state(prompt, None).unwrap();
    let _ = run(&|| rig.poll(), &mut cutoff, 3);
    assert_eq!(rig.mount.received(), ["tracking off"]);
}

#[test]
fn once_the_cutoff_has_begun_nothing_that_moves_the_mount_is_sent_but_stop_and_tracking_off() {
    let rig = GRig::tracking();
    let mut cutoff = rig.gate.cutoff(plan(), cutoff_target());
    // Hold PHD2's stop, so the window stays open with tracking on.
    rig.guider.with(|g| g.stop_polls = usize::MAX);
    let _ = run(&|| rig.poll(), &mut cutoff, 62);
    assert!(matches!(guide(&rig), Err(Refusal::CutoffUnderway)));
    assert!(matches!(dither(&rig), Err(Refusal::CutoffUnderway)));
    assert!(matches!(
        goto_with_guider(&rig),
        Err(Refusal::CutoffUnderway)
    ));
    assert!(matches!(
        block_on(rig.gate.set_tracking(Tracking::On, None)),
        Err(Refusal::CutoffUnderway)
    ));
    assert!(rig.mount.received().is_empty());
    // The operator can still stop the mount, and turn tracking off.
    assert!(block_on(rig.gate.set_tracking(Tracking::Off, None)).is_ok());
}

#[test]
fn a_mount_already_stopped_is_confirmed_without_a_tracking_command() {
    let rig = Rig::known(false);
    let mut cutoff = rig.gate.cutoff(plan(), cutoff_target());
    let _ = run(&|| rig.poll(), &mut cutoff, 80);
    assert!(rig.mount.received().is_empty());
    assert!(cutoff.cut_off());
}

#[test]
fn an_operators_stop_during_the_window_leaves_the_pulse_timer_to_restart_the_motor() {
    let rig = Rig::known(true);
    let mut cutoff = rig.gate.cutoff(plan(), cutoff_target());
    let _ = run(&|| rig.poll(), &mut cutoff, 61);
    // Stop (abort) stops the axes; a pending pulse's timer is left running.
    let _ = block_on(rig.gate.stop(None));
    rig.mount.with(|sim| sim.halt());
    let _ = run(&|| rig.poll(), &mut cutoff, 15);
    assert!(cutoff.cut_off());
    rig.mount
        .with(|sim| sim.report.ra_axis.motor = ok(Motor::Running));
    let alerts = run(&|| rig.poll(), &mut cutoff, 2);
    assert!(matches!(rig.gate.state(), State::Unknown(_)));
    assert!(
        alerts.iter().any(|a| matches!(
            a,
            Alert::MountUnknownAfterCutoff(_) | Alert::MayStillBeMoving(_)
        )),
        "{alerts:?}"
    );
}

#[test]
fn an_exposure_is_allowed_only_if_it_and_the_margin_fit_before_the_cutoff() {
    let rig = Rig::known(true);
    let plan = plan();
    // 1083 s past the meridian after the confirming polls, the cutoff at
    // 1140 s: 57 s of H is a little under 57 s of clock, at 3590 s for each
    // hour.
    let target = cutoff_target();
    let left = rig
        .gate
        .exposure_room(&plan, target, secs(10), secs(5))
        .unwrap();
    assert!(left > secs(55) && left < secs(58), "{left:?}");
    assert!(
        rig.gate
            .exposure_room(&plan, target, secs(50), secs(5))
            .is_ok()
    );
    let refused = rig
        .gate
        .exposure_room(&plan, target, secs(56), secs(5))
        .unwrap_err();
    assert!(
        matches!(refused, Refusal::NoRoom(NoRoom::Short { .. })),
        "{refused:?}"
    );
    // Past the start of the cutoff nothing fits.
    for _ in 0..70 {
        rig.poll();
    }
    let refused = rig
        .gate
        .exposure_room(&plan, target, secs(1), secs(0))
        .unwrap_err();
    assert!(
        matches!(refused, Refusal::NoRoom(NoRoom::None)),
        "{refused:?}"
    );
}

#[test]
fn the_time_budget_refuses_an_unknown_mount_and_an_unsettled_pier_side() {
    let rig = tracking_at(3.0, 40.0, PierSide::East);
    let target = cutoff_target();
    // A pier side that is not settled makes the mount unknown, and is
    // refused, not guessed.
    rig.mount.with(|sim| sim.report.pier_side = busy());
    rig.poll();
    assert!(
        rig.gate
            .exposure_room(&plan(), target, secs(1), secs(0))
            .is_err()
    );
    let unknown = Rig::new();
    for refused in [
        unknown
            .gate
            .exposure_room(&plan(), target, secs(1), secs(0))
            .map(Some),
        unknown.gate.second_side_room(&plan(), secs(1), secs(0)),
    ] {
        assert!(
            matches!(refused, Err(Refusal::Mount(Refused::Unknown(_)))),
            "{refused:?}"
        );
    }
}

#[test]
fn a_sidereal_time_that_never_comes_is_an_alert_after_one_lead_and_nothing_is_sent() {
    let rig = Rig::new();
    rig.mount
        .with(|sim| sim.report.sidereal_time = Reading::Unknown(Why::NeverReported));
    let mut cutoff = rig.gate.cutoff(plan(), cutoff_target());
    // Not at once: the first reports take a moment.
    let alerts = run(&|| rig.poll_clock_only(), &mut cutoff, 30);
    assert!(alerts.is_empty(), "{alerts:?}");
    let alerts = run(&|| rig.poll_clock_only(), &mut cutoff, 40);
    assert_eq!(alerts, [Alert::CannotBeTimed]);
    assert!(rig.mount.received().is_empty());
    assert!(rig.log.steps().is_empty());
}

#[test]
fn a_stop_that_was_given_up_on_at_h_max_gets_an_outcome() {
    let rig = GRig::tracking();
    rig.guider.with(|g| g.stop_polls = usize::MAX);
    let mut cutoff = rig.gate.cutoff(plan(), cutoff_target());
    let _ = run(&|| rig.poll(), &mut cutoff, 80);
    // PHD2 publishes Stopped while the submitted stop is still pending: the
    // stop is carried on, not dropped.
    rig.guider.set_state(ok(GuiderState::Stopped));
    let _ = run(&|| rig.poll(), &mut cutoff, 60);
    let ends: Vec<_> = rig.log.with(|w| {
        w.outcomes
            .iter()
            .filter(|o| o.0 == StepId(0))
            .map(|o| o.1)
            .collect()
    });
    assert_eq!(rig.log.steps()[0], Step::GuideStop);
    assert_eq!(ends, [StepResult::Unknown]);
}

/// A guide that waits for its intent, then the cutoff window and a release.
#[test]
fn a_command_waiting_for_its_journal_is_withdrawn_when_the_cutoff_begins() {
    for what in ["guide", "dither", "goto", "tracking on"] {
        let rig = GRig::of(tracking_at(4.7, 40.0, PierSide::West));
        let hold = Arc::new(AtomicBool::new(false));
        rig.log.with(|w| w.hold_intents = Some(hold.clone()));
        let mut cx = Context::from_waker(Waker::noop());
        let mut pending: Pin<Box<dyn Future<Output = Result<Executed, Refusal>> + '_>> = match what
        {
            "guide" => Box::pin(rig.gate.guide(GUIDE_SETTLE, false, None)),
            "dither" => Box::pin(rig.gate.dither(3.0, GUIDE_SETTLE, None)),
            "goto" => Box::pin(rig.gate.goto(of_date(6.0, 20.0), None, None)),
            _ => Box::pin(rig.gate.set_tracking(Tracking::On, None)),
        };
        // `goto` first stops PHD2, which needs its own intent: let it pass.
        let _ = pending.as_mut().poll(&mut cx);
        // Only the intent of the command is held; the cutoff's are not.
        rig.log.with(|w| w.hold_intents = None);
        let mut cutoff = rig.gate.cutoff(plan(), cutoff_target());
        let _ = run(&|| rig.poll(), &mut cutoff, 70);
        // The cutoff was not held up by the command that waits.
        if what == "guide" || what == "dither" || what == "tracking on" {
            assert_eq!(rig.mount.received(), ["tracking off"], "{what}");
        }
        // The outcome of a refusal must not wait for the journal either.
        if what != "goto" {
            // (A go-to's own stop of PHD2 still records its end in line.)
            rig.log
                .with(|w| w.hold_outcomes = Some(Arc::new(AtomicBool::new(false))));
        }
        hold.store(true, Ordering::SeqCst);
        match pending.as_mut().poll(&mut cx) {
            Poll::Ready(Err(_)) => {}
            other => panic!("{what}: {other:?}"),
        }
        assert_eq!(rig.guider.with(|g| g.queued), 0, "{what}");
        assert_eq!(rig.mount.with(|s| s.coordinates), 0, "{what}");
        assert!(!rig.mount.received().contains(&"goto"), "{what}");
        assert!(!rig.mount.received().contains(&"tracking on"), "{what}");
    }
}

#[test]
fn a_failed_tracking_off_with_a_stalled_outcome_write_still_alerts() {
    let rig = Rig::known(true);
    rig.mount.with(|sim| {
        sim.obeys = false;
        sim.tracking_answer = Outcome::Failed("alert".to_string());
    });
    rig.log
        .with(|w| w.hold_outcomes = Some(Arc::new(AtomicBool::new(false))));
    let mut cutoff = rig.gate.cutoff(plan(), cutoff_target());
    let alerts = run(&|| rig.poll(), &mut cutoff, 70);
    assert!(
        alerts
            .iter()
            .any(|a| matches!(a, Alert::TrackingOffFailed(_))),
        "{alerts:?}"
    );
}

#[test]
fn a_stop_during_the_tracking_off_intent_wait_closes_the_intent() {
    let rig = Rig::known(true);
    rig.log
        .with(|w| w.hold_intents = Some(Arc::new(AtomicBool::new(false))));
    let mut cutoff = rig.gate.cutoff(plan(), cutoff_target());
    let _ = run(&|| rig.poll(), &mut cutoff, 58);
    assert_eq!(rig.log.steps(), [Step::TrackingOff]);
    assert!(rig.mount.received().is_empty());
    // The operator's Stop halts the mount before the intent is synced.
    rig.log.with(|w| w.hold_intents = None);
    let _ = block_on(rig.gate.stop(None));
    rig.mount.with(|sim| sim.halt());
    let _ = run(&|| rig.poll(), &mut cutoff, 3);
    assert_eq!(rig.mount.received(), ["abort"]);
    let ended: Vec<_> = rig.log.with(|w| {
        w.outcomes
            .iter()
            .filter(|o| o.0 == StepId(0))
            .map(|o| o.1)
            .collect()
    });
    assert_eq!(ended, [StepResult::Failed]);
}

#[test]
fn a_connection_lost_before_the_window_with_no_guider_is_alerted_when_it_opens_and_at_h_max() {
    let rig = Rig::known(true);
    rig.gate.connection_lost();
    let mut cutoff = rig.gate.cutoff(plan(), cutoff_target());
    let alerts = run(&|| rig.poll(), &mut cutoff, 70);
    assert!(
        alerts.iter().any(|a| matches!(
            a,
            Alert::MountUnknown {
                past_limit: false,
                ..
            }
        )),
        "{alerts:?}"
    );
    let alerts = run(&|| rig.poll(), &mut cutoff, 60);
    assert!(
        alerts.iter().any(|a| matches!(
            a,
            Alert::MountUnknown {
                past_limit: true,
                ..
            }
        )),
        "{alerts:?}"
    );
    assert!(rig.mount.received().is_empty());
    assert!(rig.log.steps().is_empty());
}

// The cutoff follows the gate's go-tos

/// A go-to of the gate that ends: expected on the west side for a target east
/// of the meridian, with the mount's sidereal time near 5 h.
fn pointed(rig: &Rig, ra: f64, side: PierSide) {
    let _ = go_to(rig, ra, 20.0, Some(side)).unwrap();
    slew_and_arrive(rig, ra, 20.0, side);
    assert_eq!(rig.gate.state(), State::Known(Phase::Tracking));
}

/// Moves the mount's sidereal time to where the target at `ra` is `h` seconds
/// past the meridian, and polls once.
fn at_hour_angle(rig: &Rig, ra: f64, h: f64) {
    rig.mount.with(|sim| sim.lst = ra + (h - 1.0) / 3600.0);
    rig.poll();
}

type Following<'g> =
    postvorta_motion::Cutoff<'g, Mount, Log, Mount, TestClock, postvorta_motion::NoGuider>;

fn tick(rig: &Rig, cutoff: &mut Following<'_>) -> Vec<Alert> {
    let mut alerts = Vec::new();
    for _ in 0..3 {
        rig.poll();
        alerts.extend(block_on(cutoff.tick()));
    }
    alerts
}

fn tracking_offs(rig: &Rig) -> usize {
    rig.mount
        .received()
        .iter()
        .filter(|sent| **sent == "tracking off")
        .count()
}

// With the plan above the cutoff begins at 1140 s past the meridian. The
// targets at 6 h and 6.5 h of right ascension are half an hour apart.

#[test]
fn after_each_go_to_the_cutoff_is_timed_for_that_target() {
    // Both orders: the one not imaged is past its limit, or far from it.
    for (first, imaged) in [(6.0, 6.5), (6.5, 6.0)] {
        let rig = tracking_at(8.0, 40.0, PierSide::West);
        let mut cutoff = rig.gate.cutoff(plan(), None);
        pointed(&rig, first, PierSide::West);
        assert!(tick(&rig, &mut cutoff).is_empty());
        pointed(&rig, imaged, PierSide::West);
        assert!(tick(&rig, &mut cutoff).is_empty());
        at_hour_angle(&rig, imaged, 1000.0);
        assert!(tick(&rig, &mut cutoff).is_empty());
        assert_eq!(tracking_offs(&rig), 0, "{first} then {imaged}");
        assert!(!rig.gate.cutoff_underway());
        at_hour_angle(&rig, imaged, 1141.0);
        assert!(tick(&rig, &mut cutoff).is_empty());
        assert_eq!(tracking_offs(&rig), 1, "{first} then {imaged}");
        assert!(rig.gate.cutoff_underway());
    }
}

#[test]
fn a_target_given_for_the_cutoff_gives_way_to_the_first_go_to_that_ends() {
    let rig = tracking_at(8.0, 40.0, PierSide::West);
    let mut cutoff = rig.gate.cutoff(plan(), of_date(4.0, 40.0));
    pointed(&rig, 6.0, PierSide::West);
    // Well past the given target's limit, and before the one pointed at.
    at_hour_angle(&rig, 6.0, 100.0);
    assert!(tick(&rig, &mut cutoff).is_empty());
    assert_eq!(tracking_offs(&rig), 0);
}

#[test]
fn during_a_go_to_the_earlier_limit_holds_and_the_new_one_from_its_end() {
    // 6 h of right ascension is furthest past the meridian of the two: once
    // as the target being left, once as the one being slewed to.
    for (from, to) in [(6.0, 6.5), (6.5, 6.0)] {
        let rig = tracking_at(8.0, 40.0, PierSide::West);
        let mut cutoff = rig.gate.cutoff(plan(), None);
        pointed(&rig, from, PierSide::West);
        assert!(tick(&rig, &mut cutoff).is_empty());
        let _ = go_to(&rig, to, 20.0, None).unwrap();
        rig.mount.with(Sim::slew);
        at_hour_angle(&rig, 6.0, 1141.0);
        assert!(tick(&rig, &mut cutoff).is_empty());
        assert_eq!(rig.gate.cutoff_underway(), from == 6.0, "{from} to {to}");
        // Nothing is sent over a go-to that is under way.
        assert_eq!(tracking_offs(&rig), 0);
        rig.mount.with(|sim| sim.arrive(to, 20.0, PierSide::West));
        let _ = tick(&rig, &mut cutoff);
        // A deadline it began with stays, wherever the go-to ended.
        assert_eq!(tracking_offs(&rig), 1, "{from} to {to}");
    }
}

#[test]
fn after_a_stop_mid_slew_and_a_confirmation_the_reported_position_counts() {
    // The mount is found between the two targets, and short of both.
    for (from, to) in [(6.0, 6.5), (6.5, 6.0)] {
        let rig = tracking_at(8.0, 40.0, PierSide::West);
        let mut cutoff = rig.gate.cutoff(plan(), None);
        pointed(&rig, from, PierSide::West);
        let _ = go_to(&rig, to, 20.0, None).unwrap();
        rig.mount.with(Sim::slew);
        assert!(tick(&rig, &mut cutoff).is_empty());
        let _ = block_on(rig.gate.stop(None));
        // The operator confirms the mount, found tracking.
        rig.gate.connection_lost();
        rig.mount.with(|sim| sim.arrive(7.0, 20.0, PierSide::West));
        rig.confirm();
        assert!(tick(&rig, &mut cutoff).is_empty());
        at_hour_angle(&rig, 6.0, 1141.0);
        assert!(tick(&rig, &mut cutoff).is_empty());
        assert_eq!(tracking_offs(&rig), 0, "{from} to {to}");
        at_hour_angle(&rig, 7.0, 1141.0);
        let _ = tick(&rig, &mut cutoff);
        assert_eq!(tracking_offs(&rig), 1, "{from} to {to}");
    }
}

#[test]
fn a_go_to_that_fails_keeps_both_limits_for_the_alert_and_sends_nothing_while_unknown() {
    // 6 h of right ascension is furthest past the meridian of the two: once
    // as the target that was left, once as the one never reached.
    for (from, to) in [(6.0, 6.5), (6.5, 6.0)] {
        let rig = tracking_at(8.0, 40.0, PierSide::West);
        let mut cutoff = rig.gate.cutoff(plan(), None);
        pointed(&rig, from, PierSide::West);
        assert!(tick(&rig, &mut cutoff).is_empty());
        rig.mount
            .with(|sim| sim.goto_answer = Outcome::Failed("alert".into()));
        let _ = go_to(&rig, to, 20.0, None).unwrap();
        rig.unknown_cause();
        at_hour_angle(&rig, 6.0, 1141.0);
        let alerts = tick(&rig, &mut cutoff);
        assert!(
            matches!(alerts[..], [Alert::MountUnknown { .. }]),
            "{alerts:?}"
        );
        assert_eq!(tracking_offs(&rig), 0);
        // The operator finds the mount tracking at 6 h and confirms it.
        rig.mount.with(|sim| sim.arrive(6.0, 20.0, PierSide::West));
        rig.confirm();
        let _ = tick(&rig, &mut cutoff);
        assert_eq!(tracking_offs(&rig), 1, "{from} to {to}");
    }
}

#[test]
fn a_go_to_that_was_not_sent_leaves_the_limit_where_it_was() {
    let rig = tracking_at(8.0, 40.0, PierSide::West);
    let mut cutoff = rig.gate.cutoff(plan(), None);
    pointed(&rig, 6.5, PierSide::West);
    // Refused before it is begun: a side change nobody approved.
    assert!(go_to(&rig, 4.0, 20.0, None).is_err());
    at_hour_angle(&rig, 6.5, 1141.0);
    assert!(tick(&rig, &mut cutoff).is_empty());
    assert_eq!(tracking_offs(&rig), 1);
}

#[test]
fn a_target_reported_on_the_second_side_has_no_first_side_limit() {
    let rig = tracking_at(8.0, 40.0, PierSide::West);
    let mut cutoff = rig.gate.cutoff(plan(), None);
    // 4 h of right ascension is an hour past the meridian: the east side.
    // The mount reports west while it slews there, and nothing begins.
    let _ = go_to(&rig, 4.0, 20.0, Some(PierSide::East)).unwrap();
    rig.mount.with(Sim::slew);
    assert!(tick(&rig, &mut cutoff).is_empty());
    assert!(!rig.gate.cutoff_underway());
    rig.mount.with(|sim| sim.arrive(4.0, 20.0, PierSide::East));
    assert!(tick(&rig, &mut cutoff).is_empty());
    assert!(!rig.gate.cutoff_underway());

    // Nor on the way back, when the side changes before the go-to ends.
    let _ = go_to(&rig, 6.0, 20.0, Some(PierSide::West)).unwrap();
    rig.mount.with(Sim::slew);
    rig.mount
        .with(|sim| sim.report.pier_side = ok(PierSide::West));
    assert!(tick(&rig, &mut cutoff).is_empty());
    assert!(!rig.gate.cutoff_underway());
    assert_eq!(tracking_offs(&rig), 0);
}

#[test]
fn a_go_to_expected_east_that_ends_west_is_cut_off_once_the_mount_is_confirmed() {
    let rig = tracking_at(8.0, 40.0, PierSide::West);
    let mut cutoff = rig.gate.cutoff(plan(), None);
    let _ = go_to(&rig, 4.0, 20.0, Some(PierSide::East)).unwrap();
    slew_and_arrive(&rig, 4.0, 20.0, PierSide::West);
    assert_eq!(rig.unknown_cause(), Cause::WrongArrival(Miss::Side));
    let alerts = tick(&rig, &mut cutoff);
    assert!(
        matches!(alerts[..], [Alert::MountUnknown { .. }]),
        "{alerts:?}"
    );
    assert_eq!(tracking_offs(&rig), 0);
    rig.confirm();
    let _ = tick(&rig, &mut cutoff);
    assert_eq!(tracking_offs(&rig), 1);
}

#[test]
fn a_pier_side_that_is_not_settled_leaves_the_first_side_limit_in_force() {
    // Confirmed again on the east side the mount is exempt as before; found
    // on the west side it is cut off.
    for (found, sent) in [(PierSide::East, 0), (PierSide::West, 1)] {
        let rig = tracking_at(8.0, 40.0, PierSide::West);
        let mut cutoff = rig.gate.cutoff(plan(), None);
        pointed(&rig, 4.0, PierSide::East);
        assert!(tick(&rig, &mut cutoff).is_empty());
        assert!(!rig.gate.cutoff_underway());
        // Such a reading makes the mount unknown too: the cutoff is due,
        // with an alert, and nothing is sent.
        rig.mount.with(|sim| sim.report.pier_side = busy());
        let alerts = tick(&rig, &mut cutoff);
        assert!(
            matches!(alerts[..], [Alert::MountUnknown { .. }]),
            "{alerts:?}"
        );
        rig.unknown_cause();
        assert_eq!(tracking_offs(&rig), 0);
        rig.mount.with(|sim| sim.report.pier_side = ok(found));
        rig.confirm();
        let _ = tick(&rig, &mut cutoff);
        assert_eq!(tracking_offs(&rig), sent, "{found:?}");
    }
}

#[test]
fn the_cutoff_goes_by_the_target_and_not_the_corrected_coordinates() {
    let rig = tracking_at(8.0, 40.0, PierSide::West);
    let mut cutoff = rig.gate.cutoff(plan(), None);
    let _ = block_on(rig.gate.goto_toward_while(
        of_date(6.0, 20.0),
        of_date(6.1, 20.0),
        None,
        None,
        &|| true,
    ))
    .unwrap();
    slew_and_arrive(&rig, 6.1, 20.0, PierSide::West);
    at_hour_angle(&rig, 6.0, 1141.0);
    assert!(tick(&rig, &mut cutoff).is_empty());
    assert_eq!(tracking_offs(&rig), 1);
}

// With no target the gate can trust, the mount's reported right ascension
// stands in for one (ADR 0044).

#[test]
fn a_confirmed_mount_with_no_go_to_is_cut_off_at_the_limit_of_its_reported_position() {
    let rig = tracking_at(6.0, 40.0, PierSide::West);
    let mut cutoff = rig.gate.cutoff(plan(), None);
    at_hour_angle(&rig, 6.0, 1000.0);
    assert!(tick(&rig, &mut cutoff).is_empty());
    assert!(rig.mount.received().is_empty());
    at_hour_angle(&rig, 6.0, 1141.0);
    assert!(tick(&rig, &mut cutoff).is_empty());
    assert_eq!(rig.mount.received(), ["tracking off"]);
    assert!(rig.gate.cutoff_underway());
}

#[test]
fn a_mount_that_was_never_confirmed_gets_nothing_whatever_it_reports() {
    let rig = Rig::new();
    rig.mount.with(|sim| sim.arrive(3.0, 40.0, PierSide::West));
    let mut cutoff = rig.gate.cutoff(plan(), None);
    assert!(tick(&rig, &mut cutoff).is_empty());
    assert!(!rig.gate.cutoff_underway());
    assert!(rig.mount.received().is_empty());
    assert!(rig.log.steps().is_empty());
}

#[test]
fn after_unknown_then_confirmed_the_reported_position_counts_and_not_the_earlier_target() {
    // Moved by hand while unknown: once to a position whose limit comes
    // later than the earlier target's, once to one whose limit comes sooner.
    for (target, moved) in [(6.0, 6.5), (6.5, 6.0)] {
        let rig = tracking_at(8.0, 40.0, PierSide::West);
        let mut cutoff = rig.gate.cutoff(plan(), None);
        pointed(&rig, target, PierSide::West);
        assert!(tick(&rig, &mut cutoff).is_empty());
        rig.gate.connection_lost();
        rig.mount
            .with(|sim| sim.arrive(moved, 20.0, PierSide::West));
        rig.confirm();
        // 6 h is the first of the two to reach the limit.
        at_hour_angle(&rig, 6.0, 1141.0);
        assert!(tick(&rig, &mut cutoff).is_empty());
        assert_eq!(tracking_offs(&rig), usize::from(moved == 6.0), "{moved}");
        at_hour_angle(&rig, 6.5, 1141.0);
        let _ = tick(&rig, &mut cutoff);
        assert_eq!(tracking_offs(&rig), 1, "{moved}");
    }
}

#[test]
fn a_cutoff_that_falls_due_while_unknown_is_judged_again_when_the_mount_is_confirmed() {
    // The target given for the cutoff, and one of a go-to.
    for given in [true, false] {
        let rig = tracking_at(6.0, 20.0, PierSide::West);
        let mut cutoff = rig.gate.cutoff(plan(), given.then(|| of_date(6.0, 20.0)));
        if !given {
            pointed(&rig, 6.0, PierSide::West);
        }
        assert!(tick(&rig, &mut cutoff).is_empty());
        rig.gate.connection_lost();
        at_hour_angle(&rig, 6.0, 1141.0);
        let alerts = tick(&rig, &mut cutoff);
        assert!(
            matches!(alerts[..], [Alert::MountUnknown { .. }]),
            "{alerts:?}"
        );
        assert!(rig.mount.received().iter().all(|sent| *sent == "goto"));
        // Moved by hand short of the limit.
        rig.mount.with(|sim| sim.arrive(7.0, 20.0, PierSide::West));
        rig.confirm();
        assert!(tick(&rig, &mut cutoff).is_empty());
        assert!(!rig.gate.cutoff_underway());
        assert_eq!(tracking_offs(&rig), 0, "{given}");
        at_hour_angle(&rig, 7.0, 1141.0);
        let _ = tick(&rig, &mut cutoff);
        assert_eq!(tracking_offs(&rig), 1, "{given}");
    }
}

#[test]
fn a_target_dropped_by_a_confirmation_does_not_come_back_when_the_mount_is_unknown_again() {
    let rig = tracking_at(8.0, 40.0, PierSide::West);
    let mut cutoff = rig.gate.cutoff(plan(), of_date(6.0, 20.0));
    rig.gate.connection_lost();
    rig.confirm();
    assert!(tick(&rig, &mut cutoff).is_empty());
    rig.gate.connection_lost();
    at_hour_angle(&rig, 6.0, 1141.0);
    assert!(tick(&rig, &mut cutoff).is_empty());
    assert!(rig.mount.received().is_empty());
}

#[test]
fn each_unknown_mount_that_the_cutoff_falls_due_on_is_said() {
    let rig = tracking_at(6.0, 40.0, PierSide::West);
    let mut cutoff = rig.gate.cutoff(plan(), None);
    for ra in [6.0, 6.5] {
        rig.mount.with(|sim| sim.arrive(ra, 40.0, PierSide::West));
        if ra != 6.0 {
            rig.confirm();
        }
        assert!(tick(&rig, &mut cutoff).is_empty());
        rig.gate.connection_lost();
        at_hour_angle(&rig, ra, 1141.0);
        let alerts = tick(&rig, &mut cutoff);
        assert!(
            matches!(alerts[..], [Alert::MountUnknown { .. }]),
            "{ra}: {alerts:?}"
        );
    }
    assert!(rig.mount.received().is_empty());
}

#[test]
fn a_reported_position_that_is_not_settled_does_not_lift_the_limit_and_nothing_is_sent() {
    for reading in [busy(), Reading::Unknown(Why::Stale)] {
        let rig = tracking_at(6.0, 40.0, PierSide::West);
        let mut cutoff = rig.gate.cutoff(plan(), None);
        assert!(tick(&rig, &mut cutoff).is_empty());
        rig.mount.with(|sim| sim.report.position = reading.clone());
        rig.poll();
        rig.unknown_cause();
        // The limit of the position last read stays, and is said to be due.
        at_hour_angle(&rig, 6.0, 1141.0);
        let alerts = tick(&rig, &mut cutoff);
        assert!(
            matches!(alerts[..], [Alert::MountUnknown { .. }]),
            "{reading:?}: {alerts:?}"
        );
        assert!(rig.mount.received().is_empty());
        assert!(rig.log.steps().is_empty());
    }
}

#[test]
fn during_a_go_to_from_a_mount_with_no_target_the_position_it_left_counts() {
    let rig = tracking_at(6.0, 40.0, PierSide::West);
    let mut cutoff = rig.gate.cutoff(plan(), None);
    assert!(tick(&rig, &mut cutoff).is_empty());
    let _ = go_to(&rig, 6.5, 20.0, None).unwrap();
    rig.mount.with(Sim::slew);
    at_hour_angle(&rig, 6.0, 1141.0);
    assert!(tick(&rig, &mut cutoff).is_empty());
    assert!(rig.gate.cutoff_underway());
    assert_eq!(tracking_offs(&rig), 0);
    rig.mount.with(|sim| sim.arrive(6.5, 20.0, PierSide::West));
    let _ = tick(&rig, &mut cutoff);
    assert_eq!(tracking_offs(&rig), 1);
}

#[test]
fn a_mount_that_does_not_track_has_no_limit_from_its_position_until_it_does() {
    // The mock mount, stopped, reads an hour past the meridian.
    let rig = Rig::known(false);
    let mut cutoff = rig.gate.cutoff(plan(), None);
    assert!(tick(&rig, &mut cutoff).is_empty());
    assert!(!rig.gate.cutoff_underway());
    assert!(rig.mount.received().is_empty());
    let _ = tracking(&rig, Tracking::On).unwrap();
    assert!(tick(&rig, &mut cutoff).is_empty());
    assert_eq!(rig.mount.received(), ["tracking on", "tracking off"]);
}

// 4 h of right ascension is an hour past the meridian, well past the
// first-side limit.

#[test]
fn a_confirmed_mount_on_the_east_side_is_exempt_with_no_go_to() {
    // With no target, and with one given to the cutoff.
    for given in [None, Some(of_date(4.0, 20.0))] {
        let rig = tracking_at(4.0, 20.0, PierSide::East);
        let mut cutoff = rig.gate.cutoff(plan(), given);
        assert!(tick(&rig, &mut cutoff).is_empty());
        assert!(!rig.gate.cutoff_underway(), "{given:?}");
        assert!(rig.mount.received().is_empty(), "{given:?}");
        // A go-to is not refused, nor cut off while it is under way.
        let _ = go_to(&rig, 3.8, 20.0, None).unwrap();
        rig.mount.with(Sim::slew);
        assert!(tick(&rig, &mut cutoff).is_empty());
        rig.mount.with(|sim| sim.arrive(3.8, 20.0, PierSide::East));
        assert!(tick(&rig, &mut cutoff).is_empty());
        assert!(!rig.gate.cutoff_underway());
        assert_eq!(tracking_offs(&rig), 0);
    }
}

#[test]
fn a_confirmed_mount_on_the_west_side_past_the_limit_with_no_go_to_is_cut_off() {
    let rig = tracking_at(4.0, 20.0, PierSide::West);
    let mut cutoff = rig.gate.cutoff(plan(), None);
    assert!(tick(&rig, &mut cutoff).is_empty());
    assert!(rig.gate.cutoff_underway());
    assert_eq!(rig.mount.received(), ["tracking off"]);
}

#[test]
fn an_east_side_that_is_no_longer_read_does_not_exempt_the_mount() {
    // The pier side, then the position, with a go-to that ended and without.
    for (side_lost, arrived) in [(true, false), (true, true), (false, false), (false, true)] {
        let rig = tracking_at(4.0, 20.0, PierSide::East);
        let mut cutoff = rig.gate.cutoff(plan(), None);
        if arrived {
            pointed(&rig, 3.8, PierSide::East);
        }
        assert!(tick(&rig, &mut cutoff).is_empty());
        rig.mount.with(|sim| {
            if side_lost {
                sim.report.pier_side = Reading::Unknown(Why::Stale);
            } else {
                sim.report.position = Reading::Unknown(Why::Stale);
            }
        });
        let alerts = tick(&rig, &mut cutoff);
        assert!(
            matches!(alerts[..], [Alert::MountUnknown { .. }]),
            "{side_lost} {arrived}: {alerts:?}"
        );
        rig.unknown_cause();
        assert_eq!(tracking_offs(&rig), 0);
        assert!(!rig.gate.cutoff_underway());
    }
}

/// Issue #554: while the mount is unknown nothing is awaited of the cutoff,
/// so it is not said to be still to come. It is again once the mount is
/// confirmed, and tracking off is sent only then.
#[test]
fn an_unknown_mount_before_tracking_off_is_not_said_to_be_still_to_come() {
    let rig = tracking_at(6.0, 40.0, PierSide::West);
    let mut cutoff = rig.gate.cutoff(plan(), None);
    assert!(rig.gate.cutoff_said().is_none());
    // A pulse under way holds tracking off back.
    rig.mount.with(|sim| sim.report.guide_we = busy());
    at_hour_angle(&rig, 6.0, 1141.0);
    let _ = tick(&rig, &mut cutoff);
    let said = |rig: &Rig| rig.gate.cutoff_said().unwrap().tracking_off;
    assert_eq!(said(&rig), TrackingOff::Pending);

    rig.gate.connection_lost();
    let _ = tick(&rig, &mut cutoff);
    assert_eq!(said(&rig), TrackingOff::NotConfirmed);
    // Only what is said changes: the cutoff itself is still under way.
    let cut = rig.gate.cutoff_report().unwrap();
    assert_eq!(cut.tracking_off, TrackingOff::Pending);
    assert!(rig.mount.received().is_empty());

    rig.mount
        .with(|sim| sim.report.guide_we = idle(postvorta_model::NoPulse));
    rig.confirm();
    assert_eq!(said(&rig), TrackingOff::Pending);
    let _ = tick(&rig, &mut cutoff);
    assert_eq!(rig.mount.received(), ["tracking off"]);
}

#[test]
fn turning_tracking_off_on_the_east_side_does_not_open_the_window() {
    let rig = tracking_at(4.0, 20.0, PierSide::East);
    let mut cutoff = rig.gate.cutoff(plan(), None);
    assert!(tick(&rig, &mut cutoff).is_empty());
    rig.mount.with(|sim| sim.obeys = false);
    let _ = tracking(&rig, Tracking::Off).unwrap();
    assert_eq!(rig.gate.state(), State::Known(Phase::Stopping));
    assert!(tick(&rig, &mut cutoff).is_empty());
    assert!(!rig.gate.cutoff_underway());
}

// The limit on the second side of the pier (ADR 0037). With the plan above the
// cutoff begins at 7140 s past the meridian and tracking is off by 7200 s. The
// mount's sidereal time is 5 h, so 4 h of right ascension is an hour past it.

fn second_side_cut_off(rig: &Rig) -> bool {
    rig.gate
        .cutoff_report()
        .is_some_and(|cut| cut.side == PierSide::East)
}

#[test]
fn at_the_second_side_limit_a_known_mount_gets_the_coordinated_cutoff() {
    let rig = tracking_guided_at(4.0, 20.0, PierSide::East);
    rig.mount.with(|sim| sim.report.guide_we = busy());
    let mut cutoff = rig.gate.cutoff(plan(), None);
    rig.mount.with(|sim| sim.lst = 4.0 + 7100.0 / 3600.0);
    let alerts = run(&|| rig.poll(), &mut cutoff, 20);
    assert!(alerts.is_empty(), "{alerts:?}");
    rig.nothing_happened();
    let SecondSide::Watched {
        hour_angle,
        h_end,
        left: Some(left),
    } = rig.gate.second_side()
    else {
        panic!("{:?}", rig.gate.second_side());
    };
    assert_eq!(h_end, secs(7200));
    assert!((hour_angle.hours().get() - 7120.0 / 3600.0).abs() < 0.01);
    assert!(left > secs(10) && left < secs(30), "{left:?}");

    // PHD2 first, then the pulses are waited for, then tracking off.
    let alerts = run(&|| rig.poll(), &mut cutoff, 30);
    assert!(alerts.is_empty(), "{alerts:?}");
    assert_eq!(rig.guider.received(), ["stop"]);
    assert!(rig.mount.received().is_empty());
    rig.mount
        .with(|sim| sim.report.guide_we = idle(postvorta_model::NoPulse));
    let _ = run(&|| rig.poll(), &mut cutoff, 1);
    assert_eq!(rig.mount.received(), ["tracking off"]);
    assert_eq!(rig.log.steps(), [Step::GuideStop, Step::TrackingOff]);
    assert!(rig.log.with(|w| w.intents.iter().all(|i| i.cutoff)));
    let cut = rig.gate.cutoff_report().unwrap();
    assert_eq!(cut.side, PierSide::East);
    assert_eq!(cut.tracking_off, TrackingOff::Pending);

    let alerts = run(&|| rig.poll(), &mut cutoff, 10);
    assert!(alerts.is_empty(), "{alerts:?}");
    assert!(cutoff.cut_off());
    let cut = rig.gate.cutoff_report().unwrap();
    assert_eq!(cut.tracking_off, TrackingOff::Confirmed);
    assert!(!cut.guider_unconfirmed && !cut.unrecorded);
    assert_eq!(rig.gate.second_side(), SecondSide::CutOff(cut));
    let said = rig.gate.second_side().to_string();
    assert!(
        said.contains("second side") && said.contains("tracking was confirmed off"),
        "{said}"
    );
    assert_eq!(rig.mount.received(), ["tracking off"]);
}

#[test]
fn tracking_off_is_sent_by_h_end_with_phd2_hanging_and_the_journal_failing() {
    let rig = tracking_guided_at(4.0, 20.0, PierSide::East);
    rig.guider.with(|g| g.stop_polls = usize::MAX);
    rig.log.with(|w| w.fail_intents = true);
    let mut cutoff = rig.gate.cutoff(plan(), None);
    rig.mount.with(|sim| sim.lst = 4.0 + 7135.0 / 3600.0);
    let _ = run(&|| rig.poll(), &mut cutoff, 40);
    assert!(rig.mount.received().is_empty());
    let alerts = run(&|| rig.poll(), &mut cutoff, 40);
    assert_eq!(rig.mount.received(), ["tracking off"]);
    assert!(alerts.contains(&Alert::Unrecorded(postvorta_model::StepKind::TrackingOff)));
    let _ = run(&|| rig.poll(), &mut cutoff, 10);
    let cut = rig.gate.cutoff_report().unwrap();
    assert!(cut.guider_unconfirmed && cut.unrecorded, "{cut:?}");
    let said = cut.to_string();
    assert!(
        said.contains("PHD2 did not confirm") && said.contains("could not be recorded"),
        "{said}"
    );
}

#[test]
fn at_the_second_side_limit_an_unknown_mount_gets_only_an_alert() {
    let rig = tracking_guided_at(4.0, 20.0, PierSide::East);
    let mut cutoff = rig.gate.cutoff(plan(), None);
    assert!(run(&|| rig.poll(), &mut cutoff, 3).is_empty());
    rig.gate.connection_lost();
    rig.mount.with(|sim| sim.lst = 4.0 + 7135.0 / 3600.0);
    let alerts = run(&|| rig.poll(), &mut cutoff, 80);
    assert!(
        alerts.iter().any(|a| matches!(
            a,
            Alert::MountUnknown {
                past_limit: true,
                ..
            }
        )),
        "{alerts:?}"
    );
    rig.nothing_happened();
    let seen = rig.gate.second_side();
    assert!(
        matches!(seen, SecondSide::Unlimited(Unlimited::MountUnknown(_))),
        "{seen:?}"
    );
    assert!(seen.to_string().contains("will not stop tracking"));

    // Confirmed past the limit, it is cut off at once.
    for _ in 0..3 {
        rig.poll();
    }
    let prompt = rig.gate.ask_state().unwrap();
    rig.gate.confirm_state(prompt, None).unwrap();
    let _ = run(&|| rig.poll(), &mut cutoff, 1);
    assert_eq!(rig.mount.received(), ["tracking off"]);
}

#[test]
fn a_missing_reading_on_the_second_side_makes_the_mount_unknown_and_nothing_is_sent() {
    for which in ["position", "pier side"] {
        let rig = tracking_at(4.0, 20.0, PierSide::East);
        let mut cutoff = rig.gate.cutoff(plan(), None);
        assert!(tick(&rig, &mut cutoff).is_empty());
        rig.mount.with(|sim| {
            if which == "position" {
                sim.report.position = Reading::Unknown(Why::Stale);
            } else {
                sim.report.pier_side = Reading::Unknown(Why::Stale);
            }
        });
        at_hour_angle(&rig, 4.0, 7201.0);
        let alerts = tick(&rig, &mut cutoff);
        assert!(
            matches!(alerts[..], [Alert::MountUnknown { .. }]),
            "{which}: {alerts:?}"
        );
        rig.unknown_cause();
        nothing_happened(&rig);
    }
}

#[test]
fn the_second_side_is_timed_from_the_last_go_to_and_without_one_from_the_reports() {
    // The corrected coordinates are 0.1 h of right ascension from the target.
    let rig = tracking_at(8.0, 40.0, PierSide::West);
    let mut cutoff = rig.gate.cutoff(plan(), None);
    let _ = block_on(rig.gate.goto_toward_while(
        of_date(4.0, 20.0),
        of_date(4.1, 20.0),
        Some(PierSide::East),
        None,
        &|| true,
    ))
    .unwrap();
    slew_and_arrive(&rig, 4.1, 20.0, PierSide::East);
    at_hour_angle(&rig, 4.0, 7000.0);
    assert!(tick(&rig, &mut cutoff).is_empty());
    assert_eq!(tracking_offs(&rig), 0);
    at_hour_angle(&rig, 4.0, 7141.0);
    let _ = tick(&rig, &mut cutoff);
    assert_eq!(tracking_offs(&rig), 1);

    // Unknown since, and found elsewhere: the target no longer counts.
    let rig = tracking_at(8.0, 40.0, PierSide::West);
    let mut cutoff = rig.gate.cutoff(plan(), None);
    pointed(&rig, 4.0, PierSide::East);
    rig.gate.connection_lost();
    rig.mount.with(|sim| sim.arrive(4.5, 20.0, PierSide::East));
    rig.confirm();
    at_hour_angle(&rig, 4.0, 7141.0);
    assert!(tick(&rig, &mut cutoff).is_empty());
    assert_eq!(tracking_offs(&rig), 0);
    at_hour_angle(&rig, 4.5, 7141.0);
    let _ = tick(&rig, &mut cutoff);
    assert_eq!(tracking_offs(&rig), 1);
}

#[test]
fn the_second_side_deadline_does_not_wait_for_a_further_report() {
    let rig = tracking_at(4.0, 20.0, PierSide::East);
    let mut cutoff = rig.gate.cutoff(plan(), None);
    at_hour_angle(&rig, 4.0, 7134.0);
    assert!(tick(&rig, &mut cutoff).is_empty());
    assert_eq!(tracking_offs(&rig), 0);
    // Short of the status timeout, with no new report: the clock alone.
    for _ in 0..4 {
        rig.poll_clock_only();
        let _ = block_on(cutoff.tick());
    }
    assert_eq!(rig.mount.received(), ["tracking off"]);
}

#[test]
fn a_mount_stopped_on_the_second_side_is_sent_nothing_until_it_tracks() {
    let rig = tracking_at(4.0, 20.0, PierSide::East);
    let mut cutoff = rig.gate.cutoff(plan(), None);
    let _ = tracking(&rig, Tracking::Off).unwrap();
    assert!(tick(&rig, &mut cutoff).is_empty());
    assert_eq!(rig.gate.state(), State::Known(Phase::Stopped));
    at_hour_angle(&rig, 4.0, 7500.0);
    assert!(tick(&rig, &mut cutoff).is_empty());
    assert!(!rig.gate.cutoff_underway());
    assert_eq!(rig.gate.second_side(), SecondSide::NotThere);
    assert_eq!(rig.mount.received(), ["tracking off"]);
}

#[test]
fn nothing_that_starts_motion_follows_the_second_side_cutoff_also_after_a_confirmation() {
    let rig = tracking_guided_at(4.0, 20.0, PierSide::East);
    let mut cutoff = rig.gate.cutoff(plan(), None);
    rig.mount.with(|sim| sim.lst = 4.0 + 7141.0 / 3600.0);
    let _ = run(&|| rig.poll(), &mut cutoff, 20);
    assert!(cutoff.cut_off());
    let refused = |rig: &GRig| {
        for refusal in [
            guide(rig).unwrap_err(),
            dither(rig).unwrap_err(),
            goto_with_guider(rig).unwrap_err(),
            block_on(rig.gate.set_tracking(Tracking::On, None)).unwrap_err(),
        ] {
            assert_eq!(refusal, Refusal::CutoffUnderway);
        }
    };
    refused(&rig);
    assert_eq!(rig.mount.received(), ["tracking off"]);

    // The operator finds it tracking again and confirms: the limit is checked
    // at once, and what is sent only stops.
    rig.gate.connection_lost();
    rig.mount.with(|sim| sim.arrive(4.0, 20.0, PierSide::East));
    for _ in 0..3 {
        rig.poll();
    }
    let prompt = rig.gate.ask_state().unwrap();
    rig.gate.confirm_state(prompt, None).unwrap();
    let _ = run(&|| rig.poll(), &mut cutoff, 15);
    assert_eq!(rig.mount.received(), ["tracking off", "tracking off"]);
    assert_eq!(rig.gate.cutoff_report().unwrap().number, 2);
    assert!(cutoff.cut_off());
    refused(&rig);
}

#[test]
fn a_go_to_from_the_second_side_keeps_its_limit_until_it_ends() {
    let rig = tracking_at(4.0, 20.0, PierSide::East);
    let mut cutoff = rig.gate.cutoff(plan(), None);
    assert!(tick(&rig, &mut cutoff).is_empty());
    let _ = go_to(&rig, 6.0, 20.0, Some(PierSide::West)).unwrap();
    rig.mount.with(Sim::slew);
    at_hour_angle(&rig, 4.0, 7141.0);
    assert!(tick(&rig, &mut cutoff).is_empty());
    assert!(second_side_cut_off(&rig));
    // Nothing is sent over a go-to that is under way.
    assert_eq!(tracking_offs(&rig), 0);
    rig.mount.with(|sim| sim.arrive(6.0, 20.0, PierSide::West));
    let _ = tick(&rig, &mut cutoff);
    assert_eq!(tracking_offs(&rig), 1);
}

#[test]
fn a_go_to_ending_on_the_second_side_at_or_past_the_limit_is_refused() {
    let rig = tracking_at(8.0, 40.0, PierSide::West);
    rig.gate.set_plan(plan());
    // 7145 s past the meridian.
    let past = of_date(5.0 - 7145.0 / 3600.0, 20.0);
    let refusal = Refusal::Goto(GotoRefusal::SecondSideLimit);
    assert_eq!(rig.gate.predict(past).unwrap_err(), refusal);
    let refused = block_on(rig.gate.goto(past, Some(PierSide::East), None)).unwrap_err();
    assert_eq!(refused, refusal);
    assert!(!refused.to_string().contains(char::is_numeric), "{refused}");
    nothing_happened(&rig);

    // Short of it, the same go-to is sent.
    let before = of_date(5.0 - 7100.0 / 3600.0, 20.0);
    assert!(rig.gate.predict(before).is_ok());
    let _ = block_on(rig.gate.goto(before, Some(PierSide::East), None)).unwrap();
    assert_eq!(rig.mount.received(), ["goto"]);

    // An unknown mount is refused as unknown, whatever the target.
    let unknown = Rig::new();
    unknown.gate.set_plan(plan());
    for target in [past, before] {
        let refused = block_on(unknown.gate.goto(target, Some(PierSide::East), None));
        assert!(matches!(refused, Err(Refusal::Mount(_))), "{refused:?}");
    }
    nothing_happened(&unknown);
}

#[test]
fn a_target_that_reaches_the_second_side_limit_while_the_intent_is_written_is_not_sent() {
    let rig = tracking_at(8.0, 40.0, PierSide::West);
    rig.gate.set_plan(plan());
    let hold = Arc::new(AtomicBool::new(false));
    rig.log.with(|w| w.hold_intents = Some(hold.clone()));
    let target = of_date(5.0 - 7100.0 / 3600.0, 20.0);
    let mut cx = Context::from_waker(Waker::noop());
    let mut pending = pin!(rig.gate.goto(target, Some(PierSide::East), None));
    assert!(pending.as_mut().poll(&mut cx).is_pending());
    for _ in 0..60 {
        rig.poll();
    }
    hold.store(true, Ordering::SeqCst);
    let Poll::Ready(Err(refused)) = pending.as_mut().poll(&mut cx) else {
        panic!("the go-to was not refused");
    };
    assert_eq!(refused, Refusal::Goto(GotoRefusal::SecondSideLimit));
    assert!(rig.mount.received().is_empty());
}

#[test]
fn on_the_second_side_an_exposure_has_to_end_before_the_cutoff() {
    let rig = tracking_at(4.0, 20.0, PierSide::East);
    let plan = plan();
    // About 57 s before the cutoff begins, from the reported position.
    rig.mount.with(|sim| sim.lst = 4.0 + 7082.0 / 3600.0);
    rig.poll();
    let left = rig
        .gate
        .second_side_room(&plan, secs(50), secs(5))
        .unwrap()
        .unwrap();
    assert!(left > secs(55) && left < secs(59), "{left:?}");
    let refused = rig
        .gate
        .second_side_room(&plan, secs(55), secs(5))
        .unwrap_err();
    assert!(
        matches!(refused, Refusal::NoRoom(NoRoom::Short { .. })),
        "{refused:?}"
    );
    // The first side's target, long before the meridian, changes nothing.
    assert!(
        rig.gate
            .exposure_room(&plan, of_date(8.0, 20.0), secs(55), secs(5))
            .is_err()
    );
    // A mount that no longer tracks is held to the same.
    let _ = tracking(&rig, Tracking::Off).unwrap();
    rig.poll();
    assert!(rig.gate.second_side_room(&plan, secs(55), secs(5)).is_err());
    // On the west side there is no second side's budget.
    let west = tracking_at(4.0, 20.0, PierSide::West);
    assert_eq!(
        west.gate
            .second_side_room(&plan, secs(36_000), secs(0))
            .unwrap(),
        None
    );
}

#[test]
fn a_mount_on_the_second_side_with_no_approved_limit_is_said_to_go_unlimited() {
    let rig = tracking_at(4.0, 20.0, PierSide::East);
    assert_eq!(
        rig.gate.second_side(),
        SecondSide::Unlimited(Unlimited::NoSettings)
    );
    assert!(
        rig.gate
            .second_side()
            .to_string()
            .contains("check the mount")
    );
    nothing_happened(&rig);
    let west = tracking_at(4.0, 20.0, PierSide::West);
    assert_eq!(west.gate.second_side(), SecondSide::NotThere);
}

#[test]
fn a_go_to_away_from_a_mount_stopped_past_the_second_side_limit_is_sent_and_not_cut_off() {
    let rig = tracking_at(8.0, 40.0, PierSide::West);
    let mut cutoff = rig.gate.cutoff(plan(), None);
    pointed(&rig, 4.0, PierSide::East);
    let _ = tracking(&rig, Tracking::Off).unwrap();
    assert!(tick(&rig, &mut cutoff).is_empty());
    at_hour_angle(&rig, 4.0, 7500.0);
    let _ = go_to(&rig, 8.0, 20.0, Some(PierSide::West)).unwrap();
    rig.mount.with(Sim::slew);
    assert!(tick(&rig, &mut cutoff).is_empty());
    assert!(!rig.gate.cutoff_underway());
    rig.mount.with(|sim| sim.arrive(8.0, 20.0, PierSide::West));
    assert!(tick(&rig, &mut cutoff).is_empty());
    assert!(!rig.gate.cutoff_underway());
    assert_eq!(rig.mount.received(), ["goto", "tracking off", "goto"]);
}

#[test]
fn tracking_turned_on_past_the_second_side_limit_is_turned_off_again() {
    // Confirmed stopped, 7500 s past the meridian on the east side.
    let rig = Rig::new();
    rig.mount.with(|sim| {
        sim.arrive(5.0 - 7500.0 / 3600.0, 20.0, PierSide::East);
        sim.halt();
    });
    rig.confirm();
    let mut cutoff = rig.gate.cutoff(plan(), None);
    assert!(tick(&rig, &mut cutoff).is_empty());
    nothing_happened(&rig);
    let _ = tracking(&rig, Tracking::On).unwrap();
    let _ = tick(&rig, &mut cutoff);
    assert_eq!(rig.mount.received(), ["tracking on", "tracking off"]);
}

#[test]
fn a_confirmation_during_a_cutoff_does_not_start_it_again_when_it_ends() {
    let rig = tracking_guided_at(4.0, 20.0, PierSide::East);
    // PHD2's stop is held until H_end, with the mount lost and confirmed in
    // the meantime.
    rig.guider.with(|g| g.stop_polls = usize::MAX);
    let mut cutoff = rig.gate.cutoff(plan(), None);
    rig.mount.with(|sim| sim.lst = 4.0 + 7141.0 / 3600.0);
    let _ = run(&|| rig.poll(), &mut cutoff, 2);
    rig.gate.connection_lost();
    for _ in 0..3 {
        rig.poll();
    }
    let prompt = rig.gate.ask_state().unwrap();
    rig.gate.confirm_state(prompt, None).unwrap();
    let _ = run(&|| rig.poll(), &mut cutoff, 80);
    assert!(cutoff.cut_off());
    assert_eq!(rig.gate.cutoff_report().unwrap().number, 1);
    assert_eq!(rig.mount.received(), ["tracking off"]);
}

// Standing a finished cutoff down (ADR 0048).

/// A go-to to 6 h, cut off at its limit: tracking off and confirmed stopped.
fn cut_off_after_a_go_to(rig: &Rig, cutoff: &mut Following<'_>) {
    pointed(rig, 6.0, PierSide::West);
    at_hour_angle(rig, 6.0, 1141.0);
    let _ = run(&|| rig.poll(), cutoff, 15);
    assert!(cutoff.cut_off());
    assert_eq!(rig.gate.state(), State::Known(Phase::Stopped));
}

fn stand_down(rig: &Rig) {
    let prompt = rig.gate.ask_stand_down().unwrap();
    rig.gate.stand_down(prompt).unwrap();
}

#[test]
fn a_stood_down_cutoff_allows_commands_and_times_the_next_from_what_then_counts() {
    // With no target given to the cutoff, and with one that is past its limit.
    for given in [None, Some(of_date(6.0, 20.0))] {
        let rig = tracking_at(8.0, 40.0, PierSide::West);
        let mut cutoff = rig.gate.cutoff(plan(), given);
        cut_off_after_a_go_to(&rig, &mut cutoff);
        assert_eq!(
            tracking(&rig, Tracking::On).unwrap_err(),
            Refusal::CutoffUnderway
        );
        stand_down(&rig);
        assert!(!rig.gate.cutoff_underway());
        // The earlier target, past its limit, does not open the window again.
        let sent = rig.mount.received();
        assert!(tick(&rig, &mut cutoff).is_empty());
        assert!(!rig.gate.cutoff_underway(), "{given:?}");
        assert!(!cutoff.cut_off());
        assert!(cutoff.alerts().is_empty());
        assert_eq!(rig.mount.received(), sent);

        // A new go-to is sent, and the cutoff is timed for it.
        pointed(&rig, 6.5, PierSide::West);
        assert!(tick(&rig, &mut cutoff).is_empty());
        assert_eq!(tracking_offs(&rig), 1);
        at_hour_angle(&rig, 6.5, 1141.0);
        let _ = run(&|| rig.poll(), &mut cutoff, 15);
        assert_eq!(tracking_offs(&rig), 2);
        assert_eq!(rig.gate.cutoff_report().unwrap().number, 2);
    }
}

#[test]
fn tracking_turned_on_after_a_stand_down_is_limited_from_the_reported_position() {
    // The mock mount, stopped, reads an hour past the meridian.
    let rig = Rig::known(false);
    let mut cutoff = rig.gate.cutoff(plan(), cutoff_target());
    let _ = run(&|| rig.poll(), &mut cutoff, 80);
    assert!(cutoff.cut_off());
    stand_down(&rig);
    assert!(tick(&rig, &mut cutoff).is_empty());
    assert!(rig.mount.received().is_empty());
    let _ = tracking(&rig, Tracking::On).unwrap();
    assert!(tick(&rig, &mut cutoff).is_empty());
    assert_eq!(rig.mount.received(), ["tracking on", "tracking off"]);
}

#[test]
fn confirming_an_unknown_mount_that_is_stopped_stands_a_finished_cutoff_down() {
    let rig = tracking_at(8.0, 40.0, PierSide::West);
    let mut cutoff = rig.gate.cutoff(plan(), None);
    cut_off_after_a_go_to(&rig, &mut cutoff);
    rig.gate.connection_lost();
    let _ = tick(&rig, &mut cutoff);
    assert!(rig.gate.cutoff_underway());
    rig.confirm();
    assert!(!rig.gate.cutoff_underway());
    assert!(tick(&rig, &mut cutoff).is_empty());
    assert!(!rig.gate.cutoff_underway());
    assert_eq!(tracking_offs(&rig), 1);
    let _ = go_to(&rig, 6.5, 20.0, Some(PierSide::West)).unwrap();
}

#[test]
fn a_mount_confirmed_tracking_after_a_finished_cutoff_has_a_limit_and_an_alert_again() {
    let rig = tracking_at(8.0, 40.0, PierSide::West);
    let mut cutoff = rig.gate.cutoff(plan(), None);
    cut_off_after_a_go_to(&rig, &mut cutoff);
    rig.gate.connection_lost();
    let _ = tick(&rig, &mut cutoff);
    rig.mount.with(|sim| sim.arrive(7.0, 20.0, PierSide::West));
    rig.confirm();
    // A tracking mount does not stand it down.
    assert!(tick(&rig, &mut cutoff).is_empty());
    assert!(rig.gate.cutoff_underway());
    assert!(rig.gate.ask_stand_down().is_err());

    rig.gate.connection_lost();
    at_hour_angle(&rig, 7.0, 1141.0);
    let alerts = tick(&rig, &mut cutoff);
    assert!(
        matches!(alerts[..], [Alert::MountUnknown { .. }]),
        "{alerts:?}"
    );
    assert_eq!(tracking_offs(&rig), 1);
    // Past the deadline of the earlier tracking off, which was never answered.
    let _ = run(&|| rig.poll(), &mut cutoff, 30);
    rig.confirm();
    let _ = run(&|| rig.poll(), &mut cutoff, 15);
    assert_eq!(tracking_offs(&rig), 2);
    assert_eq!(rig.gate.cutoff_report().unwrap().number, 2);
}

#[test]
fn a_new_cutoff_replaces_the_finished_report_that_was_held_and_the_refusals_hold() {
    let rig = tracking_at(8.0, 40.0, PierSide::West);
    let mut cutoff = rig.gate.cutoff(plan(), None);
    cut_off_after_a_go_to(&rig, &mut cutoff);

    // First report: the finished cutoff, held while nothing stands it down.
    let held = rig.gate.cutoff_report().unwrap();
    assert_eq!(
        (held.number, held.tracking_off),
        (1, TrackingOff::Confirmed)
    );

    // The operator finds the mount tracking past its limit and confirms it.
    // The cutoff is not ticked, so the first report is still the one held.
    rig.gate.connection_lost();
    rig.mount.with(|sim| sim.arrive(7.0, 20.0, PierSide::West));
    at_hour_angle(&rig, 7.0, 1141.0);
    rig.confirm();
    assert_eq!(rig.gate.cutoff_report(), Some(held));
    assert!(rig.gate.cutoff_underway());

    // One tick: the cutoff begins again. Its report replaces the held one and
    // its steps are not over.
    rig.poll();
    let _ = block_on(cutoff.tick());
    let second = rig.gate.cutoff_report().unwrap();
    assert_eq!(
        (second.number, second.tracking_off),
        (2, TrackingOff::Pending)
    );
    // Its tracking off is out, and not yet confirmed.
    assert_eq!(tracking_offs(&rig), 2);
    assert_eq!(
        tracking(&rig, Tracking::On).unwrap_err(),
        Refusal::CutoffUnderway
    );

    // Third report: the new cutoff has finished, and the refusals still hold.
    let _ = run(&|| rig.poll(), &mut cutoff, 15);
    let third = rig.gate.cutoff_report().unwrap();
    assert_eq!(
        (third.number, third.tracking_off),
        (2, TrackingOff::Confirmed)
    );
    assert_eq!(tracking_offs(&rig), 2);
    assert!(rig.gate.cutoff_underway());
    assert_eq!(
        tracking(&rig, Tracking::On).unwrap_err(),
        Refusal::CutoffUnderway
    );
}

#[test]
fn an_unknown_mount_does_not_stand_a_cutoff_down_and_is_sent_nothing() {
    let rig = tracking_at(8.0, 40.0, PierSide::West);
    let mut cutoff = rig.gate.cutoff(plan(), None);
    cut_off_after_a_go_to(&rig, &mut cutoff);
    // Asked while known, answered once unknown.
    let prompt = rig.gate.ask_stand_down().unwrap();
    rig.gate.connection_lost();
    assert!(rig.gate.stand_down(prompt).is_err());
    assert!(rig.gate.ask_stand_down().is_err());
    assert!(rig.gate.cutoff_underway());
    let sent = rig.mount.received();
    assert!(go_to(&rig, 6.5, 20.0, Some(PierSide::West)).is_err());
    assert!(tracking(&rig, Tracking::On).is_err());
    let _ = tick(&rig, &mut cutoff);
    assert_eq!(rig.mount.received(), sent);

    // Nor is anything sent to a mount that is unknown after a stand-down.
    rig.confirm();
    assert!(!rig.gate.cutoff_underway());
    rig.gate.connection_lost();
    at_hour_angle(&rig, 6.0, 1300.0);
    let _ = tick(&rig, &mut cutoff);
    assert!(go_to(&rig, 6.5, 20.0, Some(PierSide::West)).is_err());
    assert!(tracking(&rig, Tracking::On).is_err());
    assert_eq!(rig.mount.received(), sent);
}

#[test]
fn a_stand_down_is_asked_only_of_a_finished_cutoff_and_answered_only_while_it_holds() {
    let rig = tracking_at(8.0, 40.0, PierSide::West);
    let mut cutoff = rig.gate.cutoff(plan(), None);
    assert!(rig.gate.ask_stand_down().is_err());
    cut_off_after_a_go_to(&rig, &mut cutoff);
    // A Stop after the question withdraws it.
    let prompt = rig.gate.ask_stand_down().unwrap();
    assert!(rig.gate.stand_down_still_asked(&prompt));
    let _ = block_on(rig.gate.stop(None));
    let _ = tick(&rig, &mut cutoff);
    assert!(!rig.gate.stand_down_still_asked(&prompt));
    assert!(rig.gate.stand_down(prompt).is_err());
    assert!(rig.gate.cutoff_underway());
    // Another gate's question answers nothing.
    let other = Rig::known(false);
    let mut theirs = other.gate.cutoff(plan(), cutoff_target());
    let _ = run(&|| other.poll(), &mut theirs, 80);
    let foreign = other.gate.ask_stand_down().unwrap();
    assert!(!rig.gate.stand_down_still_asked(&foreign));
    assert!(rig.gate.stand_down(foreign).is_err());
    assert!(rig.gate.cutoff_underway());
}

#[test]
fn a_cutoff_under_way_is_not_stood_down_by_a_confirmation_of_a_stopped_mount() {
    let rig = tracking_guided_at(6.0, 20.0, PierSide::West);
    rig.guider.with(|g| g.stop_polls = usize::MAX);
    let mut cutoff = rig.gate.cutoff(plan(), None);
    rig.mount.with(|sim| sim.lst = 6.0 + 1141.0 / 3600.0);
    let _ = run(&|| rig.poll(), &mut cutoff, 2);
    assert!(rig.gate.cutoff_underway());
    assert!(rig.gate.ask_stand_down().is_err());
    rig.gate.connection_lost();
    rig.mount.with(Sim::halt);
    for _ in 0..3 {
        rig.poll();
    }
    let prompt = rig.gate.ask_state().unwrap();
    rig.gate.confirm_state(prompt, None).unwrap();
    assert!(rig.gate.cutoff_underway());
}

#[test]
fn a_cutoff_keeps_its_deadline_when_the_mount_is_confirmed_at_another_position() {
    let rig = tracking_guided_at(6.0, 20.0, PierSide::West);
    // PHD2's stop is held, so tracking off waits for H_max.
    rig.guider.with(|g| g.stop_polls = usize::MAX);
    let mut cutoff = rig.gate.cutoff(plan(), None);
    rig.mount.with(|sim| sim.lst = 6.0 + 1141.0 / 3600.0);
    let _ = run(&|| rig.poll(), &mut cutoff, 2);
    rig.gate.connection_lost();
    // Far short of any limit of its own.
    rig.mount.with(|sim| sim.arrive(9.0, 20.0, PierSide::West));
    for _ in 0..3 {
        rig.poll();
    }
    let prompt = rig.gate.ask_state().unwrap();
    rig.gate.confirm_state(prompt, None).unwrap();
    let _ = run(&|| rig.poll(), &mut cutoff, 40);
    assert!(rig.mount.received().is_empty());
    let _ = run(&|| rig.poll(), &mut cutoff, 40);
    assert_eq!(rig.mount.received(), ["tracking off"]);
    assert_eq!(rig.gate.cutoff_report().unwrap().number, 1);
}

// The meridian flip (ADR 0011, ADR 0026, ADR 0048)

use postvorta_motion::{FlipRefusal, Flipped};

/// With the mount's sidereal time at 5 h, this target is 0.3 h = 1080 s past
/// the meridian: far enough for `H_min` (300 s), and before the cutoff's
/// window (1140 s).
const FLIP_RA: f64 = 4.7;
const FLIP_DEC: f64 = 40.0;

/// A guided mount tracking `FLIP_RA` on the west side with the approved
/// settings, as it is when the operator is offered the flip.
fn flip_rig() -> GRig {
    let rig = tracking_guided_at(FLIP_RA, FLIP_DEC, PierSide::West);
    rig.gate.set_plan(plan());
    rig
}

fn flip_target() -> OfDate {
    of_date(FLIP_RA, FLIP_DEC)
}

/// What the mount does while the flip waits for it: slewing, then tracking on
/// the given side, one poll at each wait.
fn sleeping(rig: &GRig, arrival: Option<PierSide>) -> impl Fn(Duration) -> std::future::Ready<()> {
    let mount = rig.mount.clone();
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    move |_| {
        let step = count.fetch_add(1, Ordering::SeqCst);
        mount.with(|sim| {
            match (step, arrival) {
                (0, _) => sim.slew(),
                (1, Some(side)) => sim.arrive(FLIP_RA, FLIP_DEC, side),
                _ => {}
            }
            sim.poll();
        });
        std::future::ready(())
    }
}

fn flip_with(rig: &GRig, arrival: Option<PierSide>) -> Result<Flipped, Refusal> {
    let prompt = rig.gate.ask_flip(flip_target())?;
    block_on(rig.gate.flip_while(
        prompt,
        flip_target(),
        Some("f1"),
        &|| true,
        sleeping(rig, arrival),
    ))
}

/// The flip's reports made good: slewing, then tracking on the east side.
fn flip(rig: &GRig) -> Result<Flipped, Refusal> {
    flip_with(rig, Some(PierSide::East))
}

#[test]
fn a_confirmed_flip_stops_guiding_sends_one_go_to_and_ends_when_the_reports_show_the_east_side() {
    let rig = flip_rig();
    let flipped = flip(&rig).unwrap();
    assert_eq!(flipped.answer, Outcome::Done);
    assert_eq!(flipped.ended, Ok(()));
    // PHD2 first, then one go-to to the target, after the flip's own intent.
    assert_eq!(rig.guider.received(), ["stop"]);
    assert_eq!(rig.mount.received(), ["goto"]);
    assert_eq!(rig.mount.with(|sim| sim.coordinates), 1);
    assert_eq!(rig.mount.with(|sim| sim.targets.clone()), [flip_target()]);
    assert_eq!(
        rig.log.steps(),
        [
            Step::GuideStop,
            Step::Flip {
                target: flip_target()
            }
        ]
    );
    assert_eq!(
        rig.log.with(|w| w.intents[1].command_id.clone()).as_deref(),
        Some("f1")
    );
    assert_eq!(rig.log.results(), [StepResult::Done, StepResult::Done]);
    assert_eq!(rig.gate.state(), State::Known(Phase::Tracking));
    assert_eq!(
        rig.mount
            .with(|sim| sim.report.pier_side.settled().copied()),
        Some(PierSide::East)
    );
    // Nothing more was sent, and nothing is retried.
    rig.poll();
    assert_eq!(rig.mount.received(), ["goto"]);
}

#[test]
fn the_flip_is_not_offered_before_h_min_and_a_confirmation_cannot_wait_for_it() {
    // 0.05 h = 180 s past the meridian, short of H_min (300 s).
    let rig = tracking_guided_at(4.95, FLIP_DEC, PierSide::West);
    rig.gate.set_plan(plan());
    let early = rig.gate.ask_flip(of_date(4.95, FLIP_DEC)).unwrap_err();
    assert_eq!(early, Refusal::Flip(FlipRefusal::TooEarly));
    rig.nothing_happened();
    // Time passes until the target is past H_min. Nothing was queued: nothing
    // is sent until a question is asked again and answered.
    for _ in 0..200 {
        rig.poll();
    }
    rig.nothing_happened();
    assert!(rig.gate.ask_flip(of_date(4.95, FLIP_DEC)).is_ok());
    rig.nothing_happened();
}

#[test]
fn the_flip_is_not_offered_inside_the_meridian_margin_even_past_h_min() {
    // H_min of 300 s is 0.083 h, inside a margin of 0.1 h.
    let rig = tracking_guided_at(4.91, FLIP_DEC, PierSide::West);
    rig.gate.set_plan(plan());
    assert_eq!(
        rig.gate.ask_flip(of_date(4.91, FLIP_DEC)).unwrap_err(),
        Refusal::Flip(FlipRefusal::TooEarly)
    );
    rig.nothing_happened();
}

#[test]
fn each_precondition_that_does_not_hold_refuses_the_question_and_sends_nothing() {
    // Not on the west side.
    let rig = tracking_guided_at(FLIP_RA, FLIP_DEC, PierSide::East);
    rig.gate.set_plan(plan());
    assert_eq!(
        rig.gate.ask_flip(flip_target()).unwrap_err(),
        Refusal::Flip(FlipRefusal::NotWest(PierSide::East))
    );
    rig.nothing_happened();
    // `TARGETPIERSIDE` other than AUTO does not make the mount unknown.
    for forced in [TargetPierSide::West, TargetPierSide::East] {
        let rig = flip_rig();
        rig.mount
            .with(|sim| sim.report.target_pier_side = idle(forced));
        rig.poll();
        assert_eq!(
            rig.gate.state(),
            State::Known(Phase::Tracking),
            "{forced:?}"
        );
        assert_eq!(
            rig.gate.ask_flip(flip_target()).unwrap_err(),
            Refusal::Flip(FlipRefusal::TargetPierSide(forced))
        );
        rig.nothing_happened();
    }
    // Not tracking.
    let rig = GRig::of(Rig::known(false));
    rig.gate.set_plan(plan());
    assert_eq!(
        rig.gate.ask_flip(flip_target()).unwrap_err(),
        Refusal::Flip(FlipRefusal::NotTracking)
    );
    rig.nothing_happened();
    // No approved settings: no H_min.
    let rig = tracking_guided_at(FLIP_RA, FLIP_DEC, PierSide::West);
    assert_eq!(
        rig.gate.ask_flip(flip_target()).unwrap_err(),
        Refusal::Flip(FlipRefusal::NoSettings)
    );
    rig.nothing_happened();
    // Parked: the reports contradict tracking, so the mount is unknown.
    let rig = flip_rig();
    rig.mount.with(|sim| sim.report.park = ok(Park::Parked));
    rig.poll();
    assert!(matches!(
        rig.gate.ask_flip(flip_target()).unwrap_err(),
        Refusal::Mount(Refused::Unknown(_))
    ));
    rig.nothing_happened();
}

#[test]
fn an_unknown_mount_is_offered_no_flip_and_sent_nothing() {
    let rig = GRig::of(Rig::new());
    rig.gate.set_plan(plan());
    assert!(matches!(
        rig.gate.ask_flip(flip_target()).unwrap_err(),
        Refusal::Mount(Refused::Unknown(_))
    ));
    rig.nothing_happened();
}

#[test]
fn a_confirmation_lapses_when_the_mount_becomes_unknown_or_anything_else_changes() {
    type Change = Box<dyn Fn(&GRig)>;
    let changes: Vec<(&str, Change)> = vec![
        (
            "a Stop",
            Box::new(|rig| {
                let _ = block_on(rig.gate.stop(None));
            }),
        ),
        (
            "a connection lost",
            Box::new(|rig| rig.gate.connection_lost()),
        ),
        (
            "TARGETPIERSIDE changed and changed back",
            Box::new(|rig| {
                rig.mount
                    .with(|sim| sim.report.target_pier_side = idle(TargetPierSide::East));
                rig.poll();
                rig.mount
                    .with(|sim| sim.report.target_pier_side = idle(TargetPierSide::Auto));
                rig.poll();
            }),
        ),
        (
            "another go-to",
            Box::new(|rig| {
                let _ = block_on(rig.gate.goto(of_date(8.0, 20.0), None, None));
            }),
        ),
        (
            "tracking off",
            Box::new(|rig| {
                let _ = block_on(rig.gate.set_tracking(Tracking::Off, None));
            }),
        ),
    ];
    for (what, change) in changes {
        let rig = flip_rig();
        let prompt = rig.gate.ask_flip(flip_target()).unwrap();
        change(&rig);
        let sent_before = rig.mount.received();
        let steps_before = rig.log.steps();
        let refused = block_on(rig.gate.flip_while(
            prompt,
            flip_target(),
            None,
            &|| true,
            sleeping(&rig, Some(PierSide::East)),
        ));
        assert!(refused.is_err(), "{what}");
        assert_eq!(rig.mount.received(), sent_before, "{what}");
        assert_eq!(rig.log.steps(), steps_before, "{what}");
    }
}

#[test]
fn a_confirmation_made_by_another_gate_or_for_another_target_flips_nothing() {
    let rig = flip_rig();
    let other = flip_rig();
    let prompt = other.gate.ask_flip(flip_target()).unwrap();
    let refused =
        block_on(
            rig.gate
                .flip_while(prompt, flip_target(), None, &|| true, sleeping(&rig, None)),
        );
    assert_eq!(refused.unwrap_err(), Refusal::Withdrawn);
    rig.nothing_happened();
    let prompt = rig.gate.ask_flip(flip_target()).unwrap();
    let refused = block_on(rig.gate.flip_while(
        prompt,
        of_date(FLIP_RA - 2.0, FLIP_DEC),
        None,
        &|| true,
        sleeping(&rig, None),
    ));
    assert_eq!(
        refused.unwrap_err(),
        Refusal::Flip(FlipRefusal::OtherTarget)
    );
    rig.nothing_happened();
}

#[test]
fn a_flip_that_arrives_on_the_west_side_makes_the_mount_unknown_and_is_not_retried() {
    let rig = flip_rig();
    let flipped = flip_with(&rig, Some(PierSide::West)).unwrap();
    assert_eq!(flipped.ended, Err(Cause::WrongArrival(Miss::Side)));
    assert_eq!(rig.log.results(), [StepResult::Done, StepResult::Unknown]);
    assert_eq!(rig.mount.received(), ["goto"]);
    assert_eq!(rig.mount.with(|sim| sim.coordinates), 1);
    rig.poll();
    rig.poll();
    assert_eq!(rig.mount.received(), ["goto"]);
}

#[test]
fn a_flip_that_does_not_end_by_its_deadline_is_unknown_with_no_retry() {
    let rig = flip_rig();
    let mount = rig.mount.clone();
    // The mount slews and never arrives: each wait is one poll, a second.
    let sleeping = move |_| {
        mount.with(|sim| {
            sim.slew();
            sim.poll();
        });
        std::future::ready(())
    };
    let prompt = rig.gate.ask_flip(flip_target()).unwrap();
    let flipped = block_on(
        rig.gate
            .flip_while(prompt, flip_target(), None, &|| true, sleeping),
    )
    .unwrap();
    assert_eq!(
        flipped.ended,
        Err(Cause::Command(Motion::Flip, Ending::TimedOut))
    );
    assert_eq!(rig.log.results(), [StepResult::Done, StepResult::Unknown]);
    assert_eq!(rig.mount.received(), ["goto"]);
}

#[test]
fn a_flip_the_driver_refuses_or_fails_makes_the_mount_unknown_and_sends_no_second_go_to() {
    for answer in [
        Outcome::Failed("driver error".to_string()),
        Outcome::Refused("no".to_string()),
        Outcome::Unknown("no reply".to_string()),
    ] {
        let rig = flip_rig();
        rig.mount.with(|sim| sim.goto_answer = answer.clone());
        let flipped = flip(&rig).unwrap();
        assert!(flipped.ended.is_err(), "{answer:?}");
        assert!(matches!(rig.gate.state(), State::Unknown(_)), "{answer:?}");
        assert_eq!(rig.mount.received(), ["goto"], "{answer:?}");
        assert_ne!(rig.log.results().last(), Some(&StepResult::Done));
        rig.poll();
        assert_eq!(rig.mount.received(), ["goto"], "{answer:?}");
        // Unknown state sends nothing, a second flip included.
        assert!(matches!(
            rig.gate.ask_flip(flip_target()).unwrap_err(),
            Refusal::Mount(Refused::Unknown(_))
        ));
        assert_eq!(rig.mount.received(), ["goto"], "{answer:?}");
    }
}

#[test]
fn an_axis_that_is_not_initialized_or_an_ra_axis_that_does_not_run_does_not_confirm_a_flip() {
    // Not initialized: the reports are unusable, the mount is unknown.
    let rig = flip_rig();
    let mount = rig.mount.clone();
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let sleeping = move |_| {
        let step = count.fetch_add(1, Ordering::SeqCst);
        mount.with(|sim| {
            match step {
                0 => sim.slew(),
                1 => {
                    sim.arrive(FLIP_RA, FLIP_DEC, PierSide::East);
                    sim.report.dec_axis.initialized = ok(false);
                }
                _ => {}
            }
            sim.poll();
        });
        std::future::ready(())
    };
    let prompt = rig.gate.ask_flip(flip_target()).unwrap();
    let flipped = block_on(
        rig.gate
            .flip_while(prompt, flip_target(), None, &|| true, sleeping),
    )
    .unwrap();
    assert!(flipped.ended.is_err());
    assert!(matches!(rig.gate.state(), State::Unknown(_)));
    assert_eq!(rig.mount.received(), ["goto"]);
    // The RA axis stopped while tracking is on: not confirmed, and the
    // deadline ends it.
    let rig = flip_rig();
    let mount = rig.mount.clone();
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let sleeping = move |_| {
        let step = count.fetch_add(1, Ordering::SeqCst);
        mount.with(|sim| {
            match step {
                0 => sim.slew(),
                1 => {
                    sim.arrive(FLIP_RA, FLIP_DEC, PierSide::East);
                    sim.report.ra_axis.motor = ok(Motor::Stopped);
                }
                _ => *sim.clock.0.lock().unwrap() += Duration::from_secs(30),
            }
            sim.poll();
        });
        std::future::ready(())
    };
    let prompt = rig.gate.ask_flip(flip_target()).unwrap();
    let flipped = block_on(
        rig.gate
            .flip_while(prompt, flip_target(), None, &|| true, sleeping),
    )
    .unwrap();
    assert!(flipped.ended.is_err());
    assert_eq!(rig.log.results().last(), Some(&StepResult::Unknown));
    assert_eq!(rig.mount.received(), ["goto"]);
}

#[test]
fn a_mount_that_becomes_unknown_between_the_two_messages_is_not_sent_the_coordinates() {
    let rig = flip_rig();
    rig.mount.with(|sim| sim.alert_between = true);
    let flipped = flip(&rig).unwrap();
    assert!(flipped.ended.is_err());
    assert!(matches!(flipped.answer, Outcome::Refused(_)));
    assert_eq!(rig.mount.with(|sim| sim.coordinates), 0);
    assert!(matches!(rig.gate.state(), State::Unknown(_)));
    assert_eq!(rig.mount.received(), ["goto"]);
}

#[test]
fn a_flip_whose_intent_cannot_be_written_is_not_sent() {
    let rig = flip_rig();
    rig.log.with(|w| w.fail_intents = true);
    let refused = flip(&rig).unwrap_err();
    assert!(matches!(refused, Refusal::Journal(_)), "{refused:?}");
    assert!(rig.mount.received().is_empty());
    assert_eq!(rig.gate.state(), State::Known(Phase::Tracking));
}

#[test]
fn a_flip_goes_only_if_phd2_reads_stopped_and_sends_nothing_otherwise() {
    let rig = flip_rig();
    rig.guider.with(|g| g.stop_makes_stopped = false);
    let refused = flip(&rig).unwrap_err();
    assert!(matches!(refused, Refusal::Guider(_)), "{refused:?}");
    assert!(rig.mount.received().is_empty());
    assert_eq!(rig.log.steps(), [Step::GuideStop]);
    assert_eq!(rig.gate.state(), State::Known(Phase::Tracking));
}

#[test]
fn the_flip_waits_for_the_guide_pulses_and_is_refused_if_they_do_not_end() {
    // A pulse that ends: the flip goes.
    let rig = flip_rig();
    rig.mount.with(|sim| sim.report.guide_we = busy());
    let mount = rig.mount.clone();
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let sleeping = move |_| {
        let step = count.fetch_add(1, Ordering::SeqCst);
        mount.with(|sim| {
            match step {
                // The pulse ends after three looks.
                3 => sim.report.guide_we = idle(postvorta_model::NoPulse),
                4 => sim.slew(),
                5 => sim.arrive(FLIP_RA, FLIP_DEC, PierSide::East),
                _ => {}
            }
            sim.poll();
        });
        std::future::ready(())
    };
    let prompt = rig.gate.ask_flip(flip_target()).unwrap();
    let flipped = block_on(
        rig.gate
            .flip_while(prompt, flip_target(), None, &|| true, sleeping),
    )
    .unwrap();
    assert_eq!(flipped.ended, Ok(()));
    // Not before the pulse was over.
    assert_eq!(rig.mount.received(), ["goto"]);
    // A pulse that never ends: nothing is sent, and no flip intent is written.
    let rig = flip_rig();
    rig.mount.with(|sim| sim.report.guide_ns = busy());
    let mount = rig.mount.clone();
    let sleeping = move |_| {
        mount.with(|sim| {
            sim.poll();
            // The mount is polled, so it stays known while the pulse is timed.
            sim.report.guide_ns = busy();
        });
        std::future::ready(())
    };
    let prompt = rig.gate.ask_flip(flip_target()).unwrap();
    let refused = block_on(
        rig.gate
            .flip_while(prompt, flip_target(), None, &|| true, sleeping),
    )
    .unwrap_err();
    assert_eq!(refused, Refusal::Flip(FlipRefusal::PulsesBusy));
    assert!(rig.mount.received().is_empty());
    assert_eq!(rig.log.steps(), [Step::GuideStop]);
    assert_eq!(rig.gate.state(), State::Known(Phase::Tracking));
}

#[test]
fn a_flip_is_withdrawn_when_the_caller_no_longer_wants_it() {
    let rig = flip_rig();
    let prompt = rig.gate.ask_flip(flip_target()).unwrap();
    let refused =
        block_on(
            rig.gate
                .flip_while(prompt, flip_target(), None, &|| false, sleeping(&rig, None)),
        );
    assert_eq!(refused.unwrap_err(), Refusal::Withdrawn);
    assert!(rig.mount.received().is_empty());
    assert_eq!(rig.gate.state(), State::Known(Phase::Tracking));
}

#[test]
fn the_cutoff_that_is_being_carried_out_holds_the_flip_back() {
    let rig = flip_rig();
    rig.guider.with(|g| g.stop_polls = usize::MAX);
    let mut cutoff = rig.gate.cutoff(plan(), None);
    rig.mount.with(|sim| sim.lst = FLIP_RA + 1141.0 / 3600.0);
    let _ = run(&|| rig.poll(), &mut cutoff, 2);
    assert!(rig.gate.cutoff_underway());
    assert_eq!(
        rig.gate.ask_flip(flip_target()).unwrap_err(),
        Refusal::CutoffUnderway
    );
    assert!(rig.mount.received().is_empty());
}

#[test]
fn the_first_side_cutoff_does_not_fire_after_the_flip_is_confirmed() {
    let rig = flip_rig();
    let mut cutoff = rig.gate.cutoff(plan(), flip_target());
    let _ = run(&|| rig.poll(), &mut cutoff, 5);
    let flipped = flip(&rig).unwrap();
    assert_eq!(flipped.ended, Ok(()));
    // Past `H_max` of the first side (1200 s) by far, short of `H_end - L`.
    let alerts = run(&|| rig.poll(), &mut cutoff, 300);
    assert!(alerts.is_empty(), "{alerts:?}");
    assert!(!rig.gate.cutoff_underway());
    assert!(!cutoff.cut_off());
    assert_eq!(rig.mount.received(), ["goto"]);
    assert_eq!(rig.guider.received(), ["stop"]);
    assert_eq!(rig.gate.state(), State::Known(Phase::Tracking));
}

#[test]
fn a_slew_that_crosses_the_first_side_window_is_not_cut_off_and_arrives() {
    let rig = flip_rig();
    let cutoff = std::sync::Mutex::new(rig.gate.cutoff(plan(), flip_target()));
    let alerts = std::sync::Mutex::new(Vec::new());
    let mount = rig.mount.clone();
    let count = std::sync::atomic::AtomicUsize::new(0);
    let prompt = rig.gate.ask_flip(flip_target()).unwrap();
    let flipped =
        block_on(
            rig.gate
                .flip_while(prompt, flip_target(), Some("f1"), &|| true, |_| {
                    let step = count.fetch_add(1, Ordering::SeqCst);
                    mount.with(|sim| {
                        match step {
                            // The window of the first side opens as the slew starts.
                            0 => {
                                sim.slew();
                                sim.lst = FLIP_RA + 1141.0 / 3600.0;
                            }
                            3 => sim.arrive(FLIP_RA, FLIP_DEC, PierSide::East),
                            _ => {}
                        }
                        sim.poll();
                    });
                    alerts
                        .lock()
                        .unwrap()
                        .extend(block_on(cutoff.lock().unwrap().tick()));
                    std::future::ready(())
                }),
        )
        .unwrap();
    assert_eq!(flipped.ended, Ok(()));
    let alerts = alerts.into_inner().unwrap();
    assert!(alerts.is_empty(), "{alerts:?}");
    assert!(!rig.gate.cutoff_underway());
    assert_eq!(rig.mount.received(), ["goto"]);
    assert_eq!(rig.gate.state(), State::Known(Phase::Tracking));
}

#[test]
fn a_stop_that_completes_while_the_flip_outcome_is_written_ends_the_wait() {
    let rig = flip_rig();
    let prompt = rig.gate.ask_flip(flip_target()).unwrap();
    let mount = rig.mount.clone();
    let count = std::sync::atomic::AtomicUsize::new(0);
    let flipped =
        block_on(
            rig.gate
                .flip_while(prompt, flip_target(), Some("f1"), &|| true, |_| {
                    let step = count.fetch_add(1, Ordering::SeqCst);
                    mount.with(|sim| match step {
                        0 => {
                            sim.slew();
                            sim.poll();
                        }
                        1 => {
                            sim.arrive(FLIP_RA, FLIP_DEC, PierSide::East);
                            sim.poll();
                        }
                        _ => {}
                    });
                    if step == 1 {
                        // The operator's Stop completes: the mount is stopped.
                        let _ = block_on(rig.gate.stop(None));
                        mount.with(|sim| sim.poll());
                    }
                    std::future::ready(())
                }),
        )
        .unwrap();
    assert!(flipped.ended.is_err());
    assert_eq!(
        flipped.ended,
        Err(Cause::Command(Motion::Flip, Ending::Aborted))
    );
    // The Stop leaves the mount known, and nothing is sent after it.
    assert!(matches!(
        rig.gate.state(),
        State::Known(Phase::Stopping | Phase::Stopped)
    ));
}

#[test]
fn a_stop_that_completes_while_the_flip_outcome_writer_is_stalled_ends_the_wait() {
    let rig = flip_rig();
    let prompt = rig.gate.ask_flip(flip_target()).unwrap();
    let mount = rig.mount.clone();
    let writes = Arc::new(AtomicBool::new(false));
    let count = std::sync::atomic::AtomicUsize::new(0);
    let mut flipping =
        Box::pin(
            rig.gate
                .flip_while(prompt, flip_target(), Some("f1"), &|| true, |_| {
                    let step = count.fetch_add(1, Ordering::SeqCst);
                    mount.with(|sim| {
                        match step {
                            0 => sim.slew(),
                            1 => sim.arrive(FLIP_RA, FLIP_DEC, PierSide::East),
                            _ => {}
                        }
                        sim.poll();
                    });
                    if step == 1 {
                        // The mount has arrived; the writer of the outcomes stalls.
                        rig.log.with(|w| w.hold_outcomes = Some(writes.clone()));
                    }
                    std::future::ready(())
                }),
        );
    let mut cx = Context::from_waker(Waker::noop());
    // The wait stops at the write of the outcome, with the arrival reported.
    assert!(flipping.as_mut().poll(&mut cx).is_pending());
    assert_eq!(count.load(Ordering::SeqCst), 2);
    // The operator's Stop completes while the outcome is not yet written.
    let _ = block_on(rig.gate.stop(None));
    mount.with(|sim| sim.poll());
    writes.store(true, Ordering::SeqCst);
    let flipped = match flipping.as_mut().poll(&mut cx) {
        Poll::Ready(done) => done.unwrap(),
        Poll::Pending => panic!("the wait did not end"),
    };
    assert_eq!(
        flipped.ended,
        Err(Cause::Command(Motion::Flip, Ending::Aborted))
    );
    // The Stop leaves the mount known, and nothing but the abort follows the go-to.
    assert!(matches!(
        rig.gate.state(),
        State::Known(Phase::Stopping | Phase::Stopped)
    ));
    let sent = rig.mount.received();
    assert_eq!(sent.first().copied(), Some("goto"));
    assert_eq!(sent.iter().filter(|c| **c == "goto").count(), 1, "{sent:?}");
}

#[test]
fn the_second_side_limit_still_turns_tracking_off_after_the_flip() {
    let rig = flip_rig();
    let mut cutoff = rig.gate.cutoff(plan(), flip_target());
    let flipped = flip(&rig).unwrap();
    assert_eq!(flipped.ended, Ok(()));
    // `H_end - L` is 7140 s past the meridian; the target is at 1080 s now.
    rig.mount.with(|sim| sim.lst = FLIP_RA + 7141.0 / 3600.0);
    let _ = run(&|| rig.poll(), &mut cutoff, 2);
    assert!(rig.gate.cutoff_underway());
    let _ = run(&|| rig.poll(), &mut cutoff, 30);
    assert_eq!(rig.mount.received(), ["goto", "tracking off"]);
}

#[test]
fn a_finished_cutoff_is_stood_down_when_the_confirmed_flip_is_sent() {
    let rig = flip_rig();
    let mut cutoff = rig.gate.cutoff(plan(), flip_target());
    // The window opens and tracking off is sent, which the mount ignores: the
    // cutoff ends without a stopped mount.
    rig.mount.with(|sim| sim.obeys = false);
    rig.mount.with(|sim| sim.lst = FLIP_RA + 1141.0 / 3600.0);
    let _ = run(&|| rig.poll(), &mut cutoff, 60);
    assert!(rig.gate.cutoff_underway());
    assert!(matches!(rig.gate.state(), State::Unknown(_)));
    // The operator looks at the mount, which tracks, and confirms it.
    rig.guider
        .with(|g| g.report.state = ok(GuiderState::Guiding));
    rig.mount.with(|sim| {
        sim.obeys = true;
        sim.report.tracking = ok(Tracking::On);
    });
    for _ in 0..3 {
        rig.poll();
    }
    let prompt = rig.gate.ask_state().unwrap();
    rig.gate.confirm_state(prompt, None).unwrap();
    assert_eq!(rig.gate.state(), State::Known(Phase::Tracking));
    assert!(rig.gate.cutoff_underway());
    // Go-tos stay refused while it holds.
    assert_eq!(
        block_on(rig.gate.goto(of_date(9.0, 10.0), None, None)).unwrap_err(),
        Refusal::CutoffUnderway
    );
    // The confirmed flip stands it down as it is sent.
    let sent = rig.mount.received().len();
    let flipped = flip(&rig).unwrap();
    assert_eq!(flipped.ended, Ok(()));
    assert!(!rig.gate.cutoff_underway());
    assert_eq!(rig.mount.received().len(), sent + 1);
}

#[test]
fn one_unsettled_pier_side_reading_makes_the_mount_unknown_and_does_not_open_the_window() {
    // East side, 2.1 h = 7560 s past the meridian: `H_end - L` (7140 s) has
    // passed. One report whose pier side is busy is enough to make the mount
    // unknown, so the window does not open and nothing is sent: no second
    // reading is needed before it counts.
    let rig = tracking_guided_at(2.9, 40.0, PierSide::East);
    let mut cutoff = rig.gate.cutoff(plan(), None);
    rig.mount.with(|sim| sim.report.pier_side = busy());
    rig.mount.with(Sim::poll);
    let alerts = block_on(cutoff.tick());
    assert!(matches!(rig.gate.state(), State::Unknown(_)));
    assert!(!rig.gate.cutoff_underway());
    assert!(
        alerts
            .iter()
            .all(|alert| matches!(alert, Alert::MountUnknown { .. })),
        "{alerts:?}"
    );
    rig.nothing_happened();
}

// A cutoff that ended on an earlier claim of the mount (ADR 0048, ADR 0052).

/// The report of a cutoff that ran to its end on a gate of its own.
fn earlier_cutoff() -> postvorta_motion::CutReport {
    let rig = tracking_at(8.0, 40.0, PierSide::West);
    let mut cutoff = rig.gate.cutoff(plan(), None);
    cut_off_after_a_go_to(&rig, &mut cutoff);
    rig.gate.cutoff_report().unwrap()
}

#[test]
fn an_inherited_cutoff_is_stood_down_by_confirming_the_mount_stopped() {
    let earlier = earlier_cutoff();
    let rig = Rig::new();
    rig.mount.with(Sim::halt);
    assert!(rig.gate.inherit_cutoff(earlier));
    assert!(rig.gate.cutoff_underway());
    rig.confirm();
    assert!(!rig.gate.cutoff_underway());
    assert!(tracking(&rig, Tracking::On).is_ok());
}

#[test]
fn an_inherited_cutoff_holds_when_the_mount_is_confirmed_tracking() {
    let earlier = earlier_cutoff();
    let rig = Rig::new();
    rig.mount.with(|sim| sim.arrive(8.0, 40.0, PierSide::West));
    assert!(rig.gate.inherit_cutoff(earlier));
    rig.confirm();
    assert_eq!(rig.gate.state(), State::Known(Phase::Tracking));
    assert!(rig.gate.cutoff_underway());
    assert_eq!(
        go_to(&rig, 6.0, 20.0, Some(PierSide::West)).unwrap_err(),
        Refusal::CutoffUnderway
    );
    assert_eq!(
        tracking(&rig, Tracking::On).unwrap_err(),
        Refusal::CutoffUnderway
    );
    assert!(rig.mount.received().is_empty());
}

/// The mark of an inherited cutoff, which the state's note goes by, in the
/// order issue #360 saw: the new claim's cutoff acts before anyone reads. It
/// lasts until the stand-down, and a later cutoff does not have it.
#[test]
fn an_inherited_cutoff_is_still_marked_after_it_has_acted_again() {
    let earlier = earlier_cutoff();
    assert!(!earlier.inherited);
    let rig = tracking_at(8.0, 40.0, PierSide::West);
    let mut cutoff = rig.gate.cutoff(plan(), None);
    assert!(rig.gate.inherit_cutoff(earlier));
    let taken = rig.gate.cutoff_report().unwrap();
    assert!(taken.inherited);
    // No go-to is allowed, so the cutoff goes by the position it reads.
    at_hour_angle(&rig, 8.0, 1141.0);
    let _ = run(&|| rig.poll(), &mut cutoff, 15);
    assert!(cutoff.cut_off());
    let again = rig.gate.cutoff_report().unwrap();
    assert!(again.number > taken.number, "{again:?}");
    assert!(again.inherited);
    assert_eq!(
        tracking(&rig, Tracking::On).unwrap_err(),
        Refusal::CutoffUnderway
    );
    let prompt = rig.gate.ask_stand_down().unwrap();
    rig.gate.stand_down(prompt).unwrap();
    assert_eq!(rig.gate.cutoff_report(), None);
    assert!(tracking(&rig, Tracking::On).is_ok());
    // Back before the meridian, for a go-to that the limit allows.
    rig.mount.with(|sim| sim.lst = 5.0);
    rig.poll();
    let mut later = rig.gate.cutoff(plan(), None);
    cut_off_after_a_go_to(&rig, &mut later);
    assert!(!rig.gate.cutoff_report().unwrap().inherited);
}

#[test]
fn a_cutoff_under_way_or_a_gate_with_its_own_cutoff_takes_none() {
    let mut earlier = earlier_cutoff();
    let rig = Rig::new();
    earlier.tracking_off = postvorta_motion::TrackingOff::Pending;
    assert!(!rig.gate.inherit_cutoff(earlier));
    assert!(!rig.gate.cutoff_underway());
    earlier.tracking_off = postvorta_motion::TrackingOff::Confirmed;
    assert!(rig.gate.inherit_cutoff(earlier));
    assert!(!rig.gate.inherit_cutoff(earlier));
}

// A command not yet sent when Stop interrupts its intent write (issue #102)

/// Holds the write of the next intent of `command`, presses Stop, then lets
/// the write end. The command ends refused as withdrawn.
fn stop_while_its_intent_is_written<T: std::fmt::Debug>(
    what: &str,
    log: &Log,
    command: impl Future<Output = Result<T, Refusal>>,
    stop: impl Future<Output = Executed>,
) {
    let release = Arc::new(AtomicBool::new(false));
    log.with(|w| w.hold_intents = Some(release.clone()));
    let before = log.steps().len();
    let mut command = pin!(command);
    let mut cx = Context::from_waker(Waker::noop());
    assert!(command.as_mut().poll(&mut cx).is_pending(), "{what}");
    assert_eq!(log.steps().len(), before + 1, "{what}");
    // The Stop's own records are not held.
    log.with(|w| w.hold_intents = None);
    let _ = block_on(stop);
    release.store(true, Ordering::SeqCst);
    match command.as_mut().poll(&mut cx) {
        Poll::Ready(Err(Refusal::Withdrawn)) => {}
        other => panic!("{what}: {other:?}"),
    }
    let held = StepId(before as u64);
    let ended = log.with(|w| {
        w.outcomes
            .iter()
            .filter(|o| o.0 == held)
            .map(|o| (o.1, o.2.starts_with("not sent: ")))
            .collect::<Vec<_>>()
    });
    assert_eq!(ended, [(StepResult::Failed, true)], "{what}");
}

#[test]
fn a_mount_command_interrupted_by_stop_while_its_intent_is_written_is_never_sent() {
    let ready = |_: Duration| std::future::ready(());
    for what in ["connect", "tracking on", "tracking off", "go-to", "flip"] {
        let rig = match what {
            "connect" => Rig::new(),
            "tracking on" => Rig::known(false),
            "tracking off" => Rig::known(true),
            _ => tracking_at(FLIP_RA, FLIP_DEC, PierSide::West),
        };
        rig.gate.set_plan(plan());
        let stop = rig.gate.stop(None);
        match what {
            "connect" => {
                let prompt = rig.gate.ask_connect().unwrap();
                let command = rig.gate.connect(prompt, None);
                stop_while_its_intent_is_written(what, &rig.log, command, stop);
            }
            "tracking on" | "tracking off" => {
                let to = if what == "tracking on" {
                    Tracking::On
                } else {
                    Tracking::Off
                };
                let command = rig.gate.set_tracking(to, None);
                stop_while_its_intent_is_written(what, &rig.log, command, stop);
            }
            "go-to" => {
                let command = rig.gate.goto(of_date(6.0, 20.0), None, None);
                stop_while_its_intent_is_written(what, &rig.log, command, stop);
            }
            _ => {
                let prompt = rig.gate.ask_flip(flip_target()).unwrap();
                let command = rig
                    .gate
                    .flip_while(prompt, flip_target(), None, &|| true, ready);
                stop_while_its_intent_is_written(what, &rig.log, command, stop);
            }
        }
        assert_eq!(rig.mount.received(), ["abort"], "{what}");
        assert_eq!(rig.mount.with(|sim| sim.coordinates), 0, "{what}");
    }
}

#[test]
fn a_guider_command_interrupted_by_stop_while_its_intent_is_written_is_never_sent() {
    let ready = |_: Duration| std::future::ready(());
    for what in [
        "connect PHD2",
        "guide",
        "dither",
        "PHD2's stop before a go-to",
        "PHD2's stop before a flip",
    ] {
        let rig = flip_rig();
        let stop = rig.gate.stop(None);
        match what {
            "connect PHD2" => {
                let command = rig.gate.connect_guider("Guide", None);
                stop_while_its_intent_is_written(what, &rig.log, command, stop);
            }
            "guide" => {
                let command = rig.gate.guide(GUIDE_SETTLE, false, None);
                stop_while_its_intent_is_written(what, &rig.log, command, stop);
            }
            "dither" => {
                let command = rig.gate.dither(3.0, GUIDE_SETTLE, None);
                stop_while_its_intent_is_written(what, &rig.log, command, stop);
            }
            "PHD2's stop before a go-to" => {
                let command = rig.gate.goto(of_date(6.0, 20.0), None, None);
                stop_while_its_intent_is_written(what, &rig.log, command, stop);
            }
            _ => {
                let prompt = rig.gate.ask_flip(flip_target()).unwrap();
                let command = rig
                    .gate
                    .flip_while(prompt, flip_target(), None, &|| true, ready);
                stop_while_its_intent_is_written(what, &rig.log, command, stop);
            }
        }
        // Only what the Stop itself sends.
        assert_eq!(rig.guider.received(), ["stop"], "{what}");
        assert_eq!(rig.mount.received(), ["abort"], "{what}");
        assert_eq!(rig.guider.with(|g| g.queued), 0, "{what}");
    }
}

#[test]
fn the_cutoffs_stop_of_phd2_is_still_sent_after_a_stop_interrupts_its_intent_write() {
    let rig = GRig::tracking();
    let release = Arc::new(AtomicBool::new(false));
    rig.log.with(|w| w.hold_intents = Some(release.clone()));
    let mut cutoff = rig.gate.cutoff(plan(), cutoff_target());
    let _ = run(&|| rig.poll(), &mut cutoff, 57);
    assert_eq!(rig.log.steps(), [Step::GuideStop]);
    assert!(rig.guider.received().is_empty());
    rig.log.with(|w| w.hold_intents = None);
    let _ = block_on(rig.gate.stop(None));
    rig.mount.with(Sim::halt);
    // PHD2 is guiding again, as when the Stop's own request did nothing.
    rig.guider.set_state(ok(GuiderState::Guiding));
    release.store(true, Ordering::SeqCst);
    let _ = run(&|| rig.poll(), &mut cutoff, 3);
    // The Stop's and the cutoff's. The mount reads stopped and gets nothing.
    assert_eq!(rig.guider.received(), ["stop", "stop"]);
    assert_eq!(rig.mount.received(), ["abort"]);
}

/// Issue #102 and ADR 0092: a Stop that another gate sends withdraws a PHD2
/// command whose intent is being written too.
#[test]
fn a_guider_command_interrupted_by_a_stop_sent_elsewhere_is_never_sent() {
    let rig = flip_rig();
    let release = Arc::new(AtomicBool::new(false));
    rig.log.with(|w| w.hold_intents = Some(release.clone()));
    let mut command = pin!(rig.gate.connect_guider("Guide", None));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(command.as_mut().poll(&mut cx).is_pending());
    rig.gate.note_stop_sent_elsewhere();
    release.store(true, Ordering::SeqCst);
    match command.as_mut().poll(&mut cx) {
        Poll::Ready(Err(Refusal::Withdrawn)) => {}
        other => panic!("{other:?}"),
    }
    assert!(rig.guider.received().is_empty());
    assert!(rig.mount.received().is_empty());
}
