//! The fake PHD2 event server, driven over its socket by a client that only
//! matches strings, so the tests share no parsing with the fake.
//!
//! The expected lines are hand-written, not captured: after
//! docs/03-guiding.md (read from the PHD2 sources and wiki) and, for member
//! names, the events and reply types of the `phd2` crate 0.2.2.

use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use postvorta_testkit::phd2::{FakePhd2Server, HOST, Json, app_state};

const DEADLINE: Duration = Duration::from_secs(10);
/// How long a test listens before it concludes that nothing is coming.
const QUIET: Duration = Duration::from_millis(300);
const SETTLE: &str = r#""settle":{"pixels":1.5,"time":10,"timeout":60}"#;
const MOUNT: &str = "INDI Mount [EQMod Mount]";

struct Client {
    stream: TcpStream,
    partial: Vec<u8>,
    /// Whole lines not yet looked at, without their CR LF.
    lines: VecDeque<String>,
    closed: bool,
    next_id: u32,
}

impl Client {
    fn open(server: &FakePhd2Server) -> Self {
        let stream = TcpStream::connect(server.address()).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_millis(5)))
            .unwrap();
        Self {
            stream,
            partial: Vec::new(),
            lines: VecDeque::new(),
            closed: false,
            next_id: 0,
        }
    }

    /// A client past the events sent on connect.
    fn caught_up(server: &FakePhd2Server) -> Self {
        let mut client = Self::open(server);
        client.event("AppState");
        client
    }

    fn fill(&mut self) {
        let mut chunk = [0; 4096];
        match self.stream.read(&mut chunk) {
            Ok(0) => self.closed = true,
            Ok(n) => self.partial.extend_from_slice(&chunk[..n]),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(e) if e.kind() == ErrorKind::ConnectionReset => self.closed = true,
            Err(e) => panic!("read failed: {e}"),
        }
        while let Some(end) = self.partial.windows(2).position(|w| w == b"\r\n") {
            let line: Vec<u8> = self.partial.drain(..end + 2).collect();
            self.lines
                .push_back(String::from_utf8(line[..end].to_vec()).unwrap());
        }
    }

    fn line(&mut self) -> String {
        let start = Instant::now();
        loop {
            if let Some(line) = self.lines.pop_front() {
                return line;
            }
            assert!(!self.closed, "closed");
            assert!(start.elapsed() < DEADLINE, "no line");
            self.fill();
        }
    }

    /// The next event named `name`, skipping other lines.
    fn event(&mut self, name: &str) -> String {
        let wanted = format!(r#"{{"Event":"{name}","#);
        let start = Instant::now();
        loop {
            let line = self.line();
            if line.starts_with(&wanted) {
                return line;
            }
            assert!(start.elapsed() < DEADLINE, "no {name}: {line}");
        }
    }

    /// What arrives within `time`.
    fn listen(&mut self, time: Duration) -> Vec<String> {
        let start = Instant::now();
        while start.elapsed() < time && !self.closed {
            self.fill();
        }
        self.lines.drain(..).collect()
    }

    /// Every line up to and with the `count`th guide frame from here. Tests
    /// count frames, not time, to see that something does not happen.
    fn frames(&mut self, count: usize) -> Vec<String> {
        let (mut seen, mut have) = (Vec::new(), 0);
        while have < count {
            let line = self.line();
            have += usize::from(
                line.starts_with(r#"{"Event":"GuideStep""#)
                    || line.starts_with(r#"{"Event":"StarLost""#),
            );
            seen.push(line);
        }
        seen
    }

    fn assert_closed(&mut self) {
        let start = Instant::now();
        while !self.closed {
            assert!(start.elapsed() < DEADLINE, "still open");
            self.fill();
        }
    }

    fn send(&mut self, text: &str) {
        self.stream.write_all(text.as_bytes()).unwrap();
    }

    fn request(&mut self, method: &str, params: &str) -> u32 {
        self.next_id += 1;
        let id = self.next_id;
        let params = if params.is_empty() {
            String::new()
        } else {
            format!(r#","params":{params}"#)
        };
        self.send(&format!(
            "{{\"method\":\"{method}\"{params},\"id\":{id}}}\r\n"
        ));
        id
    }

    /// The reply, with the events before it left in `lines`.
    fn call(&mut self, method: &str, params: &str) -> String {
        let id = self.request(method, params);
        let (start, end) = (Instant::now(), format!(r#","id":{id}}}"#));
        loop {
            let reply = self
                .lines
                .iter()
                .position(|l| l.starts_with(r#"{"jsonrpc""#) && l.ends_with(&end));
            if let Some(at) = reply {
                return self.lines.remove(at).unwrap();
            }
            assert!(!self.closed, "closed before the reply to {method}");
            assert!(start.elapsed() < DEADLINE, "no reply to {method}");
            self.fill();
        }
    }

    /// The `result` of a successful call, as text.
    fn result(&mut self, method: &str, params: &str) -> String {
        let reply = self.call(method, params);
        let rest = reply
            .strip_prefix(r#"{"jsonrpc":"2.0","result":"#)
            .unwrap_or_else(|| panic!("{method}: {reply}"));
        rest.rsplit_once(r#","id":"#).unwrap().0.to_string()
    }

    /// The `error` of a refused call, as text.
    fn error(&mut self, method: &str, params: &str) -> String {
        let reply = self.call(method, params);
        let rest = reply
            .strip_prefix(r#"{"jsonrpc":"2.0","error":"#)
            .unwrap_or_else(|| panic!("{method}: {reply}"));
        rest.rsplit_once(r#","id":"#).unwrap().0.to_string()
    }

    fn guide(&mut self) {
        assert_eq!(self.result("guide", &format!("{{{SETTLE}}}")), "0");
    }

    fn dither(&mut self, amount: f64) {
        let params = format!(r#"{{"amount":{amount},"raOnly":false,{SETTLE}}}"#);
        assert_eq!(self.result("dither", &params), "0");
    }

    fn await_state(&mut self, state: &str) {
        let start = Instant::now();
        while self.result("get_app_state", "") != format!("\"{state}\"") {
            assert!(start.elapsed() < DEADLINE, "never {state}");
            self.lines.clear();
        }
    }
}

/// An event without its time, which is the only part that varies.
fn untimed(line: &str) -> String {
    let (before, rest) = line.split_once(r#""Timestamp":"#).unwrap();
    let (time, after) = rest.split_once(',').unwrap();
    assert!(time.parse::<f64>().unwrap() > 0.0, "{line}");
    format!("{before}{after}")
}

/// An expected event, without its time: `members` follow the common ones.
fn expected(name: &str, members: &str) -> String {
    let comma = if members.is_empty() { "" } else { "," };
    format!(r#"{{"Event":"{name}","Host":"{HOST}","Inst":1{comma}{members}}}"#)
}

/// A server with its equipment connected.
fn connected() -> (FakePhd2Server, Client) {
    let server = FakePhd2Server::start().unwrap();
    let mut client = Client::caught_up(&server);
    assert_eq!(client.result("set_connected", "[true]"), "0");
    (server, client)
}

/// A server that is guiding and has settled.
fn guiding() -> (FakePhd2Server, Client) {
    let (server, mut client) = connected();
    client.guide();
    client.event("SettleDone");
    (server, client)
}

/// A server guiding, with a settle that will not end by itself.
fn settling() -> (FakePhd2Server, Client) {
    let (server, mut client) = connected();
    server.withhold_settle_done();
    client.guide();
    client.event("Settling");
    (server, client)
}

#[test]
fn listens_on_a_free_loopback_port_and_records_every_request() {
    let first = FakePhd2Server::start().unwrap();
    let second = FakePhd2Server::start().unwrap();
    assert!(first.address().ip().is_loopback());
    assert_ne!(first.port(), 0);
    assert_ne!(first.port(), second.port());

    let mut client = Client::caught_up(&first);
    client.result("get_connected", "");
    client.call("shutdown", "");
    client.result("set_connected", "[true]");
    // Split across writes, with params as an object and no id.
    client.send("{\"method\":\"gui");
    client.send("de\",\"params\":{\"recalibrate\":true}}\r\n");
    assert!(first.wait_for(DEADLINE, |log| log.len() == 4));
    let log = first.received();
    let methods: Vec<&str> = log.iter().map(|r| r.method.as_str()).collect();
    assert_eq!(
        methods,
        ["get_connected", "shutdown", "set_connected", "guide"]
    );
    assert_eq!(log[0].id, Some(Json::Number(1.0)));
    assert_eq!(log[0].params, Json::Null);
    assert_eq!(log[2].params.at(0), Some(&Json::Bool(true)));
    assert_eq!(log[3].id, None);
    assert_eq!(log[3].params.get("recalibrate"), Some(&Json::Bool(true)));
    assert!(second.received().is_empty());
    assert!(first.malformed().is_empty());
}

#[test]
fn a_request_without_an_id_runs_and_gets_no_reply() {
    let server = FakePhd2Server::start().unwrap();
    let mut client = Client::caught_up(&server);
    client.send("{\"method\":\"set_connected\",\"params\":[true]}\r\n");
    assert_eq!(client.listen(QUIET), Vec::<String>::new());
    assert!(server.state().connected);
}

#[test]
fn answers_errors_in_json_rpc_and_reports_lines_it_cannot_take() {
    let server = FakePhd2Server::start().unwrap();
    let mut client = Client::caught_up(&server);
    // Hand-written after JSON-RPC 2.0 and docs/03-guiding.md, section 6.
    assert_eq!(
        client.call("flip_calibration", ""),
        r#"{"jsonrpc":"2.0","error":{"code":-32601,"message":"Method not found"},"id":1}"#
    );
    client.send("nonsense\r\n");
    assert!(client.line().contains(r#""code":-32700"#));
    client.send("{\"id\":7}\r\n");
    assert!(client.line().contains(r#""code":-32600"#));
    client.send("{\"method\":\"get_paused\",\"id\":8}\n");
    assert_eq!(client.listen(QUIET), Vec::<String>::new());
    client.send(&"x".repeat(1024));
    client.assert_closed();
    assert_eq!(
        server.malformed(),
        [
            (1, "not JSON"),
            (1, "no method"),
            (1, "a line not ending in CR LF"),
            (1, "a line too long"),
        ]
    );
    // A request with the wrong ending is recorded, though not run.
    let methods: Vec<String> = server.received().into_iter().map(|r| r.method).collect();
    assert_eq!(methods, ["flip_calibration", "get_paused"]);
}

#[test]
fn records_what_follows_a_request_whose_connection_was_dropped() {
    let (server, mut client) = connected();
    server.drop_before_reply("stop_capture", false);
    client.send(&format!(
        "{{\"method\":\"stop_capture\",\"id\":1}}\r\n{{\"method\":\"guide\",\"params\":{{{SETTLE}}},\"id\":2}}\r\n"
    ));
    client.assert_closed();
    assert!(server.wait_for(DEADLINE, |log| log.iter().any(|r| r.method == "guide")));
    // Recorded, not run.
    assert_eq!(server.state().app_state, app_state::STOPPED);
}

#[test]
fn catch_up_events_match_the_scripted_state() {
    let server = FakePhd2Server::start().unwrap();
    let version = expected(
        "Version",
        r#""PHDVersion":"2.6.14","PHDSubver":"","OverlapSupport":true,"MsgVersion":1"#,
    );
    let mount = format!(r#""Mount":"{MOUNT}""#);
    let told = |server: &FakePhd2Server| -> Vec<String> {
        let mut client = Client::open(server);
        let mut told = Vec::new();
        loop {
            told.push(untimed(&client.line()));
            if told.last().unwrap().contains("AppState") {
                return told;
            }
        }
    };
    // Hand-written after docs/03-guiding.md, section 1, with member names as
    // in the events captured in the `phd2` crate 0.2.2.
    assert_eq!(
        told(&server),
        [
            version.clone(),
            expected("CalibrationComplete", &mount),
            expected("AppState", r#""State":"Stopped""#),
        ]
    );

    server.change(|s| {
        s.app_state = app_state::GUIDING.into();
        s.lock_position = Some((640.5, 480.0));
        s.star = Some((641.0, 479.5));
    });
    assert_eq!(
        told(&server),
        [
            version.clone(),
            expected("LockPositionSet", r#""X":640.5,"Y":480"#),
            expected("StarSelected", r#""X":641,"Y":479.5"#),
            expected("CalibrationComplete", &mount),
            expected("StartGuiding", ""),
            expected("AppState", r#""State":"Guiding""#),
        ]
    );

    for (state, event) in [
        (app_state::CALIBRATING, expected("StartCalibration", &mount)),
        (app_state::PAUSED, expected("Paused", "")),
    ] {
        server.change(|s| {
            *s = Default::default();
            s.calibrated = false;
            s.app_state = state.into();
        });
        let app = expected("AppState", &format!(r#""State":"{state}""#));
        assert_eq!(told(&server), [version.clone(), event, app]);
    }
}

#[test]
fn events_reach_every_client() {
    let server = FakePhd2Server::start().unwrap();
    let mut first = Client::caught_up(&server);
    let mut second = Client::caught_up(&server);
    first.result("set_connected", "[true]");
    first.guide();
    for client in [&mut first, &mut second] {
        client.event("StartGuiding");
        client.event("SettleDone");
    }
    // The reply goes to the one that asked.
    assert!(
        second
            .listen(QUIET)
            .iter()
            .all(|l| l.starts_with(r#"{"Event""#))
    );
}

#[test]
fn profiles_equipment_and_frame_size() {
    let server = FakePhd2Server::start().unwrap();
    let mut client = Client::caught_up(&server);
    assert_eq!(
        client.result("get_profiles", ""),
        r#"[{"id":1,"name":"Guide","selected":true},{"id":2,"name":"Other"}]"#
    );
    assert_eq!(client.result("get_connected", ""), "false");
    assert!(
        client
            .error("get_camera_frame_size", "")
            .contains("camera not connected")
    );
    assert_eq!(client.result("set_profile", "[2]"), "0");
    assert_eq!(
        client.result("get_profile", ""),
        r#"{"id":2,"name":"Other"}"#
    );
    assert!(client.error("set_profile", "[9]").contains("invalid"));
    assert!(client.error("set_profile", "{\"id\":1}").contains("-32602"));

    assert_eq!(client.result("set_connected", "[true]"), "0");
    assert_eq!(client.result("get_connected", ""), "true");
    assert_eq!(
        client.result("get_current_equipment", ""),
        format!(
            r#"{{"camera":{{"name":"ZWO ASI Camera","connected":true}},"mount":{{"name":"{MOUNT}","connected":true}}}}"#
        )
    );
    assert_eq!(client.result("get_camera_frame_size", ""), "[4656,3520]");
    // The current profile may be set again; another may not.
    assert_eq!(client.result("set_profile", "[2]"), "0");
    assert!(client.error("set_profile", "[1]").contains("connected"));
    assert_eq!(client.result("set_connected", "[false]"), "0");
    assert_eq!(client.result("get_connected", ""), "false");
}

#[test]
fn state_calibration_and_settling_are_read_from_the_script() {
    let server = FakePhd2Server::start().unwrap();
    let mut client = Client::caught_up(&server);
    for (method, result) in [
        ("get_app_state", r#""Stopped""#),
        ("get_settling", "false"),
        ("get_paused", "false"),
        ("get_calibrated", "true"),
    ] {
        assert_eq!(client.result(method, ""), result, "{method}");
    }
    assert_eq!(
        client.result("get_calibration_data", r#"["Mount"]"#),
        r#"{"calibrated":true,"xAngle":12.5,"xRate":3.5,"xParity":"+","yAngle":102.5,"yRate":3.25,"yParity":"-"}"#
    );
}

#[test]
fn guide_settles_then_sends_guide_steps_and_dithers() {
    let (server, mut client) = connected();
    client.guide();
    let seen: Vec<String> = std::iter::from_fn(|| Some(untimed(&client.line())))
        .take(6)
        .filter(|l| !l.contains("GuideStep"))
        .collect();
    assert_eq!(seen[0], expected("StartGuiding", ""));
    assert_eq!(seen[1], expected("SettleBegin", ""));
    assert_eq!(
        seen[2],
        expected(
            "Settling",
            r#""Distance":0.5,"Time":0,"SettleTime":3,"StarLocked":true"#
        )
    );
    assert_eq!(
        untimed(&client.event("SettleDone")),
        expected(
            "SettleDone",
            r#""Status":0,"TotalFrames":3,"DroppedFrames":0"#
        )
    );
    assert_eq!(client.result("get_app_state", ""), r#""Guiding""#);
    assert_eq!(client.result("get_settling", ""), "false");
    let step = client.event("GuideStep");
    for member in ["Frame", "dx", "dy", "SNR", "AvgDist"] {
        assert!(step.contains(&format!("\"{member}\":")), "{step}");
    }

    // Already guiding: it only settles.
    client.lines.clear();
    client.guide();
    client.event("SettleBegin");
    assert!(
        client
            .error("guide", &format!("{{{SETTLE}}}"))
            .contains("in progress")
    );
    client.event("SettleDone");

    client.dither(3.0);
    let dithered = untimed(&client.event("GuidingDithered"));
    let made = server.dithers()[0];
    assert_eq!(
        dithered,
        expected(
            "GuidingDithered",
            &format!(r#""dx":{},"dy":{}"#, made.dx, made.dy)
        )
    );
    client.event("SettleBegin");
    client.event("SettleDone");
}

#[test]
fn records_each_dither_and_bounds_its_offset_by_amount_times_scale() {
    let (server, mut client) = guiding();
    server.change(|s| s.dither_scale = 5.0);
    for _ in 0..8 {
        client.dither(3.0);
        client.event("SettleDone");
    }
    let dithers = server.dithers();
    assert_eq!(dithers.len(), 8);
    for dither in &dithers {
        assert_eq!((dither.amount, dither.ra_only), (3.0, false));
        assert!(
            dither.dx.abs() <= 15.0 && dither.dy.abs() <= 15.0,
            "{dither:?}"
        );
    }
    // The scale is applied: some offset goes past the requested amount.
    assert!(dithers.iter().any(|d| d.dx.abs() > 3.0 || d.dy.abs() > 3.0));
    client.result(
        "dither",
        &format!(r#"{{"amount":1,"raOnly":true,{SETTLE}}}"#),
    );
    assert!(server.dithers()[8].ra_only);
    // Nothing tells a client the scale.
    assert!(client.error("get_dither_scale", "").contains("-32601"));
}

#[test]
fn refuses_guide_and_dither_it_could_not_carry_out() {
    let server = FakePhd2Server::start().unwrap();
    let mut client = Client::caught_up(&server);
    let guide = format!("{{{SETTLE}}}");
    assert!(client.error("guide", &guide).contains("must be connected"));
    assert!(
        client
            .error("guide", r#"{"settle":{"pixels":1.5,"time":10}}"#)
            .contains("invalid settle params")
    );
    client.result("set_connected", "[true]");
    let dither = format!(r#"{{"amount":3,{SETTLE}}}"#);
    assert!(client.error("dither", &dither).contains("not guiding"));
    for state in [app_state::PAUSED, app_state::LOST_LOCK, "Resting"] {
        server.change(|s| s.app_state = state.into());
        assert!(
            client.error("guide", &guide).contains("does not model"),
            "{state}"
        );
    }
    assert!(server.dithers().is_empty());
}

#[test]
fn stop_capture_is_answered_before_it_reaches_stopped() {
    let (server, mut client) = guiding();
    server.set_frame_time(Duration::from_secs(2));
    assert_eq!(client.result("stop_capture", ""), "0");
    assert_eq!(client.result("get_app_state", ""), r#""Guiding""#);
    client.event("GuidingStopped");
    client.event("LoopingExposuresStopped");
    assert_eq!(client.result("get_app_state", ""), r#""Stopped""#);
    // Capture is off, so equipment may be disconnected again.
    assert_eq!(client.result("set_connected", "[false]"), "0");
}

#[test]
fn stop_capture_aborts_a_settle() {
    let (_server, mut client) = settling();
    assert!(
        client
            .error("set_connected", "[false]")
            .contains("capturing")
    );
    client.result("stop_capture", "");
    let done = client.event("SettleDone");
    assert!(
        done.contains(r#""Status":1,"Error":"Image capture stopped""#),
        "{done}"
    );
    client.await_state(app_state::STOPPED);
}

#[test]
fn fault_stop_capture_never_reaches_stopped() {
    let (server, mut client) = guiding();
    server.ignore_stop_capture();
    assert_eq!(client.result("stop_capture", ""), "0");
    let seen = client.frames(5);
    assert!(
        seen.iter().all(|l| l.contains(r#""Event":"GuideStep""#)),
        "{seen:?}"
    );
    assert_eq!(client.result("get_app_state", ""), r#""Guiding""#);
}

#[test]
fn fault_calibrated_with_data_that_differs_from_an_earlier_reply() {
    let server = FakePhd2Server::start().unwrap();
    let mut client = Client::caught_up(&server);
    let earlier = client.result("get_calibration_data", r#"["Mount"]"#);
    server.change(|s| s.calibration.x_angle += 180.0);
    let later = client.result("get_calibration_data", r#"["Mount"]"#);
    assert_ne!(earlier, later);
    assert!(later.contains(r#""xAngle":192.5"#), "{later}");
    assert_eq!(client.result("get_calibrated", ""), "true");
}

#[test]
fn not_calibrated_means_guide_calibrates_first() {
    let (server, mut client) = connected();
    server.change(|s| s.calibrated = false);
    assert_eq!(client.result("get_calibrated", ""), "false");
    assert_eq!(
        client.result("get_calibration_data", r#"["Mount"]"#),
        r#"{"calibrated":false}"#
    );
    client.guide();
    let mount = format!(r#""Mount":"{MOUNT}""#);
    assert_eq!(
        untimed(&client.event("StartCalibration")),
        expected("StartCalibration", &mount)
    );
    assert_eq!(
        untimed(&client.event("CalibrationComplete")),
        expected("CalibrationComplete", &mount)
    );
    client.event("StartGuiding");
    client.event("SettleDone");
    assert!(server.state().calibrated);

    // `recalibrate` calibrates again although a calibration exists.
    client.result("stop_capture", "");
    client.await_state(app_state::STOPPED);
    client.result("guide", &format!(r#"{{"recalibrate":true,{SETTLE}}}"#));
    client.event("StartCalibration");
    client.event("CalibrationComplete");
}

#[test]
fn fault_calibration_never_completes() {
    let (server, mut client) = connected();
    server.change(|s| s.calibrated = false);
    server.hang_calibration();
    client.guide();
    client.event("StartCalibration");
    assert_eq!(client.listen(QUIET), Vec::<String>::new());
    assert_eq!(client.result("get_app_state", ""), r#""Calibrating""#);
    assert_eq!(client.result("get_calibrated", ""), "false");
    client.result("stop_capture", "");
    client.await_state(app_state::STOPPED);
}

#[test]
fn fault_calibration_fails() {
    let (server, mut client) = connected();
    server.change(|s| s.calibrated = false);
    server.fail_next_calibration("RA calibration failed");
    client.guide();
    assert_eq!(
        untimed(&client.event("CalibrationFailed")),
        expected("CalibrationFailed", r#""Reason":"RA calibration failed""#)
    );
    assert_eq!(client.result("get_app_state", ""), r#""Looping""#);
    assert_eq!(client.result("get_calibrated", ""), "false");
}

#[test]
fn fault_failed_settle_leaves_guiding_on() {
    let (server, mut client) = connected();
    server.fail_next_settle("timed-out waiting for guider to settle");
    client.guide();
    assert_eq!(
        untimed(&client.event("SettleDone")),
        expected(
            "SettleDone",
            r#""Status":1,"Error":"timed-out waiting for guider to settle","TotalFrames":3,"DroppedFrames":0"#
        )
    );
    assert_eq!(client.result("get_app_state", ""), r#""Guiding""#);
    // Only the next one.
    client.dither(3.0);
    assert!(client.event("SettleDone").contains(r#""Status":0"#));
}

#[test]
fn fault_no_settle_done_at_all() {
    let (_server, mut client) = settling();
    // Well past the three frames a settle takes.
    let seen = client.frames(10);
    assert!(!seen.iter().any(|l| l.contains("SettleDone")), "{seen:?}");
    assert_eq!(client.result("get_settling", ""), "true");
}

#[test]
fn fault_events_before_the_response() {
    let (server, mut client) = connected();
    // No frame passes, so what follows is sent by the requests themselves.
    server.set_frame_time(Duration::from_secs(3600));
    client.listen(QUIET);
    server.events_before_reply();
    for (method, params) in [
        ("guide", format!("{{{SETTLE}}}")),
        ("dither", format!(r#"{{"amount":3,{SETTLE}}}"#)),
    ] {
        let id = client.request(method, &params);
        let mut before = Vec::new();
        loop {
            let line = client.line();
            if line.ends_with(&format!(r#""result":0,"id":{id}}}"#)) {
                break;
            }
            before.push(line);
        }
        assert!(
            before.iter().any(|l| l.contains("SettleBegin")),
            "{before:?}"
        );
        assert!(
            before.iter().any(|l| l.contains("SettleDone")),
            "{before:?}"
        );
    }
}

#[test]
fn fault_star_lost_briefly_then_for_longer() {
    let (server, mut client) = guiding();
    server.lose_star(Some(2));
    client.lines.clear();
    for _ in 0..2 {
        let lost = client.event("StarLost");
        for member in [
            r#""StarMass":0,"#,
            r#""ErrorCode":2,"#,
            r#""Status":"Star lost - low SNR""#,
        ] {
            assert!(lost.contains(member), "{lost}");
        }
    }
    // Back by itself.
    let next = client.line();
    assert!(next.contains(r#""Event":"GuideStep""#), "{next}");
    assert_eq!(client.result("get_app_state", ""), r#""Guiding""#);

    // For good: no frame with a star, however long, and no stop.
    server.lose_star(None);
    client.event("StarLost");
    client.lines.clear();
    let seen = client.frames(10);
    assert!(
        seen.iter().all(|l| l.contains(r#""Event":"StarLost""#)),
        "{seen:?}"
    );
    assert_eq!(client.result("get_app_state", ""), r#""LostLock""#);
}

#[test]
fn a_settle_does_not_succeed_while_the_star_stays_lost() {
    let (server, mut client) = connected();
    server.lose_star(None);
    client.guide();
    client.event("SettleBegin");
    // Well past the three frames a settle takes.
    let seen = client.frames(10);
    assert!(!seen.iter().any(|l| l.contains("SettleDone")), "{seen:?}");
    assert!(client.event("Settling").contains(r#""StarLocked":false"#));
    assert_eq!(client.result("get_settling", ""), "true");
}

#[test]
fn a_settle_drops_lost_frames_and_succeeds_once_the_star_is_back() {
    let (server, mut client) = connected();
    server.lose_star(Some(5));
    client.guide();
    let done = client.event("SettleDone");
    assert!(done.contains(r#""Status":0,"#), "{done}");
    let count = |name: &str| -> u32 {
        let rest = done.split_once(&format!("\"{name}\":")).unwrap().1;
        let end = rest.find([',', '}']).unwrap();
        rest[..end].parse().unwrap()
    };
    assert!(count("DroppedFrames") > 0, "{done}");
    // Three frames in range, after those that were dropped.
    assert_eq!(count("TotalFrames"), count("DroppedFrames") + 3, "{done}");
}

#[test]
fn a_scripted_settle_failure_ends_a_settle_with_the_star_lost() {
    let (server, mut client) = connected();
    server.lose_star(None);
    server.fail_next_settle("timed-out waiting for guider to settle");
    client.guide();
    let done = client.event("SettleDone");
    assert!(
        done.contains(r#""Status":1,"Error":"timed-out waiting for guider to settle","TotalFrames":3,"DroppedFrames":3"#),
        "{done}"
    );
}

#[test]
fn events_before_the_reply_do_not_wait_for_a_lost_star() {
    let (server, mut client) = connected();
    server.lose_star(None);
    server.events_before_reply();
    client.guide();
    client.event("SettleBegin");
    assert_eq!(client.result("get_settling", ""), "true");
}

#[test]
fn a_pause_during_calibration_holds_until_capture_stops() {
    let (server, mut client) = connected();
    server.change(|s| s.calibrated = false);
    // The calibration is still queued when the pause comes.
    server.set_frame_time(Duration::from_secs(3600));
    client.guide();
    client.event("StartCalibration");
    server.pause();
    client.event("Paused");
    server.set_frame_time(Duration::from_millis(20));
    // Many frames' time.
    let seen = client.listen(QUIET);
    assert!(seen.is_empty(), "{seen:?}");
    assert_eq!(client.result("get_app_state", ""), r#""Paused""#);
    assert_eq!(client.result("get_paused", ""), "true");
    assert_eq!(client.result("get_calibrated", ""), "false");
    client.result("stop_capture", "");
    client.await_state(app_state::STOPPED);
    assert_eq!(client.result("get_paused", ""), "false");
}

#[test]
fn a_fault_that_ends_guiding_also_ends_a_pause() {
    for end in [
        FakePhd2Server::stop_guiding,
        FakePhd2Server::lose_lock_position,
        FakePhd2Server::fail_camera,
    ] {
        let (server, mut client) = guiding();
        server.pause();
        end(&server);
        assert_eq!(client.result("get_paused", ""), "false");
        client.guide();
        client.event("SettleDone");
    }
}

#[test]
fn fault_guiding_stops_without_a_request() {
    let (server, mut client) = guiding();
    server.stop_guiding();
    assert_eq!(
        untimed(&client.event("GuidingStopped")),
        expected("GuidingStopped", "")
    );
    assert_eq!(client.result("get_app_state", ""), r#""Looping""#);
    assert!(server.received().iter().all(|r| r.method != "stop_capture"));

    let (server, mut client) = settling();
    server.stop_guiding();
    assert!(
        client
            .event("SettleDone")
            .contains(r#""Error":"Stopped capturing""#)
    );
    client.event("GuidingStopped");
}

#[test]
fn fault_guiding_stops_alone_during_a_settle_without_ending_it() {
    let (server, mut client) = settling();
    server.stop_guiding_alone();
    client.event("GuidingStopped");
    assert_eq!(client.result("get_app_state", ""), r#""Looping""#);
    assert!(server.state().settling);
    // Many frames' time: no `SettleDone` comes.
    let seen = client.listen(QUIET);
    assert!(seen.is_empty(), "{seen:?}");
}

#[test]
fn camera_error_lock_loss_pause_and_alert() {
    let (server, mut client) = settling();
    server.fail_camera();
    let done = client.event("SettleDone");
    assert!(
        done.contains(r#""Error":"Error reported capturing image""#),
        "{done}"
    );
    assert_eq!(
        untimed(&client.event("LoopingExposuresStopped")),
        expected("LoopingExposuresStopped", "")
    );
    assert_eq!(client.result("get_app_state", ""), r#""Stopped""#);

    let (server, mut client) = guiding();
    server.lose_lock_position();
    assert_eq!(
        untimed(&client.event("LockPositionLost")),
        expected("LockPositionLost", "")
    );

    let (server, mut client) = guiding();
    server.pause();
    assert_eq!(untimed(&client.event("Paused")), expected("Paused", ""));
    assert_eq!(client.result("get_paused", ""), "true");
    assert_eq!(client.result("get_app_state", ""), r#""Paused""#);

    server.alert("INDI server disconnected", "error");
    assert_eq!(
        untimed(&client.event("Alert")),
        expected(
            "Alert",
            r#""Msg":"INDI server disconnected","Type":"error""#
        )
    );
}

#[test]
fn fault_connection_dropped_during_an_exposure_and_during_a_settle() {
    // To the guider, an exposure of the imaging camera is guiding, settled.
    for (server, mut client, settles) in [
        {
            let (server, client) = guiding();
            (server, client, "false")
        },
        {
            let (server, client) = settling();
            (server, client, "true")
        },
    ] {
        server.drop_connections();
        client.assert_closed();
        let mut again = Client::open(&server);
        again.event("StartGuiding");
        assert!(again.event("AppState").contains(r#""State":"Guiding""#));
        assert_eq!(again.result("get_settling", ""), settles);
    }
}

#[test]
fn fault_connection_dropped_between_a_request_and_its_response() {
    for carried_out in [false, true] {
        let (server, mut client) = connected();
        server.drop_before_reply("guide", carried_out);
        client.request("guide", &format!("{{{SETTLE}}}"));
        client.assert_closed();
        assert!(!client.lines.iter().any(|l| l.contains("jsonrpc")));
        assert_eq!(server.received().last().unwrap().method, "guide");

        let mut again = Client::caught_up(&server);
        if carried_out {
            again.await_state(app_state::GUIDING);
        } else {
            assert_eq!(again.result("get_app_state", ""), r#""Stopped""#);
        }
        // Only once.
        again.result("stop_capture", "");
        again.await_state(app_state::STOPPED);
        again.guide();
    }
}

#[test]
fn fault_server_absent_then_back_in_a_different_state() {
    let (mut server, mut client) = guiding();
    let address = server.address();
    server.go_away();
    client.assert_closed();
    assert!(TcpStream::connect(address).is_err());

    server.change(|s| {
        s.app_state = app_state::STOPPED.into();
        s.connected = false;
        s.selected = 2;
        s.calibrated = false;
    });
    server.come_back().unwrap();
    assert_eq!(server.address(), address);
    let mut again = Client::open(&server);
    assert!(again.event("AppState").contains(r#""State":"Stopped""#));
    assert_eq!(again.result("get_connected", ""), "false");
    assert!(again.result("get_profile", "").contains("Other"));
    // The record is of the whole run.
    assert_eq!(server.received()[1].method, "guide");
}

#[test]
fn fault_truncated_line() {
    let server = FakePhd2Server::start().unwrap();
    let mut client = Client::caught_up(&server);
    server.truncate_next_line(20);
    server.alert("first", "info");
    server.alert("second", "info");
    server.alert("third", "info");
    // The cut line runs into the next one.
    let merged = client.line();
    assert!(
        merged.starts_with(r#"{"Event":"Alert","Ti{"Event":"Alert""#),
        "{merged}"
    );
    assert!(
        merged.contains("second") && !merged.contains("first"),
        "{merged}"
    );
    assert!(client.line().contains("third"));
}

#[test]
fn fault_line_split_across_reads() {
    let server = FakePhd2Server::start().unwrap();
    let mut client = Client::caught_up(&server);
    server.split_next_line(Duration::from_secs(1));
    server.alert("in two halves", "info");
    let start = Instant::now();
    while client.partial.is_empty() {
        assert!(start.elapsed() < DEADLINE, "nothing");
        client.fill();
    }
    assert!(client.lines.is_empty(), "{:?}", client.lines);
    assert!(client.line().contains("in two halves"));
}

#[test]
fn fault_unknown_event_and_unknown_app_state() {
    let server = FakePhd2Server::start().unwrap();
    let mut client = Client::caught_up(&server);
    server.send_event("SomethingNew", &[("Value", 4.into())]);
    assert_eq!(
        untimed(&client.line()),
        expected("SomethingNew", r#""Value":4"#)
    );
    server.change(|s| s.app_state = "Resting".into());
    assert_eq!(client.result("get_app_state", ""), r#""Resting""#);
    let mut again = Client::open(&server);
    assert!(again.event("AppState").contains(r#""State":"Resting""#));
}

#[test]
fn fault_error_replies() {
    let server = FakePhd2Server::start().unwrap();
    let mut client = Client::caught_up(&server);
    server.fail_next("set_profile", "scripted");
    assert_eq!(
        client.error("set_profile", "[2]"),
        r#"{"code":1,"message":"scripted"}"#
    );
    assert_eq!(server.state().selected, 1);
    server.fail_next("set_connected", "Camera ... not found");
    assert!(
        client
            .error("set_connected", "[true]")
            .contains("not found")
    );
    assert!(!server.state().connected);
    // Only the next one.
    client.result("set_connected", "[true]");

    server.fail_next("guide", "scripted");
    client.error("guide", &format!("{{{SETTLE}}}"));
    assert_eq!(server.state().app_state, app_state::STOPPED);
    client.guide();
    client.event("SettleDone");
    server.fail_next("dither", "Dither error");
    client.error("dither", &format!(r#"{{"amount":3,{SETTLE}}}"#));
    assert!(server.dithers().is_empty());
}

#[test]
fn wrong_profile_and_frame_size() {
    let server = FakePhd2Server::start().unwrap();
    server.change(|s| {
        s.profiles[0].name = "Imaging".into();
        s.profiles[0].frame_size = (4656, 3520);
    });
    let mut client = Client::caught_up(&server);
    assert!(client.result("get_profile", "").contains("Imaging"));
    client.result("set_connected", "[true]");
    assert_eq!(client.result("get_camera_frame_size", ""), "[4656,3520]");
}
