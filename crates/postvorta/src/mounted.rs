//! The mount and PHD2 of the core's task: claiming them for a session with the
//! tracking cutoff, the operator's questions before the sequence may use them,
//! and the Stop, which is sent with or without a session. A claim whose mount
//! the operator confirmed outlives its session, cutoff and all (ADR 0047),
//! and connects PHD2 again when that connection is lost (ADR 0055). So does
//! an open session's confirmed claim, while its sequence runs too (ADR 0059,
//! ADR 0061). Either also replaces a connection on which PHD2 no longer
//! answers (ADR 0069).
//!
//! Every command to either goes through the motion gate (ADR 0029). A Stop
//! without a session uses a gate of its own whose records go nowhere: the Stop
//! is sent without a journal (docs/07-architecture.md, section 3).
//!
//! How a mount and PHD2 behave rests on documentation and the fakes: not
//! checked on hardware.

use std::future::{Future, ready};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use postvorta_core::Aside;
use postvorta_core::center;
use postvorta_core::pointing::{Pointed, Settings};
use postvorta_indi::{Client, IndiMountControl, IndiMountStatus};
use postvorta_model::{
    Intent, IntentJournal, JournalError, Link, MountControl, MountReport, MountStatus, OfDate,
    Outcome, Reading, SessionId, StepId, StepResult, Tracking,
};
use postvorta_motion::{
    Alert, ConnectPrompt, CutReport, Guided, MotionGate, Phase, Plan as Meridian, StandDownPrompt,
    State, StatePrompt, SyncData, TrackingOff,
};
use postvorta_phd2::{
    Client as Phd2Client, Control as Phd2Control, Expected, Standing as Phd2Standing,
};
use postvorta_store::journal::{Detachable, Entry, Held};
use postvorta_store::reconcile::AnsweredRecord;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;
use tokio::task::AbortHandle;
use tokio::time::{Instant, sleep};

use crate::config::{Config, MountSetup};
use crate::wiring::{
    BlockingThreads, GuidedMountGate, GuiderSetup, MonotonicClock, RunningMount, SystemTime,
    start_guided_mount_with_cutoff,
};

/// How often the mount's reports are looked at when none arrives. The cutoff
/// asks for at least once a second; this is a choice.
const KEEP_EVERY: Duration = Duration::from_millis(200);
/// How long a Stop's connections and answers are waited for where the
/// configuration does not say. It bounds only the wait for the report of what
/// became of the Stop, which is sent at once. A choice, not a measurement.
const STOP_WAIT: Duration = Duration::from_secs(10);
const AGAIN: Duration = Duration::from_millis(50);
/// How long after a lost connection that sends nothing by itself it is tried
/// again: the one that only reads the mount, and a kept claim's to PHD2. A
/// choice, not a measurement.
const WATCH_AGAIN: Duration = Duration::from_secs(1);

/// Reads the mount for as long as the core runs, with a session or without,
/// over a connection of its own that claims no device, so nothing can be sent
/// to the mount through it (ADR 0047).
pub(crate) fn watch(config: &Config, device: &str) -> IndiMountStatus {
    let (within, _) = config.stop_waits(STOP_WAIT);
    let (client, _) = Client::new(config.indi_address);
    let status = IndiMountStatus::new(client.clone(), device);
    tokio::spawn(async move {
        loop {
            // It fails while connected, and while the server is away: the
            // readings say which.
            let _ = client.connect(within.connect).await;
            sleep(WATCH_AGAIN).await;
        }
    });
    status
}

/// What a session points, guides and dithers with.
pub(crate) type Points = Pointed<
    IndiMountControl,
    Arc<Detachable>,
    IndiMountStatus,
    MonotonicClock,
    Phd2Control,
    Phd2Client,
    postvorta_astap::Astap,
    BlockingThreads,
    SystemTime,
>;

/// What reaches the core's task from the mount's side.
pub(crate) enum News {
    Alert(Alert),
    /// A record of the operator's word could not be written: what was lost,
    /// and why.
    NotRecorded(&'static str, String),
    /// Something for the operator to read.
    Said(String),
    /// What became of a save of the calibration record that was given up, and
    /// the answer that asked for it.
    CalibrationSaved(Result<(), String>, Box<UnrecordedAnswer>),
    /// The record of an answer is written, in this session's journal.
    Answered(SessionId, Box<AnsweredRecord>),
    /// What became of the Stop of this press.
    Stopped {
        press: u64,
        mount: Outcome,
        guider: Outcome,
    },
}

/// An operator's answer that was not recorded when it was given, since what it
/// asked for had not returned.
pub(crate) struct UnrecordedAnswer {
    pub(crate) answered: Entry,
    pub(crate) given: std::time::SystemTime,
    /// The journal of the session it was given in. It holds nothing once that
    /// session is closed.
    pub(crate) journal: Arc<Detachable>,
}

/// The mount and PHD2 as claimed for a session. Dropping it stops the cutoff
/// and any further connecting to PHD2.
pub(crate) struct Mount {
    pub(crate) setup: MountSetup,
    pub(crate) meridian: Meridian,
    running: RunningMount<Guided<Phd2Control, Phd2Client>, Arc<Detachable>>,
    journal: Arc<Detachable>,
    /// The operator has confirmed the mount at this claim's gate.
    confirmed: AtomicBool,
    /// A Stop that did not go through this claim's gate was noted there.
    stopped_elsewhere: AtomicBool,
    pub(crate) phd2: Phd2Client,
    client: Client,
    /// The PHD2 connection whose equipment was connected and checked; 0 for
    /// none.
    checked: AtomicU64,
    /// The task that connects PHD2 again, while one is to.
    reconnecting: Mutex<Option<AbortHandle>>,
}

impl Drop for Mount {
    fn drop(&mut self) {
        self.leave_guider();
    }
}

/// What the operator has to answer before the sequence may go on.
pub(crate) enum Question {
    Connect(ConnectPrompt),
    State(StatePrompt),
    StandDown(StandDownPrompt),
    // Those about PHD2 name the connection they were asked on: the answer
    // is for that one alone.
    GuiderConnect(u64),
    Guiding(u64),
    DitherScale(u64),
    GuiderRecovery(u64),
}

/// What of the plan decides which questions are asked.
#[derive(Clone, Copy)]
pub(crate) struct Needs {
    /// It has lights, so PHD2 is used.
    pub(crate) lights: bool,
    pub(crate) dithers: bool,
    /// The sequence holds a lost guider.
    pub(crate) lost: bool,
}

const NOT_LISTED: &str = "the INDI server does not list the configured mount";

/// Whether `status` has a reading of the mount's connection within `within`.
async fn listed(status: &IndiMountStatus, within: Duration) -> bool {
    let until = Instant::now() + within;
    while matches!(status.report().connection, Reading::Unknown(_)) {
        if Instant::now() >= until {
            return false;
        }
        sleep(AGAIN).await;
    }
    true
}

/// Refuses, in the words [`attach`] would, a mount the server has not listed
/// by the end of its connect deadline. It only reads. A lost connection
/// refuses nothing here.
pub(crate) async fn check_listed(client: &Client, setup: &MountSetup) -> Result<(), String> {
    let status = IndiMountStatus::new(client.clone(), &setup.device);
    if !listed(&status, setup.deadlines.connect).await && client.snapshot().is_connected() {
        return Err(NOT_LISTED.to_owned());
    }
    Ok(())
}

/// Claims the mount and starts its gate with the tracking cutoff, which runs
/// until the [`Mount`] is dropped. There is no other way to a `Mount`, so none
/// is without it. PHD2's client is made and not connected. Nothing is sent.
/// With no `journal` (no session is open) the claim is made as a session's
/// is after it closed: every command that needs a record is refused (ADR 0053).
pub(crate) async fn attach(
    config: &Config,
    setup: MountSetup,
    meridian: Meridian,
    journal: Option<Held>,
    support: PathBuf,
    news: UnboundedSender<News>,
) -> Result<Mount, String> {
    let others = [&config.camera, &config.filter_wheel];
    if others
        .iter()
        .any(|role| role.as_ref().is_some_and(|r| r.device == setup.device))
    {
        return Err("the mount and another role name one device".to_owned());
    }
    let (client, mut claims) = Client::new(config.indi_address);
    let within = setup.deadlines.connect;
    client
        .connect(within)
        .await
        .map_err(|error| error.to_string())?;
    let handle = claims
        .take(&setup.device)
        .ok_or("the mount's device was claimed twice")?;
    let status = IndiMountStatus::new(client.clone(), &setup.device);
    if !listed(&status, within).await {
        return Err(NOT_LISTED.to_owned());
    }
    let guider = GuiderSetup {
        address: config.phd2.address,
        expected: setup.expected.clone(),
        deadlines: setup.guider,
        support,
    };
    // The calibration record is read here: not on the runtime's thread, where a
    // stalled disk would hold Stop until the read is given up (ADR 0095).
    let (deadlines, settle, limits) = (setup.deadlines, setup.settle, setup.limits);
    let claimed = client.clone();
    let journal = Arc::new(journal.map_or_else(Detachable::none, Detachable::new));
    let recording = journal.clone();
    let started = BlockingThreads.run(move || {
        start_guided_mount_with_cutoff(
            claimed,
            handle,
            recording,
            deadlines,
            settle,
            limits,
            KEEP_EVERY,
            guider,
            meridian,
            move |alert| {
                let _ = news.send(News::Alert(alert));
            },
        )
    });
    let (running, phd2) = started.await.ok_or("claiming the mount failed")?;
    Ok(Mount {
        setup,
        meridian,
        running,
        journal,
        confirmed: AtomicBool::new(false),
        stopped_elsewhere: AtomicBool::new(false),
        phd2,
        client,
        checked: AtomicU64::new(0),
        reconnecting: Mutex::new(None),
    })
}

impl Mount {
    pub(crate) fn gate(&self) -> &Arc<GuidedMountGate<Arc<Detachable>>> {
        &self.running.gate
    }

    /// The operator's confirmation of the mount, of exactly what was shown.
    /// `earlier` is the report of a finished cutoff of an earlier claim: it
    /// stands down only as ADR 0048 allows, by this confirmation of a stopped
    /// mount.
    pub(crate) fn confirm_state(
        &self,
        prompt: StatePrompt,
        acknowledged: &SyncData,
        earlier: Option<CutReport>,
    ) -> Result<(), String> {
        if let Some(earlier) = earlier {
            self.gate().inherit_cutoff(earlier);
        }
        self.gate()
            .confirm_state(prompt, Some(acknowledged))
            .map_err(|why| format!("the mount's state was not confirmed: {why}"))?;
        self.confirmed.store(true, Ordering::SeqCst);
        Ok(())
    }

    /// A Stop is about to be sent through another claim's gate: this one's is
    /// told, and sends nothing for it (ADR 0092).
    pub(crate) fn note_stop_sent_elsewhere(&self) {
        self.stopped_elsewhere.store(true, Ordering::SeqCst);
        self.gate().note_stop_sent_elsewhere();
    }

    /// The report of this claim's cutoff for the claim that takes its place.
    /// One still under way is not taken over, since the new claim times its
    /// own, unless a Stop cut into it: its end was then not seen, and it is
    /// handed on as not confirmed (ADR 0092).
    pub(crate) fn cutoff_to_hand_on(&self) -> Option<CutReport> {
        let mut cut = self.gate().cutoff_report()?;
        if cut.tracking_off == TrackingOff::Pending && self.stopped_elsewhere.load(Ordering::SeqCst)
        {
            cut.tracking_off = TrackingOff::NotConfirmed;
        }
        Some(cut)
    }

    /// Whether a cutoff of an earlier claim that this one took over has still
    /// not been stood down, once the mount is confirmed. This claim's cutoff
    /// acting on the mount again does not end that.
    pub(crate) fn earlier_cutoff_in_force(&self) -> bool {
        self.confirmed() && self.gate().cutoff_report().is_some_and(|cut| cut.inherited)
    }

    pub(crate) fn confirmed(&self) -> bool {
        self.confirmed.load(Ordering::SeqCst)
    }

    /// Whether this claim's cutoff may still act, for which the Mac is kept
    /// awake (ADR 0049). An unknown mount is sent nothing. Nor is a stopped
    /// one, which is unknown if it starts to track without being told; but a
    /// cutoff that has begun is seen to its end.
    pub(crate) fn cutoff_can_act(&self) -> bool {
        match self.gate().state() {
            State::Unknown(_) => false,
            State::Known(Phase::Stopped) => self
                .gate()
                .cutoff_report()
                .is_some_and(|cut| cut.tracking_off == TrackingOff::Pending),
            State::Known(_) => true,
        }
    }

    /// Whether PHD2 has answered on the connection that is up. Until it has,
    /// this claim is not known to be able to stop its capture. It says nothing
    /// of whether a command is sent: the cutoff sends `stop_capture` over any
    /// connection there is.
    pub(crate) fn guider_answered(&self) -> bool {
        self.phd2.has_answered()
    }

    /// From here until [`Self::leave_guider`] or the claim is dropped, PHD2
    /// is connected again whenever there is no connection, so that the cutoff
    /// can stop it (ADR 0055, ADR 0059, ADR 0061). A connection on which PHD2
    /// no longer answers is closed and made anew (ADR 0069). Neither asks
    /// PHD2 to change anything, and every confirmation lapses with the lost
    /// connection. A connection that has not been read is read, for an open
    /// session's claim (ADR 0015) and a kept one (ADR 0073). While one task
    /// does this, a call starts no other.
    pub(crate) fn keep_guider_connected(&self) {
        let mut task = self
            .reconnecting
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        task.get_or_insert_with(|| {
            let (phd2, within) = (self.phd2.clone(), self.setup.guider.connect);
            tokio::spawn(async move {
                loop {
                    // It fails while connected, and while PHD2 is away.
                    let _ = phd2.connect(within).await;
                    // Also one that was being read when its session closed.
                    if phd2.unread() {
                        phd2.refresh().await;
                    }
                    sleep(WATCH_AGAIN).await;
                    phd2.drop_if_silent().await;
                }
            })
            .abort_handle()
        });
    }

    /// Ends [`Self::keep_guider_connected`]. A connection there is stays.
    pub(crate) fn leave_guider(&self) {
        let task = self
            .reconnecting
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(task) = task {
            task.abort();
        }
    }

    /// Whether PHD2's connection is still the one `asked` names: an answer to
    /// a question asked on another is not taken.
    pub(crate) fn guider_still(&self, asked: Option<u64>) -> Result<(), String> {
        if self.guider_connection() == asked {
            return Ok(());
        }
        Err(
            "the connection to PHD2 changed since this was asked: nothing was confirmed or sent"
                .to_owned(),
        )
    }

    /// Which connection to PHD2 is up, if one is.
    pub(crate) fn guider_connection(&self) -> Option<u64> {
        self.phd2.standing().map(|standing| standing.connection)
    }

    /// The session is closed: its journal is let go. Where this is its last
    /// holder, the wait for its writes is on a thread of its own, which the
    /// runtime does not wait for at its end.
    pub(crate) fn leave_session(&self) {
        // What keeps PHD2 connected for a session reads from it too.
        self.leave_guider();
        drop(self.journal.detach());
    }

    /// The journal of the claim's session, for as long as it is open.
    pub(crate) fn journal(&self) -> Arc<Detachable> {
        self.journal.clone()
    }

    pub(crate) fn report(&self) -> MountReport {
        IndiMountStatus::new(self.client.clone(), &self.setup.device).report()
    }

    /// The pointing of a sequence, with the same cutoff settings as the
    /// cutoff's.
    pub(crate) fn pointing(
        &self,
        config: &Config,
        solver: postvorta_astap::Astap,
        centering: center::Centering<BlockingThreads, SystemTime>,
    ) -> Points {
        let settings = Settings {
            meridian: self.meridian,
            exposure_margin: self.setup.exposure_margin,
            centering: self.setup.centering,
            settle: config.phd2.settle,
            dither_pixels: config.phd2.dither_pixels,
            star_loss: config.phd2.star_loss,
        };
        Pointed::new(
            self.gate().clone(),
            self.phd2.clone(),
            solver,
            centering,
            settings,
        )
    }

    /// Connects to PHD2's event server, if there is no connection, and reads
    /// its state. Nothing that changes PHD2 is sent.
    async fn reach_guider(&self) -> Result<(), String> {
        if self.phd2.standing().is_none() {
            let connected = self.phd2.connect(self.setup.guider.connect).await;
            // It may have been connected meanwhile, beside this.
            if let Err(error) = connected
                && self.phd2.standing().is_none()
            {
                return Err(error.to_string());
            }
        }
        self.phd2.refresh().await;
        Ok(())
    }

    /// The next thing the operator has to answer, `None` when the sequence
    /// may run. The error says what is not known. It connects to PHD2 and
    /// reads; it sends neither the mount nor PHD2 a command.
    ///
    /// PHD2 is connected for every plan, darks alone too, and before the
    /// mount can be confirmed: the cutoff stops its capture over this
    /// connection.
    pub(crate) async fn question(&self, needs: Needs) -> Result<Option<Question>, String> {
        let reached = self.reach_guider().await;
        let until = Instant::now() + self.setup.deadlines.connect;
        let link = loop {
            let reading = self.report().connection;
            if let Some(link) = reading.settled() {
                break Some(*link);
            }
            // A driver that failed to connect may be asked again.
            if matches!(reading, Reading::Alert(_)) {
                break Some(Link::Disconnected);
            }
            if Instant::now() >= until {
                break None;
            }
            sleep(AGAIN).await;
        };
        let link = link.ok_or("whether the mount's driver is connected is not known")?;
        if link == Link::Disconnected {
            let prompt = self.gate().ask_connect().map_err(|why| why.to_string())?;
            return Ok(Some(Question::Connect(prompt)));
        }
        if let State::Unknown(cause) = self.gate().state() {
            let until = Instant::now() + self.setup.limits.status_timeout;
            loop {
                match self.gate().ask_state() {
                    Ok(prompt) => return Ok(Some(Question::State(prompt))),
                    Err(why) if Instant::now() >= until => {
                        return Err(format!(
                            "the mount's state is unknown ({cause}) and cannot be confirmed from \
                             its reports: {why}"
                        ));
                    }
                    Err(_) => sleep(AGAIN).await,
                }
            }
        }
        // Only a plan with lights moves the mount.
        if needs.lights
            && let Ok(prompt) = self.gate().ask_stand_down()
        {
            return Ok(Some(Question::StandDown(prompt)));
        }
        // Said only now: an unreachable PHD2 does not hold up the mount's
        // questions, and the cutoff sends nothing before they are answered.
        reached?;
        if !needs.lights {
            return Ok(None);
        }
        let standing = self
            .phd2
            .standing()
            .ok_or("the connection to PHD2 closed")?;
        Ok(self.guider_question(standing, needs))
    }

    fn guider_question(&self, standing: Phd2Standing, needs: Needs) -> Option<Question> {
        let on = standing.connection;
        if self.checked.load(Ordering::SeqCst) != on {
            Some(Question::GuiderConnect(on))
        } else if needs.lost {
            Some(Question::GuiderRecovery(on))
        } else if !standing.guiding_confirmed {
            Some(Question::Guiding(on))
        } else if needs.dithers && !standing.dither_scale_confirmed {
            Some(Question::DitherScale(on))
        } else {
            None
        }
    }

    /// The operator said that the mount's driver may be connected. The outer
    /// error is the gate's refusal of the answer; the inner one is how a
    /// command that it took ended.
    pub(crate) async fn connect(
        &self,
        prompt: ConnectPrompt,
        command_id: &str,
    ) -> Result<Result<(), String>, String> {
        let done = self.gate().connect(prompt, Some(command_id)).await;
        Ok(succeeded(&done.map_err(|why| why.to_string())?.outcome))
    }

    /// The operator said that PHD2's equipment may be connected. The profile
    /// and the equipment are checked against the configuration. The errors are
    /// as for [`Self::connect`].
    pub(crate) async fn connect_guider(
        &self,
        command_id: &str,
    ) -> Result<Result<(), String>, String> {
        let connection = self
            .phd2
            .standing()
            .ok_or("the connection to PHD2 closed")?
            .connection;
        self.gate().confirm_guider_connect()?;
        let done = self
            .gate()
            .connect_guider(&self.setup.expected.profile, Some(command_id))
            .await
            .map_err(|why| why.to_string())?;
        if let Err(why) = succeeded(&done.outcome) {
            return Ok(Err(why));
        }
        self.phd2.refresh().await;
        self.checked.store(connection, Ordering::SeqCst);
        Ok(Ok(()))
    }
}

/// Why a command did not end as done.
fn succeeded(outcome: &Outcome) -> Result<(), String> {
    match outcome {
        Outcome::Done => Ok(()),
        Outcome::Refused(why) => Err(format!("refused: {why}")),
        Outcome::Failed(why) => Err(format!("failed: {why}")),
        Outcome::Unknown(why) => Err(format!("the outcome is unknown: {why}")),
    }
}

/// A PHD2 client for reading only: its control object is dropped, so nothing
/// can be sent through it that changes PHD2.
pub(crate) fn reader(config: &Config) -> Phd2Client {
    let (_, deadlines) = config.stop_waits(STOP_WAIT);
    Phd2Client::new(config.phd2.address, no_equipment(), deadlines).0
}

/// For a client that checks no equipment.
fn no_equipment() -> Expected {
    Expected {
        profile: String::new(),
        frame_size: postvorta_model::FrameSize {
            width: 0,
            height: 0,
        },
        camera: String::new(),
        mount: String::new(),
    }
}

/// The records of a Stop that has no session: there is no journal for them.
struct NoRecord;

impl IntentJournal for NoRecord {
    fn step_intent(
        &self,
        _intent: Intent,
    ) -> (
        StepId,
        impl Future<Output = Result<(), JournalError>> + Send,
    ) {
        (StepId(0), ready(Ok(())))
    }

    fn step_outcome(
        &self,
        _step: StepId,
        _result: StepResult,
        _reported: &str,
    ) -> impl Future<Output = Result<(), JournalError>> + Send {
        ready(Ok(()))
    }
}

/// Stands in for the mount in the gate that stops PHD2 alone: it sends
/// nothing.
struct NoMount;

impl NoMount {
    fn nothing() -> Outcome {
        Outcome::Refused("no mount is attached".to_owned())
    }
}

impl MountControl for NoMount {
    async fn connect(&self) -> Outcome {
        Self::nothing()
    }

    async fn goto(
        &self,
        _target: OfDate,
        _authorize: &(dyn Fn(&mut dyn FnMut()) -> bool + Send + Sync),
    ) -> Outcome {
        Self::nothing()
    }

    async fn set_tracking(&self, _tracking: Tracking) -> Outcome {
        Self::nothing()
    }

    async fn abort(&self) -> Outcome {
        Self::nothing()
    }
}

/// What a Stop's own gates are made with. Nothing of it is used by a Stop.
fn stop_gate<C: MountControl>(
    control: C,
    status: IndiMountStatus,
    within: Duration,
) -> MotionGate<C, NoRecord, IndiMountStatus, MonotonicClock> {
    let deadlines = postvorta_motion::Deadlines {
        tracking: within,
        stop: within,
        goto: within,
    };
    let degree =
        postvorta_model::Degrees::new(1.0).unwrap_or_else(|| unreachable!("it is in range"));
    let limits = postvorta_motion::Limits {
        status_timeout: STOP_WAIT,
        position_jump: degree,
        arrival: degree,
        meridian_margin: postvorta_model::Hours::new(0.0)
            .unwrap_or_else(|| unreachable!("it is in range")),
    };
    MotionGate::new(control, NoRecord, status, MonotonicClock, limits, deadlines)
}

/// Sends the mount's abort over a connection of its own. Nothing is read from
/// a session and no record is written.
async fn abort_unclaimed(config: &Config, device: &str) -> Outcome {
    let (mount, _) = config.stop_waits(STOP_WAIT);
    let (client, mut claims) = Client::new(config.indi_address);
    let Some(handle) = claims.take(device) else {
        return Outcome::Refused("the mount could not be claimed".to_owned());
    };
    let status = IndiMountStatus::new(client.clone(), device);
    let gate = stop_gate(IndiMountControl::new(handle, mount), status, mount.abort);
    if let Err(error) = client.connect(mount.connect).await {
        return Outcome::Refused(format!("{error}; nothing was sent to the mount"));
    }
    // A refusal means nothing was sent: the driver's properties may not have
    // arrived yet.
    let until = Instant::now() + mount.connect;
    loop {
        let outcome = gate.stop(None).await.outcome;
        if !matches!(outcome, Outcome::Refused(_)) || Instant::now() >= until {
            return outcome;
        }
        sleep(AGAIN).await;
    }
}

/// Sends PHD2's `stop_capture` over a connection of its own, as
/// [`abort_unclaimed`] does for the mount.
async fn stop_capture_unclaimed(config: &Config, device: &str) -> Outcome {
    let (mount, guider) = config.stop_waits(STOP_WAIT);
    // A stop checks no equipment.
    let (phd2, control) = Phd2Client::new(config.phd2.address, no_equipment(), guider);
    // Never connected: this gate has no mount.
    let (client, _) = Client::new(config.indi_address);
    let status = IndiMountStatus::new(client, device);
    let gate = stop_gate(NoMount, status, mount.abort).with_guider(control, phd2.clone());
    if let Err(error) = phd2.connect(guider.connect).await {
        return Outcome::Refused(format!("{error}; nothing was sent to PHD2"));
    }
    let stopped = gate.stop(None).await.guider;
    stopped.unwrap_or_else(|| Outcome::Refused("nothing was sent to PHD2".to_owned()))
}

/// The operator's Stop. With a claim it goes through the claim's gate, which
/// records it while its session is open and knows the mount is unknown
/// afterwards. What that gate cannot reach, or did not get done, and
/// everything where there is no claim, is sent over new connections. Neither
/// the mount nor PHD2 waits for the other, for the second attempt either. The
/// result is sent as [`News::Stopped`]. It is spawned: the core's task does not
/// wait for it.
pub(crate) fn stop(
    config: Arc<Config>,
    device: String,
    session: Option<Arc<Mount>>,
    press: u64,
    news: UnboundedSender<News>,
) {
    tokio::spawn(async move {
        // PHD2's connection may have been lost, or not made yet. Where it is
        // not there, its stop goes beside the gate's and not after it.
        let linked = session
            .as_ref()
            .is_some_and(|mount| mount.phd2.standing().is_some());
        let (mount_ended, mount_through) = oneshot::channel();
        let (guider_ended, guider_through) = oneshot::channel();
        let through = async {
            let Some(mount) = &session else {
                return;
            };
            // Both ends are told as they come, so the whole is not looked at.
            // A receiver that is gone wants nothing of its end.
            let _executed = mount
                .gate()
                .stop_telling(
                    None,
                    |outcome| {
                        let _ = mount_ended.send(outcome.clone());
                    },
                    |outcome| {
                        let _ = guider_ended.send(outcome.cloned());
                    },
                )
                .await;
        };
        let mount = async {
            if session.is_some()
                && let Ok(Outcome::Done) = mount_through.await
            {
                return Outcome::Done;
            }
            abort_unclaimed(&config, &device).await
        };
        let guider = async {
            if linked && let Ok(Some(Outcome::Done)) = guider_through.await {
                return Outcome::Done;
            }
            stop_capture_unclaimed(&config, &device).await
        };
        let ((), mount, guider) = tokio::join!(through, mount, guider);
        let _ = news.send(News::Stopped {
            press,
            mount,
            guider,
        });
    });
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Instant;

    use postvorta_model::UtcSecond;
    use postvorta_store::DataLock;
    use postvorta_store::journal::{Entry, Environment, Journal, SessionStart};
    use postvorta_testkit::indi::{FakeIndiServer, MOUNT};
    use tokio::sync::mpsc::unbounded_channel;

    use super::*;
    use crate::wiring::cutoff_proposal;

    /// How long the stalled append is held, if nothing lets it go sooner.
    const STALL: Duration = Duration::from_secs(5);

    /// A claim of the fake's mount with a session's journal, of which the
    /// claim's gate is the last holder, is let go by `let_go` while an append
    /// is stalled. Neither the runtime's thread nor its end waits for it (ADR
    /// 0030).
    fn last_claim_of_a_stalled_journal(name: &str, let_go: impl FnOnce(Mount)) {
        let name = format!("postvorta-claim-{name}-{}", std::process::id());
        let root = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let indi = FakeIndiServer::start().unwrap();
        let text = format!(
            "data_root = '{}'\n[indi]\naddress = '{}'\n\
             [mount]\ndevice = '{MOUNT}'\nconnect_seconds = 10\ngoto_seconds = 10\n\
             slew_seconds = 20\ntracking_seconds = 1\nabort_seconds = 10\nsettle_seconds = 5\n\
             status_timeout_seconds = 6\nposition_jump_degrees = 0.5\narrival_degrees = 0.05\n\
             meridian_margin_hours = 0.1\n\
             [phd2]\naddress = '127.0.0.1:1'\nprofile = 'Guide'\nframe_width = 1280\n\
             frame_height = 960\ncamera = 'ZWO ASI Camera'\n\
             mount = 'INDI Mount [EQMod Mount]'\nread_seconds = 2\nconnect_seconds = 5\n\
             stop_seconds = 5\npoll_seconds = 0.01\nsettle_margin_seconds = 0.5\n\
             calibration_seconds = 10\nsettle_time_seconds = 0\nsettle_timeout_seconds = 2\n\
             [centering]\ntolerance_degrees = 0.05\nmax_attempts = 2\nexposure_seconds = 0.8\n\
             gain = 139\noffset = 21\n\
             [meridian]\nh_max_seconds = 900\nh_end_seconds = 3600\ncutoff_lead_seconds = 60\n\
             exposure_margin_seconds = 0.5\n",
            root.display(),
            indi.address(),
        );
        let config = Config::parse(&text).unwrap();
        let setup = config.mount_setup().unwrap().unwrap();
        let proposal = cutoff_proposal(&config.meridian, &setup.limits).unwrap();
        let meridian = proposal
            .approve(proposal.h_max(), proposal.h_end())
            .unwrap();

        // The writer stalls ahead of every record but the first.
        let (stalled, has_stalled) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        let first = AtomicBool::new(true);
        let environment = Environment {
            clock: Box::new(move || {
                if !first.swap(false, Ordering::SeqCst) {
                    let _ = stalled.send(());
                    let _ = released.recv_timeout(STALL);
                }
                std::time::SystemTime::now()
            }),
            ..Environment::default()
        };
        let start = SessionStart {
            plan: serde_json::json!({}),
            frames: Vec::new(),
        };
        let session = SessionId::new(UtcSecond::new(2026, 1, 2, 3, 4, 5).unwrap(), [0; 3]);
        let lock = DataLock::acquire(&root).unwrap();
        let journal = Journal::create(lock, environment, session, "a-run".into(), start).unwrap();
        let journal = Arc::new(journal);

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let claim = runtime.block_on(async {
            let (news, _heard) = unbounded_channel();
            let claimed = Some(journal.clone().into());
            attach(&config, setup, meridian, claimed, root.clone(), news)
                .await
                .unwrap()
        });
        let _pending = journal.append(Entry::SessionEnded {
            reason: "test".into(),
        });
        has_stalled.recv_timeout(STALL).unwrap();
        drop(journal);

        let started = Instant::now();
        runtime.block_on(async {
            let_go(claim);
            // The claim's stopped tasks let go of the gate on this thread.
            sleep(Duration::from_millis(100)).await;
        });
        drop(runtime);
        let took = started.elapsed();
        // It fails where the stall has already given up.
        let _ = release.send(());
        // The data root is free once the journal is written.
        let until = Instant::now() + STALL;
        while let Err(error) = DataLock::acquire(&root) {
            assert!(Instant::now() < until, "{error}");
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = std::fs::remove_dir_all(&root);
        assert!(took < Duration::from_secs(3), "{took:?}");
    }

    #[test]
    fn a_claim_that_is_dropped_is_not_held_by_a_stalled_append() {
        last_claim_of_a_stalled_journal("dropped", drop);
    }

    #[test]
    fn a_session_that_is_left_does_not_hold_the_end_of_the_runtime() {
        last_claim_of_a_stalled_journal("left", |claim| claim.leave_session());
    }
}
