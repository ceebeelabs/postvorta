//! The time budgets and the tracking cutoff on both sides of the pier
//! (ADR 0011, ADR 0024, ADR 0037; docs/02-mount.md, section 3, "Time budget"
//! and "Tracking cutoff").
//!
//! The first side is `PIER_WEST`, limited by `H_max`; the second is
//! `PIER_EAST`, limited by `H_end`. [`Proposal`] and [`Plan`] hold the
//! operator's settings: neither limit has a default, and a plan exists only
//! once the operator has approved both. [`Cutoff`] is the run: the gate's own
//! object, which takes the cutoff's steps one tick at a time. It reads the
//! clock only through the gate's.

use std::fmt;
use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::task::Poll;
use std::time::{Duration, Instant};

use postvorta_model::{
    HourAngle, Intent, IntentJournal, JournalError, MountControl, MountStatus, OfDate, Outcome,
    PierSide, SiderealTime, Step, StepId, StepKind, for_operator, live_only,
};

use crate::gate::{Attachment, Executed, MotionGate, Refusal};
use crate::{Cause, Clock, Contradiction, Phase, State};

/// How long the journal has to sync the intent of a cutoff command before the
/// command is sent without it (ADR 0024). A design choice, not a measurement.
pub const JOURNAL_WAIT: Duration = Duration::from_secs(2);

/// The least time between a refused `stop_capture` and the next one, which
/// is sent only once PHD2's state is read again (ADR 0081).
const GUIDER_AGAIN: Duration = Duration::from_secs(1);

/// Seconds of clock time for each hour of hour angle: about 3590 (a sidereal
/// hour is a little shorter than a clock hour). The documents give "about
/// 3590"; the exact figure is a little more, so this is on the safe side for
/// both uses: it leaves less time, and brings the cutoff earlier.
const SECONDS_PER_HOUR_ANGLE_HOUR: f64 = 3590.0;

/// An hour angle runs from −12 h up to, not including, this.
const HALF_A_DAY: Duration = Duration::from_secs(12 * 3600);

/// Why the settings are refused. Nothing is started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanRefusal {
    /// `H_max` has no default: the operator sets the value measured on the
    /// rig (bench check 7).
    NoHMax,
    /// The cutoff lead has no default: the operator sets it from the timings
    /// of bench check 9.
    NoLead,
    /// `H_end` has no default: the operator sets the value measured on the
    /// rig (ADR 0037).
    NoHEnd,
    /// `H_end` is 12 hours or more, where an hour angle wraps.
    HEndTooLate { h_end: Duration },
    /// `H_end − L` is not later than `H_max`, so a late flip could be cut off
    /// as soon as it lands.
    HEndNotAfterHMax {
        h_end: Duration,
        h_max: Duration,
        lead: Duration,
    },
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
            Self::NoHEnd => f.write_str("H_end is not set: it has no default"),
            Self::HEndTooLate { h_end } => write!(
                f,
                "H_end ({} s) has to be less than 12 hours",
                h_end.as_secs_f64()
            ),
            Self::HEndNotAfterHMax { h_end, h_max, lead } => write!(
                f,
                "H_end ({} s) minus the lead ({} s) is not later than H_max ({} s)",
                h_end.as_secs_f64(),
                lead.as_secs_f64(),
                h_max.as_secs_f64()
            ),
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

/// Why the limits were not approved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApprovalRefusal {
    /// The operator approved an `H_max` other than the one shown.
    Different { shown: Duration, approved: Duration },
    /// The operator approved an `H_end` other than the one shown.
    DifferentHEnd { shown: Duration, approved: Duration },
}

impl fmt::Display for ApprovalRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (name, shown, approved) = match self {
            Self::Different { shown, approved } => ("H_max", shown, approved),
            Self::DifferentHEnd { shown, approved } => ("H_end", shown, approved),
        };
        write!(
            f,
            "{name} shown was {} s and the approval was for {} s",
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

impl NoRoom {
    /// The refusal with the time left marked as not for the journal
    /// ([`live_only`]): beside the record's time it gives the site's
    /// longitude.
    pub fn marked(&self) -> String {
        match self {
            Self::None => "no time is left before the tracking cutoff".to_owned(),
            Self::NotALength => "the exposure length is not a time".to_owned(),
            Self::Short { left, needed } => format!(
                "the exposure and its margin need {} s and {} s are left before the tracking \
                 cutoff",
                needed.as_secs_f64(),
                live_only(left.as_secs_f64())
            ),
        }
    }
}

impl fmt::Display for NoRoom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&for_operator(&self.marked()))
    }
}

impl std::error::Error for NoRoom {}

/// The settings, checked, with the limits not yet approved. All times are time
/// past the meridian, as the hour angle `H` counts it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Proposal {
    h_min: Duration,
    h_max: Duration,
    h_end: Duration,
    lead: Duration,
    hold: Duration,
}

impl Proposal {
    /// `h_max`, `h_end` and `lead` have no default: `None` refuses. `hold` is
    /// how long both axes have to stay stopped after tracking is turned off, which has
    /// to be longer than the longest guide pulse the setup allows; the
    /// state machine's status timeout is that, by its own definition.
    pub fn new(
        h_min: Duration,
        h_max: Option<Duration>,
        h_end: Option<Duration>,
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
        let h_end = h_end.ok_or(PlanRefusal::NoHEnd)?;
        if h_end >= HALF_A_DAY {
            return Err(PlanRefusal::HEndTooLate { h_end });
        }
        if h_end.checked_sub(lead).is_none_or(|starts| starts <= h_max) {
            return Err(PlanRefusal::HEndNotAfterHMax { h_end, h_max, lead });
        }
        Ok(Self {
            h_min,
            h_max,
            h_end,
            lead,
            hold,
        })
    }

    /// The first side's limit, which the operator is to approve.
    pub fn h_max(&self) -> Duration {
        self.h_max
    }

    /// The second side's limit, which the operator is to approve.
    pub fn h_end(&self) -> Duration {
        self.h_end
    }

    /// The operator's approval of `H_max` and `H_end`, which have to be the
    /// values shown. Only an operator's press may call it.
    pub fn approve(self, h_max: Duration, h_end: Duration) -> Result<Plan, ApprovalRefusal> {
        if h_max != self.h_max {
            return Err(ApprovalRefusal::Different {
                shown: self.h_max,
                approved: h_max,
            });
        }
        if h_end != self.h_end {
            return Err(ApprovalRefusal::DifferentHEnd {
                shown: self.h_end,
                approved: h_end,
            });
        }
        Ok(Plan(self))
    }
}

/// The approved settings. A sequence starts only with one, and the cutoff
/// runs only from one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan(Proposal);

fn hours(time: Duration) -> f64 {
    time.as_secs_f64() / 3600.0
}

/// Whole minutes as the operator reads them.
fn said_minutes(minutes: u64) -> String {
    format!("{} h {:02} min", minutes / 60, minutes % 60)
}

/// An hour angle to the nearest minute, with a sign before the meridian.
fn said_hour_angle(h: HourAngle) -> String {
    let hours = h.hours().get();
    let minutes = (hours.abs() * 60.0).round() as u64;
    let sign = if hours < 0.0 && minutes > 0 { "-" } else { "" };
    format!("{sign}{}", said_minutes(minutes))
}

impl Plan {
    pub fn h_min(&self) -> Duration {
        self.0.h_min
    }

    pub fn h_max(&self) -> Duration {
        self.0.h_max
    }

    pub fn h_end(&self) -> Duration {
        self.0.h_end
    }

    pub fn lead(&self) -> Duration {
        self.0.lead
    }

    /// The limit of the side: `H_max` on the first, `H_end` on the second.
    fn limit(&self, side: PierSide) -> Duration {
        match side {
            PierSide::West => self.0.h_max,
            PierSide::East => self.0.h_end,
        }
    }

    /// The side's limit in hours of hour angle.
    fn limit_hours(&self, side: PierSide) -> f64 {
        hours(self.limit(side))
    }

    /// The side's limit less `L`, in hours of hour angle.
    fn starts_hours(&self, side: PierSide) -> f64 {
        hours(self.limit(side) - self.0.lead)
    }

    fn time_before(&self, side: PierSide, h: HourAngle) -> Option<Duration> {
        let hours = self.starts_hours(side) - h.hours().get();
        (hours > 0.0).then(|| Duration::from_secs_f64(hours * SECONDS_PER_HOUR_ANGLE_HOUR))
    }

    /// The clock time until `H` reaches `H_max − L`, or `None` when it has.
    pub fn time_before_cutoff(&self, h: HourAngle) -> Option<Duration> {
        self.time_before(PierSide::West, h)
    }

    /// The clock time until `H` reaches `H_end − L`, or `None` when it has.
    pub fn time_before_second_side_cutoff(&self, h: HourAngle) -> Option<Duration> {
        self.time_before(PierSide::East, h)
    }

    /// Whether an exposure of `exposure` may start on the first side with the
    /// mount at `h`: only if it and `margin` fit before the cutoff begins.
    /// `margin` covers the exposure's start latency and clock and poll error.
    pub fn fits(
        &self,
        h: HourAngle,
        exposure: Duration,
        margin: Duration,
    ) -> Result<Duration, NoRoom> {
        self.fits_on(PierSide::West, h, exposure, margin)
    }

    /// [`Plan::fits`] against the limit of `side`.
    pub(crate) fn fits_on(
        &self,
        side: PierSide,
        h: HourAngle,
        exposure: Duration,
        margin: Duration,
    ) -> Result<Duration, NoRoom> {
        let left = self.time_before(side, h).ok_or(NoRoom::None)?;
        let needed = exposure + margin;
        if needed <= left {
            Ok(left)
        } else {
            Err(NoRoom::Short { left, needed })
        }
    }
}

/// Whether a cutoff that has begun has seen tracking off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackingOff {
    /// The cutoff's steps are still being taken.
    Pending,
    /// Tracking reads off and both axes stayed stopped.
    Confirmed,
    /// The cutoff ended without that: the mount may still be moving.
    NotConfirmed,
}

/// What a cutoff that has begun has done, for whoever has to say it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CutReport {
    /// The side whose limit was reached.
    pub side: PierSide,
    /// Counts the cutoffs of the gate that have begun, from 1.
    pub number: u64,
    pub tracking_off: TrackingOff,
    /// PHD2 did not confirm that it stopped.
    pub guider_unconfirmed: bool,
    /// A command was sent with no synced record of it.
    pub unrecorded: bool,
    /// A cutoff taken over from an earlier claim (ADR 0052) has not been stood
    /// down since. It stays set when this gate's own cutoff acts on top of it.
    /// It changes nothing the gate allows or refuses.
    pub inherited: bool,
}

impl fmt::Display for CutReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let side = match self.side {
            PierSide::West => "first",
            PierSide::East => "second",
        };
        write!(
            f,
            "the tracking limit on the {side} side of the pier was reached: "
        )?;
        f.write_str(match self.tracking_off {
            TrackingOff::Pending => "tracking is not confirmed off yet",
            TrackingOff::Confirmed => "tracking was confirmed off",
            TrackingOff::NotConfirmed => "tracking was not confirmed off, so check the mount",
        })?;
        if self.guider_unconfirmed {
            f.write_str("; PHD2 did not confirm that it stopped")?;
        }
        if self.unrecorded {
            f.write_str("; a command of the cutoff could not be recorded")?;
        }
        Ok(())
    }
}

/// Why Postvorta will not stop tracking.
#[derive(Clone, Debug, PartialEq)]
pub enum Unlimited {
    /// The mount's state is unknown, and an unknown mount is sent nothing.
    MountUnknown(Cause),
    /// It is tracking on the second side with no approved `H_end` and `L`.
    NoSettings,
}

/// What the operator sees about the second side of the pier (ADR 0037). It is
/// the state now, not an event: it holds for as long as its condition does.
#[derive(Clone, Debug, PartialEq)]
pub enum SecondSide {
    /// Nothing is tracking on the second side.
    NotThere,
    /// Tracking on the second side, with the limit watched.
    Watched {
        hour_angle: HourAngle,
        h_end: Duration,
        /// Before the cutoff begins. `None`: it is due or has begun.
        left: Option<Duration>,
    },
    /// The persistent alert: the operator has to check the mount.
    Unlimited(Unlimited),
    /// The limit was reached and the mount is stopped.
    CutOff(CutReport),
}

impl fmt::Display for SecondSide {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotThere => f.write_str("not tracking on the second side of the pier"),
            Self::Watched {
                hour_angle,
                h_end,
                left,
            } => {
                write!(
                    f,
                    "on the second side at hour angle {}, with the limit at {}: ",
                    said_hour_angle(*hour_angle),
                    said_minutes(h_end.as_secs() / 60)
                )?;
                match left {
                    Some(left) if left.as_secs() < 60 => {
                        f.write_str("the cutoff begins in less than 1 min")
                    }
                    Some(left) => write!(
                        f,
                        "the cutoff begins in {}",
                        said_minutes(left.as_secs() / 60)
                    ),
                    None => f.write_str("the cutoff is due"),
                }
            }
            Self::Unlimited(why) => {
                f.write_str("Postvorta will not stop tracking, so check the mount: ")?;
                match why {
                    Unlimited::MountUnknown(cause) => {
                        write!(f, "its state is unknown: {cause}")
                    }
                    Unlimited::NoSettings => f.write_str(
                        "it tracks on the second side of the pier and there is no approved H_end \
                         and cutoff lead",
                    ),
                }
            }
            Self::CutOff(report) => report.fmt(f),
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
    MountUnknown { cause: Cause, past_limit: bool },
    /// PHD2's capture did not stop, or had not by the limit.
    GuiderNotStopped(String),
    /// A guide pulse was still being timed, or not readable, at the limit.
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
            Self::MountUnknown { cause, past_limit } => write!(
                f,
                "the tracking cutoff {} and the mount's state is unknown, so nothing is sent: \
                 {cause}",
                if *past_limit {
                    "is due"
                } else {
                    "is about to begin"
                }
            ),
            Self::GuiderNotStopped(why) => {
                write!(f, "PHD2 did not stop in time for the cutoff: {why}")
            }
            Self::PulsesNotFinished => f.write_str(
                "a guide pulse was still being timed or not readable at the limit; tracking off \
                 was sent anyway",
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
/// fails, or has not ended in [`JOURNAL_WAIT`], or the limit has come.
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
    async fn ready(&mut self, now: Instant, past_limit: bool) -> Option<Sync> {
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
        } else if past_limit {
            // Sent now, since the limit is not to be passed; the sync is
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
    /// It had not ended yet, and the limit did not allow a wait.
    Unsettled,
}

enum Stage<'g> {
    /// Before `H_max − L`.
    Waiting,
    /// Stopping PHD2's capture.
    Guider {
        intent: Option<Intended<'g>>,
        sending: Option<(StepId, Boxed<'g, Option<Outcome>>)>,
        /// After a stop that was refused, with nothing sent (PHD2 is away):
        /// the earliest time to try again, and what the refusal said. It is
        /// tried again only once PHD2's state is read again (ADR 0081).
        again: Option<(Instant, String)>,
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
/// mount may be on; of more than one, the one furthest past the meridian
/// counts. With no target since the operator last confirmed the mount, it goes
/// by the position a tracking mount reports (ADR 0044). A known mount that
/// reports the second side is limited by `H_end` while it tracks, and any
/// other by `H_max` (ADR 0037). While the mount is unknown it does not begin.
/// Once it has begun it keeps the targets and the limit it began with. After
/// it has ended, a new confirmation by the operator makes it watch again, from
/// what then counts.
///
/// [`Cutoff::tick`] takes it a step further;
/// call it at least as often as the mount reports, and at least once a second.
/// Dropping it does not stop anything that was sent, and once it has begun
/// the gate sends no go-to, tracking on, guide or dither until the operator
/// stands it down ([`MotionGate::stand_down`], ADR 0048).
pub struct Cutoff<'g, M, J, S, C, G> {
    gate: &'g MotionGate<M, J, S, C, G>,
    plan: Plan,
    /// The target to go by until a go-to of the gate has ended.
    given: Option<OfDate>,
    /// The gate's lapses when `given` was given.
    given_at: u64,
    targets: Vec<Timed>,
    /// Whose limit the `targets` are timed against.
    side: PierSide,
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
        self.set_plan(plan);
        Cutoff {
            gate: self,
            plan,
            given: given.into(),
            given_at: self.lapses(),
            targets: Vec::new(),
            side: PierSide::West,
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
    /// that the next is said again; all go when a cutoff that has ended
    /// watches again.
    pub fn alerts(&self) -> &[Alert] {
        &self.raised
    }

    /// Whether the axes were confirmed stopped, and the run is watching.
    pub fn cut_off(&self) -> bool {
        matches!(self.stage, Stage::Done)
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
        let limited = self.gate.limited(self.given, self.given_at);
        if self.confirmations != limited.confirmations {
            self.confirmations = limited.confirmations;
            self.raised
                .retain(|alert| !matches!(alert, Alert::MountUnknown { .. }));
        }
        self.side = limited.side;
        let mut before = std::mem::take(&mut self.targets);
        self.targets = limited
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

    /// A cutoff that has ended watches again once the operator has confirmed
    /// the mount: the limit is checked right after a confirmation (ADR 0037).
    /// The gate goes on refusing unless the confirmation stood the cutoff down
    /// (ADR 0048).
    fn watch_again(&mut self) {
        if matches!(self.stage, Stage::Done | Stage::Ended)
            && self.gate.confirmations() != self.confirmations
        {
            self.stage = Stage::Waiting;
            self.raised.clear();
        }
    }

    /// Tells the gate how the cutoff stands, once it has begun.
    fn tell(&self) {
        let tracking_off = match self.stage {
            Stage::Waiting => return,
            Stage::Done => TrackingOff::Confirmed,
            Stage::Ended => TrackingOff::NotConfirmed,
            Stage::Guider { .. }
            | Stage::Drain
            | Stage::TrackingOff { .. }
            | Stage::Confirm { .. } => TrackingOff::Pending,
        };
        let guider_unconfirmed = self
            .raised
            .iter()
            .any(|alert| matches!(alert, Alert::GuiderNotStopped(_)));
        let unrecorded = self
            .raised
            .iter()
            .any(|alert| matches!(alert, Alert::Unrecorded(_)));
        self.gate
            .cutoff_stands(tracking_off, guider_unconfirmed, unrecorded);
    }

    /// Takes the cutoff as far as it can go now. It sends nothing while the
    /// mount's state is unknown, and sends tracking off by the limit whatever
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
        self.watch_again();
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
        let begun = h >= self.plan.starts_hours(self.side);
        let past = h >= self.plan.limit_hours(self.side);
        let report = &report;
        let had_ended = matches!(self.stage, Stage::Done | Stage::Ended);
        // One tick takes at most one step in each stage, so that a stage that
        // waits does not hold up the next one that does not.
        for _ in 0..8 {
            let state = self.gate.state();
            let before = std::mem::discriminant(&self.stage);
            // An unknown mount is said once the window is due, and again at
            // the limit, whatever the guider or the pulses are doing.
            if let State::Unknown(cause) = &state
                && match self.stage {
                    Stage::Waiting => begun,
                    Stage::Guider { .. } | Stage::Drain | Stage::TrackingOff { .. } => true,
                    Stage::Confirm { .. } | Stage::Done | Stage::Ended => false,
                }
            {
                let alert = Alert::MountUnknown {
                    cause: cause.clone(),
                    past_limit: past,
                };
                self.raise(alert, &mut new);
            }
            match &mut self.stage {
                Stage::Waiting => {
                    if begun && self.gate.cutoff_begins(self.confirmations, self.side) {
                        self.stage = Stage::Guider {
                            intent: None,
                            sending: None,
                            again: None,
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
        // A confirmation from before the cutoff ended is not a new one.
        if !had_ended && matches!(self.stage, Stage::Done | Stage::Ended) {
            self.confirmations = self.gate.confirmations();
        }
        self.tell();
        new
    }

    /// Stops PHD2's capture. It is skipped without a guider and when PHD2
    /// already reads `Stopped`. A stop that is refused, nothing having been
    /// sent because PHD2 is not connected, waits while the window lasts
    /// without sending anything, and is sent again only once PHD2's state is
    /// read again, which the background reconnect brings about (ADR 0081). The cutoff makes no connection
    /// of its own. By the limit it is given up on, with an alert.
    async fn guider(&mut self, state: &State, past: bool, now: Instant, new: &mut Vec<Alert>) {
        let gate = self.gate;
        let Stage::Guider {
            intent,
            sending,
            again,
        } = &mut self.stage
        else {
            return;
        };
        // Skipped only while nothing was submitted: a stop that was submitted
        // is carried to its end, so that its step gets an outcome.
        let unstarted = sending.is_none() && intent.is_none();
        if unstarted && (!gate.guider_present() || gate.guider_stopped() == Some(true)) {
            self.stage = Stage::Drain;
            return;
        }
        if let Some((at, why)) = again.as_ref() {
            if past {
                let why = why.clone();
                self.raise(Alert::GuiderNotStopped(why), new);
                self.stage = Stage::Drain;
                return;
            }
            // Nothing is sent, or journaled, while the connection is not back.
            if now < *at || !gate.guider_reads_state() {
                return;
            }
            *again = None;
        }
        if sending.is_none() {
            if let State::Unknown(cause) = state {
                let alert = Alert::MountUnknown {
                    cause: cause.clone(),
                    past_limit: past,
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
        let Stage::Guider { sending, again, .. } = &mut self.stage else {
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
                // Refused: nothing was sent, so PHD2 is away, or the stop was
                // withdrawn. Sending it again cannot do harm, and the limit
                // ends the wait.
                if let Outcome::Refused(why) = &outcome
                    && !past
                {
                    *sending = None;
                    *again = Some((now + GUIDER_AGAIN, why.clone()));
                    return;
                }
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
                    &Outcome::Unknown("not finished by the limit; given up on".to_string()),
                );
                self.raise(
                    Alert::GuiderNotStopped("it had not finished by the limit".to_string()),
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
                        past_limit: past,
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
