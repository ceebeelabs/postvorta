//! The camera adapter.
//!
//! The property names, states and answers follow a reading of the INDI CCD
//! base class at v2.2.6 (`indiccd.cpp`) and of the ZWO driver (`asi_base.cpp`)
//! at the v2.2.6 release of indi-3rdparty, none of it run. `CCD_COOLER`,
//! `CCD_VIDEO_FORMAT`, `CCD_CONTROLS` and `FLIP` are the ZWO driver's own: a
//! camera without them is refused what needs them.
//!
//! The image connection does not say which exposure an image belongs to
//! (ADR 0005). So a sink is armed only when the camera reads idle and no
//! earlier exposure of this adapter can still have an image on its way. An
//! exposure that ends without its image, for no known reason, leaves that
//! open until an [`abort`](Camera::abort) asked after it was sent is
//! confirmed.
//!
//! Before an exposure the adapter asks for FITS, no compression and upload to
//! the client (ADR 0005), and for the frame type, gain and offset. The 16-bit
//! raw format, the full frame, binning and the flip are checked and never
//! changed.

mod delivery;
mod report;
mod setup;

pub use report::IndiCameraStatus;

use std::pin::pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use postvorta_model::{
    Camera, CameraReport, CoolerSetting, CoolerState, ExposureRequest, FrameSink, IdleOrOk,
    IntentJournal, Link, Outcome, Reading, Serial, UnclaimedImages,
};
use tokio::sync::watch;
use tokio::time::{Instant, timeout};

use crate::connection::{self, wait_for};
use crate::roles::{self, Assignment, RoleStop, Verified};
use crate::{Command, DeviceHandle, ImageStream, Snapshot};
use delivery::{Progress, Tracked, fail_aside};

const EXPOSURE: (&str, &str) = ("CCD_EXPOSURE", "CCD_EXPOSURE_VALUE");
const ABORT: (&str, &str) = ("CCD_ABORT_EXPOSURE", "ABORT");

/// How long each thing the camera does may take.
#[derive(Clone, Copy, Debug)]
pub struct CameraDeadlines {
    /// Connecting, disconnecting and opening the image connection.
    pub connect: Duration,
    /// A setting, an abort or switching the cooler off.
    pub command: Duration,
    /// The camera answering a cooling target, and reporting its cooler on.
    /// Not the time the cooling takes.
    pub cooler: Duration,
    /// The camera acknowledging an exposure sent to it.
    pub start: Duration,
    /// What the image may take to arrive once the exposure's time is over,
    /// and how long it may stand still.
    pub download: Duration,
}

pub struct IndiCamera {
    handle: DeviceHandle,
    deadlines: CameraDeadlines,
    unclaimed: Mutex<Option<Arc<dyn UnclaimedImages>>>,
    images: Mutex<Option<ImageStream>>,
    /// One opening of the image connection at a time.
    opening: tokio::sync::Mutex<()>,
    /// Held while an exposure is being taken.
    exposing: tokio::sync::Mutex<()>,
    /// How many aborts have been asked for.
    aborts: Mutex<u64>,
    /// The number of the last abort the camera confirmed.
    confirmed: watch::Sender<u64>,
    /// An exposure's image may still be on its way: how many aborts had been
    /// asked for when it was sent.
    owed: Mutex<Option<u64>>,
}

/// A panic elsewhere leaves each of these values whole.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn refused(why: impl Into<String>) -> Outcome {
    Outcome::Refused(why.into())
}

impl IndiCamera {
    pub fn new(handle: DeviceHandle, deadlines: CameraDeadlines) -> Self {
        Self {
            handle,
            deadlines,
            unclaimed: Mutex::new(None),
            images: Mutex::new(None),
            opening: tokio::sync::Mutex::new(()),
            exposing: tokio::sync::Mutex::new(()),
            aborts: Mutex::new(0),
            confirmed: watch::Sender::new(0),
            owed: Mutex::new(None),
        }
    }

    /// [`roles::verify`] for this camera, and then the image connection, so
    /// that an image still on its way has somewhere to go. If that cannot be
    /// opened the camera is accepted with a warning, and the next exposure
    /// tries again.
    pub async fn verify<J: IntentJournal>(
        &self,
        serial: Option<&Serial>,
        command_id: Option<&str>,
        journal: &J,
    ) -> Result<Verified, RoleStop> {
        let assignment = Assignment {
            role: postvorta_model::ImagingRole::Camera,
            serial,
            command_id,
            within: self.deadlines.connect,
        };
        let mut verified = roles::verify(&self.handle, assignment, journal).await?;
        let wanted = lock(&self.unclaimed).is_some();
        if wanted && let Err(why) = self.open_images().await {
            let earlier = verified.warning.map_or_else(String::new, |w| w + "; ");
            verified.warning = Some(earlier + &why);
        }
        Ok(verified)
    }

    fn snapshot(&self) -> Snapshot {
        self.handle.client().snapshot()
    }

    fn connected(&self, snapshot: &Snapshot) -> bool {
        snapshot.device_link(self.handle.device()).settled() == Some(&Link::Connected)
    }

    /// Opens the image connection unless there is a working one.
    async fn open_images(&self) -> Result<(), String> {
        let _one = self.opening.lock().await;
        {
            let mut images = lock(&self.images);
            if images.as_ref().is_some_and(|i| i.lost_because().is_none()) {
                return Ok(());
            }
            *images = None;
        }
        let Some(unclaimed) = lock(&self.unclaimed).clone() else {
            return Err("nowhere to keep an unclaimed image was set".to_string());
        };
        let server = self.handle.client().server();
        let device = self.handle.device().to_string();
        let within = self.deadlines.connect;
        let opened = tokio::task::spawn_blocking(move || {
            ImageStream::open(server, &device, unclaimed, within)
        })
        .await
        .map_err(|_| "the image connection could not be opened".to_string())?
        .map_err(|e| e.to_string())?;
        *lock(&self.images) = Some(opened);
        Ok(())
    }

    /// Closes the image connection, which fails whatever it was delivering.
    fn close_images(&self) {
        *lock(&self.images) = None;
    }

    /// Takes back an armed sink no image has started into, and fails it.
    fn withdraw(&self, why: &str) -> bool {
        let sink = lock(&self.images).as_ref().and_then(ImageStream::withdraw);
        sink.map(|sink| fail_aside(sink, why.to_string())).is_some()
    }

    /// Whether an earlier image may still be on its way: no abort asked
    /// after its exposure was sent has been confirmed.
    fn owing(&self) -> bool {
        lock(&self.owed).is_some_and(|sent_after| *self.confirmed.borrow() <= sent_after)
    }

    fn settle(&self) {
        *lock(&self.owed) = None;
    }

    async fn take_exposure(
        &self,
        request: ExposureRequest,
        sink: Box<dyn FrameSink>,
        mut ready: impl FnMut(&CameraReport) -> Result<(), String> + Send,
    ) -> Outcome {
        let Ok(_one) = self.exposing.try_lock() else {
            return refused("an exposure is already being taken");
        };
        let aborts = *lock(&self.aborts);
        if self.owing() {
            return refused(
                "an earlier exposure's image may still be on its way: abort the camera first",
            );
        }
        let Some(seconds) = Duration::try_from_secs_f64(request.seconds)
            .ok()
            .filter(|s| !s.is_zero())
        else {
            return refused("the exposure time is not a usable number of seconds");
        };
        // A sink still armed is of an exposure that was aborted and that
        // nobody waits for.
        self.withdraw("the exposure was aborted");
        if let Err(why) = self.ready(&self.snapshot()) {
            return refused(why);
        }
        if let Err(why) = self.open_images().await {
            return refused(why);
        }
        let mut sent = false;
        if let Err(outcome) = self.set_up(&request, &mut sent).await {
            return outcome;
        }
        // Once something has been sent, "nothing was sent" is not true.
        let not_taken = |why: String| {
            if sent {
                Outcome::Failed(format!("no exposure was sent: {why}"))
            } else {
                Outcome::Refused(why)
            }
        };

        let progress = Progress::default();
        let tracked = Box::new(Tracked::new(sink, progress.clone()));
        let started = Instant::now();
        let within = seconds
            .checked_add(self.deadlines.start)
            .and_then(|within| within.checked_add(self.deadlines.download));
        let Some(within) = within else {
            return not_taken("the exposure time is out of range".to_string());
        };
        let (delivery, answer) = {
            // Held across the send, so that an abort either stops it here or
            // is sent after it.
            let current = lock(&self.aborts);
            if *current != aborts {
                return not_taken("an abort was asked for".to_string());
            }
            if let Err(why) = self.confirm(&self.snapshot(), &request) {
                return not_taken(why);
            }
            // The last look, after every setting the camera needed.
            if let Err(why) = ready(&self.report()) {
                return not_taken(why);
            }
            let armed = match lock(&self.images).as_ref() {
                Some(images) => images.expect(tracked).map_err(|unarmed| unarmed.reason),
                None => Err("the image connection was closed".to_string()),
            };
            let delivery = match armed {
                Ok(delivery) => delivery,
                Err(why) => return not_taken(why),
            };
            *lock(&self.owed) = Some(aborts);
            let command = Command::Number(vec![(EXPOSURE.1.to_string(), request.seconds)]);
            (delivery, self.handle.send(EXPOSURE.0, command, within))
        };
        let mut finished = pin!(delivery.finished());
        let mut answer = pin!(answer);

        let first = tokio::select! {
            biased;
            delivered = &mut finished => Ok(delivered),
            outcome = &mut answer => Err(outcome),
            why = self.overdue(started, seconds, &progress) => {
                Err(Outcome::Unknown(why.to_string()))
            }
        };
        let outcome = match first {
            // The image came first. The answer is waited for so that the
            // camera reads idle again, but the image is the result.
            Ok(delivered) => {
                let outcome = self.delivered(delivered, &progress);
                let _ = timeout(self.deadlines.download, answer).await;
                return outcome;
            }
            Err(outcome) => outcome,
        };
        let aborted = *lock(&self.aborts) != aborts;
        let (outcome, owed) = match outcome {
            // Ok alone saves nothing: the image is still to come.
            Outcome::Done => {
                let from = Instant::now().max(started + seconds);
                return self.await_image(finished, from, &progress, aborts).await;
            }
            Outcome::Refused(why) => {
                // Nothing was sent, so the sink is dropped without a call.
                drop(lock(&self.images).as_ref().and_then(ImageStream::withdraw));
                self.settle();
                return not_taken(why);
            }
            Outcome::Failed(why) => (
                Outcome::Failed(format!("the camera reported the exposure failed: {why}")),
                false,
            ),
            Outcome::Unknown(why) => {
                let idle = matches!(
                    self.exposure_reading(&self.snapshot()),
                    Reading::Settled(s) if s.state() == IdleOrOk::Idle
                );
                if aborted && idle {
                    (
                        Outcome::Failed("the exposure was aborted".to_string()),
                        false,
                    )
                } else {
                    (Outcome::Unknown(why), true)
                }
            }
        };
        let why = match &outcome {
            Outcome::Failed(why) | Outcome::Unknown(why) => why.clone(),
            Outcome::Done | Outcome::Refused(_) => String::new(),
        };
        if self.withdraw(&why) {
            if !owed {
                self.settle();
            }
            return outcome;
        }
        // The image has started: a whole one is still taken.
        let rest = self.await_image(finished, Instant::now(), &progress, aborts);
        match rest.await {
            Outcome::Done => Outcome::Done,
            _ => outcome,
        }
    }

    async fn cool_to(&self, target: f64) -> Outcome {
        if !target.is_finite() || target.fract() != 0.0 {
            // The ZWO driver rounds anything else to another temperature.
            return refused("the cooling target is not a whole number of degrees");
        }
        let snapshot = self.snapshot();
        if !self.connected(&snapshot) {
            return refused("the camera is not reported connected");
        }
        let command = Command::Number(vec![(report::TEMPERATURE.1.to_string(), target)]);
        let Some(deadline) = Instant::now().checked_add(self.deadlines.cooler) else {
            return refused("the deadline is out of range");
        };
        // The driver answers Busy at once and Ok only at the target, so the
        // command is answered by either; the temperature is the sequence's to
        // wait for.
        let sent = self
            .handle
            .send_until_busy(report::TEMPERATURE.0, command, self.deadlines.cooler)
            .await;
        if sent != Outcome::Done {
            return sent;
        }
        // An answer may be another command's, and the driver reports the
        // cooler on by itself: it is read, with the same deadline.
        let on = |snapshot: &Snapshot| self.cooler(snapshot).settled() == Some(&CoolerState::On);
        if connection::wait_for(&self.handle, deadline, on)
            .await
            .is_some()
        {
            return Outcome::Done;
        }
        Outcome::Unknown(
            "the camera answered the cooling target but does not report its cooler on".to_string(),
        )
    }

    async fn cooler_off(&self) -> Outcome {
        if !self.connected(&self.snapshot()) {
            return refused("the camera is not reported connected");
        }
        let command = Command::Switch(vec![
            ("COOLER_ON".to_string(), false),
            ("COOLER_OFF".to_string(), true),
        ]);
        let sent = self
            .handle
            .send(report::COOLER, command, self.deadlines.command)
            .await;
        // The driver answers Idle for a cooler that is off, which in general
        // does not say that a command completed.
        let off = self.cooler(&self.snapshot()).settled() == Some(&CoolerState::Off);
        match sent {
            Outcome::Done | Outcome::Unknown(_) if off => Outcome::Done,
            Outcome::Done => Outcome::Unknown(
                "the camera answered Ok but does not report its cooler off".to_string(),
            ),
            other => other,
        }
    }
}

impl Camera for IndiCamera {
    fn report(&self) -> CameraReport {
        self.read(&self.snapshot())
    }

    /// `Done` only once the camera reads connected and, if
    /// [`keep_unclaimed`](Camera::keep_unclaimed) was called, the image
    /// connection is open.
    async fn connect(&self) -> Outcome {
        let outcome = connection::connect(&self.handle, self.deadlines.connect).await;
        if outcome != Outcome::Done {
            return outcome;
        }
        if !self.connected(&self.snapshot()) {
            return Outcome::Unknown(
                "the camera answered Ok but does not report that it is connected".to_string(),
            );
        }
        if lock(&self.unclaimed).is_some()
            && let Err(why) = self.open_images().await
        {
            return Outcome::Unknown(format!("the camera is connected, but {why}"));
        }
        Outcome::Done
    }

    async fn disconnect(&self) -> Outcome {
        let outcome = connection::disconnect(&self.handle, self.deadlines.connect).await;
        if outcome == Outcome::Done {
            self.close_images();
            self.settle();
        }
        outcome
    }

    /// A target is `Done` once the camera answers it, with Busy or Ok, and
    /// reads its cooler on, whatever the temperature is: reaching it is the
    /// caller's to wait for. Off is `Done` once the cooler reads off.
    async fn set_cooler(&self, setting: CoolerSetting) -> Outcome {
        match setting {
            CoolerSetting::TargetCelsius(target) => self.cool_to(target).await,
            CoolerSetting::Off => self.cooler_off().await,
        }
    }

    /// A bias is asked for like any other frame; the base driver then takes
    /// it at its shortest time, whatever was asked.
    ///
    /// `Failed` and `Unknown` can also mean that a setting was not confirmed
    /// and no exposure was sent. A sink of an exposure that was not sent is
    /// dropped without a call.
    async fn expose_when<S, R>(&self, request: ExposureRequest, sink: S, ready: R) -> Outcome
    where
        S: FrameSink + 'static,
        R: FnMut(&CameraReport) -> Result<(), String> + Send,
    {
        self.take_exposure(request, Box::new(sink), ready).await
    }

    /// Sent whatever the camera reads. `Done` once it answered Ok and the
    /// exposure reads Idle. An exposure sent before it that still waits for
    /// an image not yet started then ends.
    async fn abort(&self) -> Outcome {
        let (number, sent) = {
            let mut aborts = lock(&self.aborts);
            *aborts += 1;
            let command = Command::Switch(vec![(ABORT.1.to_string(), true)]);
            let sent = self.handle.send(ABORT.0, command, self.deadlines.command);
            (*aborts, sent)
        };
        let outcome = sent.await;
        if outcome != Outcome::Done {
            return outcome;
        }
        // The exposure's own report follows the answer to the abort.
        let device = self.handle.device();
        let deadline = Instant::now() + self.deadlines.command;
        let idle = wait_for(&self.handle, deadline, |s| {
            matches!(
                s.number(device, EXPOSURE.0, EXPOSURE.1),
                Reading::Settled(s) if s.state() == IdleOrOk::Idle
            )
        })
        .await;
        if idle.is_none() {
            return Outcome::Unknown(
                "the camera answered Ok but does not report its exposure idle".to_string(),
            );
        }
        self.confirmed
            .send_modify(|confirmed| *confirmed = number.max(*confirmed));
        // An exposure still being taken withdraws its own sink.
        if let Ok(_none) = self.exposing.try_lock()
            && !self.owing()
        {
            self.withdraw("the exposure was aborted");
        }
        Outcome::Done
    }

    fn keep_unclaimed(&self, images: Arc<dyn UnclaimedImages>) {
        *lock(&self.unclaimed) = Some(images);
    }
}
