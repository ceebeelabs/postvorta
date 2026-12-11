//! The log of answers made with no session (ADR 0080): a file for each run,
//! outside the session folders, of version-15 lines that hold only
//! `operator_answered`.

mod common;

use std::fs;
use std::time::Duration;

use common::*;
use postvorta_store::fs::Disk;
use postvorta_store::journal::answers::{self, AnswerLog, FOLDER, KEEP_RUNS};
use postvorta_store::journal::{
    CameraReadings, Choice, Damage, Entry, Readings, RecordedReading, RecordedWhy,
};

fn answer(command: &str, choice: Option<Choice>) -> Entry {
    fn unknown<T>() -> RecordedReading<T> {
        RecordedReading::Unknown {
            why: RecordedWhy::NeverReported,
        }
    }
    Entry::OperatorAnswered {
        prompt: "mount_state".into(),
        command_id: command.into(),
        choice,
        readings: Box::new(Readings {
            mount: None,
            camera: CameraReadings {
                connection: unknown(),
                cooler: unknown(),
                temperature_celsius: unknown(),
                exposure_seconds: unknown(),
            },
            filter_wheel: None,
            guider: None,
        }),
    }
}

fn log(root: &TempRoot, run: &str, faults: &Faulty) -> AnswerLog {
    AnswerLog::new(
        root.path().to_owned(),
        run.into(),
        environment(faults.clone()),
    )
    .unwrap()
}

fn files(root: &TempRoot) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(root.path().join(FOLDER))
        .map(|all| {
            all.map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

#[test]
fn a_run_with_no_answer_leaves_no_file_and_no_folder() {
    let root = TempRoot::new();
    drop(log(&root, "run-a", &Faulty::default()));
    assert!(!root.path().join(FOLDER).exists());
}

#[test]
fn answers_are_lines_of_version_15_in_a_file_of_the_run() {
    let root = TempRoot::new();
    let l = log(&root, "run-a", &Faulty::default());
    wait(l.append(answer("one", None))).unwrap();
    wait(l.append(answer("two", None))).unwrap();
    drop(l);
    let names = files(&root);
    assert_eq!(names.len(), 1, "{names:?}");
    assert!(names[0].ends_with("-run-a.jsonl"), "{names:?}");
    let bytes = fs::read(root.path().join(FOLDER).join(&names[0])).unwrap();
    for line in String::from_utf8(bytes.clone()).unwrap().lines() {
        assert!(line.contains(r#""v":15"#), "{line}");
    }
    let records = answers::parse(&bytes).unwrap();
    assert_eq!(records.iter().map(|r| r.seq).collect::<Vec<_>>(), [1, 2]);
    assert!(records.iter().all(|r| r.run == "run-a"));
    // Not a session's folder, and no session journal.
    assert!(!root.journal().exists());
}

#[test]
fn only_an_answer_is_taken() {
    let root = TempRoot::new();
    let l = log(&root, "run-a", &Faulty::default());
    let refused = wait(l.append(Entry::SessionEnded { reason: "x".into() }));
    assert!(refused.is_err());
    drop(l);
    assert!(files(&root).is_empty());
}

#[test]
fn a_session_journal_refuses_a_line_of_version_15_and_the_log_refuses_the_rest() {
    let root = TempRoot::new();
    let l = log(&root, "run-a", &Faulty::default());
    wait(l.append(answer("one", None))).unwrap();
    drop(l);
    let name = &files(&root)[0];
    let bytes = fs::read(root.path().join(FOLDER).join(name)).unwrap();
    // As a session's journal.
    root.put(&bytes);
    let error = root.open(disk()).err().expect("refused");
    assert!(error.to_string().contains("version"), "{error}");
    // A line of an older version is not a log's.
    let older = String::from_utf8(bytes)
        .unwrap()
        .replace(r#""v":15"#, r#""v":14"#);
    assert!(answers::parse(older.as_bytes()).is_err());
    assert_eq!(
        answers::parse(b"").map(|r| r.len()),
        Ok::<_, (usize, Damage)>(0)
    );
}

#[test]
fn a_failing_disk_is_told_and_delays_nothing() {
    let root = TempRoot::new();
    let faults = Faulty::default();
    let l = log(&root, "run-a", &faults);
    let (started, release) = faults.stall_sync();
    let first = l.append(answer("one", None));
    // The sync stalls: submitting, and the caller, go on.
    started.recv_timeout(Duration::from_secs(10)).unwrap();
    let second = l.append(answer("two", None));
    faults.fail(Op::Append, 1);
    release.send(()).unwrap();
    assert!(wait(first).is_ok());
    assert!(wait(second).is_err());
    let third = wait(l.append(answer("three", None)));
    assert!(third.is_err(), "the log ends its writing after a failure");
    drop(l);
}

#[test]
fn a_file_that_cannot_be_made_is_an_error_and_the_next_one_fails_too() {
    let root = TempRoot::new();
    let faults = Faulty::default();
    faults.fail(Op::CreateNew, 0);
    let l = log(&root, "run-a", &faults);
    assert!(wait(l.append(answer("one", None))).is_err());
    assert!(wait(l.append(answer("two", None))).is_err());
}

fn put_old(root: &TempRoot, names: &[&str]) {
    let folder = root.path().join(FOLDER);
    fs::create_dir_all(&folder).unwrap();
    for name in names {
        fs::write(folder.join(name), b"x").unwrap();
    }
}

#[test]
fn the_thirty_most_recent_files_stay_and_the_older_go() {
    let root = TempRoot::new();
    let all: Vec<String> = (0..KEEP_RUNS + 3)
        .map(|n| format!("20260101T{n:02}0000000Z-r{n}.jsonl"))
        .collect();
    put_old(&root, &all.iter().map(String::as_str).collect::<Vec<_>>());
    // Things that are not logs stay, whatever their number.
    put_old(&root, &["notes.txt", "20260101T000000000Z-x.jsonl.bak"]);
    fs::create_dir(root.path().join(FOLDER).join("20250101T000000000Z-d.jsonl")).unwrap();
    let removed = answers::prune(&Disk, root.path(), KEEP_RUNS, "other").unwrap();
    assert_eq!(removed, 3);
    let left = files(&root);
    assert!(!left.contains(&all[0]) && !left.contains(&all[2]));
    assert!(left.contains(&all[3]) && left.contains(&all[KEEP_RUNS + 2]));
    assert!(left.contains(&"notes.txt".to_owned()));
    assert!(left.contains(&"20260101T000000000Z-x.jsonl.bak".to_owned()));
    assert!(left.contains(&"20250101T000000000Z-d.jsonl".to_owned()));
}

#[test]
fn a_file_of_the_running_core_is_never_removed() {
    let root = TempRoot::new();
    put_old(
        &root,
        &[
            "20260101T000000000Z-mine.jsonl",
            "20260101T010000000Z-r1.jsonl",
        ],
    );
    let removed = answers::prune(&Disk, root.path(), 0, "mine").unwrap();
    assert_eq!(removed, 1);
    assert_eq!(files(&root), ["20260101T000000000Z-mine.jsonl"]);
}

#[test]
fn no_folder_is_nothing_to_remove() {
    let root = TempRoot::new();
    assert_eq!(answers::prune(&Disk, root.path(), 30, "r").unwrap(), 0);
}

#[cfg(unix)]
#[test]
fn a_link_named_like_a_log_is_not_removed() {
    let root = TempRoot::new();
    put_old(&root, &["20260101T010000000Z-r1.jsonl"]);
    let folder = root.path().join(FOLDER);
    let link = folder.join("20260101T000000000Z-link.jsonl");
    std::os::unix::fs::symlink("20260101T010000000Z-r1.jsonl", &link).unwrap();
    let removed = answers::prune(&Disk, root.path(), 0, "other").unwrap();
    assert_eq!(removed, 1);
    assert!(link.symlink_metadata().is_ok());
    assert!(!folder.join("20260101T010000000Z-r1.jsonl").exists());
}
