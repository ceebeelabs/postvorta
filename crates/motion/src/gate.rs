//! The motion gate (ADR 0029; docs/07-architecture.md, section 3).
//!
//! It owns the [`MountControl`], so no other code can command the mount. For
//! each command it checks the mount's state and the confirmation, writes the
//! intent and refuses if that fails, sends, and judges the end from what the
//! mount reports.
//!
//! The gate waits for nothing but its own command's answer and the journal:
//! it holds no lock across either, and an operator's [`MotionGate::stop`]
//! never waits for the journal or for another command.
//!
//! It has go-to, tracking on and off and Stop. It has no flip, sync, park or
//! unpark yet (the flip comes with its own issue; the alpha has no sync, park
//! or unpark).

use std::fmt;
use std::future::{Future, poll_fn};
use std::pin::pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::task::Poll;
use std::time::Duration;

use postvorta_model::{
    DeviceRole, HourAngle, Hours, Intent, IntentJournal, JournalError, Link, MountControl,
    MountReport, MountStatus, NamedNumber, OfDate, Outcome, Park, PierSide, Step, StepId,
    StepResult, TargetPierSide, Tracking,
};

use crate::pose::between;
use crate::{
    Clock, Item, Limits, Motion, MountState, NotConfirmable, Phase, Prompt, Refused, State,
};

/// How long each command may take before the mount is unknown. No figure is
/// measured on hardware, so there is no default.
#[derive(Clone, Copy, Debug)]
pub struct Deadlines {
    pub tracking: Duration,
    pub stop: Duration,
    /// From the first message of a go-to to the mount tracking at the target:
    /// the slew itself included.
    pub goto: Duration,
}

/// Why a command was not sent.
#[derive(Debug, PartialEq)]
pub enum Refusal {
    /// The mount is unknown, or another command is in progress.
    Mount(Refused),
    /// A go-to that the mount's readings do not allow.
    Goto(GotoRefusal),
    /// Only an unknown mount is connected.
    NotUnknown,
    /// Another command of the gate has not ended.
    Busy,
    /// The intent could not be written and synced.
    Journal(JournalError),
    /// The operator's confirmation was answered or withdrawn: something
    /// happened after the question was asked.
    Withdrawn,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Mount(Refused::Unknown(cause)) => {
                write!(f, "the mount's state is unknown: {cause}")
            }
            Self::Mount(Refused::InProgress(phase)) => {
                write!(f, "a mount command is in progress ({phase:?})")
            }
            Self::Goto(why) => why.fmt(f),
            Self::NotUnknown => f.write_str("the mount's state is known"),
            Self::Busy => f.write_str("another mount command has not ended"),
            Self::Journal(error) => error.fmt(f),
            Self::Withdrawn => f.write_str("the confirmation is no longer valid"),
        }
    }
}

impl std::error::Error for Refusal {}

/// Why a go-to was not sent, from what the mount reports. Nothing was sent.
#[derive(Clone, Debug, PartialEq)]
pub enum GotoRefusal {
    /// The mount reports that it is parked.
    Parked,
    /// `TARGETPIERSIDE` is not `AUTO`: the driver would not pick the side
    /// from the target, and may collide when forced. The core never changes
    /// it.
    TargetPierSide(TargetPierSide),
    /// A reading the go-to needs is not settled.
    NotRead(Item),
    /// The mount is on the west side with the target within the margin of
    /// the meridian or past it, and the go-to would flip, which only the
    /// flip step does after the operator confirms it.
    WouldFlip {
        hour_angle: HourAngle,
        margin: Hours,
    },
    /// The target is on the other side of the pier, and the operator did not
    /// approve this target for that side.
    SideChange { now: PierSide, expected: PierSide },
    /// The target is within the meridian margin of hour angle zero, on
    /// either side: the driver's sync corrections and the pointing error can
    /// put the mount on either side of the pier, so no side is predicted. The
    /// operator has to approve a side for this target.
    SideUncertain {
        hour_angle: HourAngle,
        margin: Hours,
    },
}

impl fmt::Display for GotoRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parked => f.write_str("the mount reports that it is parked"),
            Self::TargetPierSide(side) => write!(f, "the target pier side is {side:?}, not AUTO"),
            Self::NotRead(item) => write!(f, "the mount's {item} is not settled"),
            Self::WouldFlip { hour_angle, margin } => write!(
                f,
                "the target is at hour angle {:.4} h with the mount on the west side, within \
                 {:.4} h of the meridian or past it: a go-to would flip",
                hour_angle.hours().get(),
                margin.get()
            ),
            Self::SideChange { now, expected } => write!(
                f,
                "the target puts the mount on the {expected:?} side, now {now:?}: the operator \
                 has to approve this target for that side"
            ),
            Self::SideUncertain { hour_angle, margin } => write!(
                f,
                "the target is at hour angle {:.4} h, within {:.4} h of the meridian: the side \
                 the go-to ends on is uncertain, and the operator has to approve a side for \
                 this target",
                hour_angle.hours().get(),
                margin.get()
            ),
        }
    }
}

/// What a go-to to a target would do, from what the mount reports now. Show
/// it to the operator before they approve a new target that changes sides.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Prediction {
    /// The target's hour angle at the mount's sidereal time.
    pub hour_angle: HourAngle,
    /// The pier side the mount reports.
    pub now: PierSide,
    /// The side the go-to is expected to end on. `None` when the target is
    /// within the meridian margin of hour angle zero, on either side: the
    /// sign of the hour angle does not decide it there.
    pub expected: Option<PierSide>,
    /// The meridian margin that was applied.
    pub margin: Hours,
}

impl Prediction {
    /// Whether the go-to is expected to end on the other side. `false` for
    /// an uncertain side; check [`Prediction::side_uncertain`] too.
    pub fn changes_side(&self) -> bool {
        self.expected.is_some_and(|expected| expected != self.now)
    }

    /// The target is within the margin of the meridian: any side is possible,
    /// and a go-to needs the operator's approval of one.
    pub fn side_uncertain(&self) -> bool {
        self.expected.is_none()
    }
}

/// A command that was sent.
#[derive(Debug)]
#[must_use]
pub struct Executed {
    /// What the command's own answer said. For tracking it does not decide
    /// the end: the reports do ([`MotionGate::refresh`]).
    pub outcome: Outcome,
    /// The step. `None` only for a stop whose intent was not recorded.
    pub step: Option<StepId>,
    /// Whether the intent was recorded. It is always `Ok` except for a stop,
    /// which is sent with a journal that cannot be written.
    pub recorded: Result<(), JournalError>,
}

/// The operator's go-ahead to connect the mount driver, which is allowed
/// while the mount is unknown. Only the gate makes one, from
/// [`MotionGate::ask_connect`]; it can be used once, and not after anything
/// else has happened to the mount.
#[derive(Debug)]
#[must_use]
pub struct ConnectPrompt {
    gate: u64,
    epoch: u64,
}

/// The question to the operator whether the mount is as reported, from
/// [`MotionGate::ask_state`]. It is answered at most once, and only by the
/// gate that asked.
#[derive(Debug)]
#[must_use]
pub struct StatePrompt {
    gate: u64,
    prompt: Prompt,
    sync: SyncData,
}

impl StatePrompt {
    /// The sync data the driver reports, to show the operator (ADR 0012).
    pub fn sync(&self) -> &SyncData {
        &self.sync
    }
}

/// The sync points and sync delta the driver holds. Postvorta sends no sync
/// and never clears them; the operator acknowledges what is there before the
/// mount is made known.
#[derive(Clone, Debug, PartialEq)]
pub struct SyncData {
    pub points: u32,
    pub delta: Vec<NamedNumber>,
}

impl SyncData {
    /// No point and a zero delta.
    pub fn is_clear(&self) -> bool {
        self.points == 0 && self.delta.iter().all(|n| n.value == 0.0)
    }
}

fn sync_of(report: &MountReport) -> Option<SyncData> {
    Some(SyncData {
        points: *report.sync_points.settled()?,
        delta: report.sync_delta.settled()?.clone(),
    })
}

/// Tells one gate from another, so that a question put to one is not
/// answered at another.
static GATES: AtomicU64 = AtomicU64::new(1);

/// A tracking command or go-to whose end the reports are to show.
struct Waiting {
    step: StepId,
    motion: Motion,
}

struct Inner<C> {
    state: MountState<C>,
    /// A command of the gate is between its check and its end.
    busy: bool,
    /// Counts what withdraws a [`ConnectPrompt`].
    epoch: u64,
    waiting: Vec<Waiting>,
    /// Tracking commands whose end the reports have shown, not yet recorded.
    ended: Vec<(StepId, StepResult, String)>,
    /// Steps whose terminal outcome `refresh` has taken to write, so that the
    /// adapter's answer adds none.
    queued: Vec<StepId>,
    /// The last report showed the device connected.
    linked: bool,
    /// The adapter's count of connection losses at the last report.
    losses: Option<u64>,
}

/// Frees the gate for the next command when a command ends or is dropped.
struct Busy<'a, C>(&'a Mutex<Inner<C>>);

impl<C> Drop for Busy<'_, C> {
    fn drop(&mut self) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).busy = false;
    }
}

pub struct MotionGate<M, J, S, C> {
    control: M,
    journal: J,
    status: S,
    deadlines: Deadlines,
    limits: Limits,
    id: u64,
    inner: Mutex<Inner<C>>,
}

impl<M, J, S, C> MotionGate<M, J, S, C>
where
    M: MountControl,
    J: IntentJournal,
    S: MountStatus,
    C: Clock,
{
    /// The mount is unknown until the operator confirms it.
    pub fn new(
        control: M,
        journal: J,
        status: S,
        clock: C,
        limits: Limits,
        deadlines: Deadlines,
    ) -> Self {
        Self {
            control,
            journal,
            status,
            deadlines,
            limits,
            id: GATES.fetch_add(1, Ordering::Relaxed),
            inner: Mutex::new(Inner {
                state: MountState::new(clock, limits),
                busy: false,
                epoch: 0,
                waiting: Vec::new(),
                ended: Vec::new(),
                queued: Vec::new(),
                linked: false,
                losses: None,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner<C>> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes in the report, and latches the end of each waiting tracking
    /// command that it shows, before another command can change the phase.
    fn observe(&self) -> MountReport {
        let report: MountReport = self.status.report();
        let mut inner = self.lock();
        inner.state.observe(&report);
        // A loss that the reports show withdraws every earlier confirmation,
        // also when the device is back in the next report.
        let linked = report.connection.settled() == Some(&Link::Connected);
        if inner.linked && !linked {
            inner.epoch += 1;
        }
        inner.linked = linked;
        if inner
            .losses
            .is_some_and(|seen| seen != report.connection_losses)
        {
            inner.epoch += 1;
        }
        inner.losses = Some(report.connection_losses);
        let state = inner.state.state();
        for one in std::mem::take(&mut inner.waiting) {
            let end = match (&state, one.motion) {
                (State::Known(Phase::Tracking), Motion::TrackingOn | Motion::Goto { .. })
                | (State::Known(Phase::Stopped), Motion::TrackingOff) => {
                    Some((StepResult::Done, "the reports show it".to_string()))
                }
                (State::Unknown(cause), _) => Some((
                    StepResult::Unknown,
                    format!("the mount is unknown: {cause}"),
                )),
                _ => None,
            };
            match end {
                Some((result, reported)) => inner.ended.push((one.step, result, reported)),
                None => inner.waiting.push(one),
            }
        }
        report
    }

    /// The state now.
    pub fn state(&self) -> State {
        self.observe();
        self.lock().state.state()
    }

    /// Takes in the mount's report and records the end of each tracking
    /// command that its reports have settled. Call it at every change of the
    /// report, and at least as often as the shortest command deadline, so that
    /// a deadline that passes is noticed.
    pub async fn refresh(&self) -> Result<(), JournalError> {
        self.observe();
        // Taken and marked together, so that the adapter's answer to a step
        // that is taken here adds no second terminal outcome.
        let settled = {
            let mut inner = self.lock();
            let settled = std::mem::take(&mut inner.ended);
            inner.queued.extend(settled.iter().map(|e| e.0));
            settled
        };
        // Every outcome is queued before the first write is awaited, so a
        // slow write cannot let anything else be queued between them.
        let writes: Vec<_> = settled
            .iter()
            .map(|(step, result, reported)| self.journal.step_outcome(*step, *result, reported))
            .collect();
        let mut first = Ok(());
        for write in writes {
            first = first.and(write.await);
        }
        first
    }

    /// The mount's connection to the server or the device was lost. Call it
    /// for every loss, also one that a report does not show because it is over
    /// before the next.
    pub fn connection_lost(&self) {
        let mut inner = self.lock();
        inner.epoch += 1;
        inner.state.connection_lost();
    }

    /// The question to the operator whether the mount is as reported.
    pub fn ask_state(&self) -> Result<StatePrompt, NotConfirmable> {
        let report = self.observe();
        let prompt = self.lock().state.ask()?;
        let sync = sync_of(&report).ok_or(NotConfirmable::NoReport)?;
        Ok(StatePrompt {
            gate: self.id,
            prompt,
            sync,
        })
    }

    /// The operator looked at the mount and says it is as reported.
    ///
    /// If the driver holds sync data ([`SyncData::is_clear`] is false), the
    /// operator has to acknowledge exactly those values in `acknowledged`; a
    /// missing or different acknowledgment confirms nothing. The sync data
    /// changing after the question was asked withdraws it.
    pub fn confirm_state(
        &self,
        prompt: StatePrompt,
        acknowledged: Option<&SyncData>,
    ) -> Result<(), NotConfirmable> {
        if prompt.gate != self.id {
            return Err(NotConfirmable::Changed);
        }
        let report = self.observe();
        if sync_of(&report).as_ref() != Some(&prompt.sync) {
            return Err(NotConfirmable::Changed);
        }
        if !prompt.sync.is_clear() && acknowledged != Some(&prompt.sync) {
            return Err(NotConfirmable::SyncDataNotAcknowledged);
        }
        let mut inner = self.lock();
        inner.epoch += 1;
        inner.state.confirm(prompt.prompt)
    }

    /// The question whether to connect the mount driver. Only an unknown
    /// mount has one: a known mount is connected.
    pub fn ask_connect(&self) -> Result<ConnectPrompt, Refusal> {
        self.observe();
        let mut inner = self.lock();
        match inner.state.state() {
            State::Unknown(_) => Ok(ConnectPrompt {
                gate: self.id,
                epoch: inner.epoch,
            }),
            State::Known(_) => Err(Refusal::NotUnknown),
        }
    }

    /// Connects the mount driver, once the operator has said to. The state
    /// stays unknown: it is for the operator to confirm from the reports
    /// that follow. Whether connecting changes tracking is not verified.
    pub async fn connect(
        &self,
        confirmation: ConnectPrompt,
        command_id: Option<&str>,
    ) -> Result<Executed, Refusal> {
        self.observe();
        let _busy = {
            let mut inner = self.lock();
            if confirmation.gate != self.id || confirmation.epoch != inner.epoch {
                return Err(Refusal::Withdrawn);
            }
            if !matches!(inner.state.state(), State::Unknown(_)) {
                return Err(Refusal::NotUnknown);
            }
            self.take(&mut inner)?
        };
        let step = Step::Connect(DeviceRole::Mount);
        let id = self.write_intent(step, command_id).await?;
        // Something may have happened while the intent was written.
        self.observe();
        let withdrawn = {
            let mut inner = self.lock();
            let withdrawn = confirmation.gate != self.id || confirmation.epoch != inner.epoch;
            if !withdrawn {
                inner.epoch += 1;
            }
            withdrawn
        };
        if withdrawn {
            self.not_sent(id, "the confirmation was withdrawn").await;
            return Err(Refusal::Withdrawn);
        }
        let outcome = self.control.connect().await;
        // Nothing of the state is changed: only reports make it known.
        self.record(id, &outcome).await;
        Ok(Executed {
            outcome,
            step: Some(id),
            recorded: Ok(()),
        })
    }

    /// Tracking on or off. The command's answer does not end it: the mount's
    /// reports do, within the deadline (the EQMod driver answers tracking on
    /// with Busy and never Ok).
    pub async fn set_tracking(
        &self,
        tracking: Tracking,
        command_id: Option<&str>,
    ) -> Result<Executed, Refusal> {
        let (motion, step) = match tracking {
            Tracking::On => (Motion::TrackingOn, Step::TrackingOn),
            Tracking::Off => (Motion::TrackingOff, Step::TrackingOff),
        };
        let within = self.deadlines.tracking;
        let (_busy, epoch) = self.allowed()?;
        let id = self.write_intent(step, command_id).await?;
        self.observe();
        let begun = {
            let mut inner = self.lock();
            // A Stop, a loss or a confirmation while the intent was written
            // cancels this command.
            if inner.epoch == epoch {
                let begun = inner.state.begin(motion, within);
                if begun.is_ok() {
                    inner.epoch += 1;
                }
                Some(begun)
            } else {
                None
            }
        };
        let Some(begun) = begun else {
            self.not_sent(
                id,
                "something happened to the mount while the intent was written",
            )
            .await;
            return Err(Refusal::Withdrawn);
        };
        let sent = match begun {
            Ok(sent) => sent,
            Err(refused) => {
                self.not_sent(id, "the mount's state changed before it was sent")
                    .await;
                return Err(Refusal::Mount(refused));
            }
        };
        // Registered before the reply is awaited, so that the reports can end
        // it while the reply is pending.
        self.lock().waiting.push(Waiting { step: id, motion });
        let outcome = self.control.set_tracking(tracking).await;
        let ended = matches!(outcome, Outcome::Failed(_) | Outcome::Refused(_));
        let mut record = false;
        {
            let mut inner = self.lock();
            inner.state.ended(sent, &outcome);
            if ended && !inner.queued.contains(&id) {
                // Recorded below from the answer.
                inner.waiting.retain(|w| w.step != id);
                inner.ended.retain(|e| e.0 != id);
                record = true;
            }
        }
        if record {
            self.record(id, &outcome).await;
        }
        Ok(Executed {
            outcome,
            step: Some(id),
            recorded: Ok(()),
        })
    }

    /// What a go-to to `target` would do, from what the mount reports now, or
    /// why it may not be sent. The go-to itself is [`MotionGate::goto`].
    ///
    /// `target` is in the epoch of date, converted for this command. The
    /// hour angle is the target's at the mount's sidereal time; the side is
    /// the one the driver picks from it, which the reports verify after the
    /// go-to. A mount that is parked, one whose `TARGETPIERSIDE` is not
    /// `AUTO` and one whose state is unknown get no prediction.
    pub fn predict(&self, target: OfDate) -> Result<Prediction, Refusal> {
        let report = self.observe();
        if let State::Unknown(cause) = self.lock().state.state() {
            return Err(Refusal::Mount(Refused::Unknown(cause)));
        }
        self.predict_from(&report, target).map_err(Refusal::Goto)
    }

    fn predict_from(
        &self,
        report: &MountReport,
        target: OfDate,
    ) -> Result<Prediction, GotoRefusal> {
        if *needed(report.park.settled(), Item::Park)? == Park::Parked {
            return Err(GotoRefusal::Parked);
        }
        match needed(report.target_pier_side.settled(), Item::TargetPierSide)? {
            TargetPierSide::Auto => {}
            other => return Err(GotoRefusal::TargetPierSide(*other)),
        }
        let now = *needed(report.pier_side.settled(), Item::PierSide)?;
        let lst = *needed(report.sidereal_time.settled(), Item::SiderealTime)?;
        let position = *needed(report.position.settled(), Item::Position)?;
        let hour_angle = HourAngle::new(lst, target);
        // A go-to to where the mount already is, from the west side, with
        // the target at or near the meridian or past it, is the flip.
        let margin = self.limits.meridian_margin;
        let there = between(position, target) <= self.limits.arrival.get();
        if now == PierSide::West && there && hour_angle.hours().get() >= -margin.get() {
            return Err(GotoRefusal::WouldFlip { hour_angle, margin });
        }
        Ok(Prediction {
            hour_angle,
            now,
            expected: (hour_angle.hours().get().abs() > margin.get())
                .then(|| hour_angle.driver_side()),
            margin,
        })
    }

    /// A go-to to `target`, which the mount then tracks. The target is in the
    /// epoch of date, converted for this command (ADR 0013), and the adapter
    /// sends `ON_COORD_SET=TRACK` before the coordinates.
    ///
    /// It is refused, with nothing sent, when the mount is unknown or busy,
    /// parked, has `TARGETPIERSIDE` other than `AUTO`, or has a reading
    /// missing; when the target is where the mount already points and is
    /// within the margin of the meridian or past it from the west side (that
    /// would flip, which only the flip step does); and when the side the go-to
    /// is expected to end on is not the one the mount is on, unless
    /// `approved_side` is that side: the operator's approval of this new
    /// target, after [`MotionGate::predict`] showed it. A target within the
    /// margin of the meridian, on either side, has no predicted side: it is
    /// refused unless `approved_side` is `Some`, and the approved side, either
    /// one, is then the side the reports have to show.
    ///
    /// The go-to ends when the reports show the mount tracking at the target
    /// on the expected side. Anything else ends it as unknown: the answer
    /// failing, no reply, an Alert, a rejection, reports showing the mount
    /// tracking on another side or beyond the arrival limit of the target
    /// (at once, when seen), or the deadline passing.
    /// There is no retry. Only an operator's press may pass `approved_side`:
    /// the gate cannot tell who asked.
    pub async fn goto(
        &self,
        target: OfDate,
        approved_side: Option<PierSide>,
        command_id: Option<&str>,
    ) -> Result<Executed, Refusal> {
        let within = self.deadlines.goto;
        let (_busy, epoch) = self.allowed()?;
        let expected = self.go_to_side(target, approved_side)?;
        let id = self.write_intent(Step::Goto { target }, command_id).await?;
        // Something may have happened while the intent was written.
        // The readings are looked at again: they may have changed too.
        let now = self.observe();
        let begun = {
            let mut inner = self.lock();
            if inner.epoch == epoch {
                let again = self.go_to_side_of(&now, target, approved_side);
                let begun = match again {
                    Ok(side) if side == expected => inner
                        .state
                        .begin_goto(side, target, within)
                        .map_err(Refusal::Mount),
                    Ok(_) => Err(Refusal::Withdrawn),
                    Err(refusal) => Err(refusal),
                };
                if begun.is_ok() {
                    inner.epoch += 1;
                }
                Some(begun)
            } else {
                None
            }
        };
        let sent = match begun {
            Some(Ok(sent)) => sent,
            Some(Err(refusal)) => {
                self.not_sent(id, "the mount's state changed before it was sent")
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
        let motion = Motion::Goto { side: expected };
        self.lock().waiting.push(Waiting { step: id, motion });
        // Asked again right before the coordinates, with the latest reports,
        // and kept valid until they are queued: the gate's lock is held from
        // the check through the queueing, which does not wait, so a report
        // that makes the mount unknown (an Alert, say) or a Stop is
        // processed before the check or after the coordinates. The mount
        // must still be in this go-to, and the go-to still allowed and
        // expected to end on the side that was approved. Nothing is aborted
        // by a refusal.
        let authorize = |queue: &mut dyn FnMut()| {
            let report = self.observe();
            let mut inner = self.lock();
            let ok = matches!(inner.state.state(), State::Known(Phase::Goto))
                && self.go_to_side_of(&report, target, approved_side) == Ok(expected);
            if ok {
                queue();
            }
            ok
        };
        let outcome = self.control.goto(target, &authorize).await;
        let mut record = false;
        {
            let mut inner = self.lock();
            inner.state.ended(sent, &outcome);
            if !matches!(outcome, Outcome::Done) && !inner.queued.contains(&id) {
                // Failed, refused or unanswered: the mount is unknown now,
                // and the answer is the record.
                inner.waiting.retain(|w| w.step != id);
                inner.ended.retain(|e| e.0 != id);
                record = true;
            }
        }
        if record {
            self.record(id, &outcome).await;
        }
        Ok(Executed {
            outcome,
            step: Some(id),
            recorded: Ok(()),
        })
    }

    fn go_to_side(
        &self,
        target: OfDate,
        approved_side: Option<PierSide>,
    ) -> Result<PierSide, Refusal> {
        let report = self.status.report();
        self.go_to_side_of(&report, target, approved_side)
    }

    /// The side a go-to is to end on, if the readings and the operator's
    /// approval allow it.
    fn go_to_side_of(
        &self,
        report: &MountReport,
        target: OfDate,
        approved_side: Option<PierSide>,
    ) -> Result<PierSide, Refusal> {
        let predicted = self.predict_from(report, target).map_err(Refusal::Goto)?;
        let Some(expected) = predicted.expected else {
            // No side is certain: the operator's approval names the side the
            // go-to is to end on, and the reports are checked against it.
            return approved_side.ok_or(Refusal::Goto(GotoRefusal::SideUncertain {
                hour_angle: predicted.hour_angle,
                margin: predicted.margin,
            }));
        };
        if predicted.changes_side() && approved_side != Some(expected) {
            return Err(Refusal::Goto(GotoRefusal::SideChange {
                now: predicted.now,
                expected,
            }));
        }
        Ok(expected)
    }

    /// The operator's Stop. It is sent in any state, whatever another command
    /// is doing and whether or not the journal can be written, and leaves an
    /// unknown mount unknown.
    ///
    /// Only an operator's press may call it: the state machine cannot tell
    /// who asked.
    pub async fn stop(&self, command_id: Option<&str>) -> Executed {
        self.observe();
        let (sent, interrupted) = {
            let mut inner = self.lock();
            inner.epoch += 1;
            // Whatever the reports have shown is latched already. A tracking
            // command still waiting is interrupted: the Stop replaces its
            // deadline, so nothing else would end it. Marked queued, so that
            // the adapter's later answer adds no second outcome.
            let interrupted: Vec<StepId> = inner.waiting.drain(..).map(|w| w.step).collect();
            inner.queued.extend(interrupted.iter().copied());
            let sent = inner.state.begin(Motion::Stop, self.deadlines.stop);
            let sent = sent.unwrap_or_else(|_| unreachable!("a stop is never refused"));
            (sent, interrupted)
        };
        let intent = Intent {
            step: Step::Stop,
            command_id: command_id.map(str::to_owned),
            cutoff: false,
        };
        // The record is queued before the message. The journal is polled
        // along with the abort and not waited for after it.
        let (id, written) = self.journal.step_intent(intent);
        let mut written = pin!(written);
        let mut recorded = None;
        let mut abort = pin!(self.control.abort());
        let outcome = poll_fn(|cx| {
            if recorded.is_none()
                && let Poll::Ready(result) = written.as_mut().poll(cx)
            {
                recorded = Some(result);
            }
            abort.as_mut().poll(cx)
        })
        .await;
        self.lock().state.ended(sent, &outcome);
        let intent_failed = matches!(recorded, Some(Err(_)));
        let recorded = recorded.unwrap_or_else(|| {
            Err(JournalError(
                "the record had not been written when the abort ended".to_string(),
            ))
        });
        // The intent is queued already, and the journal keeps its order and
        // refuses every record after one that failed. So the outcome is queued
        // behind the intent now, and not waited for: a stalled or slow journal
        // does not hold the operator's Stop, and the step does not stay
        // unfinished because the sync ended after the abort did. When the
        // intent failed there is nothing to end.
        if !intent_failed {
            let (result, reported) = describe(&outcome);
            drop(self.journal.step_outcome(id, result, &reported));
            // What the mount did after the Stop is for the reports; the step
            // itself did not reach its end.
            for step in interrupted {
                drop(self.journal.step_outcome(
                    step,
                    StepResult::Unknown,
                    "interrupted by Stop before the reports showed its end",
                ));
            }
        }
        Executed {
            outcome,
            step: Some(id),
            recorded,
        }
    }

    /// Checks that a command that changes what the mount does may be sent, and
    /// takes the gate for it.
    fn allowed(&self) -> Result<(Busy<'_, C>, u64), Refusal> {
        self.observe();
        let mut inner = self.lock();
        match inner.state.state() {
            State::Unknown(cause) => Err(Refusal::Mount(Refused::Unknown(cause))),
            State::Known(Phase::Stopped | Phase::Tracking) => {
                let epoch = inner.epoch;
                Ok((self.take(&mut inner)?, epoch))
            }
            State::Known(phase) => Err(Refusal::Mount(Refused::InProgress(phase))),
        }
    }

    fn take<'a>(&'a self, inner: &mut Inner<C>) -> Result<Busy<'a, C>, Refusal> {
        if inner.busy {
            return Err(Refusal::Busy);
        }
        inner.busy = true;
        Ok(Busy(&self.inner))
    }

    /// The step is recorded and synced, or the command is refused.
    async fn write_intent(&self, step: Step, command_id: Option<&str>) -> Result<StepId, Refusal> {
        let intent = Intent {
            step,
            command_id: command_id.map(str::to_owned),
            cutoff: false,
        };
        let (id, written) = self.journal.step_intent(intent);
        written.await.map_err(Refusal::Journal)?;
        Ok(id)
    }

    /// Ends a step whose intent was written and whose command was not sent.
    async fn not_sent(&self, step: StepId, why: &str) {
        let reported = format!("not sent: {why}");
        // If this cannot be written either, the step stays dangling, which
        // only asks the operator more.
        let _ = self
            .journal
            .step_outcome(step, StepResult::Failed, &reported)
            .await;
    }

    async fn record(&self, step: StepId, outcome: &Outcome) {
        let (result, reported) = describe(outcome);
        // A journal that cannot be written refuses the next command's intent.
        let _ = self.journal.step_outcome(step, result, &reported).await;
    }
}

/// A reading that has to be settled for a go-to.
fn needed<T>(found: Option<&T>, item: Item) -> Result<&T, GotoRefusal> {
    found.ok_or(GotoRefusal::NotRead(item))
}

fn describe(outcome: &Outcome) -> (StepResult, String) {
    match outcome {
        Outcome::Done => (StepResult::Done, "done".to_string()),
        Outcome::Refused(why) => (StepResult::Failed, format!("refused: {why}")),
        Outcome::Failed(why) => (StepResult::Failed, format!("failed: {why}")),
        Outcome::Unknown(why) => (StepResult::Unknown, format!("unknown: {why}")),
    }
}
