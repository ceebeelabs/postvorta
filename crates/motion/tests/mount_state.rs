//! When the mount is known and unknown (ADR 0010; docs/02-mount.md, section
//! 5). The reports are made here: nothing in these tests shows how a real
//! mount or driver behaves.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use postvorta_model::{
    Axis, Degrees, Hours, IdleOrOk, Link, Motor, MountReport, NamedNumber, OfDate, OnCoordSet,
    Outcome, Park, PierSide, Reading, Shown, SiderealTime, TargetPierSide, Tracking, Why,
};
use postvorta_motion::{
    Cause, Change, Clock, Contradiction, Ending, Item, Limits, Motion, MountState, NotConfirmable,
    Phase, Refused, State,
};

const STATUS_TIMEOUT: Duration = Duration::from_secs(5);
const WITHIN: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_secs(1);

#[derive(Clone)]
struct TestClock(Arc<Mutex<Instant>>);

impl TestClock {
    fn advance(&self, by: Duration) {
        *self.0.lock().unwrap() += by;
    }
}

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

fn busy<T>() -> Reading<T> {
    Reading::Busy(Shown::nothing())
}

fn of_date(ra: f64, dec: f64) -> OfDate {
    let ra = Hours::new(ra.rem_euclid(24.0)).unwrap();
    OfDate::new(ra, Degrees::new(dec).unwrap()).unwrap()
}

/// A mount that polls once a second, and the state machine watching it.
struct Rig {
    clock: TestClock,
    mount: MountState<TestClock>,
    report: MountReport,
    lst: f64,
    /// Right ascension while following the sky, hour angle otherwise.
    held: f64,
    /// The RA axis follows the sky, whatever the tracking switch reads.
    follows_sky: bool,
    dec: f64,
}

impl Rig {
    /// Connected, stopped, and not yet observed.
    fn new() -> Self {
        Self::with_jump_limit(0.1)
    }

    fn with_jump_limit(degrees: f64) -> Self {
        let clock = TestClock(Arc::new(Mutex::new(Instant::now())));
        let limits = Limits {
            status_timeout: STATUS_TIMEOUT,
            position_jump: Degrees::new(degrees).unwrap(),
            arrival: Degrees::new(0.05).unwrap(),
            meridian_margin: Hours::new(0.1).unwrap(),
        };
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
        Self {
            mount: MountState::new(clock.clone(), limits),
            clock,
            report,
            lst: 5.0,
            held: 1.0,
            follows_sky: false,
            dec: 40.0,
        }
    }

    /// One driver poll a second later, as the state machine sees it.
    fn poll(&mut self) -> State {
        self.clock.advance(POLL);
        self.lst += 1.0 / 3600.0;
        self.report.sidereal_time =
            ok(SiderealTime::new(Hours::new(self.lst.rem_euclid(24.0)).unwrap()).unwrap());
        if let Reading::Settled(_) = self.report.position {
            self.set_position();
        }
        self.observe()
    }

    fn set_position(&mut self) {
        self.report.position = if self.follows_sky {
            ok(of_date(self.held, self.dec))
        } else {
            idle(of_date(self.lst - self.held, self.dec))
        };
    }

    /// The report as it is now, with no new poll.
    fn observe(&mut self) -> State {
        self.mount.observe(&self.report);
        self.mount.state()
    }

    /// The mount tracks: switch on, RA running.
    fn track(&mut self) {
        if !self.follows_sky {
            self.held = self.lst - self.held;
            self.follows_sky = true;
        }
        self.report.tracking = ok(Tracking::On);
        self.report.ra_axis.motor = ok(Motor::Running);
        self.report.dec_axis.motor = ok(Motor::Stopped);
        self.set_position();
    }

    /// The mount is stopped: switch off, both axes stopped.
    fn halt(&mut self) {
        if self.follows_sky {
            self.held = self.lst - self.held;
            self.follows_sky = false;
        }
        self.report.tracking = idle(Tracking::Off);
        self.report.ra_axis.motor = ok(Motor::Stopped);
        self.report.dec_axis.motor = ok(Motor::Stopped);
        self.set_position();
    }

    /// As during a slew: position busy, tracking off, both axes running.
    fn slew(&mut self) {
        self.halt();
        self.report.position = busy();
        self.report.ra_axis.motor = ok(Motor::Running);
        self.report.dec_axis.motor = ok(Motor::Running);
    }

    fn confirm(&mut self) -> Result<(), NotConfirmable> {
        let prompt = self.mount.ask()?;
        self.mount.confirm(prompt)
    }

    /// Three polls, which hold a full one, and the operator's confirmation.
    fn confirmed(mut self) -> Self {
        for _ in 0..3 {
            self.poll();
        }
        self.confirm().unwrap();
        self
    }

    fn stopped() -> Self {
        let mut rig = Self::new();
        rig.halt();
        let mut rig = rig.confirmed();
        assert_eq!(rig.mount.state(), State::Known(Phase::Stopped));
        rig
    }

    fn tracking() -> Self {
        let mut rig = Self::new();
        rig.track();
        let mut rig = rig.confirmed();
        assert_eq!(rig.mount.state(), State::Known(Phase::Tracking));
        rig
    }

    fn cause(&mut self) -> Cause {
        match self.mount.state() {
            State::Unknown(cause) => cause,
            state => panic!("the mount is {state:?}"),
        }
    }
}

const GOTO: Motion = Motion::Goto {
    side: PierSide::West,
};

const EVERY_MOTION: [Motion; 4] = [GOTO, Motion::Flip, Motion::TrackingOn, Motion::TrackingOff];

// Item 1: the core has just started

#[test]
fn start_is_unknown_whatever_the_driver_reports() {
    for tracking in [false, true] {
        let mut rig = Rig::new();
        assert_eq!(rig.cause(), Cause::Started);
        if tracking {
            rig.track();
        } else {
            rig.halt();
        }
        for _ in 0..10 {
            assert_eq!(rig.poll(), State::Unknown(Cause::Started));
        }
    }
}

#[test]
fn a_confirmation_does_not_survive_a_restart() {
    let mut before = Rig::tracking();
    let mut after = Rig::new();
    after.report = before.report.clone();
    for _ in 0..5 {
        after.mount.observe(&after.report);
        assert_eq!(after.poll(), State::Unknown(Cause::Started));
    }
    assert_eq!(before.poll(), State::Known(Phase::Tracking));
}

// Item 2: the connection was lost, even if it came back

#[test]
fn a_lost_server_connection_makes_the_mount_unknown_for_good() {
    let mut rig = Rig::tracking();
    rig.mount.connection_lost();
    assert_eq!(rig.cause(), Cause::ConnectionLost);
    for _ in 0..5 {
        assert_eq!(rig.poll(), State::Unknown(Cause::ConnectionLost));
    }
}

#[test]
fn a_loss_that_is_over_before_the_next_report_makes_the_mount_unknown_for_good() {
    for mut rig in [Rig::stopped(), Rig::tracking()] {
        // The connection reads as it did; only the count has grown.
        rig.report.connection_losses += 1;
        assert_eq!(rig.poll(), State::Unknown(Cause::ConnectionLost));
        for _ in 0..5 {
            assert!(matches!(rig.poll(), State::Unknown(_)));
        }
    }
}

#[test]
fn an_unchanged_loss_count_leaves_the_mount_known() {
    let mut rig = Rig::tracking();
    for _ in 0..5 {
        assert_eq!(rig.poll(), State::Known(Phase::Tracking));
    }
}

#[test]
fn a_device_connection_that_left_ok_makes_the_mount_unknown_for_good() {
    for link in [idle(Link::Disconnected), busy()] {
        let mut rig = Rig::stopped();
        rig.report.connection = link;
        assert!(matches!(rig.observe(), State::Unknown(_)));
        rig.report.connection = ok(Link::Connected);
        for _ in 0..5 {
            assert!(matches!(rig.poll(), State::Unknown(_)));
        }
    }
}

/// Any connect, the driver's automatic reconnect included, reads tracking off
/// while the motors may still run (a source reading; docs/02-mount.md,
/// section 1).
#[test]
fn a_tracking_off_reading_after_a_reconnect_does_not_make_it_known() {
    let mut rig = Rig::tracking();
    rig.report.connection = idle(Link::Disconnected);
    rig.observe();
    rig.report.connection = ok(Link::Connected);
    rig.halt();
    rig.report.ra_axis.motor = ok(Motor::Running);
    for _ in 0..5 {
        assert_eq!(rig.poll(), State::Unknown(Cause::Disconnected));
    }
    assert_eq!(
        rig.confirm(),
        Err(NotConfirmable::Reports(Cause::Contradiction(
            Contradiction::RunningWhileTrackingOff
        )))
    );
    // Even with every report in agreement, only the operator makes it known.
    rig.halt();
    for _ in 0..5 {
        assert_eq!(rig.poll(), State::Unknown(Cause::Disconnected));
    }
    rig.confirm().unwrap();
    assert_eq!(rig.mount.state(), State::Known(Phase::Stopped));
}

// Item 3: a command did not reach its expected end

#[test]
fn a_command_that_times_out_makes_the_mount_unknown() {
    for motion in [GOTO, Motion::Flip, Motion::TrackingOn] {
        let mut rig = Rig::stopped();
        let _sent = rig.mount.begin(motion, STATUS_TIMEOUT).unwrap();
        for _ in 0..4 {
            assert!(matches!(rig.poll(), State::Known(_)));
        }
        let timed_out = Cause::Command(motion, Ending::TimedOut);
        assert_eq!(rig.poll(), State::Unknown(timed_out));
    }
}

#[test]
fn a_timeout_needs_no_new_report() {
    let mut rig = Rig::tracking();
    let within = Duration::from_secs(2);
    let _sent = rig.mount.begin(Motion::TrackingOff, within).unwrap();
    rig.clock.advance(within);
    let timed_out = Cause::Command(Motion::TrackingOff, Ending::TimedOut);
    assert_eq!(rig.cause(), timed_out);
}

#[test]
fn a_command_that_failed_or_got_no_reply_makes_the_mount_unknown() {
    let text = || "scripted".to_string();
    for motion in EVERY_MOTION.into_iter().chain([Motion::Stop]) {
        for outcome in [Outcome::Failed(text()), Outcome::Refused(text())] {
            let mut rig = Rig::tracking();
            let sent = rig.mount.begin(motion, WITHIN).unwrap();
            rig.mount.ended(sent, &outcome);
            assert_eq!(rig.cause(), Cause::Command(motion, Ending::Failed));
        }
    }
    for motion in [GOTO, Motion::Flip, Motion::Stop] {
        let mut rig = Rig::tracking();
        let sent = rig.mount.begin(motion, WITHIN).unwrap();
        rig.mount.ended(sent, &Outcome::Unknown(text()));
        assert_eq!(rig.cause(), Cause::Command(motion, Ending::NoReply));
    }
}

/// The driver never answers a tracking command Ok, so its outcome is unknown
/// and the reports decide.
#[test]
fn a_tracking_command_is_judged_by_the_reports_and_not_its_unknown_outcome() {
    let mut rig = Rig::stopped();
    let sent = rig.mount.begin(Motion::TrackingOn, WITHIN).unwrap();
    rig.mount.ended(sent, &Outcome::Unknown("no Ok".into()));
    rig.track();
    assert_eq!(rig.poll(), State::Known(Phase::Tracking));
    let sent = rig.mount.begin(Motion::TrackingOff, WITHIN).unwrap();
    rig.mount.ended(sent, &Outcome::Unknown("no Ok".into()));
    rig.halt();
    assert_eq!(rig.poll(), State::Known(Phase::Stopped));
}

#[test]
fn a_stop_that_aborts_a_command_makes_the_mount_unknown() {
    for motion in [GOTO, Motion::Flip, Motion::TrackingOn] {
        let mut rig = Rig::stopped();
        let _sent = rig.mount.begin(motion, WITHIN).unwrap();
        let _stop = rig.mount.begin(Motion::Stop, WITHIN).unwrap();
        assert_eq!(rig.cause(), Cause::Command(motion, Ending::Aborted));
    }
}

#[test]
fn a_command_never_survives_into_a_restart_as_known() {
    let mut before = Rig::tracking();
    let _sent = before.mount.begin(GOTO, WITHIN).unwrap();
    let mut after = Rig::new();
    assert_eq!(after.poll(), State::Unknown(Cause::Started));
}

// Item 4: missing, Alert, pier side, stopped status updates

type Spoil = fn(&mut MountReport, Why);
type Act = fn(&mut Rig);

const READINGS: [(Item, Spoil); 14] = [
    (Item::Connection, |r, w| r.connection = Reading::Unknown(w)),
    (Item::Park, |r, w| r.park = Reading::Unknown(w)),
    (Item::Tracking, |r, w| r.tracking = Reading::Unknown(w)),
    (Item::RaInitialized, |r, w| {
        r.ra_axis.initialized = Reading::Unknown(w)
    }),
    (Item::RaMotor, |r, w| r.ra_axis.motor = Reading::Unknown(w)),
    (Item::DecInitialized, |r, w| {
        r.dec_axis.initialized = Reading::Unknown(w)
    }),
    (Item::DecMotor, |r, w| {
        r.dec_axis.motor = Reading::Unknown(w)
    }),
    (Item::PierSide, |r, w| r.pier_side = Reading::Unknown(w)),
    (Item::Position, |r, w| r.position = Reading::Unknown(w)),
    (Item::SiderealTime, |r, w| {
        r.sidereal_time = Reading::Unknown(w)
    }),
    (Item::TargetPierSide, |r, w| {
        r.target_pier_side = Reading::Unknown(w)
    }),
    (Item::OnCoordSet, |r, w| {
        r.on_coord_set = Reading::Unknown(w)
    }),
    (Item::SyncPoints, |r, w| r.sync_points = Reading::Unknown(w)),
    (Item::SyncDelta, |r, w| r.sync_delta = Reading::Unknown(w)),
];

/// Pier side with zero or two switches on reads unreadable.
#[test]
fn a_missing_reading_makes_the_mount_unknown_and_unconfirmable() {
    for (item, spoil) in READINGS {
        for why in [Why::Deleted, Why::Unreadable, Why::Stale] {
            let mut rig = Rig::tracking();
            spoil(&mut rig.report, why);
            let cause = Cause::Missing(item, why);
            assert_eq!(rig.observe(), State::Unknown(cause.clone()), "{item:?}");
            assert_eq!(rig.confirm(), Err(NotConfirmable::Reports(cause)));
        }
    }
}

#[test]
fn an_alert_makes_the_mount_unknown() {
    let mut rig = Rig::tracking();
    rig.report.position = Reading::Alert(Shown::nothing());
    assert_eq!(rig.observe(), State::Unknown(Cause::Alert(Item::Position)));
    let mut rig = Rig::stopped();
    rig.report.dec_axis.motor = Reading::Alert(Shown::nothing());
    assert_eq!(rig.observe(), State::Unknown(Cause::Alert(Item::DecMotor)));
}

#[test]
fn an_alert_or_a_missing_reading_ends_a_command_too() {
    for (item, spoil) in READINGS {
        for motion in EVERY_MOTION {
            let mut rig = Rig::tracking();
            let _sent = rig.mount.begin(motion, WITHIN).unwrap();
            spoil(&mut rig.report, Why::Deleted);
            let cause = Cause::Missing(item, Why::Deleted);
            assert_eq!(rig.observe(), State::Unknown(cause));
        }
    }
}

#[test]
fn status_updates_that_stop_make_the_mount_unknown() {
    let mut rig = Rig::tracking();
    // The same report again and again.
    for _ in 0..5 {
        rig.clock.advance(POLL);
        assert_eq!(rig.observe(), State::Known(Phase::Tracking));
    }
    rig.clock.advance(POLL);
    assert_eq!(rig.observe(), State::Unknown(Cause::StatusStopped));
    assert_eq!(rig.confirm(), Err(NotConfirmable::AwaitingPoll));
    // Updates that come back do not make it known.
    for _ in 0..3 {
        assert_eq!(rig.poll(), State::Unknown(Cause::StatusStopped));
    }
    rig.confirm().unwrap();
}

#[test]
fn stopped_updates_are_noticed_with_no_report_at_all() {
    let mut rig = Rig::stopped();
    rig.clock.advance(STATUS_TIMEOUT + POLL);
    assert_eq!(rig.cause(), Cause::StatusStopped);
}

// Item 5: reports that contradict the phase, or an axis not initialized

#[test]
fn an_axis_that_is_not_initialized_makes_the_mount_unknown() {
    let mut rig = Rig::stopped();
    rig.report.ra_axis.initialized = ok(false);
    let cause = Cause::Contradiction(Contradiction::NotInitialized);
    assert_eq!(rig.observe(), State::Unknown(cause.clone()));
    assert_eq!(rig.confirm(), Err(NotConfirmable::Reports(cause)));
}

#[test]
fn stopped_with_either_axis_running_is_unknown() {
    for ra in [true, false] {
        let mut rig = Rig::stopped();
        if ra {
            rig.report.ra_axis.motor = ok(Motor::Running);
        } else {
            rig.report.dec_axis.motor = ok(Motor::Running);
        }
        let running = Contradiction::RunningWhileTrackingOff;
        assert_eq!(rig.poll(), State::Unknown(Cause::Contradiction(running)));
    }
}

#[test]
fn tracking_with_the_ra_axis_stopped_is_unknown_and_a_dec_pulse_is_not() {
    let mut rig = Rig::tracking();
    rig.report.dec_axis.motor = ok(Motor::Running);
    assert_eq!(rig.poll(), State::Known(Phase::Tracking));
    rig.report.ra_axis.motor = ok(Motor::Stopped);
    let stopped = Contradiction::RaStoppedWhileTracking;
    assert_eq!(rig.poll(), State::Unknown(Cause::Contradiction(stopped)));
}

#[test]
fn a_go_to_or_flip_allows_slewing_reports_until_its_expected_end() {
    for (motion, side) in [(GOTO, PierSide::West), (Motion::Flip, PierSide::East)] {
        let mut rig = Rig::tracking();
        let sent = rig.mount.begin(motion, WITHIN).unwrap();
        rig.report.on_coord_set = busy();
        // Reports from before the driver took the command do not end it.
        assert_eq!(rig.poll(), State::Known(Phase::Goto));
        rig.report.on_coord_set = ok(OnCoordSet::Track);
        rig.slew();
        assert_eq!(rig.poll(), State::Known(Phase::Goto));
        rig.report.tracking = busy();
        rig.report.pier_side = ok(side);
        assert_eq!(rig.poll(), State::Known(Phase::Goto));
        // Arrived, with the RA axis not yet seen running again.
        rig.held = 2.0;
        rig.track();
        rig.report.ra_axis.motor = ok(Motor::Stopped);
        assert_eq!(rig.poll(), State::Known(Phase::Goto));
        rig.report.ra_axis.motor = ok(Motor::Running);
        assert_eq!(rig.poll(), State::Known(Phase::Tracking), "{motion:?}");
        rig.mount.ended(sent, &Outcome::Done);
        assert_eq!(rig.poll(), State::Known(Phase::Tracking));
    }
}

#[test]
fn a_go_to_that_ends_on_the_other_side_of_the_pier_does_not_end_as_expected() {
    for (motion, wrong) in [(GOTO, PierSide::East), (Motion::Flip, PierSide::West)] {
        let mut rig = Rig::tracking();
        let _sent = rig.mount.begin(motion, STATUS_TIMEOUT).unwrap();
        rig.slew();
        rig.poll();
        rig.report.pier_side = ok(wrong);
        rig.track();
        for _ in 0..3 {
            assert_eq!(rig.poll(), State::Known(Phase::Goto));
        }
        rig.poll();
        assert_eq!(rig.cause(), Cause::Command(motion, Ending::TimedOut));
    }
}

/// Slews as in the test above, and ends tracking at right ascension `ra`.
fn go_to_ends_at(rig: &mut Rig, side: PierSide, ra: f64) {
    rig.slew();
    rig.poll();
    rig.report.pier_side = ok(side);
    rig.report.on_coord_set = ok(OnCoordSet::Track);
    rig.follows_sky = false;
    rig.held = rig.lst - ra;
    rig.track();
}

#[test]
fn a_go_to_with_a_target_ends_where_the_position_reaches_it() {
    let mut rig = Rig::tracking();
    let target = of_date(2.0, rig.dec);
    let sent = rig
        .mount
        .begin_goto(PierSide::West, target, WITHIN)
        .unwrap();
    go_to_ends_at(&mut rig, PierSide::West, 2.0);
    assert_eq!(rig.poll(), State::Known(Phase::Tracking));
    rig.mount.ended(sent, &Outcome::Done);
    assert_eq!(rig.poll(), State::Known(Phase::Tracking));
}

#[test]
fn a_go_to_that_ends_tracking_on_the_right_side_elsewhere_does_not_end_as_expected() {
    // Another client's go-to that replaced this one: right side, tracking,
    // but not at the target.
    for (ra, dec) in [(2.0 + 0.2 / 15.0, 40.0), (2.0, 40.2)] {
        let mut rig = Rig::tracking();
        rig.dec = dec;
        let target = of_date(2.0, 40.0);
        let _sent = rig
            .mount
            .begin_goto(PierSide::West, target, STATUS_TIMEOUT)
            .unwrap();
        go_to_ends_at(&mut rig, PierSide::West, ra);
        for _ in 0..3 {
            assert_eq!(rig.poll(), State::Known(Phase::Goto), "{ra} {dec}");
        }
        rig.poll();
        let cause = Cause::Command(
            Motion::Goto {
                side: PierSide::West,
            },
            Ending::TimedOut,
        );
        assert_eq!(rig.cause(), cause);
    }
}

#[test]
fn tracking_off_or_stop_allows_running_axes_until_confirmed() {
    for motion in [Motion::TrackingOff, Motion::Stop] {
        let mut rig = Rig::tracking();
        let _sent = rig.mount.begin(motion, WITHIN).unwrap();
        rig.report.tracking = busy();
        assert_eq!(rig.poll(), State::Known(Phase::Stopping));
        rig.halt();
        rig.report.ra_axis.motor = ok(Motor::Running);
        assert_eq!(rig.poll(), State::Known(Phase::Stopping));
        rig.halt();
        assert_eq!(rig.poll(), State::Known(Phase::Stopped));
        // The exception ended with the command.
        rig.report.ra_axis.motor = ok(Motor::Running);
        assert!(matches!(rig.poll(), State::Unknown(_)));
    }
}

#[test]
fn axes_that_have_not_stopped_by_the_timeout_are_unknown() {
    let mut rig = Rig::tracking();
    let _sent = rig
        .mount
        .begin(Motion::TrackingOff, STATUS_TIMEOUT)
        .unwrap();
    rig.halt();
    rig.report.ra_axis.motor = ok(Motor::Running);
    for _ in 0..5 {
        rig.poll();
    }
    let timed_out = Cause::Command(Motion::TrackingOff, Ending::TimedOut);
    assert_eq!(rig.cause(), timed_out);
}

/// A second stop does not push the first one's timeout back.
#[test]
fn another_stop_keeps_the_earlier_timeout() {
    let mut rig = Rig::tracking();
    let _sent = rig
        .mount
        .begin(Motion::TrackingOff, STATUS_TIMEOUT)
        .unwrap();
    let _stop = rig.mount.begin(Motion::Stop, WITHIN).unwrap();
    rig.clock.advance(STATUS_TIMEOUT);
    assert_eq!(rig.cause(), Cause::Command(Motion::Stop, Ending::TimedOut));
}

#[test]
fn the_same_slewing_reports_with_no_command_are_unexplained_motion() {
    let mut rig = Rig::tracking();
    rig.slew();
    assert_eq!(rig.poll(), State::Unknown(Cause::Unexplained(Change::Goto)));
}

// Item 6: changes no command explains

#[test]
fn an_unexplained_pier_side_park_or_tracking_change_is_unknown() {
    let changes: [(Change, Act); 3] = [
        (Change::PierSide, |rig| {
            rig.report.pier_side = ok(PierSide::East);
        }),
        (Change::Park, |rig| rig.report.park = ok(Park::Parked)),
        (Change::Tracking, Rig::track),
    ];
    for (change, apply) in changes {
        let mut rig = Rig::stopped();
        apply(&mut rig);
        assert_eq!(rig.poll(), State::Unknown(Cause::Unexplained(change)));
    }
    let mut rig = Rig::tracking();
    rig.halt();
    let off = Cause::Unexplained(Change::Tracking);
    assert_eq!(rig.poll(), State::Unknown(off));
}

#[test]
fn a_jumping_position_is_unknown_and_sky_motion_is_not() {
    for mut rig in [Rig::stopped(), Rig::tracking()] {
        // Ten minutes of polls: a stopped mount's right ascension goes with
        // the sidereal time.
        for _ in 0..600 {
            assert!(matches!(rig.poll(), State::Known(_)));
        }
        rig.dec += 0.05;
        assert!(matches!(rig.poll(), State::Known(_)));
        rig.held += 0.02;
        let jumped = Cause::Unexplained(Change::Position);
        assert_eq!(rig.poll(), State::Unknown(jumped));
    }
}

#[test]
fn right_ascension_is_nothing_at_the_pole_and_wraps_at_midnight() {
    let mut rig = Rig::new();
    rig.dec = 90.0;
    rig.halt();
    let mut rig = rig.confirmed();
    rig.held += 6.0;
    assert_eq!(rig.poll(), State::Known(Phase::Stopped));

    let mut rig = Rig::new();
    rig.held = 23.999;
    rig.track();
    rig.held = 23.999;
    let mut rig = rig.confirmed();
    rig.held = 0.001;
    assert_eq!(rig.poll(), State::Known(Phase::Tracking));
}

#[test]
fn a_command_does_not_explain_a_park_or_pier_side_change() {
    for motion in [Motion::TrackingOn, Motion::TrackingOff] {
        let mut rig = Rig::stopped();
        let _sent = rig.mount.begin(motion, WITHIN).unwrap();
        rig.report.pier_side = ok(PierSide::East);
        let changed = Cause::Unexplained(Change::PierSide);
        assert_eq!(rig.poll(), State::Unknown(changed));
    }
    let mut rig = Rig::tracking();
    let _sent = rig.mount.begin(GOTO, WITHIN).unwrap();
    rig.report.park = ok(Park::Parked);
    assert_eq!(rig.poll(), State::Unknown(Cause::Unexplained(Change::Park)));
}

// Tracking on, until its expected end

#[test]
fn starting_to_track_ends_when_the_switch_is_on_and_ra_runs() {
    let mut rig = Rig::stopped();
    let _sent = rig.mount.begin(Motion::TrackingOn, WITHIN).unwrap();
    rig.report.tracking = busy();
    assert_eq!(rig.poll(), State::Known(Phase::StartingTracking));
    rig.track();
    rig.report.ra_axis.motor = ok(Motor::Stopped);
    assert_eq!(rig.poll(), State::Known(Phase::StartingTracking));
    rig.report.ra_axis.motor = ok(Motor::Running);
    assert_eq!(rig.poll(), State::Known(Phase::Tracking));
}

// Commands: refused while unknown, except the operator's Stop

#[test]
fn only_a_stop_may_be_sent_while_unknown_and_it_stays_unknown() {
    let mut rig = Rig::new();
    for _ in 0..3 {
        rig.poll();
    }
    for motion in EVERY_MOTION {
        let refused = rig.mount.begin(motion, WITHIN).map(|_| ());
        assert_eq!(refused, Err(Refused::Unknown(Cause::Started)), "{motion:?}");
    }
    let sent = rig.mount.begin(Motion::Stop, WITHIN).unwrap();
    rig.mount.ended(sent, &Outcome::Done);
    assert_eq!(rig.poll(), State::Unknown(Cause::Started));
}

#[test]
fn a_known_mount_takes_one_command_at_a_time() {
    for motion in EVERY_MOTION {
        let mut rig = Rig::tracking();
        let _sent = rig.mount.begin(motion, WITHIN).unwrap();
        for second in EVERY_MOTION {
            let refused = rig.mount.begin(second, WITHIN).map(|_| ());
            assert!(matches!(refused, Err(Refused::InProgress(_))));
        }
    }
}

#[test]
fn a_command_is_refused_once_the_status_has_stopped() {
    let mut rig = Rig::stopped();
    rig.clock.advance(STATUS_TIMEOUT + POLL);
    let refused = rig.mount.begin(GOTO, WITHIN).map(|_| ());
    assert_eq!(refused, Err(Refused::Unknown(Cause::StatusStopped)));
}

// Confirmation

#[test]
fn confirmation_needs_a_report() {
    let mut rig = Rig::new();
    assert_eq!(rig.confirm(), Err(NotConfirmable::NoReport));
}

/// The sync point count reads 0 until the driver has loaded its file, so
/// nothing is taken as complete before a full poll has passed.
#[test]
fn confirmation_waits_for_a_full_poll() {
    let mut rig = Rig::new();
    rig.halt();
    rig.observe();
    assert_eq!(rig.confirm(), Err(NotConfirmable::AwaitingPoll));
    rig.poll();
    // The same report again is not a poll.
    rig.observe();
    assert_eq!(rig.confirm(), Err(NotConfirmable::AwaitingPoll));
    rig.poll();
    rig.confirm().unwrap();
    assert_eq!(rig.confirm(), Err(NotConfirmable::AlreadyKnown));
}

#[test]
fn a_full_poll_is_counted_again_after_a_reconnect() {
    let mut rig = Rig::stopped();
    rig.mount.connection_lost();
    assert_eq!(rig.confirm(), Err(NotConfirmable::NoReport));
    rig.poll();
    rig.poll();
    assert_eq!(rig.confirm(), Err(NotConfirmable::AwaitingPoll));
    rig.poll();
    rig.confirm().unwrap();
}

#[test]
fn confirmation_is_refused_for_busy_or_inconsistent_reports() {
    let running = Contradiction::RunningWhileTrackingOff;
    let spoils: [(Cause, Act); 7] = [
        (Cause::Busy(Item::Tracking), |rig| {
            rig.report.tracking = busy();
        }),
        (Cause::Busy(Item::Position), |rig| {
            rig.report.position = busy();
        }),
        (Cause::Busy(Item::OnCoordSet), |rig| {
            rig.report.on_coord_set = busy();
        }),
        (Cause::Busy(Item::Park), |rig| rig.report.park = busy()),
        (Cause::Contradiction(running), |rig| {
            rig.report.dec_axis.motor = ok(Motor::Running);
        }),
        (
            Cause::Contradiction(Contradiction::RaStoppedWhileTracking),
            |rig| {
                rig.track();
                rig.report.ra_axis.motor = ok(Motor::Stopped);
            },
        ),
        (
            Cause::Contradiction(Contradiction::TrackingWhileParked),
            |rig| {
                rig.track();
                rig.report.park = ok(Park::Parked);
            },
        ),
    ];
    for (cause, spoil) in spoils {
        let mut rig = Rig::new();
        rig.halt();
        for _ in 0..3 {
            rig.poll();
        }
        spoil(&mut rig);
        rig.poll();
        assert_eq!(rig.confirm(), Err(NotConfirmable::Reports(cause)));
        assert_eq!(rig.mount.state(), State::Unknown(Cause::Started));
    }
}

#[test]
fn a_parked_mount_that_is_stopped_can_be_confirmed() {
    let mut rig = Rig::new();
    rig.report.park = ok(Park::Parked);
    rig.halt();
    let mut rig = rig.confirmed();
    assert_eq!(rig.mount.state(), State::Known(Phase::Stopped));
}

/// The operator confirms what they looked at, not what came after.
#[test]
fn a_prompt_is_withdrawn_when_what_it_showed_changes() {
    let changes: [Act; 5] = [
        |rig| rig.report.pier_side = ok(PierSide::East),
        |rig| rig.report.park = ok(Park::Parked),
        |rig| rig.dec += 1.0,
        Rig::track,
        |rig| rig.mount.connection_lost(),
    ];
    for change in changes {
        let mut rig = Rig::new();
        rig.halt();
        for _ in 0..3 {
            rig.poll();
        }
        let prompt = rig.mount.ask().unwrap();
        change(&mut rig);
        for _ in 0..3 {
            rig.poll();
        }
        assert_eq!(rig.mount.confirm(prompt), Err(NotConfirmable::Changed));
        assert!(matches!(rig.mount.state(), State::Unknown(_)));
        // A new look and a new answer are accepted.
        rig.confirm().unwrap();
    }
}

#[test]
fn a_prompt_still_stands_after_polls_that_change_nothing() {
    let mut rig = Rig::new();
    rig.halt();
    for _ in 0..3 {
        rig.poll();
    }
    let prompt = rig.mount.ask().unwrap();
    for _ in 0..100 {
        rig.poll();
    }
    rig.mount.confirm(prompt).unwrap();
}

#[test]
fn a_prompt_is_withdrawn_by_a_stop() {
    let mut rig = Rig::new();
    rig.track();
    for _ in 0..3 {
        rig.poll();
    }
    let prompt = rig.mount.ask().unwrap();
    let _stop = rig.mount.begin(Motion::Stop, WITHIN).unwrap();
    assert_eq!(rig.mount.confirm(prompt), Err(NotConfirmable::Changed));
}

#[test]
fn a_cause_says_what_is_unknown() {
    let cause = Cause::Missing(Item::PierSide, Why::Unreadable);
    assert_eq!(cause.to_string(), "the pier side is unknown: unreadable");
    let cause = Cause::Command(Motion::Flip, Ending::TimedOut);
    assert_eq!(cause.to_string(), "the flip did not end in time");
}

// Confirmation needs reports from after the last command

#[test]
fn a_stop_needs_a_fresh_full_poll_before_a_confirmation() {
    let mut unknown = Rig::new();
    unknown.track();
    for _ in 0..3 {
        unknown.poll();
    }
    // A go-to and a tracking on that the stop cuts short.
    let mut slewing = Rig::tracking();
    let _goto = slewing.mount.begin(GOTO, WITHIN).unwrap();
    let mut starting = Rig::tracking();
    let _on = starting.mount.begin(Motion::TrackingOn, WITHIN).unwrap();
    // A stop that times out before any report.
    let timed_out = Rig::tracking();
    for (mut rig, within) in [
        (unknown, WITHIN),
        (slewing, WITHIN),
        (starting, WITHIN),
        (timed_out, Duration::ZERO),
    ] {
        let _stop = rig.mount.begin(Motion::Stop, within).unwrap();
        assert_eq!(rig.confirm(), Err(NotConfirmable::AwaitingPoll));
        rig.poll();
        assert_eq!(rig.confirm(), Err(NotConfirmable::AwaitingPoll));
        rig.poll();
        rig.confirm().unwrap();
    }
}

#[test]
fn reports_from_before_a_stop_was_answered_do_not_confirm() {
    for outcome in [Outcome::Done, Outcome::Failed("scripted".into())] {
        let mut rig = Rig::new();
        rig.track();
        rig.poll();
        let stop = rig.mount.begin(Motion::Stop, WITHIN).unwrap();
        for _ in 0..3 {
            rig.poll();
        }
        let prompt = rig.mount.ask().unwrap();
        rig.mount.ended(stop, &outcome);
        assert_eq!(rig.mount.confirm(prompt), Err(NotConfirmable::Changed));
        assert_eq!(rig.confirm(), Err(NotConfirmable::AwaitingPoll));
        rig.poll();
        rig.poll();
        rig.confirm().unwrap();
    }
}

#[test]
fn a_command_that_failed_at_once_needs_a_fresh_full_poll() {
    for motion in EVERY_MOTION {
        let mut rig = Rig::tracking();
        let sent = rig.mount.begin(motion, WITHIN).unwrap();
        rig.mount.ended(sent, &Outcome::Failed("scripted".into()));
        assert_eq!(rig.confirm(), Err(NotConfirmable::AwaitingPoll));
    }
}

// Position jumps while tracking changes

#[test]
fn a_position_jump_while_tracking_changes_is_unknown() {
    for (motion, mut rig) in [
        (Motion::TrackingOn, Rig::stopped()),
        (Motion::TrackingOff, Rig::tracking()),
        (Motion::Stop, Rig::tracking()),
    ] {
        let _sent = rig.mount.begin(motion, WITHIN).unwrap();
        // The switch is busy, so the command has not ended.
        rig.report.tracking = busy();
        let position = *rig.report.position.settled().unwrap();
        rig.report.position = idle(of_date(position.ra().get(), position.dec().get() - 10.0));
        let jumped = Cause::Unexplained(Change::Position);
        assert_eq!(rig.observe(), State::Unknown(jumped), "{motion:?}");
    }
    // The report that would end the command, in right ascension.
    for (motion, mut rig) in [
        (Motion::TrackingOn, Rig::stopped()),
        (Motion::TrackingOff, Rig::tracking()),
    ] {
        let _sent = rig.mount.begin(motion, WITHIN).unwrap();
        if motion == Motion::TrackingOn {
            rig.track();
        } else {
            rig.halt();
        }
        rig.held += 1.0;
        let jumped = Cause::Unexplained(Change::Position);
        assert_eq!(rig.poll(), State::Unknown(jumped), "{motion:?}");
    }
}

/// The RA motor starts or stops anywhere between two reports: here 36 seconds
/// apart in sidereal time, which is more than the jump limit.
#[test]
fn sky_motion_while_tracking_changes_is_not_a_jump() {
    for early in [true, false] {
        let mut rig = Rig::stopped();
        let _sent = rig.mount.begin(Motion::TrackingOn, WITHIN).unwrap();
        if !early {
            rig.lst += 0.01;
        }
        rig.track();
        if early {
            rig.lst += 0.01;
        }
        assert_eq!(rig.poll(), State::Known(Phase::Tracking), "{early}");

        let _sent = rig.mount.begin(Motion::TrackingOff, WITHIN).unwrap();
        if !early {
            rig.lst += 0.01;
        }
        rig.halt();
        if early {
            rig.lst += 0.01;
        }
        assert_eq!(rig.poll(), State::Known(Phase::Stopped), "{early}");
    }
}

// A go-to ends with the position Ok

/// Another client's abort: the position goes Idle at once, while the tracking
/// switch and the motor lights still show what they did before the slew.
#[test]
fn a_go_to_aborted_before_the_next_poll_does_not_end_as_expected() {
    for motion in [GOTO, Motion::Flip] {
        let mut rig = Rig::tracking();
        if motion == Motion::Flip {
            rig = Rig::new();
            rig.report.pier_side = ok(PierSide::East);
            rig.track();
            rig = rig.confirmed();
        }
        let _sent = rig.mount.begin(motion, STATUS_TIMEOUT).unwrap();
        let tracked = rig.report.position.clone();
        let at = *tracked.settled().unwrap();
        rig.report.position = busy();
        assert_eq!(rig.observe(), State::Known(Phase::Goto));
        rig.report.position = idle(at);
        assert_eq!(rig.observe(), State::Known(Phase::Goto), "{motion:?}");
        // Nor does an Ok that follows the Idle.
        rig.report.position = tracked;
        assert_eq!(rig.observe(), State::Known(Phase::Goto), "{motion:?}");
        rig.clock.advance(STATUS_TIMEOUT);
        assert_eq!(rig.cause(), Cause::Command(motion, Ending::TimedOut));
    }
}

// A deadline that passes

/// Three polls, which hold a full one, within a deadline of four seconds; then
/// the deadline passes with no new report.
fn expire_after_polls(rig: &mut Rig) {
    for _ in 0..3 {
        rig.poll();
    }
    rig.clock.advance(POLL);
}

const SHORT: Duration = Duration::from_secs(4);

fn needs_a_fresh_full_poll(mut rig: Rig, case: &str) {
    assert_eq!(rig.confirm(), Err(NotConfirmable::AwaitingPoll), "{case}");
    rig.poll();
    assert_eq!(rig.confirm(), Err(NotConfirmable::AwaitingPoll), "{case}");
    rig.poll();
    assert_eq!(rig.confirm(), Ok(()), "{case}");
}

#[test]
fn a_command_that_timed_out_needs_a_fresh_full_poll() {
    for (motion, mut rig) in [
        (GOTO, Rig::tracking()),
        (Motion::TrackingOn, Rig::stopped()),
        (Motion::TrackingOff, Rig::tracking()),
        (Motion::Stop, Rig::tracking()),
    ] {
        let _sent = rig.mount.begin(motion, SHORT).unwrap();
        expire_after_polls(&mut rig);
        assert_eq!(rig.cause(), Cause::Command(motion, Ending::TimedOut));
        needs_a_fresh_full_poll(rig, &format!("{motion:?}"));
    }
}

/// A stop sent to an unknown mount, or one that cut a command short, has a
/// deadline too.
#[test]
fn a_stop_that_was_not_answered_in_time_needs_a_fresh_full_poll() {
    let mut unknown = Rig::new();
    unknown.track();
    unknown.poll();
    let mut cut = Rig::tracking();
    let _goto = cut.mount.begin(GOTO, WITHIN).unwrap();
    for (mut rig, case) in [(unknown, "unknown"), (cut, "cut short")] {
        let _stop = rig.mount.begin(Motion::Stop, SHORT).unwrap();
        for _ in 0..3 {
            rig.poll();
        }
        let prompt = rig.mount.ask().unwrap();
        rig.clock.advance(POLL);
        assert_eq!(rig.mount.confirm(prompt), Err(NotConfirmable::Changed));
        needs_a_fresh_full_poll(rig, case);
    }
}

/// The mount became unknown for another reason before the deadline.
#[test]
fn a_deadline_counts_after_the_mount_is_already_unknown() {
    for motion in EVERY_MOTION {
        let mut rig = Rig::tracking();
        let sent = rig.mount.begin(motion, SHORT).unwrap();
        // The driver's answer to a tracking command settles nothing.
        if matches!(motion, Motion::TrackingOn | Motion::TrackingOff) {
            rig.mount.ended(sent, &Outcome::Unknown("no Ok".into()));
        }
        rig.report.park = busy();
        rig.observe();
        rig.report.park = ok(Park::Unparked);
        expire_after_polls(&mut rig);
        needs_a_fresh_full_poll(rig, &format!("{motion:?}"));
    }
}

#[test]
fn the_deadline_of_an_answered_stop_withdraws_nothing() {
    let mut rig = Rig::new();
    rig.track();
    rig.poll();
    let stop = rig.mount.begin(Motion::Stop, SHORT).unwrap();
    rig.mount.ended(stop, &Outcome::Done);
    for _ in 0..3 {
        rig.poll();
    }
    let prompt = rig.mount.ask().unwrap();
    rig.clock.advance(POLL);
    rig.mount.confirm(prompt).unwrap();
}

// Property updates that arrive one at a time

/// Less than the 0.0042 degrees of one second of sidereal time at the equator.
const FINE: f64 = 0.001;

impl Rig {
    /// A poll as the driver sends it: the sidereal time, then the position.
    fn split_poll(&mut self) -> [State; 2] {
        self.clock.advance(POLL);
        self.lst += 1.0 / 3600.0;
        self.report.sidereal_time =
            ok(SiderealTime::new(Hours::new(self.lst.rem_euclid(24.0)).unwrap()).unwrap());
        let time = self.observe();
        self.set_position();
        [time, self.observe()]
    }

    /// At the equator, with a jump limit finer than a poll of sky motion.
    fn fine(tracking: bool) -> Self {
        let mut rig = Self::with_jump_limit(FINE);
        rig.dec = 0.0;
        if tracking {
            rig.track();
        } else {
            rig.halt();
        }
        for _ in 0..3 {
            rig.split_poll();
        }
        rig.confirm().unwrap();
        rig
    }
}

#[test]
fn a_time_that_arrives_before_the_position_is_not_a_jump() {
    for (tracking, phase) in [(false, Phase::Stopped), (true, Phase::Tracking)] {
        let mut rig = Rig::fine(tracking);
        for _ in 0..10 {
            assert_eq!(rig.split_poll(), [(); 2].map(|()| State::Known(phase)));
        }
        // A real jump of the same size is still seen.
        // Not one second, which a poll of sky motion would hide.
        rig.held += 2.0 / 3600.0;
        let jumped = State::Unknown(Cause::Unexplained(Change::Position));
        assert_eq!(rig.split_poll()[1], jumped);
    }
}

#[test]
fn a_prompt_stands_while_updates_arrive_one_at_a_time() {
    let mut rig = Rig::with_jump_limit(FINE);
    rig.dec = 0.0;
    rig.halt();
    for _ in 0..3 {
        rig.split_poll();
    }
    let prompt = rig.mount.ask().unwrap();
    for _ in 0..5 {
        rig.split_poll();
    }
    rig.mount.confirm(prompt).unwrap();
}

/// The switch and the motors can show the new state while the position is
/// still the one from before, and the RA motor changed between two polls.
#[test]
fn a_tracking_change_with_a_late_position_is_not_a_jump() {
    for (motion, was_tracking, phase) in [
        (Motion::TrackingOn, false, Phase::Tracking),
        (Motion::TrackingOff, true, Phase::Stopped),
    ] {
        let mut rig = Rig::fine(was_tracking);
        let _sent = rig.mount.begin(motion, WITHIN).unwrap();
        // Half a poll after the last one.
        rig.lst += 0.5 / 3600.0;
        let late = rig.report.position.clone();
        if was_tracking {
            rig.halt();
        } else {
            rig.track();
        }
        rig.lst += 0.5 / 3600.0;
        // The position as of this poll's time, which has yet to arrive.
        rig.set_position();
        let new = std::mem::replace(&mut rig.report.position, late);
        rig.clock.advance(POLL);
        rig.report.sidereal_time = ok(SiderealTime::new(Hours::new(rig.lst).unwrap()).unwrap());
        assert_eq!(rig.observe(), State::Known(phase), "{motion:?}");
        rig.report.position = new;
        assert_eq!(rig.observe(), State::Known(phase), "{motion:?}");
        for _ in 0..3 {
            assert_eq!(rig.split_poll()[1], State::Known(phase), "{motion:?}");
        }
    }
}
