//! Keeping the Mac awake: `caffeinate -i -s -w <this process>` for as long as
//! a session is active or paused, or a tracking cutoff may still act (ADR
//! 0035, ADR 0049; docs/07-architecture.md, section 9).
//!
//! The child is owned by a thread of its own, so that starting or ending it
//! delays nothing of the core's, a Stop and the tracking cutoff included. That
//! it runs is all that is said of it: what it prevents is up to macOS.

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

use tokio::sync::watch;

use crate::log::{Event, Log};

/// How often a running child is looked at. A choice, not a measurement.
const LOOK_EVERY: Duration = Duration::from_millis(100);

/// How long after a failure, or an early end, the child is started again,
/// for as long as it is wanted and with no limit on tries. The owner's choice.
const RETRY_EVERY: Duration = Duration::from_secs(10);

/// How long a child that was started again must stay alive before it is said
/// to run, the alert cleared and the recovery logged. One second is ten looks,
/// well past a program that fails a moment after it starts, and a tenth of the
/// retry interval, so a child that fails each time is tried again at the
/// interval whether or not it outlives a look. The first start of a run does
/// not wait for it. A choice, not a measurement.
const SETTLE: Duration = Duration::from_secs(1);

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
        Self::retrying(program, logs, RETRY_EVERY, SETTLE)
    }

    /// As [`Self::new`], starting a failed or ended child again every `retry`,
    /// and saying it runs once it has lived `settle`.
    fn retrying(
        program: PathBuf,
        logs: PathBuf,
        retry: Duration,
        settle: Duration,
    ) -> io::Result<Self> {
        let (send, wanted) = mpsc::channel();
        let (report, heard) = watch::channel((None, Awake::Off));
        thread::Builder::new()
            .name("keep-awake".to_owned())
            .spawn(move || tend(&program, &logs, retry, settle, &wanted, &report))?;
        Ok(Self {
            wanted: None,
            send,
            heard,
        })
    }

    /// Wants it for the opening `session`, or not at all. It does not wait. A
    /// child that failed or ended is started again by the thread every
    /// [`RETRY_EVERY`] while it stays wanted, for a session or for a cutoff
    /// alone, so asking again with the same number is not needed.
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

/// The thread: starts and ends the child as asked, and starts it again every
/// `retry` while it is wanted and has failed or ended, until the core is gone.
fn tend(
    program: &Path,
    logs: &Path,
    retry: Duration,
    settle: Duration,
    wanted: &Receiver<Option<u64>>,
    report: &watch::Sender<(Option<u64>, Awake)>,
) {
    let mut session = None;
    let mut child: Option<Child> = None;
    // Whether the current unreadable state has been written to the log.
    let mut unknown_logged = false;
    // Whether a failure has been written and no success has followed it.
    let mut failed = false;
    // When a child that failed or ended may be started again.
    let mut retry_at: Option<Instant> = None;
    // For a child started again, when it has lived long enough to be said to run.
    let mut recovering: Option<Instant> = None;
    loop {
        match wanted.recv_timeout(LOOK_EVERY) {
            Ok(next) => {
                end(&mut child);
                unknown_logged = false;
                retry_at = None;
                recovering = None;
                session = next;
                // A new opening is a new run.
                let was_failed = std::mem::replace(&mut failed, false);
                if session.is_none() {
                    report.send_replace((None, Awake::Off));
                    continue;
                }
                match start(program) {
                    Ok(started) => {
                        child = Some(started);
                        report.send_replace((session, Awake::Running));
                        if was_failed {
                            write_log(logs, Event::AwakeRecovered);
                        }
                    }
                    Err(error) => {
                        retry_at = Some(Instant::now() + retry);
                        // Said first: a log on a slow disk delays nothing.
                        report.send_replace((
                            session,
                            Awake::Not(format!("caffeinate could not be started: {error}")),
                        ));
                        failed = true;
                        write_log(logs, Event::AwakeNotStarted(error.kind()));
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                let Some(running) = child.as_mut() else {
                    if session.is_some() && retry_at.is_some_and(|at| Instant::now() >= at) {
                        retry_at = Some(Instant::now() + retry);
                        match start(program) {
                            Ok(started) => {
                                // Not said to run until it has lived `settle`.
                                child = Some(started);
                                recovering = Some(Instant::now() + settle);
                            }
                            Err(error) => {
                                report.send_replace((
                                    session,
                                    Awake::Not(format!("caffeinate could not be started: {error}")),
                                ));
                                if !std::mem::replace(&mut failed, true) {
                                    write_log(logs, Event::AwakeNotStarted(error.kind()));
                                }
                            }
                        }
                    }
                    continue;
                };
                let looked = running.try_wait();
                if let Some(settled) = recovering {
                    match &looked {
                        Ok(None) => {
                            if Instant::now() >= settled {
                                recovering = None;
                                retry_at = None;
                                report.send_replace((session, Awake::Running));
                                if std::mem::replace(&mut failed, false) {
                                    write_log(logs, Event::AwakeRecovered);
                                }
                            }
                            continue;
                        }
                        Ok(Some(_)) => {
                            // Ended again; the failure is already told and the
                            // alert stays up. The next try is a full interval
                            // after this end, not after the start.
                            recovering = None;
                            child = None;
                            retry_at = Some(Instant::now() + retry);
                            continue;
                        }
                        Err(_) => recovering = None,
                    }
                }
                let Some((why, line)) = judge(looked, &mut unknown_logged) else {
                    continue;
                };
                let ended = line
                    .as_ref()
                    .is_some_and(|line| matches!(line, Event::AwakeEndedEarly(_)));
                if ended {
                    // Gone; nothing is left to end.
                    child = None;
                    retry_at = Some(Instant::now() + retry);
                }
                report.send_replace((session, Awake::Not(why)));
                if let Some(line) = line
                    && (!ended || !std::mem::replace(&mut failed, true))
                {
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

fn start(program: &Path) -> io::Result<Child> {
    Command::new(program)
        .args(["-i", "-s", "-w", &std::process::id().to_string()])
        // Nothing of ours is left open in it.
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

/// What a look at the child shows: nothing to say (`None`), or what to tell
/// the interface and the line for the log, if there is one. An unreadable
/// state is written once for each stretch of it, which a look that works ends.
fn judge(
    looked: io::Result<Option<ExitStatus>>,
    unknown_logged: &mut bool,
) -> Option<(String, Option<Event<'static>>)> {
    match looked {
        Ok(None) => {
            *unknown_logged = false;
            None
        }
        Ok(Some(status)) => {
            let status = status.to_string();
            Some((
                format!("caffeinate ended early ({status})"),
                Some(Event::AwakeEndedEarly(status)),
            ))
        }
        // The child is kept, to be ended with its session.
        Err(error) => Some((
            format!("whether caffeinate runs is not known: {error}"),
            (!std::mem::replace(unknown_logged, true)).then(|| Event::AwakeUnknown(error.kind())),
        )),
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::ErrorKind;

    fn broken() -> io::Result<Option<ExitStatus>> {
        Err(io::Error::from(ErrorKind::PermissionDenied))
    }

    fn unknown(said: &Option<(String, Option<Event<'static>>)>) -> bool {
        matches!(said, Some((_, Some(Event::AwakeUnknown(_)))))
    }

    #[test]
    fn an_unreadable_state_is_logged_once_until_a_look_works() {
        let mut logged = false;
        let first = judge(broken(), &mut logged);
        assert!(unknown(&first));
        for _ in 0..3 {
            // Still told to the interface, not written again.
            let again = judge(broken(), &mut logged).unwrap();
            assert!(again.0.contains("not known"));
            assert!(again.1.is_none());
        }
        assert!(judge(Ok(None), &mut logged).is_none());
        assert!(unknown(&judge(broken(), &mut logged)));
    }

    #[test]
    fn an_early_exit_is_always_logged() {
        use std::os::unix::process::ExitStatusExt;
        let mut logged = true;
        let said = judge(Ok(Some(ExitStatus::from_raw(3 << 8))), &mut logged).unwrap();
        assert!(matches!(said.1, Some(Event::AwakeEndedEarly(_))));
    }

    /// A folder with the stand-in for caffeinate linked in it, and a log folder.
    fn stand_in(name: &str) -> (PathBuf, PathBuf) {
        let folder = std::env::temp_dir().join(format!("keep-awake-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let program = folder.join("caffeinate");
        let script = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/fake-caffeinate.sh"
        );
        std::os::unix::fs::symlink(script, &program).unwrap();
        (folder, program)
    }

    fn until(what: &str, mut done: impl FnMut() -> bool) {
        let by = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < by, "timed out: {what}");
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn runs(folder: &Path) -> usize {
        std::fs::read_to_string(folder.join("runs")).map_or(0, |text| text.lines().count())
    }

    fn log_text(folder: &Path) -> String {
        std::fs::read_dir(folder)
            .unwrap()
            .flatten()
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "log"))
            .map(|entry| std::fs::read_to_string(entry.path()).unwrap())
            .collect()
    }

    #[test]
    fn a_child_that_ended_is_started_again_while_wanted_and_the_alert_clears() {
        let (folder, program) = stand_in("recover");
        std::fs::write(folder.join("exit-now"), "").unwrap();
        let mut awake = KeepAwake::retrying(
            program,
            folder.clone(),
            Duration::from_millis(300),
            Duration::from_millis(100),
        )
        .unwrap();
        // A cutoff that outlives its session asks with the same number.
        awake.want(Some(1));
        until("not kept", || matches!(awake.state(), Awake::Not(_)));
        std::fs::remove_file(folder.join("exit-now")).unwrap();
        until("running again", || awake.state() == Awake::Running);
        assert!(runs(&folder) >= 2);
        until("recovery logged", || {
            log_text(&folder).contains("kept awake again")
        });
        let log = log_text(&folder);
        assert_eq!(log.matches("ended early").count(), 1, "{log}");
        assert_eq!(log.matches("kept awake again").count(), 1, "{log}");
        awake.want(None);
        until("off", || awake.state() == Awake::Off);
    }

    #[test]
    fn a_child_that_keeps_failing_is_tried_no_faster_than_the_interval_and_logged_once() {
        let (folder, program) = stand_in("persist");
        std::fs::write(folder.join("exit-now"), "").unwrap();
        let mut awake = KeepAwake::retrying(
            program,
            folder.clone(),
            Duration::from_millis(500),
            Duration::from_secs(5),
        )
        .unwrap();
        awake.want(Some(1));
        let began = Instant::now();
        thread::sleep(Duration::from_millis(1700));
        let tries = runs(&folder);
        let allowed = 1 + usize::try_from(began.elapsed().as_millis() / 500).unwrap();
        assert!(
            tries >= 2 && tries <= allowed,
            "{tries} tries, {allowed} allowed"
        );
        assert!(matches!(awake.state(), Awake::Not(_)));
        let log = log_text(&folder);
        assert_eq!(log.matches("ended early").count(), 1, "{log}");
        assert_eq!(log.matches("kept awake again").count(), 0, "{log}");
    }

    #[test]
    fn a_program_that_cannot_be_started_is_tried_again_and_logged_once() {
        let (folder, _) = stand_in("missing");
        let program = folder.join("later");
        let mut awake = KeepAwake::retrying(
            program.clone(),
            folder.clone(),
            Duration::from_millis(300),
            Duration::from_millis(100),
        )
        .unwrap();
        awake.want(Some(1));
        until("not kept", || matches!(awake.state(), Awake::Not(_)));
        thread::sleep(Duration::from_millis(1000));
        std::os::unix::fs::symlink(folder.join("caffeinate"), &program).unwrap();
        until("running", || awake.state() == Awake::Running);
        // The line is written after the state is reported.
        until("recovery logged", || {
            log_text(&folder).contains("kept awake again")
        });
        let log = log_text(&folder);
        assert_eq!(log.matches("could not be started").count(), 1, "{log}");
        assert_eq!(log.matches("kept awake again").count(), 1, "{log}");
    }

    #[test]
    fn a_child_that_exits_after_a_look_but_before_the_settle_time_is_not_reported_running() {
        let (folder, program) = stand_in("settle");
        std::fs::write(folder.join("exit-now"), "").unwrap();
        let mut awake = KeepAwake::retrying(
            program,
            folder.clone(),
            Duration::from_millis(300),
            Duration::from_secs(30),
        )
        .unwrap();
        awake.want(Some(1));
        until("not kept", || matches!(awake.state(), Awake::Not(_)));
        // From now the stand-in lives until told to exit.
        std::fs::remove_file(folder.join("exit-now")).unwrap();
        std::fs::write(folder.join("exit-on-go"), "").unwrap();
        until("started again", || runs(&folder) >= 2);
        // Many looks pass; it is alive but has not lived the settle time.
        thread::sleep(Duration::from_millis(600));
        assert!(matches!(awake.state(), Awake::Not(_)));
        std::fs::write(folder.join("go"), "").unwrap();
        until("tried again", || runs(&folder) >= 4);
        assert!(matches!(awake.state(), Awake::Not(_)));
        let log = log_text(&folder);
        assert_eq!(log.matches("ended early").count(), 1, "{log}");
        assert_eq!(log.matches("kept awake again").count(), 0, "{log}");
    }

    #[test]
    fn a_retried_child_that_ends_before_settling_is_tried_again_a_full_interval_after_its_end() {
        let (folder, program) = stand_in("interval");
        std::fs::write(folder.join("exit-now"), "").unwrap();
        let mut awake = KeepAwake::retrying(
            program,
            folder.clone(),
            Duration::from_millis(600),
            Duration::from_secs(30),
        )
        .unwrap();
        awake.want(Some(1));
        until("not kept", || matches!(awake.state(), Awake::Not(_)));
        std::fs::remove_file(folder.join("exit-now")).unwrap();
        std::fs::write(folder.join("exit-on-go"), "").unwrap();
        until("started again", || runs(&folder) >= 2);
        // The stand-in ends when told, well after its start.
        thread::sleep(Duration::from_millis(300));
        std::fs::write(folder.join("go"), "").unwrap();
        let ended = Instant::now();
        until("tried again", || runs(&folder) >= 3);
        assert!(
            ended.elapsed() >= Duration::from_millis(550),
            "tried again {:?} after the end",
            ended.elapsed()
        );
    }

    #[test]
    fn a_child_that_lives_the_settle_time_is_reported_running() {
        let (folder, program) = stand_in("lives");
        std::fs::write(folder.join("exit-now"), "").unwrap();
        let mut awake = KeepAwake::retrying(
            program,
            folder.clone(),
            Duration::from_millis(300),
            Duration::from_millis(500),
        )
        .unwrap();
        awake.want(Some(1));
        until("not kept", || matches!(awake.state(), Awake::Not(_)));
        std::fs::remove_file(folder.join("exit-now")).unwrap();
        let began = Instant::now();
        until("running", || awake.state() == Awake::Running);
        assert!(runs(&folder) >= 2);
        assert!(began.elapsed() >= Duration::from_millis(100));
    }

    #[test]
    fn nothing_is_started_again_when_it_is_not_wanted() {
        let (folder, program) = stand_in("unwanted");
        std::fs::write(folder.join("exit-now"), "").unwrap();
        let mut awake = KeepAwake::retrying(
            program,
            folder.clone(),
            Duration::from_millis(200),
            Duration::from_millis(100),
        )
        .unwrap();
        awake.want(Some(1));
        until("not kept", || matches!(awake.state(), Awake::Not(_)));
        awake.want(None);
        thread::sleep(Duration::from_millis(100));
        let tries = runs(&folder);
        thread::sleep(Duration::from_millis(800));
        assert_eq!(runs(&folder), tries);
        assert_eq!(awake.state(), Awake::Off);
    }

    #[test]
    fn a_new_opening_that_starts_after_a_failure_logs_the_recovery() {
        let (folder, program) = stand_in("opening");
        std::fs::write(folder.join("exit-now"), "").unwrap();
        let mut awake =
            KeepAwake::retrying(program, folder.clone(), Duration::from_secs(60), SETTLE).unwrap();
        awake.want(Some(1));
        until("not kept", || matches!(awake.state(), Awake::Not(_)));
        std::fs::remove_file(folder.join("exit-now")).unwrap();
        awake.want(Some(2));
        until("running", || awake.state() == Awake::Running);
        until("recovery logged", || {
            log_text(&folder).contains("kept awake again")
        });
        let log = log_text(&folder);
        assert_eq!(log.matches("ended early").count(), 1, "{log}");
        assert_eq!(log.matches("kept awake again").count(), 1, "{log}");
        // A later failure is a new run.
        awake.want(None);
        until("off", || awake.state() == Awake::Off);
    }

    #[test]
    fn a_new_opening_that_fails_after_a_failure_logs_its_own_first_failure() {
        let (folder, _) = stand_in("again");
        let program = folder.join("never");
        let mut awake =
            KeepAwake::retrying(program, folder.clone(), Duration::from_secs(60), SETTLE).unwrap();
        awake.want(Some(1));
        until("first logged", || {
            log_text(&folder).contains("could not be started")
        });
        awake.want(Some(2));
        until("second logged", || {
            log_text(&folder).matches("could not be started").count() == 2
        });
    }
}
