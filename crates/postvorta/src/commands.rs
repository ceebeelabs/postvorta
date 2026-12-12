//! The commands of the interface and their identity (ADR 0009;
//! docs/06-session-journal.md, "Commands that are safe to send twice").
//!
//! [`Commands::submit`] answers a repeat, a reused ID and an old run ID by
//! itself, and passes a new command to the core's task through a bounded
//! channel, without waiting for room. A Stop does not go this way: it only
//! raises a count, which nothing can be in front of.

use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use postvorta_core::plan::Plan;
use postvorta_core::stop::Presses;
use postvorta_model::{FrameId, PierSide, SessionId};
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, oneshot, watch};

/// How many commands may wait for the core. A choice, not a measurement.
const WAITING: usize = 16;
/// The longest command ID. 32 hex digits are 128 bits.
const LONGEST_ID: usize = 64;

/// An HTTP status and the JSON that goes with it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Reply {
    pub(crate) status: u16,
    pub(crate) body: Value,
}

impl Reply {
    /// The command was carried out. `more` are further members of the body.
    pub(crate) fn done(more: Value) -> Self {
        let mut body = json!({ "status": "done" });
        if let (Some(body), Value::Object(more)) = (body.as_object_mut(), more) {
            body.extend(more);
        }
        Self { status: 200, body }
    }

    pub(crate) fn refused(why: impl Into<String>) -> Self {
        Self::with(409, "refused", why)
    }

    /// Nothing was done: the same may be asked again with the operator's
    /// confirmation of what `warning` says.
    pub(crate) fn needs_confirmation(warning: impl Into<String>) -> Self {
        Self::with(409, "needs_confirmation", warning)
    }

    fn with(status: u16, word: &str, why: impl Into<String>) -> Self {
        let reason = crate::snapshot::plain_text(&why.into());
        Self {
            status,
            body: json!({ "status": word, "reason": reason }),
        }
    }
}

/// What the operator asks for.
#[derive(Debug, PartialEq)]
pub(crate) enum Command {
    /// A new session with this plan, which is the whole of it. `undithered`
    /// are the blocks that say nothing of dithering.
    /// `confirmed_mismatch` is the operator's confirmation of dark or bias
    /// blocks that match no light block.
    Start {
        plan: Plan,
        undithered: Vec<usize>,
        confirmed_mismatch: bool,
    },
    /// The paused sequence goes on, or the session `session` on disk is
    /// opened.
    Resume { session: Option<SessionId> },
    /// The lights of the open session that are not saved are not to be taken
    /// (ADR 0056).
    SkipLights { session: SessionId },
    /// The sessions on disk are to be listed again (ADR 0090).
    ListSessions,
    /// The operator's confirmation of the mount and approval of the tracking
    /// cutoff's limits with no session (ADR 0053).
    Mount,
    /// The answer "yes, it is so" to the prompt `prompt`. `pier_side` is for
    /// the approval of a target.
    Confirm {
        prompt: String,
        pier_side: Option<PierSide>,
    },
    /// The decision the prompt `prompt` asks for.
    Resolve {
        prompt: String,
        frame: Option<FrameId>,
    },
}

/// A new command on its way to the core.
pub(crate) struct Job {
    pub(crate) id: String,
    pub(crate) command: Command,
    /// The count of Stop presses when the command was accepted: a press since
    /// then overrides it.
    pub(crate) stops: u64,
    answer: oneshot::Sender<Reply>,
}

struct Seen {
    /// Two hashes of the whole request, with keys of this run.
    content: [u64; 2],
    /// `None` while it is being carried out.
    reply: Option<Reply>,
}

/// The ledger and the way to the core.
pub(crate) struct Commands {
    run_id: String,
    hashes: [RandomState; 2],
    /// Every command of this run (ADR 0009: it need not survive a restart).
    ///
    /// It is not bounded, on purpose. An entry is made only for a command the
    /// core took, which a person sends with the token, one at a time, and
    /// holds an ID of at most [`LONGEST_ID`] bytes, two hashes and a short
    /// reply, so some hundreds of bytes: a night's commands are a few
    /// kilobytes. Forgetting an entry would let a repeat of that command be
    /// carried out a second time, which is what the ledger is there to stop,
    /// so there is no safe order to forget in. A run that ends clears it.
    seen: Mutex<HashMap<String, Seen>>,
    jobs: mpsc::Sender<Job>,
    presses: Presses,
    pressed: watch::Sender<()>,
}

/// The core's ends.
pub(crate) struct Inbox {
    pub(crate) jobs: mpsc::Receiver<Job>,
    pub(crate) pressed: watch::Receiver<()>,
    pub(crate) presses: Presses,
}

/// What [`Commands::submit`] gives.
pub(crate) enum Submitted {
    Answered(Reply),
    /// Sent to the core, which answers.
    Waiting(oneshot::Receiver<Reply>),
}

impl Commands {
    #[cfg(test)]
    pub(crate) fn new(run_id: String) -> (Arc<Self>, Inbox) {
        Self::quitting_with(run_id, Presses::default())
    }

    /// As [`Self::new`], with the presses a run of the sequence looks at.
    pub(crate) fn quitting_with(run_id: String, presses: Presses) -> (Arc<Self>, Inbox) {
        let (jobs, received) = mpsc::channel(WAITING);
        let (pressed, noticed) = watch::channel(());
        let commands = Arc::new(Self {
            run_id,
            hashes: [RandomState::new(), RandomState::new()],
            seen: Mutex::default(),
            jobs,
            presses: presses.clone(),
            pressed,
        });
        let inbox = Inbox {
            jobs: received,
            pressed: noticed,
            presses,
        };
        (commands, inbox)
    }

    fn seen(&self) -> MutexGuard<'_, HashMap<String, Seen>> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The operator's Stop. It asks for no ID and waits for nothing. The
    /// answer names the press, as the state's `stop.press` does (ADR 0065).
    pub(crate) fn stop(&self) -> Reply {
        let press = self.presses.press();
        self.pressed.send_replace(());
        Reply {
            status: 200,
            body: json!({ "status": "accepted", "run_id": self.run_id, "press": press }),
        }
    }

    /// Takes one request body.
    pub(crate) fn submit(&self, body: &[u8]) -> Submitted {
        let refused = |reply| Submitted::Answered(reply);
        let malformed = |why: &str| refused(Reply::with(400, "refused", why));
        let Ok(Value::Object(request)) = serde_json::from_slice(body) else {
            return malformed("the command is not a JSON object");
        };
        let Some(id) = text(&request, "command_id").filter(|id| is_id(id)) else {
            return malformed("command_id must be 1 to 64 letters, digits, '-' or '_'");
        };
        let Some(run_id) = text(&request, "run_id") else {
            return malformed("run_id is missing");
        };
        // The members are in a sorted map, so the same content is the same
        // text whatever the order it was sent in.
        let canonical = Value::Object(request.clone()).to_string();
        let content = [0, 1].map(|n| self.hashes[n].hash_one(&canonical));

        let mut seen = self.seen();
        if let Some(earlier) = seen.get(id) {
            return refused(if earlier.content != content {
                Reply::with(
                    422,
                    "refused",
                    "this command_id was used with different content",
                )
            } else {
                earlier.reply.clone().unwrap_or_else(|| {
                    Reply::with(409, "in_progress", "the command is still being carried out")
                })
            });
        }
        if run_id != self.run_id {
            return refused(Reply::refused(
                "the core restarted; check the current state",
            ));
        }
        let command = match command(&request) {
            Ok(command) => command,
            Err(why) => return malformed(&why),
        };
        let (answer, answered) = oneshot::channel();
        let job = Job {
            id: id.to_owned(),
            command,
            stops: self.presses.count(),
            answer,
        };
        // Under the lock, so that the core cannot answer before the entry is
        // there. It does not wait.
        if self.jobs.try_send(job).is_err() {
            // Not remembered: nothing was done, and it may be sent again.
            return refused(Reply::with(503, "busy", "the core is busy; send it again"));
        }
        let entry = Seen {
            content,
            reply: None,
        };
        seen.insert(id.to_owned(), entry);
        Submitted::Waiting(answered)
    }

    /// The core's answer to a job. It is stored, also if nobody waits for it
    /// any more.
    pub(crate) fn finish(&self, job_id: &str, answer: Answer, reply: Reply) {
        if let Some(entry) = self.seen().get_mut(job_id) {
            entry.reply = Some(reply.clone());
        }
        let _ = answer.0.send(reply);
    }
}

/// Where a job's reply goes.
pub(crate) struct Answer(oneshot::Sender<Reply>);

impl Job {
    pub(crate) fn split(self) -> (String, Command, u64, Answer) {
        (self.id, self.command, self.stops, Answer(self.answer))
    }
}

fn text<'a>(request: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    request.get(key).and_then(Value::as_str)
}

/// The ID goes into the journal, so it can hold nothing but an identifier.
fn is_id(id: &str) -> bool {
    (1..=LONGEST_ID).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn command(request: &Map<String, Value>) -> Result<Command, String> {
    let kind = text(request, "type").ok_or("type is missing")?;
    let own: &[&str] = match kind {
        "start" => &["plan", "confirm_calibration_mismatch"],
        "resume" => &["session"],
        "mount" | "list_sessions" => &[],
        "skip_lights" => &["session"],
        "confirm" => &["prompt_id", "pier_side"],
        "resolve" => &["prompt_id", "frame"],
        _ => {
            return Err(
                "type is start, resume, skip_lights, list_sessions, mount, confirm or \
                        resolve"
                    .to_owned(),
            );
        }
    };
    let common = ["command_id", "run_id", "type"];
    if let Some(key) = request
        .keys()
        .find(|key| !common.contains(&key.as_str()) && !own.contains(&key.as_str()))
    {
        return Err(format!("a {kind} command has no {key}"));
    }
    let prompt = || {
        text(request, "prompt_id")
            .map(str::to_owned)
            .ok_or_else(|| format!("a {kind} command needs a prompt_id"))
    };
    Ok(match kind {
        "start" => {
            let given = request.get("plan").ok_or("a start command needs a plan")?;
            Command::Start {
                plan: Plan::from_json(given).map_err(|error| error.to_string())?,
                undithered: undithered(given),
                confirmed_mismatch: match request.get("confirm_calibration_mismatch") {
                    None => false,
                    Some(value) => value
                        .as_bool()
                        .ok_or("confirm_calibration_mismatch is true or false")?,
                },
            }
        }
        "resume" => Command::Resume {
            session: match request.get("session") {
                None => None,
                Some(value) => Some(
                    value
                        .as_str()
                        .and_then(|id| id.parse().ok())
                        .ok_or("session is not a session ID")?,
                ),
            },
        },
        "mount" => Command::Mount,
        "list_sessions" => Command::ListSessions,
        "skip_lights" => Command::SkipLights {
            session: text(request, "session")
                .and_then(|id| id.parse().ok())
                .ok_or("a skip_lights command needs a session ID")?,
        },
        "confirm" => Command::Confirm {
            prompt: prompt()?,
            pier_side: match request.get("pier_side").map(Value::as_str) {
                None => None,
                Some(Some("east")) => Some(PierSide::East),
                Some(Some("west")) => Some(PierSide::West),
                Some(_) => return Err("pier_side is east or west".to_owned()),
            },
        },
        _ => Command::Resolve {
            prompt: prompt()?,
            frame: match request.get("frame") {
                None => None,
                Some(value) => Some(
                    value
                        .as_str()
                        .and_then(|id| id.parse().ok())
                        .ok_or("frame is not a frame ID")?,
                ),
            },
        },
    })
}

/// The blocks of a plan that say nothing of dithering, by index.
fn undithered(plan: &Value) -> Vec<usize> {
    let blocks = plan.get("blocks").and_then(Value::as_array);
    (blocks.into_iter().flatten().enumerate())
        .filter(|(_, block)| block.get("dither_every").is_none())
        .map(|(index, _)| index)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(id: &str, run: &str, more: &str) -> Vec<u8> {
        format!(r#"{{"command_id":"{id}","run_id":"{run}"{more}}}"#).into_bytes()
    }

    fn answered(submitted: Submitted) -> Reply {
        match submitted {
            Submitted::Answered(reply) => reply,
            Submitted::Waiting(_) => panic!("it went to the core"),
        }
    }

    // The rows of the table that need the core to be held still; the others
    // are in tests/api.rs.
    #[test]
    fn a_command_still_running_is_in_progress_and_a_full_channel_is_busy() {
        let (commands, mut inbox) = Commands::new("run".to_owned());
        let resume = body("a", "run", r#","type":"resume""#);
        let Submitted::Waiting(mut first) = commands.submit(&resume) else {
            panic!("a new command goes to the core");
        };
        let again = answered(commands.submit(&resume));
        assert_eq!(
            (again.status, &again.body["status"]),
            (409, &json!("in_progress"))
        );
        // The same members in another order are the same content.
        let reordered = br#"{"type":"resume","run_id":"run","command_id":"a"}"#;
        assert_eq!(answered(commands.submit(reordered)), again);

        // One job for the three requests.
        let job = inbox.jobs.try_recv().unwrap();
        assert!(inbox.jobs.try_recv().is_err());
        let (id, _, _, answer) = job.split();
        commands.finish(&id, answer, Reply::done(json!({})));
        assert_eq!(first.try_recv().unwrap(), Reply::done(json!({})));
        assert_eq!(answered(commands.submit(&resume)), Reply::done(json!({})));

        for number in 0..WAITING {
            let fill = body(&format!("fill-{number}"), "run", r#","type":"resume""#);
            assert!(matches!(commands.submit(&fill), Submitted::Waiting(_)));
        }
        let over = body("over", "run", r#","type":"resume""#);
        assert_eq!(answered(commands.submit(&over)).status, 503);
        // It was not remembered: with room, it is taken.
        inbox.jobs.try_recv().unwrap();
        assert!(matches!(commands.submit(&over), Submitted::Waiting(_)));
    }

    #[test]
    fn a_stop_is_counted_whatever_waits() {
        let (commands, inbox) = Commands::new("run".to_owned());
        for number in 0..WAITING + 1 {
            let fill = body(&format!("fill-{number}"), "run", r#","type":"resume""#);
            commands.submit(&fill);
        }
        commands.stop();
        assert_eq!(inbox.presses.count(), 1);
        assert!(inbox.pressed.has_changed().unwrap());
    }

    #[test]
    fn what_is_not_a_command_is_not_remembered() {
        let (commands, _inbox) = Commands::new("run".to_owned());
        for bad in [
            &b"[]"[..],
            b"{}",
            &body("", "run", r#","type":"resume""#),
            &body("a b", "run", r#","type":"resume""#),
            &body("a", "run", r#","type":"stop""#),
            &body("a", "run", r#","type":"resume","plan":{}"#),
            &body("a", "run", r#","type":"confirm""#),
            // Behind a key the command does have.
            &body("a", "run", r#","type":"confirm","prompt_id":"p","zzz":1"#),
            &body("a", "run", r#","type":"start""#),
        ] {
            assert_eq!(answered(commands.submit(bad)).status, 400);
        }
        assert!(commands.seen().is_empty());
    }

    // Every key is looked at, whatever the order the members are in and
    // however many are wrong.
    #[test]
    fn every_key_of_a_request_is_validated() {
        let (commands, _inbox) = Commands::new("run".to_owned());
        let wrong = |more: &str| {
            let reply = answered(commands.submit(&body("a", "run", more)));
            assert_eq!(reply.status, 400, "{more}: {reply:?}");
        };
        // A key that no type has, before and after the valid ones in order,
        // and with more than one of them.
        wrong(r#","type":"resume","aaa":1"#);
        wrong(r#","type":"resume","zzz":1"#);
        wrong(r#","type":"resume","aaa":1,"zzz":2"#);
        wrong(r#","type":"resume","session":null,"aaa":1"#);
        // A key that another type has.
        wrong(r#","type":"resume","prompt_id":"p""#);
        wrong(r#","type":"mount","session":"s""#);
        wrong(r#","type":"mount","prompt_id":"p""#);
        wrong(r#","type":"list_sessions","session":"s""#);
        wrong(r#","type":"confirm","prompt_id":"p","frame":"f""#);
        wrong(r#","type":"resolve","prompt_id":"p","pier_side":"east""#);
        wrong(r#","type":"start","plan":{"blocks":[]},"session":"s""#);
        // A key of the type with a value that is not one.
        wrong(r#","type":"resume","session":1"#);
        wrong(r#","type":"resume","session":null"#);
        wrong(r#","type":"confirm","prompt_id":1"#);
        wrong(r#","type":"confirm","prompt_id":"p","pier_side":null"#);
        wrong(r#","type":"confirm","prompt_id":"p","pier_side":"up""#);
        wrong(r#","type":"resolve","prompt_id":"p","frame":7"#);
        wrong(r#","type":"resolve","prompt_id":"p","frame":"nonsense""#);
        wrong(r#","type":"start","plan":[]"#);
        wrong(r#","type":"start","plan":{"blocks":[]},"confirm_calibration_mismatch":"true""#);
        wrong(r#","type":"start","plan":{"blocks":[],"zzz":1}"#);
        wrong(r#","type":7"#);
        // The common keys too.
        for bad in [
            &br#"{"command_id":7,"run_id":"run","type":"resume"}"#[..],
            br#"{"command_id":"a","run_id":7,"type":"resume"}"#,
        ] {
            assert_eq!(answered(commands.submit(bad)).status, 400);
        }
        assert!(commands.seen().is_empty());
    }

    // The ledger is not bounded (see `Commands::seen`): a command sent again
    // is answered from it, however many came between.
    #[test]
    fn a_repeat_is_answered_however_many_commands_came_between() {
        let (commands, mut inbox) = Commands::new("run".to_owned());
        let first = body("first", "run", r#","type":"resume""#);
        let Submitted::Waiting(_) = commands.submit(&first) else {
            panic!("a new command goes to the core");
        };
        let (id, _, _, answer) = inbox.jobs.try_recv().unwrap().split();
        commands.finish(&id, answer, Reply::done(json!({"n": 0})));
        for number in 0..1000 {
            let next = body(&format!("n-{number}"), "run", r#","type":"resume""#);
            assert!(matches!(commands.submit(&next), Submitted::Waiting(_)));
            let (id, _, _, answer) = inbox.jobs.try_recv().unwrap().split();
            commands.finish(&id, answer, Reply::done(json!({})));
        }
        assert_eq!(
            answered(commands.submit(&first)),
            Reply::done(json!({"n": 0}))
        );
        assert!(
            inbox.jobs.try_recv().is_err(),
            "it was not carried out again"
        );
    }

    #[test]
    fn a_mount_command_takes_no_arguments() {
        let (commands, mut inbox) = Commands::new("run".to_owned());
        assert!(matches!(
            commands.submit(&body("m", "run", r#","type":"mount""#)),
            Submitted::Waiting(_)
        ));
        let (_, command, _, _) = inbox.jobs.try_recv().unwrap().split();
        assert_eq!(command, Command::Mount);
    }

    #[test]
    fn the_blocks_that_say_nothing_of_dithering_are_listed() {
        let plan = json!({"blocks": [{"type": "light"}, {"dither_every": 2}, {}]});
        assert_eq!(undithered(&plan), [0, 2]);
    }
}
