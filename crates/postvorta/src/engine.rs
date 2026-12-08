//! The core's task: the one owner of the session (ADR 0030;
//! docs/07-architecture.md, sections 4 and 5).
//!
//! Commands reach it through [`crate::commands`] and its state leaves through
//! a `watch` channel, which keeps only the latest snapshot. Nothing here waits
//! for a client. While a sequence runs or a session opens, the task goes on
//! publishing, takes note of Stop and refuses other commands.
//!
//! It runs the linear sequence with the camera and the wheel. It does not
//! connect to the mount or to PHD2, so it sends neither anything.

use std::collections::VecDeque;
use std::pin::pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use postvorta_core::plan::{Block, Plan};
use postvorta_core::sequence::{Ended, Pause, Progress, Sequence, frame_states};
use postvorta_core::stop::Presses;
use postvorta_indi::{Client, DeviceWatch, IndiCamera, IndiCameraStatus, IndiFilterWheelStatus};
use postvorta_model::{DeviceEvent, FrameId, Reading, SessionId, UtcSecond, for_operator};
use postvorta_store::DataLock;
use postvorta_store::commit::Unclaimed;
use postvorta_store::fs::Disk;
use postvorta_store::journal::{
    Disconnectable, Environment, Finding, FindingDecision, RecordedStep, Role, SessionStart, utc,
};
use postvorta_store::reconcile::{Acceptance, Report, Resolution};
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio::time::{Instant, MissedTickBehavior, interval, sleep};

use crate::commands::{Command, Commands, Inbox, Job, Reply};
use crate::config::{Config, StepDeadlines};
use crate::snapshot;
use crate::token;
use crate::wiring::{
    BlockingThreads, Connected, SessionError, TokioTimer, Wheel, accept_finding, capture_either,
    connect_camera, connect_devices, new_session, open_session, resolve_step,
};

/// How often the readings are looked at and a changed state is published. A
/// choice, not a measurement.
const PUBLISH_EVERY: Duration = Duration::from_millis(100);
/// How many messages the state holds (docs/07-architecture.md, section 5).
const MESSAGES: usize = 50;
/// How long the data root's lock is waited for after a session was closed,
/// whose parts are dropped on a thread of their own.
const LOCK_WAIT: Duration = Duration::from_secs(10);

/// The most frames a plan from the interface may have. Every frame is held in
/// memory and sent in every snapshot, so a mistyped count must not be taken.
/// A choice, not a measurement.
const MOST_FRAMES: u64 = 10_000;

/// What the snapshot says of the mount.
const MOUNT_NOTE: &str = "Postvorta is not connected to the mount here: it does not point, guide \
     or stop it, sends it nothing and will not stop its tracking.";

type Seq = Sequence<IndiCamera, Wheel, BlockingThreads, TokioTimer>;

/// A sequence with its devices.
struct Live {
    sequence: Seq,
    events: DeviceWatch,
}

/// What the readings are read from. Neither can command a device.
struct Sources {
    camera: Option<IndiCameraStatus>,
    wheel: Option<IndiFilterWheelStatus>,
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
        }
    }
}

/// What an open question asks for.
#[derive(Clone, Debug, PartialEq)]
enum Ask {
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
            Self::Retake { .. } => "retake",
            Self::Finding { .. } => "finding",
            Self::Step { .. } => "unknown_step",
        }
    }

    /// The command that answers it.
    fn verb(&self) -> &'static str {
        match self {
            Self::Cover { .. } | Self::Uncover { .. } | Self::DevicesChanged => "confirm",
            Self::Retake { .. } | Self::Finding { .. } | Self::Step { .. } => "resolve",
        }
    }

    /// Whether answering it lets the sequence go on, so that a Stop withdraws
    /// it.
    fn runs_on(&self) -> bool {
        !matches!(self, Self::Finding { .. } | Self::Step { .. })
    }
}

/// A question with its one-time ID. A later issue's question is another
/// [`Ask`].
struct Prompt {
    id: String,
    ask: Ask,
    text: String,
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
    /// The sessions in the data root.
    sessions: Vec<String>,
    plan: Value,
    frames: watch::Receiver<Progress>,
    sources: Option<Sources>,
    unclaimed: Option<Unclaimed>,
    pause: Option<(&'static str, String)>,
    prompt: Option<Prompt>,
    messages: VecDeque<(u64, String)>,
    said: u64,
}

fn no_frames() -> watch::Receiver<Progress> {
    watch::channel(Progress {
        frames: Vec::new(),
        current: None,
    })
    .1
}

impl View {
    fn say(&mut self, text: impl Into<String>) {
        self.said += 1;
        let text = for_operator(&text.into());
        self.messages.push_back((self.said, text));
        if self.messages.len() > MESSAGES {
            self.messages.pop_front();
        }
    }

    fn ask(&mut self, ask: Ask, text: impl Into<String>) {
        match token::random() {
            Ok(id) => {
                let text = for_operator(&text.into());
                self.prompt = Some(Prompt { id, ask, text });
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
}

/// What a command that was carried out leaves to be done.
enum Next {
    /// Answer, with these members.
    Answer(Value),
    /// Answer, and run the sequence.
    Run(Value),
}

pub(crate) struct Engine {
    config: Arc<Config>,
    run_id: String,
    commands: Arc<Commands>,
    jobs: tokio::sync::mpsc::Receiver<Job>,
    pressed: watch::Receiver<()>,
    presses: Presses,
    out: watch::Sender<Arc<str>>,
    published: Value,
    revision: u64,
    view: View,
    live: Option<Box<Live>>,
    resolving: Option<Resolving>,
    /// The capture path stopped: nothing more is captured until a restart.
    path_stopped: bool,
}

impl Engine {
    /// The core, and where its snapshots come out. The first is there at
    /// once.
    pub(crate) fn new(
        config: Arc<Config>,
        run_id: String,
        commands: Arc<Commands>,
        inbox: Inbox,
    ) -> (Self, watch::Receiver<Arc<str>>) {
        let (out, snapshots) = watch::channel(Arc::from(""));
        let mut engine = Self {
            config,
            run_id,
            commands,
            jobs: inbox.jobs,
            pressed: inbox.pressed,
            presses: inbox.presses,
            out,
            published: Value::Null,
            revision: 0,
            view: View {
                status: "idle",
                session: None,
                sessions: Vec::new(),
                plan: Value::Null,
                frames: no_frames(),
                sources: None,
                unclaimed: None,
                pause: None,
                prompt: None,
                messages: VecDeque::new(),
                said: 0,
            },
            live: None,
            resolving: None,
            path_stopped: false,
        };
        engine.publish();
        (engine, snapshots)
    }

    /// Takes commands until the server is gone.
    pub(crate) async fn run(mut self) {
        // Waited for here: a command that comes meanwhile waits its turn.
        let listed = sessions(self.config.data_root.clone()).await;
        self.listed(listed);
        let mut tick = interval(PUBLISH_EVERY);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            self.publish();
            tokio::select! {
                biased;
                Ok(()) = self.pressed.changed() => self.on_stop(),
                job = self.jobs.recv() => match job {
                    Some(job) => self.carry_out(job).await,
                    None => return,
                },
                _ = tick.tick() => {}
            }
        }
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
                _ = tick.tick() => self.publish(),
                Some(job) = self.jobs.recv() => self.refuse_busy(job),
            }
        }
    }

    fn refuse_busy(&mut self, job: Job) {
        let (id, command, _, answer) = job.split();
        let why = match command {
            Command::Confirm { .. } | Command::Resolve { .. } => ANSWERED.to_owned(),
            Command::Start { .. } | Command::Resume { .. } => format!(
                "the core is busy: the state is \"{}\"; press Stop first, or wait",
                self.view.status
            ),
        };
        self.commands.finish(&id, answer, Reply::refused(why));
    }

    /// A Stop was pressed. The sequence sees it by itself.
    fn on_stop(&mut self) {
        self.view.say(
            "Stop pressed: nothing more is started, and an exposure under way is finished and \
             saved. Postvorta is not connected to the mount here and sent it nothing.",
        );
        match self.view.status {
            "running" | "starting" => self.view.status = "stopping",
            "paused" => self.view.status = "stopped",
            _ => {}
        }
        if self.view.prompt.as_ref().is_some_and(|p| p.ask.runs_on()) {
            self.view.prompt = None;
        }
        self.publish();
    }

    async fn carry_out(&mut self, job: Job) {
        let (id, command, stops, answer) = job.split();
        let done = match command {
            Command::Start { plan } => self.start(plan, stops).await,
            Command::Resume { session: None } => self.go_on(stops),
            Command::Resume {
                session: Some(session),
            } => self.reopen(session, stops).await,
            Command::Confirm { prompt } => self.confirm(&prompt, stops).await,
            Command::Resolve { prompt, frame } => self.resolve(&id, &prompt, frame, stops).await,
        };
        let (reply, run) = match done {
            Ok(Next::Answer(more)) => (Reply::done(more), false),
            Ok(Next::Run(more)) => (Reply::done(more), true),
            Err(why) => (Reply::refused(why), false),
        };
        if run {
            self.view.status = "running";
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
        if self.path_stopped {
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

    /// Closes what is open. Nothing is sent.
    fn close(&mut self) {
        self.live = None;
        self.resolving = None;
        self.view.status = "idle";
        self.view.session = None;
        self.view.plan = Value::Null;
        self.view.frames = no_frames();
        self.view.sources = None;
        self.view.unclaimed = None;
        self.view.pause = None;
        self.view.prompt = None;
    }

    async fn start(&mut self, plan: Plan, stops: u64) -> Result<Next, String> {
        self.may_begin(stops)?;
        plan.check().map_err(|error| error.to_string())?;
        servable(&plan)?;
        let deadlines = ready_to_start(&self.config)?;
        self.close();
        self.view.status = "starting";
        let config = self.config.clone();
        let run = self.run_id.clone();
        let opened = self.during(open_new(config, deadlines, run, plan)).await;
        let root = self.config.data_root.clone();
        let listed = self.during(sessions(root)).await;
        self.listed(listed);
        match opened {
            Ok(opened) => Ok(Next::Run(self.adopt(opened))),
            Err(why) => {
                self.view.status = "idle";
                self.view.say(format!("the session did not start: {why}"));
                Err(why)
            }
        }
    }

    /// Takes in a session that was opened, and gives the answer's members.
    fn adopt(&mut self, opened: Opened) -> Value {
        let session = opened.session.to_string();
        self.view.session = Some(opened.session);
        self.view.plan = opened.plan;
        self.view.frames = opened.frames;
        self.view.sources = Some(opened.sources);
        self.view.unclaimed = Some(opened.unclaimed);
        for note in opened.notes {
            self.view.say(note);
        }
        self.live = Some(Box::new(opened.live));
        json!({ "session": session })
    }

    /// The paused sequence goes on.
    fn go_on(&mut self, stops: u64) -> Result<Next, String> {
        self.may_begin(stops)?;
        match (&self.live, self.view.status) {
            (Some(_), "paused" | "stopped") => Ok(Next::Run(json!({}))),
            _ => Err("there is no paused sequence to resume".to_owned()),
        }
    }

    async fn reopen(&mut self, session: SessionId, stops: u64) -> Result<Next, String> {
        self.may_begin(stops)?;
        let deadlines = ready_to_start(&self.config)?;
        self.close();
        self.view.status = "starting";
        let config = self.config.clone();
        let run = self.run_id.clone();
        let reopened = self
            .during(open_existing(config, deadlines, run, session))
            .await;
        match reopened {
            Ok(Reopened::Ready(opened)) => Ok(Next::Run(self.adopt(*opened))),
            Ok(Reopened::Stops {
                report,
                plan,
                frames,
                notes,
            }) => {
                self.view.status = "needs_resolution";
                self.view.session = Some(session);
                self.view.plan = plan;
                let states = Progress {
                    frames: frame_states(frames, &report),
                    current: None,
                };
                self.view.frames = watch::channel(states).1;
                for note in notes {
                    self.view.say(note);
                }
                self.resolving = Some(Resolving {
                    session,
                    report: *report,
                });
                self.next_question().await;
                Ok(Next::Answer(json!({
                    "session": session.to_string(),
                    "outcome": "needs_resolution",
                })))
            }
            Err(why) => {
                self.view.status = "idle";
                self.view.say(format!("the session was not opened: {why}"));
                Err(why)
            }
        }
    }

    async fn run_sequence(&mut self, stops: u64) {
        let Some(mut live) = self.live.take() else {
            return;
        };
        live.sequence.set_stop(self.presses.since(stops));
        // A Stop that came while the command was answered.
        if self.presses.count() != stops {
            self.view.status = "stopping";
        }
        let (live, ended) = self
            .during(async move {
                let ended = live.sequence.run(&mut live.events).await;
                (live, ended)
            })
            .await;
        if let Some(why) = live.sequence.capture().stopped() {
            self.path_stopped = true;
            self.view.say(format!(
                "{why}. Nothing more is captured until Postvorta is restarted."
            ));
        }
        self.live = Some(live);
        match ended {
            Ended::Finished => {
                self.view.status = "finished";
                self.view.say("every planned frame is saved");
            }
            Ended::Paused(pause) => {
                let text = pause.to_string();
                let stopped = pause == Pause::Stopped || self.presses.count() != stops;
                self.view.status = if stopped { "stopped" } else { "paused" };
                self.view.pause = Some((pause_kind(&pause), text.clone()));
                self.view.say(&text);
                if !stopped && !self.path_stopped {
                    let ask = match pause {
                        Pause::NeedsCover { block, .. } => Some(Ask::Cover { block }),
                        Pause::NeedsUncover { block, .. } => Some(Ask::Uncover { block }),
                        // This connection reports nothing more, so a
                        // confirmation would only be asked for again.
                        Pause::DevicesChanged(DeviceEvent::Lost { .. }) => {
                            self.view.say(
                                "resume the session by its ID to connect to the INDI server again",
                            );
                            None
                        }
                        Pause::DevicesChanged(_) => Some(Ask::DevicesChanged),
                        Pause::NeedsAttention(frames) => Some(Ask::Retake {
                            frames: frames.into_iter().map(|(frame, _)| frame).collect(),
                        }),
                        _ => None,
                    };
                    if let Some(ask) = ask {
                        self.view.ask(ask, text);
                    }
                }
            }
        }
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

    async fn confirm(&mut self, id: &str, stops: u64) -> Result<Next, String> {
        self.may_begin(stops)?;
        let prompt = self.take_prompt(id, "confirm")?;
        let Some(mut live) = self.live.take() else {
            return Err(ANSWERED.to_owned());
        };
        let ask = prompt.ask.clone();
        let (live, confirmed) = self
            .during(async move {
                let confirmed = match ask {
                    Ask::Cover { block } => live.sequence.confirm_covered(block).await,
                    Ask::Uncover { block } => live.sequence.confirm_uncovered(block).await,
                    _ => {
                        live.sequence.acknowledge_device_change();
                        Ok(())
                    }
                };
                (live, confirmed)
            })
            .await;
        self.live = Some(live);
        match confirmed {
            Ok(()) => Ok(Next::Run(json!({}))),
            Err(why) => {
                // Asked anew: the answer was not taken.
                self.view.ask(prompt.ask, prompt.text);
                Err(why)
            }
        }
    }

    async fn resolve(
        &mut self,
        command_id: &str,
        id: &str,
        frame: Option<FrameId>,
        stops: u64,
    ) -> Result<Next, String> {
        let prompt = self.take_prompt(id, "resolve")?;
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
                self.during(async move {
                    unlocked(&root).await?;
                    let environment = Environment::default();
                    let files = Box::new(Disk);
                    accept_finding(root, session, run, environment, files, acceptance).await
                })
                .await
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
                self.during(async move {
                    unlocked(&root).await?;
                    let environment = Environment::default();
                    let files = Box::new(Disk);
                    resolve_step(root, session, run, environment, files, resolution)
                        .await
                        .map_err(|error| error.to_string())
                })
                .await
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
            _ => None,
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
            if unexplained.is_empty() {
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
                "the outcome of step {step} ({command:?}) is unknown, and the state needed to \
                 decide on it is not reported here: the session stays stopped"
            ));
            return;
        }
        let state = shown
            .as_ref()
            .map_or_else(String::new, |s| format!(" Now: {s}."));
        let text = format!(
            "the outcome of step {step} ({command:?}) is unknown.{state} Resolving it treats the \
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
        if matches!(command, RecordedStep::Filter { .. }) {
            return;
        }
        let until = Instant::now() + within;
        while self.shown(command).is_none() && Instant::now() < until {
            self.during(sleep(Duration::from_millis(20))).await;
        }
    }

    fn listed(&mut self, found: Result<Vec<String>, String>) {
        match found {
            Ok(found) => self.view.sessions = found,
            Err(why) => self
                .view
                .say(format!("the sessions could not be listed: {why}")),
        }
    }

    /// Publishes the state if it differs from what was published last. It
    /// waits for no one.
    fn publish(&mut self) {
        let notices = self
            .view
            .unclaimed
            .as_ref()
            .map_or_else(Vec::new, Unclaimed::take_notices);
        for notice in notices {
            self.view.say(notice.to_string());
        }
        let view = &self.view;
        let progress = view.frames.borrow().clone();
        let camera = view.sources.as_ref().and_then(|s| s.camera.as_ref());
        let wheel = view.sources.as_ref().and_then(|s| s.wheel.as_ref());
        let wheel = if self.config.no_filter_wheel {
            json!({ "absent_by_configuration": true })
        } else {
            snapshot::wheel(wheel.map(IndiFilterWheelStatus::report))
        };
        let prompt = view.prompt.as_ref().map(|prompt| {
            let frames = match &prompt.ask {
                Ask::Retake { frames } => frames.iter().map(FrameId::to_string).collect(),
                Ask::Finding { frame, .. } => vec![frame.to_string()],
                _ => Vec::new(),
            };
            json!({
                "id": prompt.id,
                "kind": prompt.ask.kind(),
                "answer": prompt.ask.verb(),
                "text": prompt.text,
                "frames": frames,
            })
        });
        let state = json!({
            "version": snapshot::VERSION,
            "run_id": self.run_id,
            "status": view.status,
            "session": view.session.map(|id| id.to_string()),
            "sessions": view.sessions,
            "plan": view.plan,
            "frames": snapshot::frames(&progress.frames, progress.current),
            "readings": {
                "camera": snapshot::camera(camera.map(IndiCameraStatus::report)),
                "filter_wheel": wheel,
            },
            "mount": { "connected": false, "note": MOUNT_NOTE },
            "pause": view.pause.as_ref().map(|(kind, reason)| {
                json!({ "kind": kind, "reason": reason })
            }),
            "prompt": prompt,
            "messages": view.messages.iter().map(|(number, text)| {
                json!({ "number": number, "text": text })
            }).collect::<Vec<_>>(),
        });
        if state == self.published {
            return;
        }
        self.published = state.clone();
        self.revision += 1;
        let mut state = state;
        state["revision"] = json!(self.revision);
        self.out.send_replace(Arc::from(state.to_string()));
    }
}

const ANSWERED: &str = "the prompt was already answered or withdrawn";

/// A reading's report in words: `None` if there is none.
fn reported<T: std::fmt::Debug>(reading: &Reading<T>) -> Option<String> {
    match reading {
        Reading::Unknown(_) => None,
        Reading::Busy(last) => Some(format!("busy ({})", words(last.described()))),
        Reading::Alert(last) => Some(format!("in alert ({})", words(last.described()))),
        Reading::Settled(_) => reading.settled().map(|value| format!("{value:?}")),
    }
}

fn words(last: Option<String>) -> String {
    last.unwrap_or_else(|| "nothing reported".to_owned())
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
        Pause::NotTracking(_) => "not_tracking",
        Pause::GuiderLost(_) => "guider_lost",
    }
}

/// Refuses a plan that asks for pointing or dithering, which the core's task
/// does not do: it would take the frames wherever the mount happens to be.
fn servable(plan: &Plan) -> Result<(), String> {
    let frames: u64 = plan.blocks.iter().map(|b| u64::from(b.count())).sum();
    if frames > MOST_FRAMES {
        return Err(format!(
            "the plan has {frames} frames; the most is {MOST_FRAMES}"
        ));
    }
    for (index, block) in plan.blocks.iter().enumerate() {
        if let Block::Light {
            position,
            dither_every,
            ..
        } = block
            && (position.is_some() || *dither_every > 0)
        {
            return Err(format!(
                "block {} asks for a position or a dither, and Postvorta does not point, guide \
                 or dither from the interface yet",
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

/// The sessions in the data root.
async fn sessions(root: std::path::PathBuf) -> Result<Vec<String>, String> {
    let listed = tokio::task::spawn_blocking(move || {
        let mut found: Vec<String> = std::fs::read_dir(root)?
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| name.parse::<SessionId>().is_ok())
            .collect();
        found.sort();
        Ok::<_, std::io::Error>(found)
    });
    match listed.await {
        Ok(found) => found.map_err(|error| error.to_string()),
        Err(error) => Err(error.to_string()),
    }
}

/// Waits until the data root's lock is free.
async fn unlocked(root: &std::path::Path) -> Result<(), String> {
    let until = Instant::now() + LOCK_WAIT;
    loop {
        let path = root.to_owned();
        let free = tokio::task::spawn_blocking(move || DataLock::acquire(&path).map(drop))
            .await
            .map_err(|_| "the data root's lock could not be looked at".to_owned())?;
        match free {
            Ok(()) => return Ok(()),
            Err(error) if Instant::now() >= until => return Err(error.to_string()),
            Err(_) => sleep(Duration::from_millis(20)).await,
        }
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
        if camera && wheel {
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

async fn open_new(
    config: Arc<Config>,
    deadlines: StepDeadlines,
    run: String,
    plan: Plan,
) -> Result<Opened, String> {
    unlocked(&config.data_root).await?;
    let id = new_id()?;
    let recorded = plan.to_json();
    let start = SessionStart {
        plan: recorded.clone(),
        frames: plan.shots(id).iter().map(|(_, shot)| shot.frame).collect(),
    };
    let session = new_session(
        config.data_root.clone(),
        id,
        run,
        start,
        Environment::default(),
        Box::new(Disk),
    )
    .await
    .map_err(|error| error.to_string())?;
    let connected = connect(&config, deadlines, &session).await?;
    let client = connected.client().clone();
    let notes = connected.warnings().to_vec();
    let unclaimed = session.unclaimed.clone();
    // After the role checks, as the sequence asks.
    let events = client.device_events();
    let capture = capture_either(session, connected);
    let mut sequence = Sequence::new(capture, plan, id, TokioTimer, deadlines.cooling_wait)
        .map_err(|error| error.to_string())?;
    let frames = watched(&mut sequence);
    Ok(Opened {
        live: Live { sequence, events },
        session: id,
        plan: recorded,
        sources: Sources::new(&config, &client),
        unclaimed,
        frames,
        notes,
    })
}

async fn open_existing(
    config: Arc<Config>,
    deadlines: StepDeadlines,
    run: String,
    id: SessionId,
) -> Result<Reopened, String> {
    unlocked(&config.data_root).await?;
    let opened = open_session(
        config.data_root.clone(),
        id,
        run,
        Environment::default(),
        Box::new(Disk),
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
    let plan = Plan::from_json(&session.plan).map_err(|error| error.to_string())?;
    servable(&plan)?;
    let report = session.report.clone().ok_or("the session has no report")?;
    let mut said = notes(&report, session.repaired.is_some());
    let recorded = session.plan.clone();
    let connected = connect(&config, deadlines, &session).await?;
    let client = connected.client().clone();
    said.extend_from_slice(connected.warnings());
    let unclaimed = session.unclaimed.clone();
    let events = client.device_events();
    let capture = capture_either(session, connected);
    let wait = deadlines.cooling_wait;
    let mut sequence = Sequence::resume(capture, plan, id, TokioTimer, wait, &report)
        .map_err(|error| error.to_string())?;
    let frames = watched(&mut sequence);
    Ok(Reopened::Ready(Box::new(Opened {
        live: Live { sequence, events },
        session: id,
        plan: recorded,
        sources: Sources::new(&config, &client),
        unclaimed,
        frames,
        notes: said,
    })))
}

/// What reconcile found that the operator is told.
fn notes(report: &Report, repaired: bool) -> Vec<String> {
    let mut notes = Vec::new();
    if repaired {
        notes.push("an unfinished journal record was repaired".to_owned());
    }
    notes.extend(report.last_pause.iter().map(ToString::to_string));
    notes.extend(
        report
            .set_aside
            .iter()
            .map(|path| format!("set aside: {path}")),
    );
    notes
}
