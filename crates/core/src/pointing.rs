//! Pointing, guiding and dithering of a sequence (ADR 0012, ADR 0015, ADR
//! 0016, ADR 0038; docs/03-guiding.md, "The sequence").
//!
//! For each target [`Pointed`] asks the operator to approve it with the side
//! of the pier it is expected on, slews and centers through the motion gate,
//! starts guiding, and between light frames dithers and settles. Every light
//! is checked against the time budget before the meridian right before it is
//! sent. It holds no mount or guider command of its own: the gate does.
//!
//! The guider is watched while guiding is expected. A loss lets an exposure in
//! progress finish and be committed, marks it in the journal and pauses; it
//! stays until the operator confirms the recovery
//! ([`Pointed::confirm_guiding_recovery`]). Nothing is sent to PHD2 in
//! response: the only requests the watch makes read the app state.
//!
//! The side of the pier each light was taken on is recorded with its exposure,
//! and used after a restart (ADR 0057).
//!
//! The approval of a target lapses with anything that makes the mount's
//! position doubtful: a Stop, an unknown mount, tracking not on, or a go-to or
//! tracking command that was not the sequence's. Nothing here is remembered
//! across a restart, except the recorded sides, and that the flip may go to
//! the target the journal records as centered once the operator has confirmed
//! the mount and it still reports being on it (ADR 0054).
//!
//! How PHD2 and a mount behave rests on documentation and the fakes: not
//! checked on hardware.

use std::collections::BTreeMap;
use std::future::{Future, poll_fn};
use std::pin::pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use postvorta_astro::{separation, to_of_date};
use postvorta_model::{
    Camera, FrameId, GuiderControl, GuiderEvent, GuiderState, GuiderStatus, IntentJournal, J2000,
    MountControl, MountStatus, OfDate, Outcome, PierSide, Reading, Settle, Solver, Tracking,
};
use postvorta_motion::{
    Clock, FlipPrompt, FlipRefusal, GotoRefusal, Guided, MotionGate, Phase, Plan as Meridian,
    Prediction, Refusal, State, SyncData, TrackingOff,
};
use postvorta_store::journal::{Entry, Journal};
use postvorta_store::reconcile::CenteredRecord;

use crate::Aside;
use crate::budget::{self, Fits};
use crate::center::{self, Centering, GoOn, Time};
use crate::goto;
use crate::sequence::{Pause, Timer};

/// What the operator's configuration gives a sequence that points the mount.
/// Nothing here has a default of its own.
#[derive(Clone, Copy, Debug)]
pub struct Settings {
    /// The approved settings of the tracking cutoff (ADR 0011).
    pub meridian: Meridian,
    /// What has to be left beyond an exposure before the cutoff begins.
    pub exposure_margin: Duration,
    pub centering: center::Settings,
    pub settle: Settle,
    pub dither_pixels: f64,
    /// No frame with a locked star for this long is a lost guider (ADR 0015).
    pub star_loss: Duration,
}

/// The light frame a sequence is about to take.
#[derive(Clone, Copy, Debug)]
pub struct LightTarget<'a> {
    pub name: &'a str,
    pub position: J2000,
    /// An exposure of this target was attempted in this session.
    pub imaged: bool,
    /// The side the journal recorded with the latest light of this target
    /// before this run, if it recorded one (ADR 0057).
    pub recorded_side: Option<PierSide>,
}

/// A target the sequence has just centered, for the journal's record of it
/// (ADR 0054).
#[derive(Clone, Debug, PartialEq)]
pub struct Centered {
    pub target: String,
    pub position: J2000,
    /// What the mount reported as its position when the centering ended.
    pub mount: OfDate,
}

/// The exposure that is watched, for the mark in the journal.
#[derive(Clone, Copy, Debug)]
pub struct Watched {
    pub frame: FrameId,
    pub attempt: u32,
}

/// Why the meridian flip is not offered now. Nothing was sent.
#[derive(Debug, PartialEq)]
pub enum NoOffer {
    /// The sequence commands no mount.
    NoMount,
    /// The sequence has not centered a target in this run and the journal's
    /// record of one was not adopted (ADR 0054), or the mount is no longer on
    /// it: there is no target to flip. The gate's flip goes to the
    /// target the mount points at, not to one the sequence names.
    NotOnTarget(String),
    /// The operator skipped the lights and none is left (ADR 0056).
    NoLights,
    /// The time is not known, so the target cannot be converted.
    Time(String),
    /// The gate does not allow it now.
    Refused(Refusal),
}

impl NoOffer {
    /// The only reason that is waited out: the target is not yet far enough
    /// past the meridian.
    pub fn too_early(&self) -> bool {
        matches!(self, Self::Refused(Refusal::Flip(FlipRefusal::TooEarly)))
    }
}

impl std::fmt::Display for NoOffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoMount => f.write_str("the sequence commands no mount"),
            Self::NotOnTarget(why) => write!(f, "no target is held to flip: {why}"),
            Self::NoLights => f.write_str("the lights were skipped and none is left to take"),
            Self::Time(why) => write!(f, "the time is not known: {why}"),
            Self::Refused(refusal) => refusal.fmt(f),
        }
    }
}

/// What a sequence does about the mount and the guider around its frames.
/// [`Unpointed`] does nothing; [`Pointed`] points and guides.
pub trait Pointing<C: Camera>: Send + Sync {
    /// Whether the sequence commands the mount and the guider: then the
    /// operator's Stop reaches both while a light is exposed.
    fn commands_mount(&self) -> bool;

    /// Whether every light block of the plan has to give a position.
    fn needs_positions(&self) -> bool {
        true
    }

    /// A frame that is not a light is next: guiding is no longer expected.
    fn rest(&mut self);

    /// Before anything for a light: the mount is on the target, or the
    /// sequence pauses. `go_on` is asked before each go-to and exposure it
    /// takes to get there.
    fn point(
        &mut self,
        camera: &C,
        target: LightTarget<'_>,
        go_on: GoOn<'_>,
        timer: &impl Timer,
    ) -> impl Future<Output = Result<(), Pause>> + Send;

    /// Before every frame: a lost guider that nobody has answered.
    fn lost(&self) -> Option<Pause>;

    /// Guides or dithers as needed, right before a light. `go_on` is asked
    /// right before either is sent.
    fn settle(
        &mut self,
        go_on: GoOn<'_>,
        timer: &impl Timer,
    ) -> impl Future<Output = Result<(), Pause>> + Send;

    /// The time budget for a light of `seconds` at `position`, checked right
    /// before it. `None` when none applies.
    fn fits(&self, position: Option<J2000>, seconds: f64) -> Result<Option<Fits>, Pause>;

    /// The time budget for a dark or a bias of `seconds`: only the second
    /// side of the pier has one, for a mount that is not known to be stopped
    /// (ADR 0037, ADR 0046).
    fn calibration_fits(&self, seconds: f64) -> Result<Option<Fits>, Pause>;

    /// The pause for a tracking cutoff on the second side that has not been
    /// said yet: each is said once. It waits, no longer than the cutoff lead,
    /// for the cutoff to say whether tracking is off.
    fn limit_reached(&mut self, timer: &impl Timer) -> impl Future<Output = Option<Pause>> + Send;

    /// The target that was centered since this was last asked, once: the
    /// sequence records it in the journal. `None` for a sequence that centered
    /// nothing, or whose mount did not report a settled position.
    fn take_centered(&mut self) -> Option<Centered> {
        None
    }

    /// The question whether the mount may be flipped now, for the target it
    /// was centered on. Only the gate makes it, and only if every
    /// precondition of the flip holds. It sends nothing.
    fn offer_flip(&self) -> Result<FlipPrompt, NoOffer> {
        Err(NoOffer::NoMount)
    }

    /// The meridian flip the operator confirmed with `prompt`, then centering
    /// from a zero offset on the second side. Guiding and the sequence are
    /// not resumed here: the sequence's next step checks the calibration and
    /// starts guiding as for any target (ADR 0016). `Ok` means the reports
    /// showed the flip and the target is centered.
    fn flip(
        &mut self,
        _camera: &C,
        _prompt: FlipPrompt,
        _go_on: GoOn<'_>,
        _timer: &impl Timer,
    ) -> impl Future<Output = Result<(), Pause>> + Send {
        async { Err(Pause::Refused("the sequence commands no mount".to_owned())) }
    }

    /// The side of the pier the mount reports, settled, for the record of the
    /// light about to be taken. `None` with no mount, or with no settled
    /// report.
    fn pier_side(&self) -> Option<PierSide> {
        None
    }

    /// The last look right before the exposure is sent.
    fn ready(&self) -> Result<(), String>;

    /// Runs the exposure `work`, watching the guider and the mount. A loss
    /// never cuts `work` short.
    fn watch<W: Future + Send>(
        &self,
        journal: &Journal,
        exposure: Watched,
        timer: &impl Timer,
        work: W,
    ) -> impl Future<Output = W::Output> + Send
    where
        W::Output: Send;

    /// After the exposure: whether the sequence pauses. `saved` is whether the
    /// frame was committed, and `block` and `dither_every` say when to dither.
    fn after(
        &mut self,
        journal: &Journal,
        exposure: Watched,
        saved: bool,
        block: usize,
        dither_every: u32,
        timer: &impl Timer,
    ) -> impl Future<Output = Result<(), Pause>> + Send;
}

/// A sequence that does not command the mount or the guider.
#[derive(Clone, Copy, Debug, Default)]
pub struct Unpointed;

impl<C: Camera> Pointing<C> for Unpointed {
    fn commands_mount(&self) -> bool {
        false
    }

    fn rest(&mut self) {}

    async fn point(
        &mut self,
        _camera: &C,
        _target: LightTarget<'_>,
        _go_on: GoOn<'_>,
        _timer: &impl Timer,
    ) -> Result<(), Pause> {
        Ok(())
    }

    fn lost(&self) -> Option<Pause> {
        None
    }

    async fn settle(&mut self, _go_on: GoOn<'_>, _timer: &impl Timer) -> Result<(), Pause> {
        Ok(())
    }

    fn fits(&self, _position: Option<J2000>, _seconds: f64) -> Result<Option<Fits>, Pause> {
        Ok(None)
    }

    fn calibration_fits(&self, _seconds: f64) -> Result<Option<Fits>, Pause> {
        Ok(None)
    }

    async fn limit_reached(&mut self, _timer: &impl Timer) -> Option<Pause> {
        None
    }

    fn ready(&self) -> Result<(), String> {
        Ok(())
    }

    async fn watch<W: Future + Send>(
        &self,
        _journal: &Journal,
        _exposure: Watched,
        _timer: &impl Timer,
        work: W,
    ) -> W::Output
    where
        W::Output: Send,
    {
        work.await
    }

    async fn after(
        &mut self,
        _journal: &Journal,
        _exposure: Watched,
        _saved: bool,
        _block: usize,
        _dither_every: u32,
        _timer: &impl Timer,
    ) -> Result<(), Pause> {
        Ok(())
    }
}

/// For a caller that decides at run time whether there is a mount: `None`
/// does what [`Unpointed`] does.
impl<C: Camera, P: Pointing<C>> Pointing<C> for Option<P> {
    fn commands_mount(&self) -> bool {
        self.as_ref().is_some_and(P::commands_mount)
    }

    fn needs_positions(&self) -> bool {
        self.as_ref().is_some_and(P::needs_positions)
    }

    fn offer_flip(&self) -> Result<FlipPrompt, NoOffer> {
        self.as_ref().map_or(Err(NoOffer::NoMount), P::offer_flip)
    }

    fn take_centered(&mut self) -> Option<Centered> {
        self.as_mut().and_then(P::take_centered)
    }

    fn pier_side(&self) -> Option<PierSide> {
        self.as_ref().and_then(P::pier_side)
    }

    async fn flip(
        &mut self,
        camera: &C,
        prompt: FlipPrompt,
        go_on: GoOn<'_>,
        timer: &impl Timer,
    ) -> Result<(), Pause> {
        match self {
            Some(pointing) => pointing.flip(camera, prompt, go_on, timer).await,
            None => Err(Pause::Refused("the sequence commands no mount".to_owned())),
        }
    }

    fn rest(&mut self) {
        if let Some(pointing) = self {
            pointing.rest();
        }
    }

    async fn point(
        &mut self,
        camera: &C,
        target: LightTarget<'_>,
        go_on: GoOn<'_>,
        timer: &impl Timer,
    ) -> Result<(), Pause> {
        match self {
            Some(pointing) => pointing.point(camera, target, go_on, timer).await,
            None => Ok(()),
        }
    }

    fn lost(&self) -> Option<Pause> {
        self.as_ref().and_then(P::lost)
    }

    async fn settle(&mut self, go_on: GoOn<'_>, timer: &impl Timer) -> Result<(), Pause> {
        match self {
            Some(pointing) => pointing.settle(go_on, timer).await,
            None => Ok(()),
        }
    }

    fn fits(&self, position: Option<J2000>, seconds: f64) -> Result<Option<Fits>, Pause> {
        match self {
            Some(pointing) => pointing.fits(position, seconds),
            None => Ok(None),
        }
    }

    fn calibration_fits(&self, seconds: f64) -> Result<Option<Fits>, Pause> {
        match self {
            Some(pointing) => pointing.calibration_fits(seconds),
            None => Ok(None),
        }
    }

    async fn limit_reached(&mut self, timer: &impl Timer) -> Option<Pause> {
        match self {
            Some(pointing) => pointing.limit_reached(timer).await,
            None => None,
        }
    }

    fn ready(&self) -> Result<(), String> {
        self.as_ref().map_or(Ok(()), P::ready)
    }

    async fn watch<W: Future + Send>(
        &self,
        journal: &Journal,
        exposure: Watched,
        timer: &impl Timer,
        work: W,
    ) -> W::Output
    where
        W::Output: Send,
    {
        match self {
            Some(pointing) => pointing.watch(journal, exposure, timer, work).await,
            None => work.await,
        }
    }

    async fn after(
        &mut self,
        journal: &Journal,
        exposure: Watched,
        saved: bool,
        block: usize,
        dither_every: u32,
        timer: &impl Timer,
    ) -> Result<(), Pause> {
        match self {
            Some(pointing) => {
                pointing
                    .after(journal, exposure, saved, block, dither_every, timer)
                    .await
            }
            None => Ok(()),
        }
    }
}

/// What the watch knows about the guider.
#[derive(Debug, Default)]
struct Health {
    /// Why the guider counts as lost, until the operator confirms recovery.
    lost: Option<String>,
    /// Why the mount stopped being on the target while it was watched.
    mount: Option<String>,
    /// The guider's count of locked frames when it was last looked at.
    frames: u64,
    /// When a locked star was last seen. `None` until the first.
    locked: Option<Instant>,
    /// The count of locked frames when the last star loss was noted. A loss
    /// has ended once the count is higher.
    star_gone: Option<u64>,
    /// Journal marks that are not yet written: the reason, whether it
    /// pauses the sequence, and when the watch noticed it. That is the real
    /// time, not the timer's: the journal measures how long it has waited
    /// since with its own.
    marks: Vec<(String, bool, Instant)>,
    /// The exposure was sent.
    sent: bool,
}

impl Health {
    /// The mount stopped being on the target.
    fn mount_off(&mut self, why: String) {
        if self.mount.is_none() {
            self.marks.push((why.clone(), true, Instant::now()));
            self.mount = Some(why);
        }
    }

    fn lose(&mut self, why: impl Into<String>) {
        if self.lost.is_none() {
            let why = why.into();
            self.marks.push((why.clone(), true, Instant::now()));
            self.lost = Some(why);
        }
    }

    fn event(&mut self, event: GuiderEvent) {
        match event {
            GuiderEvent::Lost { reason } => self.lose(format!(
                "the connection to PHD2 closed or sent an unreadable line: {reason}"
            )),
            GuiderEvent::GuidingStopped => self.lose("PHD2 stopped guiding"),
            GuiderEvent::LoopingExposuresStopped => self.lose("PHD2 stopped its exposures"),
            GuiderEvent::LockPositionLost => self.lose("PHD2 lost the lock position"),
            GuiderEvent::Paused => self.lose("PHD2 is paused"),
            // By the count when it arrived, not now: a star that has returned
            // since does not make the events of one loss into several.
            GuiderEvent::StarLost { locked_frames } => {
                if self.star_gone.is_none_or(|noted| locked_frames > noted) {
                    self.star_gone = Some(locked_frames);
                    self.marks
                        .push(("a guide star was lost".to_owned(), false, Instant::now()));
                }
            }
            // The end of a settle or of a calibration is the command's own
            // outcome.
            GuiderEvent::SettleDone { .. }
            | GuiderEvent::CalibrationComplete
            | GuiderEvent::CalibrationFailed { .. }
            | GuiderEvent::Resumed
            | GuiderEvent::Alert { .. } => {}
        }
    }

    /// `longest` is the guider's longest time without a locked star, once
    /// guiding is established.
    fn stars(&mut self, frames: u64, longest: Option<Duration>, now: Instant, limit: Duration) {
        let none = || {
            format!(
                "no guide frame had a locked star for {} s",
                limit.as_secs_f64()
            )
        };
        if longest.is_some_and(|longest| longest >= limit) {
            self.lose(none());
        }
        if frames != self.frames {
            self.frames = frames;
            self.locked = Some(now);
        } else if self
            .locked
            .is_some_and(|seen| now.saturating_duration_since(seen) >= limit)
        {
            self.lose(none());
        }
    }

    fn state(&mut self, state: Option<GuiderState>) {
        match state {
            Some(GuiderState::Guiding | GuiderState::LostLock) => {}
            Some(other) => self.lose(format!("PHD2's app state is {other}, not guiding")),
            None => self.lose("PHD2's app state could not be read"),
        }
    }
}

/// Where the sequence put the mount.
#[derive(Clone, Debug)]
struct Held {
    target: String,
    position: J2000,
    interruptions: u64,
    moves: u64,
}

/// The operator's approval of a target for a side, and the mount's
/// interruptions and the gate's moves when it was given.
#[derive(Clone, Debug)]
struct Approval {
    target: String,
    side: PierSide,
    interruptions: u64,
    moves: u64,
}

/// The gate with PHD2 attached, which the sequence points through.
pub type GuidedGate<M, J, S, K, GC, GS> = MotionGate<M, J, S, K, Guided<GC, GS>>;

/// Points, centers, guides and dithers for a sequence. `Watch` is what it
/// watches the guider through: the gate's own `GS`, unless a test stands
/// between.
pub struct Pointed<M, J, S, K, GC, GS, Sol, A, Tm, Watch = GS> {
    gate: Arc<GuidedGate<M, J, S, K, GC, GS>>,
    guider: Watch,
    solver: Sol,
    centering: Centering<A, Tm>,
    settings: Settings,
    poll: Duration,
    health: Mutex<Health>,
    held: Option<Held>,
    /// What the journal recorded as centered before the core started, until
    /// the operator confirms the mount (ADR 0054).
    recorded: Option<CenteredRecord>,
    /// That target, once the operator confirmed the mount and it still
    /// reports being on it. The flip alone uses it: nothing else treats the
    /// target as held.
    adopted: Option<Held>,
    /// Why the recorded target was not adopted.
    unadopted: Option<String>,
    /// Centered since it was last taken.
    centered: Option<Centered>,
    /// Guiding settled and is expected to go on.
    guiding: bool,
    /// The target the operator is asked about, and the side expected.
    asked: Option<(String, Option<PierSide>)>,
    approval: Option<Approval>,
    /// The sync data the operator acknowledged.
    acknowledged: Option<SyncData>,
    /// The side each target was imaged on in this run.
    sides: BTreeMap<String, PierSide>,
    /// Light frames saved in each block of the plan.
    lights: BTreeMap<usize, u32>,
    dither_due: bool,
    /// The next `guide` calibrates, as the operator asked: the gate's count
    /// of Stops when they did. A later Stop drops it, as does anything else
    /// that ends the guider's confirmation before a `guide` uses it, and the
    /// offer is made again.
    recalibrate: Option<u64>,
    /// The number of the last second-side cutoff the sequence paused for.
    said_cutoff: u64,
}

impl<M, J, S, K, GC, GS, Sol, A, Tm, Watch> Pointed<M, J, S, K, GC, GS, Sol, A, Tm, Watch>
where
    M: MountControl,
    J: IntentJournal,
    S: MountStatus,
    K: Clock,
    GC: GuiderControl,
    GS: GuiderStatus,
    Sol: Solver,
    A: Aside,
    Tm: Time,
    Watch: GuiderStatus,
{
    /// `guider` reads the same PHD2 the gate commands, and this is the one
    /// consumer of its events. Nothing is sent.
    pub fn new(
        gate: Arc<GuidedGate<M, J, S, K, GC, GS>>,
        guider: Watch,
        solver: Sol,
        centering: Centering<A, Tm>,
        settings: Settings,
    ) -> Self {
        Self {
            gate,
            guider,
            solver,
            centering,
            settings,
            poll: crate::sequence::DEFAULT_POLL,
            health: Mutex::default(),
            held: None,
            recorded: None,
            adopted: None,
            unadopted: None,
            centered: None,
            guiding: false,
            asked: None,
            approval: None,
            acknowledged: None,
            sides: BTreeMap::new(),
            lights: BTreeMap::new(),
            dither_due: false,
            recalibrate: None,
            said_cutoff: 0,
        }
    }

    /// What the journal recorded as centered when the core was started
    /// (`Report::centered`). It stands for nothing until
    /// [`Self::adopt_recorded`].
    pub fn with_recorded(mut self, recorded: Option<CenteredRecord>) -> Self {
        self.recorded = recorded;
        self
    }

    /// The operator has confirmed the mount after the core started. The
    /// journal's record of a centered target becomes the target the flip may
    /// go to only if the mount is known and tracking, and reports a settled
    /// position within the centering tolerance of where it was when the
    /// record was made (ADR 0054). Otherwise the reason is kept for the
    /// operator and returned. Only the confirmation of the mount may call it.
    pub fn adopt_recorded(&mut self) -> Result<(), String> {
        let Some(record) = self.recorded.take() else {
            return Ok(());
        };
        let refuse = |this: &mut Self, why: String| {
            this.unadopted = Some(why.clone());
            Err(why)
        };
        if self.held.is_some() {
            return Ok(());
        }
        match self.gate.state() {
            State::Known(Phase::Tracking) => {}
            State::Known(phase) => {
                return refuse(
                    self,
                    format!("the mount is {phase}, not tracking the recorded target"),
                );
            }
            State::Unknown(cause) => {
                return refuse(self, format!("the mount's state is unknown: {cause}"));
            }
        }
        let position = self.gate.position_reading();
        let Some(reported) = position.settled().copied() else {
            let said = match &position {
                Reading::Busy(last) => format!("busy, last reported {last}"),
                Reading::Alert(last) => format!("in alert, last reported {last}"),
                Reading::Unknown(_) | Reading::Settled(_) => "unknown".to_owned(),
            };
            return refuse(
                self,
                format!("the mount's position is not settled ({said})"),
            );
        };
        let valid = (|| {
            let at = |ra, dec| {
                Some((
                    postvorta_model::Hours::new(ra)?,
                    postvorta_model::Degrees::new(dec)?,
                ))
            };
            let (ra, dec) = at(record.ra_hours, record.dec_degrees)?;
            let target = J2000::new(ra, dec)?;
            let (ra, dec) = at(record.mount_ra_hours, record.mount_dec_degrees)?;
            Some((target, OfDate::new(ra, dec)?))
        })();
        let Some((target, then)) = valid else {
            return refuse(
                self,
                "the journal's record of the target is not valid".to_owned(),
            );
        };
        let apart = separation(then, reported).get();
        let tolerance = self.settings.centering.tolerance.get();
        if apart > tolerance {
            return refuse(
                self,
                format!(
                    "the mount reports a position {apart:.4}° from where the journal recorded \
                     {} centered, beyond the centering tolerance of {tolerance}°",
                    record.target
                ),
            );
        }
        self.adopted = Some(Held {
            target: record.target,
            position: target,
            interruptions: self.gate.interruptions(),
            moves: self.gate.moves(),
        });
        self.unadopted = None;
        Ok(())
    }

    /// How often the app state is read and the star's age looked at.
    pub fn with_poll(mut self, poll: Duration) -> Self {
        self.poll = poll;
        self
    }

    /// The operator approves the target the sequence asked about, for `side`:
    /// the side that was shown, or, near the meridian where none could be
    /// predicted, the one they expect. Only an operator's press may call it.
    pub fn approve_target(&mut self, side: PierSide) -> Result<(), String> {
        let Some((target, expected)) = &self.asked else {
            return Err("no target waits for approval".to_owned());
        };
        if let Some(expected) = expected.filter(|expected| *expected != side) {
            return Err(format!(
                "the side shown for {target} is {expected}, not {side}"
            ));
        }
        self.approval = Some(Approval {
            target: target.clone(),
            side,
            interruptions: self.gate.interruptions(),
            moves: self.gate.moves(),
        });
        self.asked = None;
        Ok(())
    }

    /// The operator acknowledges exactly the sync data the sequence showed
    /// (ADR 0012). Postvorta never clears it.
    pub fn acknowledge_sync(&mut self, sync: &SyncData) -> Result<(), String> {
        if self.gate.sync_data().as_ref() != Some(sync) {
            return Err("the driver's sync data is no longer what was shown".to_owned());
        }
        self.acknowledged = Some(sync.clone());
        Ok(())
    }

    /// The operator has looked at PHD2 after a loss and says guiding may be
    /// started again (ADR 0015). Connect and read PHD2 again first if the
    /// connection was lost. Only an operator's press may call it.
    pub fn confirm_guiding_recovery(&mut self) -> Result<(), String> {
        self.gate.confirm_guiding()?;
        // What PHD2 said meanwhile belongs to the loss.
        while now(&self.guider).is_some() {}
        *self.health() = Health::default();
        self.guiding = false;
        Ok(())
    }

    /// The operator says PHD2 may calibrate, which moves the mount: the next
    /// `guide` does, unless a Stop or a loss of PHD2's connection or
    /// information comes first. Only an operator's press may call it.
    pub fn approve_recalibration(&mut self) -> Result<(), String> {
        self.gate.confirm_recalibration()?;
        self.recalibrate = Some(self.gate.stops());
        self.guiding = false;
        Ok(())
    }

    fn health(&self) -> MutexGuard<'_, Health> {
        self.health.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The settings of a centering run, with the time budget of the cutoff.
    fn centering_settings(&self) -> center::Settings {
        center::Settings {
            limit: Some(center::Limit {
                plan: self.settings.meridian,
                margin: self.settings.exposure_margin,
            }),
            ..self.settings.centering
        }
    }

    /// Why the mount is not tracking where the sequence put it.
    fn off_target(&self) -> Option<String> {
        self.off_target_of(self.held.as_ref()?)
    }

    /// Why the mount is not tracking where `held` says it was put.
    fn off_target_of(&self, held: &Held) -> Option<String> {
        match self.gate.state() {
            State::Unknown(cause) => {
                return Some(format!("the mount's state is unknown: {cause}"));
            }
            State::Known(Phase::Tracking) => {}
            State::Known(phase) => {
                return Some(format!("the mount is {phase}, not tracking"));
            }
        }
        if self.gate.interruptions() != held.interruptions {
            return Some("the mount was stopped, or its state was unknown".to_owned());
        }
        (self.gate.moves() != held.moves)
            .then(|| "the mount was commanded outside the sequence".to_owned())
    }

    /// The pause for a lost guider, which says what the mount reports (ADR
    /// 0038).
    fn lost_pause(&self, why: &str) -> Pause {
        let reading = self.gate.tracking_reading();
        let tracking = match (reading.settled(), &reading) {
            (Some(Tracking::On), _) => "on",
            (Some(Tracking::Off), _) => "off",
            (None, Reading::Busy(_)) => "busy",
            (None, Reading::Alert(_)) => "in alert",
            (None, _) => "unknown",
        };
        let state = match self.gate.state() {
            State::Known(_) => "known".to_owned(),
            State::Unknown(cause) => format!("unknown ({cause})"),
        };
        Pause::GuiderLost(format!(
            "{why}. PHD2 may still be moving the mount. The mount reports tracking {tracking}, \
             and its state is {state}"
        ))
    }

    /// Takes in the events that have arrived.
    fn take_events(&self) {
        while let Some(event) = now(&self.guider) {
            self.health().event(event);
        }
    }

    /// Takes in what has arrived, and looks at the age of the star and, with
    /// `state`, at PHD2's app state.
    async fn look(&self, timer: &impl Timer, state: bool) {
        let read = if state {
            Some(self.guider.read_state().await)
        } else {
            None
        };
        self.take_events();
        // Read before the health is locked: the guider's lock is taken first
        // where both are held.
        let frames = self.guider.locked_frames();
        let longest = state.then(|| self.guider.longest_without_star());
        let mut health = self.health();
        health.stars(frames, longest, timer.now(), self.settings.star_loss);
        if let Some(read) = read {
            health.state(read);
        }
    }

    /// Watches until dropped. With `state`, guiding is established and the
    /// app state has to say so; without, it is being started. During an
    /// `exposure` the mount is watched too and the journal marked.
    async fn monitor(
        &self,
        exposure: Option<(&Journal, Watched)>,
        state: bool,
        timer: &impl Timer,
    ) {
        let events = async {
            let mut next = timer.now();
            loop {
                let event = {
                    let mut event = pin!(self.guider.next_event());
                    let mut tick = pin!(timer.sleep(self.poll));
                    poll_fn(|cx| {
                        if let Poll::Ready(event) = event.as_mut().poll(cx) {
                            return Poll::Ready(Some(event));
                        }
                        tick.as_mut().poll(cx).map(|()| None)
                    })
                    .await
                };
                if let Some(event) = event {
                    self.health().event(event);
                }
                if timer.now() >= next {
                    next = timer.now() + self.poll;
                    let mount = exposure.and_then(|_| self.off_target());
                    let frames = self.guider.locked_frames();
                    let longest = state.then(|| self.guider.longest_without_star());
                    let mut health = self.health();
                    health.stars(frames, longest, timer.now(), self.settings.star_loss);
                    if let Some(why) = mount {
                        health.mount_off(why);
                    }
                }
                if let Some((journal, exposure)) = exposure {
                    self.mark(journal, exposure).await;
                }
            }
        };
        // Beside the events, not between them: a reply that never comes must
        // not keep what PHD2 says from being heard.
        let states = async {
            if !state {
                std::future::pending::<()>().await;
            }
            loop {
                let read = self.guider.read_state().await;
                self.health().state(read);
                timer.sleep(self.poll).await;
            }
        };
        Self::beside(events, states).await
    }

    /// Runs `work` with the monitor beside it, and drops the monitor when the
    /// work ends.
    async fn beside<W: Future>(monitor: impl Future, work: W) -> W::Output {
        let mut monitor = pin!(monitor);
        let mut work = pin!(work);
        // The monitor first, so that what has arrived is taken in before the
        // work looks.
        poll_fn(|cx| {
            // It never ends.
            let _ = monitor.as_mut().poll(cx);
            work.as_mut().poll(cx)
        })
        .await
    }

    /// Writes the marks of an exposure that was sent.
    async fn mark(&self, journal: &Journal, exposure: Watched) {
        let marks = {
            let mut health = self.health();
            if !health.sent {
                return;
            }
            std::mem::take(&mut health.marks)
        };
        // All are submitted before the first is awaited. A journal that
        // cannot be written stops the frames on its own.
        let written: Vec<_> = marks
            .into_iter()
            .map(|(reason, pauses, noticed)| {
                journal.append_noticed(
                    Entry::GuidingInterrupted {
                        frame: exposure.frame,
                        attempt: exposure.attempt,
                        reason,
                        pauses,
                    },
                    noticed.elapsed(),
                )
            })
            .collect();
        for one in written {
            let _ = one.await;
        }
    }

    /// What follows from how a `guide` or `dither` ended. `sent` is false for
    /// one of which nothing was sent.
    fn settled(
        &mut self,
        what: &str,
        ended: Result<postvorta_motion::Executed, Refusal>,
    ) -> Result<(), (Pause, bool)> {
        // One that arrived with the command's end, which the monitor has not
        // read yet, must not be dropped with the next `guide`.
        self.take_events();
        let lost = self.health().lost.clone();
        let mut result = match ended {
            // No `guide` was sent: the operator is offered a recalibration.
            Ok(executed) if executed.offer.is_some() => Err((
                Pause::RecalibrationOffered(
                    executed.offer.map(|o| o.to_string()).unwrap_or_default(),
                ),
                false,
            )),
            Ok(executed) => match executed.outcome {
                Outcome::Done => Ok(()),
                Outcome::Refused(why) => Err((Pause::Refused(format!("{what}: {why}")), false)),
                Outcome::Failed(why) | Outcome::Unknown(why) => {
                    self.health().lose(format!("{what}: {why}"));
                    Err((self.lost_pause(&format!("{what}: {why}")), true))
                }
            },
            Err(refusal) => Err((Pause::Refused(format!("{what}: {refusal}")), false)),
        };
        // A loss during the settle outranks how the command itself ended.
        if let Some(why) = lost {
            let sent = result.map_or_else(|(_, sent)| sent, |()| true);
            result = Err((self.lost_pause(&why), sent));
        }
        result
    }
}

impl<C, M, J, S, K, GC, GS, Sol, A, Tm, Watch> Pointing<C>
    for Pointed<M, J, S, K, GC, GS, Sol, A, Tm, Watch>
where
    C: Camera,
    M: MountControl,
    J: IntentJournal,
    S: MountStatus,
    K: Clock,
    GC: GuiderControl,
    GS: GuiderStatus,
    Sol: Solver,
    A: Aside,
    Tm: Time,
    Watch: GuiderStatus,
{
    fn commands_mount(&self) -> bool {
        true
    }

    fn offer_flip(&self) -> Result<FlipPrompt, NoOffer> {
        let held = self.flip_held().ok_or_else(|| {
            NoOffer::NotOnTarget(match &self.unadopted {
                Some(why) => format!(
                    "the sequence has not centered one in this run, and the journal's record of \
                     one was not adopted: {why}"
                ),
                None => "the sequence has not centered one in this run, and the journal records \
                         none that the mount is still on"
                    .to_owned(),
            })
        })?;
        if let Some(why) = self.off_target_of(held) {
            return Err(NoOffer::NotOnTarget(why));
        }
        let at = self.centering.time().utc().map_err(NoOffer::Time)?;
        self.gate
            .ask_flip(to_of_date(held.position, at))
            .map_err(NoOffer::Refused)
    }

    async fn flip(
        &mut self,
        camera: &C,
        prompt: FlipPrompt,
        go_on: GoOn<'_>,
        timer: &impl Timer,
    ) -> Result<(), Pause> {
        let refused = |why: String| Pause::Refused(format!("the flip was not sent: {why}"));
        let held = self
            .flip_held()
            .cloned()
            .ok_or_else(|| refused("the sequence has not centered a target".to_owned()))?;
        if let Some(why) = self.off_target_of(&held) {
            return Err(refused(why));
        }
        let at = self
            .centering
            .time()
            .utc()
            .map_err(|why| refused(format!("the time is not known: {why}")))?;
        let go_on = Mutex::new(go_on);
        let still = || (go_on.lock().unwrap_or_else(PoisonError::into_inner))().is_ok();
        // PHD2's capture is stopped by the flip, so guiding is not expected,
        // and its answer is not a loss.
        self.guiding = false;
        self.dither_due = false;
        self.approval = None;
        let flipped = self
            .gate
            .flip_while(
                prompt,
                to_of_date(held.position, at),
                None,
                &still,
                |wait| timer.sleep(wait),
            )
            .await;
        while now(&self.guider).is_some() {}
        *self.health() = Health::default();
        // Refused before anything was sent to the mount: the target is still
        // where the sequence put it.
        let flipped = flipped.map_err(|refusal| refused(refusal.to_string()))?;
        self.adopted = None;
        if let Err(cause) = flipped.ended {
            self.held = None;
            return Err(Pause::FlipFailed(format!(
                "{cause}. The mount's state is unknown; the flip is not repeated"
            )));
        }
        // The reports show the east side. The pointing error differs between
        // the sides, so centering starts from a zero offset (`center_while`
        // begins with none), and its errors are not the flip's: the flip has
        // ended `done`, and the mount stays known (ADR 0026).
        self.held = None;
        let centered = self
            .centering
            .center_while(
                &*self.gate,
                camera,
                &self.solver,
                held.position,
                Some(PierSide::East),
                &self.centering_settings(),
                &mut || (go_on.lock().unwrap_or_else(PoisonError::into_inner))(),
            )
            .await;
        while now(&self.guider).is_some() {}
        *self.health() = Health::default();
        let centered = centered.map_err(|stopped| Pause::NotCentered(stopped.marked()))?;
        self.sides.insert(held.target.clone(), PierSide::East);
        self.held = Some(Held {
            target: held.target,
            position: held.position,
            interruptions: self.gate.interruptions(),
            moves: centered.moves,
        });
        Ok(())
    }

    fn take_centered(&mut self) -> Option<Centered> {
        self.centered.take()
    }

    fn pier_side(&self) -> Option<PierSide> {
        self.gate.pier_side_reading().settled().copied()
    }

    fn rest(&mut self) {
        // The cover goes on for what follows, so the star is expected to go.
        self.guiding = false;
        self.dither_due = false;
    }

    async fn point(
        &mut self,
        camera: &C,
        target: LightTarget<'_>,
        go_on: GoOn<'_>,
        timer: &impl Timer,
    ) -> Result<(), Pause> {
        if self.gate.cutoff_underway() {
            return Err(Pause::Refused(
                "the tracking cutoff has begun, and nothing more is sent".to_owned(),
            ));
        }
        if self.held.is_some()
            && let Some(why) = self.off_target()
        {
            self.held = None;
            self.approval = None;
            self.guiding = false;
            return Err(Pause::NotTracking(why));
        }
        // What arrived since the last step, if guiding is expected.
        if self.guiding {
            self.look(timer, true).await;
        }
        if let Some(pause) = <Self as Pointing<C>>::lost(self) {
            return Err(pause);
        }
        if let State::Unknown(cause) = self.gate.state() {
            self.approval = None;
            return Err(Pause::NotTracking(format!(
                "the mount's state is unknown: {cause}"
            )));
        }
        match self.gate.sync_data() {
            None => {
                return Err(Pause::Refused(
                    "the driver's sync data is not known".to_owned(),
                ));
            }
            Some(sync) if !sync.is_clear() && self.acknowledged.as_ref() != Some(&sync) => {
                return Err(Pause::SyncData(sync));
            }
            Some(_) => {}
        }
        if self
            .held
            .as_ref()
            .is_some_and(|held| held.target == target.name && held.position == target.position)
        {
            return Ok(());
        }
        let prediction = self.predict(target)?;
        let approval = self.approval.take().filter(|approval| {
            approval.target == target.name
                && approval.interruptions == self.gate.interruptions()
                && approval.moves == self.gate.moves()
                && prediction
                    .expected
                    .is_none_or(|expected| expected == approval.side)
        });
        let Some(approval) = approval else {
            self.asked = Some((target.name.to_owned(), prediction.expected));
            return Err(Pause::NeedsApproval {
                target: target.name.to_owned(),
                now: prediction.now,
                expected: prediction.expected,
                hour_angle_hours: prediction.hour_angle.hours().get(),
            });
        };
        // The go-to stops PHD2's capture first: what PHD2 says about that is
        // not a loss.
        self.held = None;
        self.adopted = None;
        self.guiding = false;
        self.dither_due = false;
        self.centered = None;
        let centering = self.centering_settings();
        let centered = self
            .centering
            .center_while(
                &*self.gate,
                camera,
                &self.solver,
                target.position,
                Some(approval.side),
                &centering,
                go_on,
            )
            .await;
        while now(&self.guider).is_some() {}
        *self.health() = Health::default();
        let centered = centered.map_err(|stopped| Pause::NotCentered(stopped.marked()))?;
        self.sides.insert(target.name.to_owned(), approval.side);
        self.held = Some(Held {
            target: target.name.to_owned(),
            position: target.position,
            interruptions: self.gate.interruptions(),
            // Not the count now: a command since the last solve is not ours.
            moves: centered.moves,
        });
        // What the journal records of it. Without a settled position there is
        // nothing to compare with after a restart, and none is recorded.
        self.centered = self
            .gate
            .position_reading()
            .settled()
            .copied()
            .map(|mount| Centered {
                target: target.name.to_owned(),
                position: target.position,
                mount,
            });
        Ok(())
    }

    fn lost(&self) -> Option<Pause> {
        let why = self.health().lost.clone()?;
        Some(self.lost_pause(&why))
    }

    async fn settle(&mut self, go_on: GoOn<'_>, timer: &impl Timer) -> Result<(), Pause> {
        let go_on = Mutex::new(go_on);
        let go_on = || (go_on.lock().unwrap_or_else(PoisonError::into_inner))().is_ok();
        if self.guiding {
            self.look(timer, true).await;
        }
        if let Some(pause) = <Self as Pointing<C>>::lost(self) {
            return Err(pause);
        }
        if let Some(why) = self.off_target() {
            return Err(Pause::NotTracking(why));
        }
        let gate = self.gate.clone();
        if !self.guiding {
            while now(&self.guider).is_some() {}
            let frames = self.guider.locked_frames();
            *self.health() = Health {
                frames,
                ..Health::default()
            };
            // Asked for without the guider's confirmation, a calibration is
            // only refused, and the offer is never made again.
            let recalibrate =
                self.recalibrate == Some(self.gate.stops()) && self.gate.recalibration_confirmed();
            let still = || self.health().lost.is_none() && go_on();
            let command = gate.guide_while(self.settings.settle, recalibrate, None, &still);
            let ended = Self::beside(self.monitor(None, false, timer), command).await;
            let ended = self.settled("guiding", ended);
            // The confirmation for a calibration is used up by an attempt.
            if ended.as_ref().err().is_none_or(|(_, sent)| *sent) {
                self.recalibrate = None;
            }
            ended.map_err(|(pause, _)| pause)?;
            self.guiding = true;
            self.dither_due = false;
            // From here the star has to stay.
            self.guider.restart_star_watch();
            self.health().locked.get_or_insert(timer.now());
        } else if self.dither_due {
            let still = || self.health().lost.is_none() && go_on();
            let command = gate.dither_while(
                self.settings.dither_pixels,
                self.settings.settle,
                None,
                &still,
            );
            let ended = Self::beside(self.monitor(None, true, timer), command).await;
            let ended = self.settled("dithering", ended);
            // A dither that may have moved the mount is not sent again.
            if ended.as_ref().err().is_none_or(|(_, sent)| *sent) {
                self.dither_due = false;
            }
            ended.map_err(|(pause, _)| pause)?;
        }
        self.look(timer, true).await;
        match <Self as Pointing<C>>::lost(self) {
            Some(pause) => Err(pause),
            None => Ok(()),
        }
    }

    fn fits(&self, position: Option<J2000>, seconds: f64) -> Result<Option<Fits>, Pause> {
        let Some(position) = position else {
            return Err(Pause::Refused("the target has no position".to_owned()));
        };
        let at = self
            .centering
            .time()
            .utc()
            .map_err(|why| Pause::Refused(format!("the time is not known: {why}")))?;
        budget::fits(
            &*self.gate,
            &self.settings.meridian,
            to_of_date(position, at),
            seconds,
            self.settings.exposure_margin,
        )
        .map(Some)
        .map_err(no_room)
    }

    fn calibration_fits(&self, seconds: f64) -> Result<Option<Fits>, Pause> {
        // The rule is for a known mount: an unknown one is not on a side
        // (ADR 0037). One that is stopped does not move toward the pier, and
        // the frame needs no tracking (ADR 0046).
        if let State::Unknown(_) | State::Known(Phase::Stopped) = self.gate.state() {
            return Ok(None);
        }
        budget::second_side_fits(
            &*self.gate,
            &self.settings.meridian,
            seconds,
            self.settings.exposure_margin,
        )
        .map_err(no_room)
    }

    async fn limit_reached(&mut self, timer: &impl Timer) -> Option<Pause> {
        let unsaid = || {
            self.gate
                .cutoff_report()
                .filter(|cut| cut.side == PierSide::East && cut.number > self.said_cutoff)
        };
        let began = timer.now();
        let mut cut = unsaid()?;
        // The lead holds the cutoff's steps. One whose mount is unknown may
        // never end.
        while cut.tracking_off == TrackingOff::Pending
            && matches!(self.gate.state(), State::Known(_))
            && timer.now().saturating_duration_since(began) < self.settings.meridian.lead()
        {
            timer.sleep(self.poll).await;
            cut = unsaid()?;
        }
        self.said_cutoff = cut.number;
        Some(Pause::SecondSideLimit(
            self.gate.cutoff_said().unwrap_or(cut),
        ))
    }

    fn ready(&self) -> Result<(), String> {
        if let Some(why) = &self.health().lost {
            return Err(format!("the guider is lost: {why}"));
        }
        if self.gate.cutoff_underway() {
            return Err("the tracking cutoff has begun".to_owned());
        }
        if let Some(why) = self.off_target() {
            return Err(why);
        }
        self.health().sent = true;
        Ok(())
    }

    async fn watch<W: Future + Send>(
        &self,
        journal: &Journal,
        exposure: Watched,
        timer: &impl Timer,
        work: W,
    ) -> W::Output
    where
        W::Output: Send,
    {
        {
            let mut health = self.health();
            health.sent = false;
            health.marks.clear();
            health.star_gone = None;
        }
        let monitor = self.monitor(Some((journal, exposure)), true, timer);
        Self::beside(monitor, work).await
    }

    async fn after(
        &mut self,
        journal: &Journal,
        exposure: Watched,
        saved: bool,
        block: usize,
        dither_every: u32,
        timer: &impl Timer,
    ) -> Result<(), Pause> {
        self.look(timer, true).await;
        let off = self.off_target();
        if let Some(why) = off {
            self.health().mount_off(why);
        }
        self.mark(journal, exposure).await;
        if saved {
            let count = self.lights.entry(block).or_default();
            *count = count.saturating_add(1);
            if dither_every > 0 && count.is_multiple_of(dither_every) {
                self.dither_due = true;
            }
        }
        let mount = self.health().mount.take();
        if let Some(pause) = <Self as Pointing<C>>::lost(self) {
            return Err(pause);
        }
        match mount {
            Some(why) => {
                self.held = None;
                self.approval = None;
                self.guiding = false;
                Err(Pause::NotTracking(why))
            }
            None => Ok(()),
        }
    }
}

impl<M, J, S, K, GC, GS, Sol, A, Tm, Watch> Pointed<M, J, S, K, GC, GS, Sol, A, Tm, Watch>
where
    M: MountControl,
    J: IntentJournal,
    S: MountStatus,
    K: Clock,
    GC: GuiderControl,
    GS: GuiderStatus,
    Sol: Solver,
    A: Aside,
    Tm: Time,
    Watch: GuiderStatus,
{
    /// The target a flip goes to: the one this run centered, or else the one
    /// the journal recorded and the operator's confirmation adopted.
    fn flip_held(&self) -> Option<&Held> {
        self.held.as_ref().or(self.adopted.as_ref())
    }

    /// What a go-to to the target would do, or why the sequence does not make
    /// one. A go-to that would be the meridian flip of a target being imaged
    /// is the flip step's (ADR 0011).
    fn predict(&self, target: LightTarget<'_>) -> Result<Prediction, Pause> {
        let at = self
            .centering
            .time()
            .utc()
            .map_err(|why| Pause::Refused(format!("the time is not known: {why}")))?;
        let flip = || {
            Pause::FlipNeeded(format!(
                "{} is at or past the meridian with the mount on the west side: only the \
                 meridian flip step moves to it",
                target.name
            ))
        };
        let prediction = match goto::predict(&*self.gate, target.position, at) {
            Ok(prediction) => prediction,
            Err(Refusal::Goto(GotoRefusal::WouldFlip { .. })) => return Err(flip()),
            Err(refusal) => return Err(Pause::Refused(refusal.to_string())),
        };
        let side = self.sides.get(target.name).copied();
        let imaged_west = match side.or(target.recorded_side) {
            Some(side) => side == PierSide::West,
            // Imaged before this run, on a side that is not recorded.
            None => target.imaged,
        };
        let past = prediction.hour_angle.hours().get() >= -prediction.margin.get();
        if imaged_west && past && prediction.now == PierSide::West {
            return Err(flip());
        }
        Ok(prediction)
    }
}

fn no_room(refusal: Refusal) -> Pause {
    match refusal {
        Refusal::NoRoom(why) => Pause::NoRoom(why),
        other => Pause::Refused(other.to_string()),
    }
}

/// The next event, if one has already arrived. It waits for nothing.
fn now(guider: &impl GuiderStatus) -> Option<GuiderEvent> {
    let mut next = pin!(guider.next_event());
    match next.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(event) => Some(event),
        Poll::Pending => None,
    }
}
