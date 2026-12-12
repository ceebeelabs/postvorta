//! The log of the operator's answers made with no session: one file for each
//! core run, outside the session folders (ADR 0080). Its lines are the session
//! journal's, all of version 15, and the only record is `operator_answered`.
//! Nothing reads it back to decide anything.

use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};

use postvorta_model::JournalError;

use super::format::{self, ANSWER_LOG_VERSION, Damage};
use super::{Entry, Environment, Record, Request, time, written};
use crate::fs::{FileSystem, StoreFile};

use super::Written;

/// The folder of the logs, in the data root.
pub const FOLDER: &str = "answers";
/// How many runs' files are kept (ADR 0080).
pub const KEEP_RUNS: usize = 30;
const EXTENSION: &str = ".jsonl";

/// The log of one core run. The file is made with the first record, so a run
/// with no answer leaves none. Dropping it waits for the records submitted.
pub struct AnswerLog {
    requests: Option<mpsc::Sender<Request>>,
    writer: Option<JoinHandle<()>>,
    unwritten: Arc<AtomicUsize>,
}

impl AnswerLog {
    /// The log of the run `run`, in `<data root>/answers`. It starts a thread
    /// and touches no file. A name for the run that is not letters, digits,
    /// `-` and `_` has the other characters replaced.
    pub fn new(root: PathBuf, run: String, environment: Environment) -> io::Result<Self> {
        let Environment {
            files,
            clock,
            writers,
        } = environment;
        let (requests, received) = mpsc::channel::<Request>();
        let unwritten = Arc::new(AtomicUsize::new(0));
        let left = unwritten.clone();
        let mut file = Target {
            root,
            run: run.clone(),
            files,
            clock,
            open: None,
            length: 0,
            next_seq: 1,
            failed: None,
        };
        let writer = thread::Builder::new()
            .name("answer-log".into())
            .spawn(move || {
                for (entry, _, reply) in received {
                    let result = file.write(&run, entry);
                    left.fetch_sub(1, Ordering::SeqCst);
                    reply.send(result);
                }
            })?;
        writers.add_count(unwritten.clone());
        Ok(Self {
            requests: Some(requests),
            writer: Some(writer),
            unwritten,
        })
    }

    /// Submits a record. It is written whether or not the result is awaited.
    /// Only `operator_answered` is taken.
    pub fn append(&self, entry: Entry) -> Written {
        let (reply, written) = written();
        if !matches!(entry, Entry::OperatorAnswered { .. }) {
            reply.send(Err(JournalError(
                "an answer log holds only operator_answered".into(),
            )));
            return written;
        }
        if let Some(requests) = &self.requests {
            self.unwritten.fetch_add(1, Ordering::SeqCst);
            if requests.send((entry, None, reply)).is_err() {
                self.unwritten.fetch_sub(1, Ordering::SeqCst);
            }
        }
        written
    }

    /// From now on dropping it waits for nothing: the thread writes what was
    /// submitted and ends by itself.
    pub fn drop_without_waiting(&mut self) {
        self.writer = None;
    }
}

impl Drop for AnswerLog {
    fn drop(&mut self) {
        self.requests = None;
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}

/// What the writer thread owns.
struct Target {
    root: PathBuf,
    run: String,
    files: Box<dyn FileSystem>,
    clock: Box<dyn Fn() -> std::time::SystemTime + Send>,
    open: Option<Box<dyn StoreFile>>,
    length: u64,
    next_seq: u64,
    failed: Option<String>,
}

impl Target {
    fn write(&mut self, run: &str, mut entry: Entry) -> Result<(), JournalError> {
        entry.leave_out_outside_text();
        if let Some(first) = &self.failed {
            return Err(JournalError(format!("an earlier write failed: {first}")));
        }
        let now = (self.clock)();
        let at = time::utc(now)
            .ok_or_else(|| JournalError("the clock reads an impossible time".into()))?;
        let record = Record {
            seq: self.next_seq,
            at: at.clone(),
            run: run.to_owned(),
            entry,
        };
        let line = format::encode_at(&record, ANSWER_LOG_VERSION)
            .ok_or_else(|| JournalError("the record could not be read back as written".into()))?;
        if self.open.is_none() {
            match self.create(&at) {
                Ok(file) => self.open = Some(file),
                Err(error) => return Err(self.fail(error.to_string())),
            }
        }
        let Some(file) = self.open.as_mut() else {
            return Err(JournalError("the answer log is not open".into()));
        };
        if let Err(error) = file.append(&line).and_then(|()| file.sync()) {
            let mut message = error.to_string();
            if let Err(also) = file.truncate(self.length) {
                message = format!("{message}; removing the partial record failed: {also}");
            }
            return Err(self.fail(message));
        }
        self.length += line.len() as u64;
        self.next_seq += 1;
        Ok(())
    }

    fn fail(&mut self, message: String) -> JournalError {
        self.failed = Some(message.clone());
        JournalError(message)
    }

    /// The file, made durable with its name, in a folder made if need be.
    fn create(&self, at: &str) -> io::Result<Box<dyn StoreFile>> {
        let folder = self.root.join(FOLDER);
        match self.files.create_dir(&folder) {
            Err(error) if error.kind() != ErrorKind::AlreadyExists => return Err(error),
            _ => {}
        }
        self.files.sync_dir(&self.root)?;
        let path = folder.join(file_name(at, &self.run));
        let mut file = self.files.create_new(&path)?;
        file.sync()?;
        self.files.sync_dir(&folder)?;
        Ok(file)
    }
}

/// `<time>-<run>.jsonl`, the time as `YYYYMMDDTHHMMSSmmmZ`.
fn file_name(at: &str, run: &str) -> String {
    let time: String = at.chars().filter(char::is_ascii_alphanumeric).collect();
    format!("{time}-{}{EXTENSION}", clean(run))
}

/// The run's ID as it stands in a name.
fn clean(run: &str) -> String {
    run.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Removes the files of all but the `keep` most recent runs, by the time in
/// their names, and none of the run `own`. It touches only a regular file of
/// the folder whose name has the form above. Returns how many it removed.
pub fn prune(files: &dyn FileSystem, root: &Path, keep: usize, own: &str) -> io::Result<usize> {
    let folder = root.join(FOLDER);
    let listed = match files.list(&folder) {
        Ok(listed) => listed,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error),
    };
    // Sorted by name, which is by time.
    let ours: Vec<_> = listed
        .into_iter()
        .filter(|one| one.file && is_a_log(&one.name))
        .collect();
    let old = ours.len().saturating_sub(keep);
    let own = format!("-{}{EXTENSION}", clean(own));
    let mut removed = 0;
    for one in ours.iter().take(old) {
        if one.name.ends_with(&own) {
            continue;
        }
        files.remove_file(&folder.join(&one.name))?;
        removed += 1;
    }
    Ok(removed)
}

/// `<time>-<run>.jsonl`: a time of 18 digits, `T` and `Z`, then a name.
fn is_a_log(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(EXTENSION) else {
        return false;
    };
    let Some((time, run)) = stem.split_once('-') else {
        return false;
    };
    time.len() == 19
        && time.ends_with('Z')
        && time.as_bytes()[8] == b'T'
        && time
            .bytes()
            .enumerate()
            .all(|(i, b)| b.is_ascii_digit() || (i == 8 && b == b'T') || (i == 18 && b == b'Z'))
        && !run.is_empty()
}

/// The records of an answer log: only `operator_answered`, all of version 15.
/// The line number, from 1, and what is wrong with it, otherwise.
pub fn parse(bytes: &[u8]) -> Result<Vec<Record>, (usize, Damage)> {
    let parsed = format::parse_in(bytes, ANSWER_LOG_VERSION..=ANSWER_LOG_VERSION)?;
    if parsed.valid_length != bytes.len() {
        return Err((parsed.records.len() + 1, Damage::NewlineMissing));
    }
    for (index, record) in parsed.records.iter().enumerate() {
        if !matches!(record.entry, Entry::OperatorAnswered { .. }) {
            return Err((index + 1, Damage::UnknownType));
        }
    }
    Ok(parsed.records)
}
