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
//! The three fault tests of docs/07-architecture.md, section 8 (issue #146),
//! are here too, against the real binary: a guider lost during a settle and a
//! kill during the flip on the same harness, and a full disk during a frame's
//! write with the camera and the wheel alone. The disk is made "full" with a
//! limit on the size of a file (the error is "file too large", not "no space
//! left"), since a test cannot fill a volume.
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
use postvorta_testkit::indi::{
    CAMERA, FILTER_WHEEL, FakeIndiServer, Kind, MOUNT, Member, Property,
};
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

/// How long the exposure that is held waits before it is let go, when the test
/// wants the order forced: longer than the 5 s the core's download deadline
/// was, so a slow runner and this are the same case.
const HELD_LONGER_THAN_THE_OLD_DEADLINE: Duration = Duration::from_secs(7);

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

/// The limit every device deadline of the night has, in seconds. Each is far
/// longer than the fakes ever take, so that a loaded runner cannot make the
/// core give up on a step the test did not mean to cut short.
const DEADLINE: u32 = 60;
/// The mount status timeout is also how long the tracking cutoff holds both
/// axes stopped, and the cutoff lead of 60 s has to be longer than that and
/// two journal waits (4 s), so it is the longest that fits.
const STATUS_TIMEOUT: u32 = 30;

/// How long PHD2 may take to settle, the margin the core adds and the
/// calibration's time, in seconds.
/// A night that does not test the giving up has them as long as the rest.
#[derive(Clone, Copy)]
struct SettleLimits {
    timeout: f64,
    margin: f64,
    /// Added to the two when the guiding starts with a calibration.
    calibration: f64,
}

const SETTLES_WITHOUT_GIVING_UP: SettleLimits = SettleLimits {
    timeout: DEADLINE as f64,
    margin: DEADLINE as f64,
    calibration: DEADLINE as f64,
};
/// For the night in which `SettleDone` never comes: the core gives up on it.
const GIVES_UP_ON_THE_SETTLE: SettleLimits = SettleLimits {
    timeout: 2.0,
    margin: 0.5,
    calibration: 10.0,
};

fn configuration(
    home: &common::TempHome,
    indi: &FakeIndiServer,
    phd2: &FakePhd2Server,
    solver: &FakeSolver,
    settle: SettleLimits,
) -> String {
    let databases = home.path().join("databases");
    fs::create_dir_all(&databases).unwrap();
    for n in 0..1476 {
        fs::write(databases.join(format!("d50_{n:04}.1476")), b"x").unwrap();
    }
    let limit = DEADLINE;
    format!(
        "{}[camera]\ndevice = '{CAMERA}'\nserial = '{CAMERA_SERIAL}'\n\
         [filter_wheel]\ndevice = '{FILTER_WHEEL}'\nserial = '{WHEEL_SERIAL}'\n\
         [indi]\naddress = '{}'\n\
         [mount]\ndevice = '{MOUNT}'\nconnect_seconds = {limit}\ngoto_seconds = {limit}\n\
         slew_seconds = {limit}\ntracking_seconds = {limit}\nabort_seconds = {limit}\n\
         settle_seconds = 5\nstatus_timeout_seconds = {STATUS_TIMEOUT}\n\
         position_jump_degrees = 0.5\narrival_degrees = 0.05\n\
         meridian_margin_hours = 0.1\n\
         [phd2]\naddress = '{}'\nprofile = 'Guide'\nframe_width = 1280\nframe_height = 960\n\
         camera = 'ZWO ASI Camera'\nmount = 'INDI Mount [EQMod Mount]'\nread_seconds = {limit}\n\
         connect_seconds = {limit}\nstop_seconds = {limit}\npoll_seconds = 0.01\n\
         settle_margin_seconds = {}\ncalibration_seconds = {}\nsettle_time_seconds = 0\n\
         settle_timeout_seconds = {}\n\
         [centering]\ntolerance_degrees = 0.05\nmax_attempts = 2\nexposure_seconds = 0.8\n\
         gain = 139\noffset = 21\n\
         [solver]\npath = '{}'\ndatabase_dir = '{}'\nfield_height_degrees = 1.34\n\
         [meridian]\nh_max_seconds = 900\nh_end_seconds = 3600\ncutoff_lead_seconds = 60\n\
         exposure_margin_seconds = 120\n\
         [deadlines]\ncamera_connect_seconds = {limit}\ncamera_command_seconds = {limit}\n\
         cooler_command_seconds = {limit}\ncooling_wait_seconds = {limit}\n\
         exposure_start_seconds = {limit}\nexposure_download_seconds = {limit}\n\
         wheel_connect_seconds = {limit}\nfilter_change_seconds = {limit}\n",
        home.serving_lines(),
        indi.address(),
        phd2.address(),
        settle.margin,
        settle.calibration,
        settle.timeout,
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
    /// Stop at the flip's confirmation, saying how many messages the mount
    /// had received by then.
    stop_at_flip: Option<(usize, Value)>,
    stop_at_flip_wanted: bool,
    /// Stop at the recalibration's prompt, which is the test's to answer.
    stop_at_recalibration: Option<Value>,
    stop_at_recalibration_wanted: bool,
    /// Wait this long, with the third light under way, before moving the night.
    hold_the_light: Duration,
}

impl Operator<'_> {
    /// Answers the prompt of the state once, as the operator would.
    fn answer(&mut self, state: &Value) {
        let kind = state["prompt"]["kind"].as_str().unwrap().to_owned();
        let id = state["prompt"]["id"].clone();
        match kind.as_str() {
            "recalibration" if self.stop_at_recalibration_wanted => {
                self.before_lights = Some(exposures(self.indi));
                self.stop_at_recalibration = Some(id);
                return;
            }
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
                    // A bias is taken at the camera's shortest time, which
                    // the delivered header carries.
                    self.indi.image_follows_the_request();
                    bias_of(image)
                };
                self.indi.set_image(delivered);
                self.covers += 1;
            }
            "flip" if self.stop_at_flip_wanted => {
                // The confirmation is the test's to send, and to cut short.
                self.stop_at_flip = Some((commanded(&self.core.server, MOUNT).len(), id));
                return;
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
        thread::sleep(self.hold_the_light);
        // Not before the mount has reported where it is.
        let Some(ra) = state["mount"]["readings"]["position"]["value"]["ra_hours"].as_f64() else {
            return;
        };
        // The fake's clock runs at the sidereal rate: 3590 s of the real
        // clock are 3600 s of sidereal time.
        self.move_sidereal_time((ra + (WINDOW - BEFORE_WINDOW) / 3600.0).rem_euclid(24.0));
        self.indi.finish_exposure(CAMERA);
        self.moved_to_the_window = true;
    }

    /// Moves the fake mount's sidereal time and returns once the core has had
    /// it; an exposure released before that can be followed by the next
    /// light's check against the old time, and then no flip is offered.
    ///
    /// The state does not show the sidereal time. So once the fake has sent
    /// it, the mount reports a declination a few arcseconds off, which the
    /// state does show. The core takes in the messages of the mount's
    /// connection in order, so a state with that declination comes from a
    /// core that has the new time.
    fn move_sidereal_time(&self, hours: f64) {
        const POSITION: &str = "EQUATORIAL_EOD_COORD";
        let number = |name: &str, member: &str| {
            let property = self.indi.property(MOUNT, name).unwrap();
            let found = property.members.iter().find(|m| m.name == member);
            (found.unwrap().value.parse::<f64>().unwrap(), property.state)
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        let wait_for = |what: &str, done: &dyn Fn() -> bool| {
            while !done() {
                assert!(Instant::now() < deadline, "{what}");
                thread::sleep(Duration::from_millis(5));
            }
        };
        self.indi.set_sidereal_time(hours);
        // The fake sends it with its next poll. The clock has run on since;
        // the old time is an hour behind.
        wait_for("the mount's time was not sent", &|| {
            (number("TIME_LST", "LST").0 - hours).abs() < 0.1
        });
        let (dec, state) = number(POSITION, "DEC");
        let marked = dec + 0.001;
        self.indi
            .update(MOUNT, POSITION, state, &[("DEC", &marked.to_string())]);
        wait_for("the core did not read the mount's new time", &|| {
            let state = self.core.state();
            let shown = &state["mount"]["readings"]["position"]["value"]["dec_degrees"];
            shown.as_f64().is_some_and(|d| (d - marked).abs() < 1e-9)
        });
    }

    fn run(&mut self) -> Value {
        loop {
            let state = self.core.state();
            if self.started.elapsed() >= BUDGET {
                self.fail("the night took too long", &state);
            }
            if state["status"] == "finished" && state["prompt"].is_null() {
                if self.stop_at_flip_wanted && self.stop_at_flip.is_none() {
                    self.fail("the night finished without offering the flip", &state);
                }
                if self.stop_at_recalibration_wanted && self.stop_at_recalibration.is_none() {
                    self.fail("the night finished without the recalibration", &state);
                }
                return state;
            }
            self.near_the_window(&state);
            if !state["prompt"].is_null() {
                self.answer(&state);
                if self.stop_at_flip.is_some() || self.stop_at_recalibration.is_some() {
                    return state;
                }
                if self.reconnected && self.flip.is_some() {
                    self.resend_the_flip();
                }
            } else if state["status"] == "paused" && state["pause"]["kind"] != "no_room" {
                // A pause the operator's confirmation settled: go on.
                if self.resumes >= 3 {
                    self.fail("the night paused again and again", &state);
                }
                self.resumes += 1;
                let (status, said) = self.core.command("resume", json!({}));
                if status != 200 {
                    self.fail(&format!("resume was refused ({status}): {said}"), &state);
                }
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Ends the test, saying what the operator saw: the state of the core, what
    /// the operator has done, and the last records of the session's journal.
    fn fail(&self, why: &str, state: &Value) -> ! {
        let journal = state["session"]
            .as_str()
            .and_then(|session| {
                let path = self.core.home.path().join("data").join(session);
                fs::read_to_string(path.join("journal.jsonl")).ok()
            })
            .unwrap_or_else(|| "(no journal)".into());
        let records: Vec<&str> = journal.lines().collect();
        let tail = records[records.len().saturating_sub(12)..].join("\n");
        panic!(
            "{why} after {:?}: resumes {}, confirmed {:?}, exposures {}\nstate: {state:#}\n\
             last journal records:\n{tail}",
            self.started.elapsed(),
            self.resumes,
            self.confirmed,
            exposures(self.indi),
        );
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

/// The fakes and the core of a night.
struct Night {
    core: Core,
    phd2: FakePhd2Server,
    solver: FakeSolver,
}

impl Night {
    fn new() -> Self {
        Self::with_settle(SETTLES_WITHOUT_GIVING_UP)
    }

    fn with_settle(settle: SettleLimits) -> Self {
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
        let configure = |home: &common::TempHome, indi: &FakeIndiServer| {
            configuration(home, indi, &phd2, &solver, settle)
        };
        let core = Core::start_with(indi, configure);
        Self { core, phd2, solver }
    }

    fn operator(&self) -> Operator<'_> {
        Operator {
            core: &self.core,
            indi: &self.core.server,
            started: Instant::now(),
            before_lights: None,
            covers: 0,
            moved_to_the_window: false,
            flip: None,
            reconnected: false,
            resumes: 0,
            confirmed: BTreeMap::new(),
            stop_at_flip: None,
            stop_at_flip_wanted: false,
            stop_at_recalibration: None,
            stop_at_recalibration_wanted: false,
            hold_the_light: Duration::ZERO,
        }
    }
}

/// The plan of the night: two filters with dithers, darks and bias.
fn night_plan() -> Value {
    json!({"plan": {"cooling": null, "blocks": [
        light(1),
        light(2),
        {"type": "dark", "seconds": LIGHT, "count": 2, "gain": 139, "offset": 21},
        {"type": "bias", "seconds": LIGHT, "count": 1, "gain": 139, "offset": 21},
    ]}})
}

/// Every deadline of a night's configuration is a long one (at least 30 s), except what the
/// test of the giving up shortens on purpose, so that a loaded runner cannot
/// end a step the test did not mean to end.
#[test]
fn no_deadline_of_a_night_is_short_enough_for_a_loaded_runner_to_pass() {
    let indi = fake();
    let phd2 = FakePhd2Server::start().unwrap();
    let solver = FakeSolver::new();
    let home = common::TempHome::new();
    let text = configuration(&home, &indi, &phd2, &solver, SETTLES_WITHOUT_GIVING_UP);
    let mut limits = 0;
    for line in text.lines() {
        let Some((key, value)) = line.split_once(" = ") else {
            continue;
        };
        // An interval and a time to hold, not deadlines.
        // The mount's `settle_seconds` is how long the axes stay stopped, which the
        // cutoff lead has to hold, not a deadline.
        let not_a_deadline = [
            "poll_seconds",
            "settle_time_seconds",
            "exposure_seconds",
            "settle_seconds",
        ];
        if !key.ends_with("_seconds") || not_a_deadline.contains(&key) {
            continue;
        }
        let Ok(seconds) = value.trim().parse::<f64>() else {
            continue;
        };
        limits += 1;
        assert!(seconds >= f64::from(STATUS_TIMEOUT), "{key} = {seconds}");
    }
    assert!(limits >= 20, "only {limits} deadlines found");
}

#[test]
fn a_simulated_night_saves_every_planned_frame_once_and_sends_only_expected_commands() {
    let night = Night::new();
    let (core, phd2, solver) = (&night.core, &night.phd2, &night.solver);
    let body = core.body("start", night_plan());
    let (status, said) = core.send(&body);
    assert_eq!(
        (status, said["outcome"].as_str()),
        (200, Some("needs_confirmation"))
    );
    // The same command again, as a client that did not see the answer sends
    // it: the same answer, and nothing is asked twice.
    assert_eq!(core.send(&body), (status, said));
    assert_eq!(core.sessions(), 0);

    let mut operator = night.operator();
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
        // A light carries the name of the slot it was taken through: the
        // first two through slot 1, the next two through slot 2. Darks and
        // bias frames name no filter.
        let filter = header.iter().find(|c| c.starts_with("FILTER "));
        let wanted_filter = match planned.iter().position(|p| p == id).unwrap() {
            0..=1 => Some("Red"),
            2..=3 => Some("Green"),
            _ => None,
        };
        match wanted_filter {
            Some(name) => {
                assert!(
                    filter.is_some_and(
                        |c| c.starts_with("FILTER  = ") && c.contains(&format!("'{name}"))
                    ),
                    "{id}: {filter:?}"
                )
            }
            None => assert_eq!(filter, None, "{id}"),
        }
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
    // The slots asked for, in the order asked: a request only where the slot
    // changes. The wheel starts at slot 1, so the two lights through it ask
    // for nothing, and the two through slot 2 ask once.
    let slots: Vec<String> = core
        .server
        .received()
        .into_iter()
        .filter(|r| r.element.name.starts_with("new"))
        .filter(|r| r.element.attribute("device") == Some(FILTER_WHEEL))
        .filter(|r| r.element.attribute("name") == Some("FILTER_SLOT"))
        .flat_map(|r| r.element.children)
        .filter(|c| c.attribute("name") == Some("FILTER_SLOT_VALUE"))
        .map(|c| c.text)
        .collect();
    assert_eq!(slots, ["2"], "{slots:?}");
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
    let home = core.home.path().join("data");
    let _ = night.core.served.stop();
    let lock = DataLock::acquire(&home).unwrap();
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

#[test]
fn a_restart_during_the_flip_leaves_the_mount_unknown_and_sends_nothing_until_confirmed() {
    let night = Night::new();
    let core = &night.core;
    let body = core.body("start", night_plan());
    assert_eq!(core.send(&body).1["outcome"], "needs_confirmation");
    let mut operator = night.operator();
    operator.stop_at_flip_wanted = true;
    operator.hold_the_light = HELD_LONGER_THAN_THE_OLD_DEADLINE;
    let state = operator.run();
    let session = state["session"].as_str().unwrap().to_owned();
    let (before, prompt) = operator.stop_at_flip.take().unwrap();
    // The confirmation is answered when the flip is over, so it is sent from
    // a thread, and the core is killed while the mount slews.
    let confirmation = core.body("confirm", json!({"prompt_id": prompt}));
    thread::scope(|scope| {
        // The answer never comes: the connection ends with the core, and the
        // thread ends in a panic that is the test's to expect.
        let sender = scope.spawn(|| core.send(&confirmation));
        let deadline = Instant::now() + Duration::from_secs(20);
        while commanded(&core.server, MOUNT).len() < before + 2 {
            assert!(Instant::now() < deadline, "the flip's go-to was not sent");
            thread::sleep(Duration::from_millis(1));
        }
        // As a crash would: no chance to say anything.
        let killed = std::process::Command::new("kill")
            .args(["-9", &core.served.pid().to_string()])
            .status()
            .unwrap();
        assert!(killed.success());
        assert!(sender.join().is_err(), "the flip was answered");
    });
    let Night { core, .. } = night;
    let sent_before_the_crash = commanded(&core.server, MOUNT).len();
    assert_eq!(sent_before_the_crash, before + 2, "one go-to for the flip");
    let intents = |core: &Core| core.journal(&session).matches("\"kind\":\"flip\"").count();
    assert_eq!(intents(&core), 1, "the flip's intent is in the journal");
    let core = core.restart_after_kill();

    // The restart alone sends nothing to the mount.
    thread::sleep(Duration::from_secs(1));
    assert_eq!(commanded(&core.server, MOUNT).len(), sent_before_the_crash);
    let said = core.done("resume", json!({"session": session}));
    assert_eq!(said["outcome"], "needs_confirmation");
    let state = core.state();
    core.done(
        "confirm",
        json!({"prompt_id": prompt_of(&state, "cutoff_limit")}),
    );
    // The flip's outcome is not known: the session waits for the operator.
    let state = core.until_status("needs_resolution");
    let prompt = prompt_of(&state, "unknown_step").to_owned();
    let text = state["prompt"]["text"].as_str().unwrap();
    assert!(
        text.contains("(flip the mount at the meridian to RA "),
        "{text}"
    );
    let (status, said) = core.command("confirm", json!({"prompt_id": prompt}));
    assert_eq!(status, 409, "{said}");
    // Resolving, as the operator does once they have looked at the mount,
    // sends nothing. The mount may have moved while the prompt was shown: the
    // prompt is then new, and resolving the old one is refused.
    let resolved = loop {
        let state = core.until_status("needs_resolution");
        let prompt = prompt_of(&state, "unknown_step").to_owned();
        let (status, said) = core.command("resolve", json!({"prompt_id": prompt}));
        if status == 200 {
            break said;
        }
        assert_eq!(said["status"], "refused", "{said}");
        thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(resolved["status"], "done");
    assert_eq!(commanded(&core.server, MOUNT).len(), sent_before_the_crash);
    assert!(core.journal(&session).contains("operator_resolved"));

    // The session goes on only as the operator asks, and each question about
    // the mount is asked before anything is sent to it: nothing until the
    // target is approved, and then one go-to.
    core.until("nothing more to decide", |state| {
        state["messages"]
            .to_string()
            .contains("nothing more waits for a decision")
    });
    core.done("resume", json!({"session": session}));
    let started = Instant::now();
    let mut asked = Vec::new();
    let mut approved = false;
    loop {
        assert!(started.elapsed() < Duration::from_secs(60), "{asked:?}");
        let state = core.state();
        let sent = commanded(&core.server, MOUNT).len();
        if state["prompt"].is_null() {
            if state["status"] == "paused" && approved {
                break;
            }
            if state["status"] == "paused" {
                core.done("resume", json!({}));
            }
            thread::sleep(Duration::from_millis(20));
            continue;
        }
        let kind = state["prompt"]["kind"].as_str().unwrap().to_owned();
        if kind == "recalibration" {
            // Past the go-to: it was sent once, and only after the approval.
            break;
        }
        if kind == "target" {
            assert_eq!(sent, sent_before_the_crash, "{asked:?}");
            approved = true;
        } else {
            assert_eq!(sent, sent_before_the_crash, "{kind}: {asked:?}");
        }
        asked.push(kind.clone());
        core.done("confirm", json!({"prompt_id": state["prompt"]["id"]}));
        if kind == "target" {
            let deadline = Instant::now() + Duration::from_secs(20);
            while commanded(&core.server, MOUNT).len() < sent_before_the_crash + 2 {
                assert!(Instant::now() < deadline, "no go-to after the approval");
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
    assert!(asked.contains(&"mount_state".to_owned()), "{asked:?}");
    assert!(asked.contains(&"target".to_owned()), "{asked:?}");
    thread::sleep(Duration::from_millis(500));
    assert_eq!(
        commanded(&core.server, MOUNT).len(),
        sent_before_the_crash + 2,
        "one go-to after the confirmations: {asked:?}"
    );
}

/// How the guider is lost while the settle after the first guide is under way.
#[derive(Clone, Copy, Debug)]
enum Loss {
    ConnectionDropped,
    GuidingStopped,
    SettleDoneNeverSent,
}

/// What was sent to PHD2 that changes anything: every request that is not a
/// question.
fn phd2_commands(phd2: &FakePhd2Server) -> Vec<String> {
    phd2.received()
        .into_iter()
        .map(|request| request.method)
        .filter(|method| !method.starts_with("get_"))
        .collect()
}

#[test]
fn a_guider_lost_during_settling_starts_no_exposure_sends_nothing_and_asks() {
    for loss in [
        Loss::ConnectionDropped,
        Loss::GuidingStopped,
        Loss::SettleDoneNeverSent,
    ] {
        let night = Night::with_settle(GIVES_UP_ON_THE_SETTLE);
        let (core, phd2) = (&night.core, &night.phd2);
        let body = core.body("start", night_plan());
        assert_eq!(core.send(&body).1["outcome"], "needs_confirmation");
        let mut operator = night.operator();
        operator.stop_at_recalibration_wanted = true;
        operator.run();
        let prompt = operator.stop_at_recalibration.take().unwrap();
        // Slow guide frames, so that the settle is still under way.
        phd2.set_frame_time(Duration::from_millis(300));
        // The settle stays under way until the loss is injected: for the
        // first two losses too, `SettleDone` is held back.
        phd2.withhold_settle_done();
        let before = exposures(&core.server);
        let guides = |phd2: &FakePhd2Server| {
            phd2_commands(phd2)
                .iter()
                .filter(|method| *method == "guide")
                .count()
        };
        core.done("confirm", json!({"prompt_id": prompt}));
        let deadline = Instant::now() + Duration::from_secs(30);
        while !(guides(phd2) > 0 && phd2.state().settling) {
            assert!(Instant::now() < deadline, "{loss:?}: never settling");
            thread::sleep(Duration::from_millis(2));
        }
        // The baseline is taken before the loss, so that a command sent in
        // reply to it is counted.
        let sent_at_the_loss = phd2_commands(phd2);
        match loss {
            Loss::ConnectionDropped => phd2.drop_connections(),
            // Alone: no failed `SettleDone` comes first, so the pause can
            // only come from the `GuidingStopped` event.
            Loss::GuidingStopped => phd2.stop_guiding_alone(),
            Loss::SettleDoneNeverSent => {}
        }
        let state = core.until(&format!("{loss:?}: a question"), |state| {
            state["prompt"]["kind"] == "guider_recovery" || state["status"] == "paused"
        });
        let _ = state;
        // The core asks, and goes no further: no exposure, and nothing more to
        // PHD2 or the camera, however long it waits.
        thread::sleep(Duration::from_secs(1));
        let state = core.state();
        assert_eq!(
            state["pause"]["kind"]
                .as_str()
                .map(|k| k.contains("guider")),
            Some(true),
            "{loss:?}: {state:#}"
        );
        assert!(!state["prompt"].is_null(), "{loss:?}: {state:#}");
        if matches!(loss, Loss::GuidingStopped) {
            assert!(
                state.to_string().contains("stopped guiding"),
                "the pause names the stop: {state:#}"
            );
        }
        assert_eq!(exposures(&core.server), before, "{loss:?}");
        assert_eq!(saved(&state), 0, "{loss:?}");
        let sent = phd2_commands(phd2);
        let after: Vec<_> = sent[sent_at_the_loss.len()..].to_vec();
        assert!(
            !after.iter().any(|m| ["guide", "dither", "stop_capture", "set_connected"].contains(&m.as_str())),
            "{loss:?}: {after:?}"
        );
    }
}

/// The sensor of the full-disk test, in pixels each way.
const LARGE: &str = "256";
/// A frame of that sensor on disk: one header block and 46 data blocks.
const LARGE_FRAME: usize = 47 * 2880;

/// A delivery of 256 by 256 pixels.
fn large_image() -> Vec<u8> {
    let mut image = image_of_800_ms();
    for (card, wanted) in [
        (
            "NAXIS1  =                    4",
            "NAXIS1  =                  256",
        ),
        (
            "NAXIS2  =                    4",
            "NAXIS2  =                  256",
        ),
    ] {
        let at = image
            .windows(card.len())
            .position(|window| window == card.as_bytes())
            .unwrap();
        image[at..at + card.len()].copy_from_slice(wanted.as_bytes());
    }
    image.truncate(2880);
    image.resize(2880 + 46 * 2880, 0);
    image
}

/// The camera reports the large sensor from the moment it is connected: a
/// property already defined is left as it is by a connect.
fn report_large_sensor(indi: &FakeIndiServer) {
    let numbers = |name: &str, perm, members: &[(&str, &str)]| {
        let members = members
            .iter()
            .map(|&(member, value)| Member {
                range: (0.0, 16000.0, 0.0),
                ..Member::new(member, value)
            })
            .collect();
        indi.define(Property::new(CAMERA, name, Kind::Number, perm, members));
    };
    numbers(
        "CCD_INFO",
        "ro",
        &[
            ("CCD_MAX_X", LARGE),
            ("CCD_MAX_Y", LARGE),
            ("CCD_PIXEL_SIZE", "3.8"),
            ("CCD_PIXEL_SIZE_X", "3.8"),
            ("CCD_PIXEL_SIZE_Y", "3.8"),
            ("CCD_BITSPERPIXEL", "16"),
        ],
    );
    numbers(
        "CCD_FRAME",
        "rw",
        &[("X", "0"), ("Y", "0"), ("WIDTH", LARGE), ("HEIGHT", LARGE)],
    );
}

/// A camera and a wheel, and no mount: nothing points or guides.
fn capture_only(home: &common::TempHome, indi: &FakeIndiServer) -> String {
    format!(
        "{}[camera]\ndevice = '{CAMERA}'\nserial = '{CAMERA_SERIAL}'\n\
         [filter_wheel]\ndevice = '{FILTER_WHEEL}'\nserial = '{WHEEL_SERIAL}'\n\
         [indi]\naddress = '{}'\n\
         [deadlines]\ncamera_connect_seconds = {DEADLINE}\ncamera_command_seconds = {DEADLINE}\n\
         cooler_command_seconds = {DEADLINE}\ncooling_wait_seconds = {DEADLINE}\n\
         exposure_start_seconds = {DEADLINE}\nexposure_download_seconds = {DEADLINE}\n\
         wheel_connect_seconds = {DEADLINE}\nfilter_change_seconds = {DEADLINE}\n",
        home.serving_lines(),
        indi.address()
    )
}

#[test]
fn a_full_disk_during_a_write_saves_no_frame_and_the_restart_reconciles() {
    // The camera reports the same sensor from before the core starts to the
    // end, so every frame is as large as the next. What differs is the limit:
    // the first core has none and saves the light, and the second, restarted
    // while the sequence waits for the dark's cover, may write no file past 64
    // blocks. A block is 512 bytes to POSIX and 1,024 to the shell of macOS,
    // so the limit is 32,768 or 65,536 bytes: the journal fits under either,
    // and a frame under neither.
    let indi = fake();
    report_large_sensor(&indi);
    indi.set_image(large_image());
    let core = Core::start_with(indi, capture_only);
    let session = core.start_plan(json!([
        {"type": "light", "target": "First", "filter_slot": 1, "seconds": LIGHT,
            "count": 1, "gain": 139, "offset": 21},
        {"type": "dark", "seconds": LIGHT, "count": 1, "gain": 139, "offset": 21},
    ]));
    let state = core.until_status("paused");
    prompt_of(&state, "cover");
    assert_eq!(frame_states(&state), ["saved", "not_taken"], "{state:#}");
    let folder = core.home.path().join("data").join(&session);
    let first = folder.join(format!("First/Red/lights/{session}-0001.fits"));
    let first_bytes = fs::read(&first).unwrap();
    assert_eq!(first_bytes.len(), LARGE_FRAME);

    let core = core.restart_after_kill_with_file_limit(64);
    core.done("resume", json!({"session": session}));
    core.done("resume", json!({}));
    let state = core.until_status("paused");
    core.server.set_image(dark_of(large_image()));
    core.done("confirm", json!({"prompt_id": prompt_of(&state, "cover")}));
    let state = core.until("the failure", |state| {
        state["pause"]["kind"] == "path_stopped"
    });
    // The core stopped the capture and said why; it did not go on. The pause
    // points to the alert, which has the reason.
    assert_eq!(
        state["pause"]["reason"],
        "capture stopped: the alert \"The capture path has stopped\" says why",
        "{state:#}"
    );
    let reason = state["capture_path"]["why"].as_str().unwrap();
    assert!(
        reason.contains("writing the temporary file failed")
            && reason.contains("was removed")
            && reason.contains("frame not saved"),
        "{reason}"
    );
    let exposed = exposures(&core.server);
    assert_eq!(exposed, 2);
    thread::sleep(Duration::from_millis(500));
    assert_eq!(exposures(&core.server), exposed, "no exposure follows");
    let state = core.state();
    let wanted = ["saved", "not_taken"];
    assert_eq!(frame_states(&state), wanted, "{state:#}");

    // On disk: the light, unchanged, and nothing of the dark: no temporary
    // file and no frame.
    assert_eq!(fs::read(&first).unwrap(), first_bytes);
    let kept = |core: &Core| {
        let mut all = Vec::new();
        files_under(&core.home.path().join("data").join(&session), &mut all);
        all.sort();
        all.iter()
            .map(|path| path.strip_prefix(&folder).unwrap().display().to_string())
            .collect::<Vec<_>>()
    };
    let before_restart = kept(&core);
    assert_eq!(
        before_restart,
        [
            format!("First/Red/lights/{session}-0001.fits"),
            "journal.jsonl".to_owned(),
        ]
    );
    // The journal: one frame saved, the second not, and its step failed.
    let journal = core.journal(&session);
    assert_eq!(journal.matches("\"frame_saved\"").count(), 1);
    assert_eq!(journal.matches("\"frame_not_saved\"").count(), 1);
    assert!(journal.contains(&format!("\"frame\":\"{session}-0002\"")));

    // The restart, with no limit: the same files, and the session opens with
    // one frame saved and nothing to decide about the other.
    // It asks for the cover again before it exposes anything.
    let core = core.restart_after_kill();
    core.done("resume", json!({"session": session}));
    core.done("resume", json!({}));
    let state = core.until_status("paused");
    prompt_of(&state, "cover");
    assert_eq!(exposures(&core.server), exposed);
    assert_eq!(frame_states(&state), wanted, "{state:#}");
    assert_eq!(state["unknown_steps"], json!([]), "{state:#}");
    assert!(
        state["prompt"]["kind"] != "finding" && state["status"] != "needs_resolution",
        "{state:#}"
    );
    assert_eq!(kept(&core), before_restart);
    assert_eq!(
        fs::read(&first).unwrap(),
        first_bytes,
        "the first frame is unchanged"
    );

    let data = core.home.path().join("data");
    let _ = core.served.stop();
    let lock = DataLock::acquire(&data).unwrap();
    let opened = Journal::open(
        lock,
        Environment::default(),
        session.parse().unwrap(),
        "reader".into(),
    )
    .unwrap();
    let (_journal, report) = reconcile(opened, &Disk).unwrap();
    assert!(!report.must_stop(), "{report:?}");
    assert!(report.problems.is_empty(), "{report:?}");
    assert!(report.unknown_steps.is_empty(), "{report:?}");
    let saved: Vec<_> = report
        .frames
        .iter()
        .filter(|f| matches!(f.status, Status::Saved { .. }))
        .collect();
    assert_eq!(saved.len(), 1, "{report:?}");
}
