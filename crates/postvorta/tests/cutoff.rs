//! The tracking cutoff against the fake INDI server and a real journal.
//!
//! What the fake does with guide pulses is read from the indi-eqmod source
//! and copied, not checked on a mount: a pending guide pulse restarts the RA
//! motor when its timer ends, a stop (abort) leaves the pulse timers running,
//! a tracking-off command sends the motors nothing once the tracking switch
//! reads off, and a reconnect reads tracking off while the motors may still
//! run. The figures here are made up and short.

mod rig;

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use postvorta::config::Meridian;
use postvorta::wiring::{RunningMount, cutoff_proposal, start_mount_with_cutoff};
use postvorta_core::CaptureError;
use postvorta_core::budget;
use postvorta_indi::{Client, Command, MountDeadlines};
use postvorta_model::{Degrees, Hours, OfDate, Outcome, Tracking};
use postvorta_motion::{Alert, Cause, Limits, NoRoom, Phase, Plan, PlanRefusal, Refusal, State};
use postvorta_testkit::indi::{FakeIndiServer, MOUNT, State as PropertyState};
use rig::*;
use tokio::time::{Instant, sleep};

use std::time::Instant as StdInstant;

const DEADLINES: MountDeadlines = MountDeadlines {
    connect: LONG,
    goto: LONG,
    slew: Duration::from_secs(20),
    tracking: Duration::from_secs(1),
    abort: LONG,
};

const SETTLE: Duration = Duration::from_secs(5);

/// The time the axes are held stopped is this, and a pulse has to be shorter.
const STATUS_TIMEOUT: Duration = Duration::from_secs(6);

fn limits() -> Limits {
    Limits {
        status_timeout: STATUS_TIMEOUT,
        position_jump: Degrees::new(0.5).unwrap(),
        arrival: Degrees::new(0.05).unwrap(),
        meridian_margin: Hours::new(0.1).unwrap(),
    }
}

/// `H_min` 1 s, `H_max` 20 s and a 12 s lead: the cutoff begins at 8 s past
/// the meridian. `H_end` is an hour past it.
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

type Alerts = Arc<Mutex<Vec<Alert>>>;

struct Cut {
    server: FakeIndiServer,
    client: Client,
    mount: RunningMount,
    alerts: Alerts,
    /// The target's right ascension of date, in hours.
    target_ra: f64,
    target: OfDate,
    _spy: Spy,
    _root: TempRoot,
    _session: postvorta::wiring::Session,
}

/// The mount tracking, known to the gate, with the cutoff running for a
/// target that is `before` of hour angle from the meridian (negative) or
/// `H` seconds past it.
async fn tracking_cutoff(h_seconds: f64) -> Cut {
    tracking_cutoff_with(h_seconds, DEADLINES, limits(), plan()).await
}

async fn tracking_cutoff_with(
    h_seconds: f64,
    deadlines: MountDeadlines,
    limits: Limits,
    plan: Plan,
) -> Cut {
    let (server, spy, root) = (fake(), Spy::default(), TempRoot::new());
    let session = create(&root, &spy).await;
    // The driver connected, as by an earlier client.
    let (other, mut claims) = Client::new(server.address());
    other.connect(LONG).await.unwrap();
    until(&other, |s| {
        s.switch(MOUNT, "CONNECTION", "CONNECT").settled().is_some()
    })
    .await;
    let handle = claims.take(MOUNT).unwrap();
    let connect = Command::Switch(vec![("CONNECT".to_string(), true)]);
    assert_eq!(
        handle.send("CONNECTION", connect, LONG).await,
        Outcome::Done
    );
    server.set_sidereal_time(5.0);

    let (client, mut claims) = Client::new(server.address());
    client.connect(LONG).await.unwrap();
    until(&client, |s| {
        s.switch(MOUNT, "CONNECTION", "CONNECT").settled().is_some()
    })
    .await;
    let alerts: Alerts = Arc::default();
    let seen = alerts.clone();
    // The target is `h_seconds` past the meridian at the time of the mount.
    let lst = server.sidereal_time();
    let target_ra = (lst - h_seconds / 3600.0).rem_euclid(24.0);
    let target = OfDate::new(Hours::new(target_ra).unwrap(), Degrees::new(40.0).unwrap()).unwrap();
    let mount = start_mount_with_cutoff(
        client.clone(),
        claims.take(MOUNT).unwrap(),
        session.journal.clone(),
        deadlines,
        SETTLE,
        limits,
        Duration::from_millis(50),
        plan,
        target,
        move |alert| seen.lock().unwrap().push(alert),
    );
    Cut {
        server,
        client,
        mount,
        alerts,
        target_ra,
        target,
        _spy: spy,
        _root: root,
        _session: session,
    }
}

impl Cut {
    /// Moves the mount's sidereal time so that the target is `seconds` past
    /// the meridian. It is sent at once, since the driver reads nothing while
    /// it times a pulse.
    fn set_h(&self, seconds: f64) {
        let lst = self.target_ra + seconds / 3600.0;
        self.server.set_sidereal_time(lst);
        let lst = self.server.sidereal_time().to_string();
        self.server
            .update(MOUNT, "TIME_LST", PropertyState::Ok, &[("LST", &lst)]);
    }

    fn gate(&self) -> &postvorta::wiring::MountGate {
        &self.mount.gate
    }

    /// The operator confirms the mount and turns tracking on.
    async fn track(&self) {
        self.confirm().await;
        let _ = self.gate().set_tracking(Tracking::On, None).await.unwrap();
        self.until_state(State::Known(Phase::Tracking)).await;
    }

    async fn confirm(&self) {
        let deadline = Instant::now() + LONG;
        let prompt = loop {
            match self.gate().ask_state() {
                Ok(prompt) => break prompt,
                Err(why) => {
                    assert!(Instant::now() < deadline, "{why:?}");
                    sleep(Duration::from_millis(20)).await;
                }
            }
        };
        self.gate().confirm_state(prompt, None).unwrap();
    }

    async fn until_state(&self, wanted: State) {
        let deadline = Instant::now() + LONG;
        while self.gate().state() != wanted {
            assert!(Instant::now() < deadline, "{:?}", self.gate().state());
            sleep(Duration::from_millis(20)).await;
        }
    }

    async fn until_alert(&self, found: impl Fn(&Alert) -> bool) {
        let deadline = Instant::now() + 2 * LONG;
        while !self.alerts.lock().unwrap().iter().any(&found) {
            assert!(
                Instant::now() < deadline,
                "{:?} {:?}",
                self.alerts.lock().unwrap(),
                self.gate().state()
            );
            sleep(Duration::from_millis(20)).await;
        }
    }

    /// What the mount was sent, with the property and the members it set.
    fn sent(&self) -> Vec<String> {
        self.server
            .received()
            .into_iter()
            .filter(|r| r.element.name.starts_with("new"))
            .filter(|r| r.element.attribute("device") == Some(MOUNT))
            // Only this gate's connection sends tracking commands here.
            .filter(|r| r.element.attribute("name") == Some("TELESCOPE_TRACK_STATE"))
            .map(|r| {
                r.element
                    .children
                    .iter()
                    .map(|c| format!("{}={}", c.attribute("name").unwrap(), c.text))
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .collect()
    }

    /// Tracking-off commands the mount was sent.
    fn tracking_off(&self) -> usize {
        self.sent()
            .iter()
            .filter(|s| s.contains("TRACK_OFF=On"))
            .count()
    }

    /// Waits for the fake to receive a tracking off: a command is only
    /// queued when the cutoff goes on, and is written and read later.
    async fn until_tracking_off(&self) {
        let deadline = Instant::now() + 2 * LONG;
        while self.tracking_off() == 0 {
            assert!(
                Instant::now() < deadline,
                "{:?}",
                self.alerts.lock().unwrap()
            );
            sleep(Duration::from_millis(20)).await;
        }
    }

    /// A guide pulse of `milliseconds` west, as PHD2 would send it. It is
    /// pending in the fake on return; its end is not waited for.
    async fn pulse(&self, milliseconds: f64) {
        let (other, mut claims) = Client::new(self.server.address());
        other.connect(LONG).await.unwrap();
        until(&other, |s| {
            s.number(MOUNT, "TELESCOPE_TIMED_GUIDE_WE", "TIMED_GUIDE_W")
                .settled()
                .is_some()
        })
        .await;
        let handle = claims.take(MOUNT).unwrap();
        let command = Command::Number(vec![
            ("TIMED_GUIDE_W".to_string(), milliseconds),
            ("TIMED_GUIDE_E".to_string(), 0.0),
        ]);
        // Queued by the call; the answer, Busy, ends nothing.
        drop(handle.send("TELESCOPE_TIMED_GUIDE_WE", command, LONG));
        let deadline = Instant::now() + LONG;
        while self
            .server
            .property(MOUNT, "TELESCOPE_TIMED_GUIDE_WE")
            .is_none_or(|p| p.state != PropertyState::Busy)
        {
            assert!(Instant::now() < deadline, "the pulse did not start");
            sleep(Duration::from_millis(20)).await;
        }
        // Keeps the connection of the sender until the pulse is over.
        tokio::spawn(async move {
            sleep(Duration::from_millis(milliseconds as u64 + 500)).await;
            drop(other);
        });
    }

    /// Whether the fake reports the RA motor as running.
    fn ra_running(&self) -> bool {
        let property = self.server.property(MOUNT, "RASTATUS").unwrap();
        property
            .members
            .iter()
            .any(|m| m.name == "RARunning" && m.value == "Ok")
    }
}

#[test]
fn the_cutoff_waits_for_a_pulse_then_turns_tracking_off_and_the_axes_stay_stopped() {
    runtime(async {
        // 6 s before the window opens at 8 s.
        let cut = tracking_cutoff(2.0).await;
        cut.track().await;
        // A pulse the guider sent, which is over before H_max.
        cut.pulse(2500.0).await;
        // Nothing is sent while the window has not begun.
        assert_eq!(cut.tracking_off(), 0);

        // Tracking off follows the pulse, not before it.
        cut.until_tracking_off().await;
        assert_eq!(cut.tracking_off(), 1);
        cut.until_state(State::Known(Phase::Stopped)).await;
        assert!(!cut.ra_running());
        // The axes stay stopped for the hold, with no alert, and nothing
        // is sent again.
        sleep(STATUS_TIMEOUT + Duration::from_secs(2)).await;
        assert_eq!(cut.gate().state(), State::Known(Phase::Stopped));
        assert_eq!(cut.tracking_off(), 1);
        assert!(cut.alerts.lock().unwrap().is_empty(), "{:?}", cut.alerts);
    });
}

#[test]
fn a_pulse_still_pending_at_h_max_restarts_the_motor_and_tracking_off_is_not_repeated() {
    runtime(async {
        // The test sets the sidereal time and ends the pulse, and the window,
        // the status timeout and the command deadline are long: no step has to
        // be quick.
        let secs = Duration::from_secs;
        // A command not written within its deadline is never sent.
        let deadlines = MountDeadlines {
            tracking: secs(5),
            ..DEADLINES
        };
        let limits = Limits {
            status_timeout: secs(60),
            ..limits()
        };
        let meridian = Meridian {
            h_min: secs(1),
            h_max: Some(secs(7200)),
            h_end: Some(secs(14_400)),
            cutoff_lead: Some(secs(3600)),
            exposure_margin: None,
        };
        let proposal = cutoff_proposal(&meridian, &limits).unwrap();
        let plan = proposal
            .approve(proposal.h_max(), proposal.h_end())
            .unwrap();
        let cut = tracking_cutoff_with(-3000.0, deadlines, limits, plan).await;
        cut.track().await;
        // A pulse property that stays Busy, as with guiding that goes on: the
        // cutoff waits for it to end, and does not send tracking off yet.
        cut.server
            .update(MOUNT, "TELESCOPE_TIMED_GUIDE_NS", PropertyState::Busy, &[]);
        cut.set_h(3700.0);
        let deadline = Instant::now() + LONG;
        while !cut.gate().cutoff_underway() {
            assert!(Instant::now() < deadline, "the cutoff did not begin");
            sleep(Duration::from_millis(20)).await;
        }
        sleep(Duration::from_millis(500)).await;
        assert_eq!(cut.gate().state(), State::Known(Phase::Tracking));
        assert_eq!(cut.tracking_off(), 0, "{:?}", cut.alerts.lock().unwrap());
        // A real pulse, with a timer, that is still pending when H_max comes.
        cut.server.hold_mount_pulses();
        cut.pulse(5000.0).await;
        cut.set_h(7300.0);
        cut.until_alert(|a| matches!(a, Alert::PulsesNotFinished))
            .await;
        cut.until_tracking_off().await;
        assert_eq!(cut.tracking_off(), 1);
        // The pulse's timer ends and the RA motor runs with tracking off. The
        // switch reads off, so another tracking off would send the motors
        // nothing: the cutoff alerts and the mount is unknown instead.
        cut.server.end_mount_pulses();
        cut.until_alert(|a| matches!(a, Alert::MayStillBeMoving(_)))
            .await;
        assert!(matches!(cut.gate().state(), State::Unknown(_)));
        assert!(cut.ra_running(), "the motor was restarted by the timer");
        sleep(Duration::from_millis(500)).await;
        assert_eq!(cut.tracking_off(), 1, "{:?}", cut.sent());
    });
}

#[test]
fn a_reconnect_reads_tracking_off_with_the_motor_running_and_the_cutoff_sends_nothing() {
    runtime(async {
        let cut = tracking_cutoff(2.0).await;
        cut.track().await;
        // The link drops and the driver reconnects by itself after two
        // seconds, with tracking off while the RA motor still runs.
        cut.server.drop_mount_link();
        let deadline = Instant::now() + LONG;
        loop {
            assert!(Instant::now() < deadline);
            let snapshot = cut.client.snapshot();
            let off = snapshot.switch(MOUNT, "TELESCOPE_TRACK_STATE", "TRACK_OFF");
            if off.settled() == Some(&true) && cut.ra_running() {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
        assert!(matches!(
            cut.gate().state(),
            State::Unknown(Cause::ConnectionLost)
        ));
        // The window and H_max pass with the mount unknown.
        cut.until_alert(|a| {
            matches!(
                a,
                Alert::MountUnknown {
                    past_limit: true,
                    ..
                }
            )
        })
        .await;
        assert_eq!(cut.tracking_off(), 0, "{:?}", cut.sent());
        assert!(cut.ra_running());
        assert!(matches!(cut.gate().state(), State::Unknown(_)));
    });
}

#[test]
fn a_stop_leaves_a_pulse_timer_running_and_the_restarted_motor_makes_the_mount_unknown() {
    runtime(async {
        // The window is far off: only the operator's Stop acts.
        let cut = tracking_cutoff(-3000.0).await;
        cut.track().await;
        cut.pulse(2500.0).await;
        sleep(Duration::from_millis(300)).await;
        let _ = cut.gate().stop(None).await;
        // The pulse's timer ends after the abort and puts the RA axis to
        // work again, before the reports could show the axes stopped. The
        // mount is then unknown, from the motor or from the stop that the
        // reports never confirmed.
        let deadline = Instant::now() + 3 * LONG;
        while !matches!(cut.gate().state(), State::Unknown(_)) {
            assert!(Instant::now() < deadline, "{:?}", cut.gate().state());
            sleep(Duration::from_millis(20)).await;
        }
        assert!(cut.ra_running());
        // Nothing was sent by a cutoff that has not begun.
        assert!(cut.alerts.lock().unwrap().is_empty());
    });
}

#[test]
fn an_exposure_starts_only_with_a_proof_that_it_and_the_margin_fit_before_the_cutoff() {
    runtime(async {
        let margin = Duration::from_millis(500);
        // Far from the window: it fits, and the proof is for its length only.
        let cut = tracking_cutoff(-3000.0).await;
        // The mount is unknown until the operator confirms it: no proof.
        let refused = budget::fits(cut.gate(), &plan(), cut.target, 0.05, margin).unwrap_err();
        assert!(matches!(refused, Refusal::Mount(_)), "{refused:?}");
        cut.track().await;
        let fits = budget::fits(cut.gate(), &plan(), cut.target, 0.05, margin).unwrap();

        let mut capture = rig().await;
        let mut other = light(1);
        other.seconds = 0.06;
        let error = capture
            .path
            .light_fitting(&other, fits, StdInstant::now)
            .await
            .unwrap_err();
        assert!(matches!(error, CaptureError::Refused(_)), "{error:?}");
        assert_eq!(exposures(&capture.server), 0);
        let saved = capture
            .path
            .light_fitting(&light(1), fits, StdInstant::now)
            .await
            .unwrap();
        assert_eq!(saved.frame, frame(1));
        assert_eq!(exposures(&capture.server), 1);

        // An exposure longer than the time left is refused, with its numbers.
        let long = budget::fits(cut.gate(), &plan(), cut.target, 3000.0, margin).unwrap_err();
        assert!(
            matches!(long, Refusal::NoRoom(NoRoom::Short { .. })),
            "{long:?}"
        );
        // Not a time at all.
        for seconds in [-1.0, f64::NAN] {
            let bad = budget::fits(cut.gate(), &plan(), cut.target, seconds, margin).unwrap_err();
            assert_eq!(bad, Refusal::NoRoom(NoRoom::NotALength));
        }
    });
}

#[test]
fn no_exposure_fits_once_the_cutoff_has_begun() {
    runtime(async {
        // 9 s past the meridian: the window opened at 8 s.
        let cut = tracking_cutoff(9.0).await;
        cut.confirm().await;
        let refused =
            budget::fits(cut.gate(), &plan(), cut.target, 0.01, Duration::ZERO).unwrap_err();
        assert_eq!(refused, Refusal::NoRoom(NoRoom::None));
    });
}

#[test]
fn a_configuration_without_h_max_or_the_lead_or_with_a_late_h_min_refuses_the_sequence() {
    let secs = Duration::from_secs;
    let meridian = |h_min: u64, h_max: Option<u64>, lead: Option<u64>| Meridian {
        h_min: secs(h_min),
        h_max: h_max.map(secs),
        h_end: Some(secs(3600)),
        cutoff_lead: lead.map(secs),
        exposure_margin: None,
    };
    let refused = |meridian: Meridian| cutoff_proposal(&meridian, &limits()).unwrap_err();
    assert_eq!(refused(meridian(300, None, Some(60))), PlanRefusal::NoHMax);
    assert_eq!(
        refused(meridian(300, Some(1200), None)),
        PlanRefusal::NoLead
    );
    // H_max - L is 1140 s.
    assert!(matches!(
        refused(meridian(1140, Some(1200), Some(60))),
        PlanRefusal::HMinNotBeforeCutoff { .. }
    ));
    // The lead has to hold the hold (the status timeout here) and two
    // journal waits.
    assert!(matches!(
        refused(meridian(300, Some(1200), Some(10))),
        PlanRefusal::LeadTooShort { .. }
    ));
    assert!(cutoff_proposal(&meridian(300, Some(1200), Some(60)), &limits()).is_ok());
    // The second side's limit: missing, and not later than H_max by the lead.
    let with_h_end = |h_end| Meridian {
        h_end,
        ..meridian(300, Some(1200), Some(60))
    };
    assert_eq!(refused(with_h_end(None)), PlanRefusal::NoHEnd);
    assert!(matches!(
        refused(with_h_end(Some(secs(1260)))),
        PlanRefusal::HEndNotAfterHMax { .. }
    ));
}

#[test]
fn a_budget_that_ran_out_while_the_exposure_waited_sends_nothing() {
    runtime(async {
        let cut = tracking_cutoff(-3000.0).await;
        cut.track().await;
        let fits = budget::fits(
            cut.gate(),
            &plan(),
            cut.target,
            0.05,
            Duration::from_millis(500),
        )
        .unwrap();
        let capture = rig().await;
        let mut path = capture.path;
        // The filter move and the journal sync took the time that was left.
        let later = || StdInstant::now() + Duration::from_secs(1_000_000);
        let error = path
            .light_fitting(&light(1), fits, later)
            .await
            .unwrap_err();
        assert!(matches!(error, CaptureError::Refused(_)), "{error:?}");
        assert_eq!(exposures(&capture.server), 0);
    });
}

#[test]
fn a_budget_that_runs_out_during_camera_setup_sends_no_exposure() {
    runtime(async {
        let cut = tracking_cutoff(-3000.0).await;
        cut.track().await;
        let fits = budget::fits(
            cut.gate(),
            &plan(),
            cut.target,
            0.05,
            Duration::from_millis(500),
        )
        .unwrap();
        let capture = rig().await;
        let mut path = capture.path;
        // In time at the check before the setup, and not after it.
        let looks = AtomicU32::new(0);
        let now = || {
            if looks.fetch_add(1, Ordering::Relaxed) == 0 {
                StdInstant::now()
            } else {
                StdInstant::now() + Duration::from_secs(1_000_000)
            }
        };
        let error = path.light_fitting(&light(1), fits, now).await.unwrap_err();
        assert!(matches!(error, CaptureError::Refused(_)), "{error:?}");
        assert_eq!(looks.load(Ordering::Relaxed), 2);
        assert_eq!(exposures(&capture.server), 0);
    });
}

#[test]
fn a_stalled_outcome_write_does_not_hold_up_the_cutoff() {
    runtime(async {
        let cut = tracking_cutoff(7.0).await;
        cut.confirm().await;
        // The outcome of tracking on, written when the reports show it, stalls.
        let held = cut._spy.stall_record("step_outcome");
        let _ = cut.gate().set_tracking(Tracking::On, None).await.unwrap();
        held.reached().await;
        // The window opens a second later and H_max is 13 s away; the stall
        // lasts 10 s. Tracking off has to go out before it ends.
        let deadline = Instant::now() + Duration::from_secs(8);
        while cut.tracking_off() == 0 {
            assert!(
                Instant::now() < deadline,
                "{:?} {:?}",
                cut.alerts.lock().unwrap(),
                cut.gate().state()
            );
            sleep(Duration::from_millis(50)).await;
        }
        let _ = held.release.send(());
    });
}
