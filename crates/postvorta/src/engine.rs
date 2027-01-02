//! The core's task: the one owner of the session (ADR 0030;
//! docs/07-architecture.md, sections 4 and 5).
//!
//! Commands reach it through [`crate::commands`] and its state leaves through
//! a `watch` channel, which keeps only the latest snapshot. Nothing here waits
//! for a client. While a sequence runs or a session opens, the task goes on
//! publishing, takes note of Stop and refuses other commands.
//!
//! Without a configured mount it runs the sequence with the camera and the
//! wheel, and sends neither a mount nor PHD2 anything. With one, every session
//! claims the mount and PHD2 ([`crate::mounted`]), starts only after the
//! operator approved the tracking cutoff, points, guides and dithers, and Stop
//! is sent to both, with or without a session. The mount is read from startup,
//! and the cutoff of a confirmed mount goes on after its session (ADR 0047).
//! The operator can also approve the limits and confirm the mount with no
//! session at all (ADR 0053).
//!
//! While a session is active or paused, or a tracking cutoff may still act,
//! the Mac is kept awake ([`crate::keep_awake`]).

use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::path::PathBuf;
use std::pin::pin;
#[cfg(test)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, SystemTime};

use postvorta_core::plan::{Block, Plan};
use postvorta_core::pointing::Pointing;
use postvorta_core::sequence::{
    Ended, FrameState, Pause, Progress, Sequence, check_new_session, frame_states,
};
use postvorta_core::stop::Presses;
use postvorta_indi::{
    Client, DeviceWatch, IndiCamera, IndiCameraStatus, IndiFilterWheelStatus, IndiMountStatus,
    read_listed, reads_as_assigned,
};
use postvorta_model::{
    Availability, CameraReport, DeviceEvent, FilterWheelReport, FrameId, GuiderReport,
    GuiderStatus, ImagingRole, InWords, Link, MountReport, MountStatus, Outcome, PierSide, Reading,
    SessionId, Solver, UtcSecond, Why, for_operator,
};
use postvorta_motion::{
    CutReport, FlipPrompt, NoStandDown, Plan as Meridian, Proposal, SecondSide, StandDownPrompt,
    State, SyncData, TrackingOff,
};
use postvorta_phd2::Client as Phd2Client;
use postvorta_store::commit::Unclaimed;
use postvorta_store::fs::{Disk, FileSystem};
use postvorta_store::journal::answers::{self, AnswerLog, KEEP_RUNS};
use postvorta_store::journal::{
    CameraReadings, Choice, Disconnectable, Entry, Environment, Finding, FindingDecision,
    GuiderReadings, Journal, MountReadings, Readings, RecordedReading, RecordedStep, Role,
    SessionStart, WheelReadings, Writers, utc,
};
use postvorta_store::reconcile::{Acceptance, AnsweredRecord, InJournal, Report, Resolution};
use serde_json::{Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::{oneshot, watch};
use tokio::time::{Instant, MissedTickBehavior, interval, sleep, timeout};

use crate::commands::{Command, Commands, Inbox, Job, Reply};
use crate::config::{Config, Device, MountSetup, StepDeadlines};
use crate::data_root::Watch;
use crate::keep_awake::{Awake, KeepAwake};
use crate::mounted::{self, Mount, Needs, News, Points, Question, UnrecordedAnswer};
use crate::preview::Previews;
use crate::snapshot;
use crate::token;
use crate::wiring::{
    BlockingThreads, Connected, SessionError, TokioTimer, Wheel, accept_finding, capture_either,
    centering, connect_camera, connect_devices, cutoff_proposal, new_session, on_own_thread,
    open_session, resolve_step, start_solver,
};

/// How often the readings are looked at and a changed state is published. A
/// choice, not a measurement.
const PUBLISH_EVERY: Duration = Duration::from_millis(100);
/// How many messages the state holds (docs/07-architecture.md, section 5).
const MESSAGES: usize = 50;
/// How many alerts of the tracking cutoff the state holds, apart from the
/// messages, which would push them out. A choice, not a measurement.
const ALERTS: usize = 20;
/// How long the data root's lock is waited for after a session was closed,
/// whose parts are dropped on a thread of their own.
const LOCK_WAIT: Duration = Duration::from_secs(10);

/// Why a mount is not claimed with no session while its driver is not
/// connected (ADR 0053).
const MOUNT_NOT_CONNECTED: &str = "the mount's driver is not connected, and connecting it is a \
     command that needs a session's record: connect it where it is controlled, or open a session";

/// The status until the first listing of the sessions has ended (ADR 0088).
/// Not `starting`, which is a session being opened and which Stop changes.
const STARTING_UP: &str = "starting_up";

/// The pause of a stopped capture path: the page's alert has the reason.
const PATH_STOPPED_PAUSE: &str =
    "capture stopped: the alert \"The capture path has stopped\" says why";

/// The most frames a plan from the interface may have. Every frame is held in
/// memory and sent in every snapshot, so a mistyped count must not be taken.
/// A choice, not a measurement.
const MOST_FRAMES: u64 = 10_000;

/// How long a listing of the sessions is waited for before it is given up
/// (ADR 0091). A choice, not a measurement.
pub(crate) const LIST_LIMIT: Duration = Duration::from_secs(10);

/// How long one file operation on the data root may take while a session is
/// opened, or a decision on it recorded, before that is given up (ADR 0093).
/// In an open session one that takes longer is alerted and waited for (ADR
/// 0097). The calibration record's save, read and removal are given the same
/// (ADR 0094, ADR 0095). A choice, not a measurement.
pub(crate) const DISK_LIMIT: Duration = Duration::from_secs(10);

/// Runs the calibration record's save and waits for it, but no longer than
/// `limit` (ADR 0094). The save has a thread of its own, not one of the
/// runtime's, which would wait for it at its end, on a hung disk for ever.
/// What becomes of a save that was given up goes to `late`.
async fn save_within(
    limit: Duration,
    save: impl FnOnce() -> Result<(), String> + Send + 'static,
    late: impl FnOnce(Result<(), String>) + Send + 'static,
) -> Result<(), String> {
    let (done, mut saved) = oneshot::channel();
    thread::Builder::new()
        .name("calibration".into())
        .spawn(move || {
            if let Err(result) = done.send(save()) {
                late(result);
            }
        })
        .map_err(|error| format!("recording it failed: {error}"))?;
    let ended = match timeout(limit, &mut saved).await {
        Ok(ended) => ended.ok(),
        Err(_) => {
            // Closed first: one that ends from here on goes to `late`, and
            // one that ended just before is taken here.
            saved.close();
            match saved.try_recv() {
                Ok(ended) => Some(ended),
                Err(_) => {
                    return Err(format!(
                        "the calibration record's save did not return within {} s; whether it \
                         was saved is not known. You are told if it returns, and until then the \
                         check cannot be recorded and no recalibration is sent",
                        limit.as_secs()
                    ));
                }
            }
        }
    };
    ended.unwrap_or_else(|| Err("recording it failed".to_owned()))
}

/// The file system a session is opened through. A test puts another in its
/// place.
pub(crate) type Files = Arc<dyn Fn() -> Box<dyn FileSystem> + Send + Sync>;

/// What a session is opened on: what its journal writes through, and the file
/// system of everything else.
struct OnDisk {
    journal: Environment,
    files: Files,
}

/// Reads the sessions in a data root, on a thread of its own. A test puts
/// another in its place, to hold the listing back.
pub(crate) type Lister = Arc<dyn Fn(PathBuf) -> io::Result<Vec<String>> + Send + Sync>;

/// What a new session's journal writes through. A test puts another in its
/// place, to hold a record back.
pub(crate) type Recorder = Arc<dyn Fn(Writers) -> Environment + Send + Sync>;

/// Removes the old answer logs under a data root, given the run's ID, and says
/// how many it removed.
pub(crate) type Pruner = Arc<dyn Fn(PathBuf, String) -> io::Result<usize> + Send + Sync>;

/// What the snapshot says of the mount when none is configured.
const MOUNT_NOTE: &str = "Postvorta is not connected to the mount here: it does not point, guide \
     or stop it, sends it nothing and will not stop its tracking.";
/// Said while an open session's confirmed claim has no PHD2 connection that
/// has answered (ADR 0061).
const SESSION_WITHOUT_PHD2: &str = "The tracking cutoff of this session's mount has no \
     connection to PHD2; Postvorta keeps trying to connect. While there is none it cannot stop \
     PHD2, and a guide pulse may then start the RA motor again after tracking is turned off.";
/// Said while a kept claim has no PHD2 connection that has answered
/// (ADR 0055).
const KEPT_WITHOUT_PHD2: &str = "The tracking cutoff of the mount as confirmed earlier has no \
     connection to PHD2; Postvorta keeps trying to connect. While there is none it cannot stop \
     PHD2, and a guide pulse may then start the RA motor again after tracking is turned off.";
/// With a mount configured and no tracking cutoff.
const UNCLAIMED_NOTE: &str = "No tracking cutoff is running and Postvorta will not stop the \
     mount's tracking. Start or resume a session and confirm the mount to have one. Stop is still \
     sent to the mount and PHD2.";
const HELD_NOTE: &str = "No session is open. The tracking cutoff of the mount as confirmed \
     earlier is still running. A cutoff sends nothing while the mount's state is unknown.";
const EARLIER_NOTE: &str = "The mount is not yet confirmed for this session. The tracking cutoff \
     of the earlier confirmation is still running.";
/// The alert for a mount with no cutoff.
const NO_CUTOFF: &str = "Postvorta will not stop tracking, so check the mount: no tracking \
     cutoff is running";
/// Said from the confirmation on, while a cutoff taken over from an earlier
/// claim holds (ADR 0048, ADR 0052).
const EARLIER_IN_FORCE: &str = "The tracking cutoff of an earlier confirmation has not been \
     stood down: the mount was confirmed while it tracked, so go-to and tracking on are refused. \
     To stand it down, stop the mount if it still tracks and confirm the stopped mount when \
     asked, or let a confirmed flip do so.";
/// The same, of a claim that has no session, the `mount` command's or one
/// kept after its session, where there is no session's question and no flip
/// (ADR 0063, ADR 0072).
const EARLIER_IN_FORCE_NO_SESSION: &str = "The tracking cutoff of an earlier confirmation has not \
     been stood down: the mount was confirmed while it tracked, so go-to and tracking on are \
     refused. To stand it down, confirm the stopped mount when asked, after Stop or the cutoff has \
     stopped it. If the mount's state is unknown, use the mount command with no session open.";
/// The same, of a kept claim while a session is being resolved, which is
/// offered nothing: the confirmation of that session's mount takes the cutoff
/// over (ADR 0052, ADR 0072).
const EARLIER_IN_FORCE_RESOLVING: &str = "The tracking cutoff of an earlier confirmation has not \
     been stood down: the mount was confirmed while it tracked, so go-to and tracking on are \
     refused. To stand it down, finish resolving and resume the session, then confirm its mount \
     when asked, after Stop or the cutoff has stopped it.";
const CLAIMED_NOTE: &str = "A session holds the mount and its tracking cutoff is running. A \
     cutoff sends nothing while the mount's state is unknown.";

type Seq = Sequence<IndiCamera, Wheel, BlockingThreads, TokioTimer, Option<Points>>;

/// A sequence with its devices.
struct Live {
    sequence: Seq,
    events: DeviceWatch,
    /// The plan has lights.
    lights: bool,
    dithers: bool,
}

/// What the readings are read from. Neither can command a device.
struct Sources {
    camera: Option<IndiCameraStatus>,
    wheel: Option<IndiFilterWheelStatus>,
    mount: Option<IndiMountStatus>,
    /// PHD2 as read to decide on an unknown step. It has no control object.
    guider: Option<Phd2Client>,
}

impl Sources {
    fn new(config: &Config, client: &Client) -> Self {
        Self {
            camera: config
                .camera
                .as_ref()
                .map(|role| IndiCameraStatus::new(client.clone(), &role.device)),
            wheel: config
                .filter_wheel
                .as_ref()
                .map(|role| IndiFilterWheelStatus::new(client.clone(), &role.device)),
            mount: config
                .mount
                .as_ref()
                .map(|role| IndiMountStatus::new(client.clone(), &role.device)),
            guider: None,
        }
    }
}

/// The devices as one publish of the state read them. The state is written
/// from it, and so is the record of an answer: the two cannot differ (ADR
/// 0064).
#[derive(Default)]
struct Seen {
    camera: Option<CameraReport>,
    /// `None` where the configuration says there is no wheel.
    wheel: Option<Option<FilterWheelReport>>,
    mount: Option<MountReport>,
    /// PHD2 as the claim, of a session or kept, has it.
    claimed_guider: Option<GuiderReport>,
    /// The claim's connection to PHD2 has not read it.
    claimed_guider_unread: bool,
    /// PHD2 as read to decide on an unknown step.
    read_guider: Option<GuiderReport>,
}

/// A session that waits for the operator's approval of the cutoff.
enum Opening {
    Start(Box<Plan>),
    /// Whether the operator has said, with Resume, that the devices that are
    /// not connected may be.
    Reopen(SessionId, bool),
}

/// What an open question asks for.
enum Ask {
    /// The hour angle the tracking cutoff stops at, before a session with a
    /// mount is opened.
    CutoffLimit(Opening),
    /// The same, with no session: only the mount is claimed (ADR 0053).
    HoldLimit,
    /// A question about the mount or PHD2 before the sequence goes on.
    Mount(Question),
    /// With the connection to PHD2 it was asked on, if one was up.
    Recalibration(Option<u64>),
    CalibrationSide(PierSide),
    /// The stand-down offered after a finished sequence (issue #367, ADR 0062,
    /// ADR 0078), while one with no light that is not saved is paused or
    /// stopped (ADR 0066, ADR 0078), or with no session (ADR 0063). Nothing
    /// waits for it, and answering it runs nothing.
    StandDown(StandDownPrompt),
    /// The meridian flip, which only the gate can offer (ADR 0011).
    Flip(FlipPrompt),
    Target {
        expected: Option<PierSide>,
    },
    SyncData(SyncData),
    Cover {
        block: usize,
    },
    Uncover {
        block: usize,
    },
    DevicesChanged,
    Retake {
        frames: Vec<FrameId>,
    },
    Finding {
        frame: FrameId,
        attempt: u32,
        finding: Finding,
        decision: FindingDecision,
    },
    Step {
        step: u64,
        command: RecordedStep,
        /// The device's state as read and shown, for a step that needs it.
        shown: Option<String>,
    },
}

impl Ask {
    fn kind(&self) -> &'static str {
        match self {
            Self::Cover { .. } => "cover",
            Self::Uncover { .. } => "uncover",
            Self::DevicesChanged => "devices_changed",
            Self::CutoffLimit(_) | Self::HoldLimit => "cutoff_limit",
            Self::Mount(Question::Connect(_)) => "mount_connect",
            Self::Mount(Question::State(_)) => "mount_state",
            Self::Mount(Question::StandDown(_)) | Self::StandDown(_) => "cutoff_stand_down",
            Self::Mount(Question::GuiderConnect(_)) => "guider_connect",
            Self::Mount(Question::Guiding(_)) => "guiding",
            Self::Mount(Question::DitherScale(_)) => "dither_scale",
            Self::Mount(Question::GuiderRecovery(_)) => "guider_recovery",
            Self::Recalibration(_) => "recalibration",
            Self::CalibrationSide(_) => "calibration_side",
            Self::Flip(_) => "flip",
            Self::Target { .. } => "target",
            Self::SyncData(_) => "sync_data",
            Self::Retake { .. } => "retake",
            Self::Finding { .. } => "finding",
            Self::Step { .. } => "unknown_step",
        }
    }

    /// The command that answers it.
    fn verb(&self) -> &'static str {
        match self {
            Self::Retake { .. } | Self::Finding { .. } | Self::Step { .. } => "resolve",
            _ => "confirm",
        }
    }

    /// Whether answering it lets the sequence go on, so that a Stop withdraws
    /// it.
    fn runs_on(&self) -> bool {
        !matches!(
            self,
            Self::Finding { .. } | Self::Step { .. } | Self::CalibrationSide(_)
        )
    }
}

/// What became of the latest Stop sent to the mount and PHD2.
struct Stopping {
    press: u64,
    /// `None` while it is being sent.
    outcome: Option<(Outcome, Outcome)>,
}

/// A question with its one-time ID. A later issue's question is another
/// [`Ask`].
struct Prompt {
    id: String,
    ask: Ask,
    text: String,
    /// The earlier cutoff that `text` says the answer takes over.
    takes_over: Option<CutReport>,
}

/// A session on disk that waits for the operator's decisions.
struct Resolving {
    session: SessionId,
    report: Report,
}

/// What the snapshot is made of.
struct View {
    status: &'static str,
    session: Option<SessionId>,
    /// The sessions in the data root; `None` before the first listing, and
    /// after one that failed.
    sessions: Option<Vec<String>>,
    plan: Value,
    frames: watch::Receiver<Progress>,
    sources: Option<Sources>,
    unclaimed: Option<Unclaimed>,
    pause: Option<(&'static str, String)>,
    prompt: Option<Prompt>,
    stop: Option<Stopping>,
    messages: VecDeque<(u64, String)>,
    said: u64,
    /// The answers the journals hold, by session and place in its journal.
    /// The state lists the open session's.
    answers: BTreeMap<(SessionId, u64), AnsweredRecord>,
    /// The latest alerts of a tracking cutoff in this run.
    alerts: VecDeque<(u64, String)>,
    alerted: u64,
}

fn no_frames() -> watch::Receiver<Progress> {
    watch::channel(Progress {
        frames: Vec::new(),
        current: None,
    })
    .1
}

impl View {
    /// Before the first listing of the sessions, with nothing open.
    fn empty() -> Self {
        Self {
            status: STARTING_UP,
            session: None,
            sessions: None,
            plan: Value::Null,
            frames: no_frames(),
            sources: None,
            unclaimed: None,
            pause: None,
            prompt: None,
            stop: None,
            messages: VecDeque::new(),
            said: 0,
            answers: BTreeMap::new(),
            alerts: VecDeque::new(),
            alerted: 0,
        }
    }

    fn say(&mut self, text: impl Into<String>) {
        self.said += 1;
        let text = for_operator(&text.into());
        self.messages.push_back((self.said, text));
        if self.messages.len() > MESSAGES {
            self.messages.pop_front();
        }
    }

    /// Takes in what reconcile read of a session's answers as it was opened.
    /// One written since may be here already.
    fn read_answers(&mut self, session: SessionId, read: Vec<AnsweredRecord>) {
        self.answers.retain(|(one, _), _| *one == session);
        let read = read.into_iter().map(|one| ((session, one.seq), one));
        self.answers.extend(read);
    }

    /// The answers of the open session, in its journal's order.
    fn open_answers(&self) -> impl Iterator<Item = &AnsweredRecord> {
        let of = |id| self.answers.range((id, 0)..=(id, u64::MAX));
        self.session.into_iter().flat_map(of).map(|(_, one)| one)
    }

    fn alert(&mut self, text: String) {
        self.alerted += 1;
        self.alerts.push_back((self.alerted, for_operator(&text)));
        if self.alerts.len() > ALERTS {
            self.alerts.pop_front();
        }
        self.say(format!("tracking cutoff: {text}"));
    }

    /// The open question about a calibration's check, if it is that one, has
    /// nothing left to record.
    fn withdraw_calibration_check(&mut self) {
        let open = self.prompt.as_ref();
        if open.is_some_and(|prompt| matches!(prompt.ask, Ask::CalibrationSide(_))) {
            self.prompt = None;
        }
    }

    fn ask(&mut self, ask: Ask, text: impl Into<String>) {
        match token::random() {
            Ok(id) => {
                let text = for_operator(&text.into());
                self.prompt = Some(Prompt {
                    id,
                    ask,
                    text,
                    takes_over: None,
                });
            }
            Err(error) => self.say(format!("no prompt could be made: {error}")),
        }
    }
}

/// A session that was just opened.
struct Opened {
    live: Live,
    session: SessionId,
    plan: Value,
    sources: Sources,
    unclaimed: Unclaimed,
    frames: watch::Receiver<Progress>,
    notes: Vec<String>,
    /// The answers its journal held when it was reconciled.
    answers: Vec<AnsweredRecord>,
    mount: Option<Arc<Mount>>,
    /// How many lights skipped earlier its sequence plans again.
    planned_again: usize,
}

/// What a session with a mount is opened with: the cutoff's settings as the
/// operator approved them, and where its news goes.
struct WithMount {
    setup: MountSetup,
    meridian: Meridian,
    support: PathBuf,
    news: UnboundedSender<News>,
    /// The record of the operator's approval, for the session's journal.
    answered: Option<Entry>,
}

enum Reopened {
    Ready(Box<Opened>),
    /// Reconcile stops it for the operator.
    Stops {
        report: Box<Report>,
        plan: Value,
        frames: Vec<FrameId>,
        notes: Vec<String>,
    },
    /// A camera or wheel reports itself disconnected: opening the session
    /// would connect it, which waits for Resume.
    Waiting {
        report: Box<Report>,
        plan: Value,
        frames: Vec<FrameId>,
        notes: Vec<String>,
        which: String,
    },
}

/// What a command that was carried out leaves to be done.
enum Next {
    /// Answer, with these members.
    Answer(Value),
    /// A start held back until the operator confirms what this warns of.
    Held(String),
    /// Answer, and run the sequence.
    Run(Value),
}

pub(crate) struct Engine {
    config: Arc<Config>,
    /// Where the calibration record is kept.
    support: PathBuf,
    /// The mount of the open session.
    mount: Option<Arc<Mount>>,
    /// The mount of an earlier session, confirmed there, whose cutoff goes on
    /// until another is confirmed.
    held: Option<Arc<Mount>>,
    /// The mount claimed with no session, whose limits the operator approved
    /// and which they have not yet confirmed. It replaces `held` only once
    /// confirmed; until then it sends nothing (ADR 0053).
    claiming: Option<Arc<Mount>>,
    /// The report of a finished cutoff of a claim that Stop let go beside an
    /// unconfirmed one. It is said, and handed to the next claim, until a
    /// mount is confirmed (ADR 0052).
    earlier_cutoff: Option<CutReport>,
    /// While a test sets this, open questions are not looked at, as between
    /// two looks.
    #[cfg(test)]
    takeover_unlooked: Arc<AtomicBool>,
    /// The mount as read from startup. It cannot command it.
    watched: Option<IndiMountStatus>,
    /// What the state was last published from.
    seen: Seen,
    news: UnboundedSender<News>,
    heard: UnboundedReceiver<News>,
    run_id: String,
    /// The journals' writers, which a shutdown waits for.
    writers: Writers,
    /// Where an answer made with no session is recorded (ADR 0080). Made with
    /// the first such answer, so that a run with none leaves no file.
    answer_log: OnceLock<Option<AnswerLog>>,
    commands: Arc<Commands>,
    jobs: tokio::sync::mpsc::Receiver<Job>,
    pressed: watch::Receiver<()>,
    presses: Presses,
    out: watch::Sender<Arc<str>>,
    published: Value,
    revision: u64,
    lister: Lister,
    recorder: Recorder,
    pruner: Pruner,
    /// [`LIST_LIMIT`], which a test may change.
    list_limit: Duration,
    disk: Files,
    /// [`DISK_LIMIT`], which a test may change.
    disk_limit: Duration,
    /// Run by the thread that saves the calibration record, before it saves.
    /// It does nothing but in a test.
    before_save: Arc<dyn Fn() + Send + Sync>,
    view: View,
    live: Option<Box<Live>>,
    /// What watches the journal and frame files of the open session.
    open_disk: Option<Watch>,
    resolving: Option<Resolving>,
    /// A session shown while a device it needs is not connected: Resume
    /// connects the devices (ADR 0099).
    deferred: Option<SessionId>,
    awake: KeepAwake,
    /// How many sessions were opened, or tried, in this run. Keeping the Mac
    /// awake is asked for by this number.
    openings: u64,
    /// Why the capture path stopped: nothing more is captured until a
    /// restart. Shown in the state, so that the operator is told.
    path_stopped: Option<String>,
    /// The preview of the last saved frame, made off the capture path.
    previews: Previews,
}

impl Engine {
    /// The core, and where its snapshots come out. The channel holds an empty
    /// string until [`Self::run`] publishes the first state.
    pub(crate) fn new(
        config: Arc<Config>,
        run_id: String,
        commands: Arc<Commands>,
        inbox: Inbox,
        support: PathBuf,
        writers: Writers,
        awake: KeepAwake,
    ) -> (Self, watch::Receiver<Arc<str>>) {
        let (out, snapshots) = watch::channel(Arc::from(""));
        let (news, heard) = unbounded_channel();
        let engine = Self {
            config,
            support,
            mount: None,
            held: None,
            claiming: None,
            earlier_cutoff: None,
            #[cfg(test)]
            takeover_unlooked: Arc::default(),
            watched: None,
            seen: Seen::default(),
            news,
            heard,
            run_id,
            writers,
            answer_log: OnceLock::new(),
            commands,
            jobs: inbox.jobs,
            pressed: inbox.pressed,
            presses: inbox.presses,
            out,
            published: Value::Null,
            revision: 0,
            lister: Arc::new(read_sessions),
            recorder: Arc::new(recording),
            pruner: Arc::new(prune),
            list_limit: LIST_LIMIT,
            disk: Arc::new(|| Box::new(Disk)),
            disk_limit: DISK_LIMIT,
            before_save: Arc::new(|| {}),
            view: View::empty(),
            live: None,
            open_disk: None,
            resolving: None,
            deferred: None,
            awake,
            openings: 0,
            path_stopped: None,
            previews: Previews::new(),
        };
        (engine, snapshots)
    }

    /// While the flag is set, open questions are not looked at.
    #[cfg(test)]
    pub(crate) fn leave_takeover_unlooked(&mut self, flag: Arc<AtomicBool>) {
        self.takeover_unlooked = flag;
    }

    #[cfg(test)]
    pub(crate) fn list_with(&mut self, lister: Lister) {
        self.lister = lister;
    }

    #[cfg(test)]
    pub(crate) fn record_with(&mut self, recorder: Recorder) {
        self.recorder = recorder;
    }

    #[cfg(test)]
    pub(crate) fn open_with(&mut self, disk: Files, limit: Duration) {
        self.disk = disk;
        self.disk_limit = limit;
    }

    /// Runs `hold` in each save of the calibration record, before it saves.
    #[cfg(test)]
    pub(crate) fn before_calibration_save(&mut self, hold: Arc<dyn Fn() + Send + Sync>) {
        self.before_save = hold;
    }

    #[cfg(test)]
    pub(crate) fn prune_with(&mut self, pruner: Pruner) {
        self.pruner = pruner;
    }

    #[cfg(test)]
    pub(crate) fn limit_listing(&mut self, limit: Duration) {
        self.list_limit = limit;
    }

    /// The previews this core makes, for the server to serve.
    pub(crate) fn previews(&self) -> Previews {
        self.previews.clone()
    }

    /// Takes commands until the server is gone.
    pub(crate) async fn run(mut self) {
        let device = self.config.mount.as_ref();
        self.watched = device.map(|role| mounted::watch(&self.config, &role.device));
        self.prune_answer_logs();
        let mut tick = interval(PUBLISH_EVERY);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        // Waited for here: a command that comes meanwhile waits its turn. A
        // Stop does not wait: it is sent, however long the disk takes. Nor
        // does the state, which says that the core is starting up.
        let mut listing = pin!(sessions(&self.lister, &self.config, self.list_limit));
        let listed = loop {
            self.publish();
            tokio::select! {
                biased;
                listed = &mut listing => break listed,
                Ok(()) = self.pressed.changed() => self.on_stop(),
                Some(news) = self.heard.recv() => self.on_news(news),
                _ = tick.tick() => {}
            }
        };
        self.listed(listed);
        self.view.status = "idle";
        loop {
            self.publish();
            tokio::select! {
                biased;
                Ok(()) = self.pressed.changed() => self.on_stop(),
                Some(news) = self.heard.recv() => self.on_news(news),
                job = self.jobs.recv() => match job {
                    Some(job) => self.carry_out(job).await,
                    None => return,
                },
                _ = tick.tick() => {
                    self.offer_flip_when_due();
                    self.offer_stand_down_when_due();
                }
            }
        }
    }

    /// Removes the answer logs of the runs before the 30 most recent, off the
    /// core's task and not waited for (ADR 0080). The thread is not one of the
    /// runtime's, which would wait for it at its end, on a hung disk for ever.
    fn prune_answer_logs(&self) {
        let (root, run) = (self.config.data_root.clone(), self.run_id.clone());
        let (pruner, news) = (self.pruner.clone(), self.news.clone());
        let (done, pruned) = oneshot::channel();
        let spawned = thread::Builder::new()
            .name("pruning".into())
            .spawn(move || done.send(pruner(root, run)));
        tokio::spawn(async move {
            let why = match (spawned, pruned.await) {
                (Err(error), _) => error.to_string(),
                (Ok(_), Ok(Ok(_))) => return,
                (Ok(_), Ok(Err(error))) => error.to_string(),
                (Ok(_), Err(_)) => "the pruning ended without an answer".to_owned(),
            };
            let _ = news.send(News::Said(format!(
                "the answer logs of earlier runs were not removed: {why}"
            )));
        });
    }

    /// Waits for `work`, and meanwhile publishes, takes note of Stop and
    /// refuses commands. The work is looked at first, so no flood of commands
    /// gets in front of it.
    async fn during<T>(&mut self, work: impl Future<Output = T>) -> T {
        let mut work = pin!(work);
        let mut tick = interval(PUBLISH_EVERY);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                done = &mut work => return done,
                Ok(()) = self.pressed.changed() => self.on_stop(),
                Some(news) = self.heard.recv() => self.on_news(news),
                _ = tick.tick() => self.publish(),
                Some(job) = self.jobs.recv() => self.refuse_busy(job),
            }
        }
    }

    fn refuse_busy(&mut self, job: Job) {
        let (id, command, _, answer) = job.split();
        let open = self.view.prompt.as_ref().map(|prompt| &prompt.id);
        let why = match command {
            // One still open has not been answered, as while the sessions are
            // listed again.
            Command::Confirm { prompt, .. } | Command::Resolve { prompt, .. }
                if open != Some(&prompt) =>
            {
                ANSWERED.to_owned()
            }
            _ => format!(
                "the core is busy: the state is \"{}\"; press Stop first, or wait",
                self.view.status
            ),
        };
        self.commands.finish(&id, answer, Reply::refused(why));
    }

    /// A Stop was pressed. The sequence sees it by itself. The mount and PHD2
    /// are sent theirs here, whatever the state, and nothing is waited for.
    fn on_stop(&mut self) {
        const SAID: &str = "Stop pressed: nothing more is started, and an exposure under way is \
                            finished and saved.";
        let config = self.config.clone();
        match &config.mount {
            Some(role) => {
                let press = self.presses.count();
                self.view.stop = Some(Stopping {
                    press,
                    outcome: None,
                });
                // With no session the Stop goes through an earlier claim's
                // gate, which so knows of it. Beside an open session's claim
                // it would not be told, so it is let go, unless its cutoff is
                // under way: that is told here and watched on (ADR 0092).
                // A claim made with no session and not yet confirmed is the
                // same: the Stop goes through it, and it is let go after.
                let unconfirmed = self.claiming.take();
                if self.mount.is_some() || unconfirmed.is_some() {
                    self.let_earlier_claim_go();
                }
                mounted::stop(
                    self.config.clone(),
                    role.device.clone(),
                    self.mount
                        .clone()
                        .or(unconfirmed)
                        .or_else(|| self.held.clone()),
                    press,
                    self.news.clone(),
                );
                self.view.say(format!(
                    "{SAID} The mount's abort and PHD2's stop_capture are being sent."
                ));
            }
            None => self.view.say(format!(
                "{SAID} Postvorta is not connected to the mount here and sent it nothing."
            )),
        }
        match self.view.status {
            "running" | "starting" | "preparing" | "flipping" => self.view.status = "stopping",
            "paused" => self.view.status = "stopped",
            _ => {}
        }
        if self.view.prompt.as_ref().is_some_and(|p| p.ask.runs_on()) {
            self.view.prompt = None;
        }
        self.publish();
    }

    /// A Stop goes through another claim's gate than the kept one's. The kept
    /// claim is dropped, and what its cutoff finished is not forgotten with
    /// it. One whose cutoff is under way stays, and its gate is told of the
    /// Stop before it is sent (ADR 0092).
    fn let_earlier_claim_go(&mut self) {
        let Some(held) = &self.held else {
            return;
        };
        let cut = held.gate().cutoff_report();
        if cut.is_some_and(|cut| cut.tracking_off == TrackingOff::Pending) {
            held.note_stop_sent_elsewhere();
            return;
        }
        if cut.is_some() {
            self.earlier_cutoff = cut;
        }
        self.held = None;
    }

    fn on_news(&mut self, news: News) {
        match news {
            News::Alert(alert) => self.view.alert(alert.to_string()),
            News::NotRecorded(what, why) => {
                self.view.say(format!("{what} not recorded: {why}"));
            }
            News::Said(text) => self.view.say(text),
            News::CalibrationSaved(Ok(()), unrecorded) => {
                if self.calibration_recorded() {
                    self.view.withdraw_calibration_check();
                }
                self.view.say(
                    "the calibration record's save, given up earlier, has returned: the \
                     calibration is saved",
                );
                self.record_late(*unrecorded);
            }
            // The answer was not taken, so there is no record of it.
            News::CalibrationSaved(Err(why), _) => self.view.say(format!(
                "the calibration record's save, given up earlier, has returned: {why}"
            )),
            News::Answered(session, record) => {
                self.view.answers.insert((session, record.seq), *record);
            }
            News::Stopped {
                press,
                mount,
                guider,
            } => {
                let Some(stopping) = self.view.stop.as_mut().filter(|s| s.press == press) else {
                    return;
                };
                stopping.outcome = Some((mount.clone(), guider.clone()));
                self.view.say(format!(
                    "{}. {}.",
                    stop_text("the mount", &mount),
                    stop_text("PHD2", &guider)
                ));
            }
        }
        self.publish();
    }

    async fn carry_out(&mut self, job: Job) {
        let (id, command, stops, answer) = job.split();
        let done = match command {
            Command::Start {
                plan,
                undithered,
                confirmed_mismatch,
            } => {
                self.start(plan, &undithered, confirmed_mismatch, stops)
                    .await
            }
            Command::Mount => self.hold_mount(stops),
            Command::ListSessions => self.list_again().await,
            Command::SkipLights { session } => self.skip_lights(&id, session),
            Command::Resume { session: None } => self.go_on(stops).await,
            Command::Resume {
                session: Some(session),
            } => self.reopen(session, stops).await,
            Command::Confirm { prompt, pier_side } => {
                self.confirm(&id, &prompt, pier_side, stops).await
            }
            Command::Resolve { prompt, frame } => self.resolve(&id, &prompt, frame, stops).await,
        };
        let (reply, run) = match done {
            Ok(Next::Answer(more)) => (Reply::done(more), false),
            Ok(Next::Run(more)) => (Reply::done(more), true),
            Ok(Next::Held(warning)) => (Reply::needs_confirmation(warning), false),
            Err(why) => (Reply::refused(why), false),
        };
        if run {
            // With a mount there may be questions first.
            self.view.status = match self.mount {
                Some(_) => "preparing",
                None => "running",
            };
            self.view.pause = None;
            self.view.prompt = None;
        }
        // Before the answer, so that the state a client then gets shows it.
        self.publish();
        self.commands.finish(&id, answer, reply);
        if run {
            self.run_sequence(stops).await;
        }
    }

    /// Whether capture may begin, or go on.
    fn may_begin(&self, stops: u64) -> Result<(), String> {
        if self.path_stopped.is_some() {
            return Err(
                "the capture path stopped in this run: restart Postvorta, look at the devices, \
                 then resume the session"
                    .to_owned(),
            );
        }
        if self.presses.count() != stops {
            return Err("Stop was pressed after this command was sent".to_owned());
        }
        Ok(())
    }

    /// Keeps a confirmed claim that has no session, in place of any earlier.
    fn keep(&mut self, claim: Option<Arc<Mount>>) {
        if let Some(mount) = &claim {
            mount.keep_guider_connected();
        }
        self.held = claim;
    }

    /// The open session's confirmed claim has a cutoff that has to be able to
    /// stop PHD2, whether the sequence runs or not (ADR 0059, ADR 0061).
    fn keep_guider(&self) {
        if let Some(mount) = &self.mount
            && mount.confirmed()
        {
            mount.keep_guider_connected();
        }
    }

    /// Closes what is open. Nothing is sent.
    fn close(&mut self) {
        self.live = None;
        self.open_disk = None;
        // A confirmed mount keeps its cutoff. Any other could be sent
        // nothing, so its claim is dropped.
        if let Some(mount) = self.mount.take() {
            mount.leave_session();
            if mount.confirmed() {
                self.keep(Some(mount));
                self.earlier_cutoff = None;
            }
        }
        self.resolving = None;
        self.deferred = None;
        self.view.status = "idle";
        self.view.session = None;
        self.view.plan = Value::Null;
        self.view.frames = no_frames();
        self.view.sources = None;
        self.view.unclaimed = None;
        self.view.pause = None;
        self.view.prompt = None;
    }

    /// With a mount, the cutoff's settings are read and checked, or the first
    /// key that is missing is named.
    fn mount_settings(&self) -> Result<Option<(MountSetup, Proposal)>, String> {
        let Some(setup) = self.config.mount_setup().map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        let proposal = cutoff_proposal(&self.config.meridian, &setup.limits)
            .map_err(|refusal| format!("the tracking cutoff cannot be set: {refusal}"))?;
        Ok(Some((setup, proposal)))
    }

    async fn start(
        &mut self,
        mut plan: Plan,
        undithered: &[usize],
        confirmed_mismatch: bool,
        stops: u64,
    ) -> Result<Next, String> {
        self.may_begin(stops)?;
        // A block that says nothing of dithering gets none where nothing can
        // dither, and the journal records that.
        if self.config.mount.is_none() {
            for (index, block) in plan.blocks.iter_mut().enumerate() {
                if let Block::Light { dither_every, .. } = block
                    && undithered.contains(&index)
                {
                    *dither_every = 0;
                }
            }
        }
        plan.check().map_err(|error| error.to_string())?;
        servable(&plan, self.config.mount.is_some())?;
        ready_to_start(&self.config)?;
        let mounted = self.mount_settings()?;
        // After every refusal that needs no device, and before anything is
        // asked, closed or made.
        if !confirmed_mismatch && let Some(warning) = plan.calibration_mismatch() {
            return Ok(Next::Held(warning));
        }
        let opening = Opening::Start(Box::new(plan));
        match mounted {
            Some((_, proposal)) => Ok(self.ask_cutoff(opening, &proposal)),
            None => self.open(opening, None, None).await,
        }
    }

    /// Asked before the session is opened, so that no session holds the mount
    /// without its cutoff.
    fn ask_cutoff(&mut self, opening: Opening, proposal: &Proposal) -> Next {
        let text = format!(
            "approve the tracking cutoff of this session: tracking is stopped by {} s past the \
             meridian on the first side of the pier (meridian.h_max_seconds), and by {} s past \
             it on the second (meridian.h_end_seconds). The session opens once you confirm.",
            proposal.h_max().as_secs_f64(),
            proposal.h_end().as_secs_f64()
        );
        self.view.ask(Ask::CutoffLimit(opening), text);
        Next::Answer(json!({ "outcome": "needs_confirmation" }))
    }

    /// The operator asks to confirm the mount and approve the limits with no
    /// session (ADR 0053). Like a session's, the limits are asked first, so
    /// that nothing holds the mount without its cutoff. Nothing is sent.
    fn hold_mount(&mut self, stops: u64) -> Result<Next, String> {
        if self.presses.count() != stops {
            return Err("Stop was pressed after this command was sent".to_owned());
        }
        self.no_session_open()?;
        let Some((_, proposal)) = self.mount_settings()? else {
            return Err("no mount is configured here".to_owned());
        };
        // What the claim would find after the approval. A connection that is
        // not known yet is left to the claim, which waits for it.
        let watched = self.watched.as_ref().map(MountStatus::report);
        if watched.is_some_and(|report| {
            matches!(report.connection, Reading::Alert(_))
                || report.connection.settled() == Some(&Link::Disconnected)
        }) {
            return Err(MOUNT_NOT_CONNECTED.to_owned());
        }
        let text = format!(
            "approve the tracking cutoff with no session: tracking is stopped by {} s past the \
             meridian on the first side of the pier (meridian.h_max_seconds), and by {} s past \
             it on the second (meridian.h_end_seconds). No session is opened: the mount is \
             claimed and you are asked to confirm it, and only then does the cutoff act.",
            proposal.h_max().as_secs_f64(),
            proposal.h_end().as_secs_f64()
        );
        self.view.ask(Ask::HoldLimit, text);
        Ok(Next::Answer(json!({ "outcome": "needs_confirmation" })))
    }

    /// A claim with no session would sit beside a session's: refused.
    fn no_session_open(&self) -> Result<(), String> {
        if self.live.is_some() || self.resolving.is_some() || self.view.session.is_some() {
            return Err(
                "a session is open: it claims the mount, and its own questions confirm \
                        it"
                .to_owned(),
            );
        }
        Ok(())
    }

    /// The limits were approved: claims the mount with no journal and asks
    /// about it. Nothing is sent to the mount.
    async fn claim_without_session(
        &mut self,
        stops: u64,
        mut answered: Entry,
    ) -> Result<Next, String> {
        if self.presses.count() != stops {
            return Err("Stop was pressed after this command was sent".to_owned());
        }
        self.no_session_open()?;
        let (setup, proposal) = self.mount_settings()?.ok_or(ANSWERED)?;
        let meridian = proposal
            .approve(proposal.h_max(), proposal.h_end())
            .map_err(|refusal| refusal.to_string())?;
        // Taken once the limits are accepted, as a session's is once it opens.
        chose(
            &mut answered,
            Choice::CutoffLimits {
                h_max_seconds: meridian.h_max().as_secs_f64(),
                h_end_seconds: meridian.h_end().as_secs_f64(),
            },
        );
        self.record(answered);
        self.claiming = None;
        self.openings += 1;
        let config = self.config.clone();
        let (support, news) = (self.support.clone(), self.news.clone());
        let attached = self
            .during(mounted::attach(
                &config, setup, meridian, None, support, news,
            ))
            .await;
        let mount = attached.map_err(|why| self.not_opened("the mount was not claimed", why))?;
        // A Stop meanwhile went through the claim there was, not this one:
        // it is dropped, having sent nothing.
        if self.presses.count() != stops {
            return Err("Stop was pressed while the mount was being claimed".to_owned());
        }
        // As a session's claim tells it.
        if let Some(warning) = mount.phd2.record_warning() {
            self.view.say(warning);
        }
        self.claiming = Some(Arc::new(mount));
        self.claim_question(stops).await?;
        Ok(Next::Answer(json!({})))
    }

    /// The next question about the mount claimed with no session. Only the
    /// mount's state is asked: a driver that is not connected would have to be
    /// connected by a command, which needs a session's record, and PHD2 and the
    /// pointing are a session's.
    async fn claim_question(&mut self, stops: u64) -> Result<(), String> {
        let Some(mount) = self.claiming.clone() else {
            return Ok(());
        };
        let needs = Needs {
            lights: false,
            dithers: false,
            lost: false,
        };
        let asking = mount.clone();
        let question = self
            .during(async move { asking.question(needs).await })
            .await;
        // A Stop meanwhile let the claim go and withdrew the question.
        if self.presses.count() != stops {
            self.claiming = None;
            return Err("Stop was pressed while the mount was being asked about".to_owned());
        }
        let why = match question {
            Ok(Some(question @ Question::State(_))) => {
                let text = question_text(&question, &mount, None);
                self.view.ask(Ask::Mount(question), text);
                return Ok(());
            }
            Ok(None) if mount.confirmed() => {
                let claim = self.claiming.take();
                self.keep(claim);
                return Ok(());
            }
            Ok(Some(Question::Connect(_))) => MOUNT_NOT_CONNECTED.to_owned(),
            Ok(_) => "the mount asks something that only a session can answer".to_owned(),
            Err(why) => why,
        };
        self.claiming = None;
        self.view.say(format!(
            "the mount cannot be confirmed with no session: {why}"
        ));
        Err(why)
    }

    /// The file system of one opening or decision, whose operations `watch`
    /// sees.
    fn watched_files(&self, watch: &Watch) -> Files {
        let (disk, watch) = (self.disk.clone(), watch.clone());
        Arc::new(move || watch.files(disk()))
    }

    /// Opens a session, new or on disk, and with `mount` claims it and PHD2.
    /// `answered` is the record of the operator's answer that asked for it,
    /// written to its journal.
    async fn open(
        &mut self,
        opening: Opening,
        mount: Option<(MountSetup, Meridian)>,
        answered: Option<Entry>,
    ) -> Result<Next, String> {
        let deadlines = ready_to_start(&self.config)?;
        // The session's claim takes over; one not confirmed sent nothing.
        self.claiming = None;
        self.close();
        // The last frame of the session before is not this session's.
        self.previews.clear();
        self.view.status = "starting";
        self.openings += 1;
        let config = self.config.clone();
        let run = self.run_id.clone();
        let writers = self.writers.clone();
        let recorder = self.recorder.clone();
        // Given up if an operation on the data root does not return.
        let watch = Watch::default();
        let (files, limit) = (self.watched_files(&watch), self.disk_limit);
        let mount = mount.map(|(setup, meridian)| WithMount {
            setup,
            meridian,
            support: self.support.clone(),
            news: self.news.clone(),
            answered,
        });
        let (session, plan) = match opening {
            Opening::Start(plan) => {
                let mut environment = recorder(writers);
                environment.files = watch.files(environment.files);
                let opening = open_new(
                    config,
                    deadlines,
                    run,
                    *plan,
                    mount,
                    OnDisk {
                        journal: environment,
                        files,
                    },
                    self.previews.clone(),
                );
                let opened = self.during(watch.bounded(limit, opening)).await;
                let opened = opened.and_then(|opened| opened);
                // Before the listing, which the session does not wait for.
                if opened.is_ok() {
                    self.open_disk = Some(watch);
                }
                let listing = sessions(&self.lister, &self.config, self.list_limit);
                let listed = self.during(listing).await;
                self.listed(listed);
                return match opened {
                    Ok(opened) => Ok(Next::Run(self.adopt(opened))),
                    Err(why) => Err(self.not_opened("the session did not start", why)),
                };
            }
            Opening::Reopen(session, connect) => {
                let mut environment = recording(writers);
                environment.files = watch.files(environment.files);
                let opening = open_existing(
                    config,
                    deadlines,
                    run,
                    (session, connect),
                    mount,
                    OnDisk {
                        journal: environment,
                        files,
                    },
                    self.previews.clone(),
                );
                let opened = self.during(watch.bounded(limit, opening)).await;
                let opened = opened.and_then(|opened| opened);
                match opened {
                    Ok(Reopened::Waiting {
                        report,
                        plan,
                        frames,
                        notes,
                        which,
                    }) => {
                        let states = Progress {
                            frames: frame_states(frames, &report),
                            current: None,
                        };
                        self.view.frames = watch::channel(states).1;
                        self.view.read_answers(session, report.answers.clone());
                        for note in notes {
                            self.view.say(note);
                        }
                        let reason = format!(
                            "capture is waiting for Resume: {which} not reported connected, or not the \
                             assigned device. Nothing was sent to it. Resume will connect it, check that it is \
                             the assigned device, and show what a further Resume does"
                        );
                        self.view.say(&reason);
                        self.view.status = "paused";
                        self.view.pause = Some(("opened", reason));
                        self.view.session = Some(session);
                        self.view.plan = plan;
                        self.deferred = Some(session);
                        return Ok(Next::Answer(json!({ "session": session.to_string() })));
                    }
                    Ok(Reopened::Ready(opened)) => {
                        self.open_disk = Some(watch);
                        return Ok(self.reopened(*opened));
                    }
                    Ok(Reopened::Stops {
                        report,
                        plan,
                        frames,
                        notes,
                    }) => {
                        let states = Progress {
                            frames: frame_states(frames, &report),
                            current: None,
                        };
                        self.view.frames = watch::channel(states).1;
                        self.view.read_answers(session, report.answers.clone());
                        for note in notes {
                            self.view.say(note);
                        }
                        self.resolving = Some(Resolving {
                            session,
                            report: *report,
                        });
                        (session, plan)
                    }
                    Err(why) => return Err(self.not_opened("the session was not opened", why)),
                }
            }
        };
        self.view.status = "needs_resolution";
        self.view.session = Some(session);
        self.view.plan = plan;
        self.next_question().await;
        Ok(Next::Answer(json!({
            "session": session.to_string(),
            "outcome": "needs_resolution",
        })))
    }

    /// Takes in a session on disk, and only shows it: its sequence does not
    /// run, nothing is sent to a device and no prompt is asked. It is paused
    /// with a reason that says what Resume will do next (ADR 0099). The
    /// questions that belong to the resumed work, the cover and the mount's,
    /// are asked after Resume.
    fn reopened(&mut self, opened: Opened) -> Next {
        let again = opened.planned_again;
        let answer = self.adopt(opened);
        let next = self
            .live
            .as_ref()
            .and_then(|live| live.sequence.next_steps());
        let mut reason = match again {
            0 => "capture is waiting for Resume".to_owned(),
            _ => format!(
                "capture is waiting for Resume: {PLANNED_AGAIN}: {again}. Resume the sequence \
                 to take them, or skip the remaining lights to leave out every light not saved"
            ),
        };
        reason.push_str(&match next {
            Some(steps) => {
                let mount = match self.mount {
                    Some(_) => "answer the mount's questions, then ",
                    None => "",
                };
                format!(". Resume will {mount}{steps}")
            }
            None => ". Resume will take no frame: none is left to take".to_owned(),
        });
        self.view.status = "paused";
        let kind = if again > 0 {
            "skipped_lights"
        } else {
            "opened"
        };
        self.view.pause = Some((kind, reason));
        Next::Answer(answer)
    }

    fn not_opened(&mut self, what: &str, why: String) -> String {
        self.view.status = "idle";
        self.view.say(format!("{what}: {why}"));
        let watched = self
            .held
            .as_ref()
            .is_some_and(|mount| matches!(mount.gate().state(), State::Known(_)));
        if self.config.mount.is_some() && !watched {
            self.view
                .say("no tracking cutoff can act on the mount: check it");
        }
        why
    }

    /// Takes in a session that was opened, and gives the answer's members.
    fn adopt(&mut self, opened: Opened) -> Value {
        let session = opened.session.to_string();
        self.view.session = Some(opened.session);
        self.view.read_answers(opened.session, opened.answers);
        self.view.plan = opened.plan;
        self.view.frames = opened.frames;
        self.view.sources = Some(opened.sources);
        self.view.unclaimed = Some(opened.unclaimed);
        for note in opened.notes {
            self.view.say(note);
        }
        self.live = Some(Box::new(opened.live));
        self.mount = opened.mount;
        json!({ "session": session })
    }

    /// The paused sequence goes on.
    async fn go_on(&mut self, stops: u64) -> Result<Next, String> {
        self.may_begin(stops)?;
        if let (Some(session), "paused" | "stopped") = (self.deferred, self.view.status) {
            // Connects what was left, and shows the session again.
            ready_to_start(&self.config)?;
            let opening = Opening::Reopen(session, true);
            return match self.mount_settings()? {
                Some((_, proposal)) => Ok(self.ask_cutoff(opening, &proposal)),
                None => self.open(opening, None, None).await,
            };
        }
        match (&self.live, self.view.status) {
            (Some(_), "paused" | "stopped") => Ok(Next::Run(json!({}))),
            _ => Err("there is no paused sequence to resume".to_owned()),
        }
    }

    /// The operator skips the lights of `session` that are not saved (ADR
    /// 0056). Nothing is sent to a device and the sequence is not resumed. A
    /// question asked for the sake of a light, the flip among them, is
    /// withdrawn. Those about the mount's connection and state and about a
    /// lost guider stay: the cutoff and the darks need their answers.
    fn skip_lights(&mut self, command_id: &str, session: SessionId) -> Result<Next, String> {
        if self.view.session != Some(session) {
            return Err("that session is not the open one".to_owned());
        }
        let live = match (self.live.as_mut(), self.view.status) {
            (Some(live), "paused" | "stopped") => live,
            _ => return Err("there is no paused sequence with lights to skip".to_owned()),
        };
        let frames = live.sequence.skip_lights();
        let skipped = frames.len();
        if skipped == 0 {
            return Err("no light is left to skip".to_owned());
        }
        // Why they are not taken (ADR 0067). Not awaited, like an answer's.
        self.record(Entry::LightsSkipped {
            frames,
            command_id: command_id.to_owned(),
        });
        let for_a_light = |prompt: &Prompt| {
            matches!(
                prompt.ask,
                Ask::Mount(
                    Question::StandDown(_)
                        | Question::GuiderConnect(_)
                        | Question::Guiding(_)
                        | Question::DitherScale(_)
                ) | Ask::Recalibration(_)
                    | Ask::Flip(_)
                    | Ask::Target { .. }
                    | Ask::SyncData(_)
                    | Ask::Uncover { .. }
            )
        };
        if self.view.prompt.as_ref().is_some_and(for_a_light) {
            self.view.prompt = None;
        }
        // What stopped the sequence was about a light, or is found again.
        self.view.pause = None;
        self.view.say(format!(
            "the operator skipped the lights not yet saved: {skipped}. Resume the sequence to \
             take the rest. Opening the session again brings them back"
        ));
        Ok(Next::Answer(json!({ "skipped": skipped })))
    }

    async fn reopen(&mut self, session: SessionId, stops: u64) -> Result<Next, String> {
        self.may_begin(stops)?;
        ready_to_start(&self.config)?;
        let opening = Opening::Reopen(session, false);
        match self.mount_settings()? {
            Some((_, proposal)) => Ok(self.ask_cutoff(opening, &proposal)),
            None => self.open(opening, None, None).await,
        }
    }

    /// The next question about the mount and PHD2, with what the operator is
    /// told; `None` when there is none or no mount.
    async fn mount_question(&mut self) -> Result<Option<(Ask, String)>, String> {
        let Some(mount) = self.mount.clone() else {
            return Ok(None);
        };
        let Some(live) = self.live.as_mut() else {
            return Ok(None);
        };
        let lost = Pointing::<IndiCamera>::lost(live.sequence.pointing_mut());
        // With every light skipped there is nothing to point or guide for. A
        // lost guider pauses darks too, so its recovery is still asked.
        let lights_wanted = lost.is_some() || !live.sequence.lights_all_skipped();
        let needs = Needs {
            lights: live.lights && lights_wanted,
            dithers: live.dithers && lights_wanted,
            lost: lost.is_some(),
        };
        let asking = mount.clone();
        let question = self
            .during(async move { asking.question(needs).await })
            .await?;
        Ok(question.map(|question| {
            let text = question_text(&question, &mount, lost.as_ref());
            (Ask::Mount(question), text)
        }))
    }

    /// Whether the sequence may run. If not, the question or the reason is in
    /// the state.
    async fn prepare(&mut self, stops: u64) -> bool {
        if self.mount.is_none() || self.presses.count() != stops {
            return true;
        }
        let question = self.mount_question().await;
        // A Stop meanwhile: the sequence sees it and pauses for it.
        if self.presses.count() != stops {
            return true;
        }
        match question {
            Ok(None) => {
                self.view.status = "running";
                return true;
            }
            Ok(Some((ask, text))) => {
                self.view.status = "paused";
                self.view.ask(ask, text);
            }
            Err(why) => {
                self.view.status = "paused";
                self.view.pause = Some(("mount_not_ready", for_operator(&why)));
                self.view.say(why);
            }
        }
        false
    }

    /// Whether the claim holds a record of a calibration, which it does not
    /// while one waits for the operator's check.
    fn calibration_recorded(&self) -> bool {
        let mount = self.mount.as_ref();
        mount.is_some_and(|mount| mount.phd2.recorded_pier_side().is_some())
    }

    /// The question about a calibration that the operator has not yet checked
    /// in PHD2.
    fn calibration_question(&self) -> Option<(Ask, String)> {
        let side = self.mount.as_ref()?.phd2.standing()?.calibration_to_check?;
        let text = format!(
            "check in PHD2 that the calibration just made is saved with the {side} pier side, \
             and confirm only if it is: it is then reused"
        );
        Some((Ask::CalibrationSide(side), text))
    }

    async fn run_sequence(&mut self, stops: u64) {
        if !self.prepare(stops).await {
            return;
        }
        let Some(mut live) = self.live.take() else {
            return;
        };
        live.sequence.set_stop(self.presses.since(stops));
        // A Stop that came while the command was answered.
        if self.presses.count() != stops {
            self.view.status = "stopping";
        }
        let (mut live, ended) = self
            .during(async move {
                let ended = live.sequence.run(&mut live.events).await;
                (live, ended)
            })
            .await;
        for notice in live.sequence.take_notices() {
            self.view.say(notice);
        }
        if let Some(why) = live.sequence.capture().stopped() {
            self.path_stopped = Some(why.to_owned());
            self.view.say(format!(
                "{why}. Nothing more is captured until Postvorta is restarted."
            ));
        }
        let skipped = live.sequence.skipped();
        self.live = Some(live);
        match ended {
            Ended::Finished => {
                self.view.status = "finished";
                self.view.say(match skipped {
                    0 => "every planned frame is saved".to_owned(),
                    _ => format!("every other frame is saved; not taken: {skipped} skipped lights"),
                });
                if let Some((ask, text)) = self.calibration_question() {
                    self.view.ask(ask, text);
                }
            }
            Ended::Paused(pause) => {
                let text = self.pause_text(&pause);
                let stopped = pause == Pause::Stopped || self.presses.count() != stops;
                self.view.status = if stopped { "stopped" } else { "paused" };
                self.view.pause = Some((pause_kind(&pause), text.clone()));
                self.view.say(&text);
                if !stopped && self.path_stopped.is_none() {
                    self.ask_after(pause, text).await;
                }
            }
        }
    }

    /// What the pause says. A stopped capture path's reason is in its alert,
    /// which stays until the restart, so the pause points there.
    fn pause_text(&self, pause: &Pause) -> String {
        match pause {
            Pause::PathStopped(_) if self.path_stopped.is_some() => PATH_STOPPED_PAUSE.to_owned(),
            other => other.to_string(),
        }
    }

    /// The question that a pause leads to, if one does.
    async fn ask_after(&mut self, pause: Pause, text: String) {
        let ask = match pause {
            Pause::NeedsCover { block, .. } => Some((Ask::Cover { block }, text)),
            Pause::NeedsUncover { block, .. } => Some((Ask::Uncover { block }, text)),
            // This connection reports nothing more, so a confirmation would
            // only be asked for again.
            Pause::DevicesChanged(DeviceEvent::Lost { .. }) => {
                self.view
                    .say("resume the session by its ID to connect to the INDI server again");
                None
            }
            Pause::DevicesChanged(_) => Some((Ask::DevicesChanged, text)),
            Pause::NeedsAttention(frames) => {
                let frames = frames.into_iter().map(|(frame, _)| frame).collect();
                Some((Ask::Retake { frames }, text))
            }
            Pause::NeedsApproval { expected, .. } => Some((Ask::Target { expected }, text)),
            Pause::SyncData(sync) => Some((Ask::SyncData(sync), text)),
            Pause::RecalibrationOffered(_) => self.calibration_question().or_else(|| {
                let text = format!("{text}. Confirming lets PHD2 calibrate, which moves the mount");
                let on = self
                    .mount
                    .as_ref()
                    .and_then(|mount| mount.guider_connection());
                Some((Ask::Recalibration(on), text))
            }),
            // The guider's recovery is among the mount's questions.
            // When the mount has nothing to ask (PHD2's connection is gone,
            // so its questions cannot be read), the flip, if the gate offers
            // it (ADR 0083).
            Pause::GuiderLost(_) => match self.mount_question().await.ok().flatten() {
                Some(question) => Some(question),
                None => self.flip_question_quietly(),
            },
            // Without room before the cutoff, or at the meridian with the
            // mount on the west side: the flip, once it can be offered.
            Pause::NoRoom(_) | Pause::FlipNeeded(_) => self.flip_question(),
            _ => match self.calibration_question() {
                Some(question) => Some(question),
                None => self.mount_question().await.ok().flatten(),
            },
        };
        if let Some((ask, text)) = ask {
            self.view.ask(ask, text);
        }
    }

    /// The question whether to flip the mount, if the gate offers it now. Only
    /// the gate makes the confirmation, and only while every precondition
    /// holds; one that is not yet allowed because the target is short of
    /// `H_min` is waited for, and asked from [`Engine::offer_flip_when_due`].
    fn flip_question(&mut self) -> Option<(Ask, String)> {
        let live = self.live.as_ref()?;
        let offered = live.sequence.offer_flip();
        match offered {
            Ok(prompt) => Some((
                Ask::Flip(prompt),
                "the target is past the meridian with the mount on the west side. Confirming \
                 flips the mount to the east side: PHD2 stops, the mount slews to the same \
                 target, and centering starts again from a zero offset. Look at the mount first"
                    .to_owned(),
            )),
            Err(why) => {
                if !why.too_early() {
                    self.view.say(format!("the flip is not offered: {why}"));
                }
                None
            }
        }
    }

    /// [`Engine::flip_question`] for a pause where no offer is the usual case:
    /// the reason it is not offered is not said.
    fn flip_question_quietly(&mut self) -> Option<(Ask, String)> {
        let live = self.live.as_ref()?;
        if live.sequence.offer_flip().is_err() {
            return None;
        }
        self.flip_question()
    }

    /// While the sequence waits for the flip, asks for it once it can be
    /// offered, and withdraws the question when something it depends on has
    /// changed. A confirmation is never kept for later.
    fn offer_flip_when_due(&mut self) {
        if let Some(prompt) = &self.view.prompt
            && let Ask::Flip(flip) = &prompt.ask
        {
            let holds = self
                .mount
                .as_ref()
                .is_some_and(|mount| mount.gate().flip_still_asked(flip));
            if !holds {
                self.view.prompt = None;
                self.view
                    .say("the offer of the flip lapsed: something it depends on changed");
            }
            return;
        }
        let waiting = self
            .view
            .pause
            .as_ref()
            .is_some_and(|(kind, _)| offers_flip(kind));
        if !waiting || self.view.prompt.is_some() || self.view.status != "paused" {
            return;
        }
        let Some(live) = self.live.as_ref() else {
            return;
        };
        // Quiet while it is waited for: only an offer or a change is news.
        if let Ok(prompt) = live.sequence.offer_flip() {
            let text = "the target is now past H_min with the mount on the west side. Confirming \
                        flips the mount to the east side: PHD2 stops, the mount slews to the same \
                        target, and centering starts again from a zero offset. Look at the mount \
                        first";
            self.view.ask(Ask::Flip(prompt), text);
        }
    }

    /// The claim whose stand-down is offered with no sequence waiting for it:
    /// with no session, the kept one, whether the `mount` command made it or a
    /// session did (ADR 0063, ADR 0072); in a session, that of a finished
    /// sequence (ADR 0062, ADR 0078), or of a paused or stopped one whose
    /// lights, if its plan has any, are all saved (ADR 0066, ADR 0078).
    fn offered_to(&self) -> Option<&Arc<Mount>> {
        if self.no_session_open().is_ok() {
            return self.held.as_ref();
        }
        let nothing_waits = self
            .live
            .as_ref()
            .is_some_and(|live| match self.view.status {
                "finished" => true,
                // Skipped lights come back when the session is opened again.
                "paused" | "stopped" => live.sequence.lights_all_saved(),
                _ => false,
            });
        self.mount.as_ref().filter(|_| nothing_waits)
    }

    /// A finished sequence, and one that waits for no stand-down before it
    /// runs, is asked here: where [`Engine::offered_to`] names a claim and no
    /// other question is open, the stand-down is offered whenever the gate has
    /// one to ask, and withdrawn when that no longer holds (ADR 0062, ADR 0063,
    /// ADR 0066, ADR 0072, ADR 0078).
    fn offer_stand_down_when_due(&mut self) {
        if let Some(prompt) = &self.view.prompt
            && let Ask::StandDown(asked) = &prompt.ask
        {
            let holds = self
                .offered_to()
                .is_some_and(|mount| mount.gate().stand_down_still_asked(asked));
            if !holds {
                self.view.prompt = None;
                self.view.say(
                    "the offer to stand the tracking cutoff down lapsed: something it depends \
                     on changed",
                );
            }
            return;
        }
        if self.view.prompt.is_some() {
            return;
        }
        let Some(mount) = self.offered_to() else {
            return;
        };
        if let Ok(prompt) = mount.gate().ask_stand_down() {
            let text = stand_down_text(&prompt);
            self.view.ask(Ask::StandDown(prompt), text);
        }
    }

    /// The operator's confirmation of the flip: the flip step, then the
    /// sequence goes on, which checks the calibration and starts guiding. A
    /// flip that does not complete pauses it, and the mount is then unknown
    /// until the operator confirms it.
    async fn flip(&mut self, prompt: FlipPrompt, stops: u64) -> Result<Next, String> {
        let Some(mut live) = self.live.take() else {
            return Err(ANSWERED.to_owned());
        };
        live.sequence.set_stop(self.presses.since(stops));
        self.view.status = "flipping";
        self.view.pause = None;
        self.view.say("flipping the mount: PHD2 is stopped first");
        let (live, flipped) = self
            .during(async move {
                let flipped = live.sequence.flip(prompt, &mut live.events).await;
                (live, flipped)
            })
            .await;
        self.live = Some(live);
        match flipped {
            Ok(()) => {
                self.view
                    .say("the mount is on the east side and the target is centered");
                Ok(Next::Run(json!({})))
            }
            Err(pause) => {
                let text = self.pause_text(&pause);
                let stopped = pause == Pause::Stopped || self.presses.count() != stops;
                self.view.status = if stopped { "stopped" } else { "paused" };
                self.view.pause = Some((pause_kind(&pause), text.clone()));
                self.view.say(&text);
                if !stopped && self.path_stopped.is_none() {
                    self.ask_after(pause, text).await;
                }
                Ok(Next::Answer(json!({})))
            }
        }
    }

    /// Reads every device there is to read, once.
    fn see(&self) -> Seen {
        let sources = self.view.sources.as_ref();
        let camera = sources.and_then(|s| s.camera.as_ref());
        let wheel = sources.and_then(|s| s.wheel.as_ref());
        let mut seen = Seen {
            camera: camera.map(IndiCameraStatus::report),
            wheel: (!self.config.no_filter_wheel).then(|| wheel.map(IndiFilterWheelStatus::report)),
            ..Seen::default()
        };
        if self.config.mount.is_some() {
            // With no session the readings are the watching connection's,
            // which is made again after a loss.
            let watched = || self.watched.as_ref().map(MountStatus::report);
            let claimed = self.mount.as_ref().map(|mount| mount.report());
            seen.mount = claimed.or_else(watched);
            let claim = self.mount.as_ref().or(self.held.as_ref());
            seen.claimed_guider = claim.map(|mount| mount.phd2.report());
            seen.claimed_guider_unread = claim.is_some_and(|mount| mount.phd2.unread());
            let read = sources.and_then(|s| s.guider.as_ref());
            seen.read_guider = read.map(Phd2Client::report);
        }
        seen
    }

    /// The devices' readings as the state last published them (ADR 0064): not
    /// read anew, so that a device that changed since does not put into the
    /// record what the state never showed.
    fn readings(&self) -> Readings {
        let seen = &self.seen;
        // As read to decide on an unknown step, or else the claim's.
        let guider = seen.read_guider.as_ref().or(seen.claimed_guider.as_ref());
        let mut readings = record_of(
            seen.mount.clone(),
            seen.camera.clone(),
            seen.wheel.clone(),
            guider.cloned(),
        );
        // As the state says of the claim's connection (ADR 0076). What was
        // read to decide on an unknown step has been read.
        if seen.read_guider.is_none()
            && seen.claimed_guider_unread
            && let Some(guider) = readings.guider.take()
        {
            readings.guider = Some(GuiderReadings {
                state: guider.state.not_yet_read(),
                equipment: guider.equipment.not_yet_read(),
            });
        }
        readings
    }

    /// Appends the record of the operator's word to the open session's journal,
    /// or, with no session, to the run's log of such answers (ADR 0080).
    fn record(&self, answered: Entry) {
        if let Some(live) = &self.live {
            let journal = live.sequence.capture().journal();
            self.noting(Some(answered))(&journal);
        } else {
            self.record_without_session(answered);
        }
    }

    /// Records an answer that has only now been taken, in the journal of the
    /// session it was given in and no other.
    fn record_late(&self, unrecorded: UnrecordedAnswer) {
        let UnrecordedAnswer {
            answered,
            given,
            journal,
        } = unrecorded;
        match journal.held() {
            Some(journal) => write_answer(self.news.clone(), &journal, answered, Some(given)),
            None => {
                let why = "its session was closed before the calibration record's save returned";
                let _ = self
                    .news
                    .send(News::NotRecorded(ANSWER_RECORD, why.to_owned()));
            }
        }
    }

    /// Submits `answered` to the run's log. Nothing waits for the write: a
    /// failure is told to the operator and changes nothing else.
    fn record_without_session(&self, answered: Entry) {
        const WHAT: &str = ANSWER_RECORD;
        let log = self.answer_log.get_or_init(|| {
            let environment = recording(self.writers.clone());
            let root = self.config.data_root.clone();
            let made = AnswerLog::new(root, self.run_id.clone(), environment);
            made.map(|mut log| {
                // As a session's journal: the thread ends by itself.
                log.drop_without_waiting();
                log
            })
            .map_err(|error| {
                let _ = self.news.send(News::NotRecorded(WHAT, error.to_string()));
            })
            .ok()
        });
        let Some(log) = log else {
            let why = "the run's log of answers could not be started".to_owned();
            let _ = self.news.send(News::NotRecorded(WHAT, why));
            return;
        };
        let written = log.append(answered);
        let news = self.news.clone();
        tokio::spawn(async move {
            if let Err(error) = written.await {
                let _ = news.send(News::NotRecorded(WHAT, error.to_string()));
            }
        });
    }

    /// Appends `answered`, if there is one, to a journal. Nothing waits for
    /// the write: a disk that stalls holds up neither the answer nor Stop, and
    /// a failure is told to the operator.
    fn noting(&self, answered: Option<Entry>) -> impl FnOnce(&Journal) + Send + use<> {
        noting(self.news.clone(), answered)
    }

    /// Takes the open prompt, if it is the one named and `verb` answers it.
    /// A prompt is answered at most once.
    fn take_prompt(&mut self, id: &str, verb: &str) -> Result<Prompt, String> {
        match self.view.prompt.take() {
            Some(prompt) if prompt.id == id && prompt.ask.verb() == verb => Ok(prompt),
            Some(prompt) => {
                let why = if prompt.id == id {
                    format!("this prompt is answered with {}", prompt.ask.verb())
                } else {
                    ANSWERED.to_owned()
                };
                self.view.prompt = Some(prompt);
                Err(why)
            }
            None => Err(ANSWERED.to_owned()),
        }
    }

    async fn confirm(
        &mut self,
        command_id: &str,
        id: &str,
        pier_side: Option<PierSide>,
        stops: u64,
    ) -> Result<Next, String> {
        self.may_begin(stops)?;
        // Looked at before the prompt is used up.
        if let Some(prompt) = self.view.prompt.as_ref().filter(|p| p.id == id) {
            match prompt.ask {
                Ask::Target { expected: None } if pier_side.is_none() => {
                    return Err(
                        "no side can be predicted: name the one you expect, with pier_side"
                            .to_owned(),
                    );
                }
                Ask::Target { .. } => {}
                _ if pier_side.is_some() => {
                    return Err("this prompt takes no pier_side".to_owned());
                }
                _ => {}
            }
        }
        // Held before the answer changes anything.
        let readings = Box::new(self.readings());
        let Prompt {
            ask,
            text,
            takes_over,
            ..
        } = self.take_prompt(id, "confirm")?;
        // Written only where the answer is taken.
        let mut answered = Entry::OperatorAnswered {
            prompt: ask.kind().to_owned(),
            command_id: command_id.to_owned(),
            readings,
            choice: None,
        };
        match ask {
            Ask::HoldLimit => self.claim_without_session(stops, answered).await,
            Ask::CutoffLimit(opening) => {
                let (setup, proposal) = self.mount_settings()?.ok_or(ANSWERED)?;
                let meridian = proposal
                    .approve(proposal.h_max(), proposal.h_end())
                    .map_err(|refusal| refusal.to_string())?;
                chose(
                    &mut answered,
                    Choice::CutoffLimits {
                        h_max_seconds: meridian.h_max().as_secs_f64(),
                        h_end_seconds: meridian.h_end().as_secs_f64(),
                    },
                );
                self.open(opening, Some((setup, meridian)), Some(answered))
                    .await
            }
            Ask::Mount(question) if self.mount.is_none() && self.claiming.is_some() => {
                // With no session nothing runs on: the answer is all.
                if let Err(why) = self
                    .answer(question, takes_over, command_id, stops, answered)
                    .await
                {
                    // Asked anew, from what holds now.
                    let _ = self.claim_question(stops).await;
                    return Err(why);
                }
                Ok(Next::Answer(json!({})))
            }
            Ask::Mount(question) => {
                let taken = self
                    .answer(question, takes_over, command_id, stops, answered)
                    .await;
                if let Err(why) = taken {
                    // Asked anew, from what holds now.
                    if let Ok(Some((ask, text))) = self.mount_question().await {
                        self.view.ask(ask, text);
                    }
                    return Err(why);
                }
                Ok(Next::Run(json!({})))
            }
            Ask::StandDown(prompt) => {
                let gate = self.offered_to().ok_or(ANSWERED)?.gate();
                gate.stand_down(prompt).map_err(not_stood_down)?;
                self.record(answered);
                Ok(Next::Answer(json!({})))
            }
            Ask::Flip(prompt) => {
                // Before the flip, so that a stop of the core during it
                // does not lose the record. A lapsed offer gets none.
                let mount = self.mount.as_ref();
                if mount.is_some_and(|m| m.gate().flip_still_asked(&prompt)) {
                    self.record(answered);
                }
                self.flip(prompt, stops).await
            }
            Ask::CalibrationSide(side) => {
                let mount = self.mount.as_ref().ok_or(ANSWERED)?;
                let gate = mount.gate().clone();
                // For the record, if the save returns only after it is given up.
                let unrecorded = Box::new(UnrecordedAnswer {
                    answered: answered.clone(),
                    given: SystemTime::now(),
                    journal: mount.journal(),
                });
                // The record is synced to disk: not on the runtime's thread,
                // where a stalled disk would hold Stop and the cutoff, and not
                // waited for without end.
                let news = self.news.clone();
                let hold = self.before_save.clone();
                let saving = save_within(
                    self.disk_limit,
                    move || {
                        hold();
                        gate.confirm_calibration_side(side)
                    },
                    move |result| {
                        let _ = news.send(News::CalibrationSaved(result, unrecorded));
                    },
                );
                if let Err(why) = self.during(saving).await {
                    // Not asked again if a save given up earlier has recorded
                    // it meanwhile.
                    if !self.calibration_recorded() {
                        self.view.ask(Ask::CalibrationSide(side), text);
                    }
                    return Err(why);
                }
                self.record(answered);
                Ok(Next::Answer(json!({})))
            }
            Ask::Target { expected } => {
                let side = pier_side.or(expected).ok_or(ANSWERED)?;
                let approved = self.points()?.approve_target(side);
                if let Err(why) = approved {
                    self.view.ask(Ask::Target { expected }, text);
                    return Err(why);
                }
                chose(&mut answered, Choice::ExpectedPierSide(side.into()));
                self.record(answered);
                Ok(Next::Run(json!({})))
            }
            Ask::SyncData(sync) => {
                // If it changed, the sequence shows what it is now.
                let acknowledged = self.points()?.acknowledge_sync(&sync);
                match acknowledged {
                    Ok(()) => self.record(answered),
                    Err(why) => self.view.say(why),
                }
                Ok(Next::Run(json!({})))
            }
            Ask::Recalibration(asked) => {
                let mount = self.mount.clone().ok_or(ANSWERED)?;
                let approved = mount
                    .guider_still(asked)
                    .and_then(|()| self.points()?.approve_recalibration());
                if let Err(why) = approved {
                    // Asked anew, of the connection there is now.
                    let on = mount.guider_connection();
                    self.view.ask(Ask::Recalibration(on), text);
                    return Err(why);
                }
                self.record(answered);
                Ok(Next::Run(json!({})))
            }
            ask @ (Ask::Cover { .. } | Ask::Uncover { .. } | Ask::DevicesChanged) => {
                let Some(mut live) = self.live.take() else {
                    return Err(ANSWERED.to_owned());
                };
                let (live, ask, confirmed) = self
                    .during(async move {
                        let confirmed = match ask {
                            Ask::Cover { block } => {
                                live.sequence.confirm_covered(block, Some(command_id)).await
                            }
                            Ask::Uncover { block } => {
                                live.sequence
                                    .confirm_uncovered(block, Some(command_id))
                                    .await
                            }
                            _ => {
                                live.sequence.acknowledge_device_change();
                                Ok(())
                            }
                        };
                        (live, ask, confirmed)
                    })
                    .await;
                self.live = Some(live);
                match confirmed {
                    Ok(()) => {
                        self.record(answered);
                        Ok(Next::Run(json!({})))
                    }
                    Err(why) => {
                        // Asked anew: the answer was not taken.
                        self.view.ask(ask, text);
                        Err(why)
                    }
                }
            }
            Ask::Retake { .. } | Ask::Finding { .. } | Ask::Step { .. } => Err(ANSWERED.to_owned()),
        }
    }

    /// The pointing of the open sequence.
    fn points(&mut self) -> Result<&mut Points, String> {
        self.live
            .as_mut()
            .and_then(|live| live.sequence.pointing_mut().as_mut())
            .ok_or_else(|| ANSWERED.to_owned())
    }

    /// The operator's answer to a question about the mount or PHD2.
    async fn answer(
        &mut self,
        question: Question,
        takes_over: Option<CutReport>,
        command_id: &str,
        stops: u64,
        answered: Entry,
    ) -> Result<(), String> {
        // With no session the record goes to the run's log (ADR 0080).
        if self.mount.is_none() && self.claiming.is_some() {
            return self
                .answer_without_session(question, takes_over, answered)
                .await;
        }
        let mount = self.mount.clone().ok_or(ANSWERED)?;
        match question {
            Question::Connect(prompt) => {
                let sent = self
                    .during(async { mount.connect(prompt, command_id).await })
                    .await?;
                self.record(answered);
                sent
            }
            Question::State(prompt) => {
                // Exactly what was shown is acknowledged.
                let sync = prompt.sync().clone();
                let earlier = self.named_takeover(&mount, takes_over)?;
                mount.confirm_state(prompt, &sync, earlier)?;
                self.record(answered);
                // This claim's cutoff watches from here on.
                self.held = None;
                self.earlier_cutoff = None;
                self.points()?.acknowledge_sync(&sync)?;
                // The operator has looked at the mount: the journal's record
                // of a centered target may now be taken (ADR 0054).
                let adopted = self.points()?.adopt_recorded();
                match adopted {
                    Ok(()) => {}
                    Err(why) => self.view.say(format!(
                        "the journal's record of a centered target is not taken: {why}"
                    )),
                }
                Ok(())
            }
            Question::StandDown(prompt) => {
                mount.gate().stand_down(prompt).map_err(not_stood_down)?;
                self.record(answered);
                Ok(())
            }
            Question::GuiderConnect(asked) => {
                self.may_begin(stops)?;
                mount.guider_still(Some(asked))?;
                let sent = self
                    .during(async { mount.connect_guider(command_id).await })
                    .await?;
                self.record(answered);
                sent
            }
            Question::Guiding(asked) => {
                mount.guider_still(Some(asked))?;
                mount.gate().confirm_guiding()?;
                self.record(answered);
                Ok(())
            }
            Question::DitherScale(asked) => {
                mount.guider_still(Some(asked))?;
                mount.gate().confirm_dither_scale()?;
                self.record(answered);
                Ok(())
            }
            Question::GuiderRecovery(asked) => {
                mount.guider_still(Some(asked))?;
                self.points()?.confirm_guiding_recovery()?;
                self.record(answered);
                Ok(())
            }
        }
    }

    /// The cutoff of an earlier claim that a confirmation of `mount` takes
    /// over (ADR 0052): a finished one, or one a Stop cut into (ADR 0092), where
    /// `mount` has none of its own. One that ran for the kept claim is not
    /// forgotten with it.
    fn takeover(&self, mount: &Mount) -> Option<CutReport> {
        self.held
            .as_ref()
            .and_then(|held| held.cutoff_to_hand_on())
            .or(self.earlier_cutoff)
            .filter(|cut| {
                cut.tracking_off != TrackingOff::Pending && mount.gate().cutoff_report().is_none()
            })
    }

    /// The takeover to confirm `mount` with: the one `named` in the question
    /// that is answered. A cutoff can finish at any time, so this is read once,
    /// for the answer, and what is read is what is handed on.
    fn named_takeover(
        &self,
        mount: &Mount,
        named: Option<CutReport>,
    ) -> Result<Option<CutReport>, String> {
        let takeover = self.takeover(mount);
        if takeover == named {
            Ok(takeover)
        } else {
            Err(
                "an earlier cutoff changed after the question was asked: nothing was confirmed \
                 or sent"
                    .to_owned(),
            )
        }
    }

    /// Keeps an open question about the mount's state saying which earlier
    /// cutoff its answer takes over. One can finish while the question is open:
    /// the question is then asked anew, of the mount as it reports now. Nothing
    /// is sent.
    fn name_the_takeover(&mut self) {
        #[cfg(test)]
        if self.takeover_unlooked.load(Ordering::SeqCst) {
            return;
        }
        let Some(prompt) = &self.view.prompt else {
            return;
        };
        let Ask::Mount(Question::State(_)) = prompt.ask else {
            return;
        };
        let Some(mount) = self.mount.as_ref().or(self.claiming.as_ref()) else {
            return;
        };
        let cut = self.takeover(mount);
        if cut == prompt.takes_over {
            return;
        }
        // A mount that cannot be asked about now is asked at the next look.
        let Ok(asked) = mount.gate().ask_state() else {
            return;
        };
        let question = Question::State(asked);
        let mut text = question_text(&question, mount, None);
        if let Some(cut) = cut {
            text.push_str(&format!(
                " This confirmation takes over the cutoff of an earlier confirmation: {cut}. \
                 Confirming a mount that does not track lets it be moved again; confirming one \
                 that tracks does not."
            ));
        }
        // The old question goes even if no new one could be made.
        self.view.prompt = None;
        self.view.ask(Ask::Mount(question), text);
        if let Some(prompt) = &mut self.view.prompt {
            prompt.takes_over = cut;
        }
    }

    /// The answer to a question about the mount claimed with no session. Only
    /// the state is asked.
    async fn answer_without_session(
        &mut self,
        question: Question,
        takes_over: Option<CutReport>,
        answered: Entry,
    ) -> Result<(), String> {
        let mount = self.claiming.clone().ok_or(ANSWERED)?;
        let Question::State(prompt) = question else {
            return Err(ANSWERED.to_owned());
        };
        // Exactly what was shown is acknowledged.
        let sync = prompt.sync().clone();
        let earlier = self.named_takeover(&mount, takes_over)?;
        mount.confirm_state(prompt, &sync, earlier)?;
        self.record(answered);
        // This claim's cutoff watches from here on, in place of the earlier.
        let claim = self.claiming.take();
        self.keep(claim);
        self.earlier_cutoff = None;
        self.view
            .say("the mount is confirmed and its tracking cutoff is running; no session is open");
        Ok(())
    }

    async fn resolve(
        &mut self,
        command_id: &str,
        id: &str,
        frame: Option<FrameId>,
        stops: u64,
    ) -> Result<Next, String> {
        // Held before the answer changes anything.
        let readings = Box::new(self.readings());
        let prompt = self.take_prompt(id, "resolve")?;
        let mut answered = Entry::OperatorAnswered {
            prompt: prompt.ask.kind().to_owned(),
            command_id: command_id.to_owned(),
            readings,
            choice: None,
        };
        if let Ask::Retake { frames } = &prompt.ask {
            let may = self.may_begin(stops);
            let wanted = frame.filter(|frame| frames.contains(frame));
            let Some((frame, live)) = wanted.zip(self.live.as_mut()) else {
                self.view.prompt = Some(prompt);
                return Err("name the frame to take again, one of the prompt's".to_owned());
            };
            // Looked at before the frame is released to be taken again.
            let released = may.and_then(|()| live.sequence.retake(frame));
            if let Err(why) = released {
                self.view.prompt = Some(prompt);
                return Err(why);
            }
            chose(&mut answered, Choice::RetakeFrame(frame));
            self.record(answered);
            return Ok(Next::Run(json!({})));
        }
        let Some(session) = self.resolving.as_ref().map(|r| r.session) else {
            return Err(ANSWERED.to_owned());
        };
        if frame.is_some() {
            self.view.prompt = Some(prompt);
            return Err("this prompt names no frame".to_owned());
        }
        let root = self.config.data_root.clone();
        let run = self.run_id.clone();
        let command_id = command_id.to_owned();
        let watch = Watch::default();
        let (files, limit) = (self.watched_files(&watch), self.disk_limit);
        let mut environment = recording(self.writers.clone());
        environment.files = files();
        let note = self.noting(Some(answered));
        // A decision given up may still have been written.
        let unknown = |why| {
            Err(format!(
                "{why}; whether the decision was recorded is not known until the session is \
                 opened again"
            ))
        };
        let report = match prompt.ask {
            Ask::Finding {
                frame,
                attempt,
                finding,
                decision,
            } => {
                let acceptance = Acceptance {
                    frame,
                    attempt,
                    finding,
                    decision,
                    command_id,
                };
                let recording = async move {
                    unlocked(&root, &files).await?;
                    let files = files();
                    accept_finding(root, session, run, environment, files, acceptance, note).await
                };
                let recorded = self.during(watch.bounded(limit, recording)).await;
                recorded.unwrap_or_else(unknown)
            }
            Ask::Step {
                step,
                command,
                shown,
            } => {
                if shown.is_some() && self.shown(&command) != shown {
                    self.next_question().await;
                    return Err(
                        "the device's state changed since it was shown; look at it again"
                            .to_owned(),
                    );
                }
                let resolution = Resolution {
                    step,
                    command_id,
                    shown_state: shown,
                };
                let recording = async move {
                    unlocked(&root, &files).await?;
                    let files = files();
                    resolve_step(root, session, run, environment, files, resolution, note)
                        .await
                        .map_err(|error| error.to_string())
                };
                let recorded = self.during(watch.bounded(limit, recording)).await;
                recorded.unwrap_or_else(unknown)
            }
            _ => Err(ANSWERED.to_owned()),
        };
        match report {
            Ok(report) => {
                self.resolving = Some(Resolving { session, report });
                self.next_question().await;
                Ok(Next::Answer(json!({})))
            }
            Err(why) => {
                self.next_question().await;
                Err(why)
            }
        }
    }

    /// The state of the device a step went to, as it is read now, in words
    /// that change only when what the operator decides on does. `None` if it
    /// is not reported.
    fn shown(&self, command: &RecordedStep) -> Option<String> {
        let sources = self.view.sources.as_ref()?;
        let camera = || sources.camera.as_ref().map(IndiCameraStatus::report);
        let wheel = || sources.wheel.as_ref().map(IndiFilterWheelStatus::report);
        match command {
            RecordedStep::Cooler { .. } => {
                let report = camera()?;
                Some(format!(
                    "camera {}, cooler {}",
                    reported(&report.connection)?,
                    reported(&report.cooler)?
                ))
            }
            RecordedStep::Connect { role: Role::Camera }
            | RecordedStep::Disconnect {
                role: Disconnectable::Camera,
            } => Some(format!("camera {}", reported(&camera()?.connection)?)),
            RecordedStep::Connect {
                role: Role::FilterWheel,
            }
            | RecordedStep::Disconnect {
                role: Disconnectable::FilterWheel,
            } => Some(format!("filter wheel {}", reported(&wheel()?.connection)?)),
            RecordedStep::Connect { role: Role::Mount } => {
                let report = sources.mount.as_ref()?.report();
                Some(format!("mount {}", reported(&report.connection)?))
            }
            // The position is left out: a stopped mount's changes all the
            // time. The prompt gives it beside this.
            RecordedStep::Goto { .. }
            | RecordedStep::Flip { .. }
            | RecordedStep::TrackingOn {}
            | RecordedStep::TrackingOff {}
            | RecordedStep::Stop {} => {
                let report = sources.mount.as_ref()?.report();
                Some(format!(
                    "mount {}, tracking {}, park {}, pier side {}",
                    reported(&report.connection)?,
                    reported(&report.tracking)?,
                    reported(&report.park)?,
                    reported(&report.pier_side)?
                ))
            }
            RecordedStep::Connect { role: Role::Guider } => {
                let report = sources.guider.as_ref()?.report();
                Some(format!("PHD2 equipment {}", reported(&report.equipment)?))
            }
            RecordedStep::Guide { .. }
            | RecordedStep::Dither { .. }
            | RecordedStep::GuideStop {} => {
                let report = sources.guider.as_ref()?.report();
                Some(format!(
                    "PHD2 {}, equipment {}",
                    reported(&report.state)?,
                    reported(&report.equipment)?
                ))
            }
            RecordedStep::Exposure { .. } | RecordedStep::Filter { .. } => None,
        }
    }

    /// The wheel's slot as it is read now, in words.
    fn wheel_now(&self) -> String {
        let sources = self.view.sources.as_ref();
        let Some(wheel) = sources.and_then(|s| s.wheel.as_ref()) else {
            return "not read".to_owned();
        };
        let report = wheel.report();
        let Some(slot) = reported(&report.slot) else {
            return "slot unknown".to_owned();
        };
        let name = report.slot.settled().and_then(|&slot| {
            let at = usize::try_from(slot).ok()?.checked_sub(1)?;
            report.slot_names.settled()?.get(at)
        });
        match name {
            Some(name) => format!("slot {slot} ({name})"),
            None => format!("slot {slot}"),
        }
    }

    /// Asks about the next thing that stops the session: a finding first,
    /// then a step with an unknown outcome. It reads devices and commands
    /// none.
    async fn next_question(&mut self) {
        self.view.prompt = None;
        let Some(resolving) = &self.resolving else {
            return;
        };
        let report = &resolving.report;
        let finding = report
            .problems
            .iter()
            .find_map(|problem| problem.answer().map(|answer| (problem, answer)));
        if let Some((problem, (frame, attempt, finding, decision))) = finding {
            let says = match decision {
                FindingDecision::FrameGone => "this frame is gone",
                FindingDecision::NotTheFrame => "this file is not the frame",
            };
            let text = format!("{problem} Resolving it says that {says}. No file is changed.");
            let ask = Ask::Finding {
                frame,
                attempt,
                finding,
                decision,
            };
            self.view.ask(ask, text);
            return;
        }
        let unexplained: Vec<String> = report
            .problems
            .iter()
            .map(|problem| format!("{problem} Move the file away, then resume the session."))
            .collect();
        let step = report
            .unknown_steps
            .iter()
            .find(|(_, command)| !matches!(command, RecordedStep::Exposure { .. }))
            .cloned();
        for text in &unexplained {
            self.view.say(text);
        }
        let Some((step, command)) = step else {
            // A file to move away still needs the operator: only with none
            // of those does the status stop saying so.
            if unexplained.is_empty() {
                self.view.status = "ready_to_resume";
                self.view
                    .say("nothing more waits for a decision: resume the session");
            }
            return;
        };
        self.read_devices(&command).await;
        let filter = matches!(command, RecordedStep::Filter { .. });
        let shown = self.shown(&command);
        if !filter && shown.is_none() {
            self.view.say(format!(
                "the outcome of step {step} ({command}) is unknown, and the state needed to \
                 decide on it is not reported here: the session stays stopped"
            ));
            return;
        }
        let mut state = shown
            .as_ref()
            .map_or_else(String::new, |s| format!(" Now: {s}."));
        // Shown, not passed on: the capture path reads and selects the slot
        // again either way.
        if filter {
            state = format!(" Wheel now: {}.", self.wheel_now());
        }
        if matches!(
            command,
            RecordedStep::Goto { .. } | RecordedStep::Flip { .. }
        ) && let Some(mount) = self.view.sources.as_ref().and_then(|s| s.mount.as_ref())
            && let Some(position) = reported(&mount.report().position)
        {
            state.push_str(&format!(" Position: {position}."));
        }
        let text = format!(
            "the outcome of step {step} ({command}) is unknown.{state} Resolving it treats the \
             step as not done; nothing is sent."
        );
        let ask = Ask::Step {
            step,
            command,
            shown,
        };
        self.view.ask(ask, text);
    }

    /// Connects to the INDI server to read, without claiming a device, and
    /// waits for the report the step needs, as long as a connection may take.
    async fn read_devices(&mut self, command: &RecordedStep) {
        let Ok(deadlines) = self.config.step_deadlines() else {
            return;
        };
        let (client, _claims) = Client::new(self.config.indi_address);
        let within = deadlines.camera_connect;
        let connecting = client.clone();
        if let Err(error) = self
            .during(async move { connecting.connect(within).await })
            .await
        {
            self.view.say(error.to_string());
            return;
        }
        self.view.sources = Some(Sources::new(&self.config, &client));
        let until = Instant::now() + within;
        if matches!(command, RecordedStep::Filter { .. }) {
            while self.wheel_unread() && Instant::now() < until {
                self.during(sleep(Duration::from_millis(20))).await;
            }
            return;
        }
        let guider = matches!(
            command,
            RecordedStep::Guide { .. }
                | RecordedStep::Dither { .. }
                | RecordedStep::GuideStop {}
                | RecordedStep::Connect { role: Role::Guider }
        );
        if guider && self.config.mount.is_some() {
            let phd2 = mounted::reader(&self.config);
            let (connecting, wait) = (phd2.clone(), within);
            let connected = self
                .during(async move {
                    connecting.connect(wait).await?;
                    connecting.refresh().await;
                    Ok::<_, postvorta_phd2::ConnectError>(())
                })
                .await;
            if let Err(error) = connected {
                self.view.say(error.to_string());
                return;
            }
            if let Some(sources) = self.view.sources.as_mut() {
                sources.guider = Some(phd2);
            }
        }
        while self.shown(command).is_none() && Instant::now() < until {
            self.during(sleep(Duration::from_millis(20))).await;
        }
    }

    /// Whether a configured wheel has yet to report its slot or its names.
    fn wheel_unread(&self) -> bool {
        let sources = self.view.sources.as_ref();
        sources.and_then(|s| s.wheel.as_ref()).is_some_and(|wheel| {
            let report = wheel.report();
            matches!(report.slot, Reading::Unknown(_))
                || matches!(report.slot_names, Reading::Unknown(_))
        })
    }

    /// Lists the sessions again because the operator asked (ADR 0090). Only
    /// the data root is read, so no Stop and no state of a device matters.
    async fn list_again(&mut self) -> Result<Next, String> {
        let listing = sessions(&self.lister, &self.config, self.list_limit);
        let listed = self.during(listing).await;
        match self.listed(listed) {
            None => Ok(Next::Answer(json!({}))),
            Some(why) => Err(why),
        }
    }

    /// Takes what a listing found. One that failed leaves no list: an
    /// earlier one may be out of date.
    /// Gives why it failed, as it is said.
    fn listed(&mut self, found: Result<Vec<String>, String>) -> Option<String> {
        let (sessions, failed) = match found {
            Ok(found) => (Some(found), None),
            Err(why) => {
                let why = format!("the sessions could not be listed: {why}");
                self.view.say(why.clone());
                (None, Some(why))
            }
        };
        self.view.sessions = sessions;
        failed
    }

    /// What the state says of a configured mount: its readings, whether a
    /// tracking cutoff is running, and the alert if none will act.
    fn mount_state(&self, seen: &Seen) -> Value {
        let known = |mount: &Arc<Mount>| matches!(mount.gate().state(), State::Known(_));
        let report = seen.mount.as_ref();
        let linked = report.is_some_and(|r| r.connection.settled() == Some(&Link::Connected));
        let Some(shown) = self.mount.as_ref().or(self.held.as_ref()) else {
            let mut unclaimed = json!({
                "connected": linked,
                "cutoff_running": false,
                "alert": NO_CUTOFF,
                "note": UNCLAIMED_NOTE,
                "readings": report.map(snapshot::mount),
            });
            if let Some(cut) = self.earlier_cutoff {
                unclaimed["cutoff"] = json!(cut.to_string());
            }
            return unclaimed;
        };
        // The cutoff that can act, if either can.
        let acting = [&self.mount, &self.held]
            .into_iter()
            .flatten()
            .find(|mount| known(mount));
        let side = acting.unwrap_or(shown).gate().second_side();
        let side_word = match side {
            SecondSide::NotThere => "not_there",
            SecondSide::Watched { .. } => "watched",
            SecondSide::Unlimited(_) => "alert",
            SecondSide::CutOff(_) => "cut_off",
        };
        let alert = match &side {
            SecondSide::Unlimited(_) => Some(side.to_string()),
            _ => None,
        };
        // A cutoff that has begun on either claim, whether or not its gate
        // can still act, or else one that finished on a claim Stop let go. The
        // report says whether tracking off is awaited.
        let cutoff = [&self.mount, &self.held]
            .into_iter()
            .flatten()
            .find_map(|mount| mount.gate().cutoff_said())
            .or(self.earlier_cutoff);
        let note = match (&self.mount, &self.held) {
            (None, _) => HELD_NOTE,
            (Some(mount), Some(_)) if !mount.confirmed() => EARLIER_NOTE,
            _ => CLAIMED_NOTE,
        };
        let in_force = match &self.mount {
            Some(mount) => mount.earlier_cutoff_in_force().then_some(EARLIER_IN_FORCE),
            None => self
                .held
                .as_ref()
                .is_some_and(|mount| mount.earlier_cutoff_in_force())
                .then_some(match self.resolving {
                    Some(_) => EARLIER_IN_FORCE_RESOLVING,
                    None => EARLIER_IN_FORCE_NO_SESSION,
                }),
        };
        // Of the claims whose cutoff can come to command: a confirmed one of
        // the session, or the kept one. There are never both.
        let without_phd2 = [
            (
                self.mount.as_ref().filter(|mount| mount.confirmed()),
                SESSION_WITHOUT_PHD2,
            ),
            (self.held.as_ref(), KEPT_WITHOUT_PHD2),
        ]
        .into_iter()
        .find_map(|(mount, text)| (!mount?.guider_answered()).then_some(text));
        let state = match shown.gate().state() {
            State::Known(phase) => phase.to_string(),
            State::Unknown(cause) => format!("unknown: {cause}"),
        };
        json!({
            "cutoff": cutoff.map(|cut| cut.to_string()),
            "cutoff_in_force": in_force,
            "cutoff_without_phd2": without_phd2,
            "second_side": {
                "state": side_word,
                "text": for_operator(&side.to_string()),
            },
            "connected": linked,
            "cutoff_running": true,
            "h_max_seconds": shown.meridian.h_max().as_secs_f64(),
            "h_end_seconds": shown.meridian.h_end().as_secs_f64(),
            "alert": alert.map(|text| for_operator(&text)),
            "note": note,
            "state": for_operator(&state),
            "readings": report.map(snapshot::mount),
            "guider": seen.claimed_guider.as_ref()
                .map(|report| snapshot::guider(report, seen.claimed_guider_unread)),
        })
    }

    /// The alert while an operation on the open session's data root has not
    /// returned within the limit (ADR 0097). It is only said: nothing is given
    /// up or sent because of it.
    fn disk_alert(&self) -> Option<String> {
        let limit = self.disk_limit;
        if !self.open_disk.as_ref()?.unanswered(limit) {
            return None;
        }
        let mut alert = format!(
            "The disk is not answering: an operation on the data root has not returned within \
             {} s, and the sequence is waiting on it. Nothing more is exposed or saved until the \
             disk answers",
            limit.as_secs()
        );
        if self.config.mount.is_none() {
            alert.push('.');
            return Some(alert);
        }
        // Not said of a cutoff that would leave the mount tracking: one that
        // cannot act, or has no limit where the mount is.
        let cutoff = [&self.mount, &self.held]
            .into_iter()
            .flatten()
            .any(|mount| {
                mount.cutoff_can_act()
                    && !matches!(mount.gate().second_side(), SecondSide::Unlimited(_))
            });
        alert.push_str(", and a flip that is due is not sent. ");
        alert.push_str(if cutoff {
            "The tracking cutoff still turns tracking off."
        } else {
            "No tracking cutoff can act on the mount now: check it."
        });
        Some(alert)
    }

    /// What the state says of keeping the Mac awake. It is asked for here, so
    /// that it follows every change of the status and of the mount.
    fn awake_state(&mut self) -> Value {
        // Opening, running, paused, stopped, or waiting for decisions.
        let open = !matches!(self.view.status, STARTING_UP | "idle" | "finished");
        // With or without a session (ADR 0049).
        let cutoff = [&self.mount, &self.held]
            .into_iter()
            .flatten()
            .any(|mount| mount.cutoff_can_act());
        self.awake.want((open || cutoff).then_some(self.openings));
        let (state, why) = match self.awake.state() {
            Awake::Off => ("off", None),
            Awake::Starting => ("starting", None),
            Awake::Running => ("running", None),
            Awake::Not(why) => ("not_kept", Some(why)),
        };
        let alert = why.map(|why| format!("This Mac is not being kept awake: {why}"));
        json!({ "state": state, "alert": alert })
    }

    /// Publishes the state if it differs from what was published last. It
    /// waits for no one.
    fn publish(&mut self) {
        self.keep_guider();
        self.name_the_takeover();
        let keep_awake = self.awake_state();
        let notices = self
            .view
            .unclaimed
            .as_ref()
            .map_or_else(Vec::new, Unclaimed::take_notices);
        for notice in notices {
            self.view.say(notice.to_string());
        }
        let seen = self.see();
        let view = &self.view;
        let progress = view.frames.borrow().clone();
        let wheel = match &seen.wheel {
            None => json!({ "absent_by_configuration": true }),
            Some(report) => snapshot::wheel(report.clone()),
        };
        let mount = match &self.config.mount {
            None => json!({ "connected": false, "note": MOUNT_NOTE }),
            Some(_) => self.mount_state(&seen),
        };
        let stop = view.stop.as_ref().map(|stopping| {
            let one = |who: &str, outcome: Option<&Outcome>| match outcome {
                None => json!({ "state": "sending" }),
                Some(outcome) => json!({
                    "state": match outcome {
                        Outcome::Done => "done",
                        _ => "not_confirmed",
                    },
                    "text": for_operator(&stop_text(who, outcome)),
                }),
            };
            let outcome = stopping.outcome.as_ref();
            json!({
                // Which Stop this is of (ADR 0065).
                "press": stopping.press,
                "mount": one("the mount", outcome.map(|o| &o.0)),
                "guider": one("PHD2", outcome.map(|o| &o.1)),
            })
        });
        let prompt = view.prompt.as_ref().map(|prompt| {
            let frames = match &prompt.ask {
                Ask::Retake { frames } => frames.iter().map(FrameId::to_string).collect(),
                Ask::Finding { frame, .. } => vec![frame.to_string()],
                _ => Vec::new(),
            };
            let pier_side = match &prompt.ask {
                Ask::Target { expected } => expected.map(|side| side.to_string()),
                _ => None,
            };
            json!({
                "id": prompt.id,
                "kind": prompt.ask.kind(),
                "pier_side": pier_side,
                "answer": prompt.ask.verb(),
                "text": prompt.text,
                "frames": frames,
            })
        });
        let unknown_steps: Vec<Value> = self
            .resolving
            .iter()
            .flat_map(|resolving| &resolving.report.unknown_steps)
            // An exposure is taken again without a decision.
            .filter(|(_, command)| !matches!(command, RecordedStep::Exposure { .. }))
            .map(|(step, command)| json!({ "step": step, "command": command.to_string() }))
            .collect();
        let mut state = json!({
            "version": snapshot::VERSION,
            "run_id": self.run_id,
            "status": view.status,
            "session": view.session.map(|id| id.to_string()),
            "sessions": view.sessions,
            "plan": view.plan,
            // The camera's name, which the driver writes as INSTRUME
            // (docs/05-fits.md, sections 1 and 5).
            "instrume": self.config.camera.as_ref().map(|role| &role.device),
            "unknown_steps": unknown_steps,
            "cutoff_alerts": view.alerts.iter().map(|(number, text)| {
                json!({ "number": number, "text": text })
            }).collect::<Vec<_>>(),
            "frames": snapshot::frames(&progress.frames, progress.current),
            // `null` while a sequence runs or none is open.
            "lights_to_skip": self.live.as_ref().map(|live| live.sequence.lights_to_skip()),
            "preview": snapshot::preview(self.previews.shown()),
            "readings": {
                "camera": snapshot::camera(seen.camera.clone()),
                "filter_wheel": wheel,
            },
            "camera_ranges": snapshot::camera_ranges(seen.camera.as_ref()),
            "mount": mount,
            "keep_awake": keep_awake,
            "data_root": json!({ "alert": self.disk_alert() }),
            "capture_path": json!({
                "stopped": self.path_stopped.is_some(),
                "why": self.path_stopped,
                "restart_needed": self.path_stopped.is_some(),
            }),
            "access": snapshot::access(self.config.listen),
            "stop": stop,
            "pause": view.pause.as_ref().map(|(kind, reason)| {
                json!({ "kind": kind, "reason": reason })
            }),
            "prompt": prompt,
            "messages": view.messages.iter().map(|(number, text)| {
                json!({ "number": number, "text": text })
            }).collect::<Vec<_>>(),
            // Every one the journal holds, not the latest alone (ADR 0075).
            "answers": view.open_answers().map(|one| json!({
                "at": one.at,
                "prompt": one.prompt,
                // `null` for a prompt that takes no choice (ADR 0079).
                "choice": one.choice.map(|choice| choice.to_string()),
                "readings": one.readings.to_string(),
            })).collect::<Vec<_>>(),
        });
        snapshot::plain(&mut state);
        // Kept though nothing is sent: the state then shows the same, and the
        // readings it does not show are the newer ones.
        self.seen = seen;
        if state == self.published {
            return;
        }
        self.published = state.clone();
        self.revision += 1;
        state["revision"] = json!(self.revision);
        self.out.send_replace(Arc::from(state.to_string()));
    }
}

const ANSWERED: &str = "the prompt was already answered or withdrawn";

/// What is said not to be recorded when an answer's record cannot be written.
const ANSWER_RECORD: &str = "the readings your answer was given with were";

/// What is said of lights skipped earlier (ADR 0070).
const PLANNED_AGAIN: &str = "lights skipped earlier are planned again";

/// What is said of a Stop to one of the two. Nothing is claimed to have
/// stopped unless it answered that it did.
fn stop_text(who: &str, outcome: &Outcome) -> String {
    match outcome {
        Outcome::Done => format!("Stop: {who} answered that it stopped"),
        Outcome::Refused(why) | Outcome::Failed(why) | Outcome::Unknown(why) => format!(
            "Stop: {who} is NOT known to have stopped ({why}); check it and stop it by hand"
        ),
    }
}

/// What the operator is told with a question about the mount or PHD2.
fn question_text(question: &Question, mount: &Mount, lost: Option<&Pause>) -> String {
    match question {
        Question::Connect(_) => "the mount's driver is not connected. Look at the mount; \
             confirming connects it. What connecting does to tracking is not verified."
            .to_owned(),
        Question::State(prompt) => {
            let report = mount.report();
            let said = |text: Option<String>| text.unwrap_or_else(|| "unknown".to_owned());
            let mut text = format!(
                "the mount's state is unknown. Look at the mount: it reports tracking {}, park \
                 {}, pier side {}, position {}. Confirming says it is as reported.",
                said(reported(&report.tracking)),
                said(reported(&report.park)),
                said(reported(&report.pier_side)),
                said(reported(&report.position)),
            );
            let sync = prompt.sync();
            if !sync.is_clear() {
                let delta: Vec<String> = sync
                    .delta
                    .iter()
                    .map(|one| format!("{}={}", one.name, one.value))
                    .collect();
                text.push_str(&format!(
                    " The driver holds {} sync points and the delta {}, which confirming \
                     acknowledges.",
                    sync.points,
                    delta.join(" ")
                ));
            }
            let ended = mount.gate().cutoff_report();
            if let Some(cut) = ended.filter(|cut| cut.tracking_off != TrackingOff::Pending) {
                text.push_str(&format!(
                    " Earlier, {cut}. Confirming a mount that does not track lets it be moved \
                     again; confirming one that tracks does not."
                ));
            }
            text
        }
        Question::StandDown(prompt) => stand_down_text(prompt),
        Question::GuiderConnect(_) => {
            let expected = &mount.setup.expected;
            format!(
                "confirm that PHD2's equipment may be connected with the profile {}: camera {}, \
                 guiding {}. What it has is checked against the configuration.",
                expected.profile, expected.camera, expected.mount
            )
        }
        Question::Guiding(_) => "confirm that guide commands may be sent on this connection to \
             PHD2. Look at PHD2 first: what it has been doing is not known."
            .to_owned(),
        Question::DitherScale(_) => "confirm that the Dither Scale of PHD2's profile is 1: \
             without that nothing is dithered."
            .to_owned(),
        Question::GuiderRecovery(_) => format!(
            "{}. Confirming says guiding may be started again.",
            lost.map_or_else(|| "guiding is lost".to_owned(), ToString::to_string)
        ),
    }
}

fn stand_down_text(prompt: &StandDownPrompt) -> String {
    format!(
        "{}. The mount reports that it is stopped. Look at it: confirming lets it be moved \
         again, and a new tracking cutoff is timed for what it does next.",
        prompt.cut()
    )
}

fn not_stood_down(why: NoStandDown) -> String {
    format!("the tracking cutoff was not stood down: {why}")
}

/// A reading's report in words: `None` if there is none.
fn reported<T: InWords>(reading: &Reading<T>) -> Option<String> {
    match reading {
        Reading::Unknown(_) => None,
        Reading::Busy(last) => Some(format!("busy ({})", words(last.described()))),
        Reading::Alert(last) => Some(format!("in alert ({})", words(last.described()))),
        Reading::Settled(_) => reading.settled().map(InWords::in_words),
    }
}

fn words(last: Option<String>) -> String {
    last.unwrap_or_else(|| "nothing reported".to_owned())
}

/// The pauses on which the flip is offered once no other question is open
/// (ADR 0011, ADR 0083). The gate's preconditions decide whether it is.
fn offers_flip(kind: &str) -> bool {
    matches!(kind, "no_room" | "flip_needed" | "guider_lost")
}

fn pause_kind(pause: &Pause) -> &'static str {
    match pause {
        Pause::Stopped => "stopped",
        Pause::NeedsCover { .. } => "needs_cover",
        Pause::NeedsUncover { .. } => "needs_uncover",
        Pause::CoolingTimedOut { .. } => "cooling_timed_out",
        Pause::Refused(_) => "refused",
        Pause::NoRoom(_) => "no_room",
        Pause::SecondSideLimit(_) => "second_side_limit",
        Pause::PathStopped(_) => "path_stopped",
        Pause::DevicesChanged(_) => "devices_changed",
        Pause::NeedsAttention(_) => "needs_attention",
        Pause::NeedsApproval { .. } => "needs_approval",
        Pause::SyncData(_) => "sync_data",
        Pause::NotCentered(_) => "not_centered",
        Pause::FlipNeeded(_) => "flip_needed",
        Pause::FlipFailed(_) => "flip_failed",
        Pause::NotTracking(_) => "not_tracking",
        Pause::GuiderLost(_) => "guider_lost",
        Pause::RecalibrationOffered(_) => "recalibration_offered",
    }
}

/// Refuses a plan the rig cannot run: without a mount, one that asks for
/// pointing or dithering, whose frames would be taken wherever the mount
/// happens to be; with one, a light with no position to point at.
fn servable(plan: &Plan, mounted: bool) -> Result<(), String> {
    let frames: u64 = plan.blocks.iter().map(|b| u64::from(b.count())).sum();
    if frames > MOST_FRAMES {
        return Err(format!(
            "the plan has {frames} frames; the most is {MOST_FRAMES}"
        ));
    }
    for (index, block) in plan.blocks.iter().enumerate() {
        let Block::Light {
            position,
            dither_every,
            ..
        } = block
        else {
            continue;
        };
        if mounted && position.is_none() {
            return Err(format!(
                "block {} gives its target no position, so it cannot be pointed at",
                index + 1
            ));
        }
        if !mounted && (position.is_some() || *dither_every > 0) {
            return Err(format!(
                "block {} asks for a position or a dither, and no mount is configured",
                index + 1
            ));
        }
    }
    Ok(())
}

/// The configuration a session needs, or what is missing, by key.
fn ready_to_start(config: &Config) -> Result<StepDeadlines, String> {
    if config.camera.is_none() {
        return Err("no camera is configured".to_owned());
    }
    config.step_deadlines().map_err(|error| error.to_string())
}

/// The sessions in the data root. An entry that cannot be read fails the
/// listing: a partial list must not pass for the whole one.
pub(crate) fn read_sessions(root: PathBuf) -> io::Result<Vec<String>> {
    session_names(std::fs::read_dir(root)?.map(|entry| entry.map(|entry| entry.file_name())))
}

/// The names among `entries` that are session IDs, sorted. Other names are
/// not sessions; an entry that is an error is not skipped.
fn session_names(
    entries: impl Iterator<Item = io::Result<std::ffi::OsString>>,
) -> io::Result<Vec<String>> {
    let mut found = Vec::new();
    for entry in entries {
        if let Ok(name) = entry?.into_string()
            && name.parse::<SessionId>().is_ok()
        {
            found.push(name);
        }
    }
    found.sort();
    Ok(found)
}

/// Lists them on a thread of their own, so that the core's task can wait for
/// it beside a Stop, and no longer than `limit`. A listing that is given up,
/// as on a hung disk, leaves its thread waiting and what it may still find is
/// dropped. The thread is not one of the runtime's, which would wait for it
/// at its end (ADR 0091).
fn sessions(
    lister: &Lister,
    config: &Config,
    limit: Duration,
) -> impl Future<Output = Result<Vec<String>, String>> + use<> {
    let (lister, root) = (lister.clone(), config.data_root.clone());
    let (done, listed) = oneshot::channel();
    let spawned = thread::Builder::new()
        .name("listing".into())
        .spawn(move || done.send(lister(root)));
    async move {
        spawned.map_err(|error| error.to_string())?;
        match timeout(limit, listed).await {
            Ok(Ok(found)) => found.map_err(|error| error.to_string()),
            Ok(Err(_)) => Err("the listing ended without an answer".to_owned()),
            Err(_) => Err(format!(
                "the data root did not answer within {} s",
                limit.as_secs()
            )),
        }
    }
}

/// Keeps the answer logs of the most recent runs (ADR 0080).
fn prune(root: PathBuf, run: String) -> io::Result<usize> {
    answers::prune(&Disk, &root, KEEP_RUNS, &run)
}

/// Waits until the data root's lock is free.
async fn unlocked(root: &std::path::Path, files: &Files) -> Result<(), String> {
    let until = Instant::now() + LOCK_WAIT;
    loop {
        let (path, files) = (root.to_owned(), files());
        let free = on_own_thread(move || files.lock(&path).map(drop))
            .await
            .ok_or("the data root's lock could not be looked at")?;
        match free {
            Ok(()) => return Ok(()),
            Err(error) if Instant::now() >= until => return Err(error.to_string()),
            Err(_) => sleep(Duration::from_millis(20)).await,
        }
    }
}

/// The real disk and clock, for a journal that a shutdown waits for.
fn recording(writers: Writers) -> Environment {
    Environment {
        writers,
        ..Environment::default()
    }
}

fn new_id() -> Result<SessionId, String> {
    let text = utc(SystemTime::now()).ok_or("the time is not known")?;
    let part = |from: usize, to: usize| text.get(from..to).and_then(|t| t.parse::<u16>().ok());
    let small = |from, to| part(from, to).and_then(|n| u8::try_from(n).ok());
    let start = (|| {
        UtcSecond::new(
            part(0, 4)?,
            small(5, 7)?,
            small(8, 10)?,
            small(11, 13)?,
            small(14, 16)?,
            small(17, 19)?,
        )
    })()
    .ok_or("the time is not known")?;
    let mut random = [0; 3];
    getrandom::fill(&mut random).map_err(|error| format!("no random bytes: {error}"))?;
    Ok(SessionId::new(start, random))
}

/// Puts what the operator chose into the record of their answer.
fn chose(answered: &mut Entry, with: Choice) {
    if let Entry::OperatorAnswered { choice, .. } = answered {
        *choice = Some(with);
    }
}

/// What appends `answered`, if there is one, to the journal it is given
/// ([`Engine::noting`]).
fn noting(
    news: UnboundedSender<News>,
    answered: Option<Entry>,
) -> impl FnOnce(&Journal) + Send + use<> {
    move |journal| {
        if let Some(answered) = answered {
            write_answer(news, journal, answered, None);
        }
    }
}

/// Submits `answered` to `journal`. The record's time is `given` where the
/// answer was given before now, and the time of writing otherwise.
fn write_answer(
    news: UnboundedSender<News>,
    journal: &Journal,
    answered: Entry,
    given: Option<SystemTime>,
) {
    let what = match answered {
        Entry::LightsSkipped { .. } => "the skip of the lights was",
        _ => ANSWER_RECORD,
    };
    let command_id = match &answered {
        Entry::OperatorAnswered { command_id, .. } => Some(command_id.clone()),
        _ => None,
    };
    let session = journal.session();
    let answers = journal.written_answers();
    let written = match given {
        // A clock set back since gives the time of writing.
        Some(given) => journal.append_noticed(answered, given.elapsed().unwrap_or_default()),
        None => journal.append(answered),
    };
    tokio::spawn(async move {
        if let Err(error) = written.await {
            let _ = news.send(News::NotRecorded(what, error.to_string()));
        } else if let Some(record) = command_id.and_then(|id| answers.of(&id)) {
            let _ = news.send(News::Answered(session, Box::new(record)));
        }
    });
}

/// A reading of a device that was never read.
fn never<T>() -> RecordedReading<T> {
    RecordedReading::Unknown {
        why: Why::NeverReported.into(),
    }
}

/// The record of what the devices reported. Only what is named here is kept:
/// no serial number, name, profile, mount position or sidereal time (ADRs 0064
/// and 0068).
fn record_of(
    mount: Option<MountReport>,
    camera: Option<CameraReport>,
    wheel: Option<Option<FilterWheelReport>>,
    guider: Option<GuiderReport>,
) -> Readings {
    let number = |n: &f64| *n;
    Readings {
        mount: mount.map(|report| MountReadings {
            connection: RecordedReading::of(&report.connection, |&v| v.into()),
            tracking: RecordedReading::of(&report.tracking, |&v| v.into()),
            park: RecordedReading::of(&report.park, |&v| v.into()),
            pier_side: RecordedReading::of(&report.pier_side, |&v| v.into()),
            // Never kept: with the record's time and a known pose, it gives
            // the site's latitude or longitude (ADR 0068).
            position: None,
            sync_points: RecordedReading::of(&report.sync_points, |&n| n),
            // Its last report, in words, would hold the driver's names.
            sync_delta: RecordedReading::of_without_last(&report.sync_delta, |delta| {
                delta.iter().map(|one| one.value).collect()
            }),
        }),
        camera: camera.map_or_else(
            || CameraReadings {
                connection: never(),
                cooler: never(),
                temperature_celsius: never(),
                exposure_seconds: never(),
            },
            |report| CameraReadings {
                connection: RecordedReading::of(&report.connection, |&v| v.into()),
                cooler: RecordedReading::of(&report.cooler, |&v| v.into()),
                temperature_celsius: RecordedReading::of(&report.temperature_celsius, number),
                exposure_seconds: RecordedReading::of(&report.exposure_seconds, number),
            },
        ),
        filter_wheel: wheel.map(|report| {
            report.map_or_else(
                || WheelReadings {
                    connection: never(),
                    slot: never(),
                },
                |report| WheelReadings {
                    connection: RecordedReading::of(&report.connection, |&v| v.into()),
                    slot: RecordedReading::of(&report.slot, |&n| n),
                },
            )
        }),
        guider: guider.map(|report| GuiderReadings {
            state: RecordedReading::of(&report.state, |&v| v.into()),
            equipment: RecordedReading::of(&report.equipment, |&v| v.into()),
        }),
    }
}

/// Refuses, before there is a session, a start whose camera, wheel or mount
/// the INDI server does not list by the end of its connect deadline, in the
/// words the session would stop with. It also refuses a plan as
/// [`check_imaging`] says. It sends no device command and has no session to
/// record one in.
async fn check_connected(
    config: &Config,
    deadlines: StepDeadlines,
    plan: &Plan,
    id: SessionId,
    mount: Option<&MountSetup>,
) -> Result<(), String> {
    let Some(camera) = &config.camera else {
        return Ok(());
    };
    // Its handles are dropped: it can command nothing.
    let (client, _) = Client::new(config.indi_address);
    if client.connect(deadlines.camera_connect).await.is_err() {
        return Ok(());
    }
    check_imaging(&client, config, camera, deadlines, plan, id).await?;
    if let Some(setup) = mount {
        mounted::check_listed(&client, setup).await?;
    }
    Ok(())
}

/// Refuses a plan, in the words [`Sequence::new`] uses, if the camera and
/// the wheel already report that they are connected and are the assigned
/// ones. Refuses a camera or wheel that is not listed, in the role check's
/// words. Otherwise it refuses nothing: the session connects the devices and
/// checks the plan then.
async fn check_imaging(
    client: &Client,
    config: &Config,
    camera: &Device,
    deadlines: StepDeadlines,
    plan: &Plan,
    id: SessionId,
) -> Result<(), String> {
    let wheel = if config.no_filter_wheel {
        None
    } else {
        let (Some(wheel), Some(wheel_deadlines)) = (&config.filter_wheel, deadlines.wheel) else {
            return Ok(());
        };
        if wheel.device == camera.device {
            return Ok(());
        }
        Some((wheel, wheel_deadlines.connect))
    };
    let (serial, within) = (camera.serial.as_ref(), deadlines.camera_connect);
    let role = ImagingRole::Camera;
    let read = reads_as_assigned(client, &camera.device, role, serial, within).await;
    if !read.map_err(|stop| stop.to_string())? {
        // The wheel is only looked for: it may be read once the camera is
        // connected.
        if let Some((wheel, within)) = wheel {
            let role = ImagingRole::FilterWheel;
            let listed = read_listed(client, &wheel.device, role, within).await;
            listed.map_err(|stop| stop.to_string())?;
        }
        return Ok(());
    }
    let wheel = if let Some((wheel, within)) = wheel {
        let (serial, role) = (wheel.serial.as_ref(), ImagingRole::FilterWheel);
        let read = reads_as_assigned(client, &wheel.device, role, serial, within).await;
        if !read.map_err(|stop| stop.to_string())? {
            return Ok(());
        }
        let report = IndiFilterWheelStatus::new(client.clone(), &wheel.device).report();
        if !plan.slots().is_empty() && report.slot_names.settled().is_none() {
            return Ok(());
        }
        Some(report)
    } else {
        None
    };
    let camera = IndiCameraStatus::new(client.clone(), &camera.device).report();
    check_new_session(plan, id, &camera, wheel.as_ref()).map_err(|error| error.to_string())
}

/// Connects the devices of the configuration, through their role checks, and
/// waits for what a capture reads of them.
async fn connect(
    config: &Config,
    deadlines: StepDeadlines,
    session: &crate::wiring::Session,
) -> Result<Connected, String> {
    let connected = match deadlines.devices() {
        Some(devices) => connect_devices(config, devices, session)
            .await
            .map(Connected::WithWheel),
        None => connect_camera(config, deadlines.camera(), session)
            .await
            .map(Connected::CameraOnly),
    }
    .map_err(|error| error.to_string())?;
    // A reading that has not come by then is left unknown, and the sequence
    // says what it cannot do without it.
    let sources = Sources::new(config, connected.client());
    let until = Instant::now() + deadlines.camera_connect;
    while Instant::now() < until {
        let camera = sources.camera.as_ref().map(IndiCameraStatus::report);
        let camera = camera.is_some_and(|report| {
            report.size.settled().is_some() && report.exposure_seconds.settled().is_some()
        });
        let wheel = sources.wheel.as_ref().map(IndiFilterWheelStatus::report);
        let wheel = wheel.is_none_or(|report| {
            report.slot.settled().is_some() && report.slot_names.settled().is_some()
        });
        let mount = sources.mount.as_ref().map(MountStatus::report);
        let mount = mount.is_none_or(|report| !matches!(report.connection, Reading::Unknown(_)));
        if camera && wheel && mount {
            break;
        }
        sleep(Duration::from_millis(20)).await;
    }
    Ok(connected)
}

/// Makes the sequence's progress something the snapshot can read.
fn watched(sequence: &mut Seq) -> watch::Receiver<Progress> {
    let (progress, frames) = watch::channel(Progress {
        frames: sequence.frame_states(),
        current: None,
    });
    sequence.observe(move |now| {
        progress.send_replace(now);
    });
    frames
}

/// Connects the devices of `session`, claims the mount and PHD2 if there is
/// one, and makes the sequence: new, or resumed with `report`.
async fn assemble(
    config: Arc<Config>,
    deadlines: StepDeadlines,
    session: crate::wiring::Session,
    plan: Plan,
    mount: Option<WithMount>,
    previews: Previews,
) -> Result<Opened, String> {
    let id = session.journal.session();
    // A session on disk is resumed with what reconcile found.
    let report = session.report.clone();
    let mut notes = Vec::new();
    let mut planned_again = 0;
    let recorded = session.plan.clone();
    let lights = plan.blocks.iter().any(|b| matches!(b, Block::Light { .. }));
    let dithers = plan
        .blocks
        .iter()
        .any(|b| matches!(b, Block::Light { dither_every, .. } if *dither_every > 0));
    let connected = connect(&config, deadlines, &session).await?;
    let client = connected.client().clone();
    notes.extend_from_slice(connected.warnings());
    let unclaimed = session.unclaimed.clone();
    let mut pointed = None;
    if let Some(with) = mount {
        let mount = mounted::attach(
            &config,
            with.setup,
            with.meridian,
            Some(session.journal.clone()),
            with.support,
            with.news,
        )
        .await?;
        notes.extend(mount.phd2.record_warning());
        let centering = centering(&session).map_err(|error| error.to_string())?;
        pointed = Some((Arc::new(mount), centering));
    }
    // After the role checks, as the sequence asks.
    let events = client.device_events();
    let mut capture = capture_either(session, connected);
    // Each saved frame is handed to the preview thread, which reads the
    // committed file; nothing here waits for it.
    let folder = config.data_root.join(id.to_string());
    capture
        .on_saved(move |saved| previews.submit(saved.frame.to_string(), folder.join(&saved.path)));
    let mut pointing = None;
    let mut mount = None;
    if let Some((claimed, centering)) = pointed {
        let solver = start_solver(&config.solver, capture.camera()).await;
        if let Availability::Unavailable { reason } = solver.availability() {
            notes.push(format!("the plate solver is not available: {reason}"));
        }
        let recorded = report.as_ref().and_then(|report| report.centered.clone());
        pointing = Some(
            claimed
                .pointing(&config, solver, centering)
                .with_recorded(recorded),
        );
        mount = Some(claimed);
    }
    let wait = deadlines.cooling_wait;
    let sequence = match &report {
        None => Sequence::new(capture, plan, id, TokioTimer, wait),
        Some(report) => Sequence::resume(capture, plan, id, TokioTimer, wait, report),
    };
    let mut sequence = sequence
        .and_then(|sequence| sequence.with_pointing(pointing))
        .map_err(|error| error.to_string())?;
    if let Some(report) = &report {
        // A skip lasted only as long as the sequence then open (ADR 0056).
        planned_again = sequence
            .frame_states()
            .iter()
            .filter(|(frame, state)| {
                matches!(state, FrameState::NotTaken { .. })
                    && report.skipped_lights.contains(frame)
            })
            .count();
        if planned_again > 0 {
            notes.push(format!("{PLANNED_AGAIN}: {planned_again}"));
        }
    }
    let frames = watched(&mut sequence);
    Ok(Opened {
        live: Live {
            sequence,
            events,
            lights,
            dithers,
        },
        session: id,
        plan: recorded,
        sources: Sources::new(&config, &client),
        unclaimed,
        frames,
        notes,
        planned_again,
        answers: report
            .map(|report| report.answers.clone())
            .unwrap_or_default(),
        mount,
    })
}

async fn open_new(
    config: Arc<Config>,
    deadlines: StepDeadlines,
    run: String,
    plan: Plan,
    mount: Option<WithMount>,
    on: OnDisk,
    previews: Previews,
) -> Result<Opened, String> {
    let OnDisk {
        journal: environment,
        files,
    } = on;
    unlocked(&config.data_root, &files).await?;
    let id = new_id()?;
    // Before the session folder is made, so that a start refused here leaves
    // none.
    let setup = mount.as_ref().map(|with| &with.setup);
    check_connected(&config, deadlines, &plan, id, setup).await?;
    let start = SessionStart {
        plan: plan.to_json(),
        frames: plan.shots(id).iter().map(|(_, shot)| shot.frame).collect(),
    };
    let session = new_session(
        config.data_root.clone(),
        id,
        run,
        start,
        environment,
        files(),
    )
    .await
    .map_err(|error| error.to_string())?;
    // The core's task may be the last to hold it, and a Stop must not stand
    // still with it while a stalled disk is written to.
    session.journal.drop_without_waiting();
    if let Some(with) = &mount {
        noting(with.news.clone(), with.answered.clone())(&session.journal);
    }
    assemble(config, deadlines, session, plan, mount, previews).await
}

async fn open_existing(
    config: Arc<Config>,
    deadlines: StepDeadlines,
    run: String,
    (id, connect): (SessionId, bool),
    mount: Option<WithMount>,
    on: OnDisk,
    previews: Previews,
) -> Result<Reopened, String> {
    let OnDisk {
        journal: environment,
        files,
    } = on;
    unlocked(&config.data_root, &files).await?;
    let answered = mount
        .as_ref()
        .map(|with| noting(with.news.clone(), with.answered.clone()));
    let opened = open_session(
        config.data_root.clone(),
        id,
        run,
        environment,
        files(),
        move |journal| {
            if let Some(note) = answered {
                note(journal);
            }
        },
    )
    .await;
    let session = match opened {
        Ok(session) => session,
        Err(SessionError::Stopped {
            report,
            repaired,
            plan,
            frames,
        }) => {
            let notes = notes(&report, repaired.is_some());
            return Ok(Reopened::Stops {
                report,
                plan,
                frames,
                notes,
            });
        }
        Err(error) => return Err(error.to_string()),
    };
    // As for a new session.
    session.journal.drop_without_waiting();
    let plan = Plan::from_json(&session.plan).map_err(|error| error.to_string())?;
    servable(&plan, config.mount.is_some())?;
    let report = session.report.as_ref().ok_or("the session has no report")?;
    let mut said = notes(report, session.repaired.is_some());
    if !connect && let Some(which) = would_connect(&config, deadlines).await {
        return Ok(Reopened::Waiting {
            report: Box::new(report.clone()),
            frames: plan.shots(id).iter().map(|(_, shot)| shot.frame).collect(),
            plan: session.plan.clone(),
            notes: said,
            which,
        });
    }
    let mut opened = assemble(config, deadlines, session, plan, mount, previews).await?;
    said.append(&mut opened.notes);
    opened.notes = said;
    Ok(Reopened::Ready(Box::new(opened)))
}

/// Which of the camera and the wheel, in words, are not read as connected
/// and the assigned device, so that their role check could connect or
/// disconnect them, including one that cannot be read. It only looks:
/// nothing is sent. `None` only where every device reads as such.
async fn would_connect(config: &Config, deadlines: StepDeadlines) -> Option<String> {
    let camera = config.camera.as_ref()?;
    let (client, _) = Client::new(config.indi_address);
    if client.connect(deadlines.camera_connect).await.is_err() {
        // Not read, so not known to need no command: the server may answer
        // by the time the devices are connected.
        return Some("the INDI server did not answer, so the devices are".to_owned());
    }
    let mut roles = vec![(
        "the camera",
        &camera.device,
        ImagingRole::Camera,
        camera.serial.as_ref(),
    )];
    if let (false, Some(wheel)) = (config.no_filter_wheel, &config.filter_wheel)
        && wheel.device != camera.device
    {
        roles.push((
            "the filter wheel",
            &wheel.device,
            ImagingRole::FilterWheel,
            wheel.serial.as_ref(),
        ));
    }
    let mut which = Vec::new();
    for (name, device, role, serial) in roles {
        let within = deadlines.camera_connect;
        // Not listed within the time: one listed later could be connected by
        // the role check, so it waits for Resume too.
        if !matches!(
            read_listed(&client, device, role, within).await,
            Ok(Some(_))
        ) {
            which.push(name);
            continue;
        }
        // Read only: true where it is connected and is the assigned device.
        let fine = reads_as_assigned(&client, device, role, serial, within).await;
        if !matches!(fine, Ok(true)) {
            which.push(name);
        }
    }
    match which.as_slice() {
        [] => None,
        [one] => Some(format!("{one} is")),
        _ => Some(format!("{} are", which.join(" and "))),
    }
}

/// What reconcile found that the operator is told, on every open.
///
/// An unclaimed `.fits` file that no record names is routine (the core writes
/// none for an image it kept whole, ADR 0058), so those are one count. Every
/// other file set aside is named. The pause reason comes after the files:
/// the state holds [`MESSAGES`], and the oldest go first.
fn notes(report: &Report, repaired: bool) -> Vec<String> {
    let mut notes = Vec::new();
    if repaired {
        notes.push("an unfinished journal record was repaired".to_owned());
    }
    notes.extend(
        report
            .set_aside
            .iter()
            .filter(|path| path.starts_with("quarantine/"))
            .map(|path| format!("set aside: {path}")),
    );
    let (routine, named): (Vec<_>, Vec<_>) = report
        .unclaimed
        .iter()
        .partition(|file| file.journal == InJournal::NoRecord && file.path.ends_with(".fits"));
    notes.extend(named.iter().map(ToString::to_string));
    match routine.len() {
        0 => {}
        1 => notes.push(
            "1 file under unclaimed/ is kept; it does not count as a saved frame.".to_owned(),
        ),
        count => notes.push(format!(
            "{count} files under unclaimed/ are kept; none counts as a saved frame."
        )),
    }
    notes.extend(report.last_pause.iter().map(ToString::to_string));
    // The latest only: the messages are few, and the journal has them all.
    notes.extend(report.answers.last().map(ToString::to_string));
    notes
}

#[cfg(test)]
mod tests {
    use postvorta_model::{
        Axis, Degrees, Hours, IdleOrOk, NamedNumber, OfDate, Park, Shown, Tracking,
    };
    use postvorta_store::reconcile::{Cover, PauseRecord, UnclaimedFile};
    use postvorta_testkit::indi::{CAMERA, FakeIndiServer};

    use super::*;
    use crate::data_root::{Around, Wrapped};

    /// Issue #559: a save that returns within the limit is the answer; one
    /// given up is reported to `late` when it does return.
    #[test]
    fn a_calibration_save_given_up_is_reported_when_it_returns() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async {
            let (late, told) = std::sync::mpsc::channel();
            let unasked = late.clone();
            let saved = save_within(
                DISK_LIMIT,
                || Err("disk full".to_owned()),
                move |result| unasked.send(result).unwrap(),
            );
            assert_eq!(saved.await, Err("disk full".to_owned()));

            for ends in [Ok(()), Err("disk full".to_owned())] {
                let (release, held) = std::sync::mpsc::channel();
                let late = late.clone();
                let why = save_within(
                    Duration::from_millis(50),
                    move || held.recv().unwrap(),
                    move |result| late.send(result).unwrap(),
                )
                .await
                .unwrap_err();
                assert!(why.contains("whether it was saved is not known"), "{why}");
                assert!(told.try_recv().is_err());
                release.send(ends.clone()).unwrap();
                assert_eq!(told.recv_timeout(Duration::from_secs(10)), Ok(ends));
            }
        });
    }

    /// Issue #559: the question left open by a save given up is withdrawn once
    /// that save has recorded the calibration; no other question is.
    #[test]
    fn only_the_question_about_the_calibration_is_withdrawn() {
        let mut view = View::empty();
        view.ask(Ask::DevicesChanged, "devices");
        view.withdraw_calibration_check();
        assert!(view.prompt.is_some());
        view.ask(Ask::CalibrationSide(PierSide::West), "check");
        view.withdraw_calibration_check();
        assert!(view.prompt.is_none());
    }

    /// Issue #300: an entry the listing cannot read fails it, so a partial
    /// list is not taken for the whole.
    #[test]
    fn a_listing_with_an_unreadable_entry_fails_and_names_what_is_not_a_session_are_skipped() {
        let id = SessionId::new(UtcSecond::new(2026, 1, 2, 3, 4, 5).unwrap(), [1, 2, 3]);
        let name = id.to_string();
        let entry = |text: &str| Ok(std::ffi::OsString::from(text));
        let listed = session_names([entry("notes.txt"), entry(&name)].into_iter()).unwrap();
        assert_eq!(listed, vec![name.clone()]);
        let unreadable = io::Error::new(io::ErrorKind::PermissionDenied, "entry unreadable");
        let failed = session_names([entry(&name), Err(unreadable)].into_iter());
        assert_eq!(failed.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }

    /// Issue #421: the unclaimed `.fits` files that no record names are one
    /// count; every other file set aside is named; and the pause reason comes
    /// after them, where they cannot push it out of the messages.
    #[test]
    fn files_set_aside_are_counted_when_routine_and_named_when_not() {
        let unclaimed = |name: &str, reason: Option<&str>| UnclaimedFile {
            path: format!("unclaimed/{name}"),
            journal: reason.map_or(InJournal::NoRecord, |reason| InJournal::NotKept {
                reason: reason.to_owned(),
            }),
        };
        let report = |quarantined: &[&str], unclaimed: Vec<UnclaimedFile>| Report {
            frames: Vec::new(),
            problems: Vec::new(),
            accepted: Vec::new(),
            unknown_steps: Vec::new(),
            set_aside: quarantined
                .iter()
                .map(|name| format!("quarantine/{name}"))
                .chain(unclaimed.iter().map(|file| file.path.clone()))
                .collect(),
            unclaimed,
            name_disagreements: Vec::new(),
            torn_journals: Vec::new(),
            last_pause: Some(PauseRecord {
                at: "2026-01-01T00:00:00Z".to_owned(),
                reason: "the cover".to_owned(),
            }),
            cover: Cover::default(),
            light_sides: Vec::new(),
            centered: None,
            stopped_during: std::collections::BTreeSet::new(),
            answers: Vec::new(),
            skipped_lights: std::collections::BTreeSet::new(),
        };
        let paused = "The sequence last paused at 2026-01-01T00:00:00Z: the cover";

        let not_whole = unclaimed("image-0002.fits", Some("the sync failed"));
        let part = unclaimed("image-0003.part", None);
        let all = report(
            &["x.fits", "y.part"],
            vec![
                unclaimed("image-0001.fits", None),
                not_whole.clone(),
                part.clone(),
                unclaimed("image-0004.fits", None),
            ],
        );
        assert_eq!(
            notes(&all, true),
            [
                "an unfinished journal record was repaired",
                "set aside: quarantine/x.fits",
                "set aside: quarantine/y.part",
                &not_whole.to_string(),
                &part.to_string(),
                "2 files under unclaimed/ are kept; none counts as a saved frame.",
                paused,
            ]
        );

        let one = report(&[], vec![unclaimed("image-0001.fits", None)]);
        assert_eq!(
            notes(&one, false),
            [
                "1 file under unclaimed/ is kept; it does not count as a saved frame.",
                paused,
            ]
        );
        assert_eq!(notes(&report(&[], Vec::new()), false), [paused]);
    }

    /// The names in a driver's sync data are its own text, which may name
    /// anything: the record holds none, whatever the reading's state (ADR
    /// 0064).
    #[test]
    fn the_record_holds_no_name_a_driver_gives_the_sync_data() {
        let named = || {
            Shown::last(vec![NamedNumber {
                name: "EXAMPLE-SERIAL-0001".to_owned(),
                value: 0.25,
            }])
        };
        let readings = [
            (Reading::Busy(named()), json!({"state": "busy"})),
            (Reading::Alert(named()), json!({"state": "alert"})),
            (
                Reading::reported(
                    vec![NamedNumber {
                        name: "EXAMPLE-SERIAL-0001".to_owned(),
                        value: 0.25,
                    }],
                    IdleOrOk::Ok,
                ),
                json!({"state": "settled", "property": "ok", "value": [0.25]}),
            ),
        ];
        for (sync_delta, expected) in readings {
            let report = MountReport {
                sync_delta,
                ..unread_mount()
            };
            let record = record_of(Some(report), None, None, None);
            let mount = record.mount.as_ref().unwrap();
            assert_eq!(serde_json::to_value(&mount.sync_delta).unwrap(), expected);
            let whole = serde_json::to_string(&record).unwrap();
            assert!(!whole.contains("EXAMPLE-SERIAL-0001"), "{whole}");
        }
    }

    /// No record holds the mount's position, whatever the mount reports: with
    /// the record's time and a known pose it gives the site's latitude or
    /// longitude (ADR 0068).
    #[test]
    fn the_record_holds_no_position_of_the_mount() {
        fn settled<T>(value: T) -> Reading<T> {
            Reading::reported(value, IdleOrOk::Ok)
        }
        let pose = || OfDate::new(Hours::new(5.25).unwrap(), Degrees::new(37.5).unwrap()).unwrap();
        let trackings = [
            settled(Tracking::On),
            settled(Tracking::Off),
            Reading::Busy(Shown::last(Tracking::On)),
            Reading::Alert(Shown::last(Tracking::On)),
            Reading::Unknown(Why::ConnectionLost),
        ];
        for tracking in trackings {
            for park in [settled(Park::Unparked), settled(Park::Parked)] {
                let positions = [
                    settled(pose()),
                    // Its last report, in words, would hold the position too.
                    Reading::Busy(Shown::last(pose())),
                    Reading::Alert(Shown::last(pose())),
                    Reading::Unknown(Why::Stale),
                ];
                for position in positions {
                    let report = MountReport {
                        tracking: tracking.clone(),
                        park: park.clone(),
                        position,
                        ..unread_mount()
                    };
                    let record = record_of(Some(report), None, None, None);
                    let mount = record.mount.as_ref().unwrap();
                    assert_eq!(mount.position, None, "{record:?}");
                }
            }
        }
    }

    fn unread_mount() -> MountReport {
        fn unread<T>() -> Reading<T> {
            Reading::Unknown(Why::NeverReported)
        }
        let axis = || Axis {
            initialized: unread(),
            motor: unread(),
        };
        MountReport {
            connection: unread(),
            connection_losses: 0,
            park: unread(),
            tracking: unread(),
            ra_axis: axis(),
            dec_axis: axis(),
            pier_side: unread(),
            position: unread(),
            sidereal_time: unread(),
            target_pier_side: unread(),
            on_coord_set: unread(),
            sync_points: unread(),
            sync_delta: unread(),
            guide_ns: unread(),
            guide_we: unread(),
        }
    }

    /// A look at the data root's lock that hangs, as on a hung disk, does
    /// not hold the end of the runtime.
    #[test]
    fn a_hung_look_at_the_data_roots_lock_does_not_hold_the_end_of_the_runtime() {
        let looking = Arc::new(AtomicBool::new(false));
        let files: Files = {
            let looking = looking.clone();
            Arc::new(move || {
                Box::new(Wrapped {
                    inner: Box::new(Disk) as Box<dyn FileSystem>,
                    around: HungLock(looking.clone()),
                })
            })
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            tokio::spawn(async move { unlocked(&std::env::temp_dir(), &files).await });
            while !looking.load(Ordering::SeqCst) {
                sleep(Duration::from_millis(5)).await;
            }
        });
        let started = std::time::Instant::now();
        drop(runtime);
        let took = started.elapsed();
        assert!(took < Duration::from_secs(3), "{took:?}");
    }

    /// Holds a look at the data root's lock back, and then fails it, so that
    /// no lock file is made.
    #[derive(Clone)]
    struct HungLock(Arc<AtomicBool>);

    impl Around for HungLock {
        type Guard = ();

        fn before(&self, _: &'static str) -> io::Result<()> {
            self.0.store(true, Ordering::SeqCst);
            std::thread::sleep(Duration::from_secs(5));
            Err(io::Error::other("held back"))
        }
    }

    /// The core's task may be the last to hold a session's journal, whose drop
    /// would otherwise wait for the disk and hold a Stop with it.
    #[test]
    fn no_session_of_the_cores_has_a_journal_that_waits_when_dropped() {
        let root =
            std::env::temp_dir().join(format!("postvorta-engine-journal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let indi = FakeIndiServer::start().unwrap();
        indi.set_serial(CAMERA, Some("EXAMPLE-CAMERA-0001"));
        let text = format!(
            "data_root = '{}'\n[indi]\naddress = '{}'\n\
             [camera]\ndevice = '{CAMERA}'\nserial = 'EXAMPLE-CAMERA-0001'\n\
             [filter_wheel]\nnone = true\n\
             [deadlines]\ncamera_connect_seconds = 5\ncamera_command_seconds = 5\n\
             cooler_command_seconds = 5\ncooling_wait_seconds = 5\n\
             exposure_start_seconds = 5\nexposure_download_seconds = 5\n",
            root.display(),
            indi.address(),
        );
        let config = Arc::new(Config::parse(&text).unwrap());
        let deadlines = ready_to_start(&config).unwrap();
        let plan = Plan::from_json(&json!({"cooling": null, "blocks": [
            {"type": "dark", "seconds": 0.05, "count": 1, "gain": 139, "offset": 21},
        ]}))
        .unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let run = "a-run".to_owned();
            let writers = Writers::default();
            let on = |writers| OnDisk {
                journal: recording(writers),
                files: Arc::new(|| Box::new(Disk)),
            };
            let new = open_new(
                config.clone(),
                deadlines,
                run.clone(),
                plan,
                None,
                on(writers.clone()),
                Previews::new(),
            )
            .await;
            let new = new.unwrap();
            assert!(!new.live.sequence.capture().journal().waits_on_drop());
            let id = new.session;
            drop(new);
            let again = open_existing(
                config,
                deadlines,
                run,
                (id, true),
                None,
                on(writers),
                Previews::new(),
            )
            .await;
            let Reopened::Ready(again) = again.unwrap() else {
                panic!("nothing was taken, so nothing stops it");
            };
            assert!(!again.live.sequence.capture().journal().waits_on_drop());
        });
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod flip_offer_tests {
    use super::offers_flip;

    #[test]
    fn the_flip_is_offered_on_the_listed_pauses_and_no_others() {
        for kind in ["no_room", "flip_needed", "guider_lost"] {
            assert!(offers_flip(kind), "{kind}");
        }
        for kind in [
            "not_centered",
            "recalibration_offered",
            "refused",
            "not_tracking",
            "flip_failed",
            "needs_attention",
            "sync_data",
            "path_stopped",
            "stopped",
            "needs_approval",
        ] {
            assert!(!offers_flip(kind), "{kind}");
        }
    }
}
