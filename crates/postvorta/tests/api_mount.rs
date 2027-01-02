//! A session with a mount, started through the API (issue #274; ADR 0012, ADR
//! 0015, ADR 0016, ADR 0045; docs/07-architecture.md, sections 3 and 5): the
//! binary against the fake INDI server, the fake PHD2 server and the fake
//! solver, each on a free port.
//!
//! A fake shows that the code and its assumptions agree, not how a mount, a
//! camera or PHD2 behaves. Every figure here is made up and short.

mod common;
mod core_client;
mod rig;

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use core_client::*;
use postvorta_indi::{Client, Command};
use postvorta_model::{Degrees, Hours, J2000, Outcome};
use postvorta_testkit::indi::{
    CAMERA, FILTER_WHEEL, FakeIndiServer, Kind, MOUNT, Member, Property, State as PulseState,
};
use postvorta_testkit::phd2::{FakePhd2Server, Json, app_state};
use postvorta_testkit::solver::{FakeSolver, NO_SOLUTION_INI, Run};
use rig::{
    CAMERA_SERIAL, WHEEL_SERIAL, commanded, dark_of, delivery, exposures, fake, image_of_800_ms,
    solved,
};
use serde_json::{Value, json};

/// The fake's sidereal time: the target is about an hour before the meridian.
const LST: f64 = 5.0;
const ABORT: &str = "TELESCOPE_ABORT_MOTION";
const GOTO: &str = "EQUATORIAL_EOD_COORD";
const TRACK: &str = "TELESCOPE_TRACK_STATE";

struct Rig {
    core: Core,
    phd2: FakePhd2Server,
    _solver: FakeSolver,
}

// `tracking_seconds` is the one deadline left short on purpose: the fake never
// answers tracking on with Ok, so every tracking on waits it out, on a loaded
// runner or not.
/// The configuration without the lines whose key is in `without`.
fn configuration(
    home: &common::TempHome,
    indi: &FakeIndiServer,
    phd2: &FakePhd2Server,
    solver: &FakeSolver,
    without: &[&str],
) -> String {
    let databases = home.path().join("databases");
    fs::create_dir_all(&databases).unwrap();
    for n in 0..1476 {
        fs::write(databases.join(format!("d50_{n:04}.1476")), b"x").unwrap();
    }
    let text = format!(
        "{}[camera]\ndevice = '{CAMERA}'\nserial = '{CAMERA_SERIAL}'\n\
         [filter_wheel]\ndevice = '{FILTER_WHEEL}'\nserial = '{WHEEL_SERIAL}'\n\
         [indi]\naddress = '{}'\n\
         [mount]\ndevice = '{MOUNT}'\nconnect_seconds = 10\ngoto_seconds = 10\n\
         slew_seconds = 20\ntracking_seconds = 1\nabort_seconds = 10\nsettle_seconds = 5\n\
         status_timeout_seconds = 6\nposition_jump_degrees = 0.5\narrival_degrees = 0.05\n\
         meridian_margin_hours = 0.1\n\
         [phd2]\naddress = '{}'\nprofile = 'Guide'\nframe_width = 1280\nframe_height = 960\n\
         camera = 'ZWO ASI Camera'\nmount = 'INDI Mount [EQMod Mount]'\nread_seconds = 60\n\
         connect_seconds = 60\nstop_seconds = 60\npoll_seconds = 0.01\n\
         settle_margin_seconds = 60\ncalibration_seconds = 60\nsettle_time_seconds = 0\n\
         settle_timeout_seconds = 60\n\
         [centering]\ntolerance_degrees = 0.05\nmax_attempts = 2\nexposure_seconds = 0.8\n\
         gain = 139\noffset = 21\n\
         [solver]\npath = '{}'\ndatabase_dir = '{}'\nfield_height_degrees = 1.34\n\
         [meridian]\nh_max_seconds = 900\nh_end_seconds = 3600\ncutoff_lead_seconds = 60\n\
         exposure_margin_seconds = 0.5\n\
         [deadlines]\ncamera_connect_seconds = 60\ncamera_command_seconds = 60\n\
         cooler_command_seconds = 60\ncooling_wait_seconds = 60\n\
         exposure_start_seconds = 60\nexposure_download_seconds = 60\n\
         wheel_connect_seconds = 60\nfilter_change_seconds = 60\n",
        home.serving_lines(),
        indi.address(),
        phd2.address(),
        solver.program().display(),
        databases.display(),
    );
    text.lines()
        .filter(|line| !without.iter().any(|key| line.starts_with(key)))
        .map(|line| format!("{line}\n"))
        .collect()
}

fn target() -> J2000 {
    J2000::new(Hours::new(6.0).unwrap(), Degrees::new(20.0).unwrap()).unwrap()
}

impl Rig {
    fn start() -> Self {
        Self::without(&[])
    }

    fn without(keys: &[&str]) -> Self {
        Self::configured(keys, str::to_owned)
    }

    fn configured(keys: &[&str], change: impl Fn(&str) -> String) -> Self {
        let indi = fake();
        indi.set_image(image_of_800_ms());
        indi.set_sidereal_time(LST);
        let phd2 = FakePhd2Server::start().unwrap();
        let solver = FakeSolver::new();
        solver.script(&vec![Run::new(&solved(target()), 0); 8]);
        let core = Core::start_with(indi, |home, indi| {
            change(&configuration(home, indi, &phd2, &solver, keys))
        });
        Self {
            core,
            phd2,
            _solver: solver,
        }
    }

    /// The rig of the walkthrough: its camera delivers the frame asked for.
    fn walkthrough() -> Self {
        let rig = Self::start();
        rig.core.server.image_follows_the_request();
        rig
    }

    /// A command typed in the walkthrough.
    fn typed(mut self, line: &str) -> Self {
        self.core = self.core.typed(line, Some(&mut self.phd2));
        self
    }

    /// Kills the core, as a crash would, and starts it again.
    fn restart(self) -> Self {
        Self {
            core: self.core.restart_after_kill(),
            phd2: self.phd2,
            _solver: self._solver,
        }
    }

    /// The planned frames on disk, without the centering exposures.
    fn frame_files(&self, session: &str) -> usize {
        let files = self.core.files(session);
        files
            .iter()
            .filter(|file| file.starts_with(session))
            .count()
    }

    fn mount_sent(&self, property: &str) -> usize {
        commanded(&self.core.server, MOUNT)
            .iter()
            .filter(|name| *name == property)
            .count()
    }

    fn phd2_sent(&self, method: &str) -> usize {
        self.phd2
            .received()
            .iter()
            .filter(|request| request.method == method)
            .count()
    }

    fn prompt(&self, kind: &str) -> Value {
        let state = self
            .core
            .until(kind, |state| state["prompt"]["kind"] == kind);
        state["prompt"].clone()
    }

    /// Answers the prompt of `kind` once, and checks that it cannot be
    /// answered again.
    fn confirm(&self, kind: &str) -> Value {
        let id = self.prompt(kind)["id"].clone();
        let said = self.core.answer("confirm", kind, json!({}));
        let body = self.core.body("confirm", json!({"prompt_id": id}));
        let (status, again) = self.core.send(&body);
        assert_eq!(status, 409, "{kind}: {again}");
        let state = self.core.state();
        if let Some(session) = said["session"].as_str().or(state["session"].as_str()) {
            self.core.not_recorded(session, &body["command_id"]);
        }
        said
    }

    /// Checks that the session's journal holds an answer to each of `kinds`
    /// and that each, with a reading lost, has it recorded as unknown.
    fn assert_answered(&self, session: &str, kinds: &[&str]) {
        let answers = self.core.answers(session);
        for kind in kinds {
            let record = answers.iter().find(|record| record["prompt"] == *kind);
            let record = record.unwrap_or_else(|| panic!("no {kind}: {answers:#?}"));
            assert!(
                record["readings"]
                    .to_string()
                    .contains("\"state\":\"unknown\""),
                "{record:#}"
            );
        }
        let journal = self.core.journal(session);
        for private in [CAMERA_SERIAL, WHEEL_SERIAL, "sidereal"] {
            assert!(!journal.contains(private), "{private}: {journal}");
        }
    }

    /// Starts `blocks` and approves the cutoff: the session's ID.
    fn open(&self, blocks: Value) -> String {
        // The rig's darks are shorter than its lights, to keep the tests
        // short: a start with both is confirmed as meant.
        let said = self.core.done(
            "start",
            json!({"plan": {"cooling": null, "blocks": blocks},
                "confirm_calibration_mismatch": true}),
        );
        assert_eq!(said["outcome"], "needs_confirmation", "{said}");
        let text = self.prompt("cutoff_limit")["text"].clone();
        let text = text.as_str().unwrap();
        assert!(text.contains("900 s") && text.contains("3600 s"), "{text}");
        let said = self.confirm("cutoff_limit");
        said["session"].as_str().unwrap().to_owned()
    }

    /// The questions before the first go-to, up to the target's approval.
    fn to_the_target(&self) {
        for kind in [
            "mount_connect",
            "mount_state",
            "guider_connect",
            "guiding",
            "dither_scale",
        ] {
            self.confirm(kind);
        }
        self.prompt("target");
    }

    /// Through the first calibration, which the empty record offers.
    fn to_calibration(&self) {
        self.to_the_target();
        self.confirm("target");
    }

    /// The mount's driver connected by another client, as before a restart of
    /// the core, and tracking if `track`.
    fn connect_mount_elsewhere(&self, track: bool) {
        let address = self.core.server.address();
        rig::runtime(async {
            let (client, mut claims) = Client::new(address);
            client.connect(LONG).await.unwrap();
            let handle = claims.take(MOUNT).unwrap();
            let connect = Command::Switch(vec![("CONNECT".to_string(), true)]);
            let deadline = Instant::now() + LONG;
            loop {
                let outcome = handle.send("CONNECTION", connect.clone(), LONG).await;
                if outcome == Outcome::Done {
                    break;
                }
                assert!(Instant::now() < deadline, "{outcome:?}");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            loop {
                if !track {
                    break;
                }
                let on = Command::Switch(vec![("TRACK_ON".to_string(), true)]);
                // The driver's answer is left to the reports: only a refusal
                // means that nothing was sent.
                let outcome = handle.send(TRACK, on, Duration::from_secs(1)).await;
                if !matches!(outcome, Outcome::Refused(_)) {
                    break;
                }
                assert!(Instant::now() < deadline, "{outcome:?}");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
    }
}

/// For a walkthrough of the page by hand, with a mount: see
/// docs/07-architecture.md, section 7.
#[test]
#[ignore = "serves the page against the fakes until Enter is pressed"]
fn serve_for_a_walkthrough() {
    let Rig {
        core,
        mut phd2,
        _solver,
    } = Rig::walkthrough();
    core.walkthrough(
        "a light: target First, RA 6, Dec 20, filter slot 2, any exposure, gain and offset; \
         a dark or bias: any exposure, gain and offset, \
         but one that matches no light is warned of first. The camera reports a gain of 0 to 600 and an \
         offset of 0 to 100: a block with offset 139 is refused",
        Some(&mut phd2),
    );
}

/// Issue #452: a dark typed with gain 139 and offset 21 the wrong way round
/// matches no light, so the start is first held back with a warning, before
/// anything is asked about the mount (issue #480). Confirmed, it is refused
/// when the session would start, and no exposure is sent. The fake
/// camera reports a gain of 0 to 600 and an offset of 0 to 100.
#[test]
fn the_walkthrough_refuses_a_gain_and_offset_typed_the_wrong_way_round() {
    let rig = Rig::walkthrough();
    let mut swapped = darks(1);
    swapped["gain"] = json!(21);
    swapped["offset"] = json!(139);
    let plan = json!({"cooling": null, "blocks": [lights(2), swapped]});
    let (status, said) = rig.core.command("start", json!({"plan": plan}));
    assert_eq!(status, 409, "{said}");
    assert_eq!(said["status"], "needs_confirmation", "{said}");
    assert_eq!(rig.core.state()["prompt"], serde_json::Value::Null);
    assert_eq!(rig.core.sessions(), 0);
    assert!(commanded(&rig.core.server, MOUNT).is_empty());

    let confirmed = json!({"plan": plan, "confirm_calibration_mismatch": true});
    let said = rig.core.done("start", confirmed.clone());
    assert_eq!(said["outcome"], "needs_confirmation", "{said}");
    let id = rig.prompt("cutoff_limit")["id"].clone();
    let body = rig.core.body("confirm", json!({"prompt_id": id}));
    let (status, said) = rig.core.send(&body);
    assert_eq!(status, 409, "{said}");
    let why = "block 2 asks for offset 139; the camera reports a range of 0 to 100";
    assert!(said.to_string().contains(why), "{said}");
    assert_eq!(rig::exposures(&rig.core.server), 0);

    // Issue #461: the camera and the wheel are now connected, so the same
    // plan is refused before a session folder is made or the mount claimed.
    let sessions = rig.core.sessions();
    let device_commands = || {
        let received = rig.core.server.received();
        let commands = received
            .iter()
            .filter(|r| r.element.name.starts_with("new"));
        commands.count()
    };
    let sent = (device_commands(), rig.phd2.received().len());
    rig.core.done("start", confirmed);
    let id = rig.prompt("cutoff_limit")["id"].clone();
    let body = rig.core.body("confirm", json!({"prompt_id": id}));
    assert_eq!(rig.core.send(&body), (409, said));
    assert_eq!(rig.core.sessions(), sessions);
    assert_eq!((device_commands(), rig.phd2.received().len()), sent);
}

/// Issue #391: one light and one dark finish, and after `restart` the claim of
/// the mount, with PHD2 left connected, can be brought to its notice.
#[test]
fn the_walkthrough_finishes_a_dark_and_brings_up_the_kept_claims_notice() {
    let rig = Rig::walkthrough();
    let session = rig.open(json!([lights(1), darks(1)]));
    rig.to_calibration();
    rig.confirm("recalibration");
    rig.confirm("cover");
    let state = rig.core.until_status("finished");
    assert_eq!(saved(&state), 2, "{state:#}");
    assert_eq!(rig.frame_files(&session), 2);

    let rig = rig.typed("restart");
    assert!(rig.phd2.state().connected);
    rig.claim_with_no_session();
    rig.confirm("mount_state");
    says_without_phd2(&rig, None);
    // The claim's first connection read PHD2.
    let state = rig.core.state();
    for read in ["profile", "equipment"] {
        assert_eq!(
            state["mount"]["guider"][read]["state"], "settled",
            "{state:#}"
        );
    }
    let rig = rig.typed("phd2 away");
    says_without_phd2(&rig, Some(EARLIER));
    // The connection made again says that it has not read PHD2 until it has
    // (issues #410, #422). The pause holds it there long enough to be seen.
    rig.phd2
        .before_reply("get_app_state", &[], Duration::from_millis(1500));
    let rig = rig.typed("phd2 back");
    rig.core
        .until("a PHD2 that has not been read yet", |state| {
            ["profile", "equipment"].iter().all(|name| {
                state["mount"]["guider"][name]
                    == json!({"state": "unknown", "why": "not_read_on_this_connection"})
            })
        });
    shows_phd2(&rig);
}

/// Waits for the state to show PHD2's profile and equipment.
fn shows_phd2(rig: &Rig) {
    rig.core.until("PHD2's profile and equipment", |state| {
        ["profile", "equipment"]
            .iter()
            .all(|name| state["mount"]["guider"][name]["state"] == "settled")
    });
}

fn lights(count: u32) -> Value {
    json!({"type": "light", "target": "First", "filter_slot": 2, "seconds": 0.8,
        "count": count, "gain": 139, "offset": 21,
        "position": {"ra_hours": 6.0, "dec_degrees": 20.0}})
}

fn darks(count: u32) -> Value {
    json!({"type": "dark", "seconds": 0.05, "count": count, "gain": 139, "offset": 21})
}

#[test]
fn a_session_points_centers_guides_and_dithers_and_asks_each_question_once() {
    let rig = Rig::start();
    let said = rig.core.done(
        "start",
        json!({"plan": {"cooling": null, "blocks": [lights(2)]}}),
    );
    assert_eq!(said["outcome"], "needs_confirmation");
    // Before the cutoff is approved there is no session and nothing is sent.
    assert_eq!(rig.core.sessions(), 0);
    assert!(commanded(&rig.core.server, MOUNT).is_empty());
    let said = rig.confirm("cutoff_limit");
    let session = said["session"].as_str().unwrap().to_owned();
    // The limits that were approved (issue #416).
    assert_eq!(
        rig.core.answers(&session)[0]["choice"],
        json!({"cutoff_limits": {"h_max_seconds": 900.0, "h_end_seconds": 3600.0}})
    );

    // The driver is not connected: nothing is sent until the answer.
    rig.prompt("mount_connect");
    assert!(commanded(&rig.core.server, MOUNT).is_empty());
    let state = rig.core.state();
    assert_eq!(state["mount"]["connected"], false, "{state:#}");
    assert_eq!(state["mount"]["cutoff_running"], true, "{state:#}");
    rig.confirm("mount_connect");
    assert_eq!(rig.mount_sent("CONNECTION"), 1);

    // Unknown until the operator confirms it: no go-to, no tracking.
    rig.prompt("mount_state");
    thread::sleep(Duration::from_millis(500));
    assert_eq!(rig.mount_sent(GOTO) + rig.mount_sent(TRACK), 0);
    assert_eq!(rig.phd2_sent("set_connected"), 0);
    rig.confirm("mount_state");

    rig.prompt("guider_connect");
    assert_eq!(rig.phd2_sent("set_connected"), 0);
    rig.confirm("guider_connect");
    assert_eq!(rig.phd2_sent("set_connected"), 1);
    rig.confirm("guiding");
    rig.confirm("dither_scale");

    // A target is approved before anything slews.
    let prompt = rig.prompt("target");
    assert!(prompt["pier_side"].is_string(), "{prompt}");
    assert_eq!(rig.mount_sent(GOTO), 0);
    rig.confirm("target");
    // The side that was shown is the one approved (issue #416).
    let answers = rig.core.answers(&session);
    let approved = answers.iter().find(|r| r["prompt"] == "target").unwrap();
    assert_eq!(
        approved["choice"],
        json!({"expected_pier_side": prompt["pier_side"]})
    );

    // No calibration is recorded: it is offered, and nothing is guided.
    let prompt = rig.prompt("recalibration");
    assert!(prompt["text"].as_str().unwrap().contains("moves the mount"));
    assert_eq!(rig.mount_sent(GOTO), 1);
    assert_eq!(rig.phd2_sent("guide"), 0);
    rig.confirm("recalibration");

    let state = rig.core.until_status("finished");
    assert_eq!(saved(&state), 2, "{state:#}");
    assert_eq!(rig.phd2_sent("guide"), 1);
    assert_eq!(rig.phd2_sent("dither"), 1);
    assert_eq!(rig.frame_files(&session), 2);
    // The calibration just made is to be checked in PHD2.
    rig.confirm("calibration_side");
    assert!(rig.core.home.support().join("calibration.json").is_file());
    let journal = rig.core.journal(&session);
    for step in ["\"goto\"", "\"guide\"", "\"dither\""] {
        assert!(journal.contains(step), "{step}: {journal}");
    }
    // No Stop was pressed.
    assert_eq!(rig.mount_sent(ABORT), 0);
}

#[test]
fn stop_reaches_the_mount_and_phd2_and_marks_the_light_under_way() {
    let rig = Rig::start();
    rig.core.server.ok_before_image(Duration::from_millis(500));
    let session = rig.open(json!([lights(4)]));
    rig.to_calibration();
    rig.confirm("recalibration");
    // The centering exposure, the first light and the second.
    rig.core.until("the second light's exposure", |_| {
        exposures(&rig.core.server) >= 3
    });
    rig.core.stop();
    let state = rig.core.until("the stop", |state| {
        state["status"] == "stopped" && state["stop"]["mount"]["state"] != "sending"
    });
    assert_eq!(state["stop"]["mount"]["state"], "done", "{state:#}");
    assert_eq!(state["stop"]["guider"]["state"], "done", "{state:#}");
    assert_eq!(rig.mount_sent(ABORT), 1);
    assert!(rig.phd2_sent("stop_capture") >= 2);
    let frames = frame_states(&state);
    assert_eq!(frames[0], "saved", "{state:#}");
    let marked = frames
        .iter()
        .position(|one| *one == "saved_needs_attention")
        .unwrap_or_else(|| panic!("{state:#}"));
    // Saved: its file is there.
    assert_eq!(rig.frame_files(&session), marked + 1);

    // After a restart the mark is still there, the mount is unknown again,
    // and nothing is sent to it before the operator confirms it.
    let rig = rig.restart();
    let gotos = rig.mount_sent(GOTO);
    let tracking = rig.mount_sent(TRACK);
    rig.core.done("resume", json!({"session": session}));
    rig.confirm("cutoff_limit");
    // Opened only: what the resumed work asks comes after Resume.
    rig.core.done("resume", json!({}));
    rig.prompt("mount_state");
    thread::sleep(Duration::from_millis(500));
    assert_eq!(rig.mount_sent(GOTO), gotos);
    assert_eq!(rig.mount_sent(TRACK), tracking);
    let state = rig.core.state();
    assert_eq!(frame_states(&state)[marked], "saved_needs_attention");
}

#[test]
fn a_stop_in_a_pause_withdraws_the_question_and_is_still_sent() {
    let rig = Rig::start();
    rig.open(json!([lights(1)]));
    rig.confirm("mount_connect");
    let id = rig.prompt("mount_state")["id"].clone();
    // The mount is unknown: the Stop is sent all the same.
    rig.core.stop();
    let state = rig.core.until("the stop", |state| {
        state["stop"]["mount"]["state"] == "done"
    });
    assert_eq!(state["prompt"], Value::Null, "{state:#}");
    assert_eq!(rig.mount_sent(ABORT), 1);
    assert!(rig.phd2_sent("stop_capture") >= 1);
    let (status, said) = rig.core.command("confirm", json!({"prompt_id": id}));
    assert_eq!(status, 409, "{said}");
    assert_eq!(rig.mount_sent(GOTO) + rig.mount_sent(TRACK), 0);
}

#[test]
fn a_stalled_phd2_does_not_hold_the_mounts_second_abort() {
    // PHD2's stop deadline, 60 s, is far longer than the bound below.
    let rig = Rig::start();
    rig.phd2.change(|phd2| {
        phd2.connected = true;
        phd2.app_state = app_state::GUIDING.to_string();
    });
    rig.open(json!([lights(1)]));
    rig.confirm("mount_connect");
    rig.prompt("mount_state");
    // The session's INDI connection is lost, so its abort cannot be sent, and
    // PHD2 does not stop.
    rig.core.server.drop_connections();
    rig.phd2.ignore_stop_capture();
    let pressed = Instant::now();
    rig.core.stop();
    rig.core
        .until("the mount's abort", |_| rig.mount_sent(ABORT) == 1);
    assert!(
        pressed.elapsed() < Duration::from_secs(30),
        "{:?}",
        pressed.elapsed()
    );
    assert!(rig.phd2_sent("stop_capture") >= 1);
}

#[test]
fn stop_with_no_session_is_sent_and_claims_nothing_it_cannot_reach() {
    let rig = Rig::start();
    rig.connect_mount_elsewhere(false);
    let said = rig.core.stop();
    let state = rig.core.until("the stop", |state| {
        state["stop"]["mount"]["state"] != "sending"
    });
    // The answer and the result name the same press.
    assert_eq!(
        said,
        json!({"status": "accepted", "run_id": state["run_id"], "press": 1})
    );
    assert_eq!(state["stop"]["press"], 1, "{state:#}");
    assert_eq!(state["stop"]["mount"]["state"], "done", "{state:#}");
    assert_eq!(state["stop"]["guider"]["state"], "done", "{state:#}");
    assert_eq!(rig.mount_sent(ABORT), 1);
    assert_eq!(rig.phd2_sent("stop_capture"), 1);
    // No session, so no journal.
    assert_eq!(rig.core.sessions(), 0);

    let mut rig = rig;
    rig.phd2.go_away();
    rig.core.server.drop_connections();
    rig.core.server.ignore_next(MOUNT, ABORT);
    assert_eq!(rig.core.stop()["press"], 2);
    let state = rig.core.until("the second stop", |state| {
        state["stop"]["press"] == 2 && state["stop"]["mount"]["state"] != "sending"
    });
    for one in ["mount", "guider"] {
        assert_eq!(state["stop"][one]["state"], "not_confirmed", "{state:#}");
        let text = state["stop"][one]["text"].as_str().unwrap();
        assert!(text.contains("NOT known to have stopped"), "{text}");
    }
}

#[test]
fn the_cutoff_runs_for_darks_alone_and_sends_nothing_while_the_mount_is_unknown() {
    let rig = Rig::start();
    rig.connect_mount_elsewhere(true);
    // PHD2 is guiding already, started by hand.
    rig.phd2.change(|phd2| {
        phd2.connected = true;
        phd2.app_state = app_state::GUIDING.to_string();
    });
    let session = rig.open(json!([darks(1)]));
    rig.prompt("mount_state");
    let state = rig.core.until("a tracking mount", |state| {
        state["mount"]["readings"]["tracking"]["value"] == "on"
            && state["mount"]["readings"]["position"]["state"] == "settled"
    });
    let ra = state["mount"]["readings"]["position"]["value"]["ra_hours"]
        .as_f64()
        .unwrap();
    let sent = rig.mount_sent(TRACK);
    // 850 s past the meridian: the cutoff is due, 50 s before
    // `h_max_seconds`, but nothing is sent to a mount whose state is unknown.
    rig.set_sidereal_time((ra + 850.0 / 3600.0).rem_euclid(24.0));
    thread::sleep(Duration::from_secs(2));
    assert_eq!(rig.mount_sent(TRACK), sent);
    // The operator is told that the mount is not watched.
    let state = rig.core.state();
    let side = &state["mount"]["second_side"];
    assert_eq!(side["state"], "alert", "{state:#}");
    assert!(
        side["text"]
            .as_str()
            .unwrap()
            .contains("will not stop tracking"),
        "{side}"
    );

    // Confirmed: the cutoff acts. No sequence step does it.
    rig.confirm("mount_state");
    // The mount was tracking, and its position was read: it is not recorded.
    let mount = answers_of(&rig, &session, "mount_state");
    assert_eq!(mount["tracking"]["value"], "on", "{mount:#}");
    assert_eq!(mount.get("position"), None, "{mount:#}");
    rig.core
        .until("tracking off", |_| rig.mount_sent(TRACK) > sent);
    rig.core.until("a mount that does not track", |state| {
        state["mount"]["readings"]["tracking"]["value"] == "off"
    });
    rig.core.until("the cutoff's report", |state| {
        state["mount"]["cutoff"]
            .as_str()
            .is_some_and(|report| report.contains("tracking was confirmed off"))
    });
    // PHD2's capture was stopped, and it was done before tracking off was
    // begun.
    assert_eq!(rig.phd2_sent("stop_capture"), 1);
    let journal = rig.core.journal(&session);
    let at = |text: &str| {
        let found = journal.lines().position(|line| line.contains(text));
        found.unwrap_or_else(|| panic!("{text}: {journal}"))
    };
    let guide_stop = at("\"kind\":\"guide_stop\"");
    let line = journal.lines().nth(guide_stop).unwrap();
    let step = line.split("\"step\":").nth(1).unwrap();
    let step = step.split(',').next().unwrap();
    let ended = at(&format!(
        "\"step_outcome\",\"step\":{step},\"outcome\":\"done\""
    ));
    assert!(ended < at("\"kind\":\"tracking_off\""), "{journal}");
    // PHD2 was asked for nothing but what stops it.
    assert_eq!(rig.phd2_sent("guide") + rig.phd2_sent("set_connected"), 0);
}

#[test]
fn after_a_cutoff_the_operator_stands_it_down_and_the_session_goes_on() {
    let rig = Rig::start();
    rig.connect_mount_elsewhere(true);
    rig.open(json!([lights(1)]));
    rig.prompt("mount_state");
    let state = rig.core.until("a tracking mount", |state| {
        state["mount"]["readings"]["tracking"]["value"] == "on"
            && state["mount"]["readings"]["position"]["state"] == "settled"
    });
    let ra = state["mount"]["readings"]["position"]["value"]["ra_hours"]
        .as_f64()
        .unwrap();
    let sent = rig.mount_sent(TRACK);
    rig.set_sidereal_time((ra + 850.0 / 3600.0).rem_euclid(24.0));
    rig.confirm("mount_state");
    rig.prompt("guider_connect");
    rig.core
        .until("tracking off", |_| rig.mount_sent(TRACK) > sent);
    // Back to before the meridian of the target. The cutoff that has begun
    // keeps what it began with, and holds the axes stopped for the status
    // timeout before it ends.
    rig.set_sidereal_time(LST);
    thread::sleep(Duration::from_secs(9));

    rig.confirm("guider_connect");
    let text = rig.prompt("cutoff_stand_down")["text"].clone();
    let text = text.as_str().unwrap();
    assert!(text.contains("tracking was confirmed off"), "{text}");
    assert_eq!(rig.mount_sent(GOTO), 0);
    // The page shows the cutoff until it is stood down.
    let state = rig.core.state();
    assert!(state["mount"]["cutoff"].is_string(), "{state:#}");
    rig.confirm("cutoff_stand_down");
    rig.core.until("no report of a cutoff", |state| {
        state["mount"]["cutoff"].is_null()
    });
    rig.confirm("guiding");
    rig.confirm("dither_scale");
    rig.confirm("target");
    rig.core.until("the go-to", |_| rig.mount_sent(GOTO) > 0);
}

#[test]
fn an_alert_of_the_cutoff_stays_in_the_state_apart_from_the_messages() {
    let rig = Rig::start();
    rig.connect_mount_elsewhere(true);
    rig.open(json!([darks(1)]));
    rig.prompt("mount_state");
    let state = rig.core.until("a tracking mount", |state| {
        state["mount"]["readings"]["tracking"]["value"] == "on"
            && state["mount"]["readings"]["position"]["state"] == "settled"
    });
    let ra = state["mount"]["readings"]["position"]["value"]["ra_hours"]
        .as_f64()
        .unwrap();
    assert_eq!(state["cutoff_alerts"], json!([]));
    // A pulse property that stays Busy, as with guiding that goes on, and
    // past `h_max_seconds`.
    rig.core
        .server
        .update(MOUNT, "TELESCOPE_TIMED_GUIDE_NS", PulseState::Busy, &[]);
    rig.set_sidereal_time((ra + 950.0 / 3600.0).rem_euclid(24.0));
    rig.confirm("mount_state");
    rig.core.until("the alert", |state| {
        let alerts = state["cutoff_alerts"].to_string();
        alerts.contains("a guide pulse was still being timed or not readable")
    });
}

/// Puts a FIFO at `name` in the support folder: opening it blocks until the
/// other end is opened, as a disk that stalls would.
fn stall(rig: &Rig, name: &str) -> PathBuf {
    let path = rig.core.home.support().join(name);
    let made = std::process::Command::new("mkfifo")
        .arg(&path)
        .status()
        .unwrap();
    assert!(made.success());
    path
}

/// Issue #567: the read at the mount's claim is given up after ten seconds.
/// The claim goes on with no record, which is said, so the mount is asked
/// about and recalibration is offered rather than anything guided.
#[test]
fn a_read_of_the_calibration_record_that_does_not_return_is_given_up() {
    let rig = Rig::start();
    stall(&rig, "calibration.json");
    let said = rig.core.done(
        "start",
        json!({"plan": {"cooling": null, "blocks": [lights(1)]},
            "confirm_calibration_mismatch": true}),
    );
    assert_eq!(said["outcome"], "needs_confirmation", "{said}");
    let id = rig.prompt("cutoff_limit")["id"].clone();
    let body = rig.core.body("confirm", json!({"prompt_id": id}));
    let started = Instant::now();
    // The approval claims the mount, so its answer waits for the read.
    let (status, said) = rig.core.send_held(&body);
    assert_eq!(status, 200, "{said}");
    assert!(started.elapsed() >= Duration::from_secs(10));
    let messages = rig.core.state()["messages"].to_string();
    let why = "the read did not return within 10 s";
    assert!(messages.contains(why), "{messages}");
    rig.to_calibration();
    rig.prompt("recalibration");
    let received = rig.phd2.received();
    assert!(!received.iter().any(|r| r.method == "guide"));
}

/// Issue #559: the save is given up after ten seconds, so the core takes
/// commands again. Nothing says the calibration is saved.
#[test]
fn a_calibration_save_that_does_not_return_is_given_up() {
    let rig = Rig::start();
    rig.open(json!([lights(1)]));
    rig.to_calibration();
    rig.confirm("recalibration");
    let id = rig.prompt("calibration_side")["id"].clone();
    let part = stall(&rig, "calibration.json.part");

    let body = rig.core.body("confirm", json!({"prompt_id": id}));
    let started = Instant::now();
    let (status, said) = rig.core.send_held(&body);
    assert_eq!(status, 409, "{said}");
    let why = "did not return within 10 s; whether it was saved is not known";
    assert!(said.to_string().contains(why), "{said}");
    assert!(started.elapsed() >= Duration::from_secs(10));
    assert!(!rig.core.home.support().join("calibration.json").exists());

    // Asked again, and refused at once while that save has not returned.
    let again = rig.prompt("calibration_side")["id"].clone();
    assert_ne!(again, id);
    let body = rig.core.body("confirm", json!({"prompt_id": again}));
    let (status, said) = rig.core.send(&body);
    assert_eq!(status, 409, "{said}");
    assert!(said.to_string().contains("has not returned"), "{said}");

    // Lets the save end. Whether a FIFO can be synced is the system's to say,
    // so it then fails or succeeds, and the operator is told which.
    fs::read(&part).unwrap();
    let state = rig.core.until("what became of the save", |state| {
        let messages = state["messages"].to_string();
        messages.contains("given up earlier, has returned")
    });
    let messages = state["messages"].to_string();
    if messages.contains("the calibration could not be saved") {
        // Still asked, and saved when it is answered again.
        fs::remove_file(&part).unwrap_or_default();
        rig.confirm("calibration_side");
        assert!(rig.core.home.support().join("calibration.json").exists());
    } else {
        assert!(messages.contains("the calibration is saved"), "{messages}");
        rig.core.until("no question left to answer", |state| {
            state["prompt"]["kind"] != "calibration_side"
        });
    }
}

#[test]
fn a_stalled_read_of_the_calibration_record_does_not_hold_stop() {
    let rig = Rig::start();
    // So that the Stop's abort is answered at once.
    rig.connect_mount_elsewhere(false);
    let record = stall(&rig, "calibration.json");
    rig.core.done(
        "start",
        json!({"plan": {"cooling": null, "blocks": [darks(1)]}}),
    );
    let id = rig.prompt("cutoff_limit")["id"].clone();
    let body = rig.core.body("confirm", json!({"prompt_id": id}));
    thread::scope(|scope| {
        let confirm = scope.spawn(|| rig.core.send_held(&body));
        thread::sleep(Duration::from_millis(500));
        assert!(!confirm.is_finished(), "the read did not stall");
        rig.core.stop();
        rig.core.until("what became of the stop", |state| {
            state["stop"]["guider"]["state"] == "done"
        });
        fs::write(&record, b"").unwrap();
        confirm.join().unwrap();
    });
}

#[test]
fn darks_alone_do_not_run_while_phd2_cannot_be_reached() {
    let mut rig = Rig::start();
    rig.phd2.go_away();
    rig.open(json!([darks(1)]));
    // The mount's questions are asked all the same.
    rig.confirm("mount_connect");
    rig.confirm("mount_state");
    let state = rig.core.until("the pause", |state| {
        state["pause"]["kind"] == "mount_not_ready"
    });
    assert!(state["pause"]["reason"].as_str().unwrap().contains("PHD2"));
    assert_eq!(exposures(&rig.core.server), 0);
}

#[test]
fn a_session_with_a_mount_does_not_start_while_a_key_is_missing() {
    for (line, named) in [
        ("h_max_seconds", "meridian.h_max_seconds"),
        ("h_end_seconds", "meridian.h_end_seconds"),
        ("cutoff_lead_seconds", "meridian.cutoff_lead_seconds"),
        ("gain", "centering.gain"),
        ("camera = 'ZWO", "phd2.camera"),
        ("abort_seconds", "mount.abort_seconds"),
    ] {
        let rig = Rig::without(&[line]);
        for blocks in [json!([lights(1)]), json!([darks(1)])] {
            let plan = json!({"plan": {"cooling": null, "blocks": blocks}});
            let (status, said) = rig.core.command("start", plan);
            assert_eq!(status, 409, "{said}");
            assert!(said["reason"].as_str().unwrap().contains(named), "{said}");
        }
        assert_eq!(rig.core.sessions(), 0);
        assert!(commanded(&rig.core.server, MOUNT).is_empty());
    }
}

/// Issue #476: nor does a start with a mount the server does not list leave a
/// session, or send any device a command.
#[test]
fn a_mount_the_server_does_not_list_leaves_no_session() {
    let rig = Rig::configured(&[], |config| {
        // This wait is meant to expire. It is short, and still well above
        // what connecting to the server takes on a loaded runner.
        config.replace("\nconnect_seconds = 10\n", "\nconnect_seconds = 5\n")
    });
    rig.core.server.remove_device(MOUNT);
    let plan = json!({"plan": {"cooling": null, "blocks": [darks(1)]}});
    rig.core.done("start", plan);
    let id = rig.prompt("cutoff_limit")["id"].clone();
    let (status, said) = rig.core.command("confirm", json!({"prompt_id": id}));
    assert_eq!(status, 409, "{said}");
    let why = "the INDI server does not list the configured mount";
    assert!(said.to_string().contains(why), "{said}");
    assert_eq!(rig.core.sessions(), 0);
    let received = rig.core.server.received();
    assert!(
        received.iter().all(|r| !r.element.name.starts_with("new")),
        "{received:#?}"
    );
    assert_eq!(rig.core.state()["status"], "idle");
}

#[test]
fn a_light_with_no_position_is_refused_with_a_mount() {
    let rig = Rig::start();
    let mut block = lights(1);
    block.as_object_mut().unwrap().remove("position");
    let plan = json!({"plan": {"cooling": null, "blocks": [block]}});
    let (status, said) = rig.core.command("start", plan);
    assert_eq!(status, 409, "{said}");
    assert!(said["reason"].as_str().unwrap().contains("no position"));
}

#[test]
fn a_lost_guider_and_changed_sync_data_are_asked_about_and_answered_once() {
    let rig = Rig::start();
    rig.core.server.ok_before_image(Duration::from_millis(500));
    let session = rig.open(json!([lights(3)]));
    // Asked before the mount's driver was connected.
    rig.prompt("mount_connect");
    rig.confirm("mount_connect");
    rig.prompt("mount_state");
    rig.core.lose_the_temperature();
    for kind in ["mount_state", "guider_connect", "guiding", "dither_scale"] {
        rig.confirm(kind);
    }
    rig.prompt("target");
    // Another client syncs after the mount was confirmed.
    rig.core.server.sync_mount_elsewhere(2, 0.01, -0.2);
    thread::sleep(Duration::from_millis(500));
    rig.confirm("target");
    let prompt = rig.prompt("sync_data");
    assert!(prompt["text"].as_str().unwrap().contains("2 sync points"));
    assert_eq!(rig.mount_sent(GOTO), 0);
    rig.confirm("sync_data");
    // The sync data that was acknowledged is in the record, without the
    // names the driver gives it.
    let answers = rig.core.answers(&session);
    let sync = answers.iter().find(|r| r["prompt"] == "sync_data").unwrap();
    let mount = &sync["readings"]["mount"];
    assert_eq!(mount["sync_points"]["value"], 2, "{sync:#}");
    assert_eq!(
        mount["sync_delta"]["value"],
        json!([0.01, -0.2]),
        "{sync:#}"
    );
    // The approval was given before; whether it still holds is the
    // sequence's to say.
    let state = rig.core.until("a question", |state| {
        ["target", "recalibration"]
            .iter()
            .any(|kind| state["prompt"]["kind"] == *kind)
    });
    if state["prompt"]["kind"] == "target" {
        rig.confirm("target");
    }
    rig.confirm("recalibration");
    rig.core.until("an exposure", |state| {
        frame_states(state).contains(&"capturing")
    });
    rig.phd2.stop_guiding();
    let prompt = rig.prompt("guider_recovery");
    assert!(prompt["text"].as_str().unwrap().contains("guiding is lost"));
    let guides = rig.phd2_sent("guide");
    thread::sleep(Duration::from_millis(500));
    assert_eq!(rig.phd2_sent("guide"), guides);
    rig.confirm("guider_recovery");
    // The calibration made above is not yet checked in PHD2.
    let state = rig.core.until("the end", |state| {
        state["status"] == "finished" || state["prompt"]["kind"] == "calibration_side"
    });
    if state["status"] != "finished" {
        rig.confirm("calibration_side");
        rig.core.done("resume", json!({}));
        rig.core.until_status("finished");
    }
    rig.assert_answered(
        &session,
        &[
            "cutoff_limit",
            "mount_connect",
            "mount_state",
            "guider_connect",
            "guiding",
            "dither_scale",
            "target",
            "sync_data",
            "recalibration",
            "guider_recovery",
            "calibration_side",
        ],
    );
    // The mount was confirmed stopped. No record holds its position.
    let state = answers_of(&rig, &session, "mount_state");
    assert_eq!(state["tracking"]["value"], "off", "{state:#}");
    assert_eq!(state.get("position"), None, "{state:#}");
    // Asked before the driver was connected, what it would report was unknown.
    let answers = rig.core.answers(&session);
    let connect = answers.iter().find(|r| r["prompt"] == "mount_connect");
    let mount = &connect.unwrap()["readings"]["mount"];
    assert_eq!(mount["connection"]["value"], "disconnected", "{mount:#}");
    assert_eq!(mount["tracking"]["state"], "unknown", "{mount:#}");
}

/// Issue #416: near the meridian no side is predicted, so the record has the
/// one the operator named.
#[test]
fn the_pier_side_the_operator_names_is_recorded_with_the_answer() {
    let rig = Rig::start();
    // The target is on the meridian.
    rig.set_sidereal_time(6.0);
    let session = rig.open(json!([lights(1)]));
    rig.to_the_target();
    assert_eq!(rig.prompt("target")["pier_side"], Value::Null);
    let unnamed = rig
        .core
        .body("confirm", json!({"prompt_id": rig.prompt("target")["id"]}));
    let (status, said) = rig.core.send(&unnamed);
    assert_eq!(status, 409, "{said}");
    rig.core.not_recorded(&session, &unnamed["command_id"]);
    rig.core
        .answer("confirm", "target", json!({"pier_side": "east"}));
    let answers = rig.core.answers(&session);
    let approved = answers.iter().find(|r| r["prompt"] == "target").unwrap();
    assert_eq!(approved["choice"], json!({"expected_pier_side": "east"}));
}

/// The mount's readings in the first record of an answer to `kind`.
fn answers_of(rig: &Rig, session: &str, kind: &str) -> Value {
    let mut answers = rig.core.answers(session).into_iter();
    let record = answers.find(|record| record["prompt"] == kind);
    record.unwrap()["readings"]["mount"].take()
}

/// Kills the core while the step is under way, then resolves it from the
/// interface.
fn resolve_after_a_kill(rig: Rig, session: &str, recorded: &str, shown: &str) {
    let rig = rig.restart();
    let sent = (rig.mount_sent(GOTO), rig.phd2_sent("guide"));
    rig.core.done("resume", json!({"session": session}));
    let said = rig.confirm("cutoff_limit");
    assert_eq!(said["outcome"], "needs_resolution", "{said}");
    let prompt = rig.prompt("unknown_step");
    let text = prompt["text"].as_str().unwrap();
    assert!(text.contains(recorded) && text.contains(shown), "{text}");
    let id = prompt["id"].clone();
    rig.core.answer("resolve", "unknown_step", json!({}));
    let again = rig.core.body("resolve", json!({"prompt_id": id}));
    let (status, said) = rig.core.send(&again);
    assert_eq!(status, 409, "{said}");
    rig.core.not_recorded(session, &again["command_id"]);
    // What PHD2 was read to report for a guider's step, or what the mount
    // reported for its own.
    let record = rig.core.answers(session).pop().unwrap();
    let read = match recorded {
        "Guide" => &record["readings"]["guider"]["equipment"],
        _ => &record["readings"]["mount"]["tracking"],
    };
    assert_eq!(read["state"], "settled", "{record:#}");
    // Resolving sends nothing.
    assert_eq!((rig.mount_sent(GOTO), rig.phd2_sent("guide")), sent);
    // And the session opens again.
    rig.core.until("nothing more to decide", |state| {
        state["messages"]
            .to_string()
            .contains("nothing more waits for a decision")
    });
    rig.core.done("resume", json!({"session": session}));
    rig.confirm("cutoff_limit");
    // Opened only: what the resumed work asks comes after Resume.
    rig.core.done("resume", json!({}));
    rig.prompt("mount_state");
}

#[test]
fn an_unknown_mount_step_is_resolved_from_the_interface() {
    let rig = Rig::start();
    let session = rig.open(json!([lights(1)]));
    rig.to_the_target();
    rig.core.server.ignore_next(MOUNT, GOTO);
    rig.confirm("target");
    rig.core.until("the go-to", |_| rig.mount_sent(GOTO) == 1);
    resolve_after_a_kill(rig, &session, "(go to RA ", "tracking");
}

#[test]
fn an_unknown_guider_step_is_resolved_from_the_interface() {
    let rig = Rig::start();
    let session = rig.open(json!([lights(1)]));
    rig.to_calibration();
    rig.prompt("recalibration");
    rig.phd2.withhold_settle_done();
    rig.confirm("recalibration");
    rig.core.until("the guide", |_| rig.phd2_sent("guide") == 1);
    resolve_after_a_kill(rig, &session, "start guiding)", "PHD2");
}

impl Rig {
    /// One whose wait for PHD2's answer to a read is short, for a test that
    /// waits for it to expire.
    fn with_short_reads() -> Self {
        Self::configured(&[], |text| {
            let read = "read_seconds = 60\n";
            assert!(text.contains(read));
            text.replace(read, "read_seconds = 2\n")
        })
    }

    /// A tracking mount, PHD2 guiding and a darks session that waits for the
    /// operator to look at the mount.
    fn tracking_darks() -> (Self, String) {
        Self::darks_on(Rig::start())
    }

    /// [`Rig::tracking_darks`] on this rig.
    fn darks_on(rig: Self) -> (Self, String) {
        rig.connect_mount_elsewhere(true);
        rig.phd2.change(|phd2| {
            phd2.connected = true;
            phd2.app_state = app_state::GUIDING.to_string();
        });
        let session = rig.open(json!([darks(1)]));
        rig.prompt("mount_state");
        (rig, session)
    }

    /// Confirms the mount and waits until the cover is asked for, which
    /// follows it.
    fn confirm_mount(&self) {
        self.confirm("mount_state");
        self.prompt("cover");
    }

    /// Leaves the core with no session: opens one that is not on disk, which
    /// closes the open one and then fails.
    fn lose_the_session(&self, session: &str) {
        let other = if session.ends_with('0') { "1" } else { "0" };
        let other = format!("{}{other}", &session[..session.len() - 1]);
        self.core.done("resume", json!({"session": other}));
        let id = self.prompt("cutoff_limit")["id"].clone();
        let (status, said) = self.core.command("confirm", json!({"prompt_id": id}));
        assert_eq!(status, 409, "{said}");
        let state = self.core.state();
        assert_eq!(state["status"], "idle", "{state:#}");
        assert_eq!(state["session"], Value::Null, "{state:#}");
    }

    /// Puts the mount 850 s past the meridian: the cutoff of the first side
    /// is due, 50 s before `h_max_seconds`.
    fn past_the_limit(&self) {
        let state = self.core.until("a tracking mount", |state| {
            state["mount"]["readings"]["tracking"]["value"] == "on"
                && state["mount"]["readings"]["position"]["state"] == "settled"
        });
        let ra = state["mount"]["readings"]["position"]["value"]["ra_hours"]
            .as_f64()
            .unwrap();
        self.set_sidereal_time((ra + 850.0 / 3600.0).rem_euclid(24.0));
    }

    /// Puts the mount 910 s past the meridian: past `h_max_seconds`, where a
    /// cutoff that is waiting for PHD2 gives up on it (ADR 0081).
    fn past_h_max(&self) {
        let state = self.core.until("a tracking mount", |state| {
            state["mount"]["readings"]["tracking"]["value"] == "on"
                && state["mount"]["readings"]["position"]["state"] == "settled"
        });
        let ra = state["mount"]["readings"]["position"]["value"]["ra_hours"]
            .as_f64()
            .unwrap();
        self.set_sidereal_time((ra + 910.0 / 3600.0).rem_euclid(24.0));
    }

    /// The state says that tracking will not be stopped.
    fn alerted(&self, cutoff_running: bool) {
        let state = self.core.until("the alert", |state| {
            state["mount"]["alert"]
                .as_str()
                .is_some_and(|text| text.contains("will not stop tracking"))
        });
        assert_eq!(
            state["mount"]["cutoff_running"], cutoff_running,
            "{state:#}"
        );
    }

    /// Waits until PHD2 has this many connections.
    fn phd2_connected(&self, count: usize) {
        let deadline = Instant::now() + LONG;
        while self.phd2.connections() != count {
            assert!(
                Instant::now() < deadline,
                "{} connections, not {count}",
                self.phd2.connections()
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Waits for a connection accepted after `accepted` were, and for it to be
    /// the only one open.
    fn phd2_connected_anew(&self, accepted: u64) {
        let deadline = Instant::now() + LONG;
        while self.phd2.accepted() <= accepted || self.phd2.connections() != 1 {
            assert!(Instant::now() < deadline, "not connected anew");
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// The cutoff is due, and neither the mount nor PHD2 is sent anything.
    fn is_sent_nothing_at_the_limit(&self) {
        let sent = (self.mount_sent(TRACK), self.phd2_sent("stop_capture"));
        self.past_the_limit();
        thread::sleep(Duration::from_secs(2));
        assert_eq!(
            (self.mount_sent(TRACK), self.phd2_sent("stop_capture")),
            sent
        );
    }
}

/// A kept claim whose PHD2 connection is lost with no session makes it again,
/// so that its cutoff can still stop PHD2 before tracking off (ADR 0055).
#[test]
fn a_kept_claim_connects_phd2_again_and_its_cutoff_stops_it() {
    let (mut rig, session) = Rig::tracking_darks();
    rig.confirm_mount();
    rig.lose_the_session(&session);
    let sent = rig.phd2.received().len();
    // PHD2 is gone for longer than one wait between attempts, then back.
    rig.phd2.go_away();
    thread::sleep(Duration::from_millis(1500));
    rig.phd2.come_back().unwrap();
    rig.phd2_connected(1);
    // It is read, so that its profile and equipment are shown (issue #422),
    // and commanded nothing.
    shows_phd2(&rig);
    for request in &rig.phd2.received()[sent..] {
        assert!(request.method.starts_with("get_"), "{}", request.method);
    }
    let (tracking, stops) = (rig.mount_sent(TRACK), rig.phd2_sent("stop_capture"));
    rig.past_the_limit();
    rig.core.until("a mount that does not track", |state| {
        state["mount"]["readings"]["tracking"]["value"] == "off"
    });
    assert_eq!(rig.mount_sent(TRACK), tracking + 1);
    assert_eq!(rig.phd2_sent("stop_capture"), stops + 1);
    assert_eq!(rig.phd2.state().app_state, app_state::STOPPED);
}

/// What the notice of a missing PHD2 connection calls an open session's claim,
/// and one with no session.
const THIS_SESSION: &str = "of this session";
const EARLIER: &str = "confirmed earlier";

/// Waits for the state to say that the cutoff of the claim `of` has no PHD2
/// connection, or with `None` that none is without it.
fn says_without_phd2(rig: &Rig, of: Option<&str>) -> Value {
    rig.core.until("what is said of a cutoff's PHD2", |state| {
        let text = &state["mount"]["cutoff_without_phd2"];
        match of {
            Some(of) => text
                .as_str()
                .is_some_and(|text| text.contains(of) && text.contains("cannot stop PHD2")),
            None => *text == Value::Null,
        }
    })
}

/// A kept claim with no PHD2 connection is said in the state before its cutoff
/// is due, and no longer once it has connected again (issue #370).
#[test]
fn the_state_says_that_a_kept_claim_has_no_phd2_connection() {
    let (mut rig, session) = Rig::tracking_darks();
    rig.confirm_mount();
    rig.lose_the_session(&session);
    says_without_phd2(&rig, None);
    rig.phd2.go_away();
    let state = says_without_phd2(&rig, Some(EARLIER));
    assert_eq!(state["mount"]["cutoff_running"], true, "{state:#}");
    assert_eq!(state["mount"]["cutoff"], Value::Null, "{state:#}");
    rig.phd2.come_back().unwrap();
    says_without_phd2(&rig, None);
}

/// So is an open session's confirmed claim (issue #386). The kept claim is
/// still said to be without PHD2 beside a new session's claim.
#[test]
fn the_state_says_that_an_open_sessions_claim_has_no_phd2_connection() {
    let (mut rig, _) = Rig::tracking_darks();
    rig.confirm_mount();
    says_without_phd2(&rig, None);
    rig.phd2.go_away();
    let state = says_without_phd2(&rig, Some(THIS_SESSION));
    assert_eq!(state["mount"]["cutoff_running"], true, "{state:#}");
    assert_eq!(state["mount"]["cutoff"], Value::Null, "{state:#}");
    rig.phd2.come_back().unwrap();
    says_without_phd2(&rig, None);
    rig.open(json!([darks(1)]));
    rig.prompt("mount_state");
    says_without_phd2(&rig, None);
    rig.phd2.go_away();
    says_without_phd2(&rig, Some(EARLIER));
}

/// A cutoff due during an exposure under way is covered too.
#[test]
fn a_running_sequence_says_that_its_claim_has_no_phd2_connection() {
    let mut rig = Rig::exposing_a_dark();
    says_without_phd2(&rig, None);
    rig.phd2.go_away();
    says_without_phd2(&rig, Some(THIS_SESSION));
    rig.exposing();
    rig.phd2.come_back().unwrap();
    says_without_phd2(&rig, None);
}

/// A connection that PHD2 takes and does not answer on is not said to be one:
/// the notice stays until a new connection has answered (issue #440).
#[test]
fn the_state_says_without_phd2_until_a_new_connection_has_answered() {
    let (mut rig, session) = Rig::darks_on(Rig::with_short_reads());
    rig.confirm_mount();
    rig.lose_the_session(&session);
    rig.phd2.go_away();
    says_without_phd2(&rig, Some(EARLIER));
    rig.phd2.stall_new_connections(true);
    let accepted = rig.phd2.accepted();
    rig.phd2.come_back().unwrap();
    // Over one unanswered connection and into the one that replaces it.
    let deadline = Instant::now() + LONG;
    while rig.phd2.accepted() < accepted + 2 {
        assert!(Instant::now() < deadline, "not connected anew");
        let state = rig.core.state();
        let said = state["mount"]["cutoff_without_phd2"].as_str();
        assert!(said.is_some_and(|text| text.contains(EARLIER)), "{state:#}");
        thread::sleep(Duration::from_millis(100));
    }
    rig.phd2.stall_new_connections(false);
    says_without_phd2(&rig, None);
}

/// A mount never confirmed gets nothing from a cutoff, and nothing keeps PHD2
/// connected for it: its claim is not said to be without it.
#[test]
fn an_unconfirmed_sessions_claim_is_not_said_to_have_no_phd2_connection() {
    let (mut rig, _) = Rig::tracking_darks();
    rig.phd2.go_away();
    let state = rig.core.until("a lost PHD2", |state| {
        state["mount"]["guider"]["state"]["state"] == "unknown"
    });
    assert_eq!(
        state["mount"]["cutoff_without_phd2"],
        Value::Null,
        "{state:#}"
    );
}

/// A claim confirmed with no session is a kept one, also when PHD2 was never
/// there for it.
#[test]
fn a_claim_confirmed_with_no_session_without_phd2_is_said_to_have_none() {
    let mut rig = Rig::tracking_with_no_session();
    rig.phd2.go_away();
    rig.claim_with_no_session();
    rig.prompt("mount_state");
    // Not kept until it is confirmed.
    let state = rig.core.state();
    assert_eq!(
        state["mount"]["cutoff_without_phd2"],
        Value::Null,
        "{state:#}"
    );
    rig.confirm("mount_state");
    says_without_phd2(&rig, Some(EARLIER));
    rig.phd2.come_back().unwrap();
    says_without_phd2(&rig, None);
    shows_phd2(&rig);
}

/// A session that closes while its connection to PHD2 is being read leaves a
/// connection that nothing has read: the kept claim reads it (issue #422).
#[test]
fn a_kept_claim_reads_a_connection_its_session_had_not_finished_reading() {
    let (mut rig, session) = Rig::tracking_darks();
    rig.confirm_mount();
    rig.core.until_status("paused");
    rig.phd2.go_away();
    says_without_phd2(&rig, Some(THIS_SESSION));
    rig.phd2
        .before_reply("get_app_state", &[], Duration::from_millis(1500));
    rig.phd2.forget_received();
    rig.phd2.come_back().unwrap();
    assert!(rig.phd2.wait_for(LONG, |requests| !requests.is_empty()));
    rig.lose_the_session(&session);
    shows_phd2(&rig);
}

#[test]
fn a_kept_claim_with_an_unknown_mount_sends_phd2_nothing_after_connecting_again() {
    let (rig, session) = Rig::tracking_darks();
    rig.confirm_mount();
    rig.lose_the_session(&session);
    rig.core.server.drop_connections();
    rig.alerted(true);
    rig.phd2.drop_connections();
    rig.phd2_connected(1);
    rig.is_sent_nothing_at_the_limit();
}

#[test]
fn a_claim_confirmed_with_no_session_connects_phd2_again() {
    let rig = Rig::tracking_with_no_session();
    rig.claim_with_no_session();
    rig.confirm("mount_state");
    rig.phd2_connected(1);
    // Count only a connection made after the drop: right after it the core
    // may not have noticed the loss, and the old count of 1 would still hold.
    let accepted = rig.phd2.accepted();
    rig.phd2.drop_connections();
    rig.phd2_connected_anew(accepted);
    let stops = rig.phd2_sent("stop_capture");
    rig.past_the_limit();
    rig.core.until("a mount that does not track", |state| {
        state["mount"]["readings"]["tracking"]["value"] == "off"
    });
    assert_eq!(rig.phd2_sent("stop_capture"), stops + 1);
}

impl Rig {
    /// PHD2 stops answering on the connections there are, which stay open.
    /// Waits for the core to replace them, and checks that it only read.
    fn stall_phd2_and_have_it_replaced(&self) {
        let (sent, accepted) = (self.phd2.received().len(), self.phd2.accepted());
        self.phd2.stall_connections();
        let deadline = Instant::now() + LONG;
        while self.phd2.accepted() == accepted || self.phd2.connections() != 1 {
            assert!(Instant::now() < deadline, "not connected anew");
            thread::sleep(Duration::from_millis(20));
        }
        for request in &self.phd2.received()[sent..] {
            assert!(request.method.starts_with("get_"), "{}", request.method);
        }
    }
}

/// A connection that stays open to a PHD2 that no longer answers is replaced,
/// so that the cutoff can still stop PHD2 (ADR 0069).
#[test]
fn a_kept_claim_replaces_a_silent_phd2_connection_and_its_cutoff_stops_it() {
    let (rig, session) = Rig::darks_on(Rig::with_short_reads());
    rig.confirm_mount();
    rig.lose_the_session(&session);
    rig.stall_phd2_and_have_it_replaced();
    rig.is_cut_off_at_the_limit();
}

#[test]
fn a_kept_claim_with_an_unknown_mount_sends_phd2_no_command_after_replacing_it() {
    let (rig, session) = Rig::darks_on(Rig::with_short_reads());
    rig.confirm_mount();
    rig.lose_the_session(&session);
    rig.core.server.drop_connections();
    rig.alerted(true);
    rig.stall_phd2_and_have_it_replaced();
    rig.is_sent_nothing_at_the_limit();
}

#[test]
fn a_running_sequence_replaces_a_silent_phd2_connection_and_its_cutoff_stops_it() {
    let rig = Rig::exposing_a_dark_on(Rig::with_short_reads());
    rig.phd2.change(|phd2| {
        phd2.app_state = app_state::GUIDING.to_string();
    });
    rig.stall_phd2_and_have_it_replaced();
    rig.exposing();
    rig.is_cut_off_at_the_limit();
    rig.exposing();
}

/// During a light exposure the sequence reads PHD2's state again and again,
/// at the same pace as the connection is asked whether it still answers. Those
/// unanswered reads do not keep it (ADR 0069).
#[test]
fn a_long_light_replaces_a_silent_phd2_connection_and_its_cutoff_stops_it() {
    let rig = Rig::configured(&[], |text| {
        // Short, because the silent connection is found by this deadline
        // expiring.
        let read = "read_seconds = 60\n";
        assert!(text.contains(read));
        text.replace(read, "read_seconds = 5\n")
    });
    rig.open(json!([lights(2)]));
    rig.to_calibration();
    // Centered: the next exposure is the first light.
    rig.prompt("recalibration");
    rig.core.server.hang_exposure_after(0);
    let before = exposures(&rig.core.server);
    rig.confirm("recalibration");
    rig.core
        .until("the light", |_| exposures(&rig.core.server) > before);
    rig.exposing();
    rig.stall_phd2_and_have_it_replaced();
    rig.exposing();
    rig.is_cut_off_at_the_limit();
    rig.exposing();
}

/// A claim that is let go connects PHD2 no more.
#[test]
fn a_dropped_claim_does_not_connect_phd2_again() {
    let (rig, _) = Rig::tracking_darks();
    rig.confirm_mount();
    let session = rig.open(json!([darks(1)]));
    rig.prompt("mount_state");
    rig.phd2_connected(2);
    // Lets the earlier claim go; the new one was never confirmed.
    rig.core.stop();
    rig.core.until("the stop", |state| {
        state["stop"]["mount"]["state"] == "done"
    });
    rig.lose_the_session(&session);
    rig.phd2_connected(0);
    rig.phd2.drop_connections();
    thread::sleep(Duration::from_millis(2500));
    assert_eq!(rig.phd2.connections(), 0);
}

impl Rig {
    /// PHD2 is gone for longer than one wait between attempts, then back and
    /// guiding. Waits for the core to connect again, and checks that it only
    /// read from PHD2.
    fn lose_phd2_and_have_it_back(&mut self) {
        let sent = self.phd2.received().len();
        self.phd2.go_away();
        thread::sleep(Duration::from_millis(1500));
        self.phd2.change(|phd2| {
            phd2.app_state = app_state::GUIDING.to_string();
        });
        self.phd2.come_back().unwrap();
        self.phd2_connected(1);
        // Its state is read after connecting.
        self.core.until("what PHD2 reports", |state| {
            state["mount"]["guider"]["state"]["value"] == "guiding"
        });
        for request in &self.phd2.received()[sent..] {
            assert!(request.method.starts_with("get_"), "{}", request.method);
        }
    }

    /// The cutoff is due: PHD2 is stopped and the mount no longer tracks.
    fn is_cut_off_at_the_limit(&self) {
        let (tracking, stops) = (self.mount_sent(TRACK), self.phd2_sent("stop_capture"));
        self.past_the_limit();
        self.core.until("a mount that does not track", |state| {
            state["mount"]["readings"]["tracking"]["value"] == "off"
        });
        assert_eq!(self.mount_sent(TRACK), tracking + 1);
        assert_eq!(self.phd2_sent("stop_capture"), stops + 1);
        assert_eq!(self.phd2.state().app_state, app_state::STOPPED);
    }
}

/// A cutoff that is due while PHD2 is away waits for the background reconnect
/// until `h_max_seconds`: PHD2 that is back before is stopped, and tracking
/// goes off after it (ADR 0081, issue #401).
#[test]
fn a_cutoff_due_while_phd2_is_away_stops_it_when_it_is_back() {
    let (mut rig, session) = Rig::tracking_darks();
    rig.confirm_mount();
    rig.lose_the_session(&session);
    rig.phd2.go_away();
    says_without_phd2(&rig, Some(EARLIER));
    rig.phd2.change(|phd2| {
        phd2.app_state = app_state::GUIDING.to_string();
    });
    let (tracking, stops) = (rig.mount_sent(TRACK), rig.phd2_sent("stop_capture"));
    // Inside the window, before `h_max_seconds`: the cutoff waits.
    rig.past_the_limit();
    thread::sleep(Duration::from_secs(3));
    assert_eq!(rig.mount_sent(TRACK), tracking);
    assert_eq!(rig.phd2_sent("stop_capture"), stops);
    rig.phd2.come_back().unwrap();
    rig.core.until("a mount that does not track", |state| {
        state["mount"]["readings"]["tracking"]["value"] == "off"
    });
    assert_eq!(rig.phd2_sent("stop_capture"), stops + 1);
    assert_eq!(rig.mount_sent(TRACK), tracking + 1);
    assert_eq!(rig.phd2.state().app_state, app_state::STOPPED);
}

/// An open session whose sequence does not run connects PHD2 again, so that
/// its cutoff can still stop PHD2 before tracking off (ADR 0059).
#[test]
fn a_paused_session_connects_phd2_again_and_its_cutoff_stops_it() {
    let (mut rig, _) = Rig::tracking_darks();
    rig.confirm_mount();
    rig.core.until_status("paused");
    rig.lose_phd2_and_have_it_back();
    rig.is_cut_off_at_the_limit();
}

/// A Stop leaves the mount not tracking, so only the connection is looked at.
#[test]
fn a_stopped_session_connects_phd2_again() {
    let (mut rig, _) = Rig::tracking_darks();
    rig.confirm_mount();
    rig.core.stop();
    rig.core.until("the stop", |state| {
        state["stop"]["mount"]["state"] == "done" && state["stop"]["guider"]["state"] == "done"
    });
    rig.core.until_status("stopped");
    rig.lose_phd2_and_have_it_back();
}

#[test]
fn a_finished_session_connects_phd2_again_and_its_cutoff_stops_it() {
    let (mut rig, _) = Rig::tracking_darks();
    rig.core.server.set_image(dark_of(delivery()));
    rig.confirm_mount();
    rig.confirm("cover");
    rig.core.until_status("finished");
    rig.lose_phd2_and_have_it_back();
    rig.is_cut_off_at_the_limit();
}

#[test]
fn a_paused_session_with_an_unknown_mount_sends_phd2_no_command_after_connecting_again() {
    let (rig, _) = Rig::tracking_darks();
    rig.confirm_mount();
    rig.core.server.drop_connections();
    rig.alerted(true);
    let sent = (rig.mount_sent(TRACK), rig.phd2_sent("stop_capture"));
    rig.phd2.drop_connections();
    rig.phd2_connected(1);
    // Past the limit by the last position there was: no reading comes now.
    rig.set_sidereal_time(LST + 6.0);
    thread::sleep(Duration::from_secs(2));
    assert_eq!((rig.mount_sent(TRACK), rig.phd2_sent("stop_capture")), sent);
}

/// A mount never confirmed gets nothing from the cutoff, so nothing connects
/// PHD2 for it: the operator's answers do.
#[test]
fn a_paused_session_with_an_unconfirmed_mount_does_not_connect_phd2_again() {
    let (rig, _) = Rig::tracking_darks();
    rig.core.until_status("paused");
    rig.phd2_connected(1);
    rig.phd2.drop_connections();
    thread::sleep(Duration::from_millis(2500));
    assert_eq!(rig.phd2.connections(), 0);
}

impl Rig {
    /// A confirmed, tracking mount with a dark under way for far longer than
    /// PHD2 is lost for.
    fn exposing_a_dark() -> Self {
        Self::exposing_a_dark_on(Rig::start())
    }

    /// [`Rig::exposing_a_dark`] on this rig.
    fn exposing_a_dark_on(rig: Self) -> Self {
        let (rig, _) = Rig::darks_on(rig);
        rig.confirm_mount();
        rig.core.server.set_image(dark_of(delivery()));
        rig.core.server.hang_exposure_after(0);
        let before = exposures(&rig.core.server);
        rig.confirm("cover");
        rig.core
            .until("the dark", |_| exposures(&rig.core.server) > before);
        rig.exposing();
        rig
    }

    /// An exposure is under way.
    fn exposing(&self) {
        self.core.until("an exposure", |state| {
            state["status"] == "running" && frame_states(state).contains(&"capturing")
        });
    }
}

/// A cutoff due during an exposure still under way can stop PHD2 after its
/// connection was lost (ADR 0061).
#[test]
fn a_running_sequence_connects_phd2_again_and_its_cutoff_stops_it() {
    let mut rig = Rig::exposing_a_dark();
    rig.lose_phd2_and_have_it_back();
    rig.exposing();
    rig.is_cut_off_at_the_limit();
    rig.exposing();
}

#[test]
fn a_running_sequence_with_an_unknown_mount_sends_phd2_no_command_after_connecting_again() {
    let mut rig = Rig::exposing_a_dark();
    // Another client stops the tracking.
    rig.core.server.update(
        MOUNT,
        TRACK,
        PulseState::Ok,
        &[("TRACK_ON", "Off"), ("TRACK_OFF", "On")],
    );
    rig.alerted(true);
    let sent = (rig.mount_sent(TRACK), rig.phd2_sent("stop_capture"));
    rig.lose_phd2_and_have_it_back();
    rig.exposing();
    // Past the limit by the position that is still read.
    rig.set_sidereal_time(LST + 6.0);
    thread::sleep(Duration::from_secs(2));
    assert_eq!((rig.mount_sent(TRACK), rig.phd2_sent("stop_capture")), sent);
}

/// The lost guider is handled as before (ADR 0015): the exposure is finished
/// and saved, the sequence pauses, and nothing that changes PHD2 is sent
/// without the operator.
#[test]
fn a_running_sequence_still_pauses_for_a_guider_lost_and_connected_again() {
    let mut rig = Rig::start();
    let session = rig.open(json!([lights(2)]));
    rig.to_calibration();
    // Centered: the next exposure is the first light.
    rig.prompt("recalibration");
    rig.core.server.hang_exposure_after(0);
    let before = exposures(&rig.core.server);
    rig.confirm("recalibration");
    rig.core
        .until("the light", |_| exposures(&rig.core.server) > before);
    rig.exposing();
    let sent = rig.phd2.received().len();
    rig.lose_phd2_and_have_it_back();
    rig.exposing();
    rig.core.server.finish_exposure(CAMERA);
    // Asked of the new connection, from the start.
    rig.prompt("guider_connect");
    let state = rig.core.state();
    assert_eq!(state["pause"]["kind"], "guider_lost", "{state:#}");
    assert_eq!(rig.frame_files(&session), 1);
    for request in &rig.phd2.received()[sent..] {
        assert!(request.method.starts_with("get_"), "{}", request.method);
    }
    rig.confirm("guider_connect");
    rig.prompt("guider_recovery");
}

impl Rig {
    /// PHD2's connection is lost, and made again, while the first centering
    /// exposure of a light is under way. Its solve will be off the target, so
    /// a correction is due.
    fn lose_phd2_while_centering() -> Self {
        let rig = Rig::start();
        rig.open(json!([lights(1)]));
        rig.to_the_target();
        let off = J2000::new(Hours::new(6.0).unwrap(), Degrees::new(20.2).unwrap()).unwrap();
        rig._solver.script(&[
            Run::new(&solved(off), 0),
            Run::new(&solved(target()), 0),
            Run::new(&solved(target()), 0),
        ]);
        rig.core.server.hang_exposure_after(0);
        let before = exposures(&rig.core.server);
        rig.confirm("target");
        rig.core.until("the centering exposure", |_| {
            exposures(&rig.core.server) > before
        });
        rig.phd2.drop_connections();
        rig.phd2_connected(1);
        rig
    }
}

/// A correction go-to made after the connection is back still stops PHD2's
/// capture first, and guiding waits for the operator (ADR 0061).
#[test]
fn a_correction_after_phd2_is_connected_again_stops_it_first_and_does_not_guide() {
    let rig = Rig::lose_phd2_while_centering();
    let sent = (rig.mount_sent(GOTO), rig.phd2_sent("stop_capture"));
    rig.core.server.finish_exposure(CAMERA);
    rig.prompt("guider_connect");
    assert_eq!(rig.mount_sent(GOTO), sent.0 + 1);
    assert_eq!(rig.phd2_sent("stop_capture"), sent.1 + 1);
    assert_eq!(rig.phd2_sent("guide"), 0);
}

#[test]
fn no_correction_is_sent_to_an_unknown_mount_after_phd2_is_connected_again() {
    let rig = Rig::lose_phd2_while_centering();
    // Another client stops the tracking.
    rig.core.server.update(
        MOUNT,
        TRACK,
        PulseState::Ok,
        &[("TRACK_ON", "Off"), ("TRACK_OFF", "On")],
    );
    rig.alerted(true);
    let sent = (rig.mount_sent(GOTO), rig.phd2_sent("stop_capture"));
    rig.core.server.finish_exposure(CAMERA);
    rig.core.until_status("paused");
    assert_eq!((rig.mount_sent(GOTO), rig.phd2_sent("stop_capture")), sent);
}

/// Connecting again by itself does not make a question asked on the lost
/// connection answerable on the new one.
#[test]
fn an_answer_about_a_lost_phd2_connection_is_not_taken_on_the_next() {
    let rig = Rig::start();
    rig.open(json!([lights(1)]));
    rig.confirm("mount_connect");
    rig.confirm("mount_state");
    // Each question about PHD2 in turn, after those before it are answered.
    let kinds = ["guider_connect", "guiding", "dither_scale"];
    for (before, kind) in kinds.iter().enumerate() {
        for earlier in &kinds[..before] {
            rig.confirm(earlier);
        }
        let id = rig.prompt(kind)["id"].clone();
        let sent = (rig.phd2_sent("set_connected"), rig.phd2_sent("guide"));
        rig.phd2.drop_connections();
        rig.phd2_connected(1);
        let (status, said) = rig.core.command("confirm", json!({"prompt_id": id}));
        assert_eq!(status, 409, "{kind}: {said}");
        assert!(said.to_string().contains("changed since"), "{said}");
        assert_eq!(
            (rig.phd2_sent("set_connected"), rig.phd2_sent("guide")),
            sent
        );
        // The new connection is asked about from the start.
        rig.prompt("guider_connect");
    }
}

#[test]
fn a_recalibration_or_recovery_asked_on_a_lost_phd2_connection_is_asked_anew() {
    let rig = Rig::start();
    rig.core.server.ok_before_image(Duration::from_millis(500));
    rig.open(json!([lights(3)]));
    rig.to_calibration();
    // Answers the prompt after PHD2 has been lost and connected again.
    let refused = |kind: &str| {
        let id = rig.prompt(kind)["id"].clone();
        let guides = rig.phd2_sent("guide");
        rig.phd2.drop_connections();
        rig.phd2_connected(1);
        let (status, said) = rig.core.command("confirm", json!({"prompt_id": id}));
        assert_eq!(status, 409, "{kind}: {said}");
        assert!(said.to_string().contains("changed since"), "{said}");
        assert_eq!(rig.phd2_sent("guide"), guides);
        // So that the next answer does not race the read of the new
        // connection. An answer given before it has its own test.
        shows_phd2(&rig);
    };
    refused("recalibration");
    // Asked of the new connection, and taken: its other questions follow.
    for kind in ["recalibration", "guider_connect", "guiding", "dither_scale"] {
        rig.confirm(kind);
    }
    rig.core.until("an exposure", |state| {
        frame_states(state).contains(&"capturing")
    });
    rig.phd2.stop_guiding();
    rig.prompt("guider_recovery");
    refused("guider_recovery");
    // The new connection is asked about from the start, then the loss.
    for kind in ["guider_connect", "guider_recovery"] {
        rig.confirm(kind);
    }
}

/// Issue #468: an answer given while the connection made again has not read
/// PHD2 is recorded with the word the page showed. The fake holds the first
/// read, so the answer falls in that window.
#[test]
fn an_answer_given_before_phd2_is_read_again_is_recorded_as_the_page_showed_it() {
    // The held read is answered within its deadline, 60 s.
    let rig = Rig::start();
    rig.core.server.ok_before_image(Duration::from_millis(500));
    let session = rig.open(json!([lights(3)]));
    rig.to_calibration();
    let lost = rig.prompt("recalibration")["id"].clone();
    rig.phd2
        .before_reply("get_app_state", &[], Duration::from_secs(5));
    rig.phd2.drop_connections();
    rig.phd2_connected(1);
    // The answer to the lost connection's question makes the core ask anew.
    let (status, said) = rig.core.command("confirm", json!({"prompt_id": lost}));
    assert_eq!(status, 409, "{said}");
    let unread = json!({"state": "unknown", "why": "not_read_on_this_connection"});
    rig.core
        .until("the question of the new connection", |state| {
            state["prompt"]["kind"] == "recalibration"
                && state["prompt"]["id"] != lost
                && state["mount"]["guider"]["equipment"] == unread
        });
    rig.confirm("recalibration");
    let answers = rig.core.answers(&session);
    let record = answers.iter().find(|r| r["prompt"] == "recalibration");
    let record = record.unwrap();
    assert_eq!(
        record["readings"]["guider"]["equipment"], unread,
        "{record:#}"
    );
    assert_eq!(record["v"], 13, "{record:#}");
}

#[test]
fn a_confirmed_mount_is_cut_off_with_no_session_open() {
    let (rig, session) = Rig::tracking_darks();
    rig.confirm_mount();
    rig.lose_the_session(&session);
    let state = rig.core.state();
    assert_eq!(state["mount"]["cutoff_running"], true, "{state:#}");
    assert_eq!(state["mount"]["alert"], Value::Null, "{state:#}");
    let (tracking, stops) = (rig.mount_sent(TRACK), rig.phd2_sent("stop_capture"));
    rig.past_the_limit();
    rig.core.until("a mount that does not track", |state| {
        state["mount"]["readings"]["tracking"]["value"] == "off"
    });
    assert_eq!(rig.mount_sent(TRACK), tracking + 1);
    assert_eq!(rig.phd2_sent("stop_capture"), stops + 1);
    // There is no journal to record it in, which is said.
    rig.core.until("the unrecorded command", |state| {
        state["messages"]
            .to_string()
            .contains("no synced record of it")
    });
    // What the interface shows of it stays with the claim.
    rig.core.until("the report of the cutoff", |state| {
        state["mount"]["cutoff"]
            .as_str()
            .is_some_and(|report| report.contains("tracking was confirmed off"))
            && state["cutoff_alerts"]
                .to_string()
                .contains("no synced record of it")
    });
    // The closed session's journal holds neither command.
    let journal = rig.core.journal(&session);
    assert!(!journal.contains("tracking_off"), "{journal}");
}

#[test]
fn a_mount_never_confirmed_in_this_run_is_alerted_and_sent_nothing() {
    let rig = Rig::start();
    rig.connect_mount_elsewhere(true);
    // At startup, with no session.
    rig.alerted(false);
    rig.is_sent_nothing_at_the_limit();
    // Only what the other client sent: connect and tracking on.
    assert_eq!(commanded(&rig.core.server, MOUNT), ["CONNECTION", TRACK]);

    // The limits approved, and the session gone before the mount was looked
    // at.
    rig.set_sidereal_time(LST);
    let session = rig.open(json!([darks(1)]));
    rig.prompt("mount_state");
    rig.alerted(true);
    rig.lose_the_session(&session);
    rig.alerted(false);
    rig.is_sent_nothing_at_the_limit();

    // A confirmation does not survive a restart.
    rig.set_sidereal_time(LST);
    rig.open(json!([darks(1)]));
    rig.confirm_mount();
    let rig = rig.restart();
    rig.alerted(false);
    rig.is_sent_nothing_at_the_limit();
}

#[test]
fn a_confirmed_mount_that_was_lost_since_is_sent_nothing_with_no_session() {
    let (rig, session) = Rig::tracking_darks();
    rig.confirm_mount();
    rig.lose_the_session(&session);
    rig.core.server.drop_connections();
    rig.alerted(true);
    rig.is_sent_nothing_at_the_limit();
}

#[test]
fn a_stop_with_no_session_goes_through_the_kept_claim() {
    let (rig, session) = Rig::tracking_darks();
    rig.confirm_mount();
    rig.lose_the_session(&session);
    rig.core.stop();
    rig.core.until("the stop", |state| {
        state["stop"]["mount"]["state"] == "done"
    });
    assert_eq!(rig.mount_sent(ABORT), 1);
    // The claim's gate sent it, so it expects the mount to be stopped. A
    // tracking mount from here on is not what it left, and is unknown.
    rig.core.until("a stopped mount", |state| {
        state["mount"]["state"] == "stopped"
    });
    rig.connect_mount_elsewhere(true);
    rig.alerted(true);
    rig.is_sent_nothing_at_the_limit();
}

#[test]
fn a_stop_beside_a_new_session_lets_the_earlier_claim_go() {
    let (rig, _) = Rig::tracking_darks();
    rig.confirm_mount();
    rig.open(json!([darks(1)]));
    rig.prompt("mount_state");
    rig.core.stop();
    // The driver reports the abort's tracking off only at its next poll, and
    // takes tracking on sent before that for a repeat: it is waited for.
    let state = rig.core.until("the stop and tracking off", |state| {
        state["stop"]["mount"]["state"] == "done"
            && state["mount"]["readings"]["tracking"]["value"] == "off"
    });
    // The new session's claim is the only one left.
    let note = state["mount"]["note"].as_str().unwrap();
    assert!(note.starts_with("A session holds"), "{state:#}");
    rig.connect_mount_elsewhere(true);
    rig.alerted(true);
    rig.is_sent_nothing_at_the_limit();
}

#[test]
fn a_new_session_leaves_the_earlier_cutoff_until_its_mount_is_confirmed() {
    let (rig, _) = Rig::tracking_darks();
    rig.confirm_mount();
    rig.open(json!([darks(1)]));
    rig.prompt("mount_state");
    let state = rig.core.state();
    assert_eq!(state["mount"]["cutoff_running"], true, "{state:#}");
    assert_eq!(state["mount"]["alert"], Value::Null, "{state:#}");
    let tracking = rig.mount_sent(TRACK);
    rig.past_the_limit();
    rig.core
        .until("tracking off", |_| rig.mount_sent(TRACK) > tracking);
}

#[test]
fn only_one_cutoff_acts_once_the_new_sessions_mount_is_confirmed() {
    let (rig, _) = Rig::tracking_darks();
    rig.confirm_mount();
    let session = rig.open(json!([darks(1)]));
    rig.confirm_mount();
    let (tracking, stops) = (rig.mount_sent(TRACK), rig.phd2_sent("stop_capture"));
    rig.past_the_limit();
    rig.core.until("a mount that does not track", |state| {
        state["mount"]["readings"]["tracking"]["value"] == "off"
    });
    thread::sleep(Duration::from_secs(1));
    assert_eq!(rig.mount_sent(TRACK), tracking + 1);
    assert_eq!(rig.phd2_sent("stop_capture"), stops + 1);
    assert!(rig.core.journal(&session).contains("tracking_off"));
}

impl Rig {
    /// Asks to confirm the mount with no session and approves the limits.
    fn claim_with_no_session(&self) {
        let said = self.core.done("mount", json!({}));
        assert_eq!(said["outcome"], "needs_confirmation", "{said}");
        let text = self.prompt("cutoff_limit")["text"].clone();
        let text = text.as_str().unwrap();
        assert!(text.contains("900 s") && text.contains("3600 s"), "{text}");
        assert!(text.contains("no session"), "{text}");
        self.confirm("cutoff_limit");
    }

    /// A tracking mount with PHD2 guiding, as after a restart of the core.
    fn tracking_with_no_session() -> Self {
        let rig = Rig::start();
        rig.connect_mount_elsewhere(true);
        rig.phd2.change(|phd2| {
            phd2.connected = true;
            phd2.app_state = app_state::GUIDING.to_string();
        });
        rig
    }
}

#[test]
fn the_operator_confirms_the_mount_with_no_session_and_the_cutoff_acts() {
    let rig = Rig::tracking_with_no_session();
    rig.alerted(false);
    rig.claim_with_no_session();
    // Nothing was sent to the mount, and the limits are approved but the
    // mount is not yet confirmed: nothing may be sent at the limit.
    rig.prompt("mount_state");
    assert_eq!(commanded(&rig.core.server, MOUNT), ["CONNECTION", TRACK]);
    rig.is_sent_nothing_at_the_limit();
    rig.set_sidereal_time(LST);
    rig.confirm("mount_state");
    let state = rig.core.until("a running cutoff", |state| {
        state["mount"]["cutoff_running"] == true && state["prompt"].is_null()
    });
    assert_eq!(state["status"], "idle", "{state:#}");
    assert_eq!(state["session"], Value::Null, "{state:#}");
    assert_eq!(state["mount"]["alert"], Value::Null, "{state:#}");
    assert_eq!(rig.core.sessions(), 0);
    let (tracking, stops) = (rig.mount_sent(TRACK), rig.phd2_sent("stop_capture"));
    rig.past_the_limit();
    rig.core.until("a mount that does not track", |state| {
        state["mount"]["readings"]["tracking"]["value"] == "off"
    });
    assert_eq!(rig.mount_sent(TRACK), tracking + 1);
    assert_eq!(rig.phd2_sent("stop_capture"), stops + 1);
    // There is no journal to record it in, which is said.
    rig.core.until("the unrecorded command", |state| {
        state["messages"]
            .to_string()
            .contains("no synced record of it")
    });
    // A confirmation does not survive a restart.
    let rig = rig.restart();
    rig.alerted(false);
}

/// Issue #578: the claim with no session tells of a calibration record that
/// cannot be read, as a session's does, and says nothing where there is none.
#[test]
fn a_claim_with_no_session_tells_of_a_calibration_record_that_cannot_be_read() {
    for unreadable in [false, true] {
        let rig = Rig::tracking_with_no_session();
        if unreadable {
            let record = rig.core.home.support().join("calibration.json");
            fs::write(record, "{\"version\":").unwrap();
        }
        let before = commanded(&rig.core.server, MOUNT);
        rig.claim_with_no_session();
        rig.prompt("mount_state");
        let messages = rig.core.state()["messages"].to_string();
        let said = messages.contains("the stored calibration record cannot be read");
        assert_eq!(said, unreadable, "{messages}");
        assert_eq!(commanded(&rig.core.server, MOUNT), before);
    }
}

#[test]
fn a_mount_not_confirmed_with_no_session_is_sent_nothing_and_stop_withdraws_the_question() {
    let rig = Rig::tracking_with_no_session();
    rig.claim_with_no_session();
    rig.prompt("mount_state");
    rig.core.stop();
    // The driver reports the abort's tracking off only at its next poll, and
    // takes tracking on sent before that for a repeat: it is waited for.
    rig.core.until("the question withdrawn", |state| {
        state["prompt"].is_null()
            && state["stop"]["mount"]["state"] == "done"
            && state["mount"]["readings"]["tracking"]["value"] == "off"
    });
    rig.connect_mount_elsewhere(true);
    rig.alerted(false);
    rig.is_sent_nothing_at_the_limit();
}

#[test]
fn a_stop_while_the_mount_is_claimed_or_asked_about_leaves_no_claim_and_no_question() {
    // The Stop falls at different points of the wait for the claim and for
    // the question.
    for after in [0, 10, 40, 120] {
        let rig = Rig::tracking_with_no_session();
        rig.core.done("mount", json!({}));
        let id = rig.prompt("cutoff_limit")["id"].clone();
        thread::scope(|scope| {
            scope.spawn(|| {
                rig.core.command("confirm", json!({"prompt_id": id}));
            });
            thread::sleep(Duration::from_millis(after));
            rig.core.stop();
        });
        rig.core.until("the stop", |state| {
            state["stop"]["mount"]["state"] == "done"
                && state["mount"]["readings"]["tracking"]["value"] == "off"
        });
        thread::sleep(Duration::from_millis(500));
        let state = rig.core.state();
        assert!(state["prompt"].is_null(), "{after}: {state:#}");
        assert_eq!(
            state["mount"]["cutoff_running"], false,
            "{after}: {state:#}"
        );
        // Only what the other client sent, and the abort.
        assert_eq!(rig.mount_sent(TRACK), 1, "{after}");
    }
}

/// A driver already reported disconnected refuses the command before the
/// operator is asked to approve anything.
#[test]
fn a_mount_reported_disconnected_is_refused_before_the_cutoff_is_asked() {
    let rig = Rig::start();
    rig.core.until("the mount's driver", |state| {
        state["mount"]["readings"]["connection"]["value"] == "disconnected"
    });
    let (status, said) = rig.core.command("mount", json!({}));
    assert_eq!(status, 409, "{said}");
    let reason = said["reason"].as_str().unwrap();
    assert!(reason.contains("driver is not connected"), "{reason}");
    let state = rig.core.state();
    assert!(state["prompt"].is_null(), "{state:#}");
    assert_eq!(state["mount"]["cutoff_running"], false, "{state:#}");
    assert!(commanded(&rig.core.server, MOUNT).is_empty());
}

/// So does a driver whose connection is in alert, which the claim would take
/// for a disconnected one.
#[test]
fn a_mount_whose_connection_is_in_alert_is_refused_before_the_cutoff_is_asked() {
    let rig = Rig::start();
    rig.connect_mount_elsewhere(false);
    rig.core.server.update(
        MOUNT,
        "CONNECTION",
        PulseState::Alert,
        &[("CONNECT", "On"), ("DISCONNECT", "Off")],
    );
    rig.core.until("a connection in alert", |state| {
        state["mount"]["readings"]["connection"]["state"] == "alert"
    });
    let (status, said) = rig.core.command("mount", json!({}));
    assert_eq!(status, 409, "{said}");
    assert!(said["reason"].as_str().unwrap().contains("not connected"));
    assert!(rig.core.state()["prompt"].is_null());
}

#[test]
fn a_mount_whose_driver_is_not_connected_is_not_connected_with_no_session() {
    // It is connected when the command is sent, and no longer when the
    // cutoff is approved.
    let rig = Rig::start();
    rig.connect_mount_elsewhere(false);
    rig.core.until("a connected mount", |state| {
        state["mount"]["readings"]["connection"]["value"] == "connected"
    });
    rig.core.done("mount", json!({}));
    let id = rig.prompt("cutoff_limit")["id"].clone();
    rig.core.server.update(
        MOUNT,
        "CONNECTION",
        PulseState::Ok,
        &[("CONNECT", "Off"), ("DISCONNECT", "On")],
    );
    rig.core.until("a disconnected mount", |state| {
        state["mount"]["readings"]["connection"]["value"] == "disconnected"
    });
    let before = commanded(&rig.core.server, MOUNT);
    let (status, said) = rig.core.command("confirm", json!({"prompt_id": id}));
    assert_eq!(status, 409, "{said}");
    assert!(said["reason"].as_str().unwrap().contains("not connected"));
    let state = rig.core.until("the reason", |state| {
        state["messages"].to_string().contains("not connected")
    });
    assert!(state["prompt"].is_null(), "{state:#}");
    assert_eq!(state["mount"]["cutoff_running"], false, "{state:#}");
    // The connection is a command, and a command needs a session's record.
    assert_eq!(commanded(&rig.core.server, MOUNT), before);
}

#[test]
fn the_mount_is_not_confirmed_with_no_session_while_a_session_is_open() {
    let (rig, _) = Rig::tracking_darks();
    let (status, said) = rig.core.command("mount", json!({}));
    assert_eq!(status, 409, "{said}");
    let state = rig.core.state();
    assert_eq!(state["prompt"]["kind"], "mount_state", "{state:#}");
}

#[test]
fn a_mount_confirmed_with_no_session_is_replaced_by_the_next_sessions() {
    let rig = Rig::tracking_with_no_session();
    rig.claim_with_no_session();
    rig.confirm("mount_state");
    rig.core
        .until("a running cutoff", |s| s["mount"]["cutoff_running"] == true);
    rig.open(json!([darks(1)]));
    rig.confirm_mount();
    let (tracking, stops) = (rig.mount_sent(TRACK), rig.phd2_sent("stop_capture"));
    rig.past_the_limit();
    rig.core.until("a mount that does not track", |state| {
        state["mount"]["readings"]["tracking"]["value"] == "off"
    });
    thread::sleep(Duration::from_secs(1));
    assert_eq!(rig.mount_sent(TRACK), tracking + 1);
    assert_eq!(rig.phd2_sent("stop_capture"), stops + 1);
}

impl Rig {
    /// A mount confirmed with the `mount` command while it tracks, after the
    /// cutoff of an earlier claim has run: that cutoff stays in force.
    fn commanded_after_a_cutoff() -> Self {
        let (rig, session) = Self::tracking_darks();
        rig.confirm_mount();
        rig.lose_the_session(&session);
        rig.past_the_limit();
        rig.core.until("the cutoff finished", |state| {
            state["mount"]["cutoff"]
                .as_str()
                .is_some_and(|text| text.contains("tracking was confirmed off"))
        });
        rig.set_sidereal_time(LST);
        rig.connect_mount_elsewhere(true);
        rig.core.until("a tracking mount", |state| {
            state["mount"]["readings"]["tracking"]["value"] == "on"
        });
        rig.claim_with_no_session();
        rig.confirm("mount_state");
        rig
    }

    /// The Stop leaves the mount known to be stopped: the offer follows.
    fn stop_and_be_offered(&self) -> Value {
        self.core.stop();
        self.core.until("the stop", |state| {
            state["stop"]["mount"]["state"] == "done"
        });
        self.prompt("cutoff_stand_down")
    }

    /// No offer comes, also after a few ticks.
    fn is_offered_nothing(&self) {
        thread::sleep(Duration::from_millis(500));
        let state = self.core.state();
        assert_eq!(state["prompt"], Value::Null, "{state:#}");
    }
}

/// Issue #382: with no session, an earlier cutoff is said and can be stood
/// down once the mount is stopped. Answering sends nothing.
#[test]
fn an_earlier_cutoff_is_said_and_stood_down_with_no_session() {
    let rig = Rig::commanded_after_a_cutoff();
    let state = rig.core.until("the earlier cutoff said", |state| {
        state["mount"]["cutoff_in_force"].is_string()
    });
    let note = state["mount"]["cutoff_in_force"].as_str().unwrap();
    assert!(note.contains("mount command"), "{note}");
    // The mount tracks: there is nothing to offer yet.
    rig.is_offered_nothing();

    let offer = rig.stop_and_be_offered();
    let text = offer["text"].as_str().unwrap();
    assert!(text.contains("tracking was confirmed off"), "{text}");
    assert!(rig.core.state()["mount"]["cutoff_in_force"].is_string());
    let sent = commanded(&rig.core.server, MOUNT);
    rig.confirm("cutoff_stand_down");
    let state = rig.core.until("no report of a cutoff", |state| {
        state["mount"]["cutoff"].is_null()
    });
    assert!(state["mount"]["cutoff_in_force"].is_null(), "{state:#}");
    assert_eq!(state["session"], Value::Null, "{state:#}");
    rig.is_offered_nothing();
    assert_eq!(commanded(&rig.core.server, MOUNT), sent);

    // The next session's claim takes over nothing, also of a tracking mount.
    rig.connect_mount_elsewhere(true);
    rig.open(json!([darks(1)]));
    rig.confirm_mount();
    let state = rig.core.state();
    assert!(state["mount"]["cutoff_in_force"].is_null(), "{state:#}");
}

/// The mount starts to track without being told, so its state is unknown: the
/// offer is withdrawn, its answer is refused, the cutoff stays in force and
/// nothing is sent.
#[test]
fn the_offer_with_no_session_lapses_when_the_mount_becomes_unknown() {
    let rig = Rig::commanded_after_a_cutoff();
    let offered = rig.stop_and_be_offered()["id"].clone();
    rig.connect_mount_elsewhere(true);
    rig.core
        .until("no offer", |state| state["prompt"].is_null());
    let sent = commanded(&rig.core.server, MOUNT);
    let (status, said) = rig.core.command("confirm", json!({"prompt_id": offered}));
    assert_eq!(status, 409, "{said}");
    rig.is_offered_nothing();
    let state = rig.core.state();
    assert!(state["mount"]["cutoff_in_force"].is_string(), "{state:#}");
    assert_eq!(commanded(&rig.core.server, MOUNT), sent);
}

/// Issue #353: a finished cutoff is carried through a claim made with no
/// session that is never confirmed. A Stop withdraws the unconfirmed
/// replacement, and the next confirmed claim still
/// takes the cutoff over.
#[test]
fn a_stop_withdrawing_an_unconfirmed_replacement_keeps_the_finished_cutoff() {
    let rig = Rig::kept_after_a_cutoff();
    rig.set_sidereal_time(LST);
    rig.connect_mount_elsewhere(true);
    rig.core.until("a tracking mount", |state| {
        state["mount"]["readings"]["tracking"]["value"] == "on"
    });
    rig.claim_with_no_session();
    rig.prompt("mount_state");
    rig.core.stop();
    rig.core.until("the question withdrawn", |state| {
        state["prompt"].is_null()
            && state["stop"]["mount"]["state"] == "done"
            && state["mount"]["readings"]["tracking"]["value"] == "off"
    });

    // The cutoff the withdrawn claim carried is taken over by the next claim.
    rig.connect_mount_elsewhere(true);
    rig.core.until("a tracking mount", |state| {
        state["mount"]["readings"]["tracking"]["value"] == "on"
    });
    rig.claim_with_no_session();
    // What that cutoff reports of itself is not pinned here.
    let text = rig.prompt("mount_state")["text"].clone();
    assert!(text.as_str().unwrap().contains(TAKES_OVER), "{text}");
    rig.confirm("mount_state");
    let state = rig.core.until("the earlier cutoff said", |state| {
        state["mount"]["cutoff_in_force"].is_string()
    });
    let note = state["mount"]["cutoff_in_force"].as_str().unwrap();
    assert!(note.contains("mount command"), "{note}");
    assert_eq!(state["session"], Value::Null, "{state:#}");
}

/// What a question about the mount's state says of a cutoff it takes over.
const TAKES_OVER: &str = "takes over the cutoff of an earlier confirmation";

fn assert_names_the_takeover(prompt: &Value) {
    let text = prompt["text"].as_str().unwrap();
    assert!(
        text.contains(TAKES_OVER) && text.contains("tracking was confirmed off"),
        "{text}"
    );
}

/// Issue #547: the new claim's question names the finished cutoff that
/// confirming it takes over, in a session and with none.
#[test]
fn a_new_claims_question_names_the_earlier_cutoff_it_takes_over() {
    let rig = Rig::kept_after_a_cutoff();
    rig.set_sidereal_time(LST);
    rig.claim_with_no_session();
    assert_names_the_takeover(&rig.prompt("mount_state"));

    let rig = Rig::kept_after_a_cutoff();
    rig.set_sidereal_time(LST);
    rig.open(json!([darks(1)]));
    assert_names_the_takeover(&rig.prompt("mount_state"));
}

/// A cutoff that finishes while the question is open is named by a new
/// question: the one that did not name it can no longer be answered. Nothing
/// is confirmed or sent by that answer.
#[test]
fn a_cutoff_that_finishes_under_an_open_question_is_named_by_a_new_one() {
    for with_session in [true, false] {
        let (rig, session) = Rig::tracking_darks();
        rig.confirm_mount();
        if with_session {
            rig.open(json!([darks(1)]));
        } else {
            rig.lose_the_session(&session);
            rig.claim_with_no_session();
        }
        let asked = rig.prompt("mount_state");
        let text = asked["text"].as_str().unwrap();
        assert!(!text.contains(TAKES_OVER), "{text}");

        rig.past_the_limit();
        let renewed = rig.core.until("the takeover named", |state| {
            state["prompt"]["text"]
                .as_str()
                .is_some_and(|text| text.contains(TAKES_OVER))
        })["prompt"]
            .clone();
        assert_eq!(renewed["kind"], "mount_state");
        assert_names_the_takeover(&renewed);
        assert_ne!(renewed["id"], asked["id"]);

        let sent = commanded(&rig.core.server, MOUNT);
        let (status, said) = rig
            .core
            .command("confirm", json!({"prompt_id": asked["id"]}));
        assert_eq!(status, 409, "{said}");
        let state = rig.core.state();
        assert_eq!(state["prompt"]["id"], renewed["id"], "{state:#}");
        rig.confirm("mount_state");
        assert_eq!(commanded(&rig.core.server, MOUNT), sent);
    }
}

/// The cutoff of the claim itself is offered too, once it has finished.
#[test]
fn a_cutoff_that_ran_with_no_session_is_offered_to_be_stood_down() {
    let rig = Rig::tracking_with_no_session();
    rig.claim_with_no_session();
    rig.confirm("mount_state");
    rig.past_the_limit();
    rig.prompt("cutoff_stand_down");
    let state = rig.core.state();
    // It is not an earlier claim's.
    assert!(state["mount"]["cutoff_in_force"].is_null(), "{state:#}");
    let report = state["mount"]["cutoff"].as_str().unwrap();
    assert!(report.contains("tracking was confirmed off"), "{state:#}");
    let sent = commanded(&rig.core.server, MOUNT);
    rig.confirm("cutoff_stand_down");
    rig.core.until("no report of a cutoff", |state| {
        state["mount"]["cutoff"].is_null()
    });
    rig.is_offered_nothing();
    assert_eq!(commanded(&rig.core.server, MOUNT), sent);
}

impl Rig {
    /// A claim kept after its session, whose own cutoff has run and stopped
    /// the mount. The session after it did not open.
    fn kept_after_a_cutoff() -> Self {
        let (rig, session) = Self::tracking_darks();
        rig.confirm_mount();
        rig.lose_the_session(&session);
        rig.past_the_limit();
        rig.core.until("the cutoff finished", |state| {
            state["mount"]["cutoff"]
                .as_str()
                .is_some_and(|text| text.contains("tracking was confirmed off"))
        });
        rig
    }
}

/// Issue #407: the stand-down is offered on a claim kept after its session
/// too, once its cutoff has finished. Answering sends nothing.
#[test]
fn a_claim_kept_after_its_session_is_offered_the_stand_down() {
    let rig = Rig::kept_after_a_cutoff();
    let offer = rig.prompt("cutoff_stand_down");
    let text = offer["text"].as_str().unwrap();
    assert!(text.contains("tracking was confirmed off"), "{text}");
    let state = rig.core.state();
    // It is not an earlier claim's.
    assert!(state["mount"]["cutoff_in_force"].is_null(), "{state:#}");
    assert_eq!(state["session"], Value::Null, "{state:#}");
    let sent = commanded(&rig.core.server, MOUNT);
    rig.confirm("cutoff_stand_down");
    rig.core.until("no report of a cutoff", |state| {
        state["mount"]["cutoff"].is_null()
    });
    rig.is_offered_nothing();
    assert_eq!(commanded(&rig.core.server, MOUNT), sent);
}

/// The mount of a kept claim starts to track without being told, so its state
/// is unknown: the offer is withdrawn, its answer is refused, the cutoff's
/// report stays and nothing is sent.
#[test]
fn the_offer_on_a_kept_claim_lapses_when_the_mount_becomes_unknown() {
    let rig = Rig::kept_after_a_cutoff();
    let offered = rig.prompt("cutoff_stand_down")["id"].clone();
    rig.connect_mount_elsewhere(true);
    rig.core
        .until("no offer", |state| state["prompt"].is_null());
    let sent = commanded(&rig.core.server, MOUNT);
    let (status, said) = rig.core.command("confirm", json!({"prompt_id": offered}));
    assert_eq!(status, 409, "{said}");
    rig.is_offered_nothing();
    let state = rig.core.state();
    assert!(state["mount"]["cutoff"].is_string(), "{state:#}");
    assert_eq!(commanded(&rig.core.server, MOUNT), sent);
}

/// Issue #407: a claim that took over an earlier cutoff in a session still
/// says it is in force once that session is gone, and offers to stand it down
/// when the mount is stopped.
#[test]
fn an_earlier_cutoff_is_said_and_stood_down_on_a_claim_kept_after_its_session() {
    let rig = Rig::kept_after_a_cutoff();
    rig.set_sidereal_time(LST);
    let second = rig.open(json!([darks(1)]));
    rig.prompt("mount_state");
    // Lets the first claim go, so that its cutoff does not act beside this.
    rig.core.stop();
    rig.core.until("the stop", |state| {
        state["stop"]["mount"]["state"] == "done"
    });
    rig.connect_mount_elsewhere(true);
    rig.core.until("a tracking mount", |state| {
        state["mount"]["readings"]["tracking"]["value"] == "on"
    });
    rig.core.done("resume", json!({"session": second}));
    rig.confirm("cutoff_limit");
    // Opened only: what the resumed work asks comes after Resume.
    rig.core.done("resume", json!({}));
    rig.confirm("mount_state");
    rig.core.until("the earlier cutoff said", |state| {
        state["mount"]["cutoff_in_force"].is_string()
    });
    rig.lose_the_session(&second);

    let state = rig.core.state();
    let note = state["mount"]["cutoff_in_force"]
        .as_str()
        .unwrap_or_else(|| panic!("no note: {state:#}"));
    assert!(
        note.contains("has not been stood down") && note.contains("mount command"),
        "{note}"
    );
    assert!(!note.contains("flip"), "{note}");
    rig.stop_and_be_offered();
    assert!(rig.core.state()["mount"]["cutoff_in_force"].is_string());
    let sent = commanded(&rig.core.server, MOUNT);
    rig.confirm("cutoff_stand_down");
    let state = rig.core.until("no report of a cutoff", |state| {
        state["mount"]["cutoff"].is_null()
    });
    assert!(state["mount"]["cutoff_in_force"].is_null(), "{state:#}");
    rig.is_offered_nothing();
    assert_eq!(commanded(&rig.core.server, MOUNT), sent);
}

/// The state says the stand-in runs, and the one started last does.
fn kept_awake(rig: &Rig) -> u32 {
    let state = until_awake(&rig.core, "running");
    assert_eq!(state["keep_awake"]["alert"], Value::Null, "{state:#}");
    // Its record of the start may follow the state.
    run(&rig.core, 0);
    thread::sleep(Duration::from_millis(500));
    let (pid, _) = *runs(&rig.core).last().unwrap();
    assert!(alive(pid));
    assert_eq!(rig.core.state()["keep_awake"]["state"], "running");
    pid
}

#[test]
fn the_mac_is_kept_awake_after_its_session_closed_until_the_cutoff_has_stopped_the_mount() {
    let (rig, session) = Rig::tracking_darks();
    rig.confirm_mount();
    rig.lose_the_session(&session);
    let pid = kept_awake(&rig);
    rig.past_the_limit();
    // The cutoff is seen to its end, past the tracking off.
    rig.core.until("tracking off, not yet confirmed", |state| {
        state["mount"]["state"] == "stopped"
            && state["mount"]["cutoff"]
                .as_str()
                .is_some_and(|report| report.contains("not confirmed off yet"))
    });
    assert_eq!(rig.core.state()["keep_awake"]["state"], "running");
    assert!(alive(pid));
    let state = until_awake(&rig.core, "off");
    let report = state["mount"]["cutoff"].as_str().unwrap();
    assert!(report.contains("tracking was confirmed off"), "{state:#}");
    // The claim and its cutoff are still there, with nothing left to send.
    assert_eq!(state["mount"]["cutoff_running"], true, "{state:#}");
    until_gone(pid);
}

#[test]
fn the_mac_is_kept_awake_after_a_sequence_that_finished() {
    let (rig, _) = Rig::tracking_darks();
    rig.core.server.set_image(dark_of(delivery()));
    rig.confirm("mount_state");
    rig.confirm("cover");
    rig.core.until_status("finished");
    let pid = kept_awake(&rig);
    // Stopped by the operator, the mount is sent nothing more.
    rig.core.stop();
    until_awake(&rig.core, "off");
    until_gone(pid);
}

#[test]
fn it_ends_when_the_mount_becomes_unknown_with_no_session() {
    let (rig, session) = Rig::tracking_darks();
    rig.confirm_mount();
    rig.lose_the_session(&session);
    let pid = kept_awake(&rig);
    rig.core.server.drop_connections();
    until_awake(&rig.core, "off");
    until_gone(pid);
    rig.is_sent_nothing_at_the_limit();
    assert_eq!(rig.core.state()["keep_awake"]["state"], "off");
}

#[test]
fn it_ends_when_the_kept_claim_is_dropped() {
    let (rig, _) = Rig::tracking_darks();
    rig.confirm_mount();
    let session = rig.open(json!([darks(1)]));
    rig.prompt("mount_state");
    // Lets the earlier claim go; the new one was never confirmed.
    rig.core.stop();
    rig.core.until("the stop", |state| {
        state["stop"]["mount"]["state"] == "done"
    });
    let pid = kept_awake(&rig);
    rig.lose_the_session(&session);
    until_awake(&rig.core, "off");
    until_gone(pid);
}

#[test]
fn a_mount_never_confirmed_does_not_keep_the_mac_awake_without_its_session() {
    let (rig, session) = Rig::tracking_darks();
    rig.lose_the_session(&session);
    until_awake(&rig.core, "off");
}

#[test]
fn an_early_exit_is_said_while_only_the_cutoff_runs() {
    let (rig, session) = Rig::tracking_darks();
    rig.confirm_mount();
    rig.lose_the_session(&session);
    let pid = kept_awake(&rig);
    let killed = std::process::Command::new("/bin/kill")
        .args(["-9", &pid.to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    let state = until_awake(&rig.core, "not_kept");
    let alert = state["keep_awake"]["alert"].as_str().unwrap();
    assert!(alert.contains("not being kept awake"), "{alert}");
    assert!(alert.contains("ended early"), "{alert}");
    assert_eq!(state["mount"]["cutoff_running"], true, "{state:#}");
}

#[test]
fn a_failure_to_start_is_said_while_only_the_cutoff_runs_and_the_cutoff_acts() {
    let rig = Rig::configured(&[], |text| {
        format!("{text}[keep_awake]\npath = '/no-such-directory/caffeinate'\n")
    });
    rig.connect_mount_elsewhere(true);
    let session = rig.open(json!([darks(1)]));
    rig.confirm_mount();
    rig.lose_the_session(&session);
    let state = until_awake(&rig.core, "not_kept");
    let alert = state["keep_awake"]["alert"].as_str().unwrap();
    assert!(alert.contains("could not be started"), "{alert}");
    assert_eq!(state["mount"]["cutoff_running"], true, "{state:#}");
    let tracking = rig.mount_sent(TRACK);
    rig.past_the_limit();
    rig.core
        .until("tracking off", |_| rig.mount_sent(TRACK) > tracking);
}

#[test]
fn a_cutoff_of_a_kept_claim_needs_no_stand_down_in_the_next_session() {
    let (rig, session) = Rig::tracking_darks();
    rig.confirm_mount();
    rig.lose_the_session(&session);
    rig.past_the_limit();
    rig.core.until("a mount that does not track", |state| {
        state["mount"]["readings"]["tracking"]["value"] == "off"
    });
    // Back to before the meridian of the target.
    rig.set_sidereal_time(LST);

    rig.open(json!([lights(1)]));
    rig.confirm("mount_state");
    // The new claim's gate has no cutoff to stand down: PHD2 comes next.
    rig.confirm("guider_connect");
    rig.confirm("guiding");
    rig.confirm("dither_scale");
    rig.confirm("target");
    rig.core.until("the go-to", |_| rig.mount_sent(GOTO) > 0);
}

/// The steps of a journal that have an intent: with the outcome recorded for
/// each, or `None`.
/// A step, its kind, and the outcome recorded and what was reported.
type Step = (u64, String, Option<(String, String)>);

fn step_outcomes(journal: &str) -> Vec<Step> {
    let records: Vec<Value> = journal
        .lines()
        // Each line is a checksum and a space, then the JSON.
        .map(|line| serde_json::from_str(&line[9..]).unwrap())
        .collect();
    records
        .iter()
        .filter(|record| record["type"] == "step_intent")
        .map(|intent| {
            let step = intent["step"].as_u64().unwrap();
            let outcome = records
                .iter()
                .find(|record| record["type"] == "step_outcome" && record["step"] == step)
                .map(|record| {
                    (
                        record["outcome"].as_str().unwrap().to_owned(),
                        record["reported"].as_str().unwrap().to_owned(),
                    )
                });
            (
                step,
                intent["command"]["kind"].as_str().unwrap().to_owned(),
                outcome,
            )
        })
        .collect()
}

#[test]
fn a_signal_during_a_go_to_waits_for_the_outcome_and_starts_no_step() {
    let rig = Rig::start();
    let session = rig.open(json!([lights(2)]));
    rig.to_calibration();
    // The go-to is sent and the mount is slewing.
    let from = Instant::now();
    while rig.mount_sent(GOTO) == 0 {
        assert!(from.elapsed() < LONG, "no go-to");
        thread::sleep(Duration::from_millis(5));
    }
    let Rig { core, .. } = rig;
    let Core { served, home, .. } = core;
    let (status, said) = served.quit("TERM");
    let journal = fs::read_to_string(
        home.path()
            .join("data")
            .join(&session)
            .join("journal.jsonl"),
    )
    .unwrap();
    let steps = step_outcomes(&journal);
    let goto = steps
        .iter()
        .find(|(_, kind, _)| kind == "goto")
        .expect(&journal);
    // Its outcome is in the journal: what the mount reported, or unknown.
    assert!(goto.2.is_some(), "{steps:?}\n{journal}");
    // None is left without one, so a restart finds no unknown mount.
    assert!(
        steps.iter().all(|(_, _, outcome)| outcome.is_some()),
        "{steps:?}"
    );
    assert_eq!(status.code(), Some(0), "{said}");
    // No step was begun after the signal: the session did not go on.
    assert!(!journal.contains("\"frame_saved\""), "{journal}");
}

/// The log line of the quit may stall (its disk may be the one that hangs),
/// and the quit is already in force meanwhile: a go-to that finishes during
/// the stall is followed by no centering exposure.
#[test]
fn a_stalled_log_does_not_let_a_finishing_go_to_start_an_exposure() {
    let rig = Rig::start();
    rig.open(json!([lights(2)]));
    rig.to_calibration();
    let from = Instant::now();
    while rig.mount_sent(GOTO) == 0 {
        assert!(from.elapsed() < LONG, "no go-to");
        thread::sleep(Duration::from_millis(5));
    }
    let Rig { core, .. } = rig;
    let Core {
        served,
        home,
        server,
        ..
    } = core;
    // A named pipe nobody reads: opening the log to append blocks.
    let log = home.logs().join("postvorta.log");
    fs::remove_file(&log).unwrap();
    let made = std::process::Command::new("mkfifo")
        .arg(&log)
        .status()
        .unwrap();
    assert!(made.success());
    let (status, said) = served.quit("TERM");
    thread::sleep(Duration::from_millis(500));
    assert_eq!(
        exposures(&server),
        0,
        "an exposure started after the signal"
    );
    assert_eq!(status.code(), Some(0), "{said}");
}

/// The flip is offered once the sequence has stopped for want of time, asked
/// once, and the sequence goes on from the east side (issue #138; ADR 0011).
#[test]
fn a_light_that_does_not_fit_offers_the_flip_which_is_confirmed_once_and_the_session_goes_on() {
    // A margin of 30 s makes the sequence stop 30 s before the window.
    let rig = Rig::configured(&[], |text| {
        text.replace(
            "exposure_margin_seconds = 0.5",
            "exposure_margin_seconds = 30",
        )
    });
    let session = rig.open(json!([lights(2)]));
    rig.to_calibration();
    rig.prompt("recalibration");
    // The mount tracks the target on the west side. Not asked yet: a
    // confirmation could only be for a prompt that is there.
    assert!(rig.core.state()["prompt"]["kind"] != "flip");
    let (status, _) = rig.core.command("confirm", json!({"prompt_id": "made-up"}));
    assert_eq!(status, 409);
    let state = rig.core.state();
    let ra = state["mount"]["readings"]["position"]["value"]["ra_hours"]
        .as_f64()
        .unwrap();
    // 25 s before the window opens at 840 s past the meridian.
    rig.set_sidereal_time((ra + 840.0 / 3600.0 - 25.0 / 3590.0).rem_euclid(24.0));
    let go_tos = rig.mount_sent(GOTO);
    rig.confirm("recalibration");

    let prompt = rig.prompt("flip");
    assert!(prompt["text"].as_str().unwrap().contains("east side"));
    let state = rig.core.state();
    assert_eq!(state["pause"]["kind"], "no_room", "{state:#}");
    // Nothing is sent for the question.
    assert_eq!(rig.mount_sent(GOTO), go_tos);
    assert_eq!(saved(&state), 0);
    rig.core.lose_the_temperature();
    rig.confirm("flip");
    rig.assert_answered(&session, &["flip"]);

    // The calibration made before the flip is still to be checked in PHD2:
    // the sequence stops for that before it guides again.
    rig.confirm("calibration_side");
    rig.core.done("resume", json!({}));
    let state = rig.core.until_status("finished");
    assert_eq!(saved(&state), 2, "{state:#}");
    // The flip's go-to and the centering after it.
    assert_eq!(rig.mount_sent(GOTO), go_tos + 2);
    let journal = rig.core.journal(&session);
    assert_eq!(journal.matches("\"kind\":\"flip\"").count(), 1, "{journal}");
    // Not tracking off, and not asked again.
    assert_eq!(rig.mount_sent(TRACK), 0);
    assert_eq!(rig.mount_sent(ABORT), 0);
}

impl Rig {
    /// The first light centered on the west side, the target `seconds` past
    /// the meridian, and the core killed and started again with the session
    /// resumed. The mount keeps tracking where it was. Returns the session.
    fn restarted_past_the_meridian(self, seconds: f64) -> (Self, String) {
        let session = self.open(json!([lights(2)]));
        self.to_calibration();
        // Centered: the next question is the calibration's.
        self.prompt("recalibration");
        let state = self.core.state();
        let ra = state["mount"]["readings"]["position"]["value"]["ra_hours"]
            .as_f64()
            .unwrap();
        self.set_sidereal_time((ra + seconds / 3600.0).rem_euclid(24.0));
        let rig = self.restart();
        rig.core.done("resume", json!({"session": session}));
        rig.confirm("cutoff_limit");
        // Opened only: what the resumed work asks comes after Resume.
        rig.core.done("resume", json!({}));
        (rig, session)
    }

    /// Answers the questions that come before the sequence runs again.
    fn after_the_restart(&self) {
        for kind in ["mount_state", "guider_connect", "guiding", "dither_scale"] {
            self.confirm(kind);
        }
    }
}

/// Issue #334, ADR 0054: after a restart on the first side past the meridian
/// the journal's record of the centered target is taken once the operator has
/// confirmed the mount, and the flip is offered as before.
#[test]
fn the_flip_is_offered_after_a_restart_once_the_mount_is_confirmed() {
    let rig = Rig::start();
    let (rig, session) = rig.restarted_past_the_meridian(600.0);
    // Before the confirmation of the mount nothing is offered.
    assert!(rig.core.state()["prompt"]["kind"] != "flip");
    let journal = rig.core.journal(&session);
    assert_eq!(
        journal.matches("\"type\":\"target_centered\"").count(),
        1,
        "{journal}"
    );
    let sent = (
        rig.mount_sent(GOTO),
        rig.mount_sent(TRACK),
        rig.mount_sent(ABORT),
    );
    rig.after_the_restart();
    rig.confirm("uncover");
    let prompt = rig.prompt("flip");
    assert!(prompt["text"].as_str().unwrap().contains("east side"));
    let state = rig.core.state();
    assert_eq!(state["pause"]["kind"], "flip_needed", "{state:#}");
    // Asking sent nothing to the mount.
    assert_eq!(
        (
            rig.mount_sent(GOTO),
            rig.mount_sent(TRACK),
            rig.mount_sent(ABORT)
        ),
        sent
    );
    // Confirmed, it goes to the mount once.
    rig.confirm("flip");
    rig.core
        .until("the flip's go-to", |_| rig.mount_sent(GOTO) > sent.0);
    let journal = rig.core.journal(&session);
    assert_eq!(journal.matches("\"kind\":\"flip\"").count(), 1, "{journal}");
}

/// A mount that becomes unknown after the record was taken withdraws the
/// offer, and nothing is sent (rule 5: the unknown state is refused).
#[test]
fn an_offer_made_from_the_journals_record_lapses_when_the_mount_becomes_unknown() {
    let rig = Rig::start();
    let (rig, _) = rig.restarted_past_the_meridian(600.0);
    rig.after_the_restart();
    rig.confirm("uncover");
    rig.prompt("flip");
    let sent = (
        rig.mount_sent(GOTO),
        rig.mount_sent(TRACK),
        rig.mount_sent(ABORT),
    );
    rig.core.server.drop_connections();
    rig.core.until("the offer withdrawn", |state| {
        state["prompt"]["kind"] != "flip"
    });
    let said = rig.core.state()["messages"].to_string();
    assert!(said.contains("the offer of the flip lapsed"), "{said}");
    assert_eq!(
        (
            rig.mount_sent(GOTO),
            rig.mount_sent(TRACK),
            rig.mount_sent(ABORT)
        ),
        sent
    );
}

/// The mount reports a position that is not where the journal recorded the
/// target centered: the record is not taken, the flip is not offered and the
/// interface says why (ADR 0054).
#[test]
fn the_mount_state_prompt_says_the_mount_as_an_operator_reads_it() {
    let rig = Rig::start();
    // A stopped mount's right ascension follows the sidereal time; a tracking
    // one holds the position it is given.
    rig.connect_mount_elsewhere(true);
    rig.core.server.update(
        MOUNT,
        GOTO,
        PulseState::Ok,
        &[("RA", "11.032532474279535"), ("DEC", "-5.3951")],
    );
    rig.open(json!([darks(1)]));
    let text = rig.prompt("mount_state")["text"].clone();
    assert_eq!(
        text,
        "the mount's state is unknown. Look at the mount: it reports tracking on, park \
         unparked, pier side west, position RA 11h 01m 57s, Dec -05° 23′ 42″ of date. \
         Confirming says it is as reported."
    );
    // The Mount table is given the same words, beside the numbers.
    let position = &rig.core.state()["mount"]["readings"]["position"]["value"];
    assert_eq!(position["text"], "RA 11h 01m 57s, Dec -05° 23′ 42″ of date");
    assert_eq!(position["ra_hours"], 11.032532474279535);
    assert_eq!(position["dec_degrees"], -5.3951);
}

#[test]
fn the_flip_is_not_offered_after_a_restart_for_a_mount_that_is_not_where_it_was_centered() {
    let rig = Rig::start();
    let (rig, session) = rig.restarted_past_the_meridian(600.0);
    let state = rig.core.state();
    let position = &state["mount"]["readings"]["position"]["value"];
    let (ra, dec) = (
        position["ra_hours"].as_f64().unwrap(),
        position["dec_degrees"].as_f64().unwrap(),
    );
    // 0.2 degrees away: past the centering tolerance of 0.05, short of the
    // 0.5 degrees that count as a jump.
    rig.core.server.update(
        MOUNT,
        GOTO,
        PulseState::Ok,
        &[("RA", &ra.to_string()), ("DEC", &(dec + 0.2).to_string())],
    );
    rig.core.until("the moved position", |state| {
        state["mount"]["readings"]["position"]["value"]["dec_degrees"]
            .as_f64()
            .is_some_and(|now| (now - dec - 0.2).abs() < 1e-6)
    });
    let sent = (
        rig.mount_sent(GOTO),
        rig.mount_sent(TRACK),
        rig.mount_sent(ABORT),
    );
    rig.after_the_restart();
    rig.confirm("uncover");
    // The mount is not on the target any more, so a go-to to it is a new
    // target for the operator to approve, not the flip.
    let state = rig.core.until("the pause", |state| {
        state["pause"]["kind"] == "needs_approval"
    });
    assert!(state["prompt"]["kind"] != "flip", "{state:#}");
    let said = state["messages"].to_string();
    assert!(
        said.contains("record of a centered target is not taken")
            && said.contains("from where the journal recorded First centered"),
        "{said}"
    );
    // Nothing was sent to the mount.
    assert_eq!(
        (
            rig.mount_sent(GOTO),
            rig.mount_sent(TRACK),
            rig.mount_sent(ABORT)
        ),
        sent
    );
    let journal = rig.core.journal(&session);
    assert_eq!(journal.matches("\"kind\":\"flip\"").count(), 0, "{journal}");
}

impl Rig {
    /// The mount commands sent so far: go-tos, tracking and aborts.
    fn mount_commands(&self) -> (usize, usize, usize) {
        (
            self.mount_sent(GOTO),
            self.mount_sent(TRACK),
            self.mount_sent(ABORT),
        )
    }

    /// The sidereal time set `seconds` past the target's meridian crossing,
    /// from the position the mount reports.
    fn past_the_meridian_by(&self, seconds: f64) {
        let state = self.core.state();
        let ra = state["mount"]["readings"]["position"]["value"]["ra_hours"]
            .as_f64()
            .unwrap();
        self.set_sidereal_time((ra + seconds / 3600.0).rem_euclid(24.0));
    }

    /// Sets the fake's sidereal time and waits until the core's state shows
    /// it: the core reads the mount on a poll, so acting at once could be
    /// acting on the time before.
    fn set_sidereal_time(&self, hours: f64) {
        self.core.server.set_sidereal_time(hours);
        self.core
            .until("the new sidereal time in the state", |state| {
                let reading = &state["mount"]["readings"]["sidereal_time"];
                // A reading that is not settled (the mount is not connected,
                // or its state is unknown) is not one the core acts on, and
                // the fake's new value reaches it when it is read again.
                reading["state"] != "settled"
                    || reading["value"]["hours"]
                        .as_f64()
                        .is_some_and(|shown| (shown - hours).abs() < 1e-3)
            });
    }

    /// Waits long enough for the periodic offer to have run several times.
    fn let_the_offer_run(&self) {
        thread::sleep(Duration::from_secs(2));
    }
}

/// Issue #365, ADR 0083: a pause on `not_centered` asks no flip question and
/// shows no reason for it, though the target is past `H_min`: a target that
/// was not centered is not one the sequence may flip from (a failed centering
/// leaves no held or adopted target, so the gate cannot offer), and nothing is
/// sent to the mount. The pause is not among those that offer the flip.
#[test]
fn a_not_centered_pause_asks_no_flip_question_and_shows_no_reason() {
    let rig = Rig::start();
    rig._solver.script(&[Run::new(NO_SOLUTION_INI, 1)]);
    rig.open(json!([lights(2)]));
    rig.to_the_target();
    rig.confirm("target");
    let state = rig.core.until("the pause", |state| {
        state["pause"]["kind"] == "not_centered"
    });
    assert!(state["prompt"]["kind"] != "flip", "{state:#}");
    rig.past_the_meridian_by(600.0);
    let sent = rig.mount_commands();
    rig.let_the_offer_run();
    let state = rig.core.state();
    assert_eq!(state["pause"]["kind"], "not_centered", "{state:#}");
    assert!(state["prompt"].is_null(), "{state:#}");
    let said = state["messages"].to_string();
    assert!(!said.contains("the flip is not offered"), "{said}");
    assert_eq!(rig.mount_commands(), sent);
}

/// Issue #365, ADR 0083: on a lost guider the mount's question is asked, and
/// no flip question is open beside it; nothing goes to the mount before the
/// operator has answered.
#[test]
fn a_guider_lost_pause_asks_the_mount_question_first_and_sends_the_mount_nothing() {
    let mut rig = Rig::start();
    rig.open(json!([lights(2)]));
    rig.to_calibration();
    rig.prompt("recalibration");
    rig.core.server.hang_exposure_after(0);
    let before = exposures(&rig.core.server);
    rig.confirm("recalibration");
    rig.core
        .until("the light", |_| exposures(&rig.core.server) > before);
    rig.exposing();
    // The target is past H_min while the light is taken.
    rig.past_the_meridian_by(600.0);
    let sent = rig.mount_commands();
    rig.lose_phd2_and_have_it_back();
    rig.exposing();
    rig.core.server.finish_exposure(CAMERA);
    rig.prompt("guider_connect");
    let state = rig.core.state();
    assert_eq!(state["pause"]["kind"], "guider_lost", "{state:#}");
    rig.let_the_offer_run();
    assert_eq!(rig.core.state()["prompt"]["kind"], "guider_connect");
    assert_eq!(rig.mount_commands(), sent);
    // The next question of the mount follows; the flip is not asked before.
    rig.confirm("guider_connect");
    rig.prompt("guider_recovery");
    assert_eq!(rig.mount_commands(), sent);
}

/// Issue #365, ADR 0083: on `recalibration_offered` the recalibration
/// question is always open, and answering it runs the sequence on, so the
/// pause never offers the flip itself. Once it is answered the sequence stops
/// at `no_room`, which offers the flip as before; nothing is sent to the
/// mount until the operator answers that.
#[test]
fn a_recalibration_offered_pause_keeps_its_question_first_and_the_flip_follows_it() {
    // A margin of 30 s makes the sequence stop 30 s before the window.
    let rig = Rig::configured(&[], |text| {
        text.replace(
            "exposure_margin_seconds = 0.5",
            "exposure_margin_seconds = 30",
        )
    });
    rig.open(json!([lights(2)]));
    rig.to_calibration();
    rig.prompt("recalibration");
    assert_eq!(
        rig.core.state()["pause"]["kind"],
        "recalibration_offered",
        "{:#}",
        rig.core.state()
    );
    rig.past_the_meridian_by(840.0 - 25.0);
    let sent = rig.mount_commands();
    rig.let_the_offer_run();
    let state = rig.core.state();
    assert_eq!(state["prompt"]["kind"], "recalibration", "{state:#}");
    assert_eq!(rig.mount_commands(), sent);
    rig.confirm("recalibration");
    let flip = rig.prompt("flip");
    assert!(flip["text"].as_str().unwrap().contains("east side"));
    // Nothing went to the mount for the question.
    assert_eq!(rig.mount_sent(GOTO), sent.0);
    assert_eq!(rig.mount_sent(ABORT), sent.2);
    // Answered, it goes to the mount.
    rig.confirm("flip");
    rig.core
        .until("the flip's go-to", |_| rig.mount_sent(GOTO) > sent.0);
}

/// Issue #564: a Stop that comes before the calibrating `guide` drops the
/// recalibration the operator confirmed. Resumed, the sequence offers it again
/// and calibrates only on a new answer.
#[test]
fn a_stop_drops_a_confirmed_recalibration_and_it_is_offered_anew() {
    let rig = Rig::start();
    rig.core.server.ok_before_image(Duration::from_millis(500));
    rig.open(json!([lights(2)]));
    rig.to_calibration();
    rig.prompt("recalibration");
    // Holds the client's reads before the calibrating `guide`.
    rig.phd2
        .before_reply("get_settling", &[], Duration::from_secs(3));
    let reads = rig.phd2_sent("get_settling");
    let guides = rig.phd2_sent("guide");
    rig.confirm("recalibration");
    rig.core.until("the client's reads", |_| {
        rig.phd2_sent("get_settling") > reads
    });
    rig.core.stop();
    rig.core.until("the stop", |state| {
        state["status"] == "stopped" && state["stop"]["mount"]["state"] == "done"
    });
    assert_eq!(rig.phd2_sent("guide"), guides);
    // The first resume finds the mount stopped by the Stop; the next one
    // asks for the target again.
    rig.core.done("resume", json!({}));
    rig.core.until("the pause for a stopped mount", |state| {
        state["pause"]["kind"] == "not_tracking"
    });
    rig.core.done("resume", json!({}));
    rig.confirm("target");
    rig.prompt("recalibration");
    assert_eq!(rig.phd2_sent("guide"), guides);
    rig.confirm("recalibration");
    rig.core
        .until("the calibrating guide", |_| rig.phd2_sent("guide") > guides);
}

/// Issue #576: so does a recalibration's confirmation that lapses with PHD2's
/// connection, or with a line from it that cannot be read, before the
/// calibrating `guide`. Once guiding is recovered the sequence offers it again
/// and calibrates only on a new answer.
#[test]
fn a_recalibration_confirmation_lost_with_phd2_is_offered_anew() {
    for unreadable in [false, true] {
        let rig = Rig::start();
        rig.open(json!([lights(1)]));
        rig.to_calibration();
        rig.prompt("recalibration");
        // Holds the client's reads before the calibrating `guide`.
        rig.phd2
            .before_reply("get_settling", &[], Duration::from_secs(3));
        let reads = rig.phd2_sent("get_settling");
        let guides = rig.phd2_sent("guide");
        rig.confirm("recalibration");
        rig.core.until("the client's reads", |_| {
            rig.phd2_sent("get_settling") > reads
        });
        if unreadable {
            rig.phd2.truncate_next_line(12);
            rig.phd2.alert("cut short", "info");
            rig.phd2.alert("after", "info");
        } else {
            rig.phd2.drop_connections();
        }
        rig.core.until("the pause for the lost guider", |state| {
            state["pause"]["kind"] == "guider_lost"
        });
        // Each question on the way back is answered until the offer.
        loop {
            let state = rig.core.until("a question, or a refusal", |state| {
                state["pause"]["kind"] == "refused" || state["prompt"]["kind"].is_string()
            });
            assert_ne!(state["pause"]["kind"], "refused", "{unreadable}: {state:#}");
            assert_eq!(rig.phd2_sent("guide"), guides, "{unreadable}");
            match state["prompt"]["kind"].as_str().unwrap() {
                "recalibration" => break,
                kind @ ("guider_connect" | "guider_recovery" | "dither_scale" | "target") => {
                    rig.confirm(kind);
                }
                kind => panic!("{unreadable}: asked {kind}: {state:#}"),
            }
        }
        rig.confirm("recalibration");
        rig.core
            .until("the calibrating guide", |_| rig.phd2_sent("guide") > guides);
        let sent = rig.phd2.received();
        let guide = sent.iter().rfind(|request| request.method == "guide");
        let calibrates = guide.unwrap().params.get("recalibrate");
        assert_eq!(
            calibrates.and_then(Json::as_bool),
            Some(true),
            "{unreadable}"
        );
    }
}

/// Issue #576: with the mount's connection lost as well, its state is
/// unknown, and recovering PHD2 sends no `guide` of either kind.
#[test]
fn a_lapsed_recalibration_sends_no_guide_to_a_mount_whose_state_is_unknown() {
    let rig = Rig::start();
    rig.open(json!([lights(1)]));
    rig.to_calibration();
    rig.prompt("recalibration");
    rig.phd2
        .before_reply("get_settling", &[], Duration::from_secs(3));
    let reads = rig.phd2_sent("get_settling");
    let guides = rig.phd2_sent("guide");
    rig.confirm("recalibration");
    rig.core.until("the client's reads", |_| {
        rig.phd2_sent("get_settling") > reads
    });
    rig.core.server.drop_connections();
    rig.phd2.drop_connections();
    rig.core.until("a pause and a disconnected mount", |state| {
        state["status"] == "paused"
            && state["mount"]["readings"]["connection"]["why"] == "connection_lost"
    });
    // Resume, and every question about PHD2 that is asked, is answered.
    for _ in 0..10 {
        thread::sleep(Duration::from_millis(200));
        let prompt = rig.core.state()["prompt"].clone();
        let (action, arguments) = match prompt["kind"].as_str() {
            Some("guider_connect" | "guider_recovery" | "dither_scale") => {
                ("confirm", json!({"prompt_id": prompt["id"]}))
            }
            _ => ("resume", json!({})),
        };
        rig.core.send(&rig.core.body(action, arguments));
    }
    assert_eq!(rig.phd2_sent("guide"), guides);
}

/// CRC-32 (IEEE), as a journal line starts with it
/// (docs/06-session-journal.md, "Form").
fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0, |crc, &byte| {
        (0..8).fold(crc ^ u32::from(byte), |crc, _| {
            (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg())
        })
    })
}

impl Rig {
    /// Slews the mount by another client, and waits for the core to read it.
    fn slewed_elsewhere(&self, ra: f64, dec: f64, side: &str) {
        let address = self.core.server.address();
        rig::runtime(async {
            let (client, mut claims) = Client::new(address);
            client.connect(LONG).await.unwrap();
            let handle = claims.take(MOUNT).unwrap();
            let deadline = Instant::now() + LONG;
            let track = Command::Switch(vec![("TRACK".to_string(), true)]);
            while handle
                .send("ON_COORD_SET", track.clone(), Duration::from_secs(1))
                .await
                != Outcome::Done
            {
                assert!(Instant::now() < deadline);
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let to = Command::Number(vec![("RA".to_string(), ra), ("DEC".to_string(), dec)]);
            let outcome = handle.send(GOTO, to, LONG).await;
            assert_eq!(outcome, Outcome::Done);
        });
        self.core.until("the mount elsewhere", |state| {
            let readings = &state["mount"]["readings"];
            readings["pier_side"]["value"] == side
                && readings["position"]["value"]["ra_hours"]
                    .as_f64()
                    .is_some_and(|now| (now - ra).abs() < 0.01)
        });
    }

    /// A light of a target past the meridian, taken on the east side; the core
    /// is then killed in the pause for the cover. `edit` changes each record
    /// of the journal before the session is resumed, the mount is slewed to
    /// the west side, and the sequence goes on to the target's second light.
    /// Returns the state in the pause before that light.
    fn east_imaged_then_resumed_from_the_west(edit: impl Fn(&str) -> String) -> (Self, Value) {
        let rig = Self::start();
        rig.set_sidereal_time(6.5);
        let session = rig.open(json!([lights(1), darks(1), lights(1)]));
        rig.to_calibration();
        rig.confirm("recalibration");
        rig.prompt("cover");
        assert_eq!(saved(&rig.core.state()), 1);
        let rig = rig.restart();
        let path = rig.core.home.path().join("data").join(&session);
        let path = path.join("journal.jsonl");
        let journal: String = fs::read_to_string(&path)
            .unwrap()
            .lines()
            .map(|line| {
                let record = edit(line.split_at(9).1);
                format!("{:08x} {record}\n", crc32(record.as_bytes()))
            })
            .collect();
        fs::write(&path, journal).unwrap();
        rig.slewed_elsewhere(8.0, 20.0, "west");
        rig.core.done("resume", json!({"session": session}));
        rig.confirm("cutoff_limit");
        // Opened only: what the resumed work asks comes after Resume.
        rig.core.done("resume", json!({}));
        // Nothing goes to the mount before it is confirmed.
        let sent = rig.mount_sent(GOTO);
        rig.prompt("mount_state");
        assert_eq!(rig.mount_sent(GOTO), sent);
        rig.after_the_restart();
        // The dark's image, in place of the light's.
        rig.core.server.set_image(dark_of(delivery()));
        rig.confirm("cover");
        rig.confirm("uncover");
        let state = rig.core.until("the pause before the light", |state| {
            ["needs_approval", "flip_needed"]
                .iter()
                .any(|kind| state["pause"]["kind"] == *kind)
        });
        assert_eq!(rig.mount_sent(GOTO), sent, "{state:#}");
        (rig, state)
    }
}

/// Issue #259, ADR 0057: the journal records the side each light was taken on,
/// and a target imaged on the east side is not refused as a flip after a
/// restart: the go-to to it is the operator's to approve.
#[test]
fn a_target_imaged_on_the_east_side_is_not_refused_as_a_flip_after_a_restart() {
    let (rig, state) = Rig::east_imaged_then_resumed_from_the_west(str::to_owned);
    assert_eq!(state["pause"]["kind"], "needs_approval", "{state:#}");
    // The light has a side, and the dark none.
    let journal = rig.core.journal(state["session"].as_str().unwrap());
    let sides: Vec<_> = journal
        .lines()
        .filter(|line| line.contains("\"kind\":\"exposure\""))
        .map(|line| line.contains("\"pier_side\":\"east\""))
        .collect();
    assert_eq!(sides, [true, false], "{journal}");
    let text = rig.prompt("target")["text"].to_string();
    assert!(text.contains("expected on the east side"), "{text}");
    let sent = rig.mount_sent(GOTO);
    rig.confirm("target");
    rig.core.until("the go-to", |_| rig.mount_sent(GOTO) > sent);
}

/// A journal written before the side was recorded: the target counts as imaged
/// on the west side, as before, and nothing is sent to the mount.
#[test]
fn a_target_with_no_recorded_side_is_still_taken_as_imaged_on_the_west_side() {
    let (_rig, state) = Rig::east_imaged_then_resumed_from_the_west(|record| {
        if record.contains(",\"pier_side\":\"east\"") {
            record
                .replace(",\"pier_side\":\"east\"", "")
                .replace("\"v\":10,", "\"v\":1,")
        } else {
            record.to_owned()
        }
    });
    assert_eq!(state["pause"]["kind"], "flip_needed", "{state:#}");
    assert!(state["prompt"]["kind"] != "target", "{state:#}");
}

/// ADR 0048 across sessions (issue #316): a cutoff that ran for a kept claim
/// is known to the next session, and the operator's confirmation of the
/// stopped mount stands it down. The refusal for a mount confirmed tracking is
/// pinned at the gate, in `an_inherited_cutoff_holds_when_the_mount_is_confirmed_tracking`:
/// the kept claim's own cutoff turns tracking off again until then.
#[test]
fn a_cutoff_of_a_kept_claim_is_known_to_the_next_session_and_stood_down_by_its_confirmation() {
    let (rig, session) = Rig::tracking_darks();
    rig.confirm_mount();
    rig.lose_the_session(&session);
    rig.past_the_limit();
    rig.core.until("a mount that does not track", |state| {
        state["mount"]["readings"]["tracking"]["value"] == "off"
    });
    rig.set_sidereal_time(LST);

    rig.open(json!([lights(1)]));
    rig.prompt("mount_state");
    let shown = rig.core.state();
    assert!(shown["mount"]["cutoff"].is_string(), "{shown:#}");
    rig.confirm("mount_state");
    rig.core.until("no report of a cutoff", |state| {
        state["mount"]["cutoff"].is_null()
    });
    rig.confirm("guider_connect");
    rig.confirm("guiding");
    rig.confirm("dither_scale");
    rig.confirm("target");
    rig.core.until("the go-to", |_| rig.mount_sent(GOTO) > 0);
}

/// Stop beside a new session lets the kept claim go, and the cutoff it
/// finished is still known when that session's mount is confirmed (ADR 0052).
#[test]
fn a_stop_before_the_new_sessions_confirmation_keeps_the_finished_cutoff() {
    let (rig, session) = Rig::tracking_darks();
    rig.confirm_mount();
    rig.lose_the_session(&session);
    rig.past_the_limit();
    rig.core.until("a mount that does not track", |state| {
        state["mount"]["readings"]["tracking"]["value"] == "off"
    });
    rig.core.until("the cutoff finished", |state| {
        state["mount"]["cutoff"]
            .as_str()
            .is_some_and(|text| text.contains("tracking was confirmed off"))
    });
    rig.set_sidereal_time(LST);

    let second = rig.open(json!([lights(1)]));
    rig.prompt("mount_state");
    rig.core.stop();
    let state = rig.core.until("the stop", |state| {
        state["stop"]["mount"]["state"] == "done"
    });
    // Issue #539: the report stays in view until the new mount is confirmed.
    says_cut_off(&state);
    // Another client turns tracking on, and the operator confirms it.
    rig.connect_mount_elsewhere(true);
    rig.core.until("a tracking mount", |state| {
        state["mount"]["readings"]["tracking"]["value"] == "on"
    });
    rig.core.done("resume", json!({"session": second}));
    rig.confirm("cutoff_limit");
    // Opened only: what the resumed work asks comes after Resume.
    rig.core.done("resume", json!({}));
    rig.confirm("mount_state");
    // The mount tracks past the limit it was cut off at, so the confirmation
    // does not stand the cutoff down (ADR 0048). The state shows, in turn, the
    // report handed over (it says a command "could not be recorded", for the
    // kept claim's journal had gone), then the new claim's cutoff as it
    // begins ("not confirmed off yet"), then that cutoff finished. Which of
    // the first two a read catches depends on when the cutoff's next tick
    // comes, so the test waits for where they end: tracking off again, the
    // cutoff finished and recorded. Nothing was sent to go to a target in
    // between, as the cutoff holds that back from the first.
    let state = rig.core.until("the cutoff finished again", |state| {
        state["mount"]["cutoff"].as_str().is_some_and(|text| {
            text.contains("tracking was confirmed off") && !text.contains("could not be recorded")
        })
    });
    let text = state["mount"]["cutoff"].as_str().unwrap();
    assert!(!text.contains("not confirmed off yet"), "{text}");
    assert_eq!(state["mount"]["readings"]["tracking"]["value"], "off");
    assert_eq!(rig.mount_sent(GOTO), 0);
}

fn says_cut_off(state: &Value) {
    let text = state["mount"]["cutoff"]
        .as_str()
        .unwrap_or_else(|| panic!("no report of the cutoff: {state:#}"));
    assert!(text.contains("tracking was confirmed off"), "{text}");
}

impl Rig {
    /// A claim kept after its session, whose cutoff has stopped the mount.
    fn kept_and_cut_off() -> Self {
        let (rig, session) = Self::tracking_darks();
        rig.confirm_mount();
        rig.lose_the_session(&session);
        rig.past_the_limit();
        rig.core.until("the cutoff finished", |state| {
            state["mount"]["cutoff"]
                .as_str()
                .is_some_and(|text| text.contains("tracking was confirmed off"))
        });
        rig.set_sidereal_time(LST);
        rig
    }

    /// Stops and gives the state once the mount's abort has ended.
    fn stopped(&self) -> Value {
        self.core.stop();
        self.core.until("the stop", |state| {
            state["stop"]["mount"]["state"] == "done"
        })
    }
}

/// Issue #539: Stop lets the kept claim go beside a new session's unconfirmed
/// one. Its finished cutoff stays said when that session is gone too.
#[test]
fn a_finished_cutoff_let_go_by_stop_stays_said_once_the_new_session_is_gone() {
    let rig = Rig::kept_and_cut_off();
    let second = rig.open(json!([darks(1)]));
    rig.prompt("mount_state");
    says_cut_off(&rig.stopped());
    rig.lose_the_session(&second);

    let state = rig.core.state();
    says_cut_off(&state);
    assert_eq!(state["mount"]["cutoff_running"], false, "{state:#}");
}

/// Issue #539: the same beside a claim of the `mount` command, which Stop lets
/// go too. Confirming the stopped mount then ends the report (ADR 0048).
#[test]
fn a_finished_cutoff_let_go_beside_an_unconfirmed_mount_command_stays_said() {
    let rig = Rig::kept_and_cut_off();
    rig.claim_with_no_session();
    rig.prompt("mount_state");
    let sent = commanded(&rig.core.server, MOUNT);
    let state = rig.stopped();
    says_cut_off(&state);
    assert_eq!(state["mount"]["cutoff_running"], false, "{state:#}");
    // The Stop's aborts and nothing else.
    let since = commanded(&rig.core.server, MOUNT).split_off(sent.len());
    assert!(
        since.iter().all(|name| name == "TELESCOPE_ABORT_MOTION"),
        "{since:?}"
    );

    rig.claim_with_no_session();
    rig.confirm("mount_state");
    let state = rig.core.until("no report of a cutoff", |state| {
        state["mount"]["cutoff_running"] == true && state["mount"]["cutoff"].is_null()
    });
    assert!(state["mount"]["cutoff_in_force"].is_null(), "{state:#}");
}

impl Rig {
    /// A kept claim whose cutoff has stopped PHD2 and sent tracking off, which
    /// the driver has not acted on, beside a new session's unconfirmed claim:
    /// the rig and the new session.
    fn awaiting_tracking_off() -> (Self, String) {
        let rig = Self::configured(&[], |text| {
            let tracking = "tracking_seconds = 1\n";
            assert!(text.contains(tracking));
            text.replace(tracking, "tracking_seconds = 60\n")
        });
        let (rig, session) = Self::darks_on(rig);
        rig.confirm_mount();
        rig.lose_the_session(&session);
        let tracking = rig.mount_sent(TRACK);
        rig.core.server.ignore_next(MOUNT, TRACK);
        rig.past_the_limit();
        rig.core
            .until("tracking off", |_| rig.mount_sent(TRACK) > tracking);
        let second = rig.open(json!([darks(1)]));
        rig.prompt("mount_state");
        (rig, second)
    }
}

/// Issue #546: Stop beside a new claim keeps the claim whose cutoff is under
/// way, which sees it to its end and sends the mount nothing more (ADR 0092).
#[test]
fn a_stop_keeps_a_cutoff_under_way_until_its_tracking_off_is_seen() {
    let (rig, second) = Rig::awaiting_tracking_off();
    let sent = commanded(&rig.core.server, MOUNT);
    let stops = rig.phd2_sent("stop_capture");
    rig.core.stop();
    let state = rig.core.until("the cutoff seen to its end", |state| {
        state["stop"]["mount"]["state"] == "done"
            && state["stop"]["guider"]["state"] == "done"
            && state["mount"]["cutoff"]
                .as_str()
                .is_some_and(|text| text.contains("tracking was confirmed off"))
    });
    // The Stop's abort and stop_capture, and nothing else.
    assert_eq!(commanded(&rig.core.server, MOUNT)[sent.len()..], [ABORT]);
    assert_eq!(rig.phd2_sent("stop_capture"), stops + 1);
    // The journal gains nothing: the Stop's two steps and none of the cutoff.
    let kinds: Vec<Value> = rig
        .core
        .records(&second, "step_intent")
        .iter()
        .map(|step| step["command"]["kind"].clone())
        .collect();
    assert_eq!(kinds, ["stop", "guide_stop"]);
    assert_eq!(state["mount"]["cutoff_running"], true, "{state:#}");

    // The mount is confirmed stopped, which stands the cutoff down.
    rig.core.done("resume", json!({}));
    rig.confirm("mount_state");
    rig.prompt("cover");
    let state = rig.core.state();
    assert_eq!(state["mount"]["cutoff"], Value::Null, "{state:#}");
    assert_eq!(state["mount"]["cutoff_in_force"], Value::Null, "{state:#}");
}

const NOT_CONFIRMED: &str = "tracking was not confirmed off, so check the mount";

impl Rig {
    /// A kept claim whose cutoff waits for PHD2, tracking off not yet sent,
    /// beside a new session's unconfirmed claim.
    fn awaiting_phd2(change: impl Fn(&str) -> String) -> Self {
        let (rig, session) = Self::darks_on(Self::configured(&[], change));
        rig.confirm_mount();
        rig.lose_the_session(&session);
        rig.phd2.ignore_stop_capture();
        rig.past_the_limit();
        rig.core.until("the cutoff under way", |state| {
            state["mount"]["cutoff"]
                .as_str()
                .is_some_and(|text| text.contains("not confirmed off yet"))
        });
        rig.open(json!([darks(1)]));
        rig.prompt("mount_state");
        rig
    }

    /// The new session's claim asks again, and its mount is confirmed.
    fn resume_and_confirm(&self) {
        self.core.done("resume", json!({}));
        self.confirm("mount_state");
        self.prompt("cover");
    }
}

/// Issue #546: the abort stops tracking while the kept claim's cutoff still
/// waits for PHD2. The claim knows of the Stop, so it takes the stopped mount
/// for the expected end, and confirms the cutoff with no tracking off sent.
#[test]
fn a_cutoff_waiting_for_phd2_is_confirmed_by_what_the_stop_did() {
    let rig = Rig::awaiting_phd2(|text| {
        let stop = "stop_seconds = 60\n";
        assert!(text.contains(stop));
        text.replace(stop, "stop_seconds = 3\n")
    });
    let sent = commanded(&rig.core.server, MOUNT);
    rig.core.stop();
    let state = rig.core.until("the cutoff seen to its end", |state| {
        state["mount"]["cutoff"]
            .as_str()
            .is_some_and(|text| text.contains("tracking was confirmed off"))
    });
    let cutoff = state["mount"]["cutoff"].as_str().unwrap();
    assert!(cutoff.contains("PHD2 did not confirm"), "{state:#}");
    let since = commanded(&rig.core.server, MOUNT).split_off(sent.len());
    assert!(since.iter().all(|name| name == ABORT), "{since:?}");
}

/// Issue #546: the abort leaves the mount tracking, so the kept claim's mount
/// is unknown after the abort's deadline. It is sent no tracking off, also past
/// the limit, the report goes on saying that the end is not seen, and the next
/// claim takes the cutoff over as not confirmed.
#[test]
fn a_cutoff_whose_stop_leaves_the_mount_tracking_is_sent_nothing_and_stays_said() {
    let rig = Rig::awaiting_phd2(|text| {
        let abort = "abort_seconds = 10\n";
        assert!(text.contains(abort));
        text.replace(abort, "abort_seconds = 2\n")
    });
    let sent = commanded(&rig.core.server, MOUNT);
    // The Stop's abort, and the one sent again when that gets no answer.
    rig.core.server.ignore_next(MOUNT, ABORT);
    rig.core.server.ignore_next(MOUNT, ABORT);
    rig.core.stop();
    rig.core.until("the stop", |state| {
        state["stop"]["mount"]["state"].is_string()
    });
    // Past `h_max_seconds`, where the cutoff stops waiting for PHD2.
    rig.past_h_max();
    let state = rig.core.until("the alert of an unknown mount", |state| {
        state["cutoff_alerts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|one| {
                let text = one["text"].as_str().unwrap();
                text.contains("tracking cutoff is due") && text.contains("unknown")
            })
    });
    thread::sleep(Duration::from_secs(1));
    let since = commanded(&rig.core.server, MOUNT).split_off(sent.len());
    assert!(since.iter().all(|name| name == ABORT), "{since:?}");
    // Nothing more is awaited of an unknown mount (issue #554).
    let cutoff = state["mount"]["cutoff"].as_str().unwrap();
    assert!(cutoff.contains(NOT_CONFIRMED), "{state:#}");

    // The mount still tracks: the new claim refuses what the cutoff refused.
    // Its own cutoff is not due, so that only the earlier one counts.
    rig.set_sidereal_time(LST);
    rig.resume_and_confirm();
    let state = rig.core.until("the earlier cutoff said", |state| {
        state["mount"]["cutoff_in_force"].is_string()
    });
    let cutoff = state["mount"]["cutoff"].as_str().unwrap();
    assert!(
        cutoff.contains("tracking was not confirmed off"),
        "{state:#}"
    );
}

/// Issues #546 and #547: a cutoff the Stop cut into is taken over as not
/// confirmed, and the new claim's question says so, in a session and with none.
#[test]
fn a_new_claims_question_names_a_cutoff_that_a_stop_cut_into() {
    for with_session in [true, false] {
        let rig = Rig::awaiting_phd2(|text| {
            let abort = "abort_seconds = 10\n";
            assert!(text.contains(abort));
            text.replace(abort, "abort_seconds = 2\n")
        });
        // The mount goes on tracking, so the cutoff's end is not seen.
        rig.core.server.ignore_next(MOUNT, ABORT);
        rig.core.server.ignore_next(MOUNT, ABORT);
        rig.core.stop();
        rig.core.until("the stop", |state| {
            state["stop"]["mount"]["state"].is_string()
        });
        rig.set_sidereal_time(LST);
        if with_session {
            rig.core.done("resume", json!({}));
        } else {
            let other = rig.core.state()["session"].as_str().unwrap().to_owned();
            rig.lose_the_session(&other);
            rig.claim_with_no_session();
        }
        let text = rig.prompt("mount_state")["text"].clone();
        let text = text.as_str().unwrap();
        assert!(
            text.contains(TAKES_OVER) && text.contains("tracking was not confirmed off"),
            "{with_session}: {text}"
        );
        let sent = commanded(&rig.core.server, MOUNT);
        rig.confirm("mount_state");
        rig.core.until("the earlier cutoff said", |state| {
            state["mount"]["cutoff_in_force"].is_string()
        });
        assert_eq!(commanded(&rig.core.server, MOUNT), sent, "{with_session}");
    }
}

/// Issue #546: the same claim is kept beside a claim of the `mount` command,
/// which the Stop withdraws.
#[test]
fn a_stop_beside_an_unconfirmed_mount_command_keeps_a_cutoff_under_way() {
    let rig = Rig::kept_and_awaiting_phd2();
    rig.claim_with_no_session();
    rig.prompt("mount_state");
    let sent = commanded(&rig.core.server, MOUNT);
    rig.core.stop();
    // PHD2 does not answer the cutoff's stop, so tracking is stopped by the
    // Stop alone, and the cutoff is not yet at its end.
    let state = rig.core.until("tracking off", |state| {
        state["mount"]["readings"]["tracking"]["value"] == "off"
    });
    let cutoff = state["mount"]["cutoff"].as_str().unwrap_or_default();
    assert!(cutoff.contains("not confirmed off yet"), "{state:#}");
    assert_eq!(state["mount"]["cutoff_running"], true, "{state:#}");
    let since = commanded(&rig.core.server, MOUNT).split_off(sent.len());
    assert!(since.iter().all(|name| name == ABORT), "{since:?}");
}

impl Rig {
    /// A kept claim whose cutoff waits for PHD2, with no session.
    fn kept_and_awaiting_phd2() -> Self {
        let (rig, session) = Self::tracking_darks();
        rig.confirm_mount();
        rig.lose_the_session(&session);
        rig.phd2.ignore_stop_capture();
        rig.past_the_limit();
        rig.core.until("the cutoff under way", |state| {
            state["mount"]["cutoff"]
                .as_str()
                .is_some_and(|text| text.contains("not confirmed off yet"))
        });
        rig
    }
}

/// Issue #450: while a session is being resolved a kept claim is offered
/// nothing, so its note does not say to wait for an offer. It names the way
/// there is, which stands the cutoff down.
#[test]
fn the_note_of_a_kept_claim_names_no_offer_while_a_session_is_being_resolved() {
    let (rig, second) = Rig::with_an_earlier_cutoff(json!([darks(1)]));
    rig.lose_the_session(&second);
    let data = rig.core.home.path().join("data");
    let stray = data.join(&second).join("stray.fits");
    std::fs::write(&stray, b"not a frame").unwrap();
    rig.core.done("resume", json!({"session": second}));
    let said = rig.confirm("cutoff_limit");
    assert_eq!(said["outcome"], "needs_resolution", "{said}");

    // The mount is stopped, and there is still no offer.
    rig.is_offered_nothing();
    let state = rig.core.state();
    let note = state["mount"]["cutoff_in_force"]
        .as_str()
        .unwrap_or_else(|| panic!("no note: {state:#}"));
    assert!(
        note.contains("has not been stood down")
            && note.contains("go-to and tracking on are refused")
            && note.contains("resume the session")
            && note.contains("confirm its mount"),
        "{note}"
    );
    assert!(
        !note.contains("mount command") && !note.contains("flip"),
        "{note}"
    );

    // What the note says to do.
    std::fs::remove_file(stray).unwrap();
    let sent = commanded(&rig.core.server, MOUNT);
    rig.core.done("resume", json!({"session": second}));
    rig.confirm("cutoff_limit");
    // Opened only: what the resumed work asks comes after Resume.
    rig.core.done("resume", json!({}));
    rig.confirm("mount_state");
    let state = rig.core.until("no report of a cutoff", |state| {
        state["mount"]["cutoff"].is_null()
    });
    assert!(state["mount"]["cutoff_in_force"].is_null(), "{state:#}");
    assert_eq!(commanded(&rig.core.server, MOUNT), sent);
}

/// The state says from the confirmation on that a cutoff of an earlier claim is
/// in force, why, and how it is stood down, also after the new claim's cutoff
/// has acted on the mount (issues #348, #360). The order is forced: the cutoff
/// acts again, and only then is the state read. Before it acts the note is up
/// too, which the gate's tests pin
/// (`an_inherited_cutoff_is_still_marked_after_it_has_acted_again`), as are the
/// refusals.
#[test]
fn an_earlier_cutoff_is_still_said_after_it_has_acted_again_and_until_it_is_stood_down() {
    let (rig, session) = Rig::tracking_darks();
    rig.confirm_mount();
    rig.lose_the_session(&session);
    rig.past_the_limit();
    rig.core.until("the cutoff finished", |state| {
        state["mount"]["cutoff"]
            .as_str()
            .is_some_and(|text| text.contains("tracking was confirmed off"))
    });
    rig.set_sidereal_time(LST);
    let second = rig.open(json!([lights(1)]));
    rig.prompt("mount_state");
    // Not before the confirmation.
    assert!(rig.core.state()["mount"]["cutoff_in_force"].is_null());
    rig.core.stop();
    rig.core.until("the stop", |state| {
        state["stop"]["mount"]["state"] == "done"
    });
    rig.connect_mount_elsewhere(true);
    rig.core.until("a tracking mount", |state| {
        state["mount"]["readings"]["tracking"]["value"] == "on"
    });
    rig.core.done("resume", json!({"session": second}));
    rig.confirm("cutoff_limit");
    // Opened only: what the resumed work asks comes after Resume.
    rig.core.done("resume", json!({}));
    let turned_off = rig.mount_sent(TRACK);
    rig.confirm("mount_state");
    // The mount tracks past the limit, so the cutoff acts again: tracking off
    // is sent, and the cutoff is seen to its end.
    let state = rig.core.until("the cutoff finished again", |state| {
        rig.mount_sent(TRACK) > turned_off
            && state["mount"]["readings"]["tracking"]["value"] == "off"
            && state["mount"]["cutoff"].as_str().is_some_and(|text| {
                text.contains("tracking was confirmed off")
                    && !text.contains("could not be recorded")
            })
    });
    let text = state["mount"]["cutoff_in_force"]
        .as_str()
        .unwrap_or_else(|| panic!("no note: {state:#}"));
    assert!(
        text.contains("has not been stood down")
            && text.contains("go-to and tracking on are refused")
            && text.contains("confirm the stopped mount")
            && text.contains("flip"),
        "{text}"
    );
    // The stopped mount is asked about before the sequence goes on, and the
    // confirmation stands the cutoff down: the note goes with it.
    rig.confirm("guider_connect");
    rig.prompt("cutoff_stand_down");
    assert!(rig.core.state()["mount"]["cutoff_in_force"].is_string());
    rig.confirm("cutoff_stand_down");
    let state = rig.core.until("no report of a cutoff", |state| {
        state["mount"]["cutoff"].is_null()
    });
    assert!(state["mount"]["cutoff_in_force"].is_null(), "{state:#}");
    assert_eq!(rig.mount_sent(GOTO), 0);
}

impl Rig {
    /// A session of `blocks` after the cutoff of an earlier claim has run,
    /// with the mount confirmed while it tracks past the limit: the cutoff is
    /// taken over and acts again, and the earlier one stays in force.
    fn with_an_earlier_cutoff(blocks: Value) -> (Self, String) {
        let (rig, session) = Self::tracking_darks();
        rig.confirm_mount();
        rig.lose_the_session(&session);
        rig.past_the_limit();
        rig.core.until("the cutoff finished", |state| {
            state["mount"]["cutoff"]
                .as_str()
                .is_some_and(|text| text.contains("tracking was confirmed off"))
        });
        rig.set_sidereal_time(LST);
        rig.core.server.set_image(dark_of(image_of_800_ms()));
        let second = rig.open(blocks);
        rig.prompt("mount_state");
        rig.core.stop();
        rig.core.until("the stop", |state| {
            state["stop"]["mount"]["state"] == "done"
        });
        rig.connect_mount_elsewhere(true);
        rig.core.until("a tracking mount", |state| {
            state["mount"]["readings"]["tracking"]["value"] == "on"
        });
        rig.core.done("resume", json!({"session": second}));
        rig.confirm("cutoff_limit");
        // Opened only: what the resumed work asks comes after Resume.
        rig.core.done("resume", json!({}));
        let turned_off = rig.mount_sent(TRACK);
        rig.confirm("mount_state");
        rig.core.until("the cutoff finished again", |state| {
            rig.mount_sent(TRACK) > turned_off
                && state["mount"]["readings"]["tracking"]["value"] == "off"
                && state["mount"]["cutoff"].as_str().is_some_and(|text| {
                    text.contains("tracking was confirmed off")
                        && !text.contains("could not be recorded")
                })
        });
        assert!(rig.core.state()["mount"]["cutoff_in_force"].is_string());
        (rig, second)
    }
}

/// A dark as long as the image the fake delivers.
fn long_dark() -> Value {
    let mut dark = darks(1);
    dark["seconds"] = json!(0.8);
    dark
}

/// Issue #367: a plan of darks alone offers the stand-down once its frames are
/// saved. The darks do not wait for it, and answering it sends nothing and
/// runs nothing.
#[test]
fn a_finished_sequence_of_darks_alone_offers_to_stand_the_cutoff_down() {
    let (rig, session) = Rig::with_an_earlier_cutoff(json!([long_dark()]));
    // The darks are not held for the stand-down: their cover is asked first.
    rig.confirm("cover");
    let state = rig.core.until_status("finished");
    assert_eq!(frame_states(&state), ["saved"]);
    let text = rig.prompt("cutoff_stand_down")["text"].clone();
    let text = text.as_str().unwrap();
    assert!(text.contains("tracking was confirmed off"), "{text}");
    let sent = (rig.mount_sent(GOTO), rig.mount_sent(TRACK));

    rig.core.lose_the_temperature();
    rig.confirm("cutoff_stand_down");
    rig.assert_answered(&session, &["cutoff_stand_down"]);
    let state = rig.core.until("no report of a cutoff", |state| {
        state["mount"]["cutoff"].is_null()
    });
    assert!(state["mount"]["cutoff_in_force"].is_null(), "{state:#}");
    assert_eq!(state["status"], "finished", "{state:#}");
    thread::sleep(Duration::from_millis(500));
    assert_eq!(rig.core.state()["prompt"], Value::Null);
    assert_eq!((rig.mount_sent(GOTO), rig.mount_sent(TRACK)), sent);
}

/// The mount starts to track without being told, so its state is unknown: the
/// offer is withdrawn, its answer is refused, the cutoff stays in force and
/// nothing is sent.
#[test]
fn the_offer_to_stand_down_lapses_when_the_mount_becomes_unknown() {
    let (rig, _) = Rig::with_an_earlier_cutoff(json!([long_dark()]));
    rig.confirm("cover");
    let offered = rig.prompt("cutoff_stand_down")["id"].clone();
    rig.connect_mount_elsewhere(true);
    rig.core
        .until("no offer", |state| state["prompt"].is_null());
    let sent = (rig.mount_sent(GOTO), rig.mount_sent(TRACK));
    let (status, said) = rig.core.command("confirm", json!({"prompt_id": offered}));
    assert_eq!(status, 409, "{said}");
    thread::sleep(Duration::from_millis(500));
    let state = rig.core.state();
    assert_eq!(state["prompt"], Value::Null, "{state:#}");
    assert!(state["mount"]["cutoff_in_force"].is_string(), "{state:#}");
    assert_eq!((rig.mount_sent(GOTO), rig.mount_sent(TRACK)), sent);
}

impl Rig {
    /// A session with a light and a dark after an earlier cutoff, its light
    /// skipped and its dark's cover confirmed.
    fn with_an_earlier_cutoff_and_the_light_skipped() -> Self {
        let (rig, session) = Self::with_an_earlier_cutoff(json!([lights(1), long_dark()]));
        rig.prompt("guider_connect");
        rig.core.done("skip_lights", json!({"session": session}));
        rig.core.done("resume", json!({}));
        // The dark is not held for the stand-down: its cover is asked first.
        rig.confirm("cover");
        rig
    }
}

/// Issue #381, ADR 0062: with every light skipped, the stand-down is offered
/// once the sequence has finished, and answering it sends nothing and runs
/// nothing.
#[test]
fn a_finished_sequence_with_every_light_skipped_offers_to_stand_the_cutoff_down() {
    let rig = Rig::with_an_earlier_cutoff_and_the_light_skipped();
    let state = rig.core.until_status("finished");
    assert_eq!(frame_states(&state), ["skipped", "saved"]);
    rig.prompt("cutoff_stand_down");
    let sent = (rig.mount_sent(GOTO), rig.mount_sent(TRACK));

    rig.confirm("cutoff_stand_down");
    let state = rig.core.until("no report of a cutoff", |state| {
        state["mount"]["cutoff"].is_null()
    });
    assert!(state["mount"]["cutoff_in_force"].is_null(), "{state:#}");
    assert_eq!(state["status"], "finished", "{state:#}");
    thread::sleep(Duration::from_millis(500));
    assert_eq!(rig.core.state()["prompt"], Value::Null);
    assert_eq!((rig.mount_sent(GOTO), rig.mount_sent(TRACK)), sent);
}

/// The unknown state after skipped lights: the offer is withdrawn, its answer
/// is refused, the cutoff stays in force and nothing is sent.
#[test]
fn the_offer_after_skipped_lights_lapses_when_the_mount_becomes_unknown() {
    let rig = Rig::with_an_earlier_cutoff_and_the_light_skipped();
    let offered = rig.prompt("cutoff_stand_down")["id"].clone();
    rig.connect_mount_elsewhere(true);
    rig.core
        .until("no offer", |state| state["prompt"].is_null());
    let sent = (rig.mount_sent(GOTO), rig.mount_sent(TRACK));
    let (status, said) = rig.core.command("confirm", json!({"prompt_id": offered}));
    assert_eq!(status, 409, "{said}");
    thread::sleep(Duration::from_millis(500));
    let state = rig.core.state();
    assert_eq!(state["prompt"], Value::Null, "{state:#}");
    assert!(state["mount"]["cutoff_in_force"].is_string(), "{state:#}");
    assert_eq!((rig.mount_sent(GOTO), rig.mount_sent(TRACK)), sent);
}

/// Issue #383, ADR 0066: a session of darks alone is offered the stand-down
/// while it is stopped. Answering it sends nothing and does not resume.
#[test]
fn a_stopped_sequence_of_darks_alone_offers_to_stand_the_cutoff_down() {
    let (rig, _) = Rig::with_an_earlier_cutoff(json!([long_dark()]));
    // The cover's question comes first.
    rig.prompt("cover");
    rig.core.stop();
    rig.core.until_status("stopped");
    rig.prompt("cutoff_stand_down");
    let sent = commanded(&rig.core.server, MOUNT);

    rig.confirm("cutoff_stand_down");
    let state = rig.core.until("no report of a cutoff", |state| {
        state["mount"]["cutoff"].is_null()
    });
    assert!(state["mount"]["cutoff_in_force"].is_null(), "{state:#}");
    assert_eq!(state["status"], "stopped", "{state:#}");
    thread::sleep(Duration::from_millis(500));
    assert_eq!(rig.core.state()["prompt"], Value::Null);
    assert_eq!(exposures(&rig.core.server), 0);
    assert_eq!(commanded(&rig.core.server, MOUNT), sent);

    rig.core.done("resume", json!({}));
    rig.confirm("cover");
    rig.core.until_status("finished");
}

/// The same while it is paused with no other question: here PHD2 cannot be
/// reached.
#[test]
fn a_paused_sequence_of_darks_alone_offers_to_stand_the_cutoff_down() {
    let (mut rig, _) = Rig::with_an_earlier_cutoff(json!([long_dark()]));
    rig.prompt("cover");
    rig.phd2.go_away();
    rig.confirm("cover");
    rig.core.until("the pause", |state| {
        state["pause"]["kind"] == "mount_not_ready"
    });
    rig.prompt("cutoff_stand_down");
    let sent = commanded(&rig.core.server, MOUNT);

    rig.confirm("cutoff_stand_down");
    let state = rig.core.until("no report of a cutoff", |state| {
        state["mount"]["cutoff"].is_null()
    });
    assert!(state["mount"]["cutoff_in_force"].is_null(), "{state:#}");
    assert_eq!(state["status"], "paused", "{state:#}");
    assert_eq!(state["pause"]["kind"], "mount_not_ready", "{state:#}");
    assert_eq!(commanded(&rig.core.server, MOUNT), sent);
}

/// The unknown state while it is stopped: the offer is withdrawn, its answer
/// is refused, the cutoff stays in force and nothing is sent.
#[test]
fn the_offer_to_a_stopped_sequence_lapses_when_the_mount_becomes_unknown() {
    let (rig, _) = Rig::with_an_earlier_cutoff(json!([long_dark()]));
    rig.prompt("cover");
    rig.core.stop();
    rig.core.until_status("stopped");
    let offered = rig.prompt("cutoff_stand_down")["id"].clone();
    rig.connect_mount_elsewhere(true);
    rig.core
        .until("no offer", |state| state["prompt"].is_null());
    let sent = commanded(&rig.core.server, MOUNT);
    let (status, said) = rig.core.command("confirm", json!({"prompt_id": offered}));
    assert_eq!(status, 409, "{said}");
    thread::sleep(Duration::from_millis(500));
    let state = rig.core.state();
    assert_eq!(state["prompt"], Value::Null, "{state:#}");
    assert!(state["mount"]["cutoff_in_force"].is_string(), "{state:#}");
    assert_eq!(commanded(&rig.core.server, MOUNT), sent);
}

/// A sequence with skipped lights is still offered it only once it has
/// finished (ADR 0062).
#[test]
fn a_stopped_sequence_with_every_light_skipped_is_offered_no_stand_down() {
    let (rig, session) = Rig::with_an_earlier_cutoff(json!([lights(1), long_dark()]));
    rig.prompt("guider_connect");
    rig.core.done("skip_lights", json!({"session": session}));
    rig.core.stop();
    rig.core.until_status("stopped");
    thread::sleep(Duration::from_millis(500));
    let state = rig.core.state();
    assert_eq!(state["prompt"], Value::Null, "{state:#}");
    assert!(state["mount"]["cutoff_in_force"].is_string(), "{state:#}");
}

impl Rig {
    /// A finished session whose lights were all saved, with no question left,
    /// whose cutoff then runs.
    fn with_the_lights_saved_and_then_a_cutoff() -> (Self, String) {
        let rig = Self::start();
        let session = rig.open(json!([lights(1)]));
        rig.to_calibration();
        rig.confirm("recalibration");
        let state = rig.core.until_status("finished");
        assert_eq!(frame_states(&state), ["saved"]);
        // The calibration's question would hold any other back.
        if state["prompt"]["kind"] == "calibration_side" {
            rig.confirm("calibration_side");
            rig.core.until_status("finished");
        }
        rig.core
            .until("no question", |state| state["prompt"].is_null());
        rig.past_the_limit();
        rig.core.until("the cutoff finished", |state| {
            state["mount"]["cutoff"]
                .as_str()
                .is_some_and(|text| text.contains("tracking was confirmed off"))
        });
        (rig, session)
    }
}

/// Issue #404, ADR 0078: a session whose lights were all saved is offered the
/// stand-down when its cutoff finishes after the last frame. Answering it
/// sends nothing and runs nothing.
#[test]
fn a_cutoff_that_finishes_after_the_last_light_is_offered_to_be_stood_down() {
    let (rig, session) = Rig::with_the_lights_saved_and_then_a_cutoff();
    let text = rig.prompt("cutoff_stand_down")["text"].clone();
    let text = text.as_str().unwrap();
    assert!(text.contains("tracking was confirmed off"), "{text}");
    let sent = commanded(&rig.core.server, MOUNT);
    let taken = exposures(&rig.core.server);

    rig.confirm("cutoff_stand_down");
    rig.core.until("no report of a cutoff", |state| {
        state["mount"]["cutoff"].is_null()
    });
    thread::sleep(Duration::from_millis(500));
    let state = rig.core.state();
    assert_eq!(state["status"], "finished", "{state:#}");
    assert_eq!(state["prompt"], Value::Null, "{state:#}");
    assert!(
        rig.core
            .answers(&session)
            .iter()
            .any(|answer| answer["prompt"] == "cutoff_stand_down")
    );
    assert_eq!(commanded(&rig.core.server, MOUNT), sent);
    assert_eq!(exposures(&rig.core.server), taken);
}

/// The unknown state after saved lights: the offer is withdrawn, its answer is
/// refused, the cutoff's report stays and nothing is sent.
#[test]
fn the_offer_after_saved_lights_lapses_when_the_mount_becomes_unknown() {
    let (rig, _) = Rig::with_the_lights_saved_and_then_a_cutoff();
    let offered = rig.prompt("cutoff_stand_down")["id"].clone();
    rig.connect_mount_elsewhere(true);
    rig.core
        .until("no offer", |state| state["prompt"].is_null());
    let sent = commanded(&rig.core.server, MOUNT);
    let (status, said) = rig.core.command("confirm", json!({"prompt_id": offered}));
    assert_eq!(status, 409, "{said}");
    thread::sleep(Duration::from_millis(500));
    let state = rig.core.state();
    assert_eq!(state["prompt"], Value::Null, "{state:#}");
    assert!(state["mount"]["cutoff"].is_string(), "{state:#}");
    assert_eq!(commanded(&rig.core.server, MOUNT), sent);
}

impl Rig {
    /// A session whose one light is saved and whose dark waits for its cover,
    /// whose cutoff then runs.
    fn with_the_light_saved_a_dark_left_and_then_a_cutoff() -> Self {
        let rig = Self::start();
        rig.open(json!([lights(1), long_dark()]));
        rig.to_calibration();
        rig.confirm("recalibration");
        let state = rig.core.until("the dark's cover", |state| {
            state["prompt"]["kind"] == "cover"
        });
        assert_eq!(frame_states(&state), ["saved", "not_taken"]);
        rig.past_the_limit();
        rig.core.until("the cutoff finished", |state| {
            state["mount"]["cutoff"]
                .as_str()
                .is_some_and(|text| text.contains("tracking was confirmed off"))
        });
        // The cover's question comes first.
        assert_eq!(rig.core.state()["prompt"]["kind"], "cover");
        rig
    }
}

/// Issue #404, ADR 0078: with every light saved, the stand-down is offered
/// while the sequence is stopped before its darks. Answering it sends nothing
/// and does not resume.
#[test]
fn a_stopped_sequence_with_every_light_saved_offers_to_stand_the_cutoff_down() {
    let rig = Rig::with_the_light_saved_a_dark_left_and_then_a_cutoff();
    rig.core.stop();
    rig.core.until_status("stopped");
    rig.prompt("cutoff_stand_down");
    let sent = commanded(&rig.core.server, MOUNT);
    let taken = exposures(&rig.core.server);

    rig.confirm("cutoff_stand_down");
    let state = rig.core.until("no report of a cutoff", |state| {
        state["mount"]["cutoff"].is_null()
    });
    assert_eq!(state["status"], "stopped", "{state:#}");
    thread::sleep(Duration::from_millis(500));
    assert_eq!(rig.core.state()["prompt"], Value::Null);
    assert_eq!(commanded(&rig.core.server, MOUNT), sent);
    assert_eq!(exposures(&rig.core.server), taken);
}

/// The unknown state while such a sequence is stopped: the offer is withdrawn,
/// its answer is refused, the cutoff's report stays and nothing is sent.
#[test]
fn the_offer_after_saved_lights_to_a_stopped_sequence_lapses_when_the_mount_becomes_unknown() {
    let rig = Rig::with_the_light_saved_a_dark_left_and_then_a_cutoff();
    rig.core.stop();
    rig.core.until_status("stopped");
    let offered = rig.prompt("cutoff_stand_down")["id"].clone();
    rig.connect_mount_elsewhere(true);
    rig.core
        .until("no offer", |state| state["prompt"].is_null());
    let sent = commanded(&rig.core.server, MOUNT);
    let (status, said) = rig.core.command("confirm", json!({"prompt_id": offered}));
    assert_eq!(status, 409, "{said}");
    thread::sleep(Duration::from_millis(500));
    let state = rig.core.state();
    assert_eq!(state["prompt"], Value::Null, "{state:#}");
    assert!(state["mount"]["cutoff"].is_string(), "{state:#}");
    assert_eq!(commanded(&rig.core.server, MOUNT), sent);
}

/// Resuming such a sequence still asks before its darks (ADR 0048).
#[test]
fn resuming_with_every_light_saved_asks_for_the_stand_down_first() {
    let rig = Rig::with_the_light_saved_a_dark_left_and_then_a_cutoff();
    rig.core.stop();
    rig.core.until_status("stopped");
    rig.prompt("cutoff_stand_down");
    rig.core.done("resume", json!({}));
    rig.core.until("the question before the darks", |state| {
        state["status"] == "paused" && state["prompt"]["kind"] == "cutoff_stand_down"
    });
    rig.confirm("cutoff_stand_down");
    rig.core.server.set_image(dark_of(image_of_800_ms()));
    rig.confirm("cover");
    rig.core.until_status("finished");
}

/// A sequence stopped with a light still to take is offered nothing: resuming
/// it asks.
#[test]
fn a_stopped_sequence_with_a_light_left_is_offered_no_stand_down() {
    let (rig, _) = Rig::with_an_earlier_cutoff(json!([lights(1), long_dark()]));
    rig.prompt("guider_connect");
    rig.core.stop();
    rig.core.until_status("stopped");
    thread::sleep(Duration::from_millis(500));
    let state = rig.core.state();
    assert_eq!(state["prompt"], Value::Null, "{state:#}");
    assert!(state["mount"]["cutoff_in_force"].is_string(), "{state:#}");
}

/// Issue #291: the lights are skipped while the flip is offered. The offer is
/// withdrawn and not made again, and the darks are taken.
#[test]
fn skipping_the_lights_withdraws_the_flip_and_reaches_the_darks() {
    let rig = Rig::configured(&[], |text| {
        text.replace(
            "exposure_margin_seconds = 0.5",
            "exposure_margin_seconds = 30",
        )
    });
    // The darks are as long as the image the fake delivers.
    let mut long_darks = darks(1);
    long_darks["seconds"] = json!(0.8);
    let session = rig.open(json!([lights(2), long_darks]));
    rig.to_calibration();
    rig.prompt("recalibration");
    let state = rig.core.state();
    let ra = state["mount"]["readings"]["position"]["value"]["ra_hours"]
        .as_f64()
        .unwrap();
    rig.set_sidereal_time((ra + 840.0 / 3600.0 - 25.0 / 3590.0).rem_euclid(24.0));
    rig.confirm("recalibration");
    let flip = rig.prompt("flip")["id"].clone();
    let sent = (rig.mount_sent(GOTO), rig.mount_sent(ABORT));

    rig.core.done("skip_lights", json!({"session": session}));
    let state = rig.core.state();
    assert_eq!(state["prompt"], Value::Null, "{state:#}");
    let (status, said) = rig.core.command("confirm", json!({"prompt_id": flip}));
    assert_eq!(status, 409, "{said}");
    thread::sleep(Duration::from_millis(500));
    assert_eq!(rig.core.state()["prompt"], Value::Null);

    rig.core.server.set_image(dark_of(image_of_800_ms()));
    rig.core.done("resume", json!({}));
    rig.confirm("cover");
    let state = rig.core.until_status("finished");
    assert_eq!(frame_states(&state), ["skipped", "skipped", "saved"]);
    assert!(state["prompt"]["kind"] != "flip", "{state:#}");
    assert_eq!((rig.mount_sent(GOTO), rig.mount_sent(ABORT)), sent);
    let journal = rig.core.journal(&session);
    assert!(!journal.contains("\"kind\":\"flip\""), "{journal}");
}

/// The unknown state: after a restart skipping the lights sends the mount
/// nothing and leaves the question of its state, which it does not answer.
/// With no light left, no flip is offered once it is confirmed.
#[test]
fn skipping_the_lights_of_an_unconfirmed_mount_sends_it_nothing() {
    let rig = Rig::start();
    let (rig, session) = rig.restarted_past_the_meridian(600.0);
    rig.prompt("mount_state");
    let sent = (
        rig.mount_sent(GOTO),
        rig.mount_sent(TRACK),
        rig.mount_sent(ABORT),
    );
    rig.core.done("skip_lights", json!({"session": session}));
    assert_eq!(rig.core.state()["prompt"]["kind"], "mount_state");
    // Recording the skip sends nothing either.
    rig.core.skips(&session, 1);
    thread::sleep(Duration::from_millis(500));
    let now = || {
        (
            rig.mount_sent(GOTO),
            rig.mount_sent(TRACK),
            rig.mount_sent(ABORT),
        )
    };
    assert_eq!(now(), sent);
    rig.confirm("mount_state");
    let state = rig.core.until_status("finished");
    assert!(state["prompt"]["kind"] != "flip", "{state:#}");
    assert_eq!(now(), sent);
}

/// Issue #445, #592, ADR 0099: with a mount, a reopened session is only shown.
/// The mount, unknown until confirmed, is sent nothing and is asked nothing
/// about before Resume, whose text says its questions come first; the lights
/// to skip are offered meanwhile.
#[test]
fn a_reopened_session_with_a_mount_is_held_and_asks_its_questions_after_resume() {
    let rig = Rig::start();
    let session = rig.open(json!([lights(1)]));
    rig.confirm("mount_connect");
    rig.confirm("mount_state");
    rig.prompt("guider_connect");
    rig.core.done("skip_lights", json!({"session": session}));
    let sent = || {
        (
            rig.mount_sent(GOTO),
            rig.mount_sent(TRACK),
            rig.mount_sent(ABORT),
        )
    };
    let before = sent();

    rig.core.done("resume", json!({"session": session}));
    rig.confirm("cutoff_limit");
    let state = rig.core.state();
    assert_eq!(state["status"], "paused", "{state:#}");
    assert_eq!(state["prompt"], Value::Null, "{state:#}");
    assert_eq!(state["pause"]["kind"], "skipped_lights", "{state:#}");
    let reason = state["pause"]["reason"].as_str().unwrap();
    assert!(
        reason.contains("Resume will answer the mount's questions, then"),
        "{reason}"
    );
    assert_eq!(state["lights_to_skip"], 1, "{state:#}");
    assert!(
        state["messages"]
            .to_string()
            .contains("lights skipped earlier are planned again: 1"),
        "{state:#}"
    );
    thread::sleep(Duration::from_millis(500));
    assert_eq!(rig.core.state()["prompt"], Value::Null);
    assert_eq!(sent(), before);

    rig.core.done("resume", json!({}));
    rig.prompt("mount_state");
    assert_eq!(sent(), before);
}

/// A lost guider pauses darks too, so the question of its recovery stays after
/// the lights are skipped.
#[test]
fn a_lost_guider_is_still_asked_about_after_the_lights_are_skipped() {
    let rig = Rig::start();
    rig.core.server.ok_before_image(Duration::from_millis(500));
    let mut long_darks = darks(1);
    long_darks["seconds"] = json!(0.8);
    let session = rig.open(json!([lights(3), long_darks]));
    rig.to_calibration();
    rig.confirm("recalibration");
    // The centering exposure and the first light.
    rig.core
        .until("the light's exposure", |_| exposures(&rig.core.server) >= 2);
    rig.phd2.stop_guiding();
    rig.prompt("guider_recovery");
    rig.core.done("skip_lights", json!({"session": session}));
    assert_eq!(rig.core.state()["prompt"]["kind"], "guider_recovery");
    let guides = rig.phd2_sent("guide");
    rig.confirm("guider_recovery");
    rig.core.server.set_image(dark_of(image_of_800_ms()));
    // The calibration made above may not be checked in PHD2 yet.
    let state = rig.core.until("the darks' cover", |state| {
        ["cover", "calibration_side"]
            .iter()
            .any(|kind| state["prompt"]["kind"] == *kind)
    });
    if state["prompt"]["kind"] == "calibration_side" {
        rig.confirm("calibration_side");
        rig.core.done("resume", json!({}));
    }
    rig.confirm("cover");
    let state = rig.core.until_status("finished");
    assert_eq!(
        frame_states(&state),
        ["saved", "skipped", "skipped", "saved"]
    );
    assert_eq!(rig.phd2_sent("guide"), guides);
}

/// An answer refused because the mount's sync data changed since the question
/// writes no record of readings (ADR 0064); the answer to the new one does.
#[test]
fn an_answer_refused_as_stale_records_nothing() {
    let rig = Rig::start();
    let session = rig.open(json!([lights(1)]));
    rig.confirm("mount_connect");
    let asked = rig.prompt("mount_state")["id"].clone();
    rig.core.server.sync_mount_elsewhere(2, 0.01, -0.2);
    thread::sleep(Duration::from_millis(500));
    let stale = rig.core.body("confirm", json!({"prompt_id": asked}));
    let (status, said) = rig.core.send(&stale);
    assert_eq!(status, 409, "{said}");
    rig.core.not_recorded(&session, &stale["command_id"]);
    rig.confirm("mount_state");
    let answers = rig.core.answers(&session);
    let of_the_state = answers.iter().filter(|r| r["prompt"] == "mount_state");
    assert_eq!(of_the_state.count(), 1, "{answers:#?}");
}

/// The states the page's tests are built from (`page.test.js`), as the core
/// sent them to this file's cores, against the fakes: nothing in them is from
/// real equipment. Only the path of a core's temporary home is replaced.
const PAGE_SNAPSHOTS: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/page-snapshots.json"
);

/// What a value is made of, without what it says: the names of its members,
/// the kinds of their values, and the different kinds of element of a list.
fn shape(value: &Value) -> Value {
    match value {
        Value::Null => json!("null"),
        Value::Bool(_) => json!("boolean"),
        Value::Number(_) => json!("number"),
        Value::String(_) => json!("string"),
        Value::Array(values) => {
            let mut kinds: Vec<Value> = values.iter().map(shape).collect();
            kinds.sort_by_key(Value::to_string);
            kinds.dedup();
            Value::Array(kinds)
        }
        Value::Object(members) => members
            .iter()
            .map(|(name, value)| (name.clone(), shape(value)))
            .collect::<serde_json::Map<_, _>>()
            .into(),
    }
}

/// Issue #395: the page's tests are built from states the core sent. This
/// fails when the core's state no longer has the shape of the recorded ones.
/// `RECORD_PAGE_SNAPSHOTS=1` records them again; then run the page's tests.
#[test]
fn the_states_the_page_is_tested_with_have_the_shape_of_the_cores() {
    let pages = PageStates::new();
    // Each group has cores and fakes of its own, and most of its time is
    // waiting, so the groups run at once.
    let groups: [fn(&PageStates); 9] = [
        record_bare,
        record_asking_and_stopped,
        record_finding_and_retake,
        record_path_stopped,
        record_target_and_unresolved,
        record_flip,
        record_cut_off,
        record_in_force,
        record_second_side,
    ];
    thread::scope(|scope| {
        for group in groups {
            let pages = &pages;
            scope.spawn(move || group(pages));
        }
    });
    pages.save();
}

/// The state of a core with no wheel and nothing started.
fn record_bare(pages: &PageStates) {
    let bare = Core::start_with(fake(), |home, indi| {
        format!(
            "{}[camera]\ndevice = '{CAMERA}'\nserial = '{CAMERA_SERIAL}'\n\
             [filter_wheel]\nnone = true\n[indi]\naddress = '{}'\n",
            home.serving_lines(),
            indi.address()
        )
    });
    pages.take(&bare, "bare", |state| state["status"] == "idle");
}

/// A sequence at a question, and then stopped.
fn record_asking_and_stopped(pages: &PageStates) {
    let rig = Rig::walkthrough();
    rig.open(json!([lights(1), darks(1)]));
    rig.to_calibration();
    rig.confirm("recalibration");
    pages.take(&rig.core, "asking", |state| {
        state["prompt"]["kind"] == "cover" && state["preview"]["state"] == "ready"
    });
    rig.core.stop();
    pages.take(&rig.core, "stopped", |state| {
        state["status"] == "stopped"
            && state["stop"]["mount"]["state"] == "done"
            && state["stop"]["guider"]["state"] == "done"
    });
}

/// A frame removed from the disk is found, and then offered again. The
/// plan has a cooling target, and the camera a property nothing is
/// attributed to.
fn record_finding_and_retake(pages: &PageStates) {
    let core = Core::start_with(fake(), without_mount);
    core.server.define(Property::new(
        CAMERA,
        "DRIVER_ADDED",
        Kind::Text,
        "ro",
        vec![Member::new("NEW", "")],
    ));
    let cooled = json!({
        "cooling": {"target_celsius": 20.0, "tolerance_celsius": 1.0},
        "blocks": [unpointed_light()],
    });
    let said = core.done("start", json!({"plan": cooled}));
    let session = said["session"].as_str().unwrap().to_owned();
    core.until_status("finished");
    let core = core.typed("restart", None).typed("remove", None);
    core.done("resume", json!({"session": session}));
    pages.take(&core, "finding", |state| {
        state["prompt"]["kind"] == "finding"
    });
    core.answer("resolve", "finding", json!({}));
    core.done("resume", json!({"session": session}));
    core.done("resume", json!({}));
    pages.take(&core, "retake", |state| {
        state["status"] == "paused" && state["prompt"]["kind"] == "retake"
    });
}

/// A filter wheel that does not answer stops the path.
fn record_path_stopped(pages: &PageStates) {
    // The filter change's deadline is short: it is meant to expire.
    let core = Core::start_with(fake(), |home, indi| {
        without_mount(home, indi).replace("filter_change_seconds = 60", "filter_change_seconds = 1")
    });
    core.server.ignore_next(FILTER_WHEEL, "FILTER_SLOT");
    core.start_plan(json!([unpointed_light()]));
    pages.take(&core, "path_stopped", |state| {
        state["pause"]["kind"] == "path_stopped"
    });
}

/// A target waits for approval on a Mac that cannot be kept awake. Then
/// the go-to is left with no outcome by a kill.
fn record_target_and_unresolved(pages: &PageStates) {
    let rig = Rig::configured(&[], |text| {
        format!("{text}[keep_awake]\npath = '/no-such-directory/caffeinate'\n")
    });
    let session = rig.open(json!([lights(1)]));
    rig.to_the_target();
    pages.take(&rig.core, "target", |state| {
        state["prompt"]["kind"] == "target" && state["keep_awake"]["state"] == "not_kept"
    });
    rig.core.server.ignore_next(MOUNT, GOTO);
    rig.confirm("target");
    rig.core.until("the go-to", |_| rig.mount_sent(GOTO) == 1);
    let rig = rig.restart();
    rig.core.done("resume", json!({"session": session}));
    rig.confirm("cutoff_limit");
    pages.take(&rig.core, "unresolved", |state| {
        state["prompt"]["kind"] == "unknown_step"
    });
}

/// A flip offered after a restart past the meridian.
fn record_flip(pages: &PageStates) {
    let (rig, _) = Rig::start().restarted_past_the_meridian(600.0);
    rig.after_the_restart();
    rig.confirm("uncover");
    pages.take(&rig.core, "flip", |state| state["prompt"]["kind"] == "flip");
}

/// A mount left with no session and without PHD2 is cut off.
fn record_cut_off(pages: &PageStates) {
    let (mut rig, session) = Rig::tracking_darks();
    rig.confirm_mount();
    rig.lose_the_session(&session);
    rig.phd2.go_away();
    says_without_phd2(&rig, Some(EARLIER));
    // The cutoff waits for PHD2 until `h_max_seconds`.
    rig.past_h_max();
    pages.take(&rig.core, "cut_off", |state| {
        state["mount"]["cutoff"]
            .as_str()
            .is_some_and(|text| text.contains("tracking was confirmed off"))
            && state["mount"]["readings"]["tracking"]["value"] == "off"
            && !state["cutoff_alerts"].as_array().unwrap().is_empty()
    });
}

/// An earlier cutoff still in force after a sequence of darks.
fn record_in_force(pages: &PageStates) {
    let (rig, _) = Rig::with_an_earlier_cutoff(json!([long_dark()]));
    rig.confirm("cover");
    pages.take(&rig.core, "in_force", |state| {
        state["status"] == "finished" && state["mount"]["cutoff_in_force"].is_string()
    });
}

/// The limits to approve, then the watched second side, and its cutoff with no
/// session.
fn record_second_side(pages: &PageStates) {
    let (rig, ra) = Rig::tracking_on_the_second_side();
    rig.core.done("mount", json!({}));
    pages.take(&rig.core, "limits", |state| {
        state["prompt"]["kind"] == "cutoff_limit"
    });
    rig.confirm("cutoff_limit");
    rig.confirm("mount_state");
    pages.take(&rig.core, "second_side", |state| {
        state["mount"]["second_side"]["state"] == "watched"
    });
    rig.set_sidereal_time(ra + 3550.0 / 3600.0);
    pages.take(&rig.core, "second_side_cut_off", |state| {
        state["mount"]["second_side"]["state"] == "cut_off"
            && state["mount"]["cutoff"]
                .as_str()
                .is_some_and(|text| text.contains("tracking was confirmed off"))
            && state["mount"]["readings"]["tracking"]["value"] == "off"
            && !state["cutoff_alerts"].as_array().unwrap().is_empty()
    });
}

/// A core's configuration with a camera and a wheel and no mount.
fn without_mount(home: &common::TempHome, indi: &FakeIndiServer) -> String {
    format!(
        "{}[camera]\ndevice = '{CAMERA}'\nserial = '{CAMERA_SERIAL}'\n\
         [filter_wheel]\ndevice = '{FILTER_WHEEL}'\nserial = '{WHEEL_SERIAL}'\n\
         [indi]\naddress = '{}'\n\
         [deadlines]\ncamera_connect_seconds = 60\ncamera_command_seconds = 60\n\
         cooler_command_seconds = 60\ncooling_wait_seconds = 60\n\
         exposure_start_seconds = 60\nexposure_download_seconds = 60\n\
         wheel_connect_seconds = 60\nfilter_change_seconds = 60\n",
        home.serving_lines(),
        indi.address()
    )
}

/// A light as a core with no mount takes it, of the length the fake delivers.
fn unpointed_light() -> Value {
    json!({"type": "light", "target": "First", "filter_slot": 2, "seconds": 0.05,
        "count": 1, "gain": 139, "offset": 21})
}

/// The states taken for the page's tests: those recorded, and those the cores
/// of this run send.
struct PageStates {
    recorded: Option<Value>,
    taken: Mutex<serde_json::Map<String, Value>>,
}

impl PageStates {
    fn new() -> Self {
        let recorded = std::env::var_os("RECORD_PAGE_SNAPSHOTS")
            .is_none()
            .then(|| serde_json::from_str(&fs::read_to_string(PAGE_SNAPSHOTS).unwrap()).unwrap());
        Self {
            recorded,
            taken: Mutex::default(),
        }
    }

    /// Waits for the state of `stage`. A reading may come in after what the
    /// stage waits for, so it is waited for until it has the recorded shape,
    /// or, when recording, until its shape has held for a second.
    fn take(&self, core: &Core, stage: &str, reached: impl Fn(&Value) -> bool) {
        let want = self.recorded.as_ref().map(|all| shape(&all[stage]));
        let deadline = Instant::now() + LONG;
        let mut held: Option<(Value, Instant)> = None;
        let state = loop {
            let state = core.state();
            let ready = reached(&state);
            let now = shape(&state);
            if !ready || held.as_ref().is_none_or(|(before, _)| *before != now) {
                held = ready.then(|| (now.clone(), Instant::now()));
            }
            let settled = match &want {
                Some(want) => now == *want,
                None => held
                    .as_ref()
                    .is_some_and(|(_, since)| since.elapsed() >= Duration::from_secs(1)),
            };
            if ready && settled {
                break state;
            }
            if Instant::now() >= deadline {
                assert!(ready, "{stage} was not reached: {state:#}");
                panic!(
                    "the shape of the state changed at {stage:?}: record the states again with \
                     RECORD_PAGE_SNAPSHOTS=1 and run the page's tests. The state: {state:#}"
                );
            }
            thread::sleep(Duration::from_millis(20));
        };
        // The home is a temporary folder of this machine, which a message
        // may name.
        let home = core.home.path().to_str().unwrap();
        let state = state.to_string().replace(home, "<home>");
        let state = serde_json::from_str(&state).unwrap();
        self.taken.lock().unwrap().insert(stage.to_owned(), state);
    }

    /// Writes the states taken, when recording. Otherwise every recorded one
    /// must have been taken.
    fn save(self) {
        let taken = self.taken.into_inner().unwrap();
        match self.recorded {
            Some(recorded) => {
                let names =
                    |all: &serde_json::Map<String, Value>| all.keys().cloned().collect::<Vec<_>>();
                assert_eq!(names(recorded.as_object().unwrap()), names(&taken));
            }
            None => {
                let text = serde_json::to_string_pretty(&taken).unwrap();
                let temporary = std::env::temp_dir();
                assert!(!text.contains(temporary.to_str().unwrap().trim_end_matches('/')));
                fs::write(PAGE_SNAPSHOTS, text + "\n").unwrap();
            }
        }
    }
}

/// Adds to `out` each place under `path` where `values`, which are what the
/// recorded states have there, are only null or only an empty list.
fn unfilled(path: &str, values: &[&Value], out: &mut Vec<String>) {
    if values.iter().all(|value| value.is_null()) {
        out.push(path.to_owned());
        return;
    }
    if values.iter().any(|value| value.is_array()) {
        let items: Vec<&Value> = values
            .iter()
            .filter_map(|value| value.as_array())
            .flatten()
            .collect();
        let path = format!("{path}[]");
        if items.is_empty() {
            out.push(path);
        } else {
            unfilled(&path, &items, out);
        }
    }
    let mut members = BTreeMap::<&String, Vec<&Value>>::new();
    for object in values.iter().filter_map(|value| value.as_object()) {
        for (name, value) in object {
            members.entry(name).or_default().push(value);
        }
    }
    for (name, values) in members {
        unfilled(&format!("{path}.{name}"), &values, out);
    }
}

/// Issue #453: where the recorded states have only null or an empty list, or a
/// question is in none of them, a change in the core goes unnoticed.
#[test]
fn the_recorded_states_fill_what_the_page_shows() {
    let all: Value = serde_json::from_str(&fs::read_to_string(PAGE_SNAPSHOTS).unwrap()).unwrap();
    let states: Vec<&Value> = all.as_object().unwrap().values().collect();
    let kinds: Vec<&str> = states
        .iter()
        .filter_map(|state| state["prompt"]["kind"].as_str())
        .collect();
    for kind in [
        "finding",
        "retake",
        "flip",
        "target",
        "unknown_step",
        "cutoff_limit",
    ] {
        assert!(kinds.contains(&kind), "no {kind} in {kinds:?}");
    }
    let mut found = Vec::new();
    unfilled("state", &states, &mut found);
    // The disk alert needs a file operation that does not return, which
    // nothing outside the process can cause: the core's own tests hold one
    // and check what it says (`src/lib.rs`).
    assert_eq!(found, ["state.data_root.alert"]);
}

/// Issue #415, ADR 0080: the answers made with no session are recorded in a
/// log of the run, outside the session folders.
#[test]
fn the_answers_made_with_no_session_are_recorded_in_the_runs_log() {
    let rig = Rig::tracking_with_no_session();
    rig.claim_with_no_session();
    rig.prompt("mount_state");
    rig.set_sidereal_time(LST);
    rig.confirm("mount_state");
    rig.core.until("a running cutoff", |state| {
        state["mount"]["cutoff_running"] == true && state["prompt"].is_null()
    });
    let records = rig.core.logged(2);
    let kinds: Vec<_> = records.iter().map(|r| r["prompt"].clone()).collect();
    assert_eq!(kinds, ["cutoff_limit", "mount_state"], "{records:#?}");
    assert_eq!(
        records[0]["choice"]["cutoff_limits"]["h_max_seconds"],
        900.0
    );
    assert_eq!(
        records[0]["choice"]["cutoff_limits"]["h_end_seconds"],
        3600.0
    );
    assert!(records[1]["choice"].is_null(), "{records:#?}");
    for (record, seq) in records.iter().zip([1, 2]) {
        assert_eq!(record["type"], "operator_answered");
        assert_eq!(record["v"], 15);
        assert_eq!(record["seq"], seq);
        // The readings are ADR 0064's: no position and no serial number.
        let readings = record["readings"].to_string();
        assert!(!readings.contains("position"), "{readings}");
        assert!(!readings.contains("serial"), "{readings}");
    }
    assert!(
        records[1]["readings"]["mount"]["tracking"]["value"] == "on",
        "{records:#?}"
    );
    // One file, of this run, and no session's folder.
    let logs = rig.core.answer_logs();
    assert_eq!(logs.len(), 1);
    assert!(
        logs[0]
            .0
            .ends_with(&format!("-{}.jsonl", records[0]["run"].as_str().unwrap()))
    );
    assert_eq!(rig.core.sessions(), 0);
}

#[test]
fn the_stand_down_with_no_session_is_recorded() {
    let rig = Rig::kept_after_a_cutoff();
    // Made with a session, and so in its journal, not in the log.
    assert!(rig.core.answer_logs().is_empty());
    rig.prompt("cutoff_stand_down");
    rig.confirm("cutoff_stand_down");
    let records = rig.core.logged(1);
    assert_eq!(records[0]["prompt"], "cutoff_stand_down", "{records:#?}");
    assert_eq!(records[0]["v"], 15);
}

#[test]
fn a_session_answers_go_to_its_journal_and_leave_no_log() {
    let (rig, session) = Rig::tracking_darks();
    rig.confirm_mount();
    assert!(!rig.core.answers(&session).is_empty());
    assert!(rig.core.answer_logs().is_empty());
    assert!(!rig.core.answer_folder().exists());
}

#[test]
fn an_answer_that_is_not_taken_writes_no_record() {
    let rig = Rig::tracking_with_no_session();
    rig.claim_with_no_session();
    rig.prompt("mount_state");
    rig.core.stop();
    rig.core.until("the question withdrawn", |state| {
        state["prompt"].is_null() && state["stop"]["mount"]["state"] == "done"
    });
    // Only the limits' approval was taken.
    let records = rig.core.logged(1);
    assert_eq!(records[0]["prompt"], "cutoff_limit");
    thread::sleep(Duration::from_millis(300));
    assert_eq!(rig.core.logged(1).len(), 1);
}

#[test]
fn a_log_that_cannot_be_written_is_said_and_delays_nothing() {
    let rig = Rig::tracking_with_no_session();
    // A file where the folder goes: nothing can be made in it.
    fs::write(rig.core.answer_folder(), b"").unwrap();
    rig.claim_with_no_session();
    rig.prompt("mount_state");
    rig.set_sidereal_time(LST);
    rig.confirm("mount_state");
    let state = rig.core.until("the cutoff and the message", |state| {
        state["mount"]["cutoff_running"] == true
            && state["messages"].to_string().contains("not recorded")
    });
    assert_eq!(state["session"], Value::Null, "{state:#}");
    assert_eq!(state["mount"]["alert"], Value::Null, "{state:#}");
    // Stop is sent all the same.
    rig.core.stop();
    rig.core.until("the stop", |state| {
        state["stop"]["mount"]["state"] == "done"
    });
    assert_eq!(rig.mount_sent(ABORT), 1);
}

#[test]
fn at_start_the_files_of_the_thirty_most_recent_runs_are_kept() {
    let rig = Rig::start();
    let folder = rig.core.answer_folder();
    fs::create_dir_all(&folder).unwrap();
    for n in 0..33 {
        fs::write(
            folder.join(format!("20260101T{n:02}0000000Z-r{n}.jsonl")),
            b"",
        )
        .unwrap();
    }
    fs::write(folder.join("notes.txt"), b"").unwrap();
    let _running = rig.restart();
    let until = Instant::now() + Duration::from_secs(10);
    let listed = || -> Vec<String> {
        fs::read_dir(&folder)
            .unwrap()
            .map(|file| file.unwrap().file_name().into_string().unwrap())
            .collect()
    };
    while listed().len() > 31 && Instant::now() < until {
        thread::sleep(Duration::from_millis(20));
    }
    let names = listed();
    assert_eq!(names.len(), 31, "{names:?}");
    assert!(names.contains(&"notes.txt".to_owned()));
    assert!(
        !names
            .iter()
            .any(|name| name.contains("-r0.") || name.contains("-r2."))
    );
    assert!(names.iter().any(|name| name.contains("-r3.")));
}

/// Issue #365, ADR 0083: with PHD2's connection gone for good, the mount's
/// questions cannot be read, and on the `guider_lost` pause the flip is
/// offered: the target is past `H_min` and the mount is known, tracking, on
/// the west side. Nothing is sent to the mount for the question, and an
/// answer is refused while PHD2 is gone, with no go-to sent.
#[test]
fn a_guider_lost_pause_with_phd2_gone_offers_the_flip_and_sends_nothing_before_the_answer() {
    let mut rig = Rig::start();
    rig.open(json!([lights(2)]));
    rig.to_calibration();
    rig.prompt("recalibration");
    rig.core.server.hang_exposure_after(0);
    let before = exposures(&rig.core.server);
    rig.confirm("recalibration");
    rig.core
        .until("the light", |_| exposures(&rig.core.server) > before);
    rig.exposing();
    rig.past_the_meridian_by(600.0);
    let sent = rig.mount_commands();
    rig.phd2.go_away();
    thread::sleep(Duration::from_millis(1500));
    rig.core.server.finish_exposure(CAMERA);
    let flip = rig.prompt("flip");
    assert!(flip["text"].as_str().unwrap().contains("east side"));
    let state = rig.core.state();
    assert_eq!(state["pause"]["kind"], "guider_lost", "{state:#}");
    rig.let_the_offer_run();
    assert_eq!(rig.core.state()["prompt"]["kind"], "flip");
    assert_eq!(rig.mount_commands(), sent);
    // With PHD2 gone the flip cannot stop its capture first, so it is
    // refused and no go-to is sent.
    rig.confirm("flip");
    let state = rig.core.until("the refusal", |state| {
        state["pause"]["kind"] == "refused" && state["status"] == "paused"
    });
    let said = state["messages"].to_string();
    assert!(said.contains("not connected to PHD2"), "{said}");
    assert_eq!(rig.mount_sent(GOTO), sent.0);
}

impl Rig {
    /// A mount that tracks on the second side of the pier, half an hour past
    /// the meridian, as after a restart of the core, with PHD2 guiding. The
    /// configured `h_end_seconds` is 3600 and the lead 60. Gives its right
    /// ascension, in hours.
    fn tracking_on_the_second_side() -> (Self, f64) {
        let rig = Self::tracking_with_no_session();
        let ra = 6.0;
        rig.set_sidereal_time(ra + 0.5);
        rig.slewed_elsewhere(ra, 20.0, "east");
        (rig, ra)
    }
}

/// Issue #283: the state says of the second side the hour angle, the limit and
/// the time left, and then the cutoff that happens with no sequence running.
#[test]
fn the_second_side_is_shown_and_its_cutoff_with_no_session() {
    let (rig, ra) = Rig::tracking_on_the_second_side();
    rig.claim_with_no_session();
    rig.confirm("mount_state");
    let state = rig.core.until("the watched side", |state| {
        state["mount"]["second_side"]["state"] == "watched"
    });
    let text = state["mount"]["second_side"]["text"].as_str().unwrap();
    assert!(
        text.starts_with("on the second side at hour angle 0 h 30 min,"),
        "{text}"
    );
    assert!(
        text.contains("with the limit at 1 h 00 min: the cutoff begins in 0 h "),
        "{text}"
    );
    assert_eq!(state["mount"]["alert"], Value::Null, "{state:#}");
    let (tracking, stops) = (rig.mount_sent(TRACK), rig.phd2_sent("stop_capture"));

    // 3550 s past the meridian: due, 50 s before `h_end_seconds`.
    rig.set_sidereal_time(ra + 3550.0 / 3600.0);
    let state = rig.core.until("the second side's cutoff", |state| {
        state["mount"]["second_side"]["state"] == "cut_off"
            && state["mount"]["cutoff"]
                .as_str()
                .is_some_and(|text| text.contains("tracking was confirmed off"))
    });
    for said in [
        &state["mount"]["cutoff"],
        &state["mount"]["second_side"]["text"],
    ] {
        let said = said.as_str().unwrap();
        assert!(
            said.contains("second side of the pier was reached"),
            "{said}"
        );
    }
    assert_eq!(rig.mount_sent(TRACK), tracking + 1);
    assert_eq!(rig.phd2_sent("stop_capture"), stops + 1);
    assert_eq!(rig.core.sessions(), 0);
}

/// Issue #283: a mount on the second side that is not confirmed has the
/// persistent alert, and is sent nothing at the limit.
#[test]
fn an_unconfirmed_mount_on_the_second_side_is_alerted_and_sent_nothing() {
    let (rig, ra) = Rig::tracking_on_the_second_side();
    rig.claim_with_no_session();
    rig.prompt("mount_state");
    // No cutoff runs for a claim that is not confirmed.
    rig.alerted(false);
    let sent = (rig.mount_commands(), rig.phd2_sent("stop_capture"));
    rig.set_sidereal_time(ra + 3550.0 / 3600.0);
    thread::sleep(Duration::from_secs(2));
    assert_eq!((rig.mount_commands(), rig.phd2_sent("stop_capture")), sent);
    let state = rig.core.state();
    assert_eq!(state["mount"]["cutoff"], Value::Null, "{state:#}");
    // The alert stays past the limit. Read once, so that an alert that went
    // and came back later does not pass.
    assert!(
        state["mount"]["alert"]
            .as_str()
            .is_some_and(|text| text.contains("will not stop tracking")),
        "{state:#}"
    );
}

/// Issue #283: limits that cannot be used are refused at the start, with the
/// reason, before anything is asked, made or sent.
#[test]
fn a_start_with_an_h_end_too_early_for_h_max_says_why() {
    let rig = Rig::configured(&[], |config| {
        config.replace("h_end_seconds = 3600", "h_end_seconds = 960")
    });
    let plan = json!({"plan": {"cooling": null, "blocks": [darks(1)]}});
    for (kind, more) in [("start", plan), ("mount", json!({}))] {
        let (status, said) = rig.core.command(kind, more);
        assert_eq!(status, 409, "{said}");
        let why = "H_end (960 s) minus the lead (60 s) is not later than H_max (900 s)";
        assert!(said["reason"].as_str().unwrap().contains(why), "{said}");
    }
    assert_eq!(rig.core.state()["prompt"], Value::Null);
    assert_eq!(rig.core.sessions(), 0);
    assert!(commanded(&rig.core.server, MOUNT).is_empty());
}
