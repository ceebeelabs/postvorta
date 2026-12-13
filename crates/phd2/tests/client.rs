//! The client against the fake PHD2 server, each on a free loopback port.
//! This shows that the client and the fake agree, nothing about PHD2.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use postvorta_model::{
    Calibration, CalibrationRecord, CalibrationStore, FrameSize, GuiderControl, GuiderEvent,
    GuiderState, GuiderStatus, Link, Outcome, PierSide, Reading, RecalibrationOffer, Settle, Why,
    for_journal,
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

/// The gate's authorization, always given.
const ALLOW: fn(&mut dyn FnMut()) -> bool = |queue| {
    queue();
    true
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

const SIDE: PierSide = PierSide::West;

fn deadlines() -> Deadlines {
    Deadlines {
        read: Duration::from_secs(2),
        connect: Duration::from_secs(5),
        stop: Duration::from_secs(5),
        poll: Duration::from_millis(10),
        settle_margin: Duration::from_secs(2),
        calibration: Duration::from_secs(20),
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
        assert_eq!(
            event(&client).await,
            GuiderEvent::StarLost { locked_frames: 0 }
        );
        assert_eq!(
            event(&client).await,
            GuiderEvent::SettleDone {
                error: Some("no".into())
            }
        );
    });
}

#[test]
fn a_lost_star_read_late_carries_the_count_of_when_it_arrived() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (client, _control) = open(&server, expected()).await;
        caught_up(&client).await;
        // One loss of two frames, a locked frame, and another loss.
        server.send_event("StarLost", &[]);
        server.send_event("StarLost", &[]);
        server.send_event("GuideStep", &[]);
        server.send_event("StarLost", &[]);
        server.send_event("GuideStep", &[]);
        // The last line has arrived, so all have, before the first is read.
        timeout(LONG, async {
            while client.locked_frames() < 2 {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the guide steps did not arrive");
        for locked_frames in [0, 0, 1] {
            assert_eq!(
                event(&client).await,
                GuiderEvent::StarLost { locked_frames }
            );
        }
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
fn a_connection_has_answered_only_once_a_request_on_it_has() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (client, _control) = open(&server, expected()).await;
        // What PHD2 sends unasked is no answer.
        caught_up(&client).await;
        assert!(!client.has_answered());
        client.drop_if_silent().await;
        assert!(client.has_answered());
        // The next connection starts over, and an error is an answer too.
        server.drop_connections();
        timeout(LONG, async {
            while client.standing().is_some() {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the loss was not seen");
        assert!(!client.has_answered());
        client.connect(LONG).await.unwrap();
        assert!(!client.has_answered());
        server.fail_next("get_app_state", "busy");
        client.drop_if_silent().await;
        assert!(client.has_answered());
    });
}

#[test]
fn a_connection_that_no_longer_answers_is_closed() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (client, _control) = open(&server, expected()).await;
        caught_up(&client).await;
        server.stall_connections();
        client.drop_if_silent().await;
        assert!(client.standing().is_none());
        assert!(matches!(event(&client).await, GuiderEvent::Lost { .. }));
        assert!(matches!(
            client.report().state,
            Reading::Unknown(Why::ConnectionLost)
        ));
        // Another is answered.
        client.connect(LONG).await.unwrap();
        client.drop_if_silent().await;
        assert!(client.standing().is_some());
    });
}

#[test]
fn a_connection_that_answers_is_kept_whatever_the_answer() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (client, _control) = open(&server, expected()).await;
        caught_up(&client).await;
        client.drop_if_silent().await;
        server.fail_next("get_app_state", "busy");
        client.drop_if_silent().await;
        assert!(client.standing().is_some());
        assert_eq!(sent(&server, "get_app_state"), 2);
        assert_eq!(server.received().len(), 2);
    });
}

#[test]
fn a_connection_that_still_sends_events_is_kept() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (client, _control) = open(&server, expected()).await;
        caught_up(&client).await;
        // The answer is held back for longer than it is waited for, and an
        // event comes meanwhile.
        server.before_reply(
            "get_app_state",
            &["LoopingExposures"],
            Duration::from_secs(3),
        );
        client.drop_if_silent().await;
        assert!(client.standing().is_some());
    });
}

#[test]
fn a_connection_with_another_request_waiting_is_kept() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (client, control) = open(&server, expected()).await;
        caught_up(&client).await;
        control.confirm_connect().unwrap();
        // `set_connected` may take longer than a read, and PHD2 answer
        // nothing meanwhile.
        server.before_reply("set_connected", &[], Duration::from_secs(3));
        let connecting = control.connect_profile("Guide");
        let probe = async {
            while sent(&server, "set_connected") == 0 {
                sleep(Duration::from_millis(10)).await;
            }
            client.drop_if_silent().await;
            client.standing()
        };
        let (_, standing) = tokio::join!(connecting, probe);
        assert!(standing.is_some());
    });
}

#[test]
fn a_request_nobody_waits_for_does_not_keep_a_silent_connection() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (client, _control) = open(&server, expected()).await;
        caught_up(&client).await;
        server.stall_connections();
        // Given up on before its deadline, as when its task is aborted.
        let given_up = timeout(Duration::from_millis(100), client.drop_if_silent()).await;
        assert!(given_up.is_err());
        client.drop_if_silent().await;
        assert!(client.standing().is_none());
    });
}

#[test]
fn repeated_unanswered_state_reads_do_not_keep_a_silent_connection() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let read = Duration::from_secs(5);
        let (client, _control) = Client::new(
            server.address(),
            expected(),
            Deadlines {
                read,
                ..deadlines()
            },
        );
        client.connect(LONG).await.unwrap();
        caught_up(&client).await;
        server.stall_connections();
        // As during a long exposure: the probes start at 0 and 6 s, and the
        // monitor's reads at 0.5 and 6.5 s, so one read waits at each time a
        // probe gives up.
        let probes = async {
            client.drop_if_silent().await;
            sleep(Duration::from_secs(1)).await;
            client.drop_if_silent().await;
        };
        let reads = async {
            sleep(Duration::from_millis(500)).await;
            client.read_state().await;
            sleep(Duration::from_secs(1)).await;
            client.read_state().await;
        };
        tokio::join!(probes, reads);
        assert!(client.standing().is_none());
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
fn a_revoked_confirmation_connects_nothing() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (_client, control) = open(&server, expected()).await;
        control.confirm_connect().unwrap();
        control.revoke_connect_confirmation();
        refused(&control.connect_profile("Guide").await);
        assert_eq!(sent(&server, "set_profile"), 0);
        assert_eq!(sent(&server, "set_connected"), 0);
        // A new confirmation is good for its attempt.
        control.confirm_connect().unwrap();
        assert_eq!(control.connect_profile("Guide").await, Outcome::Done);
        assert_eq!(sent(&server, "set_connected"), 1);
    });
}

/// An attempt that is still reading has not used its confirmation yet.
#[test]
fn a_confirmation_revoked_while_the_attempt_reads_connects_nothing() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (_client, control) = open(&server, expected()).await;
        server.before_reply("get_connected", &[], Duration::from_millis(500));
        control.confirm_connect().unwrap();
        let (outcome, ()) = tokio::join!(control.connect_profile("Guide"), async {
            timeout(LONG, async {
                while sent(&server, "get_connected") == 0 {
                    sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            control.revoke_connect_confirmation();
        });
        refused(&outcome);
        assert_eq!(sent(&server, "set_profile"), 0);
        assert_eq!(sent(&server, "set_connected"), 0);
    });
}

/// A Stop withdraws what an attempt has still to send, also once the attempt
/// has used its confirmation. A new answer given meanwhile does not revive it.
#[test]
fn a_confirmation_revoked_while_set_profile_waits_withholds_set_connected() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        server.change(|s| s.selected = 2);
        let (_client, control) = open(&server, expected()).await;
        server.before_reply("set_profile", &[], Duration::from_millis(500));
        control.confirm_connect().unwrap();
        let (outcome, ()) = tokio::join!(control.connect_profile("Guide"), async {
            timeout(LONG, async {
                while sent(&server, "set_profile") == 0 {
                    sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            control.revoke_connect_confirmation();
            control.confirm_connect().unwrap();
        });
        failed(outcome, "withdrawn");
        assert_eq!(sent(&server, "set_connected"), 0);
        assert!(!server.state().connected);
        // The new answer is good for the next attempt.
        assert_eq!(control.connect_profile("Guide").await, Outcome::Done);
        assert_eq!(sent(&server, "set_connected"), 1);
    });
}

/// Issue #563: what a refused connect drops is only an unused answer. The
/// attempt under way goes on.
#[test]
fn a_confirmation_discarded_while_set_profile_waits_leaves_the_attempt_alone() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        server.change(|s| s.selected = 2);
        let (_client, control) = open(&server, expected()).await;
        server.before_reply("set_profile", &[], Duration::from_millis(500));
        control.confirm_connect().unwrap();
        let (outcome, ()) = tokio::join!(control.connect_profile("Guide"), async {
            timeout(LONG, async {
                while sent(&server, "set_profile") == 0 {
                    sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            control.confirm_connect().unwrap();
            control.discard_connect_confirmation();
        });
        assert_eq!(outcome, Outcome::Done);
        assert_eq!(sent(&server, "set_connected"), 1);
        // The discarded answer is not left for another attempt.
        server.change(|s| s.connected = false);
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
        let outcome = control.connect_profile("Guide").await;
        // A profile's name is shown, and is not for the journal.
        let Outcome::Failed(why) = &outcome else {
            panic!("{outcome:?}");
        };
        assert!(!for_journal(why).contains("Other"), "{why}");
        failed(outcome, "\"Other\"");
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

// Guide, dither and stop

/// Connected, with the operator's confirmation that guiding may be sent.
async fn confirmed(server: &FakePhd2Server) -> (Client, Control) {
    let (client, control) = confirmed_without_record(server).await;
    // The calibration is made by Postvorta and checked by the operator, as
    // ADR 0016 has it; then PHD2 is stopped and the requests forgotten, so
    // that a test counts only its own.
    control.confirm_recalibration().unwrap();
    assert_eq!(
        guide(&control, SETTLE, true, SIDE, &ALLOW).await,
        Outcome::Done
    );
    control.calibration_pier_side_after(Some(SIDE));
    control.confirm_calibration_side(SIDE).unwrap();
    assert_eq!(control.stop().await, Outcome::Done);
    server.forget_received();
    (client, control)
}

async fn confirmed_without_record(server: &FakePhd2Server) -> (Client, Control) {
    server.change(|s| s.connected = true);
    let (client, control) = open(server, expected()).await;
    caught_up(&client).await;
    control.confirm_guiding().unwrap();
    (client, control)
}

/// Waits, without blocking the runtime, until the fake has read a request.
async fn request_arrived(server: &FakePhd2Server, method: &str) {
    timeout(LONG, async {
        while sent(server, method) == 0 {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the request did not arrive");
}

#[track_caller]
fn nothing_sent(server: &FakePhd2Server) {
    for method in ["guide", "dither", "stop_capture"] {
        assert_eq!(sent(server, method), 0, "{method} was sent");
    }
}

#[test]
fn guide_settles_and_reports_done() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (client, control) = confirmed(&server).await;
        assert_eq!(
            guide(&control, SETTLE, false, SIDE, &ALLOW).await,
            Outcome::Done
        );
        assert_eq!(sent(&server, "guide"), 1);
        assert_eq!(server.state().app_state, "Guiding");
        // The event is still there for the one who reads events.
        loop {
            if let GuiderEvent::SettleDone { error } = event(&client).await {
                assert_eq!(error, None);
                break;
            }
        }
    });
}

#[test]
fn guide_accepts_the_settle_before_the_reply() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        server.events_before_reply();
        let (_client, control) = confirmed(&server).await;
        assert_eq!(
            guide(&control, SETTLE, false, SIDE, &ALLOW).await,
            Outcome::Done
        );
    });
}

#[test]
fn a_failed_settle_is_failed_says_why_and_needs_the_operator_again() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (_client, control) = confirmed(&server).await;
        server.fail_next_settle("timed-out waiting for guider to settle");
        failed(
            guide(&control, SETTLE, false, SIDE, &ALLOW).await,
            "timed-out",
        );
        // Guide, and dither with its own confirmation, send nothing more.
        control.confirm_dither_scale().unwrap();
        refused(&guide(&control, SETTLE, false, SIDE, &ALLOW).await);
        refused(&control.dither(1.0, SETTLE, &ALLOW).await);
        assert_eq!(sent(&server, "guide"), 1);
        assert_eq!(sent(&server, "dither"), 0);
        control.confirm_guiding().unwrap();
        assert_eq!(
            guide(&control, SETTLE, false, SIDE, &ALLOW).await,
            Outcome::Done
        );
    });
}

#[test]
fn guide_without_the_operators_confirmation_sends_nothing() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        server.change(|s| s.connected = true);
        let (_client, control) = open(&server, expected()).await;
        refused(&guide(&control, SETTLE, false, SIDE, &ALLOW).await);
        assert!(server.received().is_empty());
    });
}

#[test]
fn guide_and_dither_without_a_connection_send_nothing() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (_client, control) = Client::new(server.address(), expected(), deadlines());
        refused(&guide(&control, SETTLE, false, SIDE, &ALLOW).await);
        refused(&control.dither(1.0, SETTLE, &ALLOW).await);
        refused(&control.stop().await);
        assert!(control.confirm_guiding().is_err());
        assert!(server.received().is_empty());
    });
}

#[test]
fn a_command_the_gate_withdraws_before_it_is_queued_sends_nothing() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (_client, control) = confirmed(&server).await;
        let deny: fn(&mut dyn FnMut()) -> bool = |_| false;
        refused(&guide(&control, SETTLE, false, SIDE, &deny).await);
        control.confirm_dither_scale().unwrap();
        refused(&control.dither(1.0, SETTLE, &deny).await);
        nothing_sent(&server);
    });
}

/// `guide`, with an offer of recalibration read as the refusal it displays.
async fn guide(
    control: &Control,
    settle: Settle,
    recalibrate: bool,
    side: PierSide,
    authorize: &(dyn Fn(&mut dyn FnMut()) -> bool + Send + Sync),
) -> Outcome {
    control
        .guide(settle, recalibrate, side, authorize)
        .await
        .unwrap_or_else(|offer| Outcome::Refused(offer.to_string()))
}

/// A calibration of this client's, made on `SIDE` and not yet checked.
async fn calibrated_by_postvorta(control: &Control) {
    control.confirm_recalibration().unwrap();
    assert_eq!(
        guide(control, SETTLE, true, SIDE, &ALLOW).await,
        Outcome::Done
    );
}

/// The offer: nothing was sent, the missing condition is named, and the text
/// says recalibration can be confirmed.
#[track_caller]
fn offers_recalibration(ended: Result<Outcome, RecalibrationOffer>, missing: RecalibrationOffer) {
    assert_eq!(ended, Err(missing.clone()));
    let text = missing.to_string();
    assert!(text.contains("recalibration can be offered"), "{text}");
}

#[test]
fn reuse_without_a_record_sends_no_guide_and_offers_recalibration() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        // PHD2 is calibrated (by the operator, in PHD2): not established.
        let (_client, control) = confirmed_without_record(&server).await;
        offers_recalibration(
            control.guide(SETTLE, false, SIDE, &ALLOW).await,
            RecalibrationOffer::NoRecord,
        );
        assert_eq!(sent(&server, "guide"), 0);
        assert_eq!(sent(&server, "stop_capture"), 0);
    });
}

#[test]
fn reuse_without_a_calibration_sends_no_guide_and_offers_recalibration() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (_client, control) = confirmed(&server).await;
        server.change(|s| s.calibrated = false);
        offers_recalibration(
            control.guide(SETTLE, false, SIDE, &ALLOW).await,
            RecalibrationOffer::NotCalibrated,
        );
        assert_eq!(sent(&server, "guide"), 0);
    });
}

#[test]
fn reuse_with_changed_calibration_data_sends_no_guide() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (_client, control) = confirmed(&server).await;
        server.change(|s| s.calibration.x_angle += 1.0);
        offers_recalibration(
            control.guide(SETTLE, false, SIDE, &ALLOW).await,
            RecalibrationOffer::DataDiffers,
        );
        assert_eq!(sent(&server, "guide"), 0);
        // Unchanged data again: the record matches.
        server.change(|s| s.calibration.x_angle -= 1.0);
        assert_eq!(
            guide(&control, SETTLE, false, SIDE, &ALLOW).await,
            Outcome::Done
        );
        assert_eq!(sent(&server, "guide"), 1);
    });
}

#[test]
fn reuse_after_another_profile_was_selected_sends_no_guide() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (_client, control) = confirmed(&server).await;
        server.change(|s| {
            let id = s.profiles.iter().map(|p| p.id).max().unwrap() + 1;
            s.profiles.push(postvorta_testkit::phd2::Profile {
                id,
                name: "Other".to_string(),
                frame_size: (1280, 960),
            });
            s.selected = id;
        });
        refused(&guide(&control, SETTLE, false, SIDE, &ALLOW).await);
        assert_eq!(sent(&server, "guide"), 0);
    });
}

#[test]
fn another_connected_profile_gets_no_guide_and_leaves_no_record() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (client, control) = confirmed_without_record(&server).await;
        server.change(|s| {
            let id = s.profiles.iter().map(|p| p.id).max().unwrap() + 1;
            s.profiles.push(postvorta_testkit::phd2::Profile {
                id,
                name: "Other".to_string(),
                frame_size: (1280, 960),
            });
            s.selected = id;
        });
        control.confirm_recalibration().unwrap();
        refused(&guide(&control, SETTLE, true, SIDE, &ALLOW).await);
        assert_eq!(sent(&server, "guide"), 0);
        control.calibration_pier_side_after(Some(SIDE));
        assert!(control.confirm_calibration_side(SIDE).is_err());
        assert_eq!(client.recorded_pier_side(), None);
    });
}

#[test]
fn recalibrating_needs_the_operators_confirmation_and_uses_it_up() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (_client, control) = confirmed_without_record(&server).await;
        refused(&guide(&control, SETTLE, true, SIDE, &ALLOW).await);
        assert_eq!(sent(&server, "guide"), 0);
        control.confirm_recalibration().unwrap();
        // Withdrawn by the gate: nothing is sent, and the attempt used it up.
        let deny = |_: &mut dyn FnMut()| false;
        refused(&guide(&control, SETTLE, true, SIDE, &deny).await);
        assert_eq!(sent(&server, "guide"), 0);
        refused(&guide(&control, SETTLE, true, SIDE, &ALLOW).await);
        assert_eq!(sent(&server, "guide"), 0);
        control.confirm_recalibration().unwrap();
        assert_eq!(
            guide(&control, SETTLE, true, SIDE, &ALLOW).await,
            Outcome::Done
        );
        assert_eq!(sent(&server, "guide"), 1);
        let again = guide(&control, SETTLE, true, SIDE, &ALLOW).await;
        refused(&again);
        assert_eq!(sent(&server, "guide"), 1);
    });
}

/// Issue #564: a revoked confirmation calibrates nothing.
#[test]
fn a_revoked_recalibration_confirmation_sends_no_guide() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (_client, control) = confirmed_without_record(&server).await;
        control.confirm_recalibration().unwrap();
        control.revoke_recalibration_confirmation();
        refused(&guide(&control, SETTLE, true, SIDE, &ALLOW).await);
        assert_eq!(sent(&server, "guide"), 0);
        // A new confirmation is good for its attempt.
        control.confirm_recalibration().unwrap();
        assert_eq!(
            guide(&control, SETTLE, true, SIDE, &ALLOW).await,
            Outcome::Done
        );
        assert_eq!(sent(&server, "guide"), 1);
    });
}

/// An attempt that is still reading has not used its confirmation yet, and
/// the stored record is left where it is.
#[test]
fn a_recalibration_confirmation_revoked_while_the_attempt_reads_sends_no_guide() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let store = Arc::new(Kept::default());
        let (client, control) = run_with(&server, &store).await;
        calibrate_and_check(&control).await.unwrap();
        server.forget_received();
        server.before_reply("get_settling", &[], Duration::from_millis(500));
        control.confirm_recalibration().unwrap();
        let (outcome, ()) = tokio::join!(guide(&control, SETTLE, true, SIDE, &ALLOW), async {
            timeout(LONG, async {
                while sent(&server, "get_settling") == 0 {
                    sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            control.revoke_recalibration_confirmation();
        });
        refused(&outcome);
        assert_eq!(sent(&server, "guide"), 0);
        assert_eq!(client.recorded_pier_side(), Some(SIDE));
        assert!(store.record().is_some());
    });
}

/// Issue #576: the client says whether a recalibration's confirmation still
/// stands.
#[test]
fn a_recalibration_confirmation_no_longer_stands_after_a_loss() {
    runtime(async {
        for unreadable in [false, true] {
            let server = FakePhd2Server::start().unwrap();
            let (client, control) = confirmed_without_record(&server).await;
            assert!(!control.recalibration_confirmed());
            control.confirm_recalibration().unwrap();
            assert!(control.recalibration_confirmed(), "{unreadable}");
            if unreadable {
                server.truncate_next_line(12);
                server.alert("cut short", "info");
                server.alert("after", "info");
            } else {
                server.drop_connections();
            }
            timeout(LONG, async {
                while !matches!(event(&client).await, GuiderEvent::Lost { .. }) {}
            })
            .await
            .unwrap();
            assert!(!control.recalibration_confirmed(), "{unreadable}");
        }
    });
}

#[test]
fn a_calibration_is_reused_only_after_the_operators_check_of_its_side() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (client, control) = confirmed_without_record(&server).await;
        // Nothing to check yet.
        assert!(control.confirm_calibration_side(SIDE).is_err());
        calibrated_by_postvorta(&control).await;
        assert_eq!(client.recorded_pier_side(), None);
        // Not the same known side after: not recordable.
        control.calibration_pier_side_after(Some(PierSide::East));
        assert!(control.confirm_calibration_side(SIDE).is_err());
        assert_eq!(client.recorded_pier_side(), None);
        // Side unknown after: not recordable either.
        server.change(|s| s.calibrated = true);
        control.confirm_recalibration().unwrap();
        assert_eq!(
            guide(&control, SETTLE, true, SIDE, &ALLOW).await,
            Outcome::Done
        );
        control.calibration_pier_side_after(None);
        assert!(control.confirm_calibration_side(SIDE).is_err());
        // The operator names another side than the one it was made on.
        control.confirm_recalibration().unwrap();
        assert_eq!(
            guide(&control, SETTLE, true, SIDE, &ALLOW).await,
            Outcome::Done
        );
        control.calibration_pier_side_after(Some(SIDE));
        assert!(control.confirm_calibration_side(PierSide::East).is_err());
        assert_eq!(client.recorded_pier_side(), None);
        offers_recalibration(
            control.guide(SETTLE, false, SIDE, &ALLOW).await,
            RecalibrationOffer::NoRecord,
        );
        // Seen, same side, checked: recorded and reused, on either side later.
        control.confirm_recalibration().unwrap();
        assert_eq!(
            guide(&control, SETTLE, true, SIDE, &ALLOW).await,
            Outcome::Done
        );
        control.calibration_pier_side_after(Some(SIDE));
        control.confirm_calibration_side(SIDE).unwrap();
        assert_eq!(client.recorded_pier_side(), Some(SIDE));
        assert_eq!(
            guide(&control, SETTLE, false, PierSide::East, &ALLOW).await,
            Outcome::Done
        );
        // PHD2 is never asked to flip the calibration.
        assert_eq!(sent(&server, "flip_calibration"), 0);
    });
}

#[test]
fn a_recalibration_clears_the_record_and_a_failed_one_makes_none() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (client, control) = confirmed(&server).await;
        assert_eq!(client.recorded_pier_side(), Some(SIDE));
        server.fail_next_calibration("no star");
        control.confirm_recalibration().unwrap();
        failed(
            guide(&control, SETTLE, true, SIDE, &ALLOW).await,
            "calibration failed",
        );
        control.calibration_pier_side_after(Some(SIDE));
        assert!(control.confirm_calibration_side(SIDE).is_err());
        assert_eq!(client.recorded_pier_side(), None);
    });
}

#[test]
fn the_calibration_confirmation_and_the_check_lapse_with_the_connection() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (client, control) = confirmed_without_record(&server).await;
        control.confirm_recalibration().unwrap();
        server.drop_connections();
        timeout(LONG, async {
            while client.report().state.settled().is_some() {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        refused(&guide(&control, SETTLE, true, SIDE, &ALLOW).await);
        assert_eq!(sent(&server, "guide"), 0);
    });
}

#[test]
fn the_overall_calibration_deadline_stops_without_sending_stop_capture() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        server.change(|s| s.connected = true);
        let short = Deadlines {
            calibration: Duration::from_millis(400),
            ..deadlines()
        };
        let (client, control) = Client::new(server.address(), expected(), short);
        client.connect(LONG).await.unwrap();
        caught_up(&client).await;
        control.confirm_guiding().unwrap();
        control.confirm_recalibration().unwrap();
        server.hang_calibration();
        let settle = Settle {
            timeout_seconds: 0.3,
            ..SETTLE
        };
        let started = std::time::Instant::now();
        let outcome = guide(&control, settle, true, SIDE, &ALLOW).await;
        match outcome {
            Outcome::Unknown(why) => {
                assert!(
                    why.contains("may still be calibrating and moving the mount"),
                    "{why}"
                );
            }
            other => panic!("{other:?}"),
        }
        // The calibration deadline, the settle's own and the margin.
        assert!(started.elapsed() >= Duration::from_millis(700));
        // Nothing was sent in response, and nothing is sent again.
        assert_eq!(sent(&server, "guide"), 1);
        assert_eq!(sent(&server, "stop_capture"), 0);
        control.calibration_pier_side_after(Some(SIDE));
        assert!(control.confirm_calibration_side(SIDE).is_err());
        refused(&guide(&control, SETTLE, false, SIDE, &ALLOW).await);
        assert_eq!(sent(&server, "guide"), 1);
        // The operator's Stop is the confirmation that sends it.
        assert_eq!(control.stop().await, Outcome::Done);
        assert_eq!(sent(&server, "stop_capture"), 1);
        assert_eq!(sent(&server, "flip_calibration"), 0);
    });
}

#[test]
fn guide_is_refused_in_a_state_that_is_not_safe_to_start_from() {
    for state in ["Calibrating", "Paused", "LostLock"] {
        runtime(async {
            let server = FakePhd2Server::start().unwrap();
            let (_client, control) = confirmed(&server).await;
            server.change(|s| s.app_state = state.to_string());
            refused(&guide(&control, SETTLE, false, SIDE, &ALLOW).await);
            assert_eq!(sent(&server, "guide"), 0, "{state}");
        });
    }
}

#[test]
fn a_settle_that_has_not_ended_refuses_the_next_command() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (_client, control) = confirmed(&server).await;
        server.change(|s| s.settling = true);
        refused(&guide(&control, SETTLE, false, SIDE, &ALLOW).await);
        assert_eq!(sent(&server, "guide"), 0);
    });
}

#[test]
fn invalid_settle_values_and_amounts_send_nothing() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (_client, control) = confirmed(&server).await;
        for bad in [f64::NAN, 0.0, -1.0, f64::INFINITY] {
            let settle = Settle {
                timeout_seconds: bad,
                ..SETTLE
            };
            refused(&guide(&control, settle, false, SIDE, &ALLOW).await);
        }
        control.confirm_dither_scale().unwrap();
        for bad in [f64::NAN, 0.0, -1.0] {
            refused(&control.dither(bad, SETTLE, &ALLOW).await);
        }
        nothing_sent(&server);
    });
}

#[test]
fn the_client_keeps_its_own_settle_deadline() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (_client, control) = confirmed(&server).await;
        server.withhold_settle_done();
        let settle = Settle {
            timeout_seconds: 0.3,
            ..SETTLE
        };
        let started = std::time::Instant::now();
        let outcome = guide(&control, settle, false, SIDE, &ALLOW).await;
        match outcome {
            Outcome::Unknown(why) => assert!(why.contains("may still be"), "{why}"),
            other => panic!("{other:?}"),
        }
        // Its timeout and the margin, and not much later.
        let took = started.elapsed();
        assert!(took >= Duration::from_millis(300) && took < Duration::from_secs(5));
        // Nothing was sent again, and the confirmation is used up.
        assert_eq!(sent(&server, "guide"), 1);
        refused(&guide(&control, SETTLE, false, SIDE, &ALLOW).await);
        assert_eq!(sent(&server, "guide"), 1);
    });
}

#[test]
fn a_lost_connection_during_a_settle_is_unknown_and_nothing_is_resent() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (client, control) = confirmed(&server).await;
        server.withhold_settle_done();
        let settle = Settle {
            timeout_seconds: 30.0,
            ..SETTLE
        };
        let guiding = guide(&control, settle, false, SIDE, &ALLOW);
        let cut = async {
            request_arrived(&server, "guide").await;
            server.drop_connections();
        };
        let (outcome, ()) = tokio::join!(guiding, cut);
        assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
        // Reconnecting resends nothing, and guiding needs the operator again.
        client.connect(LONG).await.unwrap();
        caught_up(&client).await;
        refused(&guide(&control, SETTLE, false, SIDE, &ALLOW).await);
        assert_eq!(sent(&server, "guide"), 1);
    });
}

#[test]
fn a_lost_answer_to_guide_is_unknown_and_not_sent_again() {
    for carried_out in [false, true] {
        runtime(async {
            let server = FakePhd2Server::start().unwrap();
            let (client, control) = confirmed(&server).await;
            server.drop_before_reply("guide", carried_out);
            let outcome = guide(&control, SETTLE, false, SIDE, &ALLOW).await;
            assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
            client.connect(LONG).await.unwrap();
            caught_up(&client).await;
            refused(&guide(&control, SETTLE, false, SIDE, &ALLOW).await);
            control.confirm_guiding().unwrap();
            assert_eq!(sent(&server, "guide"), 1);
        });
    }
}

#[test]
fn a_refused_guide_is_failed_and_needs_the_operator_again() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (_client, control) = confirmed(&server).await;
        server.fail_next("guide", "all equipment must be connected first");
        failed(
            guide(&control, SETTLE, false, SIDE, &ALLOW).await,
            "all equipment",
        );
        refused(&guide(&control, SETTLE, false, SIDE, &ALLOW).await);
        assert_eq!(sent(&server, "guide"), 1);
        control.confirm_guiding().unwrap();
        assert_eq!(
            guide(&control, SETTLE, false, SIDE, &ALLOW).await,
            Outcome::Done
        );
    });
}

#[test]
fn a_dropped_command_ends_the_confirmation() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (_client, control) = confirmed(&server).await;
        server.withhold_settle_done();
        let settle = Settle {
            timeout_seconds: 30.0,
            ..SETTLE
        };
        let waiting = guide(&control, settle, false, SIDE, &ALLOW);
        // Given up on while PHD2 may be moving the mount.
        let _ = timeout(Duration::from_millis(300), waiting).await;
        server.change(|s| s.settling = false);
        refused(&guide(&control, SETTLE, false, SIDE, &ALLOW).await);
        assert_eq!(sent(&server, "guide"), 1);
    });
}

#[test]
fn dither_needs_the_scale_confirmation_and_sends_nothing_without_it() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (_client, control) = confirmed(&server).await;
        assert_eq!(
            guide(&control, SETTLE, false, SIDE, &ALLOW).await,
            Outcome::Done
        );
        refused(&control.dither(3.0, SETTLE, &ALLOW).await);
        assert_eq!(sent(&server, "dither"), 0);
        control.confirm_dither_scale().unwrap();
        assert_eq!(control.dither(3.0, SETTLE, &ALLOW).await, Outcome::Done);
        assert_eq!(sent(&server, "dither"), 1);
        let dithers = server.dithers();
        assert_eq!(dithers.len(), 1);
        assert!((dithers[0].amount - 3.0).abs() < f64::EPSILON);
    });
}

#[test]
fn the_scale_confirmation_lapses_with_the_connection() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (client, control) = confirmed(&server).await;
        control.confirm_dither_scale().unwrap();
        assert_eq!(
            guide(&control, SETTLE, false, SIDE, &ALLOW).await,
            Outcome::Done
        );
        server.drop_connections();
        timeout(LONG, async {
            while client.report().state.settled().is_some() {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        client.connect(LONG).await.unwrap();
        caught_up(&client).await;
        control.confirm_guiding().unwrap();
        refused(&control.dither(1.0, SETTLE, &ALLOW).await);
        assert_eq!(sent(&server, "dither"), 0);
    });
}

#[test]
fn dither_when_not_guiding_sends_nothing() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (_client, control) = confirmed(&server).await;
        control.confirm_dither_scale().unwrap();
        refused(&control.dither(1.0, SETTLE, &ALLOW).await);
        assert_eq!(sent(&server, "dither"), 0);
    });
}

#[test]
fn stop_waits_for_stopped_and_needs_no_confirmation() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (client, control) = confirmed(&server).await;
        assert_eq!(
            guide(&control, SETTLE, false, SIDE, &ALLOW).await,
            Outcome::Done
        );
        // No confirmation: a fresh connection's stop is sent.
        client.connect(LONG).await.ok();
        assert_eq!(control.stop().await, Outcome::Done);
        assert_eq!(server.state().app_state, "Stopped");
        assert_eq!(sent(&server, "stop_capture"), 1);
        assert_eq!(client.report().state.settled(), Some(&GuiderState::Stopped));
    });
}

#[test]
fn stop_that_never_reaches_stopped_is_not_done() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (_client, control) = confirmed(&server).await;
        assert_eq!(
            guide(&control, SETTLE, false, SIDE, &ALLOW).await,
            Outcome::Done
        );
        server.ignore_stop_capture();
        let outcome = control.stop().await;
        match outcome {
            Outcome::Unknown(why) => assert!(why.contains("Stopped"), "{why}"),
            other => panic!("{other:?}"),
        }
    });
}

#[test]
fn stop_ends_a_guide_that_is_waiting() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (_client, control) = confirmed(&server).await;
        server.withhold_settle_done();
        let settle = Settle {
            timeout_seconds: 30.0,
            ..SETTLE
        };
        let guiding = guide(&control, settle, false, SIDE, &ALLOW);
        let stopping = async {
            request_arrived(&server, "guide").await;
            control.stop().await
        };
        let (guided, stopped) = tokio::join!(guiding, stopping);
        assert_eq!(stopped, Outcome::Done);
        assert!(!matches!(guided, Outcome::Done), "{guided:?}");
    });
}

#[test]
fn a_stop_with_a_lost_answer_is_unknown() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let (_client, control) = confirmed(&server).await;
        server.drop_before_reply("stop_capture", false);
        let outcome = control.stop().await;
        assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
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

// The record kept across restarts

/// A store in memory, standing in for the file, that can be made to fail.
#[derive(Default)]
struct Kept {
    record: Mutex<Option<CalibrationRecord>>,
    unreadable: bool,
    fail_save: AtomicBool,
    fail_remove: AtomicBool,
    /// A save says it has begun and waits to be let go, as on a hung disk.
    hold_save: Mutex<Option<(Sender<()>, Receiver<()>)>>,
    /// The same for a read, which reads what is stored once it is let go.
    hold_load: Mutex<Option<(Sender<()>, Receiver<()>)>>,
    /// The same for a removal.
    hold_remove: Mutex<Option<(Sender<()>, Receiver<()>)>>,
}

/// Holds the call here, if it is to be held.
fn held_back(hold: &Mutex<Option<(Sender<()>, Receiver<()>)>>) {
    let held = hold.lock().unwrap().take();
    if let Some((begun, release)) = held {
        begun.send(()).unwrap();
        release.recv().unwrap();
    }
}

impl Kept {
    fn record(&self) -> Option<CalibrationRecord> {
        self.record.lock().unwrap().clone()
    }
}

impl CalibrationStore for Kept {
    fn load(&self) -> Result<Option<CalibrationRecord>, String> {
        held_back(&self.hold_load);
        if self.unreadable {
            return Err("damaged".to_string());
        }
        Ok(self.record())
    }

    fn save(&self, record: &CalibrationRecord) -> Result<(), String> {
        if self.fail_save.load(Ordering::SeqCst) {
            return Err("disk full".to_string());
        }
        held_back(&self.hold_save);
        *self.record.lock().unwrap() = Some(record.clone());
        Ok(())
    }

    fn remove(&self) -> Result<(), String> {
        held_back(&self.hold_remove);
        if self.fail_remove.load(Ordering::SeqCst) {
            return Err("read-only".to_string());
        }
        *self.record.lock().unwrap() = None;
        Ok(())
    }
}

/// A client over `store`, connected, with guiding confirmed.
async fn run_with(server: &FakePhd2Server, store: &Arc<Kept>) -> (Client, Control) {
    run_within(server, store, LONG).await
}

/// [`run_with`], with its own limit on the record's read and removal.
async fn run_within(
    server: &FakePhd2Server,
    store: &Arc<Kept>,
    limit: Duration,
) -> (Client, Control) {
    server.change(|s| s.connected = true);
    let (client, control) = Client::with_record_store(
        server.address(),
        expected(),
        deadlines(),
        store.clone(),
        limit,
    );
    client.connect(LONG).await.unwrap();
    caught_up(&client).await;
    control.confirm_guiding().unwrap();
    (client, control)
}

async fn calibrate_and_check(control: &Control) -> Result<(), String> {
    calibrated_by_postvorta(control).await;
    control.calibration_pier_side_after(Some(SIDE));
    control.confirm_calibration_side(SIDE)
}

#[test]
fn a_stored_record_is_reused_by_the_next_run_only_on_its_own_side() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let store = Arc::new(Kept::default());
        let (_client, control) = run_with(&server, &store).await;
        calibrate_and_check(&control).await.unwrap();
        assert_eq!(store.record().map(|r| r.pier_side), Some(SIDE));
        assert_eq!(control.stop().await, Outcome::Done);
        drop((_client, control));
        server.forget_received();

        let (client, control) = run_with(&server, &store).await;
        assert_eq!(client.recorded_pier_side(), Some(SIDE));
        assert_eq!(client.record_warning(), None);
        // Reading the record sent nothing.
        nothing_sent(&server);
        offers_recalibration(
            control.guide(SETTLE, false, PierSide::East, &ALLOW).await,
            RecalibrationOffer::OtherPierSide {
                recorded: SIDE,
                current: PierSide::East,
            },
        );
        nothing_sent(&server);
        assert_eq!(
            guide(&control, SETTLE, false, SIDE, &ALLOW).await,
            Outcome::Done
        );
        assert_eq!(sent(&server, "guide"), 1);
    });
}

#[test]
fn a_stored_record_for_another_profile_is_not_reused() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let store = Arc::new(Kept::default());
        *store.record.lock().unwrap() = Some(CalibrationRecord {
            profile: "Other".to_string(),
            pier_side: SIDE,
            data: "{}".to_string(),
        });
        let (_client, control) = run_with(&server, &store).await;
        offers_recalibration(
            control.guide(SETTLE, false, SIDE, &ALLOW).await,
            RecalibrationOffer::OtherProfile {
                recorded: "Other".to_string(),
                current: Some("Guide".to_string()),
            },
        );
        nothing_sent(&server);
    });
}

#[test]
fn an_unreadable_record_is_no_record_and_is_reported_until_replaced() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let store = Arc::new(Kept {
            unreadable: true,
            ..Kept::default()
        });
        let (client, control) = run_with(&server, &store).await;
        assert_eq!(client.recorded_pier_side(), None);
        let warning = client.record_warning().expect("the operator is told");
        assert!(warning.contains("damaged"), "{warning}");
        offers_recalibration(
            control.guide(SETTLE, false, SIDE, &ALLOW).await,
            RecalibrationOffer::RecordUnreadable {
                why: "damaged".to_string(),
            },
        );
        nothing_sent(&server);
        calibrate_and_check(&control).await.unwrap();
        assert_eq!(client.record_warning(), None);
    });
}

#[test]
fn the_stored_record_is_removed_before_a_recalibration_is_sent() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let store = Arc::new(Kept::default());
        let (client, control) = run_with(&server, &store).await;
        calibrate_and_check(&control).await.unwrap();
        server.forget_received();

        // It cannot be removed: nothing is sent, and the record stays.
        store.fail_remove.store(true, Ordering::SeqCst);
        control.confirm_recalibration().unwrap();
        let outcome = guide(&control, SETTLE, true, SIDE, &ALLOW).await;
        refused(&outcome);
        assert!(format!("{outcome:?}").contains("read-only"), "{outcome:?}");
        nothing_sent(&server);
        assert_eq!(client.recorded_pier_side(), Some(SIDE));
        assert!(store.record().is_some());

        // Removed by the time the request is queued.
        store.fail_remove.store(false, Ordering::SeqCst);
        server.fail_next_calibration("no star");
        let seen = store.clone();
        let authorize = move |queue: &mut dyn FnMut()| {
            assert_eq!(seen.record(), None);
            queue();
            true
        };
        failed(
            guide(&control, SETTLE, true, SIDE, &authorize).await,
            "calibration failed",
        );
        assert_eq!(sent(&server, "guide"), 1);
        assert_eq!(store.record(), None);
        assert_eq!(client.recorded_pier_side(), None);
    });
}

#[test]
fn a_calibration_that_cannot_be_saved_is_not_recorded_and_can_be_confirmed_again() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let store = Arc::new(Kept::default());
        let (client, control) = run_with(&server, &store).await;
        store.fail_save.store(true, Ordering::SeqCst);
        let why = calibrate_and_check(&control).await.unwrap_err();
        assert!(why.contains("disk full"), "{why}");
        assert_eq!(client.recorded_pier_side(), None);
        store.fail_save.store(false, Ordering::SeqCst);
        control.confirm_calibration_side(SIDE).unwrap();
        assert_eq!(client.recorded_pier_side(), Some(SIDE));
        assert_eq!(store.record().map(|r| r.pier_side), Some(SIDE));
    });
}

/// Issue #559: the core gives up waiting for a save that does not return, and
/// goes on taking the operator's commands. None of them may wait behind it.
#[test]
fn nothing_waits_behind_a_save_of_the_record_that_has_not_returned() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let store = Arc::new(Kept::default());
        let (begun, has_begun) = channel();
        let (release, held) = channel();
        *store.hold_save.lock().unwrap() = Some((begun, held));
        let (client, control) = run_with(&server, &store).await;
        let control = Arc::new(control);
        calibrated_by_postvorta(&control).await;
        control.calibration_pier_side_after(Some(SIDE));
        let saving = control.clone();
        let first = thread::spawn(move || saving.confirm_calibration_side(SIDE));
        has_begun.recv_timeout(LONG).unwrap();

        // A second check is refused at once.
        let again = control.clone();
        let (said, second) = channel();
        thread::spawn(move || said.send(again.confirm_calibration_side(SIDE)));
        let why = second.recv_timeout(LONG).unwrap().unwrap_err();
        assert!(why.contains("has not returned"), "{why}");

        // Nor is a recalibration sent: the save could put the old record back
        // after it was removed.
        control.confirm_recalibration().unwrap();
        server.forget_received();
        let end = tokio::time::timeout(LONG, guide(&control, SETTLE, true, SIDE, &ALLOW))
            .await
            .expect("the guide waited behind the save");
        let Outcome::Refused(why) = end else {
            panic!("{end:?}");
        };
        assert!(why.contains("has not returned"), "{why}");
        assert_eq!(sent(&server, "guide"), 0);

        // A save that returns after all is taken into use.
        assert_eq!(client.recorded_pier_side(), None);
        release.send(()).unwrap();
        assert_eq!(first.join().unwrap(), Ok(()));
        assert_eq!(client.recorded_pier_side(), Some(SIDE));
        assert_eq!(store.record().map(|r| r.pier_side), Some(SIDE));
    });
}

/// Issue #567: a read that does not return is given up, and what it returns
/// later is not taken.
#[test]
fn a_read_of_the_record_that_does_not_return_is_given_up() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let store = Arc::new(Kept::default());
        let (_client, control) = run_with(&server, &store).await;
        calibrate_and_check(&control).await.unwrap();
        drop((_client, control));
        server.forget_received();

        // A store of its own: the first client's holds on it are not counted.
        let store = Arc::new(Kept {
            record: Mutex::new(store.record()),
            ..Kept::default()
        });
        let (begun, has_begun) = channel();
        let (release, held) = channel();
        *store.hold_load.lock().unwrap() = Some((begun, held));
        let (client, control) = run_within(&server, &store, Duration::from_millis(200)).await;
        has_begun.recv_timeout(LONG).unwrap();
        let warning = client.record_warning().expect("the operator is told");
        let why = "the read did not return within 0.2 s";
        assert!(warning.contains(why), "{warning}");
        // The record is there and fits, but was not read in time.
        // Held by the test, the client and the read, which lets go of the
        // store only after it has handed over what it read.
        assert_eq!(Arc::strong_count(&store), 3);
        release.send(()).unwrap();
        let deadline = Instant::now() + LONG;
        while Arc::strong_count(&store) > 2 {
            assert!(Instant::now() < deadline, "the read did not end");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(client.recorded_pier_side(), None);
        assert_eq!(client.record_warning(), Some(warning));
        offers_recalibration(
            control.guide(SETTLE, false, SIDE, &ALLOW).await,
            RecalibrationOffer::RecordUnreadable {
                why: why.to_string(),
            },
        );
        nothing_sent(&server);
    });
}

/// Issue #567: no recalibrating `guide` is sent while the record's removal has
/// not returned, nor by its late return, and no check is recorded meanwhile.
#[test]
fn a_removal_that_does_not_return_sends_no_recalibration() {
    runtime(async {
        let server = FakePhd2Server::start().unwrap();
        let store = Arc::new(Kept::default());
        // The other removals here return at once: this is room for them.
        let (client, control) = run_within(&server, &store, Duration::from_secs(2)).await;
        calibrate_and_check(&control).await.unwrap();
        // A second calibration, left for the operator to check.
        calibrated_by_postvorta(&control).await;
        control.calibration_pier_side_after(Some(SIDE));
        let kept = CalibrationRecord {
            profile: "Guide".to_string(),
            pier_side: SIDE,
            data: "{}".to_string(),
        };
        *store.record.lock().unwrap() = Some(kept.clone());
        server.forget_received();

        let (begun, has_begun) = channel();
        let (release, held) = channel();
        *store.hold_remove.lock().unwrap() = Some((begun, held));
        control.confirm_recalibration().unwrap();
        let outcome = guide(&control, SETTLE, true, SIDE, &ALLOW).await;
        refused(&outcome);
        let why = "the removal did not return within 2 s; whether it was removed is not known";
        assert!(format!("{outcome:?}").contains(why), "{outcome:?}");
        has_begun.recv_timeout(LONG).unwrap();
        nothing_sent(&server);

        // Refused at once, each of them, while it has not returned.
        let outcome = guide(&control, SETTLE, true, SIDE, &ALLOW).await;
        refused(&outcome);
        assert!(
            format!("{outcome:?}").contains("has not returned"),
            "{outcome:?}"
        );
        let why = control.confirm_calibration_side(SIDE).unwrap_err();
        assert!(why.contains("has not returned"), "{why}");
        nothing_sent(&server);
        assert_eq!(store.record(), Some(kept));

        // It returns: the record is gone, and still nothing is sent by it.
        release.send(()).unwrap();
        let deadline = Instant::now() + LONG;
        while store.record().is_some() {
            assert!(Instant::now() < deadline, "not removed");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        nothing_sent(&server);

        // Asked for again, it is sent.
        loop {
            let outcome = guide(&control, SETTLE, true, SIDE, &ALLOW).await;
            if outcome == Outcome::Done {
                break;
            }
            assert!(Instant::now() < deadline, "{outcome:?}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(sent(&server, "guide"), 1);
        assert_eq!(client.recorded_pier_side(), None);
    });
}
