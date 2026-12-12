//! Keeping the Mac awake (ADR 0035; docs/07-architecture.md, section 9): the
//! binary runs a stand-in for `caffeinate` while a session is active or
//! paused. That it also runs for the tracking cutoff is in `api_mount.rs`.
//!
//! The stand-in shows what is started and when it ends. It prevents no sleep:
//! what macOS does is a bench check.

mod common;
mod core_client;
mod rig;

use std::fs;
use std::process::Command;
use std::thread;
use std::time::Duration;

use common::TempHome;
use core_client::*;
use postvorta_testkit::indi::{CAMERA, FILTER_WHEEL, FakeIndiServer};
use rig::{CAMERA_SERIAL, WHEEL_SERIAL, dark_of, delivery, fake};
use serde_json::{Value, json};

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

/// A core whose camera delivers darks, so that a plan of one stays paused at
/// the prompt to cover the telescope.
fn start() -> Core {
    let server = fake();
    server.set_image(dark_of(delivery()));
    Core::start_with(server, configuration)
}

fn darks() -> Value {
    json!([{"type": "dark", "seconds": 0.05, "count": 1, "gain": 139, "offset": 21}])
}

fn documented(core: &Core) -> String {
    format!("-i -s -w {}", core.served.pid())
}

#[test]
fn it_runs_with_the_documented_arguments_while_the_session_is_paused_and_ends_with_it() {
    let core = start();
    let state = core.state();
    assert_eq!(
        state["keep_awake"],
        json!({"state": "off", "alert": null}),
        "{state:#}"
    );
    thread::sleep(Duration::from_millis(300));
    assert_eq!(runs(&core), []);

    core.start_plan(darks());
    let state = core.until_status("paused");
    let prompt = prompt_of(&state, "cover").to_owned();
    let (pid, arguments) = run(&core, 0);
    assert_eq!(arguments, documented(&core));
    let state = until_awake(&core, "running");
    assert_eq!(state["keep_awake"]["alert"], Value::Null);

    // A Stop pauses the session; it does not end it.
    core.stop();
    core.until_status("stopped");
    thread::sleep(Duration::from_millis(300));
    assert!(alive(pid));
    assert_eq!(core.state()["keep_awake"]["state"], "running");

    core.done("resume", json!({}));
    let state = core.until_status("paused");
    assert_ne!(prompt_of(&state, "cover"), prompt);
    core.done("confirm", json!({"prompt_id": state["prompt"]["id"]}));
    core.until_status("finished");
    until_awake(&core, "off");
    until_gone(pid);
    assert_eq!(runs(&core).len(), 1);
}

#[test]
fn it_runs_while_a_session_opens_and_ends_if_the_session_does_not_open() {
    let core = start_with_short_camera_connect();
    // The role check waits for an answer that does not come.
    core.server.ignore_next(CAMERA, "CONNECTION");
    let body = core.body(
        "start",
        json!({"plan": {"cooling": null, "blocks": darks()}}),
    );
    let pid = thread::scope(|scope| {
        let sent = scope.spawn(|| core.send(&body));
        core.until_status("starting");
        let (pid, _) = run(&core, 0);
        assert!(alive(pid));
        assert_eq!(sent.join().unwrap().0, 409);
        pid
    });
    core.until_status("idle");
    until_awake(&core, "off");
    until_gone(pid);
}

#[test]
fn another_session_has_its_own_and_one_that_waits_for_decisions_has_one() {
    let core = start();
    let session = core.start_plan(darks());
    let state = core.until_status("paused");
    let (first, _) = run(&core, 0);
    core.done("confirm", json!({"prompt_id": state["prompt"]["id"]}));
    core.until_status("finished");
    until_gone(first);

    // Its only frame is gone: opening the session stops for the operator.
    let name = core.files(&session).remove(0);
    let core = core.restart_after_kill();
    let folder = core.home.path().join("data").join(&session);
    let file = find(&folder, &name);
    fs::remove_file(file).unwrap();
    core.done("resume", json!({"session": session}));
    core.until_status("needs_resolution");
    until_awake(&core, "running");
    let (second, arguments) = run(&core, 1);
    assert_eq!(arguments, documented(&core));

    core.start_plan(darks());
    core.until_status("paused");
    let (third, _) = run(&core, 2);
    until_gone(second);
    assert!(alive(third));
}

fn find(folder: &std::path::Path, name: &str) -> std::path::PathBuf {
    let mut folders = vec![folder.to_owned()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else if path.file_name().unwrap() == name {
                return path;
            }
        }
    }
    panic!("no {name}");
}

fn said_not_kept(state: &Value, why: &str) {
    let alert = state["keep_awake"]["alert"].as_str().unwrap();
    assert!(alert.contains("not being kept awake"), "{alert}");
    assert!(alert.contains(why), "{alert}");
}

#[test]
fn a_failure_to_start_is_said_and_the_session_goes_on() {
    let core = Core::start_with(fake(), |home, server| {
        let missing = home.path().join("no-such-program");
        format!(
            "{}[keep_awake]\npath = '{}'\n",
            configuration(home, server),
            missing.display()
        )
    });
    core.start_plan(
        json!([{"type": "light", "target": "Test Target", "filter_slot": 2,
        "seconds": 0.05, "count": 1, "gain": 139, "offset": 21}]),
    );
    let state = core.until_status("finished");
    assert_eq!(saved(&state), 1);
    // The session is over, so there is nothing to keep it awake for.
    until_awake(&core, "off");

    core.server.set_image(dark_of(delivery()));
    core.start_plan(darks());
    core.until_status("paused");
    let state = until_awake(&core, "not_kept");
    said_not_kept(&state, "could not be started");
}

#[test]
fn an_early_exit_is_said_and_it_is_not_started_again_before_the_interval() {
    let core = start();
    fs::write(core.home.keep_awake().join("exit-now"), "").unwrap();
    core.start_plan(darks());
    core.until_status("paused");
    let state = until_awake(&core, "not_kept");
    said_not_kept(&state, "exit status: 3");
    thread::sleep(Duration::from_millis(500));
    assert_eq!(runs(&core).len(), 1);

    // The next session tries again, and one that is killed later is said too.
    fs::remove_file(core.home.keep_awake().join("exit-now")).unwrap();
    core.start_plan(darks());
    core.until_status("paused");
    let (pid, _) = run(&core, 1);
    until_awake(&core, "running");
    let killed = Command::new("/bin/kill")
        .args(["-9", &pid.to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    let state = until_awake(&core, "not_kept");
    said_not_kept(&state, "ended early");
    assert_eq!(state["status"], "paused");
}

#[test]
fn a_child_that_outlives_a_killed_core_does_not_hold_its_locks() {
    let core = start();
    let outlive = core.home.keep_awake().join("outlive");
    fs::write(&outlive, "").unwrap();
    let session = core.start_plan(darks());
    core.until_status("paused");
    let (pid, _) = run(&core, 0);

    let core = core.restart_after_kill();
    assert!(alive(pid));
    // The data root's lock too.
    core.done("resume", json!({"session": session}));
    core.until_status("paused");
    fs::remove_file(outlive).unwrap();
    until_gone(pid);
}

fn log_has(core: &Core, what: &str) -> bool {
    core.home.log_text().contains(what)
}

#[test]
fn a_failure_to_start_is_written_to_the_log_without_the_path() {
    let core = Core::start_with(fake(), |home, server| {
        let missing = home.path().join("no-such-program");
        format!(
            "{}[keep_awake]\npath = '{}'\n",
            configuration(home, server),
            missing.display()
        )
    });
    core.server.set_image(dark_of(delivery()));
    core.start_plan(darks());
    core.until_status("paused");
    until_awake(&core, "not_kept");
    let log = core.home.log_text();
    assert!(
        log.contains(
            "the Mac is not kept awake: caffeinate could not be started: entity not found"
        ),
        "{log}"
    );
    assert!(!log.contains("no-such-program"), "{log}");
}

#[test]
fn an_early_exit_is_written_to_the_log() {
    let core = start();
    fs::write(core.home.keep_awake().join("exit-now"), "").unwrap();
    core.start_plan(darks());
    core.until_status("paused");
    until_awake(&core, "not_kept");
    let log = core.home.log_text();
    assert!(
        log.contains("the Mac is not kept awake: caffeinate ended early (exit status: 3)"),
        "{log}"
    );
}

#[test]
fn a_child_that_keeps_running_writes_nothing_to_the_log() {
    let core = start();
    core.start_plan(darks());
    core.until_status("paused");
    until_awake(&core, "running");
    thread::sleep(Duration::from_millis(400));
    assert!(!log_has(&core, "caffeinate"), "{}", core.home.log_text());
}
