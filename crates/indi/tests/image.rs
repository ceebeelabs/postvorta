//! The image connection against the fake INDI server.

mod common;

use std::net::TcpListener;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use common::{LONG, runtime, until};
use postvorta_indi::{Client, Command, Delivery, DeviceHandle, ImageStream};
use postvorta_model::{FrameSink, Outcome, SinkError, UnclaimedImages};
use postvorta_testkit::indi::{CAMERA, FakeIndiServer, Kind, Member, Property, State};
use tokio::time::sleep;

/// How a delivery into a [`Sink`] ended.
#[derive(Debug, PartialEq)]
enum End {
    Finished(Vec<u8>),
    Failed(String),
}

struct Sink {
    length: Option<u64>,
    bytes: Vec<u8>,
    largest: Arc<Mutex<usize>>,
    end: Sender<End>,
}

fn sink() -> (Box<Sink>, Receiver<End>, Arc<Mutex<usize>>) {
    let (end, ended) = mpsc::channel();
    let largest = Arc::new(Mutex::new(0));
    let sink = Box::new(Sink {
        length: None,
        bytes: Vec::new(),
        largest: largest.clone(),
        end,
    });
    (sink, ended, largest)
}

impl FrameSink for Sink {
    fn begin(&mut self, length: u64) -> Result<(), SinkError> {
        self.length = Some(length);
        Ok(())
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), SinkError> {
        let mut largest = self.largest.lock().unwrap();
        *largest = largest.max(bytes.len());
        self.bytes.extend_from_slice(bytes);
        Ok(())
    }

    fn finish(&mut self) -> Result<(), SinkError> {
        assert_eq!(self.length, Some(self.bytes.len() as u64));
        let _ = self
            .end
            .send(End::Finished(std::mem::take(&mut self.bytes)));
        Ok(())
    }

    fn fail(&mut self, reason: &str) {
        let _ = self.end.send(End::Failed(reason.to_string()));
    }
}

/// Gives every unclaimed image a [`Sink`] and hands out how each ended.
struct Strays(Mutex<Sender<Receiver<End>>>);

impl UnclaimedImages for Strays {
    fn sink(&self) -> Result<Box<dyn FrameSink>, SinkError> {
        let (sink, ended, _) = sink();
        let _ = self.0.lock().unwrap().send(ended);
        Ok(sink)
    }
}

fn strays() -> (Arc<Strays>, Receiver<Receiver<End>>) {
    let (sender, receiver) = mpsc::channel();
    (Arc::new(Strays(Mutex::new(sender))), receiver)
}

fn open(server: &FakeIndiServer) -> (ImageStream, Receiver<Receiver<End>>) {
    let (unclaimed, arrived) = strays();
    let stream = ImageStream::open(server.address(), CAMERA, unclaimed, LONG).unwrap();
    (stream, arrived)
}

fn arm(images: &ImageStream) -> (Delivery, Receiver<End>, Arc<Mutex<usize>>) {
    let (sink, ended, largest) = sink();
    let delivery = images.expect(sink).map_err(|e| e.reason).unwrap();
    (delivery, ended, largest)
}

fn image(length: usize) -> Vec<u8> {
    (0..length).map(|i| (i % 251) as u8).collect()
}

/// The control connection with the camera connected.
async fn control(server: &FakeIndiServer) -> (Client, DeviceHandle) {
    let (client, mut claims) = Client::new(server.address());
    let camera = claims.take(CAMERA).unwrap();
    client.connect(LONG).await.unwrap();
    until(&client, |s| {
        s.members(CAMERA, "CONNECTION").settled().is_some()
    })
    .await;
    let connect = Command::Switch(vec![("CONNECT".into(), true)]);
    assert_eq!(
        camera.send("CONNECTION", connect, LONG).await,
        Outcome::Done
    );
    until(&client, |s| {
        s.members(CAMERA, "CCD_EXPOSURE").settled().is_some()
    })
    .await;
    (client, camera)
}

fn exposure() -> Command {
    Command::Number(vec![("CCD_EXPOSURE_VALUE".into(), 0.05)])
}

async fn expose(camera: &DeviceHandle) {
    assert_eq!(
        camera.send("CCD_EXPOSURE", exposure(), LONG).await,
        Outcome::Done
    );
}

#[test]
fn it_asks_for_the_cameras_image_alone_and_sends_no_command() {
    let server = FakeIndiServer::start().unwrap();
    let (_images, _arrived) = open(&server);
    let sent: Vec<_> = server.received().into_iter().map(|m| m.element).collect();
    let names: Vec<&str> = sent.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["getProperties", "enableBLOB", "pingRequest"]);
    assert_eq!(sent[0].attribute("device"), Some(CAMERA));
    assert_eq!(sent[1].attribute("device"), Some(CAMERA));
    assert_eq!(sent[1].attribute("name"), Some("CCD1"));
    assert_eq!(sent[1].text, "Only");
}

#[test]
fn a_large_image_is_delivered_in_bounded_pieces_with_and_without_line_breaks() {
    for plain in [false, true] {
        runtime(async {
            let server = FakeIndiServer::start().unwrap();
            if plain {
                server.plain_blobs();
            }
            let (_client, camera) = control(&server).await;
            let (images, arrived) = open(&server);
            // Not a multiple of three, so that the base64 is padded.
            let sent = image(8 * 1024 * 1024 + 1);
            server.set_image(sent.clone());
            let (delivery, ended, largest) = arm(&images);
            expose(&camera).await;
            assert_eq!(delivery.finished().await, Ok(()));
            assert!(ended.recv_timeout(LONG).unwrap() == End::Finished(sent));
            let largest = *largest.lock().unwrap();
            assert!(largest <= 48 * 1024 + 3, "{largest}");
            assert!(arrived.try_recv().is_err());
            assert_eq!(images.lost_because(), None);
        });
    }
}

#[test]
fn a_short_image_fails_the_sink_and_the_next_one_arrives() {
    runtime(async {
        let server = FakeIndiServer::start().unwrap();
        let (_client, camera) = control(&server).await;
        let (images, _arrived) = open(&server);
        server.short_next_blob(3000);
        let (delivery, ended, _) = arm(&images);
        expose(&camera).await;
        assert!(delivery.finished().await.is_err());
        assert!(matches!(ended.recv_timeout(LONG), Ok(End::Failed(_))));

        let (delivery, ended, _) = arm(&images);
        expose(&camera).await;
        assert_eq!(delivery.finished().await, Ok(()));
        assert!(matches!(ended.recv_timeout(LONG), Ok(End::Finished(_))));
    });
}

#[test]
fn a_connection_cut_inside_the_element_fails_the_sink() {
    runtime(async {
        let server = FakeIndiServer::start().unwrap();
        let (_client, camera) = control(&server).await;
        let (images, _arrived) = open(&server);
        server.cut_next_blob(3000);
        let (delivery, ended, _) = arm(&images);
        expose(&camera).await;
        assert!(delivery.finished().await.is_err());
        assert!(matches!(ended.recv_timeout(LONG), Ok(End::Failed(_))));
        assert!(images.lost_because().is_some());
        // Nothing waits on a lost connection, and the sink comes back.
        let (late, late_ended, _) = sink();
        assert!(images.expect(late).is_err());
        assert!(late_ended.try_recv().is_err());
    });
}

#[test]
fn a_disconnect_or_a_close_fails_a_waiting_sink() {
    runtime(async {
        let server = FakeIndiServer::start().unwrap();
        let (images, _arrived) = open(&server);
        let (delivery, ended, _) = arm(&images);
        server.drop_connections();
        assert!(delivery.finished().await.is_err());
        assert!(matches!(ended.recv_timeout(LONG), Ok(End::Failed(_))));
        assert!(images.lost_because().is_some());

        let (images, _arrived) = open(&server);
        let (delivery, ended, _) = arm(&images);
        drop(images);
        let error = delivery.finished().await.unwrap_err();
        assert_eq!(error.0, "the image connection was closed");
        assert_eq!(ended.recv_timeout(LONG), Ok(End::Failed(error.0)));
    });
}

#[test]
fn an_image_no_sink_waits_for_is_unclaimed() {
    runtime(async {
        let server = FakeIndiServer::start().unwrap();
        let (_client, camera) = control(&server).await;
        let (images, arrived) = open(&server);
        expose(&camera).await;
        let unclaimed = arrived.recv_timeout(LONG).unwrap();
        assert!(matches!(unclaimed.recv_timeout(LONG), Ok(End::Finished(_))));

        // One sink takes one image.
        let (delivery, ended, _) = arm(&images);
        let (second, second_ended, _) = sink();
        assert!(images.expect(second).is_err());
        assert!(second_ended.try_recv().is_err());
        expose(&camera).await;
        assert_eq!(delivery.finished().await, Ok(()));
        assert!(matches!(ended.try_recv(), Ok(End::Finished(_))));
        assert!(images.withdraw().is_none());
        expose(&camera).await;
        let unclaimed = arrived.recv_timeout(LONG).unwrap();
        assert!(matches!(unclaimed.recv_timeout(LONG), Ok(End::Finished(_))));

        // A withdrawn sink takes none.
        let (delivery, ended, _) = arm(&images);
        let withdrawn = images.withdraw().unwrap();
        assert!(delivery.finished().await.is_err());
        expose(&camera).await;
        let unclaimed = arrived.recv_timeout(LONG).unwrap();
        assert!(matches!(unclaimed.recv_timeout(LONG), Ok(End::Finished(_))));
        assert!(ended.try_recv().is_err());
        drop(withdrawn);
    });
}

#[test]
fn a_stalled_control_connection_does_not_stop_the_image_reader() {
    // The runtime that reads the control connection. After the exposure is out
    // it is not driven again until the image has arrived.
    let stalled = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let server = FakeIndiServer::start().unwrap();
    let noise = |value: &str| {
        Property::new(
            CAMERA,
            "NOISE",
            Kind::Text,
            "ro",
            vec![Member::new("TEXT", value)],
        )
    };
    server.define(noise(""));
    let (images, _arrived) = open(&server);
    let (_delivery, ended, _) = arm(&images);
    let sent = image(1024 * 1024);
    server.set_image(sent.clone());
    let (client, _answer) = stalled.block_on(async {
        let (client, camera) = control(&server).await;
        let command = Command::Number(vec![("CCD_EXPOSURE_VALUE".into(), 0.5)]);
        let answer = camera.send("CCD_EXPOSURE", command, LONG);
        while !server
            .received()
            .iter()
            .any(|m| m.element.name == "newNumberVector")
        {
            sleep(Duration::from_millis(5)).await;
        }
        (client, answer)
    });
    // Far more than the control socket holds. The image connection gets it
    // too, and drops it.
    let long = "x".repeat(1024 * 1024);
    for _ in 0..16 {
        server.update(CAMERA, "NOISE", State::Ok, &[("TEXT", &long)]);
    }
    assert!(ended.recv_timeout(LONG).unwrap() == End::Finished(sent));
    // The control client has taken none of it in.
    let noise = client.snapshot().text(CAMERA, "NOISE", "TEXT");
    assert_eq!(noise.settled(), Some(&String::new()), "{noise:?}");
}

#[test]
fn a_server_that_does_not_answer_is_not_a_connection() {
    // It takes the connection and says nothing.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let holding = thread::spawn(move || listener.accept().unwrap());
    let (unclaimed, _arrived) = strays();
    let opened = ImageStream::open(address, CAMERA, unclaimed, Duration::from_millis(200));
    assert!(opened.is_err());
    drop(holding.join().unwrap());
}
