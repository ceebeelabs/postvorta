//! The meridian flip step (ADR 0011, ADR 0026, ADR 0048; docs/02-mount.md,
//! section 3, "The step").
//!
//! The flip is a go-to to the target the mount already points at, sent once
//! the target is past the meridian by `H_min`, so that the driver picks the
//! other side of the pier. The driver has no flip command. Only the gate
//! sends it, and only against a [`FlipPrompt`] that the gate itself made
//! ([`MotionGate::ask_flip`]) and that nothing has withdrawn since.
//!
//! A prompt is made only when every precondition holds now, so a confirmation
//! that would come early has nothing to answer and is not queued. It is
//! withdrawn by anything that changes a precondition, including a change that
//! changes back between two reports it was not seen in only if the gate saw
//! the first one.
//!
//! How the driver and the mount behave rests on source reading and the fakes:
//! not checked on hardware (bench checks 7 and 9).

use std::fmt;
use std::future::Future;
use std::time::Duration;

use postvorta_model::{
    HourAngle, MountReport, NoPulse, OfDate, Outcome, Park, PierSide, Reading, Step, StepId,
    TargetPierSide, Tracking,
};

use super::{Attachment, GuiderRefusal, Inner, MotionGate, Refusal, Waiting};
use crate::pose::between;
use crate::{Cause, Clock, Ending, Item, Motion, Phase, Refused, State};

/// How often the guide pulse properties and the flip's end are looked at while
/// they are waited for. A choice, not a measurement.
const LOOK_EVERY: Duration = Duration::from_millis(100);

/// What a flip's preconditions read from the mount, to notice a change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Basis {
    park: Option<Park>,
    target_pier_side: Option<TargetPierSide>,
    pier_side: Option<PierSide>,
    tracking: Option<Tracking>,
}

impl Basis {
    fn of(report: &MountReport) -> Self {
        Self {
            park: report.park.settled().copied(),
            target_pier_side: report.target_pier_side.settled().copied(),
            pier_side: report.pier_side.settled().copied(),
            tracking: report.tracking.settled().copied(),
        }
    }
}

impl<C: Clock> Inner<C> {
    /// Counts a change of what the flip's preconditions read.
    pub(super) fn note_flip_basis(&mut self, report: &MountReport) {
        let now = Basis::of(report);
        if self.flip_basis.is_some_and(|before| before != now) {
            self.flip_changes += 1;
        }
        self.flip_basis = Some(now);
    }
}

/// Why the flip was not offered, or not sent. Nothing was sent to the mount.
#[derive(Clone, Debug, PartialEq)]
pub enum FlipRefusal {
    /// `H_min` is not known without the approved settings.
    NoSettings,
    /// The mount reports that it is parked.
    Parked,
    /// `TARGETPIERSIDE` is not `AUTO`: the driver would not pick the side from
    /// the target. It does not make the mount unknown, so it is checked here.
    TargetPierSide(TargetPierSide),
    /// A reading the flip needs is not settled.
    NotRead(Item),
    /// The flip is from `PIER_WEST`.
    NotWest(PierSide),
    /// The mount is known and not tracking, so it is not where a flip starts.
    NotTracking,
    /// The target is not yet past the meridian by `H_min`, and by the margin
    /// that makes the side the go-to ends on certain. The hour angle is left
    /// out: beside a time it gives the site's longitude.
    TooEarly,
    /// A guide pulse property was still busy after the longest pulse the setup
    /// allows. A pending pulse restarts the RA motor when its timer ends.
    PulsesBusy,
    /// The target is not the one the question was asked about.
    OtherTarget,
}

impl fmt::Display for FlipRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSettings => {
                f.write_str("the tracking limits are not approved, so H_min is not known")
            }
            Self::Parked => f.write_str("the mount reports that it is parked"),
            Self::TargetPierSide(side) => write!(f, "the target pier side is {side:?}, not AUTO"),
            Self::NotRead(item) => write!(f, "the mount's {item} is not settled"),
            Self::NotWest(side) => write!(f, "the mount is on the {side:?} side, not the West"),
            Self::NotTracking => f.write_str("the mount is not tracking"),
            Self::TooEarly => {
                f.write_str("the target is not yet far enough past the meridian for the flip")
            }
            Self::PulsesBusy => f.write_str(
                "a guide pulse was still being timed after the longest pulse the setup allows",
            ),
            Self::OtherTarget => f.write_str("the target is not the one the flip was offered for"),
        }
    }
}

/// The operator's go-ahead for one meridian flip. Only the gate makes one,
/// from [`MotionGate::ask_flip`]; it is used once, only by the gate that made
/// it, and it holds only while every precondition of the flip keeps holding:
/// a command, a Stop, a loss or confirmation of the mount, the cutoff
/// beginning, or a change of what the preconditions read withdraws it.
#[derive(Debug)]
#[must_use]
pub struct FlipPrompt {
    gate: u64,
    epoch: u64,
    changes: u64,
    target: OfDate,
    hour_angle: HourAngle,
}

impl FlipPrompt {
    /// The target's hour angle when the flip was offered.
    pub fn hour_angle(&self) -> HourAngle {
        self.hour_angle
    }
}

/// How a flip that was sent ended.
#[derive(Debug)]
#[must_use]
pub struct Flipped {
    /// The flip step's record.
    pub step: StepId,
    /// What the driver answered the go-to. The reports decide the end.
    pub answer: Outcome,
    /// `Ok` when the reports show `PIER_EAST`, tracking on, both axes
    /// initialized and the RA axis running; `Err` with the reason when the
    /// mount became unknown instead. Nothing is retried.
    pub ended: Result<(), Cause>,
}

fn pulses_clear(report: &MountReport) -> bool {
    let clear = |reading: &Reading<NoPulse>| reading.settled().is_some();
    clear(&report.guide_ns) && clear(&report.guide_we)
}

impl<M, J, S, C, G> MotionGate<M, J, S, C, G>
where
    M: postvorta_model::MountControl,
    J: postvorta_model::IntentJournal,
    S: postvorta_model::MountStatus,
    C: Clock,
    G: Attachment,
{
    /// What the readings alone say about a flip of `target`: the preconditions
    /// that do not depend on the motion phase. Returns the target's hour angle.
    fn flip_readings(
        &self,
        inner: &Inner<C>,
        report: &MountReport,
        target: OfDate,
    ) -> Result<HourAngle, Refusal> {
        let refuse = |why| Refusal::Flip(why);
        let plan = inner.plan.ok_or(refuse(FlipRefusal::NoSettings))?;
        match report.park.settled() {
            Some(Park::Unparked) => {}
            Some(Park::Parked) => return Err(refuse(FlipRefusal::Parked)),
            None => return Err(refuse(FlipRefusal::NotRead(Item::Park))),
        }
        match report.target_pier_side.settled() {
            Some(TargetPierSide::Auto) => {}
            Some(other) => return Err(refuse(FlipRefusal::TargetPierSide(*other))),
            None => return Err(refuse(FlipRefusal::NotRead(Item::TargetPierSide))),
        }
        match report.pier_side.settled() {
            Some(PierSide::West) => {}
            Some(other) => return Err(refuse(FlipRefusal::NotWest(*other))),
            None => return Err(refuse(FlipRefusal::NotRead(Item::PierSide))),
        }
        let lst = report
            .sidereal_time
            .settled()
            .ok_or(refuse(FlipRefusal::NotRead(Item::SiderealTime)))?;
        let hour_angle = HourAngle::new(*lst, target);
        // Past `H_min`, and past the margin, not on it: inside the margin no
        // side is predicted.
        let early = hour_angle.hours().get() < plan.h_min().as_secs_f64() / 3600.0
            || hour_angle.hours().get() <= self.limits.meridian_margin.get();
        if early {
            return Err(refuse(FlipRefusal::TooEarly));
        }
        Ok(hour_angle)
    }

    /// Every precondition of a flip that has not begun: [`Self::flip_readings`],
    /// a known mount that tracks, and a cutoff that is not being carried out.
    /// A cutoff that is over does not hold it back: the confirmed flip stands
    /// it down when it is sent (ADR 0048).
    fn flip_preconditions(
        &self,
        inner: &mut Inner<C>,
        report: &MountReport,
        target: OfDate,
    ) -> Result<HourAngle, Refusal> {
        match inner.state.state() {
            State::Unknown(cause) => return Err(Refusal::Mount(Refused::Unknown(cause))),
            State::Known(Phase::Tracking) => {}
            State::Known(Phase::Stopped) => return Err(Refusal::Flip(FlipRefusal::NotTracking)),
            State::Known(phase) => return Err(Refusal::Mount(Refused::InProgress(phase))),
        }
        if report.tracking.settled() != Some(&Tracking::On) {
            return Err(Refusal::Flip(FlipRefusal::NotTracking));
        }
        if inner
            .cutoff
            .is_some_and(|cut| cut.tracking_off == crate::TrackingOff::Pending)
        {
            return Err(Refusal::CutoffUnderway);
        }
        self.flip_readings(inner, report, target)
    }

    /// The question to the operator whether the mount may be flipped now, for
    /// `target`: the one it points at, in the epoch of date, converted for
    /// this question. It is made only if every precondition holds: the state
    /// is known, the mount is not parked, `TARGETPIERSIDE` is `AUTO`, the pier
    /// side is `PIER_WEST`, the mount tracks and the target is past the
    /// meridian by `H_min`. Before that there is nothing to confirm, so a
    /// confirmation cannot come early and wait. Nothing is sent. The caller
    /// asks only while no exposure is running.
    pub fn ask_flip(&self, target: OfDate) -> Result<FlipPrompt, Refusal> {
        let report = self.observe();
        let mut inner = self.lock();
        let hour_angle = self.flip_preconditions(&mut inner, &report, target)?;
        Ok(FlipPrompt {
            gate: self.id,
            epoch: inner.epoch,
            changes: inner.flip_changes,
            target,
            hour_angle,
        })
    }

    /// Whether `prompt` would still be taken: nothing that withdraws it has
    /// happened since it was made. It sends nothing and does not say that the
    /// flip is allowed now.
    pub fn flip_still_asked(&self, prompt: &FlipPrompt) -> bool {
        self.observe();
        let inner = self.lock();
        prompt.gate == self.id
            && prompt.epoch == inner.epoch
            && prompt.changes == inner.flip_changes
    }

    /// The meridian flip, once the operator has confirmed `prompt`, and until
    /// the reports show how it ended. `target` is the same target, in the
    /// epoch of date and converted for this command.
    ///
    /// It checks every precondition again, stops PHD2's capture (and goes only
    /// if the guider reads `Stopped`), waits until neither guide pulse
    /// property is Busy, writes the flip's intent, and only then sends the
    /// go-to: `ON_COORD_SET=TRACK`, then the target. The go-to is withdrawn,
    /// nothing aborted, if a precondition stops holding before its
    /// coordinates are queued. `still` is called with the gate's lock held, so
    /// it must not wait or call the gate.
    ///
    /// The flip ends only when the reports show `PIER_EAST`, tracking on, both
    /// axes initialized and the RA axis running ([`Flipped::ended`]). A go-to
    /// that is refused or fails, a reply that does not come, a report that
    /// contradicts these, or the deadline passing makes the mount unknown, and
    /// nothing is retried. A plate solve never confirms a flip.
    ///
    /// Sending it stands a finished tracking cutoff down (ADR 0048): the
    /// earlier targets no longer count, and the cutoff watches the second
    /// side's limit from what the reports then show. `sleep` waits for the
    /// given time.
    ///
    /// Only an operator's confirmation may reach it: the gate cannot tell who
    /// asked.
    pub async fn flip_while<F, Fut>(
        &self,
        prompt: FlipPrompt,
        target: OfDate,
        command_id: Option<&str>,
        still: &(dyn Fn() -> bool + Send + Sync),
        sleep: F,
    ) -> Result<Flipped, Refusal>
    where
        F: Fn(Duration) -> Fut + Send + Sync,
        Fut: Future<Output = ()> + Send,
    {
        let within = self.deadlines.goto;
        let report = self.observe();
        let (_busy, epoch) = {
            let mut inner = self.lock();
            if prompt.gate != self.id
                || prompt.epoch != inner.epoch
                || prompt.changes != inner.flip_changes
            {
                return Err(Refusal::Withdrawn);
            }
            if between(prompt.target, target) > self.limits.arrival.get() {
                return Err(Refusal::Flip(FlipRefusal::OtherTarget));
            }
            self.flip_preconditions(&mut inner, &report, target)?;
            (self.take(&mut inner)?, inner.epoch)
        };
        // PHD2's capture is stopped first, as for a go-to (ADR 0016).
        self.stop_guiding_first(command_id).await?;
        // Neither guide pulse property busy: a pending pulse restarts the RA
        // motor when its timer ends, even after guiding has stopped.
        let mut waited = Duration::ZERO;
        while !pulses_clear(&self.observe()) {
            if waited >= self.limits.status_timeout {
                return Err(Refusal::Flip(FlipRefusal::PulsesBusy));
            }
            sleep(LOOK_EVERY).await;
            waited += LOOK_EVERY;
        }
        let id = self.write_intent(Step::Flip { target }, command_id).await?;
        // Something may have happened while the guider stopped and the intent
        // was written, and the readings may have changed too.
        let now = self.observe();
        let begun = {
            let mut inner = self.lock();
            if inner.epoch == epoch && inner.flip_changes == prompt.changes {
                let ready = self.flip_preconditions(&mut inner, &now, target);
                let begun = match ready {
                    Ok(_) if self.guider.stopped() == Some(false) => {
                        Err(Refusal::Guider(GuiderRefusal::LeftStopped))
                    }
                    Ok(_) if !pulses_clear(&now) => Err(Refusal::Flip(FlipRefusal::PulsesBusy)),
                    Ok(_) if still() => inner
                        .state
                        .begin(Motion::Flip, within)
                        .map_err(Refusal::Mount),
                    Ok(_) => Err(Refusal::Withdrawn),
                    Err(refusal) => Err(refusal),
                };
                if begun.is_ok() {
                    inner.epoch += 1;
                    inner.moves += 1;
                    // The first side's watch ends with the flip, whatever its
                    // cutoff has done: the earlier targets do not count while
                    // the mount slews, or after it, and the second side's
                    // limit takes over on arrival. A finished cutoff is also
                    // stood down: it watches again.
                    if inner.cutoff.take().is_some() {
                        inner.confirmations += 1;
                        inner.confirmed_after = inner.lapses;
                    }
                    inner.pointed.clear();
                    inner.reported = None;
                    inner.given_spent = true;
                    inner.left_second_side = inner.second_side();
                    inner.left_tracking = true;
                    inner.pointed.push(target);
                }
                Some(begun)
            } else {
                None
            }
        };
        let sent = match begun {
            Some(Ok(sent)) => sent,
            Some(Err(refusal)) => {
                self.not_sent(
                    id,
                    "a precondition of the flip stopped holding before it was sent",
                )
                .await;
                return Err(refusal);
            }
            None => {
                self.not_sent(
                    id,
                    "something happened to the mount while the intent was written",
                )
                .await;
                return Err(Refusal::Withdrawn);
            }
        };
        self.lock().waiting.push(Waiting {
            step: id,
            motion: Motion::Flip,
        });
        // Asked again right before the coordinates, with the gate's lock held
        // from the check through the queueing (which does not wait).
        let authorize = |queue: &mut dyn FnMut()| {
            let report = self.observe();
            let mut inner = self.lock();
            let ok = inner.cutoff.is_none()
                && matches!(inner.state.state(), State::Known(Phase::Goto))
                && self.guider.stopped() != Some(false)
                && self.flip_readings(&inner, &report, target).is_ok()
                && still();
            if ok {
                queue();
            }
            ok
        };
        let answer = self.control.goto(target, &authorize).await;
        let mut record = false;
        {
            let mut inner = self.lock();
            inner.state.ended(sent, &answer);
            inner.note_lapse();
            if !matches!(answer, Outcome::Done) && !inner.queued.contains(&id) {
                // Failed, refused or unanswered: the mount is unknown now, and
                // the answer is the record.
                inner.waiting.retain(|w| w.step != id);
                inner.ended.retain(|e| e.0 != id);
                record = true;
            }
        }
        if record {
            self.record(id, &answer).await;
            let cause = match self.state() {
                State::Unknown(cause) => cause,
                // `ended` made it unknown, so this is not reached; the command's
                // own failure is the reason if it ever is.
                State::Known(_) => Cause::Command(Motion::Flip, Ending::Failed),
            };
            return Ok(Flipped {
                step: id,
                answer,
                ended: Err(cause),
            });
        }
        // The reports decide the end, before the deadline of the go-to.
        let ended = loop {
            let _ = self.refresh().await;
            match self.state() {
                State::Known(Phase::Tracking) => break Ok(()),
                State::Unknown(cause) => break Err(cause),
                State::Known(Phase::Goto) => sleep(LOOK_EVERY).await,
                // A Stop that completed while the outcome was written leaves
                // the mount known and stopped: the go-to is over, and nothing
                // is left to wait for.
                State::Known(_) => break Err(Cause::Command(Motion::Flip, Ending::Aborted)),
            }
        };
        Ok(Flipped {
            step: id,
            answer,
            ended,
        })
    }
}

impl From<FlipRefusal> for Refusal {
    fn from(why: FlipRefusal) -> Self {
        Self::Flip(why)
    }
}
