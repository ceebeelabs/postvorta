//! The fake INDI server, driven over its socket.

use std::time::Instant;

use postvorta_testkit::indi::{
    CAMERA, FILTER_WHEEL, FakeIndiServer, Kind, Member, Property, State,
};

mod client;

use client::{Client, DEADLINE};

impl Client {
    fn assert_closed(&mut self) {
        let start = Instant::now();
        while self.fill() {
            assert!(start.elapsed() < DEADLINE, "still open");
        }
    }

    fn connect(&mut self, device: &str) {
        self.send(&format!(
            r#"<newSwitchVector device="{device}" name="CONNECTION"><oneSwitch name="CONNECT">On</oneSwitch></newSwitchVector>"#
        ));
        let set = self.expect("setSwitchVector");
        assert!(set.contains(r#"state="Ok""#), "{set}");
    }

    fn expose(&mut self, seconds: &str) {
        self.send(&format!(
            r#"<newNumberVector device="Fake Camera" name="CCD_EXPOSURE"><oneNumber name="CCD_EXPOSURE_VALUE">{seconds}</oneNumber></newNumberVector>"#
        ));
    }

    fn select(&mut self, slot: u32) {
        self.send(&format!(
            r#"<newNumberVector device="Fake Filter Wheel" name="FILTER_SLOT"><oneNumber name="FILTER_SLOT_VALUE">{slot}</oneNumber></newNumberVector>"#
        ));
    }
}

/// A control connection with both devices connected, and an image connection
/// with the camera's BLOBs enabled, as ADR 0005 has them.
fn session(server: &FakeIndiServer) -> (Client, Client) {
    let mut control = Client::open(server);
    control.get_properties();
    control.connect(CAMERA);
    control.connect(FILTER_WHEEL);
    // The wheel's names are the last definition, and its first report of the
    // slot follows them.
    control.expect_property("defTextVector", "FILTER_NAME");
    control.expect_property("setNumberVector", "FILTER_SLOT");
    let mut image = Client::open(server);
    image.send(r#"<getProperties version="1.7" device="Fake Camera"/>"#);
    image.expect("defBLOBVector");
    image.send(r#"<enableBLOB device="Fake Camera" name="CCD1">Only</enableBLOB>"#);
    assert!(server.wait_for(DEADLINE, |log| {
        log.iter().any(|m| m.element.name == "enableBLOB")
    }));
    image.fill();
    image.unread.clear();
    control.unread.clear();
    (control, image)
}

/// A second implementation of base64, so the fake's encoder is checked.
fn decode(text: &str) -> Vec<u8> {
    let alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let (mut bits, mut have, mut out) = (0_u32, 0, Vec::new());
    for c in text.chars().filter(|c| !c.is_whitespace() && *c != '=') {
        bits = (bits << 6) | alphabet.find(c).unwrap() as u32;
        have += 6;
        if have >= 8 {
            have -= 8;
            out.push((bits >> have) as u8);
        }
    }
    out
}

fn blob_content(element: &str) -> Vec<u8> {
    let one = element.find("<oneBLOB").unwrap();
    let start = one + element[one..].find('>').unwrap() + 1;
    decode(&element[start..element.find("</oneBLOB>").unwrap()])
}

#[test]
fn binds_a_free_loopback_port_and_records_every_message() {
    let first = FakeIndiServer::start().unwrap();
    let second = FakeIndiServer::start().unwrap();
    assert!(first.address().ip().is_loopback());
    assert_ne!(first.port(), 0);
    assert_ne!(first.port(), second.port());

    let mut client = Client::open(&first);
    // Split across writes, and with an element the fake does not know.
    client.send("<?xml version='1.0'?>\n<getPro");
    client.send("perties version='1.7'/><unheardOf a='1 &amp; 2'>x &lt; y</unheardOf>");
    assert!(first.wait_for(DEADLINE, |log| log.len() == 2));
    let log = first.received();
    assert_eq!(log[0].element.name, "getProperties");
    assert_eq!(log[0].element.attribute("version"), Some("1.7"));
    assert_eq!(log[1].element.name, "unheardOf");
    assert_eq!(log[1].element.attribute("a"), Some("1 & 2"));
    assert_eq!(log[1].element.text, "x < y");
    assert!(second.received().is_empty());
}

#[test]
fn drops_and_reports_a_client_that_sends_something_other_than_xml() {
    let server = FakeIndiServer::start().unwrap();
    let mut client = Client::open(&server);
    client.send("not xml");
    client.assert_closed();
    assert_eq!(server.malformed().len(), 1);
    assert!(server.received().is_empty());
}

#[test]
fn sends_nothing_before_get_properties_and_then_defines_by_connection_state() {
    let server = FakeIndiServer::start().unwrap();
    let mut client = Client::open(&server);
    client.assert_quiet();
    client.send(r#"<getProperties version="1.7" device="Fake Camera"/>"#);
    let def = client.expect("defSwitchVector");
    assert!(
        def.contains(r#"device="Fake Camera" name="CONNECTION""#),
        "{def}"
    );
    assert!(def.contains(r#"state="Idle""#), "{def}");
    let info = client.expect_property("defTextVector", "DRIVER_INFO");
    assert!(info.contains(r#"device="Fake Camera""#), "{info}");
    client.assert_quiet();

    client.connect(CAMERA);
    let exposure = client.expect("defNumberVector");
    assert!(exposure.contains(r#"name="CCD_EXPOSURE""#), "{exposure}");
    let image = client.expect("defBLOBVector");
    assert!(image.contains(r#"<defBLOB name="CCD1""#), "{image}");
}

#[test]
fn disconnecting_a_device_deletes_what_connecting_defined() {
    let server = FakeIndiServer::start().unwrap();
    let (mut control, _image) = session(&server);
    control.send(
        r#"<newSwitchVector device="Fake Filter Wheel" name="CONNECTION"><oneSwitch name="DISCONNECT">On</oneSwitch></newSwitchVector>"#,
    );
    let first = control.expect("delProperty");
    assert!(first.contains(r#"name="FILTER_SLOT""#), "{first}");
    let second = control.expect("delProperty");
    assert!(second.contains(r#"name="FILTER_NAME""#), "{second}");
    let set = control.expect("setSwitchVector");
    assert!(set.contains(r#"state="Idle""#), "{set}");
    assert!(server.property(FILTER_WHEEL, "FILTER_SLOT").is_none());
}

#[test]
fn a_filter_change_is_busy_and_then_ok() {
    let server = FakeIndiServer::start().unwrap();
    let (mut control, _image) = session(&server);
    control.select(2);
    let busy = control.expect("setNumberVector");
    assert!(busy.contains(r#"state="Busy""#), "{busy}");
    assert!(busy.contains("\n1\n"), "{busy}");
    let ok = control.expect("setNumberVector");
    assert!(ok.contains(r#"state="Ok""#), "{ok}");
    assert!(ok.contains("\n2\n"), "{ok}");

    control.select(9);
    let refused = control.expect("setNumberVector");
    assert!(refused.contains(r#"state="Alert""#), "{refused}");
    assert!(refused.contains("\n2\n"), "{refused}");
}

#[test]
fn an_exposure_puts_the_fits_on_the_image_connection_only() {
    let server = FakeIndiServer::start().unwrap();
    let (mut control, mut image) = session(&server);
    control.expose("0.05");
    let busy = control.expect("setNumberVector");
    assert!(busy.contains(r#"state="Busy""#), "{busy}");
    let ok = control.expect("setNumberVector");
    assert!(ok.contains(r#"state="Ok""#), "{ok}");
    control.assert_quiet();

    let blob = image.expect("setBLOBVector");
    let fits = blob_content(&blob);
    assert!(blob.contains(r#"format=".fits""#));
    assert!(blob.contains(&format!(r#"size="{}""#, fits.len())));
    let encoded: usize = blob
        .lines()
        .filter(|l| !l.contains('<'))
        .map(str::len)
        .sum();
    assert!(blob.contains(&format!(r#"enclen="{encoded}""#)));
    assert_eq!(fits.len(), 5760);
    assert!(fits.starts_with(b"SIMPLE  =                    T"));
}

#[test]
fn plain_blobs_have_no_enclen_and_no_line_breaks() {
    let server = FakeIndiServer::start().unwrap();
    let (mut control, mut image) = session(&server);
    server.plain_blobs();
    control.expose("0.01");
    let blob = image.expect("setBLOBVector");
    assert!(!blob.contains("enclen"), "{blob}");
    assert_eq!(blob_content(&blob).len(), 5760);
    let encoded: Vec<&str> = blob.lines().filter(|l| !l.contains('<')).collect();
    assert_eq!(encoded.len(), 1);
    assert_eq!(encoded[0].len(), 5760 / 3 * 4);
}

#[test]
fn a_ping_is_answered_even_on_a_connection_that_takes_only_blobs() {
    let server = FakeIndiServer::start().unwrap();
    let mut client = Client::open(&server);
    client.send(r#"<enableBLOB device="Fake Camera">Only</enableBLOB><pingRequest uid="a1"/>"#);
    let reply = client.expect("pingReply");
    assert!(reply.contains(r#"uid="a1""#), "{reply}");
}

#[test]
fn a_test_can_choose_the_image() {
    let server = FakeIndiServer::start().unwrap();
    let (mut control, mut image) = session(&server);
    // Every length of the last base64 group.
    for length in [1, 2, 3, 100_000] {
        let bytes: Vec<u8> = (0..length).map(|i| (i % 251) as u8).collect();
        server.set_image(bytes.clone());
        control.expose("0.01");
        assert_eq!(blob_content(&image.expect("setBLOBVector")), bytes);
    }
}

/// For the walkthrough of the page (issues #391 and #463): the image says the
/// type, the exposure, the gain and the offset of the request, and keeps every
/// other byte.
#[test]
fn the_image_follows_the_request_only_when_asked() {
    let card = |text: &str| format!("{text:<80}");
    let header = |kind: &str, seconds: &str, gain: &str, offset: &str| {
        let cards = [
            card("SIMPLE  =                    T"),
            card(&format!("EXPTIME = {seconds:>20}")),
            card(&format!("IMAGETYP= '{kind}'")),
            card(&format!("GAIN    = {gain:>20}")),
            card(&format!("OFFSET  = {offset:>20}")),
            card("END"),
        ];
        format!("{:<2880}", cards.concat()).into_bytes()
    };
    let server = FakeIndiServer::start().unwrap();
    let (mut control, mut image) = session(&server);
    let set = header("Light Frame", "0.05", "139", "21");
    server.set_image(set.clone());
    let mut taken = |member: &str, seconds: &str| {
        control.send(&format!(
            r#"<newSwitchVector device="{CAMERA}" name="CCD_FRAME_TYPE"><oneSwitch name="{member}">On</oneSwitch></newSwitchVector>"#
        ));
        control.expose(seconds);
        blob_content(&image.expect("setBLOBVector"))
    };
    assert_eq!(taken("FRAME_DARK", "0.02"), set);
    server.image_follows_the_request();
    control.send(&format!(
        r#"<newNumberVector device="{CAMERA}" name="CCD_CONTROLS"><oneNumber name="Gain">100</oneNumber><oneNumber name="Offset">50</oneNumber></newNumberVector>"#
    ));
    let mut taken = |member: &str, seconds: &str| {
        control.send(&format!(
            r#"<newSwitchVector device="{CAMERA}" name="CCD_FRAME_TYPE"><oneSwitch name="{member}">On</oneSwitch></newSwitchVector>"#
        ));
        control.expose(seconds);
        blob_content(&image.expect("setBLOBVector"))
    };
    let asked = |kind: &str, seconds: &str| header(kind, seconds, "100", "50");
    assert_eq!(taken("FRAME_DARK", "0.02"), asked("Dark Frame", "0.02"));
    assert_eq!(taken("FRAME_BIAS", "0.01"), asked("Bias Frame", "0.01"));
    assert_eq!(taken("FRAME_LIGHT", "0.8"), asked("Light Frame", "0.8"));
}

#[test]
fn blobs_follow_enable_blob() {
    let server = FakeIndiServer::start().unwrap();
    let (mut control, mut image) = session(&server);
    image.send(r#"<enableBLOB device="Fake Camera" name="CCD1">Never</enableBLOB>"#);
    control.send(r#"<enableBLOB device="Fake Camera">Also</enableBLOB>"#);
    assert!(server.wait_for(DEADLINE, |log| {
        log.iter()
            .filter(|m| m.element.name == "enableBLOB")
            .count()
            == 3
    }));
    control.expose("0.01");
    control.expect("setBLOBVector");
    let ok = control.expect("setNumberVector");
    assert!(ok.contains(r#"state="Ok""#), "{ok}");
    // The image connection still gets other updates, but no BLOB.
    let start = Instant::now();
    while !image.unread.contains(r#"state="Ok""#) {
        assert!(start.elapsed() < DEADLINE, "no Ok: {}", image.unread);
        assert!(image.fill());
    }
    assert!(!image.unread.contains("BLOB"), "{}", image.unread);
}

#[test]
fn only_for_a_whole_device_withholds_its_other_updates() {
    let server = FakeIndiServer::start().unwrap();
    let (mut control, mut image) = session(&server);
    image.send(r#"<enableBLOB device="Fake Camera">Only</enableBLOB>"#);
    image.send(r#"<enableBLOB device="Fake Camera" name="CCD1">Only</enableBLOB>"#);
    assert!(server.wait_for(DEADLINE, |log| {
        log.iter()
            .filter(|m| m.element.name == "enableBLOB")
            .count()
            == 3
    }));
    control.expose("0.01");
    let start = Instant::now();
    let first = loop {
        if let Some(element) = image.take() {
            break element;
        }
        assert!(start.elapsed() < DEADLINE, "nothing came");
        assert!(image.fill());
    };
    assert!(first.starts_with("<setBLOBVector "), "{first}");
}

#[test]
fn a_test_can_define_and_update_its_own_property() {
    let server = FakeIndiServer::start().unwrap();
    let mut client = Client::open(&server);
    client.get_properties();
    client.expect("defSwitchVector");
    server.define(Property::new(
        CAMERA,
        "Serial Number",
        Kind::Text,
        "ro",
        vec![Member::new("SN", "<fake>")],
    ));
    let def = client.expect_property("defTextVector", "Serial Number");
    assert!(def.contains("&lt;fake&gt;"), "{def}");
    server.update(CAMERA, "Serial Number", State::Busy, &[("SN", "other")]);
    let set = client.expect("setTextVector");
    assert!(
        set.contains(r#"state="Busy""#) && set.contains("\nother\n"),
        "{set}"
    );
}

#[test]
fn fault_del_property_removes_a_property_or_a_device() {
    let server = FakeIndiServer::start().unwrap();
    let (mut control, _image) = session(&server);
    control.expose("60");
    control.expect("setNumberVector");

    server.delete(CAMERA, Some("CCD_EXPOSURE"));
    let one = control.expect("delProperty");
    assert!(
        one.contains(r#"device="Fake Camera" name="CCD_EXPOSURE""#),
        "{one}"
    );
    assert!(server.property(CAMERA, "CCD_EXPOSURE").is_none());

    server.delete(FILTER_WHEEL, None);
    let device = control.expect("delProperty");
    assert!(device.contains(r#"device="Fake Filter Wheel""#), "{device}");
    assert!(!device.contains("name="), "{device}");
    control.select(2);
    control.get_properties();
    let def = control.expect("defSwitchVector");
    assert!(def.contains(r#"device="Fake Camera""#), "{def}");
    assert!(!control.unread.contains("Filter Wheel"));
}

#[test]
fn fault_alert_answers_the_next_command_only() {
    let server = FakeIndiServer::start().unwrap();
    let (mut control, _image) = session(&server);
    server.alert_next(FILTER_WHEEL, "FILTER_SLOT");
    control.select(2);
    let alert = control.expect("setNumberVector");
    assert!(alert.contains(r#"state="Alert""#), "{alert}");
    assert!(alert.contains("\n1\n"), "{alert}");
    control.assert_quiet();

    control.select(2);
    let busy = control.expect("setNumberVector");
    assert!(busy.contains(r#"state="Busy""#), "{busy}");
}

#[test]
fn fault_alert_can_end_an_exposure_without_an_image() {
    let server = FakeIndiServer::start().unwrap();
    let (mut control, mut image) = session(&server);
    control.expose("0.25");
    control.expect("setNumberVector");
    server.update(CAMERA, "CCD_EXPOSURE", State::Alert, &[]);
    let alert = control.expect("setNumberVector");
    assert!(alert.contains(r#"state="Alert""#), "{alert}");
    control.assert_quiet();
    assert!(!image.unread.contains("BLOB"));
    image.fill();
    assert!(!image.unread.contains("BLOB"));
}

#[test]
fn fault_silence_records_commands_and_never_answers() {
    let server = FakeIndiServer::start().unwrap();
    let (mut control, mut image) = session(&server);
    // An exposure already running never completes either.
    control.expose("0.25");
    control.expect("setNumberVector");
    image.expect("setNumberVector");
    server.silence(CAMERA, None);
    control.expose("0.01");
    assert!(server.wait_for(DEADLINE, |log| {
        log.iter()
            .filter(|m| m.element.attribute("name") == Some("CCD_EXPOSURE"))
            .count()
            == 2
    }));
    control.assert_quiet();
    // The server, not the driver, passes the command on to the other client.
    image.expect("newNumberVector");
    image.assert_quiet();
    // Other devices still answer.
    control.select(2);
    control.expect("setNumberVector");
}

#[test]
fn fault_dropped_connections_can_be_reopened() {
    let server = FakeIndiServer::start().unwrap();
    let (mut control, mut image) = session(&server);
    control.expose("0.1");
    control.expect("setNumberVector");
    server.drop_connections();
    control.assert_closed();
    image.assert_closed();

    let mut again = Client::open(&server);
    again.get_properties();
    assert!(again.expect("defSwitchVector").contains("CONNECTION"));
}

#[test]
fn fault_one_connection_can_be_dropped_alone() {
    let server = FakeIndiServer::start().unwrap();
    let (mut control, mut image) = session(&server);
    let id = server
        .received()
        .iter()
        .find(|m| m.element.name == "enableBLOB")
        .unwrap()
        .connection;
    server.drop_connection(id);
    image.assert_closed();
    control.select(2);
    control.expect("setNumberVector");
}

#[test]
fn fault_short_blob_closes_properly_with_fewer_bytes_than_size() {
    let server = FakeIndiServer::start().unwrap();
    let (mut control, mut image) = session(&server);
    server.short_next_blob(3000);
    control.expose("0.01");
    let short = image.expect("setBLOBVector");
    assert!(short.contains(r#"size="5760""#));
    assert_eq!(blob_content(&short).len(), 3000);

    control.expose("0.01");
    assert_eq!(blob_content(&image.expect("setBLOBVector")).len(), 5760);
}

#[test]
fn fault_cut_blob_drops_the_image_connection_inside_the_element() {
    let server = FakeIndiServer::start().unwrap();
    let (mut control, mut image) = session(&server);
    server.cut_next_blob(3000);
    control.expose("0.01");
    image.assert_closed();
    assert!(image.unread.contains(r#"size="5760""#));
    assert!(!image.unread.contains("</oneBLOB>"));
    let start = image.unread.find(".fits\">\n").unwrap() + 8;
    assert_eq!(decode(&image.unread[start..]).len(), 3000);
    // The control connection stays.
    control.expect("setNumberVector");
    control.expect("setNumberVector");
}

#[test]
fn a_client_that_stops_reading_does_not_stall_the_others() {
    let server = FakeIndiServer::start().unwrap();
    let (mut control, _unread_image) = session(&server);
    server.set_image(vec![0; 16 * 1024 * 1024]);
    control.expose("0.01");
    control.expect("setNumberVector");
    let ok = control.expect("setNumberVector");
    assert!(ok.contains(r#"state="Ok""#), "{ok}");
}

#[test]
fn numbers_are_read_as_numbers_and_held_to_their_range() {
    let server = FakeIndiServer::start().unwrap();
    let (mut control, _image) = session(&server);
    control.send(
        r#"<newNumberVector device="Fake Filter Wheel" name="FILTER_SLOT"><oneNumber name="FILTER_SLOT_VALUE">3.0</oneNumber></newNumberVector>"#,
    );
    control.expect("setNumberVector");
    let ok = control.expect("setNumberVector");
    assert!(ok.contains(r#"state="Ok""#) && ok.contains("\n3\n"), "{ok}");

    for seconds in ["0", "-1", "3601", "NaN", "soon"] {
        control.expose(seconds);
        let refused = control.expect("setNumberVector");
        assert!(refused.contains(r#"state="Alert""#), "{seconds}: {refused}");
    }
}

#[test]
fn writing_a_switch_turns_the_others_off() {
    let server = FakeIndiServer::start().unwrap();
    let mut client = Client::open(&server);
    client.get_properties();
    server.define(Property::new(
        CAMERA,
        "UPLOAD_MODE",
        Kind::Switch,
        "rw",
        vec![
            Member::new("UPLOAD_CLIENT", "On"),
            Member::new("UPLOAD_LOCAL", "Off"),
        ],
    ));
    client.send(
        r#"<newSwitchVector device="Fake Camera" name="UPLOAD_MODE"><oneSwitch name="UPLOAD_LOCAL">On</oneSwitch></newSwitchVector>"#,
    );
    assert!(server.wait_for(DEADLINE, |log| log.len() == 2));
    let property = server.property(CAMERA, "UPLOAD_MODE").unwrap();
    let values: Vec<&str> = property.members.iter().map(|m| m.value.as_str()).collect();
    assert_eq!(values, ["Off", "On"]);
}

#[test]
fn naming_a_device_subscribes_without_get_properties() {
    let server = FakeIndiServer::start().unwrap();
    let mut client = Client::open(&server);
    client.connect(FILTER_WHEEL);
    // A later request for everything does not widen what was named.
    client.get_properties();
    client.expect_property("defTextVector", "FILTER_NAME");
    client.unread.clear();
    client.assert_quiet();
    server.update(CAMERA, "CONNECTION", State::Ok, &[]);
    client.assert_quiet();
}

#[test]
fn only_for_one_property_withholds_nothing_else() {
    let server = FakeIndiServer::start().unwrap();
    let (mut control, mut image) = session(&server);
    control.expose("0.01");
    image.expect("setBLOBVector");
    // The exposure's other updates reach the image connection too.
    let ok = image.expect("setNumberVector");
    assert!(ok.contains(r#"name="CCD_EXPOSURE""#), "{ok}");
}

#[test]
fn only_without_a_name_withholds_every_other_message_of_the_connection() {
    let server = FakeIndiServer::start().unwrap();
    let mut client = Client::open(&server);
    client.get_properties();
    client.connect(FILTER_WHEEL);
    client.expect_property("defTextVector", "FILTER_NAME");
    client.expect_property("setNumberVector", "FILTER_SLOT");
    client.send(r#"<enableBLOB device="Fake Camera">Only</enableBLOB>"#);
    assert!(server.wait_for(DEADLINE, |log| log.len() == 3));
    client.unread.clear();
    // Another device's update and a new definition are withheld as well.
    server.update(FILTER_WHEEL, "FILTER_SLOT", State::Busy, &[]);
    server.define(Property::new(CAMERA, "X", Kind::Text, "ro", Vec::new()));
    client.get_properties();
    client.assert_quiet();
}

#[test]
fn a_fractional_filter_slot_is_cut_to_a_whole_one_before_the_range_check() {
    let server = FakeIndiServer::start().unwrap();
    let (mut control, _image) = session(&server);
    let send = |client: &mut Client, slot: &str| {
        client.send(&format!(
            r#"<newNumberVector device="Fake Filter Wheel" name="FILTER_SLOT"><oneNumber name="FILTER_SLOT_VALUE">{slot}</oneNumber></newNumberVector>"#
        ));
    };
    send(&mut control, "3.9");
    control.expect("setNumberVector");
    let ok = control.expect("setNumberVector");
    assert!(ok.contains(r#"state="Ok""#) && ok.contains("\n3\n"), "{ok}");
    send(&mut control, "0.9");
    let refused = control.expect("setNumberVector");
    assert!(refused.contains(r#"state="Alert""#), "{refused}");
}

#[test]
fn one_clients_commands_and_requests_reach_the_others() {
    let server = FakeIndiServer::start().unwrap();
    let mut watching = Client::open(&server);
    watching.get_properties();
    // The mount's is the last definition; all must be in before the quiet.
    while !watching
        .expect_property("defTextVector", "DRIVER_INFO")
        .contains(r#"device="Fake Mount""#)
    {}
    watching.assert_quiet();

    let mut other = Client::open(&server);
    other.send(r#"<getProperties version="1.7" device="Fake Camera"/>"#);
    other.expect_property("defTextVector", "DRIVER_INFO");
    // What the other client asked for is defined to this one too.
    watching.expect_property("defSwitchVector", "CONNECTION");
    watching.expect_property("defTextVector", "DRIVER_INFO");

    other.connect(CAMERA);
    let command = watching.expect("newSwitchVector");
    assert!(
        command.contains(r#"device="Fake Camera""#) && command.contains("\nOn\n"),
        "{command}"
    );
    watching.expect("setSwitchVector");
    // Its own commands do not come back to it.
    assert!(
        !other.unread.contains("newSwitchVector"),
        "{}",
        other.unread
    );
}
