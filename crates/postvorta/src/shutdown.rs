//! The end of the process: the journals' writers are threads that nothing
//! else waits for, and the core's task does not wait for them (a stalled disk
//! would hold a Stop). So they are waited for here, as the process ends.
//!
//! A signal to quit first waits, for a bound, for the frame commits and the
//! device commands under way, so that a frame is saved and a step has its
//! outcome in the journal; a step that did not report is recorded as unknown.
//! The core takes no new step meanwhile. Only the end by the core's own task
//! (and a crash) waits for the journals alone, and a restart deals with
//! whatever was cut off.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use postvorta_store::journal::{Left, Writers};
use tokio::signal::unix::{SignalKind, signal};

use crate::log::{Event, Log};

/// How long a signal to quit waits for the frame commits and the steps under
/// way. A frame's commit is a few syncs and a rename, and a step is one
/// command and its reply. How long they take on the real disk and devices is
/// not measured, so this is a choice, as [`WAIT`] is: room for a slow disk, and
/// an end for a command that never answers. An exposure longer than this is
/// cut off, and recorded as unknown, as before.
const WORK_WAIT: Duration = Duration::from_secs(10);
/// How long the end of the process waits for the journals. A record is one
/// append and one sync, and few wait at a time. How long a sync takes is not
/// measured (docs/06-session-journal.md, "Cost per frame"), so this is a
/// choice: room for a disk that is slow, and an end for one that hangs.
const WAIT: Duration = Duration::from_secs(10);
/// How long the log is waited for, whose disk may be the one that hangs.
const LOG_WAIT: Duration = Duration::from_secs(1);

/// Takes SIGINT, SIGTERM and SIGHUP (the terminal closing) the same way, on a
/// thread of its own, which waits for the work under way and the journals and
/// then ends the process. The core and the server go on
/// meanwhile, so a Stop is sent as at any other time.
pub(crate) fn on_signals(writers: Writers, logs: PathBuf) -> io::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    // Taken before this returns, so that none is missed after it.
    let entered = runtime.enter();
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut hang_up = signal(SignalKind::hangup())?;
    drop(entered);
    thread::Builder::new()
        .name("signals".into())
        .spawn(move || {
            runtime.block_on(async {
                tokio::select! {
                    _ = interrupt.recv() => {}
                    _ = terminate.recv() => {}
                    _ = hang_up.recv() => {}
                }
            });
            std::process::exit(quit(&writers, &logs, WORK_WAIT, WAIT));
        })?;
    Ok(())
}

/// What a signal does: waits for the work under way for `work`, then for the
/// journals for `journals`. Returns the exit code: 1 if anything was left.
fn quit(writers: &Writers, logs: &Path, work: Duration, journals: Duration) -> i32 {
    // First: the log may stall, and nothing may start meanwhile.
    writers.begin_quit();
    write_log(logs, Event::Quit);
    let left = writers.quit(work);
    if !left.none() {
        say(&format!(
            "postvorta: work under way after {} s: {} frame commits, {} steps recorded as unknown",
            work.as_secs_f64(),
            left.commits,
            left.steps
        ));
        write_log(logs, Event::Unfinished(left, work));
    }
    let unwritten = finish(writers, journals, logs);
    i32::from(unwritten > 0 || left != Left::default())
}

/// A line on the error output. It is left out if it cannot be written, as
/// when the terminal is gone: the process must still end.
fn say(line: &str) {
    let _ = writeln!(io::stderr(), "{line}");
}

/// Waits for the journals, for `within` at most. If records are still
/// unwritten then, it says so. Returns how many.
pub(crate) fn finish(writers: &Writers, within: Duration, logs: &Path) -> usize {
    let left = writers.wait(within);
    if left > 0 {
        say(&format!(
            "postvorta: journal records not written after {} s: {left}",
            within.as_secs_f64()
        ));
        write_log(logs, Event::Unwritten(left, within));
    }
    left
}

/// Waits for the journals when dropped.
pub(crate) struct WaitOnDrop(pub(crate) Writers, pub(crate) PathBuf);

impl Drop for WaitOnDrop {
    fn drop(&mut self) {
        finish(&self.0, WAIT, &self.1);
    }
}

/// A line that cannot be written is left out: the process ends either way.
fn write_log(logs: &Path, event: Event<'static>) {
    let (written, done) = mpsc::channel();
    let logs = logs.to_path_buf();
    thread::spawn(move || {
        let _ = Log::open(&logs).and_then(|mut log| log.write(event));
        let _ = written.send(());
    });
    let _ = done.recv_timeout(LOG_WAIT);
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::mpsc::Receiver;
    use std::time::{Instant, SystemTime};

    use postvorta_model::{Intent, IntentJournal, SessionId, Step, UtcSecond};
    use postvorta_store::DataLock;
    use postvorta_store::journal::{Environment, Journal, SessionStart};

    use super::*;

    /// A folder for a data root and the log, removed when dropped.
    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let name = format!("postvorta-shutdown-{name}-{}", std::process::id());
            let path = std::env::temp_dir().join(name);
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        /// A journal of the core's kind whose writer runs `before` ahead of
        /// each record but the first.
        fn journal(&self, writers: &Writers, before: impl Fn() + Send + 'static) -> Journal {
            let first = std::sync::atomic::AtomicBool::new(true);
            let environment = Environment {
                clock: Box::new(move || {
                    if !first.swap(false, std::sync::atomic::Ordering::SeqCst) {
                        before();
                    }
                    SystemTime::now()
                }),
                writers: writers.clone(),
                ..Environment::default()
            };
            let start = SessionStart {
                plan: serde_json::json!({}),
                frames: Vec::new(),
            };
            let lock = DataLock::acquire(&self.0).unwrap();
            let journal = Journal::create(lock, environment, id(), "a-run".into(), start).unwrap();
            journal.drop_without_waiting();
            journal
        }

        fn records(&self) -> usize {
            let path = self.0.join(id().to_string()).join("journal.jsonl");
            fs::read_to_string(path).unwrap().lines().count()
        }

        fn log(&self) -> String {
            fs::read_to_string(self.0.join("postvorta.log")).unwrap_or_default()
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn id() -> SessionId {
        SessionId::new(UtcSecond::new(2026, 1, 2, 3, 4, 5).unwrap(), [0; 3])
    }

    fn submit(journal: &Journal) {
        drop(journal.step_intent(Intent {
            step: Step::Stop,
            command_id: None,
            cutoff: false,
        }));
    }

    fn held(release: Receiver<()>) -> impl Fn() + Send + 'static {
        move || {
            // With a limit, so that a failed test ends.
            let _ = release.recv_timeout(Duration::from_secs(60));
        }
    }

    #[test]
    fn records_submitted_just_before_the_end_are_on_disk_after_it() {
        let folder = Folder::new("healthy");
        let writers = Writers::default();
        let journal = folder.journal(&writers, || thread::sleep(Duration::from_millis(50)));
        let ending = WaitOnDrop(writers, folder.0.clone());
        for _ in 0..5 {
            submit(&journal);
        }
        // As when the core's task is gone with the journal.
        drop(journal);
        drop(ending);
        assert_eq!(folder.records(), 6);
        assert_eq!(folder.log(), "");
    }

    #[test]
    fn a_stalled_writer_holds_the_end_no_longer_than_the_bound() {
        let folder = Folder::new("stalled");
        let writers = Writers::default();
        let (release, released) = mpsc::channel();
        let journal = folder.journal(&writers, held(released));
        submit(&journal);
        submit(&journal);
        drop(journal);

        let within = Duration::from_millis(300);
        let from = Instant::now();
        assert_eq!(finish(&writers, within, &folder.0), 2);
        let took = from.elapsed();
        assert!(took >= within && took < Duration::from_secs(10), "{took:?}");
        let log = folder.log();
        assert!(
            log.contains("journal records not written after 0.3 s: 2"),
            "{log}"
        );

        drop(release);
        assert_eq!(writers.wait(Duration::from_secs(20)), 0);
    }
}
