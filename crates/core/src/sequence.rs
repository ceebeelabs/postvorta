//! The linear sequence: the blocks of a [`Plan`] in order, one frame at a
//! time, through [`Capture`].
//!
//! The sequence pauses, and every pause says why ([`Pause`]). It pauses when
//! a block of darks or bias needs the operator's word that the telescope or
//! camera is covered, when the camera has not reached its temperature in the
//! time allowed, when a device appears, goes or is lost, when a frame needs
//! the operator, and when the capture path refuses or stops. It never sends
//! a warm-up: the only cooler command it sends is the operator's target.
//!
//! A saved frame is never taken again. A frame that is lost or damaged after
//! it was saved is listed as needing attention and is taken again only when
//! the operator asks for that frame ([`Sequence::retake`]).
//!
//! Nothing here commands the mount. Pointing and guiding are added to the
//! sequence by a later issue, through the motion gate.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use postvorta_model::{
    Camera, CameraReport, CoolerState, DeviceEvent, DeviceEvents, FilterWheel, FrameId, Reading,
    SessionId,
};
use postvorta_store::reconcile::{Report, Status};

use crate::capture::{Aside, Capture, CaptureError, Shot};
use crate::plan::{Block, Cooling, Plan, PlanError};

/// What the sequence waits with. The binary supplies the real one.
pub trait Timer: Send + Sync {
    fn now(&self) -> Instant;
    fn sleep(&self, duration: Duration) -> impl Future<Output = ()> + Send;
}

/// How often the temperature is looked at while the camera cools. A policy
/// choice, not a measurement.
pub const DEFAULT_POLL: Duration = Duration::from_secs(1);

/// Why the sequence is not running.
#[derive(Clone, Debug, PartialEq)]
pub enum Pause {
    /// A block of darks or bias waits for the operator to say that the
    /// telescope or the camera is covered: [`Sequence::confirm_covered`].
    NeedsCover { block: usize, what: String },
    /// The camera did not reach the target in time. `reported` is what it
    /// last said, which may be that it said nothing usable. Resuming waits
    /// again.
    CoolingTimedOut { waited: Duration, reported: String },
    /// A light block follows calibration frames: the operator says the
    /// cover is off ([`Sequence::confirm_uncovered`]).
    NeedsUncover { block: usize, what: String },
    /// Nothing was sent; asking again may work once the reason is gone.
    Refused(String),
    /// The capture path has stopped and sends nothing more in this run. A new
    /// run, after the operator has looked, may continue.
    PathStopped(String),
    /// A device appeared, went away or was lost. The operator checks the
    /// devices and the sequence's settings, then calls
    /// [`Sequence::acknowledge_device_change`].
    DevicesChanged(String),
    /// Every frame that can be taken is saved, but these are not, and need
    /// the operator.
    NeedsAttention(Vec<(FrameId, String)>),
}

impl fmt::Display for Pause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NeedsCover { block, what } => write!(
                f,
                "block {} ({what}) needs the operator to confirm that the telescope or camera \
                 is covered",
                block + 1
            ),
            Self::NeedsUncover { block, what } => write!(
                f,
                "block {} ({what}) follows calibration frames and needs the operator to \
                 confirm that the cover is off",
                block + 1
            ),
            Self::CoolingTimedOut { waited, reported } => write!(
                f,
                "the camera did not reach its target temperature within {} s: {reported}",
                waited.as_secs()
            ),
            Self::Refused(why) => write!(f, "no exposure was started: {why}"),
            Self::PathStopped(why) => write!(f, "capture stopped: {why}"),
            Self::DevicesChanged(why) => write!(
                f,
                "{why}; check the devices and the cooling before continuing"
            ),
            Self::NeedsAttention(frames) => {
                f.write_str("frames need the operator:")?;
                for (frame, why) in frames {
                    write!(f, " {frame}: {why};")?;
                }
                Ok(())
            }
        }
    }
}

/// How the run ended.
#[derive(Clone, Debug, PartialEq)]
pub enum Ended {
    /// Every planned frame is saved.
    Finished,
    Paused(Pause),
}

/// Where one planned frame stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FrameState {
    Saved,
    /// No saved frame. `attempts` were made, and `last` says how the latest
    /// one ended; resuming takes it again as a new attempt.
    NotTaken {
        attempts: u32,
        last: Option<String>,
    },
    /// Not retaken unless the operator asks.
    NeedsAttention(String),
}

/// What each planned frame shows after a restart, from what reconcile found.
/// It reads no device, and it works while the session is stopped for a
/// finding too.
pub fn frame_states(
    planned: impl IntoIterator<Item = FrameId>,
    report: &Report,
) -> Vec<(FrameId, FrameState)> {
    let mut saved = BTreeSet::new();
    let mut attention: BTreeMap<FrameId, String> = BTreeMap::new();
    let mut accepted: BTreeMap<FrameId, String> = BTreeMap::new();
    let mut last: BTreeMap<FrameId, (u32, String)> = BTreeMap::new();
    for one in &report.frames {
        match &one.status {
            Status::Saved { .. } => {
                saved.insert(one.frame);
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
                format!("{done}. It is not taken again unless the operator asks for it"),
            );
        }
    }
    planned
        .into_iter()
        .map(|frame| {
            let state = if let Some(why) = attention.remove(&frame) {
                FrameState::NeedsAttention(why)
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

/// Whether the telescope or camera is covered, as the operator last said.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cover {
    /// Lights may be taken.
    Off,
    /// Calibration frames were confirmed or taken, and nobody has said the
    /// cover is off since: no light is taken.
    On,
}

/// The blocks of a plan, taken in order.
pub struct Sequence<C: Camera + 'static, W: FilterWheel + 'static, A: Aside, T: Timer> {
    capture: Capture<C, W, A>,
    plan: Plan,
    shots: Vec<(usize, Shot)>,
    timer: T,
    poll: Duration,
    /// The deadline of the cooler command and of the wait for the
    /// temperature, from the configuration.
    cooling_wait: Duration,
    covered: BTreeSet<usize>,
    /// What the operator last said about the cover, across what was
    /// actually taken.
    cover: Cover,
    /// Frames the operator must ask for: the reason, until they do.
    attention: BTreeMap<FrameId, String>,
    /// The cooler's target was sent in this run.
    cooler_sent: bool,
    /// A device change nobody has acknowledged.
    changed: Option<String>,
}

impl<C: Camera + 'static, W: FilterWheel + 'static, A: Aside, T: Timer> Sequence<C, W, A, T> {
    /// A new sequence. The plan is checked, with the store's check of the
    /// folder names, the filter names the wheel reports for its slots among
    /// them, before anything is sent. On a rig with no wheel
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
        names(&plan, &capture)?;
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
            capture,
            plan,
            shots,
            timer,
            poll: DEFAULT_POLL,
            cooling_wait,
            covered: BTreeSet::new(),
            cover: Cover::Off,
            attention: BTreeMap::new(),
            cooler_sent: false,
            changed: None,
        })
    }

    /// A sequence of a session that was reconciled. It refuses if reconcile
    /// stops the session, or if a step other than an exposure has an unknown
    /// outcome that the operator has not resolved: a cooler or filter command
    /// that a crash cut short needs the operator's confirmation first
    /// (ADR 0008). Nothing is sent.
    ///
    /// Only the frames that are not saved are taken, each as a new attempt.
    /// Confirmations of covers are not remembered across a restart.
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
                "the outcome of step {step} ({command:?}) is unknown: the operator confirms \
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
        // Calibration frames were tried before this run, and where the cover
        // is now is not known: lights wait for the operator's word.
        let history = sequence.capture.history();
        if sequence.shots.iter().any(|(block, shot)| {
            sequence.plan.blocks[*block].needs_cover() && history.attempts(shot.frame) > 0
        }) {
            sequence.cover = Cover::On;
        }
        for (frame, state) in frame_states(sequence.shots.iter().map(|(_, s)| s.frame), report) {
            if let FrameState::NeedsAttention(why) = state {
                sequence.attention.insert(frame, why);
            }
        }
        Ok(sequence)
    }

    /// How often the temperature is read while waiting.
    pub fn with_poll(mut self, poll: Duration) -> Self {
        self.poll = poll;
        self
    }

    pub fn capture(&self) -> &Capture<C, W, A> {
        &self.capture
    }

    /// Where each planned frame stands now.
    pub fn frame_states(&self) -> Vec<(FrameId, FrameState)> {
        let history = self.capture.history();
        self.shots
            .iter()
            .map(|(_, shot)| {
                let frame = shot.frame;
                let state = if history.is_saved(frame) {
                    FrameState::Saved
                } else if let Some(why) = self.attention.get(&frame) {
                    FrameState::NeedsAttention(why.clone())
                } else {
                    FrameState::NotTaken {
                        attempts: history.attempts(frame),
                        last: None,
                    }
                };
                (frame, state)
            })
            .collect()
    }

    /// The operator says the telescope or camera is covered for this block.
    /// One word covers the whole block.
    pub fn confirm_covered(&mut self, block: usize) -> Result<(), String> {
        match self.plan.blocks.get(block) {
            Some(one) if one.needs_cover() => {
                self.covered.insert(block);
                self.cover = Cover::On;
                Ok(())
            }
            Some(_) => Err(format!("block {} is not a dark or bias block", block + 1)),
            None => Err(format!("there is no block {}", block + 1)),
        }
    }

    /// The operator says the cover is off, for a light block. It is needed
    /// whenever calibration frames were confirmed or taken since the cover
    /// was last off, in any order of the blocks and for a retake. It voids
    /// the confirmations of the calibration blocks: a dark block taken
    /// afterwards asks again.
    pub fn confirm_uncovered(&mut self, block: usize) -> Result<(), String> {
        match self.plan.blocks.get(block) {
            Some(Block::Light { .. }) if self.cover == Cover::On => {
                self.cover = Cover::Off;
                self.covered.clear();
                Ok(())
            }
            Some(Block::Light { .. }) => Err("the cover is not recorded as on".to_owned()),
            Some(_) => Err(format!("block {} is not a light block", block + 1)),
            None => Err(format!("there is no block {}", block + 1)),
        }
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
    /// (an exposure in progress is finished and committed first).
    pub async fn run(&mut self, events: &mut impl DeviceEvents) -> Ended {
        match self.go(events).await {
            Ok(()) => Ended::Finished,
            Err(pause) => Ended::Paused(pause),
        }
    }

    async fn go(&mut self, events: &mut impl DeviceEvents) -> Result<(), Pause> {
        for index in 0..self.shots.len() {
            self.look(events)?;
            let (block, shot) = self.shots[index].clone();
            let frame = shot.frame;
            if self.capture.history().is_saved(frame) || self.attention.contains_key(&frame) {
                continue;
            }
            let calibration = self.plan.blocks[block].needs_cover();
            if calibration && !self.covered.contains(&block) {
                return Err(Pause::NeedsCover {
                    block,
                    what: self.plan.blocks[block].describe(),
                });
            }
            // Whatever the order of the blocks, and for a retake or a
            // skipped frame too: a light is taken only with the cover off.
            if !calibration && self.cover == Cover::On {
                return Err(Pause::NeedsUncover {
                    block,
                    what: self.plan.blocks[block].describe(),
                });
            }
            let cooling = self.plan.cooling;
            if let Some(cooling) = cooling {
                self.cool(cooling, events).await?;
            }
            let changed = &mut self.changed;
            let ready = |report: &CameraReport| {
                if let Some(event) = now(events) {
                    let why = describe(event);
                    *changed = Some(why.clone());
                    return Err(why);
                }
                match cooling {
                    Some(cooling) => settled(report, cooling)
                        .map_err(|said| format!("the camera is no longer at its target: {said}")),
                    None => Ok(()),
                }
            };
            match self.capture.take_checked(&shot, ready).await {
                Ok(_) => {}
                Err(CaptureError::Refused(why)) => {
                    return Err(match &self.changed {
                        Some(changed) => Pause::DevicesChanged(changed.clone()),
                        None => Pause::Refused(why),
                    });
                }
                Err(CaptureError::Stopped(why)) => return Err(Pause::PathStopped(why)),
            }
        }
        self.look(events)?;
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

    /// Pauses for a stopped path or a device change.
    fn look(&mut self, events: &mut impl DeviceEvents) -> Result<(), Pause> {
        if let Some(event) = now(events) {
            self.changed = Some(describe(event));
        }
        if let Some(why) = &self.changed {
            return Err(Pause::DevicesChanged(why.clone()));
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

fn describe(event: DeviceEvent) -> String {
    match event {
        DeviceEvent::Removed { device } => format!("the device {device} went away"),
        DeviceEvent::Appeared { device } => format!("the device {device} appeared"),
        DeviceEvent::Lost { reason } => {
            format!("the connection to the INDI server was lost: {reason}")
        }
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

/// The check of the folder names against what the wheel reports.
fn names<C: Camera + 'static, W: FilterWheel + 'static, A: Aside>(
    plan: &Plan,
    capture: &Capture<C, W, A>,
) -> Result<(), StartError> {
    let slots = plan.slots();
    let mut filters: Vec<String> = Vec::new();
    if !slots.is_empty() {
        let report = capture.wheel_report();
        let Some(names) = report.slot_names.settled() else {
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

#[cfg(test)]
mod tests {
    use super::*;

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
            },
            Pause::Refused("the camera is busy".into()),
            Pause::PathStopped("a step failed".into()),
            Pause::DevicesChanged("a device appeared".into()),
            Pause::NeedsAttention(vec![(frame, "lost".into())]),
        ];
        for pause in pauses {
            assert!(pause.to_string().len() > 20, "{pause}");
        }
    }
}
