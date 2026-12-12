//! The sequence with pointing, guiding and dithering (ADR 0012, ADR 0015, ADR
//! 0016, ADR 0038): the real sequence, motion gate, INDI and PHD2 clients and
//! the ASTAP adapter, against the fake INDI server, the fake PHD2 server and
//! the fake solver.
//!
//! A fake shows that the code and its assumptions agree, not how a mount, a
//! camera or PHD2 behaves. Every figure here is made up and short.

mod rig;

use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime};

use postvorta::config::{Meridian, Solver as SolverConfig};
use postvorta::wiring::{
    BlockingThreads, GuiderSetup, RunningMount, TokioTimer, capture, centering_with,
    cutoff_proposal, new_session, start_guided_mount, start_guided_mount_with_cutoff, start_solver,
};
use postvorta_astap::Astap;
use postvorta_astro::{Utc, to_of_date};
use postvorta_core::center::{self, Time};
use postvorta_core::goto;
use postvorta_core::plan::{Block, Cooling, Plan};
use postvorta_core::pointing::{Pointed, Settings};
use postvorta_core::sequence::{Ended, FrameState, Pause, Sequence, frame_states};
use postvorta_core::stop::Presses;
use postvorta_indi::{
    Client, Command, DeviceWatch, IndiCamera, IndiFilterWheel, IndiMountControl, IndiMountStatus,
    MountDeadlines,
};
use postvorta_model::{
    Availability, Degrees, DeviceEvent, DeviceEvents, ExposureRequest, FrameSize, FrameType,
    GuiderEvent, GuiderReport, GuiderState, GuiderStatus, Hours, J2000, OfDate, Outcome, PierSide,
    Settle, SolveHint, SolveOutcome, Solver, Tracking,
};
use postvorta_motion::{Alert, Guided, Limits, NoRoom, Phase, State, TrackingOff};
use postvorta_phd2::{Client as Phd2Client, Control, Deadlines as Phd2Deadlines, Expected};
use postvorta_store::journal::{SessionStart, utc};
use postvorta_testkit::indi::{CAMERA, FakeIndiServer, MOUNT};
use postvorta_testkit::phd2::FakePhd2Server;
use postvorta_testkit::solver::{FakeSolver, NO_SOLUTION_INI, Run};
use rig::*;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::sync::oneshot;
use tokio::time::{Instant, sleep, timeout};

/// The fake's sidereal time: the targets below are about an hour before the
/// meridian.
const LST: f64 = 5.0;
/// Long enough for a fault to arrive while it runs.
const EXPOSURE: f64 = 0.8;
const POLL: Duration = Duration::from_millis(50);

type Gate = postvorta_motion::MotionGate<
    IndiMountControl,
    Arc<postvorta_store::journal::Journal>,
    IndiMountStatus,
    postvorta::wiring::MonotonicClock,
    Guided<Control, Phd2Client>,
>;

type Points = Pointed<
    IndiMountControl,
    Arc<postvorta_store::journal::Journal>,
    IndiMountStatus,
    postvorta::wiring::MonotonicClock,
    Control,
    Phd2Client,
    Slow,
    BlockingThreads,
    Fixed,
    Watching,
>;

type Seq = Sequence<IndiCamera, IndiFilterWheel, BlockingThreads, TokioTimer, Points>;

/// Says a solve has started, and waits to be let go on with it.
type Hold = (oneshot::Sender<()>, oneshot::Receiver<()>);

/// The ASTAP adapter, whose next solve a test can hold.
struct Slow {
    astap: Astap,
    hold: Arc<Mutex<Option<Hold>>>,
}

impl Solver for Slow {
    fn availability(&self) -> Availability {
        self.astap.availability()
    }

    async fn solve(&self, file: &Path, hint: SolveHint) -> SolveOutcome {
        let held = self.hold.lock().unwrap().take();
        if let Some((started, release)) = held {
            let _ = started.send(());
            let _ = release.await;
        }
        self.astap.solve(file, hint).await
    }

    fn cancel(&self) -> impl Future<Output = ()> + Send {
        self.astap.cancel()
    }
}

struct Fixed;

impl Time for Fixed {
    fn utc(&self) -> Result<Utc, String> {
        Ok(Utc::new(2026, 12, 6, 0, 0, 0.0).unwrap())
    }

    fn sleep(&self, how_long: Duration) -> impl Future<Output = ()> + Send {
        tokio::time::sleep(how_long)
    }
}

/// PHD2's client as the sequence watches it, which a test can make fall
/// behind: each lost star is handed over `lag` after it was asked for.
struct Watching {
    phd2: Phd2Client,
    lag: Duration,
    /// An event taken from the client and not yet handed over, kept here
    /// because the sequence drops a wait that its poll interval overtakes.
    next: tokio::sync::Mutex<Option<(GuiderEvent, Instant)>>,
    /// Lost stars handed over.
    stars_lost: Arc<AtomicU32>,
}

impl GuiderStatus for Watching {
    fn report(&self) -> GuiderReport {
        self.phd2.report()
    }

    async fn next_event(&self) -> GuiderEvent {
        let mut next = self.next.lock().await;
        if next.is_none() {
            let event = self.phd2.next_event().await;
            let lag = match event {
                GuiderEvent::StarLost { .. } => self.lag,
                _ => Duration::ZERO,
            };
            *next = Some((event, Instant::now() + lag));
        }
        let due = next.as_ref().unwrap().1;
        // A sleep that is already over would still wait once.
        if due > Instant::now() {
            tokio::time::sleep_until(due).await;
        }
        let event = next.take().unwrap().0;
        if matches!(event, GuiderEvent::StarLost { .. }) {
            self.stars_lost.fetch_add(1, Ordering::SeqCst);
        }
        event
    }

    fn read_state(&self) -> impl Future<Output = Option<GuiderState>> + Send {
        self.phd2.read_state()
    }

    fn locked_frames(&self) -> u64 {
        self.phd2.locked_frames()
    }

    fn restart_star_watch(&self) {
        self.phd2.restart_star_watch();
    }

    fn longest_without_star(&self) -> Duration {
        self.phd2.longest_without_star()
    }
}

/// The device events a test sends.
struct Events(tokio::sync::mpsc::UnboundedReceiver<DeviceEvent>);

impl DeviceEvents for Events {
    async fn next_event(&mut self) -> DeviceEvent {
        match self.0.recv().await {
            Some(event) => event,
            None => std::future::pending().await,
        }
    }
}

fn events() -> (UnboundedSender<DeviceEvent>, Events) {
    let (send, receive) = unbounded_channel();
    (send, Events(receive))
}

fn degrees(value: f64) -> Degrees {
    Degrees::new(value).unwrap()
}

fn first_target() -> J2000 {
    J2000::new(Hours::new(6.0).unwrap(), degrees(20.0)).unwrap()
}

fn second_target() -> J2000 {
    J2000::new(Hours::new(6.5).unwrap(), degrees(25.0)).unwrap()
}

fn lights(target: &str, position: J2000, count: u32, dither_every: u32) -> Block {
    Block::Light {
        target: target.to_owned(),
        position: Some(position),
        dither_every,
        filter_slot: Some(2),
        seconds: EXPOSURE,
        count,
        gain: 139,
        offset: 21,
    }
}

fn plan_of(blocks: Vec<Block>) -> Plan {
    Plan {
        cooling: None,
        blocks,
    }
}

fn one_target(count: u32, dither_every: u32) -> Plan {
    plan_of(vec![lights("First", first_target(), count, dither_every)])
}

/// [`image_of_800_ms`] as the camera delivers a dark.
fn dark_image() -> Vec<u8> {
    let mut bytes = image_of_800_ms();
    let light = b"Light Frame";
    let at = bytes.windows(light.len()).position(|w| w == light).unwrap();
    bytes[at..at + light.len()].copy_from_slice(b"Dark Frame ");
    bytes
}

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "postvorta-guided-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn limits() -> Limits {
    Limits {
        status_timeout: Duration::from_secs(6),
        position_jump: degrees(0.5),
        arrival: degrees(0.05),
        meridian_margin: Hours::new(0.1).unwrap(),
    }
}

struct Options {
    star_loss: Duration,
    /// PHD2's settle deadline is short, for a test that waits for it to
    /// expire. Otherwise no settle is cut short.
    settle_expires: bool,
    sync_data: bool,
    /// The mount is started with the tracking cutoff.
    cutoff: bool,
    /// The solver's answers, if not each target's own position.
    solves: Option<Vec<J2000>>,
    /// How far the sequence's watch falls behind each lost star.
    lag: Duration,
}

/// A star loss limit short enough to wait out.
fn short_star_loss() -> Options {
    Options {
        star_loss: Duration::from_millis(700),
        ..Options::default()
    }
}

impl Default for Options {
    fn default() -> Self {
        Self {
            star_loss: ROOMY,
            settle_expires: false,
            sync_data: false,
            cutoff: false,
            solves: None,
            lag: Duration::ZERO,
        }
    }
}

struct Bench {
    spy: Spy,
    indi: FakeIndiServer,
    phd2: FakePhd2Server,
    phd2_client: Phd2Client,
    /// Lost stars the sequence's watch has taken in.
    stars_lost: Arc<AtomicU32>,
    gate: Arc<Gate>,
    client: Client,
    root: TempRoot,
    solving: Arc<Mutex<Option<Hold>>>,
    _mount: RunningMount<Guided<Control, Phd2Client>>,
    /// What the cutoff has said.
    alerts: Arc<Mutex<Vec<Alert>>>,
    _solver: FakeSolver,
    _databases: Dir,
}

/// Everything connected and confirmed: the mount known and stopped, PHD2
/// connected with a calibration Postvorta made, and the sequence not yet run.
async fn bench(plan: &Plan, options: Options) -> (Seq, Bench) {
    let (indi, spy, root) = (fake(), Spy::default(), TempRoot::new());
    indi.set_image(image_of_800_ms());
    indi.set_sidereal_time(LST);
    if options.sync_data {
        indi.set_mount_sync_data(2, 0.01, -0.2);
    }
    let session = new_session(
        root.path().to_owned(),
        session_id(),
        "run-1".into(),
        SessionStart {
            plan: plan.to_json(),
            frames: plan
                .shots(session_id())
                .iter()
                .map(|(_, shot)| shot.frame)
                .collect(),
        },
        spy.environment(),
        Box::new(spy.clone()),
    )
    .await
    .unwrap();
    let devices = devices(&root, &indi, &session).await.unwrap();
    let camera_client = devices.client.clone();

    // The mount's driver connected, as by an earlier client.
    let (other, mut claims) = Client::new(indi.address());
    other.connect(LONG).await.unwrap();
    until(&other, |s| {
        s.switch(MOUNT, "CONNECTION", "CONNECT").settled().is_some()
    })
    .await;
    let handle = claims.take(MOUNT).unwrap();
    let connect = Command::Switch(vec![("CONNECT".to_string(), true)]);
    assert_eq!(
        handle.send("CONNECTION", connect, LONG).await,
        Outcome::Done
    );
    until(&other, |s| {
        s.switch(MOUNT, "TELESCOPE_TRACK_STATE", "TRACK_ON")
            .settled()
            .is_some()
    })
    .await;

    let (client, mut claims) = Client::new(indi.address());
    client.connect(LONG).await.unwrap();
    until(&client, |s| {
        s.switch(MOUNT, "CONNECTION", "CONNECT").settled().is_some()
    })
    .await;
    let phd2 = FakePhd2Server::start().unwrap();
    phd2.change(|s| s.connected = true);
    let setup = GuiderSetup {
        support: root.path().to_owned(),
        address: phd2.address(),
        expected: Expected {
            profile: "Guide".to_string(),
            frame_size: FrameSize {
                width: 1280,
                height: 960,
            },
            camera: "ZWO ASI Camera".to_string(),
            mount: "INDI Mount [EQMod Mount]".to_string(),
        },
        deadlines: Phd2Deadlines {
            read: ROOMY,
            connect: ROOMY,
            stop: ROOMY,
            poll: Duration::from_millis(10),
            settle_margin: if options.settle_expires {
                Duration::from_millis(500)
            } else {
                ROOMY
            },
            calibration: ROOMY,
        },
    };
    let meridian = Meridian {
        h_min: Duration::from_secs(300),
        h_max: Some(Duration::from_secs(900)),
        h_end: Some(Duration::from_secs(3600)),
        cutoff_lead: Some(Duration::from_secs(60)),
        exposure_margin: None,
    };
    let proposal = cutoff_proposal(&meridian, &limits()).unwrap();
    let meridian = proposal
        .approve(proposal.h_max(), proposal.h_end())
        .unwrap();
    let deadlines = MountDeadlines {
        connect: LONG,
        goto: LONG,
        slew: Duration::from_secs(20),
        tracking: TRACKING,
        abort: LONG,
    };
    let alerts: Arc<Mutex<Vec<Alert>>> = Arc::default();
    let handle = claims.take(MOUNT).unwrap();
    let journal = session.journal.clone();
    let (answer, every) = (Duration::from_secs(5), Duration::from_millis(20));
    let (mount, phd2_client) = if options.cutoff {
        let said = alerts.clone();
        start_guided_mount_with_cutoff(
            client.clone(),
            handle,
            journal,
            deadlines,
            answer,
            limits(),
            every,
            setup,
            meridian,
            move |alert| said.lock().unwrap().push(alert),
        )
    } else {
        start_guided_mount(
            client.clone(),
            handle,
            journal,
            deadlines,
            answer,
            limits(),
            every,
            setup,
        )
    };
    let gate = mount.gate.clone();

    let fake_solver = FakeSolver::new();
    let databases = Dir::new();
    for n in 0..1476 {
        fs::write(databases.path().join(format!("d50_{n:04}.1476")), b"x").unwrap();
    }
    // One run for each target of the plan, in order: the mount of this fake
    // has no pointing error.
    let runs: Vec<Run> = plan
        .blocks
        .iter()
        .filter_map(|block| match block {
            Block::Light {
                position: Some(position),
                ..
            } => Some(Run::new(&solved(*position), 0)),
            _ => None,
        })
        .collect();
    let runs = match &options.solves {
        Some(solves) => solves.iter().map(|at| Run::new(&solved(*at), 0)).collect(),
        None => runs,
    };
    fake_solver.script(&runs);
    let centering = centering_with(&session, Fixed).unwrap();
    let path = capture(session, devices);
    let astap = start_solver(
        &SolverConfig {
            path: fake_solver.program(),
            database_dir: databases.path().to_path_buf(),
            database: None,
            field_height_degrees: Some(1.34),
            focal_length_mm: None,
        },
        path.camera(),
    )
    .await;

    confirm(&gate, options.sync_data).await;
    phd2_client.connect(LONG).await.unwrap();
    refreshed(&phd2_client).await;
    gate.confirm_guiding().unwrap();
    gate.confirm_dither_scale().unwrap();
    // A calibration of Postvorta's, which the operator checked.
    let _ = gate.set_tracking(Tracking::On, None).await.unwrap();
    wait_for_phase(&gate, Phase::Tracking).await;
    gate.confirm_recalibration().unwrap();
    let settle = Settle {
        pixels: 1.5,
        time_seconds: 0.0,
        timeout_seconds: if options.settle_expires {
            2.0
        } else {
            ROOMY.as_secs_f64()
        },
    };
    let made = gate.guide(settle, true, None).await.unwrap();
    assert_eq!(made.outcome, Outcome::Done, "{made:?}");
    let side = *postvorta_model::MountStatus::report(&IndiMountStatus::new(client.clone(), MOUNT))
        .pier_side
        .settled()
        .unwrap();
    gate.confirm_calibration_side(side).unwrap();
    phd2.forget_received();

    let solving: Arc<Mutex<Option<Hold>>> = Arc::default();
    let stars_lost: Arc<AtomicU32> = Arc::default();
    let points = Pointed::new(
        gate.clone(),
        Watching {
            phd2: phd2_client.clone(),
            lag: options.lag,
            next: Default::default(),
            stars_lost: stars_lost.clone(),
        },
        Slow {
            astap,
            hold: solving.clone(),
        },
        centering,
        Settings {
            meridian,
            exposure_margin: Duration::from_millis(500),
            centering: center::Settings::new(
                degrees(0.05),
                2,
                ExposureRequest {
                    frame_type: FrameType::Light,
                    seconds: EXPOSURE,
                    gain: 139,
                    offset: 21,
                },
            ),
            settle,
            dither_pixels: 3.0,
            star_loss: options.star_loss,
        },
    )
    .with_poll(POLL);
    let seq = Sequence::new(path, plan.clone(), session_id(), TokioTimer, LONG)
        .unwrap()
        .with_pointing(points)
        .unwrap();
    (
        seq,
        Bench {
            spy,
            indi,
            phd2,
            phd2_client,
            stars_lost,
            gate,
            client: camera_client,
            root,
            solving,
            _mount: mount,
            alerts,
            _solver: fake_solver,
            _databases: databases,
        },
    )
}

async fn confirm(gate: &Gate, sync_data: bool) {
    let deadline = Instant::now() + LONG;
    let prompt = loop {
        match gate.ask_state() {
            Ok(prompt) => break prompt,
            Err(why) => {
                assert!(Instant::now() < deadline, "{why:?}");
                sleep(Duration::from_millis(20)).await;
            }
        }
    };
    let sync = prompt.sync().clone();
    assert_eq!(!sync.is_clear(), sync_data);
    gate.confirm_state(prompt, Some(&sync)).unwrap();
}

async fn refreshed(phd2: &Phd2Client) {
    let deadline = Instant::now() + LONG;
    loop {
        phd2.refresh().await;
        let report = phd2.report();
        if report.state.settled().is_some() && report.equipment.settled().is_some() {
            return;
        }
        assert!(Instant::now() < deadline, "{report:?}");
        sleep(Duration::from_millis(10)).await;
    }
}

async fn wait_for_phase(gate: &Gate, phase: Phase) {
    let deadline = Instant::now() + LONG;
    while gate.state() != State::Known(phase) {
        assert!(Instant::now() < deadline, "{:?}", gate.state());
        sleep(Duration::from_millis(10)).await;
    }
}

impl Bench {
    fn phd2_sent(&self, method: &str) -> usize {
        self.phd2
            .received()
            .iter()
            .filter(|r| r.method == method)
            .count()
    }

    /// The requests that move the mount or change PHD2's equipment.
    fn phd2_commands(&self) -> [usize; 4] {
        ["guide", "dither", "stop_capture", "set_connected"].map(|m| self.phd2_sent(m))
    }

    fn go_tos(&self) -> usize {
        self.indi
            .received()
            .iter()
            .filter(|r| r.element.attribute("device") == Some(MOUNT))
            .filter(|r| r.element.attribute("name") == Some("EQUATORIAL_EOD_COORD"))
            .count()
    }

    fn mount_commands(&self) -> usize {
        commanded(&self.indi, MOUNT).len()
    }

    /// Frames saved to disk, the centering images aside.
    fn saved(&self) -> usize {
        self.root
            .files()
            .iter()
            .filter(|name| name.contains("/lights/") && name.ends_with(".fits"))
            .count()
    }

    fn journal(&self) -> Vec<String> {
        fs::read_to_string(self.root.directory().join("journal.jsonl"))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// The records of one type, once there is one: a pause is not waited
    /// for.
    async fn written(&self, kind: &str) -> Vec<String> {
        let needle = format!("\"type\":\"{kind}\"");
        let deadline = Instant::now() + LONG;
        loop {
            let mut lines = self.journal();
            lines.retain(|line| line.contains(&needle));
            if !lines.is_empty() {
                return lines;
            }
            assert!(Instant::now() < deadline, "no {kind}");
            sleep(Duration::from_millis(10)).await;
        }
    }

    /// Waits for a record of one type that says `text`, where an earlier
    /// record of the type is already there.
    async fn written_saying(&self, kind: &str, text: &str) {
        let deadline = Instant::now() + LONG;
        while !self
            .written(kind)
            .await
            .iter()
            .any(|line| line.contains(text))
        {
            assert!(Instant::now() < deadline, "no {kind} saying {text}");
            sleep(Duration::from_millis(10)).await;
        }
    }

    fn marks(&self) -> Vec<String> {
        self.journal()
            .into_iter()
            .filter(|line| line.contains("\"guiding_interrupted\""))
            .collect()
    }

    /// Waits until the camera has been sent `count` exposures, the centering
    /// ones included.
    async fn exposing(&self, count: usize) {
        let deadline = Instant::now() + LONG;
        while exposures(&self.indi) < count {
            assert!(Instant::now() < deadline, "no exposure {count}");
            sleep(Duration::from_millis(10)).await;
        }
    }

    async fn phd2_receives(&self, method: &str, count: usize) {
        let deadline = Instant::now() + LONG;
        while self.phd2_sent(method) < count {
            assert!(Instant::now() < deadline, "no {method} {count}");
            sleep(Duration::from_millis(10)).await;
        }
    }
}

async fn run(seq: &mut Seq, events: &mut impl DeviceEvents) -> Ended {
    timeout(Duration::from_secs(60), seq.run(events))
        .await
        .expect("the sequence did not end")
}

fn paused(ended: Ended) -> Pause {
    match ended {
        Ended::Paused(pause) => {
            assert!(!pause.to_string().is_empty());
            pause
        }
        Ended::Finished => panic!("finished"),
    }
}

/// The operator approves the target the sequence asks about.
async fn approve(seq: &mut Seq, events: &mut impl DeviceEvents) -> PierSide {
    let pause = paused(run(seq, events).await);
    let Pause::NeedsApproval { expected, .. } = pause else {
        panic!("{pause}");
    };
    let side = expected.expect("a target an hour from the meridian has a side");
    seq.pointing_mut().approve_target(side).unwrap();
    side
}

// The way through.

#[test]
fn each_new_target_shows_its_side_and_needs_approval_then_is_centered_and_guided() {
    runtime(async {
        let plan = plan_of(vec![
            lights("First", first_target(), 2, 1),
            lights("Second", second_target(), 1, 1),
        ]);
        let (mut seq, bench) = bench(&plan, Options::default()).await;
        let (_send, mut events) = events();
        let before = bench.mount_commands();

        let pause = paused(run(&mut seq, &mut events).await);
        let Pause::NeedsApproval {
            ref target,
            expected: Some(side),
            ..
        } = pause
        else {
            panic!("{pause}");
        };
        assert_eq!(target, "First");
        assert!(
            pause.to_string().contains(&format!("the {side} side")),
            "{pause}"
        );
        assert_eq!(bench.mount_commands(), before);
        assert_eq!(bench.phd2_commands(), [0; 4]);
        assert_eq!(exposures(&bench.indi), 0);

        // The other side is not what was shown.
        let other = match side {
            PierSide::East => PierSide::West,
            PierSide::West => PierSide::East,
        };
        assert!(seq.pointing_mut().approve_target(other).is_err());
        seq.pointing_mut().approve_target(side).unwrap();

        // The operator is told the hour angle; the journal is not, because
        // beside the record's time it gives the site's longitude.
        let records = bench.written("sequence_paused").await;
        assert!(
            records[0].contains("approve the target First"),
            "{records:?}"
        );
        assert!(!records[0].contains("hour angle"), "{records:?}");

        let pause = paused(run(&mut seq, &mut events).await);
        assert!(
            matches!(&pause, Pause::NeedsApproval { target, .. } if target == "Second"),
            "{pause}"
        );
        assert_eq!(bench.saved(), 2);
        assert_eq!(bench.go_tos(), 1);
        // One guide after the centering, one dither between the two frames.
        assert_eq!(bench.phd2_commands(), [1, 1, 1, 0]);

        approve(&mut seq, &mut events).await;
        assert_eq!(run(&mut seq, &mut events).await, Ended::Finished);
        assert_eq!(bench.saved(), 3);
        assert_eq!(bench.go_tos(), 2);
        // A new target: capture stopped, guiding again, no dither before it.
        assert_eq!(bench.phd2_commands(), [2, 1, 2, 0]);
        assert!(bench.marks().is_empty());
    });
}

#[test]
fn a_plan_step_dithers_every_n_light_frames_and_zero_sends_none() {
    for (every, dithers) in [(1, 3), (2, 1), (0, 0)] {
        runtime(async {
            let (mut seq, bench) = bench(&one_target(4, every), Options::default()).await;
            let (_send, mut events) = events();
            approve(&mut seq, &mut events).await;
            assert_eq!(run(&mut seq, &mut events).await, Ended::Finished);
            assert_eq!(bench.saved(), 4);
            assert_eq!(bench.phd2_sent("dither"), dithers, "every {every}");
            assert_eq!(bench.phd2_sent("guide"), 1);
        });
    }
}

// Losses.

/// What makes the guider count as lost, and a word of the pause.
#[derive(Clone, Copy, Debug)]
enum Trigger {
    ConnectionClosed,
    UnreadableLine,
    GuidingStopped,
    LoopingStopped,
    LockPositionLost,
    Paused,
    OtherState,
    UnknownState,
    NoLockedStar,
}

const TRIGGERS: [Trigger; 9] = [
    Trigger::ConnectionClosed,
    Trigger::UnreadableLine,
    Trigger::GuidingStopped,
    Trigger::LoopingStopped,
    Trigger::LockPositionLost,
    Trigger::Paused,
    Trigger::OtherState,
    Trigger::UnknownState,
    Trigger::NoLockedStar,
];

impl Trigger {
    fn pull(self, phd2: &FakePhd2Server) {
        match self {
            Self::ConnectionClosed => phd2.drop_connections(),
            Self::UnreadableLine => phd2.truncate_next_line(10),
            Self::GuidingStopped => phd2.send_event("GuidingStopped", &[]),
            Self::LoopingStopped => phd2.send_event("LoopingExposuresStopped", &[]),
            Self::LockPositionLost => phd2.send_event("LockPositionLost", &[]),
            Self::Paused => phd2.send_event("Paused", &[]),
            Self::OtherState => phd2.change(|s| s.app_state = "Looping".to_string()),
            Self::UnknownState => phd2.change(|s| s.app_state = "Dreaming".to_string()),
            Self::NoLockedStar => phd2.lose_star(None),
        }
    }

    fn said(self) -> &'static str {
        match self {
            Self::ConnectionClosed | Self::UnreadableLine => "closed or sent an unreadable line",
            Self::GuidingStopped => "stopped guiding",
            Self::LoopingStopped => "stopped its exposures",
            Self::LockPositionLost => "lock position",
            Self::Paused => "paused",
            Self::OtherState => "app state is looping",
            Self::UnknownState => "app state could not be read",
            Self::NoLockedStar => "locked star",
        }
    }

    fn options(self) -> Options {
        Options {
            // Short only where the limit's expiry is the trigger.
            star_loss: match self {
                Self::NoLockedStar => Duration::from_millis(400),
                _ => ROOMY,
            },
            ..Options::default()
        }
    }
}

#[test]
fn a_loss_during_an_exposure_commits_and_marks_it_and_nothing_follows() {
    for trigger in TRIGGERS {
        runtime(async {
            let (mut seq, bench) = bench(&one_target(3, 1), trigger.options()).await;
            let (_send, mut events) = events();
            approve(&mut seq, &mut events).await;
            // The centering exposure, then the first light.
            let (ended, at_loss) = tokio::join!(run(&mut seq, &mut events), async {
                bench.exposing(2).await;
                sleep(Duration::from_millis(100)).await;
                let at_loss = bench.phd2_commands();
                trigger.pull(&bench.phd2);
                at_loss
            });
            let pause = paused(ended);
            let Pause::GuiderLost(why) = &pause else {
                panic!("{trigger:?}: {pause}");
            };
            assert!(why.contains(trigger.said()), "{trigger:?}: {why}");
            assert!(why.contains("may still be moving"), "{why}");
            assert!(why.contains("tracking on"), "{why}");

            // Committed, and marked before it was reported saved.
            assert_eq!(bench.saved(), 1, "{trigger:?}");
            let journal = bench.journal();
            let line = |needle: &str| journal.iter().position(|l| l.contains(needle));
            let marked = line("\"pauses\":true").expect("marked");
            assert!(journal[marked].contains(&frame(1).to_string()));
            assert!(
                marked < line("\"frame_saved\"").expect("saved"),
                "{trigger:?}: {journal:#?}"
            );

            // Nothing starts after it, and asking again changes nothing.
            let again = paused(run(&mut seq, &mut events).await);
            assert!(
                matches!(again, Pause::GuiderLost(_)),
                "{trigger:?}: {again}"
            );
            assert_eq!(exposures(&bench.indi), 2, "{trigger:?}");
            assert_eq!(bench.phd2_commands(), at_loss, "{trigger:?}");
        });
    }
}

#[test]
fn a_loss_during_settling_starts_no_exposure_sends_nothing_and_asks() {
    for trigger in TRIGGERS {
        runtime(async {
            let mut options = trigger.options();
            // Some losses end the settle only by its deadline.
            options.settle_expires = true;
            if matches!(trigger, Trigger::NoLockedStar) {
                options.star_loss = Duration::from_millis(900);
            }
            let (mut seq, bench) = bench(&one_target(3, 1), options).await;
            let (_send, mut events) = events();
            approve(&mut seq, &mut events).await;
            // Slow frames, so that the settle is still under way.
            bench.phd2.set_frame_time(Duration::from_millis(300));
            let (ended, at_loss) = tokio::join!(run(&mut seq, &mut events), async {
                bench.phd2_receives("dither", 1).await;
                sleep(Duration::from_millis(100)).await;
                let at_loss = bench.phd2_commands();
                trigger.pull(&bench.phd2);
                at_loss
            });
            let pause = paused(ended);
            let Pause::GuiderLost(why) = &pause else {
                panic!("{trigger:?}: {pause}");
            };
            assert!(why.contains(trigger.said()), "{trigger:?}: {why}");
            let again = paused(run(&mut seq, &mut events).await);
            assert!(
                matches!(again, Pause::GuiderLost(_)),
                "{trigger:?}: {again}"
            );
            // The first light only.
            assert_eq!(bench.saved(), 1, "{trigger:?}");
            assert_eq!(exposures(&bench.indi), 2, "{trigger:?}");
            assert_eq!(bench.phd2_commands(), at_loss, "{trigger:?}");
            assert_eq!(at_loss[1], 1);
        });
    }
}

#[test]
fn a_failed_settle_or_none_at_all_asks_and_nothing_is_sent_again() {
    for withheld in [false, true] {
        runtime(async {
            let (mut seq, bench) = bench(
                &one_target(3, 1),
                Options {
                    settle_expires: withheld,
                    ..Options::default()
                },
            )
            .await;
            let (_send, mut events) = events();
            approve(&mut seq, &mut events).await;
            let (ended, ()) = tokio::join!(run(&mut seq, &mut events), async {
                // During the first light, so that the dither's settle fails.
                bench.exposing(2).await;
                if withheld {
                    bench.phd2.withhold_settle_done();
                } else {
                    bench.phd2.fail_next_settle("timed-out waiting");
                }
            });
            let pause = paused(ended);
            assert!(matches!(pause, Pause::GuiderLost(_)), "{pause}");
            let sent = bench.phd2_commands();
            assert_eq!(sent, [1, 1, 1, 0]);
            let again = paused(run(&mut seq, &mut events).await);
            assert!(matches!(again, Pause::GuiderLost(_)), "{again}");
            assert_eq!(bench.phd2_commands(), sent);
            assert_eq!(exposures(&bench.indi), 2);
        });
    }
}

#[test]
fn a_failed_first_guide_asks_and_no_light_starts() {
    runtime(async {
        let (mut seq, bench) = bench(&one_target(2, 1), Options::default()).await;
        let (_send, mut events) = events();
        approve(&mut seq, &mut events).await;
        bench.phd2.fail_next_settle("failed to find a star");
        let pause = paused(run(&mut seq, &mut events).await);
        assert!(matches!(pause, Pause::GuiderLost(_)), "{pause}");
        assert_eq!(exposures(&bench.indi), 1);
        assert_eq!(bench.phd2_commands(), [1, 0, 1, 0]);
    });
}

/// How far behind each lost star the watch is made to fall: several of the
/// fake's guide frames.
const LAG: Duration = Duration::from_millis(150);

#[test]
fn a_shorter_star_loss_is_recorded_and_does_not_pause() {
    // The star is back before a watch that lags has read the first of the
    // events, and one that does not reads them as they come.
    for lag in [Duration::ZERO, LAG] {
        runtime(async {
            let options = Options {
                // Far longer than the loss, however slow the runner.
                star_loss: Duration::from_secs(60),
                lag,
                ..Options::default()
            };
            let (mut seq, bench) = bench(&one_target(2, 0), options).await;
            let (_send, mut events) = events();
            approve(&mut seq, &mut events).await;
            // The first light, after the centering exposure, lasts until the
            // watch has taken in the whole loss.
            bench.indi.hang_exposure_after(1);
            let (ended, ()) = tokio::join!(run(&mut seq, &mut events), async {
                bench.exposing(2).await;
                bench.phd2.lose_star(Some(5));
                let deadline = Instant::now() + LONG;
                while bench.stars_lost.load(Ordering::SeqCst) < 5 {
                    assert!(Instant::now() < deadline, "the loss was not read");
                    sleep(Duration::from_millis(10)).await;
                }
                bench.indi.finish_exposure(CAMERA);
            });
            assert_eq!(ended, Ended::Finished, "{lag:?}");
            assert_eq!(bench.saved(), 2);
            let marks = bench.marks();
            assert_eq!(marks.len(), 1, "{lag:?}: {marks:#?}");
            assert!(marks[0].contains("\"pauses\":false"), "{marks:#?}");
            assert!(marks[0].contains(&frame(1).to_string()));
        });
    }
}

#[test]
fn a_star_loss_past_the_limit_pauses_a_watch_that_has_fallen_behind() {
    runtime(async {
        let options = Options {
            lag: LAG,
            ..short_star_loss()
        };
        let (mut seq, bench) = bench(&one_target(2, 0), options).await;
        let (_send, mut events) = events();
        approve(&mut seq, &mut events).await;
        bench.indi.hang_exposure_after(1);
        let (ended, ()) = tokio::join!(run(&mut seq, &mut events), async {
            bench.exposing(2).await;
            // At least 1 s without a star, which ends while most of its
            // events are still to be read.
            bench.phd2.lose_star(Some(50));
            for pauses in ["\"pauses\":false", "\"pauses\":true"] {
                bench.written_saying("guiding_interrupted", pauses).await;
            }
            bench.indi.finish_exposure(CAMERA);
        });
        let why = paused(ended);
        assert!(
            matches!(&why, Pause::GuiderLost(why) if why.contains("locked star")),
            "{why}"
        );
        assert_eq!(bench.saved(), 1);
        assert_eq!(exposures(&bench.indi), 2);
        // The loss itself, and the pause it became.
        let marks = bench.marks();
        assert_eq!(marks.len(), 2, "{marks:#?}");
        for pauses in ["\"pauses\":false", "\"pauses\":true"] {
            assert_eq!(
                marks.iter().filter(|mark| mark.contains(pauses)).count(),
                1,
                "{marks:#?}"
            );
        }
    });
}

/// The watch notices a loss while it waits for the disk to take an earlier
/// mark, so it can submit the record only long after: the record is still
/// dated by when it was noticed.
#[test]
fn a_mark_that_had_to_wait_is_dated_by_when_the_watch_noticed_the_loss() {
    runtime(async {
        let options = Options {
            // Far longer than the loss, however slow the runner.
            star_loss: Duration::from_secs(60),
            ..Options::default()
        };
        let (mut seq, bench) = bench(&one_target(2, 0), options).await;
        let (_send, mut events) = events();
        approve(&mut seq, &mut events).await;
        bench.indi.hang_exposure_after(1);
        let (ended, (before, after)) = tokio::join!(run(&mut seq, &mut events), async {
            bench.exposing(2).await;
            let held = bench.spy.stall_record("guiding_interrupted");
            bench.phd2.lose_star(Some(5));
            held.reached().await;
            // The watch cannot take in events now. It goes on reading PHD2's
            // app state, which is where it notices this.
            let read = bench.phd2_sent("get_app_state");
            let before = SystemTime::now();
            bench.phd2.stop_guiding();
            // The third request from here follows a whole reply that says so.
            bench.phd2_receives("get_app_state", read + 3).await;
            let after = SystemTime::now();
            // So that a record dated by when it was written is after `after`.
            sleep(Duration::from_millis(500)).await;
            held.release.send(()).unwrap();
            bench
                .written_saying("guiding_interrupted", "\"pauses\":true")
                .await;
            bench.indi.finish_exposure(CAMERA);
            (before, after)
        });
        assert!(matches!(paused(ended), Pause::GuiderLost(_)));
        let marks = bench.marks();
        assert_eq!(marks.len(), 2, "{marks:#?}");
        // Each line is a checksum and then the record.
        let json = &marks[1][marks[1].find('{').unwrap()..];
        let record: serde_json::Value = serde_json::from_str(json).unwrap();
        assert_eq!(record["pauses"], true, "{marks:#?}");
        let at = record["at"].as_str().unwrap();
        let (before, after) = (utc(before).unwrap(), utc(after).unwrap());
        assert!(
            *before <= *at && *at <= *after,
            "{at} is not between {before} and {after}"
        );
    });
}

#[test]
fn after_the_operator_confirms_recovery_the_sequence_guides_again() {
    runtime(async {
        let (mut seq, bench) = bench(&one_target(2, 1), Options::default()).await;
        let (_send, mut events) = events();
        approve(&mut seq, &mut events).await;
        let (ended, ()) = tokio::join!(run(&mut seq, &mut events), async {
            bench.exposing(2).await;
            bench.phd2.stop_guiding();
        });
        assert!(matches!(paused(ended), Pause::GuiderLost(_)));
        seq.pointing_mut().confirm_guiding_recovery().unwrap();
        assert_eq!(run(&mut seq, &mut events).await, Ended::Finished);
        assert_eq!(bench.saved(), 2);
        assert_eq!(bench.phd2_sent("guide"), 2);
        // The same target, still tracked: no second go-to.
        assert_eq!(bench.go_tos(), 1);
    });
}

#[test]
fn recovery_is_not_confirmed_without_a_connection_to_phd2() {
    runtime(async {
        let (mut seq, bench) = bench(&one_target(2, 1), Options::default()).await;
        let (_send, mut events) = events();
        approve(&mut seq, &mut events).await;
        let (ended, ()) = tokio::join!(run(&mut seq, &mut events), async {
            bench.exposing(2).await;
            bench.phd2.drop_connections();
        });
        assert!(matches!(paused(ended), Pause::GuiderLost(_)));
        assert!(seq.pointing_mut().confirm_guiding_recovery().is_err());
        bench.phd2_client.connect(LONG).await.unwrap();
        refreshed(&bench.phd2_client).await;
        seq.pointing_mut().confirm_guiding_recovery().unwrap();
    });
}

#[test]
fn a_marked_frame_survives_a_stop_on_either_side_of_its_commit() {
    for (stopped_at, saved) in [("commit_intent", false), ("frame_saved", true)] {
        runtime(async {
            let (mut seq, bench) = bench(&one_target(2, 1), Options::default()).await;
            let (_send, mut events) = events();
            approve(&mut seq, &mut events).await;
            bench.spy.0.lock().unwrap().fail_record = Some(stopped_at);
            let (ended, ()) = tokio::join!(run(&mut seq, &mut events), async {
                bench.exposing(2).await;
                sleep(Duration::from_millis(100)).await;
                bench.phd2.send_event("GuidingStopped", &[]);
            });
            let _ = paused(ended);
            assert_eq!(bench.marks().len(), 1);
            assert_eq!(exposures(&bench.indi), 2);
            drop(seq);
            let Bench {
                root,
                spy,
                _mount: mount,
                gate,
                ..
            } = bench;
            drop((gate, mount));
            // An aborted task lets go of the journal once it is run again.
            sleep(Duration::from_millis(100)).await;

            spy.0.lock().unwrap().fail_record = None;
            let session = reopen(&root, &spy).await.unwrap();
            let report = session.report.clone().unwrap();
            assert!(!report.must_stop(), "{report:?}");
            let states = frame_states(vec![frame(1), frame(2)], &report);
            assert_eq!(
                matches!(states[0].1, FrameState::Saved),
                saved,
                "{stopped_at}: {states:?}"
            );
            assert!(
                matches!(states[1].1, FrameState::NotTaken { attempts: 0, .. }),
                "{states:?}"
            );
            // The mark outlives the restart.
            let journal = fs::read_to_string(root.directory().join("journal.jsonl")).unwrap();
            assert!(journal.contains("\"guiding_interrupted\""));
        });
    }
}

#[test]
fn a_loss_while_a_dither_is_being_prepared_withdraws_it() {
    // An event right before the reply of the last read, the same with time to
    // be read first, and a star lost in silence, which only the watch sees.
    for (event, pause, star) in [
        (true, Duration::ZERO, false),
        (true, Duration::from_millis(300), false),
        (false, Duration::from_millis(1500), true),
    ] {
        runtime(async {
            let (mut seq, bench) = bench(&one_target(3, 1), short_star_loss()).await;
            let (_send, mut events) = events();
            approve(&mut seq, &mut events).await;
            let (ended, ()) = tokio::join!(run(&mut seq, &mut events), async {
                bench.exposing(2).await;
                let events: &[&str] = if event { &["Paused"] } else { &[] };
                // Only the preparation of a `dither` asks this now.
                bench.phd2.before_reply("get_settling", events, pause);
                if star {
                    bench.phd2_receives("get_settling", 2).await;
                    bench.phd2.lose_star(None);
                }
            });
            let why = paused(ended);
            assert!(matches!(why, Pause::GuiderLost(_)), "{why}");
            assert_eq!(bench.phd2_commands(), [1, 0, 1, 0], "{why}");
            let again = paused(run(&mut seq, &mut events).await);
            assert!(matches!(again, Pause::GuiderLost(_)), "{again}");
            assert_eq!(bench.phd2_commands(), [1, 0, 1, 0]);
            assert_eq!(exposures(&bench.indi), 2);
        });
    }
}

#[test]
fn a_loss_while_the_first_guide_is_being_prepared_withdraws_it() {
    runtime(async {
        let (mut seq, bench) = bench(&one_target(1, 1), Options::default()).await;
        let (_send, mut events) = events();
        approve(&mut seq, &mut events).await;
        bench
            .phd2
            .before_reply("get_settling", &["GuidingStopped"], Duration::ZERO);
        let why = paused(run(&mut seq, &mut events).await);
        assert!(matches!(why, Pause::GuiderLost(_)), "{why}");
        let again = paused(run(&mut seq, &mut events).await);
        assert!(matches!(again, Pause::GuiderLost(_)), "{again}");
        assert_eq!(bench.phd2_sent("guide"), 0);
        assert_eq!(exposures(&bench.indi), 1);
    });
}

#[test]
fn a_star_loss_past_the_limit_that_ends_during_a_cooling_wait_still_pauses() {
    runtime(async {
        let mut plan = one_target(2, 0);
        plan.cooling = Some(Cooling {
            target_celsius: -10.0,
            tolerance_celsius: 1.0,
        });
        let (mut seq, bench) = bench(&plan, short_star_loss()).await;
        let (_send, mut events) = events();
        approve(&mut seq, &mut events).await;
        // Another client, to warm the camera so that the next light waits.
        let (other, mut claims) = Client::new(bench.indi.address());
        other.connect(LONG).await.unwrap();
        until(&other, |s| {
            s.switch(CAMERA, "CONNECTION", "CONNECT")
                .settled()
                .is_some()
        })
        .await;
        let camera = claims.take(CAMERA).unwrap();
        let set = |celsius: f64| {
            let command = Command::Number(vec![("CCD_TEMPERATURE_VALUE".to_string(), celsius)]);
            camera.send("CCD_TEMPERATURE", command, LONG)
        };
        let (ended, ()) = tokio::join!(run(&mut seq, &mut events), async {
            bench.exposing(2).await;
            let _ = set(5.0).await;
            let deadline = Instant::now() + LONG;
            while bench.saved() < 1 {
                assert!(Instant::now() < deadline);
                sleep(Duration::from_millis(10)).await;
            }
            // At least 1.2 s without a star, and the star back well before
            // the wait ends.
            sleep(Duration::from_millis(100)).await;
            bench.phd2.set_frame_time(Duration::from_millis(40));
            bench.phd2.lose_star(Some(30));
            sleep(Duration::from_secs(4)).await;
            let _ = set(-10.0).await;
        });
        let why = paused(ended);
        assert!(
            matches!(&why, Pause::GuiderLost(why) if why.contains("locked star")),
            "{why}"
        );
        assert_eq!(exposures(&bench.indi), 2);
    });
}

#[test]
fn a_star_loss_past_the_limit_that_ends_while_the_sequence_is_paused_still_pauses() {
    runtime(async {
        let (mut seq, bench) = bench(&one_target(2, 0), short_star_loss()).await;
        let (send, mut events) = events();
        approve(&mut seq, &mut events).await;
        let (ended, ()) = tokio::join!(run(&mut seq, &mut events), async {
            bench.exposing(2).await;
            send.send(DeviceEvent::Appeared {
                device: "another".into(),
            })
            .unwrap();
        });
        assert!(matches!(paused(ended), Pause::DevicesChanged(_)));
        bench.phd2.set_frame_time(Duration::from_millis(40));
        bench.phd2.lose_star(Some(30));
        sleep(Duration::from_secs(4)).await;
        seq.acknowledge_device_change();
        let why = paused(run(&mut seq, &mut events).await);
        assert!(matches!(why, Pause::GuiderLost(_)), "{why}");
        assert_eq!(exposures(&bench.indi), 2);
    });
}

// The mount.

/// The operator's own go-to, to somewhere else, until the mount tracks there.
async fn go_elsewhere(bench: &Bench) {
    let there = OfDate::new(Hours::new(6.4).unwrap(), degrees(30.0)).unwrap();
    let sent = bench
        .gate
        .goto(there, Some(PierSide::West), None)
        .await
        .unwrap();
    assert_eq!(sent.outcome, Outcome::Done, "{sent:?}");
    wait_for_phase(&bench.gate, Phase::Tracking).await;
}

#[test]
fn a_go_to_from_outside_during_a_solve_is_not_taken_for_the_target() {
    runtime(async {
        let (mut seq, bench) = bench(&one_target(2, 1), Options::default()).await;
        let (_send, mut events) = events();
        approve(&mut seq, &mut events).await;
        let (started, solving) = oneshot::channel();
        let (release, released) = oneshot::channel();
        *bench.solving.lock().unwrap() = Some((started, released));
        let (ended, ()) = tokio::join!(run(&mut seq, &mut events), async {
            solving.await.unwrap();
            go_elsewhere(&bench).await;
            release.send(()).unwrap();
        });
        let why = paused(ended);
        assert!(
            matches!(&why, Pause::NotCentered(why) if why.contains("outside")),
            "{why}"
        );
        assert_eq!(bench.go_tos(), 2);
        assert_eq!(bench.phd2_sent("guide"), 0);
        assert_eq!(exposures(&bench.indi), 1);
        assert_eq!(bench.saved(), 0);
    });
}

#[test]
fn a_command_from_outside_after_the_approval_asks_for_it_again() {
    for go_to in [true, false] {
        runtime(async {
            let (mut seq, bench) = bench(&one_target(1, 1), Options::default()).await;
            let (_send, mut events) = events();
            approve(&mut seq, &mut events).await;
            if go_to {
                go_elsewhere(&bench).await;
            } else {
                let _ = bench.gate.set_tracking(Tracking::On, None).await.unwrap();
                wait_for_phase(&bench.gate, Phase::Tracking).await;
            }
            let moved = bench.mount_commands();
            let why = paused(run(&mut seq, &mut events).await);
            assert!(matches!(why, Pause::NeedsApproval { .. }), "{why}");
            assert_eq!(bench.mount_commands(), moved);
            assert_eq!(exposures(&bench.indi), 0);
        });
    }
}

#[test]
fn guiding_with_tracking_off_pauses_and_nothing_moves_until_approved_again() {
    runtime(async {
        let (mut seq, bench) = bench(&one_target(3, 1), Options::default()).await;
        let (_send, mut events) = events();
        approve(&mut seq, &mut events).await;
        let (ended, ()) = tokio::join!(run(&mut seq, &mut events), async {
            bench.exposing(2).await;
            let _ = bench.gate.set_tracking(Tracking::Off, None).await.unwrap();
        });
        let pause = paused(ended);
        assert!(matches!(pause, Pause::NotTracking(_)), "{pause}");
        assert_eq!(bench.saved(), 1);
        assert!(!bench.marks().is_empty());
        let (sent, moved) = (bench.phd2_commands(), bench.mount_commands());
        assert_eq!(sent, [1, 0, 1, 0]);

        let again = paused(run(&mut seq, &mut events).await);
        assert!(matches!(again, Pause::NeedsApproval { .. }), "{again}");
        assert_eq!(bench.phd2_commands(), sent);
        assert_eq!(bench.mount_commands(), moved);
        assert_eq!(exposures(&bench.indi), 2);
    });
}

#[test]
fn an_unknown_mount_gets_no_go_to_or_guide_even_with_an_approval() {
    runtime(async {
        let (mut seq, bench) = bench(&one_target(1, 1), Options::default()).await;
        let (_send, mut events) = events();
        approve(&mut seq, &mut events).await;
        bench.gate.connection_lost();
        let (moved, sent) = (bench.mount_commands(), bench.phd2_commands());
        let pause = paused(run(&mut seq, &mut events).await);
        assert!(matches!(pause, Pause::NotTracking(_)), "{pause}");
        assert_eq!(bench.mount_commands(), moved);
        assert_eq!(bench.phd2_commands(), sent);
        assert_eq!(exposures(&bench.indi), 0);

        // Confirmed again, the old approval does not count.
        confirm(&bench.gate, false).await;
        let pause = paused(run(&mut seq, &mut events).await);
        assert!(matches!(pause, Pause::NeedsApproval { .. }), "{pause}");
        assert_eq!(bench.go_tos(), 0);
    });
}

#[test]
fn a_target_that_would_need_the_meridian_flip_is_not_slewed_to() {
    runtime(async {
        let (mut seq, bench) = bench(&one_target(3, 1), Options::default()).await;
        let (_send, mut events) = events();
        let side = approve(&mut seq, &mut events).await;
        assert_eq!(side, PierSide::West);
        let (ended, ()) = tokio::join!(run(&mut seq, &mut events), async {
            bench.exposing(2).await;
            let _ = bench.gate.set_tracking(Tracking::Off, None).await.unwrap();
        });
        assert!(matches!(paused(ended), Pause::NotTracking(_)));
        // The target has crossed the meridian with the mount still west.
        bench.indi.set_sidereal_time(6.3);
        // Until the gate has read the new time.
        let deadline = Instant::now() + LONG;
        while goto::predict(&*bench.gate, first_target(), Fixed.utc().unwrap())
            .is_ok_and(|p| p.hour_angle.hours().get() < 0.0)
        {
            assert!(Instant::now() < deadline, "the time did not move on");
            sleep(Duration::from_millis(20)).await;
        }
        let moved = bench.mount_commands();
        let pause = paused(run(&mut seq, &mut events).await);
        assert!(matches!(pause, Pause::FlipNeeded(_)), "{pause}");
        assert!(seq.pointing_mut().approve_target(side).is_err());
        assert_eq!(bench.mount_commands(), moved);
        assert_eq!(exposures(&bench.indi), 2);
    });
}

#[test]
fn a_recalibration_the_operator_asks_for_is_made_by_the_next_guide() {
    runtime(async {
        let (mut seq, bench) = bench(&one_target(1, 1), Options::default()).await;
        let (_send, mut events) = events();
        approve(&mut seq, &mut events).await;
        seq.pointing_mut().approve_recalibration().unwrap();
        assert_eq!(run(&mut seq, &mut events).await, Ended::Finished);
        let guides: Vec<_> = bench
            .journal()
            .into_iter()
            .filter(|line| line.contains("\"kind\":\"guide\""))
            .collect();
        // The bench's own calibration, then the sequence's.
        assert_eq!(guides.len(), 2, "{guides:#?}");
        assert!(guides[1].contains("\"recalibrate\":true"), "{guides:#?}");
    });
}

#[test]
fn a_calibration_that_cannot_be_reused_pauses_with_the_offer_and_guides_nothing() {
    runtime(async {
        let (mut seq, bench) = bench(&one_target(1, 1), Options::default()).await;
        let (_send, mut events) = events();
        approve(&mut seq, &mut events).await;
        // Not the data the record was made with.
        bench.phd2.change(|s| s.calibration.x_rate = 9.0);
        let pause = paused(run(&mut seq, &mut events).await);
        assert!(
            matches!(&pause, Pause::RecalibrationOffered(why) if why.contains("recalibration")),
            "{pause}"
        );
        assert_eq!(bench.phd2_sent("guide"), 0);
        assert_eq!(exposures(&bench.indi), 1);
        seq.pointing_mut().approve_recalibration().unwrap();
        assert_eq!(run(&mut seq, &mut events).await, Ended::Finished);
        assert_eq!(bench.phd2_sent("guide"), 1);
    });
}

#[test]
fn sync_data_needs_acknowledgment_before_the_sequence_points() {
    runtime(async {
        let options = Options {
            sync_data: true,
            ..Options::default()
        };
        let (mut seq, bench) = bench(&one_target(1, 1), options).await;
        let (_send, mut events) = events();
        let moved = bench.mount_commands();
        let pause = paused(run(&mut seq, &mut events).await);
        let Pause::SyncData(sync) = pause else {
            panic!("{pause}");
        };
        assert_eq!(sync.points, 2);
        let mut other = sync.clone();
        other.points = 1;
        assert!(seq.pointing_mut().acknowledge_sync(&other).is_err());
        let again = paused(run(&mut seq, &mut events).await);
        assert!(matches!(again, Pause::SyncData(_)), "{again}");
        assert_eq!(bench.mount_commands(), moved);
        assert_eq!(exposures(&bench.indi), 0);

        seq.pointing_mut().acknowledge_sync(&sync).unwrap();
        approve(&mut seq, &mut events).await;
        assert_eq!(run(&mut seq, &mut events).await, Ended::Finished);
    });
}

#[test]
fn a_cutoff_under_way_starts_no_exposure() {
    runtime(async {
        let (mut seq, bench) = bench(&one_target(2, 1), Options::default()).await;
        let (_send, mut events) = events();
        approve(&mut seq, &mut events).await;
        // A cutoff of a target already past its limit.
        let meridian = Meridian {
            h_min: Duration::from_secs(1),
            h_max: Some(Duration::from_secs(30)),
            h_end: Some(Duration::from_secs(3600)),
            cutoff_lead: Some(Duration::from_secs(20)),
            exposure_margin: None,
        };
        let proposal = cutoff_proposal(&meridian, &limits()).unwrap();
        let plan = proposal
            .approve(proposal.h_max(), proposal.h_end())
            .unwrap();
        let lst = bench.indi.sidereal_time();
        let past = postvorta_model::OfDate::new(
            Hours::new((lst - 0.1).rem_euclid(24.0)).unwrap(),
            degrees(20.0),
        )
        .unwrap();
        let mut cutoff = bench.gate.cutoff(plan, past);
        let _ = cutoff.tick().await;
        assert!(bench.gate.cutoff_underway());
        let moved = bench.mount_commands();
        let pause = paused(run(&mut seq, &mut events).await);
        assert!(pause.to_string().contains("cutoff"), "{pause}");
        assert_eq!(exposures(&bench.indi), 0);
        assert_eq!(bench.mount_commands(), moved);
    });
}

// The tracking cutoff follows the sequence. With `bench`'s settings it begins
// 840 s past the meridian; the two targets are half an hour apart.

fn with_cutoff() -> Options {
    Options {
        cutoff: true,
        ..Options::default()
    }
}

impl Bench {
    /// Moves the mount's sidereal time to where `target` is `h` seconds past
    /// the meridian.
    fn at_hour_angle(&self, target: J2000, h: f64) {
        let ra = to_of_date(target, Fixed.utc().unwrap()).ra().get();
        self.indi.set_sidereal_time(ra + h / 3600.0);
    }

    fn tracking_offs(&self) -> usize {
        self.indi
            .received()
            .iter()
            .filter(|r| r.element.attribute("device") == Some(MOUNT))
            .filter(|r| r.element.attribute("name") == Some("TELESCOPE_TRACK_STATE"))
            .filter(|r| {
                r.element
                    .children
                    .iter()
                    .any(|c| c.attribute("name") == Some("TRACK_OFF") && c.text == "On")
            })
            .count()
    }

    /// Nothing is sent while `target` is short of the cutoff, and tracking is
    /// turned off once it is past its start.
    async fn cut_off_only_past(&self, target: J2000) {
        let sent = self.tracking_offs();
        self.at_hour_angle(target, 700.0);
        sleep(Duration::from_millis(500)).await;
        assert_eq!(self.tracking_offs(), sent);
        assert!(!self.gate.cutoff_underway());
        self.at_hour_angle(target, 850.0);
        let deadline = Instant::now() + LONG;
        while self.tracking_offs() == sent {
            assert!(Instant::now() < deadline, "{:?}", self.alerts);
            sleep(Duration::from_millis(20)).await;
        }
        wait_for_phase(&self.gate, Phase::Stopped).await;
        assert_eq!(self.tracking_offs(), sent + 1);
    }
}

#[test]
fn on_a_plan_of_two_targets_the_cutoff_is_the_one_of_the_target_being_imaged() {
    // Both orders: in the first, the target left behind is far past its own
    // limit when the one being imaged is not yet.
    let (first, second) = (("First", first_target()), ("Second", second_target()));
    for (one, then) in [(first, second), (second, first)] {
        runtime(async {
            let plan = plan_of(vec![
                lights(one.0, one.1, 1, 1),
                lights(then.0, then.1, 1, 1),
            ]);
            let (mut seq, bench) = bench(&plan, with_cutoff()).await;
            let (_send, mut events) = events();
            approve(&mut seq, &mut events).await;
            approve(&mut seq, &mut events).await;
            assert_eq!(run(&mut seq, &mut events).await, Ended::Finished);
            bench.cut_off_only_past(then.1).await;
        });
    }
}

#[test]
fn darks_and_bias_after_a_light_keep_the_limit_of_that_target() {
    let dark = Block::Dark {
        seconds: EXPOSURE,
        count: 1,
        gain: 139,
        offset: 21,
    };
    let bias = Block::Bias {
        seconds: EXPOSURE,
        count: 1,
        gain: 139,
        offset: 21,
    };
    for calibration in [dark, bias] {
        runtime(async {
            let plan = plan_of(vec![
                lights("First", first_target(), 1, 1),
                calibration.clone(),
            ]);
            let (mut seq, bench) = bench(&plan, with_cutoff()).await;
            let (_send, mut events) = events();
            approve(&mut seq, &mut events).await;
            let pause = paused(run(&mut seq, &mut events).await);
            assert!(matches!(pause, Pause::NeedsCover { .. }), "{pause}");
            bench.cut_off_only_past(first_target()).await;
        });
    }
}

#[test]
fn a_confirmed_mount_with_no_go_to_is_cut_off_at_the_limit_of_its_reported_position() {
    runtime(async {
        // `bench` confirms the mount and turns tracking on, with no go-to.
        let (_seq, bench) = bench(&one_target(1, 1), with_cutoff()).await;
        let ra = *bench
            .client
            .snapshot()
            .number(MOUNT, "EQUATORIAL_EOD_COORD", "RA")
            .settled()
            .unwrap();
        bench
            .indi
            .set_sidereal_time((ra + 700.0 / 3600.0).rem_euclid(24.0));
        sleep(Duration::from_millis(500)).await;
        assert_eq!(bench.tracking_offs(), 0);
        assert!(!bench.gate.cutoff_underway());
        bench
            .indi
            .set_sidereal_time((ra + 850.0 / 3600.0).rem_euclid(24.0));
        wait_for_phase(&bench.gate, Phase::Stopped).await;
        assert_eq!(bench.tracking_offs(), 1);
    });
}

#[test]
fn after_a_centering_correction_the_cutoff_is_still_the_targets_own() {
    runtime(async {
        // The first image solves 0.1 h of right ascension short of the
        // target, so the mount is then sent 0.1 h beyond it.
        let target = first_target();
        let short = J2000::new(Hours::new(5.9).unwrap(), target.dec()).unwrap();
        let options = Options {
            solves: Some(vec![short, target]),
            ..with_cutoff()
        };
        let (mut seq, bench) = bench(&one_target(1, 1), options).await;
        let (_send, mut events) = events();
        approve(&mut seq, &mut events).await;
        assert_eq!(run(&mut seq, &mut events).await, Ended::Finished);
        assert_eq!(bench.go_tos(), 2);
        // By the coordinates last sent, 850 s would be about 490 s.
        bench.cut_off_only_past(target).await;
    });
}

// Devices.

#[test]
fn a_camera_appearing_during_the_slew_starts_no_centering_exposure() {
    runtime(async {
        let (mut seq, bench) = bench(&one_target(1, 1), Options::default()).await;
        let mut watch: DeviceWatch = bench.client.device_events();
        approve(&mut seq, &mut watch).await;
        let (ended, ()) = tokio::join!(run(&mut seq, &mut watch), async {
            let deadline = Instant::now() + LONG;
            while bench.go_tos() < 1 {
                assert!(Instant::now() < deadline, "no go-to");
                sleep(Duration::from_millis(5)).await;
            }
            assert_ne!(bench.gate.state(), State::Known(Phase::Tracking));
            bench.indi.add_camera(&format!("{CAMERA} 2"));
        });
        let pause = paused(ended);
        assert!(matches!(pause, Pause::DevicesChanged(_)), "{pause}");
        assert_eq!(exposures(&bench.indi), 0);
        assert_eq!(bench.go_tos(), 1);
        assert_eq!(bench.phd2_sent("guide"), 0);
    });
}

#[test]
fn a_camera_appearing_while_the_camera_is_set_up_starts_no_centering_exposure() {
    runtime(async {
        let (mut seq, bench) = bench(&one_target(1, 1), Options::default()).await;
        let mut watch: DeviceWatch = bench.client.device_events();
        approve(&mut seq, &mut watch).await;
        // The gain and offset are not answered until the test says.
        bench.indi.ignore_next(CAMERA, "CCD_CONTROLS");
        let (ended, ()) = tokio::join!(run(&mut seq, &mut watch), async {
            let deadline = Instant::now() + LONG;
            while !commanded(&bench.indi, CAMERA)
                .iter()
                .any(|name| name == "CCD_CONTROLS")
            {
                assert!(Instant::now() < deadline, "no setting");
                sleep(Duration::from_millis(5)).await;
            }
            bench.indi.add_camera(&format!("{CAMERA} 2"));
            bench.indi.update(
                CAMERA,
                "CCD_CONTROLS",
                postvorta_testkit::indi::State::Ok,
                &[("Gain", "139"), ("Offset", "21")],
            );
        });
        let pause = paused(ended);
        assert!(matches!(pause, Pause::DevicesChanged(_)), "{pause}");
        assert_eq!(exposures(&bench.indi), 0);
        assert_eq!(bench.phd2_sent("guide"), 0);
    });
}

#[test]
fn a_device_change_while_a_command_is_being_prepared_withdraws_it() {
    // The record each command waits for before it is sent.
    for (kind, before) in [
        ("\"kind\":\"goto\"", (0, [0, 0, 1, 0])),
        ("\"kind\":\"guide\"", (1, [0, 0, 1, 0])),
        ("\"kind\":\"dither\"", (1, [1, 0, 1, 0])),
    ] {
        runtime(async {
            let (mut seq, bench) = bench(&one_target(2, 1), Options::default()).await;
            let (send, mut events) = events();
            approve(&mut seq, &mut events).await;
            let held = bench.spy.stall_record(kind);
            let ended = held
                .during(run(&mut seq, &mut events), async {
                    send.send(DeviceEvent::Appeared {
                        device: "another".into(),
                    })
                    .unwrap();
                    held.release.send(()).unwrap();
                })
                .await;
            let pause = paused(ended);
            assert!(matches!(pause, Pause::DevicesChanged(_)), "{kind}: {pause}");
            assert_eq!((bench.go_tos(), bench.phd2_commands()), before, "{kind}");
            // Nothing was sent, so the mount's state is as it was.
            assert!(matches!(bench.gate.state(), State::Known(_)), "{kind}");
        });
    }
}

#[test]
fn a_device_change_during_a_centering_exposure_lets_it_finish_and_corrects_nothing() {
    runtime(async {
        let (mut seq, bench) = bench(&one_target(1, 1), Options::default()).await;
        // A first solution off the target, which asks for a correction.
        let off = J2000::new(first_target().ra(), degrees(20.2)).unwrap();
        bench._solver.script(&[
            Run::new(&solved(off), 0),
            Run::new(&solved(first_target()), 0),
        ]);
        let (send, mut events) = events();
        approve(&mut seq, &mut events).await;
        let (ended, ()) = tokio::join!(run(&mut seq, &mut events), async {
            bench.exposing(1).await;
            send.send(DeviceEvent::Appeared {
                device: "another".into(),
            })
            .unwrap();
        });
        let pause = paused(ended);
        assert!(matches!(pause, Pause::DevicesChanged(_)), "{pause}");
        assert_eq!(exposures(&bench.indi), 1);
        assert_eq!(bench.go_tos(), 1);
        // The image under way was delivered and kept.
        assert!(
            bench
                .root
                .files()
                .iter()
                .any(|name| name.starts_with("unclaimed/") && name.ends_with(".fits"))
        );
    });
}

#[test]
fn a_driver_restart_or_a_hot_plug_pauses_and_says_to_check_guiding() {
    for restart in [true, false] {
        runtime(async {
            let (mut seq, bench) = bench(&one_target(3, 1), Options::default()).await;
            // Subscribed after the role checks, as the wiring is to.
            let mut watch: DeviceWatch = bench.client.device_events();
            approve(&mut seq, &mut watch).await;
            let (ended, ()) = tokio::join!(run(&mut seq, &mut watch), async {
                bench.exposing(2).await;
                if restart {
                    bench.indi.restart_mount_driver();
                } else {
                    bench.indi.add_camera("ZWO CCD Other");
                }
            });
            let pause = paused(ended);
            assert!(matches!(pause, Pause::DevicesChanged(_)), "{pause}");
            assert!(pause.to_string().contains("guiding"), "{pause}");
            assert_eq!(exposures(&bench.indi), 2);
            let sent = bench.phd2_commands();
            assert_eq!(sent, [1, 0, 1, 0]);
        });
    }
}

// What the journal holds of text from outside.

/// The journal, once it has the pause after the approval's.
async fn journal_after_the_pause(bench: &Bench) -> String {
    let deadline = Instant::now() + LONG;
    while bench.written("sequence_paused").await.len() < 2 {
        assert!(Instant::now() < deadline, "no second pause");
        sleep(Duration::from_millis(10)).await;
    }
    bench.journal().join("\n")
}

#[test]
fn a_solver_failure_leaves_no_stderr_or_path_in_the_journal() {
    runtime(async {
        let (mut seq, bench) = bench(&one_target(1, 0), Options::default()).await;
        let (_send, mut events) = events();
        bench._solver.script(&[Run {
            ini: None,
            exit_code: 2,
            hang: false,
        }]);
        // Made up, and put together here so that no home path is in the source.
        let path = format!("/{}/example-operator/stars/d50", "home");
        bench
            ._solver
            .say_on_stderr(&format!("cannot open {path}\n"));
        approve(&mut seq, &mut events).await;
        let pause = paused(run(&mut seq, &mut events).await);
        assert!(matches!(pause, Pause::NotCentered(_)), "{pause}");
        // The operator is told what the solver said.
        assert!(pause.to_string().contains(&path), "{pause}");
        let journal = journal_after_the_pause(&bench).await;
        assert!(!journal.contains("example-operator"), "{journal}");
        assert!(!journal.contains("cannot open"), "{journal}");
        assert!(
            journal.contains("the solver failed: exit code 2"),
            "{journal}"
        );
    });
}

#[test]
fn a_phd2_error_leaves_none_of_its_text_in_the_journal() {
    const SERIAL: &str = "EXAMPLE-SN-0001";
    // An error reply to the command, one to a read before it, a failed
    // settle and a failed calibration.
    for fault in ["guide", "get_settling", "settle", "calibration"] {
        runtime(async {
            let (mut seq, bench) = bench(&one_target(1, 0), Options::default()).await;
            let (_send, mut events) = events();
            approve(&mut seq, &mut events).await;
            let message = format!("camera {SERIAL} did not respond");
            match fault {
                "settle" => bench.phd2.fail_next_settle(&message),
                "calibration" => {
                    bench.phd2.fail_next_calibration(&message);
                    seq.pointing_mut().approve_recalibration().unwrap();
                }
                method => bench.phd2.fail_next(method, &message),
            }
            let pause = paused(run(&mut seq, &mut events).await);
            assert!(pause.to_string().contains(&message), "{fault}: {pause}");
            let journal = journal_after_the_pause(&bench).await;
            assert!(!journal.contains(SERIAL), "{fault}: {journal}");
            assert!(!journal.contains("did not respond"), "{fault}: {journal}");
            assert!(journal.contains("left out of the journal"), "{journal}");
        });
    }
}

// The second side of the pier (ADR 0037). With `bench`'s settings `H_end` is
// 3600 s and the lead 60 s. At the fake's sidereal time this target is about
// half an hour past the meridian, so a go-to to it ends on the east side.

fn east_target() -> J2000 {
    J2000::new(Hours::new(4.5).unwrap(), degrees(20.0)).unwrap()
}

fn long_lights(seconds: f64) -> Block {
    let mut block = lights("East", east_target(), 1, 1);
    if let Block::Light { seconds: long, .. } = &mut block {
        *long = seconds;
    }
    block
}

fn darks(seconds: f64) -> Block {
    Block::Dark {
        seconds,
        count: 1,
        gain: 139,
        offset: 21,
    }
}

fn all_saved(seq: &Seq) -> bool {
    seq.frame_states()
        .iter()
        .all(|(_, state)| *state == FrameState::Saved)
}

#[test]
fn at_the_second_side_limit_tracking_is_turned_off_and_the_sequence_pauses() {
    runtime(async {
        let plan = plan_of(vec![lights("East", east_target(), 1, 1), darks(EXPOSURE)]);
        let (mut seq, bench) = bench(&plan, with_cutoff()).await;
        let (_send, mut events) = events();
        assert_eq!(approve(&mut seq, &mut events).await, PierSide::East);
        let pause = paused(run(&mut seq, &mut events).await);
        assert!(matches!(pause, Pause::NeedsCover { .. }), "{pause}");
        assert_eq!(bench.tracking_offs(), 0);
        let (moved, go_tos) = (bench.phd2_sent("guide"), bench.go_tos());

        bench.at_hour_angle(east_target(), 3545.0);
        wait_for_phase(&bench.gate, Phase::Stopped).await;
        assert_eq!(bench.tracking_offs(), 1);
        seq.confirm_covered(1, None).await.unwrap();
        let taken = exposures(&bench.indi);
        let pause = paused(run(&mut seq, &mut events).await);
        let Pause::SecondSideLimit(cut) = &pause else {
            panic!("{pause}");
        };
        assert_eq!(cut.tracking_off, TrackingOff::Confirmed);
        assert!(
            pause.to_string().contains("tracking was confirmed off"),
            "{pause}"
        );
        bench
            .written_saying("sequence_paused", "second side of the pier was reached")
            .await;
        // Said once. The mount does not track, so the dark is taken (ADR 0046).
        bench.indi.set_image(dark_image());
        assert_eq!(run(&mut seq, &mut events).await, Ended::Finished);
        assert_eq!(exposures(&bench.indi), taken + 1);
        assert!(all_saved(&seq));
        // Nothing started motion after the cutoff.
        assert_eq!(bench.phd2_sent("guide"), moved);
        assert_eq!(bench.go_tos(), go_tos);
        assert_eq!(bench.tracking_offs(), 1);
    });
}

#[test]
fn on_the_second_side_a_light_or_a_dark_that_does_not_fit_is_not_started() {
    for plan in [
        plan_of(vec![long_lights(4000.0)]),
        plan_of(vec![lights("East", east_target(), 1, 1), darks(4000.0)]),
    ] {
        runtime(async {
            let (mut seq, bench) = bench(&plan, Options::default()).await;
            let (_send, mut events) = events();
            approve(&mut seq, &mut events).await;
            let mut pause = paused(run(&mut seq, &mut events).await);
            if matches!(pause, Pause::NeedsCover { .. }) {
                seq.confirm_covered(1, None).await.unwrap();
                pause = paused(run(&mut seq, &mut events).await);
            }
            assert!(
                matches!(pause, Pause::NoRoom(NoRoom::Short { .. })),
                "{pause}"
            );
            // The centering image, and the light that fitted before the dark.
            assert_eq!(exposures(&bench.indi), plan.blocks.len());
        });
    }
}

/// [`image_of_800_ms`] as the camera delivers a bias of the same length.
fn bias_image() -> Vec<u8> {
    let mut bytes = image_of_800_ms();
    let light = b"Light Frame";
    let at = bytes.windows(light.len()).position(|w| w == light).unwrap();
    bytes[at..at + light.len()].copy_from_slice(b"Bias Frame ");
    bytes
}

#[test]
fn past_the_cutoff_darks_and_bias_run_while_the_mount_is_stopped_and_no_light_does() {
    let bias = Block::Bias {
        seconds: EXPOSURE,
        count: 2,
        gain: 139,
        offset: 21,
    };
    let dark = Block::Dark {
        seconds: EXPOSURE,
        count: 2,
        gain: 139,
        offset: 21,
    };
    for (calibration, delivered) in [(dark, dark_image()), (bias, bias_image())] {
        runtime(async {
            let plan = plan_of(vec![
                lights("East", east_target(), 1, 1),
                calibration.clone(),
                lights("East", east_target(), 1, 1),
            ]);
            let (mut seq, bench) = bench(&plan, with_cutoff()).await;
            let (_send, mut events) = events();
            approve(&mut seq, &mut events).await;
            let pause = paused(run(&mut seq, &mut events).await);
            assert!(matches!(pause, Pause::NeedsCover { .. }), "{pause}");
            // Past H_end itself: no time is left on that side at all.
            bench.at_hour_angle(east_target(), 3700.0);
            wait_for_phase(&bench.gate, Phase::Stopped).await;
            let pause = paused(run(&mut seq, &mut events).await);
            assert!(matches!(pause, Pause::SecondSideLimit(_)), "{pause}");
            let (taken, moved) = (exposures(&bench.indi), bench.mount_commands());

            seq.confirm_covered(1, None).await.unwrap();
            bench.indi.set_image(delivered.clone());
            // A bias is taken at the camera's shortest time, which the
            // delivered header carries.
            bench.indi.image_follows_the_request();
            let pause = paused(run(&mut seq, &mut events).await);
            assert!(matches!(pause, Pause::NeedsUncover { .. }), "{pause}");
            assert_eq!(exposures(&bench.indi), taken + 2);
            let states = seq.frame_states();
            let saved = states.iter().filter(|(_, s)| *s == FrameState::Saved);
            assert_eq!(saved.count(), 3);

            // The light after them stays held to the limit.
            seq.confirm_uncovered(2, None).await.unwrap();
            let pause = paused(run(&mut seq, &mut events).await);
            assert!(
                matches!(&pause, Pause::Refused(why) if why.contains("cutoff")),
                "{pause}"
            );
            assert_eq!(exposures(&bench.indi), taken + 2);
            assert_eq!(bench.mount_commands(), moved);
        });
    }
}

#[test]
fn a_dark_is_held_to_the_limit_again_if_tracking_starts_before_it_is_sent() {
    runtime(async {
        // A gain of its own, so that the camera has to be set for the dark.
        let dark = Block::Dark {
            seconds: 4000.0,
            count: 1,
            gain: 100,
            offset: 21,
        };
        let plan = plan_of(vec![lights("East", east_target(), 1, 1), dark]);
        let (mut seq, bench) = bench(&plan, Options::default()).await;
        let (_send, mut events) = events();
        approve(&mut seq, &mut events).await;
        let pause = paused(run(&mut seq, &mut events).await);
        assert!(matches!(pause, Pause::NeedsCover { .. }), "{pause}");
        let _ = bench.gate.set_tracking(Tracking::Off, None).await.unwrap();
        wait_for_phase(&bench.gate, Phase::Stopped).await;
        seq.confirm_covered(1, None).await.unwrap();
        let taken = exposures(&bench.indi);
        // The dark passed its check with the mount stopped, and waits for the
        // camera to answer for its gain and offset.
        let settings = || {
            let sent = commanded(&bench.indi, CAMERA);
            sent.iter().filter(|name| *name == "CCD_CONTROLS").count()
        };
        let set = settings();
        bench.indi.ignore_next(CAMERA, "CCD_CONTROLS");
        let (ended, ()) = tokio::join!(run(&mut seq, &mut events), async {
            let deadline = Instant::now() + LONG;
            while settings() == set {
                assert!(Instant::now() < deadline, "no setting");
                sleep(Duration::from_millis(5)).await;
            }
            let _ = bench.gate.set_tracking(Tracking::On, None).await.unwrap();
            wait_for_phase(&bench.gate, Phase::Tracking).await;
            bench.indi.update(
                CAMERA,
                "CCD_CONTROLS",
                postvorta_testkit::indi::State::Ok,
                &[("Gain", "100"), ("Offset", "21")],
            );
        });
        let pause = paused(ended);
        assert!(
            matches!(&pause, Pause::Refused(why) if why.contains("cutoff")),
            "{pause}"
        );
        assert_eq!(exposures(&bench.indi), taken);
        // The operator is told the time left; the journal is not, because
        // beside the record's time it gives the site's longitude.
        assert!(pause.to_string().contains("s are left"), "{pause}");
        bench
            .written_saying("sequence_paused", "before the tracking cutoff")
            .await;
        bench.written_saying("step_outcome", "not sent: ").await;
        let journal = bench.journal().join("\n");
        assert!(
            journal.contains("(left out of the journal) s are left"),
            "{journal}"
        );
        for line in journal.lines().filter(|line| line.contains("s are left")) {
            assert!(
                line.contains("(left out of the journal) s are left"),
                "{line}"
            );
        }
    });
}

#[test]
fn a_dark_checked_while_tracking_goes_by_the_mount_as_it_is_when_sent() {
    for stops in [true, false] {
        runtime(async {
            // A gain of its own, so that the camera has to be set for the dark.
            let dark = Block::Dark {
                seconds: EXPOSURE,
                count: 1,
                gain: 100,
                offset: 21,
            };
            let plan = plan_of(vec![lights("East", east_target(), 1, 1), dark]);
            let (mut seq, bench) = bench(&plan, Options::default()).await;
            let (_send, mut events) = events();
            approve(&mut seq, &mut events).await;
            let pause = paused(run(&mut seq, &mut events).await);
            assert!(matches!(pause, Pause::NeedsCover { .. }), "{pause}");
            seq.confirm_covered(1, None).await.unwrap();
            let mut delivered = dark_image();
            let card = b"GAIN    =                  139";
            let at = delivered.windows(card.len()).position(|w| w == card);
            let at = at.unwrap();
            delivered[at..at + card.len()].copy_from_slice(b"GAIN    =                  100");
            bench.indi.set_image(delivered);
            // 5 s before `H_end − L`: the dark fits, with a few seconds to
            // spare.
            bench.at_hour_angle(east_target(), 3535.0);
            sleep(Duration::from_millis(300)).await;
            let taken = exposures(&bench.indi);
            let settings = || {
                let sent = commanded(&bench.indi, CAMERA);
                sent.iter().filter(|name| *name == "CCD_CONTROLS").count()
            };
            let set = settings();
            bench.indi.ignore_next(CAMERA, "CCD_CONTROLS");
            let (ended, ()) = tokio::join!(run(&mut seq, &mut events), async {
                let deadline = Instant::now() + LONG;
                while settings() == set {
                    assert!(Instant::now() < deadline, "no setting");
                    sleep(Duration::from_millis(5)).await;
                }
                if stops {
                    let _ = bench.gate.set_tracking(Tracking::Off, None).await.unwrap();
                    wait_for_phase(&bench.gate, Phase::Stopped).await;
                }
                // The time to spare when it was first checked runs out.
                sleep(Duration::from_secs(5)).await;
                bench.indi.update(
                    CAMERA,
                    "CCD_CONTROLS",
                    postvorta_testkit::indi::State::Ok,
                    &[("Gain", "100"), ("Offset", "21")],
                );
            });
            if stops {
                assert_eq!(bench.gate.state(), State::Known(Phase::Stopped));
                assert_eq!(ended, Ended::Finished);
                assert_eq!(exposures(&bench.indi), taken + 1);
                assert!(all_saved(&seq));
            } else {
                assert_eq!(bench.gate.state(), State::Known(Phase::Tracking));
                let pause = paused(ended);
                assert!(
                    matches!(&pause, Pause::Refused(why) if why.contains("cutoff")),
                    "{pause}"
                );
                assert_eq!(exposures(&bench.indi), taken);
            }
        });
    }
}

#[test]
fn a_dark_with_an_unknown_mount_is_taken_and_nothing_is_sent_to_the_mount() {
    runtime(async {
        let plan = plan_of(vec![lights("East", east_target(), 1, 1), darks(EXPOSURE)]);
        let (mut seq, bench) = bench(&plan, with_cutoff()).await;
        let (_send, mut events) = events();
        approve(&mut seq, &mut events).await;
        let pause = paused(run(&mut seq, &mut events).await);
        assert!(matches!(pause, Pause::NeedsCover { .. }), "{pause}");
        bench.gate.connection_lost();
        assert!(matches!(bench.gate.state(), State::Unknown(_)));
        seq.confirm_covered(1, None).await.unwrap();
        bench.indi.set_image(dark_image());
        let moved = bench.mount_commands();
        assert_eq!(run(&mut seq, &mut events).await, Ended::Finished);
        assert!(all_saved(&seq));
        assert_eq!(bench.mount_commands(), moved);
    });
}

#[test]
fn past_the_second_side_limit_no_centering_exposure_starts_and_no_go_to_is_sent() {
    // About 3900 s past the meridian.
    let past = J2000::new(Hours::new(3.9).unwrap(), degrees(20.0)).unwrap();
    let plan = plan_of(vec![lights("Past", past, 1, 1)]);
    // With the cutoff, the gate has the limit and refuses the go-to.
    runtime(async {
        let (mut seq, bench) = bench(&plan, with_cutoff()).await;
        let (_send, mut events) = events();
        let pause = paused(run(&mut seq, &mut events).await);
        assert!(
            matches!(&pause, Pause::Refused(why) if why.contains("second side")),
            "{pause}"
        );
        assert_eq!(bench.go_tos(), 0);
        assert_eq!(exposures(&bench.indi), 0);
    });
    // A gate that was given no limit sends it, and the sequence's own budget
    // still starts no exposure there.
    runtime(async {
        let (mut seq, bench) = bench(&plan, Options::default()).await;
        let (_send, mut events) = events();
        approve(&mut seq, &mut events).await;
        let pause = paused(run(&mut seq, &mut events).await);
        assert!(
            matches!(&pause, Pause::NotCentered(why)
                if why.contains("no centering exposure was started")),
            "{pause}"
        );
        assert_eq!(exposures(&bench.indi), 0);
    });
}

#[test]
fn a_cutoff_while_the_last_frame_is_committed_still_pauses_the_sequence() {
    runtime(async {
        let plan = plan_of(vec![lights("East", east_target(), 1, 1), darks(EXPOSURE)]);
        let (mut seq, bench) = bench(&plan, with_cutoff()).await;
        let (_send, mut events) = events();
        approve(&mut seq, &mut events).await;
        let pause = paused(run(&mut seq, &mut events).await);
        assert!(matches!(pause, Pause::NeedsCover { .. }), "{pause}");
        seq.confirm_covered(1, None).await.unwrap();
        bench.indi.set_image(dark_image());
        // The dark is the last frame of the plan.
        let held = bench.spy.stall_record("\"type\":\"frame_saved\"");
        let ended = held
            .during(run(&mut seq, &mut events), async {
                bench.at_hour_angle(east_target(), 3545.0);
                let deadline = Instant::now() + LONG;
                while !bench.gate.cutoff_underway() {
                    assert!(Instant::now() < deadline, "no cutoff");
                    sleep(Duration::from_millis(10)).await;
                }
                held.release.send(()).unwrap();
            })
            .await;
        let pause = paused(ended);
        let Pause::SecondSideLimit(cut) = &pause else {
            panic!("{pause}");
        };
        assert_eq!(cut.tracking_off, TrackingOff::Confirmed);
        assert_eq!(bench.tracking_offs(), 1);
        assert!(
            seq.frame_states()
                .iter()
                .all(|(_, state)| *state == FrameState::Saved)
        );
        // Said once: every frame is saved.
        assert_eq!(run(&mut seq, &mut events).await, Ended::Finished);
    });
}

/// Issue #554: a mount lost while the cutoff waits for PHD2, tracking off not
/// yet sent, is sent nothing, so the pause does not say that it is still to
/// come.
#[test]
fn a_pause_for_a_cutoff_of_an_unknown_mount_does_not_say_it_is_still_to_come() {
    runtime(async {
        let plan = plan_of(vec![lights("East", east_target(), 1, 1), darks(EXPOSURE)]);
        let (mut seq, bench) = bench(&plan, with_cutoff()).await;
        let (_send, mut events) = events();
        approve(&mut seq, &mut events).await;
        let pause = paused(run(&mut seq, &mut events).await);
        assert!(matches!(pause, Pause::NeedsCover { .. }), "{pause}");
        seq.confirm_covered(1, None).await.unwrap();
        bench.indi.set_image(dark_image());
        let held = bench.spy.stall_record("\"type\":\"frame_saved\"");
        let ended = held
            .during(run(&mut seq, &mut events), async {
                bench.phd2.ignore_stop_capture();
                bench.at_hour_angle(east_target(), 3545.0);
                let deadline = Instant::now() + LONG;
                while !bench.gate.cutoff_underway() {
                    assert!(Instant::now() < deadline, "no cutoff");
                    sleep(Duration::from_millis(10)).await;
                }
                bench.gate.connection_lost();
                held.release.send(()).unwrap();
            })
            .await;
        let pause = paused(ended);
        assert!(
            pause
                .to_string()
                .contains("tracking was not confirmed off, so check the mount"),
            "{pause}"
        );
        assert_eq!(bench.tracking_offs(), 0);
    });
}

// The meridian flip (ADR 0011, ADR 0026, ADR 0038, ADR 0048).

/// Past `H_min` (300 s) and short of the window of the first side (900 s less
/// the 60 s lead), in seconds past the meridian.
const FLIP_H: f64 = 600.0;

/// A sequence of three lights of `first_target`, paused by a Stop after the
/// first, the mount tracking on the west side and the target `FLIP_H` past the
/// meridian. Centering after the flip is solved on the target itself.
async fn before_the_flip(
    mut options: Options,
) -> (Seq, Bench, UnboundedSender<DeviceEvent>, Events) {
    options.solves = Some(vec![first_target(), first_target()]);
    let (mut seq, bench) = bench(&one_target(3, 1), options).await;
    let (send, mut events) = events();
    approve(&mut seq, &mut events).await;
    let presses = Presses::default();
    seq.set_stop(presses.since(presses.count()));
    let (ended, ()) = tokio::join!(run(&mut seq, &mut events), async {
        bench.exposing(2).await;
        presses.press();
    });
    assert_eq!(paused(ended), Pause::Stopped);
    seq.set_stop(Presses::default().since(0));
    bench.at_hour_angle(first_target(), FLIP_H);
    (seq, bench, send, events)
}

/// Waits until the gate has read the sidereal time, and takes the question.
async fn offered(seq: &Seq) -> postvorta_motion::FlipPrompt {
    let deadline = Instant::now() + LONG;
    loop {
        match seq.offer_flip() {
            Ok(prompt) => return prompt,
            Err(why) => {
                assert!(Instant::now() < deadline, "{why}");
                sleep(Duration::from_millis(20)).await;
            }
        }
    }
}

fn flips(bench: &Bench) -> Vec<String> {
    bench
        .journal()
        .into_iter()
        .filter(|line| line.contains("\"kind\":\"flip\""))
        .collect()
}

#[test]
fn the_confirmed_flip_stops_phd2_slews_once_and_centers_from_zero_on_the_east_side() {
    runtime(async {
        let (mut seq, bench, _send, mut events) = before_the_flip(with_cutoff()).await;
        let prompt = offered(&seq).await;
        let (go_tos, stops) = (bench.go_tos(), bench.phd2_sent("stop_capture"));
        seq.flip(prompt, &mut events).await.unwrap();

        // PHD2 was stopped before the flip's go-to and again before the
        // centering's, which starts from the target itself.
        assert_eq!(bench.phd2_sent("stop_capture"), stops + 2);
        assert_eq!(bench.go_tos(), go_tos + 2);
        wait_for_phase(&bench.gate, Phase::Tracking).await;
        assert!(matches!(
            bench.gate.second_side(),
            postvorta_motion::SecondSide::Watched { .. }
        ));
        // The flip's own step is recorded, and ended `done`.
        let found = flips(&bench);
        assert_eq!(found.len(), 1, "{found:?}");
        bench
            .written_saying("step_outcome", "\"outcome\":\"done\"")
            .await;
        // Neither guiding nor the sequence resumed by themselves.
        assert_eq!(bench.phd2_sent("guide"), 1);
        assert_eq!(bench.saved(), 1);
        // The first side's cutoff did not begin, and nothing turned tracking
        // off.
        assert!(!bench.gate.cutoff_underway());
        assert_eq!(bench.tracking_offs(), 0);
    });
}

#[test]
fn after_the_flip_guiding_is_started_by_the_next_step_and_the_sequence_goes_on() {
    runtime(async {
        let (mut seq, bench, _send, mut events) = before_the_flip(with_cutoff()).await;
        let prompt = offered(&seq).await;
        seq.flip(prompt, &mut events).await.unwrap();
        let (guides, go_tos) = (bench.phd2_sent("guide"), bench.go_tos());
        // The calibration made in this process is reused by PHD2 for the east
        // side; one saved from before a restart is checked against the side
        // (ADR 0016, tested in calibration_restart.rs).
        assert_eq!(run(&mut seq, &mut events).await, Ended::Finished);
        assert_eq!(bench.saved(), 3);
        assert_eq!(bench.phd2_sent("guide"), guides + 1);
        // The target was not slewed to again, and nothing turned tracking off.
        assert_eq!(bench.go_tos(), go_tos);
        assert_eq!(bench.tracking_offs(), 0);
    });
}

#[test]
fn a_flip_is_not_offered_before_h_min_and_not_for_an_unknown_mount_and_sends_nothing() {
    runtime(async {
        let (seq, bench, _send, _events) = before_the_flip(with_cutoff()).await;
        let (go_tos, commands) = (bench.go_tos(), bench.phd2_commands());
        bench.at_hour_angle(first_target(), 100.0);
        let deadline = Instant::now() + LONG;
        loop {
            match seq.offer_flip() {
                Err(why) if why.too_early() => break,
                other => {
                    assert!(Instant::now() < deadline, "{:?}", other.map(|_| ()));
                    sleep(Duration::from_millis(20)).await;
                }
            }
        }
        // Past `H_min` it is offered; a lost connection withdraws the mount's
        // state and with it the offer.
        bench.at_hour_angle(first_target(), FLIP_H);
        let _ = offered(&seq).await;
        bench.gate.connection_lost();
        assert!(matches!(
            seq.offer_flip(),
            Err(postvorta_core::pointing::NoOffer::NotOnTarget(_)
                | postvorta_core::pointing::NoOffer::Refused(_))
        ));
        assert_eq!(bench.go_tos(), go_tos);
        assert_eq!(bench.phd2_commands(), commands);
        assert!(flips(&bench).is_empty());
    });
}

#[test]
fn a_confirmation_for_a_mount_that_became_unknown_sends_nothing() {
    runtime(async {
        let (mut seq, bench, _send, mut events) = before_the_flip(with_cutoff()).await;
        let prompt = offered(&seq).await;
        bench.gate.connection_lost();
        let (go_tos, commands) = (bench.go_tos(), bench.phd2_commands());
        let refused = seq.flip(prompt, &mut events).await.unwrap_err();
        assert!(matches!(refused, Pause::Refused(_)), "{refused}");
        assert_eq!(bench.go_tos(), go_tos);
        assert_eq!(bench.phd2_commands(), commands);
        assert!(flips(&bench).is_empty());
    });
}

#[test]
fn a_flip_the_driver_rejects_makes_the_mount_unknown_and_is_not_repeated() {
    runtime(async {
        let (mut seq, bench, _send, mut events) = before_the_flip(with_cutoff()).await;
        let prompt = offered(&seq).await;
        // The driver rejects a go-to this far from the meridian and aborts.
        bench.indi.set_mount_goto_limit(Some(0.05));
        let go_tos = bench.go_tos();
        let failed = seq.flip(prompt, &mut events).await.unwrap_err();
        assert!(matches!(failed, Pause::FlipFailed(_)), "{failed}");
        assert!(matches!(bench.gate.state(), State::Unknown(_)));
        assert_eq!(bench.go_tos(), go_tos + 1);
        // No retry and no centering; the next run sends nothing either.
        let moved = (bench.mount_commands(), bench.phd2_commands());
        let again = paused(run(&mut seq, &mut events).await);
        assert!(matches!(again, Pause::NotTracking(_)), "{again}");
        assert!(seq.offer_flip().is_err());
        assert_eq!((bench.mount_commands(), bench.phd2_commands()), moved);
        // The step ended unknown or failed, never done.
        let found = flips(&bench);
        assert_eq!(found.len(), 1);
        assert!(
            !bench
                .journal()
                .iter()
                .any(|line| line.contains("step_outcome")
                    && line.contains("\"outcome\":\"done\"")
                    && line.contains(&format!("\"step\":{}", step_of(&found[0])))),
            "{:?}",
            bench.journal()
        );
    });
}

/// The `step` number of an intent record.
fn step_of(line: &str) -> u64 {
    let start = line.find('{').unwrap();
    let value: serde_json::Value = serde_json::from_str(&line[start..]).unwrap();
    value["step"].as_u64().unwrap_or_else(|| panic!("{line}"))
}

#[test]
fn a_solve_that_fails_after_the_flip_leaves_the_mount_known_and_nothing_resumes() {
    runtime(async {
        let (mut seq, bench, _send, mut events) = before_the_flip(with_cutoff()).await;
        let prompt = offered(&seq).await;
        bench._solver.script(&[Run::new(NO_SOLUTION_INI, 1)]);
        let sent = bench.phd2_sent("guide");
        let failed = seq.flip(prompt, &mut events).await.unwrap_err();
        assert!(matches!(failed, Pause::NotCentered(_)), "{failed}");
        // The flip is `done` and the mount stays known and tracking.
        wait_for_phase(&bench.gate, Phase::Tracking).await;
        let found = flips(&bench);
        assert_eq!(found.len(), 1);
        let flip_step = step_of(&found[0]);
        let deadline = Instant::now() + LONG;
        while !bench.journal().iter().any(|line| {
            line.contains("step_outcome")
                && line.contains("\"outcome\":\"done\"")
                && line.contains(&format!("\"step\":{flip_step}"))
        }) {
            assert!(Instant::now() < deadline, "{:?}", bench.journal());
            sleep(Duration::from_millis(10)).await;
        }
        // Guiding and the sequence did not resume.
        assert_eq!(bench.phd2_sent("guide"), sent);
        assert_eq!(bench.saved(), 1);
    });
}

/// What goes wrong with the guide after the flip.
#[derive(Clone, Copy, Debug)]
enum GuideFault {
    ErrorReply,
    FailedSettle,
    NoSettleDone,
    DroppedConnection,
}

#[test]
fn a_guide_that_fails_after_the_flip_pauses_sends_nothing_more_and_a_later_limit_still_cuts_off() {
    for fault in [
        GuideFault::ErrorReply,
        GuideFault::FailedSettle,
        GuideFault::NoSettleDone,
        GuideFault::DroppedConnection,
    ] {
        runtime(async {
            let (mut seq, bench, _send, mut events) = before_the_flip(Options {
                settle_expires: matches!(fault, GuideFault::NoSettleDone),
                ..with_cutoff()
            })
            .await;
            let prompt = offered(&seq).await;
            seq.flip(prompt, &mut events).await.unwrap();
            match fault {
                GuideFault::ErrorReply => bench.phd2.fail_next("guide", "no star"),
                GuideFault::FailedSettle => bench.phd2.fail_next_settle("timed-out waiting"),
                GuideFault::NoSettleDone => bench.phd2.withhold_settle_done(),
                GuideFault::DroppedConnection => bench.phd2.drop_before_reply("guide", true),
            }
            let pause = paused(run(&mut seq, &mut events).await);
            assert!(matches!(pause, Pause::GuiderLost(_)), "{fault:?}: {pause}");
            // The flip stays done, the mount stays known, no exposure starts.
            assert_eq!(bench.saved(), 1, "{fault:?}");
            assert!(matches!(bench.gate.state(), State::Known(_)), "{fault:?}");
            let sent = (bench.phd2_commands(), bench.mount_commands());
            let again = paused(run(&mut seq, &mut events).await);
            assert!(matches!(again, Pause::GuiderLost(_)), "{fault:?}: {again}");
            assert_eq!(
                (bench.phd2_commands(), bench.mount_commands()),
                sent,
                "{fault:?}"
            );
            assert_eq!(bench.saved(), 1, "{fault:?}");
            // The limit of the second side still turns tracking off. A lost
            // PHD2 is waited for until the limit (ADR 0081), so the time is
            // past it.
            bench.at_hour_angle(first_target(), 3605.0);
            let deadline = Instant::now() + LONG;
            while bench.tracking_offs() == 0 {
                assert!(Instant::now() < deadline, "{fault:?}: {:?}", bench.alerts);
                sleep(Duration::from_millis(20)).await;
            }
            assert_eq!(bench.tracking_offs(), 1, "{fault:?}");
        });
    }
}

/// Issue #291: the limit arrives with lights unsaved.
#[test]
fn past_the_cutoff_skipping_the_lights_reaches_the_darks() {
    runtime(async {
        let plan = plan_of(vec![long_lights(4000.0), darks(EXPOSURE)]);
        let (mut seq, bench) = bench(&plan, with_cutoff()).await;
        let (_send, mut events) = events();
        approve(&mut seq, &mut events).await;
        let pause = paused(run(&mut seq, &mut events).await);
        assert!(matches!(pause, Pause::NoRoom(_)), "{pause}");
        bench.at_hour_angle(east_target(), 3700.0);
        wait_for_phase(&bench.gate, Phase::Stopped).await;
        let pause = paused(run(&mut seq, &mut events).await);
        assert!(matches!(pause, Pause::SecondSideLimit(_)), "{pause}");
        let (taken, moved) = (exposures(&bench.indi), bench.mount_commands());

        assert_eq!(seq.skip_lights().len(), 1);
        let pause = paused(run(&mut seq, &mut events).await);
        assert!(matches!(pause, Pause::NeedsCover { .. }), "{pause}");
        seq.confirm_covered(1, None).await.unwrap();
        bench.indi.set_image(dark_image());
        assert_eq!(run(&mut seq, &mut events).await, Ended::Finished);
        assert_eq!(exposures(&bench.indi), taken + 1);
        assert_eq!(bench.mount_commands(), moved);
    });
}

/// With the lights skipped nothing needs the mount on the target: the flip is
/// not offered, and a confirmation given before the skip sends nothing.
#[test]
fn with_the_lights_skipped_no_flip_is_offered_or_made() {
    runtime(async {
        let (mut seq, bench, _send, mut events) = before_the_flip(with_cutoff()).await;
        let prompt = offered(&seq).await;
        let (go_tos, commands) = (bench.go_tos(), bench.phd2_commands());
        assert!(!seq.skip_lights().is_empty());
        assert!(matches!(
            seq.offer_flip(),
            Err(postvorta_core::pointing::NoOffer::NoLights)
        ));
        let refused = seq.flip(prompt, &mut events).await.unwrap_err();
        assert!(matches!(refused, Pause::Refused(_)), "{refused}");
        assert_eq!(bench.go_tos(), go_tos);
        assert_eq!(bench.phd2_commands(), commands);
        assert!(flips(&bench).is_empty());
    });
}
