//! The preview of the last frame through the served binary (ADR 0031;
//! docs/07-architecture.md, sections 4 and 5), against the fake INDI server.
//!
//! A fake shows that the code and its assumptions agree, not how a camera
//! delivers a frame or how long a real one takes to reduce.

mod common;
mod core_client;
mod rig;

use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::time::{Duration, Instant};

use common::TempHome;
use core_client::*;
use postvorta_testkit::indi::{CAMERA, FILTER_WHEEL, FakeIndiServer};
use rig::{CAMERA_SERIAL, WHEEL_SERIAL, fake};
use serde_json::{Value, json};

fn start() -> Core {
    Core::start_with(fake(), configuration)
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

/// A GET with the answer's bytes: the head, then the body.
fn fetch(core: &Core, path: &str, token: bool) -> (String, Vec<u8>) {
    let mut request = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n");
    if token {
        request += &format!("{}\r\n", core.bearer());
    }
    request += "Connection: close\r\n\r\n";
    let mut stream = TcpStream::connect(core.served.address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream.write_all(request.as_bytes()).unwrap();
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes).unwrap();
    let split = bytes.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8_lossy(&bytes[..split]).into_owned();
    (head, bytes[split + 4..].to_vec())
}

fn all_files(folder: &Path, found: &mut Vec<String>) {
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            all_files(&path, found);
        } else {
            found.push(path.file_name().unwrap().to_string_lossy().into_owned());
        }
    }
}

#[test]
fn the_last_saved_frame_has_a_gray_preview_in_memory_and_the_frame_is_unchanged() {
    let core = start();
    let before = core.state();
    assert_eq!(before["preview"], Value::Null, "{before:#}");

    let session = core.start_plan(json!([lights(2)]));
    core.until_status("finished");
    let ids: Vec<String> = core.state()["frames"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ids.len(), 2);

    // Latest only: the picture of the second frame, not of the first.
    let state = core.until("a preview of the last frame", |state| {
        state["preview"]["frame"] == ids[1].as_str() && state["preview"]["state"] == "ready"
    });
    assert_eq!(state["preview"]["gray"], true);
    assert_eq!(state["preview"]["color_frame"], false);

    let files = core.files(&session);
    let file = core.home.path().join("data").join(&session);
    let committed: Vec<(String, Vec<u8>)> = {
        let mut names = Vec::new();
        fn frames(folder: &Path, names: &mut Vec<std::path::PathBuf>) {
            for entry in fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    frames(&path, names);
                } else if path.extension().is_some_and(|e| e == "fits") {
                    names.push(path);
                }
            }
        }
        frames(&file, &mut names);
        names
            .into_iter()
            .map(|p| (p.display().to_string(), fs::read(&p).unwrap()))
            .collect()
    };
    assert_eq!(committed.len(), files.len());

    let (head, png) = fetch(&core, &format!("/api/preview/{}.png", ids[1]), true);
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    let head = head.to_lowercase();
    assert!(head.contains("content-type: image/png"), "{head}");
    assert!(head.contains("cache-control: no-store"), "{head}");
    let mut reader = png::Decoder::new(std::io::Cursor::new(&png))
        .read_info()
        .unwrap();
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut pixels).unwrap();
    // The fake's 4×4 image is one block.
    assert_eq!((info.width, info.height), (1, 1));
    assert_eq!(info.color_type, png::ColorType::Grayscale);
    assert_eq!(info.bit_depth, png::BitDepth::Eight);

    // Held in memory: no picture was written under the data root, and each
    // frame is as it was committed.
    let mut after = Vec::new();
    all_files(&core.home.path().join("data"), &mut after);
    assert!(
        after.iter().all(|name| !name.ends_with(".png")),
        "{after:?}"
    );
    for (path, bytes) in committed {
        assert_eq!(fs::read(path).unwrap(), bytes);
    }

    // The first frame's picture is no longer held, nor is any other name.
    for path in [
        format!("/api/preview/{}.png", ids[0]),
        "/api/preview/not-a-frame.png".to_owned(),
        format!("/api/preview/{}", ids[1]),
    ] {
        let (head, _) = fetch(&core, &path, true);
        assert!(head.starts_with("HTTP/1.1 404"), "{path}: {head}");
    }
    // The route is behind the token.
    let (head, _) = fetch(&core, &format!("/api/preview/{}.png", ids[1]), false);
    assert!(head.starts_with("HTTP/1.1 401"), "{head}");
}

#[test]
fn frames_are_saved_with_no_client_asking_for_a_preview() {
    // No client asks for any picture, and every frame is still saved.
    let core = start();
    let started = Instant::now();
    core.start_plan(json!([lights(5)]));
    core.until_status("finished");
    assert!(started.elapsed() < Duration::from_secs(60));
    assert_eq!(saved(&core.state()), 5);
}

#[test]
fn a_new_session_does_not_show_the_last_frame_of_the_one_before() {
    let core = start();
    core.start_plan(json!([lights(1)]));
    core.until_status("finished");
    let first = core.until("a preview of the first session", |state| {
        state["preview"]["state"] == "ready"
    });
    let old = first["preview"]["frame"].as_str().unwrap().to_owned();
    let (head, _) = fetch(&core, &format!("/api/preview/{old}.png"), true);
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");

    // The second session is open and has saved nothing yet.
    let second = core.start_plan(json!([{"type": "light", "target": "Test Target",
        "filter_slot": 2, "seconds": 30.0, "count": 1, "gain": 139, "offset": 21}]));
    let state = core.state();
    assert_eq!(state["session"], second.as_str(), "{state:#}");
    assert_eq!(state["preview"], Value::Null, "{state:#}");
    let (head, _) = fetch(&core, &format!("/api/preview/{old}.png"), true);
    assert!(head.starts_with("HTTP/1.1 404"), "{head}");
    core.stop();
}
