//! A client of the served binary: commands, Stop and the state, as the
//! interface uses them.
#![allow(dead_code)]

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use postvorta_testkit::indi::{CAMERA, FILTER_WHEEL, FakeIndiServer, Received};
use postvorta_testkit::phd2::FakePhd2Server;
use serde_json::{Value, json};

use crate::common::{Answer, Served, TempHome};

pub const LONG: Duration = Duration::from_secs(20);

/// How often the walkthrough looks for the filter move that `unknown` waits for.
const POLL: Duration = Duration::from_millis(100);

/// How long `unknown` waits for a filter move.
const UNKNOWN_WAIT: Duration = Duration::from_secs(600);

fn help(with_phd2: bool) -> String {
    let mut help = "commands: remove (a saved frame), unknown (restart at the next filter move), \
                    restart (kill and start the core)"
        .to_owned();
    if with_phd2 {
        help += ", phd2 away, phd2 back";
    }
    help
}

/// The binary, its home and the fake it talks to.
pub struct Core {
    pub served: Served,
    pub token: String,
    pub server: FakeIndiServer,
    pub home: TempHome,
    pub ids: AtomicU32,
    /// The restart that `unknown` waits to make.
    pub awaiting: Option<FilterMove>,
}

/// A filter move that is waited for, to restart the core in it.
pub struct FilterMove {
    /// How many filter moves were sent before it.
    sent: usize,
    /// When the wait is given up.
    until: Instant,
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
        let core = Self {
            served,
            token: token.trim().to_owned(),
            server,
            home,
            ids: AtomicU32::new(0),
            awaiting: None,
        };
        core.until_started();
        core
    }

    /// Waits for the sessions to have been listed: until then the state says
    /// that the core is starting up.
    fn until_started(&self) {
        self.until("the sessions to be listed", |state| {
            state["status"] != "starting_up"
        });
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

    /// As [`Self::restart_after_kill`], listening where it did, so that a page
    /// left open reaches it (issue #409). The walkthrough restarts this way.
    fn restart_at_the_same_address(self) -> Self {
        let address = self.served.address.to_string();
        self.restart(|home| home.serve(&["--listen", &address]))
    }

    fn restart(self, serve: impl FnOnce(&TempHome) -> Served) -> Self {
        let Self {
            served,
            token,
            server,
            home,
            ids,
            awaiting,
        } = self;
        served.stop();
        let core = Self {
            served: serve(&home),
            token,
            server,
            home,
            ids,
            awaiting,
        };
        core.until_started();
        core
    }

    /// Prints where the page is and the token of this throwaway home, and
    /// serves until an empty line is read from standard input, so that the core
    /// is ended with the test. Any other line is a command ([`Core::typed`]).
    /// `plan` is what the fakes agree with.
    pub fn walkthrough(self, plan: &str, phd2: Option<&mut FakePhd2Server>) {
        self.say_where();
        println!("plan {plan}");
        println!("{}", help(phd2.is_some()));
        println!("press Enter on an empty line to end");
        let (typed, lines) = mpsc::channel();
        // Read apart from the commands, which must not wait for a line while a
        // filter move is waited for. The thread ends with the test's process.
        thread::spawn(move || {
            for line in std::io::stdin().lines() {
                if typed.send(line.unwrap()).is_err() {
                    break;
                }
            }
        });
        self.follow(&lines, phd2);
    }

    /// Carries out the commands in `lines`, and the restart that `unknown`
    /// waits to make, until an empty line or the end of the lines: the core as
    /// it is then.
    pub fn follow(
        mut self,
        lines: &Receiver<String>,
        mut phd2: Option<&mut FakePhd2Server>,
    ) -> Self {
        loop {
            self = self.restart_if_the_filter_moved();
            match lines.recv_timeout(POLL) {
                Ok(line) if line.trim().is_empty() => return self,
                Ok(line) => self = self.typed(line.trim(), phd2.as_deref_mut()),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return self,
            }
        }
    }

    fn say_where(&self) {
        println!("open http://{}/", self.served.address);
        println!("token {}", self.token);
    }

    /// Carries out one command typed in the walkthrough, and gives the core
    /// back: the one started anew, if the command restarted it.
    pub fn typed(self, line: &str, phd2: Option<&mut FakePhd2Server>) -> Self {
        match (line, phd2) {
            ("remove", _) => match self.remove_a_frame() {
                Some(file) => println!("removed {}", file.display()),
                None => println!("there is no saved frame to remove"),
            },
            ("restart", _) => {
                let core = self.restart_at_the_same_address();
                println!("the core was killed and started again on the same data");
                core.say_where();
                return core;
            }
            ("unknown", _) => return self.restart_at_the_next_filter_move(UNKNOWN_WAIT),
            ("phd2 away", Some(phd2)) => {
                phd2.go_away();
                println!("PHD2 is gone");
            }
            ("phd2 back", Some(phd2)) => match phd2.come_back() {
                Ok(()) => println!("PHD2 is back"),
                Err(error) => println!("PHD2 could not come back: {error}"),
            },
            (_, phd2) => println!("{}", help(phd2.is_some())),
        }
        self
    }

    /// Removes the last saved frame of the latest session that has one, as a
    /// lost file would be: the file's path under the data root.
    fn remove_a_frame(&self) -> Option<PathBuf> {
        fn walk(folder: &Path, found: &mut Vec<PathBuf>) {
            for entry in fs::read_dir(folder).into_iter().flatten() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, found);
                } else if path.extension().is_some_and(|e| e == "fits")
                    && path.parent().and_then(Path::file_name).is_some_and(|name| {
                        ["lights", "darks", "biases"]
                            .iter()
                            .any(|kind| name == *kind)
                    })
                {
                    found.push(path);
                }
            }
        }
        let data = self.home.path().join("data");
        let mut found = Vec::new();
        walk(&data, &mut found);
        // The session's folder first, then the frame's number in the name.
        let file = found.into_iter().max_by_key(|path| {
            let under = path.strip_prefix(&data).unwrap();
            let session = under.iter().next().map(ToOwned::to_owned);
            (session, path.file_name().map(ToOwned::to_owned))
        })?;
        fs::remove_file(&file).unwrap();
        Some(file.strip_prefix(&data).unwrap().to_owned())
    }

    pub fn filter_moves(received: &[Received]) -> usize {
        received
            .iter()
            .filter(|r| {
                r.element.name.starts_with("new")
                    && r.element.attribute("name") == Some("FILTER_SLOT")
            })
            .count()
    }

    /// The next filter move gets no answer, and for `wait` the core is
    /// restarted once it has sent it ([`Core::restart_if_the_filter_moved`]),
    /// so that the step has no recorded outcome.
    pub fn restart_at_the_next_filter_move(mut self, wait: Duration) -> Self {
        if self.awaiting.is_some() {
            println!("the next filter move is already waited for");
            return self;
        }
        self.server.ignore_next(FILTER_WHEEL, "FILTER_SLOT");
        self.awaiting = Some(FilterMove {
            sent: Self::filter_moves(&self.server.received()),
            until: Instant::now() + wait,
        });
        println!("now run a plan with a light; the core restarts at its filter move");
        self
    }

    /// Kills and starts the core again if the filter move waited for was sent.
    pub fn restart_if_the_filter_moved(mut self) -> Self {
        let Some(FilterMove { sent, until }) = self.awaiting else {
            return self;
        };
        let moved = |received: &[Received]| Self::filter_moves(received) > sent;
        if self.server.wait_for(Duration::ZERO, moved) {
            self.awaiting = None;
            let core = self.restart_at_the_same_address();
            println!("the core was killed in the filter move and started again");
            core.say_where();
            return core;
        }
        if Instant::now() >= until {
            self.awaiting = None;
            println!(
                "no filter move was sent, so the core was not restarted; the next one still \
                 gets no answer"
            );
        }
        self
    }

    pub fn bearer(&self) -> String {
        format!("Authorization: Bearer {}", self.token)
    }

    pub fn post(&self, path: &str, body: &str) -> Answer {
        let line = format!("POST {path} HTTP/1.1");
        self.served
            .send(&[&line, "Host: localhost", &self.bearer()], body)
    }

    /// As [`Self::send`] for a request the test holds open on purpose: the
    /// answer is waited for up to a minute, not ten seconds.
    pub fn send_held(&self, body: &Value) -> (u16, Value) {
        let line = "POST /api/commands HTTP/1.1";
        let held = self.served.send_waiting(
            &[line, "Host: localhost", &self.bearer()],
            &body.to_string(),
            Duration::from_secs(60),
        );
        reply(&held)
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

    /// Presses Stop and gives the core's answer.
    pub fn stop(&self) -> Value {
        let (status, said) = reply(&self.post("/api/stop", ""));
        assert_eq!(status, 200, "{said}");
        said
    }

    pub fn events(&self) -> Events {
        self.events_with(&self.bearer())
    }

    /// As [`Self::events`], with `credential` as the header that lets it in.
    pub fn events_with(&self, credential: &str) -> Events {
        let mut stream = TcpStream::connect(self.served.address).unwrap();
        stream.set_read_timeout(Some(LONG)).unwrap();
        let request = format!(
            "GET /api/events HTTP/1.1\r\nHost: localhost\r\n{}\r\n\r\n",
            credential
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
        self.until(&format!("the status {status}"), |state| {
            state["status"] == status
        })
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
        self.records(session, "operator_answered")
    }

    /// The records of `kind` in a session's journal.
    pub fn records(&self, session: &str, kind: &str) -> Vec<Value> {
        self.journal(session)
            .split_inclusive('\n')
            // The last line may still be being written.
            .filter(|line| line.ends_with('\n'))
            .map(|line| serde_json::from_str::<Value>(&line[9..]).unwrap())
            .filter(|record| record["type"] == kind)
            .collect()
    }

    /// The `lights_skipped` records of a session, once there are `count`.
    pub fn skips(&self, session: &str, count: usize) -> Vec<Value> {
        let deadline = Instant::now() + LONG;
        loop {
            let found = self.records(session, "lights_skipped");
            assert!(found.len() <= count, "{found:#?}");
            if found.len() == count {
                return found;
            }
            assert!(Instant::now() < deadline, "{found:#?}");
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Answers the open prompt of `kind` with `verb` and checks that the
    /// journal then holds the readings of the state the answer was given on:
    /// the last one published with the prompt open (ADR 0064).
    /// With no session there is no journal, and nothing is checked.
    pub fn answer(&self, verb: &str, kind: &str, more: Value) -> Value {
        let id = self.until(kind, |state| state["prompt"]["kind"] == kind)["prompt"]["id"].clone();
        let mut members = json!({"prompt_id": id});
        members
            .as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        let body = self.body(verb, members);
        let mut events = self.events();
        let shown = events.next().expect("a first event");
        assert_eq!(shown["prompt"]["id"], id, "{kind}: {shown:#}");
        // Read as they come: a stream that is not read skips snapshots.
        let watching = thread::spawn(move || last_with_the_prompt(events, shown));
        let (status, said) = self.send(&body);
        assert_eq!(status, 200, "{kind}: {said}");
        let state = watching.join().unwrap();
        let session = said["session"].as_str().or(state["session"].as_str());
        if let Some(session) = session {
            let record = self.recorded(session, &body["command_id"]);
            // These answers carry a choice, which needs format version 14
            // (issue #416). Of the rest, only the word for a PHD2 not yet read
            // needs more than 11.
            let chose = ["cutoff_limit", "target", "retake"].contains(&kind);
            assert_eq!(record.get("choice").is_some(), chose, "{record:#}");
            let readings = record["readings"].to_string();
            let version = if chose {
                14
            } else if readings.contains("not_read_on_this_connection") {
                13
            } else {
                11
            };
            assert_eq!(record["v"], version, "{record:#}");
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
    /// The data root's folder of answer logs (ADR 0080).
    pub fn answer_folder(&self) -> std::path::PathBuf {
        self.home.path().join("data").join("answers")
    }

    /// The records of every answer log, each file's name with its lines. The
    /// line's own text is as written, with its version.
    pub fn answer_logs(&self) -> Vec<(String, Vec<Value>)> {
        let Ok(folder) = fs::read_dir(self.answer_folder()) else {
            return Vec::new();
        };
        let mut logs: Vec<_> = folder
            .map(|file| {
                let path = file.unwrap().path();
                let text = fs::read_to_string(&path).unwrap();
                let name = path.file_name().unwrap().to_str().unwrap().to_owned();
                let lines = text
                    .split_inclusive('\n')
                    .filter(|line| line.ends_with('\n'))
                    .map(|line| serde_json::from_str::<Value>(&line[9..]).unwrap())
                    .collect();
                (name, lines)
            })
            .collect();
        logs.sort_by(|a, b| a.0.cmp(&b.0));
        logs
    }

    /// Waits until the answer logs hold `count` records in all, and returns
    /// them in order.
    pub fn logged(&self, count: usize) -> Vec<Value> {
        let until = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let all: Vec<Value> = self
                .answer_logs()
                .into_iter()
                .flat_map(|(_, lines)| lines)
                .collect();
            if all.len() >= count || std::time::Instant::now() > until {
                assert_eq!(all.len(), count, "{all:#?}");
                return all;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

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

/// The last snapshot of `events` that has the prompt of `shown` open.
fn last_with_the_prompt(mut events: Events, mut shown: Value) -> Value {
    loop {
        let next = events.next().expect("a snapshot without the prompt");
        if next["prompt"]["id"] != shown["prompt"]["id"] {
            return shown;
        }
        shown = next;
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
        // Never recorded, shown or not (ADR 0068).
        assert_eq!(recorded["mount"].get("position"), None, "{recorded:#}");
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
        let deadline = Instant::now() + LONG;
        loop {
            assert!(
                Instant::now() < deadline,
                "no snapshot on the stream within {LONG:?}, only heartbeats"
            );
            let mut line = String::new();
            let read = self
                .0
                .read_line(&mut line)
                .unwrap_or_else(|error| panic!("nothing on the stream within {LONG:?}: {error}"));
            if read == 0 || line == "0\r\n" {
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
