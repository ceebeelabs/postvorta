//! One light frame: from the camera's reports to a committed file.
//!
//! Before anything is sent, the camera and the wheel must report what the file
//! needs, and the volume must have room. Then the filter is selected, the
//! exposure's `step_intent` is synced, the exposure is sent with the frame's
//! sink, and the commit says whether the frame is saved.
//!
//! Once a command may have been sent, anything but a saved frame from a camera
//! that reports success stops the path: it sends nothing more. The reason is
//! held in memory, since the journal or the disk may be what failed.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::Instant;

use crate::budget::Fits;
use postvorta_fits::{Bayer, BayerPattern, Expected, Kind, Text};
use postvorta_model::{
    Camera, CameraReport, ExposureRequest, FilterWheel, FrameId, FrameType, Intent, IntentJournal,
    Link, Outcome, Reading, Step, StepResult, Why,
};
use postvorta_store::commit::{Frames, Saved};
use postvorta_store::journal::Journal;
use postvorta_store::reconcile::{FrameReport, Status};

/// Runs work that blocks on a thread that may block, never on the async
/// executor's (ADR 0030). The binary supplies it.
pub trait Aside: Send + Sync {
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
            Self::Refused(why) => write!(f, "no exposure was started: {why}"),
            Self::Stopped(why) => write!(f, "capture stopped: {why}"),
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

/// Takes the light frames of one session, one at a time. The camera and the
/// wheel must have passed their role checks.
pub struct Capture<C, W, A> {
    journal: Arc<Journal>,
    frames: Arc<Frames>,
    camera: C,
    wheel: W,
    aside: A,
    history: History,
    stopped: Option<String>,
}

impl<C: Camera, W: FilterWheel, A: Aside> Capture<C, W, A> {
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
            frames,
            journal,
            camera,
            wheel,
            aside,
            history,
            stopped: None,
        }
    }

    /// The camera, for what else needs it between frames, such as the
    /// centering exposure ([`crate::center`]).
    pub fn camera(&self) -> &C {
        &self.camera
    }

    /// Why the path has stopped, if it has.
    pub fn stopped(&self) -> Option<&str> {
        self.stopped.as_deref()
    }

    /// As [`Capture::light`], for an exposure that [`crate::budget::fits`]
    /// found room for before the cutoff. The proof is for one length: another
    /// exposure is refused, with nothing sent.
    ///
    /// The filter move and the journal sync take time, so the proof expires:
    /// right before the exposure is sent, `now` is read again, and an
    /// exposure that can no longer end before the cutoff is not sent (the
    /// path then stops, as for any step that ends before its command).
    pub async fn light_fitting(
        &mut self,
        light: &Light,
        fits: Fits,
        now: impl Fn() -> Instant + Send + Sync,
    ) -> Result<Saved, CaptureError> {
        if fits.seconds() != light.seconds {
            return Err(CaptureError::Refused(
                "the time budget was checked for an exposure of another length".to_owned(),
            ));
        }
        self.take(light, Some((fits.start_by(), &now))).await
    }

    /// Takes one planned light frame as a new attempt. `Ok` means the frame is
    /// saved; [`Capture::stopped`] then says whether anything after the commit
    /// stopped the path.
    pub async fn light(&mut self, light: &Light) -> Result<Saved, CaptureError> {
        self.take(light, None).await
    }

    /// `limit`: the latest moment the exposure may be sent, if there is one,
    /// and the clock to compare it with.
    async fn take(
        &mut self,
        light: &Light,
        limit: Option<(Option<Instant>, &(dyn Fn() -> Instant + Send + Sync))>,
    ) -> Result<Saved, CaptureError> {
        use CaptureError::Refused;
        if let Some(why) = &self.stopped {
            return Err(CaptureError::Stopped(why.clone()));
        }
        let frame = light.frame;
        if !self.history.planned.contains(&frame) {
            return Err(Refused(format!("{frame} is not a planned frame")));
        }
        if self.history.saved.contains(&frame) {
            return Err(Refused(format!("{frame} is already saved")));
        }
        let attempt = match self.history.attempts.get(&frame) {
            Some(used) => used
                .checked_add(1)
                .ok_or_else(|| Refused(format!("{frame} has no attempt number left")))?,
            None => 1,
        };
        let expected = self.expected(light).map_err(Refused)?;

        // Before any command: the free-space preflight is part of this.
        let (frames, wanted) = (self.frames.clone(), expected.clone());
        let (sink, commit) = self
            .aside
            .run(move || frames.receive(frame, attempt, wanted))
            .await
            .ok_or_else(|| Refused("the commit could not be prepared".to_owned()))?
            .map_err(|refusal| Refused(refusal.to_string()))?;

        // From here a command may be sent. A caller that stops waiting leaves
        // the path stopped.
        self.stopped = Some(format!("the capture of {frame} was left unfinished"));
        self.select(light.filter_slot).await?;
        // The wheel's move took time: everything is looked at again.
        match self.expected(light) {
            Ok(now) if now == expected => {}
            Ok(_) => return Err(self.stop("what the camera or the wheel reports changed")),
            Err(why) => return Err(self.stop(why)),
        }
        if self.wheel.report().slot.settled() != Some(&light.filter_slot) {
            return Err(self.stop("the filter wheel does not report the selected slot"));
        }

        let request = ExposureRequest {
            frame_type: FrameType::Light,
            seconds: light.seconds,
            gain: light.gain,
            offset: light.offset,
        };
        self.history.attempts.insert(frame, attempt);
        let (step, written) = self.journal.step_intent(Intent {
            step: Step::Exposure {
                frame,
                attempt,
                request,
            },
            command_id: None,
            cutoff: false,
        });
        if let Err(error) = written.await {
            return Err(self.stop(error.to_string()));
        }
        if let Some((Some(start_by), now)) = limit
            && now() > start_by
        {
            drop(self.journal.step_outcome(
                step,
                StepResult::Failed,
                "not sent: the time before the tracking cutoff ran out",
            ));
            return Err(self.stop("the time before the tracking cutoff ran out; nothing was sent"));
        }
        // The camera checks the deadline again where it queues the command,
        // after its settings were confirmed.
        let outcome = match limit {
            Some((Some(start_by), _)) => self.camera.expose_by(request, sink, start_by).await,
            _ => self.camera.expose(request, sink).await,
        };
        // Whatever the camera said, the commit says what is on disk.
        let committed = commit.await;
        let reported = match &outcome {
            Outcome::Done => "the image was delivered",
            other => said(other),
        };
        let recorded = self
            .journal
            .step_outcome(step, result_of(&outcome), reported)
            .await;

        let mut why: Vec<String> = Vec::new();
        if let Err(not_saved) = &committed {
            why.push(not_saved.to_string());
        }
        if outcome != Outcome::Done {
            why.push(format!("the camera: {}", said(&outcome)));
        }
        if let Err(error) = recorded {
            why.push(error.to_string());
        }
        self.stopped = (!why.is_empty()).then(|| why.join("; "));
        match committed {
            Ok(saved) => {
                self.history.saved.insert(frame);
                Ok(saved)
            }
            Err(_) => Err(CaptureError::Stopped(why.join("; "))),
        }
    }

    fn stop(&mut self, why: impl Into<String>) -> CaptureError {
        let why = why.into();
        self.stopped = Some(why.clone());
        CaptureError::Stopped(why)
    }

    /// What the delivered file must say, from the request and what the devices
    /// report now. An error means no exposure may start.
    fn expected(&self, light: &Light) -> Result<Expected, String> {
        let camera = self.camera.report();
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
        let wheel = self.wheel.report();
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
        let slot = light.filter_slot;
        let filter = (slot as usize)
            .checked_sub(1)
            .and_then(|index| names.get(index))
            .filter(|name| !name.trim().is_empty())
            .ok_or_else(|| format!("the filter wheel has no named slot {slot}"))?;
        let text = |what: &str, value: &str| {
            Text::new(value).map_err(|error| format!("the {what} is {error}"))
        };
        Ok(Expected {
            kind: Kind::Light {
                filter: Some(text("filter's name", filter)?),
                object: text("target's name", &light.target)?,
            },
            exposure_seconds: light.seconds,
            gain: light.gain,
            offset: light.offset,
            width: size.width,
            height: size.height,
            bayer: filter_array(&camera)?,
            // This path sets no cooling target.
            set_temperature_celsius: None,
            software_version: text("version", env!("CARGO_PKG_VERSION"))?,
            frame_id: text("frame ID", &light.frame.to_string())?,
            session_id: text("session ID", &light.frame.session().to_string())?,
        })
    }

    /// The filter step: intent, command, outcome.
    async fn select(&mut self, slot: u32) -> Result<(), CaptureError> {
        let (step, written) = self.journal.step_intent(Intent {
            step: Step::Filter { slot },
            command_id: None,
            cutoff: false,
        });
        if let Err(error) = written.await {
            return Err(self.stop(error.to_string()));
        }
        let outcome = self.wheel.select(slot).await;
        let reported = match &outcome {
            Outcome::Done => format!("the filter wheel reported slot {slot}"),
            other => said(other).to_owned(),
        };
        let recorded = self
            .journal
            .step_outcome(step, result_of(&outcome), &reported)
            .await;
        if outcome != Outcome::Done {
            return Err(self.stop(format!("selecting filter slot {slot}: {reported}")));
        }
        recorded.map_err(|error| self.stop(error.to_string()))
    }
}
