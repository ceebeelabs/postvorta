//! The access token (ADR 0032): 128 random bits, as 32 hex digits, in a file
//! only the user can read. On macOS an access control list can grant access
//! that the mode does not show, so both are looked at. `std` reaches neither
//! the lists nor, without `unsafe`, the system's calls for them, so the
//! system's `ls` and `chmod` read and remove them.
//!
//! The server looks at the file's metadata for each request and reads it, with
//! its list, again when that has changed, so a rotation takes effect without
//! restarting the core. It does so on a thread of its own ([`Checker`]): a
//! request makes neither the executor nor the capture path's blocking threads
//! wait.

use std::ffi::OsString;
use std::fmt;
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use tokio::sync::oneshot;

const NAME: &str = "token";
const DIGITS: usize = 32;
/// Read and write for the user, nothing for anyone else.
const MODE: u32 = 0o600;
/// How long the system's program may run, and how long a request waits for the
/// check (ADR 0051). A choice, not a measurement: a look at one small file takes
/// far less, and a request that waits longer than this is refused.
pub(crate) const DEADLINE: Duration = Duration::from_secs(5);

/// It has no `Debug` or `Display`, so it is not printed by accident.
pub(crate) struct Token(String);

impl Token {
    /// For the `token` command and the login's cookie, and nothing else.
    pub(crate) fn reveal(&self) -> &str {
        &self.0
    }

    /// Compares every byte, so that the time taken does not tell how many of
    /// them were right.
    pub(crate) fn matches(&self, given: &[u8]) -> bool {
        given.len() == self.0.len()
            && self
                .0
                .bytes()
                .zip(given)
                .fold(0, |differs, (own, &given)| differs | (own ^ given))
                == 0
    }
}

/// Why there is no token to use. It holds no part of the file.
#[derive(Debug)]
pub enum TokenError {
    Io(io::Error),
    /// Others than the user may use the file.
    NotPrivate,
    /// The file does not hold a token.
    Malformed,
}

impl TokenError {
    /// Without the system's own message.
    pub(crate) fn for_log(&self) -> String {
        match self {
            Self::Io(error) => error.kind().to_string(),
            Self::NotPrivate | Self::Malformed => self.to_string(),
        }
    }
}

impl fmt::Display for TokenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "{error}"),
            Self::NotPrivate => f.write_str(
                "other users have access to the token file; replace the token with \
                 `postvorta token --rotate`",
            ),
            Self::Malformed => f.write_str(
                "the token file does not hold a token; replace it with \
                 `postvorta token --rotate`",
            ),
        }
    }
}

impl From<io::Error> for TokenError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

pub(crate) fn path(folder: &Path) -> PathBuf {
    folder.join(NAME)
}

/// The token in `folder`. A file that cannot be used is left as it is.
pub(crate) fn read(folder: &Path) -> Result<Token, TokenError> {
    read_with(folder, &Check::system())
}

fn read_with(folder: &Path, check: &Check) -> Result<Token, TokenError> {
    // A link is resolved first: `ls` does not show its target's list.
    let real = fs::canonicalize(path(folder))?;
    let file = File::open(&real)?;
    if file.metadata()?.permissions().mode() & 0o077 != 0 || granted_by_list(&real, check)? {
        return Err(TokenError::NotPrivate);
    }
    let mut text = Vec::new();
    // One byte more than a token and its newline shows a file that is longer.
    file.take(DIGITS as u64 + 2).read_to_end(&mut text)?;
    let digits = text.strip_suffix(b"\n").unwrap_or(&text);
    if digits.len() != DIGITS || !digits.iter().all(|b| b"0123456789abcdef".contains(b)) {
        return Err(TokenError::Malformed);
    }
    Ok(Token(digits.iter().map(|&b| char::from(b)).collect()))
}

/// What changes when the file at the token's path, or what may be done with
/// it, does: which file it is, its size, owner and mode, and the times of the
/// last change of its content and of its metadata, a list among them.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp([u64; 5], [i64; 4]);

fn stamp(folder: &Path) -> io::Result<Stamp> {
    // A link is followed, so that the file behind it is what is watched.
    let data = fs::metadata(path(folder))?;
    Ok(Stamp(
        [
            data.dev(),
            data.ino(),
            data.len(),
            u64::from(data.uid()),
            u64::from(data.mode()),
        ],
        [
            data.mtime(),
            data.mtime_nsec(),
            data.ctime(),
            data.ctime_nsec(),
        ],
    ))
}

/// What the system's program for the access control list is, and how long it
/// may run.
#[derive(Clone)]
pub(crate) struct Check {
    /// The program and the arguments before the file's path. None where there
    /// are no lists to look at.
    lister: Option<(PathBuf, Vec<OsString>)>,
    deadline: Duration,
}

impl Check {
    pub(crate) fn system() -> Self {
        Self {
            lister: cfg!(target_os = "macos")
                .then(|| (PathBuf::from("/bin/ls"), vec![OsString::from("-le")])),
            deadline: DEADLINE,
        }
    }

    /// For tests: another program, run on any system, and another deadline.
    #[cfg(test)]
    pub(crate) fn with(program: &str, args: &[&str], deadline: Duration) -> Self {
        Self {
            lister: Some((program.into(), args.iter().map(OsString::from).collect())),
            deadline,
        }
    }
}

/// What a look at the token file found.
#[derive(Clone)]
pub(crate) enum Checked {
    /// The token, as the file has it.
    Token(Arc<Token>),
    /// The file cannot be used.
    Unusable,
    /// The check did not end in time.
    TimedOut,
}

/// Reads the token for the server, on one thread of its own.
#[derive(Clone)]
pub(crate) struct Checker {
    asked: mpsc::Sender<oneshot::Sender<Checked>>,
    /// The last token a look verified, for Stop while a look is stuck.
    verified: Arc<Mutex<Option<Arc<Token>>>>,
    deadline: Duration,
}

impl Checker {
    /// Starts the thread, which ends with the last clone.
    pub(crate) fn start(folder: PathBuf) -> io::Result<Self> {
        Self::start_with(folder, Check::system())
    }

    pub(crate) fn start_with(folder: PathBuf, check: Check) -> io::Result<Self> {
        let (asked, asking) = mpsc::channel::<oneshot::Sender<Checked>>();
        let verified = Arc::new(Mutex::new(None));
        let record = verified.clone();
        let deadline = check.deadline;
        thread::Builder::new()
            .name("token".to_owned())
            .spawn(move || {
                let mut kept: Option<(Stamp, Arc<Token>)> = None;
                while let Ok(first) = asking.recv() {
                    // All who are waiting get the answer of one look, made
                    // after each of them asked.
                    let waiting: Vec<_> = [first].into_iter().chain(asking.try_iter()).collect();
                    let now = look(&folder, &mut kept, &check);
                    if let Checked::Token(token) = &now {
                        *record
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(token.clone());
                    }
                    for one in waiting {
                        let _ = one.send(now.clone());
                    }
                }
            })?;
        Ok(Self {
            asked,
            verified,
            deadline,
        })
    }

    /// The token as the file has it now, or that the look did not end within
    /// the deadline. A look that is still running is left to end alone.
    pub(crate) async fn current(&self) -> Checked {
        let (answer, answered) = oneshot::channel();
        if self.asked.send(answer).is_err() {
            return Checked::Unusable;
        }
        match tokio::time::timeout(self.deadline, answered).await {
            Ok(Ok(checked)) => checked,
            Ok(Err(_)) => Checked::Unusable,
            Err(_) => Checked::TimedOut,
        }
    }

    /// The last token a look verified in this run, if there was one.
    pub(crate) fn last_verified(&self) -> Option<Arc<Token>> {
        self.verified
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

fn look(folder: &Path, kept: &mut Option<(Stamp, Arc<Token>)>, check: &Check) -> Checked {
    // Taken before the file is read, so that a change during the read is seen
    // at the next look.
    let Ok(now) = stamp(folder) else {
        return Checked::Unusable;
    };
    match kept {
        Some((before, token)) if *before == now => Checked::Token(token.clone()),
        _ => {
            let read = read_with(folder, check);
            // A failure may pass without the file changing, so it is not kept.
            match read {
                Ok(token) => {
                    let token = Arc::new(token);
                    *kept = Some((now, token.clone()));
                    Checked::Token(token)
                }
                Err(error) => {
                    *kept = None;
                    match error {
                        TokenError::Io(error) if error.kind() == ErrorKind::TimedOut => {
                            Checked::TimedOut
                        }
                        _ => Checked::Unusable,
                    }
                }
            }
        }
    }
}

/// Whether the access control list of the file at `path`, which is no link,
/// allows anyone anything. An entry that denies does not count. Only macOS has these lists:
/// elsewhere the mode's group bits bound what a POSIX list grants.
fn granted_by_list(path: &Path, check: &Check) -> io::Result<bool> {
    let Some((program, args)) = &check.lister else {
        return Ok(false);
    };
    let listed = system(Command::new(program).args(args).arg(path), check.deadline)?;
    Ok(allows(&String::from_utf8_lossy(&listed)))
}

/// What `ls -le` prints for one file: its line, then one for each entry, such
/// as ` 0: group:everyone inherited allow read`.
fn allows(listed: &str) -> bool {
    listed
        .lines()
        .skip(1)
        .any(|entry| entry.split_whitespace().any(|word| word == "allow"))
}

/// Runs a program of the system and returns what it printed. One that fails
/// leaves the answer unknown, so it is an error; so is one that does not end
/// within `deadline`, which is ended, with the kind `TimedOut`.
fn system(command: &mut Command, deadline: Duration) -> io::Result<Vec<u8>> {
    let mut child = command
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut printed = child.stdout.take().expect("stdout is piped");
    let reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = printed.read_to_end(&mut bytes);
        bytes
    });
    let end = Instant::now() + deadline;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= end {
            let _ = child.kill();
            let _ = child.wait();
            let program = command.get_program().to_string_lossy();
            return Err(io::Error::new(
                ErrorKind::TimedOut,
                format!("{program} did not end in time on the token file"),
            ));
        }
        thread::sleep(Duration::from_millis(10));
    };
    if !status.success() {
        let program = command.get_program().to_string_lossy();
        return Err(io::Error::other(format!(
            "{program} failed on the token file: {status}"
        )));
    }
    Ok(reader.join().unwrap_or_default())
}

/// The token in `folder`, which must exist, made first if there is none.
pub(crate) fn read_or_create(folder: &Path) -> Result<Token, TokenError> {
    match read(folder) {
        Err(TokenError::Io(error)) if error.kind() == ErrorKind::NotFound => {}
        found => return found,
    }
    // A link does not replace: if a token appeared meanwhile, it stays.
    match place(folder, |new| fs::hard_link(new, path(folder))) {
        Err(error) if error.kind() != ErrorKind::AlreadyExists => return Err(error.into()),
        _ => {}
    }
    File::open(folder)?.sync_all()?;
    read(folder)
}

/// Replaces the token in `folder`, which must exist, whatever the file holds.
pub(crate) fn rotate(folder: &Path) -> Result<Token, TokenError> {
    place(folder, |new| fs::rename(new, path(folder)))?;
    File::open(folder)?.sync_all()?;
    read(folder)
}

pub(crate) fn random() -> io::Result<String> {
    let mut bytes = [0; DIGITS / 2];
    getrandom::fill(&mut bytes)
        .map_err(|error| io::Error::other(format!("no random bytes: {error}")))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Writes a new token in a staging folder beside the real file, has `put`
/// move or link it into place, and removes the staging folder.
///
/// The folder is there so that the file never has an inherited grant, not even
/// while it is empty, when someone could open it and read it later: the
/// folder's own list is removed before the file is made in it.
fn place(folder: &Path, put: impl FnOnce(&Path) -> io::Result<()>) -> io::Result<()> {
    // The name is random too, and has nothing of the token in it.
    let name = format!("{NAME}.{}.new", random()?);
    let staging = folder.join(&name);
    DirBuilder::new().mode(0o700).create(&staging)?;
    let new = staging.join(NAME);
    let placed = fill(&staging, &new).and_then(|()| put(&new));
    // Gone already if it was renamed.
    let _ = fs::remove_file(&new);
    let removed = fs::remove_dir(&staging);
    placed.and(removed)
}

/// A new token, complete and synced, at `new` in the folder `staging`.
fn fill(staging: &Path, new: &Path) -> io::Result<()> {
    // Whatever the umask took away.
    fs::set_permissions(staging, Permissions::from_mode(0o700))?;
    if cfg!(target_os = "macos") {
        system(Command::new("/bin/chmod").arg("-N").arg(staging), DEADLINE)?;
    }
    let token = random()?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(MODE)
        .open(new)?;
    file.set_permissions(Permissions::from_mode(MODE))?;
    // Before any byte of the token is in it.
    if granted_by_list(new, &Check::system())? {
        return Err(io::Error::other(
            "a new file is given access for others by an access control list",
        ));
    }
    file.write_all(format!("{token}\n").as_bytes())?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_entry_that_allows_counts() {
        let file = "-rw-------@ 1 allow  staff  33 Jan  1 00:00 token\n";
        assert!(!allows(file));
        assert!(!allows(&format!("{file} 0: group:everyone deny delete\n")));
        for entry in [
            " 0: group:everyone allow read",
            " 1: group:everyone inherited allow read",
        ] {
            let listed = format!("{file} 0: group:everyone deny delete\n{entry}\n");
            assert!(allows(&listed), "{entry}");
        }
    }
}
