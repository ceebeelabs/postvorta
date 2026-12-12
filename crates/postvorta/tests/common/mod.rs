//! A temporary home folder, so no test touches the real one.
#![allow(dead_code)]

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

pub struct TempHome(PathBuf);

impl TempHome {
    pub fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!(
            "postvorta-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("data")).unwrap();
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn support(&self) -> PathBuf {
        self.0.join("Library/Application Support/Postvorta")
    }

    pub fn logs(&self) -> PathBuf {
        self.0.join("Library/Logs/Postvorta")
    }

    /// A line of configuration that names this home's data root.
    pub fn data_root_line(&self) -> String {
        format!("data_root = '{}'\n", self.0.join("data").display())
    }

    /// [`Self::data_root_line`], and a loopback port chosen at start.
    pub fn serving_lines(&self) -> String {
        format!("{}listen = '127.0.0.1:0'\n", self.data_root_line())
    }

    /// Where the stand-in for caffeinate is run from and keeps its records.
    pub fn keep_awake(&self) -> PathBuf {
        self.0.join("keep-awake")
    }

    /// Writes the configuration at its default place. Unless `text` has a
    /// `[keep_awake]` table, one is added that names the stand-in, so that no
    /// test runs the real program.
    pub fn configure(&self, text: &str) {
        fs::create_dir_all(self.support()).unwrap();
        let mut text = text.to_owned();
        if !text.contains("[keep_awake]") {
            let stand_in = self.keep_awake().join("caffeinate");
            fs::create_dir_all(self.keep_awake()).unwrap();
            // A link: a script written here could be busy when it is run.
            let script = concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/fake-caffeinate.sh"
            );
            if !stand_in.is_symlink() {
                std::os::unix::fs::symlink(script, &stand_in).unwrap();
            }
            text += &format!("\n[keep_awake]\npath = '{}'\n", stand_in.display());
        }
        fs::write(self.support().join("config.toml"), text).unwrap();
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_postvorta"));
        command.args(args).env("HOME", &self.0);
        command
    }

    /// Runs the binary with this folder as its home, until it exits. One that
    /// starts to serve does not exit: use [`Self::serve`] for it.
    pub fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    /// Starts the binary and waits for it to say where it listens.
    pub fn serve(&self, args: &[&str]) -> Served {
        self.start(self.command(args))
    }

    /// As [`Self::serve`], with no file larger than `blocks` blocks (512 bytes
    /// to POSIX, 1,024 to the shell of macOS): a write past that fails with "file too large" (the signal for it
    /// is ignored, which a program started by the shell inherits). It is the
    /// nearest thing to a full volume that needs no privilege, and not the
    /// same error as one.
    pub fn serve_with_file_limit(&self, blocks: u64) -> Served {
        let mut command = Command::new("sh");
        command
            .args([
                "-c",
                "trap '' XFSZ; ulimit -f \"$1\"; shift; exec \"$@\"",
                "sh",
            ])
            .arg(blocks.to_string())
            .arg(env!("CARGO_BIN_EXE_postvorta"))
            .env("HOME", &self.0);
        self.start(command)
    }

    fn start(&self, mut command: Command) -> Served {
        let mut child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        // Read apart, so that a core that says nothing fails the test in
        // seconds, naming what was waited for, and not at the job's limit.
        let (line, first) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut said = String::new();
            let read = stdout.read_line(&mut said);
            let _ = line.send((stdout, said, read));
        });
        let Ok((stdout, said, read)) = first.recv_timeout(START_WAIT) else {
            let _ = child.kill();
            let output = child.wait_with_output().unwrap();
            panic!(
                "the core did not say where it listens within {START_WAIT:?}: {}",
                stderr(&output)
            );
        };
        read.expect("the first line of the core's output");
        let address = said
            .split_once("listening on http://")
            .and_then(|(_, rest)| rest.split(';').next())
            .and_then(|address| address.parse().ok());
        let Some(address) = address else {
            let _ = child.kill();
            let output = child.wait_with_output().unwrap();
            panic!("it does not serve: {said}{}", stderr(&output));
        };
        Served {
            child,
            stdout: Some(stdout),
            said,
            address,
        }
    }

    /// Everything in every file of the log folder.
    pub fn log_text(&self) -> String {
        let mut text = String::new();
        for entry in fs::read_dir(self.logs()).unwrap() {
            text += &fs::read_to_string(entry.unwrap().path()).unwrap();
        }
        text
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// How long a started core is waited for to say where it listens.
const START_WAIT: Duration = Duration::from_secs(30);

/// The binary while it serves. Dropping it kills it.
pub struct Served {
    child: Child,
    stdout: Option<BufReader<ChildStdout>>,
    said: String,
    pub address: SocketAddr,
}

impl Served {
    /// The process ID of the binary.
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Kills it and gives everything it printed.
    pub fn stop(mut self) -> String {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
        let mut said = std::mem::take(&mut self.said);
        if let Some(stdout) = &mut self.stdout {
            stdout.read_to_string(&mut said).unwrap();
        }
        let mut error = self.child.stderr.take().unwrap();
        error.read_to_string(&mut said).unwrap();
        said
    }

    /// Closes the ends of the pipes it writes to, as a terminal that is gone
    /// does.
    pub fn close_output(&mut self) {
        self.stdout = None;
        self.child.stderr = None;
    }

    /// Asks it to quit with the signal named, as `kill` does, and gives how it
    /// ended and everything it printed.
    pub fn quit(self, signal: &str) -> (ExitStatus, String) {
        self.quit_unread(signal)
    }

    /// As [`Self::quit`], reading what it printed only if the output is open.
    pub fn quit_unread(mut self, signal: &str) -> (ExitStatus, String) {
        let sent = Command::new("kill")
            .args(["-s", signal, &self.child.id().to_string()])
            .status()
            .unwrap();
        assert!(sent.success());
        let deadline = Instant::now() + Duration::from_secs(30);
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "{signal} did not end it");
            std::thread::sleep(Duration::from_millis(10));
        };
        let mut said = std::mem::take(&mut self.said);
        if let Some(stdout) = &mut self.stdout {
            stdout.read_to_string(&mut said).unwrap();
        }
        if let Some(mut error) = self.child.stderr.take() {
            error.read_to_string(&mut said).unwrap();
        }
        (status, said)
    }

    /// One request on its own connection. `head` is the request line and the
    /// headers, a line each; the whole answer is given back.
    pub fn send(&self, head: &[&str], body: &str) -> Answer {
        self.send_waiting(head, body, Duration::from_secs(10))
    }

    /// As [`Self::send`], waiting up to `wait` for the answer: for a request a
    /// test holds open on purpose while it does other things.
    pub fn send_waiting(&self, head: &[&str], body: &str, wait: Duration) -> Answer {
        let mut request = String::new();
        for line in head {
            request += line;
            request += "\r\n";
        }
        request += &format!(
            "Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let mut stream = TcpStream::connect(self.address).unwrap();
        stream.set_read_timeout(Some(wait)).unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        Answer(answer)
    }
}

impl Drop for Served {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Debug)]
pub struct Answer(pub String);

impl Answer {
    pub fn status(&self) -> u16 {
        self.0.split(' ').nth(1).unwrap().parse().unwrap()
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        let head = self.0.split("\r\n\r\n").next().unwrap();
        head.lines().find_map(|line| {
            let (found, value) = line.split_once(':')?;
            found.eq_ignore_ascii_case(name).then(|| value.trim())
        })
    }
}
