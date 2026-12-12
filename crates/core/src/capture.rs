//! One light frame: from the camera's reports to a committed file.
//!
//! Before anything is sent, the camera and the wheel must report what the file
//! needs, and the volume must have room. Then the filter is selected, unless
//! the wheel reports the slot already, the exposure's `step_intent` is
//! synced, the exposure is sent with the frame's sink, and the commit says
//! whether the frame is saved.
//!
//! Once a command may have been sent, anything but a saved frame from a camera
//! that reports success stops the path: it sends nothing more. The reason is
//! held in memory, since the journal or the disk may be what failed.
//!
//! The operator's Stop ([`Capture::set_stop`]) is looked at again once a
//! step's `step_intent` is synced, right before its command is sent: the sync
//! and what came before it take time. A command it holds back is recorded as
//! failed, and the path goes on.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::future::Future;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;
use std::thread;
use std::time::Instant;

use crate::budget::Fits;
use crate::stop::StopSignal;
use postvorta_fits::{Bayer, BayerPattern, Expected, Kind, Text};
use postvorta_model::{
    Camera, CameraReport, CoolerSetting, ExposureRequest, FilterWheel, FilterWheelReport, FrameId,
    FrameType, Intent, IntentJournal, Link, Outcome, PierSide, Reading, Step, StepId, StepResult,
    Why, for_operator,
};
use postvorta_store::commit::{Cause, Frames, NotSaved, Saved};
use postvorta_store::journal::Journal;
use postvorta_store::reconcile::{FrameReport, Status};

/// Runs work that blocks on a thread that may block, never on the async
/// executor's (ADR 0030). The binary supplies it.
pub trait Aside: Send + Sync + 'static {
    /// `None` if the work did not finish.
    fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> impl Future<Output = Option<T>> + Send;
}

/// One planned light frame and how to take it.
#[derive(Clone, Debug, PartialEq)]
pub struct Light {
    pub frame: FrameId,
    /// The target's name.
    pub target: String,
    pub filter_slot: u32,
    pub seconds: f64,
    pub gain: i32,
    pub offset: i32,
}

/// What one planned frame is of.
#[derive(Clone, Debug, PartialEq)]
pub enum Subject {
    /// `filter_slot` is `None` on a path with no filter wheel: the wheel is
    /// then never asked for anything and the file says no filter.
    Light {
        target: String,
        filter_slot: Option<u32>,
    },
    /// Taken with whatever the wheel is at: a dark has no filter.
    Dark,
    Bias,
}

/// One planned frame of any type and how to take it.
#[derive(Clone, Debug, PartialEq)]
pub struct Shot {
    pub frame: FrameId,
    pub subject: Subject,
    /// For a bias, the camera's shortest time, which the base driver takes
    /// whatever is asked (the delivered header must say the same).
    pub seconds: f64,
    pub gain: i32,
    pub offset: i32,
    /// The cooling target the plan sets, written to the file's `SET-TEMP`
    /// and into the calibration folder's name.
    pub set_temperature_celsius: Option<f64>,
}

impl From<&Light> for Shot {
    fn from(light: &Light) -> Self {
        Self {
            frame: light.frame,
            subject: Subject::Light {
                target: light.target.clone(),
                filter_slot: Some(light.filter_slot),
            },
            seconds: light.seconds,
            gain: light.gain,
            offset: light.offset,
            // `Capture::light` sets no cooling target.
            set_temperature_celsius: None,
        }
    }
}

/// What the session's journal already says about its frames.
#[derive(Clone, Debug, Default)]
pub struct History {
    planned: BTreeSet<FrameId>,
    /// The highest attempt number used at each frame.
    attempts: BTreeMap<FrameId, u32>,
    saved: BTreeSet<FrameId>,
}

impl History {
    /// A new session with these planned frames.
    pub fn new(planned: impl IntoIterator<Item = FrameId>) -> Self {
        Self {
            planned: planned.into_iter().collect(),
            ..Self::default()
        }
    }

    /// A session that was reconciled.
    pub fn resumed(planned: impl IntoIterator<Item = FrameId>, found: &[FrameReport]) -> Self {
        let mut history = Self::new(planned);
        for report in found {
            let highest = history.attempts.entry(report.frame).or_default();
            *highest = report.attempt.max(*highest);
            if matches!(report.status, Status::Saved { .. }) {
                history.saved.insert(report.frame);
            }
        }
        history
    }

    /// Notes that `attempt` was used at `frame` though the frame has no report
    /// of its own (a finding is open or accepted), so that the next attempt
    /// gets a number that was not used.
    pub fn used(mut self, frame: FrameId, attempt: u32) -> Self {
        let highest = self.attempts.entry(frame).or_default();
        *highest = attempt.max(*highest);
        self
    }

    /// Whether the frame is one of the session's planned frames.
    pub fn is_planned(&self, frame: FrameId) -> bool {
        self.planned.contains(&frame)
    }

    /// How many frames the session plans.
    pub fn planned_count(&self) -> usize {
        self.planned.len()
    }

    /// Whether the frame is saved.
    pub fn is_saved(&self, frame: FrameId) -> bool {
        self.saved.contains(&frame)
    }

    /// How many attempts were used at the frame.
    pub fn attempts(&self, frame: FrameId) -> u32 {
        self.attempts.get(&frame).copied().unwrap_or(0)
    }
}

/// Why there is no saved frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptureError {
    /// No command was sent. It may be asked for again once the reason is gone.
    Refused(String),
    /// The path has stopped and sends nothing more.
    Stopped(String),
}

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(why) => write!(f, "no exposure was started: {}", for_operator(why)),
            Self::Stopped(why) => write!(f, "capture stopped: {}", for_operator(why)),
        }
    }
}

impl std::error::Error for CaptureError {}

fn said(outcome: &Outcome) -> &str {
    match outcome {
        Outcome::Done => "done",
        Outcome::Refused(why) | Outcome::Failed(why) | Outcome::Unknown(why) => why,
    }
}

/// What the camera's answer adds to why the frame was not saved. A sink that
/// failed hands its reason to the camera, and a camera that failed hands its
/// own to the sink, so the answer can end in what the commit already says.
/// `None` if that is all it holds.
fn unsaid<'a>(camera: &'a str, not_saved: &NotSaved) -> Option<&'a str> {
    let whole = not_saved.to_string();
    let delivery = match &not_saved.cause {
        Cause::Delivery(reason) => Some(reason.as_str()),
        _ => None,
    };
    for said in [Some(whole.as_str()), delivery].into_iter().flatten() {
        if camera == said {
            return None;
        }
        if let Some(rest) = camera
            .strip_suffix(said)
            .and_then(|rest| rest.strip_suffix(": "))
        {
            return Some(rest);
        }
    }
    Some(camera)
}

fn result_of(outcome: &Outcome) -> StepResult {
    match outcome {
        Outcome::Done => StepResult::Done,
        // A refused command was not sent.
        Outcome::Refused(_) | Outcome::Failed(_) => StepResult::Failed,
        Outcome::Unknown(_) => StepResult::Unknown,
    }
}

/// The camera's filter array. The INDI base driver defines it on connecting
/// only for a camera that has one (docs/05-fits.md, section 2), so one never
/// reported by a connected camera means mono. Anything else that is not a
/// value is unknown.
fn filter_array(report: &CameraReport) -> Result<Option<Bayer>, String> {
    let Some(found) = report.bayer.settled() else {
        return match report.bayer {
            Reading::Unknown(Why::NeverReported) => Ok(None),
            _ => Err("whether the camera has a color filter array is unknown".to_owned()),
        };
    };
    let pattern = BayerPattern::from_name(&found.pattern)
        .ok_or("the camera reports a color filter array that is not supported")?;
    Ok(Some(Bayer {
        pattern,
        x_offset: found.x_offset,
        y_offset: found.y_offset,
    }))
}

/// What a [`Capture`] holds. It is dropped on a thread of its own: the
/// journal's writer thread is joined when the last holder of the journal lets
/// go, and that blocks while an append is stalled. A holder dropped on an
/// executor thread, or by a caller that stopped waiting, must not stall it
/// (ADR 0030).
struct OffThread<T: Send + 'static>(Option<T>);

impl<T: Send + 'static> Deref for OffThread<T> {
    type Target = T;

    fn deref(&self) -> &T {
        match &self.0 {
            Some(held) => held,
            None => unreachable!("only dropping takes it"),
        }
    }
}

impl<T: Send + 'static> DerefMut for OffThread<T> {
    fn deref_mut(&mut self) -> &mut T {
        match &mut self.0 {
            Some(held) => held,
            None => unreachable!("only dropping takes it"),
        }
    }
}

impl<T: Send + 'static> Drop for OffThread<T> {
    fn drop(&mut self) {
        if let Some(held) = self.0.take() {
            // If no thread can be made, the closure is dropped here instead.
            let _ = thread::Builder::new()
                .name("teardown".into())
                .spawn(move || drop(held));
        }
    }
}

struct Parts<C, W, A> {
    journal: Arc<Journal>,
    frames: Arc<Frames>,
    camera: C,
    wheel: W,
    aside: A,
    history: History,
    stopped: Option<String>,
    stop: StopSignal,
    /// Mark the frame about to be taken if Stop is pressed while it is
    /// exposed.
    mark_stop: bool,
    /// The side of the pier to record with the next exposure.
    pier_side: Option<PierSide>,
    /// Told of each frame once it is saved.
    on_saved: Option<Told>,
}

/// What is called with each frame once it is saved.
type Told = Arc<dyn Fn(&Saved) + Send + Sync>;

/// Takes the frames of one session, one at a time. The camera and the wheel
/// must have passed their role checks. Dropping it hands the journal, the
/// commit and the devices to a thread of its own.
pub struct Capture<C: Camera + 'static, W: FilterWheel + 'static, A: Aside> {
    parts: OffThread<Parts<C, W, A>>,
}

/// A filter wheel that is not there, for a path with no wheel: lights then
/// have no filter slot and nothing is ever asked of it.
pub struct NoWheel;

impl FilterWheel for NoWheel {
    fn report(&self) -> FilterWheelReport {
        let never = Why::NeverReported;
        FilterWheelReport {
            connection: Reading::Unknown(never),
            serial: Reading::Unknown(never),
            slot: Reading::Unknown(never),
            slot_names: Reading::Unknown(never),
        }
    }

    async fn connect(&self) -> Outcome {
        Outcome::Refused("there is no filter wheel".to_owned())
    }

    async fn disconnect(&self) -> Outcome {
        Outcome::Refused("there is no filter wheel".to_owned())
    }

    async fn select(&self, _slot: u32) -> Outcome {
        Outcome::Refused("there is no filter wheel".to_owned())
    }

    fn absent_by_configuration(&self) -> bool {
        true
    }
}

impl<C: Camera + 'static, W: FilterWheel + 'static, A: Aside> Capture<C, W, A> {
    /// `frames` is what the frames are committed through; the session's
    /// unclaimed images are kept through the same one.
    pub fn new(
        journal: Arc<Journal>,
        frames: Arc<Frames>,
        history: History,
        camera: C,
        wheel: W,
        aside: A,
    ) -> Self {
        Self {
            parts: OffThread(Some(Parts {
                frames,
                journal,
                camera,
                wheel,
                aside,
                history,
                stopped: None,
                stop: StopSignal::default(),
                mark_stop: false,
                pier_side: None,
                on_saved: None,
            })),
        }
    }

    /// The camera, for what else needs it between frames, such as the
    /// centering exposure ([`crate::center`]).
    pub fn camera(&self) -> &C {
        &self.parts.camera
    }

    /// The session's journal, for a record the capture path does not write
    /// itself.
    pub fn journal(&self) -> Arc<Journal> {
        self.parts.journal.clone()
    }

    /// Gives the path the operator's Stop. Once it is pressed, no filter move
    /// and no cooler command is sent, and the call that would have sent one is
    /// [`CaptureError::Refused`].
    pub fn set_stop(&mut self, stop: StopSignal) {
        self.parts.stop = stop;
    }

    /// Whether the next frames are marked when Stop is pressed while they are
    /// exposed: the lights of a rig whose mount and PHD2 the Stop reaches
    /// (ADR 0045).
    pub(crate) fn mark_stop(&mut self, mark: bool) {
        self.parts.mark_stop = mark;
    }

    /// The side of the pier that the next frame's exposure intent records. It
    /// is used once.
    pub(crate) fn record_pier_side(&mut self, side: Option<PierSide>) {
        self.parts.pier_side = side;
    }

    /// Has `told` called with each frame once it is saved: after the commit
    /// and the journal record, never before. It runs on the capture path, so
    /// it must not wait for anything, a client least of all (rule 4 of
    /// docs/charter.md); it may hand the frame to another thread.
    pub fn on_saved(&mut self, told: impl Fn(&Saved) + Send + Sync + 'static) {
        self.parts.on_saved = Some(Arc::new(told));
    }

    /// Why the path has stopped, if it has.
    pub fn stopped(&self) -> Option<&str> {
        self.parts.stopped.as_deref()
    }

    /// What the camera reports now.
    pub fn camera_report(&self) -> CameraReport {
        self.parts.camera.report()
    }

    /// Whether the rig has no wheel by its configuration.
    pub fn wheel_absent(&self) -> bool {
        self.parts.wheel.absent_by_configuration()
    }

    /// What the wheel reports now.
    pub fn wheel_report(&self) -> FilterWheelReport {
        self.parts.wheel.report()
    }

    /// Notes that an attempt was used at a frame that has no report of its
    /// own, so that the next attempt gets a number that was not used.
    pub fn note_attempt(&mut self, frame: FrameId, attempt: u32) {
        let history = std::mem::take(&mut self.parts.history);
        self.parts.history = history.used(frame, attempt);
    }

    /// What the journal says about the frames, with this run's.
    pub fn history(&self) -> &History {
        &self.parts.history
    }

    /// Takes one planned light frame as a new attempt. `Ok` means the frame is
    /// saved; [`Capture::stopped`] then says whether anything after the commit
    /// stopped the path.
    pub async fn light(&mut self, light: &Light) -> Result<Saved, CaptureError> {
        self.take(&Shot::from(light)).await
    }

    /// As [`Capture::light`], for an exposure that [`crate::budget::fits`]
    /// found room for before the cutoff. The proof is for one length: another
    /// exposure is refused, with nothing sent.
    ///
    /// The filter move and the journal sync take time, so the proof expires:
    /// `now` is read again right before the exposure is sent, and by the
    /// camera adapter at the last point before the command is queued, after
    /// its settings are confirmed. An exposure that can no longer end before
    /// the cutoff is not sent, its step is recorded as failed, and the call
    /// is [`CaptureError::Refused`].
    pub async fn light_fitting(
        &mut self,
        light: &Light,
        fits: Fits,
        now: impl Fn() -> Instant + Send + Sync,
    ) -> Result<Saved, CaptureError> {
        self.take_fitting(&Shot::from(light), fits, now, |_| Ok(()))
            .await
    }

    /// [`Capture::take_checked`] for an exposure that
    /// [`crate::budget::fits`] found room for, as [`Capture::light_fitting`]
    /// describes: `ready` and the time left are both looked at.
    pub async fn take_fitting(
        &mut self,
        shot: &Shot,
        fits: Fits,
        now: impl Fn() -> Instant + Send + Sync,
        mut ready: impl FnMut(&CameraReport) -> Result<(), String> + Send,
    ) -> Result<Saved, CaptureError> {
        if fits.seconds() != shot.seconds {
            return Err(CaptureError::Refused(
                "the time budget was checked for an exposure of another length".to_owned(),
            ));
        }
        let start_by = fits.start_by();
        self.take_checked(shot, move |report| {
            if now() > start_by {
                return Err("the time before the tracking cutoff ran out".to_owned());
            }
            ready(report)
        })
        .await
    }

    /// Sets the cooler's target: intent, command, outcome. Nothing is sent
    /// while the path has stopped, after a Stop, or while the camera is not
    /// reported connected.
    /// Anything but `Done` stops the path.
    pub async fn cool(&mut self, target_celsius: f64) -> Result<(), CaptureError> {
        if let Some(why) = &self.parts.stopped {
            return Err(CaptureError::Stopped(why.clone()));
        }
        if self.parts.camera.report().connection.settled() != Some(&Link::Connected) {
            return Err(CaptureError::Refused(
                "the camera is not reported connected".to_owned(),
            ));
        }
        let setting = CoolerSetting::TargetCelsius(target_celsius);
        // From here a command may be sent.
        self.parts.stopped = Some("the cooler command was left unfinished".to_owned());
        let (step, written) = self.parts.journal.step_intent(Intent {
            step: Step::Cooler(setting),
            command_id: None,
            cutoff: false,
        });
        if let Err(error) = written.await {
            return Err(self.stop(error.to_string()));
        }
        self.unless_stop(step).await?;
        let outcome = self.parts.camera.set_cooler(setting).await;
        let reported = match &outcome {
            Outcome::Done => "the camera reported the cooler target".to_owned(),
            other => said(other).to_owned(),
        };
        let recorded = self
            .parts
            .journal
            .step_outcome(step, result_of(&outcome), &reported)
            .await;
        if outcome != Outcome::Done {
            return Err(self.stop(format!("setting the cooler: {reported}")));
        }
        match recorded {
            Ok(()) => {
                self.parts.stopped = None;
                Ok(())
            }
            Err(error) => Err(self.stop(error.to_string())),
        }
    }

    /// Takes one planned frame, of any type, as a new attempt. `Ok` means the
    /// frame is saved.
    pub async fn take(&mut self, shot: &Shot) -> Result<Saved, CaptureError> {
        self.take_checked(shot, |_| Ok(())).await
    }

    /// [`Capture::take`], with a last look before the exposure is sent: after
    /// the wheel has moved and the exposure's intent is written, `ready` is
    /// given what the camera reports now. An `Err` sends no exposure: the
    /// step is recorded as failed, nothing is outstanding, and the call is
    /// [`CaptureError::Refused`] with that reason, to be asked for again.
    pub async fn take_checked(
        &mut self,
        shot: &Shot,
        mut ready: impl FnMut(&CameraReport) -> Result<(), String> + Send,
    ) -> Result<Saved, CaptureError> {
        use CaptureError::Refused;
        // Taken first, so that a refused frame leaves none for another.
        let pier_side = self.parts.pier_side.take();
        if let Some(why) = &self.parts.stopped {
            return Err(CaptureError::Stopped(why.clone()));
        }
        let frame = shot.frame;
        if !self.parts.history.planned.contains(&frame) {
            return Err(Refused(format!("{frame} is not a planned frame")));
        }
        if self.parts.history.saved.contains(&frame) {
            return Err(Refused(format!("{frame} is already saved")));
        }
        let attempt = match self.parts.history.attempts.get(&frame) {
            Some(used) => used
                .checked_add(1)
                .ok_or_else(|| Refused(format!("{frame} has no attempt number left")))?,
            None => 1,
        };
        let expected = self.expected(shot).map_err(Refused)?;

        // Before any command: the free-space preflight is part of this.
        let (frames, wanted) = (self.parts.frames.clone(), expected.clone());
        let (mut sink, commit) = self
            .parts
            .aside
            .run(move || frames.receive(frame, attempt, wanted))
            .await
            .ok_or_else(|| Refused("the commit could not be prepared".to_owned()))?
            .map_err(|refusal| Refused(refusal.to_string()))?;

        if self.parts.mark_stop {
            // No exposure is sent once Stop is pressed, so a press seen at the
            // commit came while this one was under way.
            let stop = self.parts.stop.clone();
            sink.mark_if_stopped(move || stop.stop_pressed());
        }

        // From here a command may be sent. A caller that stops waiting leaves
        // the path stopped.
        self.parts.stopped = Some(format!("the capture of {frame} was left unfinished"));
        let slot = match &shot.subject {
            Subject::Light { filter_slot, .. } => *filter_slot,
            Subject::Dark | Subject::Bias => None,
        };
        if let Some(slot) = slot {
            // The wheel is moved only if it does not report the slot already:
            // a busy, unknown or other reading moves it.
            if self.parts.wheel.report().slot.settled() != Some(&slot) {
                self.select(slot).await?;
            }
            // Whether the wheel moved or not, everything is looked at again.
            match self.expected(shot) {
                Ok(now) if now == expected => {}
                Ok(_) => return Err(self.stop("what the camera or the wheel reports changed")),
                Err(why) => return Err(self.stop(why)),
            }
            if self.parts.wheel.report().slot.settled() != Some(&slot) {
                return Err(self.stop("the filter wheel does not report the selected slot"));
            }
        }

        let request = ExposureRequest {
            frame_type: match shot.subject {
                Subject::Light { .. } => FrameType::Light,
                Subject::Dark => FrameType::Dark,
                Subject::Bias => FrameType::Bias,
            },
            seconds: shot.seconds,
            gain: shot.gain,
            offset: shot.offset,
        };
        self.parts.history.attempts.insert(frame, attempt);
        let (step, written) = self.parts.journal.step_intent(Intent {
            step: Step::Exposure {
                frame,
                attempt,
                request,
                pier_side,
            },
            command_id: None,
            cutoff: false,
        });
        if let Err(error) = written.await {
            return Err(self.stop(error.to_string()));
        }
        // Everything awaited so far took time: the camera is looked at once
        // more, right before the command, and the adapter looks again at the
        // last point before it sends, after its own settings.
        let mut late: Option<String> = None;
        let mut early = ready(&self.parts.camera.report()).err();
        let outcome = if early.is_some() {
            None
        } else {
            let look =
                |report: &CameraReport| ready(report).inspect_err(|why| late = Some(why.clone()));
            Some(self.parts.camera.expose_when(request, sink, look).await)
        };
        if let Some(why) = early.take().or(late)
            && outcome.as_ref().is_none_or(|o| *o != Outcome::Done)
        {
            return Err(self.not_sent(step, why).await);
        }
        let Some(outcome) = outcome else {
            return Err(self.stop("the exposure was not started"));
        };
        // Whatever the camera said, the commit says what is on disk.
        let committed = commit.await;
        let reported = match &outcome {
            Outcome::Done => "the image was delivered",
            other => said(other),
        };
        let recorded = self
            .parts
            .journal
            .step_outcome(step, result_of(&outcome), reported)
            .await;

        let mut why: Vec<String> = Vec::new();
        if let Err(not_saved) = &committed {
            why.push(not_saved.to_string());
        }
        if outcome != Outcome::Done {
            let camera = match &committed {
                Err(not_saved) => unsaid(said(&outcome), not_saved),
                Ok(_) => Some(said(&outcome)),
            };
            why.extend(camera.map(|camera| format!("the camera: {camera}")));
        }
        if let Err(error) = recorded {
            why.push(error.to_string());
        }
        self.parts.stopped = (!why.is_empty()).then(|| why.join("; "));
        match committed {
            Ok(saved) => {
                self.parts.history.saved.insert(frame);
                if let Some(told) = &self.parts.on_saved {
                    told(&saved);
                }
                Ok(saved)
            }
            Err(_) => Err(CaptureError::Stopped(why.join("; "))),
        }
    }

    /// Holds back the command of `step` if Stop was pressed.
    async fn unless_stop(&mut self, step: StepId) -> Result<(), CaptureError> {
        if self.parts.stop.pressed() {
            let why = "the operator pressed Stop".to_owned();
            return Err(self.not_sent(step, why).await);
        }
        Ok(())
    }

    /// Records that the command of `step` was not sent: nothing is
    /// outstanding, so the path goes on if that could be written.
    async fn not_sent(&mut self, step: StepId, why: String) -> CaptureError {
        let reported = format!("not sent: {why}");
        let recorded = self
            .parts
            .journal
            .step_outcome(step, StepResult::Failed, &reported)
            .await;
        match recorded {
            Ok(()) => {
                self.parts.stopped = None;
                CaptureError::Refused(why)
            }
            Err(error) => self.stop(error.to_string()),
        }
    }

    fn stop(&mut self, why: impl Into<String>) -> CaptureError {
        let why = why.into();
        self.parts.stopped = Some(why.clone());
        CaptureError::Stopped(why)
    }

    /// What the delivered file must say, from the request and what the devices
    /// report now. An error means no exposure may start.
    fn expected(&self, shot: &Shot) -> Result<Expected, String> {
        let camera = self.parts.camera.report();
        if camera.connection.settled() != Some(&Link::Connected) {
            return Err("the camera is not reported connected".to_owned());
        }
        camera
            .ready_to_expose()
            .map_err(|blocked| blocked.to_string())?;
        let size = camera
            .size
            .settled()
            .ok_or("the sensor's size is unknown")?;
        let text = |what: &str, value: &str| {
            Text::new(value).map_err(|error| format!("the {what} is {error}"))
        };
        let kind = match &shot.subject {
            Subject::Light {
                target,
                filter_slot,
            } => {
                let filter = match filter_slot {
                    Some(slot) => Some(text("filter's name", &self.filter_name(*slot)?)?),
                    None => None,
                };
                Kind::Light {
                    filter,
                    object: text("target's name", target)?,
                }
            }
            Subject::Dark => Kind::Dark,
            Subject::Bias => Kind::Bias,
        };
        Ok(Expected {
            kind,
            exposure_seconds: shot.seconds,
            gain: shot.gain,
            offset: shot.offset,
            width: size.width,
            height: size.height,
            bayer: filter_array(&camera)?,
            set_temperature_celsius: shot.set_temperature_celsius,
            software_version: text("version", env!("CARGO_PKG_VERSION"))?,
            frame_id: text("frame ID", &shot.frame.to_string())?,
            session_id: text("session ID", &shot.frame.session().to_string())?,
        })
    }

    /// The name of a wheel slot, if the wheel reports it and is ready.
    fn filter_name(&self, slot: u32) -> Result<String, String> {
        let wheel = self.parts.wheel.report();
        if wheel.connection.settled() != Some(&Link::Connected) {
            return Err("the filter wheel is not reported connected".to_owned());
        }
        // A wheel that has not said where it is may still answer for that,
        // which a move sent now would take for its own answer.
        if wheel.slot.settled().is_none() {
            return Err("the filter wheel's position is unknown, or it is moving".to_owned());
        }
        let names = wheel
            .slot_names
            .settled()
            .ok_or("the filter wheel's slots are unknown")?;
        (slot as usize)
            .checked_sub(1)
            .and_then(|index| names.get(index))
            .filter(|name| !name.trim().is_empty())
            .cloned()
            .ok_or_else(|| format!("the filter wheel has no named slot {slot}"))
    }

    /// The filter step: intent, command, outcome.
    async fn select(&mut self, slot: u32) -> Result<(), CaptureError> {
        let (step, written) = self.parts.journal.step_intent(Intent {
            step: Step::Filter { slot },
            command_id: None,
            cutoff: false,
        });
        if let Err(error) = written.await {
            return Err(self.stop(error.to_string()));
        }
        self.unless_stop(step).await?;
        let outcome = self.parts.wheel.select(slot).await;
        let reported = match &outcome {
            Outcome::Done => format!("the filter wheel reported slot {slot}"),
            other => said(other).to_owned(),
        };
        let recorded = self
            .parts
            .journal
            .step_outcome(step, result_of(&outcome), &reported)
            .await;
        if outcome != Outcome::Done {
            return Err(self.stop(format!("selecting filter slot {slot}: {reported}")));
        }
        recorded.map_err(|error| self.stop(error.to_string()))
    }
}
