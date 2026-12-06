//! The client against the fake PHD2 server, each on a free loopback port.
//! This shows that the client and the fake agree, nothing about PHD2.

use std::time::Duration;

use postvorta_model::{
    Calibration, FrameSize, GuiderControl, GuiderEvent, GuiderState, GuiderStatus, Link, Outcome,
    Reading, Settle, Why,
};
use postvorta_phd2::{Client, Control, Deadlines, Expected};
use postvorta_testkit::phd2::{FakePhd2Server, Json};
use tokio::time::{sleep, timeout};

const LONG: Duration = Duration::from_secs(10);
const SETTLE: Settle = Settle {
    pixels: 1.5,
    time_seconds: 10.0,
    timeout_seconds: 60.0,
};

fn runtime<F: Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

fn expected() -> Expected {
    Expected {
        profile: "Guide".to_string(),
        frame_size: FrameSize {
            width: 1280,
            height: 960,
        },
        camera: "ZWO ASI Camera".to_string(),
        mount: "INDI Mount [EQMod Mount]".to_string(),
    }
}

fn deadlines() -> Deadlines {
    Deadlines {
        read: Duration::from_secs(2),
        connect: Duration::from_secs(5),
    }
}

async fn open(server: &FakePhd2Server, expected: Expected) -> (Client, Control) {
    let (client, control) = Client::new(server.address(), expected, deadlines());
    client.connect(LONG).await.unwrap();
    (client, control)
}

/// Waits until the report says what the catch-up events say.
async fn caught_up(client: &Client) {
    timeout(LONG, async {
        while client.report().state.settled().is_none() {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("no AppState arrived");
    // The catch-up events that are not the state.
    while timeout(Duration::from_millis(50), client.next_event())
        .await
        .is_ok()
    {}
}

async fn event(client: &Client) -> GuiderEvent {
    timeout(LONG, client.next_event()).await.expect("no event")
}

fn sent(server: &FakePhd2Server, method: &str) -> usize {
    let all = server.received();
    all.iter().filter(|r| r.method == method).count()
}

#[track_caller]
fn refused(outcome: &Outcome) {
    assert!(matches!(outcome, Outcome::Refused(_)), "{outcome:?}");
}

#[track_caller]
fn failed(outcome: Outcome, mentions: &str) {
    match outcome {
        Outcome::Failed(why) => assert!(why.contains(mentions), "{why}"),
        other => panic!("{other:?}, not a failure mentioning {mentions}"),
    }
}

// Reading

#[test]
fn the_catch_up_events_fill_the_report() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (client, _control) = open(&server, expected()).await;
        caught_up(&client).await;
        let report = client.report();
        assert_eq!(report.state.settled(), Some(&GuiderState::Stopped));
        // Not read until asked.
        assert!(matches!(
            report.profile,
            Reading::Unknown(Why::NeverReported)
        ));
        assert!(server.received().is_empty());
    });
}

#[test]
fn refresh_reads_what_phd2_reports() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        server.change(|s| s.connected = true);
        let (client, _control) = open(&server, expected()).await;
        client.refresh().await;
        let report = client.report();
        assert_eq!(report.profile.settled().map(String::as_str), Some("Guide"));
        assert_eq!(report.equipment.settled(), Some(&Link::Connected));
        assert_eq!(report.frame_size.settled().map(|s| s.width), Some(1280));
        assert!(matches!(
            report.calibration.settled(),
            Some(Calibration::Calibrated { .. })
        ));
    });
}

#[test]
fn a_missing_camera_gives_no_frame_size() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (client, _control) = open(&server, expected()).await;
        client.refresh().await;
        let report = client.report();
        assert_eq!(report.equipment.settled(), Some(&Link::Disconnected));
        assert!(report.frame_size.settled().is_none());
        assert!(report.calibration.settled().is_none());
    });
}

#[test]
fn events_arrive_in_order_whatever_is_between_them() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (client, _control) = open(&server, expected()).await;
        caught_up(&client).await;
        server.alert("hello", "warning");
        server.send_event("SomethingNew", &[]);
        server.send_event("StarLost", &[]);
        server.send_event(
            "SettleDone",
            &[("Status", Json::Number(1.0)), ("Error", "no".into())],
        );
        assert_eq!(
            event(&client).await,
            GuiderEvent::Alert {
                kind: "warning".into(),
                message: "hello".into()
            }
        );
        assert_eq!(event(&client).await, GuiderEvent::StarLost);
        assert_eq!(
            event(&client).await,
            GuiderEvent::SettleDone {
                error: Some("no".into())
            }
        );
    });
}

#[test]
fn a_settle_result_that_cannot_be_read_is_not_a_success() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (client, _control) = open(&server, expected()).await;
        caught_up(&client).await;
        server.send_event("SettleDone", &[]);
        assert!(matches!(
            event(&client).await,
            GuiderEvent::SettleDone { error: Some(_) }
        ));
    });
}

#[test]
fn an_unknown_app_state_is_not_a_value() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (client, _control) = open(&server, expected()).await;
        caught_up(&client).await;
        server.send_event("AppState", &[("State", "Hovering".into())]);
        timeout(LONG, async {
            while client.report().state.settled().is_some() {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert!(matches!(
            client.report().state,
            Reading::Unknown(Why::Unreadable)
        ));
    });
}

#[test]
fn a_line_split_in_transit_is_one_event() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (client, _control) = open(&server, expected()).await;
        caught_up(&client).await;
        server.split_next_line(Duration::from_millis(100));
        server.alert("whole", "info");
        assert_eq!(
            event(&client).await,
            GuiderEvent::Alert {
                kind: "info".into(),
                message: "whole".into()
            }
        );
    });
}

#[test]
fn a_truncated_line_is_lost_information_and_reading_goes_on() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (client, _control) = open(&server, expected()).await;
        caught_up(&client).await;
        server.truncate_next_line(12);
        server.alert("cut short", "info");
        server.alert("after", "info");
        assert!(matches!(event(&client).await, GuiderEvent::Lost { .. }));
        assert!(matches!(
            client.report().state,
            Reading::Unknown(Why::Stale)
        ));
        // A refresh restores what the damage made unknown.
        client.refresh().await;
        assert_eq!(client.report().state.settled(), Some(&GuiderState::Stopped));
    });
}

#[test]
fn losing_the_connection_is_reported_and_nothing_is_reconnected() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (client, _control) = open(&server, expected()).await;
        caught_up(&client).await;
        server.drop_connections();
        assert!(matches!(event(&client).await, GuiderEvent::Lost { .. }));
        sleep(Duration::from_millis(200)).await;
        assert!(matches!(
            client.report().state,
            Reading::Unknown(Why::ConnectionLost)
        ));
    });
}

#[test]
fn an_absent_phd2_is_said_to_be_absent() {
    runtime(async {
        let mut server = FakePhd2Server::start().unwrap();
        server.go_away();
        let (client, _control) = Client::new(server.address(), expected(), deadlines());
        let error = client.connect(LONG).await.unwrap_err();
        assert!(error.to_string().contains("is PHD2 running"), "{error}");
    });
}

// Selecting the profile

#[test]
fn the_operator_confirms_and_the_profile_is_selected_and_checked() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        server.change(|s| s.selected = 2);
        let (client, control) = open(&server, expected()).await;
        control.confirm_connect().unwrap();
        assert_eq!(control.connect_profile("Guide").await, Outcome::Done);
        let state = server.state();
        assert!(state.connected);
        assert_eq!(state.selected, 1);
        let changes: Vec<String> = server
            .received()
            .into_iter()
            .map(|r| r.method)
            .filter(|m| m.starts_with("set_"))
            .collect();
        assert_eq!(changes, ["set_profile", "set_connected"]);
        let report = client.report();
        assert_eq!(report.profile.settled().map(String::as_str), Some("Guide"));
        assert_eq!(report.equipment.settled(), Some(&Link::Connected));
    });
}

#[test]
fn without_confirmation_nothing_that_changes_phd2_is_sent() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (_client, control) = open(&server, expected()).await;
        refused(&control.connect_profile("Guide").await);
        for method in ["set_profile", "set_connected", "guide", "dither"] {
            assert_eq!(sent(&server, method), 0, "{method}");
        }
        assert!(!server.state().connected);
    });
}

#[test]
fn a_lost_connection_needs_the_confirmation_again() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (client, control) = open(&server, expected()).await;
        caught_up(&client).await;
        control.confirm_connect().unwrap();
        server.drop_connections();
        assert!(matches!(event(&client).await, GuiderEvent::Lost { .. }));
        // The same object on a new connection: the confirmation lapsed.
        client.connect(LONG).await.unwrap();
        refused(&control.connect_profile("Guide").await);
        assert_eq!(sent(&server, "set_connected"), 0);
        control.confirm_connect().unwrap();
        assert_eq!(control.connect_profile("Guide").await, Outcome::Done);
        assert_eq!(sent(&server, "set_connected"), 1);
    });
}

#[test]
fn a_restart_starts_without_confirmation() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (_client, control) = open(&server, expected()).await;
        refused(&control.connect_profile("Guide").await);
        assert_eq!(sent(&server, "set_connected"), 0);
    });
}

#[test]
fn a_confirmation_cannot_be_given_without_a_connection() {
    let (_client, control) = Client::new("127.0.0.1:9".parse().unwrap(), expected(), deadlines());
    assert!(control.confirm_connect().is_err());
}

#[test]
fn one_confirmation_is_one_attempt() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (_client, control) = open(&server, expected()).await;
        server.fail_next("set_connected", "camera not found");
        control.confirm_connect().unwrap();
        failed(control.connect_profile("Guide").await, "camera not found");
        refused(&control.connect_profile("Guide").await);
        assert_eq!(sent(&server, "set_connected"), 1);
    });
}

#[test]
fn a_lost_answer_is_unknown_and_nothing_is_sent_again() {
    for carried_out in [false, true] {
        runtime(async {
            let server = FakePhd2Server::start().unwrap();
            let (client, control) = open(&server, expected()).await;
            server.drop_before_reply("set_connected", carried_out);
            control.confirm_connect().unwrap();
            let outcome = control.connect_profile("Guide").await;
            assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
            assert_eq!(sent(&server, "set_connected"), 1);
            client.connect(LONG).await.unwrap();
            let again = control.connect_profile("Guide").await;
            if carried_out {
                // The state is read, found connected and checked: nothing sent.
                assert_eq!(again, Outcome::Done);
            } else {
                refused(&again);
            }
            assert_eq!(sent(&server, "set_connected"), 1);
        });
    }
}

#[test]
fn equipment_connected_under_another_profile_stops_and_stays_connected() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        server.change(|s| {
            s.selected = 2;
            s.connected = true;
        });
        let (_client, control) = open(&server, expected()).await;
        control.confirm_connect().unwrap();
        failed(control.connect_profile("Guide").await, "\"Other\"");
        assert_eq!(
            sent(&server, "set_profile") + sent(&server, "set_connected"),
            0
        );
        assert!(server.state().connected);
        assert_eq!(server.state().selected, 2);
    });
}

#[test]
fn already_connected_under_the_right_profile_is_checked_and_not_reconnected() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        server.change(|s| s.connected = true);
        let (_client, control) = open(&server, expected()).await;
        assert_eq!(control.connect_profile("Guide").await, Outcome::Done);
        assert_eq!(
            sent(&server, "set_profile") + sent(&server, "set_connected"),
            0
        );
    });
}

#[test]
fn a_wrong_frame_size_stops_and_does_not_disconnect() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        server.change(|s| s.profiles[0].frame_size = (4656, 3520));
        let (_client, control) = open(&server, expected()).await;
        control.confirm_connect().unwrap();
        failed(control.connect_profile("Guide").await, "4656x3520");
        assert!(server.state().connected);
        assert_eq!(sent(&server, "set_connected"), 1);
    });
}

#[test]
fn a_wrong_camera_or_mount_stops() {
    for (camera, mount, mentions) in [
        ("Other Camera", "INDI Mount [EQMod Mount]", "camera"),
        ("ZWO ASI Camera", "Some Mount", "mount"),
    ] {
        runtime(async {
            let server = FakePhd2Server::start().unwrap();
            let wanted = Expected {
                camera: camera.into(),
                mount: mount.into(),
                ..expected()
            };
            let (_client, control) = open(&server, wanted).await;
            control.confirm_connect().unwrap();
            failed(control.connect_profile("Guide").await, mentions);
        });
    }
}

#[test]
fn an_unknown_or_ambiguous_profile_name_stops_before_anything_changes() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let wanted = Expected {
            profile: "Missing".into(),
            ..expected()
        };
        let (_client, control) = open(&server, wanted).await;
        control.confirm_connect().unwrap();
        failed(
            control.connect_profile("Missing").await,
            "exactly one profile",
        );
        server.change(|s| s.profiles[1].name = "Guide".to_string());
        let (_client, control) = open(&server, expected()).await;
        control.confirm_connect().unwrap();
        failed(
            control.connect_profile("Guide").await,
            "exactly one profile",
        );
        assert_eq!(
            sent(&server, "set_profile") + sent(&server, "set_connected"),
            0
        );
    });
}

#[test]
fn a_name_other_than_the_configured_one_is_refused() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (_client, control) = open(&server, expected()).await;
        control.confirm_connect().unwrap();
        refused(&control.connect_profile("Other").await);
        assert!(server.received().is_empty());
    });
}

#[test]
fn an_error_from_set_profile_stops_before_connecting() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        server.change(|s| s.selected = 2);
        server.fail_next("set_profile", "the gear dialog is open");
        let (_client, control) = open(&server, expected()).await;
        control.confirm_connect().unwrap();
        failed(control.connect_profile("Guide").await, "gear dialog");
        assert_eq!(sent(&server, "set_connected"), 0);
    });
}

#[test]
fn without_a_connection_nothing_is_sent_and_the_message_says_why() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (_client, control) = Client::new(server.address(), expected(), deadlines());
        match control.connect_profile("Guide").await {
            Outcome::Refused(why) => assert!(why.contains("is it running"), "{why}"),
            other => panic!("{other:?}"),
        }
        assert!(server.received().is_empty());
    });
}

// Not in this piece

#[test]
fn guide_dither_and_stop_are_refused_with_nothing_sent() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        server.change(|s| s.connected = true);
        let (_client, control) = open(&server, expected()).await;
        control.confirm_connect().unwrap();
        refused(&control.guide(SETTLE, false).await);
        refused(&control.dither(1.0, SETTLE).await);
        refused(&control.stop().await);
        assert!(server.received().is_empty());
    });
}

#[test]
fn the_crate_starts_no_program() {
    // PHD2 is the operator's to start and quit (ADR 0014).
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    for entry in std::fs::read_dir(dir).unwrap() {
        let text = std::fs::read_to_string(entry.unwrap().path()).unwrap();
        for forbidden in ["std::process", "tokio::process", "Command::new"] {
            // This test names them, and so does no source file.
            assert!(!text.contains(forbidden), "{forbidden}");
        }
    }
}

// Ordering and loss, against a scripted server that writes an event or a
// damaged line in the same write as a reply, so that the client has read both
// before the request that got the reply continues.

use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// Answers each request by method with `script(method)`: the bytes to write
/// after it. Returns the address and the methods received.
async fn scripted(
    script: impl Fn(&str) -> String + Send + 'static,
) -> (std::net::SocketAddr, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut pending = String::new();
        let mut chunk = [0; 1024];
        loop {
            let Ok(count) = stream.read(&mut chunk).await else {
                return;
            };
            if count == 0 {
                return;
            }
            pending.push_str(std::str::from_utf8(&chunk[..count]).unwrap());
            while let Some(end) = pending.find("\r\n") {
                let line: String = pending.drain(..end + 2).collect();
                let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                let method = request["method"].as_str().unwrap().to_string();
                log.lock().unwrap().push(method.clone());
                let out = script(&method).replace("#", &request["id"].to_string());
                stream.write_all(out.as_bytes()).await.unwrap();
            }
        }
    });
    (address, seen)
}

fn reply(result: &str) -> String {
    format!("{{\"jsonrpc\":\"2.0\",\"result\":{result},\"id\":#}}\r\n")
}

const GUIDING: &str = "{\"Event\":\"AppState\",\"State\":\"Guiding\"}\r\n";
const DAMAGED: &str = "{\"Event\":\"AppSta{\"Event\":\"Paused\"}\r\n";

/// The replies of a profile that is already selected and connected.
fn ready(method: &str) -> Option<String> {
    Some(match method {
        "get_profiles" => reply(r#"[{"id":1,"name":"Guide","selected":true}]"#),
        "get_profile" => reply(r#"{"id":1,"name":"Guide"}"#),
        "get_connected" => reply("true"),
        "get_current_equipment" => reply(
            r#"{"camera":{"name":"ZWO ASI Camera","connected":true},"mount":{"name":"INDI Mount [EQMod Mount]","connected":true}}"#,
        ),
        "get_camera_frame_size" => reply("[1280,960]"),
        "get_calibration_data" => reply(r#"{"calibrated":false}"#),
        _ => return None,
    })
}

#[test]
fn a_refresh_does_not_overwrite_a_newer_app_state_event() {
    runtime(async {
        let (address, _) = scripted(|method| match method {
            // The event is newer than the reply it follows.
            "get_app_state" => format!("{}{GUIDING}", reply("\"Stopped\"")),
            other => ready(other).unwrap(),
        })
        .await;
        let (client, _control) = Client::new(address, expected(), deadlines());
        client.connect(LONG).await.unwrap();
        client.refresh().await;
        let report = client.report();
        assert_eq!(report.state.settled(), Some(&GuiderState::Guiding));
        // The rest of the refresh is kept.
        assert_eq!(report.equipment.settled(), Some(&Link::Connected));
    });
}

#[test]
fn a_refresh_does_not_publish_after_a_loss() {
    runtime(async {
        let (address, _) = scripted(|method| match method {
            "get_camera_frame_size" => format!("{}{DAMAGED}", reply("[1280,960]")),
            other => ready(other).unwrap_or_else(|| reply("\"Stopped\"")),
        })
        .await;
        let (client, _control) = Client::new(address, expected(), deadlines());
        client.connect(LONG).await.unwrap();
        client.refresh().await;
        assert!(client.report().equipment.settled().is_none());
        assert!(client.report().frame_size.settled().is_none());
    });
}

#[test]
fn a_loss_before_the_check_ends_leaves_the_readings_unknown() {
    {
        runtime(async {
            let (address, _) = scripted(move |method| match method {
                "get_camera_frame_size" => format!("{}{DAMAGED}", reply("[1280,960]")),
                other => ready(other).unwrap(),
            })
            .await;
            let (client, control) = Client::new(address, expected(), deadlines());
            client.connect(LONG).await.unwrap();
            let outcome = control.connect_profile("Guide").await;
            assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
            assert!(client.report().equipment.settled().is_none());
            assert!(client.report().frame_size.settled().is_none());
        });
    }
}

#[test]
fn a_damaged_line_during_the_preflight_voids_the_confirmation() {
    runtime(async {
        let (address, seen) = scripted(|method| match method {
            "get_connected" => format!("{}{DAMAGED}", reply("false")),
            other => ready(other).unwrap(),
        })
        .await;
        let (client, control) = Client::new(address, expected(), deadlines());
        client.connect(LONG).await.unwrap();
        control.confirm_connect().unwrap();
        refused(&control.connect_profile("Guide").await);
        assert!(!seen.lock().unwrap().iter().any(|m| m.starts_with("set_")));
    });
}

#[test]
fn a_damaged_line_between_the_two_commands_stops_the_attempt() {
    runtime(async {
        let (address, seen) = scripted(|method| match method {
            "get_profile" => reply(r#"{"id":2,"name":"Other"}"#),
            "get_connected" => reply("false"),
            "set_profile" => format!("{}{DAMAGED}", reply("0")),
            other => ready(other).unwrap_or_else(|| reply("0")),
        })
        .await;
        let (client, control) = Client::new(address, expected(), deadlines());
        client.connect(LONG).await.unwrap();
        control.confirm_connect().unwrap();
        let outcome = control.connect_profile("Guide").await;
        assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
        let seen = seen.lock().unwrap();
        assert!(seen.contains(&"set_profile".to_string()));
        assert!(!seen.contains(&"set_connected".to_string()));
    });
}
