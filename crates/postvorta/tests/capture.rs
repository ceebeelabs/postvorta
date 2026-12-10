//! One light frame through the whole path: the fake INDI server, the camera
//! and wheel adapters, the core and the store's commit.
//!
//! A fake shows that the code and its assumptions agree, not how a camera or a
//! wheel behaves.

mod rig;

use std::fs;
use std::thread;
use std::time::Duration;

use postvorta::wiring::{
    DeviceError, ResolutionError, SessionError, capture, connect_devices, resolve_step,
};
use postvorta_core::CaptureError;
use postvorta_model::{IdleOrOk, Intent, IntentJournal, Reading, Step};
use postvorta_store::journal::Entry;
use postvorta_store::reconcile::Resolution;
use postvorta_testkit::indi::{CAMERA, FILTER_WHEEL, Kind, Member, Property, State};
use rig::*;
use tokio::time::{Instant, sleep};

/// The header of the saved frame, written by hand from docs/05-fits.md,
/// section 1. `DATASUM` is the ones' complement sum of [`pixels`], worked out
/// apart from the code under test.
fn golden() -> Vec<u8> {
    let software = format!("SWCREATE= 'Postvorta {}'", env!("CARGO_PKG_VERSION"));
    let frame_card = format!("PVFRAME = '{}'", frame(1));
    let session_card = format!("PVSESSN = '{}'", session_id());
    block(&[
        "SIMPLE  =                    T",
        "BITPIX  =                   16",
        "NAXIS   =                    2",
        "NAXIS1  =                    4",
        "NAXIS2  =                    4",
        "BZERO   =                32768",
        "BSCALE  =                    1",
        "IMAGETYP= 'Light Frame'",
        "EXPTIME =                 0.05",
        "DATE-OBS= '2000-01-02T03:04:05.678'",
        "TIMESYS = 'UTC     '",
        "FILTER  = 'Green   '",
        "GAIN    =                  139",
        "OFFSET  =                   21",
        "CCD-TEMP=                -10.0",
        "XBINNING=                    1",
        "YBINNING=                    1",
        "XPIXSZ  =                  3.8",
        "YPIXSZ  =                  3.8",
        "ROWORDER= 'TOP-DOWN'",
        "INSTRUME= 'Fake Camera'",
        "OBJECT  = 'Test Target'",
        &software,
        &frame_card,
        &session_card,
        "DATASUM = '3932228 '",
    ])
}

fn why(error: CaptureError) -> String {
    match error {
        CaptureError::Stopped(why) => why,
        other => panic!("not stopped: {other:?}"),
    }
}

fn refused(error: CaptureError) -> String {
    match error {
        CaptureError::Refused(why) => why,
        other => panic!("not refused: {other:?}"),
    }
}

/// A delivery that failed on its way names why in the commit's reason, and the
/// camera's answer does not say it again.
fn says_the_delivery_failure_once(error: &str) {
    let (_, after) = error
        .split_once("the delivery failed: ")
        .unwrap_or_else(|| panic!("no delivery failure: {error}"));
    let reason = after.split(';').next().unwrap();
    assert_eq!(error.matches(reason).count(), 1, "{error}");
}

/// The path sends nothing more, for this frame or another.
async fn sends_nothing_more(rig: &mut Rig) {
    // What was under way when it stopped has arrived by now.
    sleep(Duration::from_millis(100)).await;
    let before = commands(&rig.server);
    for number in [1, 2] {
        let error = rig.path.light(&light(number)).await.unwrap_err();
        assert!(matches!(error, CaptureError::Stopped(_)), "{error}");
    }
    sleep(Duration::from_millis(100)).await;
    assert_eq!(commands(&rig.server), before);
}

/// No frame is saved and none was recorded as about to be.
fn nothing_saved(root: &TempRoot) {
    let files = root.files();
    assert!(!files.iter().any(|f| f.ends_with(".fits")), "{files:?}");
    let kinds = kinds(&root.entries());
    assert!(!kinds.iter().any(|k| k == "frame_saved"), "{kinds:?}");
}

#[test]
fn one_light_frame_is_saved_through_a_filter() {
    runtime(async {
        let mut rig = rig().await;
        let saved = rig.path.light(&light(1)).await.unwrap();
        assert_eq!((saved.frame, saved.attempt), (frame(1), 1));
        assert_eq!(saved.path, saved_path(1));
        assert_eq!(rig.path.stopped(), None);

        let file = fs::read(rig.root.directory().join(&saved.path)).unwrap();
        assert_eq!(file.len(), 2 * 2880);
        assert_eq!(
            String::from_utf8_lossy(&file[..2880]),
            String::from_utf8_lossy(&golden())
        );
        assert_eq!(file[2880..2880 + 32], pixels());
        assert!(file[2880 + 32..].iter().all(|&byte| byte == 0));

        assert_eq!(
            commanded(&rig.server, FILTER_WHEEL).last().unwrap(),
            "FILTER_SLOT"
        );
        assert_eq!(exposures(&rig.server), 1);

        // A saved frame is not taken again.
        let before = commands(&rig.server);
        let again = refused(rig.path.light(&light(1)).await.unwrap_err());
        assert!(again.contains("already saved"), "{again}");
        let unplanned = refused(rig.path.light(&light(3)).await.unwrap_err());
        assert!(unplanned.contains("not a planned frame"), "{unplanned}");
        assert_eq!(commands(&rig.server), before);

        drop(rig.path);
        assert_eq!(rig.root.files(), [saved_path(1)]);
        let entries = rig.root.entries();
        assert_eq!(
            kinds(&entries),
            [
                "connect",
                "done",
                "connect",
                "done",
                "filter",
                "done",
                "exposure",
                "commit_intent",
                "frame_saved",
                "done"
            ]
        );
    });
}

/// The preview is made from the committed file, so the path says that a frame
/// is saved only once it is on disk, and never for a frame that is not.
#[test]
fn a_saved_frame_is_told_once_and_is_on_disk_by_then() {
    runtime(async {
        let mut rig = rig().await;
        let told = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = told.clone();
        let folder = rig.root.directory();
        rig.path.on_saved(move |saved| {
            // The file is whole when it is told, and the call does not wait.
            let there = fs::read(folder.join(&saved.path)).unwrap();
            log.lock().unwrap().push((saved.frame, there));
        });
        let saved = rig.path.light(&light(1)).await.unwrap();
        let file = fs::read(rig.root.directory().join(&saved.path)).unwrap();
        assert_eq!(*told.lock().unwrap(), [(frame(1), file)]);

        // A frame that is refused is not told.
        rig.path.light(&light(1)).await.unwrap_err();
        assert_eq!(told.lock().unwrap().len(), 1);
    });
}

#[test]
fn a_frame_that_is_not_saved_is_not_told() {
    runtime(async {
        let mut rig = rig().await;
        let told = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = told.clone();
        rig.path.on_saved(move |_| {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        });
        rig.server.short_next_blob(1000);
        why(rig.path.light(&light(1)).await.unwrap_err());
        assert_eq!(told.load(std::sync::atomic::Ordering::SeqCst), 0);
    });
}

#[test]
fn the_exposure_intent_is_synced_before_the_exposure_is_sent() {
    runtime(async {
        let mut rig = rig().await;
        let held = rig.spy.stall_record("\"kind\":\"exposure\"");
        let server = &rig.server;
        let asked = light(1);
        let (saved, ()) = tokio::join!(rig.path.light(&asked), async {
            held.reached().await;
            sleep(Duration::from_millis(200)).await;
            assert_eq!(exposures(server), 0);
            // Nothing of the exposure's settings either.
            assert_eq!(commanded(server, CAMERA), ["CONNECTION"]);
            held.release.send(()).unwrap();
        });
        saved.unwrap();
        assert_eq!(exposures(&rig.server), 1);
    });
}

#[test]
fn an_exposure_intent_that_cannot_be_written_sends_no_exposure() {
    runtime(async {
        let mut rig = rig().await;
        rig.spy.0.lock().unwrap().fail_record = Some("\"kind\":\"exposure\"");
        let error = why(rig.path.light(&light(1)).await.unwrap_err());
        assert!(error.contains("injected"), "{error}");
        sends_nothing_more(&mut rig).await;
        assert_eq!(commanded(&rig.server, CAMERA), ["CONNECTION"]);
        drop(rig.path);
        nothing_saved(&rig.root);
    });
}

#[test]
fn a_short_blob_saves_nothing_and_stops() {
    // Inside the header, and inside the data.
    for length in [1000, 2880 + 10] {
        runtime(async {
            let mut rig = rig().await;
            rig.server.short_next_blob(length);
            let error = why(rig.path.light(&light(1)).await.unwrap_err());
            assert!(error.contains("frame not saved"), "{error}");
            says_the_delivery_failure_once(&error);
            assert_eq!(rig.path.stopped(), Some(error.as_str()));
            sends_nothing_more(&mut rig).await;
            drop(rig.path);
            nothing_saved(&rig.root);
        });
    }
}

#[test]
fn a_lost_image_connection_saves_nothing_and_stops() {
    runtime(async {
        let mut rig = rig().await;
        rig.server.cut_next_blob(2880 + 10);
        let error = why(rig.path.light(&light(1)).await.unwrap_err());
        assert!(error.contains("frame not saved"), "{error}");
        says_the_delivery_failure_once(&error);
        sends_nothing_more(&mut rig).await;
        drop(rig.path);
        nothing_saved(&rig.root);
        // What had arrived is kept, unverified.
        assert_eq!(rig.root.files(), [part_path(1, 1)]);
    });
}

#[test]
fn a_disconnect_during_the_exposure_saves_nothing_and_stops() {
    runtime(async {
        let mut rig = rig().await;
        let server = &rig.server;
        let asked = light(1);
        let mut long = asked.clone();
        long.seconds = 30.0;
        let (result, ()) = tokio::join!(rig.path.light(&long), async {
            while exposures(server) == 0 {
                sleep(Duration::from_millis(5)).await;
            }
            server.drop_connections();
        });
        let error = why(result.unwrap_err());
        assert!(error.contains("frame not saved"), "{error}");
        says_the_delivery_failure_once(&error);
        sends_nothing_more(&mut rig).await;
        drop(rig.path);
        nothing_saved(&rig.root);
    });
}

/// The ZWO driver rounds a width down without saying so in `CCD_FRAME`
/// (issue #188): here the camera reads 6 wide and delivers 4. The pixels can
/// be read, so they are quarantined, with the size as delivered, and the
/// frame is not saved.
#[test]
fn an_image_narrower_than_the_camera_reads_is_quarantined_not_saved() {
    runtime(async {
        let mut rig = rig().await;
        for (name, member) in [("CCD_INFO", "CCD_MAX_X"), ("CCD_FRAME", "WIDTH")] {
            rig.server.update(CAMERA, name, State::Ok, &[(member, "6")]);
        }
        until(&rig.client, |s| {
            s.number(CAMERA, "CCD_FRAME", "WIDTH").settled() == Some(&6.0)
        })
        .await;
        let error = why(rig.path.light(&light(1)).await.unwrap_err());
        assert!(error.contains("NAXIS1 differs"), "{error}");
        assert!(error.contains("quarantine/"), "{error}");
        // The camera's answer quotes the commit's reason back: it is not said
        // again.
        for once in ["frame not saved", "NAXIS1 differs", "was kept"] {
            assert_eq!(error.matches(once).count(), 1, "{once}: {error}");
        }
        assert!(
            error.ends_with("; the camera: the image was not delivered"),
            "{error}"
        );
        sends_nothing_more(&mut rig).await;
        drop(rig.path);
        let quarantined = format!("quarantine/{}.a1.fits", frame(1));
        assert_eq!(rig.root.files(), std::slice::from_ref(&quarantined));
        let kinds = kinds(&rig.root.entries());
        assert!(!kinds.iter().any(|k| k == "frame_saved"), "{kinds:?}");
        assert!(!kinds.iter().any(|k| k == "commit_intent"), "{kinds:?}");
        assert!(kinds.iter().any(|k| k == "frame_not_saved"), "{kinds:?}");
        let file = fs::read(rig.root.directory().join(&quarantined)).unwrap();
        let header = String::from_utf8_lossy(&file[..2880]).into_owned();
        // The size that was delivered, which is not the one the camera read.
        assert!(
            header.contains("NAXIS1  =                    4"),
            "{header}"
        );
    });
}

/// What the file must say is taken from the reports before the wheel moves.
/// The wheel's answer is held here until the camera has reported another size,
/// so the change always falls inside the move.
#[test]
fn a_size_that_changes_during_the_wheel_move_stops_the_path_with_nothing_exposed() {
    runtime(async {
        let mut rig = rig().await;
        rig.server.ignore_next(FILTER_WHEEL, "FILTER_SLOT");
        let server = &rig.server;
        let during_the_move = async {
            let deadline = Instant::now() + LONG;
            while !commanded(server, FILTER_WHEEL).contains(&"FILTER_SLOT".to_owned()) {
                assert!(Instant::now() < deadline, "the wheel was not told to move");
                sleep(Duration::from_millis(5)).await;
            }
            for (name, member) in [("CCD_INFO", "CCD_MAX_X"), ("CCD_FRAME", "WIDTH")] {
                server.update(CAMERA, name, State::Ok, &[(member, "6")]);
            }
            let slot = [("FILTER_SLOT_VALUE", "2")];
            server.update(FILTER_WHEEL, "FILTER_SLOT", State::Ok, &slot);
        };
        let light = light(1);
        let (taken, ()) = tokio::join!(rig.path.light(&light), during_the_move);
        let error = why(taken.unwrap_err());
        assert!(
            error.contains("what the camera or the wheel reports changed"),
            "{error}"
        );
        assert_eq!(exposures(&rig.server), 0);
        sends_nothing_more(&mut rig).await;
        drop(rig.path);
        nothing_saved(&rig.root);
    });
}

/// Neither stops the store's frames by itself, so the path has to.
#[test]
fn a_taken_name_or_a_differing_read_back_stops_the_path() {
    runtime(async {
        let mut rig = rig().await;
        let taken = rig.root.directory().join(saved_path(1));
        fs::create_dir_all(taken.parent().unwrap()).unwrap();
        fs::write(&taken, b"an earlier file").unwrap();
        let error = why(rig.path.light(&light(1)).await.unwrap_err());
        assert!(error.contains("renaming"), "{error}");
        sends_nothing_more(&mut rig).await;
        assert_eq!(fs::read(&taken).unwrap(), b"an earlier file");
    });
    runtime(async {
        let mut rig = rig().await;
        rig.spy.0.lock().unwrap().corrupt_reads = true;
        let error = why(rig.path.light(&light(1)).await.unwrap_err());
        assert!(error.contains("read back differs"), "{error}");
        sends_nothing_more(&mut rig).await;
        drop(rig.path);
        nothing_saved(&rig.root);
    });
}

#[test]
fn a_frame_saved_but_not_followed_by_its_outcome_stops_the_path() {
    runtime(async {
        let mut rig = rig().await;
        // The exposure's outcome is the one record that says this.
        rig.spy.0.lock().unwrap().fail_record = Some("the image was delivered");
        let saved = rig.path.light(&light(1)).await.unwrap();
        assert!(rig.path.stopped().unwrap().contains("injected"));
        assert!(rig.root.directory().join(saved.path).is_file());
        sends_nothing_more(&mut rig).await;
    });
}

#[test]
fn a_capture_nobody_waits_for_any_more_stops_the_path() {
    runtime(async {
        let mut rig = rig().await;
        let mut long = light(1);
        long.seconds = 30.0;
        let server = &rig.server;
        tokio::select! {
            result = rig.path.light(&long) => panic!("finished: {result:?}"),
            () = async {
                while exposures(server) == 0 {
                    sleep(Duration::from_millis(5)).await;
                }
            } => {}
        }
        assert!(rig.path.stopped().unwrap().contains("left unfinished"));
        sends_nothing_more(&mut rig).await;
    });
}

#[test]
fn both_roles_must_be_assigned_to_devices_of_their_own() {
    runtime(async {
        let (server, spy, root) = (fake(), Spy::default(), TempRoot::new());
        let session = create(&root, &spy).await;
        let mut missing = config(&root, server.address());
        missing.filter_wheel = None;
        let mut same = config(&root, server.address());
        same.filter_wheel = same.camera.clone();
        for (config, expected) in [
            (missing, "no filter wheel is configured"),
            (same, "name one device"),
        ] {
            let result = connect_devices(&config, DEADLINES, &session).await;
            let error = result.err().unwrap().to_string();
            assert!(error.contains(expected), "{error}");
        }
        assert_eq!(commands(&server), 0);
    });
}

#[test]
fn without_room_nothing_is_moved_or_exposed_and_it_may_be_asked_again() {
    runtime(async {
        let mut rig = rig().await;
        rig.spy.0.lock().unwrap().free = Some(1 << 20);
        let before = commands(&rig.server);
        let error = refused(rig.path.light(&light(1)).await.unwrap_err());
        assert!(error.contains("not enough free space"), "{error}");
        assert_eq!(commands(&rig.server), before);
        assert_eq!(rig.path.stopped(), None);
        rig.spy.0.lock().unwrap().free = None;
        assert_eq!(rig.path.light(&light(1)).await.unwrap().attempt, 1);
    });
}

#[test]
fn a_camera_not_ready_to_expose_gets_no_intent_and_no_command() {
    runtime(async {
        let mut rig = rig().await;
        let value = [("CCD_EXPOSURE_VALUE", "12")];
        rig.server
            .update(CAMERA, "CCD_EXPOSURE", State::Busy, &value);
        until(&rig.client, |s| {
            s.number(CAMERA, "CCD_EXPOSURE", "CCD_EXPOSURE_VALUE")
                .settled()
                .is_none()
        })
        .await;
        let before = commands(&rig.server);
        let error = refused(rig.path.light(&light(1)).await.unwrap_err());
        assert!(error.contains("the camera reports busy"), "{error}");
        assert_eq!(commands(&rig.server), before);
        drop(rig.path);
        assert_eq!(
            kinds(&rig.root.entries()),
            ["connect", "done", "connect", "done"]
        );
    });
}

#[test]
fn a_wheel_that_has_not_said_where_it_is_gets_no_command() {
    for state in [State::Idle, State::Busy] {
        runtime(async {
            let mut rig = rig().await;
            rig.server.update(FILTER_WHEEL, "FILTER_SLOT", state, &[]);
            until(&rig.client, |s| {
                let slot = s.number(FILTER_WHEEL, "FILTER_SLOT", "FILTER_SLOT_VALUE");
                !matches!(&slot, Reading::Settled(slot) if slot.state() == IdleOrOk::Ok)
            })
            .await;
            let before = commands(&rig.server);
            let error = refused(rig.path.light(&light(1)).await.unwrap_err());
            assert!(error.contains("position is unknown"), "{error}");
            assert_eq!(commands(&rig.server), before);
        });
    }
}

#[test]
fn a_filter_that_fails_to_move_sends_no_exposure() {
    runtime(async {
        let mut rig = rig().await;
        rig.server.alert_next(FILTER_WHEEL, "FILTER_SLOT");
        let error = why(rig.path.light(&light(1)).await.unwrap_err());
        assert!(error.contains("filter slot 2"), "{error}");
        sends_nothing_more(&mut rig).await;
        assert_eq!(commanded(&rig.server, CAMERA), ["CONNECTION"]);
        drop(rig.path);
        assert_eq!(kinds(&rig.root.entries())[4..], ["filter", "failed"]);
    });
}

#[test]
fn a_color_filter_array_is_taken_from_the_camera_or_nothing_is_started() {
    let array = |pattern: &str, state| {
        let members = [
            ("CFA_OFFSET_X", "0"),
            ("CFA_OFFSET_Y", "0"),
            ("CFA_TYPE", pattern),
        ];
        let members = members.iter().map(|(m, v)| Member::new(m, v)).collect();
        let mut property = Property::new(CAMERA, "CCD_CFA", Kind::Text, "rw", members);
        property.state = state;
        property
    };
    for (pattern, state, refusal) in [
        ("RGGB", State::Ok, None),
        ("CMYG", State::Ok, Some("not supported")),
        ("RGGB", State::Alert, Some("is unknown")),
    ] {
        runtime(async {
            let mut rig = rig().await;
            rig.server.define(array(pattern, state));
            until(&rig.client, |s| {
                !format!("{:?}", s.members(CAMERA, "CCD_CFA")).contains("NeverReported")
            })
            .await;
            rig.server.set_image(delivery_with(&[
                "BAYERPAT= 'RGGB'",
                "XBAYROFF=                    0",
                "YBAYROFF=                    0",
            ]));
            let before = commands(&rig.server);
            let result = rig.path.light(&light(1)).await;
            match refusal {
                None => {
                    let saved = result.unwrap();
                    let file = fs::read(rig.root.directory().join(saved.path)).unwrap();
                    let header = String::from_utf8_lossy(&file[..2880]);
                    assert!(header.contains("BAYERPAT= 'RGGB    '"), "{header}");
                }
                Some(expected) => {
                    let error = refused(result.unwrap_err());
                    assert!(error.contains(expected), "{error}");
                    assert_eq!(commands(&rig.server), before);
                }
            }
        });
    }
}

#[test]
fn no_sync_runs_on_an_executor_thread() {
    // A current-thread runtime: this thread is the executor.
    let executor = thread::current().id();
    runtime(async {
        let mut rig = rig().await;
        let created = rig.spy.0.lock().unwrap().syncs.len();
        assert!(created > 0);
        rig.path.light(&light(1)).await.unwrap();
        let captured = rig.spy.0.lock().unwrap().syncs.len();
        // At least the five of one frame.
        assert!(captured >= created + 5, "{created} {captured}");
        // A failed delivery is recorded and synced too.
        rig.server.short_next_blob(2880 + 10);
        rig.path.light(&light(2)).await.unwrap_err();
        drop(rig.path);
        let session = reopen(&rig.root, &rig.spy).await.unwrap();
        assert!(rig.spy.0.lock().unwrap().syncs.len() > captured);
        drop(session);
        let syncs = &rig.spy.0.lock().unwrap().syncs;
        assert!(!syncs.contains(&executor));
    });
}

#[test]
fn a_slow_commit_does_not_delay_a_status_update() {
    runtime(async {
        let mut rig = rig().await;
        let held = rig.spy.stall_frame_sync();
        let (server, client) = (&rig.server, &rig.client);
        let asked = light(1);
        let capturing = async {
            let saved = rig.path.light(&asked).await;
            saved.map(|saved| (saved, std::time::Instant::now()))
        };
        let watching = async {
            held.reached().await;
            let value = [("CCD_TEMPERATURE_VALUE", "-5")];
            server.update(CAMERA, "CCD_TEMPERATURE", State::Ok, &value);
            until(client, |s| {
                s.number(CAMERA, "CCD_TEMPERATURE", "CCD_TEMPERATURE_VALUE")
                    .settled()
                    == Some(&-5.0)
            })
            .await;
            let seen = std::time::Instant::now();
            held.release.send(()).unwrap();
            seen
        };
        let (saved, seen) = tokio::join!(capturing, watching);
        // The update was seen while the commit was still held.
        assert!(saved.unwrap().1 >= seen);
    });
}

/// A role check that stops without disconnecting leaves the device
/// commandable (issue #173). Nothing is sent to the camera after it.
#[test]
fn a_camera_role_stop_sends_the_camera_nothing_more() {
    runtime(async {
        let rig = rig().await;
        drop(rig.path);
        // Connected, with a serial that cannot be read.
        let serial = [("SN", CAMERA_SERIAL)];
        rig.server
            .update(CAMERA, "Serial Number", State::Alert, &serial);
        let before = commands(&rig.server);
        let session = reopen(&rig.root, &rig.spy).await.unwrap();
        let error = devices(&rig.root, &rig.server, &session)
            .await
            .err()
            .unwrap();
        assert!(
            error.to_string().contains("serial cannot be read"),
            "{error}"
        );
        sleep(Duration::from_millis(100)).await;
        assert_eq!(commands(&rig.server), before);
    });
}

#[test]
fn a_wheel_role_stop_sends_the_camera_nothing_more() {
    runtime(async {
        let (server, spy, root) = (fake(), Spy::default(), TempRoot::new());
        server.set_serial(FILTER_WHEEL, Some("EXAMPLE-OTHER-WHEEL"));
        let session = create(&root, &spy).await;
        let error = devices(&root, &server, &session).await.err().unwrap();
        assert!(matches!(error, DeviceError::Role(_)), "{error}");
        sleep(Duration::from_millis(100)).await;
        assert_eq!(commanded(&server, CAMERA), ["CONNECTION"]);
        // Its connect and its disconnect for the mismatch.
        assert_eq!(
            commanded(&server, FILTER_WHEEL),
            ["CONNECTION", "CONNECTION"]
        );
    });
}

#[test]
fn a_resumed_session_takes_a_new_attempt_and_keeps_what_is_saved() {
    runtime(async {
        let mut rig = rig().await;
        rig.path.light(&light(1)).await.unwrap();
        rig.server.cut_next_blob(2880 + 10);
        rig.path.light(&light(2)).await.unwrap_err();
        drop(rig.path);
        let kept = fs::read(rig.root.directory().join(part_path(2, 1))).unwrap();

        let session = reopen(&rig.root, &rig.spy).await.unwrap();
        assert!(session.report.is_some());
        let devices = devices(&rig.root, &rig.server, &session).await.unwrap();
        until(&devices.client, |s| {
            s.number(CAMERA, "CCD_EXPOSURE", "CCD_EXPOSURE_VALUE")
                .settled()
                .is_some()
        })
        .await;
        let mut path = capture(session, devices);
        let error = refused(path.light(&light(1)).await.unwrap_err());
        assert!(error.contains("already saved"), "{error}");
        assert_eq!(path.light(&light(2)).await.unwrap().attempt, 2);
        assert_eq!(
            fs::read(rig.root.directory().join(part_path(2, 1))).unwrap(),
            kept
        );
    });
}

#[test]
fn a_session_is_not_resumed_over_a_finding_or_an_unresolved_step() {
    // A saved frame that is gone.
    runtime(async {
        let mut rig = rig().await;
        rig.path.light(&light(1)).await.unwrap();
        drop(rig.path);
        fs::remove_file(rig.root.directory().join(saved_path(1))).unwrap();
        let before = rig.server.received().len();
        let error = reopen(&rig.root, &rig.spy).await.err().unwrap();
        assert!(matches!(error, SessionError::Stopped { .. }), "{error}");
        let shown = error.to_string();
        assert!(shown.contains("missing or changed"), "{shown}");
        assert_eq!(rig.server.received().len(), before);
    });
    // A filter move with no outcome: it is not repeated unasked (ADR 0008).
    runtime(async {
        let (spy, root) = (Spy::default(), TempRoot::new());
        let session = create(&root, &spy).await;
        let (_, written) = session.journal.step_intent(Intent {
            step: Step::Filter { slot: 2 },
            command_id: None,
            cutoff: false,
        });
        written.await.unwrap();
        drop(session);
        // And again on a later start, until the operator resolves it.
        for _ in 0..2 {
            let error = reopen(&root, &spy).await.err().unwrap();
            let shown = error.to_string();
            assert!(shown.contains("(select filter slot 2)"), "{shown}");
        }
    });
}

/// The wheel's step with no outcome, after the operator has decided: the
/// session opens on every later start, the wheel is read and selected again,
/// and the frame is saved (docs/06-session-journal.md, "Resolving an unknown
/// step").
#[test]
fn a_resolved_filter_move_lets_the_session_open_and_capture() {
    runtime(async {
        let (spy, root, server) = (Spy::default(), TempRoot::new(), fake());
        let session = create(&root, &spy).await;
        let (_, written) = session.journal.step_intent(Intent {
            step: Step::Filter { slot: 2 },
            command_id: None,
            cutoff: false,
        });
        written.await.unwrap();
        drop(session);

        let error = reopen(&root, &spy).await.err().unwrap();
        let shown = error.to_string();
        assert!(shown.contains("step 1"), "{shown}");
        assert!(shown.contains("(select filter slot 2)"), "{shown}");
        assert!(
            shown.contains("which slot it is at, is not known"),
            "{shown}"
        );

        drop(root.released());
        let report = resolve_step(
            root.path().to_owned(),
            session_id(),
            "run-2".into(),
            spy.environment(),
            Box::new(spy.clone()),
            Resolution {
                step: 1,
                command_id: "command-1".into(),
                shown_state: None,
            },
            |_| {},
        )
        .await
        .unwrap();
        assert_eq!(report.unknown_steps, []);

        // Replayed over two more starts.
        drop(reopen(&root, &spy).await.unwrap());
        let session = reopen(&root, &spy).await.unwrap();
        // Nothing was sent to any device by deciding or opening.
        assert_eq!(server.received().len(), 0);
        let devices = devices(&root, &server, &session).await.unwrap();
        let wheel_before = commanded(&server, FILTER_WHEEL).len();
        until(&devices.client, |s| {
            s.number(CAMERA, "CCD_EXPOSURE", "CCD_EXPOSURE_VALUE")
                .settled()
                .is_some()
        })
        .await;
        let mut path = capture(session, devices);
        path.light(&light(1)).await.unwrap();
        // The wheel was asked again, not assumed to be where it was.
        assert!(commanded(&server, FILTER_WHEEL).len() > wheel_before);
        drop(path);
        let resolved = root
            .entries()
            .into_iter()
            .filter(|entry| matches!(entry, Entry::OperatorResolved { .. }))
            .count();
        assert_eq!(resolved, 1);
    });
}

#[test]
fn a_mount_step_with_no_outcome_is_not_resolved_here_and_sends_nothing() {
    runtime(async {
        let (spy, root, server) = (Spy::default(), TempRoot::new(), fake());
        let session = create(&root, &spy).await;
        let (_, written) = session.journal.step_intent(Intent {
            step: Step::TrackingOff,
            command_id: None,
            cutoff: false,
        });
        written.await.unwrap();
        drop(session);
        drop(root.released());
        let error = resolve_step(
            root.path().to_owned(),
            session_id(),
            "run-2".into(),
            spy.environment(),
            Box::new(spy.clone()),
            Resolution {
                step: 1,
                command_id: "command-1".into(),
                shown_state: None,
            },
            |_| {},
        )
        .await
        .unwrap_err();
        assert!(matches!(error, ResolutionError::Refused(_)), "{error}");
        let error = reopen(&root, &spy).await.err().unwrap();
        assert!(matches!(error, SessionError::Stopped { .. }), "{error}");
        assert_eq!(server.received().len(), 0);
    });
}

/// An exposure that this core did not start (one from before a restart, say)
/// ends and its image arrives. The core has no frame for it: the image is kept
/// under `unclaimed/` with no frame ID, and nothing is recorded as saved.
#[test]
fn an_image_no_exposure_waits_for_is_kept_unclaimed() {
    use std::io::Write;
    use std::net::TcpStream;

    runtime(async {
        let (server, spy, root) = (fake(), Spy::default(), TempRoot::new());
        let session = create(&root, &spy).await;
        let unclaimed = session.unclaimed.clone();
        let devices = devices(&root, &server, &session).await.unwrap();
        let _path = capture(session, devices);
        let mut other = TcpStream::connect(server.address()).unwrap();
        writeln!(
            other,
            "<newNumberVector device=\"{CAMERA}\" name=\"CCD_EXPOSURE\">\
             <oneNumber name=\"CCD_EXPOSURE_VALUE\">0.05</oneNumber></newNumberVector>"
        )
        .unwrap();
        let kept = "unclaimed/image-0001.fits";
        // The notice comes once the file is synced and named.
        let deadline = Instant::now() + LONG;
        let mut notices = Vec::new();
        while notices.is_empty() {
            assert!(Instant::now() < deadline, "{:?}", root.files());
            sleep(Duration::from_millis(5)).await;
            notices = unclaimed.take_notices();
        }
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert!(notices[0].to_string().contains(kept), "{notices:?}");
        assert_eq!(root.files(), [kept]);

        let file = fs::read(root.directory().join(kept)).unwrap();
        let header = String::from_utf8_lossy(&file[..2880]).into_owned();
        assert!(!header.contains("PVFRAME"), "{header}");
        assert!(!header.contains("OBJECT"), "{header}");
        assert!(header.contains("PVSESSN"), "{header}");
        assert_eq!(file[2880..2880 + 32], pixels());
        // Not a frame: the journal has no record of it. (The image stream
        // still holds the journal, so the file is read.)
        let journal = fs::read_to_string(root.directory().join("journal.jsonl")).unwrap();
        for recorded in [
            "\"exposure\"",
            "commit_intent",
            "frame_saved",
            "not_saved",
            "not_kept",
        ] {
            assert!(!journal.contains(recorded), "{recorded}: {journal}");
        }
    });
}
