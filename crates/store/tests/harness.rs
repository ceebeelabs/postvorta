//! The bench harness, run as a program on a temporary directory.

mod common;

use std::fs;
use std::process::{Command, Output};

use common::delivery::{files, kinds};
use common::*;
use postvorta_store::journal::{Entry, Environment, Journal};

fn harness(root: &TempRoot, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_commit-harness"))
        .arg(root.path())
        .args(args)
        .output()
        .unwrap()
}

/// The one session directory the harness made, and its journal's records.
fn session_of(root: &TempRoot) -> (String, Vec<Entry>) {
    let name = fs::read_dir(root.path())
        .unwrap()
        .map(|entry| entry.unwrap())
        .find(|entry| entry.path().is_dir())
        .unwrap()
        .file_name()
        .into_string()
        .unwrap();
    let opened = Journal::open(
        root.lock(),
        Environment::default(),
        name.parse().unwrap(),
        "test".into(),
    )
    .unwrap();
    let entries = opened.records.into_iter().map(|record| record.entry);
    (name, entries.collect())
}

#[test]
fn it_commits_frames_in_a_loop_and_journals_step_durations() {
    for preflight in [true, false] {
        let root = TempRoot::new();
        let mut args = vec!["--count", "3", "--width", "1500", "--height", "100"];
        if !preflight {
            args.push("--no-preflight");
        }
        let output = harness(&root, &args);
        assert!(output.status.success(), "{output:?}");
        let (session, entries) = session_of(&root);

        let Entry::SessionStarted { plan, .. } = &entries[0] else {
            panic!("{entries:?}");
        };
        assert_eq!(plan["preflight"], preflight);
        let one = ["step_intent", "commit_intent", "frame_saved"];
        assert_eq!(
            kinds(&entries[1..]),
            [&one[..], &one, &one, &["other"]].concat()
        );
        for entry in &entries {
            let (durations, steps): (_, &[&str]) = match entry {
                // The first use of the folder is timed too.
                Entry::CommitIntent { durations_ms, .. } => {
                    (durations_ms, &["folders", "sync", "validate", "write"])
                }
                Entry::FrameSaved { durations_ms, .. } => {
                    (durations_ms, &["folder_sync", "rename"])
                }
                _ => continue,
            };
            assert_eq!(durations.keys().collect::<Vec<_>>(), steps);
        }
        let saved = files(&root.path().join(session))
            .into_iter()
            .filter(|name| name.ends_with(".fits"))
            .count();
        assert_eq!(saved, 3);
    }
}

#[test]
fn it_keeps_the_preflight_unless_told_otherwise() {
    let root = TempRoot::new();
    // Frames of 8 TB: no volume the tests run on has room for three.
    let args = ["--count", "1", "--width", "2000000", "--height", "2000000"];
    let output = harness(&root, &args);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let message = String::from_utf8(output.stderr).unwrap();
    assert!(message.contains("not enough free space"), "{message}");
    let (_, entries) = session_of(&root);
    assert_eq!(entries.len(), 1, "no exposure intent: {entries:?}");
}

#[test]
fn it_refuses_arguments_it_does_not_understand() {
    let root = TempRoot::new();
    for args in [
        &[][..],
        &["--count", "1", "--width", "10"],
        &["--count", "0", "--width", "10", "--height", "10"],
        &["--count", "1", "--width", "10", "--height", "10", "--fast"],
    ] {
        assert_eq!(harness(&root, args).status.code(), Some(2), "{args:?}");
    }
    assert!(files(root.path()).is_empty());
}
