//! A simulated night (issue #145; docs/07-architecture.md, section 8): the
//! real `postvorta` binary as a child with a temporary home and data root, the
//! fake INDI server, the fake PHD2 server and the fake solver, each on a free
//! port or in its own directory.
//!
//! The plan: two filters with dithers, centering with one scripted pointing
//! error, one confirmed meridian flip, darks and bias. A client drops its
//! event stream and sends a command again. The sidereal time of the fake mount
//! starts an hour before the meridian and runs at the real rate; the cutoff
//! limits are set in seconds, so no virtual clock is needed.
//!
//! A fake shows that the code and its assumptions agree, not how a mount, a
//! camera, PHD2 or ASTAP behaves. Every figure here is made up and short.

mod common;
mod core_client;
mod rig;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use core_client::*;
use postvorta_model::{Degrees, Hours, J2000};
use postvorta_store::DataLock;
use postvorta_store::fs::Disk;
use postvorta_store::journal::{Environment, Journal};
use postvorta_store::reconcile::{Status, reconcile};
use postvorta_testkit::indi::{CAMERA, FILTER_WHEEL, FakeIndiServer, MOUNT};
use postvorta_testkit::phd2::FakePhd2Server;
use postvorta_testkit::solver::{FakeSolver, Run};
use rig::{
    CAMERA_SERIAL, WHEEL_SERIAL, commanded, dark_of, exposures, fake, image_of_800_ms, solved,
};
use serde_json::{Value, json};

/// The fake's sidereal time at the start: the target is an hour before the
/// meridian.
const LST: f64 = 5.0;
/// The window past the meridian in which the mount may track (`h_max_seconds`
/// 900 less the cutoff lead of 60), and how far before its end the night is
/// moved to. The margin of 120 s makes a light that starts there not fit.
const WINDOW: f64 = 840.0;
const BEFORE_WINDOW: f64 = 100.0;
/// The most the whole night may take, in seconds. Every wait has its own limit
/// too; this one bounds their sum.
const BUDGET: Duration = Duration::from_secs(150);

/// A light's exposure, and the two cameras' shortest.
const LIGHT: f64 = 0.8;

fn target() -> J2000 {
    J2000::new(Hours::new(6.0).unwrap(), Degrees::new(20.0).unwrap()).unwrap()
}

/// Where the first solve says the camera points: 0.3 degrees off in
/// declination, which is past the 0.05 degree tolerance.
fn off_target() -> J2000 {
    J2000::new(Hours::new(6.0).unwrap(), Degrees::new(20.3).unwrap()).unwrap()
}

fn configuration(
    home: &common::TempHome,
    indi: &FakeIndiServer,
    phd2: &FakePhd2Server,
    solver: &FakeSolver,
) -> String {
    let databases = home.path().join("databases");
    fs::create_dir_all(&databases).unwrap();
    for n in 0..1476 {
        fs::write(databases.join(format!("d50_{n:04}.1476")), b"x").unwrap();
    }
    format!(
        "{}[camera]\ndevice = '{CAMERA}'\nserial = '{CAMERA_SERIAL}'\n\
         [filter_wheel]\ndevice = '{FILTER_WHEEL}'\nserial = '{WHEEL_SERIAL}'\n\
         [indi]\naddress = '{}'\n\
         [mount]\ndevice = '{MOUNT}'\nconnect_seconds = 10\ngoto_seconds = 10\n\
         slew_seconds = 20\ntracking_seconds = 1\nabort_seconds = 10\nsettle_seconds = 5\n\
         status_timeout_seconds = 6\nposition_jump_degrees = 0.5\narrival_degrees = 0.05\n\
         meridian_margin_hours = 0.1\n\
         [phd2]\naddress = '{}'\nprofile = 'Guide'\nframe_width = 1280\nframe_height = 960\n\
         camera = 'ZWO ASI Camera'\nmount = 'INDI Mount [EQMod Mount]'\nread_seconds = 2\n\
         connect_seconds = 5\nstop_seconds = 5\npoll_seconds = 0.01\n\
         settle_margin_seconds = 0.5\ncalibration_seconds = 10\nsettle_time_seconds = 0\n\
         settle_timeout_seconds = 2\n\
         [centering]\ntolerance_degrees = 0.05\nmax_attempts = 2\nexposure_seconds = 0.8\n\
         gain = 139\noffset = 21\n\
         [solver]\npath = '{}'\ndatabase_dir = '{}'\nfield_height_degrees = 1.34\n\
         [meridian]\nh_max_seconds = 900\nh_end_seconds = 3600\ncutoff_lead_seconds = 60\n\
         exposure_margin_seconds = 120\n\
         [deadlines]\ncamera_connect_seconds = 5\ncamera_command_seconds = 5\n\
         cooler_command_seconds = 5\ncooling_wait_seconds = 5\n\
         exposure_start_seconds = 5\nexposure_download_seconds = 5\n\
         wheel_connect_seconds = 5\nfilter_change_seconds = 5\n",
        home.serving_lines(),
        indi.address(),
        phd2.address(),
        solver.program().display(),
        databases.display(),
    )
}

fn light(filter_slot: u32) -> Value {
    json!({"type": "light", "target": "First", "filter_slot": filter_slot,
        "seconds": LIGHT, "count": 2, "gain": 139, "offset": 21, "dither_every": 1,
        "position": {"ra_hours": 6.0, "dec_degrees": 20.0}})
}

/// The deliveries of a dark and a bias of the same length as the lights.
fn bias_of(mut image: Vec<u8>) -> Vec<u8> {
    let at = image
        .windows(11)
        .position(|window| window == b"Light Frame")
        .unwrap();
    image[at..at + 11].copy_from_slice(b"Bias Frame ");
    image
}

/// What the scripted operator waits for and does, in the order a night goes.
struct Operator<'a> {
    core: &'a Core,
    indi: &'a FakeIndiServer,
    started: Instant,
    /// Exposures asked of the camera when the lights began.
    before_lights: Option<usize>,
    covers: u32,
    moved_to_the_window: bool,
    flip: Option<(Value, Value)>,
    reconnected: bool,
    resumes: u32,
    confirmed: BTreeMap<String, u32>,
}

impl Operator<'_> {
    /// Answers the prompt of the state once, as the operator would.
    fn answer(&mut self, state: &Value) {
        let kind = state["prompt"]["kind"].as_str().unwrap().to_owned();
        let id = state["prompt"]["id"].clone();
        match kind.as_str() {
            "recalibration" => {
                // The lights come next: after the first two exposures the
                // third, the first of the second filter, stays under way until
                // the night has been moved to the end of the window.
                let taken = exposures(self.indi);
                self.before_lights = Some(taken);
                self.indi.hang_exposure_after(2);
            }
            "cover" => {
                // One block of darks and then one of bias, each asked for
                // behind its own cover: the camera delivers what is covered.
                let image = image_of_800_ms();
                let delivered = if self.covers == 0 {
                    dark_of(image)
                } else {
                    bias_of(image)
                };
                self.indi.set_image(delivered);
                self.covers += 1;
            }
            "flip" => {
                // One command, sent twice: first as it is, then again after the
                // client's stream has dropped and a new one has been opened.
                let body = self.core.body("confirm", json!({"prompt_id": id}));
                let first = self.core.send(&body);
                assert_eq!(first.0, 200, "{}", first.1);
                let state = self.core.state();
                assert_eq!(state["run_id"], body["run_id"], "the run did not change");
                self.flip = Some((body, first.1));
                self.reconnected = true;
                *self.confirmed.entry(kind).or_default() += 1;
                return;
            }
            _ => {}
        }
        self.core.done("confirm", json!({"prompt_id": id}));
        *self.confirmed.entry(kind).or_default() += 1;
    }

    /// The night moves to the end of the window once the third light is under
    /// way, and that light ends.
    fn near_the_window(&mut self, state: &Value) {
        let Some(before) = self.before_lights else {
            return;
        };
        if self.moved_to_the_window || exposures(self.indi) < before + 3 {
            return;
        }
        // Not before the mount has reported where it is.
        let Some(ra) = state["mount"]["readings"]["position"]["value"]["ra_hours"].as_f64() else {
            return;
        };
        // The fake's clock runs at the sidereal rate: 3590 s of the real
        // clock are 3600 s of sidereal time.
        self.indi
            .set_sidereal_time((ra + (WINDOW - BEFORE_WINDOW) / 3600.0).rem_euclid(24.0));
        self.indi.finish_exposure(CAMERA);
        self.moved_to_the_window = true;
    }

    fn run(&mut self) -> Value {
        loop {
            assert!(self.started.elapsed() < BUDGET, "the night took too long");
            let state = self.core.state();
            if state["status"] == "finished" && state["prompt"].is_null() {
                return state;
            }
            self.near_the_window(&state);
            if !state["prompt"].is_null() {
                self.answer(&state);
                if self.reconnected && self.flip.is_some() {
                    self.resend_the_flip();
                }
            } else if state["status"] == "paused" && state["pause"]["kind"] != "no_room" {
                // A pause the operator's confirmation settled: go on.
                assert!(self.resumes < 3, "{state:#}");
                self.resumes += 1;
                self.core.done("resume", json!({}));
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// The flip's confirmation again, with the same ID: the same answer, and
    /// nothing is carried out twice.
    fn resend_the_flip(&mut self) {
        let (body, first) = self.flip.take().unwrap();
        let goto_before = commanded(&self.core.server, MOUNT).len();
        let again = self.core.send(&body);
        assert_eq!((200, first), again, "a repeat gets the first answer");
        assert_eq!(
            commanded(&self.core.server, MOUNT).len(),
            goto_before,
            "a repeat sent nothing to the mount"
        );
    }
}

/// A frame's header cards, read from the file's own bytes.
fn cards(bytes: &[u8]) -> Vec<String> {
    let mut found = Vec::new();
    for card in bytes.chunks(80) {
        let card = String::from_utf8_lossy(card).trim_end().to_owned();
        if card == "END" {
            return found;
        }
        found.push(card);
    }
    panic!("no END card");
}

fn files_under(folder: &Path, found: &mut Vec<std::path::PathBuf>) {
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files_under(&path, found);
        } else {
            found.push(path);
        }
    }
}

#[test]
fn a_simulated_night_saves_every_planned_frame_once_and_sends_only_expected_commands() {
    let indi = fake();
    indi.set_image(image_of_800_ms());
    indi.set_sidereal_time(LST);
    let phd2 = FakePhd2Server::start().unwrap();
    let solver = FakeSolver::new();
    // The first centering exposure solves 0.3 degrees off; the correction
    // lands. The centering after the flip solves true.
    solver.script(&[
        Run::new(&solved(off_target()), 0),
        Run::new(&solved(target()), 0),
        Run::new(&solved(target()), 0),
    ]);
    let core = Core::start_with(indi, |home, indi| configuration(home, indi, &phd2, &solver));

    let body = core.body(
        "start",
        json!({"plan": {"cooling": null, "blocks": [
            light(1),
            light(2),
            {"type": "dark", "seconds": LIGHT, "count": 2, "gain": 139, "offset": 21},
            {"type": "bias", "seconds": LIGHT, "count": 1, "gain": 139, "offset": 21},
        ]}}),
    );
    let (status, said) = core.send(&body);
    assert_eq!(
        (status, said["outcome"].as_str()),
        (200, Some("needs_confirmation"))
    );
    // The same command again, as a client that did not see the answer sends
    // it: the same answer, and nothing is asked twice.
    assert_eq!(core.send(&body), (status, said));
    assert_eq!(core.sessions(), 0);

    let mut operator = Operator {
        core: &core,
        indi: &core.server,
        started: Instant::now(),
        before_lights: None,
        covers: 0,
        moved_to_the_window: false,
        flip: None,
        reconnected: false,
        resumes: 0,
        confirmed: BTreeMap::new(),
    };
    let state = operator.run();
    let confirmed = operator.confirmed.clone();
    assert_eq!(confirmed.get("flip"), Some(&1), "{confirmed:?}");
    assert_eq!(operator.covers, 2, "{confirmed:?}");

    // Every planned ID is saved, once.
    let session = state["session"].as_str().unwrap().to_owned();
    let planned: Vec<String> = state["frames"]
        .as_array()
        .unwrap()
        .iter()
        .map(|frame| frame["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(planned.len(), 7, "{state:#}");
    assert_eq!(
        planned.iter().collect::<BTreeSet<_>>().len(),
        planned.len(),
        "{planned:?}"
    );
    assert_eq!(frame_states(&state), ["saved"; 7], "{state:#}");

    // The files: one for each planned ID, and no other frame.
    let folder = core.home.path().join("data").join(&session);
    let mut all = Vec::new();
    files_under(&folder, &mut all);
    // The centering exposures are kept apart, one for each solve.
    let unclaimed = |path: &&std::path::PathBuf| path.starts_with(folder.join("unclaimed"));
    assert_eq!(all.iter().filter(unclaimed).count(), 3, "{all:?}");
    let mut frames: Vec<_> = all
        .iter()
        .filter(|path| path.extension().is_some_and(|e| e == "fits"))
        .filter(|path| !unclaimed(path))
        .collect();
    frames.sort();
    let mut names: Vec<String> = frames
        .iter()
        .map(|path| path.file_stem().unwrap().to_string_lossy().into_owned())
        .collect();
    names.sort();
    let mut wanted = planned.clone();
    wanted.sort();
    assert_eq!(names, wanted, "{all:?}");
    assert!(
        all.iter()
            .all(|path| path.extension().is_none_or(|e| e != "part")),
        "a temporary file was left: {all:?}"
    );
    frames.sort_by_key(|path| path.file_stem().unwrap().to_owned());
    for (path, id) in frames.iter().zip(&names) {
        let bytes = fs::read(path).unwrap();
        assert_eq!(bytes.len() % 2880, 0, "{id}");
        assert!(bytes.starts_with(b"SIMPLE  ="), "{id}");
        let header = cards(&bytes);
        let all = header.join("\n");
        assert!(all.contains("BITPIX  =                   16"), "{all}");
        assert!(all.contains(id.as_str()), "the frame ID is in {id}: {all}");
        assert!(
            !all.contains("SITELAT") && !all.contains("zz-invented"),
            "no site in {id}: {all}"
        );
        let wanted = match planned.iter().position(|p| p == id).unwrap() {
            0..=3 => "Light",
            4..=5 => "Dark",
            _ => "Bias",
        };
        let kind = header.iter().find(|c| c.starts_with("IMAGETYP")).unwrap();
        assert!(kind.contains(wanted), "{id}: {kind}");
    }

    // The two filters: lights through slot 1 and 2, in that order.
    let journal = core.journal(&session);
    assert_eq!(journal.matches("\"frame_saved\"").count(), 7);
    for id in &planned {
        assert_eq!(
            journal
                .lines()
                .filter(|line| line.contains("\"frame_saved\"") && line.contains(id.as_str()))
                .count(),
            1,
            "{id}"
        );
    }
    assert_eq!(journal.matches("\"kind\":\"flip\"").count(), 1);
    assert_eq!(journal.matches("\"kind\":\"dither\"").count(), 3);

    // The mount, the camera, the wheel, PHD2 and the solver got only what the
    // night calls for. The mount: connected once, then four go-tos, each with
    // its mode: the first, the correction of the scripted error, the flip, and
    // the centering on the east side. Never an abort, tracking or a park.
    let mount = commanded(&core.server, MOUNT);
    let mut wanted_mount = vec!["CONNECTION"];
    wanted_mount.extend(["ON_COORD_SET", "EQUATORIAL_EOD_COORD"].repeat(4));
    assert_eq!(mount, wanted_mount);
    let camera = commanded(&core.server, CAMERA);
    let camera_properties: BTreeSet<&str> = camera.iter().map(String::as_str).collect();
    let wanted_camera = [
        "CCD_CONTROLS",
        "CCD_EXPOSURE",
        "CCD_FRAME_TYPE",
        "CONNECTION",
    ];
    assert_eq!(camera_properties, wanted_camera.into());
    // Three centering exposures and the seven planned frames.
    assert_eq!(exposures(&core.server), 10);
    let wheel: BTreeSet<String> = commanded(&core.server, FILTER_WHEEL).into_iter().collect();
    assert_eq!(
        wheel,
        ["CONNECTION", "FILTER_SLOT"].map(String::from).into()
    );
    let mut tally: BTreeMap<String, usize> = BTreeMap::new();
    for request in phd2.received() {
        *tally.entry(request.method).or_default() += 1;
    }
    // Every other request is a question. Guiding stopped before each go-to:
    // four times; and it began twice, with a dither after each of three lights.
    let sent: BTreeMap<_, _> = tally
        .iter()
        .filter(|(m, _)| !m.starts_with("get_"))
        .collect();
    let wanted_phd2: BTreeMap<String, usize> = [
        ("dither", 3),
        ("guide", 2),
        ("set_connected", 1),
        ("stop_capture", 4),
    ]
    .map(|(method, times)| (method.to_owned(), times))
    .into();
    assert_eq!(
        sent,
        wanted_phd2.iter().collect::<BTreeMap<_, _>>(),
        "{tally:?}"
    );
    // The solver was asked what it can do, then three times, from the files
    // kept: the second time from the corrected position, which differs.
    let calls = solver.calls();
    assert_eq!(calls.len(), 4);
    assert_eq!(calls[0], ["-h"]);
    let word = |call: usize, flag: &str| {
        let at = calls[call].iter().position(|a| a == flag).unwrap();
        calls[call][at + 1].to_string_lossy().into_owned()
    };
    for (call, number) in [(1, 1), (2, 2), (3, 3)] {
        assert!(
            word(call, "-f").ends_with(&format!("unclaimed/image-000{number}.fits")),
            "{:?}",
            calls[call]
        );
    }
    assert_eq!(word(1, "-spd"), word(3, "-spd"));
    assert_ne!(word(1, "-spd"), word(2, "-spd"));

    // The journal reconciles, once the core is gone.
    let _ = core.served.stop();
    let lock = DataLock::acquire(&core.home.path().join("data")).unwrap();
    let id = session.parse().unwrap();
    let opened = Journal::open(lock, Environment::default(), id, "reader".into()).unwrap();
    let (_journal, report) = reconcile(opened, &Disk).unwrap();
    assert!(!report.must_stop(), "{report:?}");
    assert!(report.problems.is_empty(), "{report:?}");
    assert!(report.unknown_steps.is_empty(), "{report:?}");
    // Only the centering exposures are set aside, and nothing records them.
    assert_eq!(report.set_aside.len(), 3, "{:?}", report.set_aside);
    assert_eq!(report.unclaimed.len(), 3, "{:?}", report.unclaimed);
    assert!(report.name_disagreements.is_empty(), "{report:?}");
    assert_eq!(report.frames.len(), 7, "{report:?}");
    assert!(
        report.frames.iter().all(|f| matches!(
            f.status,
            Status::Saved {
                recovered: false,
                ..
            }
        )),
        "{report:?}"
    );
}
