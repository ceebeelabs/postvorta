//! A client of the served binary: commands, Stop and the state, as the
//! interface uses them.
#![allow(dead_code)]

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use postvorta_testkit::indi::{CAMERA, FakeIndiServer};
use serde_json::{Value, json};

use crate::common::{Answer, Served, TempHome};

pub const LONG: Duration = Duration::from_secs(20);

/// The binary, its home and the fake it talks to.
pub struct Core {
    pub served: Served,
    pub token: String,
    pub server: FakeIndiServer,
    pub home: TempHome,
    pub ids: AtomicU32,
}

impl Core {
    /// Serves `home` with the configuration given for it and its fake.
    pub fn start_with(
        server: FakeIndiServer,
        configuration: impl FnOnce(&TempHome, &FakeIndiServer) -> String,
    ) -> Self {
        let home = TempHome::new();
        home.configure(&configuration(&home, &server));
        let served = home.serve(&[]);
        let token = fs::read_to_string(home.support().join("token")).unwrap();
        Self {
            served,
            token: token.trim().to_owned(),
            server,
            home,
            ids: AtomicU32::new(0),
        }
    }

    /// Kills the core, as a crash would, and starts it again.
    pub fn restart_after_kill(self) -> Self {
        self.restart(|home| home.serve(&[]))
    }

    /// As [`Self::restart_after_kill`], and the core started may write no file
    /// larger than `blocks` blocks (see `TempHome::serve_with_file_limit`).
    pub fn restart_after_kill_with_file_limit(self, blocks: u64) -> Self {
        self.restart(|home| home.serve_with_file_limit(blocks))
    }

    fn restart(self, serve: impl FnOnce(&TempHome) -> Served) -> Self {
        let Self {
            served,
            token,
            server,
            home,
            ids,
        } = self;
        served.stop();
        Self {
            served: serve(&home),
            token,
            server,
            home,
            ids,
        }
    }

    /// Prints where the page is and the token of this throwaway home, and
    /// serves until a line is read from standard input, so that the core is
    /// ended with the test. `plan` is what the fake camera's image agrees
    /// with.
    pub fn walkthrough(&self, plan: &str) {
        println!("open http://{}/", self.served.address);
        println!("token {}", self.token);
        println!("plan {plan}");
        println!("press Enter to end");
        std::io::stdin().read_line(&mut String::new()).unwrap();
    }

    pub fn bearer(&self) -> String {
        format!("Authorization: Bearer {}", self.token)
    }

    pub fn post(&self, path: &str, body: &str) -> Answer {
        let line = format!("POST {path} HTTP/1.1");
        self.served
            .send(&[&line, "Host: localhost", &self.bearer()], body)
    }

    pub fn id(&self) -> String {
        format!("command-{}", self.ids.fetch_add(1, Ordering::Relaxed))
    }

    /// A command's body with a new ID and the current run ID.
    pub fn body(&self, kind: &str, more: Value) -> Value {
        let mut body = json!({
            "command_id": self.id(),
            "run_id": self.state()["run_id"],
            "type": kind,
        });
        body.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        body
    }

    pub fn send(&self, body: &Value) -> (u16, Value) {
        reply(&self.post("/api/commands", &body.to_string()))
    }

    pub fn command(&self, kind: &str, more: Value) -> (u16, Value) {
        self.send(&self.body(kind, more))
    }

    pub fn done(&self, kind: &str, more: Value) -> Value {
        let (status, said) = self.command(kind, more);
        assert_eq!(status, 200, "{kind}: {said}");
        said
    }

    pub fn start_plan(&self, blocks: Value) -> String {
        let said = self.done(
            "start",
            json!({"plan": {"cooling": null, "blocks": blocks}}),
        );
        said["session"].as_str().unwrap().to_owned()
    }

    pub fn stop(&self) {
        assert_eq!(self.post("/api/stop", "").status(), 200);
    }

    pub fn events(&self) -> Events {
        let mut stream = TcpStream::connect(self.served.address).unwrap();
        stream.set_read_timeout(Some(LONG)).unwrap();
        let request = format!(
            "GET /api/events HTTP/1.1\r\nHost: localhost\r\n{}\r\n\r\n",
            self.bearer()
        );
        stream.write_all(request.as_bytes()).unwrap();
        Events(BufReader::new(stream))
    }

    /// The first event of a new stream.
    pub fn state(&self) -> Value {
        let state = self.events().next().expect("a first event");
        in_words(&state);
        state
    }

    pub fn until(&self, what: &str, done: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + LONG;
        loop {
            let state = self.state();
            if done(&state) {
                return state;
            }
            assert!(Instant::now() < deadline, "{what}: {state:#}");
            thread::sleep(Duration::from_millis(20));
        }
    }

    pub fn until_status(&self, status: &str) -> Value {
        self.until(status, |state| state["status"] == status)
    }

    /// The frame files of a session, by name.
    pub fn files(&self, session: &str) -> Vec<String> {
        fn walk(folder: &std::path::Path, found: &mut Vec<String>) {
            for entry in fs::read_dir(folder).into_iter().flatten() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, found);
                } else if path.extension().is_some_and(|e| e == "fits") {
                    found.push(path.file_name().unwrap().to_string_lossy().into_owned());
                }
            }
        }
        let mut found = Vec::new();
        walk(&self.home.path().join("data").join(session), &mut found);
        found.sort();
        found
    }

    pub fn journal(&self, session: &str) -> String {
        let path = self.home.path().join("data").join(session);
        fs::read_to_string(path.join("journal.jsonl")).unwrap()
    }

    /// The `operator_answered` records of a session.
    pub fn answers(&self, session: &str) -> Vec<Value> {
        self.journal(session)
            .lines()
            .map(|line| serde_json::from_str::<Value>(&line[9..]).unwrap())
            .filter(|record| record["type"] == "operator_answered")
            .collect()
    }

    /// Answers the open prompt of `kind` with `verb` and checks that the
    /// journal then holds the readings the state showed with it (ADR 0064).
    /// With no session there is no journal, and nothing is checked.
    pub fn answer(&self, verb: &str, kind: &str, more: Value) -> Value {
        let id = self.until(kind, |state| state["prompt"]["kind"] == kind)["prompt"]["id"].clone();
        let mut members = json!({"prompt_id": id});
        members
            .as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        let body = self.body(verb, members);
        let state = self.state();
        let (status, said) = self.send(&body);
        assert_eq!(status, 200, "{kind}: {said}");
        let session = said["session"].as_str().or(state["session"].as_str());
        if let Some(session) = session {
            let record = self.recorded(session, &body["command_id"]);
            assert_eq!(record["v"], 11, "{record:#}");
            assert_eq!(record["prompt"], kind, "{record:#}");
            assert_held(&record["readings"], &state);
        }
        said
    }

    /// Takes the camera's temperature away, so that a reading is unknown from
    /// here on.
    pub fn lose_the_temperature(&self) {
        self.server.delete(CAMERA, Some("CCD_TEMPERATURE"));
        self.until("no temperature", |state| {
            state["readings"]["camera"]["temperature_celsius"]["state"] == "unknown"
        });
    }

    /// The record of the answer the command `id` gave, once it is written.
    pub fn recorded(&self, session: &str, id: &Value) -> Value {
        let deadline = Instant::now() + LONG;
        loop {
            let mut found = self.answers(session);
            found.retain(|record| record["command_id"] == *id);
            assert!(found.len() <= 1, "{found:#?}");
            if let Some(record) = found.pop() {
                return record;
            }
            assert!(Instant::now() < deadline, "no record of {id}");
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Checks that no record of an answer by the command `id` was written.
    pub fn not_recorded(&self, session: &str, id: &Value) {
        // A write that had been begun would be done by now.
        thread::sleep(Duration::from_millis(300));
        let found = self.answers(session);
        assert!(
            found.iter().all(|record| record["command_id"] != *id),
            "{found:#?}"
        );
    }

    pub fn sessions(&self) -> usize {
        self.state()["sessions"].as_array().unwrap().len()
    }
}

/// Checks that `recorded` are the readings of `state`. Only the readings the
/// state gives are compared: the sync data and PHD2 as read for an unknown
/// step are not in it.
pub fn assert_held(recorded: &Value, state: &Value) {
    let same = |recorded: &Value, shown: &Value, what: &str| {
        let mut shown = shown.clone();
        if let Some(shown) = shown.as_object_mut() {
            shown.retain(|_, value| !value.is_null());
        }
        // The snapshot writes the guider's state as one word.
        if shown["value"] == "lost lock" {
            shown["value"] = json!("lost_lock");
        }
        // A stopped mount's right ascension runs with the sidereal time.
        if what == "position" && shown["state"] == "settled" && recorded["state"] == "settled" {
            for (member, within) in [("ra_hours", 0.01), ("dec_degrees", 0.1)] {
                let number = |value: &Value| value["value"][member].as_f64().unwrap();
                assert!(
                    (number(recorded) - number(&shown)).abs() < within,
                    "{what}: {recorded} is not {shown}"
                );
            }
            return;
        }
        assert_eq!(*recorded, shown, "{what}");
    };
    for name in [
        "connection",
        "cooler",
        "temperature_celsius",
        "exposure_seconds",
    ] {
        let shown = &state["readings"]["camera"][name];
        same(&recorded["camera"][name], shown, name);
    }
    let wheel = &state["readings"]["filter_wheel"];
    if wheel["absent_by_configuration"] == true {
        assert!(recorded["filter_wheel"].is_null(), "{recorded:#}");
    } else {
        for name in ["connection", "slot"] {
            same(&recorded["filter_wheel"][name], &wheel[name], name);
        }
    }
    let mount = &state["mount"]["readings"];
    if mount.is_object() {
        for name in ["connection", "tracking", "park", "pier_side"] {
            same(&recorded["mount"][name], &mount[name], name);
        }
        // Kept only while the mount tracks (ADR 0064).
        if mount["tracking"]["value"] == "on" && mount["park"]["value"] != "parked" {
            same(
                &recorded["mount"]["position"],
                &mount["position"],
                "position",
            );
        } else {
            assert_eq!(recorded["mount"].get("position"), None, "{recorded:#}");
        }
    } else {
        assert!(recorded["mount"].is_null(), "{recorded:#}");
    }
    let guider = &state["mount"]["guider"];
    if guider.is_object() {
        for name in ["state", "equipment"] {
            same(&recorded["guider"][name], &guider[name], name);
        }
    }
}

pub fn reply(answer: &Answer) -> (u16, Value) {
    let body = answer.0.split_once("\r\n\r\n").unwrap().1;
    let value = serde_json::from_str(body).unwrap_or_else(|_| Value::from(body));
    (answer.status(), value)
}

pub struct Events(pub BufReader<TcpStream>);

impl Events {
    /// The next snapshot, `None` once the stream has ended.
    pub fn next(&mut self) -> Option<Value> {
        let mut heartbeat = false;
        loop {
            let mut line = String::new();
            if self.0.read_line(&mut line).unwrap() == 0 || line == "0\r\n" {
                return None;
            }
            if line.starts_with("event: alive") {
                heartbeat = true;
            } else if line == "\n" {
                heartbeat = false;
            }
            if let Some(data) = line.strip_prefix("data: ").filter(|_| !heartbeat) {
                return Some(serde_json::from_str(data.trim_end()).unwrap());
            }
        }
    }
}

pub fn frame_states(state: &Value) -> Vec<&str> {
    state["frames"]
        .as_array()
        .unwrap()
        .iter()
        .map(|frame| frame["state"].as_str().unwrap())
        .collect()
}

pub fn saved(state: &Value) -> usize {
    frame_states(state)
        .iter()
        .filter(|s| **s == "saved")
        .count()
}

pub fn prompt_of<'a>(state: &'a Value, kind: &str) -> &'a str {
    assert_eq!(state["prompt"]["kind"], kind, "{state:#}");
    state["prompt"]["id"].as_str().unwrap()
}

/// Each start of the stand-in: its process ID and its arguments.
pub fn runs(core: &Core) -> Vec<(u32, String)> {
    let text = fs::read_to_string(core.home.keep_awake().join("runs")).unwrap_or_default();
    text.lines()
        .map(|line| {
            let (pid, arguments) = line.split_once(' ').unwrap();
            (pid.parse().unwrap(), arguments.to_owned())
        })
        .collect()
}

/// The start numbered `number`, waited for.
pub fn run(core: &Core, number: usize) -> (u32, String) {
    let deadline = Instant::now() + LONG;
    loop {
        if let Some(run) = runs(core).get(number) {
            return run.clone();
        }
        assert!(Instant::now() < deadline, "no start {number}");
        thread::sleep(Duration::from_millis(20));
    }
}

pub fn alive(pid: u32) -> bool {
    let kill = std::process::Command::new("/bin/kill")
        .args(["-0", &pid.to_string()])
        .output()
        .unwrap();
    kill.status.success()
}

pub fn until_gone(pid: u32) {
    let deadline = Instant::now() + LONG;
    while alive(pid) {
        assert!(Instant::now() < deadline, "process {pid} still runs");
        thread::sleep(Duration::from_millis(20));
    }
}

pub fn until_awake(core: &Core, word: &str) -> Value {
    core.until(word, |state| state["keep_awake"]["state"] == word)
}

/// No text the operator reads in `state` is a debug print: it has no brace and
/// no name of a type or variant.
fn in_words(state: &Value) {
    const DEBUG: [&str; 12] = [
        "{",
        "OfDate",
        "Hours(",
        "Degrees(",
        "Some(",
        "Shown(",
        "Busy(",
        "Goto",
        "TrackingOn",
        "TrackingOff",
        "StartingTracking",
        "TargetCelsius",
    ];
    let texts = [
        &state["prompt"]["text"],
        &state["pause"]["reason"],
        &state["messages"],
        &state["cutoff_alerts"],
        &state["unknown_steps"],
        &state["mount"]["state"],
        &state["mount"]["readings"],
        &state["readings"],
    ];
    for value in texts {
        strings(value, &mut |text| {
            assert!(
                !DEBUG.iter().any(|debug| text.contains(debug)),
                "a debug print: {text}"
            );
        });
    }
}

fn strings(value: &Value, each: &mut impl FnMut(&str)) {
    match value {
        Value::String(text) => each(text),
        Value::Array(values) => values.iter().for_each(|value| strings(value, each)),
        Value::Object(members) => members.values().for_each(|value| strings(value, each)),
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}
