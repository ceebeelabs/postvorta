//! The time budget before the meridian and the tracking cutoff (ADR 0011,
//! ADR 0024; docs/02-mount.md, section 3, "Time budget" and "Tracking
//! cutoff").
//!
//! [`Proposal`] and [`Plan`] hold the operator's settings: none has a default,
//! and a plan exists only once the operator has approved `H_max`. [`Cutoff`]
//! is the run: the gate's own object, which takes the cutoff's steps one tick
//! at a time. It reads the clock only through the gate's.

use std::fmt;
use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::task::Poll;
use std::time::{Duration, Instant};

use postvorta_model::{
    HourAngle, Intent, IntentJournal, JournalError, MountControl, MountStatus, OfDate, Outcome,
    SiderealTime, Step, StepId, StepKind,
};

use crate::gate::{Attachment, Executed, MotionGate, Refusal};
use crate::{Cause, Clock, Contradiction, Phase, State};

/// How long the journal has to sync the intent of a cutoff command before the
/// command is sent without it (ADR 0024). A design choice, not a measurement.
pub const JOURNAL_WAIT: Duration = Duration::from_secs(2);

/// Seconds of clock time for each hour of hour angle: about 3590 (a sidereal
/// hour is a little shorter than a clock hour). The documents give "about
/// 3590"; the exact figure is a little more, so this is on the safe side for
/// both uses: it leaves less time, and brings the cutoff earlier.
const SECONDS_PER_HOUR_ANGLE_HOUR: f64 = 3590.0;

/// Why the settings are refused. Nothing is started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanRefusal {
    /// `H_max` has no default: the operator sets the value measured on the
    /// rig (bench check 7).
    NoHMax,
    /// The cutoff lead has no default: the operator sets it from the timings
    /// of bench check 9.
    NoLead,
    /// `H_min` is not earlier than `H_max − L`, so a flip could not be
    /// offered before the cutoff begins.
    HMinNotBeforeCutoff {
        h_min: Duration,
        h_max: Duration,
        lead: Duration,
    },
    /// The lead cannot hold the steps of the cutoff that wait: two journal
    /// syncs and the time the axes have to stay stopped.
    LeadTooShort { needed: Duration },
}

impl fmt::Display for PlanRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoHMax => f.write_str("H_max is not set: it has no default"),
            Self::NoLead => f.write_str("the cutoff lead is not set: it has no default"),
            Self::HMinNotBeforeCutoff { h_min, h_max, lead } => write!(
                f,
                "H_min ({} s) is not earlier than H_max ({} s) minus the lead ({} s)",
                h_min.as_secs_f64(),
                h_max.as_secs_f64(),
                lead.as_secs_f64()
            ),
            Self::LeadTooShort { needed } => write!(
                f,
                "the cutoff lead has to be longer than {} s: two journal waits and the time the \
                 axes have to stay stopped",
                needed.as_secs_f64()
            ),
        }
    }
}

impl std::error::Error for PlanRefusal {}

/// Why `H_max` was not approved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApprovalRefusal {
    /// The operator approved a value other than the one shown.
    Different { shown: Duration, approved: Duration },
}

impl fmt::Display for ApprovalRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self::Different { shown, approved } = self;
        write!(
            f,
            "H_max shown was {} s and the approval was for {} s",
            shown.as_secs_f64(),
            approved.as_secs_f64()
        )
    }
}

impl std::error::Error for ApprovalRefusal {}

/// Why no exposure may start before the cutoff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoRoom {
    /// The cutoff begins now or has begun.
    None,
    /// The exposure and the margin are longer than the time left.
    Short { left: Duration, needed: Duration },
    /// The exposure length is negative or not a number.
    NotALength,
}

impl fmt::Display for NoRoom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("no time is left before the tracking cutoff"),
            Self::NotALength => f.write_str("the exposure length is not a time"),
            Self::Short { left, needed } => write!(
                f,
                "the exposure and its margin need {} s and {} s are left before the tracking \
                 cutoff",
                needed.as_secs_f64(),
                left.as_secs_f64()
            ),
        }
    }
}

impl std::error::Error for NoRoom {}

/// The settings, checked, with `H_max` not yet approved. All times are time
/// past the meridian, as the hour angle `H` counts it.
#[derive(Clone, Copy, Debug)]
pub struct Proposal {
    h_min: Duration,
    h_max: Duration,
    lead: Duration,
    hold: Duration,
}

impl Proposal {
    /// `h_max` and `lead` have no default: `None` refuses. `hold` is how long
    /// both axes have to stay stopped after tracking is turned off, which has
    /// to be longer than the longest guide pulse the setup allows; the
    /// state machine's status timeout is that, by its own definition.
    pub fn new(
        h_min: Duration,
        h_max: Option<Duration>,
        lead: Option<Duration>,
        hold: Duration,
    ) -> Result<Self, PlanRefusal> {
        let h_max = h_max.ok_or(PlanRefusal::NoHMax)?;
        let lead = lead.ok_or(PlanRefusal::NoLead)?;
        let not_before = PlanRefusal::HMinNotBeforeCutoff { h_min, h_max, lead };
        match h_max.checked_sub(lead) {
            Some(starts) if h_min < starts => {}
            _ => return Err(not_before),
        }
        let needed = JOURNAL_WAIT * 2 + hold;
        if lead <= needed {
            return Err(PlanRefusal::LeadTooShort { needed });
        }
        Ok(Self {
            h_min,
            h_max,
            lead,
            hold,
        })
    }

    /// The value the operator is to approve.
    pub fn h_max(&self) -> Duration {
        self.h_max
    }

    /// The operator's approval of `H_max`, which has to be the value shown.
    /// Only an operator's press may call it.
    pub fn approve(self, approved: Duration) -> Result<Plan, ApprovalRefusal> {
        if approved != self.h_max {
            return Err(ApprovalRefusal::Different {
                shown: self.h_max,
                approved,
            });
        }
        Ok(Plan(self))
    }
}

/// The approved settings. A sequence starts only with one, and the cutoff
/// runs only from one.
#[derive(Clone, Copy, Debug)]
pub struct Plan(Proposal);

fn hours(time: Duration) -> f64 {
    time.as_secs_f64() / 3600.0
}

impl Plan {
    pub fn h_min(&self) -> Duration {
        self.0.h_min
    }

    pub fn h_max(&self) -> Duration {
        self.0.h_max
    }

    pub fn lead(&self) -> Duration {
        self.0.lead
    }

    /// `H_max` in hours of hour angle.
    fn h_max_hours(&self) -> f64 {
        hours(self.0.h_max)
    }

    /// `H_max − L` in hours of hour angle.
    fn starts_hours(&self) -> f64 {
        hours(self.0.h_max - self.0.lead)
    }

    /// The clock time until `H` reaches `H_max − L`, or `None` when it has.
    pub fn time_before_cutoff(&self, h: HourAngle) -> Option<Duration> {
        let hours = self.starts_hours() - h.hours().get();
        (hours > 0.0).then(|| Duration::from_secs_f64(hours * SECONDS_PER_HOUR_ANGLE_HOUR))
    }

    /// Whether an exposure of `exposure` may start with the mount at `h`:
    /// only if it and `margin` fit before the cutoff begins. `margin` covers
    /// the exposure's start latency and clock and poll error.
    pub fn fits(
        &self,
        h: HourAngle,
        exposure: Duration,
        margin: Duration,
    ) -> Result<Duration, NoRoom> {
        let left = self.time_before_cutoff(h).ok_or(NoRoom::None)?;
        let needed = exposure + margin;
        if needed <= left {
            Ok(left)
        } else {
            Err(NoRoom::Short { left, needed })
        }
    }
}

/// Something the operator has to be told. The cutoff has no interface of its
/// own: the caller shows these.
#[derive(Clone, Debug, PartialEq)]
pub enum Alert {
    /// No sidereal time has been read for longer than the lead, so the cutoff
    /// has not been timed.
    CannotBeTimed,
    /// The mount's state is unknown: nothing is sent. When the operator has
    /// confirmed the mount, a cutoff that had begun goes on, and one that had
    /// not is judged again.
    MountUnknown { cause: Cause, past_h_max: bool },
    /// PHD2's capture did not stop, or had not by `H_max`.
    GuiderNotStopped(String),
    /// A guide pulse was still being timed, or not readable, at `H_max`.
    PulsesNotFinished,
    /// A cutoff command was sent without a synced record of its intent.
    Unrecorded(StepKind),
    /// Tracking off could not be sent when it was due.
    TrackingOffNotSent(String),
    /// The tracking command failed.
    TrackingOffFailed(String),
    /// The axes were not confirmed stopped: the mount may still be moving,
    /// and is unknown.
    MayStillBeMoving(Cause),
    /// After the cutoff, the mount became unknown.
    MountUnknownAfterCutoff(Cause),
}

impl fmt::Display for Alert {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CannotBeTimed => {
                f.write_str("the sidereal time is not known: the tracking cutoff cannot be timed")
            }
            Self::MountUnknown { cause, past_h_max } => write!(
                f,
                "the tracking cutoff {} and the mount's state is unknown, so nothing is sent: \
                 {cause}",
                if *past_h_max {
                    "is due"
                } else {
                    "is about to begin"
                }
            ),
            Self::GuiderNotStopped(why) => {
                write!(f, "PHD2 did not stop in time for the cutoff: {why}")
            }
            Self::PulsesNotFinished => f.write_str(
                "a guide pulse was still being timed or not readable at H_max; tracking off was \
                 sent anyway",
            ),
            Self::Unrecorded(kind) => write!(
                f,
                "the {} command of the cutoff was sent with no synced record of it",
                kind.as_str()
            ),
            Self::TrackingOffNotSent(why) => {
                write!(f, "tracking off could not be sent: {why}")
            }
            Self::TrackingOffFailed(why) => write!(f, "the tracking off command failed: {why}"),
            Self::MayStillBeMoving(cause) => write!(
                f,
                "the axes were not confirmed stopped after the cutoff: the mount may still be \
                 moving and is unknown: {cause}"
            ),
            Self::MountUnknownAfterCutoff(Cause::Contradiction(
                Contradiction::RunningWhileTrackingOff,
            )) => f.write_str(
                "a motor started again after the cutoff, with tracking off: the mount may be \
                 moving and is unknown",
            ),
            Self::MountUnknownAfterCutoff(cause) => {
                write!(f, "the mount became unknown after the cutoff: {cause}")
            }
        }
    }
}

type Boxed<'g, T> = Pin<Box<dyn Future<Output = T> + Send + 'g>>;

/// Polls a future once, with the waker of the caller.
async fn once<T>(future: &mut Boxed<'_, T>) -> Option<T> {
    poll_fn(|cx| match future.as_mut().poll(cx) {
        Poll::Ready(value) => Poll::Ready(Some(value)),
        Poll::Pending => Poll::Ready(None),
    })
    .await
}

/// A command whose intent is being synced. It is sent when the sync ends, or
/// fails, or has not ended in [`JOURNAL_WAIT`], or `H_max` has come.
struct Intended<'g> {
    id: StepId,
    since: Instant,
    written: Option<Boxed<'g, Result<(), JournalError>>>,
}

impl<'g> Intended<'g> {
    fn new(journal: &'g (impl IntentJournal + 'g), step: Step, now: Instant) -> Self {
        let intent = Intent {
            step,
            command_id: None,
            cutoff: true,
        };
        let (id, written) = journal.step_intent(intent);
        Self {
            id,
            since: now,
            written: Some(Box::pin(written)),
        }
    }

    /// `Some` when the command is to be sent now, and how its intent stands.
    async fn ready(&mut self, now: Instant, past_h_max: bool) -> Option<Sync> {
        let Some(written) = &mut self.written else {
            return Some(Sync::Synced);
        };
        match once(written).await {
            Some(Ok(())) => {
                self.written = None;
                return Some(Sync::Synced);
            }
            Some(Err(_)) => {
                self.written = None;
                return Some(Sync::Failed);
            }
            None => {}
        }
        if now.saturating_duration_since(self.since) >= JOURNAL_WAIT {
            self.written = None;
            Some(Sync::Failed)
        } else if past_h_max {
            // Sent now, since `H_max` is not to be passed; the sync is
            // watched, and the command is called unrecorded only if it does
            // not end in time.
            Some(Sync::Unsettled)
        } else {
            None
        }
    }

    /// Whether the sync has ended in time: `Some(false)` if it failed or has
    /// taken [`JOURNAL_WAIT`], `Some(true)` if it ended, `None` if still
    /// within the wait.
    async fn watched(&mut self, now: Instant) -> Option<bool> {
        let written = self.written.as_mut()?;
        match once(written).await {
            Some(Ok(())) => Some(true),
            Some(Err(_)) => Some(false),
            None if now.saturating_duration_since(self.since) >= JOURNAL_WAIT => Some(false),
            None => None,
        }
    }
}

/// How the sync of an intent stood when its command was sent.
enum Sync {
    Synced,
    /// It failed, or had not ended in [`JOURNAL_WAIT`].
    Failed,
    /// It had not ended yet, and `H_max` did not allow a wait.
    Unsettled,
}

enum Stage<'g> {
    /// Before `H_max − L`.
    Waiting,
    /// Stopping PHD2's capture.
    Guider {
        intent: Option<Intended<'g>>,
        sending: Option<(StepId, Boxed<'g, Option<Outcome>>)>,
    },
    /// Waiting for neither guide pulse to be busy.
    Drain,
    /// Turning tracking off.
    TrackingOff {
        intent: Option<Intended<'g>>,
        sending: Option<Boxed<'g, Result<Executed, Refusal>>>,
    },
    /// Waiting for both axes to stay stopped for the hold.
    Confirm { stopped_since: Option<Instant> },
    /// Cut off, and watching.
    Done,
    /// Nothing more to do.
    Ended,
}

/// A target the cutoff is timed for.
struct Timed {
    target: OfDate,
    /// Its hour angle in hours, not wrapped, when it was last worked out.
    last: Option<(f64, Instant)>,
}

impl Timed {
    /// The hour angle now, in hours, from the last sidereal time reading and
    /// the clock: the reading is at most one poll old, and a clock that runs
    /// on makes `H` later, never earlier.
    fn hours_now(&mut self, (lst, read): (SiderealTime, Instant), now: Instant) -> f64 {
        let mut h = HourAngle::new(lst, self.target).hours().get() + elapsed_hours(read, now);
        if let Some((before, at)) = self.last {
            let projected = before + elapsed_hours(at, now);
            // Keeps the hour angle continuous across the wrap at 12 h.
            h += 24.0 * ((projected - h) / 24.0).round();
        }
        self.last = Some((h, now));
        h
    }
}

/// The cutoff's run. It follows the targets of the gate's go-tos that the
/// mount may be on, unless the reports show the second side after a go-to has
/// ended; of more than one, the one furthest past the meridian counts. With no
/// target since the operator last confirmed the mount, it goes by the position
/// a tracking mount reports (ADR 0044). While the mount is unknown it does not
/// begin. Once it has begun it keeps the targets it began with.
///
/// [`Cutoff::tick`] takes it a step further;
/// call it at least as often as the mount reports, and at least once a second.
/// Dropping it does not stop anything that was sent, and once it has begun
/// the gate sends no go-to, tracking on, guide or dither until
/// [`Cutoff::stand_down`].
pub struct Cutoff<'g, M, J, S, C, G> {
    gate: &'g MotionGate<M, J, S, C, G>,
    plan: Plan,
    /// The target to go by until a go-to of the gate has ended.
    given: Option<OfDate>,
    /// The gate's lapses when `given` was given.
    given_at: u64,
    targets: Vec<Timed>,
    /// The gate's confirmations when `targets` were read.
    confirmations: u64,
    hold: Duration,
    stage: Stage<'g>,
    /// The last sidereal time reading that differed, and when it was seen.
    sidereal: Option<(SiderealTime, Instant)>,
    /// The first tick, from which a missing sidereal time is timed.
    first_tick: Option<Instant>,
    /// Commands sent while their intent was still being synced.
    unsynced: Vec<(StepKind, Intended<'g>)>,
    raised: Vec<Alert>,
}

impl<M, J, S, C, G> MotionGate<M, J, S, C, G>
where
    M: MountControl,
    J: IntentJournal,
    S: MountStatus,
    C: Clock,
    G: Attachment,
{
    /// The cutoff of the plan, which follows the targets of this gate's
    /// go-tos ([`Cutoff`]). `given` is the target of a mount that the gate
    /// has not pointed itself; it counts until a go-to has ended, or the
    /// mount is confirmed after becoming unknown. Nothing is sent until
    /// [`Cutoff::tick`] finds the time has come.
    pub fn cutoff(
        &self,
        plan: Plan,
        given: impl Into<Option<OfDate>>,
    ) -> Cutoff<'_, M, J, S, C, G> {
        Cutoff {
            gate: self,
            plan,
            given: given.into(),
            given_at: self.lapses(),
            targets: Vec::new(),
            confirmations: 0,
            hold: plan.0.hold,
            stage: Stage::Waiting,
            sidereal: None,
            first_tick: None,
            unsynced: Vec::new(),
            raised: Vec::new(),
        }
    }
}

impl<'g, M, J, S, C, G> Cutoff<'g, M, J, S, C, G>
where
    M: MountControl,
    J: IntentJournal,
    S: MountStatus,
    C: Clock,
    G: Attachment,
{
    /// Every alert raised so far, each once. One of an unknown mount, from
    /// before the cutoff began, goes when the operator confirms the mount, so
    /// that the next is said again.
    pub fn alerts(&self) -> &[Alert] {
        &self.raised
    }

    /// Whether the axes were confirmed stopped, and the run is watching.
    pub fn cut_off(&self) -> bool {
        matches!(self.stage, Stage::Done)
    }

    /// Lets the gate send commands that move the mount again, for the flip
    /// step or a new target the operator approved. The cutoff does nothing
    /// more. Only an operator's press may call it.
    pub fn stand_down(self) {
        self.gate.cutoff_ends();
    }

    /// What follows from how an intent stood when its command was sent.
    fn synced(
        &mut self,
        sync: Sync,
        kind: StepKind,
        sent: Option<Intended<'g>>,
        new: &mut Vec<Alert>,
    ) {
        match (sync, sent) {
            (Sync::Synced, _) => {}
            (Sync::Failed, _) => self.raise(Alert::Unrecorded(kind), new),
            (Sync::Unsettled, Some(intended)) => self.unsynced.push((kind, intended)),
            (Sync::Unsettled, None) => {}
        }
    }

    /// Alerts for each command sent without its intent synced, once the wait
    /// has passed or the write has failed.
    async fn watch_unsynced(&mut self, now: Instant, new: &mut Vec<Alert>) {
        let mut waiting = Vec::new();
        for (kind, mut intended) in std::mem::take(&mut self.unsynced) {
            match intended.watched(now).await {
                Some(true) => {}
                Some(false) => self.raise(Alert::Unrecorded(kind), new),
                None => waiting.push((kind, intended)),
            }
        }
        self.unsynced = waiting;
    }

    fn raise(&mut self, alert: Alert, new: &mut Vec<Alert>) {
        if !self.raised.contains(&alert) {
            self.raised.push(alert.clone());
            new.push(alert);
        }
    }

    /// Takes on the targets the gate has now.
    fn follow(&mut self) {
        let first_side = self.gate.first_side(self.given, self.given_at);
        if self.confirmations != first_side.confirmations {
            self.confirmations = first_side.confirmations;
            self.raised
                .retain(|alert| !matches!(alert, Alert::MountUnknown { .. }));
        }
        let mut before = std::mem::take(&mut self.targets);
        self.targets = first_side
            .targets
            .into_iter()
            .map(
                |target| match before.iter().position(|timed| timed.target == target) {
                    Some(at) => before.swap_remove(at),
                    None => Timed { target, last: None },
                },
            )
            .collect();
    }

    /// The latest hour angle of the targets, in hours. `None` without a
    /// target.
    fn latest_hour_angle(&mut self, now: Instant) -> Option<f64> {
        let sidereal = self.sidereal?;
        self.targets
            .iter_mut()
            .map(|timed| timed.hours_now(sidereal, now))
            .reduce(f64::max)
    }

    /// Takes the cutoff as far as it can go now. It sends nothing while the
    /// mount's state is unknown, and sends tracking off by `H_max` whatever
    /// the earlier steps are doing. The alerts that are new are returned.
    pub async fn tick(&mut self) -> Vec<Alert> {
        let mut new = Vec::new();
        let report = self.gate.observe_report();
        let now = self.gate.now();
        if let Some(&lst) = report.sidereal_time.settled()
            && self.sidereal.is_none_or(|(before, _)| before != lst)
        {
            self.sidereal = Some((lst, now));
        }
        let first = *self.first_tick.get_or_insert(now);
        self.watch_unsynced(now, &mut new).await;
        // Not after it has begun: the deadline it began with stays.
        if matches!(self.stage, Stage::Waiting) {
            self.follow();
        }
        if self.sidereal.is_none() {
            // The first reports take a moment. A sidereal time that has not
            // come within one lead is something to say: the cutoff has not
            // been timed, and could have come unnoticed.
            if !matches!(self.stage, Stage::Ended)
                && now.saturating_duration_since(first) > self.plan.lead()
            {
                self.raise(Alert::CannotBeTimed, &mut new);
            }
            return new;
        }
        let Some(h) = self.latest_hour_angle(now) else {
            return new;
        };
        let begun = h >= self.plan.starts_hours();
        let past = h >= self.plan.h_max_hours();
        let report = &report;
        // One tick takes at most one step in each stage, so that a stage that
        // waits does not hold up the next one that does not.
        for _ in 0..8 {
            let state = self.gate.state();
            let before = std::mem::discriminant(&self.stage);
            // An unknown mount is said once the window is due, and again at
            // H_max, whatever the guider or the pulses are doing.
            if let State::Unknown(cause) = &state
                && match self.stage {
                    Stage::Waiting => begun,
                    Stage::Guider { .. } | Stage::Drain | Stage::TrackingOff { .. } => true,
                    Stage::Confirm { .. } | Stage::Done | Stage::Ended => false,
                }
            {
                let alert = Alert::MountUnknown {
                    cause: cause.clone(),
                    past_h_max: past,
                };
                self.raise(alert, &mut new);
            }
            match &mut self.stage {
                Stage::Waiting => {
                    if begun && self.gate.cutoff_begins(self.confirmations) {
                        self.stage = Stage::Guider {
                            intent: None,
                            sending: None,
                        };
                    }
                }
                Stage::Guider { .. } => self.guider(&state, past, now, &mut new).await,
                Stage::Drain => {
                    let drained =
                        report.guide_ns.settled().is_some() && report.guide_we.settled().is_some();
                    if drained {
                        self.stage = Stage::TrackingOff {
                            intent: None,
                            sending: None,
                        };
                    } else if past {
                        self.raise(Alert::PulsesNotFinished, &mut new);
                        self.stage = Stage::TrackingOff {
                            intent: None,
                            sending: None,
                        };
                    }
                }
                Stage::TrackingOff { .. } => {
                    self.tracking_off(&state, past, now, &mut new).await;
                }
                Stage::Confirm { stopped_since } => match &state {
                    State::Known(Phase::Stopped) => {
                        let since = *stopped_since.get_or_insert(now);
                        if now.saturating_duration_since(since) > self.hold {
                            self.stage = Stage::Done;
                        }
                    }
                    State::Unknown(cause) => {
                        let alert = Alert::MayStillBeMoving(cause.clone());
                        self.stage = Stage::Ended;
                        self.raise(alert, &mut new);
                    }
                    // Not confirmed: the state machine ends it or times it
                    // out into unknown.
                    State::Known(_) => *stopped_since = None,
                },
                Stage::Done => {
                    if let State::Unknown(cause) = &state {
                        let alert = Alert::MountUnknownAfterCutoff(cause.clone());
                        self.stage = Stage::Ended;
                        self.raise(alert, &mut new);
                    }
                }
                Stage::Ended => {}
            }
            // Another pass only if the stage moved on.
            if std::mem::discriminant(&self.stage) == before {
                break;
            }
        }
        new
    }

    /// Stops PHD2's capture. It is skipped without a guider and when PHD2
    /// already reads `Stopped`. By `H_max` it is given up on, with an alert.
    async fn guider(&mut self, state: &State, past: bool, now: Instant, new: &mut Vec<Alert>) {
        let gate = self.gate;
        let Stage::Guider { intent, sending } = &mut self.stage else {
            return;
        };
        // Skipped only while nothing was submitted: a stop that was submitted
        // is carried to its end, so that its step gets an outcome.
        let unstarted = sending.is_none() && intent.is_none();
        if unstarted && (!gate.guider_present() || gate.guider_stopped() == Some(true)) {
            self.stage = Stage::Drain;
            return;
        }
        if sending.is_none() {
            if let State::Unknown(cause) = state {
                let alert = Alert::MountUnknown {
                    cause: cause.clone(),
                    past_h_max: past,
                };
                self.raise(alert, new);
                return;
            }
            let intended =
                intent.get_or_insert_with(|| Intended::new(gate.journal(), Step::GuideStop, now));
            match intended.ready(now, past).await {
                None => return,
                Some(sync) => {
                    let id = intended.id;
                    *sending = Some((id, Box::pin(gate.stop_guider())));
                    let sent = intent.take();
                    self.synced(sync, StepKind::GuideStop, sent, new);
                }
            }
        }
        let Stage::Guider { sending, .. } = &mut self.stage else {
            return;
        };
        let Some((id, future)) = sending else {
            return;
        };
        let id = *id;
        match once(future).await {
            Some(answer) => {
                // `None`: there is no guider, which was checked above.
                let outcome = answer.unwrap_or(Outcome::Done);
                gate.record_cutoff_outcome(id, &outcome);
                if outcome != Outcome::Done || gate.guider_stopped() != Some(true) {
                    let why = match &outcome {
                        Outcome::Done => "PHD2 does not read Stopped".to_string(),
                        Outcome::Refused(why) | Outcome::Failed(why) | Outcome::Unknown(why) => {
                            why.clone()
                        }
                    };
                    self.raise(Alert::GuiderNotStopped(why), new);
                }
                self.stage = Stage::Drain;
            }
            None if past => {
                // Given up on: the future is dropped, so the step ends here.
                gate.record_cutoff_outcome(
                    id,
                    &Outcome::Unknown("not finished by H_max; given up on".to_string()),
                );
                self.raise(
                    Alert::GuiderNotStopped("it had not finished by H_max".to_string()),
                    new,
                );
                self.stage = Stage::Drain;
            }
            None => {}
        }
    }

    /// Sends tracking off, if the mount is known and the gate is free, and
    /// waits for the command's answer.
    async fn tracking_off(
        &mut self,
        state: &State,
        past: bool,
        now: Instant,
        new: &mut Vec<Alert>,
    ) {
        let gate = self.gate;
        let Stage::TrackingOff { intent, sending } = &mut self.stage else {
            return;
        };
        if sending.is_none() {
            match state {
                State::Unknown(cause) => {
                    let alert = Alert::MountUnknown {
                        cause: cause.clone(),
                        past_h_max: past,
                    };
                    self.raise(alert, new);
                    return;
                }
                // Already off and stopped, as the reports have shown: there
                // is nothing to send, and the axes are confirmed next.
                State::Known(Phase::Stopped) => {
                    // An intent that was submitted gets its end.
                    if let Some(unsent) = intent.take() {
                        gate.record_cutoff_outcome(
                            unsent.id,
                            &Outcome::Refused(
                                "the mount already reads stopped; no command was needed"
                                    .to_string(),
                            ),
                        );
                    }
                    self.stage = Stage::Confirm {
                        stopped_since: None,
                    };
                    return;
                }
                State::Known(Phase::Tracking) => {}
                // Another command is under way, and ends or times out.
                State::Known(_) => {
                    if past {
                        self.raise(
                            Alert::TrackingOffNotSent(
                                "another mount command is in progress".to_string(),
                            ),
                            new,
                        );
                    }
                    return;
                }
            }
            let intended =
                intent.get_or_insert_with(|| Intended::new(gate.journal(), Step::TrackingOff, now));
            let Some(sync) = intended.ready(now, past).await else {
                return;
            };
            let id = intended.id;
            let sent = intent.take();
            self.synced(sync, StepKind::TrackingOff, sent, new);
            let Stage::TrackingOff { sending, .. } = &mut self.stage else {
                return;
            };
            *sending = Some(Box::pin(gate.cutoff_tracking_off(id)));
        }
        let Stage::TrackingOff { sending, .. } = &mut self.stage else {
            return;
        };
        let Some(future) = sending else {
            return;
        };
        match once(future).await {
            None => {}
            Some(Err(refusal)) => {
                // Nothing was sent. The gate is retried on the next tick,
                // which asks the state again.
                if past {
                    self.raise(Alert::TrackingOffNotSent(refusal.to_string()), new);
                }
                if let Stage::TrackingOff { sending, .. } = &mut self.stage {
                    *sending = None;
                }
            }
            Some(Ok(executed)) => match executed.outcome {
                // The driver never answers a tracking command Ok: the reports
                // decide, in the next stage.
                Outcome::Done | Outcome::Unknown(_) => {
                    self.stage = Stage::Confirm {
                        stopped_since: None,
                    };
                }
                Outcome::Failed(why) | Outcome::Refused(why) => {
                    self.stage = Stage::Ended;
                    self.raise(Alert::TrackingOffFailed(why), new);
                }
            },
        }
    }
}

fn elapsed_hours(from: Instant, to: Instant) -> f64 {
    to.saturating_duration_since(from).as_secs_f64() / SECONDS_PER_HOUR_ANGLE_HOUR
}
