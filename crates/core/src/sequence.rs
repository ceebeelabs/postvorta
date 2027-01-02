//! The linear sequence: the blocks of a [`Plan`] in order, one frame at a
//! time, through [`Capture`].
//!
//! The sequence pauses, and every pause says why ([`Pause`]) and is written
//! to the journal, as is the operator's word on the cover. It pauses when
//! a block of darks or bias needs the operator's word that the telescope or
//! camera is covered, when the camera has not reached its temperature in the
//! time allowed, when a device appears, goes or is lost, when a frame needs
//! the operator, and when the capture path refuses or stops. It never sends
//! a warm-up: the only cooler command it sends is the operator's target.
//!
//! With [`Sequence::with_pointing`] the sequence also points the mount, guides
//! and dithers ([`crate::pointing`]), through the motion gate. Without it,
//! nothing here commands the mount.
//!
//! The operator's Stop ([`Sequence::set_stop`]) ends the run: nothing more is
//! started and the wait for the temperature ends. A command already sent is
//! waited for as usual, and an exposure under way is finished and committed
//! (ADR 0045).
//!
//! The operator may skip the lights that are not saved
//! ([`Sequence::skip_lights`], ADR 0056), so that a sequence stopped at one of
//! them reaches the darks and bias after it. A skipped frame is not taken by
//! this sequence; one made again from the journal takes it.
//!
//! A saved frame is never taken again. A frame that is lost or damaged after
//! it was saved is listed as needing attention and is taken again only when
//! the operator asks for that frame ([`Sequence::retake`]).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use postvorta_model::{
    Camera, CameraReport, CoolerState, DeviceEvent, DeviceEvents, FilterWheel, FilterWheelReport,
    FrameId, NumberRange, PierSide, Reading, SessionId, for_operator, live_only,
};
use postvorta_motion::{CutReport, NoRoom, SyncData};
use postvorta_store::journal::{CoverWord, Entry, Journal};
use postvorta_store::reconcile::{Cover, Report, Status};

use crate::capture::{Aside, Capture, CaptureError, Shot, Subject};
use crate::plan::{Block, Cooling, Plan, PlanError};
use crate::pointing::{LightTarget, Pointing, Unpointed, Watched};
use crate::stop::StopSignal;

/// What the sequence waits with. The binary supplies the real one.
pub trait Timer: Send + Sync {
    fn now(&self) -> Instant;
    fn sleep(&self, duration: Duration) -> impl Future<Output = ()> + Send;
}

/// How often the temperature is looked at while the camera cools. A policy
/// choice, not a measurement.
pub const DEFAULT_POLL: Duration = Duration::from_secs(1);

/// Where a sequence stands, for what shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Progress {
    pub frames: Vec<(FrameId, FrameState)>,
    /// The frame whose capture has begun and has not ended.
    pub current: Option<FrameId>,
}

/// Where a bias frame's exposure time comes from. The base driver takes a
/// bias at the camera's shortest time whatever is asked, and the delivered
/// header must agree with the time the core expects.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BiasTime {
    /// The shortest exposure the camera reports taking.
    Reported(f64),
    /// The camera reports no shortest exposure, so the plan's value is kept
    /// and is not checked against the camera.
    Planned(f64),
}

impl BiasTime {
    pub fn seconds(self) -> f64 {
        match self {
            Self::Reported(seconds) | Self::Planned(seconds) => seconds,
        }
    }
}

impl fmt::Display for BiasTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Reported(seconds) => {
                write!(f, "{seconds} s, the shortest exposure the camera reports")
            }
            Self::Planned(seconds) => write!(
                f,
                "{seconds} s from the plan: the camera reports no shortest exposure"
            ),
        }
    }
}

/// Why the sequence is not running.
#[derive(Clone, Debug, PartialEq)]
pub enum Pause {
    /// The operator pressed Stop.
    Stopped,
    /// A block of darks or bias waits for the operator to say that the
    /// telescope or the camera is covered: [`Sequence::confirm_covered`].
    NeedsCover { block: usize, what: String },
    /// The camera did not reach the target in time. `reported` is what it
    /// last said, which may be that it said nothing usable. Resuming waits
    /// again.
    CoolingTimedOut { waited: Duration, reported: String },
    /// A light block, and the cover is on, or after a restart not known to
    /// be off (`not_known`): the operator says it is off
    /// ([`Sequence::confirm_uncovered`]).
    NeedsUncover {
        block: usize,
        what: String,
        not_known: bool,
    },
    /// Nothing was sent; asking again may work once the reason is gone.
    Refused(String),
    /// The exposure does not fit before the tracking cutoff. Nothing was
    /// sent.
    NoRoom(NoRoom),
    /// The tracking limit on the second side of the pier was reached and the
    /// cutoff began (ADR 0037). Nothing turns tracking on again.
    SecondSideLimit(CutReport),
    /// The capture path has stopped and sends nothing more in this run. A new
    /// run, after the operator has looked, may continue.
    PathStopped(String),
    /// A device appeared, went away or was lost. The operator checks the
    /// devices and the sequence's settings, then calls
    /// [`Sequence::acknowledge_device_change`].
    DevicesChanged(DeviceEvent),
    /// Every frame that can be taken is saved, but these are not, and need
    /// the operator.
    NeedsAttention(Vec<(FrameId, String)>),
    /// A new target, or one to point at again: the side it is expected on,
    /// `None` near the meridian where none can be predicted. The operator
    /// answers with [`crate::pointing::Pointed::approve_target`].
    NeedsApproval {
        target: String,
        now: PierSide,
        expected: Option<PierSide>,
        hour_angle_hours: f64,
    },
    /// The driver holds sync data, which the operator acknowledges before the
    /// sequence points anywhere (ADR 0012).
    SyncData(SyncData),
    /// Slewing and centering stopped.
    NotCentered(String),
    /// Only the meridian flip step may move to this target (ADR 0011).
    FlipNeeded(String),
    /// The meridian flip did not end as the reports had to show it: the mount
    /// is unknown, and the operator confirms it before anything is sent. The
    /// flip is not repeated (ADR 0011).
    FlipFailed(String),
    /// The mount is not known to be tracking the target.
    NotTracking(String),
    /// The guider counts as lost (ADR 0015). It stays until the operator
    /// confirms the recovery.
    GuiderLost(String),
    /// The saved calibration cannot be reused, and no `guide` was sent
    /// (ADR 0016). The operator may approve a recalibration, which moves the
    /// mount.
    RecalibrationOffered(String),
}

impl fmt::Display for Pause {
    /// What the operator is told.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&for_operator(&self.marked()))
    }
}

/// [`Pause`] with the marks of what the journal leaves out
/// ([`live_only`]).
struct Marked<'a>(&'a Pause);

impl fmt::Display for Marked<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Pause::Stopped => f.write_str("the operator pressed Stop"),
            Pause::NeedsCover { block, what } => write!(
                f,
                "block {} ({what}) needs the operator to confirm that the telescope or camera \
                 is covered",
                block + 1
            ),
            Pause::NeedsUncover {
                block,
                what,
                not_known: false,
            } => write!(
                f,
                "block {} ({what}) follows calibration frames and needs the operator to \
                 confirm that the cover is off",
                block + 1
            ),
            Pause::NeedsUncover { block, what, .. } => write!(
                f,
                "block {} ({what}): whether the telescope or camera is covered is not known, \
                 so the operator has to confirm that the cover is off",
                block + 1
            ),
            Pause::CoolingTimedOut { waited, reported } => write!(
                f,
                "the camera did not reach its target temperature within {} s: {reported}",
                waited.as_secs()
            ),
            Pause::Refused(why) => write!(f, "no exposure was started: {why}"),
            Pause::PathStopped(why) => write!(f, "capture stopped: {why}"),
            Pause::NoRoom(why) => write!(f, "no exposure was started: {why}"),
            Pause::SecondSideLimit(cut) => cut.fmt(f),
            Pause::DevicesChanged(event) => {
                write!(f, "{}; {CHECK_DEVICES}", describe(event))
            }
            Pause::NeedsApproval {
                target,
                now,
                expected,
                hour_angle_hours,
            } => {
                write!(
                    f,
                    "approve the target {target}, at hour angle {hour_angle_hours:.3} h: the \
                     mount is on the {now} side"
                )?;
                match expected {
                    Some(side) => write!(f, " and is expected on the {side} side"),
                    None => f.write_str(
                        ", and near the meridian no side can be predicted, so name the one you \
                         expect",
                    ),
                }
            }
            Pause::SyncData(sync) => {
                write!(
                    f,
                    "the driver holds {} sync points and the delta",
                    sync.points
                )?;
                for one in &sync.delta {
                    write!(f, " {}={}", live_only(&one.name), one.value)?;
                }
                f.write_str("; acknowledge them before the sequence points the mount")
            }
            Pause::NotCentered(why) => write!(f, "the target is not centered: {why}"),
            Pause::FlipNeeded(why) => write!(f, "a meridian flip is needed: {why}"),
            Pause::FlipFailed(why) => write!(f, "the meridian flip did not complete: {why}"),
            Pause::NotTracking(why) => write!(f, "the mount is not tracking the target: {why}"),
            Pause::GuiderLost(why) => write!(
                f,
                "guiding is lost: {why}. Check PHD2 and confirm before continuing"
            ),
            Pause::RecalibrationOffered(why) => write!(f, "guiding was not started: {why}"),
            Pause::NeedsAttention(frames) => {
                f.write_str("frames need the operator:")?;
                for (at, (frame, why)) in frames.iter().enumerate() {
                    let and = if at == 0 { "" } else { ";" };
                    write!(f, "{and} {frame}: {why}")?;
                }
                Ok(())
            }
        }
    }
}

const CHECK_DEVICES: &str = "check the devices, the cooling and guiding before continuing";

impl Pause {
    fn marked(&self) -> String {
        Marked(self).to_string()
    }

    /// The reason handed to the journal, which leaves out the marked parts. It
    /// is what the operator is told, without what could place the site or name
    /// a device's serial number: an hour angle or the time left before the
    /// cutoff, beside the record's time, gives the longitude, and a device's
    /// name is the driver's own text.
    fn recorded(&self) -> String {
        match self {
            Self::NeedsApproval {
                target,
                now,
                expected,
                ..
            } => {
                let expected = expected.map_or_else(String::new, |side| {
                    format!(" and is expected on the {side} side")
                });
                format!("approve the target {target}: the mount is on the {now} side{expected}")
            }
            Self::NoRoom(NoRoom::Short { .. }) => "no exposure was started: the exposure and \
                 its margin do not fit before the tracking cutoff"
                .to_owned(),
            Self::DevicesChanged(event) => {
                format!("{}; {CHECK_DEVICES}", describe_unnamed(event))
            }
            _ => self.marked(),
        }
    }
}

/// How the run ended.
#[derive(Clone, Debug, PartialEq)]
pub enum Ended {
    /// Every planned frame is saved, but for the lights the operator skipped.
    Finished,
    Paused(Pause),
}

/// Where one planned frame stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FrameState {
    Saved,
    /// Saved, but not plainly usable: the operator judges it. It is not taken
    /// again.
    SavedNeedsAttention(String),
    /// No saved frame. `attempts` were made, and `last` says how the latest
    /// one ended; resuming takes it again as a new attempt.
    NotTaken {
        attempts: u32,
        last: Option<String>,
    },
    /// Not retaken unless the operator asks.
    NeedsAttention(String),
    /// A light with no saved frame that the operator skipped. `attempts` and
    /// `last` are as for [`FrameState::NotTaken`].
    Skipped {
        attempts: u32,
        last: Option<String>,
    },
}

/// What is said of a frame that was being exposed when Stop was sent.
pub const STOPPED_DURING: &str = "Saved, but the operator's Stop was sent to the mount and PHD2 \
     while it was exposed, so it may be unguided or trailed: look at it before using it.";

/// What each planned frame shows after a restart, from what reconcile found.
/// It reads no device, and it works while the session is stopped for a
/// finding too.
pub fn frame_states(
    planned: impl IntoIterator<Item = FrameId>,
    report: &Report,
) -> Vec<(FrameId, FrameState)> {
    let mut saved = BTreeSet::new();
    let mut stopped = BTreeSet::new();
    let mut attention: BTreeMap<FrameId, String> = BTreeMap::new();
    let mut accepted: BTreeMap<FrameId, String> = BTreeMap::new();
    let mut last: BTreeMap<FrameId, (u32, String)> = BTreeMap::new();
    for one in &report.frames {
        match &one.status {
            Status::Saved { .. } => {
                saved.insert(one.frame);
                if report.stopped_during.contains(&(one.frame, one.attempt)) {
                    stopped.insert(one.frame);
                }
            }
            Status::Waiting { .. } => {
                attention.insert(one.frame, one.status.to_string());
            }
            _ => {}
        }
        if last
            .get(&one.frame)
            .is_none_or(|(number, _)| one.attempt >= *number)
        {
            last.insert(one.frame, (one.attempt, one.status.to_string()));
        }
    }
    for problem in &report.problems {
        if let Some((frame, ..)) = problem.answer() {
            attention.insert(frame, problem.to_string());
        }
    }
    for done in &report.accepted {
        if let Some((frame, ..)) = done.problem.answer() {
            accepted.insert(
                frame,
                // `done` ends its own sentence.
                format!("{done} It is not taken again unless the operator asks for it"),
            );
        }
    }
    planned
        .into_iter()
        .map(|frame| {
            let state = if let Some(why) = attention.remove(&frame) {
                FrameState::NeedsAttention(why)
            } else if stopped.contains(&frame) {
                FrameState::SavedNeedsAttention(STOPPED_DURING.to_owned())
            } else if saved.contains(&frame) {
                FrameState::Saved
            } else if let Some(why) = accepted.remove(&frame) {
                FrameState::NeedsAttention(why)
            } else {
                let found = last.remove(&frame);
                FrameState::NotTaken {
                    attempts: found.as_ref().map_or(0, |(number, _)| *number),
                    last: found.map(|(_, said)| said),
                }
            };
            (frame, state)
        })
        .collect()
}

/// Why a sequence cannot be started or resumed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartError(pub String);

impl fmt::Display for StartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for StartError {}

impl From<PlanError> for StartError {
    fn from(error: PlanError) -> Self {
        Self(error.to_string())
    }
}

/// The blocks of a plan, taken in order.
pub struct Sequence<
    C: Camera + 'static,
    W: FilterWheel + 'static,
    A: Aside,
    T: Timer,
    P: Pointing<C> = Unpointed,
> {
    pointing: P,
    capture: Capture<C, W, A>,
    plan: Plan,
    shots: Vec<(usize, Shot)>,
    timer: T,
    poll: Duration,
    /// The deadline of the cooler command and of the wait for the
    /// temperature, from the configuration.
    cooling_wait: Duration,
    covered: BTreeSet<usize>,
    /// What is settled about the cover. A light is taken only when it is
    /// off.
    cover: Cover,
    /// Frames the operator must ask for: the reason, until they do.
    attention: BTreeMap<FrameId, String>,
    /// The lights the operator skipped. Not carried across a restart.
    skipped: BTreeSet<FrameId>,
    /// The cooler's target was sent in this run.
    cooler_sent: bool,
    /// A device change nobody has acknowledged.
    changed: Option<DeviceEvent>,
    /// Each frame's latest attempt before this run, and how reconcile said
    /// it ended.
    earlier: BTreeMap<FrameId, (u32, String)>,
    stop: StopSignal,
    /// The saved frames that were exposed while Stop was sent (ADR 0045).
    stopped_during: BTreeSet<FrameId>,
    /// The side recorded with each target's latest light before this run, by
    /// the target's name, where it has one (ADR 0057).
    recorded_sides: BTreeMap<String, PierSide>,
    /// A bias taken at the plan's time has been said so to the operator.
    bias_told: bool,
    /// What the operator is to be told and has not been.
    notices: Vec<String>,
    /// Told where the sequence stands.
    observer: Option<Box<dyn Fn(Progress) + Send + Sync>>,
}

impl<C: Camera + 'static, W: FilterWheel + 'static, A: Aside, T: Timer> Sequence<C, W, A, T> {
    /// The same sequence, which also points, guides and dithers. Every light
    /// block needs a position, unless there is no pointing after all (`None`).
    /// Nothing is sent.
    pub fn with_pointing<P: Pointing<C>>(
        self,
        pointing: P,
    ) -> Result<Sequence<C, W, A, T, P>, StartError> {
        if pointing.needs_positions()
            && let Some(index) = self
                .plan
                .blocks
                .iter()
                .position(|block| matches!(block, Block::Light { position: None, .. }))
        {
            return Err(StartError(format!(
                "block {} gives its target no position, so it cannot be pointed at",
                index + 1
            )));
        }
        Ok(Sequence {
            pointing,
            capture: self.capture,
            plan: self.plan,
            shots: self.shots,
            timer: self.timer,
            poll: self.poll,
            cooling_wait: self.cooling_wait,
            covered: self.covered,
            cover: self.cover,
            attention: self.attention,
            skipped: self.skipped,
            cooler_sent: self.cooler_sent,
            changed: self.changed,
            earlier: self.earlier,
            stop: self.stop,
            stopped_during: self.stopped_during,
            recorded_sides: self.recorded_sides,
            bias_told: self.bias_told,
            notices: self.notices,
            observer: self.observer,
        })
    }

    /// A new sequence. The plan is checked, with the store's check of the
    /// folder names, the filter names the wheel reports for its slots among
    /// them, and each block's gain and offset against the ranges the camera
    /// reports, before anything is sent. On a rig with no wheel
    /// ([`Capture::wheel_absent`]), a plan that names a filter is refused.
    /// `capture` must have been made with the plan's frames as its planned
    /// frames. `cooling_wait` is how long the cooler command and the wait for
    /// the temperature may take: it comes from the configuration and has no
    /// default.
    pub fn new(
        capture: Capture<C, W, A>,
        plan: Plan,
        session: SessionId,
        timer: T,
        cooling_wait: Duration,
    ) -> Result<Self, StartError> {
        plan.check()?;
        if cooling_wait.is_zero() {
            return Err(StartError(
                "the deadline of the cooling wait must be above zero".to_owned(),
            ));
        }
        if capture.wheel_absent() {
            plan.check_without_wheel()?;
        }
        let shots = plan.shots(session);
        names(
            &plan,
            (!capture.wheel_absent())
                .then(|| capture.wheel_report())
                .as_ref(),
        )?;
        within_ranges(&shots, &capture.camera_report(), |frame| {
            capture.history().is_saved(frame)
        })?;
        if capture.history().planned_count() != shots.len()
            || shots
                .iter()
                .any(|(_, shot)| !capture.history().is_planned(shot.frame))
        {
            return Err(StartError(
                "the frames the capture path plans are not the plan's".to_owned(),
            ));
        }
        Ok(Self {
            pointing: Unpointed,
            capture,
            plan,
            shots,
            timer,
            poll: DEFAULT_POLL,
            cooling_wait,
            covered: BTreeSet::new(),
            cover: Cover::Off,
            attention: BTreeMap::new(),
            skipped: BTreeSet::new(),
            cooler_sent: false,
            changed: None,
            earlier: BTreeMap::new(),
            stop: StopSignal::default(),
            stopped_during: BTreeSet::new(),
            recorded_sides: BTreeMap::new(),
            bias_told: false,
            notices: Vec::new(),
            observer: None,
        })
    }

    /// A sequence of a session that was reconciled. It refuses if reconcile
    /// stops the session, or if a step other than an exposure has an unknown
    /// outcome that the operator has not resolved: a cooler or filter command
    /// that a crash cut short needs the operator's confirmation first
    /// (ADR 0008). Nothing is sent.
    ///
    /// Only the frames that are not saved are taken, each as a new attempt.
    /// The cover is what the journal's records settle ([`Report::cover`]): a
    /// light is taken only if they say it is off. A dark or bias block asks
    /// for the cover again.
    pub fn resume(
        capture: Capture<C, W, A>,
        plan: Plan,
        session: SessionId,
        timer: T,
        cooling_wait: Duration,
        report: &Report,
    ) -> Result<Self, StartError> {
        if report.must_stop() {
            return Err(StartError(
                "reconcile found something the operator has to look at first".to_owned(),
            ));
        }
        if let Some((step, command)) = report.unknown_steps.iter().find(|(_, command)| {
            !matches!(
                command,
                postvorta_store::journal::RecordedStep::Exposure { .. }
            )
        }) {
            return Err(StartError(format!(
                "the outcome of step {step} ({command}) is unknown: the operator confirms \
                 it first"
            )));
        }
        let mut sequence = Self::new(capture, plan, session, timer, cooling_wait)?;
        // An attempt behind a finding has no report of its own, and its
        // number is not used again.
        let findings = report
            .problems
            .iter()
            .chain(report.accepted.iter().map(|done| &done.problem));
        for (frame, attempt, ..) in findings.filter_map(|problem| problem.answer()) {
            sequence.capture.note_attempt(frame, attempt);
        }
        sequence.cover = report.cover;
        // The latest light decides: one with no side leaves its target with
        // none, whatever an earlier one had.
        for &(frame, side) in &report.light_sides {
            let target = sequence
                .shots
                .iter()
                .find_map(|(_, shot)| match &shot.subject {
                    Subject::Light { target, .. } if shot.frame == frame => Some(target.clone()),
                    _ => None,
                });
            match (target, side) {
                (Some(target), Some(side)) => {
                    sequence.recorded_sides.insert(target, side);
                }
                (Some(target), None) => {
                    sequence.recorded_sides.remove(&target);
                }
                (None, _) => {}
            }
        }
        for (frame, state) in frame_states(sequence.shots.iter().map(|(_, s)| s.frame), report) {
            match state {
                FrameState::NeedsAttention(why) => {
                    sequence.attention.insert(frame, why);
                }
                FrameState::NotTaken {
                    attempts,
                    last: Some(last),
                } => {
                    sequence.earlier.insert(frame, (attempts, last));
                }
                FrameState::SavedNeedsAttention(_) => {
                    sequence.stopped_during.insert(frame);
                }
                FrameState::NotTaken { last: None, .. } | FrameState::Saved => {}
                // Reconcile knows of no skip.
                FrameState::Skipped { .. } => {}
            }
        }
        Ok(sequence)
    }
}

impl<C: Camera + 'static, W: FilterWheel + 'static, A: Aside, T: Timer, P: Pointing<C>>
    Sequence<C, W, A, T, P>
{
    /// What the operator answers the pointing's pauses through.
    pub fn pointing_mut(&mut self) -> &mut P {
        &mut self.pointing
    }

    /// The question whether the mount may be flipped now (ADR 0011). It sends
    /// nothing, and it is for a sequence that is not running: no exposure is
    /// under way.
    pub fn offer_flip(&self) -> Result<postvorta_motion::FlipPrompt, crate::pointing::NoOffer> {
        if self.lights_all_skipped() {
            return Err(crate::pointing::NoOffer::NoLights);
        }
        self.pointing.offer_flip()
    }

    /// The meridian flip the operator confirmed with `prompt`, and centering
    /// on the second side. The sequence is not resumed: call [`Sequence::run`]
    /// after it, which checks the calibration and starts guiding. A Stop
    /// during it is seen by the centering that follows; the flip's own go-to
    /// is ended by the Stop reaching the mount.
    pub async fn flip(
        &mut self,
        prompt: postvorta_motion::FlipPrompt,
        events: &mut impl DeviceEvents,
    ) -> Result<(), Pause> {
        if self.lights_all_skipped() {
            let why = crate::pointing::NoOffer::NoLights.to_string();
            return Err(Pause::Refused(why));
        }
        let mut unchanged = unchanged(events, &mut self.changed, &self.stop);
        let flipped = self
            .pointing
            .flip(self.capture.camera(), prompt, &mut unchanged, &self.timer)
            .await;
        drop(unchanged);
        self.look(events)?;
        flipped
    }

    /// How often the temperature is read while waiting.
    pub fn with_poll(mut self, poll: Duration) -> Self {
        self.poll = poll;
        self
    }

    pub fn capture(&self) -> &Capture<C, W, A> {
        &self.capture
    }

    /// The Stop that the runs from now on look at.
    pub fn set_stop(&mut self, stop: StopSignal) {
        self.capture.set_stop(stop.clone());
        self.stop = stop;
    }

    /// `observer` is told where the frames stand when a run begins, before a
    /// frame is captured and after it. A frame is shown saved only after its
    /// commit. It is called on the run itself, so it must not wait.
    pub fn observe(&mut self, observer: impl Fn(Progress) + Send + Sync + 'static) {
        self.observer = Some(Box::new(observer));
    }

    fn report(&self, current: Option<FrameId>) {
        if let Some(observer) = &self.observer {
            observer(Progress {
                frames: self.frame_states(),
                current,
            });
        }
    }

    /// Where each planned frame stands now.
    pub fn frame_states(&self) -> Vec<(FrameId, FrameState)> {
        let history = self.capture.history();
        let journal = self.capture.journal();
        self.shots
            .iter()
            .map(|(_, shot)| {
                let frame = shot.frame;
                let state = if self.stopped_during.contains(&frame) {
                    FrameState::SavedNeedsAttention(STOPPED_DURING.to_owned())
                } else if history.is_saved(frame) {
                    FrameState::Saved
                } else if let Some(why) = self.attention.get(&frame) {
                    FrameState::NeedsAttention(why.clone())
                } else if self.skipped.contains(&frame) {
                    FrameState::Skipped {
                        attempts: history.attempts(frame),
                        last: self.last(&journal, frame),
                    }
                } else {
                    FrameState::NotTaken {
                        attempts: history.attempts(frame),
                        last: self.last(&journal, frame),
                    }
                };
                (frame, state)
            })
            .collect()
    }

    /// How the latest attempt at an unsaved frame ended: what this run's
    /// records say of a newer attempt, else what reconcile said.
    fn last(&self, journal: &Journal, frame: FrameId) -> Option<String> {
        let earlier = self.earlier.get(&frame);
        journal
            .last_attempt(frame)
            .filter(|(number, _)| earlier.is_none_or(|(before, _)| number > before))
            .map(|(_, said)| said)
            .or_else(|| earlier.map(|(_, said)| said.clone()))
    }

    /// The lights the sequence would still take: those that are not saved,
    /// not skipped and not waiting for the operator.
    fn lights_left(&self) -> impl Iterator<Item = FrameId> + '_ {
        let history = self.capture.history();
        self.shots
            .iter()
            .filter(|(_, shot)| matches!(shot.subject, Subject::Light { .. }))
            .map(|(_, shot)| shot.frame)
            .filter(move |frame| {
                !history.is_saved(*frame)
                    && !self.skipped.contains(frame)
                    && !self.attention.contains_key(frame)
            })
    }

    /// How many lights [`Sequence::skip_lights`] would skip.
    pub fn lights_to_skip(&self) -> usize {
        self.lights_left().count()
    }

    /// What a run from now would do, in words, for the operator to read
    /// before pressing Resume: the question of the cover it would ask first,
    /// the cooler target it would send, and the frames it would take, with a
    /// retake named as one. `None` when no frame is left. Nothing is sent.
    ///
    /// It follows [`Sequence::run`]: a frame that is saved, skipped or waiting
    /// for the operator is left out, and the cooler target is sent once per
    /// run, before the first exposure.
    pub fn next_steps(&self) -> Option<String> {
        let history = self.capture.history();
        let left: Vec<(usize, &Shot)> = self
            .shots
            .iter()
            .filter(|(_, shot)| {
                !history.is_saved(shot.frame)
                    && !self.skipped.contains(&shot.frame)
                    && !self.attention.contains_key(&shot.frame)
            })
            .map(|(block, shot)| (*block, shot))
            .collect();
        let &(block, _) = left.first()?;
        let mut steps = Vec::new();
        let calibration = self.plan.blocks[block].needs_cover();
        if calibration && !self.covered.contains(&block) {
            steps.push(format!(
                "ask first whether the cover is on, for {}",
                self.plan.blocks[block].describe()
            ));
        } else if !calibration && self.cover != Cover::Off {
            steps.push("ask first whether the cover is off".to_owned());
        }
        if let (Some(cooling), false) = (self.plan.cooling, self.cooler_sent) {
            steps.push(format!(
                "send the cooler target of {} \u{b0}C",
                cooling.target_celsius
            ));
        }
        // Runs of frames that are retaken, and runs that are not.
        let mut groups: Vec<(bool, Vec<u32>)> = Vec::new();
        for (_, shot) in &left {
            let retake = history.attempts(shot.frame) > 0;
            match groups.last_mut() {
                Some((same, numbers)) if *same == retake => numbers.push(shot.frame.number()),
                _ => groups.push((retake, vec![shot.frame.number()])),
            }
        }
        let mut before = None;
        for (retake, numbers) in groups {
            let verb = match (before, retake) {
                (None, true) => "retake ",
                (None, false) => "take ",
                (Some(_), true) => "retake ",
                (Some(_), false) => "",
            };
            let noun = if numbers.len() == 1 {
                "frame"
            } else {
                "frames"
            };
            steps.push(format!("{verb}{noun} {}", number_list(&numbers)));
            before = Some(retake);
        }
        Some(steps.join(", then "))
    }

    /// The operator's word that the lights not yet saved are not to be taken,
    /// and which those are. Nothing is sent to a device, and no file is
    /// touched. A frame that waits for the operator is left waiting. The
    /// caller records the skip in the journal (ADR 0067).
    pub fn skip_lights(&mut self) -> Vec<FrameId> {
        let left: Vec<FrameId> = self.lights_left().collect();
        self.skipped.extend(&left);
        self.report(None);
        left
    }

    /// How many frames are skipped.
    pub fn skipped(&self) -> usize {
        self.skipped.len()
    }

    /// Every planned light is saved, which holds too for a plan with none. One
    /// that is skipped or waits for the operator is not saved.
    pub fn lights_all_saved(&self) -> bool {
        let history = self.capture.history();
        (self.shots.iter())
            .filter(|(_, shot)| matches!(shot.subject, Subject::Light { .. }))
            .all(|(_, shot)| history.is_saved(shot.frame))
    }

    /// Lights were skipped and none is left to take, so nothing in this
    /// sequence needs the mount on a target any more.
    pub fn lights_all_skipped(&self) -> bool {
        !self.skipped.is_empty() && self.lights_left().next().is_none()
    }

    /// The operator says the telescope or camera is covered for this block.
    /// One word covers the whole block. It counts once it is in the journal.
    pub async fn confirm_covered(
        &mut self,
        block: usize,
        command_id: Option<&str>,
    ) -> Result<(), String> {
        match self.plan.blocks.get(block) {
            Some(one) if one.needs_cover() => {
                // Before the wait: whatever becomes of the record, no light
                // is taken after this word.
                self.cover = Cover::On;
                self.record_cover(block, CoverWord::On, command_id).await?;
                self.covered.insert(block);
                Ok(())
            }
            Some(_) => Err(format!("block {} is not a dark or bias block", block + 1)),
            None => Err(format!("there is no block {}", block + 1)),
        }
    }

    /// The operator says the cover is off, for a light block. It is needed
    /// whenever calibration frames were confirmed or taken since the cover
    /// was last off, in any order of the blocks and for a retake, and after a
    /// restart unless the journal says it is off. It voids the confirmations
    /// of the calibration blocks: a dark block taken afterwards asks again. It
    /// counts once it is in the journal.
    pub async fn confirm_uncovered(
        &mut self,
        block: usize,
        command_id: Option<&str>,
    ) -> Result<(), String> {
        match self.plan.blocks.get(block) {
            Some(Block::Light { .. }) if self.cover != Cover::Off => {
                self.record_cover(block, CoverWord::Off, command_id).await?;
                self.cover = Cover::Off;
                self.covered.clear();
                Ok(())
            }
            Some(Block::Light { .. }) => Err("the cover is not recorded as on".to_owned()),
            Some(_) => Err(format!("block {} is not a light block", block + 1)),
            None => Err(format!("there is no block {}", block + 1)),
        }
    }

    async fn record_cover(
        &self,
        block: usize,
        cover: CoverWord,
        command_id: Option<&str>,
    ) -> Result<(), String> {
        let entry = Entry::CoverConfirmed {
            block: block as u64 + 1,
            cover,
            command_id: command_id.map(str::to_owned),
        };
        let written = self.capture.journal().append(entry);
        written.await.map_err(|error| error.to_string())
    }

    /// The operator asks for a frame again that was lost or damaged. Only a
    /// finding the operator has accepted allows it.
    pub fn retake(&mut self, frame: FrameId) -> Result<(), String> {
        match self.attention.remove(&frame) {
            Some(_) => Ok(()),
            None => Err(format!("{frame} does not wait for the operator")),
        }
    }

    /// The operator has looked at the devices after a change. The cooler's
    /// target is sent again, as a new step, before the next exposure: a
    /// restarted driver cannot be assumed to have kept it.
    pub fn acknowledge_device_change(&mut self) {
        if self.changed.take().is_some() {
            self.cooler_sent = false;
        }
    }

    /// Takes the frames that are not saved, in order, until the plan is done
    /// or something pauses it. `events` are the devices' arrivals and
    /// departures; one that arrived pauses the sequence before the next step
    /// (an exposure in progress is finished and committed first). Subscribe
    /// after the devices' role checks, so that the devices listed at the
    /// start are not taken for new ones.
    ///
    /// A pause is submitted to the journal and not waited for: one that
    /// cannot be written still pauses.
    pub async fn run(&mut self, events: &mut impl DeviceEvents) -> Ended {
        self.report(None);
        let stopped_by = match self.go(events).await {
            Ok(()) => None,
            // A device that came or went explains a mount that is no longer
            // where it was put, as a restarted driver does.
            Err(pause @ (Pause::NotTracking(_) | Pause::NotCentered(_))) => {
                Some(match self.look(events) {
                    Err(changed @ Pause::DevicesChanged(_)) => changed,
                    _ => pause,
                })
            }
            Err(pause) => Some(pause),
        };
        self.report(None);
        // A cutoff on the second side explains whatever else stopped, and one
        // that began while the last frame was taken or committed still pauses
        // the run.
        let limit = self.pointing.limit_reached(&self.timer).await;
        let Some(pause) = limit.or(stopped_by) else {
            return Ended::Finished;
        };
        // The journal writes it whether or not anyone waits, and a disk that
        // stalls must not keep the operator from hearing of the pause.
        drop(self.capture.journal().append(Entry::SequencePaused {
            reason: pause.recorded(),
        }));
        Ended::Paused(pause)
    }

    async fn go(&mut self, events: &mut impl DeviceEvents) -> Result<(), Pause> {
        for index in 0..self.shots.len() {
            self.look(events)?;
            let (block, mut shot) = self.shots[index].clone();
            let frame = shot.frame;
            if self.capture.history().is_saved(frame)
                || self.attention.contains_key(&frame)
                || self.skipped.contains(&frame)
            {
                continue;
            }
            let calibration = self.plan.blocks[block].needs_cover();
            if let Some(pause) = self.pointing.limit_reached(&self.timer).await {
                return Err(pause);
            }
            if let Some(pause) = self.pointing.lost() {
                return Err(pause);
            }
            if calibration {
                self.pointing.rest();
            }
            if calibration && !self.covered.contains(&block) {
                return Err(Pause::NeedsCover {
                    block,
                    what: self.plan.blocks[block].describe(),
                });
            }
            // Whatever the order of the blocks, and for a retake or a
            // skipped frame too: a light is taken only with the cover off.
            if !calibration && self.cover != Cover::Off {
                return Err(Pause::NeedsUncover {
                    block,
                    what: self.plan.blocks[block].describe(),
                    not_known: self.cover == Cover::NotKnown,
                });
            }
            if matches!(shot.subject, Subject::Bias) {
                let time = self.bias_time(shot.seconds);
                shot.seconds = time.seconds();
                // Said once: the operator is told the plan's time is used.
                if matches!(time, BiasTime::Planned(_)) && !self.bias_told {
                    self.bias_told = true;
                    self.notices.push(format!("bias exposure time: {time}"));
                }
            }
            let (position, dither_every) = match self.plan.blocks[block] {
                Block::Light {
                    position,
                    dither_every,
                    ..
                } => (position, dither_every),
                Block::Dark { .. } | Block::Bias { .. } => (None, 0),
            };
            if let (Subject::Light { target, .. }, Some(position)) = (&shot.subject, position) {
                let target = LightTarget {
                    name: target,
                    position,
                    imaged: self.imaged(target),
                    recorded_side: self.recorded_sides.get(target).copied(),
                };
                let mut unchanged = unchanged(events, &mut self.changed, &self.stop);
                let pointed = self
                    .pointing
                    .point(self.capture.camera(), target, &mut unchanged, &self.timer)
                    .await;
                drop(unchanged);
                // Slewing and centering took time. A device change outranks
                // whatever it stopped.
                self.look(events)?;
                pointed?;
                // What a restart may take as centered (ADR 0054). A record
                // that cannot be written is only a claim lost: after a
                // restart no flip is offered for it.
                if let Some(centered) = self.pointing.take_centered() {
                    let record = Entry::TargetCentered {
                        target: centered.target,
                        ra_hours: centered.position.ra().get(),
                        dec_degrees: centered.position.dec().get(),
                        mount_ra_hours: centered.mount.ra().get(),
                        mount_dec_degrees: centered.mount.dec().get(),
                    };
                    let _ = self.capture.journal().append(record).await;
                }
            }
            let cooling = self.plan.cooling;
            if let Some(cooling) = cooling {
                self.cool(cooling, events).await?;
            }
            let fits = if calibration {
                // No proof is kept for later: a mount that stops before the
                // send has no deadline (ADR 0046). `ready` checks again.
                self.pointing.calibration_fits(shot.seconds)?;
                None
            } else {
                let mut unchanged = unchanged(events, &mut self.changed, &self.stop);
                let settled = self.pointing.settle(&mut unchanged, &self.timer).await;
                drop(unchanged);
                self.look(events)?;
                settled?;
                // After dithering and settling, right before the exposure.
                self.pointing.fits(position, shot.seconds)?
            };
            let watched = Watched {
                frame,
                attempt: self.capture.history().attempts(frame).saturating_add(1),
            };
            // A Stop while the mount was pointed or the guider settled.
            self.look(events)?;
            self.report(Some(frame));
            let journal = self.capture.journal();
            let stop = self.stop.clone();
            let changed = &mut self.changed;
            let pointing = &self.pointing;
            let timer = &self.timer;
            let ready = |report: &CameraReport| {
                // The last look before the exposure is sent.
                if stop.pressed() {
                    return Err(Pause::Stopped.to_string());
                }
                if let Some(event) = now(events) {
                    // The step's outcome records this.
                    let why = describe_unnamed(&event);
                    *changed = Some(event);
                    return Err(why);
                }
                if let Some(cooling) = cooling {
                    settled(report, cooling)
                        .map_err(|said| format!("the camera is no longer at its target: {said}"))?;
                }
                if calibration {
                    // The budget by the mount as it is now.
                    match pointing.calibration_fits(shot.seconds) {
                        Ok(_) => Ok(()),
                        Err(Pause::NoRoom(why)) => Err(why.marked()),
                        Err(Pause::Refused(why)) => Err(why),
                        Err(pause) => Err(pause.to_string()),
                    }
                } else {
                    pointing.ready()
                }
            };
            let capture = &mut self.capture;
            capture.mark_stop(!calibration && pointing.commands_mount());
            capture.record_pier_side(if calibration {
                None
            } else {
                pointing.pier_side()
            });
            let taken = match fits {
                Some(fits) => {
                    let work = capture.take_fitting(&shot, fits, || timer.now(), ready);
                    pointing.watch(&journal, watched, timer, work).await
                }
                None if calibration => capture.take_checked(&shot, ready).await,
                None => {
                    let work = capture.take_checked(&shot, ready);
                    pointing.watch(&journal, watched, timer, work).await
                }
            };
            // Whether an exposure was sent, whatever came of it.
            let sent = self.capture.history().attempts(frame) >= watched.attempt
                && !matches!(taken, Err(CaptureError::Refused(_)));
            let followed = if calibration || !sent {
                Ok(())
            } else {
                self.pointing
                    .after(
                        &journal,
                        watched,
                        taken.is_ok(),
                        block,
                        dither_every,
                        &self.timer,
                    )
                    .await
            };
            if taken.as_ref().is_ok_and(|saved| saved.stop_during_exposure) {
                self.stopped_during.insert(frame);
            }
            self.report(None);
            match taken {
                // After a Stop, what it did to the guider and the mount is no
                // news of its own; a lost guider is still held and pauses the
                // next run.
                Ok(_) if self.stop.pressed() => {}
                Ok(_) => followed?,
                Err(CaptureError::Refused(_)) if self.stop.pressed() => return Err(Pause::Stopped),
                Err(CaptureError::Refused(why)) => {
                    return Err(match (&self.changed, self.pointing.lost()) {
                        (Some(changed), _) => Pause::DevicesChanged(changed.clone()),
                        (None, Some(lost)) => lost,
                        (None, None) => Pause::Refused(why),
                    });
                }
                Err(CaptureError::Stopped(why)) => return Err(Pause::PathStopped(why)),
            }
        }
        // A Stop during the last frame leaves nothing to stop.
        let history = self.capture.history();
        let all_done = (self.shots.iter())
            .all(|(_, shot)| history.is_saved(shot.frame) || self.skipped.contains(&shot.frame));
        if !(all_done && self.stop.pressed()) {
            self.look(events)?;
        }
        if self.attention.is_empty() {
            Ok(())
        } else {
            Err(Pause::NeedsAttention(
                self.attention
                    .iter()
                    .map(|(frame, why)| (*frame, why.clone()))
                    .collect(),
            ))
        }
    }

    /// What the operator has not yet been told, once: the caller shows it.
    pub fn take_notices(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notices)
    }

    /// The exposure time of a bias frame planned at `planned` seconds: the
    /// camera's shortest, if it reports one, and otherwise the plan's.
    pub fn bias_time(&self, planned: f64) -> BiasTime {
        match self.capture.camera_report().exposure_range {
            Some(range) if range.min.is_finite() && range.min > 0.0 => {
                BiasTime::Reported(range.min)
            }
            _ => BiasTime::Planned(planned),
        }
    }

    /// Whether an exposure of this target was attempted in this session.
    fn imaged(&self, name: &str) -> bool {
        let history = self.capture.history();
        self.shots.iter().any(|(_, shot)| {
            matches!(&shot.subject, Subject::Light { target, .. } if target == name)
                && history.attempts(shot.frame) > 0
        })
    }

    /// Pauses for a Stop, a stopped path or a device change.
    fn look(&mut self, events: &mut impl DeviceEvents) -> Result<(), Pause> {
        if let Some(event) = now(events) {
            self.changed = Some(event);
        }
        // A stopped path first: it says more than the Stop does.
        if self.stop.pressed() && self.capture.stopped().is_none() {
            return Err(Pause::Stopped);
        }
        if let Some(event) = &self.changed {
            return Err(Pause::DevicesChanged(event.clone()));
        }
        match self.capture.stopped() {
            Some(why) => Err(Pause::PathStopped(why.to_owned())),
            None => Ok(()),
        }
    }

    /// The cooler's target, once per run, and then the wait for the
    /// temperature before every exposure.
    async fn cool(
        &mut self,
        cooling: Cooling,
        events: &mut impl DeviceEvents,
    ) -> Result<(), Pause> {
        let start = self.timer.now();
        let deadline = start + self.cooling_wait;
        if !self.cooler_sent {
            if self.stop.pressed() {
                return Err(Pause::Stopped);
            }
            // The wait is the operator's: it covers the cooler command too.
            // A command that is still unanswered at the deadline is dropped,
            // which leaves the capture path stopped and the step without an
            // outcome, so it is unknown and needs the operator.
            let sent = {
                let command = self.capture.cool(cooling.target_celsius);
                let limit = self.timer.sleep(self.cooling_wait);
                first(command, limit).await
            };
            match sent {
                Some(Ok(())) => self.cooler_sent = true,
                Some(Err(CaptureError::Refused(_))) if self.stop.pressed() => {
                    return Err(Pause::Stopped);
                }
                Some(Err(CaptureError::Refused(why))) => return Err(Pause::Refused(why)),
                Some(Err(CaptureError::Stopped(why))) => return Err(Pause::PathStopped(why)),
                None => {
                    return Err(Pause::CoolingTimedOut {
                        waited: self.timer.now().saturating_duration_since(start),
                        reported: "the cooler command was not answered in time; what it did is \
                                   unknown and the capture path is stopped"
                            .to_owned(),
                    });
                }
            }
        }
        loop {
            // Events first: one that arrived while the cooler was commanded
            // pauses the sequence even if the camera reads settled.
            self.look(events)?;
            let reported = match settled(&self.capture.camera_report(), cooling) {
                Ok(()) => return Ok(()),
                Err(said) => said,
            };
            let at = self.timer.now();
            if at >= deadline {
                return Err(Pause::CoolingTimedOut {
                    waited: at.saturating_duration_since(start),
                    reported,
                });
            }
            self.timer.sleep(self.poll.min(deadline - at)).await;
        }
    }
}

/// Whether no Stop was pressed and no device has come or gone, noted in
/// `changed` if one has. It waits for nothing.
fn unchanged<'a>(
    events: &'a mut impl DeviceEvents,
    changed: &'a mut Option<DeviceEvent>,
    stop: &'a StopSignal,
) -> impl FnMut() -> Result<(), String> + Send + 'a {
    move || {
        if stop.pressed() {
            return Err(Pause::Stopped.to_string());
        }
        if let Some(event) = now(events) {
            *changed = Some(event);
        }
        changed
            .as_ref()
            .map_or(Ok(()), |event| Err(describe_unnamed(event)))
    }
}

fn describe(event: &DeviceEvent) -> String {
    match event {
        DeviceEvent::Removed { device } => {
            format!("the device {} went away", live_only(device))
        }
        DeviceEvent::Appeared { device } => {
            format!("the device {} appeared", live_only(device))
        }
        DeviceEvent::Lost { reason } => {
            format!("the connection to the INDI server was lost: {reason}")
        }
    }
}

/// [`describe`] for the journal: the device's name is left out.
fn describe_unnamed(event: &DeviceEvent) -> String {
    match event {
        DeviceEvent::Removed { .. } => "a device went away".to_owned(),
        DeviceEvent::Appeared { .. } => "a device appeared".to_owned(),
        DeviceEvent::Lost { .. } => describe(event),
    }
}

/// The output of `first` if it finishes before `second`; `None` if `second`
/// does, which drops `first` unfinished.
async fn first<T>(first: impl Future<Output = T>, second: impl Future<Output = ()>) -> Option<T> {
    let mut first = pin!(first);
    let mut second = pin!(second);
    std::future::poll_fn(|cx| {
        if let Poll::Ready(done) = first.as_mut().poll(cx) {
            return Poll::Ready(Some(done));
        }
        match second.as_mut().poll(cx) {
            Poll::Ready(()) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    })
    .await
}

/// The checks [`Sequence::new`] makes of a plan against the devices, from
/// their reports alone, so that they can be made before there is a session.
/// `wheel` is `None` for a rig with no wheel. The refusals read the same.
pub fn check_new_session(
    plan: &Plan,
    session: SessionId,
    camera: &CameraReport,
    wheel: Option<&FilterWheelReport>,
) -> Result<(), StartError> {
    if wheel.is_none() {
        plan.check_without_wheel()?;
    }
    names(plan, wheel)?;
    within_ranges(&plan.shots(session), camera, |_| false)
}

/// The check of the folder names against what the wheel reports.
fn names(plan: &Plan, wheel: Option<&FilterWheelReport>) -> Result<(), StartError> {
    let slots = plan.slots();
    let mut filters: Vec<String> = Vec::new();
    if !slots.is_empty() {
        let Some(names) = wheel.and_then(|report| report.slot_names.settled()) else {
            return Err(StartError(
                "the filter wheel's slots are unknown, so the folder names cannot be checked"
                    .to_owned(),
            ));
        };
        for slot in slots {
            match (slot as usize).checked_sub(1).and_then(|i| names.get(i)) {
                Some(name) if !name.trim().is_empty() => filters.push(name.clone()),
                _ => {
                    return Err(StartError(format!(
                        "the filter wheel has no named slot {slot}"
                    )));
                }
            }
        }
    }
    let filters: Vec<&str> = filters.iter().map(String::as_str).collect();
    Ok(plan.check_names(&filters)?)
}

/// The check of each block's gain and offset against the ranges the camera
/// reports. Where it reports none, nothing is refused. A block whose frames are
/// all saved takes no more exposures and is not looked at.
fn within_ranges(
    shots: &[(usize, Shot)],
    report: &CameraReport,
    saved: impl Fn(FrameId) -> bool,
) -> Result<(), StartError> {
    for (index, shot) in shots {
        if saved(shot.frame) {
            continue;
        }
        let controls = [
            ("gain", shot.gain, report.gain_range),
            ("offset", shot.offset, report.offset_range),
        ];
        for (name, value, range) in controls {
            if let Some(NumberRange { min, max }) = range
                && !(min..=max).contains(&f64::from(value))
            {
                return Err(StartError(format!(
                    "block {} asks for {name} {value}; the camera reports a range \
                     of {min} to {max}",
                    index + 1
                )));
            }
        }
    }
    Ok(())
}

/// Whether the camera reports a settled temperature within the tolerance of
/// the target with its cooler on; if not, what it reports.
fn settled(report: &CameraReport, cooling: Cooling) -> Result<(), String> {
    match report.cooler.settled() {
        Some(CoolerState::On) => {}
        Some(CoolerState::Off) => return Err("the cooler reports off".to_owned()),
        None => return Err(format!("the cooler's state is {}", kind(&report.cooler))),
    }
    match report.temperature_celsius.settled() {
        Some(&celsius) if (celsius - cooling.target_celsius).abs() <= cooling.tolerance_celsius => {
            Ok(())
        }
        Some(celsius) => Err(format!(
            "the camera reports {celsius} \u{b0}C, target {} \u{b0}C within {} \u{b0}C",
            cooling.target_celsius, cooling.tolerance_celsius
        )),
        None => Err(format!(
            "the temperature reading is {}",
            kind(&report.temperature_celsius)
        )),
    }
}

fn kind<T>(reading: &Reading<T>) -> &'static str {
    match reading {
        Reading::Unknown(_) => "unknown",
        Reading::Busy(_) => "busy",
        Reading::Alert(_) => "in alert",
        Reading::Settled(_) => "settled",
    }
}

/// The next event, if one has already arrived. It waits for nothing.
fn now(events: &mut impl DeviceEvents) -> Option<DeviceEvent> {
    let mut next = pin!(events.next_event());
    match next.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(event) => Some(event),
        Poll::Pending => None,
    }
}

/// Frame numbers in words: "2", "2 and 3", "2, 3 and 5", and a run of three
/// or more as "3 to 40".
fn number_list(numbers: &[u32]) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut at = 0;
    while at < numbers.len() {
        let mut end = at;
        while end + 1 < numbers.len() && numbers[end + 1] == numbers[end] + 1 {
            end += 1;
        }
        if end - at >= 2 {
            parts.push(format!("{} to {}", numbers[at], numbers[end]));
            at = end + 1;
        } else {
            parts.push(numbers[at].to_string());
            at += 1;
        }
    }
    match parts.as_slice() {
        [] => String::new(),
        [only] => only.clone(),
        [init @ .., last] => format!("{} and {last}", init.join(", ")),
    }
}

#[cfg(test)]
mod tests {
    use postvorta_model::{NamedNumber, for_journal};

    use super::*;

    #[test]
    fn frame_numbers_are_listed_in_words() {
        assert_eq!(number_list(&[2]), "2");
        assert_eq!(number_list(&[3, 4]), "3 and 4");
        assert_eq!(number_list(&[2, 3, 5]), "2, 3 and 5");
        assert_eq!(number_list(&[3, 4, 5, 6, 9]), "3 to 6 and 9");
        assert_eq!(number_list(&[1, 2, 3]), "1 to 3");
    }

    #[test]
    fn every_pause_says_why() {
        let frame = FrameId::new(
            SessionId::new(
                postvorta_model::UtcSecond::new(2026, 1, 2, 3, 4, 5).unwrap(),
                [0; 3],
            ),
            1,
        );
        let pauses = [
            Pause::NeedsCover {
                block: 0,
                what: "1 darks".into(),
            },
            Pause::CoolingTimedOut {
                waited: Duration::from_secs(900),
                reported: "the temperature reading is busy".into(),
            },
            Pause::NeedsUncover {
                block: 2,
                what: "1 lights".into(),
                not_known: true,
            },
            Pause::Refused("the camera is busy".into()),
            Pause::PathStopped("a step failed".into()),
            Pause::DevicesChanged(DeviceEvent::Appeared {
                device: "Other".into(),
            }),
            Pause::NeedsAttention(vec![(frame, "lost".into())]),
        ];
        for pause in pauses {
            assert!(pause.to_string().len() > 20, "{pause}");
        }
    }

    #[test]
    fn a_journaled_reason_holds_nothing_that_places_the_site_or_names_a_device() {
        let approval = Pause::NeedsApproval {
            target: "M31".into(),
            now: PierSide::West,
            expected: None,
            hour_angle_hours: -0.0625,
        };
        let short = Pause::NoRoom(NoRoom::Short {
            left: Duration::from_secs(137),
            needed: Duration::from_secs(300),
        });
        let appeared = Pause::DevicesChanged(DeviceEvent::Appeared {
            device: "Camera EXAMPLE-0001".into(),
        });
        let removed = Pause::DevicesChanged(DeviceEvent::Removed {
            device: "Camera EXAMPLE-0001".into(),
        });
        let lost = Pause::PathStopped(format!("PHD2 refused: {}", live_only("EXAMPLE-0002")));
        let sync = Pause::SyncData(SyncData {
            points: 1,
            delta: vec![NamedNumber {
                name: "EXAMPLE-0003".into(),
                value: 0.5,
            }],
        });
        for (pause, kept_out) in [
            (lost, "EXAMPLE"),
            (sync, "EXAMPLE"),
            (approval, "0.062"),
            (short, "137"),
            (appeared, "EXAMPLE"),
            (removed, "EXAMPLE"),
        ] {
            let shown = pause.to_string();
            assert!(shown.contains(kept_out), "{shown}");
            assert!(!shown.contains(char::is_control), "{shown:?}");
            let recorded = for_journal(&pause.recorded());
            assert!(!recorded.contains(kept_out), "{recorded}");
            assert!(recorded.len() > 20, "{recorded}");
        }
    }
}
