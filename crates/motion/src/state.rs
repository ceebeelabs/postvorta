//! The known and unknown states of the mount (ADR 0010; docs/02-mount.md,
//! section 5).

use std::fmt;
use std::time::{Duration, Instant};

use postvorta_model::{
    Degrees, Hours, IdleOrOk, Link, Motor, MountReport, OfDate, Outcome, PierSide, Reading,
    Tracking,
};

use crate::cause::Miss;
use crate::pose::{Pose, between};
use crate::{Cause, Change, Ending, Item};

/// Monotonic time.
pub trait Clock: Send {
    fn now(&self) -> Instant;
}

/// Limits no document or measurement has set, so there is no default.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// How long the sidereal time may stay the same before the status counts
    /// as stopped. The driver reads nothing while it times a guide pulse, so
    /// this has to be longer than the longest pulse.
    pub status_timeout: Duration,
    /// The largest change of position between two reports that is not a jump.
    pub position_jump: Degrees,
    /// How far from the target of a go-to the reported position may be where
    /// the go-to is taken to have arrived. It covers the driver's pointing
    /// and sync corrections.
    pub arrival: Degrees,
    /// How long before a target reaches the meridian a go-to to it, from the
    /// west side of the pier, is refused. The go-to would flip once the
    /// driver's hour angle is past zero, and its sync corrections and the
    /// pointing error can bring that forward (docs/02-mount.md, "The step").
    pub meridian_margin: Hours,
}

/// A command that changes what the mount does. The alpha has no sync, park or
/// unpark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motion {
    /// A go-to that is to end tracking on this side of the pier.
    Goto {
        side: PierSide,
    },
    /// The meridian flip, which is to end tracking on the east side.
    Flip,
    TrackingOn,
    TrackingOff,
    Stop,
}

/// The motion phase of a known mount.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Tracking off, both axes stopped, no command in progress.
    Stopped,
    /// Tracking on, no command in progress.
    Tracking,
    /// A go-to or flip the core sent, until its expected end.
    Goto,
    /// Tracking on that the core sent, until confirmed.
    StartingTracking,
    /// Tracking off or Stop that the core sent, until confirmed.
    Stopping,
}

/// In the words the operator is shown.
impl fmt::Display for Phase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Stopped => "stopped",
            Self::Tracking => "tracking",
            // A go-to or a flip: both are the mount moving to a target.
            Self::Goto => "slewing",
            Self::StartingTracking => "starting tracking",
            Self::Stopping => "stopping",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Unknown(Cause),
    Known(Phase),
}

/// A command the state machine has been told of, to report its outcome with.
#[derive(Debug)]
#[must_use]
pub struct Sent {
    motion: Motion,
    deadline: Instant,
}

/// Why no command may be sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    Unknown(Cause),
    InProgress(Phase),
}

/// The question to the operator whether the mount is as reported. It is
/// answered at most once.
#[derive(Debug)]
#[must_use]
pub struct Prompt {
    revision: u64,
}

/// Why the operator cannot confirm.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotConfirmable {
    AlreadyKnown,
    NoReport,
    /// The reports are incomplete or inconsistent.
    Reports(Cause),
    /// A full status poll has not been seen yet.
    AwaitingPoll,
    /// What the mount reports changed after the question was asked.
    Changed,
    /// The driver holds sync data and the operator did not acknowledge it.
    SyncDataNotAcknowledged,
}

impl fmt::Display for NotConfirmable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyKnown => f.write_str("the mount's state is already known"),
            Self::NoReport => f.write_str("the mount has not reported what is needed"),
            Self::Reports(cause) => cause.fmt(f),
            Self::AwaitingPoll => f.write_str("a full status update has not been seen yet"),
            Self::Changed => {
                f.write_str("what the mount reports changed after the question was asked")
            }
            Self::SyncDataNotAcknowledged => {
                f.write_str("the driver's sync data was not acknowledged")
            }
        }
    }
}

#[derive(Debug)]
enum Inner {
    Unknown(Cause),
    Stopped,
    Tracking,
    Goto {
        motion: Motion,
        side: PierSide,
        /// Where the go-to is to arrive; `None` for a flip, which centers
        /// afterward.
        target: Option<OfDate>,
        slewed: bool,
        deadline: Instant,
    },
    StartingTracking {
        deadline: Instant,
    },
    Stopping {
        motion: Motion,
        deadline: Instant,
    },
}

/// The sidereal time as last seen, which shows that the driver still polls.
#[derive(Debug)]
struct Heartbeat {
    hours: f64,
    changed_at: Instant,
    changes: u32,
}

/// Changes of the sidereal time after which a whole poll has passed: the first
/// may end a poll that was already under way.
const FULL_POLL: u32 = 2;

/// Whether the mount's state is known. It is unknown when made, and only
/// [`MountState::confirm`] makes it known; nothing of it is kept on disk.
#[derive(Debug)]
pub struct MountState<C> {
    clock: C,
    limits: Limits,
    inner: Inner,
    /// The latest report, or why it is not complete.
    last: Option<Result<Pose, Cause>>,
    heartbeat: Option<Heartbeat>,
    /// The adapter's count of connection losses at the last report.
    losses: Option<u64>,
    /// Counts what withdraws a prompt.
    revision: u64,
    /// The deadlines of commands whose end is not settled by an answer. They
    /// count even once the state no longer waits for the command.
    unanswered: Vec<Instant>,
}

impl<C: Clock> MountState<C> {
    pub fn new(clock: C, limits: Limits) -> Self {
        Self {
            clock,
            limits,
            inner: Inner::Unknown(Cause::Started),
            last: None,
            heartbeat: None,
            losses: None,
            revision: 0,
            unanswered: Vec::new(),
        }
    }

    /// The clock's time now.
    pub fn now(&self) -> Instant {
        self.clock.now()
    }

    /// The state now, with deadlines that have passed taken into account.
    pub fn state(&mut self) -> State {
        self.check_time();
        match &self.inner {
            Inner::Unknown(cause) => State::Unknown(cause.clone()),
            Inner::Stopped => State::Known(Phase::Stopped),
            Inner::Tracking => State::Known(Phase::Tracking),
            Inner::Goto { .. } => State::Known(Phase::Goto),
            Inner::StartingTracking { .. } => State::Known(Phase::StartingTracking),
            Inner::Stopping { .. } => State::Known(Phase::Stopping),
        }
    }

    /// The connection to the server or the device was lost. Call it for every
    /// loss, also one that is over before the next report.
    pub fn connection_lost(&mut self) {
        self.heartbeat = None;
        self.last = None;
        self.unknown(Cause::ConnectionLost);
    }

    /// Takes in a report. Every change the mount reports has to be passed in.
    pub fn observe(&mut self, report: &MountReport) {
        self.check_time();
        // A loss that is over before this report leaves the connection
        // reading as it did, but the count has grown.
        let lost = self
            .losses
            .is_some_and(|seen| report.connection_losses != seen);
        self.losses = Some(report.connection_losses);
        if lost {
            self.connection_lost();
        }
        let link = match &report.connection {
            Reading::Unknown(why) => Err(Cause::Missing(Item::Connection, *why)),
            Reading::Alert(_) => Err(Cause::Alert(Item::Connection)),
            Reading::Busy(_) => Err(Cause::Busy(Item::Connection)),
            Reading::Settled(_) => match report.connection.settled() {
                Some(Link::Connected) => Ok(()),
                _ => Err(Cause::Disconnected),
            },
        };
        if let Err(cause) = link {
            self.heartbeat = None;
            self.fail(cause);
            return;
        }
        self.beat(report);
        let mut pose = match Pose::new(report) {
            Ok(pose) => pose,
            Err(cause) => return self.fail(cause),
        };
        if let Some(Ok(before)) = &self.last {
            pose.pair_time(before);
        }
        let before = self.last.replace(Ok(pose.clone())).and_then(Result::ok);
        let limit = self.limits.position_jump;
        if before
            .as_ref()
            .is_none_or(|before| pose.differs_from(before, limit))
        {
            self.revision += 1;
        }
        self.judge(&pose, before.as_ref());
    }

    /// Asks to send a command, which is then judged against the reports until
    /// its expected end or until `within` has passed. A Stop is never
    /// refused: the operator's press is its own confirmation, and it leaves an
    /// unknown mount unknown. The core itself sends nothing, a stop included,
    /// while the mount is unknown.
    pub fn begin(&mut self, motion: Motion, within: Duration) -> Result<Sent, Refused> {
        self.check_time();
        let deadline = self.clock.now() + within;
        if motion == Motion::Stop {
            self.await_full_poll();
            self.stop(deadline);
            self.unanswered.push(deadline);
            return Ok(Sent { motion, deadline });
        }
        match &self.inner {
            Inner::Unknown(cause) => return Err(Refused::Unknown(cause.clone())),
            Inner::Stopped | Inner::Tracking => {}
            Inner::Goto { .. } => return Err(Refused::InProgress(Phase::Goto)),
            Inner::StartingTracking { .. } => {
                return Err(Refused::InProgress(Phase::StartingTracking));
            }
            Inner::Stopping { .. } => return Err(Refused::InProgress(Phase::Stopping)),
        }
        let goto = |side| Inner::Goto {
            motion,
            side,
            target: None,
            slewed: false,
            deadline,
        };
        self.inner = match motion {
            Motion::Goto { side } => goto(side),
            Motion::Flip => goto(PierSide::East),
            Motion::TrackingOn => Inner::StartingTracking { deadline },
            Motion::TrackingOff | Motion::Stop => Inner::Stopping { motion, deadline },
        };
        self.await_full_poll();
        self.unanswered.push(deadline);
        Ok(Sent { motion, deadline })
    }

    /// Asks to send a go-to to `target` that is to end tracking on `side`.
    /// As [`MountState::begin`], and the go-to is not taken to have ended
    /// until the reported position is within [`Limits::arrival`] of the
    /// target: a go-to of another client that replaced this one, or that was
    /// aborted elsewhere, does not look like its arrival.
    pub fn begin_goto(
        &mut self,
        side: PierSide,
        target: OfDate,
        within: Duration,
    ) -> Result<Sent, Refused> {
        let sent = self.begin(Motion::Goto { side }, within)?;
        if let Inner::Goto { target: aimed, .. } = &mut self.inner {
            *aimed = Some(target);
        }
        Ok(sent)
    }

    /// How the command itself ended. `Done` is not the expected end: the
    /// reports show that.
    pub fn ended(&mut self, sent: Sent, outcome: &Outcome) {
        self.check_time();
        // What a stop does is read from reports after its answer.
        if sent.motion == Motion::Stop {
            self.await_full_poll();
        }
        let ending = match outcome {
            Outcome::Done => return self.answered(&sent),
            Outcome::Failed(_) | Outcome::Refused(_) => Ending::Failed,
            // The driver never answers a tracking command Ok.
            Outcome::Unknown(_)
                if matches!(sent.motion, Motion::TrackingOn | Motion::TrackingOff) =>
            {
                return;
            }
            Outcome::Unknown(_) => Ending::NoReply,
        };
        self.answered(&sent);
        self.await_full_poll();
        self.unknown(Cause::Command(sent.motion, ending));
    }

    fn answered(&mut self, sent: &Sent) {
        if let Some(at) = self.unanswered.iter().position(|d| *d == sent.deadline) {
            self.unanswered.swap_remove(at);
        }
    }

    /// The question to put to the operator, if the reports allow one.
    pub fn ask(&mut self) -> Result<Prompt, NotConfirmable> {
        self.confirmable()?;
        Ok(Prompt {
            revision: self.revision,
        })
    }

    /// The operator looked at the mount and says it is as reported.
    pub fn confirm(&mut self, prompt: Prompt) -> Result<(), NotConfirmable> {
        let tracking = self.confirmable();
        if prompt.revision != self.revision {
            return Err(NotConfirmable::Changed);
        }
        self.inner = match tracking? {
            Tracking::On => Inner::Tracking,
            Tracking::Off => Inner::Stopped,
        };
        Ok(())
    }

    fn confirmable(&mut self) -> Result<Tracking, NotConfirmable> {
        self.check_time();
        if !matches!(self.inner, Inner::Unknown(_)) {
            return Err(NotConfirmable::AlreadyKnown);
        }
        let pose = match &self.last {
            None => return Err(NotConfirmable::NoReport),
            Some(Err(cause)) => return Err(NotConfirmable::Reports(cause.clone())),
            Some(Ok(pose)) => pose,
        };
        if self
            .heartbeat
            .as_ref()
            .is_none_or(|beat| beat.changes < FULL_POLL)
        {
            return Err(NotConfirmable::AwaitingPoll);
        }
        if let Some(item) = pose.busy() {
            return Err(NotConfirmable::Reports(Cause::Busy(item)));
        }
        pose.agrees()
            .map_err(|found| NotConfirmable::Reports(Cause::Contradiction(found)))
    }

    /// Reports from before a command, its end or its deadline cannot be
    /// confirmed: a whole poll has to follow, and a question already asked is
    /// withdrawn.
    fn await_full_poll(&mut self) {
        self.revision += 1;
        if let Some(beat) = &mut self.heartbeat {
            beat.changes = 0;
        }
    }

    /// Keeps the first reason: what came after it may follow from it.
    fn unknown(&mut self, cause: Cause) {
        self.revision += 1;
        if !matches!(self.inner, Inner::Unknown(_)) {
            self.inner = Inner::Unknown(cause);
        }
    }

    /// The latest report cannot be used.
    fn fail(&mut self, cause: Cause) {
        self.last = Some(Err(cause.clone()));
        self.unknown(cause);
    }

    fn stop(&mut self, deadline: Instant) {
        let motion = Motion::Stop;
        match self.inner {
            Inner::Unknown(_) => {}
            Inner::Stopped | Inner::Tracking => {
                self.inner = Inner::Stopping { motion, deadline };
            }
            Inner::Goto { motion: cut, .. } => {
                self.unknown(Cause::Command(cut, Ending::Aborted));
            }
            Inner::StartingTracking { .. } => {
                self.unknown(Cause::Command(Motion::TrackingOn, Ending::Aborted));
            }
            Inner::Stopping {
                deadline: earlier, ..
            } => {
                self.inner = Inner::Stopping {
                    motion,
                    deadline: deadline.min(earlier),
                };
            }
        }
    }

    fn check_time(&mut self) {
        let now = self.clock.now();
        let missed = match self.inner {
            Inner::Goto {
                motion, deadline, ..
            }
            | Inner::Stopping { motion, deadline } => (now >= deadline).then_some(motion),
            Inner::StartingTracking { deadline } => (now >= deadline).then_some(Motion::TrackingOn),
            Inner::Unknown(_) | Inner::Stopped | Inner::Tracking => None,
        };
        let waiting = self.unanswered.len();
        self.unanswered.retain(|deadline| now < *deadline);
        if missed.is_some() || self.unanswered.len() < waiting {
            self.await_full_poll();
        }
        if let Some(motion) = missed {
            self.unknown(Cause::Command(motion, Ending::TimedOut));
        }
        let timeout = self.limits.status_timeout;
        if let Some(beat) = &mut self.heartbeat
            && now.saturating_duration_since(beat.changed_at) > timeout
        {
            beat.changes = 0;
            self.unknown(Cause::StatusStopped);
        }
    }

    fn beat(&mut self, report: &MountReport) {
        let Some(time) = report.sidereal_time.settled() else {
            self.heartbeat = None;
            return;
        };
        let hours = time.hours().get();
        let changed_at = self.clock.now();
        match &mut self.heartbeat {
            None => {
                self.heartbeat = Some(Heartbeat {
                    hours,
                    changed_at,
                    changes: 0,
                });
            }
            Some(beat) if beat.hours != hours => {
                *beat = Heartbeat {
                    hours,
                    changed_at,
                    changes: beat.changes.saturating_add(1),
                };
            }
            Some(_) => {}
        }
    }

    /// Judges a complete report against the motion phase.
    fn judge(&mut self, pose: &Pose, before: Option<&Pose>) {
        if matches!(self.inner, Inner::Unknown(_)) {
            return;
        }
        // No command of the core's parks, and only a go-to changes sides.
        if let Some(before) = before {
            if pose.park != before.park {
                return self.unknown(Cause::Unexplained(Change::Park));
            }
            if pose.pier_side != before.pier_side && !matches!(self.inner, Inner::Goto { .. }) {
                return self.unknown(Cause::Unexplained(Change::PierSide));
            }
        }
        let limit = self.limits.position_jump;
        let arrival = self.limits.arrival;
        match &mut self.inner {
            Inner::Unknown(_) => {}
            Inner::Stopped | Inner::Tracking => {
                let expected = match self.inner {
                    Inner::Tracking => Tracking::On,
                    _ => Tracking::Off,
                };
                let cause = if pose.position.is_none() {
                    Some(Cause::Unexplained(Change::Goto))
                } else if let Some(item) = pose.busy() {
                    Some(Cause::Busy(item))
                } else if pose.tracking != Some(expected) {
                    Some(Cause::Unexplained(Change::Tracking))
                } else if let Err(found) = pose.agrees() {
                    Some(Cause::Contradiction(found))
                } else if before.is_some_and(|before| pose.jumped_from(before, limit)) {
                    Some(Cause::Unexplained(Change::Position))
                } else {
                    None
                };
                if let Some(cause) = cause {
                    self.unknown(cause);
                }
            }
            Inner::Goto {
                side,
                target,
                slewed,
                ..
            } => {
                // A report from before the driver took the command looks like
                // an end; the position going busy comes first. Ok has to
                // follow it: the driver's Idle is a mount that stopped.
                if pose.position.is_none() {
                    *slewed = true;
                } else if pose.position_state == Some(IdleOrOk::Idle) {
                    *slewed = false;
                } else if *slewed && !pose.on_coord_set_busy && pose.agrees() == Ok(Tracking::On) {
                    // The slew is over and the mount tracks: it is where it
                    // was to be, or the go-to is lost. Nothing is retried.
                    if pose.pier_side != *side {
                        self.unknown(Cause::WrongArrival(Miss::Side));
                    } else if target.is_some_and(|target| !arrived(pose, target, arrival)) {
                        self.unknown(Cause::WrongArrival(Miss::Position));
                    } else {
                        self.inner = Inner::Tracking;
                    }
                }
            }
            Inner::StartingTracking { .. } => {
                if let Some(cause) = unexplained_while_tracking_changes(pose, before, limit) {
                    self.unknown(cause);
                } else if pose.agrees() == Ok(Tracking::On) {
                    self.inner = Inner::Tracking;
                }
            }
            Inner::Stopping { .. } => {
                if let Some(cause) = unexplained_while_tracking_changes(pose, before, limit) {
                    self.unknown(cause);
                } else if pose.tracking == Some(Tracking::Off)
                    && pose.ra == Motor::Stopped
                    && pose.dec == Motor::Stopped
                {
                    self.inner = Inner::Stopped;
                }
            }
        }
    }
}

/// A tracking command explains a busy tracking switch and nothing else busy,
/// and no motion but the RA axis starting or stopping to follow the sky.
fn unexplained_while_tracking_changes(
    pose: &Pose,
    before: Option<&Pose>,
    limit: Degrees,
) -> Option<Cause> {
    if pose.position.is_none() {
        Some(Cause::Unexplained(Change::Goto))
    } else if pose.on_coord_set_busy {
        Some(Cause::Busy(Item::OnCoordSet))
    } else {
        before
            .is_some_and(|before| pose.jumped_while_tracking_changes(before, limit))
            .then_some(Cause::Unexplained(Change::Position))
    }
}

/// Whether the reported position is within `within` of `target`.
fn arrived(pose: &Pose, target: OfDate, within: Degrees) -> bool {
    pose.position
        .is_some_and(|position| between(position, target) <= within.get())
}
