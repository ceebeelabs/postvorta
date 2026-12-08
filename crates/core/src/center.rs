//! Center a target by offset (ADR 0012, ADR 0023; docs/04-plate-solving.md,
//! section 6).
//!
//! Each round slews through the motion gate to the commanded position, waits
//! for the reports to show the mount tracking there, takes a centering
//! exposure, solves it, and compares the solved center with the target. The
//! solved error is added to the commanded position, which is held here as an
//! offset from the target. No sync is sent: this module has no way to send one
//! (the gate's only commands are go-to, tracking and stop), and the mount keeps
//! no trace of the error.
//!
//! A centering exposure is kept through the session's unclaimed-image keeper,
//! so it has no frame ID, never counts as a planned frame, never replaces a
//! file, and reconcile lists it under `unclaimed/` (docs/06-session-journal.md,
//! "Reconciling on restart"). It writes no journal record of its own; the go-to
//! is the gate's step.
//!
//! It stops, and asks the operator, when
//!
//! - the solve fails for good (ADR 0023): no solution or a timeout twice, not
//!   enough stars, the solver unavailable or broken, or a solve the operator
//!   canceled, which also discards its result;
//! - the error grew from one round to the next;
//! - the attempts are used up;
//! - the gate refuses a go-to, or the mount is, or becomes, unknown.
//!
//! A failed solve is never followed by a slew. The offset is held only after a
//! round that ended within tolerance, and is discarded by a new target, by a
//! stop of any kind and whenever the mount is unknown. It lives in memory, so a
//! restart discards it too.
//!
//! Everything about how a mount, a camera and ASTAP behave rests on the fakes
//! and on documentation: not checked on hardware (bench checks #64 and #76).

use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use postvorta_astro::{Offset, Utc, displace, offset, separation, to_of_date};
use postvorta_model::{
    Availability, Camera, Degrees, ExposureRequest, FrameSink, IntentJournal, J2000, Link,
    MountControl, MountStatus, Outcome, PierSide, SinkError, SolveHint, SolveOutcome, Solver,
    for_operator,
};
use postvorta_motion::{
    Attachment, Clock, GotoRefusal, MotionGate, NoRoom, Phase, Plan, Refusal, State,
};
use postvorta_store::commit::{Notice, Unclaimed};

use crate::Aside;
use crate::budget;

/// How often the gate's state is read while a go-to ends.
const POLL: Duration = Duration::from_millis(100);

/// The clock and the pause. The crates read no clock of their own.
pub trait Time: Send + Sync {
    /// The UTC time now, to convert a target for a go-to. An error means the
    /// time is not known, and nothing is sent.
    fn utc(&self) -> Result<Utc, String>;
    fn sleep(&self, how_long: Duration) -> impl Future<Output = ()> + Send;
}

/// How far one solve looks and how long it may take.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Search {
    pub radius: Degrees,
    pub time_limit: Duration,
}

/// What a centering run needs from the operator. Nothing but the two searches
/// has a default: the tolerance, the attempts and the exposure are measured on
/// the rig.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    /// Centered when the solved center is within this of the target.
    pub tolerance: Degrees,
    /// The most go-to and solve rounds, at least 1. The last round's solve is
    /// always read: a correction is never sent without being checked.
    pub max_attempts: u32,
    /// The centering exposure.
    pub exposure: ExposureRequest,
    /// The first search of each frame.
    pub first: Search,
    /// The one retry of the same frame after no solution or a timeout.
    pub wider: Search,
    /// The second side's time budget (ADR 0037): on that side no centering
    /// exposure starts unless it and the margin end before `H_end − L`.
    /// `None` for a mount with no approved limits; a sequence sets its own.
    pub limit: Option<Limit>,
}

/// The approved limits and what has to be left beyond an exposure.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limit {
    pub plan: Plan,
    pub margin: Duration,
}

impl Settings {
    /// The searches are ADR 0023's defaults, which are choices, not
    /// measurements.
    pub fn new(tolerance: Degrees, max_attempts: u32, exposure: ExposureRequest) -> Self {
        let degrees = |value| Degrees::new(value).unwrap();
        Self {
            tolerance,
            max_attempts,
            exposure,
            first: Search {
                radius: degrees(10.0),
                time_limit: Duration::from_secs(60),
            },
            wider: Search {
                radius: degrees(30.0),
                time_limit: Duration::from_secs(180),
            },
            limit: None,
        }
    }

    fn check(&self) -> Result<(), String> {
        if self.tolerance.get() <= 0.0 {
            return Err("the centering tolerance must be above 0".to_owned());
        }
        if self.max_attempts == 0 {
            return Err("the centering needs at least one attempt".to_owned());
        }
        if !(self.exposure.seconds.is_finite() && self.exposure.seconds > 0.0) {
            return Err("the centering exposure time must be above 0".to_owned());
        }
        for search in [self.first, self.wider] {
            if search.radius.get() <= 0.0 || search.radius.get() > 180.0 {
                return Err("a search radius must be above 0 and at most 180 degrees".to_owned());
            }
            if search.time_limit.is_zero() {
                return Err("a solve's time limit must be above 0".to_owned());
            }
        }
        Ok(())
    }
}

/// One round: where the mount was sent and what the solve of its image said.
#[derive(Clone, Debug, PartialEq)]
pub struct Attempt {
    /// The J2000 position the go-to was sent to: the target plus the offset.
    pub commanded: J2000,
    /// The centering image, relative to the session directory.
    pub image: String,
    pub solved: J2000,
    /// From the solved center to the target.
    pub error: Degrees,
    /// Whether the solve needed the wider retry.
    pub wider_search: bool,
}

/// The target is centered.
#[derive(Clone, Debug, PartialEq)]
pub struct Centered {
    pub attempts: Vec<Attempt>,
    /// From the target to the position the mount now tracks.
    pub offset: Offset,
    /// The gate's count of go-tos and tracking commands ([`MotionGate::moves`])
    /// as of the last solve: a higher one means something moved the mount
    /// since.
    pub moves: u64,
}

/// The centering stopped and asks the operator.
#[derive(Clone, Debug, PartialEq)]
pub struct NotCentered {
    pub why: String,
    /// Whether any command was sent to the mount or the camera.
    pub sent: bool,
    /// The rounds that were solved before it stopped.
    pub attempts: Vec<Attempt>,
}

impl NotCentered {
    /// The message with the marks of what the journal leaves out
    /// ([`live_only`](postvorta_model::live_only)).
    pub(crate) fn marked(&self) -> String {
        if self.sent {
            format!("centering stopped: {}", self.why)
        } else {
            format!("centering did not start: {}", self.why)
        }
    }
}

impl fmt::Display for NotCentered {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&for_operator(&self.marked()))
    }
}

impl std::error::Error for NotCentered {}

/// The offset held for a target that was centered.
#[derive(Clone, Copy, Debug)]
struct Held {
    target: J2000,
    commanded: J2000,
    /// The gate's interruptions when centering began: a stop, or the mount
    /// becoming unknown since then, even if it was confirmed again, makes the
    /// offset void.
    interruptions: u64,
}

/// Centers targets. Holds the offset of the last target that was centered,
/// until a new target, a stop or an unknown mount discards it.
pub struct Centering<A, T> {
    images: Unclaimed,
    directory: PathBuf,
    aside: A,
    time: T,
    held: Option<Held>,
}

/// A go-to's refusal without the target's hour angle: the sequence journals
/// this, and beside a time an hour angle gives the site's longitude.
fn unplaced(refusal: &Refusal) -> String {
    match refusal {
        Refusal::Goto(GotoRefusal::WouldFlip { .. }) => "the target is within the meridian \
             margin or past it with the mount on the west side: a go-to would flip"
            .to_owned(),
        Refusal::Goto(GotoRefusal::SideUncertain { .. }) => "the target is within the meridian \
             margin: the side the go-to ends on is uncertain, and the operator has to approve \
             one"
        .to_owned(),
        Refusal::NoRoom(NoRoom::Short { .. }) => "the exposure and its margin do not fit before \
             the tracking cutoff"
            .to_owned(),
        other => other.to_string(),
    }
}

/// A boxed sink is a sink.
struct Delivery(Box<dyn FrameSink>);

impl FrameSink for Delivery {
    fn begin(&mut self, length: u64) -> Result<(), SinkError> {
        self.0.begin(length)
    }
    fn write(&mut self, bytes: &[u8]) -> Result<(), SinkError> {
        self.0.write(bytes)
    }
    fn finish(&mut self) -> Result<(), SinkError> {
        self.0.finish()
    }
    fn fail(&mut self, reason: &str) {
        self.0.fail(reason);
    }
}

fn said(outcome: &Outcome) -> &str {
    match outcome {
        Outcome::Done => "done",
        Outcome::Refused(why) | Outcome::Failed(why) | Outcome::Unknown(why) => why,
    }
}

/// Asked whether a run may send its next command; the error says why not.
pub type GoOn<'a> = &'a mut (dyn FnMut() -> Result<(), String> + Send);

impl<A: Aside, T: Time> Centering<A, T> {
    /// `images` is a keeper of its own for the centering images (from
    /// [`Frames::unclaimed`](postvorta_store::commit::Frames::unclaimed)), so
    /// that nothing else's notices are taken for these; `directory` is the
    /// session directory its paths are relative to.
    pub fn new(images: Unclaimed, directory: PathBuf, aside: A, time: T) -> Self {
        Self {
            images,
            directory,
            aside,
            time,
            held: None,
        }
    }

    /// The clock the targets are converted with.
    pub(crate) fn time(&self) -> &T {
        &self.time
    }

    /// The target that was centered and the offset held for it, from the
    /// target to the position the mount was sent to. `None`, and the offset
    /// discarded, when the mount is unknown.
    pub fn offset<M, J, S, C, G>(
        &mut self,
        gate: &MotionGate<M, J, S, C, G>,
    ) -> Option<(J2000, Offset)>
    where
        M: MountControl,
        J: IntentJournal,
        S: MountStatus,
        C: Clock,
        G: Attachment,
    {
        self.forget_if_unknown(gate);
        let held = self.held?;
        offset(held.target, held.commanded)
            .ok()
            .map(|found| (held.target, found))
    }

    /// Throws the offset away.
    pub fn discard(&mut self) {
        self.held = None;
    }

    fn forget_if_unknown<M, J, S, C, G>(&mut self, gate: &MotionGate<M, J, S, C, G>)
    where
        M: MountControl,
        J: IntentJournal,
        S: MountStatus,
        C: Clock,
        G: Attachment,
    {
        let unknown = matches!(gate.state(), State::Unknown(_));
        if unknown
            || self
                .held
                .is_some_and(|held| held.interruptions != gate.interruptions())
        {
            self.held = None;
        }
    }

    /// A go-to to `target` with the offset held for it, which the mount then
    /// tracks. A different target than the one centered discards the offset
    /// and sends nothing: each new target converges from scratch. So does an
    /// unknown mount, which the gate would refuse anyway. Returns the J2000
    /// position the mount was sent to.
    pub async fn go_to_held<M, J, S, C, G>(
        &mut self,
        gate: &MotionGate<M, J, S, C, G>,
        target: J2000,
        approved_side: Option<PierSide>,
    ) -> Result<J2000, String>
    where
        M: MountControl,
        J: IntentJournal,
        S: MountStatus,
        C: Clock,
        G: Attachment,
    {
        self.forget_if_unknown(gate);
        let held = match self.held {
            Some(held) if held.target == target => held,
            Some(_) => {
                self.held = None;
                return Err("the offset belongs to another target and was discarded".to_owned());
            }
            None => return Err("no offset is held for this target".to_owned()),
        };
        let sent = self
            .slew(gate, target, held.commanded, approved_side, &mut || Ok(()))
            .await;
        if sent.is_err() {
            self.held = None;
        }
        sent.map(|()| held.commanded)
    }

    /// Centers `target` (J2000). `approved_side` is the operator's approval of
    /// this target for the side the go-to ends on, as for a plain go-to, and
    /// is passed to every round.
    ///
    /// The offset held from an earlier call is discarded first.
    #[allow(clippy::too_many_arguments)]
    pub async fn center<M, J, S, C, G, Cam, Sol>(
        &mut self,
        gate: &MotionGate<M, J, S, C, G>,
        camera: &Cam,
        solver: &Sol,
        target: J2000,
        approved_side: Option<PierSide>,
        settings: &Settings,
    ) -> Result<Centered, NotCentered>
    where
        M: MountControl,
        J: IntentJournal,
        S: MountStatus,
        C: Clock,
        G: Attachment,
        Cam: Camera,
        Sol: Solver,
    {
        self.center_while(
            gate,
            camera,
            solver,
            target,
            approved_side,
            settings,
            &mut || Ok(()),
        )
        .await
    }

    /// [`Centering::center`], asking `go_on` before each go-to and exposure,
    /// and again right before its command is sent, after whatever the gate or
    /// the camera did first. It must not wait or call the gate. Its refusal ends the run with nothing more sent; an exposure
    /// or slew already under way is not cut short.
    #[allow(clippy::too_many_arguments)]
    pub async fn center_while<M, J, S, C, G, Cam, Sol>(
        &mut self,
        gate: &MotionGate<M, J, S, C, G>,
        camera: &Cam,
        solver: &Sol,
        target: J2000,
        approved_side: Option<PierSide>,
        settings: &Settings,
        go_on: GoOn<'_>,
    ) -> Result<Centered, NotCentered>
    where
        M: MountControl,
        J: IntentJournal,
        S: MountStatus,
        C: Clock,
        G: Attachment,
        Cam: Camera,
        Sol: Solver,
    {
        // A new target starts from scratch, whatever happens next.
        self.held = None;
        let began = gate.interruptions();
        // The go-tos and tracking commands the gate should have begun: only
        // this run's own are added.
        let mut moves = gate.moves();
        let mut attempts = Vec::new();
        let mut sent = false;
        let result = self
            .rounds(
                gate,
                camera,
                solver,
                target,
                approved_side,
                settings,
                &mut attempts,
                &mut sent,
                began,
                &mut moves,
                go_on,
            )
            .await;
        match result {
            Ok((commanded, offset)) => {
                // Held only when the mount is still known.
                self.held = Some(Held {
                    target,
                    commanded,
                    interruptions: began,
                });
                self.forget_if_unknown(gate);
                Ok(Centered {
                    attempts,
                    offset,
                    moves,
                })
            }
            Err(why) => {
                self.held = None;
                Err(NotCentered {
                    why,
                    sent,
                    attempts,
                })
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn rounds<M, J, S, C, G, Cam, Sol>(
        &mut self,
        gate: &MotionGate<M, J, S, C, G>,
        camera: &Cam,
        solver: &Sol,
        target: J2000,
        approved_side: Option<PierSide>,
        settings: &Settings,
        attempts: &mut Vec<Attempt>,
        sent: &mut bool,
        began: u64,
        moves: &mut u64,
        go_on: GoOn<'_>,
    ) -> Result<(J2000, Offset), String>
    where
        M: MountControl,
        J: IntentJournal,
        S: MountStatus,
        C: Clock,
        G: Attachment,
        Cam: Camera,
        Sol: Solver,
    {
        // Everything that can be checked before the mount moves, is.
        settings.check()?;
        if let Availability::Unavailable { reason } = solver.availability() {
            return Err(format!("solving is unavailable: {reason}"));
        }
        ready(camera)?;
        if let State::Unknown(cause) = gate.state() {
            return Err(format!("the mount's state is unknown: {cause}"));
        }

        let mut commanded = target;
        let mut previous: Option<Degrees> = None;
        for round in 1..=settings.max_attempts {
            go_on()?;
            *sent = true;
            self.slew(gate, target, commanded, approved_side, go_on)
                .await
                .map_err(|why| format!("round {round}: {why}"))?;
            *moves += 1;
            steady(gate, began, *moves)?;
            let start_by = start_by(gate, settings)?;
            let in_time = || match start_by {
                Some(latest) if gate.now() > latest => {
                    Err("the time before the tracking cutoff ran out".to_owned())
                }
                _ => Ok(()),
            };
            let image = self
                .take_image(camera, settings.exposure, go_on, &in_time)
                .await?;
            steady(gate, began, *moves)?;
            let (solved, wider_search) = self.solve(solver, &image, commanded, settings).await?;
            // A Stop or a loss during the solve ends the run, whatever the
            // solve said: nothing is sent after it, and no offset is held.
            steady(gate, began, *moves)?;
            let error = separation(solved, target);
            attempts.push(Attempt {
                commanded,
                image,
                solved,
                error,
                wider_search,
            });
            if error.get() <= settings.tolerance.get() {
                let held = offset(target, commanded)
                    .map_err(|e| format!("the offset has no meaning here: {e}"))?;
                return Ok((commanded, held));
            }
            if previous.is_some_and(|before| error.get() > before.get()) {
                return Err(format!(
                    "the error grew to {:.4} degrees after {:.4}: the correction is not \
                     converging",
                    error.get(),
                    previous.map_or(0.0, Degrees::get)
                ));
            }
            if round == settings.max_attempts {
                return Err(format!(
                    "{round} attempts are used up and the error is still {:.4} degrees, above \
                     the tolerance of {:.4}",
                    error.get(),
                    settings.tolerance.get()
                ));
            }
            // The solved error, added to what was commanded.
            let correction = offset(solved, target)
                .map_err(|e| format!("the correction has no meaning here: {e}"))?;
            commanded = displace(commanded, correction)
                .map_err(|e| format!("the correction has no meaning here: {e}"))?;
            previous = Some(error);
        }
        Err("no attempt was made".to_owned())
    }

    /// One go-to through the gate, then the wait for the reports to show the
    /// mount tracking. Whatever the gate refuses, nothing was sent for it.
    async fn slew<M, J, S, C, G>(
        &self,
        gate: &MotionGate<M, J, S, C, G>,
        target: J2000,
        commanded: J2000,
        approved_side: Option<PierSide>,
        go_on: GoOn<'_>,
    ) -> Result<(), String>
    where
        M: MountControl,
        J: IntentJournal,
        S: MountStatus,
        C: Clock,
        G: Attachment,
    {
        let at = self
            .time
            .utc()
            .map_err(|why| format!("the time is not known: {why}"))?;
        let go_on = Mutex::new(go_on);
        let still = || (go_on.lock().unwrap_or_else(PoisonError::into_inner))().is_ok();
        let executed = gate
            .goto_toward_while(
                to_of_date(target, at),
                to_of_date(commanded, at),
                approved_side,
                None,
                &still,
            )
            .await
            .map_err(|refusal| format!("the go-to was not sent: {}", unplaced(&refusal)))?;
        if executed.outcome != Outcome::Done {
            return Err(format!(
                "the go-to did not end well, and the mount is unknown: {}",
                said(&executed.outcome)
            ));
        }
        loop {
            match gate.state() {
                State::Known(Phase::Tracking) => return Ok(()),
                State::Known(Phase::Goto) => self.time.sleep(POLL).await,
                State::Known(other) => {
                    return Err(format!(
                        "after the go-to the mount is {other:?}, not tracking at the target"
                    ));
                }
                State::Unknown(cause) => {
                    return Err(format!("the mount's state is unknown: {cause}"));
                }
            }
        }
    }

    /// One centering exposure, kept as an unclaimed image. Returns its path,
    /// relative to the session directory.
    async fn take_image<Cam: Camera>(
        &self,
        camera: &Cam,
        request: ExposureRequest,
        go_on: GoOn<'_>,
        in_time: &(dyn Fn() -> Result<(), String> + Send + Sync),
    ) -> Result<String, String> {
        ready(camera)?;
        // Anything left from before is not this image's.
        drop(self.images.take_notices());
        let images = self.images.clone();
        let sink = self
            .aside
            .run(move || postvorta_model::UnclaimedImages::sink(&images))
            .await
            .ok_or("the centering image could not be prepared")?
            .map_err(|error| format!("the centering image cannot be kept: {}", error.0))?;
        // Asked again: preparing the file took time. An unused sink leaves
        // nothing behind.
        go_on()?;
        // And once more after whatever the camera has to set first.
        let outcome = camera
            .expose_when(request, Delivery(sink), |_| {
                in_time()?;
                go_on()
            })
            .await;
        let mut kept = None;
        let mut lost = Vec::new();
        for notice in self.images.take_notices() {
            match notice {
                Notice::Kept { path, .. } => kept = Some(path),
                other => lost.push(other.to_string()),
            }
        }
        if outcome != Outcome::Done {
            return Err(format!("the camera: {}", said(&outcome)));
        }
        if !lost.is_empty() {
            return Err(lost.join("; "));
        }
        kept.ok_or_else(|| "the centering image was not reported kept".to_owned())
    }

    /// Solves the image: the first search, and after no solution or a timeout
    /// one wider retry of the same image. Nothing else is retried, and nothing
    /// here moves anything.
    async fn solve<Sol: Solver>(
        &self,
        solver: &Sol,
        image: &str,
        commanded: J2000,
        settings: &Settings,
    ) -> Result<(J2000, bool), String> {
        let file = self.directory.join(image);
        let mut tried = Vec::new();
        for (index, search) in [settings.first, settings.wider].into_iter().enumerate() {
            let hint = SolveHint {
                position: Some(commanded),
                radius: search.radius,
                time_limit: search.time_limit,
            };
            match solver.solve(&file, hint).await {
                SolveOutcome::Solved(solution) => return Ok((solution.center, index == 1)),
                SolveOutcome::NoSolution => {
                    tried.push(format!(
                        "no solution within {} degrees",
                        search.radius.get()
                    ));
                }
                SolveOutcome::TimedOut => tried.push(format!(
                    "no answer within {} s",
                    search.time_limit.as_secs_f64()
                )),
                SolveOutcome::NotEnoughStars => {
                    return Err(format!("{image}: the solver found too few stars"));
                }
                SolveOutcome::Canceled => {
                    return Err(format!(
                        "{image}: the solve was canceled, and its result discarded"
                    ));
                }
                SolveOutcome::Failed { reason } => {
                    return Err(format!("{image}: the solver failed: {reason}"));
                }
            }
        }
        Err(format!("{image}: {}", tried.join(", then ")))
    }
}

/// The mount has not been stopped or become unknown since `began`, and is
/// tracking, and nothing but this run has moved it: `moves` is the gate's count
/// with this run's go-tos.
fn steady<M, J, S, C, G>(
    gate: &MotionGate<M, J, S, C, G>,
    began: u64,
    moves: u64,
) -> Result<(), String>
where
    M: MountControl,
    J: IntentJournal,
    S: MountStatus,
    C: Clock,
    G: Attachment,
{
    if gate.interruptions() != began {
        return Err("the mount was stopped, or its state became unknown, during centering".into());
    }
    if gate.moves() != moves {
        return Err("the mount was commanded from outside centering during it".into());
    }
    match gate.state() {
        State::Known(Phase::Tracking) => Ok(()),
        State::Known(other) => Err(format!("the mount is {other:?}, not tracking")),
        State::Unknown(cause) => Err(format!("the mount's state is unknown: {cause}")),
    }
}

/// The latest moment the centering exposure may be sent, where the second
/// side's limit applies.
fn start_by<M, J, S, C, G>(
    gate: &MotionGate<M, J, S, C, G>,
    settings: &Settings,
) -> Result<Option<Instant>, String>
where
    M: MountControl,
    J: IntentJournal,
    S: MountStatus,
    C: Clock,
    G: Attachment,
{
    let Some(limit) = settings.limit else {
        return Ok(None);
    };
    budget::second_side_fits(gate, &limit.plan, settings.exposure.seconds, limit.margin)
        .map(|fits| fits.map(|fits| fits.start_by()))
        .map_err(|refusal| format!("no centering exposure was started: {}", unplaced(&refusal)))
}

/// The camera is connected and its exposure reading is settled.
fn ready<Cam: Camera>(camera: &Cam) -> Result<(), String> {
    let report = camera.report();
    if report.connection.settled() != Some(&Link::Connected) {
        return Err("the camera is not reported connected".to_owned());
    }
    report
        .ready_to_expose()
        .map_err(|blocked| blocked.to_string())
}

#[cfg(test)]
mod tests {
    use postvorta_model::{HourAngle, Hours, SiderealTime};

    use super::*;

    #[test]
    fn a_refused_go_to_does_not_say_the_hour_angle() {
        let sky = |ra| {
            to_of_date(
                J2000::new(Hours::new(ra).unwrap(), Degrees::new(20.0).unwrap()).unwrap(),
                Utc::new(2026, 12, 6, 0, 0, 0.0).unwrap(),
            )
        };
        let hour_angle = HourAngle::new(
            SiderealTime::new(Hours::new(5.1234).unwrap()).unwrap(),
            sky(5.0),
        );
        let margin = Hours::new(0.1).unwrap();
        for refusal in [
            GotoRefusal::WouldFlip { hour_angle, margin },
            GotoRefusal::SideUncertain { hour_angle, margin },
        ] {
            let said = unplaced(&Refusal::Goto(refusal));
            assert!(
                said.contains("meridian") && !said.contains(char::is_numeric),
                "{said}"
            );
        }
    }
}
