//! The API (ADR 0009, ADR 0031; docs/07-architecture.md, section 5): the
//! binary on a loopback port chosen at start, against the fake INDI server.
//!
//! A fake shows that the code and its assumptions agree, not how a camera, a
//! cooler or a wheel behaves.

mod common;
mod core_client;
mod rig;

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use common::TempHome;
use core_client::*;
use postvorta_testkit::indi::{
    CAMERA, FILTER_WHEEL, FakeIndiServer, Kind, MOUNT, Member, Property, Received, State,
};
use rig::{CAMERA_SERIAL, WHEEL_SERIAL, delivery, exposures, fake};
use serde_json::{Value, json};

fn start() -> Core {
    Core::start_with(fake(), configuration)
}

/// A core whose wait for the camera to connect is short, for a test that waits
/// for it to expire.
fn start_with_short_camera_connect() -> Core {
    Core::start_with(fake(), |home, server| {
        let long = "camera_connect_seconds = 60\n";
        let config = configuration(home, server);
        assert!(config.contains(long), "{config}");
        config.replace(long, "camera_connect_seconds = 5\n")
    })
}

fn configuration(home: &TempHome, server: &FakeIndiServer) -> String {
    format!(
        "{}[camera]\ndevice = '{CAMERA}'\nserial = '{CAMERA_SERIAL}'\n\
         [filter_wheel]\ndevice = '{FILTER_WHEEL}'\nserial = '{WHEEL_SERIAL}'\n\
         [indi]\naddress = '{}'\n\
         [deadlines]\ncamera_connect_seconds = 60\ncamera_command_seconds = 60\n\
         cooler_command_seconds = 60\ncooling_wait_seconds = 60\n\
         exposure_start_seconds = 60\nexposure_download_seconds = 60\n\
         wheel_connect_seconds = 60\nfilter_change_seconds = 60\n",
        home.serving_lines(),
        server.address()
    )
}

fn lights(count: u32) -> Value {
    json!({"type": "light", "target": "Test Target", "filter_slot": 2, "seconds": 0.05,
        "count": count, "gain": 139, "offset": 21})
}

fn darks(count: u32) -> Value {
    json!({"type": "dark", "seconds": 0.05, "count": count, "gain": 139, "offset": 21})
}

/// The prompts that the records say were answered, in order.
fn prompts(answers: &[Value]) -> Vec<&str> {
    let prompts = answers.iter().map(|record| record["prompt"].as_str());
    prompts.map(Option::unwrap).collect()
}

/// The delivered image of a dark: the card has the same length.
fn dark_image() -> Vec<u8> {
    let mut bytes = delivery();
    let at = bytes
        .windows(11)
        .position(|window| window == b"Light Frame")
        .unwrap();
    bytes[at..at + 11].copy_from_slice(b"Dark Frame ");
    bytes
}

/// The delivered image of a bias: the card has the same length.
fn bias_image() -> Vec<u8> {
    let mut bytes = delivery();
    let at = bytes
        .windows(11)
        .position(|window| window == b"Light Frame")
        .unwrap();
    bytes[at..at + 11].copy_from_slice(b"Bias Frame ");
    bytes
}

/// For a walkthrough of the page by hand, without a mount: see
/// docs/07-architecture.md, section 7.
#[test]
#[ignore = "serves the page against the fakes until Enter is pressed"]
fn serve_for_a_walkthrough() {
    walkthrough().walkthrough(
        "a light: any target, filter slot 2, any exposure, gain and offset; \
         a dark or bias: any exposure, gain and offset, \
         but one that matches no light is warned of first. The camera reports a gain of 0 to 600 and \
         an offset of 0 to 100: a block outside them is refused",
        None,
    );
}

/// The core of the walkthrough: its camera delivers the frame asked for.
fn walkthrough() -> Core {
    let core = start();
    core.server.image_follows_the_request();
    core
}

/// Runs one light and one dark to the end, answering the cover's question.
fn a_light_and_a_dark(core: &Core) -> String {
    let session = core.start_plan(json!([lights(1), darks(1)]));
    let state = core.until_status("paused");
    let prompt = prompt_of(&state, "cover");
    core.done("confirm", json!({"prompt_id": prompt}));
    let state = core.until_status("finished");
    assert_eq!(frame_states(&state), ["saved", "saved"]);
    session
}

/// Puts the wheel at slot 1, once the core reads it there, so that the next
/// light must move it: a wheel that already reports the slot is not told to
/// move.
fn wheel_to_slot_one(core: &Core) {
    core.server.update(
        FILTER_WHEEL,
        "FILTER_SLOT",
        State::Ok,
        &[("FILTER_SLOT_VALUE", "1")],
    );
    core.until("the wheel at slot 1", |state| {
        state["readings"]["filter_wheel"]["slot"]["value"] == 1
    });
}

/// Issue #251: a bias block taken at the plan's time, because the camera
/// reports no shortest exposure, is said so once in the messages.
#[test]
fn a_bias_at_the_plans_time_is_said_so_once() {
    let core = walkthrough();
    let mut member = Member::new("CCD_EXPOSURE_VALUE", "0");
    member.range = (0.0, 3600.0, 1.0);
    core.server.define(Property::new(
        CAMERA,
        "CCD_EXPOSURE",
        Kind::Number,
        "rw",
        vec![member],
    ));
    core.server.set_image(bias_image());
    let bias = json!({"type": "bias", "seconds": 0.05, "count": 2, "gain": 139, "offset": 21});
    core.start_plan(json!([bias]));
    let state = core.until_status("paused");
    let prompt = prompt_of(&state, "cover");
    core.done("confirm", json!({"prompt_id": prompt}));
    let state = core.until_status("finished");
    let said: Vec<&Value> = state["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m.to_string().contains("reports no shortest exposure"))
        .collect();
    assert_eq!(said.len(), 1, "{state:#}");
}

/// Issue #391: `remove` brings up a finding, and then a retake.
#[test]
fn the_walkthrough_brings_up_a_finding_and_a_retake() {
    let core = walkthrough();
    let session = a_light_and_a_dark(&core);
    assert_eq!(core.files(&session).len(), 2);
    // With nothing typed that restarts: opening the session finds it.
    let core = core.typed("remove", None);
    assert_eq!(core.files(&session).len(), 1);
    core.done("resume", json!({"session": session}));
    let state = core.state();
    let prompt = prompt_of(&state, "finding");
    core.done("resolve", json!({"prompt_id": prompt}));
    // Nothing more waits for a decision, and the state says so (issue #410).
    let state = core.state();
    assert_eq!(state["status"], "ready_to_resume", "{state:#}");
    assert!(state["prompt"].is_null(), "{state:#}");
    assert_eq!(state["session"], json!(session));
    // `resume` names the session, as before: nothing is open to go on with.
    let (status, said) = core.command("resume", json!({}));
    assert_eq!(status, 409, "{said}");
    core.done("resume", json!({"session": session}));
    core.done("resume", json!({}));
    let state = core.until_status("paused");
    let text = state["prompt"]["text"].as_str().unwrap();
    assert!(
        text.ends_with(
            "Accepted: this frame is gone. It is not taken again unless the operator asks for it"
        ),
        "{text}"
    );
    prompt_of(&state, "retake");
}

/// Issue #463: a plan with a gain and an offset other than the delivery's,
/// inside the camera's ranges, is saved too, each block with its own.
#[test]
fn the_walkthrough_takes_any_gain_and_offset_in_range() {
    let core = walkthrough();
    let mut light = lights(1);
    light["gain"] = json!(0);
    light["offset"] = json!(100);
    let mut dark = darks(1);
    dark["gain"] = json!(600);
    dark["offset"] = json!(0);
    // The dark matches no light, which is warned of and confirmed.
    let plan = json!({"cooling": null, "blocks": [light, dark]});
    let said = core.done(
        "start",
        json!({"plan": plan, "confirm_calibration_mismatch": true}),
    );
    let session = said["session"].as_str().unwrap().to_owned();
    let state = core.until_status("paused");
    let prompt = prompt_of(&state, "cover");
    core.done("confirm", json!({"prompt_id": prompt}));
    let state = core.until_status("finished");
    assert_eq!(frame_states(&state), ["saved", "saved"]);
    assert_eq!(core.files(&session).len(), 2);
}

/// Issue #410: a file the operator has to move away is not a decision, but it
/// still needs resolving, and the status says so.
#[test]
fn a_file_to_move_away_leaves_the_session_needing_resolution() {
    let core = walkthrough();
    let session = a_light_and_a_dark(&core);
    let data = core.home.path().join("data");
    std::fs::write(data.join(&session).join("stray.fits"), b"not a frame").unwrap();
    core.done("resume", json!({"session": session}));
    let state = core.state();
    assert_eq!(state["status"], "needs_resolution", "{state:#}");
    assert!(state["prompt"].is_null(), "{state:#}");
    assert!(
        state["messages"].to_string().contains("Move the file away"),
        "{state:#}"
    );
}

/// Issue #421: more routine files under `unclaimed/` than the state holds
/// messages are one line, on every open, and push nothing out. Both ways a
/// session on disk is opened say it, and no file or record changes for it.
#[test]
fn many_unclaimed_files_are_one_message_and_the_pause_reason_stays() {
    let core = walkthrough();
    let session = a_light_and_a_dark(&core);
    let folder = core.home.path().join("data").join(&session);
    std::fs::create_dir_all(folder.join("unclaimed")).unwrap();
    std::fs::create_dir_all(folder.join("quarantine")).unwrap();
    for number in 1..=60 {
        let path = folder.join(format!("unclaimed/image-{number:04}.fits"));
        std::fs::write(path, b"kept").unwrap();
    }
    std::fs::write(folder.join("unclaimed/image-0061.part"), b"cut short").unwrap();
    std::fs::write(folder.join("quarantine/x.fits"), b"refused").unwrap();
    let count = "60 files under unclaimed/ are kept; none counts as a saved frame.";

    // What was said about this open, from the count of messages before it.
    let said = |core: &Core, status: &str| {
        let before = core.state()["messages"]
            .as_array()
            .unwrap()
            .last()
            .map_or(0, |message| message["number"].as_u64().unwrap());
        core.done("resume", json!({"session": session}));
        if status != "needs_resolution" {
            core.done("resume", json!({}));
        }
        let state = core.until_status(status);
        let said: Vec<String> = state["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|message| message["number"].as_u64().unwrap() > before)
            .map(|message| message["text"].as_str().unwrap().to_owned())
            .collect();
        said
    };
    let check = |said: &[String]| {
        let at = |what: &str| {
            let found = said.iter().position(|text| text.contains(what));
            found.unwrap_or_else(|| panic!("no {what:?} in {said:#?}"))
        };
        let paused = at("The sequence last paused at ");
        assert!(at("set aside: quarantine/x.fits") < paused);
        assert!(at("unclaimed/image-0061.part has no journal record") < paused);
        assert!(at(count) < paused);
        assert!(
            !said.iter().any(|text| text.contains("image-0001.fits")),
            "{said:#?}"
        );
    };

    let journal = core.journal(&session);
    check(&said(&core, "finished"));
    check(&said(&core, "finished"));
    // Opening it records the new run and nothing about the files.
    let added = core.journal(&session)[journal.len()..].to_owned();
    assert!(!added.contains("unclaimed/"), "{added}");
    assert!(!added.contains("quarantine/"), "{added}");

    // A session that reconcile stops says the same.
    std::fs::write(folder.join("stray.fits"), b"not a frame").unwrap();
    check(&said(&core, "needs_resolution"));
    assert_eq!(
        std::fs::read_dir(folder.join("unclaimed")).unwrap().count(),
        61
    );
    assert_eq!(
        std::fs::read(folder.join("quarantine/x.fits")).unwrap(),
        b"refused"
    );
}

/// Issue #409: after `restart` a page left open reaches the new run where it
/// was, with the cookie it already has.
#[test]
fn the_walkthrough_restart_keeps_the_address_and_the_login() {
    let core = walkthrough();
    let token = format!("\"{}\"", core.token);
    let login = ["POST /api/login HTTP/1.1", "Host: localhost"];
    let answer = core.served.send(&login, &token);
    assert_eq!(answer.status(), 204, "{answer:?}");
    let cookie = answer.header("set-cookie").unwrap();
    let cookie = format!("Cookie: {}", cookie.split(';').next().unwrap());
    // Open over the restart, as the page's stream is.
    let mut open = core.events_with(&cookie);
    let before = open.next().expect("a first event");
    let address = core.served.address;

    let core = core.typed("restart", None);
    assert_eq!(core.served.address, address);
    let after = core.events_with(&cookie).next().expect("a first event");
    assert_ne!(after["run_id"], before["run_id"]);
}

/// Issue #408: while `unknown` waits for its filter move, the commands typed
/// are carried out, and an empty line ends the walkthrough.
#[test]
fn the_walkthrough_reads_commands_while_unknown_waits() {
    let core = walkthrough();
    let session = a_light_and_a_dark(&core);
    wheel_to_slot_one(&core);
    let run = core.state()["run_id"].clone();
    let sent = Core::filter_moves(&core.server.received());
    let (typed, lines) = mpsc::channel();
    let follow = |core: Core, commands: &[&str]| {
        for command in commands {
            typed.send((*command).to_owned()).unwrap();
        }
        core.follow(&lines, None)
    };

    // A second `unknown` holds no second move.
    let core = follow(core, &["unknown", "unknown", "remove", ""]);
    assert_eq!(core.files(&session).len(), 1);
    assert_eq!(core.state()["run_id"], run);
    // A restart that is typed leaves the move waited for.
    let core = follow(core, &["restart", ""]);
    let restarted = core.state()["run_id"].clone();
    assert_ne!(restarted, run);
    assert!(core.awaiting.is_some());

    let session = core.start_plan(json!([lights(1)]));
    let moved = |received: &[Received]| Core::filter_moves(received) > sent;
    assert!(core.server.wait_for(LONG, moved));
    let core = follow(core, &[""]);
    assert_ne!(core.state()["run_id"], restarted);
    assert!(core.awaiting.is_none());

    // The move after the restart is answered: the sequence ends.
    core.done("resume", json!({"session": session}));
    let state = core.state();
    let prompt = prompt_of(&state, "unknown_step");
    core.done("resolve", json!({"prompt_id": prompt}));
    core.done("resume", json!({"session": session}));
    core.done("resume", json!({}));
    let state = core.until_status("paused");
    let prompt = prompt_of(&state, "uncover");
    core.done("confirm", json!({"prompt_id": prompt}));
    core.until_status("finished");
}

/// Issue #391: the restart that `unknown` makes leaves a step to decide on.
#[test]
fn the_walkthrough_brings_up_an_unknown_step() {
    let core = walkthrough();
    // A move made before is not the one waited for.
    a_light_and_a_dark(&core);
    wheel_to_slot_one(&core);
    // With no move there is no restart, and the wait is given up.
    let run = core.state()["run_id"].clone();
    let core = core.restart_at_the_next_filter_move(Duration::ZERO);
    let core = core.restart_if_the_filter_moved();
    assert!(core.awaiting.is_none());
    assert_eq!(core.state()["run_id"], run);
    // Typed, the wait lasts, and the move gets no answer.
    let sent = Core::filter_moves(&core.server.received());
    let core = core.typed("unknown", None);
    let session = core.start_plan(json!([lights(1)]));
    let moved = |received: &[Received]| Core::filter_moves(received) > sent;
    assert!(core.server.wait_for(LONG, moved));
    let address = core.served.address;
    let core = core.restart_if_the_filter_moved();
    assert_ne!(core.state()["run_id"], run);
    assert_eq!(core.served.address, address);
    core.done("resume", json!({"session": session}));
    let state = core.state();
    assert_eq!(state["status"], "needs_resolution", "{state:#}");
    let prompt = prompt_of(&state, "unknown_step");
    core.done("resolve", json!({"prompt_id": prompt}));
    let state = core.state();
    assert_eq!(state["status"], "ready_to_resume", "{state:#}");
    core.done("resume", json!({"session": session}));
    core.done("resume", json!({}));
    // The session is open again: the restart leaves the cover to be asked.
    prompt_of(&core.until_status("paused"), "uncover");
}

// The rows of the table in docs/06-session-journal.md, "Commands that are safe
// to send twice". "Same ID, still running" and "old run_id" are here too.

#[test]
fn a_new_command_with_the_current_run_id_acts() {
    let core = start();
    let blocks = json!([lights(2)]);
    let body = core.body(
        "start",
        json!({"plan": {"cooling": null, "blocks": blocks}}),
    );
    let (status, said) = core.send(&body);
    assert_eq!((status, &said["status"]), (200, &json!("done")), "{said}");
    let state = core.until_status("finished");
    assert_eq!(frame_states(&state), ["saved", "saved"]);
    assert_eq!(core.files(said["session"].as_str().unwrap()).len(), 2);
}

#[test]
fn the_same_id_and_content_returns_the_stored_result_and_does_nothing() {
    let core = start();
    let plan = json!({"cooling": null, "blocks": [lights(1)]});
    let body = core.body("start", json!({"plan": plan}));
    let first = core.send(&body);
    assert_eq!(first.0, 200, "{}", first.1);
    core.until_status("finished");
    assert_eq!(core.send(&body), first);
    assert_eq!(core.sessions(), 1);
    assert_eq!(exposures(&core.server), 1);
}

#[test]
fn the_same_id_while_it_runs_is_in_progress() {
    let core = start_with_short_camera_connect();
    // The role check waits for an answer that does not come.
    core.server.ignore_next(CAMERA, "CONNECTION");
    let plan = json!({"cooling": null, "blocks": [lights(1)]});
    let body = core.body("start", json!({"plan": plan}));
    thread::scope(|scope| {
        let first = scope.spawn(|| core.send(&body));
        core.until_status("starting");
        let (status, said) = core.send(&body);
        assert_eq!((status, &said["status"]), (409, &json!("in_progress")));
        // Its result, once there is one, is the first request's.
        let first = first.join().unwrap();
        assert_ne!(first.1["status"], "in_progress", "{first:?}");
        assert_eq!(core.send(&body), first);
    });
    assert_eq!(core.sessions(), 1);
}

#[test]
fn the_same_id_with_other_content_is_refused() {
    let core = start();
    let plan = json!({"cooling": null, "blocks": [lights(1)]});
    let mut body = core.body("start", json!({"plan": plan}));
    assert_eq!(core.send(&body).0, 200);
    core.until_status("finished");
    body["plan"]["blocks"][0]["count"] = json!(3);
    assert_eq!(core.send(&body).0, 422);
    assert_eq!(core.sessions(), 1);
    assert_eq!(exposures(&core.server), 1);
}

#[test]
fn an_old_run_id_is_refused() {
    let core = start();
    let plan = json!({"cooling": null, "blocks": [lights(1)]});
    let queued = core.body("start", json!({"plan": plan}));
    let core = core.restart_after_kill();
    assert_ne!(core.state()["run_id"], queued["run_id"]);
    // Loopback: the state does not say the core is reachable from the network.
    assert_eq!(
        core.state()["access"],
        json!({"reachable_from_network": false, "transport": "http"})
    );
    let (status, said) = core.send(&queued);
    assert_eq!(status, 409, "{said}");
    assert_eq!(
        said["reason"],
        "the core restarted; check the current state"
    );
    assert_eq!(core.sessions(), 0);
    assert_eq!(rig::commands(&core.server), 0);
}

#[test]
fn a_prompt_answered_or_withdrawn_is_refused() {
    let core = start();
    core.server.set_image(dark_image());
    let session = core.start_plan(json!([darks(1), darks(1)]));
    let state = core.until_status("paused");
    let first = prompt_of(&state, "cover").to_owned();
    assert_eq!(state["pause"]["kind"], "needs_cover");

    // A second device answers the question the first one has answered.
    core.done("confirm", json!({"prompt_id": first}));
    let state = core.until_status("paused");
    let second = prompt_of(&state, "cover").to_owned();
    assert_ne!(first, second);
    let again = core.body("confirm", json!({"prompt_id": first}));
    let (status, said) = core.send(&again);
    assert_eq!(status, 409, "{said}");
    core.not_recorded(&session, &again["command_id"]);
    assert_eq!(exposures(&core.server), 1);

    // Withdrawn by a Stop.
    core.stop();
    let state = core.until_status("stopped");
    assert_eq!(state["prompt"], Value::Null);
    let withdrawn = core.body("confirm", json!({"prompt_id": second}));
    let (status, said) = core.send(&withdrawn);
    assert_eq!(status, 409, "{said}");
    core.not_recorded(&session, &withdrawn["command_id"]);
    assert_eq!(exposures(&core.server), 1);

    // Resumed, it asks again.
    core.done("resume", json!({}));
    let state = core.until_status("paused");
    let third = prompt_of(&state, "cover");
    core.done("confirm", json!({"prompt_id": third}));
    core.until_status("finished");
    assert_eq!(exposures(&core.server), 2);
}

#[test]
fn a_device_change_is_confirmed_before_the_sequence_goes_on() {
    let core = start();
    core.server.set_image(dark_image());
    let session = core.start_plan(json!([darks(1)]));
    let state = core.until_status("paused");
    prompt_of(&state, "cover");
    core.lose_the_temperature();
    core.server.add_filter_wheel("Another Wheel");
    // The event is looked at when the sequence next runs.
    thread::sleep(Duration::from_millis(200));
    core.answer("confirm", "cover", json!({}));
    let state = core.until("the change", |state| {
        state["pause"]["kind"] == "devices_changed"
    });
    prompt_of(&state, "devices_changed");
    assert_eq!(exposures(&core.server), 0);
    core.answer("confirm", "devices_changed", json!({}));
    core.until_status("finished");
    let answers = core.answers(&session);
    assert_eq!(prompts(&answers), ["cover", "devices_changed"]);
    for record in answers {
        let temperature = &record["readings"]["camera"]["temperature_celsius"];
        assert_eq!(temperature["state"], "unknown", "{record:#}");
    }
}

/// The state says that the capture path has
/// stopped, why, and that a restart is needed, and it says so until then.
#[test]
fn a_stopped_capture_path_is_in_the_state_with_why_and_that_a_restart_is_needed() {
    // The filter change's deadline is short: it is meant to expire.
    let core = Core::start_with(fake(), |home, server| {
        configuration(home, server)
            .replace("filter_change_seconds = 60", "filter_change_seconds = 1")
    });
    let state = core.until("the first state", |state| state["status"] == "idle");
    assert_eq!(
        state["capture_path"],
        json!({"stopped": false, "why": null, "restart_needed": false})
    );
    core.server.ignore_next(FILTER_WHEEL, "FILTER_SLOT");
    core.start_plan(json!([lights(1)]));
    let state = core.until("the stop", |state| state["pause"]["kind"] == "path_stopped");
    let path = &state["capture_path"];
    assert_eq!(path["stopped"], true, "{state}");
    assert_eq!(path["restart_needed"], true, "{state}");
    assert!(
        path["why"]
            .as_str()
            .unwrap()
            .contains("selecting filter slot 2"),
        "{state}"
    );
    // The reason is in the alert and in one message; the pause points to the
    // alert.
    let why = path["why"].as_str().unwrap();
    assert_eq!(why.matches("selecting filter slot 2").count(), 1, "{why}");
    assert_eq!(
        state["pause"]["reason"],
        "capture stopped: the alert \"The capture path has stopped\" says why",
        "{state}"
    );
    let messages = state["messages"].to_string();
    assert_eq!(
        messages.matches("selecting filter slot 2").count(),
        1,
        "{messages}"
    );
    assert_eq!(exposures(&core.server), 0);
    // It stays in the state, whatever the session does next, and is cleared
    // by the restart the state asks for.
    core.stop();
    let state = core.until_status("stopped");
    assert_eq!(state["capture_path"]["stopped"], true, "{state}");
    let core = core.restart_after_kill();
    let state = core.until("the new run", |state| state["status"] == "idle");
    assert_eq!(state["capture_path"]["stopped"], false, "{state}");
}

#[test]
fn a_lost_connection_is_resumed_by_connecting_again() {
    let core = start();
    core.server.set_image(dark_image());
    let session = core.start_plan(json!([darks(1)]));
    let state = core.until_status("paused");
    let cover = prompt_of(&state, "cover").to_owned();
    core.server.drop_connections();
    core.until("the loss", |state| {
        state["readings"]["camera"]["connection"]["value"] != "connected"
    });
    core.done("confirm", json!({"prompt_id": cover}));
    let state = core.until("the pause", |state| {
        state["pause"]["kind"] == "devices_changed"
    });
    assert_eq!(state["prompt"], Value::Null);
    core.done("resume", json!({"session": session}));
    core.done("resume", json!({}));
    let state = core.until_status("paused");
    let cover = prompt_of(&state, "cover");
    core.done("confirm", json!({"prompt_id": cover}));
    core.until_status("finished");
}

#[test]
fn a_plan_with_far_too_many_frames_is_refused() {
    let core = start();
    let plan = json!({"cooling": null, "blocks": [lights(1_000_000_000)]});
    let (status, said) = core.command("start", json!({"plan": plan}));
    assert_eq!(status, 409, "{said}");
    assert_eq!(core.sessions(), 0);
}

#[test]
fn the_start_command_carries_the_whole_plan() {
    let core = start();
    let plan = json!({
        "cooling": {"target_celsius": -10.0, "tolerance_celsius": 1.0},
        "blocks": [lights(2), darks(3)],
    });
    let said = core.done("start", json!({"plan": plan}));
    let state = core.until_status("paused");
    let mut recorded = plan.clone();
    recorded["blocks"][0]["dither_every"] = json!(0);
    assert_eq!(state["plan"], recorded);
    assert_eq!(state["frames"].as_array().unwrap().len(), 5);
    let journal = core.journal(said["session"].as_str().unwrap());
    let first: Value = serde_json::from_str(&journal.lines().next().unwrap()[9..]).unwrap();
    assert_eq!(first["plan"], recorded);
}

#[test]
fn a_plan_that_asks_for_pointing_or_dithering_is_refused() {
    let core = start();
    let mut pointed = lights(1);
    pointed["position"] = json!({"ra_hours": 1.0, "dec_degrees": 2.0});
    let mut dithered = lights(1);
    dithered["dither_every"] = json!(1);
    for block in [pointed, dithered] {
        let plan = json!({"cooling": null, "blocks": [block]});
        let (status, said) = core.command("start", json!({"plan": plan}));
        assert_eq!(status, 409, "{said}");
    }
    assert_eq!(core.sessions(), 0);
    assert_eq!(rig::commands(&core.server), 0);
}

/// A light and a dark with its gain and offset swapped, both values inside the
/// ranges the camera reports (issue #480).
fn swapped() -> Value {
    let mut light = lights(1);
    light["gain"] = json!(80);
    let mut dark = darks(1);
    dark["gain"] = json!(21);
    dark["offset"] = json!(80);
    json!({"cooling": null, "blocks": [light, dark]})
}

#[test]
fn a_dark_with_gain_and_offset_swapped_holds_the_start_until_confirmed() {
    let core = walkthrough();
    let (status, said) = core.command("start", json!({"plan": swapped()}));
    assert_eq!(status, 409, "{said}");
    assert_eq!(said["status"], "needs_confirmation", "{said}");
    let reason = said["reason"].as_str().unwrap();
    for part in [
        "block 2 (dark)",
        "gain 21 and offset 80",
        "gain 80 and offset 21",
    ] {
        assert!(reason.contains(part), "{reason}");
    }
    assert_eq!(core.sessions(), 0);
    assert_eq!(rig::commands(&core.server), 0);
    let state = core.state();
    assert_eq!(state["status"], "idle");
    assert_eq!(state["prompt"], Value::Null);

    let said = core.done(
        "start",
        json!({"plan": swapped(), "confirm_calibration_mismatch": true}),
    );
    assert!(said["session"].is_string(), "{said}");
    core.until_status("paused");
    assert_eq!(core.sessions(), 1);
}

#[test]
fn a_dark_with_an_exposure_no_light_has_holds_the_start() {
    let core = start();
    let mut dark = darks(1);
    dark["seconds"] = json!(0.1);
    let plan = json!({"cooling": null, "blocks": [lights(1), dark]});
    let (status, said) = core.command("start", json!({"plan": plan}));
    assert_eq!(said["status"], "needs_confirmation", "{status} {said}");
    let reason = said["reason"].as_str().unwrap();
    for part in ["block 2 (dark)", "0.1 s", "0.05 s"] {
        assert!(reason.contains(part), "{reason}");
    }
    assert_eq!(core.sessions(), 0);
}

/// A bias is not compared on exposure, a plan of darks only is not checked,
/// and the confirmation of a start that nothing held changes nothing.
#[test]
fn what_is_not_a_mismatch_starts() {
    let bias = json!({"type": "bias", "seconds": 0.001, "count": 1, "gain": 139, "offset": 21});
    let mut lone = darks(1);
    lone["gain"] = json!(7);
    for (blocks, confirmed) in [
        (json!([lights(1), bias]), false),
        (json!([lone]), false),
        (json!([lights(1), darks(1)]), true),
    ] {
        let core = walkthrough();
        let mut more = json!({"plan": {"cooling": null, "blocks": blocks}});
        if confirmed {
            more["confirm_calibration_mismatch"] = json!(true);
        }
        let said = core.done("start", more);
        assert!(said["session"].is_string(), "{said}");
    }
}

#[test]
fn stop_works_with_an_old_run_id_and_sends_the_mount_nothing() {
    let core = start();
    core.server.ok_before_image(Duration::from_millis(300));
    let session = core.start_plan(json!([lights(8)]));
    core.until("a saved frame", |state| saved(state) >= 1);
    let old = json!({"command_id": "stop-1", "run_id": "an-old-run"});
    let answer = core.post("/api/stop", &old.to_string());
    assert_eq!(answer.status(), 200);
    let state = core.until_status("stopped");
    assert_eq!(state["pause"]["kind"], "stopped");
    // The exposure under way was finished and saved, and none followed.
    let taken = exposures(&core.server);
    assert!(taken < 8);
    assert_eq!(saved(&state), taken);
    assert_eq!(core.files(&session).len(), taken);
    thread::sleep(Duration::from_millis(600));
    assert_eq!(exposures(&core.server), taken);
    assert!(rig::commanded(&core.server, MOUNT).is_empty());
    assert!(
        rig::commanded(&core.server, CAMERA)
            .iter()
            .all(|name| name != "CCD_ABORT_EXPOSURE")
    );

    core.done("resume", json!({}));
    core.until_status("finished");
    assert_eq!(core.files(&session).len(), 8);
}

#[test]
fn a_stop_while_the_session_opens_leaves_no_exposure() {
    let core = start_with_short_camera_connect();
    // The role check waits for an answer that does not come.
    core.server.ignore_next(CAMERA, "CONNECTION");
    let plan = json!({"cooling": null, "blocks": [lights(3)]});
    let body = core.body("start", json!({"plan": plan}));
    thread::scope(|scope| {
        let start = scope.spawn(|| core.send(&body));
        core.until_status("starting");
        core.stop();
        start.join().unwrap();
    });
    let state = core.until("the end of the start", |state| {
        state["status"] != "starting" && state["status"] != "stopping"
    });
    assert_eq!(exposures(&core.server), 0, "{state:#}");
}

/// The ranges the page shows where the plan is typed (issue #462): what the
/// camera reports, and nothing before it has or once it has withdrawn it.
#[test]
fn the_state_has_the_cameras_gain_and_offset_ranges() {
    let core = start();
    let none = json!({"gain": null, "offset": null});
    assert_eq!(core.state()["camera_ranges"], none);

    core.server.set_image(dark_image());
    core.start_plan(json!([darks(1)]));
    core.until_status("paused");
    assert_eq!(
        core.state()["camera_ranges"],
        json!({"gain": {"min": 0.0, "max": 600.0}, "offset": {"min": 0.0, "max": 100.0}})
    );
    core.server.delete(CAMERA, Some("CCD_CONTROLS"));
    core.until("the ranges to go", |state| state["camera_ranges"] == none);
}

#[test]
fn the_first_event_after_reconnect_is_the_whole_state_with_unknown_and_busy() {
    let core = start();
    let before = core.state();
    assert_eq!(
        before["readings"]["camera"]["temperature_celsius"],
        json!({"state": "unknown", "why": "never_reported"})
    );

    core.server.set_image(dark_image());
    core.start_plan(json!([darks(1)]));
    core.until_status("paused");
    let mut earlier = core.events();
    earlier.next().unwrap();
    core.server.update(
        CAMERA,
        "CCD_TEMPERATURE",
        State::Busy,
        &[("CCD_TEMPERATURE_VALUE", "5")],
    );
    core.server.delete(CAMERA, Some("CCD_COOLER"));
    core.until("the readings", |state| {
        state["readings"]["camera"]["temperature_celsius"]["state"] == "busy"
            && state["readings"]["camera"]["cooler"]["state"] == "unknown"
    });
    drop(earlier);

    let state = core.state();
    let camera = &state["readings"]["camera"];
    assert_eq!(
        camera["temperature_celsius"],
        json!({"state": "busy", "last": "5.0"})
    );
    assert_eq!(
        camera["cooler"],
        json!({"state": "unknown", "why": "deleted"})
    );
    assert_eq!(camera["connection"]["state"], "settled");
    assert_eq!(
        state["readings"]["filter_wheel"]["slot"]["state"],
        "settled"
    );
    for member in [
        "version", "run_id", "revision", "status", "session", "sessions", "plan", "frames",
        "readings", "mount", "pause", "prompt", "messages",
    ] {
        assert!(!state[member].is_null(), "{member}: {state:#}");
    }
    assert_eq!(state["mount"]["connected"], false);
    // No serial is sent.
    let text = state.to_string();
    assert!(!text.contains(CAMERA_SERIAL) && !text.contains(WHEEL_SERIAL));
}

#[test]
fn every_frame_is_saved_with_one_client_never_reading_and_one_flooding() {
    let core = start();
    // Connected, asking, and never read.
    let never = core.events();
    let finished = AtomicBool::new(false);
    let run_id = core.state()["run_id"].clone();
    thread::scope(|scope| {
        // A failed wait below must still end the flood, or the scope waits for
        // it for ever.
        struct EndsTheFlood<'a>(&'a AtomicBool);
        impl Drop for EndsTheFlood<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
            }
        }
        let _ends = EndsTheFlood(&finished);
        let session = core.start_plan(json!([lights(20)]));
        let flood = scope.spawn(|| {
            let mut sent = 0_u32;
            while !finished.load(Ordering::Relaxed) {
                let kind = ["resume", "confirm", "start"][sent as usize % 3];
                let mut body = json!({
                    "command_id": format!("flood-{sent}"), "run_id": run_id, "type": kind,
                });
                if kind == "confirm" {
                    body["prompt_id"] = json!("none");
                }
                if kind == "start" {
                    body["plan"] = json!({"cooling": null, "blocks": [lights(1)]});
                }
                // Once the run ends, a start would be taken: only the other
                // two go on.
                if kind != "start" || sent < 6 {
                    let status = core.send(&body).0;
                    assert!([409, 503].contains(&status), "{status}");
                }
                sent += 1;
            }
            sent
        });
        let state = core.until_status("finished");
        finished.store(true, Ordering::Relaxed);
        assert!(flood.join().unwrap() > 20);
        assert_eq!(saved(&state), 20);
        assert_eq!(core.files(&session).len(), 20);
    });
    drop(never);
}

#[test]
fn no_endpoint_answers_without_the_token() {
    let core = start();
    core.server.ok_before_image(Duration::from_millis(200));
    core.start_plan(json!([lights(10)]));
    let body = core.body("resume", json!({})).to_string();
    for line in [
        "GET /api/events HTTP/1.1",
        "POST /api/commands HTTP/1.1",
        "POST /api/stop HTTP/1.1",
        "GET /api/stop HTTP/1.1",
        "GET /api/preview/x.png HTTP/1.1",
    ] {
        for wrong in [
            "X-Nothing: here".to_owned(),
            format!("Authorization: Bearer {}", "0".repeat(32)),
        ] {
            let answer = core.served.send(&[line, "Host: localhost", &wrong], &body);
            assert_eq!(answer.status(), 401, "{line} {wrong}");
        }
    }
    // The refused Stop stopped nothing.
    core.until_status("finished");
}

#[test]
fn a_rotated_token_ends_the_streams_of_the_old_one() {
    let core = start();
    core.server.set_image(dark_image());
    let mut events = core.events();
    events.next().unwrap();
    assert!(core.home.run(&["token", "--rotate"]).status.success());
    // A change of the state would be the next event.
    assert_eq!(core.post("/api/stop", "").status(), 401);
    let token = fs::read_to_string(core.home.support().join("token")).unwrap();
    let new = format!("Authorization: Bearer {}", token.trim());
    let answer = core
        .served
        .send(&["POST /api/stop HTTP/1.1", "Host: localhost", &new], "");
    assert_eq!(answer.status(), 200);
    assert_eq!(events.next(), None);
}

#[test]
fn a_rotated_token_ends_an_open_stream_with_no_change_of_state() {
    let core = start();
    let mut events = core.events();
    events.next().unwrap();
    assert!(core.home.run(&["token", "--rotate"]).status.success());
    // Nothing is done to the core: only the stream's own look at the token
    // can end it.
    assert_eq!(events.next(), None);
}

#[test]
fn a_change_of_who_may_read_the_token_file_is_seen_while_serving() {
    let core = start();
    let file = core.home.support().join("token");
    let probe = || {
        let head = ["GET /api/probe HTTP/1.1", "Host: localhost", &core.bearer()];
        core.served.send(&head, "").status()
    };
    assert_eq!(probe(), 404);
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(probe(), 500);
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(probe(), 404);
    if cfg!(target_os = "macos") {
        let granted = std::process::Command::new("/bin/chmod")
            .args(["+a", "everyone allow read"])
            .arg(&file)
            .status()
            .unwrap();
        assert!(granted.success());
        assert_eq!(probe(), 500);
    }
}

#[test]
fn after_a_kill_during_an_exposure_the_saved_frames_stay_and_the_rest_are_taken() {
    let core = start();
    // The second exposure goes on until the test ends it.
    core.server.hang_exposure_after(1);
    let session = core.start_plan(json!([lights(4)]));
    // Killed with one frame committed and the camera exposing the next.
    let deadline = Instant::now() + LONG;
    while exposures(&core.server) < 2 {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
    let before = core.files(&session);
    assert_eq!(before.len(), 1);
    let first = fs::read(frame_file(&core, &session, &before[0])).unwrap();
    let core = core.restart_after_kill();
    let state = core.state();
    assert_eq!(state["status"], "idle");
    assert_eq!(state["sessions"], json!([session]));

    // The exposure the killed core started goes on in the fake camera, until
    // it is over.
    core.server.update(
        CAMERA,
        "CCD_EXPOSURE",
        State::Ok,
        &[("CCD_EXPOSURE_VALUE", "0")],
    );
    core.done("resume", json!({"session": session}));
    core.done("resume", json!({}));
    // Whether the cover is on was not recorded, so it is asked.
    let state = core.until_status("paused");
    let prompt = prompt_of(&state, "uncover");
    core.done("confirm", json!({"prompt_id": prompt}));
    let state = core.until_status("finished");
    assert_eq!(saved(&state), 4);
    assert_eq!(core.files(&session).len(), 4);
    assert_eq!(
        fs::read(frame_file(&core, &session, &before[0])).unwrap(),
        first
    );
}

/// Issue #592, ADR 0099: a session opened from disk after a crash is only
/// shown. Nothing is sent to a device, no question is asked and no frame is
/// taken until Resume, and what it says Resume will do is what it does.
#[test]
fn a_session_opened_after_a_crash_only_shows_and_waits_for_resume() {
    let core = start();
    core.server.hang_exposure_after(1);
    let plan = json!({
        "cooling": {"target_celsius": -10.0, "tolerance_celsius": 1.0},
        "blocks": [lights(4)],
    });
    let said = core.done("start", json!({"plan": plan}));
    let session = said["session"].as_str().unwrap().to_owned();
    // Killed with one frame committed and the camera exposing the second.
    let deadline = Instant::now() + LONG;
    while exposures(&core.server) < 2 {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
    let core = core.restart_after_kill();
    core.server.update(
        CAMERA,
        "CCD_EXPOSURE",
        State::Ok,
        &[("CCD_EXPOSURE_VALUE", "0")],
    );
    let (taken, sent) = (exposures(&core.server), rig::commands(&core.server));
    let cooled = cooler_commands(&core);
    let files = core.files(&session);
    let journal = core.journal(&session).lines().count();

    let said = core.done("resume", json!({"session": session}));
    assert_eq!(said["session"], session, "{said}");
    let state = core.state();
    assert_eq!(state["status"], "paused", "{state:#}");
    assert_eq!(state["session"], session.as_str(), "{state:#}");
    assert_eq!(state["prompt"], Value::Null, "{state:#}");
    assert_eq!(state["pause"]["kind"], "opened", "{state:#}");
    assert_eq!(
        frame_states(&state),
        ["saved", "not_taken", "not_taken", "not_taken"]
    );
    let reason = state["pause"]["reason"].as_str().unwrap();
    let says = "capture is waiting for Resume. Resume will ask first whether the cover is off, \
                then send the cooler target of -10 \u{b0}C, then retake frame 2, then frames 3 and 4";
    assert_eq!(reason, says);
    // The interrupted step is still recorded, as reconcile does.
    assert!(core.journal(&session).lines().count() > journal);

    // Nothing is sent and nothing is taken, however long it waits.
    thread::sleep(Duration::from_millis(800));
    assert_eq!(rig::commands(&core.server), sent);
    assert_eq!(exposures(&core.server), taken);
    assert_eq!(core.files(&session), files);
    assert_eq!(core.state()["status"], "paused");

    // Resume asks about the cover first, and sends the cooler after it.
    core.done("resume", json!({}));
    let state = core.until_status("paused");
    let prompt = prompt_of(&state, "uncover").to_owned();
    assert_eq!(rig::commands(&core.server), sent);
    assert_eq!(exposures(&core.server), taken);
    core.done("confirm", json!({"prompt_id": prompt}));
    let state = core.until_status("finished");
    assert_eq!(frame_states(&state), ["saved"; 4]);
    assert_eq!(cooler_commands(&core) - cooled, 1);
    // Frame 2 again, then 3 and 4.
    assert_eq!(exposures(&core.server), taken + 3);
    assert_eq!(core.files(&session).len(), 4);
}

/// Issue #592, ADR 0099: opening a session whose camera and wheel report
/// disconnected sends them nothing, not even the connection. Resume connects
/// them and shows what a further Resume does, which then takes the frames.
#[test]
fn opening_a_session_sends_no_connection_command_to_a_disconnected_device() {
    let core = start();
    core.server.hang_exposure_after(1);
    let session = core.start_plan(json!([lights(2)]));
    let deadline = Instant::now() + LONG;
    while exposures(&core.server) < 2 {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
    let core = core.restart_after_kill();
    core.server.update(
        CAMERA,
        "CCD_EXPOSURE",
        State::Ok,
        &[("CCD_EXPOSURE_VALUE", "0")],
    );
    let off = [("CONNECT", "Off"), ("DISCONNECT", "On")];
    for device in [CAMERA, FILTER_WHEEL] {
        core.server.update(device, "CONNECTION", State::Idle, &off);
    }
    let sent = |core: &Core| {
        [CAMERA, FILTER_WHEEL].map(|device| rig::commanded(&core.server, device).len())
    };
    let (before, taken) = (sent(&core), exposures(&core.server));

    core.done("resume", json!({"session": session}));
    let state = core.state();
    assert_eq!(state["status"], "paused", "{state:#}");
    assert_eq!(state["pause"]["kind"], "opened", "{state:#}");
    assert_eq!(state["prompt"], Value::Null, "{state:#}");
    let reason = state["pause"]["reason"].as_str().unwrap();
    assert!(
        reason.contains("the camera and the filter wheel are not reported connected"),
        "{reason}"
    );
    thread::sleep(Duration::from_millis(800));
    assert_eq!(sent(&core), before);
    assert_eq!(exposures(&core.server), taken);

    // Resume connects them, and the session is shown again, still untaken.
    core.done("resume", json!({}));
    let state = core.until("the session shown", |state| {
        state["pause"]["kind"] == "opened"
            && state["pause"]["reason"]
                .as_str()
                .is_some_and(|reason| reason.contains("Resume will"))
    });
    assert_ne!(sent(&core), before);
    assert_eq!(state["status"], "paused", "{state:#}");
    assert_eq!(exposures(&core.server), taken);
    core.done("resume", json!({}));
    core.until_status("paused");
}

/// Issue #592, ADR 0099: a connected device that publishes another serial
/// than the assigned one is not disconnected by opening: nothing is sent until
/// Resume.
#[test]
fn opening_a_session_sends_nothing_to_a_connected_device_with_another_serial() {
    for device in [CAMERA, FILTER_WHEEL] {
        let core = start();
        let session = core.start_plan(json!([lights(1)]));
        core.until_status("finished");
        let core = core.restart_after_kill();
        let mut serial = core.server.property(device, "Serial Number").unwrap();
        serial.members[0].value = "EXAMPLE-OTHER-0002".to_owned();
        core.server.define(serial);
        let sent = |core: &Core| {
            [CAMERA, FILTER_WHEEL].map(|device| rig::commanded(&core.server, device).len())
        };
        let before = sent(&core);
        core.done("resume", json!({"session": session}));
        let state = core.state();
        assert_eq!(state["status"], "paused", "{device} {state:#}");
        assert_eq!(state["pause"]["kind"], "opened", "{device} {state:#}");
        thread::sleep(Duration::from_millis(500));
        assert_eq!(sent(&core), before, "{device}");
    }
}

/// Issue #592, ADR 0099: a device that is not listed when the session is
/// opened is not left to the role check, which could connect it if it
/// appeared meanwhile: it waits for Resume, and nothing is sent.
#[test]
fn opening_a_session_with_a_device_not_listed_sends_nothing() {
    let core = start_with_short_camera_connect();
    let session = core.start_plan(json!([lights(1)]));
    core.until_status("finished");
    let core = core.restart_after_kill();
    core.server.delete(CAMERA, Some("CONNECTION"));
    let sent = |core: &Core| {
        [CAMERA, FILTER_WHEEL].map(|device| rig::commanded(&core.server, device).len())
    };
    let before = sent(&core);
    core.done("resume", json!({"session": session}));
    let state = core.state();
    assert_eq!(state["status"], "paused", "{state:#}");
    assert_eq!(state["pause"]["kind"], "opened", "{state:#}");
    thread::sleep(Duration::from_millis(500));
    assert_eq!(sent(&core), before);
}

/// Issue #592: a Stop while a session waits with devices not connected leaves
/// Resume working.
#[test]
fn a_stop_after_opening_with_devices_disconnected_leaves_resume_working() {
    let core = start();
    let session = core.start_plan(json!([lights(1)]));
    core.until_status("finished");
    let core = core.restart_after_kill();
    let off = [("CONNECT", "Off"), ("DISCONNECT", "On")];
    for device in [CAMERA, FILTER_WHEEL] {
        core.server.update(device, "CONNECTION", State::Idle, &off);
    }
    core.done("resume", json!({"session": session}));
    core.stop();
    core.until_status("stopped");
    core.done("resume", json!({}));
    let state = core.until("the session shown", |state| {
        state["pause"]["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("Resume will"))
    });
    assert_eq!(state["session"], session.as_str(), "{state:#}");
}

/// Issue #592, ADR 0099: a session with every frame saved is opened and
/// shown too, and says that Resume takes no frame.
#[test]
fn resume_of_a_session_with_nothing_left_says_so_and_takes_no_frame() {
    let core = start();
    let session = core.start_plan(json!([lights(1)]));
    core.until_status("finished");
    let core = core.restart_after_kill();
    let taken = exposures(&core.server);
    core.done("resume", json!({"session": session}));
    let state = core.state();
    assert_eq!(state["status"], "paused", "{state:#}");
    let reason = state["pause"]["reason"].as_str().unwrap();
    assert!(
        reason.ends_with("Resume will take no frame: none is left to take"),
        "{reason}"
    );
    assert_eq!(exposures(&core.server), taken);
}

/// The cooler targets the fake camera has been sent.
fn cooler_commands(core: &Core) -> usize {
    let received = core.server.received();
    let cooled = received.iter().filter(|r| {
        r.element.name.starts_with("new") && r.element.attribute("name") == Some("CCD_TEMPERATURE")
    });
    cooled.count()
}

fn frame_file(core: &Core, session: &str, name: &str) -> std::path::PathBuf {
    let data = core.home.path().join("data").join(session);
    data.join("Test-Target/Green/lights").join(name)
}

#[test]
fn an_unknown_cooler_step_is_resolved_with_the_state_shown() {
    let core = start();
    core.server.set_image(dark_image());
    core.server.ignore_next(CAMERA, "CCD_TEMPERATURE");
    let plan = json!({
        "cooling": {"target_celsius": -10.0, "tolerance_celsius": 1.0},
        "blocks": [darks(1)],
    });
    let said = core.done("start", json!({"plan": plan}));
    let session = said["session"].as_str().unwrap().to_owned();
    let state = core.until_status("paused");
    let prompt = prompt_of(&state, "cover");
    core.done("confirm", json!({"prompt_id": prompt}));
    // Killed once the camera has the command, which it does not answer.
    assert!(
        core.server
            .wait_for(LONG, |received| received.iter().any(|r| {
                r.element.name.starts_with("new")
                    && r.element.attribute("name") == Some("CCD_TEMPERATURE")
            }))
    );
    let core = core.restart_after_kill();

    let said = core.done("resume", json!({"session": session}));
    assert_eq!(said["outcome"], "needs_resolution");
    let state = core.state();
    assert_eq!(state["status"], "needs_resolution");
    let prompt = prompt_of(&state, "unknown_step").to_owned();
    assert!(
        state["prompt"]["text"].as_str().unwrap().contains("camera"),
        "{state:#}"
    );
    let sent = rig::commands(&core.server);
    // Confirm does not answer it, and it stays open.
    let confirmed = core.body("confirm", json!({"prompt_id": prompt}));
    let (status, said) = core.send(&confirmed);
    assert_eq!(status, 409, "{said}");
    core.not_recorded(&session, &confirmed["command_id"]);
    // The cooler changed since it was shown: the answer is stale.
    core.server.update(
        CAMERA,
        "CCD_COOLER",
        State::Ok,
        &[("COOLER_ON", "On"), ("COOLER_OFF", "Off")],
    );
    core.until("the cooler on", |state| {
        state["readings"]["camera"]["cooler"]["value"] == "on"
    });
    let stale = core.body("resolve", json!({"prompt_id": prompt}));
    let (status, said) = core.send(&stale);
    assert_eq!(status, 409, "{said}");
    assert!(
        said["reason"].as_str().unwrap().contains("changed"),
        "{said}"
    );
    core.not_recorded(&session, &stale["command_id"]);
    let prompt = prompt_of(&core.state(), "unknown_step").to_owned();
    core.answer("resolve", "unknown_step", json!({}));
    let record = core.answers(&session).pop().unwrap();
    let camera = &record["readings"]["camera"];
    assert_eq!(camera["cooler"]["value"], "on", "{record:#}");
    let (status, said) = core.command("resolve", json!({"prompt_id": prompt}));
    assert_eq!(status, 409, "{said}");
    // Deciding sends nothing.
    assert_eq!(rig::commands(&core.server), sent);
    assert!(core.journal(&session).contains("operator_resolved"));

    core.done("resume", json!({"session": session}));
    core.done("resume", json!({}));
    let state = core.until_status("paused");
    let prompt = prompt_of(&state, "cover");
    core.done("confirm", json!({"prompt_id": prompt}));
    core.until_status("finished");
}

#[test]
fn an_unknown_filter_move_is_resolved_before_the_session_goes_on() {
    let core = start();
    core.server.ignore_next(FILTER_WHEEL, "FILTER_SLOT");
    let session = core.start_plan(json!([lights(1)]));
    assert!(
        core.server
            .wait_for(LONG, |received| received.iter().any(|r| {
                r.element.name.starts_with("new")
                    && r.element.attribute("name") == Some("FILTER_SLOT")
            }))
    );
    let core = core.restart_after_kill();

    core.done("resume", json!({"session": session}));
    let state = core.state();
    prompt_of(&state, "unknown_step");
    // The wheel's slot as read now, and the steps that wait.
    let text = state["prompt"]["text"].as_str().unwrap();
    assert!(text.contains("Wheel now: slot 1 (Red)."), "{text}");
    let steps = state["unknown_steps"].as_array().unwrap();
    assert_eq!(steps.len(), 1, "{state:#}");
    let command = steps[0]["command"].as_str().unwrap();
    assert!(command.starts_with("select filter slot "), "{command}");
    assert_eq!(exposures(&core.server), 0);
    core.lose_the_temperature();
    core.answer("resolve", "unknown_step", json!({}));
    let record = core.answers(&session).pop().unwrap();
    let camera = &record["readings"]["camera"];
    assert_eq!(
        camera["temperature_celsius"]["state"], "unknown",
        "{record:#}"
    );
    assert_eq!(core.state()["unknown_steps"], json!([]));
    core.done("resume", json!({"session": session}));
    core.done("resume", json!({}));
    let state = core.until_status("paused");
    let prompt = prompt_of(&state, "uncover");
    core.done("confirm", json!({"prompt_id": prompt}));
    core.until_status("finished");
    assert_eq!(core.files(&session).len(), 1);
}

#[test]
fn a_finding_is_resolved_and_the_frame_taken_again_only_on_request() {
    let core = start();
    let session = core.start_plan(json!([lights(1)]));
    core.until_status("finished");
    let name = core.files(&session).remove(0);
    let core = core.restart_after_kill();
    fs::remove_file(frame_file(&core, &session, &name)).unwrap();

    core.done("resume", json!({"session": session}));
    let state = core.state();
    prompt_of(&state, "finding");
    assert_eq!(frame_states(&state), ["needs_attention"]);
    core.answer("resolve", "finding", json!({}));
    // Nothing is connected to decide on a finding.
    let record = core.answers(&session).pop().unwrap();
    let temperature = &record["readings"]["camera"]["temperature_celsius"];
    assert_eq!(
        *temperature,
        json!({"state": "unknown", "why": "never_reported"})
    );
    core.done("resume", json!({"session": session}));
    core.done("resume", json!({}));
    let state = core.until_status("paused");
    let prompt = prompt_of(&state, "retake");
    let frame = state["prompt"]["frames"][0].clone();
    assert_eq!(exposures(&core.server), 1);
    let unnamed = core.body("resolve", json!({"prompt_id": prompt}));
    let (status, said) = core.send(&unnamed);
    assert_eq!(status, 409, "{said}");
    core.not_recorded(&session, &unnamed["command_id"]);
    core.lose_the_temperature();
    core.answer("resolve", "retake", json!({"frame": frame}));
    let state = core.until_status("paused");
    // The cover's state is not known after a restart.
    prompt_of(&state, "uncover");
    core.answer("confirm", "uncover", json!({}));
    core.until_status("finished");
    let answers = core.answers(&session);
    assert_eq!(prompts(&answers), ["finding", "retake", "uncover"]);
    // The frame the operator chose to take again (issue #416).
    assert_eq!(answers[1]["choice"], json!({ "retake_frame": frame }));
    // Listed with it, and nothing for an answer with no choice.
    let state = listed(&core, &session);
    let chosen = format!("frame to take again {}", frame.as_str().unwrap());
    assert_eq!(state["answers"][1]["choice"], chosen.as_str(), "{state:#}");
    assert_eq!(state["answers"][2]["choice"], Value::Null, "{state:#}");
    // Opening the session again says the latest, with its choice.
    let before = state["answers"].clone();
    let core = core.restart_after_kill();
    core.done("resume", json!({ "session": session }));
    let state = core.until("the whole list", |state| state["answers"] == before);
    assert_eq!(state["answers"][1]["choice"], chosen.as_str(), "{state:#}");
    for record in answers {
        let temperature = &record["readings"]["camera"]["temperature_celsius"];
        assert_eq!(temperature["state"], "unknown", "{record:#}");
    }
    assert_eq!(core.files(&session), [name]);
}

/// A quiet stream still says something the page can see, so that a network that
/// drops silently shows as a stale view.
#[test]
fn a_quiet_stream_sends_a_named_heartbeat_the_page_can_hear() {
    use std::io::Read;

    let (home, server) = (TempHome::new(), fake());
    home.configure(&configuration(&home, &server));
    let mut running = postvorta::start(home.path(), None).unwrap();
    let limits = postvorta::Limits {
        heartbeat: Duration::from_millis(100),
        ..postvorta::Limits::default()
    };
    let serving = running.listen().unwrap().with_limits(limits);
    let address = serving.address();
    thread::spawn(move || serving.run());
    let token = fs::read_to_string(home.support().join("token")).unwrap();
    let mut stream = TcpStream::connect(address).unwrap();
    stream.set_read_timeout(Some(LONG)).unwrap();
    let request = format!(
        "GET /api/events HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {}\r\n\r\n",
        token.trim()
    );
    stream.write_all(request.as_bytes()).unwrap();
    let mut said = String::new();
    let mut chunk = [0u8; 4096];
    while said.matches("event: alive\n").count() < 2 {
        let n = stream.read(&mut chunk).unwrap();
        assert_ne!(n, 0, "the stream ended: {said}");
        said.push_str(&String::from_utf8_lossy(&chunk[..n]));
    }
    assert!(said.contains("event: alive\ndata:"), "{said}");
}

#[test]
fn idle_and_slow_connections_are_closed_and_streams_are_counted() {
    use std::io::Read;

    let (home, server) = (TempHome::new(), fake());
    home.configure(&configuration(&home, &server));
    let mut running = postvorta::start(home.path(), None).unwrap();
    let limits = postvorta::Limits {
        streams: 1,
        head: Duration::from_millis(300),
        body: Duration::from_millis(300),
        ..postvorta::Limits::default()
    };
    let serving = running.listen().unwrap().with_limits(limits);
    let address = serving.address();
    thread::spawn(move || serving.run());
    let token = Arc::new(fs::read_to_string(home.support().join("token")).unwrap());
    let open = |request: &str| {
        let mut stream = TcpStream::connect(address).unwrap();
        stream.set_read_timeout(Some(LONG)).unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        stream
    };
    let authorized = format!(
        "Host: localhost\r\nAuthorization: Bearer {}\r\n",
        token.trim()
    );
    let all = |mut stream: TcpStream| {
        let mut said = String::new();
        stream.read_to_string(&mut said).unwrap();
        said
    };

    // Nothing sent, and a head that never ends.
    assert!(all(open("")).is_empty());
    all(open("GET /api/events HTTP/1.1\r\nHost: "));
    // A body that never comes.
    let slow = format!("POST /api/commands HTTP/1.1\r\n{authorized}Content-Length: 5\r\n\r\n");
    assert!(all(open(&slow)).starts_with("HTTP/1.1 408"));

    // A stream outlives the head's limit, and a second one is refused.
    let events = format!("GET /api/events HTTP/1.1\r\n{authorized}\r\n");
    let mut first = Events(BufReader::new(open(&events)));
    first.next().unwrap();
    let mut second = BufReader::new(open(&events));
    let mut status = String::new();
    second.read_line(&mut status).unwrap();
    assert!(status.starts_with("HTTP/1.1 503"), "{status}");
    thread::sleep(Duration::from_millis(600));
    let stop = format!("POST /api/stop HTTP/1.1\r\n{authorized}Content-Length: 0\r\n\r\n");
    let mut stopping = BufReader::new(open(&stop));
    let mut status = String::new();
    stopping.read_line(&mut status).unwrap();
    assert!(status.starts_with("HTTP/1.1 200"), "{status}");
    let state = first.next().unwrap();
    assert_eq!(state["messages"].as_array().unwrap().len(), 1);
}

#[test]
fn a_signal_to_quit_ends_it_after_its_journal_is_written() {
    for signal in ["INT", "TERM"] {
        let core = start();
        let session = core.start_plan(json!([lights(1)]));
        core.until_status("finished");
        let journal = core.journal(&session);
        let Core { served, home, .. } = core;
        let (status, said) = served.quit(signal);
        // Not ended by the signal itself, which would give no code.
        assert_eq!(status.code(), Some(0), "{signal}: {said}");
        let log = fs::read_to_string(home.logs().join("postvorta.log")).unwrap();
        assert!(log.contains("stopped: asked to by a signal"), "{log}");
        assert!(!log.contains("not written"), "{log}");
        let path = home
            .path()
            .join("data")
            .join(&session)
            .join("journal.jsonl");
        assert_eq!(fs::read_to_string(path).unwrap(), journal);
    }
}

#[test]
fn the_mount_is_not_confirmed_with_no_mount_configured() {
    let core = start();
    let (status, said) = core.command("mount", json!({}));
    assert_eq!(status, 409, "{said}");
    assert!(
        said["reason"].as_str().unwrap().contains("no mount"),
        "{said}"
    );
    let state = core.state();
    assert!(state["prompt"].is_null(), "{state:#}");
}

/// The journal's records as JSON.
fn records(journal: &str) -> Vec<Value> {
    journal
        .lines()
        // Each line is a checksum and a space, then the JSON.
        .map(|line| serde_json::from_str(&line[9..]).unwrap())
        .collect()
}

/// The longest a signal may take to end the core with work under way.
const QUIT_BOUND: Duration = Duration::from_secs(20);

#[test]
fn a_signal_during_a_frame_commit_ends_the_core_after_the_frame_is_saved() {
    let server = fake();
    // The image stops after 1,500 bytes of its message, and goes on 2 s later.
    server.slow_next_blob(1500, Duration::from_secs(2));
    let core = Core::start_with(server, configuration);
    let session = core.start_plan(json!([lights(1)]));
    let path = core.home.path().join("data").join(&session);
    // The delivery has begun when its temporary file is there.
    let from = Instant::now();
    while !path.join("Test-Target").exists() {
        assert!(from.elapsed() < QUIT_BOUND, "no delivery");
        thread::sleep(Duration::from_millis(5));
    }
    let Core { served, home, .. } = core;
    let sent = Instant::now();
    let (status, said) = served.quit("TERM");
    let took = sent.elapsed();
    assert_eq!(status.code(), Some(0), "{said}");
    assert!(took < QUIT_BOUND, "{took:?}");
    let journal = fs::read_to_string(path.join("journal.jsonl")).unwrap();
    let kinds: Vec<String> = records(&journal)
        .iter()
        .map(|record| record["type"].as_str().unwrap().to_owned())
        .collect();
    assert!(kinds.contains(&"commit_intent".to_owned()), "{kinds:?}");
    assert!(kinds.contains(&"frame_saved".to_owned()), "{kinds:?}");
    let log = fs::read_to_string(home.logs().join("postvorta.log")).unwrap();
    assert!(!log.contains("work under way"), "{log}");
    let saved: Vec<_> = walk_fits(&path);
    assert_eq!(saved.len(), 1, "{saved:?}");
}

fn walk_fits(folder: &std::path::Path) -> Vec<String> {
    let mut found = Vec::new();
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(walk_fits(&path));
        } else if path.extension().is_some_and(|e| e == "fits") {
            found.push(path.file_name().unwrap().to_string_lossy().into_owned());
        }
    }
    found
}

#[test]
fn closing_the_terminal_takes_the_path_of_a_signal_to_quit() {
    let core = start();
    let session = core.start_plan(json!([lights(1)]));
    core.until_status("finished");
    let journal = core.journal(&session);
    let Core {
        mut served, home, ..
    } = core;
    // The terminal is gone: nothing can be written to the output.
    served.close_output();
    let (status, _) = served.quit_unread("HUP");
    assert_eq!(status.code(), Some(0));
    let log = fs::read_to_string(home.logs().join("postvorta.log")).unwrap();
    assert!(log.contains("stopped: asked to by a signal"), "{log}");
    assert!(!log.contains("not written"), "{log}");
    let path = home
        .path()
        .join("data")
        .join(&session)
        .join("journal.jsonl");
    assert_eq!(fs::read_to_string(path).unwrap(), journal);
}

const PLANNED_AGAIN: &str = "lights skipped earlier are planned again";

/// How many of the published messages hold `text`.
fn said_times(state: &Value, text: &str) -> usize {
    state["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["text"].as_str().unwrap().contains(text))
        .count()
}

#[test]
fn the_operator_skips_the_lights_and_the_session_finishes_without_them() {
    let core = start();
    let (status, said) = core.command("skip_lights", json!({"session": "none"}));
    assert_eq!(status, 400, "{said}");
    core.server.set_image(dark_image());
    let session = core.start_plan(json!([darks(1), lights(2)]));
    let state = core.until_status("paused");
    assert_eq!(state["lights_to_skip"], 2, "{state:#}");
    let cover = prompt_of(&state, "cover").to_owned();

    // Only the open session's lights are skipped.
    let other = "s20260101T000000Z-000000";
    let (status, said) = core.command("skip_lights", json!({"session": other}));
    assert_eq!(status, 409, "{said}");
    assert_eq!(frame_states(&core.state())[1], "not_taken");

    let body = core.body("skip_lights", json!({"session": session}));
    let (status, said) = core.send(&body);
    assert_eq!(status, 200, "{said}");
    assert_eq!(said["skipped"], 2, "{said}");
    let state = core.state();
    // The journal says which lights were not to be taken, and by whose word.
    let record = &core.skips(&session, 1)[0];
    assert_eq!(record["v"], 12, "{record:#}");
    assert_eq!(record["command_id"], body["command_id"], "{record:#}");
    let lights = json!([state["frames"][1]["id"], state["frames"][2]["id"]]);
    assert_eq!(record["frames"], lights, "{record:#}");
    assert_eq!(frame_states(&state), ["not_taken", "skipped", "skipped"]);
    assert_eq!(state["lights_to_skip"], 0, "{state:#}");
    // Nothing runs for it, and the darks still wait for their cover.
    assert_eq!(state["status"], "paused");
    assert_eq!(state["pause"], Value::Null, "{state:#}");
    assert_eq!(exposures(&core.server), 0);
    let (status, said) = core.command("skip_lights", json!({"session": session}));
    assert_eq!(status, 409, "{said}");

    core.done("confirm", json!({"prompt_id": cover}));
    let state = core.until_status("finished");
    assert_eq!(frame_states(&state), ["saved", "skipped", "skipped"]);
    assert_eq!(exposures(&core.server), 1);
    let messages = state["messages"].to_string();
    assert!(messages.contains("2 skipped lights"), "{messages}");
    assert!(
        !messages.contains("every planned frame is saved"),
        "{messages}"
    );

    // Opened again, the session has its lights back. The question about them
    // is withdrawn by skipping them once more.
    assert!(!messages.contains(PLANNED_AGAIN), "{messages}");
    core.done("resume", json!({"session": session}));
    let state = core.until_status("paused");
    assert_eq!(frame_states(&state), ["saved", "not_taken", "not_taken"]);
    let again = format!("{PLANNED_AGAIN}: 2");
    assert!(said_times(&state, &again) == 1, "{state:#}");
    // Opened only: no question of the cover is asked before Resume.
    assert_eq!(state["prompt"], Value::Null, "{state:#}");
    assert_eq!(state["pause"]["kind"], "skipped_lights", "{state:#}");
    core.done("skip_lights", json!({"session": session}));
    assert_eq!(core.state()["prompt"], Value::Null);
    core.done("resume", json!({}));
    core.until_status("finished");
    assert_eq!(exposures(&core.server), 1);
    // One record for each skip taken, none for one refused.
    let skips = core.skips(&session, 2);
    assert_eq!(skips[0]["frames"], skips[1]["frames"], "{skips:#?}");
}

#[test]
fn after_a_restart_the_operator_is_told_of_skipped_lights_until_they_are_saved() {
    let core = start();
    core.server.set_image(dark_image());
    let session = core.start_plan(json!([darks(1), lights(2)]));
    let state = core.until_status("paused");
    let cover = prompt_of(&state, "cover").to_owned();
    core.done("skip_lights", json!({"session": session}));
    core.done("confirm", json!({"prompt_id": cover}));
    core.until_status("finished");
    core.skips(&session, 1);

    let core = core.restart_after_kill();
    core.done("resume", json!({"session": session}));
    let state = core.until_status("paused");
    assert_eq!(frame_states(&state), ["saved", "not_taken", "not_taken"]);
    let again = format!("{PLANNED_AGAIN}: 2");
    assert_eq!(said_times(&state, &again), 1, "{state:#}");
    // Taken after all, they are no longer news. The cover is asked after
    // Resume, not on opening.
    assert_eq!(state["prompt"], Value::Null, "{state:#}");
    core.done("resume", json!({}));
    let state = core.until_status("paused");
    let uncover = prompt_of(&state, "uncover").to_owned();
    core.server.set_image(delivery());
    core.done("confirm", json!({"prompt_id": uncover}));
    let state = core.until_status("finished");
    assert_eq!(frame_states(&state), ["saved", "saved", "saved"]);

    let core = core.restart_after_kill();
    core.done("resume", json!({"session": session}));
    core.done("resume", json!({}));
    let state = core.until_status("finished");
    assert_eq!(said_times(&state, PLANNED_AGAIN), 0, "{state:#}");
}

/// A session of lights alone with `lights` left to take, whose operator has
/// confirmed once that the cover is off, and so is not asked again.
fn stopped_lights_with_the_cover_off(core: &Core) -> String {
    // The image comes late enough for a Stop to find its exposure under way.
    core.server.ok_before_image(Duration::from_millis(500));
    let session = core.start_plan(json!([lights(4)]));
    core.stop();
    core.until_status("stopped");
    core.done("resume", json!({"session": session}));
    core.done("resume", json!({}));
    let uncover = prompt_of(&core.until_status("paused"), "uncover").to_owned();
    core.done("confirm", json!({"prompt_id": uncover}));
    core.stop();
    core.until_status("stopped");
    session
}

/// Opens `session`, whose skipped lights are then held for Resume, and
/// gives the state and how many they are. The skip's record is written after
/// its reply (ADR 0067), so this waits for the `recorded` skips first.
fn held(core: &Core, session: &str, recorded: usize) -> (Value, usize) {
    let (taken, skips) = (exposures(&core.server), core.skips(session, recorded));
    let said = core.done("resume", json!({"session": session}));
    assert_eq!(said["session"], session, "{said}");
    let state = core.state();
    assert_eq!(state["status"], "paused", "{state:#}");
    assert_eq!(state["prompt"], Value::Null, "{state:#}");
    assert_eq!(state["pause"]["kind"], "skipped_lights", "{state:#}");
    let count = state["lights_to_skip"].as_u64().unwrap() as usize;
    assert!(count > 0, "{state:#}");
    let reason = state["pause"]["reason"].as_str().unwrap();
    assert!(reason.contains("waiting for Resume"), "{reason}");
    assert!(
        reason.contains(&format!("{PLANNED_AGAIN}: {count}")),
        "{reason}"
    );
    // Nothing is sent while it is held.
    let sent = device_commands(core);
    thread::sleep(Duration::from_millis(500));
    assert_eq!(device_commands(core), sent);
    assert_eq!(exposures(&core.server), taken);
    assert_eq!(core.records(session, "lights_skipped"), skips);
    (state, count)
}

/// Issue #445, ADR 0077: where the sequence would start at once with lights
/// skipped earlier, it opens paused, and Resume takes them. A Stop and a
/// restart meanwhile change nothing of that.
#[test]
fn skipped_lights_are_held_until_resume() {
    let core = start();
    let session = stopped_lights_with_the_cover_off(&core);
    core.done("skip_lights", json!({"session": session}));
    let (_, count) = held(&core, &session, 1);

    core.stop();
    let state = core.until_status("stopped");
    assert_eq!(state["pause"]["kind"], "skipped_lights", "{state:#}");
    let pauses = core.records(&session, "sequence_paused").len();

    let core = core.restart_after_kill();
    core.server.set_image(delivery());
    let (_, again) = held(&core, &session, 1);
    assert_eq!(again, count);
    // The sequence did not run: it has not paused.
    assert_eq!(core.records(&session, "sequence_paused").len(), pauses);
    let taken = exposures(&core.server);
    core.done("resume", json!({}));
    let state = core.until_status("finished");
    assert_eq!(frame_states(&state), ["saved"; 4]);
    assert_eq!(exposures(&core.server), taken + count);
}

/// Issue #445: Skip leaves the held lights out.
#[test]
fn held_lights_can_be_skipped_before_anything_is_taken() {
    let core = start();
    let session = stopped_lights_with_the_cover_off(&core);
    core.done("skip_lights", json!({"session": session}));
    let (_, count) = held(&core, &session, 1);
    let taken = exposures(&core.server);

    let said = core.done("skip_lights", json!({"session": session}));
    assert_eq!(said["skipped"], count, "{said}");
    let state = core.state();
    assert_eq!(state["pause"], Value::Null, "{state:#}");
    core.done("resume", json!({}));
    core.until_status("finished");
    assert_eq!(exposures(&core.server), taken);
}

/// Issue #592, ADR 0099: a session with no light skipped is held too, and
/// Resume takes what is left.
#[test]
fn a_session_with_no_skipped_light_is_held_too() {
    let core = start();
    let session = stopped_lights_with_the_cover_off(&core);
    let taken = exposures(&core.server);
    let sent = device_commands(&core);
    core.done("resume", json!({"session": session}));
    let state = core.state();
    assert_eq!(state["status"], "paused", "{state:#}");
    assert_eq!(state["pause"]["kind"], "opened", "{state:#}");
    assert_eq!(state["prompt"], Value::Null, "{state:#}");
    thread::sleep(Duration::from_millis(500));
    assert_eq!(exposures(&core.server), taken);
    assert_eq!(device_commands(&core), sent);
    core.done("resume", json!({}));
    let state = core.until_status("finished");
    assert_eq!(frame_states(&state), ["saved"; 4]);
}

/// Issue #445, #592: where the cover is asked about, the question comes after
/// Resume, not on opening.
#[test]
fn skipped_lights_are_held_and_the_question_of_the_cover_comes_after_resume() {
    let core = start();
    core.server.ok_before_image(Duration::from_millis(500));
    let session = core.start_plan(json!([lights(2)]));
    core.stop();
    core.until_status("stopped");
    core.done("skip_lights", json!({"session": session}));

    core.done("resume", json!({"session": session}));
    let state = core.state();
    assert_eq!(state["status"], "paused", "{state:#}");
    assert_eq!(state["pause"]["kind"], "skipped_lights", "{state:#}");
    assert_eq!(state["prompt"], Value::Null, "{state:#}");
    assert_eq!(said_times(&state, &format!("{PLANNED_AGAIN}: ")), 1);
    core.done("resume", json!({}));
    let state = core.until_status("paused");
    let uncover = prompt_of(&state, "uncover").to_owned();
    assert_ne!(state["pause"]["kind"], "skipped_lights", "{state:#}");
    core.done("confirm", json!({"prompt_id": uncover}));
    core.until_status("finished");
}

/// The session folders on disk.
fn folders(core: &Core) -> usize {
    fs::read_dir(core.home.path().join("data"))
        .unwrap()
        .filter(|entry| entry.as_ref().unwrap().path().is_dir())
        .count()
}

/// The commands the fake has received: INDI's elements named `new...`.
fn device_commands(core: &Core) -> usize {
    let received = core.server.received();
    let commands = received
        .iter()
        .filter(|r| r.element.name.starts_with("new"));
    commands.count()
}

/// What a start of one block is refused for.
fn refused(core: &Core, block: Value) -> String {
    let plan = json!({"plan": {"cooling": null, "blocks": [block]}});
    let (status, said) = core.command("start", plan);
    assert_eq!(status, 409, "{said}");
    said.to_string()
}

fn block_with(member: &str, value: u32) -> Value {
    let mut block = lights(1);
    block[member] = json!(value);
    block
}

/// Issue #461: a first start with the devices not yet connected is refused as
/// before, with a session left on disk. The devices stay connected, and from
/// then on a refused start leaves no folder and sends no command, in the same
/// words.
#[test]
fn a_start_refused_by_connected_devices_makes_no_session() {
    // Offset 139 is outside the fake camera's range, and it has no slot 99.
    for (member, value, why) in [
        ("offset", 139, "block 1 asks for offset 139"),
        ("filter_slot", 99, "the filter wheel has no named slot 99"),
    ] {
        let core = walkthrough();
        let first = refused(&core, block_with(member, value));
        assert!(first.contains(why), "{first}");
        assert_eq!(folders(&core), 1);
        let sent = device_commands(&core);
        assert_eq!(refused(&core, block_with(member, value)), first);
        assert_eq!(folders(&core), 1);
        assert_eq!(core.sessions(), 1);
        assert_eq!(device_commands(&core), sent);
        let state = core.state();
        assert_eq!(state["status"], "idle", "{state:#}");
        assert!(state["session"].is_null(), "{state:#}");
        // A plan the devices accept starts as ever.
        a_light_and_a_dark(&core);
        assert_eq!(folders(&core), 2);
    }
}

/// Issue #461: so does a rig with no filter wheel, from its camera alone.
#[test]
fn a_start_refused_by_a_connected_camera_with_no_wheel_makes_no_session() {
    let core = Core::start_with(fake(), |home, server| {
        let with_wheel = configuration(home, server);
        let wheel = format!("device = '{FILTER_WHEEL}'\nserial = '{WHEEL_SERIAL}'\n");
        with_wheel.replace(&wheel, "none = true\n")
    });
    let mut block = block_with("offset", 139);
    block.as_object_mut().unwrap().remove("filter_slot");
    let first = refused(&core, block.clone());
    assert!(first.contains("asks for offset 139"), "{first}");
    assert_eq!(folders(&core), 1);
    assert_eq!(refused(&core, block), first);
    assert_eq!(folders(&core), 1);
}

/// Issue #461: where a device does not report itself connected, the start goes
/// on as before and is refused once the session has connected it.
#[test]
fn a_plan_is_not_checked_early_against_a_device_that_is_not_connected() {
    for device in [CAMERA, FILTER_WHEEL] {
        let core = start();
        let first = refused(&core, block_with("offset", 139));
        let off = [("CONNECT", "Off"), ("DISCONNECT", "On")];
        core.server.update(device, "CONNECTION", State::Idle, &off);
        assert_eq!(refused(&core, block_with("offset", 139)), first);
        assert_eq!(folders(&core), 2, "{device}");
    }
}

/// Issue #461: nor against one that publishes another serial than the assigned
/// one: the session's role check says so, as before.
#[test]
fn a_plan_is_not_checked_early_against_a_device_with_another_serial() {
    for (device, role) in [(CAMERA, "camera"), (FILTER_WHEEL, "filter wheel")] {
        let core = start();
        refused(&core, block_with("offset", 139));
        let mut serial = core.server.property(device, "Serial Number").unwrap();
        serial.members[0].value = "EXAMPLE-OTHER-0002".to_owned();
        core.server.define(serial);
        let said = refused(&core, block_with("offset", 139));
        let why = format!("the {role}'s serial does not match the assigned one");
        assert!(said.contains(&why), "{said}");
        assert_eq!(folders(&core), 2);
    }
}

/// How many connections to the INDI server have sent it anything.
fn connections(core: &Core) -> usize {
    let received = core.server.received();
    let mut ids: Vec<u64> = received.iter().map(|r| r.connection).collect();
    ids.sort_unstable();
    ids.dedup();
    ids.len()
}

/// The configuration with a short wait for `absent` to be listed, and with no
/// wheel if not `wheel`. That wait is meant to expire. The other device keeps
/// the long one; `absent` itself is connected within the short one in the
/// cases that connect before it is removed.
fn short_connect(home: &TempHome, server: &FakeIndiServer, absent: &str, wheel: bool) -> String {
    let key = if absent == CAMERA {
        "camera_connect_seconds"
    } else {
        "wheel_connect_seconds"
    };
    let long = format!("{key} = 60\n");
    let config = configuration(home, server);
    assert!(config.contains(&long), "{config}");
    let config = config.replace(&long, &format!("{key} = 5\n"));
    let assigned = format!("device = '{FILTER_WHEEL}'\nserial = '{WHEEL_SERIAL}'\n");
    if wheel {
        config
    } else {
        config.replace(&assigned, "none = true\n")
    }
}

/// Issues #471 and #476: a device the server does not list is waited for once,
/// and the start is refused in the role check's words, with no session folder,
/// no command and one connection to the server.
#[test]
fn a_device_the_server_does_not_list_leaves_no_session() {
    for (device, role, wheel) in [
        (CAMERA, "camera", true),
        (FILTER_WHEEL, "filter wheel", true),
        (CAMERA, "camera", false),
    ] {
        // On a first start no device is connected yet; later both are.
        for connected in [false, true] {
            let core = Core::start_with(fake(), |home, server| {
                short_connect(home, server, device, wheel)
            });
            let mut block = block_with("offset", 139);
            if !wheel {
                block.as_object_mut().unwrap().remove("filter_slot");
            }
            if connected {
                refused(&core, block.clone());
            }
            core.server.remove_device(device);
            let (before, sent) = (folders(&core), device_commands(&core));
            let connections_before = connections(&core);
            let said = refused(&core, block);
            let why = format!("the {role} is not listed by the INDI server");
            assert!(said.contains(&why), "{said}");
            assert_eq!(
                connections(&core),
                connections_before + 1,
                "{role}, wheel: {wheel}, connected: {connected}"
            );
            assert_eq!(folders(&core), before);
            assert_eq!(device_commands(&core), sent);
            let state = core.state();
            assert_eq!(state["status"], "idle", "{state:#}");
            assert!(state["session"].is_null(), "{state:#}");
        }
    }
}

/// The state's `answers` once they are the journal's `operator_answered`
/// records of `session`, in the journal's order (issue #417).
fn listed(core: &Core, session: &str) -> Value {
    let records = core.answers(session);
    let state = core.until("every recorded answer", |state| {
        state["answers"].as_array().map(Vec::len) == Some(records.len())
    });
    let shown = state["answers"].as_array().unwrap();
    for (shown, record) in shown.iter().zip(&records) {
        assert_eq!(shown["at"], record["at"], "{state:#}");
        assert_eq!(shown["prompt"], record["prompt"], "{state:#}");
        let readings = shown["readings"].as_str().unwrap();
        assert!(readings.contains("camera: connection"), "{readings}");
    }
    state
}

#[test]
fn the_state_lists_every_recorded_answer_of_the_open_session_also_when_reopened() {
    let core = start();
    assert_eq!(core.state()["answers"], json!([]));
    core.server.set_image(dark_image());
    let session = core.start_plan(json!([darks(1)]));
    core.until("the first question", |state| {
        state["prompt"]["kind"] == "cover"
    });
    core.server.add_filter_wheel("Another Wheel");
    // The event is looked at when the sequence next runs.
    thread::sleep(Duration::from_millis(200));
    core.answer("confirm", "cover", json!({}));
    core.until("the second question", |state| {
        state["prompt"]["kind"] == "devices_changed"
    });
    listed(&core, &session);

    // A refused answer is not in the list, as it is not in the journal.
    let refused = core.body("confirm", json!({"prompt_id": "answered"}));
    let (status, said) = core.send(&refused);
    assert_eq!(status, 409, "{said}");

    core.answer("confirm", "devices_changed", json!({}));
    core.until_status("finished");
    let state = listed(&core, &session);
    assert_eq!(state["answers"].as_array().unwrap().len(), 2);
    let before = state["answers"].clone();

    let core = core.restart_after_kill();
    assert_eq!(core.state()["answers"], json!([]));
    core.done("resume", json!({"session": session}));
    let state = core.until("the whole list", |state| state["answers"] == before);
    assert_eq!(state["session"], session.as_str());

    // Another session lists its own alone.
    core.server.set_image(dark_image());
    let other = core.start_plan(json!([darks(1)]));
    core.answer("confirm", "cover", json!({}));
    core.until_status("finished");
    let state = listed(&core, &other);
    assert_eq!(state["answers"].as_array().unwrap().len(), 1);
}

#[test]
fn a_session_that_waits_for_a_decision_lists_the_answers_with_it() {
    let core = start();
    let session = core.start_plan(json!([lights(2)]));
    core.until_status("finished");
    let names = core.files(&session);
    let core = core.restart_after_kill();
    for name in &names {
        fs::remove_file(frame_file(&core, &session, name)).unwrap();
    }

    core.done("resume", json!({"session": session}));
    prompt_of(&core.state(), "finding");
    core.answer("resolve", "finding", json!({}));
    // The second finding still stops the session.
    assert_eq!(core.state()["status"], "needs_resolution");
    listed(&core, &session);
    let core = core.restart_after_kill();
    core.done("resume", json!({"session": session}));
    assert_eq!(core.state()["status"], "needs_resolution");
    listed(&core, &session);
}
