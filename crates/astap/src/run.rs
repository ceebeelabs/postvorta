//! Running one program with a time limit, draining its output.

use std::io::{ErrorKind, Read};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// How much of each of stdout and stderr is kept; the rest is read and thrown
/// away, so that a full pipe never stalls the program.
const KEPT: usize = 64 * 1024;
const POLL: Duration = Duration::from_millis(10);

#[derive(Debug)]
pub(crate) enum Ended {
    Exited {
        status: ExitStatus,
        stdout: Vec<u8>,
        stderr: Vec<u8>,
    },
    /// Killed and waited for at the limit.
    TimedOut,
    /// Killed and waited for because `cancel` was set.
    Canceled,
    CouldNotStart(std::io::Error),
    /// The wait failed; the process was killed.
    WaitFailed(std::io::Error),
}

fn drain<R: Read + Send + 'static>(mut source: R) -> JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut kept = Vec::new();
        let mut buffer = [0_u8; 8192];
        loop {
            match source.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => {
                    let room = KEPT.saturating_sub(kept.len());
                    kept.extend_from_slice(&buffer[..n.min(room)]);
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        kept
    })
}

/// Blocks until the program exits, the limit passes or `cancel` is set.
pub(crate) fn run(mut command: Command, limit: Duration, cancel: &AtomicBool) -> Ended {
    let mut child = match command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => return Ended::CouldNotStart(error),
    };
    let stdout = child.stdout.take().map(drain);
    let stderr = child.stderr.take().map(drain);
    let start = Instant::now();
    loop {
        if cancel.load(Ordering::SeqCst) {
            #[cfg(test)]
            crate::overlap::before_kill(command.get_program());
            kill(&mut child);
            return Ended::Canceled;
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                let join = |handle: Option<JoinHandle<Vec<u8>>>| {
                    handle.and_then(|h| h.join().ok()).unwrap_or_default()
                };
                return Ended::Exited {
                    status,
                    stdout: join(stdout),
                    stderr: join(stderr),
                };
            }
            Ok(None) => {}
            Err(error) => {
                kill(&mut child);
                return Ended::WaitFailed(error);
            }
        }
        if start.elapsed() >= limit {
            kill(&mut child);
            return Ended::TimedOut;
        }
        thread::sleep(POLL);
    }
}

/// The readers are not joined here. They end when every holder of the pipes
/// has closed them; if ASTAP started a child that keeps them open, a reader
/// outlives the kill, and std offers no way to interrupt a blocking read
/// without waiting for it. Such a reader keeps at most `KEPT` bytes per pipe
/// and the process that was started is already gone, so the promise of one
/// solve at a time holds for that process.
fn kill(child: &mut std::process::Child) {
    let _ = child.kill();
    let _ = child.wait();
}
