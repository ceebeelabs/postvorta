//! Keeping the Mac awake: `caffeinate -i -s -w <this process>` for as long as
//! a session is active or paused, or a tracking cutoff may still act (ADR
//! 0035, ADR 0049; docs/07-architecture.md, section 9).
//!
//! The child is owned by a thread of its own, so that starting or ending it
//! delays nothing of the core's, a Stop and the tracking cutoff included. That
//! it runs is all that is said of it: what it prevents is up to macOS.

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use tokio::sync::watch;

use crate::log::{Event, Log};

/// How often a running child is looked at. A choice, not a measurement.
const LOOK_EVERY: Duration = Duration::from_millis(100);

/// What is known of the child.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Awake {
    /// Nothing needs it.
    Off,
    /// It has not yet been started.
    Starting,
    Running,
    /// It could not be started, or ended early; with why.
    Not(String),
}

pub(crate) struct KeepAwake {
    /// What it is wanted for, by a number that is new for each opening of a
    /// session; a cutoff that goes on has that of the last.
    wanted: Option<u64>,
    send: Sender<Option<u64>>,
    /// What became of it, and for which opening.
    heard: watch::Receiver<(Option<u64>, Awake)>,
}

impl KeepAwake {
    /// `program` is run when [`Self::want`] first names an opening. A failure
    /// of it is written to the log in `logs`.
    pub(crate) fn new(program: PathBuf, logs: PathBuf) -> io::Result<Self> {
        let (send, wanted) = mpsc::channel();
        let (report, heard) = watch::channel((None, Awake::Off));
        thread::Builder::new()
            .name("keep-awake".to_owned())
            .spawn(move || tend(&program, &logs, &wanted, &report))?;
        Ok(Self {
            wanted: None,
            send,
            heard,
        })
    }

    /// Wants it for the opening `session`, or not at all. It does not wait. A
    /// child that failed or ended is not replaced while it stays wanted for
    /// the same one.
    pub(crate) fn want(&mut self, session: Option<u64>) {
        if session != self.wanted {
            self.wanted = session;
            // A thread that is gone is said by [`Self::state`].
            let _ = self.send.send(session);
        }
    }

    pub(crate) fn state(&self) -> Awake {
        if self.wanted.is_none() {
            return Awake::Off;
        }
        if self.heard.has_changed().is_err() {
            return Awake::Not("what looks after caffeinate stopped".to_owned());
        }
        match &*self.heard.borrow() {
            (session, state) if *session == self.wanted => state.clone(),
            _ => Awake::Starting,
        }
    }
}

/// The thread: starts and ends the child as asked, until the core is gone.
fn tend(
    program: &Path,
    logs: &Path,
    wanted: &Receiver<Option<u64>>,
    report: &watch::Sender<(Option<u64>, Awake)>,
) {
    let mut session = None;
    let mut child: Option<Child> = None;
    // Whether the current unreadable state has been written to the log.
    let mut unknown_logged = false;
    loop {
        match wanted.recv_timeout(LOOK_EVERY) {
            Ok(next) => {
                end(&mut child);
                unknown_logged = false;
                session = next;
                if session.is_none() {
                    report.send_replace((None, Awake::Off));
                    continue;
                }
                let started = Command::new(program)
                    .args(["-i", "-s", "-w", &std::process::id().to_string()])
                    // Nothing of ours is left open in it.
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn();
                let state = match started {
                    Ok(started) => {
                        child = Some(started);
                        Awake::Running
                    }
                    Err(error) => {
                        // Said first: a log on a slow disk delays nothing.
                        report.send_replace((
                            session,
                            Awake::Not(format!("caffeinate could not be started: {error}")),
                        ));
                        write_log(logs, Event::AwakeNotStarted(error.kind()));
                        continue;
                    }
                };
                report.send_replace((session, state));
            }
            Err(RecvTimeoutError::Timeout) => {
                let Some(running) = child.as_mut() else {
                    continue;
                };
                let (why, line) = match running.try_wait() {
                    Ok(None) => {
                        unknown_logged = false;
                        continue;
                    }
                    Ok(Some(status)) => {
                        child = None;
                        let status = status.to_string();
                        (
                            format!("caffeinate ended early ({status})"),
                            Some(Event::AwakeEndedEarly(status)),
                        )
                    }
                    // Kept, to be ended with its session.
                    Err(error) => (
                        format!("whether caffeinate runs is not known: {error}"),
                        // Once for each stretch of it, not at every look.
                        (!std::mem::replace(&mut unknown_logged, true))
                            .then(|| Event::AwakeUnknown(error.kind())),
                    ),
                };
                report.send_replace((session, Awake::Not(why)));
                if let Some(line) = line {
                    write_log(logs, line);
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                end(&mut child);
                return;
            }
        }
    }
}

/// A log that cannot be written is not a reason to stop keeping awake, and the
/// interface says it anyway.
fn write_log(logs: &Path, event: Event<'_>) {
    let _ = Log::open(logs).and_then(|mut log| log.write(event));
}

fn end(child: &mut Option<Child>) {
    if let Some(mut child) = child.take() {
        // If it cannot be killed it is not waited for, which could take for
        // ever; `-w` still releases it when this process ends.
        if child.kill().is_ok() {
            let _ = child.wait();
        }
    }
}
