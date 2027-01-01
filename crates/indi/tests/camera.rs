//! The camera adapter against the fake INDI server.

mod common;

#[path = "common/journal.rs"]
mod journal;

use std::future::Future;
use std::io::Write;
use std::net::TcpStream;
use std::pin::pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{LONG, runtime, unknown_because, until};
use journal::Journal;
use postvorta_indi::{CameraDeadlines, Client, IndiCamera};
use postvorta_model::{
    Camera, CameraReport, CoolerSetting, CoolerState, ExposureRequest, FrameSink, FrameSize,
    FrameType, Link, Outcome, Reading, Serial, SinkError, StepKind, UnclaimedImages, Why,
};
use postvorta_testkit::indi::{
    CAMERA, FILTER_WHEEL, FakeIndiServer, Kind, Member, Property, State,
};
use tokio::time::{Instant, sleep, timeout};

const SERIAL: &str = "EXAMPLE-CAMERA-0001";
/// For the deadlines a test means to reach.
const SHORT: Duration = Duration::from_millis(500);
/// Every deadline long enough that only a fault reaches it.
const PATIENT: CameraDeadlines = CameraDeadlines {
    connect: LONG,
    command: LONG,
    cooler: LONG,
    start: LONG,
    download: LONG,
};
/// For a test that waits for an image that does not come.
const IMAGE_SOON: CameraDeadlines = CameraDeadlines {
    download: SHORT,
    ..PATIENT
};
/// For a test that waits for an answer that does not come.
const ANSWER_SOON: CameraDeadlines = CameraDeadlines {
    command: SHORT,
    cooler: SHORT,
    start: SHORT,
    download: SHORT,
    ..PATIENT
};

/// How a delivery into a sink ended.
#[derive(Debug, PartialEq)]
enum End {
    Saved(usize),
    Failed(String),
}

#[derive(Default)]
enum Fault {
    #[default]
    None,
    RefusesData,
    Panics,
    /// `finish` returns once told to.
    SlowFinish(Receiver<()>),
    /// `fail` returns once told to.
    SlowFail(Receiver<()>),
}

struct Sink {
    bytes: usize,
    fault: Fault,
    end: Sender<End>,
}

impl FrameSink for Sink {
    fn begin(&mut self, _length: u64) -> Result<(), SinkError> {
        Ok(())
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), SinkError> {
        match self.fault {
            Fault::RefusesData => Err(SinkError("the disk is full".to_string())),
            Fault::Panics => panic!("a sink that panics, as the test asks"),
            _ => {
                self.bytes += bytes.len();
                Ok(())
            }
        }
    }

    fn finish(&mut self) -> Result<(), SinkError> {
        if let Fault::SlowFinish(release) = &self.fault {
            let _ = release.recv_timeout(LONG);
        }
        let _ = self.end.send(End::Saved(self.bytes));
        Ok(())
    }

    fn fail(&mut self, reason: &str) {
        if let Fault::SlowFail(release) = &self.fault {
            let _ = release.recv_timeout(LONG);
        }
        let _ = self.end.send(End::Failed(reason.to_string()));
    }
}

fn sink_with(fault: Fault) -> (Sink, Receiver<End>) {
    let (end, ended) = mpsc::channel();
    let sink = Sink {
        bytes: 0,
        fault,
        end,
    };
    (sink, ended)
}

fn sink() -> (Sink, Receiver<End>) {
    sink_with(Fault::None)
}

struct Strays(Mutex<Sender<Receiver<End>>>);

impl UnclaimedImages for Strays {
    fn sink(&self) -> Result<Box<dyn FrameSink>, SinkError> {
        let (sink, ended) = sink();
        let _ = self.0.lock().unwrap().send(ended);
        Ok(Box::new(sink))
    }
}

struct Rig {
    server: FakeIndiServer,
    client: Client,
    camera: IndiCamera,
    strays: Receiver<Receiver<End>>,
}

async fn unconnected(deadlines: CameraDeadlines) -> Rig {
    let server = FakeIndiServer::start().unwrap();
    server.set_serial(CAMERA, Some(SERIAL));
    let (client, mut claims) = Client::new(server.address());
    client.connect(LONG).await.unwrap();
    until(&client, |s| {
        s.switch(CAMERA, "CONNECTION", "CONNECT")
            .settled()
            .is_some()
    })
    .await;
    Rig {
        camera: IndiCamera::new(claims.take(CAMERA).unwrap(), deadlines),
        server,
        client,
        strays: mpsc::channel().1,
    }
}

async fn reports(rig: &Rig, done: impl Fn(&CameraReport) -> bool) -> CameraReport {
    let deadline = Instant::now() + LONG;
    loop {
        let report = rig.camera.report();
        if done(&report) {
            return report;
        }
        assert!(Instant::now() < deadline, "{report:?}");
        sleep(Duration::from_millis(5)).await;
    }
}

/// Connected, with its properties in and a place for unclaimed images.
async fn ready_with(deadlines: CameraDeadlines) -> Rig {
    let mut rig = unconnected(deadlines).await;
    let (sender, strays) = mpsc::channel();
    rig.strays = strays;
    rig.camera
        .keep_unclaimed(Arc::new(Strays(Mutex::new(sender))));
    assert_eq!(rig.camera.connect().await, Outcome::Done);
    reports(&rig, |r| {
        r.serial.settled().is_some() && r.size.settled().is_some()
    })
    .await;
    until(&rig.client, |s| {
        s.members(CAMERA, "FLIP").settled().is_some()
    })
    .await;
    rig
}

async fn ready() -> Rig {
    ready_with(PATIENT).await
}

fn light() -> ExposureRequest {
    ExposureRequest {
        frame_type: FrameType::Light,
        seconds: 0.05,
        gain: 139,
        offset: 21,
    }
}

fn seconds(seconds: f64) -> ExposureRequest {
    ExposureRequest { seconds, ..light() }
}

/// The names of the properties the fake was sent commands for.
fn commanded(server: &FakeIndiServer) -> Vec<String> {
    server
        .received()
        .into_iter()
        .filter(|r| r.element.name.starts_with("new"))
        .filter_map(|r| r.element.attribute("name").map(str::to_string))
        .filter(|name| name != "CONNECTION")
        .collect()
}

fn exposures(server: &FakeIndiServer) -> usize {
    let sent = commanded(server);
    sent.iter().filter(|n| *n == "CCD_EXPOSURE").count()
}

fn why(outcome: &Outcome) -> &str {
    match outcome {
        Outcome::Done => "done",
        Outcome::Refused(why) | Outcome::Failed(why) | Outcome::Unknown(why) => why,
    }
}

#[track_caller]
fn refused(outcome: Outcome) -> String {
    match outcome {
        Outcome::Refused(why) => why,
        other => panic!("not refused: {other:?}"),
    }
}

async fn exposes(rig: &Rig) {
    let (sink, ended) = sink();
    assert_eq!(rig.camera.expose(light(), sink).await, Outcome::Done);
    assert_eq!(ended.try_recv(), Ok(End::Saved(5760)));
}

fn ended(ended: &Receiver<End>) -> End {
    ended.recv_timeout(LONG).unwrap()
}

/// Waits until the fake is exposing. The client reads busy from the moment it
/// sends, which is before that.
async fn exposing(rig: &Rig) {
    let deadline = Instant::now() + LONG;
    while !rig
        .server
        .property(CAMERA, "CCD_EXPOSURE")
        .is_some_and(|p| p.state == State::Busy)
    {
        assert!(Instant::now() < deadline);
        sleep(Duration::from_millis(5)).await;
    }
}

/// Runs `during` once the camera is exposing.
async fn while_exposing<T>(
    rig: &Rig,
    exposure: impl Future<Output = Outcome>,
    during: impl Future<Output = T>,
) -> (Outcome, T) {
    tokio::join!(exposure, async {
        exposing(rig).await;
        during.await
    })
}

/// Changes a property of the fake and waits until the client has it. The
/// stream is in order, so a property defined afterwards arrives afterwards.
async fn change(rig: &Rig, name: &str, state: State, values: &[(&str, &str)]) {
    static MARKS: AtomicUsize = AtomicUsize::new(0);
    rig.server.update(CAMERA, name, state, values);
    let mark = format!("MARK_{}", MARKS.fetch_add(1, Ordering::SeqCst));
    let members = vec![Member::new("TEXT", "")];
    let property = Property::new(CAMERA, &mark, Kind::Text, "ro", members);
    rig.server.define(property);
    until(&rig.client, |s| {
        s.members(CAMERA, &mark).settled().is_some()
    })
    .await;
}

async fn delete(rig: &Rig, name: &str) {
    rig.server.delete(CAMERA, Some(name));
    until(&rig.client, |s| s.members(CAMERA, name).settled().is_none()).await;
}

#[test]
fn the_report_holds_what_the_camera_reports() {
    runtime(async {
        let rig = unconnected(PATIENT).await;
        let before = rig.camera.report();
        assert_eq!(before.connection.settled(), Some(&Link::Disconnected));
        unknown_because(before.temperature_celsius, Why::NeverReported);
        unknown_because(before.cooler, Why::NeverReported);
        unknown_because(before.exposure_seconds, Why::NeverReported);

        assert_eq!(rig.camera.connect().await, Outcome::Done);
        let report = reports(&rig, |r| r.serial.settled().is_some()).await;
        assert_eq!(report.connection.settled(), Some(&Link::Connected));
        assert_eq!(
            report.serial.settled(),
            Some(&Serial::new(SERIAL.to_string()))
        );
        assert_eq!(
            report.size.settled(),
            Some(&FrameSize {
                width: 4,
                height: 4
            })
        );
        assert_eq!(report.pixel_size.settled().unwrap().x_um, 3.8);
        // A mono camera reports no filter array.
        unknown_because(report.bayer, Why::NeverReported);
        let report = reports(&rig, |r| r.temperature_celsius.settled().is_some()).await;
        assert_eq!(report.temperature_celsius.settled(), Some(&20.0));
        assert_eq!(report.cooler.settled(), Some(&CoolerState::Off));
        assert_eq!(report.gain.settled(), Some(&0.0));
        assert_eq!(report.offset.settled(), Some(&8.0));
        assert!(!format!("{report:?}").contains(SERIAL));

        // The Idle zero a driver starts with is not a temperature.
        let zero = [("CCD_TEMPERATURE_VALUE", "0")];
        change(&rig, "CCD_TEMPERATURE", State::Idle, &zero).await;
        unknown_because(rig.camera.report().temperature_celsius, Why::Unreadable);
        change(&rig, "CCD_TEMPERATURE", State::Ok, &zero).await;
        assert_eq!(
            rig.camera.report().temperature_celsius.settled(),
            Some(&0.0)
        );
        change(&rig, "CCD_TEMPERATURE", State::Alert, &[]).await;
        let alert = rig.camera.report().temperature_celsius;
        assert!(matches!(alert, Reading::Alert(_)), "{alert:?}");

        assert_eq!(rig.camera.disconnect().await, Outcome::Done);
        let after = rig.camera.report();
        assert_eq!(after.connection.settled(), Some(&Link::Disconnected));
        unknown_because(after.temperature_celsius, Why::Deleted);
    });
}

#[test]
fn an_exposure_sets_type_gain_and_offset_and_delivers_its_image() {
    for (frame_type, member) in [
        (FrameType::Light, "FRAME_LIGHT"),
        (FrameType::Dark, "FRAME_DARK"),
        (FrameType::Bias, "FRAME_BIAS"),
    ] {
        runtime(async {
            let rig = ready().await;
            let (sink, delivered) = sink();
            let request = ExposureRequest {
                frame_type,
                ..light()
            };
            assert_eq!(rig.camera.expose(request, sink).await, Outcome::Done);
            assert_eq!(ended(&delivered), End::Saved(5760));

            let types = rig.server.property(CAMERA, "CCD_FRAME_TYPE").unwrap();
            let on: Vec<_> = types.members.iter().filter(|m| m.value == "On").collect();
            assert_eq!(on.len(), 1);
            assert_eq!(on[0].name, member);
            let controls = rig.server.property(CAMERA, "CCD_CONTROLS").unwrap();
            let values: Vec<_> = controls.members.iter().map(|m| &*m.value).collect();
            // The other controls keep what they read.
            assert_eq!(values, ["139", "21", "40"]);
            // The settings come first, and only the ones that differ.
            let sent = commanded(&rig.server);
            let expected: &[&str] = if frame_type == FrameType::Light {
                &["CCD_CONTROLS", "CCD_EXPOSURE"]
            } else {
                &["CCD_FRAME_TYPE", "CCD_CONTROLS", "CCD_EXPOSURE"]
            };
            assert_eq!(sent, expected);
            assert!(rig.strays.try_recv().is_err());
        });
    }
}

#[test]
fn a_running_exposure_reads_busy_and_takes_no_second_one() {
    runtime(async {
        let rig = ready().await;
        let (first, delivered) = sink();
        let during = async {
            let (second, second_ended) = sink();
            refused(rig.camera.expose(light(), second).await);
            assert!(second_ended.try_recv().is_err());
            assert_eq!(rig.camera.report().exposure_seconds.settled(), None);
        };
        let exposure = rig.camera.expose(seconds(0.5), first);
        let (outcome, ()) = while_exposing(&rig, exposure, during).await;
        assert_eq!(outcome, Outcome::Done);
        assert_eq!(ended(&delivered), End::Saved(5760));
        assert_eq!(exposures(&rig.server), 1);
    });
}

#[test]
fn a_start_that_is_not_acknowledged_ends_unknown_at_its_own_deadline() {
    runtime(async {
        // The download's deadline and the exposure's time are both long.
        let rig = ready_with(CameraDeadlines {
            start: SHORT,
            ..PATIENT
        })
        .await;
        rig.server.ignore_next(CAMERA, "CCD_EXPOSURE");
        let (first, delivered) = sink();
        let exposure = rig.camera.expose(seconds(30.0), first);
        let outcome = timeout(LONG / 2, exposure).await.expect("still waiting");
        assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
        assert!(why(&outcome).contains("start"), "{outcome:?}");
        assert!(matches!(ended(&delivered), End::Failed(_)));
        let (second, _) = sink();
        assert!(refused(rig.camera.expose(light(), second).await).contains("on its way"));
        assert_eq!(exposures(&rig.server), 1);
    });
}

#[test]
fn an_acknowledged_exposure_may_outlast_the_start_deadline() {
    runtime(async {
        let rig = ready_with(CameraDeadlines {
            start: SHORT,
            ..PATIENT
        })
        .await;
        let (first, delivered) = sink();
        let outcome = rig.camera.expose(seconds(1.5), first).await;
        assert_eq!(outcome, Outcome::Done);
        assert_eq!(delivered.try_recv(), Ok(End::Saved(5760)));
    });
}

/// The camera acknowledges, and then neither answers nor sends an image. The
/// start's deadline, which is long, is not added to the download's.
#[test]
fn an_acknowledged_exposure_with_no_image_and_no_answer_ends_at_the_download_deadline() {
    runtime(async {
        let rig = ready_with(IMAGE_SOON).await;
        rig.server.ignore_next(CAMERA, "CCD_EXPOSURE");
        let (first, delivered) = sink();
        let during = async {
            while exposures(&rig.server) == 0 {
                sleep(Duration::from_millis(5)).await;
            }
            rig.server.update(CAMERA, "CCD_EXPOSURE", State::Busy, &[]);
        };
        let exposure = timeout(LONG / 2, rig.camera.expose(light(), first));
        let (outcome, ()) = tokio::join!(exposure, during);
        let outcome = outcome.expect("still waiting");
        assert_eq!(outcome, Outcome::Unknown("no image arrived in time".into()));
        assert!(matches!(ended(&delivered), End::Failed(_)));
        let (second, _) = sink();
        refused(rig.camera.expose(light(), second).await);
        assert_eq!(exposures(&rig.server), 1);
    });
}

/// The camera answers Ok and the image never comes.
#[test]
fn an_image_that_does_not_arrive_ends_unknown_at_the_download_deadline() {
    runtime(async {
        let rig = ready_with(IMAGE_SOON).await;
        rig.server.ok_before_image(LONG * 3);
        let (first, delivered) = sink();
        let exposure = rig.camera.expose(light(), first);
        let outcome = timeout(LONG / 2, exposure).await.expect("still waiting");
        assert_eq!(outcome, Outcome::Unknown("no image arrived in time".into()));
        assert!(matches!(ended(&delivered), End::Failed(_)));
    });
}

#[test]
fn the_image_is_taken_after_ok_too() {
    runtime(async {
        let rig = ready().await;
        rig.server.ok_before_image(Duration::from_millis(100));
        exposes(&rig).await;
        exposes(&rig).await;
        assert!(rig.strays.try_recv().is_err());
    });
}

#[test]
fn ok_without_an_image_saves_nothing_and_stops_until_an_abort() {
    runtime(async {
        let rig = ready_with(IMAGE_SOON).await;
        // The image comes long after the adapter stops waiting.
        rig.server.ok_before_image(SHORT * 3);
        let (first, delivered) = sink();
        let outcome = rig.camera.expose(light(), first).await;
        assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
        assert!(matches!(ended(&delivered), End::Failed(_)));
        // The camera reads idle, and still takes no sink.
        assert!(rig.camera.report().exposure_seconds.settled().is_some());
        let (second, second_ended) = sink();
        assert!(refused(rig.camera.expose(light(), second).await).contains("on its way"));
        assert!(second_ended.try_recv().is_err());
        // The late image is nobody's frame.
        let stray = rig.strays.recv_timeout(LONG).unwrap();
        assert_eq!(ended(&stray), End::Saved(5760));
        assert_eq!(exposures(&rig.server), 1);

        assert_eq!(rig.camera.abort().await, Outcome::Done);
        rig.server.ok_before_image(Duration::from_millis(10));
        exposes(&rig).await;
    });
}

/// Waits until the fake has answered Ok and the client has it.
async fn answered_ok(rig: &Rig) {
    let deadline = Instant::now() + LONG;
    while !(rig
        .server
        .property(CAMERA, "CCD_EXPOSURE")
        .is_some_and(|p| p.state == State::Ok)
        && rig.camera.report().exposure_seconds.settled().is_some())
    {
        assert!(Instant::now() < deadline);
        sleep(Duration::from_millis(5)).await;
    }
}

fn drop_image_connection(server: &FakeIndiServer) {
    let received = server.received();
    let enabled = received.iter().find(|r| r.element.name == "enableBLOB");
    server.drop_connection(enabled.unwrap().connection);
}

/// The image is still to come when its connection is lost, so another
/// exposure's sink could take it.
#[test]
fn an_image_connection_lost_before_the_image_wants_an_abort() {
    for after_ok in [false, true] {
        runtime(async {
            let rig = ready().await;
            rig.server.ok_before_image(LONG);
            let (first, delivered) = sink();
            let during = async {
                if after_ok {
                    answered_ok(&rig).await;
                }
                drop_image_connection(&rig.server);
            };
            let exposure = rig.camera.expose(seconds(0.5), first);
            let (outcome, ()) = while_exposing(&rig, exposure, during).await;
            assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
            assert!(matches!(ended(&delivered), End::Failed(_)));
            answered_ok(&rig).await;
            let (second, second_ended) = sink();
            let why = refused(rig.camera.expose(light(), second).await);
            assert!(why.contains("on its way"), "{why}");
            assert!(second_ended.try_recv().is_err());
            assert_eq!(exposures(&rig.server), 1);

            assert_eq!(rig.camera.abort().await, Outcome::Done);
            rig.server.ok_before_image(Duration::from_millis(10));
            exposes(&rig).await;
        });
    }
}

/// A sink may block in `fail`, as one that writes to the journal does. The
/// exposure still ends by its deadline.
#[test]
fn a_blocked_fail_after_a_lost_image_connection_does_not_hold_the_exposure() {
    for aborted in [false, true] {
        runtime(async {
            let rig = ready_with(IMAGE_SOON).await;
            rig.server.ok_before_image(LONG * 3);
            let (release, held) = mpsc::channel();
            let (first, delivered) = sink_with(Fault::SlowFail(held));
            let during = async {
                drop_image_connection(&rig.server);
                if aborted {
                    answered_ok(&rig).await;
                    assert_eq!(rig.camera.abort().await, Outcome::Done);
                }
            };
            let exposure = rig.camera.expose(light(), first);
            let both = while_exposing(&rig, exposure, during);
            let (outcome, ()) = timeout(LONG / 2, both).await.expect("still waiting");
            assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
            assert!(delivered.try_recv().is_err());
            if !aborted {
                answered_ok(&rig).await;
                let (second, _) = sink();
                let why = refused(rig.camera.expose(light(), second).await);
                assert!(why.contains("on its way"), "{why}");
                assert_eq!(rig.camera.abort().await, Outcome::Done);
            }
            // The next exposure does not wait for the blocked sink.
            rig.server.ok_before_image(Duration::from_millis(10));
            exposes(&rig).await;
            release.send(()).unwrap();
            assert!(matches!(ended(&delivered), End::Failed(_)));
        });
    }
}

#[test]
fn an_abort_between_ok_and_the_image_ends_the_wait() {
    runtime(async {
        let rig = ready().await;
        rig.server.ok_before_image(LONG * 3);
        let (first, delivered) = sink();
        let during = async {
            answered_ok(&rig).await;
            rig.camera.abort().await
        };
        let exposure = rig.camera.expose(light(), first);
        let (outcome, abort) = while_exposing(&rig, exposure, during).await;
        assert_eq!(abort, Outcome::Done);
        assert_eq!(outcome, Outcome::Failed("the exposure was aborted".into()));
        assert!(matches!(ended(&delivered), End::Failed(_)));
        rig.server.ok_before_image(Duration::from_millis(10));
        exposes(&rig).await;
    });
}

#[test]
fn a_flip_on_or_unknown_refuses_and_nothing_is_sent() {
    for case in 0..5 {
        runtime(async {
            let rig = ready().await;
            let off = [("FLIP_HORIZONTAL", "Off"), ("FLIP_VERTICAL", "Off")];
            match case {
                0 => change(&rig, "FLIP", State::Ok, &[("FLIP_HORIZONTAL", "On")]).await,
                1 => change(&rig, "FLIP", State::Ok, &[("FLIP_VERTICAL", "On")]).await,
                2 => change(&rig, "FLIP", State::Alert, &off).await,
                3 => change(&rig, "FLIP", State::Busy, &off).await,
                _ => delete(&rig, "FLIP").await,
            }
            let (sink, delivered) = sink();
            let why = refused(rig.camera.expose(light(), sink).await);
            assert!(why.contains("flip"), "{why}");
            assert!(commanded(&rig.server).is_empty());
            assert!(delivered.try_recv().is_err());
        });
    }
}

#[test]
fn fast_exposure_on_or_unsettled_refuses_and_nothing_is_sent() {
    let off = [("INDI_ENABLED", "Off"), ("INDI_DISABLED", "On")];
    for case in 0..4 {
        runtime(async {
            let rig = ready().await;
            match case {
                0 => {
                    change(
                        &rig,
                        "CCD_FAST_TOGGLE",
                        State::Ok,
                        &[("INDI_ENABLED", "On")],
                    )
                    .await
                }
                1 => change(&rig, "CCD_FAST_TOGGLE", State::Busy, &off).await,
                2 => change(&rig, "CCD_FAST_TOGGLE", State::Alert, &off).await,
                _ => {
                    change(&rig, "CCD_FAST_COUNT", State::Ok, &[("FRAMES", "5")]).await;
                    change(
                        &rig,
                        "CCD_FAST_TOGGLE",
                        State::Ok,
                        &[("INDI_ENABLED", "On")],
                    )
                    .await;
                }
            }
            let (sink, delivered) = sink();
            let why = refused(rig.camera.expose(light(), sink).await);
            assert!(why.contains("CCD_FAST_TOGGLE"), "{why}");
            assert!(commanded(&rig.server).is_empty());
            assert!(delivered.try_recv().is_err());
        });
    }
}

/// A toggle that is there and whose `INDI_ENABLED` cannot be read, or is not
/// among its members, is not taken to be off.
#[test]
fn an_unreadable_or_missing_fast_exposure_member_refuses_and_nothing_is_sent() {
    for missing in [false, true] {
        runtime(async {
            let rig = ready().await;
            if missing {
                let members = vec![Member::new("INDI_DISABLED", "On")];
                let toggle = Property::new(CAMERA, "CCD_FAST_TOGGLE", Kind::Switch, "rw", members);
                rig.server.define(toggle);
                change(&rig, "CCD_FAST_TOGGLE", State::Ok, &[]).await;
            } else {
                let values = [("INDI_ENABLED", "Maybe"), ("INDI_DISABLED", "On")];
                change(&rig, "CCD_FAST_TOGGLE", State::Ok, &values).await;
            }
            let (sink, delivered) = sink();
            let why = refused(rig.camera.expose(light(), sink).await);
            assert!(
                why.contains("CCD_FAST_TOGGLE cannot be read"),
                "missing: {missing}: {why}"
            );
            assert!(commanded(&rig.server).is_empty());
            assert!(delivered.try_recv().is_err());
        });
    }
}

#[test]
fn a_driver_without_fast_exposure_is_not_refused() {
    runtime(async {
        let rig = ready().await;
        delete(&rig, "CCD_FAST_TOGGLE").await;
        delete(&rig, "CCD_FAST_COUNT").await;
        exposes(&rig).await;
    });
}

#[test]
fn a_property_the_adapter_does_not_know_is_in_the_report() {
    runtime(async {
        let rig = ready().await;
        assert!(rig.camera.report().unattributed.is_empty());
        let members = vec![Member::new("NEW", "")];
        let added = Property::new(CAMERA, "DRIVER_ADDED", Kind::Text, "ro", members);
        rig.server.define(added);
        let report = reports(&rig, |r| !r.unattributed.is_empty()).await;
        assert_eq!(report.unattributed, vec!["DRIVER_ADDED".to_string()]);
    });
}

#[test]
fn unknown_properties_are_listed_by_name_and_only_the_cameras() {
    runtime(async {
        let rig = ready().await;
        let text = |device: &str, name: &str| {
            let members = vec![Member::new("NEW", "")];
            Property::new(device, name, Kind::Text, "ro", members)
        };
        // The other device's first, so that it is in once the camera's are.
        rig.server.define(text(FILTER_WHEEL, "BB_WHEEL_ADDED"));
        for name in ["ZZ_ADDED", "AA_ADDED", "MM_ADDED"] {
            rig.server.define(text(CAMERA, name));
        }
        let report = reports(&rig, |r| r.unattributed.len() >= 3).await;
        let wheel = rig.client.snapshot();
        let wheel = wheel.members(FILTER_WHEEL, "BB_WHEEL_ADDED");
        assert!(wheel.settled().is_some(), "{wheel:?}");
        assert_eq!(report.unattributed, ["AA_ADDED", "MM_ADDED", "ZZ_ADDED"]);
    });
}

#[test]
fn a_format_frame_or_binning_that_is_not_confirmed_refuses_and_nothing_is_sent() {
    let wrong: [(&str, &str, &str); 8] = [
        ("CCD_VIDEO_FORMAT", "ASI_IMG_RAW16", "Off"),
        ("CCD_INFO", "CCD_BITSPERPIXEL", "8"),
        ("CCD_INFO", "CCD_MAX_X", "0"),
        ("CCD_BINNING", "HOR_BIN", "2"),
        ("CCD_BINNING", "VER_BIN", "2"),
        ("CCD_FRAME", "X", "1"),
        ("CCD_FRAME", "WIDTH", "2"),
        ("CCD_FRAME", "HEIGHT", "2"),
    ];
    for (name, member, value) in wrong {
        runtime(async {
            let rig = ready().await;
            change(&rig, name, State::Ok, &[(member, value)]).await;
            let (first, _) = sink();
            refused(rig.camera.expose(light(), first).await);
            assert!(commanded(&rig.server).is_empty(), "{name} {member}");
        });
    }
    for name in [
        "CCD_VIDEO_FORMAT",
        "CCD_INFO",
        "CCD_BINNING",
        "CCD_FRAME",
        "CCD_TRANSFER_FORMAT",
        "CCD_COMPRESSION",
        "UPLOAD_MODE",
        "CCD_FRAME_TYPE",
        "CCD_CONTROLS",
        "CCD_EXPOSURE",
    ] {
        runtime(async {
            let rig = ready().await;
            delete(&rig, name).await;
            let (first, _) = sink();
            refused(rig.camera.expose(light(), first).await);
            assert!(commanded(&rig.server).is_empty(), "{name}");
        });
    }
}

const REQUESTED: [(&str, &str, &str); 3] = [
    ("CCD_TRANSFER_FORMAT", "FORMAT_NATIVE", "FORMAT_FITS"),
    ("CCD_COMPRESSION", "INDI_ENABLED", "INDI_DISABLED"),
    ("UPLOAD_MODE", "UPLOAD_LOCAL", "UPLOAD_CLIENT"),
];

#[test]
fn fits_no_compression_and_upload_to_the_client_are_asked_for_and_confirmed() {
    for (name, other, wanted) in REQUESTED {
        runtime(async {
            let rig = ready().await;
            let values = [(other, "On"), (wanted, "Off")];
            change(&rig, name, State::Ok, &values).await;
            exposes(&rig).await;
            assert_eq!(commanded(&rig.server)[0], name);
        });
        // One the camera does not take stops the exposure.
        runtime(async {
            let rig = ready().await;
            let values = [(other, "On"), (wanted, "Off")];
            change(&rig, name, State::Ok, &values).await;
            rig.server.alert_next(CAMERA, name);
            let (first, delivered) = sink();
            let outcome = rig.camera.expose(light(), first).await;
            assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
            assert_eq!(exposures(&rig.server), 0);
            assert!(delivered.try_recv().is_err());
            // The operator may try again.
            exposes(&rig).await;
        });
    }
}

#[test]
fn a_setting_that_is_not_answered_sends_no_exposure() {
    for name in ["CCD_FRAME_TYPE", "CCD_CONTROLS"] {
        runtime(async {
            let rig = ready_with(ANSWER_SOON).await;
            rig.server.ignore_next(CAMERA, name);
            let request = ExposureRequest {
                frame_type: FrameType::Dark,
                ..light()
            };
            let (first, _) = sink();
            let outcome = rig.camera.expose(request, first).await;
            assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
            assert_eq!(exposures(&rig.server), 0);
        });
    }
    // A gain out of the camera's range.
    runtime(async {
        let rig = ready_with(ANSWER_SOON).await;
        let request = ExposureRequest {
            gain: 601,
            ..light()
        };
        let (first, _) = sink();
        let outcome = rig.camera.expose(request, first).await;
        assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
        assert_eq!(exposures(&rig.server), 0);
        exposes(&rig).await;
    });
}

#[test]
fn a_camera_whose_state_is_not_known_idle_gets_no_exposure() {
    for state in [State::Busy, State::Alert] {
        runtime(async {
            let rig = ready().await;
            change(&rig, "CCD_EXPOSURE", state, &[]).await;
            let (first, _) = sink();
            refused(rig.camera.expose(light(), first).await);
            assert!(commanded(&rig.server).is_empty());
        });
    }
    runtime(async {
        let rig = unconnected(PATIENT).await;
        let (sender, _strays) = mpsc::channel();
        rig.camera
            .keep_unclaimed(Arc::new(Strays(Mutex::new(sender))));
        let (first, _) = sink();
        refused(rig.camera.expose(light(), first).await);
        assert!(commanded(&rig.server).is_empty());
    });
    runtime(async {
        let rig = ready().await;
        rig.server.drop_connections();
        reports(&rig, |r| r.connection.settled().is_none()).await;
        let (first, _) = sink();
        refused(rig.camera.expose(light(), first).await);
        assert!(commanded(&rig.server).is_empty());
    });
}

#[test]
fn without_a_place_for_unclaimed_images_there_is_no_exposure() {
    runtime(async {
        let rig = unconnected(PATIENT).await;
        assert_eq!(rig.camera.connect().await, Outcome::Done);
        reports(&rig, |r| r.size.settled().is_some()).await;
        until(&rig.client, |s| {
            s.members(CAMERA, "FLIP").settled().is_some()
        })
        .await;
        let (first, _) = sink();
        refused(rig.camera.expose(light(), first).await);
        assert!(commanded(&rig.server).is_empty());
        for seconds_asked in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let (next, _) = sink();
            refused(rig.camera.expose(seconds(seconds_asked), next).await);
        }
    });
}

#[test]
fn an_abort_ends_the_exposure_and_the_sink() {
    runtime(async {
        let rig = ready().await;
        let (first, delivered) = sink();
        let exposure = rig.camera.expose(seconds(30.0), first);
        let (outcome, abort) = while_exposing(&rig, exposure, rig.camera.abort()).await;
        assert_eq!(abort, Outcome::Done);
        assert_eq!(outcome, Outcome::Failed("the exposure was aborted".into()));
        assert!(matches!(ended(&delivered), End::Failed(_)));
        assert!(rig.camera.report().exposure_seconds.settled().is_some());
        exposes(&rig).await;
        // An idle camera takes an abort too.
        assert_eq!(rig.camera.abort().await, Outcome::Done);
    });
}

#[test]
fn an_abort_that_is_not_answered_is_unknown() {
    runtime(async {
        let rig = ready_with(ANSWER_SOON).await;
        rig.server.ignore_next(CAMERA, "CCD_ABORT_EXPOSURE");
        let outcome = rig.camera.abort().await;
        assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
    });
}

#[test]
fn an_abort_before_the_exposure_is_sent_stops_it() {
    runtime(async {
        let rig = ready().await;
        rig.server.ignore_next(CAMERA, "CCD_CONTROLS");
        let (first, _) = sink();
        let during = async {
            while commanded(&rig.server).is_empty() {
                sleep(Duration::from_millis(5)).await;
            }
            // The settings are answered after the abort was asked for.
            let answer = async {
                let values = [("Gain", "139"), ("Offset", "21")];
                rig.server
                    .update(CAMERA, "CCD_CONTROLS", State::Ok, &values);
            };
            tokio::join!(rig.camera.abort(), answer).0
        };
        let exposure = rig.camera.expose(light(), first);
        let (outcome, abort) = tokio::join!(exposure, during);
        assert_eq!(abort, Outcome::Done);
        assert!(why(&outcome).contains("abort"), "{outcome:?}");
        assert_eq!(exposures(&rig.server), 0);
    });
}

#[test]
fn a_failed_exposure_fails_its_sink_and_wants_an_abort() {
    runtime(async {
        let rig = ready().await;
        let (first, delivered) = sink();
        let during = async {
            rig.server.update(CAMERA, "CCD_EXPOSURE", State::Alert, &[]);
        };
        let exposure = rig.camera.expose(seconds(30.0), first);
        let (outcome, ()) = while_exposing(&rig, exposure, during).await;
        assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
        assert!(matches!(ended(&delivered), End::Failed(_)));
        let (second, _) = sink();
        assert!(refused(rig.camera.expose(light(), second).await).contains("abort"));
        assert_eq!(rig.camera.abort().await, Outcome::Done);
        exposes(&rig).await;
    });
}

#[test]
fn an_exposure_that_is_never_answered_is_unknown_and_no_other_follows() {
    runtime(async {
        let rig = ready_with(ANSWER_SOON).await;
        rig.server.ignore_next(CAMERA, "CCD_EXPOSURE");
        let (first, delivered) = sink();
        let outcome = rig.camera.expose(light(), first).await;
        assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
        assert!(matches!(ended(&delivered), End::Failed(_)));
        let (second, _) = sink();
        refused(rig.camera.expose(light(), second).await);
        assert_eq!(exposures(&rig.server), 1);
    });
}

/// The exposure property went away with a command unanswered, so the client
/// can tell no later answer apart until it reconnects.
#[test]
fn an_exposure_property_whose_answers_cannot_be_told_apart_says_so() {
    runtime(async {
        let rig = ready_with(ANSWER_SOON).await;
        rig.server.ignore_next(CAMERA, "CCD_EXPOSURE");
        let (first, _) = sink();
        let outcome = rig.camera.expose(light(), first).await;
        assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
        let exposure = rig.server.property(CAMERA, "CCD_EXPOSURE").unwrap();
        delete(&rig, "CCD_EXPOSURE").await;
        rig.server.define(exposure);
        assert_eq!(rig.camera.abort().await, Outcome::Done);
        let (second, _) = sink();
        let why = refused(rig.camera.expose(light(), second).await);
        assert!(why.contains("reconnect"), "{why}");
        assert_eq!(exposures(&rig.server), 1);
    });
}

#[test]
fn an_image_that_stops_arriving_closes_the_image_connection() {
    runtime(async {
        let rig = ready_with(IMAGE_SOON).await;
        rig.server.stall_next_blob(3000);
        let (first, delivered) = sink();
        let outcome = rig.camera.expose(light(), first).await;
        assert!(why(&outcome).contains("stopped arriving"), "{outcome:?}");
        assert!(matches!(ended(&delivered), End::Failed(_)));
        // The next exposure opens another.
        exposes(&rig).await;
    });
}

#[test]
fn a_sink_that_is_slow_to_finish_is_unknown_and_still_gets_its_image() {
    runtime(async {
        let rig = ready_with(IMAGE_SOON).await;
        let (release, held) = mpsc::channel();
        let (first, delivered) = sink_with(Fault::SlowFinish(held));
        let outcome = rig.camera.expose(light(), first).await;
        assert!(why(&outcome).contains("sink"), "{outcome:?}");
        assert!(delivered.try_recv().is_err());
        release.send(()).unwrap();
        assert_eq!(ended(&delivered), End::Saved(5760));
        exposes(&rig).await;
    });
}

#[test]
fn a_short_or_refused_or_cut_image_fails_and_the_next_one_arrives() {
    for case in 0..4 {
        runtime(async {
            let rig = ready().await;
            let fault = match case {
                0 => {
                    rig.server.short_next_blob(3000);
                    Fault::None
                }
                1 => {
                    rig.server.cut_next_blob(3000);
                    Fault::None
                }
                2 => Fault::RefusesData,
                _ => Fault::Panics,
            };
            let (first, _delivered) = sink_with(fault);
            let outcome = rig.camera.expose(light(), first).await;
            assert!(matches!(outcome, Outcome::Failed(_)), "{case} {outcome:?}");
            until(&rig.client, |s| {
                s.number(CAMERA, "CCD_EXPOSURE", "CCD_EXPOSURE_VALUE")
                    .settled()
                    .is_some()
            })
            .await;
            exposes(&rig).await;
        });
    }
}

#[test]
fn blobs_are_enabled_for_the_imaging_camera_only() {
    runtime(async {
        let guide = "Fake Guide Camera";
        let rig = unconnected(PATIENT).await;
        rig.server.add_camera(guide);
        let (sender, _strays) = mpsc::channel();
        rig.camera
            .keep_unclaimed(Arc::new(Strays(Mutex::new(sender))));
        assert_eq!(rig.camera.connect().await, Outcome::Done);
        reports(&rig, |r| r.size.settled().is_some()).await;
        until(&rig.client, |s| {
            s.members(CAMERA, "FLIP").settled().is_some()
        })
        .await;
        exposes(&rig).await;
        let enabled: Vec<_> = rig
            .server
            .received()
            .into_iter()
            .filter(|r| r.element.name == "enableBLOB")
            .map(|r| r.element)
            .collect();
        assert_eq!(enabled.len(), 1);
        assert_eq!(enabled[0].attribute("device"), Some(CAMERA));
        assert_eq!(enabled[0].attribute("name"), Some("CCD1"));
        assert!(
            rig.server
                .received()
                .iter()
                .all(|r| !r.element.name.starts_with("new")
                    || r.element.attribute("device") == Some(CAMERA))
        );
    });
}

/// An exposure still running when the camera is verified, as one from before a
/// restart is: its image has somewhere to go.
#[test]
fn verifying_the_role_keeps_an_image_no_exposure_waits_for() {
    runtime(async {
        let rig = unconnected(PATIENT).await;
        let (sender, strays) = mpsc::channel();
        rig.camera
            .keep_unclaimed(Arc::new(Strays(Mutex::new(sender))));
        let journal = Journal::default();
        let serial = Serial::new(SERIAL.to_string());
        let verified = rig.camera.verify(Some(&serial), None, &journal).await;
        assert_eq!(verified.unwrap().warning, None);
        assert_eq!(journal.kinds(), [StepKind::Connect]);

        // Another client's exposure.
        let mut other = TcpStream::connect(rig.server.address()).unwrap();
        let command = format!(
            "<newNumberVector device='{CAMERA}' name='CCD_EXPOSURE'>\
             <oneNumber name='CCD_EXPOSURE_VALUE'>0.05</oneNumber></newNumberVector>"
        );
        other.write_all(command.as_bytes()).unwrap();
        let stray = strays.recv_timeout(LONG).unwrap();
        assert_eq!(ended(&stray), End::Saved(5760));
    });
}

/// The caller stopped waiting: the sink stays armed for its own image, and no
/// other exposure follows until that is settled.
#[test]
fn a_dropped_exposure_keeps_the_next_one_out_until_an_abort() {
    runtime(async {
        let rig = ready().await;
        let (first, delivered) = sink();
        {
            let mut exposure = pin!(rig.camera.expose(seconds(30.0), first));
            tokio::select! {
                _ = &mut exposure => panic!("ended"),
                () = exposing(&rig) => {}
            }
        }
        assert!(delivered.try_recv().is_err());
        let (second, _) = sink();
        refused(rig.camera.expose(light(), second).await);
        assert_eq!(rig.camera.abort().await, Outcome::Done);
        assert!(matches!(ended(&delivered), End::Failed(_)));
        exposes(&rig).await;
    });
}

/// As the ZWO driver answered on the bench: Busy at once, for the whole
/// cooldown, and Ok at the target. The command is answered by the Busy.
#[test]
fn a_cooling_target_is_answered_by_the_busy_and_not_by_the_target() {
    runtime(async {
        // 30 °C at 30 ms a degree: well past the deadline of the command.
        let deadlines = CameraDeadlines {
            cooler: SHORT,
            ..PATIENT
        };
        let rig = ready_with(deadlines).await;
        rig.server.cool_per_degree(Duration::from_millis(30));
        let started = Instant::now();
        let outcome = rig
            .camera
            .set_cooler(CoolerSetting::TargetCelsius(-10.0))
            .await;
        assert_eq!(outcome, Outcome::Done);
        assert!(started.elapsed() < SHORT, "{:?}", started.elapsed());
        let report = rig.camera.report();
        assert_eq!(report.cooler.settled(), Some(&CoolerState::On));
        // Still cooling: busy, with the last value it reported, and not at
        // the target.
        let Reading::Busy(shown) = report.temperature_celsius else {
            panic!("{report:?}");
        };
        assert_ne!(shown.to_string().parse::<f64>().ok(), Some(-10.0));
        // The reading moves in steps of half a degree and ends at the target.
        let done = reports(&rig, |r| r.temperature_celsius.settled() == Some(&-10.0)).await;
        assert_eq!(done.cooler.settled(), Some(&CoolerState::On));

        assert_eq!(
            rig.camera.set_cooler(CoolerSetting::Off).await,
            Outcome::Done
        );
        assert_eq!(
            rig.camera.report().cooler.settled(),
            Some(&CoolerState::Off)
        );
    });
}

#[test]
fn a_cooldown_reads_in_steps_of_half_a_degree() {
    runtime(async {
        let rig = ready().await;
        rig.server.cool_per_degree(Duration::from_millis(10));
        let outcome = rig
            .camera
            .set_cooler(CoolerSetting::TargetCelsius(18.0))
            .await;
        assert_eq!(outcome, Outcome::Done);
        let mut seen: Vec<f64> = Vec::new();
        loop {
            let report = rig.camera.report();
            let now = match &report.temperature_celsius {
                Reading::Busy(shown) => shown.to_string().parse::<f64>().ok(),
                Reading::Settled(_) => report.temperature_celsius.settled().copied(),
                other => panic!("{other:?}"),
            };
            if let Some(now) = now
                && seen.last() != Some(&now)
            {
                seen.push(now);
            }
            if report.temperature_celsius.settled().is_some() {
                break;
            }
            sleep(Duration::from_millis(2)).await;
        }
        assert_eq!(seen.last(), Some(&18.0));
        assert!(
            seen.windows(2).all(|w| (w[1] - w[0]).abs() <= 0.5),
            "{seen:?}"
        );
    });
}

/// A Busy the property had before the command is not its answer; one that
/// comes after is, also when the property was Busy from an earlier target.
#[test]
fn a_busy_from_before_the_command_is_not_its_answer() {
    runtime(async {
        let rig = ready_with(ANSWER_SOON).await;
        rig.server
            .update(CAMERA, "CCD_TEMPERATURE", State::Busy, &[]);
        let state = |rig: &Rig| {
            rig.client
                .snapshot()
                .number(CAMERA, "CCD_TEMPERATURE", "CCD_TEMPERATURE_VALUE")
        };
        until(&rig.client, |_| matches!(state(&rig), Reading::Busy(_))).await;
        rig.server.ignore_next(CAMERA, "CCD_TEMPERATURE");
        let outcome = rig
            .camera
            .set_cooler(CoolerSetting::TargetCelsius(-10.0))
            .await;
        assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
    });
    runtime(async {
        let rig = ready_with(ANSWER_SOON).await;
        rig.server.cool_per_degree(Duration::from_millis(30));
        let target = CoolerSetting::TargetCelsius(-10.0);
        assert_eq!(rig.camera.set_cooler(target).await, Outcome::Done);
        // Busy from the first target; the same again.
        assert_eq!(rig.camera.set_cooler(target).await, Outcome::Done);
        assert_eq!(rig.camera.report().cooler.settled(), Some(&CoolerState::On));
    });
}

/// An answer with the cooler not reported on is not Done, at whatever
/// temperature; with it on it is, and the temperature is the sequence's to
/// judge.
#[test]
fn a_cooling_target_needs_the_cooler_reported_on_and_no_temperature() {
    let answer = |rig: &Rig| {
        let values = [("CCD_TEMPERATURE_VALUE", "4")];
        rig.server
            .update(CAMERA, "CCD_TEMPERATURE", State::Ok, &values);
    };
    runtime(async {
        let rig = ready_with(ANSWER_SOON).await;
        rig.server.ignore_next(CAMERA, "CCD_TEMPERATURE");
        let cooling = rig.camera.set_cooler(CoolerSetting::TargetCelsius(-10.0));
        let answering = async {
            while commanded(&rig.server).is_empty() {
                sleep(Duration::from_millis(5)).await;
            }
            answer(&rig);
        };
        let (outcome, ()) = tokio::join!(cooling, answering);
        assert!(why(&outcome).contains("cooler"), "{outcome:?}");
    });
    runtime(async {
        let rig = ready_with(ANSWER_SOON).await;
        rig.server.ignore_next(CAMERA, "CCD_TEMPERATURE");
        let cooling = rig.camera.set_cooler(CoolerSetting::TargetCelsius(-10.0));
        let answering = async {
            while commanded(&rig.server).is_empty() {
                sleep(Duration::from_millis(5)).await;
            }
            let on = [("COOLER_ON", "On"), ("COOLER_OFF", "Off")];
            rig.server.update(CAMERA, "CCD_COOLER", State::Busy, &on);
            answer(&rig);
        };
        let (outcome, ()) = tokio::join!(cooling, answering);
        assert_eq!(outcome, Outcome::Done);
        assert_eq!(
            rig.camera.report().temperature_celsius.settled(),
            Some(&4.0)
        );
    });
    runtime(async {
        let rig = ready_with(ANSWER_SOON).await;
        rig.server.alert_next(CAMERA, "CCD_TEMPERATURE");
        let outcome = rig
            .camera
            .set_cooler(CoolerSetting::TargetCelsius(-10.0))
            .await;
        assert!(matches!(outcome, Outcome::Failed(_)), "{outcome:?}");
        let temperature = rig.camera.report().temperature_celsius;
        assert!(matches!(temperature, Reading::Alert(_)));
    });
    // Never answered: unknown, and so is the next one, which says why.
    runtime(async {
        let rig = ready_with(ANSWER_SOON).await;
        rig.server.ignore_next(CAMERA, "CCD_TEMPERATURE");
        let target = CoolerSetting::TargetCelsius(-10.0);
        let first = rig.camera.set_cooler(target).await;
        assert!(matches!(first, Outcome::Unknown(_)), "{first:?}");
        unknown_because(rig.camera.report().temperature_celsius, Why::Stale);
        let second = rig.camera.set_cooler(target).await;
        assert!(why(&second).contains("unanswered"), "{second:?}");
    });
}

#[test]
fn a_cooler_command_that_cannot_be_carried_out_is_refused_and_nothing_is_sent() {
    runtime(async {
        let rig = ready().await;
        for target in [-10.5, f64::NAN] {
            let setting = CoolerSetting::TargetCelsius(target);
            refused(rig.camera.set_cooler(setting).await);
        }
        // A camera without a cooler reads its temperature and takes no target.
        rig.server.define(Property::new(
            CAMERA,
            "CCD_TEMPERATURE",
            Kind::Number,
            "ro",
            vec![Member::new("CCD_TEMPERATURE_VALUE", "18")],
        ));
        let report = reports(&rig, |r| r.temperature_celsius.settled() == Some(&18.0)).await;
        assert!(report.temperature_celsius.settled().is_some());
        let setting = CoolerSetting::TargetCelsius(-10.0);
        refused(rig.camera.set_cooler(setting).await);
        delete(&rig, "CCD_TEMPERATURE").await;
        delete(&rig, "CCD_COOLER").await;
        let target = CoolerSetting::TargetCelsius(-10.0);
        refused(rig.camera.set_cooler(target).await);
        refused(rig.camera.set_cooler(CoolerSetting::Off).await);
        rig.server.drop_connections();
        reports(&rig, |r| r.connection.settled().is_none()).await;
        refused(rig.camera.set_cooler(target).await);
        refused(rig.camera.set_cooler(CoolerSetting::Off).await);
        refused(rig.camera.abort().await);
        assert!(commanded(&rig.server).is_empty());
    });
}

/// The caller's last look is made after the camera's own settings, at the
/// point before the exposure command: a refusal there sends no exposure, and
/// the type and gain that were already set are not taken back.
#[test]
fn the_last_look_comes_after_the_settings_and_before_the_exposure() {
    runtime(async {
        let rig = ready().await;
        let (sink, _delivered) = sink();
        let request = ExposureRequest {
            frame_type: FrameType::Dark,
            ..light()
        };
        let looked = Arc::new(AtomicUsize::new(0));
        let seen = looked.clone();
        let outcome = rig
            .camera
            .expose_when(request, sink, move |_| {
                seen.fetch_add(1, Ordering::SeqCst);
                Err("the cooling target is lost".to_owned())
            })
            .await;
        assert!(
            why(&outcome).contains("the cooling target is lost"),
            "{outcome:?}"
        );
        assert!(matches!(outcome, Outcome::Failed(_) | Outcome::Refused(_)));
        assert_eq!(looked.load(Ordering::SeqCst), 1);
        let sent = commanded(&rig.server);
        assert!(sent.iter().any(|name| name == "CCD_FRAME_TYPE"), "{sent:?}");
        assert_eq!(exposures(&rig.server), 0);
        // Nothing is owed: the next exposure goes through.
        exposes(&rig).await;
    });
}
