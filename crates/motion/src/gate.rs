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
//! It has go-to, the meridian flip, tracking on and off, Stop and, with a
//! guider attached ([`MotionGate::with_guider`]), guide, dither and the
//! guider's connection. A go-to or flip with a guider attached stops PHD2's
//! capture first and goes only if the guider reads `Stopped` (ADR 0016). It
//! has no sync, park or unpark (the alpha has none).

mod flip;

pub use flip::{FlipPrompt, FlipRefusal, Flipped};

use std::fmt;
use std::future::{Future, poll_fn};
use std::pin::pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError, TryLockError};
use std::task::Poll;
use std::time::Duration;

use postvorta_model::{
    DeviceRole, GuiderControl, GuiderState, GuiderStatus, HourAngle, Hours, Intent, IntentJournal,
    JournalError, Link, MountControl, MountReport, MountStatus, NamedNumber, OfDate, Outcome, Park,
    PierSide, Reading, RecalibrationOffer, Settle, Step, StepId, StepResult, TargetPierSide,
    Tracking,
};

use crate::pose::between;
use crate::{
    Clock, CutReport, Item, Limits, Motion, MountState, NoRoom, NotConfirmable, Phase, Plan,
    Prompt, Refused, SecondSide, Sent, State, TrackingOff, Unlimited,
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
    /// A command that involves the guider, which the guider's readings or
    /// its own answer do not allow.
    Guider(GuiderRefusal),
    /// The tracking cutoff has begun, and nothing that would move the mount
    /// is sent until the operator stands it down (ADR 0048).
    CutoffUnderway,
    /// The time before the tracking cutoff does not allow the exposure.
    NoRoom(NoRoom),
    /// The meridian flip is not allowed now, or not offered.
    Flip(FlipRefusal),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Mount(Refused::Unknown(cause)) => {
                write!(f, "the mount's state is unknown: {cause}")
            }
            Self::Mount(Refused::InProgress(phase)) => {
                write!(f, "a mount command is in progress ({phase})")
            }
            Self::Goto(why) => why.fmt(f),
            Self::NotUnknown => f.write_str("the mount's state is known"),
            Self::Busy => f.write_str("another mount command has not ended"),
            Self::Journal(error) => error.fmt(f),
            Self::Withdrawn => f.write_str("the confirmation is no longer valid"),
            Self::Guider(why) => why.fmt(f),
            Self::CutoffUnderway => f.write_str(
                "the tracking cutoff has begun, so nothing that moves the mount is sent",
            ),
            Self::NoRoom(why) => why.fmt(f),
            Self::Flip(why) => why.fmt(f),
        }
    }
}

impl std::error::Error for Refusal {}

/// Why a command was not sent because of the guider.
#[derive(Clone, Debug, PartialEq)]
pub enum GuiderRefusal {
    /// A reading of the guider is not settled, so what PHD2 is doing is not
    /// known: after a start, a loss or an unreadable message.
    NotRead(&'static str),
    /// The guider's equipment is not connected.
    NotConnected(Link),
    /// Guiding follows a mount that tracks, and this one is stopped.
    NotTracking,
    /// `stop_capture` did not end in `Stopped`, so no go-to is sent.
    NotStopped(String),
    /// The guider is no longer `Stopped` at the moment of the go-to.
    LeftStopped,
    /// The mount's pier side is not known: a calibration is not reused, and
    /// none is started, without it (ADR 0016).
    PierSideUnknown,
}

impl fmt::Display for GuiderRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRead(item) => write!(f, "PHD2's {item} is not known; nothing was sent"),
            Self::NotConnected(link) => {
                write!(
                    f,
                    "PHD2's equipment is {link}, not connected; nothing was sent"
                )
            }
            Self::NotTracking => f.write_str("the mount is not tracking; nothing was sent"),
            Self::NotStopped(why) => write!(
                f,
                "PHD2's capture did not reach Stopped, so the go-to was not sent: {why}"
            ),
            Self::LeftStopped => f.write_str("PHD2 is no longer Stopped; the go-to was not sent"),
            Self::PierSideUnknown => f.write_str(
                "the mount's pier side is not known, so guiding was not started; nothing was sent",
            ),
        }
    }
}

/// What the gate holds of a guider: nothing ([`NoGuider`]) or a
/// [`Guided`]. Without one, nothing slews a guider's way.
pub trait Attachment: Send + Sync {
    /// Whether there is a guider.
    fn present(&self) -> bool;
    /// `stop_capture` and the wait for `Stopped`: `None` without a guider.
    fn stop_capture(&self) -> impl Future<Output = Option<Outcome>> + Send;
    /// `None` without a guider. Otherwise whether the guider's report shows
    /// `Stopped`: an unknown state is not.
    fn stopped(&self) -> Option<bool>;
    /// `None` without a guider. Otherwise whether the guider's app state is
    /// read, which it is not while the connection is lost and until it has
    /// been made again and read. It sends nothing.
    fn reads_state(&self) -> Option<bool>;
    /// Takes back the confirmations that a Stop takes back: withdraws that of
    /// a connect, used or not
    /// ([`GuiderControl::revoke_connect_confirmation`]), and drops an unused
    /// one of a recalibration
    /// ([`GuiderControl::revoke_recalibration_confirmation`]). Without a
    /// guider, nothing.
    fn revoke_on_stop(&self);
}

/// No guider is attached: a go-to does not involve one.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoGuider;

impl Attachment for NoGuider {
    fn present(&self) -> bool {
        false
    }

    async fn stop_capture(&self) -> Option<Outcome> {
        None
    }

    fn stopped(&self) -> Option<bool> {
        None
    }

    fn reads_state(&self) -> Option<bool> {
        None
    }

    fn revoke_on_stop(&self) {}
}

/// The guider's command object, moved into the gate, and its reports.
#[derive(Debug)]
pub struct Guided<GC, GS> {
    control: GC,
    status: GS,
}

impl<GC: GuiderControl, GS: GuiderStatus> Attachment for Guided<GC, GS> {
    fn present(&self) -> bool {
        true
    }

    async fn stop_capture(&self) -> Option<Outcome> {
        Some(self.control.stop().await)
    }

    fn stopped(&self) -> Option<bool> {
        Some(self.status.report().state.settled() == Some(&GuiderState::Stopped))
    }

    fn reads_state(&self) -> Option<bool> {
        Some(self.status.report().state.settled().is_some())
    }

    fn revoke_on_stop(&self) {
        self.control.revoke_connect_confirmation();
        self.control.revoke_recalibration_confirmation();
    }
}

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
    /// The go-to would end on the second side with the target at or past
    /// `H_end − L`, where the tracking cutoff is due (ADR 0037). It holds no
    /// hour angle, so that it can be journaled.
    SecondSideLimit,
}

impl fmt::Display for GotoRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parked => f.write_str("the mount reports that it is parked"),
            Self::TargetPierSide(side) => write!(f, "the target pier side is {side}, not AUTO"),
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
                "the target puts the mount on the {expected} side, now {now}: the operator \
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
            Self::SecondSideLimit => f.write_str(
                "the go-to would end on the second side of the pier at or past the tracking \
                 limit there",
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
    /// For a Stop with a guider attached: how `stop_capture` ended. Its
    /// record is queued, not waited for.
    pub guider: Option<Outcome>,
    /// For a `guide` that did not reuse the saved calibration: the missing
    /// condition, for the operator to be offered a recalibration. `outcome`
    /// is then `Refused` with its text.
    pub offer: Option<RecalibrationOffer>,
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

/// The question to the operator whether a stopped mount may be moved again
/// after the tracking cutoff, from [`MotionGate::ask_stand_down`]. It is
/// answered at most once, only by the gate that asked, and not after anything
/// else has happened to the mount.
#[derive(Debug)]
#[must_use]
pub struct StandDownPrompt {
    gate: u64,
    epoch: u64,
    cut: CutReport,
}

impl StandDownPrompt {
    /// How the cutoff to be stood down ended, to show the operator.
    pub fn cut(&self) -> CutReport {
        self.cut
    }
}

/// Why a tracking cutoff cannot be stood down (ADR 0048).
#[derive(Clone, Debug, PartialEq)]
pub enum NoStandDown {
    /// None has begun.
    NoCutoff,
    /// Its steps are still being taken.
    UnderWay,
    /// The mount is not known to be stopped.
    NotStopped(State),
    /// Something happened after the question was asked.
    Withdrawn,
}

impl fmt::Display for NoStandDown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoCutoff => f.write_str("no tracking cutoff has begun"),
            Self::UnderWay => f.write_str("the tracking cutoff is still under way"),
            Self::NotStopped(State::Unknown(cause)) => {
                write!(f, "the mount's state is unknown: {cause}")
            }
            Self::NotStopped(State::Known(phase)) => {
                write!(f, "the mount is {phase}, not stopped")
            }
            Self::Withdrawn => f.write_str("the confirmation is no longer valid"),
        }
    }
}

impl std::error::Error for NoStandDown {}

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
    /// How many times the mount has become unknown or been stopped.
    lapses: u64,
    /// Whether the state was unknown when `lapses` was last brought up to
    /// date.
    was_unknown: bool,
    /// The adapter's count of connection losses at the last report.
    losses: Option<u64>,
    /// The tracking cutoff has begun (see [`crate::Cutoff`]), and how it
    /// stands, until it is stood down.
    cutoff: Option<CutReport>,
    /// How many cutoffs have begun.
    cutoffs: u64,
    /// The approved settings of the tracking limits, once a cutoff has them.
    plan: Option<Plan>,
    /// How many go-tos and tracking commands have been begun.
    moves: u64,
    /// The targets of go-tos the mount may be on, the latest last. A go-to
    /// adds its own when it is begun; only reports that show it ended drop
    /// the earlier ones. The operator's confirmation drops them all: the
    /// mount was unknown since.
    pointed: Vec<OfDate>,
    /// The position last read of a known mount that tracked, which stands in
    /// when there is no target ([`MotionGate::limited`]). A mount that is
    /// known not to track has none.
    reported: Option<OfDate>,
    /// How many times the operator has confirmed the mount.
    confirmations: u64,
    /// `lapses` at the last of those.
    confirmed_after: u64,
    /// A target given to a cutoff no longer counts: reports have shown a
    /// go-to of this gate end, or a cutoff has been stood down.
    given_spent: bool,
    /// The pier side of the last report, if it was settled.
    side: Option<PierSide>,
    /// The latest go-to began on the second side ([`Inner::second_side`]).
    left_second_side: bool,
    /// The latest go-to began from a mount that tracked.
    left_tracking: bool,
    /// What the meridian flip's preconditions read as of the last report, and
    /// how many times it has changed: a question about the flip is withdrawn
    /// by any change.
    flip_basis: Option<flip::Basis>,
    flip_changes: u64,
    /// How many times the operator has pressed Stop.
    stops: u64,
}

impl<C: Clock> Inner<C> {
    /// A Stop is on its way to the mount: the state machine is told, and the
    /// steps of the tracking commands still waiting are returned.
    fn begin_stop(&mut self, within: Duration) -> (Sent, Vec<StepId>) {
        self.epoch += 1;
        self.lapses += 1;
        self.stops += 1;
        // Whatever the reports have shown is latched already. A tracking
        // command still waiting is interrupted: the Stop replaces its
        // deadline, so nothing else would end it. Marked queued, so that
        // the adapter's later answer adds no second outcome.
        let interrupted: Vec<StepId> = self.waiting.drain(..).map(|w| w.step).collect();
        self.queued.extend(interrupted.iter().copied());
        let sent = self.state.begin(Motion::Stop, within);
        let sent = sent.unwrap_or_else(|_| unreachable!("a stop is never refused"));
        (sent, interrupted)
    }

    /// The reports show the latest go-to ended: the mount is on its target,
    /// and on no earlier one.
    fn go_to_ended(&mut self) {
        let earlier = self.pointed.len().saturating_sub(1);
        self.pointed.drain(..earlier);
        self.given_spent = true;
    }

    /// Whether the reports put the mount on the second side: it is known,
    /// which only the operator's confirmation makes it, and its pier side is
    /// settled and east. The first-side limit then does not apply (ADR 0044),
    /// and the second side's does (ADR 0037).
    fn second_side(&mut self) -> bool {
        matches!(self.state.state(), State::Known(_)) && self.side == Some(PierSide::East)
    }

    /// What the second side's limit is timed for, for a mount that is there:
    /// the target of the last go-to that ended, or without one the position
    /// last read. A mount that is stopped, or that was when the go-to under
    /// way began, has no limit: it did not track there (ADR 0037).
    fn second_side_targets(&mut self) -> Vec<OfDate> {
        let state = self.state.state();
        let slewing = state == State::Known(Phase::Goto);
        if state == State::Known(Phase::Stopped) || (slewing && !self.left_tracking) {
            return Vec::new();
        }
        let counted = self.pointed.len().saturating_sub(usize::from(slewing));
        if counted == 0 {
            self.reported.into_iter().collect()
        } else {
            self.pointed[..counted].to_vec()
        }
    }

    /// The cutoff to be stood down: one whose steps are over, with the mount
    /// known to be stopped.
    fn finished_cutoff(&mut self) -> Result<CutReport, NoStandDown> {
        let cut = self.cutoff.ok_or(NoStandDown::NoCutoff)?;
        if cut.tracking_off == TrackingOff::Pending {
            return Err(NoStandDown::UnderWay);
        }
        match self.state.state() {
            State::Known(Phase::Stopped) => Ok(cut),
            state => Err(NoStandDown::NotStopped(state)),
        }
    }

    /// Whether `prompt` is the gate `gate`'s question about `cut`, with
    /// nothing having happened since.
    fn holds(&self, gate: u64, prompt: &StandDownPrompt, cut: CutReport) -> bool {
        prompt.gate == gate && prompt.epoch == self.epoch && prompt.cut.number == cut.number
    }

    /// Lifts the refusals of a finished cutoff, if the mount is known to be
    /// stopped. Only after an operator's confirmation, which has dropped the
    /// earlier targets: no other call.
    fn stand_cutoff_down(&mut self) {
        if self.finished_cutoff().is_ok() {
            self.cutoff = None;
            self.given_spent = true;
        }
    }

    /// An operator's confirmation: no earlier target or position holds
    /// (ADR 0044).
    fn confirmed(&mut self, report: &MountReport) {
        self.confirmations += 1;
        self.confirmed_after = self.lapses;
        self.pointed.clear();
        self.reported = None;
        self.keep_position(report);
        self.stand_cutoff_down();
    }

    /// Counts a change of the state to unknown, which a later confirmation
    /// does not undo.
    fn note_lapse(&mut self) {
        let unknown = matches!(self.state.state(), State::Unknown(_));
        if unknown && !self.was_unknown {
            self.lapses += 1;
        }
        self.was_unknown = unknown;
    }

    /// Takes the position of a known mount that tracks, and forgets it for one
    /// that is stopped. A mount under a command or unknown, and a position
    /// that is not settled, leave what was read before.
    fn keep_position(&mut self, report: &MountReport) {
        match self.state.state() {
            State::Known(Phase::Tracking) => {
                self.reported = report.position.settled().copied().or(self.reported);
            }
            State::Known(Phase::Stopped) => self.reported = None,
            State::Known(Phase::Goto | Phase::StartingTracking | Phase::Stopping)
            | State::Unknown(_) => {}
        }
    }
}

/// What the tracking limit goes by, read at one moment.
pub(crate) struct Limited {
    /// The side whose limit applies.
    pub side: PierSide,
    /// The right ascensions it is timed for: none while the mount has no
    /// target and no position of a tracking mount to go by, or is on the
    /// second side and does not track.
    pub targets: Vec<OfDate>,
    /// For [`MotionGate::cutoff_begins`].
    pub confirmations: u64,
}

/// Frees the gate for the next command when a command ends or is dropped.
struct Busy<'a, C>(&'a Mutex<Inner<C>>);

impl<C> Drop for Busy<'_, C> {
    fn drop(&mut self) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).busy = false;
    }
}

pub struct MotionGate<M, J, S, C, G = NoGuider> {
    guider: G,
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
            guider: NoGuider,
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
                lapses: 0,
                was_unknown: true,
                losses: None,
                cutoff: None,
                cutoffs: 0,
                plan: None,
                moves: 0,
                pointed: Vec::new(),
                reported: None,
                confirmations: 0,
                confirmed_after: 0,
                given_spent: false,
                side: None,
                left_second_side: false,
                left_tracking: false,
                flip_basis: None,
                flip_changes: 0,
                stops: 0,
            }),
        }
    }

    /// Moves the guider's command object into the gate, with its reports.
    /// Nothing is sent. From then on a go-to stops PHD2's capture first.
    pub fn with_guider<GC, GS>(
        self,
        control: GC,
        status: GS,
    ) -> MotionGate<M, J, S, C, Guided<GC, GS>>
    where
        GC: GuiderControl,
        GS: GuiderStatus,
    {
        MotionGate {
            guider: Guided { control, status },
            control: self.control,
            journal: self.journal,
            status: self.status,
            deadlines: self.deadlines,
            limits: self.limits,
            id: self.id,
            inner: self.inner,
        }
    }
}

impl<M, J, S, C, G> MotionGate<M, J, S, C, G>
where
    M: MountControl,
    J: IntentJournal,
    S: MountStatus,
    C: Clock,
    G: Attachment,
{
    fn lock(&self) -> MutexGuard<'_, Inner<C>> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the gate's lock is held at this moment. It changes nothing. It
    /// is for the test that shows that the lock is held while a go-to's
    /// coordinates are queued; it is no ground for a decision.
    #[doc(hidden)]
    pub fn lock_is_held(&self) -> bool {
        matches!(self.inner.try_lock(), Err(TryLockError::WouldBlock))
    }

    /// Takes in the report, and latches the end of each waiting tracking
    /// command that it shows, before another command can change the phase.
    fn observe(&self) -> MountReport {
        let report: MountReport = self.status.report();
        let mut inner = self.lock();
        inner.state.observe(&report);
        // Kept with the state, so that the cutoff reads both from one report.
        inner.side = report.pier_side.settled().copied();
        inner.note_flip_basis(&report);
        inner.note_lapse();
        inner.keep_position(&report);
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
                (
                    State::Known(Phase::Tracking),
                    Motion::TrackingOn | Motion::Goto { .. } | Motion::Flip,
                )
                | (State::Known(Phase::Stopped), Motion::TrackingOff) => {
                    Some((StepResult::Done, "the reports show it".to_string()))
                }
                (State::Unknown(cause), _) => Some((
                    StepResult::Unknown,
                    format!("the mount is unknown: {cause}"),
                )),
                _ => None,
            };
            if matches!(one.motion, Motion::Goto { .. } | Motion::Flip)
                && matches!(state, State::Known(Phase::Tracking))
            {
                inner.go_to_ended();
            }
            match end {
                Some((result, reported)) => inner.ended.push((one.step, result, reported)),
                None => inner.waiting.push(one),
            }
        }
        report
    }

    /// How many times the mount has become unknown, or the operator has
    /// stopped it, since the gate was made. It only grows, and a
    /// confirmation does not undo it: a caller that holds something that is
    /// valid only while the mount is undisturbed (a centering offset, a run
    /// of corrections) compares it with the value it saw when it began.
    pub fn interruptions(&self) -> u64 {
        self.observe();
        self.lock().lapses
    }

    /// How many go-tos and tracking commands the gate has begun. It only
    /// grows. A caller that holds where it pointed the mount compares it: if
    /// it moved, something else has commanded the mount since.
    pub fn moves(&self) -> u64 {
        self.lock().moves
    }

    /// The question whether the cutoff that has ended may be stood down, for
    /// a mount that is known to be stopped (ADR 0048). A mount that is unknown
    /// has none: [`MotionGate::ask_state`] is its question, and confirming it
    /// stopped stands the cutoff down too.
    pub fn ask_stand_down(&self) -> Result<StandDownPrompt, NoStandDown> {
        self.observe();
        let mut inner = self.lock();
        let cut = inner.finished_cutoff()?;
        Ok(StandDownPrompt {
            gate: self.id,
            epoch: inner.epoch,
            cut,
        })
    }

    /// Whether `prompt` would still be taken: nothing that withdraws it has
    /// happened since it was made. It sends nothing.
    pub fn stand_down_still_asked(&self, prompt: &StandDownPrompt) -> bool {
        self.observe();
        let mut inner = self.lock();
        inner
            .finished_cutoff()
            .is_ok_and(|cut| inner.holds(self.id, prompt, cut))
    }

    /// The operator says that the mount is stopped and may be moved again.
    /// The gate then allows what the cutoff refused, and the next cutoff is
    /// timed from what counts after a confirmation. Nothing is sent. Only an
    /// operator's press may call it.
    pub fn stand_down(&self, prompt: StandDownPrompt) -> Result<(), NoStandDown> {
        let report = self.observe();
        let mut inner = self.lock();
        let cut = inner.finished_cutoff()?;
        if !inner.holds(self.id, &prompt, cut) {
            return Err(NoStandDown::Withdrawn);
        }
        inner.epoch += 1;
        inner.confirmed(&report);
        Ok(())
    }

    /// Takes over a cutoff that ran on an earlier claim of the same mount and
    /// has ended, so that this gate refuses what that gate did until the
    /// operator stands it down (ADR 0048, ADR 0052). Call it before the
    /// operator's first confirmation of the mount at this gate: that
    /// confirmation then stands the cutoff down if the mount is stopped, and
    /// otherwise leaves it. Nothing is sent. A cutoff still under way is not
    /// taken, nor is one when this gate has its own.
    pub fn inherit_cutoff(&self, earlier: CutReport) -> bool {
        let mut inner = self.lock();
        if earlier.tracking_off == TrackingOff::Pending || inner.cutoff.is_some() {
            return false;
        }
        inner.cutoffs += 1;
        inner.cutoff = Some(CutReport {
            number: inner.cutoffs,
            inherited: true,
            ..earlier
        });
        inner.epoch += 1;
        true
    }

    /// Whether the tracking cutoff has begun and has not been stood down.
    pub fn cutoff_underway(&self) -> bool {
        self.lock().cutoff.is_some()
    }

    /// How the tracking cutoff that has begun stands.
    pub fn cutoff_report(&self) -> Option<CutReport> {
        self.lock().cutoff
    }

    /// [`MotionGate::cutoff_report`] as the operator is told it. An unknown
    /// mount is sent nothing, so a cutoff that has not seen tracking off is
    /// then not said to be still to come, but as not confirmed. The cutoff
    /// itself stays under way, and is said so again once the operator confirms
    /// the mount. For words only: nothing is decided by it.
    pub fn cutoff_said(&self) -> Option<CutReport> {
        let unknown = matches!(self.state(), State::Unknown(_));
        let mut cut = self.cutoff_report()?;
        if unknown && cut.tracking_off == TrackingOff::Pending {
            cut.tracking_off = TrackingOff::NotConfirmed;
        }
        Some(cut)
    }

    /// The approved settings, from which a go-to past the second side's limit
    /// is refused. A [`crate::Cutoff`] gives them too; call this where it is
    /// started later than the first command could be.
    pub fn set_plan(&self, plan: Plan) {
        self.lock().plan = Some(plan);
    }

    /// What the operator sees about the second side of the pier now (ADR
    /// 0037). It sends nothing.
    pub fn second_side(&self) -> SecondSide {
        let report = self.observe();
        let mut inner = self.lock();
        let state = inner.state.state();
        if let State::Unknown(cause) = state {
            return SecondSide::Unlimited(Unlimited::MountUnknown(cause));
        }
        let stopped = state == State::Known(Phase::Stopped);
        let slewing = state == State::Known(Phase::Goto);
        let there = if slewing {
            inner.left_second_side
        } else {
            inner.second_side()
        };
        if !there {
            return SecondSide::NotThere;
        }
        if stopped {
            return match inner.cutoff {
                Some(cut) if cut.side == PierSide::East => SecondSide::CutOff(cut),
                _ => SecondSide::NotThere,
            };
        }
        let Some(plan) = inner.plan else {
            return SecondSide::Unlimited(Unlimited::NoSettings);
        };
        // A mount that has just been told to track has no target yet.
        let mut targets = inner.second_side_targets();
        if targets.is_empty() && !slewing {
            targets.extend(report.position.settled());
        }
        let hour_angle = report.sidereal_time.settled().and_then(|&lst| {
            targets
                .iter()
                .map(|&target| HourAngle::new(lst, target))
                .reduce(|a, b| if b > a { b } else { a })
        });
        match hour_angle {
            Some(hour_angle) => SecondSide::Watched {
                hour_angle,
                h_end: plan.h_end(),
                left: plan.time_before_second_side_cutoff(hour_angle),
            },
            None => SecondSide::NotThere,
        }
    }

    /// The sync data the driver reports now (ADR 0012), `None` if either
    /// reading is not settled.
    pub fn sync_data(&self) -> Option<SyncData> {
        sync_of(&self.observe())
    }

    /// What the mount reports about tracking now.
    pub fn tracking_reading(&self) -> Reading<Tracking> {
        self.observe().tracking
    }

    /// What the mount reports as its side of the pier now.
    pub fn pier_side_reading(&self) -> Reading<PierSide> {
        self.observe().pier_side
    }

    /// What the mount reports as its position now: Busy while it slews.
    pub fn position_reading(&self) -> Reading<OfDate> {
        self.observe().position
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
        inner.lapses += 1;
        inner.note_lapse();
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

    /// The operator looked at the mount and says it is as reported. A mount
    /// confirmed stopped stands a finished cutoff down (ADR 0048).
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
        inner.note_lapse();
        inner.epoch += 1;
        let confirmed = inner.state.confirm(prompt.prompt);
        inner.note_lapse();
        if confirmed.is_ok() {
            inner.confirmed(&report);
        }
        confirmed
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
            guider: None,
            offer: None,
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
        if tracking == Tracking::On {
            // Tracking off only reduces motion: it stays allowed.
            self.not_cut_off()?;
        }
        let (busy, epoch) = self.allowed()?;
        let id = self.write_intent(step, command_id).await?;
        self.tracking_after_intent(id, tracking, motion, epoch, busy, false)
            .await
    }

    /// The rest of a tracking command, once its intent is written (or, for the
    /// cutoff, once it need not be waited for): the state machine is asked
    /// again, the command is sent and its end is left to the reports.
    async fn tracking_after_intent(
        &self,
        id: StepId,
        tracking: Tracking,
        motion: Motion,
        epoch: u64,
        _busy: Busy<'_, C>,
        queue_outcome: bool,
    ) -> Result<Executed, Refusal> {
        let within = self.deadlines.tracking;
        self.observe();
        let begun = {
            let mut inner = self.lock();
            // A Stop, a loss or a confirmation while the intent was written
            // cancels this command.
            // Tracking on is not sent once the cutoff has begun.
            let allowed = motion != Motion::TrackingOn || inner.cutoff.is_none();
            if inner.epoch == epoch && allowed {
                let begun = inner.state.begin(motion, within);
                if begun.is_ok() {
                    inner.epoch += 1;
                    inner.moves += 1;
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
        if record && queue_outcome {
            // The cutoff's: not waited for, so that a stalled journal cannot
            // hold up its alerts.
            self.record_cutoff_outcome(id, &outcome);
        } else if record {
            self.record(id, &outcome).await;
        }
        Ok(Executed {
            outcome,
            step: Some(id),
            recorded: Ok(()),
            guider: None,
            offer: None,
        })
    }

    /// Tracking off for the cutoff, whose intent was submitted by the cutoff
    /// (ADR 0024: it is not waited for). The mount's state is checked here,
    /// right before it is sent, as for any command: an unknown mount gets
    /// nothing, and the step then ends as not sent.
    pub(crate) async fn cutoff_tracking_off(&self, id: StepId) -> Result<Executed, Refusal> {
        let (busy, epoch) = match self.allowed_for_cutoff() {
            Ok(allowed) => allowed,
            Err(refusal) => {
                self.not_sent(id, "the mount may not be sent a command now")
                    .await;
                return Err(refusal);
            }
        };
        self.tracking_after_intent(id, Tracking::Off, Motion::TrackingOff, epoch, busy, true)
            .await
    }

    /// The cutoff has begun: from now on a go-to, tracking on, guide and
    /// dither are refused. It does not begin, and `false` is returned, while
    /// the mount is unknown, or if the operator has confirmed it since the
    /// [`Limited`] that `confirmations` is from: what the cutoff goes by is
    /// then to be read again.
    ///
    /// Whatever awaits its own I/O is withdrawn: the epoch moves, so a
    /// command that checks it before it is queued is refused, and each
    /// final authorization checks the flag under the gate's lock.
    pub(crate) fn cutoff_begins(&self, confirmations: u64, side: PierSide) -> bool {
        let mut inner = self.lock();
        if matches!(inner.state.state(), State::Unknown(_)) || inner.confirmations != confirmations
        {
            return false;
        }
        inner.cutoffs += 1;
        let inherited = inner.cutoff.is_some_and(|cut| cut.inherited);
        inner.cutoff = Some(CutReport {
            inherited,
            side,
            number: inner.cutoffs,
            tracking_off: TrackingOff::Pending,
            guider_unconfirmed: false,
            unrecorded: false,
        });
        inner.epoch += 1;
        true
    }

    /// Takes in how the cutoff that has begun stands.
    pub(crate) fn cutoff_stands(
        &self,
        tracking_off: TrackingOff,
        guider_unconfirmed: bool,
        unrecorded: bool,
    ) {
        if let Some(cut) = &mut self.lock().cutoff {
            cut.tracking_off = tracking_off;
            cut.guider_unconfirmed = guider_unconfirmed;
            cut.unrecorded = unrecorded;
        }
    }

    /// How many times the operator has confirmed the mount.
    pub(crate) fn confirmations(&self) -> u64 {
        self.lock().confirmations
    }

    /// How many times the mount has become unknown, without looking at a new
    /// report.
    pub(crate) fn lapses(&self) -> u64 {
        self.lock().lapses
    }

    /// As [`Self::allowed`], but not held back by a command that is only
    /// waiting for its journal or its answer: the cutoff supersedes it, and
    /// the withdrawn command is refused when it next checks.
    fn allowed_for_cutoff(&self) -> Result<(Busy<'_, C>, u64), Refusal> {
        self.observe();
        let mut inner = self.lock();
        match inner.state.state() {
            State::Unknown(cause) => Err(Refusal::Mount(Refused::Unknown(cause))),
            State::Known(Phase::Stopped | Phase::Tracking) => {
                inner.busy = true;
                Ok((Busy(&self.inner), inner.epoch))
            }
            State::Known(phase) => Err(Refusal::Mount(Refused::InProgress(phase))),
        }
    }

    fn not_cut_off(&self) -> Result<(), Refusal> {
        if self.lock().cutoff.is_some() {
            Err(Refusal::CutoffUnderway)
        } else {
            Ok(())
        }
    }

    /// Which tracking limit applies, and to what. Only the reports put the
    /// mount on the second side, never the side a go-to was expected to end on
    /// ([`Inner::second_side`]).
    ///
    /// The targets are those of the go-tos since the operator last confirmed
    /// the mount. While a go-to is under way its own target is not counted
    /// yet, and the side is the one it began on. Otherwise a go-to to a target
    /// past the first side's limit would open the window, which withdraws it,
    /// before the mount could report the second side.
    ///
    /// On the first side, `given` counts until a go-to has ended, and not once
    /// the mount, unknown since `lapses`, is confirmed again. With no target at
    /// all, the position the mount reports, or reported before the go-to,
    /// stands in (ADR 0044). On the second side only the gate's own go-tos
    /// and the reported position count ([`Inner::second_side_targets`]).
    pub(crate) fn limited(&self, given: Option<OfDate>, lapses: u64) -> Limited {
        let mut inner = self.lock();
        let state = inner.state.state();
        let slewing = state == State::Known(Phase::Goto);
        let second = if slewing {
            inner.left_second_side
        } else {
            inner.second_side()
        };
        let counted = inner.pointed.len().saturating_sub(usize::from(slewing));
        let (side, targets) = if second {
            (PierSide::East, inner.second_side_targets())
        } else {
            let mut targets = inner.pointed[..counted].to_vec();
            if !inner.given_spent && inner.confirmed_after <= lapses {
                targets.extend(given);
            }
            if targets.is_empty() {
                targets.extend(inner.reported);
            }
            (PierSide::West, targets)
        };
        Limited {
            side,
            targets,
            confirmations: inner.confirmations,
        }
    }

    pub(crate) fn observe_report(&self) -> MountReport {
        self.observe()
    }

    /// The gate's clock now.
    pub fn now(&self) -> std::time::Instant {
        self.lock().state.now()
    }

    pub(crate) fn journal(&self) -> &J {
        &self.journal
    }

    pub(crate) fn guider_present(&self) -> bool {
        self.guider.present()
    }

    pub(crate) fn guider_stopped(&self) -> Option<bool> {
        self.guider.stopped()
    }

    pub(crate) fn guider_reads_state(&self) -> bool {
        self.guider.reads_state() == Some(true)
    }

    pub(crate) fn stop_guider(&self) -> impl Future<Output = Option<Outcome>> + Send + '_ {
        self.guider.stop_capture()
    }

    /// Queues the end of a cutoff command's step, which is not waited for.
    pub(crate) fn record_cutoff_outcome(&self, step: StepId, outcome: &Outcome) {
        let (result, reported) = describe(outcome);
        drop(self.journal.step_outcome(step, result, &reported));
    }

    /// Whether an exposure of `exposure` may start before the tracking
    /// cutoff, from the mount's own sidereal time: only if it and `margin`
    /// fit before the cutoff begins. Call it after settling, right before the
    /// exposure. On the west side of the pier the time budget before the
    /// meridian applies, for the `target` that is to be flipped; on the east
    /// side the second side's, as [`Self::second_side_room`] does. An unknown
    /// mount, or a reading that is not settled, is a refusal, never a default.
    pub fn exposure_room(
        &self,
        plan: &Plan,
        target: OfDate,
        exposure: Duration,
        margin: Duration,
    ) -> Result<Duration, Refusal> {
        if let Some(left) = self.second_side_room(plan, exposure, margin)? {
            return Ok(left);
        }
        let report = self.observe();
        let lst =
            *needed(report.sidereal_time.settled(), Item::SiderealTime).map_err(Refusal::Goto)?;
        plan.fits(HourAngle::new(lst, target), exposure, margin)
            .map_err(Refusal::NoRoom)
    }

    /// The time budget of the second side (ADR 0037), for any exposure: on the
    /// east side of the pier, whether it and `margin` end before `H_end − L`,
    /// by the target of the gate's last go-to that ended, or else the right
    /// ascension the mount reports. `Ok(None)` on the west side. An unknown
    /// mount, or a reading that is not settled, is a refusal.
    pub fn second_side_room(
        &self,
        plan: &Plan,
        exposure: Duration,
        margin: Duration,
    ) -> Result<Option<Duration>, Refusal> {
        let report = self.observe();
        let targets = {
            let mut inner = self.lock();
            if let State::Unknown(cause) = inner.state.state() {
                return Err(Refusal::Mount(Refused::Unknown(cause)));
            }
            inner.pointed.clone()
        };
        let side = *needed(report.pier_side.settled(), Item::PierSide).map_err(Refusal::Goto)?;
        let lst =
            *needed(report.sidereal_time.settled(), Item::SiderealTime).map_err(Refusal::Goto)?;
        if side != PierSide::East {
            return Ok(None);
        }
        let targets = if targets.is_empty() {
            vec![*needed(report.position.settled(), Item::Position).map_err(Refusal::Goto)?]
        } else {
            targets
        };
        let mut left = None;
        for target in targets {
            let room = plan
                .fits_on(
                    PierSide::East,
                    HourAngle::new(lst, target),
                    exposure,
                    margin,
                )
                .map_err(Refusal::NoRoom)?;
            left = Some(left.map_or(room, |least: Duration| least.min(room)));
        }
        Ok(left)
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
        let prediction = self.predict_from(&report, target).map_err(Refusal::Goto)?;
        if let Some(side) = prediction.expected {
            self.before_second_side_limit(&report, target, side)?;
        }
        Ok(prediction)
    }

    /// Refuses a go-to that is to end on the second side with `target` at or
    /// past `H_end − L`. Without approved settings there is no `H_end` to hold
    /// it to.
    fn before_second_side_limit(
        &self,
        report: &MountReport,
        target: OfDate,
        side: PierSide,
    ) -> Result<(), Refusal> {
        let plan = self.lock().plan;
        let Some(plan) = plan.filter(|_| side == PierSide::East) else {
            return Ok(());
        };
        let lst =
            *needed(report.sidereal_time.settled(), Item::SiderealTime).map_err(Refusal::Goto)?;
        match plan.time_before_second_side_cutoff(HourAngle::new(lst, target)) {
            Some(_) => Ok(()),
            None => Err(Refusal::Goto(GotoRefusal::SecondSideLimit)),
        }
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
        self.goto_while(target, approved_side, command_id, &|| true)
            .await
    }

    /// [`MotionGate::goto`], withdrawn unless `still` holds once the guider is
    /// stopped and the intent written, and again right before the coordinates
    /// are queued. The first refusal sends the mount nothing and leaves its
    /// state; the second ends as any withdrawal there does. `still` is called
    /// with the gate's lock held, so it must not wait or call the gate.
    pub async fn goto_while(
        &self,
        target: OfDate,
        approved_side: Option<PierSide>,
        command_id: Option<&str>,
        still: &(dyn Fn() -> bool + Send + Sync),
    ) -> Result<Executed, Refusal> {
        self.goto_toward_while(target, target, approved_side, command_id, still)
            .await
    }

    /// [`MotionGate::goto_while`] for coordinates that are corrected for the
    /// pointing error (ADR 0012): the mount is sent `commanded`, and the
    /// tracking cutoff goes by `intended`, the target itself.
    pub async fn goto_toward_while(
        &self,
        intended: OfDate,
        commanded: OfDate,
        approved_side: Option<PierSide>,
        command_id: Option<&str>,
        still: &(dyn Fn() -> bool + Send + Sync),
    ) -> Result<Executed, Refusal> {
        let target = commanded;
        let within = self.deadlines.goto;
        self.not_cut_off()?;
        let (_busy, epoch) = self.allowed()?;
        let report = self.status.report();
        let expected = self.go_to_side_of(&report, target, approved_side)?;
        self.before_second_side_limit(&report, intended, expected)?;
        self.stop_guiding_first(command_id).await?;
        let id = self.write_intent(Step::Goto { target }, command_id).await?;
        // Something may have happened while the intent was written.
        // The readings are looked at again: they may have changed too.
        let now = self.observe();
        // Looked at outside the lock that follows, which it takes itself.
        let in_time = self.before_second_side_limit(&now, intended, expected);
        let begun = {
            let mut inner = self.lock();
            if inner.epoch == epoch {
                let again = self
                    .go_to_side_of(&now, target, approved_side)
                    .and_then(|side| in_time.map(|()| side));
                let tracking = inner.state.state() == State::Known(Phase::Tracking);
                let begun = match again {
                    // Capture may have been started again meanwhile.
                    Ok(_) if self.guider.stopped() == Some(false) => {
                        Err(Refusal::Guider(GuiderRefusal::LeftStopped))
                    }
                    Ok(side) if side == expected && still() => inner
                        .state
                        .begin_goto(side, target, within)
                        .map_err(Refusal::Mount),
                    Ok(_) => Err(Refusal::Withdrawn),
                    Err(refusal) => Err(refusal),
                };
                if begun.is_ok() {
                    inner.epoch += 1;
                    inner.moves += 1;
                    // Beside the earlier targets, which stay until the
                    // reports show where the go-to ended.
                    inner.left_second_side = inner.second_side();
                    inner.left_tracking = tracking;
                    inner.pointed.push(intended);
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
            let in_time = self.before_second_side_limit(&report, intended, expected);
            let mut inner = self.lock();
            let ok = inner.cutoff.is_none()
                && matches!(inner.state.state(), State::Known(Phase::Goto))
                && self.guider.stopped() != Some(false)
                && self.go_to_side_of(&report, target, approved_side) == Ok(expected)
                && in_time.is_ok()
                && still();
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
            inner.note_lapse();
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
            guider: None,
            offer: None,
        })
    }

    /// With a guider attached, sends `stop_capture` and waits for `Stopped`
    /// (ADR 0016); a go-to is sent only if it was reached. Without one, does
    /// nothing. The intent is written first, as for any command.
    async fn stop_guiding_first(&self, command_id: Option<&str>) -> Result<(), Refusal> {
        if !self.guider.present() {
            return Ok(());
        }
        let stops = self.stops();
        let id = self.write_intent(Step::GuideStop, command_id).await?;
        self.not_stopped_since(stops, id).await?;
        let Some(outcome) = self.guider.stop_capture().await else {
            return Ok(());
        };
        self.record(id, &outcome).await;
        match outcome {
            Outcome::Done if self.guider.stopped() == Some(true) => Ok(()),
            Outcome::Done => Err(Refusal::Guider(GuiderRefusal::LeftStopped)),
            other => Err(Refusal::Guider(GuiderRefusal::NotStopped(
                describe(&other).1,
            ))),
        }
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
        self.stop_telling(command_id, |_| {}, |_| {}).await
    }

    /// [`stop`](Self::stop), which also says how the abort and the guider's
    /// stop ended, each as soon as it has: a caller can act on one while the
    /// other is still waited for. `guider_ended` gets `None` without a guider.
    pub async fn stop_telling(
        &self,
        command_id: Option<&str>,
        mount_ended: impl FnOnce(&Outcome) + Send,
        guider_ended: impl FnOnce(Option<&Outcome>) + Send,
    ) -> Executed {
        let mut mount_ended = Some(mount_ended);
        let mut guider_ended = Some(guider_ended);
        self.observe();
        // Before the Stop is counted: a connect of PHD2 or a calibration that
        // begins after it must not find an answer given before it.
        self.guider.revoke_on_stop();
        let (sent, interrupted) = self.lock().begin_stop(self.deadlines.stop);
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
        // With a guider, PHD2's capture is stopped at the same time, and its
        // record is queued the same way.
        let guide_intent = self.guider.present().then(|| {
            self.journal.step_intent(Intent {
                step: Step::GuideStop,
                command_id: command_id.map(str::to_owned),
                cutoff: false,
            })
        });
        let (guide_id, guide_written) = match guide_intent {
            Some((gid, fut)) => (Some(gid), Some(fut)),
            None => (None, None),
        };
        let mut guide_written = pin!(guide_written);
        let mut guide_recorded = false;
        let mut guide_stop = pin!(self.guider.stop_capture());
        let mut aborted = None;
        let mut guided = None;
        let mut sent = Some(sent);
        poll_fn(|cx| {
            if recorded.is_none()
                && let Poll::Ready(result) = written.as_mut().poll(cx)
            {
                recorded = Some(result);
            }
            if !guide_recorded && let Some(fut) = guide_written.as_mut().as_pin_mut() {
                guide_recorded = fut.poll(cx).is_ready();
            }
            if aborted.is_none()
                && let Poll::Ready(outcome) = abort.as_mut().poll(cx)
            {
                // At once: the mount's end is not held up by the guider's.
                if let Some(sent) = sent.take() {
                    self.lock().state.ended(sent, &outcome);
                }
                if let Some(tell) = mount_ended.take() {
                    tell(&outcome);
                }
                aborted = Some(outcome);
            }
            if guided.is_none()
                && let Poll::Ready(outcome) = guide_stop.as_mut().poll(cx)
            {
                if let Some(tell) = guider_ended.take() {
                    tell(outcome.as_ref());
                }
                guided = Some(outcome);
            }
            if aborted.is_some() && guided.is_some() {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
        let outcome = aborted.unwrap_or_else(|| unreachable!("the poll ends with both"));
        let guider = guided.unwrap_or_else(|| unreachable!("the poll ends with both"));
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
            if let (Some(gid), Some(done)) = (guide_id, &guider) {
                let (result, reported) = describe(done);
                drop(self.journal.step_outcome(gid, result, &reported));
            }
            // What the mount did after the Stop is for the reports; the step
            // itself did not reach its end.
            self.record_interrupted(interrupted);
        }
        Executed {
            outcome,
            step: Some(id),
            recorded,
            guider,
            offer: None,
        }
    }

    /// Takes note of a Stop that was sent to this mount through another gate,
    /// and sends nothing (ADR 0092). A command not yet sent is withdrawn, and
    /// a tracking command still waiting is interrupted. A known mount is from
    /// here expected to stop within the Stop's deadline, as after a Stop of
    /// this gate, and is unknown if it does not; an unknown one stays so.
    /// Call it before that Stop is sent, so that what the Stop does is not
    /// taken for a change that nothing explains.
    pub fn note_stop_sent_elsewhere(&self) {
        self.observe();
        self.guider.revoke_on_stop();
        let interrupted = {
            let mut inner = self.lock();
            // What the Stop did is for the reports: there is no answer of it
            // here.
            let (_, interrupted) = inner.begin_stop(self.deadlines.stop);
            interrupted
        };
        self.record_interrupted(interrupted);
    }

    /// The steps that a Stop cut off before the reports showed their end.
    fn record_interrupted(&self, steps: Vec<StepId>) {
        for step in steps {
            drop(self.journal.step_outcome(
                step,
                StepResult::Unknown,
                "interrupted by Stop before the reports showed its end",
            ));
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

    /// How many times the operator has pressed Stop, at this gate or one it
    /// is told of.
    pub fn stops(&self) -> u64 {
        self.lock().stops
    }

    /// For a command that only a Stop withdraws: ends its step as not sent,
    /// and refuses it, if Stop was pressed since `stops` was read, which is
    /// to be before its intent is written.
    async fn not_stopped_since(&self, stops: u64, step: StepId) -> Result<(), Refusal> {
        if self.stops() == stops {
            return Ok(());
        }
        self.not_sent(step, "Stop was pressed while the intent was written")
            .await;
        Err(Refusal::Withdrawn)
    }

    /// Ends a step whose intent was written and whose command was not sent.
    async fn not_sent(&self, step: StepId, why: &str) {
        let reported = format!("not sent: {why}");
        // Queued, not awaited: a journal that stalls must not hold up what
        // follows (the cutoff among it). If it cannot be written, the step
        // stays dangling, which only asks the operator more.
        drop(
            self.journal
                .step_outcome(step, StepResult::Failed, &reported),
        );
    }

    async fn record(&self, step: StepId, outcome: &Outcome) {
        let (result, reported) = describe(outcome);
        // A journal that cannot be written refuses the next command's intent.
        let _ = self.journal.step_outcome(step, result, &reported).await;
    }
}

impl<M, J, S, C, GC, GS> MotionGate<M, J, S, C, Guided<GC, GS>>
where
    M: MountControl,
    J: IntentJournal,
    S: MountStatus,
    C: Clock,
    GC: GuiderControl,
    GS: GuiderStatus,
{
    /// The operator's answer that PHD2's equipment may be connected, on the
    /// current connection ([`GuiderControl::confirm_connect`]). Only an
    /// operator's press may call it: the gate cannot tell who asked. A Stop
    /// withdraws it, also from an attempt under way: that one sends no further
    /// `set_profile` or `set_connected`. A
    /// [`Self::connect_guider`] that is refused drops it if no attempt has
    /// used it.
    pub fn confirm_guider_connect(&self) -> Result<(), String> {
        self.guider.control.confirm_connect()
    }

    /// The operator's answer that guiding commands may be sent on the
    /// current connection, after a start or a loss, when what PHD2 has been
    /// doing is not known ([`GuiderControl::confirm_guiding`]). Only an
    /// operator's press may call it.
    pub fn confirm_guiding(&self) -> Result<(), String> {
        self.guider.control.confirm_guiding()
    }

    /// The operator's answer that the profile's Dither Scale is 1
    /// ([`GuiderControl::confirm_dither_scale`]). Only an operator's press
    /// may call it.
    pub fn confirm_dither_scale(&self) -> Result<(), String> {
        self.guider.control.confirm_dither_scale()
    }

    /// The operator's answer that PHD2 may calibrate, which moves the mount,
    /// for the one `guide` with `recalibrate: true` that follows
    /// ([`GuiderControl::confirm_recalibration`]). Only an operator's press
    /// may call it. A Stop drops it if no `guide` has used it, and so does a
    /// loss of the connection or of information from PHD2.
    pub fn confirm_recalibration(&self) -> Result<(), String> {
        self.guider.control.confirm_recalibration()
    }

    /// Whether the answer of [`MotionGate::confirm_recalibration`] still
    /// stands ([`GuiderControl::recalibration_confirmed`]).
    pub fn recalibration_confirmed(&self) -> bool {
        self.guider.control.recalibration_confirmed()
    }

    /// The operator's check in PHD2 that the calibration just made is saved
    /// with `pier_side` ([`GuiderControl::confirm_calibration_side`]). Only
    /// an operator's press may call it.
    pub fn confirm_calibration_side(&self, pier_side: PierSide) -> Result<(), String> {
        self.guider.control.confirm_calibration_side(pier_side)
    }

    /// Selects the configured profile and connects PHD2's equipment, which
    /// needs the operator's confirmation ([`Self::confirm_guider_connect`]):
    /// without it nothing is sent. The mount's state is not changed by it.
    /// A refusal drops the confirmation, so the next attempt needs a new one.
    pub async fn connect_guider(
        &self,
        profile: &str,
        command_id: Option<&str>,
    ) -> Result<Executed, Refusal> {
        self.observe();
        // Only an unused answer is dropped: an attempt under way, the one that
        // keeps this gate busy among them, is not withdrawn.
        let refused = |why| {
            self.guider.control.discard_connect_confirmation();
            why
        };
        let taken = self.take(&mut self.lock());
        let _busy = taken.map_err(refused)?;
        let stops = self.stops();
        let id = self
            .write_intent(Step::Connect(DeviceRole::Guider), command_id)
            .await
            .map_err(refused)?;
        // A Stop has revoked the confirmation itself.
        self.not_stopped_since(stops, id).await?;
        let outcome = self.guider.control.connect_profile(profile).await;
        self.record(id, &outcome).await;
        Ok(Executed {
            outcome,
            step: Some(id),
            recorded: Ok(()),
            guider: None,
            offer: None,
        })
    }

    /// What must hold of PHD2's readings before a guiding command: the
    /// state is read, and the equipment is connected. Anything else, an
    /// unknown reading included, sends nothing.
    fn guider_readable(&self) -> Result<(), Refusal> {
        let report = self.guider.status.report();
        if report.state.settled().is_none() {
            return Err(Refusal::Guider(GuiderRefusal::NotRead("state")));
        }
        match report.equipment.settled() {
            Some(Link::Connected) => Ok(()),
            Some(link) => Err(Refusal::Guider(GuiderRefusal::NotConnected(*link))),
            None => Err(Refusal::Guider(GuiderRefusal::NotRead("equipment"))),
        }
    }

    /// The mount must be known, tracking and between commands: guiding
    /// moves it. Takes the gate for the command.
    fn allowed_to_guide(&self) -> Result<(Busy<'_, C>, u64), Refusal> {
        self.observe();
        let mut inner = self.lock();
        match inner.state.state() {
            State::Unknown(cause) => Err(Refusal::Mount(Refused::Unknown(cause))),
            State::Known(Phase::Tracking) => {
                let epoch = inner.epoch;
                Ok((self.take(&mut inner)?, epoch))
            }
            State::Known(Phase::Stopped) => Err(Refusal::Guider(GuiderRefusal::NotTracking)),
            State::Known(phase) => Err(Refusal::Mount(Refused::InProgress(phase))),
        }
    }

    /// Starts guiding and waits for the settle: `Done` once it has settled.
    /// Sent only with the mount known and tracking, no other command of the
    /// gate under way, PHD2's state and equipment read, and the operator's
    /// confirmation for the connection. Otherwise nothing is sent.
    ///
    /// A failure, a passed deadline, a lost answer or a lost connection ends
    /// the step failed or unknown, pauses nothing by itself and does not make
    /// the mount unknown (ADR 0038); nothing is sent again.
    pub async fn guide(
        &self,
        settle: Settle,
        recalibrate: bool,
        command_id: Option<&str>,
    ) -> Result<Executed, Refusal> {
        self.guide_while(settle, recalibrate, command_id, &|| true)
            .await
    }

    /// [`MotionGate::guide`], withdrawn with nothing sent unless `still` holds
    /// right before the request is queued, after the client's own reads. It is
    /// called with locks held, so it must not wait or call the gate or the
    /// guider.
    pub async fn guide_while(
        &self,
        settle: Settle,
        recalibrate: bool,
        command_id: Option<&str>,
        still: &(dyn Fn() -> bool + Send + Sync),
    ) -> Result<Executed, Refusal> {
        self.not_cut_off()?;
        let (_busy, epoch) = self.allowed_to_guide()?;
        self.guider_readable()?;
        let side = self.known_pier_side()?;
        let step = Step::Guide {
            settle,
            recalibrate,
        };
        // A calibration is reused only on the side it was checked against.
        let authorize = self.authorizer(epoch, (!recalibrate).then_some(side), still);
        let send = self
            .guider
            .control
            .guide(settle, recalibrate, side, &authorize);
        let executed = self.settling(step, epoch, command_id, send).await?;
        if recalibrate && executed.outcome == Outcome::Done {
            // A calibration is recorded only if the mount is still on the
            // same known side. The gate is held until here.
            let after = self.observe().pier_side.settled().copied();
            self.guider.control.calibration_pier_side_after(after);
        }
        Ok(executed)
    }

    /// The mount's pier side, if it reports one that is settled.
    fn known_pier_side(&self) -> Result<PierSide, Refusal> {
        self.observe()
            .pier_side
            .settled()
            .copied()
            .ok_or(Refusal::Guider(GuiderRefusal::PierSideUnknown))
    }

    /// A dither and the wait for the settle. As [`MotionGate::guide`], and
    /// only with the operator's confirmation that the Dither Scale is 1.
    pub async fn dither(
        &self,
        amount_pixels: f64,
        settle: Settle,
        command_id: Option<&str>,
    ) -> Result<Executed, Refusal> {
        self.dither_while(amount_pixels, settle, command_id, &|| true)
            .await
    }

    /// [`MotionGate::dither`] with the condition of
    /// [`MotionGate::guide_while`].
    pub async fn dither_while(
        &self,
        amount_pixels: f64,
        settle: Settle,
        command_id: Option<&str>,
        still: &(dyn Fn() -> bool + Send + Sync),
    ) -> Result<Executed, Refusal> {
        self.not_cut_off()?;
        let (_busy, epoch) = self.allowed_to_guide()?;
        self.guider_readable()?;
        let step = Step::Dither {
            amount_pixels,
            settle,
        };
        let authorize = self.authorizer(epoch, None, still);
        let send = self
            .guider
            .control
            .dither(amount_pixels, settle, &authorize);
        self.settling(step, epoch, command_id, async { Ok(send.await) })
            .await
    }

    /// Asked right before the request is queued, after the client's own
    /// reads, which may have waited: a Stop, a loss of the mount's state, a
    /// change of the mount's phase or of the guider's readings withdraws the
    /// command. So does a pier side that is no longer `side`, where one is
    /// given, and a `still` that does not hold. The gate's lock is held
    /// through the queueing, which does not wait.
    fn authorizer<'a>(
        &'a self,
        epoch: u64,
        side: Option<PierSide>,
        still: &'a (dyn Fn() -> bool + Send + Sync),
    ) -> impl Fn(&mut dyn FnMut()) -> bool + Send + Sync + 'a {
        move |queue: &mut dyn FnMut()| {
            let reported = self.observe();
            let same_side = side.is_none_or(|side| reported.pier_side.settled() == Some(&side));
            let mut inner = self.lock();
            // The guider's own readings are not read here: the client holds
            // its lock while it queues, and checks its connection and
            // information at that moment (its token), which any loss changes.
            let ok = same_side
                && inner.epoch == epoch
                && inner.cutoff.is_none()
                && matches!(inner.state.state(), State::Known(Phase::Tracking))
                && still();
            if ok {
                queue();
            }
            ok
        }
    }

    async fn settling<Fut>(
        &self,
        step: Step,
        epoch: u64,
        command_id: Option<&str>,
        send: Fut,
    ) -> Result<Executed, Refusal>
    where
        Fut: Future<Output = Result<Outcome, RecalibrationOffer>>,
    {
        let id = self.write_intent(step, command_id).await?;
        // Something may have happened while the intent was written.
        self.observe();
        let still = {
            let mut inner = self.lock();
            inner.epoch == epoch
                && inner.cutoff.is_none()
                && matches!(inner.state.state(), State::Known(Phase::Tracking))
        };
        let why = if !still {
            Some(Refusal::Withdrawn)
        } else {
            self.guider_readable().err()
        };
        if let Some(refusal) = why {
            self.not_sent(id, "the state changed while the intent was written")
                .await;
            return Err(refusal);
        }
        let (outcome, offer) = match send.await {
            Ok(outcome) => (outcome, None),
            Err(offer) => (Outcome::Refused(offer.to_string()), Some(offer)),
        };
        self.record(id, &outcome).await;
        Ok(Executed {
            outcome,
            step: Some(id),
            recorded: Ok(()),
            guider: None,
            offer,
        })
    }
}

/// A reading that has to be settled for a go-to.
fn needed<T>(found: Option<&T>, item: Item) -> Result<&T, GotoRefusal> {
    found.ok_or(GotoRefusal::NotRead(item))
}

pub(crate) fn describe(outcome: &Outcome) -> (StepResult, String) {
    match outcome {
        Outcome::Done => (StepResult::Done, "done".to_string()),
        Outcome::Refused(why) => (StepResult::Failed, format!("refused: {why}")),
        Outcome::Failed(why) => (StepResult::Failed, format!("failed: {why}")),
        Outcome::Unknown(why) => (StepResult::Unknown, format!("unknown: {why}")),
    }
}
