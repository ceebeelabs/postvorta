//! A rig with no filter wheel, and the deadline of each step of the sequence,
//! read from the configuration, against the fake INDI server.
//!
//! A fake shows that the code and its assumptions agree, not how a camera, a
//! cooler or a wheel behaves, or how long any of them takes.

mod rig;

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use postvorta::config::Config;
use postvorta::wiring::{
    BlockingThreads, DeviceError, Session, capture, capture_without_wheel, connect_camera,
    connect_devices, new_session,
};
use postvorta_core::plan::{Block, Cooling, Plan};
use postvorta_core::sequence::{Ended, Pause, Sequence};
use postvorta_indi::{IndiCamera, IndiFilterWheel};
use postvorta_model::{DeviceEvent, DeviceEvents, FrameId};
use postvorta_store::journal::{Entry, SessionStart};
use postvorta_testkit::indi::{CAMERA, FILTER_WHEEL, FakeIndiServer, State};
use rig::*;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

const STEP_KEYS: [&str; 8] = [
    "camera_connect_seconds",
    "camera_command_seconds",
    "cooler_command_seconds",
    "cooling_wait_seconds",
    "exposure_start_seconds",
    "exposure_download_seconds",
    "wheel_connect_seconds",
    "filter_change_seconds",
];

const WHEEL: &str = "device";
const NO_WHEEL: &str = "none";

/// The configuration, with every deadline at ten seconds but those in `set`.
fn config_with(
    root: &TempRoot,
    indi: SocketAddr,
    wheel: &str,
    set: &[(&str, &str)],
    leave_out: &[&str],
) -> Config {
    let mut text = format!(
        "data_root = '{}'\n[camera]\ndevice = '{CAMERA}'\nserial = '{CAMERA_SERIAL}'\n\
         [indi]\naddress = '{indi}'\n",
        root.path().display()
    );
    text += &match wheel {
        WHEEL => format!("[filter_wheel]\ndevice = '{FILTER_WHEEL}'\nserial = '{WHEEL_SERIAL}'\n"),
        NO_WHEEL => "[filter_wheel]\nnone = true\n".to_owned(),
        _ => String::new(),
    };
    text += "[deadlines]\n";
    for key in STEP_KEYS.iter().filter(|key| !leave_out.contains(key)) {
        let value = set
            .iter()
            .find(|(name, _)| name == key)
            .map_or("10", |(_, value)| value);
        text += &format!("{key} = {value}\n");
    }
    Config::parse(&text).unwrap()
}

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

fn light_block(filter_slot: Option<u32>) -> Block {
    Block::Light {
        target: "Test Target".to_owned(),
        position: None,
        dither_every: 1,
        filter_slot,
        seconds: 0.05,
        count: 1,
        gain: 139,
        offset: 21,
    }
}

fn dark_block() -> Block {
    Block::Dark {
        seconds: 0.05,
        count: 1,
        gain: 139,
        offset: 21,
    }
}

fn bias_block() -> Block {
    Block::Bias {
        seconds: 0.05,
        count: 1,
        gain: 139,
        offset: 21,
    }
}

fn plan_of(blocks: Vec<Block>) -> Plan {
    Plan {
        cooling: Some(Cooling {
            target_celsius: -10.0,
            tolerance_celsius: 1.0,
        }),
        blocks,
    }
}

fn ids(plan: &Plan) -> Vec<FrameId> {
    plan.shots(session_id())
        .iter()
        .map(|(_, shot)| shot.frame)
        .collect()
}

/// The delivered image of another type: the card has the same length.
fn image(kind: &str) -> Vec<u8> {
    let mut bytes = delivery();
    let at = bytes
        .windows(11)
        .position(|window| window == b"Light Frame")
        .unwrap();
    bytes[at..at + 11].copy_from_slice(format!("{kind:<11}").as_bytes());
    bytes
}

async fn session_for(root: &TempRoot, spy: &Spy, plan: &Plan) -> Session {
    new_session(
        root.path().to_owned(),
        session_id(),
        "run-1".into(),
        SessionStart {
            plan: plan.to_json(),
            frames: ids(plan),
        },
        spy.environment(),
        Box::new(spy.clone()),
    )
    .await
    .unwrap()
}

fn saved_files(root: &TempRoot) -> Vec<String> {
    let mut files: Vec<String> = root
        .files()
        .into_iter()
        .filter(|name| name.ends_with(".fits"))
        .collect();
    files.sort();
    files
}

type WheelSequence = Sequence<IndiCamera, IndiFilterWheel, BlockingThreads, Clock>;

struct Bench {
    server: FakeIndiServer,
    root: TempRoot,
    client: postvorta_indi::Client,
    clock: Clock,
}

/// A rig with a wheel, whose steps have the deadlines of `set`.
async fn with_wheel(plan: &Plan, set: &[(&str, &str)]) -> (WheelSequence, Bench) {
    let (server, spy, root) = (fake(), Spy::default(), TempRoot::new());
    let session = session_for(&root, &spy, plan).await;
    let config = config_with(&root, server.address(), WHEEL, set, &[]);
    let steps = config.step_deadlines().unwrap();
    let devices = connect_devices(&config, steps.devices().unwrap(), &session)
        .await
        .unwrap();
    homed(&devices.client).await;
    until(&devices.client, |s| {
        s.number(CAMERA, "CCD_EXPOSURE", "CCD_EXPOSURE_VALUE")
            .settled()
            .is_some()
    })
    .await;
    let client = devices.client.clone();
    let clock = Clock::default();
    let sequence = Sequence::new(
        capture(session, devices),
        plan.clone(),
        session_id(),
        clock.clone(),
        steps.cooling_wait,
    )
    .unwrap()
    .with_poll(Duration::from_millis(20));
    (
        sequence,
        Bench {
            server,
            root,
            client,
            clock,
        },
    )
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

/// How the journal says the last step ended, and what the device reported.
fn last_outcome(root: &TempRoot, sequence: WheelSequence) -> (String, String) {
    // The journal is read once the capture path has let it go.
    drop(sequence);
    let entries = root.entries();
    entries
        .iter()
        .rev()
        .find_map(|entry| match entry {
            Entry::StepOutcome {
                outcome, reported, ..
            } => Some((format!("{outcome:?}"), reported.clone())),
            _ => None,
        })
        .expect("a step outcome")
}

async fn drift_to(bench: &Bench, celsius: f64) {
    let text = celsius.to_string();
    bench.server.update(
        CAMERA,
        "CCD_TEMPERATURE",
        State::Ok,
        &[("CCD_TEMPERATURE_VALUE", &text)],
    );
    until(&bench.client, |s| {
        s.number(CAMERA, "CCD_TEMPERATURE", "CCD_TEMPERATURE_VALUE")
            .settled()
            == Some(&celsius)
    })
    .await;
}

// A rig with no filter wheel

#[test]
fn light_dark_and_bias_blocks_run_with_no_wheel_configured() {
    runtime(async {
        let plan = plan_of(vec![light_block(None), dark_block(), bias_block()]);
        let (server, spy, root) = (fake(), Spy::default(), TempRoot::new());
        let session = session_for(&root, &spy, &plan).await;
        let config = config_with(&root, server.address(), NO_WHEEL, &[], &[]);
        let steps = config.step_deadlines().unwrap();
        assert!(steps.wheel.is_none() && steps.devices().is_none());
        let camera = connect_camera(&config, steps.camera(), &session)
            .await
            .unwrap();
        until(&camera.client, |s| {
            s.number(CAMERA, "CCD_EXPOSURE", "CCD_EXPOSURE_VALUE")
                .settled()
                .is_some()
        })
        .await;
        let mut sequence = Sequence::new(
            capture_without_wheel(session, camera),
            plan.clone(),
            session_id(),
            Clock::default(),
            steps.cooling_wait,
        )
        .unwrap()
        .with_poll(Duration::from_millis(20));
        let (_keep, mut events) = events();
        let pause = paused(sequence.run(&mut events).await);
        assert!(
            matches!(pause, Pause::NeedsCover { block: 1, .. }),
            "{pause}"
        );
        server.set_image(image("Dark Frame"));
        sequence.confirm_covered(1, None).await.unwrap();
        let pause = paused(sequence.run(&mut events).await);
        assert!(
            matches!(pause, Pause::NeedsCover { block: 2, .. }),
            "{pause}"
        );
        server.set_image(image("Bias Frame"));
        // The bias is taken at the camera's shortest time.
        server.image_follows_the_request();
        sequence.confirm_covered(2, None).await.unwrap();
        assert_eq!(sequence.run(&mut events).await, Ended::Finished);
        drop(sequence);

        // The wheel was never asked for anything, and the files say no filter.
        assert!(
            commanded(&server, FILTER_WHEEL).is_empty(),
            "{:?}",
            commanded(&server, FILTER_WHEEL)
        );
        let ids = ids(&plan);
        assert_eq!(
            saved_files(&root),
            [
                format!("Test-Target/nofilter/lights/{}.fits", ids[0]),
                format!("bias_g139_o21_t-10/biases/{}.fits", ids[2]),
                format!("dark_0.05s_g139_o21_t-10/darks/{}.fits", ids[1]),
            ]
        );
        let bytes = std::fs::read(
            root.directory()
                .join(format!("Test-Target/nofilter/lights/{}.fits", ids[0])),
        )
        .unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("FILTER"));
    });
}

#[test]
fn a_plan_naming_a_filter_is_refused_before_anything_is_sent_with_no_wheel() {
    runtime(async {
        let plan = plan_of(vec![dark_block(), light_block(Some(2))]);
        let (server, spy, root) = (fake(), Spy::default(), TempRoot::new());
        let session = session_for(&root, &spy, &plan).await;
        let config = config_with(&root, server.address(), NO_WHEEL, &[], &[]);
        let steps = config.step_deadlines().unwrap();
        let camera = connect_camera(&config, steps.camera(), &session)
            .await
            .unwrap();
        let before = commands(&server);
        let refused = Sequence::new(
            capture_without_wheel(session, camera),
            plan,
            session_id(),
            Clock::default(),
            steps.cooling_wait,
        );
        let error = refused.err().expect("refused").to_string();
        assert!(
            error.contains("block 2") && error.contains("no filter wheel"),
            "{error}"
        );
        assert_eq!(commands(&server), before);
        assert_eq!(exposures(&server), 0);
        assert!(saved_files(&root).is_empty());
    });
}

#[test]
fn no_wheel_named_is_not_none_and_a_wheel_is_not_none_either() {
    runtime(async {
        let (server, spy, root) = (fake(), Spy::default(), TempRoot::new());
        let plan = plan_of(vec![dark_block()]);
        let session = session_for(&root, &spy, &plan).await;
        // Neither a wheel nor `none`: no step is started on a guess.
        let config = config_with(&root, server.address(), "", &[], &[]);
        assert!(config.step_deadlines().is_err());
        let camera = || config.step_deadlines().map(|s| s.camera());
        assert!(camera().is_err());
        let error = connect_camera(&config, rig::DEADLINES.camera, &session)
            .await
            .err()
            .unwrap();
        assert!(
            matches!(error, DeviceError::WheelNotDeclaredAbsent),
            "{error}"
        );
        let error = connect_devices(&config, rig::DEADLINES, &session)
            .await
            .err()
            .unwrap();
        assert!(matches!(error, DeviceError::NotAssigned(_)), "{error}");
        // `none` leaves no wheel to connect through the path that needs one.
        let config = config_with(&root, server.address(), NO_WHEEL, &[], &[]);
        let error = connect_devices(&config, rig::DEADLINES, &session)
            .await
            .err()
            .unwrap();
        assert!(
            matches!(error, DeviceError::NoWheelByConfiguration),
            "{error}"
        );
        assert_eq!(commands(&server), 0);
    });
}

// A wheel that is configured and absent

#[test]
fn a_configured_wheel_that_is_absent_stops_before_the_sequence_with_a_reason() {
    runtime(async {
        let plan = plan_of(vec![light_block(Some(2))]);
        let (server, spy, root) = (fake(), Spy::default(), TempRoot::new());
        let session = session_for(&root, &spy, &plan).await;
        server.remove_device(FILTER_WHEEL);
        let config = config_with(
            &root,
            server.address(),
            WHEEL,
            &[("wheel_connect_seconds", "0.5")],
            &[],
        );
        let steps = config.step_deadlines().unwrap();
        let started = Instant::now();
        let error = connect_devices(&config, steps.devices().unwrap(), &session)
            .await
            .err()
            .expect("stopped");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(matches!(error, DeviceError::Role(_)), "{error}");
        assert!(error.to_string().contains("filter wheel"), "{error}");
        assert_eq!(exposures(&server), 0);
    });
}

#[test]
fn a_wheel_that_goes_away_during_the_sequence_pauses_it_with_the_device_named() {
    runtime(async {
        let plan = plan_of(vec![light_block(Some(2)), light_block(Some(2))]);
        let (mut sequence, bench) = with_wheel(&plan, &[]).await;
        let before = commanded(&bench.server, FILTER_WHEEL).len();
        let (send, mut events) = events();
        send.send(DeviceEvent::Removed {
            device: FILTER_WHEEL.to_owned(),
        })
        .unwrap();
        let pause = paused(sequence.run(&mut events).await);
        assert!(
            matches!(pause, Pause::DevicesChanged(_)) && pause.to_string().contains(FILTER_WHEEL),
            "{pause}"
        );
        assert_eq!(exposures(&bench.server), 0);
        assert_eq!(commanded(&bench.server, FILTER_WHEEL).len(), before);
    });
}

// The deadline of each step. The deadline a test lets expire is short, to
// keep the test short; the steps that have to succeed before it have longer
// ones.

#[test]
fn a_filter_change_that_is_not_answered_by_its_deadline_ends_unknown() {
    runtime(async {
        let plan = plan_of(vec![light_block(Some(2))]);
        let (mut sequence, bench) = with_wheel(&plan, &[("filter_change_seconds", "0.3")]).await;
        bench.server.ignore_next(FILTER_WHEEL, "FILTER_SLOT");
        let (_keep, mut events) = events();
        let started = Instant::now();
        let pause = paused(sequence.run(&mut events).await);
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(
            matches!(&pause, Pause::PathStopped(why) if why.contains("selecting filter slot 2")),
            "{pause}"
        );
        assert_eq!(exposures(&bench.server), 0);
        // Nothing more is sent.
        let again = paused(sequence.run(&mut events).await);
        assert!(matches!(again, Pause::PathStopped(_)), "{again}");
        let (outcome, reported) = last_outcome(&bench.root, sequence);
        assert!(
            outcome.contains("Unknown") && !reported.is_empty(),
            "{outcome} {reported}"
        );
    });
}

#[test]
fn a_cooler_command_that_is_not_answered_by_its_deadline_ends_unknown() {
    runtime(async {
        let plan = plan_of(vec![light_block(Some(2))]);
        // The wait is long: it is the command's own deadline that passes.
        let (mut sequence, bench) = with_wheel(
            &plan,
            &[
                ("cooler_command_seconds", "0.3"),
                ("cooling_wait_seconds", "8"),
            ],
        )
        .await;
        bench.server.ignore_next(CAMERA, "CCD_TEMPERATURE");
        let (_keep, mut events) = events();
        let started = Instant::now();
        let pause = paused(sequence.run(&mut events).await);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        assert!(
            matches!(&pause, Pause::PathStopped(why) if why.contains("setting the cooler")),
            "{pause}"
        );
        assert_eq!(exposures(&bench.server), 0);
        let (outcome, _) = last_outcome(&bench.root, sequence);
        assert!(outcome.contains("Unknown"), "{outcome}");
    });
}

/// Moves the sequence's clock on while real time passes, so that the camera
/// and the sequence are measured against each other.
async fn passing(bench: &Bench, each: Duration, real: Duration) {
    loop {
        bench.clock.waiting().await;
        bench.clock.pass(each);
        tokio::time::sleep(real).await;
    }
}

/// The real driver answers a cooling target Busy at once and Ok at the
/// target (bench of 2027-01-01, docs/01-indi.md, "Cooling"). A cooldown that
/// takes longer than the command's deadline and less than the wait is a
/// cooldown that the sequence waits out.
#[test]
fn a_cooldown_longer_than_the_command_deadline_and_shorter_than_the_wait_takes_frames() {
    runtime(async {
        let plan = plan_of(vec![light_block(Some(2))]);
        let (mut sequence, bench) = with_wheel(
            &plan,
            &[
                ("cooler_command_seconds", "0.3"),
                ("cooling_wait_seconds", "60"),
            ],
        )
        .await;
        // 30 °C at 40 ms a degree: 1.2 s of real time, four times the command's
        // deadline.
        bench.server.cool_per_degree(Duration::from_millis(40));
        let (_keep, mut events) = events();
        let started = Instant::now();
        let ended = tokio::select! {
            ended = sequence.run(&mut events) => ended,
            () = passing(&bench, Duration::from_millis(20), Duration::from_millis(10)) => {
                unreachable!()
            }
        };
        assert!(matches!(ended, Ended::Finished));
        assert!(started.elapsed() > Duration::from_millis(900));
        assert_eq!(exposures(&bench.server), 1);
        // The journal is read once the capture path has let it go.
        drop(sequence);
        let entries = bench.root.entries();
        let cooler = entries.iter().find_map(|entry| match entry {
            Entry::StepOutcome {
                outcome, reported, ..
            } if reported.contains("cooler target") => Some(format!("{outcome:?}")),
            _ => None,
        });
        assert!(cooler.is_some_and(|outcome| outcome.contains("Done")));
    });
}

/// A target the cooler cannot reach: the command was answered, so the path is
/// not stopped, and the wait for the temperature pauses at its deadline.
#[test]
fn a_target_the_cooler_never_reaches_ends_in_the_cooling_timeout_pause() {
    runtime(async {
        let plan = plan_of(vec![light_block(Some(2))]);
        let (mut sequence, bench) = with_wheel(
            &plan,
            &[
                ("cooler_command_seconds", "0.3"),
                ("cooling_wait_seconds", "10"),
            ],
        )
        .await;
        bench.server.cooler_floor(-5.0);
        let (_keep, mut events) = events();
        let ended = tokio::select! {
            ended = sequence.run(&mut events) => ended,
            () = async {
                // The command is answered before the clock moves.
                tokio::time::sleep(Duration::from_millis(500)).await;
                passing(&bench, Duration::from_millis(100), Duration::from_millis(5)).await;
            } => unreachable!(),
        };
        let pause = paused(ended);
        let Pause::CoolingTimedOut { reported, .. } = &pause else {
            panic!("{pause}");
        };
        assert!(reported.contains("busy"), "{reported}");
        assert_eq!(exposures(&bench.server), 0);
        let (outcome, said) = last_outcome(&bench.root, sequence);
        assert!(outcome.contains("Done"), "{outcome}: {said}");
    });
}

#[test]
fn the_wait_for_the_temperature_pauses_at_its_deadline_and_says_what_the_camera_reports() {
    runtime(async {
        let plan = plan_of(vec![light_block(Some(2)), dark_block()]);
        // Cooling has to succeed before the wait that expires, so the wait is
        // long and the clock is moved past it.
        let wait = Duration::from_secs(60);
        let (mut sequence, bench) = with_wheel(&plan, &[("cooling_wait_seconds", "60")]).await;
        let (_keep, mut events) = events();
        let pause = paused(sequence.run(&mut events).await);
        assert!(matches!(pause, Pause::NeedsCover { .. }), "{pause}");
        assert_eq!(exposures(&bench.server), 1);
        // The camera warms past the tolerance and stays there.
        drift_to(&bench, -5.0).await;
        bench.server.set_image(image("Dark Frame"));
        sequence.confirm_covered(1, None).await.unwrap();
        let started = Instant::now();
        let (ended, ()) = tokio::join!(sequence.run(&mut events), async {
            bench.clock.waiting().await;
            bench.clock.pass(wait / 2);
            bench.clock.waiting().await;
            bench.clock.pass(wait / 2);
        });
        let pause = paused(ended);
        let Pause::CoolingTimedOut { waited, reported } = &pause else {
            panic!("{pause}");
        };
        assert!(*waited >= wait, "{waited:?}");
        assert!(started.elapsed() < LONG);
        assert!(reported.contains("-5"), "{reported}");
        assert_eq!(exposures(&bench.server), 1);
    });
}

#[test]
fn a_start_that_is_not_acknowledged_by_its_deadline_ends_unknown() {
    runtime(async {
        let plan = plan_of(vec![light_block(Some(2))]);
        let (mut sequence, bench) = with_wheel(&plan, &[("exposure_start_seconds", "0.3")]).await;
        bench.server.ignore_next(CAMERA, "CCD_EXPOSURE");
        let (_keep, mut events) = events();
        let started = Instant::now();
        let pause = paused(sequence.run(&mut events).await);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        assert!(matches!(pause, Pause::PathStopped(_)), "{pause}");
        let again = paused(sequence.run(&mut events).await);
        assert!(matches!(again, Pause::PathStopped(_)), "{again}");
        assert_eq!(exposures(&bench.server), 1);
        let (outcome, reported) = last_outcome(&bench.root, sequence);
        assert!(
            outcome.contains("Unknown") && !reported.is_empty(),
            "{outcome} {reported}"
        );
        assert!(
            reported.contains("did not acknowledge the exposure's start"),
            "{reported}"
        );
        assert!(saved_files(&bench.root).is_empty());
    });
}

#[test]
fn an_image_that_does_not_arrive_by_the_download_deadline_ends_unknown() {
    runtime(async {
        let plan = plan_of(vec![light_block(Some(2))]);
        let (mut sequence, bench) =
            with_wheel(&plan, &[("exposure_download_seconds", "0.3")]).await;
        // Answered Ok, with the image long after.
        bench.server.ok_before_image(Duration::from_secs(60));
        let (_keep, mut events) = events();
        let started = Instant::now();
        let pause = paused(sequence.run(&mut events).await);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        assert!(matches!(pause, Pause::PathStopped(_)), "{pause}");
        let (outcome, reported) = last_outcome(&bench.root, sequence);
        assert!(outcome.contains("Unknown"), "{outcome}");
        assert!(reported.contains("no image arrived in time"), "{reported}");
        assert!(saved_files(&bench.root).is_empty());
    });
}

#[test]
fn an_image_that_stops_arriving_for_its_deadline_stops_the_path_and_saves_nothing() {
    runtime(async {
        let plan = plan_of(vec![light_block(Some(2))]);
        let (mut sequence, bench) =
            with_wheel(&plan, &[("exposure_download_seconds", "0.5")]).await;
        bench.server.stall_next_blob(3000);
        let (_keep, mut events) = events();
        let started = Instant::now();
        let pause = paused(sequence.run(&mut events).await);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        assert!(
            matches!(&pause, Pause::PathStopped(why) if !why.is_empty()),
            "{pause}"
        );
        assert!(saved_files(&bench.root).is_empty());
        let (_, reported) = last_outcome(&bench.root, sequence);
        assert!(reported.contains("stopped arriving"), "{reported}");
    });
}

#[test]
fn a_camera_setting_that_is_not_answered_by_its_deadline_sends_no_exposure() {
    runtime(async {
        let plan = plan_of(vec![light_block(Some(2))]);
        // Not as short as the others: turning the cooler on comes first and
        // has this deadline too.
        let (mut sequence, bench) = with_wheel(&plan, &[("camera_command_seconds", "5")]).await;
        bench.server.ignore_next(CAMERA, "CCD_CONTROLS");
        let (_keep, mut events) = events();
        let started = Instant::now();
        let pause = paused(sequence.run(&mut events).await);
        // Before the ten seconds that the other deadlines have.
        assert!(started.elapsed() < LONG, "{:?}", started.elapsed());
        assert!(matches!(pause, Pause::PathStopped(_)), "{pause}");
        assert_eq!(exposures(&bench.server), 0);
        let (_, reported) = last_outcome(&bench.root, sequence);
        assert!(!reported.is_empty());
    });
}

#[test]
fn a_connect_that_is_not_answered_by_its_deadline_is_a_stop_with_a_reason() {
    runtime(async {
        let plan = plan_of(vec![light_block(Some(2))]);
        for (key, ignored) in [
            ("camera_connect_seconds", CAMERA),
            ("wheel_connect_seconds", FILTER_WHEEL),
        ] {
            let (server, spy, root) = (fake(), Spy::default(), TempRoot::new());
            let session = session_for(&root, &spy, &plan).await;
            server.ignore_next(ignored, "CONNECTION");
            let config = config_with(&root, server.address(), WHEEL, &[(key, "0.4")], &[]);
            let steps = config.step_deadlines().unwrap();
            let started = Instant::now();
            let error = connect_devices(&config, steps.devices().unwrap(), &session)
                .await
                .err()
                .unwrap_or_else(|| panic!("{key}: connected"));
            assert!(started.elapsed() < Duration::from_secs(5), "{key}");
            assert!(!error.to_string().is_empty(), "{key}");
            assert_eq!(exposures(&server), 0, "{key}");
        }
    });
}

#[test]
fn a_plan_with_a_deadline_missing_is_refused_by_key_before_a_session_starts() {
    runtime(async {
        let (server, root) = (fake(), TempRoot::new());
        for key in STEP_KEYS {
            let config = config_with(&root, server.address(), WHEEL, &[], &[key]);
            let error = config.step_deadlines().err().unwrap().to_string();
            assert!(
                error.contains(&format!("deadlines.{key}")),
                "{key}: {error}"
            );
        }
        // Nothing was reached to find that out.
        assert_eq!(commands(&server), 0);
    });
}
