//! The linear sequence against the fake INDI server: lights, darks and bias
//! through the store's commit, with cooling, pauses and restarts.
//!
//! A fake shows that the code and its assumptions agree, not how a camera, a
//! cooler or a wheel behaves.

mod rig;

use std::fs;
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

use postvorta::wiring::{
    BlockingThreads, ResolutionError, Session, SessionError, capture, mount_gate, new_session,
    resolve_step,
};
use postvorta_core::plan::{Block, Cooling, Plan};
use postvorta_core::pointing::Unpointed;
use postvorta_core::sequence::{Ended, FrameState, Pause, Sequence, frame_states};
use postvorta_core::stop::Presses;
use postvorta_core::{Capture, History, NoWheel};
use postvorta_indi::{Client, IndiCamera, IndiFilterWheel, MountDeadlines};
use postvorta_model::{
    Camera, CameraReport, Degrees, DeviceEvent, DeviceEvents, FrameId, Hours, IntentJournal,
    Outcome, Reading, Why,
};
use postvorta_motion::Limits;
use postvorta_store::commit::Frames;
use postvorta_store::fs::Disk;
use postvorta_store::journal::{
    Cooler, Detachable, Entry, Environment, Finding, FindingDecision, Journal, RecordedStep,
    SessionStart,
};
use postvorta_store::reconcile::{Acceptance, Cover, Report, Resolution, accept, reconcile};
use postvorta_testkit::indi::{
    CAMERA, FILTER_WHEEL, FakeIndiServer, Kind, MOUNT, Member, Property, State,
};
use rig::*;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

type Seq = Sequence<IndiCamera, IndiFilterWheel, BlockingThreads, Clock>;

/// The device events the test sends.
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

fn light_block(count: u32) -> Block {
    Block::Light {
        target: "Test Target".to_owned(),
        position: None,
        dither_every: 1,
        filter_slot: Some(2),
        seconds: 0.05,
        count,
        gain: 139,
        offset: 21,
    }
}

fn dark_block(count: u32) -> Block {
    Block::Dark {
        seconds: 0.05,
        count,
        gain: 139,
        offset: 21,
    }
}

fn bias_block(count: u32) -> Block {
    Block::Bias {
        seconds: 0.05,
        count,
        gain: 139,
        offset: 21,
    }
}

/// The fake reaches its target in 100 ms. A loaded runner takes longer, and
/// no test here may be cut short by that: a test of this wait's expiry moves
/// its [`Clock`] on, or uses [`SHORT_COOLING_WAIT`].
const COOLING_WAIT: Duration = ROOMY;

/// For an expiry that no successful step comes before.
const SHORT_COOLING_WAIT: Duration = Duration::from_millis(600);

fn cooling() -> Cooling {
    Cooling {
        target_celsius: -10.0,
        tolerance_celsius: 1.0,
    }
}

fn plan_of(blocks: Vec<Block>) -> Plan {
    Plan {
        cooling: Some(cooling()),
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

async fn create_for(root: &TempRoot, spy: &Spy, plan: &Plan) -> postvorta::wiring::Session {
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

struct Bench {
    server: FakeIndiServer,
    spy: Spy,
    root: TempRoot,
    client: postvorta_indi::Client,
    clock: Clock,
}

fn sequence_of(
    session: postvorta::wiring::Session,
    devices: postvorta::wiring::Devices,
    plan: &Plan,
    clock: Clock,
    cooling_wait: Duration,
) -> Seq {
    Sequence::new(
        capture(session, devices),
        plan.clone(),
        session_id(),
        clock,
        cooling_wait,
    )
    .unwrap()
    .with_poll(Duration::from_millis(20))
}

async fn start(plan: &Plan) -> (Seq, Bench) {
    start_waiting(plan, COOLING_WAIT).await
}

/// [`start`] with another wait for the temperature.
async fn start_waiting(plan: &Plan, cooling_wait: Duration) -> (Seq, Bench) {
    let (server, spy, root) = (fake(), Spy::default(), TempRoot::new());
    let session = create_for(&root, &spy, plan).await;
    let devices = devices(&root, &server, &session).await.unwrap();
    until(&devices.client, |s| {
        s.number(CAMERA, "CCD_EXPOSURE", "CCD_EXPOSURE_VALUE")
            .settled()
            .is_some()
    })
    .await;
    let client = devices.client.clone();
    let clock = Clock::default();
    (
        sequence_of(session, devices, plan, clock.clone(), cooling_wait),
        Bench {
            server,
            spy,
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

fn saved_files(root: &TempRoot) -> Vec<String> {
    let mut files: Vec<String> = root
        .files()
        .into_iter()
        .filter(|name| name.ends_with(".fits"))
        .collect();
    files.sort();
    files
}

fn cooler_commands(server: &FakeIndiServer) -> Vec<String> {
    commanded(server, CAMERA)
        .into_iter()
        .filter(|name| name.starts_with("CCD_COOLER") || name == "CCD_TEMPERATURE")
        .collect()
}

#[test]
fn a_plan_of_all_three_types_saves_each_frame_once_in_its_folder() {
    runtime(async {
        let plan = plan_of(vec![light_block(2), dark_block(2), bias_block(1)]);
        let (mut sequence, bench) = start(&plan).await;
        let (_keep, mut events) = events();

        // Lights first; the darks wait for the cover.
        let pause = paused(sequence.run(&mut events).await);
        assert!(
            matches!(pause, Pause::NeedsCover { block: 1, .. }),
            "{pause}"
        );
        assert_eq!(exposures(&bench.server), 2);

        bench.server.set_image(image("Dark Frame"));
        sequence.confirm_covered(1, None).await.unwrap();
        let pause = paused(sequence.run(&mut events).await);
        // One word covers one block: the bias block asks for its own.
        assert!(
            matches!(pause, Pause::NeedsCover { block: 2, .. }),
            "{pause}"
        );
        assert_eq!(exposures(&bench.server), 4);

        bench.server.set_image(image("Bias Frame"));
        // The bias is taken at the camera's shortest time.
        bench.server.image_follows_the_request();
        sequence.confirm_covered(2, None).await.unwrap();
        assert_eq!(sequence.run(&mut events).await, Ended::Finished);
        assert_eq!(exposures(&bench.server), 5);

        let ids = ids(&plan);
        let expected: Vec<String> = vec![
            format!("Test-Target/Green/lights/{}.fits", ids[0]),
            format!("Test-Target/Green/lights/{}.fits", ids[1]),
            format!("bias_g139_o21_t-10/biases/{}.fits", ids[4]),
            format!("dark_0.05s_g139_o21_t-10/darks/{}.fits", ids[2]),
            format!("dark_0.05s_g139_o21_t-10/darks/{}.fits", ids[3]),
        ];
        assert_eq!(saved_files(&bench.root), expected);
        for (_, state) in sequence.frame_states() {
            assert_eq!(state, FrameState::Saved);
        }
        // The wheel was asked for the lights only, and once: both are in
        // the same slot.
        assert_eq!(filter_moves(&bench.server), 1);
        // The cooler's target was sent once, and no warm-up ever.
        let cooler = cooler_commands(&bench.server);
        assert_eq!(cooler, ["CCD_TEMPERATURE"], "{cooler:?}");

        drop(sequence);
        let entries = bench.root.entries();
        let saved: Vec<FrameId> = entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::FrameSaved { frame, .. } => Some(*frame),
                _ => None,
            })
            .collect();
        assert_eq!(saved, ids);
        assert!(!entries.iter().any(|entry| matches!(
            entry,
            Entry::StepIntent {
                command: RecordedStep::Cooler {
                    setting: postvorta_store::journal::Cooler::Off
                },
                ..
            }
        )));
    });
}

#[test]
fn a_dark_block_sends_nothing_before_the_cover_is_confirmed() {
    runtime(async {
        let plan = plan_of(vec![dark_block(1), light_block(1)]);
        let (mut sequence, bench) = start(&plan).await;
        let (_keep, mut events) = events();

        let before = commanded(&bench.server, CAMERA);
        let pause = paused(sequence.run(&mut events).await);
        assert!(
            matches!(pause, Pause::NeedsCover { block: 0, .. }),
            "{pause}"
        );
        // Not the cooler either: nothing is sent to the camera at all.
        assert_eq!(commanded(&bench.server, CAMERA), before);
        // A light block takes no cover, and an unknown one is refused.
        assert!(sequence.confirm_covered(1, None).await.is_err());
        assert!(sequence.confirm_covered(7, None).await.is_err());
        paused(sequence.run(&mut events).await);
        assert_eq!(exposures(&bench.server), 0);
    });
}

/// The temperature the camera reports, from the server.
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

#[test]
fn exposures_wait_for_the_temperature_then_the_sequence_pauses_and_asks() {
    runtime(async {
        let plan = plan_of(vec![light_block(1), dark_block(1)]);
        let (mut sequence, bench) = start(&plan).await;
        let (_keep, mut events) = events();
        assert!(matches!(
            paused(sequence.run(&mut events).await),
            Pause::NeedsCover { .. }
        ));
        assert_eq!(exposures(&bench.server), 1);

        // The camera warms past the operator's tolerance.
        drift_to(&bench, -5.0).await;
        bench.server.set_image(image("Dark Frame"));
        sequence.confirm_covered(1, None).await.unwrap();
        // It waits for the operator's time, not longer: half of it is not
        // the end, the whole of it is.
        let started = Instant::now();
        let (ended, ()) = tokio::join!(sequence.run(&mut events), async {
            bench.clock.waiting().await;
            bench.clock.pass(COOLING_WAIT / 2);
            bench.clock.waiting().await;
            bench.clock.pass(COOLING_WAIT / 2);
        });
        match &paused(ended) {
            Pause::CoolingTimedOut { waited, reported } => {
                assert!(*waited >= COOLING_WAIT, "{waited:?}");
                assert!(reported.contains("-5"), "{reported}");
            }
            other => panic!("{other}"),
        }
        assert!(started.elapsed() < LONG);
        assert_eq!(exposures(&bench.server), 1);

        // Back within the tolerance (the edge of it too): the sequence goes on.
        drift_to(&bench, -9.0).await;
        assert_eq!(sequence.run(&mut events).await, Ended::Finished);
        assert_eq!(exposures(&bench.server), 2);
        // Only the target was ever sent: no warm-up, no cooler off.
        assert_eq!(cooler_commands(&bench.server), ["CCD_TEMPERATURE"]);
    });
}

#[test]
fn after_a_restart_each_frame_shows_and_resuming_takes_only_unsaved_ones() {
    runtime(async {
        let plan = plan_of(vec![light_block(1), dark_block(1), dark_block(1)]);
        let (mut sequence, bench) = start(&plan).await;
        let (_keep, mut events) = events();
        let ids = ids(&plan);
        assert!(matches!(
            paused(sequence.run(&mut events).await),
            Pause::NeedsCover { .. }
        ));
        // The first dark's delivery is cut short.
        bench.server.set_image(image("Dark Frame"));
        bench.server.short_next_blob(100);
        sequence.confirm_covered(1, None).await.unwrap();
        let pause = paused(sequence.run(&mut events).await);
        assert!(matches!(pause, Pause::PathStopped(_)), "{pause}");
        drop(sequence);
        let Bench {
            server, spy, root, ..
        } = bench;

        let session = reopen(&root, &spy).await.unwrap();
        let report = session.report.clone().unwrap();
        let states = frame_states(ids.clone(), &report);
        assert_eq!(states[0], (ids[0], FrameState::Saved));
        match &states[1].1 {
            FrameState::NotTaken { attempts: 1, last } => {
                assert!(last.as_deref().unwrap().contains("not saved"), "{last:?}")
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            states[2].1,
            FrameState::NotTaken {
                attempts: 0,
                last: None
            }
        );

        let devices = devices(&root, &server, &session).await.unwrap();
        let before = exposures(&server);
        let mut sequence = Sequence::resume(
            capture(session, devices),
            plan.clone(),
            session_id(),
            Clock::default(),
            COOLING_WAIT,
            &report,
        )
        .unwrap()
        .with_poll(Duration::from_millis(20));
        // The cover is asked for again: nobody said it after the restart.
        assert!(matches!(
            paused(sequence.run(&mut events).await),
            Pause::NeedsCover { block: 1, .. }
        ));
        assert_eq!(exposures(&server), before);
        server.set_image(image("Dark Frame"));
        sequence.confirm_covered(1, None).await.unwrap();
        sequence.confirm_covered(2, None).await.unwrap();
        assert_eq!(sequence.run(&mut events).await, Ended::Finished);
        // Two exposures: the light is not taken again.
        assert_eq!(exposures(&server), before + 2);
        drop(sequence);

        let attempts: Vec<(FrameId, u32)> = root
            .entries()
            .iter()
            .filter_map(|entry| match entry {
                Entry::StepIntent {
                    command: RecordedStep::Exposure { frame, attempt, .. },
                    ..
                } => Some((*frame, *attempt)),
                _ => None,
            })
            .collect();
        assert_eq!(
            attempts,
            [(ids[0], 1), (ids[1], 1), (ids[1], 2), (ids[2], 1)]
        );
        assert_eq!(saved_files(&root).len(), 3);
    });
}

fn acceptance(frame: FrameId) -> Acceptance {
    Acceptance {
        frame,
        attempt: 1,
        finding: Finding::SavedMissingOrChanged,
        decision: FindingDecision::FrameGone,
        command_id: "command-1".into(),
    }
}

#[test]
fn a_lost_saved_frame_needs_attention_and_is_not_retaken_unasked() {
    runtime(async {
        let plan = plan_of(vec![light_block(2)]);
        let (mut sequence, bench) = start(&plan).await;
        let (_keep, mut events) = events();
        let ids = ids(&plan);
        assert_eq!(sequence.run(&mut events).await, Ended::Finished);
        drop(sequence);
        let Bench {
            server, spy, root, ..
        } = bench;
        let lost = format!("Test-Target/Green/lights/{}.fits", ids[0]);
        fs::remove_file(root.directory().join(&lost)).unwrap();

        // The session stops, and says which frame needs the operator.
        let error = reopen(&root, &spy).await.err().unwrap();
        let SessionError::Stopped { report, .. } = error else {
            panic!("{error}")
        };
        let states = frame_states(ids.clone(), &report);
        assert!(
            matches!(states[0].1, FrameState::NeedsAttention(_)),
            "{states:?}"
        );
        assert_eq!(states[1].1, FrameState::Saved);

        // The operator accepts that it is gone.
        drop(root.released());
        let opened = Journal::open(
            root.released(),
            Environment::default(),
            session_id(),
            "run-2".into(),
        )
        .unwrap();
        let (journal, mut found) = reconcile(opened, &Disk).unwrap();
        accept(&journal, &mut found, acceptance(ids[0])).unwrap();
        drop(journal);

        let session = reopen(&root, &spy).await.unwrap();
        let report = session.report.clone().unwrap();
        let devices = devices(&root, &server, &session).await.unwrap();
        let before = exposures(&server);
        let mut sequence = Sequence::resume(
            capture(session, devices),
            plan.clone(),
            session_id(),
            Clock::default(),
            COOLING_WAIT,
            &report,
        )
        .unwrap()
        .with_poll(Duration::from_millis(20));
        let pause = paused(sequence.run(&mut events).await);
        assert!(
            matches!(pause, Pause::NeedsAttention(ref list) if list.len() == 1),
            "{pause}"
        );
        assert_eq!(exposures(&server), before, "not retaken unasked");

        // Asked for, it is a new attempt with a number not used before.
        sequence.retake(ids[0]).unwrap();
        assert!(sequence.retake(ids[1]).is_err());
        // Nothing in the journal says where the cover is.
        let pause = paused(sequence.run(&mut events).await);
        assert!(
            matches!(
                pause,
                Pause::NeedsUncover {
                    not_known: true,
                    ..
                }
            ),
            "{pause}"
        );
        assert_eq!(exposures(&server), before);
        sequence.confirm_uncovered(0, None).await.unwrap();
        assert_eq!(sequence.run(&mut events).await, Ended::Finished);
        assert_eq!(exposures(&server), before + 1);
        drop(sequence);
        assert!(root.directory().join(&lost).exists());
        let second = root.entries().into_iter().any(|entry| {
            matches!(
                entry,
                Entry::StepIntent {
                    command: RecordedStep::Exposure { frame, attempt: 2, .. },
                    ..
                } if frame == ids[0]
            )
        });
        assert!(second);
    });
}

#[test]
fn a_cooler_step_cut_short_by_a_crash_needs_confirmation_first() {
    runtime(async {
        let plan = plan_of(vec![light_block(1)]);
        let (spy, root, server) = (Spy::default(), TempRoot::new(), fake());
        let session = create_for(&root, &spy, &plan).await;
        let (_, written) = session.journal.step_intent(postvorta_model::Intent {
            step: postvorta_model::Step::Cooler(postvorta_model::CoolerSetting::TargetCelsius(
                -10.0,
            )),
            command_id: None,
            cutoff: false,
        });
        written.await.unwrap();
        drop(session);

        let error = reopen(&root, &spy).await.err().unwrap();
        let shown = error.to_string();
        assert!(shown.contains("(set the cooler to -10 °C)"), "{shown}");
        assert_eq!(server.received().len(), 0);

        // A report with that step open does not make a sequence either.
        let session = create_for(&TempRoot::new(), &spy, &plan).await;
        let devices = devices(&root, &server, &session).await.unwrap();
        let report = Report {
            stopped_during: Default::default(),
            frames: vec![],
            problems: vec![],
            accepted: vec![],
            unknown_steps: vec![(
                1,
                RecordedStep::Cooler {
                    setting: Cooler::TargetCelsius(-10.0),
                },
            )],
            set_aside: vec![],
            unclaimed: vec![],
            name_disagreements: vec![],
            torn_journals: vec![],
            last_pause: None,
            answers: Vec::new(),
            skipped_lights: Default::default(),
            cover: Cover::NotKnown,
            light_sides: Vec::new(),
            centered: None,
        };
        let refused = Sequence::resume(
            capture(session, devices),
            plan.clone(),
            session_id(),
            Clock::default(),
            COOLING_WAIT,
            &report,
        );
        assert!(refused.is_err());
        assert!(cooler_commands(&server).is_empty());

        // Once the operator has decided, the session opens.
        drop(root.released());
        resolve_step(
            root.path().to_owned(),
            session_id(),
            "run-2".into(),
            spy.environment(),
            Box::new(spy.clone()),
            Resolution {
                step: 1,
                command_id: "command-1".into(),
                shown_state: Some("the camera reports its temperature".into()),
            },
            |_| {},
        )
        .await
        .map_err(|error: ResolutionError| error.to_string())
        .unwrap();
        drop(reopen(&root, &spy).await.unwrap());
    });
}

#[test]
fn a_device_change_pauses_before_the_next_step_and_sends_the_cooler_target_again() {
    runtime(async {
        let plan = plan_of(vec![light_block(1), dark_block(1)]);
        let (mut sequence, bench) = start(&plan).await;
        let (send, mut events) = events();
        assert!(matches!(
            paused(sequence.run(&mut events).await),
            Pause::NeedsCover { .. }
        ));
        sequence.confirm_covered(1, None).await.unwrap();
        bench.server.set_image(image("Dark Frame"));

        send.send(DeviceEvent::Appeared {
            device: "Other".into(),
        })
        .unwrap();
        let before = commanded(&bench.server, CAMERA).len();
        let pause = paused(sequence.run(&mut events).await);
        assert!(matches!(pause, Pause::DevicesChanged(_)), "{pause}");
        // Still paused until the operator has looked.
        assert!(matches!(
            paused(sequence.run(&mut events).await),
            Pause::DevicesChanged(_)
        ));
        assert_eq!(commanded(&bench.server, CAMERA).len(), before);

        sequence.acknowledge_device_change();
        assert_eq!(sequence.run(&mut events).await, Ended::Finished);
        assert_eq!(cooler_commands(&bench.server).len(), 2);
    });
}

#[test]
fn a_lost_connection_pauses_too() {
    runtime(async {
        let plan = plan_of(vec![light_block(1)]);
        let (mut sequence, bench) = start(&plan).await;
        let (send, mut events) = events();
        send.send(DeviceEvent::Lost {
            reason: "closed".into(),
        })
        .unwrap();
        let pause = paused(sequence.run(&mut events).await);
        assert!(pause.to_string().contains("closed"), "{pause}");
        assert_eq!(exposures(&bench.server), 0);
    });
}

#[test]
fn a_plan_with_a_target_named_like_a_session_folder_starts_nothing() {
    runtime(async {
        let mut plan = plan_of(vec![light_block(1)]);
        if let Block::Light { target, .. } = &mut plan.blocks[0] {
            *target = "Quarantine".to_owned();
        }
        let (spy, root, server) = (Spy::default(), TempRoot::new(), fake());
        let session = create_for(&root, &spy, &plan).await;
        let devices = devices(&root, &server, &session).await.unwrap();
        let before = commanded(&server, CAMERA).len();
        let refused = Sequence::new(
            capture(session, devices),
            plan,
            session_id(),
            Clock::default(),
            COOLING_WAIT,
        );
        let error = refused.err().unwrap().to_string();
        assert!(error.contains("Quarantine"), "{error}");
        assert_eq!(commanded(&server, CAMERA).len(), before);
    });
}

#[test]
fn a_filter_slot_the_wheel_does_not_name_is_refused_before_a_start() {
    runtime(async {
        let mut plan = plan_of(vec![light_block(1)]);
        if let Block::Light { filter_slot, .. } = &mut plan.blocks[0] {
            // The fake wheel has no slot 99.
            *filter_slot = Some(99);
        }
        let (spy, root, server) = (Spy::default(), TempRoot::new(), fake());
        let session = create_for(&root, &spy, &plan).await;
        let devices = devices(&root, &server, &session).await.unwrap();
        let refused = Sequence::new(
            capture(session, devices),
            plan,
            session_id(),
            Clock::default(),
            COOLING_WAIT,
        );
        assert!(refused.err().unwrap().to_string().contains("slot 99"));
    });
}

/// A dark block with these controls, the second block of a plan.
fn dark_with(gain: i32, offset: i32) -> Block {
    Block::Dark {
        seconds: 0.05,
        count: 1,
        gain,
        offset,
    }
}

/// What a new sequence of `plan` is refused for, with a camera that reports
/// what `change` makes of the fake's controls. Nothing may be sent to the
/// controls or the exposure either way.
async fn refusal_of(plan: Plan, change: impl FnOnce(&mut Property)) -> Option<String> {
    let (spy, root, server) = (Spy::default(), TempRoot::new(), fake());
    let session = create_for(&root, &spy, &plan).await;
    let devices = devices(&root, &server, &session).await.unwrap();
    let mut controls = server.property(CAMERA, "CCD_CONTROLS").unwrap();
    change(&mut controls);
    let wanted: Vec<(f64, f64)> = controls
        .members
        .iter()
        .map(|member| (member.range.0, member.range.1))
        .collect();
    server.define(controls);
    until(&devices.client, |s| {
        ["Gain", "Offset"]
            .iter()
            .zip(&wanted)
            .all(|(name, &(min, max))| {
                let range = s.range(CAMERA, "CCD_CONTROLS", name);
                range.map_or(min == max, |r| (r.min, r.max) == (min, max))
            })
    })
    .await;
    let made = Sequence::new(
        capture(session, devices),
        plan,
        session_id(),
        Clock::default(),
        COOLING_WAIT,
    );
    let sent = commanded(&server, CAMERA);
    for name in ["CCD_CONTROLS", "CCD_EXPOSURE"] {
        assert!(sent.iter().all(|sent| sent != name), "{sent:?}");
    }
    made.err().map(|error| error.to_string())
}

#[test]
fn a_gain_or_offset_outside_the_cameras_range_is_refused_before_a_start() {
    runtime(async {
        // The fake camera reports a gain of 0 to 600 and an offset of 0 to
        // 100: gain 139 and offset 21 typed the wrong way round is refused.
        for (gain, offset, said) in [
            (
                21,
                139,
                "block 2 asks for offset 139; the camera reports a range of 0 to 100",
            ),
            (
                601,
                21,
                "block 2 asks for gain 601; the camera reports a range of 0 to 600",
            ),
            (
                -1,
                21,
                "block 2 asks for gain -1; the camera reports a range of 0 to 600",
            ),
            (
                139,
                101,
                "block 2 asks for offset 101; the camera reports a range of 0 to 100",
            ),
        ] {
            let plan = plan_of(vec![light_block(1), dark_with(gain, offset)]);
            let refused = refusal_of(plan, |_| {}).await.unwrap();
            assert!(refused.contains(said), "{refused}");
        }
        // The ends of each range are in it.
        for (gain, offset) in [(0, 0), (600, 100)] {
            let plan = plan_of(vec![light_block(1), dark_with(gain, offset)]);
            assert_eq!(refusal_of(plan, |_| {}).await, None);
        }
    });
}

#[test]
fn a_camera_that_reports_no_range_refuses_no_gain_or_offset() {
    runtime(async {
        let plan = plan_of(vec![dark_with(100_000, 100_000)]);
        // A range whose ends are equal is no range (`indiapi.h`).
        let refused = refusal_of(plan, |controls| {
            for member in &mut controls.members {
                member.range = (0.0, 0.0, 0.0);
            }
        });
        assert_eq!(refused.await, None);
    });
}

#[test]
fn resuming_checks_the_range_only_for_blocks_with_frames_to_take() {
    runtime(async {
        let plan = plan_of(vec![light_block(1), dark_block(1)]);
        let (mut sequence, bench) = start(&plan).await;
        let (_keep, mut events) = events();
        assert!(matches!(
            paused(sequence.run(&mut events).await),
            Pause::NeedsCover { .. }
        ));
        drop(sequence);
        let Bench {
            server, spy, root, ..
        } = bench;

        let session = reopen(&root, &spy).await.unwrap();
        let report = session.report.clone().unwrap();
        let devices = devices(&root, &server, &session).await.unwrap();
        // A range that leaves out the gain of both blocks. The light is saved.
        let mut controls = server.property(CAMERA, "CCD_CONTROLS").unwrap();
        controls.members[0].range = (0.0, 100.0, 1.0);
        server.define(controls);
        until(&devices.client, |s| {
            s.range(CAMERA, "CCD_CONTROLS", "Gain")
                .is_some_and(|range| range.max == 100.0)
        })
        .await;
        let refused = Sequence::resume(
            capture(session, devices),
            plan.clone(),
            session_id(),
            Clock::default(),
            COOLING_WAIT,
            &report,
        );
        let why = refused.err().unwrap().to_string();
        assert!(why.contains("block 2 asks for gain 139"), "{why}");
    });
}

#[test]
fn no_serial_or_site_is_in_the_journal_or_a_pause() {
    runtime(async {
        let plan = plan_of(vec![light_block(1), dark_block(1)]);
        let (mut sequence, bench) = start(&plan).await;
        let (_keep, mut events) = events();
        let pause = paused(sequence.run(&mut events).await).to_string();
        drift_to(&bench, 3.0).await;
        bench.server.set_image(image("Dark Frame"));
        sequence.confirm_covered(1, None).await.unwrap();
        let (ended, ()) = tokio::join!(sequence.run(&mut events), async {
            bench.clock.waiting().await;
            bench.clock.pass(COOLING_WAIT);
        });
        let timed_out = paused(ended);
        assert!(
            matches!(timed_out, Pause::CoolingTimedOut { .. }),
            "{timed_out}"
        );
        let timed_out = timed_out.to_string();
        // A driver may put a serial in a device's name. The operator is told
        // the name; no record holds it, the exposure's outcome included.
        drift_to(&bench, -10.0).await;
        let held = bench.spy.stall_record("\"kind\":\"exposure\"");
        let (send, mut changes) = self::events();
        let ended = held
            .during(sequence.run(&mut changes), async {
                send.send(DeviceEvent::Appeared {
                    device: format!("Camera {CAMERA_SERIAL}"),
                })
                .unwrap();
                held.release.send(()).unwrap();
            })
            .await;
        let changed = paused(ended).to_string();
        assert!(changed.contains(CAMERA_SERIAL), "{changed}");
        drop(sequence);
        // The last pause is written before the journal is let go.
        drop(bench.root.released());
        let journal = fs::read_to_string(bench.root.directory().join("journal.jsonl")).unwrap();
        assert!(journal.contains("not sent: a device appeared"), "{journal}");
        assert_eq!(journal.matches("\"sequence_paused\"").count(), 3);
        assert_eq!(journal.matches("\"cover_confirmed\"").count(), 1);
        let text = pause + &timed_out + &journal;
        for secret in [CAMERA_SERIAL, WHEEL_SERIAL, "SITELAT", "zz-invented"] {
            assert!(!text.contains(secret), "{secret}");
        }
    });
}

/// A camera that does nothing, so that the capture path holds the journal and
/// nothing else does.
struct Stub;

impl Camera for Stub {
    fn report(&self) -> CameraReport {
        let never = || Why::NeverReported;
        CameraReport {
            connection: Reading::Unknown(never()),
            serial: Reading::Unknown(never()),
            size: Reading::Unknown(never()),
            pixel_size: Reading::Unknown(never()),
            bayer: Reading::Unknown(never()),
            gain: Reading::Unknown(never()),
            offset: Reading::Unknown(never()),
            gain_range: None,
            exposure_range: None,
            offset_range: None,
            temperature_celsius: Reading::Unknown(never()),
            cooler: Reading::Unknown(never()),
            exposure_seconds: Reading::Unknown(never()),
            unattributed: vec![],
        }
    }

    async fn connect(&self) -> Outcome {
        Outcome::Refused("stub".into())
    }

    async fn disconnect(&self) -> Outcome {
        Outcome::Refused("stub".into())
    }

    async fn set_cooler(&self, _: postvorta_model::CoolerSetting) -> Outcome {
        Outcome::Refused("stub".into())
    }

    async fn expose_when<S, R>(&self, _: postvorta_model::ExposureRequest, _: S, _: R) -> Outcome
    where
        S: postvorta_model::FrameSink + 'static,
        R: FnMut(&CameraReport) -> Result<(), String> + Send,
    {
        Outcome::Refused("stub".into())
    }

    async fn abort(&self) -> Outcome {
        Outcome::Refused("stub".into())
    }

    fn keep_unclaimed(&self, _: Arc<dyn postvorta_model::UnclaimedImages>) {}
}

/// `Journal::drop` joins the writer thread, which waits for a stalled append.
/// The capture path hands the journal to a thread of its own, so a caller
/// that drops it on an executor thread, as one that stops waiting does, is
/// not held.
#[test]
fn dropping_the_capture_path_does_not_wait_for_a_stalled_journal() {
    runtime(async {
        let (spy, root) = (Spy::default(), TempRoot::new());
        let plan = plan_of(vec![light_block(1)]);
        let session = create_for(&root, &spy, &plan).await;
        let held = spy.stall_record("session_ended");
        let journal = session.journal.clone();
        let frames = Frames::new(journal.clone(), Box::new(spy.clone()));
        let path = Capture::new(
            journal.clone(),
            frames,
            History::new(ids(&plan)),
            Stub,
            NoWheel,
            BlockingThreads,
        );
        drop(session);
        let _pending = journal.append(Entry::SessionEnded {
            reason: "test".into(),
        });
        drop(journal);
        held.reached().await;

        let started = Instant::now();
        drop(path);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );
        held.release.send(()).unwrap();
        drop(root.released());
    });
}

/// A holder of the journal other than the capture path, such as the caller's
/// clone of the keeper of the unclaimed images, can be the last one. Its drop
/// is not held by a stalled append either.
#[test]
fn the_last_holder_of_the_journal_is_not_held_by_a_stalled_append() {
    runtime(async {
        let (spy, root) = (Spy::default(), TempRoot::new());
        let plan = plan_of(vec![light_block(1)]);
        let session = create_for(&root, &spy, &plan).await;
        let held = spy.stall_record("session_ended");
        let journal = session.journal.clone();
        let keeper = session.unclaimed.clone();
        drop(session);
        let _pending = journal.append(Entry::SessionEnded {
            reason: "test".into(),
        });
        drop(journal);
        held.reached().await;

        let (done, dropped) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            drop(keeper);
            done.send(()).unwrap();
        });
        let returned = dropped.recv_timeout(Duration::from_secs(1)).is_ok();
        held.release.send(()).unwrap();
        thread.join().unwrap();
        assert!(returned, "dropping the last holder waited for the append");
        drop(root.released());
    });
}

/// The dark waits for its cover, so no exposure is ever recorded.
#[test]
#[should_panic(expected = "ended before the stalled record was written: Paused(NeedsCover")]
fn a_run_that_ends_before_the_stalled_record_says_how_it_ended() {
    runtime(async {
        let plan = plan_of(vec![dark_block(1)]);
        let (mut sequence, bench) = start(&plan).await;
        let (_keep, mut events) = events();
        let held = bench.spy.stall_record("\"kind\":\"exposure\"");
        held.during(sequence.run(&mut events), async {}).await;
    });
}

#[test]
fn cancelling_during_a_stalled_exposure_intent_sends_no_exposure() {
    runtime(async {
        let plan = plan_of(vec![light_block(1)]);
        let (mut sequence, bench) = start(&plan).await;
        let (_keep, mut events) = events();
        let held = bench.spy.stall_record("\"kind\":\"exposure\"");
        tokio::select! {
            ended = sequence.run(&mut events) => panic!("it finished: {ended:?}"),
            () = async {
                held.reached().await;
                tokio::time::sleep(Duration::from_millis(100)).await;
            } => {}
        }
        // The path is left stopped, and the next run sends nothing.
        let pause = paused(sequence.run(&mut events).await);
        assert!(matches!(pause, Pause::PathStopped(_)), "{pause}");
        let started = Instant::now();
        drop(sequence);
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(exposures(&bench.server), 0);
        held.release.send(()).unwrap();
        drop(bench.root.released());
    });
}

#[test]
fn a_light_block_after_calibration_frames_asks_whether_the_cover_is_off() {
    runtime(async {
        let plan = plan_of(vec![dark_block(1), light_block(1)]);
        let (mut sequence, bench) = start(&plan).await;
        let (_keep, mut events) = events();
        bench.server.set_image(image("Dark Frame"));
        sequence.confirm_covered(0, Some("cmd-on")).await.unwrap();
        let pause = paused(sequence.run(&mut events).await);
        assert!(
            matches!(pause, Pause::NeedsUncover { block: 1, .. }),
            "{pause}"
        );
        assert_eq!(exposures(&bench.server), 1);
        // Only a light block after calibration frames takes it.
        assert!(sequence.confirm_uncovered(0, None).await.is_err());
        bench.server.set_image(delivery());
        sequence
            .confirm_uncovered(1, Some("cmd-off"))
            .await
            .unwrap();
        assert_eq!(sequence.run(&mut events).await, Ended::Finished);
        assert_eq!(exposures(&bench.server), 2);
        // The words are in the journal with the commands that gave them.
        drop(sequence);
        drop(bench.root.released());
        let journal = fs::read_to_string(bench.root.directory().join("journal.jsonl")).unwrap();
        let words: Vec<&str> = journal
            .lines()
            .filter(|line| line.contains("\"cover_confirmed\""))
            .collect();
        assert_eq!(words.len(), 2, "{journal}");
        assert!(words[0].contains("\"command_id\":\"cmd-on\""), "{journal}");
        assert!(words[1].contains("\"command_id\":\"cmd-off\""), "{journal}");
        assert!(words[1].contains("\"v\":8"), "{journal}");
    });
}

#[test]
fn the_cooling_wait_covers_the_cooler_command_too() {
    runtime(async {
        let plan = plan_of(vec![light_block(1)]);
        // The command is the first step, so the short wait cuts only it.
        let (mut sequence, bench) = start_waiting(&plan, SHORT_COOLING_WAIT).await;
        let (_keep, mut events) = events();
        // The camera never answers the target; its own deadline is 10 s.
        bench.server.ignore_next(CAMERA, "CCD_TEMPERATURE");
        let started = Instant::now();
        let pause = paused(sequence.run(&mut events).await);
        assert!(matches!(pause, Pause::CoolingTimedOut { .. }), "{pause}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(exposures(&bench.server), 0);
        // The command may have been sent: the path stays stopped, unknown.
        assert!(sequence.capture().stopped().is_some());
        let again = paused(sequence.run(&mut events).await);
        assert!(matches!(again, Pause::PathStopped(_)), "{again}");
        assert_eq!(exposures(&bench.server), 0);
    });
}

#[test]
fn a_device_event_during_the_cooler_command_pauses_before_any_exposure() {
    runtime(async {
        let plan = plan_of(vec![light_block(1)]);
        let (mut sequence, bench) = start(&plan).await;
        let (send, mut events) = events();
        let (ended, ()) = tokio::join!(sequence.run(&mut events), async {
            // The fake takes 100 ms to reach the target.
            tokio::time::sleep(Duration::from_millis(30)).await;
            send.send(DeviceEvent::Removed {
                device: "Other".into(),
            })
            .unwrap();
        });
        assert!(matches!(paused(ended), Pause::DevicesChanged(_)));
        assert_eq!(exposures(&bench.server), 0);
    });
}

#[test]
fn cooling_lost_while_the_exposure_is_prepared_sends_no_exposure() {
    runtime(async {
        let plan = plan_of(vec![light_block(1)]);
        let (mut sequence, bench) = start(&plan).await;
        let (_keep, mut events) = events();
        let held = bench.spy.stall_record("\"kind\":\"exposure\"");
        let ended = held
            .during(sequence.run(&mut events), async {
                drift_to(&bench, -5.0).await;
                held.release.send(()).unwrap();
            })
            .await;
        let pause = paused(ended);
        assert!(
            matches!(&pause, Pause::Refused(why) if why.contains("no longer at its target")),
            "{pause}"
        );
        assert_eq!(exposures(&bench.server), 0);
        // Nothing is outstanding: back at the target, it goes on.
        assert_eq!(sequence.capture().stopped(), None);
        drift_to(&bench, -10.0).await;
        assert_eq!(sequence.run(&mut events).await, Ended::Finished);
        assert_eq!(exposures(&bench.server), 1);
    });
}

/// Holds the camera's gain and offset command for `wait` and runs `during`
/// once it has arrived, while the sequence waits for the camera to take it.
async fn during_delayed_settings<F: std::future::Future<Output = ()>>(
    bench: &Bench,
    sequence: &mut Seq,
    events: &mut Events,
    wait: Duration,
    during: F,
) -> Ended {
    bench.server.delay_next(CAMERA, "CCD_CONTROLS", wait);
    let (ended, ()) = tokio::join!(sequence.run(events), async {
        let limit = Instant::now() + Duration::from_secs(10);
        while !(bench.server.received().iter())
            .any(|r| r.element.attribute("name") == Some("CCD_CONTROLS"))
        {
            assert!(Instant::now() < limit, "the settings were never sent");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        during.await;
    });
    ended
}

#[test]
fn a_device_event_during_delayed_camera_settings_sends_no_exposure() {
    runtime(async {
        let plan = plan_of(vec![light_block(1)]);
        let (mut sequence, bench) = start(&plan).await;
        let (send, mut events) = events();
        let ended = during_delayed_settings(
            &bench,
            &mut sequence,
            &mut events,
            Duration::from_millis(400),
            async {
                send.send(DeviceEvent::Appeared {
                    device: format!("Camera {CAMERA_SERIAL}"),
                })
                .unwrap();
            },
        )
        .await;
        let changed = paused(ended).to_string();
        assert!(changed.contains(CAMERA_SERIAL), "{changed}");
        assert_eq!(exposures(&bench.server), 0);
        // Nothing is outstanding but the device change itself.
        assert_eq!(sequence.capture().stopped(), None);
    });
}

#[test]
fn cooling_lost_during_delayed_camera_settings_sends_no_exposure() {
    runtime(async {
        let plan = plan_of(vec![light_block(1)]);
        let (mut sequence, bench) = start(&plan).await;
        let (_keep, mut events) = events();
        let ended = during_delayed_settings(
            &bench,
            &mut sequence,
            &mut events,
            Duration::from_millis(400),
            drift_to(&bench, -5.0),
        )
        .await;
        let pause = paused(ended);
        assert!(
            matches!(&pause, Pause::Refused(why) if why.contains("no longer at its target")),
            "{pause}"
        );
        assert_eq!(exposures(&bench.server), 0);
        // Back at the target, it goes on.
        assert_eq!(sequence.capture().stopped(), None);
        drift_to(&bench, -10.0).await;
        assert_eq!(sequence.run(&mut events).await, Ended::Finished);
        assert_eq!(exposures(&bench.server), 1);
    });
}

#[test]
fn a_retaken_light_after_darks_asks_whether_the_cover_is_off() {
    runtime(async {
        let plan = plan_of(vec![light_block(2), dark_block(1)]);
        let (mut sequence, bench) = start(&plan).await;
        let (_keep, mut events) = events();
        let ids = ids(&plan);
        assert!(matches!(
            paused(sequence.run(&mut events).await),
            Pause::NeedsCover { .. }
        ));
        bench.server.set_image(image("Dark Frame"));
        sequence.confirm_covered(1, None).await.unwrap();
        assert_eq!(sequence.run(&mut events).await, Ended::Finished);
        drop(sequence);
        let Bench {
            server, spy, root, ..
        } = bench;
        let lost = format!("Test-Target/Green/lights/{}.fits", ids[0]);
        fs::remove_file(root.directory().join(&lost)).unwrap();
        let opened = {
            drop(root.released());
            Journal::open(
                root.released(),
                Environment::default(),
                session_id(),
                "run-2".into(),
            )
            .unwrap()
        };
        let (journal, mut found) = reconcile(opened, &Disk).unwrap();
        accept(&journal, &mut found, acceptance(ids[0])).unwrap();
        drop(journal);

        let session = reopen(&root, &spy).await.unwrap();
        let report = session.report.clone().unwrap();
        let devices = devices(&root, &server, &session).await.unwrap();
        let mut sequence = Sequence::resume(
            capture(session, devices),
            plan.clone(),
            session_id(),
            Clock::default(),
            COOLING_WAIT,
            &report,
        )
        .unwrap()
        .with_poll(Duration::from_millis(20));
        let before = exposures(&server);
        // The missing light is asked for, with the darks taken behind it.
        sequence.retake(ids[0]).unwrap();
        let pause = paused(sequence.run(&mut events).await);
        assert!(
            matches!(pause, Pause::NeedsUncover { block: 0, .. }),
            "{pause}"
        );
        assert_eq!(exposures(&server), before);
        sequence.confirm_uncovered(0, None).await.unwrap();
        server.set_image(delivery());
        assert_eq!(sequence.run(&mut events).await, Ended::Finished);
        assert_eq!(exposures(&server), before + 1);
    });
}

#[test]
fn a_dark_accepted_as_gone_still_means_the_cover_may_be_on_after_a_restart() {
    runtime(async {
        let plan = plan_of(vec![dark_block(1), light_block(1)]);
        let (mut sequence, bench) = start(&plan).await;
        let (_keep, mut events) = events();
        let ids = ids(&plan);
        bench.server.set_image(image("Dark Frame"));
        sequence.confirm_covered(0, None).await.unwrap();
        assert!(matches!(
            paused(sequence.run(&mut events).await),
            Pause::NeedsUncover { block: 1, .. }
        ));
        drop(sequence);
        let Bench {
            server, spy, root, ..
        } = bench;
        let lost = format!("dark_0.05s_g139_o21_t-10/darks/{}.fits", ids[0]);
        fs::remove_file(root.directory().join(&lost)).unwrap();
        drop(root.released());
        let opened = Journal::open(
            root.released(),
            Environment::default(),
            session_id(),
            "run-2".into(),
        )
        .unwrap();
        let (journal, mut found) = reconcile(opened, &Disk).unwrap();
        accept(&journal, &mut found, acceptance(ids[0])).unwrap();
        drop(journal);

        let session = reopen(&root, &spy).await.unwrap();
        let report = session.report.clone().unwrap();
        // Reconcile lists no attempt of the dark, which has a finding only.
        assert!(report.frames.iter().all(|one| one.frame != ids[0]));
        let devices = devices(&root, &server, &session).await.unwrap();
        let mut sequence = Sequence::resume(
            capture(session, devices),
            plan.clone(),
            session_id(),
            Clock::default(),
            COOLING_WAIT,
            &report,
        )
        .unwrap()
        .with_poll(Duration::from_millis(20));
        let before = exposures(&server);
        let pause = paused(sequence.run(&mut events).await);
        assert!(
            matches!(pause, Pause::NeedsUncover { block: 1, .. }),
            "{pause}"
        );
        assert_eq!(exposures(&server), before);
    });
}

#[test]
fn a_sequence_that_points_refuses_a_light_block_with_no_position() {
    runtime(async {
        let (server, spy, root) = (fake(), Spy::default(), TempRoot::new());
        let plan = Plan {
            cooling: None,
            blocks: vec![Block::Light {
                target: "M31".into(),
                position: None,
                dither_every: 1,
                filter_slot: Some(2),
                seconds: 0.05,
                count: 1,
                gain: 139,
                offset: 21,
            }],
        };
        let session = create_for(&root, &spy, &plan).await;
        let devices = devices(&root, &server, &session).await.unwrap();
        let refused = sequence_of(session, devices, &plan, Clock::default(), COOLING_WAIT)
            .with_pointing(Unpointed)
            .err()
            .expect("refused");
        assert!(refused.to_string().contains("no position"), "{refused}");
    });
}

/// Stops the sequence and opens the session again.
async fn restart(
    sequence: Seq,
    bench: Bench,
    plan: &Plan,
) -> (Seq, FakeIndiServer, TempRoot, Report) {
    drop(sequence);
    let Bench {
        server, spy, root, ..
    } = bench;
    let session = reopen(&root, &spy).await.unwrap();
    let report = session.report.clone().unwrap();
    let devices = devices(&root, &server, &session).await.unwrap();
    let sequence = Sequence::resume(
        capture(session, devices),
        plan.clone(),
        session_id(),
        Clock::default(),
        COOLING_WAIT,
        &report,
    )
    .unwrap()
    .with_poll(Duration::from_millis(20));
    (sequence, server, root, report)
}

#[test]
fn the_last_pause_and_its_reason_are_shown_after_a_restart() {
    runtime(async {
        let plan = plan_of(vec![light_block(1), dark_block(1)]);
        let (mut sequence, bench) = start(&plan).await;
        let (_keep, mut events) = events();
        let pause = paused(sequence.run(&mut events).await);
        let (_, _, _, report) = restart(sequence, bench, &plan).await;
        let shown = report.last_pause.expect("a pause");
        assert_eq!(shown.reason, pause.to_string());
        assert!(shown.to_string().contains(&shown.reason), "{shown}");
    });
}

/// A dark and then a light, with the dark's cover confirmed and, with `off`,
/// the cover taken off again; then a restart before the light.
async fn restarted_after_a_dark(off: bool) -> (Seq, FakeIndiServer, TempRoot, Report) {
    let plan = plan_of(vec![dark_block(1), light_block(1)]);
    let (mut sequence, bench) = start(&plan).await;
    let (_keep, mut events) = events();
    bench.server.set_image(image("Dark Frame"));
    sequence.confirm_covered(0, None).await.unwrap();
    paused(sequence.run(&mut events).await);
    if off {
        sequence.confirm_uncovered(1, None).await.unwrap();
    }
    bench.server.set_image(delivery());
    restart(sequence, bench, &plan).await
}

#[test]
fn a_recorded_cover_off_holds_across_a_restart_and_a_cover_on_asks() {
    runtime(async {
        let (mut sequence, server, _root, report) = restarted_after_a_dark(true).await;
        assert_eq!(report.cover, Cover::Off);
        let (_keep, mut events) = events();
        let before = exposures(&server);
        assert_eq!(sequence.run(&mut events).await, Ended::Finished);
        assert_eq!(exposures(&server), before + 1);
    });
    runtime(async {
        let (mut sequence, server, _root, report) = restarted_after_a_dark(false).await;
        assert_eq!(report.cover, Cover::On);
        let (_keep, mut events) = events();
        let before = exposures(&server);
        let pause = paused(sequence.run(&mut events).await);
        assert!(
            matches!(
                pause,
                Pause::NeedsUncover {
                    block: 1,
                    not_known: false,
                    ..
                }
            ),
            "{pause}"
        );
        assert_eq!(exposures(&server), before);
    });
}

#[test]
fn a_cover_that_nothing_settles_is_asked_about_after_a_restart() {
    runtime(async {
        let plan = plan_of(vec![light_block(1)]);
        let (sequence, bench) = start(&plan).await;
        let (mut sequence, server, _root, report) = restart(sequence, bench, &plan).await;
        assert_eq!(report.cover, Cover::NotKnown);
        let (_keep, mut events) = events();
        let before = commanded(&server, CAMERA);
        let pause = paused(sequence.run(&mut events).await);
        assert!(pause.to_string().contains("not known"), "{pause}");
        assert_eq!(commanded(&server, CAMERA), before);
        sequence.confirm_uncovered(0, None).await.unwrap();
        assert_eq!(sequence.run(&mut events).await, Ended::Finished);
    });
}

#[test]
fn a_cover_word_that_cannot_be_journaled_does_not_count() {
    runtime(async {
        let plan = plan_of(vec![dark_block(1), light_block(1)]);
        let (mut sequence, bench) = start(&plan).await;
        let (_keep, mut events) = events();
        bench.spy.0.lock().unwrap().fail_record = Some("cover_confirmed");
        assert!(sequence.confirm_covered(0, None).await.is_err());
        let pause = paused(sequence.run(&mut events).await);
        assert!(
            matches!(pause, Pause::NeedsCover { block: 0, .. }),
            "{pause}"
        );
        // The operator may have covered it all the same.
        assert!(sequence.confirm_uncovered(1, None).await.is_err());
        assert_eq!(exposures(&bench.server), 0);
    });
}

fn lasts(states: &[(FrameId, FrameState)]) -> Vec<Option<String>> {
    states
        .iter()
        .map(|(_, state)| match state {
            FrameState::NotTaken { last, .. } => last.clone(),
            other => panic!("{other:?}"),
        })
        .collect()
}

/// The text of an unsaved frame is the same in the run that tried it and after
/// a restart, whatever ended the attempt.
#[test]
fn the_last_text_comes_from_the_journal_in_this_run_and_after_a_restart() {
    // A delivery cut short, and an exposure withdrawn before it was sent.
    for short in [true, false] {
        runtime(async {
            let plan = plan_of(vec![light_block(1), light_block(1)]);
            let (mut sequence, bench) = start(&plan).await;
            let (_keep, mut events) = events();
            let ids = ids(&plan);
            assert_eq!(lasts(&sequence.frame_states()), [None, None]);
            if short {
                bench.server.short_next_blob(100);
                paused(sequence.run(&mut events).await);
            } else {
                let held = bench.spy.stall_record("\"kind\":\"exposure\"");
                let ended = held
                    .during(sequence.run(&mut events), async {
                        drift_to(&bench, -5.0).await;
                        held.release.send(()).unwrap();
                    })
                    .await;
                paused(ended);
            }
            let now = lasts(&sequence.frame_states());
            assert!(now[0].as_deref().unwrap().contains("not saved"), "{now:?}");
            assert_eq!(now[1], None);

            let (sequence, _, _root, report) = restart(sequence, bench, &plan).await;
            assert_eq!(lasts(&frame_states(ids, &report)), now);
            assert_eq!(lasts(&sequence.frame_states()), now);
        });
    }
}

/// A sequence given a Stop that is counted by `Presses`.
fn stoppable(sequence: &mut Seq) -> Presses {
    let presses = Presses::default();
    sequence.set_stop(presses.since(0));
    presses
}

#[test]
fn a_stop_before_a_run_sends_neither_the_cooler_nor_an_exposure() {
    runtime(async {
        let plan = plan_of(vec![light_block(1)]);
        let (mut sequence, bench) = start(&plan).await;
        let (_keep, mut events) = events();
        stoppable(&mut sequence).press();
        assert_eq!(paused(sequence.run(&mut events).await), Pause::Stopped);
        assert_eq!(exposures(&bench.server), 0);
        assert!(cooler_commands(&bench.server).is_empty());
    });
}

/// A sequence given the flag a quitting process sets, without a press.
fn quittable(sequence: &mut Seq) -> Arc<std::sync::atomic::AtomicBool> {
    let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    sequence.set_stop(Presses::with_quit(flag.clone()).since(0));
    flag
}

#[test]
fn a_quit_before_a_run_sends_neither_the_cooler_nor_an_exposure() {
    runtime(async {
        let plan = plan_of(vec![light_block(1)]);
        let (mut sequence, bench) = start(&plan).await;
        let (_keep, mut events) = events();
        quittable(&mut sequence).store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(paused(sequence.run(&mut events).await), Pause::Stopped);
        assert_eq!(exposures(&bench.server), 0);
        assert!(cooler_commands(&bench.server).is_empty());
    });
}

#[test]
fn a_quit_during_an_exposure_saves_it_and_starts_no_other() {
    runtime(async {
        let plan = plan_of(vec![light_block(3)]);
        let (mut sequence, bench) = start(&plan).await;
        let (_keep, mut events) = events();
        let quitting = quittable(&mut sequence);
        bench.server.ok_before_image(Duration::from_millis(200));
        let quit = async {
            while exposures(&bench.server) == 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            quitting.store(true, std::sync::atomic::Ordering::SeqCst);
        };
        let (ended, ()) = tokio::join!(sequence.run(&mut events), quit);
        assert_eq!(paused(ended), Pause::Stopped);
        assert_eq!(exposures(&bench.server), 1);
        assert_eq!(saved_files(&bench.root).len(), 1);
    });
}

#[test]
fn a_stop_ends_the_wait_for_the_temperature() {
    runtime(async {
        let plan = plan_of(vec![light_block(2)]);
        let (mut sequence, bench) = start(&plan).await;
        let (_keep, mut events) = events();
        let presses = stoppable(&mut sequence);
        bench.server.ok_before_image(Duration::from_millis(200));
        let stop = async {
            while exposures(&bench.server) == 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            // Warm during the first exposure, so that the second waits.
            drift_to(&bench, 15.0).await;
            while saved_files(&bench.root).is_empty() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            presses.press();
        };
        let (ended, ()) = tokio::join!(sequence.run(&mut events), stop);
        // Not the pause at the end of the wait.
        assert_eq!(paused(ended), Pause::Stopped);
        assert_eq!(exposures(&bench.server), 1);
        assert_eq!(sequence.capture().stopped(), None);
    });
}

#[test]
fn a_stop_during_an_exposure_saves_it_and_starts_no_other() {
    runtime(async {
        let plan = plan_of(vec![light_block(3)]);
        let (mut sequence, bench) = start(&plan).await;
        let (_keep, mut events) = events();
        let presses = stoppable(&mut sequence);
        // What is shown while the frames are taken: saved only once the file
        // is under its final name.
        let shown = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = shown.clone();
        let directory = bench.root.directory();
        sequence.observe(move |progress| {
            for (frame, state) in &progress.frames {
                if *state == FrameState::Saved {
                    let path = format!("Test-Target/Green/lights/{frame}.fits");
                    assert!(directory.join(path).is_file());
                }
            }
            seen.lock().unwrap().push(progress.current);
        });
        bench.server.ok_before_image(Duration::from_millis(200));
        let stop = async {
            while exposures(&bench.server) == 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            presses.press();
        };
        let (ended, ()) = tokio::join!(sequence.run(&mut events), stop);
        assert_eq!(paused(ended), Pause::Stopped);
        assert_eq!(exposures(&bench.server), 1);
        assert_eq!(saved_files(&bench.root).len(), 1);
        assert!(shown.lock().unwrap().contains(&Some(ids(&plan)[0])));

        sequence.set_stop(presses.since(presses.count()));
        assert_eq!(sequence.run(&mut events).await, Ended::Finished);
        assert_eq!(saved_files(&bench.root).len(), 3);
    });
}

/// The seconds of each exposure command the camera has had.
fn exposure_requests(server: &FakeIndiServer) -> Vec<String> {
    (server.received().into_iter())
        .filter(|r| r.element.name == "newNumberVector")
        .filter(|r| r.element.attribute("device") == Some(CAMERA))
        .filter(|r| r.element.attribute("name") == Some("CCD_EXPOSURE"))
        .filter_map(|r| r.element.children.first().map(|c| c.text.clone()))
        .collect()
}

/// A bias is taken at the shortest time the camera reports, not at the
/// plan's. The fake reports 0.01 s. What a driver reports is not checked.
#[test]
fn a_bias_is_exposed_for_the_cameras_shortest_time_when_it_reports_one() {
    runtime(async {
        let plan = plan_of(vec![bias_block(1)]);
        let (mut sequence, bench) = start(&plan).await;
        let (_keep, mut events) = events();
        assert_eq!(
            sequence.bias_time(0.05),
            postvorta_core::sequence::BiasTime::Reported(0.01)
        );
        bench.server.set_image(image("Bias Frame"));
        // The delivered header carries the time that was asked for.
        bench.server.image_follows_the_request();
        sequence.confirm_covered(0, None).await.unwrap();
        assert_eq!(sequence.run(&mut events).await, Ended::Finished);
        assert_eq!(exposure_requests(&bench.server), ["0.01"]);
        // The camera's own time needs no word to the operator.
        assert!(sequence.take_notices().is_empty());
        // The camera's own time needs no word to the operator.
        assert!(sequence.take_notices().is_empty());
        assert_eq!(saved_files(&bench.root).len(), 1);
    });
}

/// A camera that reports no shortest time (here, a range that starts at
/// zero) leaves the plan's value, and the sequence says so.
#[test]
fn a_bias_keeps_the_plans_time_when_the_camera_reports_no_shortest_one() {
    runtime(async {
        let plan = plan_of(vec![bias_block(2)]);
        let (mut sequence, bench) = start(&plan).await;
        let (_keep, mut events) = events();
        let mut member = Member::new("CCD_EXPOSURE_VALUE", "0");
        member.range = (0.0, 3600.0, 1.0);
        bench.server.define(Property::new(
            CAMERA,
            "CCD_EXPOSURE",
            Kind::Number,
            "rw",
            vec![member],
        ));
        until(&bench.client, |s| {
            s.range(CAMERA, "CCD_EXPOSURE", "CCD_EXPOSURE_VALUE")
                .is_some_and(|range| range.min == 0.0)
        })
        .await;
        let time = sequence.bias_time(0.05);
        assert_eq!(time, postvorta_core::sequence::BiasTime::Planned(0.05));
        assert!(time.to_string().contains("reports no shortest"), "{time}");
        bench.server.set_image(image("Bias Frame"));
        sequence.confirm_covered(0, None).await.unwrap();
        assert_eq!(sequence.run(&mut events).await, Ended::Finished);
        assert_eq!(exposure_requests(&bench.server), ["0.05", "0.05"]);
        // The operator is told once, not for each frame.
        let told = sequence.take_notices();
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].contains("reports no shortest exposure"), "{told:?}");
        assert!(sequence.take_notices().is_empty());
    });
}

/// How often the wheel was told to move.
fn filter_moves(server: &FakeIndiServer) -> usize {
    let sent = commanded(server, FILTER_WHEEL);
    sent.iter().filter(|name| *name == "FILTER_SLOT").count()
}

/// The wheel is told to move only when the slot it reports is not the one
/// the light needs, not before every light.
#[test]
fn the_filter_is_selected_only_when_the_slot_changes() {
    runtime(async {
        let plan = plan_of(vec![light_block(2), light_block(1)]);
        let (mut sequence, bench) = start(&plan).await;
        let (_keep, mut events) = events();
        assert_eq!(sequence.run(&mut events).await, Ended::Finished);
        assert_eq!(exposures(&bench.server), 3);
        assert_eq!(saved_files(&bench.root).len(), 3);
        assert_eq!(filter_moves(&bench.server), 1);
    });
}

/// Runs the sequence, presses Stop while `held` holds it, and lets it go.
async fn stop_while_held(sequence: &mut Seq, held: Held, events: &mut Events) -> Presses {
    let presses = stoppable(sequence);
    let stop = async {
        presses.press();
        held.release.send(()).unwrap();
    };
    let ended = held.during(sequence.run(events), stop).await;
    assert_eq!(paused(ended), Pause::Stopped);
    assert_eq!(sequence.capture().stopped(), None);
    presses
}

/// A Stop that comes while `hold` holds the run sends neither the cooler
/// target, if `cooled` is false, nor a filter move nor an exposure. The next
/// run takes the frame.
fn a_stop_while_held_sends_nothing_more(cooled: bool, hold: impl Fn(&Spy) -> Held) {
    runtime(async {
        let plan = plan_of(vec![light_block(1)]);
        let (mut sequence, bench) = start(&plan).await;
        let (_keep, mut events) = events();
        let held = hold(&bench.spy);
        let presses = stop_while_held(&mut sequence, held, &mut events).await;
        assert_eq!(cooler_commands(&bench.server).is_empty(), !cooled);
        assert_eq!(filter_moves(&bench.server), 0);
        assert_eq!(exposures(&bench.server), 0);

        sequence.set_stop(presses.since(presses.count()));
        assert_eq!(sequence.run(&mut events).await, Ended::Finished);
        assert!(!cooler_commands(&bench.server).is_empty());
        assert_eq!(filter_moves(&bench.server), 1);
        assert_eq!(saved_files(&bench.root).len(), 1);
    });
}

#[test]
fn a_stop_during_the_cooler_intent_sync_sends_no_cooler_target() {
    a_stop_while_held_sends_nothing_more(false, |spy| spy.stall_record("\"kind\":\"cooler\""));
}

#[test]
fn a_stop_during_the_free_space_preflight_sends_no_filter_move() {
    a_stop_while_held_sends_nothing_more(true, Spy::stall_free_space);
}

#[test]
fn a_stop_during_the_filter_intent_sync_sends_no_filter_move() {
    a_stop_while_held_sends_nothing_more(true, |spy| spy.stall_record("\"kind\":\"filter\""));
}

#[test]
fn skipped_lights_are_not_taken_and_the_darks_after_them_are() {
    runtime(async {
        let plan = plan_of(vec![light_block(2), dark_block(1), light_block(1)]);
        let (mut sequence, bench) = start(&plan).await;
        let (_keep, mut events) = events();
        let ids = ids(&plan);
        assert_eq!(sequence.lights_to_skip(), 3);
        assert_eq!(sequence.skip_lights().len(), 3);
        assert_eq!(
            (sequence.lights_to_skip(), sequence.skip_lights().len()),
            (0, 0)
        );
        assert!(sequence.lights_all_skipped());

        assert!(matches!(
            paused(sequence.run(&mut events).await),
            Pause::NeedsCover { block: 1, .. }
        ));
        assert_eq!(exposures(&bench.server), 0);
        bench.server.set_image(image("Dark Frame"));
        sequence.confirm_covered(1, None).await.unwrap();
        // The cover stays on: no light is left to ask about it.
        assert_eq!(sequence.run(&mut events).await, Ended::Finished);
        assert_eq!(exposures(&bench.server), 1);
        let states = sequence.frame_states();
        for index in [0, 1, 3] {
            assert!(
                matches!(states[index].1, FrameState::Skipped { attempts: 0, .. }),
                "{states:?}"
            );
        }
        assert_eq!(states[2], (ids[2], FrameState::Saved));
        assert_eq!(saved_files(&bench.root).len(), 1);
        drop(sequence);

        // The skip is not carried across a restart: the lights are unsaved.
        let session = reopen(&bench.root, &bench.spy).await.unwrap();
        let report = session.report.clone().unwrap();
        for (frame, state) in frame_states(ids.clone(), &report) {
            assert_eq!(
                matches!(state, FrameState::NotTaken { .. }),
                frame != ids[2],
                "{state:?}"
            );
        }
    });
}

#[test]
fn skipping_leaves_the_saved_lights_as_they_are() {
    runtime(async {
        let plan = plan_of(vec![light_block(1), dark_block(1), light_block(1)]);
        let (mut sequence, bench) = start(&plan).await;
        let (_keep, mut events) = events();
        assert!(matches!(
            paused(sequence.run(&mut events).await),
            Pause::NeedsCover { .. }
        ));
        let before = saved_files(&bench.root);
        assert_eq!(sequence.skip_lights().len(), 1);
        assert_eq!(sequence.frame_states()[0].1, FrameState::Saved);
        bench.server.set_image(image("Dark Frame"));
        sequence.confirm_covered(1, None).await.unwrap();
        assert_eq!(sequence.run(&mut events).await, Ended::Finished);
        let after = saved_files(&bench.root);
        assert_eq!(after.len(), 2);
        assert!(before.iter().all(|file| after.contains(file)), "{after:?}");
    });
}

/// Each way of holding a session's journal, held last and dropped while an
/// append of it is stalled, is not held by that append (ADR 0030). `take`
/// makes the holder from the open session.
fn let_go_last_while_stalled<H: Send + 'static>(take: impl FnOnce(&Session) -> H) {
    runtime(async {
        let (spy, root) = (Spy::default(), TempRoot::new());
        let plan = plan_of(vec![light_block(1)]);
        let session = create_for(&root, &spy, &plan).await;
        let held = spy.stall_record("session_ended");
        let holder = take(&session);
        let _pending = session.journal.append(Entry::SessionEnded {
            reason: "test".into(),
        });
        drop(session);
        held.reached().await;

        let (done, dropped) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            drop(holder);
            done.send(()).unwrap();
        });
        let returned = dropped.recv_timeout(Duration::from_secs(1)).is_ok();
        held.release.send(()).unwrap();
        thread.join().unwrap();
        assert!(returned, "dropping the last holder waited for the append");
        drop(root.released());
    });
}

#[test]
fn the_sessions_own_journal_handle_is_not_held_by_a_stalled_append() {
    let_go_last_while_stalled(|session| session.journal.clone());
}

#[test]
fn a_journal_handed_out_by_the_capture_path_is_not_held_by_a_stalled_append() {
    let_go_last_while_stalled(|session| {
        let journal = session.journal.clone();
        let frames = Frames::new(journal.clone(), Box::new(Disk));
        let path = Capture::new(
            journal,
            frames,
            History::new([]),
            Stub,
            NoWheel,
            BlockingThreads,
        );
        let handed = path.journal();
        // Its own handles go first, each on a thread of its own.
        drop(path);
        std::thread::sleep(Duration::from_millis(200));
        handed
    });
}

#[test]
fn the_mount_gates_journal_is_not_held_by_a_stalled_append() {
    let_go_last_while_stalled(|session| Detachable::new(session.journal.clone()));
}

#[test]
fn a_journal_taken_from_the_mount_gate_is_not_held_by_a_stalled_append() {
    let_go_last_while_stalled(|session| Detachable::new(session.journal.clone()).detach());
}

#[test]
fn a_gate_made_with_the_sessions_journal_is_not_held_by_a_stalled_append() {
    let_go_last_while_stalled(|session| {
        // Never connected: nothing is read or sent.
        let (client, mut claims) = Client::new("127.0.0.1:1".parse().unwrap());
        let handle = claims.take(MOUNT).unwrap();
        let second = Duration::from_secs(1);
        let deadlines = MountDeadlines {
            connect: second,
            goto: second,
            slew: second,
            tracking: second,
            abort: second,
        };
        let limits = Limits {
            status_timeout: second,
            position_jump: Degrees::new(1.0).unwrap(),
            arrival: Degrees::new(1.0).unwrap(),
            meridian_margin: Hours::new(0.0).unwrap(),
        };
        let journal = session.journal.clone();
        mount_gate(client, handle, journal, deadlines, second, limits)
    });
}
